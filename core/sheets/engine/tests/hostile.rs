//! Hostile inputs made for R1 (`src/shared/sheets/hostile`, from `tools/make_test_files.py`):
//! each is refused with the code and the reason pinned in `hostile/cases.json`, before or by
//! GridCraft, and nothing panics. Every refusal made before GridCraft comes from `check_input`
//! alone, so it happens before GridCraft parses anything.
mod support;
use senko_sheets_engine::{ErrorCode, Reason, policy};

fn text(value: impl serde::Serialize) -> String {
    serde_json::to_value(value).expect("json").as_str().unwrap_or("none").to_string()
}

#[test]
fn every_hostile_file_is_refused_with_its_code_and_reason() {
    let cases = support::json("hostile/cases.json");
    let cases = cases["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 32);
    let mut listed: Vec<&str> = cases.iter().map(|c| c["file"].as_str().expect("file")).collect();
    listed.sort_unstable();
    let mut present: Vec<String> = std::fs::read_dir(support::shared("hostile"))
        .expect("hostile/")
        .map(|e| e.expect("entry").file_name().into_string().expect("name"))
        .filter(|n| n != "cases.json")
        .collect();
    present.sort_unstable();
    assert_eq!(listed, present, "hostile/cases.json must list every file in hostile/");

    let mut wrong = vec![];
    for case in cases {
        let file = case["file"].as_str().expect("file");
        let want = format!("{}/{}", case["error"].as_str().expect("error"), case["reason"].as_str().expect("reason"));
        let bytes = support::read(&format!("hostile/{file}"));
        let got = match policy::open(file, &bytes) {
            Ok(_) => "opened".to_string(),
            Err(error) => format!("{}/{}", text(error.code), text(error.reason)),
        };
        if got != want {
            wrong.push(format!("{file}: got {got}, want {want}"));
        }
        let by_gridcraft = matches!(case["reason"].as_str(), Some("reader" | "reader_limit"));
        let early = match policy::check_input(file, &bytes) {
            Ok(()) => "passed".to_string(),
            Err(error) => format!("{}/{}", text(error.code), text(error.reason)),
        };
        if !by_gridcraft && early != want {
            wrong.push(format!("{file}: check_input gave {early}, want {want} before GridCraft runs"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn a_csv_over_the_cell_cap_is_refused_before_parsing() {
    // 1,100 rows of 1,000 one-byte fields: 1,100,000 cells in 2.2 MB.
    let row = vec!["1"; 1_000].join(",");
    let csv = vec![row.as_str(); 1_100].join("\n");
    let error = policy::check_input("flood.csv", csv.as_bytes()).expect_err("check_input let it through");
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::Cells)), "{}", error.message);
    // A quoted delimiter is part of its field: 1,024 rows of 1,024 quoted fields that each hide a
    // semicolon are 1,048,576 cells with the semicolon, exactly the cap. Every candidate
    // delimiter is counted, so the text hides no line break: a comma pass would split on each
    // one and count more than 1,048,576 lines.
    let row = vec!["\"a;b\""; 1_024].join(";");
    let csv = vec![row.as_str(); 1_024].join("\r\n");
    assert_eq!(policy::check_input("quoted.csv", csv.as_bytes()), Ok(()));
    // A TSV has one delimiter, so quoted tabs and line breaks are part of their fields too.
    let row = vec!["\"a\t\r\nb\""; 1_024].join("\t");
    let tsv = vec![row.as_str(); 1_024].join("\n");
    assert_eq!(policy::check_input("quoted.tsv", tsv.as_bytes()), Ok(()));
    let over = format!("{tsv}\tone more");
    assert_eq!(policy::check_input("over.tsv", over.as_bytes()).map_err(|e| e.reason), Err(Some(Reason::Cells)));
}

#[test]
fn an_input_over_128_mib_is_refused_before_anything_is_read() {
    let big = vec![b'a'; policy::MAX_INPUT_BYTES + 1];
    let Err(error) = policy::open("big.csv", &big) else { panic!("opened") };
    assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::InputSize)));
}

#[test]
fn inputs_that_are_not_packages_are_held_to_the_total_cap() {
    let over = policy::MAX_TOTAL_BYTES as usize + 1;
    let mut legacy = vec![0u8; over];
    legacy[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    // A compound file, an .xls workbook or not, is held to the total before anything reads it.
    for (name, bytes) in [("one-field.csv", vec![b'a'; over]), ("legacy.doc", legacy.clone()), ("legacy.xls", legacy.clone())] {
        let error = policy::check_input(name, &bytes).expect_err(name);
        assert_eq!((error.code, error.reason), (ErrorCode::Limit, Some(Reason::TotalSize)), "{name}");
    }
    // Windows-1252 text grows when GridCraft decodes it: 0x80 is the three-byte euro sign.
    let euros = vec![0x80u8; policy::MAX_TOTAL_BYTES as usize / 3 + 1];
    let error = policy::check_input("euros.csv", &euros).expect_err("euros");
    assert_eq!(error.reason, Some(Reason::TotalSize));
}

#[test]
fn gridcraft_json_is_not_opened() {
    let error = policy::open("book.json", br#"{"sheets": []}"#).expect_err("json opened");
    assert_eq!((error.code, error.reason), (ErrorCode::Unsupported, Some(Reason::Format)));
}

#[test]
fn the_test_workbooks_pass_every_limit() {
    for case in support::json("files/cases.json")["cases"].as_array().expect("cases") {
        let file = case["file"].as_str().expect("file");
        if let Err(error) = policy::open(file, &support::read(&format!("files/{file}"))) {
            panic!("{file}: {error:?}");
        }
    }
}

#[test]
fn a_formula_at_the_length_cap_opens_on_a_16_mib_thread() {
    // GridCraft parses `1%%%…` recursively: 8,191 percent signs need 1 to 2 MiB of stack in a
    // release build (a 512 KiB thread aborts) and 8 to 16 MiB in a debug build. Whoever calls
    // GridCraft runs it on a thread with at least 16 MiB.
    let formula = format!("1{}", "%".repeat(policy::MAX_FORMULA_LENGTH as usize - 1));
    let xlsx = support::read("files/f02-formulas.xlsx");
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).expect("f02");
    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).expect("entry");
        let name = entry.name().to_string();
        let mut body = String::new();
        std::io::Read::read_to_string(&mut entry, &mut body).expect("xml");
        if name == "xl/worksheets/sheet1.xml" {
            body = body.replace("<f>A1*2</f>", &format!("<f>{formula}</f>"));
        }
        out.start_file(name, zip::write::SimpleFileOptions::default()).expect("start");
        std::io::Write::write_all(&mut out, body.as_bytes()).expect("write");
    }
    let bytes = out.finish().expect("finish").into_inner();
    let opened = std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || policy::open("long.xlsx", &bytes).map(|(wb, _)| wb.sheets.len()))
        .expect("thread")
        .join()
        .expect("no panic");
    assert_eq!(opened, Ok(1));
}
