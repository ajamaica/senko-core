//! `edit.fillSeries` bounds (`series.rs`): a series that would hang GridCraft's weekday walk,
//! overflow, or fill more than a column is refused as `invalid` with its reason before GridCraft
//! runs; ordinary series fill as before.
use senko_sheets_engine::viewport::ViewportRequest;
use senko_sheets_engine::{Command, ErrorCode, Reason, SheetsWorkbook};
use serde_json::{Value, json};

fn text_at(wb: &SheetsWorkbook, row: u32, col: u32) -> String {
    let v = wb.viewport(&ViewportRequest { sheet: None, row, col, rows: 1, cols: 1 }).expect("viewport");
    v["cells"][0]["text"].as_str().unwrap_or_default().to_string()
}

fn with_starts() -> SheetsWorkbook {
    let mut wb = SheetsWorkbook::create().expect("create");
    // A: a number; B: 15 March 2023; C: 26 December 9999, five days before Excel's last date.
    wb.run(1, "range.setValues", json!({"range": "A1", "values": [[1, 45000, 2958460]]})).expect("starts");
    wb
}

fn refused(wb: &mut SheetsWorkbook, params: Value) -> &'static str {
    let revision = wb.revision();
    let error = wb.run(revision, "edit.fillSeries", params.clone()).expect_err("refused");
    assert_eq!((error.code, error.reason), (ErrorCode::Invalid, Some(Reason::Series)), "{params}");
    assert_eq!(wb.revision(), revision, "nothing changed: {params}");
    error.detail.expect("a reason")
}

#[test]
fn ordinary_series_fill() {
    let mut wb = with_starts();
    wb.run(2, "edit.fillSeries", json!({"range": "A1:A5", "step": 2})).expect("linear");
    assert_eq!(text_at(&wb, 4, 0), "9");
    let revision = wb.revision();
    wb.run(revision, "edit.fillSeries", json!({"range": "B1:B6", "type": "date", "dateUnit": "weekday", "step": 2})).expect("weekdays");
    // A whole column of a linear series is allowed.
    let revision = wb.revision();
    wb.run(revision, "edit.fillSeries", json!({"range": "D1:D1048576"})).expect("a full column");
    // A stop ends a series before it overflows.
    let revision = wb.revision();
    wb.run(revision, "edit.fillSeries", json!({"range": "A1:A400", "type": "growth", "step": 1e20, "stop": 1e100}))
        .expect("growth with a stop");
}

#[test]
fn series_that_would_hang_or_overflow_are_refused() {
    let mut wb = with_starts();
    assert_eq!(refused(&mut wb, json!({"range": "A1:B1048576"})), "series_too_long");
    assert_eq!(refused(&mut wb, json!({"range": "B1:B5", "type": "date", "dateUnit": "weekday", "step": 1e20})), "series_too_long");
    // Ten lanes of weekdays that each stay in Excel's dates, but walk 5.6 million days in all.
    let revision = wb.revision();
    wb.run(revision, "range.setValues", json!({"range": "F1", "values": [vec![45000; 10]]})).expect("dates");
    let lanes = json!({"range": "F1:O400", "direction": "columns", "type": "date", "dateUnit": "weekday", "step": 1000});
    assert_eq!(refused(&mut wb, lanes), "series_too_long");
    assert_eq!(refused(&mut wb, json!({"range": "C1:C30", "type": "date", "dateUnit": "weekday"})), "series_out_of_range");
    assert_eq!(refused(&mut wb, json!({"range": "B1:B30", "type": "date", "dateUnit": "weekday", "step": -10000})), "series_out_of_range");
    assert_eq!(refused(&mut wb, json!({"range": "A1:A20", "type": "growth", "step": 1e20})), "series_out_of_range");
    assert_eq!(refused(&mut wb, json!({"range": "A1:A5", "step": 1e308})), "series_out_of_range");
    // The same in a batch: nothing of the batch is kept.
    let revision = wb.revision();
    let batch = [
        Command { id: "cell.set".into(), params: json!({"cell": "E1", "input": "x"}) },
        Command { id: "edit.fillSeries".into(), params: json!({"range": "A1:A20", "type": "growth", "step": 1e20}) },
    ];
    let error = wb.edit(revision, &batch).expect_err("batch refused");
    assert_eq!(error.detail, Some("series_out_of_range"));
    assert_eq!(text_at(&wb, 0, 4), "");
    // Without a range the selection is filled, and checked the same way.
    let revision = wb.revision();
    wb.run(revision, "selection.set", json!({"range": "A1:A20"})).expect("select");
    let revision = wb.revision();
    let error = wb.run(revision, "edit.fillSeries", json!({"type": "growth", "step": 1e20})).expect_err("selection refused");
    assert_eq!(error.detail, Some("series_out_of_range"));
}
