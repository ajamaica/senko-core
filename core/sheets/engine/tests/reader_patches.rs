//! Senko's GridCraft reader patches (`src/shared/core/patches/gridcraft`) seen through
//! `policy::open`: what the reader reads and how often (the test-only `read-stats` feature of
//! the patched gridcraft-xlsx, a dev-dependency, counts the parts gridcraft-xlsx asks for by
//! name on the thread that read them), one parsed pivot cache for the PivotTables on it, and
//! what the rules, links and comments of the reader fixtures hold. The budgets the patches add
//! (conditional-format ranges, hyperlink copies, author names) have their tests in the patches;
//! behavior itself is pinned in `reader.rs`.
mod support;
use std::collections::HashMap;

use gridcraft_core::CellRef;
use gridcraft_model::CfRule;
use gridcraft_xlsx::read_stats;
use senko_sheets_engine::policy;

/// The reads the counters saw on this thread since the last call, per part.
fn reads() -> HashMap<String, u32> {
    read_stats::take()
}

#[test]
fn every_sheet_part_is_read_once() {
    let names = [
        "reader/r01-shared-parts.xlsx",
        "reader/r02-cf-hyperlinks.xlsx",
        "reader/r03-array-formulas.xlsx",
        "reader/r04-pivot-cache.xlsx",
        "reader/r05-comment-authors.xlsx",
        "files/f01-values.xlsx",
        "files/f02-formulas.xlsx",
        "files/f03-formats.xlsx",
        "files/f04-layout.xlsx",
        "files/f05-macro.xlsm",
        "files/f06-names.xlsx",
        "files/f07-unicode.xlsx",
    ];
    for name in names {
        reads();
        let (wb, _) = policy::open(name.rsplit('/').next().expect("name"), &support::read(name)).expect(name);
        let reads = reads();
        let sheets: Vec<(&String, &u32)> = reads.iter().filter(|(part, _)| part.starts_with("xl/worksheets/sheet")).collect();
        assert_eq!(sheets.len(), wb.sheets.len(), "{name}: {reads:?}");
        assert!(sheets.iter().all(|(_, n)| **n == 1), "{name}: {reads:?}");
        assert_eq!(reads.get("xl/workbook.xml"), Some(&1), "{name}: {reads:?}");
    }
}

/// r01's two sheets name one drawing, one table and one comments part. GridCraft reads such a
/// part for each sheet that names it (once a sheet: patch 0018), and each sheet holds its own
/// copy of what the part describes.
#[test]
fn parts_used_by_two_sheets_give_each_sheet_its_objects() {
    let (wb, _) = policy::open("shared.xlsx", &support::read("reader/r01-shared-parts.xlsx")).expect("opens");
    assert_eq!(wb.sheets.len(), 2);
    let (one, two) = (&wb.sheets[0], &wb.sheets[1]);
    assert_eq!((one.tables.len(), one.charts.len(), one.shapes.len(), one.comments.len()), (1, 1, 1, 1));
    assert_eq!((two.tables.len(), two.charts.len(), two.shapes.len(), two.comments.len()), (1, 1, 1, 1));
    assert_eq!(one.tables[0].range, two.tables[0].range);
    assert_eq!(one.comments, two.comments);
    // Ids run on from the first sheet's objects to the second's.
    let ids = |s: &gridcraft_model::Sheet| (s.tables[0].id, s.charts[0].id, s.shapes[0].id);
    assert_ne!(ids(one), ids(two));
}

