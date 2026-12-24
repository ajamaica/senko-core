//! Charts GridCraft's reader skips (`chart_unsupported`: a chart part with no plot it models,
//! such as a map chart; a surface chart is read as clustered columns). GridCraft drops them with
//! a warning and keeps no trace, so the grid couldn't show where they were. This finds, for each
//! skipped part, the sheet and the drawing anchor that placed it and the plot type it holds, so
//! the grid can mark the spot.
//!
//! It runs only when the open reported a skipped chart, after every open check passed, and reads
//! only the parts on the way: the workbook and its relationships, each sheet's relationships, the
//! drawings that point at a skipped part, and that part. The lookups mirror GridCraft's
//! (`read_xlsx`, `package::rels`, `drawing::read_drawing`) at the pin.
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use super::sheets::{self, Zip};
use super::{normalize, xml};

/// Most elements read from one drawing part (each anchor is about 20).
const MAX_DRAWING_NODES: usize = 200_000;
/// Largest drawing or chart part read here.
const MAX_PART_BYTES: u64 = 8 << 20;

/// Where a drawing anchor places an object, as the file stores it (EMU, cells 0-based).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// `twoCellAnchor`: from and to markers (col, col offset, row, row offset), and `editAs`.
    TwoCell { from: Marker, to: Marker, edit_as: EditAs },
    /// `oneCellAnchor`: a from marker and a size.
    OneCell { from: Marker, cx: i64, cy: i64 },
    /// `absoluteAnchor`: a position and a size.
    Absolute { x: i64, y: i64, cx: i64, cy: i64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marker {
    pub col: i64,
    pub col_off: i64,
    pub row: i64,
    pub row_off: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditAs {
    MoveAndSize,
    MoveOnly,
    Absolute,
}

/// A chart GridCraft skipped: its sheet (by name), its part, the plot type the part holds (the
/// plot element without `Chart`, when the reader has none for it, or a chartex `layoutId` such
/// as `regionMap`; empty when none was found) and where it was placed.
#[derive(Clone, Debug, PartialEq)]
pub struct SkippedChart {
    pub sheet: String,
    pub part: String,
    pub plot: String,
    pub placement: Placement,
}

fn read_part(zip: &mut Zip<'_>, parts: &HashMap<String, usize>, part: &str) -> Option<xml::Node> {
    let index = *parts.get(&normalize(part))?;
    let entry = zip.by_index(index).ok()?;
    if entry.size() > MAX_PART_BYTES {
        return None;
    }
    xml::tree(entry.take(MAX_PART_BYTES), MAX_DRAWING_NODES).ok().flatten()
}

fn number(node: &xml::Node, child: &[u8]) -> i64 {
    node.child(child).and_then(|c| c.text.trim().parse::<i64>().ok()).unwrap_or(0)
}

fn marker(node: &xml::Node) -> Marker {
    Marker { col: number(node, b"col"), col_off: number(node, b"colOff"), row: number(node, b"row"), row_off: number(node, b"rowOff") }
}

fn attr_i64(node: Option<&xml::Node>, key: &[u8]) -> i64 {
    node.and_then(|n| n.attr(key)).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(0)
}

/// GridCraft's `read_anchor`: the anchor elements it places objects with.
fn placement(anchor: &xml::Node) -> Option<Placement> {
    match anchor.name.as_slice() {
        b"twoCellAnchor" => {
            let from = marker(anchor.child(b"from")?);
            let to = anchor.child(b"to").map_or(from, marker);
            let edit_as = match anchor.attr(b"editAs") {
                Some("absolute") => EditAs::Absolute,
                Some("oneCell") => EditAs::MoveOnly,
                _ => EditAs::MoveAndSize,
            };
            Some(Placement::TwoCell { from, to, edit_as })
        }
        b"oneCellAnchor" => {
            let ext = anchor.child(b"ext");
            Some(Placement::OneCell { from: marker(anchor.child(b"from")?), cx: attr_i64(ext, b"cx"), cy: attr_i64(ext, b"cy") })
        }
        b"absoluteAnchor" => {
            let (pos, ext) = (anchor.child(b"pos"), anchor.child(b"ext"));
            Some(Placement::Absolute { x: attr_i64(pos, b"x"), y: attr_i64(pos, b"y"), cx: attr_i64(ext, b"cx"), cy: attr_i64(ext, b"cy") })
        }
        _ => None,
    }
}

/// The plot type a chart part holds: the first plot-area child named `…Chart` (DrawingML), else
/// the first series' `layoutId` (chartex). Empty when there is neither.
fn plot_type(chart: &xml::Node) -> String {
    let Some(plot) = chart.descendants().into_iter().find(|n| n.name == b"plotArea") else { return String::new() };
    for child in &plot.children {
        if let Some(kind) = child.name.strip_suffix(b"Chart").filter(|k| !k.is_empty()) {
            return String::from_utf8_lossy(kind).into_owned();
        }
    }
    plot.descendants().into_iter().find(|n| n.name == b"series").and_then(|s| s.attr(b"layoutId")).unwrap_or("").to_string()
}

/// The skipped charts of a package, given the parts GridCraft's warnings named. Any part that is
/// missing or doesn't parse is passed over: the warning still says the chart was dropped.
pub fn skipped_charts(bytes: &[u8], skipped: &[String]) -> Vec<SkippedChart> {
    if skipped.is_empty() {
        return Vec::new();
    }
    let Ok(mut zip) = zip::ZipArchive::new(Cursor::new(bytes)) else { return Vec::new() };
    let parts: HashMap<String, usize> = (0..zip.len()).filter_map(|i| zip.name_for_index(i).map(|n| (normalize(n), i))).collect();
    let skipped: HashSet<String> = skipped.iter().map(|p| normalize(p)).collect();
    let Ok(Some((workbook, sheets))) = sheets::workbook_sheets(&mut zip, &parts) else { return Vec::new() };
    let workbook_rels = sheets::rels(&mut zip, &parts, &workbook).unwrap_or_default();
    let mut plots: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for entry in sheets {
        let (Some(name), Some(id)) = (entry.name, entry.id) else { continue };
        let Some(sheet) = workbook_rels.iter().find(|r| r.id == id && r.kind == "worksheet") else { continue };
        let sheet_rels = sheets::rels(&mut zip, &parts, &sheet.target).unwrap_or_default();
        for drawing in sheet_rels.iter().filter(|r| r.kind == "drawing") {
            let drawing_rels = sheets::rels(&mut zip, &parts, &drawing.target).unwrap_or_default();
            let charts: HashMap<&str, &str> = drawing_rels
                .iter()
                .filter(|r| skipped.contains(&normalize(&r.target)))
                .map(|r| (r.id.as_str(), r.target.as_str()))
                .collect();
            if charts.is_empty() {
                continue;
            }
            let Some(tree) = read_part(&mut zip, &parts, &drawing.target) else { continue };
            for anchor in &tree.children {
                let Some(placement) = placement(anchor) else { continue };
                // A chart frame names its part with `<c:chart r:id>` (in a markup-compatibility
                // block's choice or fallback too).
                let found = anchor
                    .descendants()
                    .into_iter()
                    .filter(|n| n.name == b"chart")
                    .find_map(|n| n.attr(b"id").and_then(|id| charts.get(id)));
                let Some(target) = found else { continue };
                let plot = match plots.get(*target) {
                    Some(p) => p.clone(),
                    None => {
                        let p = read_part(&mut zip, &parts, target).map(|c| plot_type(&c)).unwrap_or_default();
                        plots.insert(target.to_string(), p.clone());
                        p
                    }
                };
                out.push(SkippedChart { sheet: name.clone(), part: target.to_string(), plot, placement });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> xml::Node {
        xml::tree(text.as_bytes(), 1000).expect("io").expect("parses")
    }

    #[test]
    fn plot_types_come_from_the_plot_area() {
        let surface = parse(
            r#"<c:chartSpace xmlns:c="c"><c:chart><c:plotArea><c:layout/><c:surface3DChart/><c:valAx/></c:plotArea></c:chart></c:chartSpace>"#,
        );
        assert_eq!(plot_type(&surface), "surface3D");
        let map = parse(
            r#"<cx:chartSpace xmlns:cx="x"><cx:chart><cx:plotArea><cx:plotAreaRegion><cx:series layoutId="regionMap"/></cx:plotAreaRegion></cx:plotArea></cx:chart></cx:chartSpace>"#,
        );
        assert_eq!(plot_type(&map), "regionMap");
        assert_eq!(plot_type(&parse("<chartSpace/>")), "");
    }

    #[test]
    fn anchors_read_as_gridcraft_reads_them() {
        let two = parse(
            r#"<a editAs="oneCell"><from><col>3</col><colOff>9525</colOff><row>1</row><rowOff>0</rowOff></from><to><col>8</col><colOff>0</colOff><row>12</row><rowOff>0</rowOff></to></a>"#,
        );
        let mut renamed = two;
        renamed.name = b"twoCellAnchor".to_vec();
        assert_eq!(
            placement(&renamed),
            Some(Placement::TwoCell {
                from: Marker { col: 3, col_off: 9525, row: 1, row_off: 0 },
                to: Marker { col: 8, col_off: 0, row: 12, row_off: 0 },
                edit_as: EditAs::MoveOnly
            })
        );
        let absolute = parse(r#"<absoluteAnchor><pos x="95250" y="190500"/><ext cx="952500" cy="476250"/></absoluteAnchor>"#);
        assert_eq!(placement(&absolute), Some(Placement::Absolute { x: 95250, y: 190500, cx: 952500, cy: 476250 }));
        assert_eq!(placement(&parse("<sp/>")), None);
    }
}
