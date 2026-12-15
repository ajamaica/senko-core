//! The workbooks made for R1 (`src/shared/sheets/files`): each opens with the sheets, cells,
//! merges, frozen panes, names and macros `files/cases.json` lists; then an edit is saved, the
//! saved bytes are reopened, and everything (plus the edit) is still there.
mod support;
use senko_sheets_engine::SheetsWorkbook;
use senko_sheets_engine::viewport::ViewportRequest;
use serde_json::{Value, json};

/// Everything the case can check, read from an open workbook.
fn facts(wb: &SheetsWorkbook, case: &Value) -> Value {
    let book = wb.workbook().expect("workbook");
    let sheets: Vec<Value> = book
        .sheets
        .iter()
        .map(|s| {
            let state = match s.visibility {
                gridcraft_model::Visibility::Visible => "visible",
                gridcraft_model::Visibility::Hidden => "hidden",
                gridcraft_model::Visibility::VeryHidden => "veryHidden",
            };
            json!({"name": s.name, "state": state})
        })
        .collect();
    let mut cells = serde_json::Map::new();
    for key in case["cells"].as_object().into_iter().flatten().map(|(k, _)| k.clone()) {
        let (sheet, a1) = key.rsplit_once('!').expect("Sheet!A1");
        let index = book.sheets.iter().position(|s| s.name == sheet).expect("sheet");
        let at = gridcraft_core::CellRef::parse(a1).expect("cell");
        let view = wb.viewport(&ViewportRequest { sheet: Some(index), row: at.row, col: at.col, rows: 1, cols: 1 }).expect("viewport");
        let mut cell = json!({"text": view["cells"][0]["text"]});
        for extra in ["formula", "color"] {
            if !view["cells"][0][extra].is_null() {
                cell[extra] = view["cells"][0][extra].clone();
            }
        }
        cells.insert(key, cell);
    }
    let mut out = json!({"sheets": sheets, "cells": cells, "vba": book.vba_project.is_some()});
    if case.get("merges").is_some() {
        out["merges"] = json!(
            book.sheets
                .iter()
                .filter(|s| !s.merges.is_empty())
                .map(|s| (s.name.clone(), json!(s.merges.iter().map(|m| m.a1()).collect::<Vec<_>>())))
                .collect::<serde_json::Map<_, _>>()
        );
    }
    if case.get("frozen").is_some() {
        out["frozen"] = json!(
            book.sheets
                .iter()
                .filter_map(|s| s.freeze.map(|(r, c)| (s.name.clone(), json!({"rows": r, "cols": c}))))
                .collect::<serde_json::Map<_, _>>()
        );
    }
    if case.get("names").is_some() {
        out["names"] =
            json!(book.names.iter().map(|n| json!({"name": n.name, "scope": n.scope, "formula": n.formula})).collect::<Vec<_>>());
    }
    out
}

fn expected(case: &Value) -> Value {
    let mut out = json!({"sheets": case["sheets"], "cells": case["cells"], "vba": case.get("vba").cloned().unwrap_or(json!(false))});
    for key in ["merges", "frozen", "names"] {
        if let Some(v) = case.get(key) {
            out[key] = v.clone();
        }
    }
    out
}

#[test]
fn every_file_opens_edits_saves_and_reopens() {
    let all = support::json("files/cases.json");
    let cases = all["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 13);
    for case in cases {
        let file = case["file"].as_str().expect("file");
        let mut wb = SheetsWorkbook::open(file, &support::read(&format!("files/{file}"))).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        let mut want = expected(case);
        assert_eq!(facts(&wb, case), want, "{file} as opened");
        let first = wb.workbook().expect("wb").sheets[0].name.clone();
        wb.run(1, "cell.set", json!({"sheet": first, "cell": "Z99", "input": "kept"})).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        assert_eq!(wb.revision(), 2, "{file}");
        let format = if case.get("vba") == Some(&json!(true)) { "xlsm" } else { "xlsx" };
        // A save runs Senko's open checks on its own bytes; a refusal (`limit`/`save_check`)
        // fails here with its reason.
        let saved = wb.save_as(format).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        // The open warnings come back first (spec §5.6). Each file is saved in a format that keeps
        // all it holds (macros go to xlsm, and xlsx keeps every sheet), so nothing is added.
        let opened = wb.warnings().to_vec();
        let codes: Vec<&str> = opened.iter().map(|w| w.code).collect();
        assert_eq!(codes, if format == "xlsm" { vec!["macros_kept"] } else { Vec::new() }, "{file} open warnings");
        assert_eq!(saved.warnings, opened, "{file} save warnings");
        let reopened = SheetsWorkbook::open(&format!("saved.{format}"), &saved.bytes).unwrap_or_else(|e| panic!("{file} reopened: {e:?}"));
        assert_eq!((reopened.revision(), reopened.warnings()), (1, &opened[..]), "{file} reopened");
        want["cells"][format!("{first}!Z99")] = json!({"text": "kept"});
        let mut edited = case.clone();
        edited["cells"][format!("{first}!Z99")] = json!({});
        assert_eq!(facts(&reopened, &edited), want, "{file} after save and reopen");
    }
}
