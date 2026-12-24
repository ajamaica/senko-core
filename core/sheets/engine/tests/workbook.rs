//! The Senko wrapper: revisions, blocked commands, batches as one undo step, prepared agent
//! edits, saving without the file system, localized viewports and the post-parse cell cap.
mod support;
use senko_sheets_engine::viewport::ViewportRequest;
use senko_sheets_engine::{Command, Effect, ErrorCode, Reason, SheetLocale, SheetsWorkbook, Warning, commands, warnings, worker};
use serde_json::json;

fn cmd(id: &str, params: serde_json::Value) -> Command {
    Command { id: id.into(), params }
}

fn text_at(wb: &SheetsWorkbook, row: u32, col: u32) -> String {
    let v = wb.viewport(&ViewportRequest { sheet: None, row, col, rows: 1, cols: 1 }).expect("viewport");
    v["cells"][0]["text"].as_str().unwrap_or_default().to_string()
}

#[test]
fn run_bumps_the_revision_only_when_content_changes_and_rejects_stale_callers() {
    let mut wb = SheetsWorkbook::create().expect("create");
    assert_eq!(wb.revision(), 1);
    wb.run(1, "selection.set", json!({"range": "B2"})).expect("select");
    assert_eq!(wb.revision(), 1);
    let out = wb.run(1, "cell.set", json!({"cell": "A1", "input": "=2+3"})).expect("set");
    assert_eq!(out["revision"], 2);
    assert_eq!(text_at(&wb, 0, 0), "5");
    let stale = wb.run(1, "cell.set", json!({"cell": "A1", "input": "9"})).unwrap_err();
    assert_eq!(stale.code, ErrorCode::Stale);
    assert_eq!(text_at(&wb, 0, 0), "5");
}

#[test]
fn blocked_commands_never_reach_gridcraft() {
    let mut wb = SheetsWorkbook::create().expect("create");
    for (id, params) in [
        ("file.open", json!({"path": "/etc/hosts"})),
        ("insert.picture", json!({"path": "/etc/hosts"})),
        ("automate.runScript", json!({"name": "x"})),
        ("file.exportPdf", json!({})),
        ("formulas.evaluateFormula", json!({"cell": "A1"})),
    ] {
        assert_eq!(wb.run(1, id, params).unwrap_err().code, ErrorCode::Blocked, "{id}");
    }
    assert_eq!(wb.revision(), 1);
    let listed = wb.commands().expect("commands");
    let ids: Vec<&str> = listed.as_array().expect("list").iter().filter_map(|c| c["id"].as_str()).collect();
    assert!(ids.contains(&"cell.set"));
    assert!(!ids.contains(&"file.open") && !ids.contains(&"automate.runScript"));
}

#[test]
fn a_batch_is_all_or_nothing_and_one_undo_step() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let batch = [cmd("cell.set", json!({"cell": "A1", "input": "1"})), cmd("cell.set", json!({"cell": "A2", "input": "2"}))];
    wb.edit(1, &batch).expect("edit");
    assert_eq!(wb.revision(), 2);
    wb.run(2, "edit.undo", json!({})).expect("undo");
    assert_eq!(wb.revision(), 3);
    assert_eq!(text_at(&wb, 0, 0), "");
    assert_eq!(text_at(&wb, 1, 0), "");
    let failing = [cmd("cell.set", json!({"cell": "A1", "input": "7"})), cmd("no.such.command", json!({}))];
    let error = wb.edit(3, &failing).unwrap_err();
    assert_eq!(error.code, ErrorCode::Engine);
    assert_eq!(wb.revision(), 3);
    assert_eq!(text_at(&wb, 0, 0), "");
}

#[test]
fn a_prepared_edit_blocks_other_writes_until_kept_or_discarded() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let bytes = wb.prepare_edit(1, &[cmd("cell.set", json!({"cell": "A1", "input": "42"}))]).expect("prepare");
    assert!(bytes.starts_with(b"PK"));
    assert_eq!(wb.run(1, "cell.set", json!({"cell": "B1", "input": "1"})).unwrap_err().code, ErrorCode::Stale);
    // Preflight #12: the locale is held too while an edit waits (spec ruling 13).
    assert_eq!(wb.set_locale(SheetLocale::en_us()).unwrap_err().code, ErrorCode::Stale);
    wb.cancel_edit().expect("cancel");
    assert_eq!(text_at(&wb, 0, 0), "");
    wb.prepare_edit(1, &[cmd("cell.set", json!({"cell": "A1", "input": "42"}))]).expect("prepare again");
    assert_eq!(wb.commit_edit(1).expect("commit")["revision"], 2);
    assert_eq!(text_at(&wb, 0, 0), "42");
    let reopened = SheetsWorkbook::open("Book1.xlsx", &bytes).expect("reopen prepared bytes");
    assert_eq!(text_at(&reopened, 0, 0), "42");
}

#[test]
fn saving_never_needs_a_path_and_says_what_was_left_out() {
    let mut wb = SheetsWorkbook::open("f05-macro.xlsm", &support::read("files/f05-macro.xlsm")).expect("open");
    // Spec §5.6 (preflight #7): the open warnings come back with every save, first.
    let opened = wb.warnings().to_vec();
    assert_eq!(codes(&opened), [("macros_kept", Effect::Kept)]);
    assert_eq!(opened[0].message, "macros (VBA project) were kept but not executed");
    let xlsx = wb.save_as("xlsx").expect("xlsx");
    assert_eq!(codes(&xlsx.warnings), [("macros_kept", Effect::Kept), ("macros_left_out", Effect::Dropped)]);
    assert_eq!(xlsx.warnings[1].message, "This workbook's macros were left out. Save as .xlsm to keep them.");
    let xlsm = wb.save_as("xlsm").expect("xlsm");
    assert_eq!(xlsm.warnings, opened);
    assert!(SheetsWorkbook::open("again.xlsm", &xlsm.bytes).expect("reopen").workbook().expect("wb").vba_project.is_some());
    let pdf = wb.save_as("pdf").expect("pdf");
    assert!(pdf.bytes.starts_with(b"%PDF"));
    assert_eq!(pdf.warnings, opened);
    let mut many = SheetsWorkbook::open("f04-layout.xlsx", &support::read("files/f04-layout.xlsx")).expect("open");
    assert!(many.warnings().is_empty());
    let csv = many.save_as("csv").expect("csv");
    assert_eq!(codes(&csv.warnings), [("csv_other_sheets", Effect::Dropped)]);
    assert_eq!(many.save_as("docx").unwrap_err().code, ErrorCode::Invalid);
}

