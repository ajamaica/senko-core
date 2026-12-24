//! `SheetsWorkbook::agent` (`SS_AGENT`, src/shared/sheets/agent.md): the outline, the capped
//! read, the edit allowlist and the change summary, plus the commit results and kept revisions
//! the agent's edits rely on.
mod support;
use senko_sheets_engine::agent::{self, KEPT_REVISIONS, MAX_CELL_CHARS, MAX_READ_BYTES, MAX_READ_CELLS};
use senko_sheets_engine::{Command, ErrorCode, SheetLocale, SheetsWorkbook};
use serde_json::{Value, json};

fn open(rel: &str) -> SheetsWorkbook {
    let name = rel.rsplit('/').next().expect("name");
    SheetsWorkbook::open(name, &support::read(rel)).expect(rel)
}

fn ask(wb: &SheetsWorkbook, request: Value) -> Value {
    wb.agent(&request).unwrap_or_else(|e| panic!("{request}: {e:?}"))
}

fn cmd(id: &str, params: Value) -> Command {
    Command { id: id.into(), params }
}

/// Runs one command at the current revision.
fn run(wb: &mut SheetsWorkbook, id: &str, params: Value) -> Value {
    let revision = wb.revision();
    wb.run(revision, id, params).unwrap_or_else(|e| panic!("{id}: {e:?}"))
}

fn lines(markdown: &Value) -> Vec<String> {
    markdown.as_str().expect("markdown").lines().map(str::to_string).collect()
}

#[test]
fn the_outline_lists_sheets_names_and_what_a_save_would_drop() {
    let layout = ask(&open("files/f04-layout.xlsx"), json!({"op": "outline"}));
    assert_eq!(
        (layout["name"].as_str(), layout["format"].as_str(), layout["open"].as_bool()),
        (Some("f04-layout.xlsx"), Some("xlsx"), Some(false))
    );
    assert!(layout.get("revision").is_none(), "a headless session reports no revision");
    assert_eq!(layout["pending"], false);
    let editor = ask(&open("files/f04-layout.xlsx"), json!({"op": "outline", "open": true}));
    assert_eq!((editor["open"].as_bool(), editor["revision"].as_u64()), (Some(true), Some(1)));
    let sheets = layout["sheets"].as_array().expect("sheets");
    let visibility: Vec<&str> = sheets.iter().map(|s| s["visibility"].as_str().expect("visibility")).collect();
    assert_eq!(visibility, ["visible", "hidden", "veryHidden"]);
    assert!(sheets[0]["merges"].as_u64().expect("merges") >= 1, "{layout}");
    assert!(sheets[0]["used"].is_string());
    for key in ["index", "name", "rows", "cols", "frozen", "tables", "charts"] {
        assert!(sheets[0].get(key).is_some(), "{key}: {layout}");
    }
    assert_eq!(layout["dropped"], json!([]));

    let names = ask(&open("files/f06-names.xlsx"), json!({"op": "outline"}));
    let listed = names["names"].as_array().expect("names");
    assert!(!listed.is_empty(), "{names}");
    for name in listed {
        assert!(name["refersTo"].as_str().is_some_and(|r| r.starts_with('=')), "{name}");
        assert!(name.get("scope").is_some());
    }

    let unkept = ask(&open("viewer/v03-unkept-parts.xlsx"), json!({"op": "outline"}));
    assert_eq!(
        unkept["dropped"],
        json!([
            {"code": "slicers", "summary": "Slicers"},
            {"code": "timelines", "summary": "Timelines"},
            {"code": "data_model", "summary": "The data model"}
        ])
    );

    let blank = ask(&SheetsWorkbook::create().expect("create"), json!({"op": "outline"}));
    assert_eq!(blank["sheets"][0]["used"], Value::Null);
    assert_eq!((blank["sheets"][0]["rows"].as_u64(), blank["sheets"][0]["cols"].as_u64()), (Some(0), Some(0)));
    assert_eq!(blank["sheets"][0]["frozen"], Value::Null);
}

