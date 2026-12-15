//! R5a item 6: PDF export with options (`SS_SAVE_AS` `{"format":"pdf", …}`; engine `pdf.rs`).
//! The output is checked by its header, its trailer and its page count, never its bytes.
mod support;
use senko_sheets_engine::pdf::PdfOptions;
use senko_sheets_engine::{ErrorCode, SheetsWorkbook};
use serde_json::json;

fn open(rel: &str) -> SheetsWorkbook {
    let name = rel.rsplit('/').next().expect("name");
    SheetsWorkbook::open(name, &support::read(rel)).unwrap_or_else(|e| panic!("{rel}: {e:?}"))
}

fn valid(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF-") && String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(16)..]).trim_end().ends_with("%%EOF")
}

/// The page count of a PDF, by its `/Type /Page` objects (not `/Pages`).
fn pages_in(bytes: &[u8]) -> usize {
    let text = String::from_utf8_lossy(bytes);
    text.matches("/Type /Page").count() - text.matches("/Type /Pages").count()
}

#[test]
fn a_plain_pdf_save_is_every_sheet() {
    let mut wb = open("files/f04-layout.xlsx");
    let saved = wb.save_as("pdf").expect("pdf");
    assert!(valid(&saved.bytes));
    let pages = saved.pages.expect("pages");
    assert!(pages >= 1);
    assert_eq!(pages_in(&saved.bytes), pages, "the metadata counts the file's pages");
}

#[test]
fn options_change_this_export_only() {
    let mut wb = open("files/f10-sizes.xlsx");
    let all = wb.save_as("pdf").expect("all").pages.expect("pages");
    let options = |json: serde_json::Value| -> PdfOptions { serde_json::from_value(json).expect("options") };
    let one = wb.save_pdf(&options(json!({"sheet": 0, "orientation": "landscape", "paper": "A4"}))).expect("one sheet");
    assert!(valid(&one.bytes) && one.pages.expect("pages") <= all);
    let range = wb.save_pdf(&options(json!({"sheets": "active", "range": "A1:B2", "fit": "page"}))).expect("range");
    assert_eq!(range.pages, Some(1));
    let wide = wb.save_pdf(&options(json!({"sheet": 0, "fit": "width"}))).expect("fit width");
    assert!(valid(&wide.bytes));
    // The live sheets' page setup is untouched: the preview still shows portrait pages.
    let preview = wb.run(1, "file.printPreview", json!({"sheets": "all"})).expect("preview");
    let orientations: Vec<&str> =
        preview["result"]["pageList"].as_array().expect("pages").iter().filter_map(|p| p["orientation"].as_str()).collect();
    assert!(orientations.iter().all(|o| *o == "portrait"), "{orientations:?}");
    assert_eq!(wb.revision(), 1, "an export never changes the workbook");
}

#[test]
fn bad_options_are_invalid() {
    let mut wb = open("files/f04-layout.xlsx");
    for bad in [
        json!({"sheet": 9}),
        json!({"sheets": "some"}),
        json!({"sheet": 0, "sheets": "all"}),
        json!({"sheets": "all", "range": "A1:B2"}),
        json!({"range": "nowhere"}),
        json!({"fit": "squeeze"}),
        json!({"orientation": "sideways"}),
        json!({"paper": "Napkin"}),
    ] {
        let options: PdfOptions = serde_json::from_value(bad.clone()).expect("parses");
        assert_eq!(wb.save_pdf(&options).expect_err("refused").code, ErrorCode::Invalid, "{bad}");
    }
    assert!(serde_json::from_value::<PdfOptions>(json!({"pages": 2})).is_err(), "unknown options are refused");
}

/// The page boxes of a PDF, in points (`/MediaBox [0 0 w h]`).
fn media_boxes(bytes: &[u8]) -> Vec<(f64, f64)> {
    let text = String::from_utf8_lossy(bytes);
    text.match_indices("/MediaBox [")
        .filter_map(|(at, m)| {
            let inner = &text[at + m.len()..];
            let numbers: Vec<f64> = inner[..inner.find(']')?].split_whitespace().filter_map(|n| n.parse().ok()).collect();
            (numbers.len() == 4).then(|| (numbers[2], numbers[3]))
        })
        .collect()
}

/// Review Minor 5: each option changes the PDF. Paper and orientation set the page box (Letter
/// portrait 612 x 792, A4 landscape 841.89 x 595.28, Legal 612 x 1008); a sheet 26 columns wide
/// and 600 rows long takes many pages, `fit: width` fewer (all its columns on one page wide,
/// more than one page tall), and `fit: page` fewest.
#[test]
fn paper_orientation_and_fit_change_the_pdf() {
    let options = |json: serde_json::Value| -> PdfOptions { serde_json::from_value(json).expect("options") };
    let mut wb = open("files/f10-sizes.xlsx");
    let boxes = |wb: &mut SheetsWorkbook, json| media_boxes(&wb.save_pdf(&options(json)).expect("pdf").bytes);
    assert_eq!(boxes(&mut wb, json!({"sheet": 0}))[0], (612.0, 792.0), "Letter portrait, the sheet's own setup");
    assert_eq!(boxes(&mut wb, json!({"sheet": 0, "paper": "A4", "orientation": "landscape"}))[0], (841.89, 595.28));
    assert_eq!(boxes(&mut wb, json!({"sheet": 0, "paper": "Legal"}))[0], (612.0, 1008.0));
    assert_eq!(boxes(&mut wb, json!({"sheet": 0, "orientation": "landscape"}))[0], (792.0, 612.0));

    let mut big = SheetsWorkbook::create().expect("create");
    let row: Vec<serde_json::Value> = (0..26).map(|c| json!(format!("Column {c} text"))).collect();
    big.run(1, "range.setValues", json!({"range": "A1", "values": [row]})).expect("row");
    let revision = big.revision();
    big.edit(revision, &[senko_sheets_engine::Command { id: "edit.fillDown".into(), params: json!({"range": "A1:Z600"}) }]).expect("fill");
    let pages = |wb: &mut SheetsWorkbook, json| wb.save_pdf(&options(json)).expect("pdf").pages.expect("pages");
    let plain = pages(&mut big, json!({"sheet": 0}));
    let wide = pages(&mut big, json!({"sheet": 0, "fit": "width"}));
    let whole = pages(&mut big, json!({"sheet": 0, "fit": "page"}));
    eprintln!("pages: {plain} plain, {wide} fit to width, {whole} fit to a page");
    assert!(plain > wide && wide > 1 && wide >= whole, "pages: {plain} plain, {wide} fit to width, {whole} fit to a page");
    let landscape = pages(&mut big, json!({"sheet": 0, "orientation": "landscape"}));
    assert_ne!(landscape, plain, "landscape lays the sheet out again");
}