/// A CSV or TSV save warns once that the saved sheet's formulas became values, and only when that
/// sheet holds a formula; a save with more sheets also says which one was saved.
#[test]
fn a_csv_save_says_formulas_became_values() {
    let mut wb = SheetsWorkbook::create().expect("create");
    assert!(wb.save_as("csv").expect("csv").warnings.is_empty(), "no formula, one sheet: nothing to say");
    wb.edit(
        1,
        &[
            cmd("range.setValues", json!({"range": "A1", "values": [[1, "=A1*2", "=A1+1"]]})),
            cmd("home.insertSheet", json!({"name": "Notes"})),
            cmd("sheet.activate", json!({"sheet": 0})),
        ],
    )
    .expect("edit");
    for format in ["csv", "tsv"] {
        let saved = wb.save_as(format).expect(format);
        assert_eq!(
            codes(&saved.warnings),
            [("csv_other_sheets", Effect::Dropped), ("csv_formulas_as_values", Effect::Changed)],
            "{format}"
        );
        let formulas = &saved.warnings[1];
        assert_eq!(
            (formulas.message.as_str(), formulas.part.as_deref()),
            ("Formulas on the sheet 'Sheet1' were saved as their values.", Some("Sheet1"))
        );
        assert_eq!(saved.warnings[0].message, "Only the sheet 'Sheet1' was saved.");
    }
    // The other sheet has no formula: only the sheet note.
    let rev = wb.revision();
    wb.run(rev, "sheet.activate", json!({"sheet": 1})).expect("activate");
    assert_eq!(codes(&wb.save_as("csv").expect("csv").warnings), [("csv_other_sheets", Effect::Dropped)]);
    // xlsx keeps formulas and sheets.
    assert!(wb.save_as("xlsx").expect("xlsx").warnings.is_empty());
}

fn codes(warnings: &[Warning]) -> Vec<(&'static str, Effect)> {
    warnings.iter().map(|w| (w.code, w.effect)).collect()
}

#[test]
fn viewports_use_the_session_locale_and_are_bounded() {
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.edit(
        1,
        &[
            cmd("cell.set", json!({"cell": "A1", "input": "1234.5"})),
            cmd("home.numberFormat", json!({"range": "A1", "code": "#,##0.00 \"a.b\""})),
            cmd("cell.set", json!({"cell": "A2", "input": "45000"})),
            cmd("home.numberFormat", json!({"range": "A2", "code": "m/d/yyyy"})),
        ],
    )
    .expect("edit");
    assert_eq!(text_at(&wb, 0, 0), "1,234.50 a.b");
    assert_eq!(text_at(&wb, 1, 0), "3/15/2023");
    let german =
        SheetLocale::from_json(&json!({"decimalSeparator": ",", "groupingSeparator": "\u{a0}", "datePattern": "dd.MM.y"})).expect("locale");
    wb.set_locale(german).expect("locale");
    assert_eq!(text_at(&wb, 0, 0), "1\u{a0}234,50 a.b");
    assert_eq!(text_at(&wb, 1, 0), "15.03.2023");
    let huge = ViewportRequest { sheet: None, row: 0, col: 0, rows: 1_048_576, cols: 16_384 };
    assert_eq!(wb.viewport(&huge).unwrap_err().code, ErrorCode::Limit);
    let outside = ViewportRequest { sheet: None, row: 1_048_575, col: 0, rows: 2, cols: 1 };
    assert_eq!(wb.viewport(&outside).unwrap_err().code, ErrorCode::Invalid);
    let no_sheet = ViewportRequest { sheet: Some(5), row: 0, col: 0, rows: 1, cols: 1 };
    assert_eq!(wb.viewport(&no_sheet).unwrap_err().code, ErrorCode::Invalid);
    for (rows, cols) in [(0, 1), (1, 0)] {
        assert_eq!(wb.viewport(&ViewportRequest { sheet: None, row: 0, col: 0, rows, cols }).unwrap_err().code, ErrorCode::Limit);
    }
    let edge = ViewportRequest { sheet: None, row: 1_048_575, col: 16_383, rows: 1, cols: 1 };
    assert_eq!(wb.viewport(&edge).expect("last cell")["cells"], json!([]));
}

#[test]
fn viewports_report_merges_that_touch_them_and_frozen_panes() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let view = |wb: &SheetsWorkbook, row, col| wb.viewport(&ViewportRequest { sheet: Some(0), row, col, rows: 2, cols: 2 }).expect("view");
    assert_eq!((view(&wb, 0, 0)["merges"].clone(), view(&wb, 0, 0)["frozen"].clone()), (json!([]), serde_json::Value::Null));
    wb.edit(1, &[cmd("home.mergeCells", json!({"range": "B2:D4"})), cmd("view.freezePanes", json!({"cell": "C3"}))]).expect("edit");
    let at = view(&wb, 0, 0);
    assert_eq!((at["sheet"].clone(), at["name"].clone()), (json!(0), json!("Sheet1")));
    assert_eq!(at["merges"], json!(["B2:D4"]), "a merge that overlaps the rectangle");
    assert_eq!(at["frozen"], json!({"rows": 2, "cols": 2}));
    assert_eq!(view(&wb, 4, 4)["merges"], json!([]), "a merge outside it");
}

#[test]
fn every_gridcraft_command_is_classified() {
    let ids: Vec<&str> = gridcraft_engine::command_specs().iter().map(|c| c.id).collect();
    // Preflight #9: a typo in BLOCKED would leave the real command open.
    for (blocked, _) in commands::BLOCKED {
        assert!(ids.contains(blocked), "`{blocked}` in commands::BLOCKED is not a GridCraft command");
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/command-ids.txt");
    if std::env::var_os("SENKO_WRITE_COMMAND_IDS").is_some() {
        std::fs::write(&path, ids.join("\n") + "\n").expect("write");
        return;
    }
    let pinned = std::fs::read_to_string(&path).expect("command-ids.txt");
    assert_eq!(ids.join("\n") + "\n", pinned, "GridCraft's commands changed: classify new ones in src/commands.rs, then rewrite the list");
}

/// Formulas are held to 8,192 characters by GridCraft's parser (Senko patch 0010) however they
/// arrive, and command strings to Excel's 32,767-character cell limit. Operator chains are not
/// nesting: the longest chain evaluates (in a loop, patch 0010), saves and reopens. A refused
/// formula is `limit`/`formula_length` and changes nothing, never an abort.
#[test]
fn formulas_are_limited_by_length_and_long_chains_work() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let chain = |terms: usize| format!("={}1", "1+".repeat(terms - 1));
    let refused = |wb: &mut SheetsWorkbook, input: String| wb.run(1, "cell.set", json!({"cell": "A1", "input": input})).unwrap_err();
    // 100,000 terms (200,000 characters): over the cell limit, refused before GridCraft.
    let huge = refused(&mut wb, chain(100_000));
    assert_eq!((huge.code, huge.reason), (ErrorCode::Limit, Some(Reason::TextLength)));
    // Under the cell limit, over 8,192 characters: the parser refuses it, as a limit.
    let long = refused(&mut wb, chain(5_000));
    assert_eq!((long.code, long.reason), (ErrorCode::Limit, Some(Reason::FormulaLength)));
    assert!(long.message.contains("8192"), "{}", long.message);
    let name = wb.run(1, "formulas.defineName", json!({"name": "Big", "refersTo": chain(5_000)})).unwrap_err();
    assert_eq!((name.code, name.reason), (ErrorCode::Limit, Some(Reason::FormulaLength)));
    // Real nesting past 256 levels is still refused.
    let nested = refused(&mut wb, format!("={}1{}", "(".repeat(300), ")".repeat(300)));
    assert!(nested.message.contains("nested too deeply"), "{}", nested.message);
    assert_eq!(wb.revision(), 1);
    // Plain text up to the cell limit is fine.
    wb.run(1, "cell.set", json!({"cell": "C1", "input": "x".repeat(commands::MAX_TEXT_CHARS)})).expect("long text");

    // The longest `A1+A1+…` chain: 8,192 characters, 2,731 terms.
    let longest = format!("={}A1", "A1+".repeat(2_730));
    assert_eq!(longest.len() - 1, 8_192);
    wb.edit(2, &[cmd("cell.set", json!({"cell": "A1", "input": "2"})), cmd("cell.set", json!({"cell": "B1", "input": longest}))])
        .expect("set");
    assert_eq!(text_at(&wb, 0, 1), "5462");
    wb.run(3, "cell.set", json!({"cell": "A1", "input": "3"})).expect("recalculate");
    assert_eq!(text_at(&wb, 0, 1), "8193");
    let saved = wb.save_as("xlsx").expect("save");
    let reopened = SheetsWorkbook::open("chain.xlsx", &saved.bytes).expect("reopen");
    assert_eq!(text_at(&reopened, 0, 1), "8193");
    let b1 =
        reopened.workbook().expect("wb").sheets[0].cell(gridcraft_core::CellRef::new(0, 1)).expect("B1").formula.clone().expect("formula");
    assert_eq!(b1.text, longest[1..]);

    // CSV import of an over-long formula fails, and nothing changes.
    let csv = wb.run(4, "data.fromTextCsv", json!({"text": format!("a,b\n1,{}\n", chain(5_000))})).unwrap_err();
    assert_eq!((csv.code, csv.reason), (ErrorCode::Limit, Some(Reason::FormulaLength)));
    assert_eq!(wb.workbook().expect("wb").sheets.len(), 1);
    // Replace grows 200 terms into 100,000: GridCraft keeps that as text, 200,000 characters of
    // it, over the cell limit, so the Replace is undone.
    wb.run(4, "cell.set", json!({"cell": "D1", "input": chain(200)})).expect("chain");
    let grown = wb.run(5, "edit.replace", json!({"what": "1", "with": chain(500).trim_start_matches('=')})).unwrap_err();
    assert_eq!((grown.code, grown.reason), (ErrorCode::Limit, Some(Reason::TextLength)));
    let d1 = wb.viewport(&ViewportRequest { sheet: None, row: 0, col: 3, rows: 1, cols: 1 }).expect("view");
    assert_eq!((d1["cells"][0]["text"].as_str(), d1["cells"][0]["formula"].as_bool()), (Some("200"), Some(true)));

    // Dropping workbooks that hold the longest chain, from a 512 KiB thread (the iOS default for
    // secondary threads): freed on a worker.
    std::thread::Builder::new().stack_size(512 << 10).spawn(move || drop((wb, reopened))).expect("spawn").join().expect("dropped");
    // A thread from worker::spawn is a worker, so calls on it stay on it.
    let on_worker = worker::spawn(move || {
        let mut wb = SheetsWorkbook::create().expect("create");
        wb.run(1, "cell.set", json!({"cell": "A1", "input": format!("={}1{}", "ABS(".repeat(200), ")".repeat(200))})).expect("set");
        worker::is_worker()
    })
    .expect("spawn")
    .join()
    .expect("join");
    assert!(on_worker);
}

