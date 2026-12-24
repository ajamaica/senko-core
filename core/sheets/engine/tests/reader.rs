//! Senko's GridCraft reader patches (`src/shared/core/patches/gridcraft`) change how much work the
//! reader does, not what it gives: the model, the values, the warnings and the saved bytes of
//! every file below are pinned in `reader/cases.json`. These tests compile against GridCraft with
//! or without the patches. The pins come only from the unpatched reader: prepare it with
//! `sh deps/prepare_gridcraft_patched.sh --unpatched` (which still applies the patches that only
//! publish an item for Senko to call, `patches/gridcraft/api-only.txt`), then run this test with
//! `SENKO_WRITE_READER_PINS=1`. The patches' own mechanisms are tested in `reader_patches.rs`.
mod reader_inputs;
mod support;
use gridcraft_core::{CellRef, RangeRef, Value};
use gridcraft_model::{CfRule, Workbook};
use reader_inputs::*;
use senko_sheets_engine::policy;

fn cell(wb: &Workbook, sheet: usize, a1: &str) -> Value {
    wb.sheets[sheet].value(CellRef::parse(a1).expect("a1"))
}

fn range(a1: &str) -> RangeRef {
    RangeRef::parse(a1).expect("range")
}

#[test]
fn two_sheets_that_use_one_drawing_table_and_comments_part_see_the_same_content() {
    let (wb, _) = policy::open("shared.xlsx", &support::read("reader/r01-shared-parts.xlsx")).expect("opens");
    assert_eq!(wb.sheets.len(), 2);
    for (i, sheet) in wb.sheets.iter().enumerate() {
        assert_eq!((sheet.tables.len(), sheet.charts.len(), sheet.shapes.len(), sheet.comments.len()), (1, 1, 1, 1), "{}", sheet.name);
        assert_eq!((sheet.tables[0].name.as_str(), sheet.tables[0].range), ("Stock", range("A1:B3")));
        assert_eq!(sheet.charts[0].series[0].values, "One!$B$2:$B$3");
        assert_eq!(sheet.shapes[0].text, "Counted on Monday");
        let note = &sheet.comments[&CellRef::parse("B2").expect("B2")];
        assert_eq!((&*note.author, note.text.as_str()), ("Ana", "Recount after delivery"));
        // Object ids in reading order: the chart, the text box, then the table, sheet by sheet.
        let base = 1 + 3 * i as u32;
        assert_eq!((sheet.charts[0].id, sheet.shapes[0].id, sheet.tables[0].id), (base, base + 1, base + 2), "{}", sheet.name);
    }
    // Apart from the name, the sheet's own ids and the object ids, the two sheets are the same.
    let mut two = wb.sheets[1].as_ref().clone();
    two.name = wb.sheets[0].name.clone();
    assert_ne!((two.uid, two.file_id), (wb.sheets[0].uid, wb.sheets[0].file_id));
    (two.uid, two.file_id) = (wb.sheets[0].uid, wb.sheets[0].file_id);
    two.tables[0].id = wb.sheets[0].tables[0].id;
    two.charts[0].id = wb.sheets[0].charts[0].id;
    two.shapes[0].id = wb.sheets[0].shapes[0].id;
    // The chart part GridCraft keeps for a save is filed under its chart's id.
    let mut kept = two.preserved.as_deref().cloned().expect("the kept chart part");
    assert_eq!((kept.charts.len(), kept.charts[0].id), (1, two.charts[0].id + 3));
    kept.charts[0].id = two.charts[0].id;
    two.preserved = Some(std::sync::Arc::new(kept));
    assert_eq!(&two, wb.sheets[0].as_ref());
}

