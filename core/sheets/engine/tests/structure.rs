//! Small structural files (`src/shared/sheets/structure`, from `tools/make_test_files.py`): end
//! records, sheet targets, `.xls`, CSV fields and package detection. Each opens, or is refused
//! with the code and reason pinned in `structure/cases.json`.
mod support;
use senko_sheets_engine::{ErrorCode, Reason, policy};

fn text(value: impl serde::Serialize) -> String {
    serde_json::to_value(value).expect("json").as_str().unwrap_or("none").to_string()
}

fn outcome(name: &str, bytes: &[u8]) -> String {
    match policy::open(name, bytes) {
        Ok(_) => "opened".to_string(),
        Err(error) => format!("{}/{}", text(error.code), text(error.reason)),
    }
}

#[test]
fn every_structure_file_gives_its_pinned_result() {
    let cases = support::json("structure/cases.json");
    let cases = cases["cases"].as_array().expect("cases");
    let mut listed: Vec<&str> = cases.iter().map(|c| c["file"].as_str().expect("file")).collect();
    listed.sort_unstable();
    let mut present: Vec<String> = std::fs::read_dir(support::shared("structure"))
        .expect("structure/")
        .map(|e| e.expect("entry").file_name().into_string().expect("name"))
        .filter(|n| n != "cases.json")
        .collect();
    present.sort_unstable();
    assert_eq!(listed, present, "structure/cases.json must list every file in structure/");

    let mut wrong = vec![];
    for case in cases {
        let file = case["file"].as_str().expect("file");
        let want = case["expect"].as_str().expect("expect");
        let got = outcome(file, &support::read(&format!("structure/{file}")));
        if got != want {
            wrong.push(format!("{file}: got {got}, want {want}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn only_one_valid_end_record_counts() {
    // A stored zip inside a workbook doesn't count; a second record that points at the real
    // directory does, and is refused before the zip crate reads anything.
    assert_eq!(policy::check_input("embedded.xlsx", &support::read("structure/s02-stored-zip-inside.xlsx")), Ok(()));
    let two = policy::check_input("two.xlsx", &support::read("structure/s03-two-end-records.xlsx")).expect_err("two end records");
    assert_eq!((two.code, two.reason), (ErrorCode::Broken, Some(Reason::EndRecord)), "{}", two.message);
}

/// `xlsx` with each part's text passed through `edit(name, text)`.
fn edited(xlsx: &[u8], edit: impl Fn(&str, String) -> String) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).expect("zip");
    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).expect("entry");
        let name = entry.name().to_string();
        let mut body = String::new();
        std::io::Read::read_to_string(&mut entry, &mut body).expect("text");
        out.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).expect("start");
        std::io::Write::write_all(&mut out, edit(&name, body).as_bytes()).expect("write");
    }
    out.finish().expect("finish").into_inner()
}