/// A 300-term sum, common in real workbooks, opens from a file and evaluates (no `#NAME?`).
#[test]
fn a_300_term_sum_from_a_file_opens_and_evaluates() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let sum = format!("={}A1", "A1+".repeat(299));
    wb.edit(1, &[cmd("cell.set", json!({"cell": "A1", "input": "3"})), cmd("cell.set", json!({"cell": "B1", "input": sum}))]).expect("set");
    let file = wb.save_as("xlsx").expect("save").bytes;
    let opened = SheetsWorkbook::open("sum.xlsx", &file).expect("open");
    assert!(opened.warnings().is_empty());
    let b1 = opened.viewport(&ViewportRequest { sheet: None, row: 0, col: 1, rows: 1, cols: 1 }).expect("view");
    assert_eq!((b1["cells"][0]["text"].as_str(), b1["cells"][0]["formula"].as_bool()), (Some("900"), Some(true)));
}

/// Excel refuses an edit that makes a formula longer than 8,192 characters; so does Senko,
/// which never saves a workbook it can't open again (spec §5.3).
#[test]
fn edits_that_would_make_a_formula_too_long_are_undone() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let too_long = |e: senko_sheets_engine::Error| (e.code, e.reason) == (ErrorCode::Limit, Some(Reason::FormulaLength));
    // `Z1` becomes `AA1` when a column is inserted before it: 8,192 characters become 10,923.
    let z = format!("={}Z1", "Z1+".repeat(2_730));
    assert_eq!(z.len() - 1, 8_192);
    wb.run(1, "cell.set", json!({"cell": "A1", "input": z})).expect("set");
    assert!(too_long(wb.run(2, "home.insertColumns", json!({"cols": "A:A"})).unwrap_err()));
    assert!(too_long(
        wb.edit(2, &[cmd("cell.set", json!({"cell": "C3", "input": "1"})), cmd("home.insertColumns", json!({"cols": "A:A"}))]).unwrap_err()
    ));
    assert_eq!(wb.revision(), 2);
    let a1 = wb.viewport(&ViewportRequest { sheet: None, row: 0, col: 0, rows: 3, cols: 3 }).expect("view");
    assert_eq!((a1["cells"].as_array().map(Vec::len), a1["cells"][0]["formula"].as_bool()), (Some(1), Some(true)));
    // A column insert that leaves the formula short enough is fine.
    wb.run(2, "cell.set", json!({"cell": "A1", "input": "=Z1+Z2"})).expect("short");
    wb.run(3, "home.insertColumns", json!({"cols": "A:A"})).expect("insert");

    // Renaming a sheet lengthens every reference to it: 8,189 characters become 27,026.
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.run(1, "home.insertSheet", json!({"name": "Sheet2"})).expect("sheet");
    let refs = format!("={}Sheet2!A1", "Sheet2!A1+".repeat(818));
    assert_eq!(refs.len() - 1, 8_189);
    wb.run(2, "cell.set", json!({"sheet": "Sheet1", "cell": "A1", "input": refs})).expect("set");
    assert!(too_long(wb.run(3, "sheet.rename", json!({"sheet": "Sheet2", "name": "A sheet with a much longer name"})).unwrap_err()));
    let names: Vec<String> = wb.workbook().expect("wb").sheets.iter().map(|s| s.name.clone()).collect();
    assert_eq!((wb.revision(), names), (3, vec!["Sheet1".to_string(), "Sheet2".to_string()]));
    wb.run(3, "sheet.rename", json!({"sheet": "Sheet2", "name": "S"})).expect("a shorter name");
    // What is kept saves and opens again.
    let saved = wb.save_as("xlsx").expect("save");
    SheetsWorkbook::open("refs.xlsx", &saved.bytes).expect("reopen");
}

/// Files spell newer functions with `_xlfn.`; the limit counts the formula as it shows, on the
/// way in (GridCraft's parser and `policy::open`) and on the way out.
#[test]
fn a_formula_at_the_limit_with_newer_functions_saves_and_reopens() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let formula = format!("={}1", "XLOOKUP(1,A1:A2,B1:B2)+".repeat(356));
    assert_eq!(formula.len() - 1, 8_189);
    wb.run(1, "cell.set", json!({"cell": "C1", "input": formula})).expect("set");
    let saved = wb.save_as("xlsx").expect("save");
    let reopened = SheetsWorkbook::open("xlookup.xlsx", &saved.bytes).expect("reopen");
    let c1 = reopened.workbook().expect("wb").sheets[0]
        .cell(gridcraft_core::CellRef::new(0, 2))
        .and_then(|c| c.formula.clone())
        .expect("formula");
    assert!(c1.expr.is_some(), "parsed, not #NAME?");
    assert_eq!(c1.text, formula[1..]);
}