/// One sheet that names one 2,000-column table part 2,000 times (13 KB as a file): the part is
/// read once and the sheet holds one table (patch 0018). Unpatched, the open held 2,000 copies,
/// 1.5 GB.
#[test]
fn a_table_part_named_many_times_is_read_once() {
    use std::io::Write as _;
    const NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    let cols: String = (1..=2_000).map(|i| format!(r#"<tableColumn id="{i}" name="Column{i}"/>"#)).collect();
    let parts = r#"<tablePart r:id="rId1"/>"#.repeat(2_000);
    let files = [
        (
            "[Content_Types].xml".to_string(),
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/tables/table1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml"/></Types>"#.to_string(),
        ),
        ("_rels/.rels".to_string(), format!(r#"<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#)),
        ("xl/workbook.xml".to_string(), format!(r#"<workbook xmlns="{NS}" xmlns:r="{REL}"><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>"#)),
        (
            "xl/_rels/workbook.xml.rels".to_string(),
            format!(r#"<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#),
        ),
        (
            "xl/worksheets/sheet1.xml".to_string(),
            format!(r#"<worksheet xmlns="{NS}" xmlns:r="{REL}"><sheetData/><tableParts count="2000">{parts}</tableParts></worksheet>"#),
        ),
        (
            "xl/worksheets/_rels/sheet1.xml.rels".to_string(),
            format!(r#"<Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/table" Target="../tables/table1.xml"/></Relationships>"#),
        ),
        (
            "xl/tables/table1.xml".to_string(),
            format!(r#"<table xmlns="{NS}" id="1" name="T" displayName="T" ref="A1:BXX5"><tableColumns count="2000">{cols}</tableColumns></table>"#),
        ),
    ];
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, text) in &files {
        zip.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).expect("entry");
        zip.write_all(text.as_bytes()).expect("write");
    }
    let bytes = zip.finish().expect("zip").into_inner();
    let (wb, warnings) = policy::open("tables.xlsx", &bytes).expect("opens");
    assert_eq!(wb.sheets[0].tables.len(), 1);
    assert_eq!(wb.sheets[0].tables[0].columns.len(), 2_000);
    let codes: Vec<&str> = warnings.iter().map(|w| senko_sheets_engine::warnings::classify(w).code).collect();
    assert_eq!(codes, ["no_styles", "table_part_repeats"], "{warnings:?}");
}

#[test]
fn conditional_format_rules_hold_their_ranges_and_dxf() {
    let (wb, _) = policy::open("formats.xlsx", &support::read("reader/r02-cf-hyperlinks.xlsx")).expect("opens");
    let cfs = &wb.sheets[0].cond_formats;
    assert_eq!(cfs.len(), 4);
    // The three rules of one <conditionalFormatting> have its ranges; the fourth its own.
    assert!(cfs[0].ranges == cfs[1].ranges && cfs[1].ranges == cfs[2].ranges);
    assert_eq!(cfs[0].ranges.len(), 2);
    assert_ne!(cfs[0].ranges, cfs[3].ranges);
    // Rules 1 and 4 name dxf 0: the same style.
    let style = |r: &CfRule| match r {
        CfRule::CellIs { style, .. } | CfRule::Expression { style, .. } | CfRule::ContainsText { style, .. } => style.clone(),
        other => panic!("unexpected rule {other:?}"),
    };
    assert_eq!(style(&cfs[0].rule), style(&cfs[3].rule));
    assert_ne!(style(&cfs[0].rule), style(&cfs[1].rule));
}

#[test]
fn the_cells_of_one_hyperlink_hold_its_record() {
    let (wb, _) = policy::open("formats.xlsx", &support::read("reader/r02-cf-hyperlinks.xlsx")).expect("opens");
    let links = &wb.sheets[0].hyperlinks;
    let link = |a1: &str| links[&CellRef::parse(a1).expect("a1")].clone();
    assert!(link("B1") == link("B2") && link("B2") == link("B3"));
    assert_ne!(link("B1"), link("B6"));
}

#[test]
fn comments_and_replies_hold_their_authors_names() {
    let (wb, _) = policy::open("authors.xlsx", &support::read("reader/r05-comment-authors.xlsx")).expect("opens");
    let comments = &wb.sheets[0].comments;
    let author = |a1: &str| comments[&CellRef::parse(a1).expect("a1")].author.clone();
    // Two notes by Ana (from the <authors> list), and not Ben's.
    assert_eq!(author("A1"), author("A2"));
    assert_ne!(author("A1"), author("B1"));
    // Two threads and a reply by one person.
    let reply = comments[&CellRef::parse("C1").expect("C1")].replies[0].0.clone();
    assert!(author("C1") == author("C2") && author("C1") == reply);
    assert!(!author("C1").is_empty());
}

#[test]
fn two_pivot_tables_use_one_cache_read_once() {
    reads();
    let (wb, _) = policy::open("pivots.xlsx", &support::read("reader/r04-pivot-cache.xlsx")).expect("opens");
    assert_eq!(wb.sheets[1].pivots.len(), 2);
    // Both tables, one through its own relationship and one through the cacheId, were built
    // from one read of the cache (and one parsed cache: the patched reader can't copy it).
    assert_eq!(reads().get("xl/pivotcache/pivotcachedefinition1.xml"), Some(&1));
    assert_eq!(wb.sheets[1].pivots[0].source, wb.sheets[1].pivots[1].source);
}

/// The Normal style (the first cell format) is the default style, so a workbook's Normal
/// font is what unformatted cells use, before and after a save.
#[test]
fn the_normal_style_font_is_the_default_font() {
    for (file, face, size) in [("f12-arial-default.xlsx", "Arial", 10.0), ("f13-aptos-default.xlsx", "Aptos Narrow", 11.0)] {
        let (wb, warnings) = policy::open(file, &support::read(&format!("files/{file}"))).expect("opens");
        assert!(warnings.is_empty(), "{file}: {warnings:?}");
        let normal = &wb.styles.get(gridcraft_model::StyleId::DEFAULT).font;
        assert_eq!((normal.name.as_str(), normal.size), (face, size), "{file}");
        let header = &wb.styles.get(wb.sheets[0].style_id(CellRef::new(0, 0))).font;
        assert_eq!((header.name.as_str(), header.size, header.bold), (face, size, true), "{file}");
        let saved = gridcraft_engine::io::save_bytes(&wb, file).expect("saves");
        let (again, _) = policy::open(file, &saved).expect("reopens");
        assert_eq!(again.styles.get(gridcraft_model::StyleId::DEFAULT).font, *normal, "{file} after a save");
        assert_eq!(again.sheets[0].default_col_width, wb.sheets[0].default_col_width, "{file}");
    }
}
