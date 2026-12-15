//! Sheet targets. GridCraft reads each `<sheet>` of the workbook from its relationship's target
//! and doesn't skip a part it has already read, so two sheets on one part parse it twice while
//! the scan counted it once. A workbook whose sheets share a part is refused. The lookups mirror
//! GridCraft's `read_xlsx` and `package::{rels, split_dir, resolve}` at the pin.
use std::collections::{HashMap, HashSet};
use std::io::Cursor;

use super::{normalize, xml};
use crate::{Error, Reason, Result};

pub(super) type Zip<'a> = zip::ZipArchive<Cursor<&'a [u8]>>;

pub(super) struct Rel {
    pub id: String,
    /// The last segment of the relationship type (`worksheet`, `officeDocument`, …).
    pub kind: String,
    /// The resolved part name, or the raw target of an external relationship. GridCraft looks
    /// either up in the package the same way.
    pub target: String,
}

/// GridCraft's `split_dir`: a part name's folder and file name.
fn split_dir(part: &str) -> (&str, &str) {
    let p = part.trim_start_matches('/');
    match p.rfind('/') {
        Some(i) => (&p[..i], &p[i + 1..]),
        None => ("", p),
    }
}

/// GridCraft's `resolve`: a relationship target against its source part's folder.
fn resolve(dir: &str, target: &str) -> String {
    let target = target.replace('\\', "/");
    let target = target.split('#').next().unwrap_or("");
    let mut segments: Vec<&str> = if target.starts_with('/') { vec![] } else { dir.split('/').filter(|s| !s.is_empty()).collect() };
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    segments.join("/")
}

/// Visits a part's elements down to `max_depth`. `None` when the package has no such part;
/// `Some(false)` when GridCraft couldn't parse it.
pub(super) fn visit(
    zip: &mut Zip<'_>,
    parts: &HashMap<String, usize>,
    part: &str,
    max_depth: usize,
    f: &mut dyn FnMut(usize, &xml::Element),
) -> Result<Option<bool>> {
    let Some(&index) = parts.get(&normalize(part)) else { return Ok(None) };
    let damaged = |e: &dyn std::fmt::Display| Error::broken(format!("A part can't be read: {e}")).because(Reason::DeclaredSize);
    let entry = zip.by_index(index).map_err(|e| damaged(&e))?;
    xml::visit_elements(entry, max_depth, f).map(Some).map_err(|e| damaged(&e))
}

/// GridCraft's `Package::rels`: the relationships of `part`, or none when its rels part is
/// missing or doesn't parse.
pub(super) fn rels(zip: &mut Zip<'_>, parts: &HashMap<String, usize>, part: &str) -> Result<Vec<Rel>> {
    let (dir, file) = split_dir(part);
    let rels_name = if dir.is_empty() { format!("_rels/{file}.rels") } else { format!("{dir}/_rels/{file}.rels") };
    let mut found = vec![];
    let parsed = visit(zip, parts, &rels_name, 1, &mut |depth, e| {
        if depth != 1 || e.name != b"Relationship" {
            return;
        }
        let (Some(id), Some(target)) = (e.attr(b"Id"), e.attr(b"Target")) else { return };
        let external = e.attr(b"TargetMode").is_some_and(|m| m.eq_ignore_ascii_case("External"));
        found.push(Rel {
            id: id.to_string(),
            kind: e.attr(b"Type").unwrap_or("").rsplit('/').next().unwrap_or("").to_string(),
            target: if external { target.to_string() } else { resolve(dir, target) },
        });
    })?;
    Ok(if parsed == Some(true) { found } else { vec![] })
}

/// The `name` and `r:id` of each `<sheet>` in the workbook part's first `<sheets>`, or `None`
/// when GridCraft wouldn't read sheets from it (no such part, or it doesn't parse as a workbook).
pub(super) fn sheet_ids(zip: &mut Zip<'_>, parts: &HashMap<String, usize>, part: &str) -> Result<Option<Vec<SheetEntry>>> {
    let (mut root, mut in_sheets, mut seen_sheets, mut ids) = (None, false, false, vec![]);
    let parsed = visit(zip, parts, part, 2, &mut |depth, e| match depth {
        0 => root = Some(e.name.clone()),
        1 => {
            in_sheets = !seen_sheets && e.name == b"sheets";
            seen_sheets |= in_sheets;
        }
        _ if in_sheets && e.name == b"sheet" => {
            ids.push(SheetEntry { name: e.attr(b"name").map(str::to_string), id: e.attr(b"id").map(str::to_string) })
        }
        _ => {}
    })?;
    Ok(match parsed {
        Some(true) if root.as_deref() == Some(b"workbook".as_slice()) => Some(ids),
        _ => None,
    })
}

/// One `<sheet>` of the workbook part.
pub(super) struct SheetEntry {
    pub name: Option<String>,
    pub id: Option<String>,
}

/// The workbook part GridCraft reads: the root `officeDocument` relationship's, else
/// `xl/workbook.xml`, with its sheets. `None` when GridCraft would read no sheets from it.
pub(super) fn workbook_sheets(zip: &mut Zip<'_>, parts: &HashMap<String, usize>) -> Result<Option<(String, Vec<SheetEntry>)>> {
    let root = rels(zip, parts, "")?;
    let workbook = root.iter().find(|r| r.kind == "officeDocument").map_or_else(|| "xl/workbook.xml".to_string(), |r| r.target.clone());
    Ok(match sheet_ids(zip, parts, &workbook)? {
        Some(ids) => Some((workbook, ids)),
        // GridCraft falls back to xl/workbook.xml when the named part is missing, and still
        // reads relationships for the named part.
        None if !parts.contains_key(&normalize(&workbook)) && workbook != "xl/workbook.xml" => {
            sheet_ids(zip, parts, "xl/workbook.xml")?.map(|ids| (workbook, ids))
        }
        None => None,
    })
}

/// Refuses a workbook in which two `<sheet>` elements resolve to the same worksheet part.
pub(super) fn check_sheet_targets(zip: &mut Zip<'_>, parts: &HashMap<String, usize>) -> Result<()> {
    let Some((workbook, ids)) = workbook_sheets(zip, parts)? else { return Ok(()) };
    let workbook_rels = rels(zip, parts, &workbook)?;
    let mut seen = HashSet::new();
    for id in ids.iter().filter_map(|s| s.id.as_ref()) {
        let Some(rel) = workbook_rels.iter().find(|r| &r.id == id) else { continue };
        let target = normalize(&rel.target);
        // GridCraft reads a sheet from any worksheet relationship, external ones included, and
        // parses nothing for a target the package doesn't hold.
        if rel.kind != "worksheet" || !parts.contains_key(&target) {
            continue;
        }
        if !seen.insert(target) {
            return Err(
                Error::broken(format!("Two sheets in the workbook read the same part, '{}'.", rel.target)).because(Reason::DuplicateSheet)
            );
        }
    }
    Ok(())
}