/// A cell's text is held to Excel's 32,767 characters however a command makes it.
#[test]
fn cell_text_is_held_to_the_cell_limit_after_any_command() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let too_long = |e: senko_sheets_engine::Error| (e.code, e.reason) == (ErrorCode::Limit, Some(Reason::TextLength));
    let longest = |wb: &SheetsWorkbook| {
        let sheets = &wb.workbook().expect("wb").sheets;
        sheets
            .iter()
            .flat_map(|s| s.cells.iter())
            .map(|(_, c)| match &c.value {
                gridcraft_core::Value::Text(t) => t.encode_utf16().count(),
                _ => 0,
            })
            .max()
            .unwrap_or(0)
    };
    // A command's own text is refused; pasted and imported text is GridCraft's to cut at the
    // limit, as Excel cuts it.
    assert!(too_long(wb.run(1, "cell.set", json!({"cell": "A1", "input": "x".repeat(40_000)})).unwrap_err()));
    let pasted = "a,".repeat(20_000);
    wb.run(1, "edit.paste", json!({"at": "A1", "text": pasted})).expect("paste");
    assert_eq!((text_at(&wb, 0, 0).len(), longest(&wb)), (commands::MAX_TEXT_CHARS, commands::MAX_TEXT_CHARS));
    let quoted = format!("x\n\"{}\"\n", "b,".repeat(20_000));
    wb.run(2, "data.fromTextCsv", json!({"text": quoted})).expect("import");
    assert_eq!((wb.workbook().expect("wb").sheets.len(), longest(&wb)), (2, commands::MAX_TEXT_CHARS));
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.run(1, "cell.set", json!({"cell": "A1", "input": "x".repeat(20_000)})).expect("set");
    assert!(too_long(wb.run(2, "edit.replace", json!({"what": "x", "with": "xx"})).unwrap_err()));
    assert_eq!((wb.revision(), text_at(&wb, 0, 0).len()), (2, 20_000));
}

#[test]
fn window_commands_are_blocked_and_the_session_keeps_one_workbook() {
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.run(1, "cell.set", json!({"cell": "A1", "input": "kept"})).expect("set");
    for id in ["view.newWindow", "view.hideWindow", "view.unhideWindow", "window.activate"] {
        assert_eq!(wb.run(2, id, json!({})).unwrap_err().code, ErrorCode::Blocked, "{id}");
        let batch = [cmd("cell.set", json!({"cell": "A2", "input": "1"})), cmd(id, json!({}))];
        assert_eq!(wb.edit(2, &batch).unwrap_err().code, ErrorCode::Blocked, "{id}");
    }
    let windows = wb.run(2, "view.switchWindows", json!({})).expect("list");
    assert_eq!(windows["result"].as_array().map(Vec::len), Some(1));
    assert_eq!((wb.revision(), text_at(&wb, 0, 0), text_at(&wb, 1, 0)), (2, "kept".to_string(), String::new()));
    let listed = wb.commands().expect("commands");
    assert!(!listed.as_array().expect("list").iter().any(|c| c["id"] == "view.newWindow"));
}

#[test]
fn stale_writes_are_refused_for_every_write() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let set = [cmd("cell.set", json!({"cell": "A1", "input": "1"}))];
    assert_eq!(wb.edit(2, &set).unwrap_err().code, ErrorCode::Stale);
    assert_eq!(wb.prepare_edit(0, &set).unwrap_err().code, ErrorCode::Stale);
    assert!(!wb.is_pending());
    wb.prepare_edit(1, &set).expect("prepare");
    // A second prepare, another write, or a commit at another revision: stale, still pending.
    assert_eq!(wb.prepare_edit(1, &set).unwrap_err().code, ErrorCode::Stale);
    assert_eq!(wb.edit(1, &set).unwrap_err().code, ErrorCode::Stale);
    assert_eq!(wb.commit_edit(2).unwrap_err().code, ErrorCode::Stale);
    assert!(wb.is_pending());
    assert_eq!(wb.commit_edit(1).expect("commit")["revision"], 2);
    assert_eq!(wb.commit_edit(2).unwrap_err().code, ErrorCode::Invalid, "nothing left to keep");
    assert_eq!(wb.edit(1, &set).unwrap_err().code, ErrorCode::Stale);
    assert_eq!(text_at(&wb, 0, 0), "1");
}

/// A formula outside a cell is saved as GridCraft prints it, which can be longer than what was
/// sent (`1e5` is written `100000`), so that is the length that counts.
#[test]
fn formulas_outside_cells_are_measured_as_they_are_saved() {
    let mut sent = format!("={}", "1e5+".repeat(2_047));
    sent.push_str(&"1".repeat(8_193 - sent.len()));
    assert_eq!(sent.len() - 1, 8_192);
    let too_long = |e: senko_sheets_engine::Error| (e.code, e.reason) == (ErrorCode::Limit, Some(Reason::FormulaLength));
    let mut wb = SheetsWorkbook::create().expect("create");
    for (id, params) in [
        ("cell.set", json!({"cell": "A1", "input": sent})),
        ("formulas.defineName", json!({"name": "Big", "refersTo": sent})),
        ("home.conditionalFormat", json!({"range": "A1:A3", "rule": {"type": "expression", "formula": sent}})),
        ("data.validation", json!({"range": "A1", "type": "custom", "formula1": sent})),
    ] {
        assert!(too_long(wb.run(1, id, params).unwrap_err()), "{id}");
    }
    assert_eq!(wb.revision(), 1);
    // Written as sent, 8,192 characters is fine in each home, and the file opens again.
    let plain = format!("={}{}", "100000+".repeat(1_170), "1".repeat(2));
    assert_eq!(plain.len() - 1, 8_192);
    wb.edit(
        1,
        &[
            cmd("formulas.defineName", json!({"name": "Big", "refersTo": plain})),
            cmd("home.conditionalFormat", json!({"range": "A1:A3", "rule": {"type": "expression", "formula": plain}})),
            cmd("data.validation", json!({"range": "A1", "type": "custom", "formula1": plain})),
        ],
    )
    .expect("edit");
    let saved = wb.save_as("xlsx").expect("save");
    SheetsWorkbook::open("homes.xlsx", &saved.bytes).expect("reopen");
}

/// Files spell LET and LAMBDA parameters with `_xlpm.`; GridCraft's reader takes it off again,
/// so a formula at the limit keeps its text however often it is saved.
#[test]
fn let_formulas_keep_their_text_over_save_and_reopen() {
    let mut formula = String::from("=");
    while formula.len() + "LET(x,1,x+1)+".len() < 8_193 {
        formula.push_str("LET(x,1,x+1)+");
    }
    formula.push_str(&"1".repeat(8_193 - formula.len()));
    assert_eq!(formula.len() - 1, 8_192);
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.run(1, "cell.set", json!({"cell": "A1", "input": formula})).expect("set");
    for cycle in 0..3 {
        let saved = wb.save_as("xlsx").expect("save");
        wb = SheetsWorkbook::open("let.xlsx", &saved.bytes).unwrap_or_else(|e| panic!("reopen {cycle}: {e}"));
        let a1 =
            wb.workbook().expect("wb").sheets[0].cell(gridcraft_core::CellRef::new(0, 0)).and_then(|c| c.formula.clone()).expect("formula");
        assert!(a1.expr.is_some(), "parsed, not #NAME?, after save {cycle}");
        assert_eq!(a1.text, formula[1..], "after save {cycle}");
    }
}