#[test]
fn two_sheets_on_one_worksheet_part_read_as_two_reads_would() {
    for (file, bytes) in [("s04", support::read("structure/s04-shared-sheet-target.xlsx")), ("r01 on one part", r01_one_sheet_part())] {
        let (wb, report) = gridcraft_xlsx::read_xlsx(&bytes).expect(file);
        assert_eq!(wb.sheets.len(), 2, "{file}");
        assert!(report.warnings.is_empty(), "{file}: {:?}", report.warnings);
        assert_eq!(cell(&wb, 0, "A1"), cell(&wb, 1, "A1"), "{file}");
    }
    // The second sheet numbers its objects after the first, as a second read would.
    let (wb, _) = gridcraft_xlsx::read_xlsx(&r01_one_sheet_part()).expect("r01");
    let ids = |s: usize| (wb.sheets[s].charts[0].id, wb.sheets[s].shapes[0].id, wb.sheets[s].tables[0].id);
    assert_eq!((ids(0), ids(1)), ((1, 2, 3), (4, 5, 6)));
    assert_eq!((wb.sheets[0].name.as_str(), wb.sheets[1].name.as_str()), ("One", "Two"));
    // And it gives the warnings a second read would, with its own name.
    let (_, report) = gridcraft_xlsx::read_xlsx(&r01_one_sheet_part_with_warnings()).expect("r01 with warnings");
    let past = |name: &str| format!("sheet \"{name}\": 1 cells or rows outside the 1,048,576 × 16,384 grid were dropped");
    let rule = || "conditional format type \"futureKind\" is not supported".to_string();
    assert_eq!(report.warnings, [past("One"), rule(), past("Two")]);
    // Only the sheet's own name changes in a repeated warning, not a word equal to it.
    let (_, report) = gridcraft_xlsx::read_xlsx(&r01_sheet_named_like_a_warning_word()).expect("r01 named futureKind");
    assert_eq!(report.warnings, [past("futureKind"), rule(), past("Two")]);
}

#[test]
fn conditional_formats_and_hyperlinks_round_trip_unchanged() {
    let (wb, _) = policy::open("formats.xlsx", &support::read("reader/r02-cf-hyperlinks.xlsx")).expect("opens");
    let sheet = &wb.sheets[0];
    let cfs = &sheet.cond_formats;
    assert_eq!(cfs.len(), 4);
    for cf in &cfs[..3] {
        assert_eq!(&cf.ranges[..], &[range("A1:A6"), range("C1:C6")]);
    }
    assert_eq!(&cfs[3].ranges[..], &[range("B1:B6")]);
    let style = |r: &CfRule| match r {
        CfRule::CellIs { style, .. } | CfRule::Expression { style, .. } | CfRule::ContainsText { style, .. } => style.clone(),
        other => panic!("unexpected rule {other:?}"),
    };
    assert_eq!(style(&cfs[0].rule), style(&cfs[3].rule));
    assert!(style(&cfs[0].rule).font.bold && style(&cfs[1].rule).font.italic);
    assert!(matches!(cfs[2].rule, CfRule::ColorScale { .. }));
    let links = &sheet.hyperlinks;
    assert_eq!(links.len(), 4);
    for a1 in ["B1", "B2", "B3"] {
        let link = &links[&CellRef::parse(a1).expect("a1")];
        assert_eq!((&*link.target, link.tooltip.as_deref()), ("https://example.com/help", Some("Senko help")), "{a1}");
    }
    assert_eq!(&*links[&CellRef::parse("B6").expect("B6")].target, "Data!A6");

    let saved = gridcraft_engine::io::save_bytes(&wb, "formats.xlsx").expect("saves");
    let (again, _) = policy::open("formats.xlsx", &saved).expect("reopens");
    assert_eq!(again.sheets[0].cond_formats, sheet.cond_formats);
    assert_eq!(again.sheets[0].hyperlinks, sheet.hyperlinks);
}

#[test]
fn array_formulas_and_plain_cells_evaluate_as_before() {
    let (mut wb, _) = policy::open("arrays.xlsx", &support::read("reader/r03-array-formulas.xlsx")).expect("opens");
    // Cached values inside an array range (other than its anchor) are dropped for the formula to
    // fill; cells outside every range keep theirs.
    for a1 in ["B2", "B3", "G2", "F3", "G3"] {
        assert_eq!(cell(&wb, 0, a1), Value::Empty, "{a1}");
    }
    for (a1, n) in [("A2", 2.0), ("D1", 7.0), ("E2", 5.0), ("E3", 6.0), ("B1", 2.0), ("F2", 2.0)] {
        assert_eq!(cell(&wb, 0, a1), Value::Number(n), "{a1}");
    }
    gridcraft_calc::Calc::new().recalc_all(&mut wb);
    let want = [
        ("B1", 2.0),
        ("B2", 4.0),
        ("B3", 6.0),
        ("C1", 12.0),
        ("F2", 2.0),
        ("G2", 20.0),
        ("F3", 3.0),
        ("G3", 30.0),
        ("H2", 55.0),
        ("B4", 8.0),
        ("G4", 31.0),
        ("D1", 7.0),
        ("E3", 6.0),
    ];
    for (a1, n) in want {
        assert_eq!(cell(&wb, 0, a1), Value::Number(n), "{a1}");
    }
}

