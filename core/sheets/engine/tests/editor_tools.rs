//! GridCraft v0.20.0's commands for the editors (editing-commands.md, "Analysis, auditing,
//! outlines and Solver"): what each answers through `SheetsWorkbook::run`, the refusals the
//! editors act on by `reason`, and that none of them is open to the agent.
use senko_sheets_engine::viewport::ViewportRequest;
use senko_sheets_engine::{ErrorCode, SheetsWorkbook, agent, commands, tools};
use serde_json::{Value, json};

fn run(wb: &mut SheetsWorkbook, id: &str, params: Value) -> Value {
    let revision = wb.revision();
    wb.run(revision, id, params).unwrap_or_else(|e| panic!("{id}: {}", e.message))["result"].clone()
}

fn refused(wb: &mut SheetsWorkbook, id: &str, params: Value) -> (ErrorCode, Option<&'static str>) {
    let revision = wb.revision();
    let error = wb.run(revision, id, params).expect_err(id);
    assert_eq!(wb.revision(), revision, "{id}: a refusal changes nothing");
    (error.code, error.detail)
}

fn text_at(wb: &SheetsWorkbook, row: u32, col: u32) -> String {
    let v = wb.viewport(&ViewportRequest { sheet: None, row, col, rows: 1, cols: 1 }).expect("viewport");
    v["cells"][0]["text"].as_str().unwrap_or_default().to_string()
}

fn sales() -> SheetsWorkbook {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "range.setValues", json!({"range": "A1", "values": [["Item", "Q1", "Q2"], ["Tea", 10, 20], ["Milk", 30, 40]]}));
    wb
}

#[test]
fn quick_analysis_totals_are_formulas_beside_the_block_and_ask_before_replacing() {
    let mut wb = sales();
    let total = run(&mut wb, "analysis.addTotal", json!({"range": "A1:C3", "function": "sum"}));
    assert_eq!(total, json!({"cells": 2, "direction": "columns", "function": "sum", "output": "B4:C4"}));
    assert_eq!((text_at(&wb, 3, 1), text_at(&wb, 3, 2)), ("40".into(), "60".into()));
    assert_eq!(run(&mut wb, "cell.get", json!({"cell": "B4"}))["input"], "=SUM(B2:B3)");
    assert_eq!(refused(&mut wb, "analysis.addTotal", json!({"range": "A1:C3"})), (ErrorCode::Engine, Some(tools::WOULD_OVERWRITE)));
    run(&mut wb, "analysis.addTotal", json!({"range": "A1:C3", "function": "average", "overwrite": true}));
    assert_eq!(text_at(&wb, 3, 1), "20");
    let beside = run(&mut wb, "analysis.addTotal", json!({"range": "A1:C3", "function": "runningTotal", "direction": "columns"}));
    assert_eq!(beside["output"], "E2:F3", "a block of the same shape, one column clear of the data");
    assert_eq!(refused(&mut wb, "analysis.addTotal", json!({"range": "A1:A3"})), (ErrorCode::Engine, Some(tools::NO_NUMBERS)));
    // One undo step each.
    run(&mut wb, "edit.undo", json!({}));
    assert_eq!(text_at(&wb, 1, 4), "");
}

#[test]
fn numbers_stored_as_text_become_numbers() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "range.setValues", json!({"range": "A1", "values": [["'12"], ["'3.5"], ["'tea"]]}));
    assert_eq!(run(&mut wb, "formulas.convertToNumber", json!({"range": "A1:A3"})), json!({"converted": 2}));
    assert_eq!(run(&mut wb, "cell.get", json!({"cell": "A1"}))["input"], "12");
    assert_eq!(run(&mut wb, "formulas.convertToNumber", json!({"range": "A1:A3"})), json!({"converted": 0}));
    assert_eq!(run(&mut wb, "cell.get", json!({"cell": "A3"}))["input"], "tea");
}

#[test]
fn the_auditing_reads_follow_a_formula_and_leave_the_workbook_alone() {
    let mut wb = sales();
    for (cell, input) in [("E1", "0"), ("E2", "=1/E1"), ("E3", "=E2+B2")] {
        run(&mut wb, "cell.set", json!({"cell": cell, "input": input}));
    }
    let revision = wb.revision();
    let traced = run(&mut wb, "formulas.traceError", json!({"cell": "E3"}));
    assert_eq!(traced["error"], "#DIV/0!");
    assert_eq!(traced["source"], json!({"cell": "E2", "sheet": "Sheet1"}));
    assert_eq!(
        traced["arrows"],
        json!([
            {"from": {"range": "E1", "sheet": "Sheet1"}, "kind": "precedent", "to": {"cell": "E2", "sheet": "Sheet1"}},
            {"from": {"range": "E2", "sheet": "Sheet1"}, "kind": "error", "to": {"cell": "E3", "sheet": "Sheet1"}},
        ])
    );
    assert_eq!(run(&mut wb, "formulas.traceError", json!({"cell": "B2"}))["source"], Value::Null);
    assert_eq!(
        run(&mut wb, "formulas.tracePrecedents", json!({"cell": "E3"})),
        json!([{"range": "E2", "sheet": "Sheet1"}, {"range": "B2", "sheet": "Sheet1"}])
    );
    assert_eq!(run(&mut wb, "formulas.traceDependents", json!({"cell": "E1"})), json!([{"cell": "E2", "sheet": "Sheet1"}]));
    assert_eq!(run(&mut wb, "formulas.selectPrecedents", json!({"cell": "E3", "all": true}))["selection"], "B2,E1,E2");
    assert_eq!(run(&mut wb, "formulas.selectDependents", json!({"cell": "E1"})), json!({"active": "E2", "selection": "E2"}));
    assert_eq!(refused(&mut wb, "formulas.selectDependents", json!({"cell": "A1"})), (ErrorCode::Engine, Some(tools::NO_CELLS)));
    assert_eq!(refused(&mut wb, "formulas.selectPrecedents", json!({"cell": "A1"})), (ErrorCode::Engine, Some(tools::NO_CELLS)));
    assert_eq!(run(&mut wb, "formulas.removeArrows", json!({})), Value::Null);
    assert_eq!(wb.revision(), revision, "reads and selections leave the revision");
}