/// A sparkline's source is saved as a formula, with the sheet's name in front when it has none.
#[test]
fn sparkline_sources_are_held_to_the_formula_limit() {
    let too_long = |e: senko_sheets_engine::Error| (e.code, e.reason) == (ErrorCode::Limit, Some(Reason::FormulaLength));
    let mut wb = SheetsWorkbook::create().expect("create");
    let source = |areas: usize| format!("{}A1:A2", "A1:A2,".repeat(areas - 1));
    assert!(too_long(wb.run(1, "insert.sparkline", json!({"range": source(1_500), "location": "B1"})).unwrap_err()));
    // 8,183 characters, written as `Sheet1!…`: 8,190.
    assert_eq!(source(1_364).len(), 8_183);
    wb.run(1, "insert.sparkline", json!({"range": source(1_364), "location": "B1"})).expect("sparkline");
    // A longer sheet name lengthens it past the limit.
    assert!(too_long(wb.run(2, "sheet.rename", json!({"sheet": "Sheet1", "name": "ALongerSheetName"})).unwrap_err()));
    assert_eq!((wb.revision(), wb.workbook().expect("wb").sheets[0].name.as_str()), (2, "Sheet1"));
    wb.run(2, "sheet.rename", json!({"sheet": "Sheet1", "name": "Sheet2"})).expect("same length");
    let saved = wb.save_as("xlsx").expect("save");
    SheetsWorkbook::open("sparkline.xlsx", &saved.bytes).expect("reopen");
}

/// A workbook whose sheet `long` holds 40,000 characters in A1 and 2 in A2. GridCraft cuts the
/// text of a CSV file at the cell limit, and keeps an `.xlsx` file's as it is.
fn long_text_file() -> Vec<u8> {
    let mut wb = gridcraft_model::Workbook::new();
    let sheet = wb.sheet_mut(0).expect("sheet");
    sheet.name = "long".into();
    sheet.set_value(gridcraft_core::CellRef::new(0, 0), gridcraft_core::Value::text("y".repeat(40_000)));
    sheet.set_value(gridcraft_core::CellRef::new(1, 0), gridcraft_core::Value::Number(2.0));
    gridcraft_xlsx::write_xlsx(&wb).expect("write")
}

/// Only the cells a command changed are checked, so text a file brought in that is over the
/// cell limit doesn't block edits next to it, or edits that move it.
#[test]
fn long_text_from_a_file_does_not_block_edits_near_it() {
    let mut wb = SheetsWorkbook::open("long.xlsx", &long_text_file()).expect("open");
    assert_eq!(text_at(&wb, 0, 0).len(), 40_000);
    let mut revision = 1;
    for (id, params) in [
        ("cell.set", json!({"cell": "B2", "input": "1"})),
        ("cell.set", json!({"cell": "C64", "input": "=B2+1"})),
        ("home.insertRows", json!({"rows": "1:1"})),
        ("cell.set", json!({"cell": "A1", "input": "above"})),
    ] {
        revision = wb.run(revision, id, params).unwrap_or_else(|e| panic!("{id}: {e}"))["revision"].as_u64().expect("revision");
    }
    assert_eq!(
        (revision, text_at(&wb, 0, 0), text_at(&wb, 1, 0).len(), text_at(&wb, 64, 2)),
        (5, "above".to_string(), 40_000, "2".to_string())
    );
    // New text over the limit is still refused.
    let pasted = wb.run(revision, "cell.set", json!({"cell": "D1", "input": "z".repeat(commands::MAX_TEXT_CHARS)})).map(|_| ());
    assert!(pasted.is_ok());
    let grown = wb.run(revision + 1, "edit.replace", json!({"what": "z", "with": "zz"})).unwrap_err();
    assert_eq!((grown.code, grown.reason), (ErrorCode::Limit, Some(Reason::TextLength)));
}

/// A changed sheet is compared with its own earlier version (by name, or the sheet it was renamed
/// from), not with whatever sheet used to sit at its position, so inserting or deleting a sheet in
/// front of long text from a file doesn't blame that text on the edit.
#[test]
fn sheets_are_compared_with_their_earlier_selves() {
    let mut wb = SheetsWorkbook::open("long.xlsx", &long_text_file()).expect("open");
    let mut revision = 1;
    for (id, params) in [
        ("home.insertSheet", json!({"before": 0})),
        ("home.deleteSheet", json!({"sheet": 0})),
        ("home.insertSheet", json!({"before": 0})),
        ("sheet.rename", json!({"sheet": "long", "name": "Renamed"})),
        ("home.deleteSheet", json!({"sheet": 0})),
    ] {
        revision = wb.run(revision, id, params).unwrap_or_else(|e| panic!("{id}: {e}"))["revision"].as_u64().expect("revision");
    }
    // In one batch: a sheet inserted in front, and the long sheet renamed behind it.
    let batch = [cmd("home.insertSheet", json!({"before": 0})), cmd("sheet.rename", json!({"sheet": "Renamed", "name": "Again"}))];
    revision = wb.edit(revision, &batch).expect("batch")["revision"].as_u64().expect("revision");
    let names: Vec<String> = wb.workbook().expect("wb").sheets.iter().map(|s| s.name.clone()).collect();
    assert_eq!((revision, names[1].as_str()), (7, "Again"));
    let long = wb.viewport(&ViewportRequest { sheet: Some(1), row: 0, col: 0, rows: 1, cols: 1 }).expect("view");
    assert_eq!(long["cells"][0]["text"].as_str().map(str::len), Some(40_000));
    // A copy of the sheet would be a second copy of the text, which is refused like any copy.
    let copied = wb.run(revision, "sheet.move", json!({"sheet": "Again", "to": 2, "copy": true})).unwrap_err();
    assert_eq!((copied.code, copied.reason, wb.revision()), (ErrorCode::Limit, Some(Reason::TextLength), 7));
}

/// Long text can move (an insert, a sort, a cut and paste) but not multiply: within one command or
/// batch, each long text may appear at most as often as it did before.
#[test]
fn long_text_from_a_file_moves_but_is_not_duplicated() {
    let mut wb = SheetsWorkbook::open("long.xlsx", &long_text_file()).expect("open");
    let copy = || cmd("edit.copy", json!({"range": "A1"}));
    let paste = |at: &str| cmd("edit.paste", json!({"at": at}));
    let clear = || cmd("cell.set", json!({"cell": "A1", "input": "x"}));
    let three = wb.edit(1, &[copy(), paste("C1"), paste("D1"), paste("E1"), clear()]).unwrap_err();
    assert_eq!(
        (three.code, three.reason, wb.revision(), text_at(&wb, 0, 2)),
        (ErrorCode::Limit, Some(Reason::TextLength), 1, String::new())
    );
    // One copy with the original overwritten is a move.
    wb.edit(1, &[copy(), paste("C1"), clear()]).expect("move");
    assert_eq!((text_at(&wb, 0, 0), text_at(&wb, 0, 2).len()), ("x".to_string(), 40_000));
    // Many different long texts, sharing a long start, all moved by one row insert.
    let prefix = "p".repeat(32_000);
    let rows: Vec<String> = (0..300).map(|i| format!("{prefix}{i:0>1000}")).collect();
    let mut file = gridcraft_model::Workbook::new();
    for (row, text) in rows.iter().enumerate() {
        file.sheet_mut(0).expect("sheet").set_value(gridcraft_core::CellRef::new(row as u32, 0), gridcraft_core::Value::text(text.clone()));
    }
    let mut many = SheetsWorkbook::open("many.xlsx", &gridcraft_xlsx::write_xlsx(&file).expect("write")).expect("open");
    many.run(1, "home.insertRows", json!({"rows": "1:1"})).expect("insert");
    assert_eq!(text_at(&many, 300, 0), rows[299]);
}