#[test]
fn two_pivot_tables_on_one_cache_read_as_before() {
    let (wb, warnings) = policy::open("pivots.xlsx", &support::read("reader/r04-pivot-cache.xlsx")).expect("opens");
    assert!(warnings.is_empty(), "{warnings:?}");
    let pivots = &wb.sheets[1].pivots;
    assert_eq!(
        pivots.iter().map(|p| (p.id, p.name.as_str(), p.source.as_str())).collect::<Vec<_>>(),
        [(1, "ByRegion", "Data!$A$1:$B$3"), (2, "NorthOnly", "Data!$A$1:$B$3")]
    );
    for p in pivots {
        assert_eq!(p.rows.iter().map(|f| f.source_col.as_str()).collect::<Vec<_>>(), ["Region"], "{}", p.name);
    }
    // The second table's hidden item is named from the cache's labels.
    assert!(pivots[0].filters.is_empty());
    assert_eq!(pivots[1].filters[0].selected.as_deref(), Some(&["North".to_string()][..]));
}

#[test]
fn notes_and_threads_keep_their_authors() {
    let (wb, warnings) = policy::open("authors.xlsx", &support::read("reader/r05-comment-authors.xlsx")).expect("opens");
    assert!(warnings.is_empty(), "{warnings:?}");
    let note = |a1: &str| wb.sheets[0].comments[&CellRef::parse(a1).expect("a1")].clone();
    let by = |a1: &str| (note(a1).author.to_string(), note(a1).text, note(a1).threaded);
    assert_eq!(by("A1"), ("Ana".into(), "First count".into(), false));
    assert_eq!(by("A2"), ("Ana".into(), "Second count".into(), false));
    assert_eq!(by("B1"), ("Ben".into(), "Price checked".into(), false));
    assert_eq!(by("C1"), ("Ana Ruiz".into(), "Is this total right?".into(), true));
    assert_eq!(by("C2"), ("Ana Ruiz".into(), "Add the October rows.".into(), true));
    let replies: Vec<(String, String)> = note("C1").replies.iter().map(|(a, t)| (a.to_string(), t.clone())).collect();
    assert_eq!(replies, [("Ana Ruiz".to_string(), "Yes, recounted.".to_string())]);
}

#[test]
fn csv_fields_are_read_as_before() {
    // Empty, quoted-empty and trailing fields store no cell; a last line without a line break
    // and a line of only delimiters still count as rows.
    let (wb, _) = policy::open("fields.csv", FIELDS_CSV.as_bytes()).expect("opens");
    let cells: Vec<(String, Value)> = wb.sheets[0].cells.iter().map(|(at, c)| (at.a1(), c.value.clone())).collect();
    let text = |s: &str| Value::Text(s.into());
    assert_eq!(
        cells,
        vec![
            ("A1".into(), text("a")),
            ("D1".into(), text("b")),
            ("A3".into(), text("x,y")),
            ("C3".into(), Value::Number(3.0)),
            ("A5".into(), text("last")),
        ]
    );
    // GridCraft drops fields past column 16,384 (Senko refuses such a line before GridCraft).
    let mut wide = "1,".repeat(16_384);
    wide.push_str("2,3\nend");
    let wb = gridcraft_xlsx::read_csv(wide.as_bytes(), &gridcraft_xlsx::CsvOptions { delimiter: b',', ..Default::default() }).expect("csv");
    let sheet = &wb.sheets[0];
    assert_eq!(sheet.cells.len(), 16_385);
    assert_eq!(sheet.value(CellRef::new(0, 16_383)), Value::Number(1.0));
    assert_eq!(sheet.value(CellRef::new(1, 0)), text("end"));
}

/// FNV-1a, 64 bits: a stable fingerprint of bytes for the pins.
fn fingerprint(bytes: &[u8]) -> String {
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}")
}