#[test]
fn a_read_is_a_markdown_table_of_display_text_in_the_session_locale() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(
        &mut wb,
        "range.setValues",
        json!({"range": "B2", "values": [["Item", "Price"], ["Tea | green", 1234.5], ["Two\nlines", "=C3*2"]]}),
    );
    run(&mut wb, "home.numberFormat", json!({"range": "C3:C4", "format": "Number"}));
    let read = ask(&wb, json!({"op": "read"}));
    assert_eq!(read["range"], "B2:C4");
    assert_eq!(read["requested"], "B2:C4");
    assert_eq!((read["rows"].as_u64(), read["cols"].as_u64(), read["truncated"].as_bool()), (Some(3), Some(2), Some(false)));
    assert_eq!(read["next"], Value::Null);
    assert_eq!(
        lines(&read["markdown"]),
        ["| | B | C |", "|---|---|---|", "| 2 | Item | Price |", "| 3 | Tea \\| green | 1234.50 |", "| 4 | Two<br>lines | 2469.00 |"]
    );
    let with = ask(&wb, json!({"op": "read", "range": "C4", "formulas": true}));
    assert_eq!(lines(&with["markdown"])[2], "| 4 | =C3*2 → 2469.00 |");
    let grid = ask(&wb, json!({"op": "read", "range": "B3:C3", "format": "grid"}));
    assert_eq!(grid["cells"], json!([["Tea | green", "1234.50"]]));
    assert!(grid.get("markdown").is_none());

    let mut german = SheetLocale::en_us();
    german.decimal_separator = ",".into();
    german.grouping_separator = ".".into();
    wb.set_locale(german).expect("locale");
    let local = ask(&wb, json!({"op": "read", "range": "C3"}));
    assert_eq!(lines(&local["markdown"])[2], "| 3 | 1234,50 |");
}

#[test]
fn an_empty_range_or_sheet_says_so() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let sheet = ask(&wb, json!({"op": "read"}));
    assert_eq!((sheet["empty"].as_bool(), &sheet["range"], &sheet["requested"]), (Some(true), &Value::Null, &Value::Null));
    assert_eq!(sheet["note"], "'Sheet1' is empty.");
    assert!(sheet.get("markdown").is_none());
    run(&mut wb, "cell.set", json!({"cell": "A1", "input": "x"}));
    let range = ask(&wb, json!({"op": "read", "range": "C3:D4"}));
    assert_eq!((range["empty"].as_bool(), &range["range"]), (Some(true), &Value::Null));
    assert_eq!(range["requested"], "C3:D4");
    assert_eq!(range["note"], "C3:D4 on 'Sheet1' is empty.");
}

#[test]
fn a_read_stops_at_the_cell_cap_and_points_to_the_rest() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "range.setValues", json!({"range": "A1", "values": [[1, "=A1*2"], [2, null]]}));
    run(&mut wb, "edit.autoFill", json!({"source": "A1:A2", "target": "A1:A1500"}));
    run(&mut wb, "edit.fillDown", json!({"range": "B1:B1500"}));
    let read = ask(&wb, json!({"op": "read", "range": "A:B"}));
    assert_eq!(read["requested"], "A:B");
    assert_eq!(read["range"], "A1:B1000");
    assert_eq!((read["truncated"].as_bool(), read["next"].as_str()), (Some(true), Some("A1001:B1500")));
    assert_eq!(MAX_READ_CELLS, 2_000);
    let markdown = lines(&read["markdown"]);
    assert_eq!((markdown.len(), markdown.last().map(String::as_str)), (1002, Some("| 1000 | 1000 | 2000 |")));
    assert!(read["note"].as_str().is_some_and(|n| n.contains("A1001:B1500")), "{}", read["note"]);
    let next = ask(&wb, json!({"op": "read", "range": "A1001:B1500"}));
    assert_eq!((next["truncated"].as_bool(), next["range"].as_str()), (Some(false), Some("A1001:B1500")));
}