/// A `_xlpm.` typed into a LET name is saved with GridCraft's own `_xlpm.` in front of it, and
/// counts as shown when the file is opened again; it is measured that way when it is entered.
#[test]
fn a_typed_let_parameter_prefix_is_measured_as_it_is_saved() {
    let unit = "LET(_xlpm.x,1,_xlpm.x+1)+";
    let build = |chars: usize| {
        let mut f = String::from("=");
        while f.len() - 1 + unit.len() <= chars {
            f.push_str(unit);
        }
        // Padded with short numbers, which print as they are typed.
        let pad = chars + 1 - f.len();
        f.push_str(if pad.is_multiple_of(2) { "11" } else { "1" });
        f.push_str(&"+1".repeat((pad - 1) / 2));
        assert_eq!(f.len(), chars + 1);
        f
    };
    let (over, at) = (build(8_193), build(8_192));
    // What `display_chars` alone counts: well under the limit.
    assert!(gridcraft_formula::display_chars(&over) < 8_000);
    let too_long = |e: senko_sheets_engine::Error| (e.code, e.reason) == (ErrorCode::Limit, Some(Reason::FormulaLength));
    let mut wb = SheetsWorkbook::create().expect("create");
    assert!(too_long(wb.run(1, "cell.set", json!({"cell": "A1", "input": over})).unwrap_err()));
    assert!(too_long(wb.run(1, "formulas.defineName", json!({"name": "Big", "refersTo": over})).unwrap_err()));
    // At the limit as saved, it is accepted, saves, and reopens with the same text.
    wb.run(1, "cell.set", json!({"cell": "A1", "input": at})).expect("set");
    let saved = wb.save_as("xlsx").expect("save");
    let reopened = SheetsWorkbook::open("typed.xlsx", &saved.bytes).expect("reopen");
    let a1 = reopened.workbook().expect("wb").sheets[0].cell(gridcraft_core::CellRef::new(0, 0)).and_then(|c| c.formula.clone());
    assert_eq!(a1.map(|f| f.text.clone()), Some(at[1..].to_string()));
}

/// `formula_length` only when the length check is what failed.
#[test]
fn other_errors_are_not_reported_as_formula_length() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let long = format!("={}1", "1+".repeat(5_000));
    let bad_cell = wb.run(1, "cell.set", json!({"cell": "NOTACELL", "input": long})).unwrap_err();
    assert_eq!((bad_cell.code, bad_cell.reason), (ErrorCode::Engine, None), "{}", bad_cell.message);
    assert!(!bad_cell.message.contains("8192"), "{}", bad_cell.message);
    let bad_scope = wb.run(1, "formulas.defineName", json!({"name": "Big", "refersTo": long, "scope": "Nowhere"})).unwrap_err();
    assert_eq!((bad_scope.code, bad_scope.reason), (ErrorCode::Engine, None), "{}", bad_scope.message);
    // A short formula that doesn't parse is the engine's error too.
    let broken = wb.run(1, "formulas.defineName", json!({"name": "Broken", "refersTo": "=1+"})).unwrap_err();
    assert_eq!((broken.code, broken.reason), (ErrorCode::Engine, None), "{}", broken.message);
}

/// A save is put through Senko's own open checks; a workbook past a workbook-wide limit (here
/// the formula total, spec §5.2) is refused with the reason, and no bytes come back.
#[test]
fn a_save_senko_could_not_open_again_is_refused() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let fill = [cmd("range.fill", json!({"range": "A1:A90000", "input": "=B1*2"}))];
    // A prepared edit saves first: refused, nothing kept, nothing pending.
    let prepared = wb.prepare_edit(1, &fill).unwrap_err();
    assert_eq!((prepared.code, prepared.reason), (ErrorCode::Limit, Some(Reason::SaveCheck)));
    assert_eq!((wb.revision(), wb.is_pending(), text_at(&wb, 0, 0)), (1, false, String::new()));
    wb.edit(1, &fill).expect("fill");
    let refused = wb.save_as("xlsx").unwrap_err();
    assert_eq!((refused.code, refused.reason), (ErrorCode::Limit, Some(Reason::SaveCheck)));
    assert!(refused.message.contains("more formulas than this device can hold"), "{}", refused.message);
    assert_eq!(wb.save_as("xlsm").unwrap_err().reason, Some(Reason::SaveCheck));
    // CSV holds the values only, so that save is fine; so is the workbook once it is smaller.
    wb.save_as("csv").expect("csv");
    wb.run(2, "edit.clearContents", json!({"range": "A50001:A90000"})).expect("clear");
    let saved = wb.save_as("xlsx").expect("save");
    SheetsWorkbook::open("filled.xlsx", &saved.bytes).expect("reopen");
}

/// Spec ruling 23: every command that creates or renames a sheet is held to Excel's sheet-name
/// rules, refused as `invalid`/`sheet_name` with nothing changed; names GridCraft makes itself
/// pass.
#[test]
fn new_and_renamed_sheets_get_names_excel_accepts() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let refused = |wb: &mut SheetsWorkbook, id: &str, params: serde_json::Value| {
        let (revision, sheets) = (wb.revision(), wb.workbook().expect("wb").sheets.len());
        let error = wb.run(revision, id, params.clone()).expect_err(&format!("{id} {params}"));
        assert_eq!((error.code, error.reason), (ErrorCode::Invalid, Some(Reason::SheetName)), "{id} {params}: {}", error.message);
        assert_eq!((wb.revision(), wb.workbook().expect("wb").sheets.len()), (revision, sheets), "nothing changed");
        error.message
    };
    // GridCraft's own names: Sheet2, then a copy "Sheet1 (2)".
    let rev = wb.revision();
    assert_eq!(wb.run(rev, "home.insertSheet", json!({})).expect("insert")["result"]["name"], "Sheet2");
    let rev = wb.revision();
    wb.run(rev, "sheet.move", json!({"sheet": 0, "to": 2, "copy": true})).expect("copy");
    let names = |wb: &SheetsWorkbook| wb.workbook().expect("wb").sheets.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&wb), ["Sheet1", "Sheet2", "Sheet1 (2)"]);
    // Each rule, through rename and insert.
    for bad in ["", "a[b", "Q1:Q2", "a/b", "a\\b", "what?", "*", "'quoted", "quoted'", "History", "hIsToRy"] {
        refused(&mut wb, "sheet.rename", json!({"sheet": 1, "name": bad}));
        if !bad.is_empty() {
            refused(&mut wb, "home.insertSheet", json!({"name": bad}));
        }
    }
    let message = refused(&mut wb, "sheet.rename", json!({"sheet": 1, "name": "x".repeat(32)}));
    assert!(message.contains("31"), "{message}");
    refused(&mut wb, "data.fromTextCsv", json!({"text": "a,b", "sheet": "History"}));
    // Clashes, in any script and through any command, are the same refusal.
    let rev = wb.revision();
    wb.run(rev, "sheet.rename", json!({"sheet": 1, "name": "ÄBC"})).expect("rename");
    let message = refused(&mut wb, "home.insertSheet", json!({"name": "äbc"}));
    assert!(message.contains("\"ÄBC\""), "{message}");
    refused(&mut wb, "home.insertSheet", json!({"name": "sheet1"}));
    refused(&mut wb, "sheet.rename", json!({"sheet": 2, "name": "SHEET1"}));
    // A rename may change only the case of its own name.
    let rev = wb.revision();
    wb.run(rev, "sheet.rename", json!({"sheet": "ÄBC", "name": "äbc"})).expect("same sheet, other case");
    // A batch with one bad name changes nothing.
    let rev = wb.revision();
    let batch = [cmd("sheet.rename", json!({"sheet": 0, "name": "Fine"})), cmd("home.insertSheet", json!({"name": "a:b"}))];
    assert_eq!(wb.edit(rev, &batch).expect_err("batch").reason, Some(Reason::SheetName));
    assert_eq!(names(&wb), ["Sheet1", "äbc", "Sheet1 (2)"]);
    // A copy of a sheet with a 31-character name gets a name that fits: GridCraft shortens the
    // base to make room for " (2)".
    let long = "L".repeat(31);
    let rev = wb.revision();
    wb.run(rev, "sheet.rename", json!({"sheet": 0, "name": long})).expect("31 is fine");
    let rev = wb.revision();
    wb.run(rev, "sheet.move", json!({"sheet": 0, "to": 1, "copy": true})).expect("a copy");
    assert_eq!(names(&wb)[1], format!("{} (2)", "L".repeat(27)));
}