/// Files whose Normal font isn't GridCraft's default (Calibri 11). Patch 0010 reads them
/// differently on purpose (it keeps that font as the default style), so the unpatched reader
/// can't pin them; `reader_patches.rs` tests what 0012 reads.
pub const NORMAL_FONT_FILES: [&str; 2] = ["f12-arial-default.xlsx", "f13-aptos-default.xlsx"];

/// Every pinned file: its name and how it is read (Senko's open path, or GridCraft's reader for
/// the shapes Senko refuses).
fn pinned_inputs() -> Vec<(String, Vec<u8>, bool)> {
    let mut inputs = vec![];
    for folder in ["reader", "files"] {
        let mut names: Vec<String> = std::fs::read_dir(support::shared(folder))
            .expect(folder)
            .map(|e| e.expect("entry").file_name().into_string().expect("name"))
            .filter(|n| n != "cases.json" && !NORMAL_FONT_FILES.contains(&n.as_str()))
            .collect();
        names.sort_unstable();
        for name in names {
            let bytes = support::read(&format!("{folder}/{name}"));
            inputs.push((format!("{folder}/{name}"), bytes, true));
        }
    }
    inputs.push(("structure/s04-shared-sheet-target.xlsx".into(), support::read("structure/s04-shared-sheet-target.xlsx"), false));
    inputs.push(("reader/r01-shared-parts.xlsx with one sheet part".into(), r01_one_sheet_part(), false));
    inputs.push(("reader/r01-shared-parts.xlsx with one sheet part and warnings".into(), r01_one_sheet_part_with_warnings(), false));
    inputs.push(("reader/r01-shared-parts.xlsx with a sheet named futureKind".into(), r01_sheet_named_like_a_warning_word(), false));
    inputs.push(("fields.csv".into(), FIELDS_CSV.as_bytes().to_vec(), true));
    inputs
}

fn pins() -> serde_json::Value {
    let mut cases = vec![];
    for (name, bytes, senko) in pinned_inputs() {
        let file = name.split(' ').next().expect("file name").rsplit('/').next().expect("base name").to_string();
        let (wb, warnings) = if senko {
            policy::open(&file, &bytes).unwrap_or_else(|e| panic!("{name}: {e:?}"))
        } else {
            let (wb, report) = gridcraft_xlsx::read_xlsx(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
            (wb, report.warnings)
        };
        let model = serde_json::to_vec(&wb).expect("model json");
        let saved = gridcraft_engine::io::save_bytes(&wb, &file).unwrap_or_else(|e| panic!("{name}: {e}"));
        cases.push(serde_json::json!({
            "file": name,
            "model": fingerprint(&model),
            "saved": fingerprint(&saved),
            "warnings": warnings,
        }));
    }
    serde_json::json!({ "gridcraft": senko_sheets_engine::GRIDCRAFT_REV, "cases": cases })
}

#[test]
fn every_pinned_file_reads_and_saves_as_unpatched_gridcraft_does() {
    let got = pins();
    let path = support::shared("reader/cases.json");
    if std::env::var_os("SENKO_WRITE_READER_PINS").is_some() {
        // Only the unpatched reader may write the pins: the stamp of the tree cargo built from
        // must say `unpatched` (prepare_gridcraft_patched.sh --unpatched).
        let stamp = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../../deps/.cache/gridcraft-patched.stamp");
        let mode = std::fs::read_to_string(&stamp).unwrap_or_default();
        assert_eq!(
            mode.lines().next(),
            Some("unpatched"),
            "SENKO_WRITE_READER_PINS needs GridCraft without the patches: run `sh deps/prepare_gridcraft_patched.sh --unpatched` first"
        );
        std::fs::write(&path, serde_json::to_string_pretty(&got).expect("json") + "\n").expect("write pins");
        return;
    }
    let want = support::json("reader/cases.json");
    assert_eq!(want["gridcraft"], got["gridcraft"], "the pins were written for another GridCraft commit");
    let (want, got) = (want["cases"].as_array().expect("cases"), got["cases"].as_array().expect("cases"));
    let wrong: Vec<String> = want.iter().zip(got).filter(|(w, g)| w != g).map(|(w, g)| format!("want {w}\n got {g}")).collect();
    assert_eq!(want.len(), got.len(), "pinned files");
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