#[test]
fn a_read_stops_at_the_byte_cap_and_cuts_long_texts() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "cell.set", json!({"cell": "A1", "input": "=REPT(\"x\",900)"}));
    run(&mut wb, "cell.set", json!({"cell": "B1", "input": "=REPT(\"y\",1500)"}));
    run(&mut wb, "edit.fillDown", json!({"range": "A1:B60"}));
    let read = ask(&wb, json!({"op": "read"}));
    let markdown = read["markdown"].as_str().expect("markdown");
    assert!(markdown.len() <= MAX_READ_BYTES, "{}", markdown.len());
    let rows = read["rows"].as_u64().expect("rows");
    assert!((10..60).contains(&rows), "{rows}");
    assert_eq!(read["next"], format!("A{}:B60", rows + 1));
    assert_eq!(read["clipped"], rows, "every B cell is cut");
    let cut = format!("{}…", "y".repeat(MAX_CELL_CHARS));
    assert!(markdown.contains(&format!("| {cut} |")), "cut at {MAX_CELL_CHARS} characters");

    // A row too wide for either cap: the read ends inside the first row.
    let mut wide = SheetsWorkbook::create().expect("create");
    run(&mut wide, "cell.set", json!({"cell": "A1", "input": "7"}));
    run(&mut wide, "edit.fillRight", json!({"range": "A1:CZZ1"}));
    run(&mut wide, "cell.set", json!({"cell": "A3", "input": "below"}));
    let read = ask(&wide, json!({"op": "read"}));
    assert_eq!(read["requested"], "A1:CZZ3");
    assert_eq!((read["rows"].as_u64(), read["cols"].as_u64()), (Some(1), Some(MAX_READ_CELLS)));
    assert_eq!(read["range"], "A1:BXX1");
    assert_eq!((read["next"].as_str(), read["then"].as_str()), (Some("BXY1:CZZ1"), Some("A2:CZZ3")));
    assert!(read["note"].as_str().is_some_and(|n| n.ends_with("Read BXY1:CZZ1 next, then A2:CZZ3.")), "{}", read["note"]);
    assert!(read["markdown"].as_str().expect("markdown").len() <= MAX_READ_BYTES);
}

#[test]
fn a_read_finds_sheets_by_name_index_prefix_and_defined_name() {
    let wb = open("files/f04-layout.xlsx");
    let outline = ask(&wb, json!({"op": "outline"}));
    let hidden = outline["sheets"][1]["name"].as_str().expect("name").to_string();
    let by_name = ask(&wb, json!({"op": "read", "sheet": hidden}));
    assert_eq!((by_name["sheet"].as_u64(), by_name["visibility"].as_str()), (Some(1), Some("hidden")));
    let by_index = ask(&wb, json!({"op": "read", "sheet": 1}));
    assert_eq!(by_index, by_name);
    let by_case = ask(&wb, json!({"op": "read", "sheet": hidden.to_uppercase()}));
    assert_eq!(by_case["sheet"], 1);
    let prefixed = ask(&wb, json!({"op": "read", "range": format!("'{hidden}'!A1:B2")}));
    assert_eq!(prefixed["sheet"], 1);
    let merged = ask(&wb, json!({"op": "read", "sheet": 0}));
    assert!(merged["merges"].as_array().is_some_and(|m| !m.is_empty()), "{merged}");

    for bad in [
        json!({"op": "read", "sheet": "No such sheet"}),
        json!({"op": "read", "sheet": 9}),
        json!({"op": "read", "range": "A1:"}),
        json!({"op": "read", "sheet": 0, "range": format!("'{hidden}'!A1")}),
        json!({"op": "read", "rows": 3}),
        json!({"op": "read", "format": "csv"}),
        json!({"op": "write"}),
        json!({"nop": "read"}),
        json!(["read"]),
    ] {
        let refused = wb.agent(&bad).expect_err(&bad.to_string());
        assert_eq!(refused.code, ErrorCode::Invalid, "{bad}: {}", refused.message);
    }

    let names = open("files/f06-names.xlsx");
    let outline = ask(&names, json!({"op": "outline"}));
    let range_name = outline["names"]
        .as_array()
        .expect("names")
        .iter()
        .find(|n| n["refersTo"].as_str().is_some_and(|r| r.contains('!') && r.contains('$')))
        .expect("a name of a range")["name"]
        .as_str()
        .expect("name")
        .to_string();
    let named = ask(&names, json!({"op": "read", "range": range_name}));
    assert_eq!(named["empty"], false, "{named}");
}