#[test]
fn a_list_validation_gives_its_entries_and_searches_them() {
    let mut wb = sales();
    run(&mut wb, "data.validation", json!({"range": "E1", "type": "list", "formula1": "Red,Green,Dark Red"}));
    run(&mut wb, "data.validation", json!({"range": "E2", "type": "list", "formula1": "=$A$2:$A$3"}));
    assert_eq!(
        run(&mut wb, "data.validationList", json!({"cell": "E1"})),
        json!({"items": ["Red", "Green", "Dark Red"], "truncated": false})
    );
    assert_eq!(run(&mut wb, "data.validationList", json!({"cell": "E1", "search": "re"}))["items"], json!(["Red", "Dark Red"]));
    assert_eq!(run(&mut wb, "data.validationList", json!({"cell": "E2"}))["items"], json!(["Tea", "Milk"]));
    assert_eq!(refused(&mut wb, "data.validationList", json!({"cell": "E3"})), (ErrorCode::Engine, Some(tools::NO_LIST)));
}

#[test]
fn outline_levels_hide_and_show_groups_and_the_layout_names_the_outline() {
    let mut wb = sales();
    assert!(wb.layout(&Default::default()).expect("layout").get("outline").is_none());
    run(&mut wb, "data.group", json!({"rows": "2:3"}));
    run(&mut wb, "data.group", json!({"rows": "2:2"}));
    run(&mut wb, "data.group", json!({"cols": "B:C"}));
    let layout = wb.layout(&Default::default()).expect("layout");
    assert_eq!(layout["outline"], json!({"rows": 2, "cols": 1, "summaryBelow": true, "summaryRight": true}));
    run(&mut wb, "data.showLevels", json!({"rows": 1}));
    let hidden = wb.layout(&Default::default()).expect("layout")["rowHeights"].clone();
    assert_eq!(hidden, json!([[1, 2, 15.0, true]]), "level 1 hides every grouped row");
    run(&mut wb, "data.showLevels", json!({"rows": 3, "cols": 1}));
    let layout = wb.layout(&Default::default()).expect("layout");
    assert_eq!(layout["rowHeights"], json!([]));
    assert_eq!(layout["colWidths"], json!([[1, 2, 48.0, true]]));
    assert_eq!(run(&mut wb, "data.outlineSettings", json!({"summaryBelow": false})), json!({"summaryBelow": false, "summaryRight": true}));
    assert_eq!(wb.layout(&Default::default()).expect("layout")["outline"]["summaryBelow"], false);
    assert_eq!(refused(&mut wb, "data.showLevels", json!({})).0, ErrorCode::Engine);
}

#[test]
fn a_moved_range_asks_before_replacing_data() {
    let mut wb = sales();
    assert_eq!(run(&mut wb, "range.move", json!({"range": "B2:C3", "to": "E2"})), json!({"pasted": "E2:F3"}));
    assert_eq!((text_at(&wb, 1, 1), text_at(&wb, 1, 4)), (String::new(), "10".into()));
    assert_eq!(refused(&mut wb, "range.move", json!({"range": "E2:F3", "to": "A1"})), (ErrorCode::Engine, Some(tools::WOULD_OVERWRITE)));
    run(&mut wb, "range.move", json!({"range": "E2:F3", "to": "A1", "overwrite": true}));
    assert_eq!(text_at(&wb, 0, 0), "10");
    assert_eq!(run(&mut wb, "edit.undo", json!({}))["undone"], "Drag and Drop");
    assert_eq!(text_at(&wb, 0, 0), "Item");
}

#[test]
fn a_chart_takes_a_new_values_block() {
    let mut wb = sales();
    let chart = run(&mut wb, "insert.chart", json!({"range": "A1:C3", "type": "column"}))["chart"].clone();
    assert_eq!(
        run(&mut wb, "chart.setValuesRange", json!({"chart": chart, "range": "B2:B3"})),
        json!({"chart": chart, "values": "Sheet1!B2:B3"})
    );
    assert_eq!(wb.layout(&Default::default()).expect("layout")["charts"][0]["series"], 1);
    assert_eq!(refused(&mut wb, "chart.setValuesRange", json!({"chart": chart, "range": "nowhere"})).0, ErrorCode::Engine);
}