/// `src/shared/sheets/warnings.md` lists every warning code the engine can return, and no other.
#[test]
fn codes_match_the_table() {
    let table = String::from_utf8(support::read("warnings.md")).expect("utf-8");
    let listed: std::collections::BTreeSet<&str> =
        table.lines().filter_map(|l| l.strip_prefix("| `")).filter_map(|l| l.split('`').next()).collect();
    let codes: std::collections::BTreeSet<&str> = senko_sheets_engine::warnings::codes().into_iter().collect();
    assert_eq!(listed, codes);
}

/// Slicers, timelines and the data model, which GridCraft's reader skips without a word, are
/// warned about from the package's part names, after GridCraft's own warnings.
#[test]
fn content_gridcraft_skips_silently_is_warned_about() {
    let wb = SheetsWorkbook::open("v03-unkept-parts.xlsx", &support::read("viewer/v03-unkept-parts.xlsx")).expect("open");
    assert_eq!(codes(wb.warnings()), [("slicers", Effect::Dropped), ("timelines", Effect::Dropped), ("data_model", Effect::Dropped)]);
    assert_eq!(wb.warnings()[0].summary, "Slicers");
    // A file without them, and the date-filter file, whose one warning is GridCraft's.
    let filtered = SheetsWorkbook::open("v01-date-filter.xlsx", &support::read("viewer/v01-date-filter.xlsx")).expect("open");
    assert_eq!(codes(filtered.warnings()), [("date_filters", Effect::Dropped)]);
    assert_eq!(filtered.warnings()[0].message, "date filters in AutoFilters are not supported");
    // A workbook with a chart: GridCraft redraws it, so its formatting is reported as dropped.
    let charted = SheetsWorkbook::open("r01-shared-parts.xlsx", &support::read("reader/r01-shared-parts.xlsx")).expect("open");
    let chart = charted.warnings().iter().find(|w| w.code == "charts").expect("a charts warning");
    assert_eq!((chart.effect, chart.summary), (Effect::Dropped, "Chart formatting"));
}

/// The package with `docProps/app.xml` rewritten (or left out), every other part copied as it is.
fn with_app_xml(bytes: &[u8], app: Option<&str>) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut source = zip::ZipArchive::new(Cursor::new(bytes)).expect("zip");
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..source.len() {
        let entry = source.by_index_raw(i).expect("entry");
        if entry.name() == "docProps/app.xml" {
            if let Some(app) = app {
                out.start_file("docProps/app.xml", zip::write::SimpleFileOptions::default()).expect("start");
                out.write_all(app.as_bytes()).expect("write");
            }
        } else {
            out.raw_copy_file(entry).expect("copy");
        }
    }
    out.finish().expect("finish").into_inner()
}

/// A file GridCraft saved last doesn't warn about chart formatting again ("warn once, then
/// edit"): its `Application` says so. Excel or another tool that saves it again writes its own
/// name, and the warning is back. Only `charts` changes.
#[test]
fn a_file_gridcraft_saved_has_no_charts_warning() {
    let original = support::read("reader/r01-shared-parts.xlsx");
    let opened = SheetsWorkbook::open("r01-shared-parts.xlsx", &original).expect("open");
    let before: Vec<&str> = opened.warnings().iter().map(|w| w.code).collect();
    assert!(before.contains(&"charts"));

    let mut opened = opened;
    let saved = opened.save_as("xlsx").expect("save").bytes;
    let again = SheetsWorkbook::open("r01-shared-parts.xlsx", &saved).expect("reopen");
    let after: Vec<&str> = again.warnings().iter().map(|w| w.code).collect();
    assert!(!after.contains(&"charts"), "{after:?}");

    // Another program saved it: the warning is back.
    let app = |application: &str| {
        format!(
            "<?xml version=\"1.0\"?><Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\"><Application>{application}</Application></Properties>"
        )
    };
    for (application, warns) in
        [("GridCraft", false), ("  GridCraft\n", false), ("Microsoft Excel", true), ("gridcraft", true), ("GridCraft 2", true), ("", true)]
    {
        let variant = with_app_xml(&saved, Some(&app(application)));
        let wb = SheetsWorkbook::open("x.xlsx", &variant).expect("open variant");
        assert_eq!(wb.warnings().iter().any(|w| w.code == "charts"), warns, "Application {application:?}");
    }
    // No `Application`, one nested in another element, spelled with a character reference, a
    // second one after Excel's, or not XML: not plainly GridCraft, so it warns. So does no `app.xml`.
    let without = with_app_xml(&saved, None);
    let wb = SheetsWorkbook::open("x.xlsx", &without).expect("open without app.xml");
    assert!(wb.warnings().iter().any(|w| w.code == "charts"));
    let properties = "<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\">";
    for app_xml in [
        format!("{properties}<Company>GridCraft</Company></Properties>"),
        format!("{properties}<Company><Application>GridCraft</Application></Company></Properties>"),
        format!("{properties}<Application>Grid&#67;raft</Application></Properties>"),
        format!("{properties}<Application>Microsoft Excel</Application><Application>GridCraft</Application></Properties>"),
        "not xml at all".to_string(),
        String::new(),
    ] {
        let variant = with_app_xml(&saved, Some(&app_xml));
        let wb = SheetsWorkbook::open("x.xlsx", &variant).expect("open variant");
        assert!(wb.warnings().iter().any(|w| w.code == "charts"), "{app_xml:?}");
    }
}