#[test]
fn check_edit_allows_the_editing_table_and_reads_and_refuses_the_rest_with_a_reason() {
    let wb = SheetsWorkbook::create().expect("create");
    let allowed = ask(
        &wb,
        json!({"op": "check_edit", "commands": [
            {"id": "cell.set", "params": {"cell": "A1", "input": "1"}},
            {"id": "home.bold", "params": {"range": "A1"}},
            {"id": "cell.get", "params": {"cell": "A1"}},
            {"id": "history.list"},
            {"id": "edit.paste", "params": {"at": "C1", "text": "1\t2"}}
        ]}),
    );
    assert_eq!(allowed, json!({"allowed": true, "count": 5}));

    let refused = ask(
        &wb,
        json!({"op": "check_edit", "commands": [
            {"id": "cell.set", "params": {"cell": "A1", "input": "1"}},
            {"id": "file.open", "params": {}},
            {"id": "insert.pivotTable", "params": {"source": "A1:B2"}},
            {"id": "cell.set", "params": {"cell": "A1", "path": "/etc/hosts"}},
            {"id": "no.such", "params": {}},
            {"id": "sheet.rename", "params": {"sheet": 0, "name": "a:b"}},
            {"id": "cell.set", "params": {"cell": "A1", "input": "x".repeat(32_768)}},
            {"id": "sheet.read", "params": {}},
            {"id": "edit.copy", "params": {"range": "A1"}},
            {"id": "edit.undo"},
            {"id": "edit.paste", "params": {"at": "A1"}}
        ]}),
    );
    assert_eq!(refused["allowed"], false);
    let reasons: Vec<(u64, &str, &str)> = refused["refused"]
        .as_array()
        .expect("refused")
        .iter()
        .map(|r| (r["index"].as_u64().expect("index"), r["code"].as_str().expect("code"), r["reason"].as_str().expect("reason")))
        .collect();
    assert_eq!(
        reasons,
        [
            (1, "blocked", "blocked"),
            (2, "blocked", "not_allowed"),
            (3, "blocked", "path"),
            (4, "invalid", "unknown"),
            (5, "invalid", "sheet_name"),
            (6, "limit", "text_length"),
            (7, "blocked", "not_allowed"),
            (8, "blocked", "clipboard"),
            (9, "blocked", "history"),
            (10, "blocked", "clipboard")
        ]
    );
    assert_eq!(refused["code"], "blocked");
    let message = refused["message"].as_str().expect("message");
    assert!(message.starts_with("Command 2: `file.open`"), "{message}");

    let mut deep = json!("x");
    for _ in 0..40 {
        deep = json!([deep]);
    }
    let nested = ask(&wb, json!({"op": "check_edit", "commands": [{"id": "cell.set", "params": {"input": deep}}]}));
    assert_eq!(nested["refused"][0]["reason"], "nested");

    let too_many: Vec<Value> = (0..257).map(|_| json!({"id": "cell.get"})).collect();
    for bad in [json!([]), json!({}), json!(too_many), json!([{"id": "cell.get", "extra": 1}]), json!([{"params": {}}])] {
        let refused = wb.agent(&json!({"op": "check_edit", "commands": bad})).expect_err("refused");
        assert_eq!(refused.code, ErrorCode::Invalid, "{}", refused.message);
    }
}

/// The allowlist is the command ids in editing-commands.md's tables (agent.md, "Commands an edit
/// may run"), plus GridCraft's read commands. The tables of its R5 part (charts and PivotTables,
/// for the editors only) are not in it.
#[test]
fn the_allowlist_is_the_editing_table() {
    let doc = String::from_utf8(support::read("editing-commands.md")).expect("utf-8");
    let (table, editors_only) = doc.split_once("\n# Charts and PivotTables").expect("the R5 part");
    let mut ids: Vec<String> = Vec::new();
    for line in table.lines().filter(|l| l.starts_with('|')) {
        for (i, token) in line.split('`').enumerate() {
            let is_id = i % 2 == 1
                && token.split_once('.').is_some_and(|(group, name)| {
                    !group.is_empty()
                        && group.chars().all(|c| c.is_ascii_lowercase())
                        && !name.is_empty()
                        && name.chars().all(|c| c.is_ascii_alphanumeric())
                        && !["rs", "md", "json", "xlsx", "h"].contains(&name)
                });
            if is_id && !ids.iter().any(|x| x == token) {
                ids.push(token.to_string());
            }
        }
    }
    let listed: Vec<String> = agent::EDITING_COMMANDS.iter().map(|s| s.to_string()).collect();
    assert_eq!(listed, ids);
    // The bounded reads are GridCraft read (`query`) commands.
    for id in agent::READ_COMMANDS {
        assert!(agent::allowed(id), "{id}");
        assert!(gridcraft_engine::find_command(id).is_some_and(|c| !c.journal && !c.undoable), "{id} is a read command");
    }
    for id in ["sheet.read", "document.inspect", "formulas.evaluate", "app.commands", "formulas.traceDependents", "pivot.fields"] {
        assert!(!agent::allowed(id), "{id} can answer with a whole sheet");
    }
    // Rich agent commands are all real GridCraft commands and not blocked.
    for id in agent::RICH_COMMANDS {
        assert!(agent::allowed(id), "{id}");
        assert!(gridcraft_engine::find_command(id).is_some(), "{id} exists in GridCraft");
    }
    // PivotTables stay editors-only.
    for id in ["insert.pivotTable", "pivot.addField", "pivot.delete"] {
        assert!(editors_only.contains(&format!("`{id}`")) && !agent::allowed(id), "{id}");
    }
    for (id, _, _) in agent::USER_STATE {
        assert!(listed.iter().any(|x| x == id) && !agent::allowed(id), "{id}");
    }
    for id in
        ["file.saveBytes", "automate.allScripts", "review.spelling", "formulas.evaluateFormula", "insert.pivotTable", "range.setValues"]
    {
        assert!(!agent::allowed(id), "{id}");
    }
}

