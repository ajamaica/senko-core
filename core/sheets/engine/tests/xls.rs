//! R5: `.xls` workbooks open after the BIFF pre-scan (`policy::xls`, spec §5.2 rule 3). The files
//! are small and crafted by `tools/make_test_files.py`: `structure/s05-legacy.xls` (an ordinary
//! workbook, 5.6 KB), `hostile/h29-xls-shared-formula-copies.xls` (84 KB),
//! `hostile/h30-xls-formula-decoding.xls` (37 KB), `hostile/h31-xls-record-walk.xls` (77 KB) and
//! `hostile/h32-xls-many-books.xls` (10 KB). The limits are tried on them by lowering each cap,
//! never by generating a large input.
mod support;
use gridcraft_core::CellRef;
use senko_sheets_engine::policy::xls::{Counts, Limits, MAX_DECODED_BYTES, scan_stream};
use senko_sheets_engine::{ErrorCode, Reason, SheetsWorkbook, policy};

fn stream(rel: &str) -> Vec<u8> {
    gridcraft_xlsx::xls_workbook_stream(&support::read(rel)).expect("a compound file").expect("a Workbook stream")
}

fn unlimited() -> Limits {
    Limits { formula_units: u64::MAX, decoded_bytes: u64::MAX, cells: u64::MAX, text_bytes: u64::MAX, records: u64::MAX }
}

/// The scan's charge covers what GridCraft keeps: every formula's text as GridCraft prints it,
/// plus the overhead, is at most the units the scan counted.
#[test]
fn an_ordinary_xls_opens_and_its_charge_covers_what_gridcraft_keeps() {
    let (wb, warnings) = policy::open("s05-legacy.xls", &support::read("structure/s05-legacy.xls")).expect("opens");
    assert!(warnings[0].starts_with("Imported from an Excel 97-2003 (.xls) workbook"), "{warnings:?}");
    let formula = |sheet: usize, a1: &str| {
        wb.sheets[sheet].cells.get(CellRef::parse(a1).expect("cell")).and_then(|c| c.formula.as_ref()).map(|f| f.text.to_string())
    };
    assert_eq!(formula(0, "B4").as_deref(), Some("SUM($B$2:$B$3)"));
    assert_eq!((formula(0, "C2").as_deref(), formula(0, "C3").as_deref()), (Some("B2*Rate"), Some("B3*Rate")));
    assert_eq!(formula(1, "A1").as_deref(), Some("Data!$B$4"));
    let kept: u64 = wb
        .sheets
        .iter()
        .flat_map(|s| s.cells.iter().filter_map(|(_, c)| c.formula.as_ref().map(|f| f.text.chars().count() as u64 + 8)))
        .sum::<u64>()
        + wb.names.iter().map(|n| n.formula.chars().count() as u64 + 8).sum::<u64>();
    let counts = scan_stream(&stream("structure/s05-legacy.xls"), &Limits::default()).expect("passes");
    assert!(kept <= counts.formula_units, "kept {kept} > charged {}", counts.formula_units);
    assert!(counts.formula_units <= 2 * kept, "charged {} for {kept}: too loose", counts.formula_units);
    // Twelve stored cells: eight values and three formulas on Data, one formula on Summary.
    assert_eq!(counts.cells, 12);
    assert!(counts.decoded_bytes > 0 && counts.text_bytes > 0, "{counts:?}");
    // And through the editor: values show, and saving as .xlsx works.
    let mut book = SheetsWorkbook::open("s05-legacy.xls", &support::read("structure/s05-legacy.xls")).expect("opens");
    let view =
        book.viewport(&senko_sheets_engine::viewport::ViewportRequest { sheet: Some(0), row: 0, col: 0, rows: 4, cols: 3 }).expect("view");
    let text =
        |r: u32, c: u32| view["cells"].as_array().expect("cells").iter().find(|x| x["r"] == r && x["c"] == c).map(|x| x["text"].clone());
    assert_eq!((text(3, 1), text(1, 2), text(2, 2)), (Some("8".into()), Some("4.5".into()), Some("7.5".into())));
    // Saved as .xlsx: the open's warnings, then that Senko can't write .xls. A CSV doesn't say so.
    let saved = book.save_as("xlsx").expect("saves");
    assert!(saved.bytes.starts_with(b"PK\x03\x04"));
    let codes: Vec<&str> = saved.warnings.iter().map(|w| w.code).collect();
    assert_eq!((codes.first(), codes.last()), (Some(&"xls_import"), Some(&"xls_saved_as_xlsx")), "{codes:?}");
    assert!(book.save_as("csv").expect("csv").warnings.iter().all(|w| w.code != "xls_saved_as_xlsx"));
}