/// Every warning message GridCraft's reader can give at the pin has a rule, so none comes back
/// as `other`. Reads the patched tree's `xlsx` sources (deps/.cache/gridcraft-patched): each
/// `warn(` followed by a string literal (or `format!(` and one), with `{…}` arguments filled in.
/// The reader's re-prefix of a copied sheet's warnings (`sheet "{name}"{rest}`) is not a message
/// of its own.
#[test]
fn every_reader_warning_at_the_pin_has_a_code() {
    fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "tests") {
                    sources(&path, out);
                }
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../../deps/.cache/gridcraft-patched/crates/xlsx/src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let mut found = 0;
    let mut unmapped = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("source");
        for (at, _) in text.match_indices("warn(") {
            let rest = text[at + 5..].trim_start();
            let rest = rest.strip_prefix("format!(").map(str::trim_start).unwrap_or(rest);
            let Some(literal) = rest.strip_prefix('"') else { continue };
            let mut message = String::new();
            let mut chars = literal.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => message.push(chars.next().unwrap_or('\\')),
                    c => message.push(c),
                }
            }
            // Fill each `{…}` with sample text.
            let mut filled = String::new();
            let mut hole = false;
            for c in message.chars() {
                match (hole, c) {
                    (false, '{') => {
                        hole = true;
                        filled.push('X');
                    }
                    (true, '}') => hole = false,
                    (true, _) => {}
                    (false, c) => filled.push(c),
                }
            }
            if filled == "sheet \"X\"X" {
                continue;
            }
            found += 1;
            if warnings::classify(&filled).code == warnings::OTHER {
                unmapped.push(format!("{}: {filled}", file.display()));
            }
        }
    }
    assert!(found > 90, "only {found} warning messages found: is the patched tree prepared?");
    assert!(unmapped.is_empty(), "reader warnings without a rule:\n{}", unmapped.join("\n"));
}

/// R5a item 5: a prepared edit comes back in the file's own format: an `.xlsm` keeps its macros,
/// a CSV or TSV is text, and anything Senko doesn't write is `.xlsx`. `SS_SAVE_AS` while the
/// edit is pending still saves the prepared state, so hosts that call it keep working.
#[test]
fn a_prepared_edit_comes_back_in_the_files_own_format() {
    let set = [cmd("cell.set", json!({"cell": "C3", "input": "7"}))];
    let mut macro_book = SheetsWorkbook::open("f05-macro.xlsm", &support::read("files/f05-macro.xlsm")).expect("xlsm");
    assert_eq!(macro_book.source_format(), "xlsm");
    let bytes = macro_book.prepare_edit(1, &set).expect("prepare");
    let (reopened, _) = senko_sheets_engine::policy::open("again.xlsm", &bytes).expect("an xlsm");
    assert!(reopened.vba_project.is_some(), "the macros are kept");
    let pending_save = macro_book.save_as("xlsm").expect("save while pending");
    assert_eq!(pending_save.bytes.len(), bytes.len(), "SS_SAVE_AS saves the prepared state");
    macro_book.commit_edit(1).expect("commit");

    let mut csv = SheetsWorkbook::open("f08-data.csv", &support::read("files/f08-data.csv")).expect("csv");
    assert_eq!(csv.source_format(), "csv");
    let text = csv.prepare_edit(1, &set).expect("prepare");
    assert!(!text.starts_with(b"PK"), "CSV text");
    assert!(
        String::from_utf8_lossy(&text).lines().nth(2).is_some_and(|l| l.split(',').nth(2) == Some("7")),
        "{}",
        String::from_utf8_lossy(&text)
    );
    csv.cancel_edit().expect("cancel");

    let mut tsv = SheetsWorkbook::open("data.tsv", b"a\tb\n1\t2\n").expect("tsv");
    assert_eq!(tsv.source_format(), "tsv");
    assert!(tsv.prepare_edit(1, &set).expect("prepare").contains(&b'\t'));
    tsv.cancel_edit().expect("cancel");

    let mut legacy = SheetsWorkbook::open("s05-legacy.xls", &support::read("structure/s05-legacy.xls")).expect("xls");
    assert_eq!(legacy.source_format(), "xlsx", "Senko doesn't write .xls");
    // An agent edits an .xls only as an .xlsx copy (agent.md): no prepared bytes for one.
    assert_eq!(legacy.prepare_edit(1, &set).expect_err("refused").detail, Some("xls"));
    let mut blank = SheetsWorkbook::create().expect("blank");
    assert_eq!(blank.source_format(), "xlsx");
    assert!(blank.prepare_edit(1, &set).expect("prepare").starts_with(b"PK\x03\x04"));
}

/// Review Minor 4: a PivotTable refusal's reason comes from GridCraft's fixed text only, never
/// from the user's: a missing field named `protected` is bad_field, not protected.
#[test]
fn pivot_reasons_ignore_the_users_names() {
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.run(1, "range.setValues", json!({"range": "A1", "values": [["Item", "already exists"], ["Tea", 3], ["Rice", 5]]})).expect("data");
    wb.run(2, "insert.pivotTable", json!({"source": "A1:B3", "destination": "Sheet1!E1", "rows": ["Item"]})).expect("pivot");
    let revision = wb.revision();
    wb.run(revision, "selection.set", json!({"range": "E2"})).expect("in the report");
    let revision = wb.revision();
    for (field, want) in [("protected", "bad_field"), ("There's already data in", "bad_field"), ("unknown area", "bad_field")] {
        let error = wb.run(revision, "pivot.addField", json!({"field": field, "area": "rows"})).expect_err("refused");
        assert_eq!(error.detail, Some(want), "{field}: {}", error.message);
    }
}

/// A command that reads a sheet other than the active one leaves the revision alone: the
/// editors read cells and copy on the sheet they show while the engine's active sheet is the one
/// the last command named, and a revision that moved under them would refuse their next edit.
#[test]
fn a_read_on_another_sheet_is_not_a_change() {
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.run(1, "cell.set", json!({"sheet": 0, "cell": "A1", "input": "Qty"})).expect("set");
    wb.run(2, "home.insertSheet", json!({})).expect("sheet");
    let rev = wb.revision();
    wb.run(rev, "cell.set", json!({"sheet": 1, "cell": "A1", "input": "Other"})).expect("set");
    let rev = wb.run(wb.revision(), "selection.set", json!({"range": "A1", "active": "A1", "sheet": 0})).expect("select")["revision"]
        .as_u64()
        .expect("revision");
    for (id, params) in [
        ("cell.get", json!({"sheet": 1, "cell": "A1"})),
        ("edit.copy", json!({"range": "A1", "html": true, "sheet": 1})),
        ("cell.get", json!({"cell": "Sheet2!A1"})),
    ] {
        let out = wb.run(rev, id, params).unwrap_or_else(|e| panic!("{id}: {e:?}"));
        assert_eq!(out["revision"], rev, "{id}");
    }
    assert_eq!(wb.revision(), rev);
    // The copy is still there for a paste on the sheet it names, at the revision the caller holds.
    wb.run(rev, "selection.set", json!({"range": "C1", "active": "C1", "sheet": 1})).expect("select");
    wb.run(wb.revision(), "edit.pasteSpecial", json!({"what": "values", "at": "C1", "sheet": 1})).expect("paste");
    let pasted = wb.run(wb.revision(), "cell.get", json!({"sheet": 1, "cell": "C1"})).expect("get");
    assert_eq!(pasted["result"]["text"], "Other", "{pasted}");
    // An edit on another sheet is a change, and the active sheet is the same after it.
    let before = wb.revision();
    wb.run(before, "selection.set", json!({"range": "A1", "active": "A1", "sheet": 0})).expect("select");
    let out = wb.run(wb.revision(), "cell.set", json!({"sheet": 1, "cell": "D1", "input": "x"})).expect("set");
    assert_eq!(out["revision"].as_u64(), Some(wb.revision()));
    assert!(wb.revision() > before);
    assert_eq!(wb.inspect().expect("inspect")["active"], 0);
}