#[test]
fn summarize_names_sheets_and_ranges_since_a_revision() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "home.insertSheet", json!({"name": "Old"}));
    run(&mut wb, "sheet.activate", json!({"sheet": 0}));
    let before = wb.revision();
    assert_eq!(ask(&wb, json!({"op": "summarize", "before": before})), {
        json!({"before": before, "revision": before, "pending": false, "changed": false, "sheetCount": 2, "sheets": [], "workbook": [], "summary": "Nothing changed."})
    });
    run(&mut wb, "range.setValues", json!({"range": "A1", "values": [["Month", "Sales"], ["Jan", 1200], ["Feb", 900]]}));
    run(&mut wb, "cell.set", json!({"cell": "D5", "input": "x"}));
    run(&mut wb, "home.columnWidth", json!({"cols": "B:B", "width": 100}));
    run(&mut wb, "home.insertSheet", json!({"name": "Notes"}));
    run(&mut wb, "cell.set", json!({"sheet": "Notes", "cell": "A1", "input": "hi"}));
    run(&mut wb, "home.deleteSheet", json!({"sheet": "Old"}));
    run(&mut wb, "sheet.rename", json!({"sheet": 0, "name": "Data"}));
    let summary = ask(&wb, json!({"op": "summarize", "before": before}));
    assert_eq!((summary["changed"].as_bool(), summary["revision"].as_u64()), (Some(true), Some(wb.revision())));
    assert_eq!(
        summary["sheets"],
        json!([
            {"index": 0, "name": "Data", "was": "Sheet1", "change": "edited", "ranges": ["A1:B3", "D5"], "cells": 7, "also": ["column widths"]},
            {"index": 1, "name": "Notes", "change": "added", "ranges": ["A1"], "cells": 1},
            {"name": "Old", "change": "removed"}
        ])
    );
    assert_eq!(summary["workbook"], json!(["active sheet"]));
    assert_eq!(
        summary["summary"],
        "'Sheet1' renamed to 'Data': A1:B3, D5 (7 cells), column widths. Added 'Notes': A1 (1 cell). Removed 'Old'. The active sheet changed."
    );
    assert_eq!(
        summary["preview"],
        json!({"sheet": 0, "name": "Data", "range": "A1:B3", "cells": [["Month", "Sales"], ["Jan", "1200"], ["Feb", "900"]]})
    );
}

#[test]
fn summarize_caps_ranges_and_keeps_the_last_revisions() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let first = wb.revision();
    for i in 0..30 {
        run(&mut wb, "cell.set", json!({"cell": format!("A{}", 2 * i + 1), "input": "x"}));
    }
    let summary = ask(&wb, json!({"op": "summarize", "before": first}));
    let sheet = &summary["sheets"][0];
    assert_eq!(sheet["ranges"].as_array().map(Vec::len), Some(20));
    assert_eq!((sheet["moreRanges"].as_u64(), sheet["bounds"].as_str(), sheet["cells"].as_u64()), (Some(10), Some("A1:A59"), Some(30)));
    for _ in 0..KEPT_REVISIONS {
        let input = format!("{}", wb.revision());
        run(&mut wb, "cell.set", json!({"cell": "C1", "input": input}));
    }
    let now = wb.revision();
    let oldest = now - KEPT_REVISIONS as u64;
    assert_eq!(ask(&wb, json!({"op": "summarize", "before": oldest}))["before"], oldest);
    for gone in [0, oldest - 1, now + 1] {
        let stale = wb.agent(&json!({"op": "summarize", "before": gone})).expect_err("stale");
        assert_eq!(stale.code, ErrorCode::Stale, "{gone}");
        assert_eq!(
            stale.message,
            format!(
                "Revision {gone} isn't available (this workbook is at revision {now}; Senko keeps revisions {oldest} to {now}). Read the workbook again."
            )
        );
    }
}