/// h29, the 1.6 GB shape: refused as `limit`/`formulas` before GridCraft reads anything. With
/// the caps lifted, the scan charges every one of the 2,501 copies the master's characters.
#[test]
fn shared_formula_copies_are_charged_per_follower() {
    let file = support::read("hostile/h29-xls-shared-formula-copies.xls");
    let started = std::time::Instant::now();
    let error = policy::check_input("h29.xls", &file).expect_err("refused");
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::Formulas)), "{}", error.message);
    assert!(started.elapsed().as_secs_f64() < 2.0, "the refusal is cheap: {:?}", started.elapsed());
    let all = scan_stream(&stream("hostile/h29-xls-shared-formula-copies.xls"), &unlimited()).expect("counts");
    // 2,501 copies, each at least the 7,964 characters GridCraft prints, at most the 8,192 it keeps.
    assert!(all.formula_units >= 2_501 * (7_964 + 8) && all.formula_units <= 2_501 * (8_192 + 8), "{all:?}");
    assert_eq!(all.decoded_bytes, 2_501 * 3_996);
}

/// h30: the master prints as `1`, so its copies keep almost nothing, but each decodes 16,379
/// token bytes. The decoding cap refuses it; the formula units alone wouldn't.
#[test]
fn decoding_work_is_bounded_too() {
    let error = policy::check_input("h30.xls", &support::read("hostile/h30-xls-formula-decoding.xls")).expect_err("refused");
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::Formulas)));
    let all = scan_stream(&stream("hostile/h30-xls-formula-decoding.xls"), &unlimited()).expect("counts");
    assert_eq!(all.decoded_bytes, 601 * 16_379);
    assert!(all.decoded_bytes > MAX_DECODED_BYTES && all.formula_units < 20_000, "{all:?}");
    let units_only = Limits { decoded_bytes: u64::MAX, ..Limits::default() };
    assert!(scan_stream(&stream("hostile/h30-xls-formula-decoding.xls"), &units_only).is_ok());
}

/// Each cap trips on the ordinary workbook when lowered just under what it holds.
#[test]
fn each_cap_refuses_with_its_own_reason() {
    let s05 = stream("structure/s05-legacy.xls");
    let Counts { formula_units, decoded_bytes, cells, text_bytes, records } = scan_stream(&s05, &Limits::default()).expect("passes");
    let caps = [
        (Limits { formula_units: formula_units - 1, ..unlimited() }, Reason::Formulas),
        (Limits { decoded_bytes: decoded_bytes - 1, ..unlimited() }, Reason::Formulas),
        (Limits { cells: cells - 1, ..unlimited() }, Reason::Cells),
        (Limits { text_bytes: text_bytes - 1, ..unlimited() }, Reason::TotalSize),
        (Limits { records: records - 1, ..unlimited() }, Reason::Records),
    ];
    for (limits, reason) in caps {
        let error = scan_stream(&s05, &limits).expect_err("over");
        assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(reason)), "{limits:?}");
    }
    // A stream the scan can't follow is refused as damaged, never passed on: here cut inside the
    // record after the last sheet's BOF.
    let last_bof = s05.windows(4).rposition(|w| w == [0x09, 0x08, 0x10, 0x00]).expect("a sheet BOF");
    let cut = &s05[..last_bof + 20 + 10];
    let error = scan_stream(cut, &Limits::default()).expect_err("truncated");
    assert_eq!(error.code, ErrorCode::Unreadable);
}

/// h31: 256 sheets that all run on into one 16,384-record tail. Walking each would read about 4.2
/// million records from 77 KB; the one record budget (twice what the stream can hold) refuses it
/// early, and cheaply.
#[test]
fn the_walk_has_one_record_budget_for_every_sheet() {
    let file = support::read("hostile/h31-xls-record-walk.xls");
    let started = std::time::Instant::now();
    let error = policy::check_input("h31.xls", &file).expect_err("refused");
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::Records)), "{}", error.message);
    assert!(started.elapsed().as_secs_f64() < 1.0, "refused quickly: {:?}", started.elapsed());
    // The stream's own bound applies whatever the limits: twice the records 77 KB can hold.
    let tail = stream("hostile/h31-xls-record-walk.xls");
    let error = scan_stream(&tail, &unlimited()).expect_err("refused with the caps lifted too");
    assert_eq!(error.reason, Some(Reason::Records));
    // An ordinary workbook walks each record once, well inside the bound.
    let s05 = stream("structure/s05-legacy.xls");
    let counts = scan_stream(&s05, &Limits::default()).expect("passes");
    assert!(counts.records <= s05.len() as u64 / 4, "{counts:?}");
}

/// h32: one more external workbook (SupBook) than the pre-scan allows.
#[test]
fn external_workbooks_are_capped() {
    let error = policy::check_input("h32.xls", &support::read("hostile/h32-xls-many-books.xls")).expect_err("refused");
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::Records)), "{}", error.message);
}
