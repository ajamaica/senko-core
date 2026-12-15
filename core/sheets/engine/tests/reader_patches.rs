//! The mechanisms of Senko's GridCraft reader patches (`src/shared/core/patches/gridcraft`):
//! parts read once and dropped after their last use (0001), parsed values shared instead of
//! copied (0002 to 0005). The test-only `read-stats` feature of the patched gridcraft-xlsx (a
//! dev-dependency) counts reads and kept parts, and the model's `Arc`s show sharing. Behavior
//! itself is pinned in `reader.rs`; the array index (0006) and the CSV splitter (0007) have unit
//! tests in the patches.
mod reader_inputs;
mod support;
use std::collections::HashMap;
use std::sync::Arc;

use gridcraft_core::CellRef;
use gridcraft_model::CfRule;
use gridcraft_xlsx::read_stats;
use reader_inputs::*;
use senko_sheets_engine::policy;

/// What the read-stats counters saw since the last call: reads per part, parts kept for a later
/// use (per part), and parsed parts still kept when the sheets were all read.
fn stats() -> (HashMap<String, u32>, HashMap<String, u32>, usize) {
    (read_stats::take(), read_stats::take_kept(), read_stats::take_left_over())
}

#[test]
fn parts_used_by_two_sheets_are_read_once_and_dropped_after_their_last_use() {
    stats();
    policy::open("shared.xlsx", &support::read("reader/r01-shared-parts.xlsx")).expect("opens");
    let (reads, kept, left_over) = stats();
    for part in ["xl/drawings/drawing1.xml", "xl/charts/chart1.xml", "xl/tables/table1.xml", "xl/comments1.xml"] {
        assert_eq!(reads.get(part), Some(&1), "{part} is used by both sheets and read once");
    }
    // Kept once each, after the first sheet's use (the chart inside its drawing), and gone
    // after the second sheet's.
    let mut kept: Vec<(String, u32)> = kept.into_iter().collect();
    kept.sort();
    let want: Vec<(String, u32)> =
        ["xl/comments1.xml", "xl/drawings/drawing1.xml", "xl/tables/table1.xml"].iter().map(|p| (p.to_string(), 1)).collect();
    assert_eq!(kept, want);
    assert_eq!(left_over, 0);
}

#[test]
fn a_part_used_once_is_not_kept() {
    // r05 has a comments and a threaded-comments part, used once each; the other files use
    // every part they have once.
    let names = [
        "reader/r05-comment-authors.xlsx",
        "reader/r02-cf-hyperlinks.xlsx",
        "reader/r03-array-formulas.xlsx",
        "reader/r04-pivot-cache.xlsx",
        "files/f01-values.xlsx",
        "files/f02-formulas.xlsx",
        "files/f03-formats.xlsx",
        "files/f04-layout.xlsx",
        "files/f05-macro.xlsm",
        "files/f06-names.xlsx",
        "files/f07-unicode.xlsx",
    ];
    for name in names {
        stats();
        policy::open(name.rsplit('/').next().expect("name"), &support::read(name)).expect(name);
        let (reads, kept, left_over) = stats();
        assert!(kept.is_empty(), "{name}: kept {kept:?}");
        assert_eq!(left_over, 0, "{name}");
        if name.contains("r05") {
            assert_eq!((reads.get("xl/comments1.xml"), reads.get("xl/threadedcomments/threadedcomment1.xml")), (Some(&1), Some(&1)));
        }
    }
}

#[test]
fn a_worksheet_part_named_by_two_sheets_is_read_once() {
    for (file, bytes) in [("s04", support::read("structure/s04-shared-sheet-target.xlsx")), ("r01 on one part", r01_one_sheet_part())] {
        stats();
        let (wb, _) = gridcraft_xlsx::read_xlsx(&bytes).expect(file);
        let (reads, kept, left_over) = stats();
        assert_eq!(reads.get("xl/worksheets/sheet1.xml"), Some(&1), "{file}: {reads:?}");
        // The second sheet is a copy of the first: its parts aren't used again, so none is kept.
        assert!(kept.is_empty() && left_over == 0, "{file}: {kept:?}");
        assert_eq!(wb.sheets.len(), 2);
    }
}

#[test]
fn conditional_format_rules_share_their_ranges_and_dxf() {
    let (wb, _) = policy::open("formats.xlsx", &support::read("reader/r02-cf-hyperlinks.xlsx")).expect("opens");
    let cfs = &wb.sheets[0].cond_formats;
    // The three rules of one <conditionalFormatting> share its ranges.
    assert!(Arc::ptr_eq(&cfs[0].ranges, &cfs[1].ranges) && Arc::ptr_eq(&cfs[1].ranges, &cfs[2].ranges));
    assert!(!Arc::ptr_eq(&cfs[0].ranges, &cfs[3].ranges));
    // Rules 1 and 4 name dxf 0: one style.
    let style = |r: &CfRule| match r {
        CfRule::CellIs { style, .. } | CfRule::Expression { style, .. } | CfRule::ContainsText { style, .. } => style.clone(),
        other => panic!("unexpected rule {other:?}"),
    };
    assert!(Arc::ptr_eq(&style(&cfs[0].rule), &style(&cfs[3].rule)));
    assert!(!Arc::ptr_eq(&style(&cfs[0].rule), &style(&cfs[1].rule)));
}

#[test]
fn the_cells_of_one_hyperlink_share_its_record() {
    let (wb, _) = policy::open("formats.xlsx", &support::read("reader/r02-cf-hyperlinks.xlsx")).expect("opens");
    let links = &wb.sheets[0].hyperlinks;
    let link = |a1: &str| links[&CellRef::parse(a1).expect("a1")].clone();
    assert!(Arc::ptr_eq(&link("B1"), &link("B2")) && Arc::ptr_eq(&link("B2"), &link("B3")));
    assert!(!Arc::ptr_eq(&link("B1"), &link("B6")));
}

#[test]
fn comments_and_replies_share_their_authors_names() {
    // Within one sheet and one part, so this doesn't depend on parts being read once.
    let (wb, _) = policy::open("authors.xlsx", &support::read("reader/r05-comment-authors.xlsx")).expect("opens");
    let comments = &wb.sheets[0].comments;
    let author = |a1: &str| comments[&CellRef::parse(a1).expect("a1")].author.clone();
    // Two notes by Ana (from the <authors> list), and not Ben's.
    assert!(Arc::ptr_eq(&author("A1"), &author("A2")));
    assert!(!Arc::ptr_eq(&author("A1"), &author("B1")));
    // Two threads and a reply by one person.
    let reply = comments[&CellRef::parse("C1").expect("C1")].replies[0].0.clone();
    assert!(Arc::ptr_eq(&author("C1"), &author("C2")) && Arc::ptr_eq(&author("C1"), &reply));
}

#[test]
fn two_pivot_tables_use_one_parsed_cache() {
    read_stats::take_shared();
    stats();
    let (wb, _) = policy::open("pivots.xlsx", &support::read("reader/r04-pivot-cache.xlsx")).expect("opens");
    assert_eq!(wb.sheets[1].pivots.len(), 2);
    assert_eq!(stats().0.get("xl/pivotcache/pivotcachedefinition1.xml"), Some(&1));
    // Both tables, one through its own relationship and one through the cacheId, were built
    // from one parsed cache (one address), not each from a copy.
    let shared = read_stats::take_shared();
    assert_eq!(shared.len(), 2, "{shared:?}");
    assert!(shared.iter().all(|&(what, address)| what == "pivot cache" && address == shared[0].1), "{shared:?}");
}

/// 0010: the Normal style (the first cell format) is the default style, so a workbook's Normal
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