#[test]
fn a_prepared_edit_shows_in_the_outline_and_summary_and_its_commit_returns_the_results() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let batch = [cmd("cell.set", json!({"cell": "B2", "input": "5"})), cmd("home.insertSheet", json!({"name": "Extra"}))];
    wb.prepare_edit(1, &batch).expect("prepare");
    assert_eq!(ask(&wb, json!({"op": "outline"}))["pending"], true);
    let pending = ask(&wb, json!({"op": "summarize", "before": 1}));
    assert_eq!(
        (pending["pending"].as_bool(), pending["revision"].as_u64(), pending["changed"].as_bool()),
        (Some(true), Some(1), Some(true))
    );
    assert_eq!(pending["sheets"][0]["ranges"], json!(["B2"]));
    let committed = wb.commit_edit(1).expect("commit");
    assert_eq!(committed["revision"], 2);
    assert_eq!(committed["results"][0]["cell"], "B2");
    assert_eq!(committed["results"][1]["name"], "Extra");
    let after = ask(&wb, json!({"op": "summarize", "before": 1}));
    assert_eq!((after["pending"].as_bool(), after["revision"].as_u64()), (Some(false), Some(2)));
    assert_eq!(after["sheets"], pending["sheets"]);
    // A cancelled edit leaves nothing behind for the next commit.
    wb.prepare_edit(2, &[cmd("cell.set", json!({"cell": "C3", "input": "1"}))]).expect("prepare");
    wb.cancel_edit().expect("cancel");
    wb.prepare_edit(2, &[cmd("selection.set", json!({"range": "A1"}))]).expect("prepare");
    assert_eq!(wb.commit_edit(2).expect("commit")["results"], json!([{"active": "A1", "selection": "A1"}]));
}

/// agent.md, "How an edit runs": an `.xlsm` or `.csv` file in the editor writes `SS_SAVE_AS`'s
/// bytes of the pending edit, not the prepared `.xlsx`. A save while an edit is pending saves the
/// prepared state; a cancel then leaves the workbook as it was.
#[test]
fn a_save_while_an_edit_is_pending_saves_the_prepared_state() {
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.prepare_edit(1, &[cmd("cell.set", json!({"cell": "A1", "input": "prepared"}))]).expect("prepare");
    let csv = wb.save_as("csv").expect("save while pending");
    assert_eq!(String::from_utf8(csv.bytes).expect("utf-8").trim_end(), "prepared");
    wb.cancel_edit().expect("cancel");
    assert_eq!(String::from_utf8(wb.save_as("csv").expect("save").bytes).expect("utf-8").trim_end(), "");
}

/// The card's preview: at most 5 rows by 4 columns from the first changed range, each text at
/// most 40 characters.
#[test]
fn the_preview_fits_the_card() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "cell.set", json!({"cell": "B2", "input": "y".repeat(50)}));
    run(&mut wb, "cell.set", json!({"cell": "C2", "input": "1"}));
    run(&mut wb, "edit.fillRight", json!({"range": "C2:F2"}));
    run(&mut wb, "edit.fillDown", json!({"range": "B2:F9"}));
    let summary = ask(&wb, json!({"op": "summarize", "before": 1}));
    let preview = &summary["preview"];
    assert_eq!(preview["range"], "B2:E6");
    let cells = preview["cells"].as_array().expect("cells");
    assert_eq!(cells.len(), 5);
    assert_eq!(cells[0][0], format!("{}…", "y".repeat(39)));
    assert_eq!(cells[0][1], "1");
}