#[test]
fn two_sheets_on_one_part_are_refused() {
    let error = policy::check_input("shared.xlsx", &support::read("structure/s04-shared-sheet-target.xlsx")).expect_err("opened");
    assert_eq!((error.code, error.reason), (ErrorCode::Broken, Some(Reason::DuplicateSheet)), "{}", error.message);
    // Two <sheet> elements with one r:id, and a second relationship that spells the target from
    // the package root: both resolve to one part the way GridCraft resolves them.
    let one = support::read("structure/s01-one-end-record.xlsx");
    let same_id = edited(&one, |name, text| {
        if name == "xl/workbook.xml" {
            text.replace("</sheets>", r#"<sheet name="Again" sheetId="2" r:id="rId1"/></sheets>"#)
        } else {
            text
        }
    });
    let absolute = edited(&one, |name, text| {
        match name {
        "xl/workbook.xml" => text.replace("</sheets>", r#"<sheet name="Again" sheetId="2" r:id="rIdX"/></sheets>"#),
        "xl/_rels/workbook.xml.rels" => text.replace(
            "</Relationships>",
            r#"<Relationship Id="rIdX" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="/xl/worksheets/../worksheets/Sheet1.xml"/></Relationships>"#,
        ),
        _ => text,
    }
    });
    let external = support::read("structure/s08-external-sheet-target.xlsx");
    for (name, bytes) in [("same-id.xlsx", same_id), ("absolute.xlsx", absolute), ("external.xlsx", external)] {
        let error = policy::check_input(name, &bytes).expect_err(name);
        assert_eq!(error.reason, Some(Reason::DuplicateSheet), "{name}: {}", error.message);
    }
    // Two sheets on two parts open.
    assert_eq!(policy::check_input("layout.xlsx", &support::read("files/f04-layout.xlsx")), Ok(()));
}

/// R5: an .xls workbook opens by its content, whatever its name, after the BIFF pre-scan; text
/// named .xls or .xlt opens as CSV, as GridCraft reads it.
#[test]
fn xls_opens_by_content_and_text_named_xls_as_csv() {
    let legacy = support::read("structure/s05-legacy.xls");
    for name in ["legacy.xls", "LEGACY.XLT", "legacy.bin"] {
        let (wb, warnings) = policy::open(name, &legacy).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(wb.sheets.len(), 2, "{name}");
        assert!(warnings[0].starts_with("Imported from an Excel 97-2003 (.xls) workbook"), "{name}: {warnings:?}");
    }
    let text = support::read("structure/s09-text-named.xls");
    for name in ["s09-text-named.xls", "EXPORT.XLT"] {
        let (wb, _) = policy::open(name, &text).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(wb.sheets[0].value(gridcraft_core::CellRef::parse("B2").expect("B2")), gridcraft_core::Value::Number(3.0), "{name}");
    }
}

#[test]
fn empty_csv_fields_are_not_cells_but_a_line_holds_at_most_16_384_fields() {
    // With the comma, s06's 104 empty fields store no cell, so it passes even a cap of 0. (A
    // semicolon or tab pass reads each line as one non-empty field.)
    let csv = support::read("structure/s06-empty-fields.csv");
    assert_eq!(policy::check_text_with_cap(&csv, b",", 0), Ok(()));
    // Stored cells still count: three of them under a cap of two.
    let error = policy::check_text_with_cap(b"a,,b\n,c\n", b",", 2).expect_err("3 cells under a cap of 2");
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::Cells)));
    // Excel's 16,384 columns: a line of 16,384 empty fields passes, and 16,385 are refused.
    assert_eq!(policy::check_input("wide.csv", ",".repeat(16_383).as_bytes()), Ok(()));
    let error = policy::check_input("wider.csv", format!("a\n{}", ",".repeat(16_384)).as_bytes()).expect_err("16,385 fields");
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::FieldsPerLine)), "{}", error.message);
}

#[test]
fn a_sparse_csv_under_the_cell_cap_opens() {
    // 80,000 rows of 15 columns with every fifth cell empty: 1,200,000 fields, 960,000 cells.
    let mut csv = String::with_capacity(2_400_000);
    for r in 0..80_000 {
        for c in 0..15 {
            if c > 0 {
                csv.push(',');
            }
            if (r * 15 + c) % 5 != 0 {
                csv.push('1');
            }
        }
        csv.push('\n');
    }
    let (wb, _) = policy::open("sparse.csv", csv.as_bytes()).expect("a sparse CSV under the cell cap opens");
    assert_eq!(wb.sheets.iter().map(|s| s.cells.len()).sum::<usize>(), 960_000);
}

#[test]
fn more_than_1_048_576_lines_are_refused() {
    let lines = "1\n".repeat(1_048_576);
    assert_eq!(policy::check_input("tall.csv", lines.as_bytes()), Ok(()));
    let error = policy::check_input("taller.csv", format!("{lines}\n").as_bytes()).expect_err("1,048,577 lines");
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::Cells)), "{}", error.message);
}

#[test]
fn a_package_is_found_by_its_first_bytes_or_its_extension() {
    let csv = support::read("structure/s07-end-record-bytes.csv");
    assert_eq!(outcome("codes.csv", &csv), "opened");
    assert_eq!(outcome("codes", &csv), "opened");
    // The same text named as a package is checked as one, and has no valid end record.
    assert_eq!(outcome("codes.xlsx", &csv), "broken/end_record");
    // A package extension with bytes before the archive stays an offset error.
    let mut prefixed = b"x".to_vec();
    prefixed.extend(support::read("structure/s01-one-end-record.xlsx"));
    for name in ["prefixed.xlsx", "prefixed.xlsm", "prefixed.xltx", "prefixed.xltm", "prefixed.ods", "prefixed.xlsb"] {
        assert_eq!(outcome(name, &prefixed), "broken/offset", "{name}");
    }
}