#[test]
fn a_solver_model_is_saved_to_cells_reset_and_loaded_back() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "range.setValues", json!({"range": "A1", "values": [[1], [1]]}));
    run(&mut wb, "cell.set", json!({"cell": "A3", "input": "=3*A1+2*A2"}));
    run(&mut wb, "cell.set", json!({"cell": "A4", "input": "=A1+A2"}));
    let model =
        json!({"objective": "A3", "goal": "max", "variables": "A1:A2", "constraints": ["A4 <= 10", "A1 <= 6"], "method": "simplex"});
    let solved = run(&mut wb, "data.solver", model);
    assert_eq!((solved["status"].clone(), solved["objective"].clone()), (json!("optimal"), json!(26.0)));
    assert_eq!(solved["values"], json!({"A1": 6.0, "A2": 4.0}));
    assert_eq!(run(&mut wb, "data.solverSaveModel", json!({"to": "C1"})), json!({"range": "C1:C5"}));
    assert_eq!(refused(&mut wb, "data.solverSaveModel", json!({"to": "C1"})), (ErrorCode::Engine, Some(tools::WOULD_OVERWRITE)));
    run(&mut wb, "data.solverSaveModel", json!({"to": "C1", "overwrite": true}));
    assert_eq!(run(&mut wb, "data.solverReset", json!({}))["masked"], false);
    assert_eq!(run(&mut wb, "data.solver", json!({}))["model"], Value::Null, "the sheet's model is gone");
    let loaded = run(&mut wb, "data.solverLoadModel", json!({"from": "C1"}))["model"].clone();
    assert_eq!(loaded["constraints"], json!(["A4 <= 10", "A1 <= 6"]));
    assert_eq!(
        (loaded["objective"].clone(), loaded["variables"].clone(), loaded["method"].clone()),
        (json!("A3"), json!("A1:A2"), json!("simplex"))
    );
    assert_eq!(run(&mut wb, "data.solver", json!({}))["model"], loaded);
    let report = run(&mut wb, "data.solverReport", json!({"reports": ["answer"]}));
    assert_eq!(report["sheets"], json!(["Answer Report 1"]));
}

#[test]
fn show_details_lists_the_records_behind_a_value_on_a_new_sheet() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "range.setValues", json!({"range": "A1", "values": [["Region", "Sales"], ["North", 10], ["South", 20], ["North", 5]]}));
    let params = json!({"source": "A1:B4", "destination": "Sheet1!D1", "name": "Sales", "rows": ["Region"], "values": ["Sales"]});
    run(&mut wb, "insert.pivotTable", params);
    assert_eq!(run(&mut wb, "pivot.options", json!({"pivot": "Sales"})), json!({"enableShowDetails": true}));
    run(&mut wb, "pivot.options", json!({"pivot": "Sales", "enableShowDetails": false}));
    assert_eq!(refused(&mut wb, "pivot.showDetails", json!({"cell": "E2"})), (ErrorCode::Engine, Some("details_off")));
    run(&mut wb, "pivot.options", json!({"pivot": "Sales", "enableShowDetails": true}));
    assert_eq!(refused(&mut wb, "pivot.showDetails", json!({"cell": "A1"})), (ErrorCode::Engine, Some("no_value_cell")));
    assert_eq!(run(&mut wb, "pivot.showDetails", json!({"cell": "E2"})), json!({"records": 2, "sheet": "Sheet2"}));
    let sheets = wb.inspect().expect("inspect");
    assert_eq!(sheets["sheets"][0]["name"], "Sheet2", "the records go on a new sheet before the report's");
}

#[test]
fn the_new_editor_commands_are_open_to_the_editors_only() {
    let wb = SheetsWorkbook::create().expect("create");
    let listed = wb.commands().expect("commands");
    let ids: Vec<&str> = listed.as_array().expect("list").iter().filter_map(|c| c["id"].as_str()).collect();
    for id in [
        "analysis.addTotal",
        "analysis.addSparklines",
        "formulas.convertToNumber",
        "formulas.traceError",
        "formulas.selectPrecedents",
        "formulas.selectDependents",
        "data.validationList",
        "data.showLevels",
        "data.outlineSettings",
        "range.move",
        "chart.setValuesRange",
        "data.solverSaveModel",
        "data.solverLoadModel",
        "data.solverReset",
        "data.solverReport",
        "pivot.showDetails",
        "pivot.options",
        "selection.nextCorner",
    ] {
        assert!(ids.contains(&id), "{id} is in SS_COMMANDS");
        assert!(commands::blocked_reason(id).is_none(), "{id} is not blocked");
        assert!(!agent::EDITING_COMMANDS.contains(&id) && !agent::RICH_COMMANDS.contains(&id), "{id} is not on the agent's list");
    }
}