/// agent.md's `senko-sheets --help` lists every command an edit may run, and nothing else.
#[test]
fn the_help_lists_the_allowlist() {
    let doc = String::from_utf8(support::read("agent.md")).expect("utf-8");
    let start = doc.find("```text\nsenko-sheets - ").expect("the help block") + "```text\n".len();
    let help = &doc[start..start + doc[start..].find("\n```").expect("its end")];
    assert!(help.is_ascii(), "the help is ASCII");
    let mut ids: Vec<String> = Vec::new();
    for token in help.split_whitespace() {
        let Some((group, names)) = token.split_once('.') else { continue };
        if group.is_empty() || !group.chars().all(|c| c.is_ascii_lowercase()) {
            continue;
        }
        for name in names.split('|') {
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric()) && !["xlsx", "xlsm", "csv"].contains(&name) {
                ids.push(format!("{group}.{name}"));
            }
        }
    }
    let mut want: Vec<String> = agent::EDITING_COMMANDS
        .iter()
        .chain(agent::RICH_COMMANDS)
        .chain(agent::READ_COMMANDS)
        .filter(|id| agent::allowed(id))
        .map(|s| s.to_string())
        .collect();
    ids.sort();
    ids.dedup();
    want.sort();
    want.dedup();
    assert_eq!(ids, want);
}

/// An edit's results are capped, so a commit's answer always fits; big results say so.
#[test]
fn an_edits_results_are_capped() {
    let small = json!({"cell": "A1"});
    let big = json!({"text": "x".repeat(40_000)});
    let capped = agent::cap_results(vec![small.clone(), big, small.clone()]);
    assert_eq!((&capped[0], &capped[2]), (&small, &small));
    assert_eq!(capped[1], json!({"omitted": 40011}));
    let many: Vec<Value> = (0..256).map(|_| json!({"text": "y".repeat(1_000)})).collect();
    let capped = agent::cap_results(many);
    assert!(serde_json::to_string(&capped).expect("json").len() <= agent::MAX_RESULTS_BYTES + 256 * 24);
    assert!(capped.iter().any(|r| r.get("omitted").is_some()));
}

/// A text paste in a batch never pastes, or moves, the user's clipboard: with the user's cut
/// pending and the agent pasting the same text, the cut cells stay and the cut is still there.
#[test]
fn a_batch_paste_leaves_the_users_clipboard_alone() {
    let mut wb = SheetsWorkbook::create().expect("create");
    run(&mut wb, "range.setValues", json!({"range": "A1", "values": [["Tea"], ["Rice"]]}));
    let cut = run(&mut wb, "edit.cut", json!({"range": "A1:A2"}));
    let text = cut["result"]["text"].as_str().expect("cut text").to_string();
    let revision = wb.revision();
    let done = wb.edit(revision, &[cmd("edit.paste", json!({"at": "C1", "text": text}))]).expect("paste");
    assert_eq!(done["results"][0], json!({"rows": 2, "cols": 1}), "a text paste, not the internal one");
    let read = ask(&wb, json!({"op": "read", "format": "grid"}));
    assert_eq!(read["cells"], json!([["Tea", "", "Tea"], ["Rice", "", "Rice"]]), "the cut cells stayed");
    // The user's cut is still pending: their own paste moves the cells.
    let revision = wb.revision();
    assert_eq!(wb.run(revision, "edit.paste", json!({"at": "E1"})).expect("user paste")["result"]["pasted"], "E1:E2");
}

/// U-3's list as the editors build it: a macro workbook saved as `.xlsx` loses its macros.
#[test]
fn the_dropped_list_names_macros_an_xlsx_save_leaves_out() {
    let macros = support::read("files/f05-macro.xlsm");
    let as_xlsm = SheetsWorkbook::open("f05-macro.xlsm", &macros).expect("xlsm");
    assert_eq!(ask(&as_xlsm, json!({"op": "outline"}))["dropped"], json!([]));
    let as_xlsx = SheetsWorkbook::open("f05-macro.xlsx", &macros).expect("xlsx");
    assert_eq!(ask(&as_xlsx, json!({"op": "outline"}))["dropped"], json!([{"code": "macros_left_out", "summary": "Macros"}]));
}

/// A `.tsv` follows CSV's one-sheet rules (agent.md, `<file>`): its outline says `tsv`, a
/// prepared edit comes back as tab-separated text, and nothing is dropped.
#[test]
fn a_tsv_file_is_read_and_edited_like_a_csv() {
    let mut wb = SheetsWorkbook::open("data.tsv", b"Region\tSales\nNorth\t10\n").expect("tsv");
    let outline = ask(&wb, json!({"op": "outline"}));
    assert_eq!((&outline["format"], &outline["dropped"]), (&json!("tsv"), &json!([])));
    let read = ask(&wb, json!({"op": "read", "format": "grid"}));
    assert_eq!(read["cells"], json!([["Region", "Sales"], ["North", "10"]]), "{read}");
    let prepared = wb.prepare_edit(1, &[cmd("cell.set", json!({"cell": "B3", "input": "7"}))]).expect("prepare");
    assert_eq!(String::from_utf8(prepared).expect("utf-8").lines().nth(2), Some("\t7"));
}

/// Ruling: an agent edit of a workbook opened from `.xls` is refused (Senko doesn't write
/// `.xls`); `--copy` edits an `.xlsx` copy instead. `check_edit` says so whatever the batch, and
/// `SS_PREPARE_EDIT` refuses too, so no host writes prepared bytes over an `.xls`.
#[test]
fn an_xls_workbook_is_edited_only_as_an_xlsx_copy() {
    let bytes = support::read("structure/s05-legacy.xls");
    let mut wb = SheetsWorkbook::open("s05-legacy.xls", &bytes).expect("opens");
    assert_eq!(ask(&wb, json!({"op": "outline"}))["format"], "xls");
    let checked = ask(&wb, json!({"op": "check_edit", "commands": [{"id": "cell.set", "params": {"cell": "A1", "input": "1"}}]}));
    assert_eq!((&checked["allowed"], &checked["code"], &checked["reason"]), (&json!(false), &json!("blocked"), &json!("xls")));
    let error = wb.prepare_edit(1, &[cmd("cell.set", json!({"cell": "A1", "input": "1"}))]).expect_err("refused");
    assert_eq!((error.code, error.detail), (ErrorCode::Blocked, Some("xls")));
    assert_eq!(wb.revision(), 1, "nothing changed");
    // --copy: the copy is the workbook saved as .xlsx, which the agent edits as usual.
    let copy = wb.save_as("xlsx").expect("saves").bytes;
    let mut copy = SheetsWorkbook::open("s05-legacy copy.xlsx", &copy).expect("opens");
    let checked = ask(&copy, json!({"op": "check_edit", "commands": [{"id": "cell.set", "params": {"cell": "A1", "input": "1"}}]}));
    assert_eq!(checked["allowed"], true);
    copy.prepare_edit(1, &[cmd("cell.set", json!({"cell": "A1", "input": "1"}))]).expect("a copy is edited");
}

#[test]
fn rich_agent_commands_run_through_check_edit_and_edit() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let batch = [
        cmd("edit.paste", json!({"at": "A1", "text": "Category\tSales\nFood\t120\nTravel\t340\nBooks\t85"})),
        cmd("home.formatAsTable", json!({"range": "A1:B4", "name": "SalesTable", "style": "TableStyleMedium9"})),
        cmd("table.totalRow", json!({"table": "SalesTable", "on": true})),
        cmd(
            "home.conditionalFormat",
            json!({"range": "B2:B4", "type": "cellIs", "operator": "greaterThan", "value": "200", "preset": "greenFill"}),
        ),
        cmd("insert.chart", json!({"range": "A1:B4", "type": "column", "title": "Sales by Category", "at": "D2"})),
        cmd("view.freezeTopRow", json!({})),
        cmd("sheet.tabColor", json!({"color": "#0F4761"})),
        cmd("formulas.defineName", json!({"name": "TotalSales", "refersTo": "=Sheet1!$B$2:$B$4"})),
        cmd("review.newNote", json!({"cell": "B2", "text": "Verified"})),
        cmd("home.increaseIndent", json!({"range": "A2:A4"})),
    ];
    let checked = ask(
        &wb,
        json!({"op": "check_edit", "commands": batch.iter().map(|c| json!({"id": c.id, "params": c.params})).collect::<Vec<_>>()}),
    );
    assert_eq!(checked["allowed"], json!(true), "{checked}");
    let rev = wb.revision();
    let edited = wb.edit(rev, &batch).expect("rich batch executes");
    assert!(edited["revision"].as_u64().unwrap() > rev);
    let outline = ask(&wb, json!({"op": "outline"}));
    assert_eq!(outline["sheets"][0]["tables"], json!(1));
    assert_eq!(outline["sheets"][0]["charts"], json!(1));
    assert_eq!(outline["sheets"][0]["frozen"], json!({"rows": 1, "cols": 0}));
    assert!(!outline["names"].as_array().unwrap().is_empty());
}
