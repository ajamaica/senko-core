//! One large workbook, built and changed the way the agent tool and the editors do it: batches of
//! allowlisted commands through `check_edit` and `edit`, read back through `outline`, `read` and
//! `summarize`, saved, reopened and undone. Each test takes one side of it (names, values,
//! formulas, formatting, structure, files, history, batches, sizes) and checks what the workbook
//! holds against values worked out by hand.
use gridcraft_core::{CellError, CellRef, Value as Cell};
use senko_sheets_engine::charts::RenderRequest;
use senko_sheets_engine::layout::LayoutRequest;
use senko_sheets_engine::{Command, ErrorCode, SheetsWorkbook};
use serde_json::{Value, json};

fn ask(wb: &SheetsWorkbook, request: Value) -> Value {
    wb.agent(&request).unwrap_or_else(|e| panic!("{request}: {e:?}"))
}

fn check(wb: &SheetsWorkbook, commands: &Value) -> Value {
    ask(wb, json!({"op": "check_edit", "commands": commands}))
}

/// `check_edit`, then the edit: what `senko-sheets edit` does. The error is the refusal or the
/// failure as the caller would read it.
fn edit(wb: &mut SheetsWorkbook, commands: Value) -> Result<Value, String> {
    let checked = check(wb, &commands);
    if checked["allowed"] != true {
        return Err(format!(
            "refused ({}): {}",
            checked["refused"][0]["reason"].as_str().unwrap_or("?"),
            checked["message"].as_str().unwrap_or("?")
        ));
    }
    let batch: Vec<Command> = serde_json::from_value(commands).expect("a batch");
    let revision = wb.revision();
    wb.edit(revision, &batch).map_err(|e| format!("failed ({:?}): {}", e.code, e.message))
}

fn must(wb: &mut SheetsWorkbook, commands: Value) -> Value {
    let shown: String = commands.to_string().chars().take(300).collect();
    edit(wb, commands).unwrap_or_else(|e| panic!("{shown}: {e}"))
}

/// The batch is refused by `check_edit` for `reason`, says `needle`, and changes nothing.
fn refused(wb: &mut SheetsWorkbook, batch: Value, reason: &str, needle: &str) {
    let revision = wb.revision();
    let checked = check(wb, &batch);
    let commands: String = batch.to_string().chars().take(200).collect();
    assert_eq!(checked["allowed"], false, "{commands} was allowed");
    assert_eq!(checked["refused"][0]["reason"], reason, "{commands}: {checked}");
    let message = checked["refused"][0]["message"].as_str().unwrap_or_default();
    assert!(message.contains(needle), "{commands}: `{message}` doesn't say `{needle}`");
    // What is wrong with the command itself (not with who sends it: the editors may run a
    // PivotTable command or an undo) is refused by the edit too, for a host that skipped the check.
    if matches!(reason, "sheet_name" | "parameters" | "text_length" | "number_format" | "path" | "blocked") {
        let batch: Vec<Command> = serde_json::from_value(batch).expect("a batch");
        let error = wb.edit(revision, &batch).expect_err("the edit ran");
        assert!(error.message.contains(needle), "{commands}: `{}` doesn't say `{needle}`", error.message);
        assert!(
            error.message.starts_with("Command ") && error.message.contains(" was refused, so nothing was changed: "),
            "{commands}: `{}` doesn't say which command",
            error.message
        );
    }
    assert_eq!(wb.revision(), revision, "{commands} changed the workbook");
}

/// The batch passes `check_edit`, fails when it runs, says `needle`, and changes nothing.
fn fails(wb: &mut SheetsWorkbook, commands: Value, needle: &str) {
    let revision = wb.revision();
    let before = ask(wb, json!({"op": "outline"}));
    let error = edit(wb, commands.clone()).expect_err("the edit ran");
    assert!(error.starts_with("failed"), "{commands}: {error}");
    assert!(error.contains(needle), "{commands}: `{error}` doesn't say `{needle}`");
    assert_eq!(wb.revision(), revision, "{commands} changed the revision");
    assert_eq!(ask(wb, json!({"op": "outline"})), before, "{commands} changed the workbook");
}

fn c(id: &str, params: Value) -> Value {
    json!({"id": id, "params": params})
}

fn set(cell: &str, input: &str) -> Value {
    c("cell.set", json!({"cell": cell, "input": input}))
}

fn set_on(sheet: &str, cell: &str, input: &str) -> Value {
    c("cell.set", json!({"sheet": sheet, "cell": cell, "input": input}))
}

fn value(wb: &SheetsWorkbook, sheet: &str, a1: &str) -> Cell {
    let book = wb.workbook().expect("a workbook");
    let sheet = book.sheets.iter().find(|s| s.name == sheet).unwrap_or_else(|| panic!("no sheet {sheet}"));
    sheet.value(CellRef::parse(a1).expect(a1))
}

fn formula(wb: &SheetsWorkbook, sheet: &str, a1: &str) -> String {
    let book = wb.workbook().expect("a workbook");
    let sheet = book.sheets.iter().find(|s| s.name == sheet).unwrap_or_else(|| panic!("no sheet {sheet}"));
    sheet.cell(CellRef::parse(a1).expect(a1)).and_then(|c| c.formula.as_ref().map(|f| f.text.clone())).unwrap_or_default()
}

/// A value as the tables below write it: `12.5`, `"text"`, `TRUE`, `#DIV/0!`, `<empty>`.
fn show(v: &Cell) -> String {
    match v {
        Cell::Empty => "<empty>".into(),
        Cell::Number(n) => format!("{n}"),
        Cell::Text(t) => format!("\"{t}\""),
        Cell::Bool(b) => format!("{b}").to_uppercase(),
        Cell::Error(e) => format!("{e}"),
        other => format!("{other:?}"),
    }
}

/// Whether `got` is `want`: numbers within 1e-9, everything else exactly.
fn same(got: &str, want: &str) -> bool {
    match (got.parse::<f64>(), want.parse::<f64>()) {
        (Ok(g), Ok(w)) => (g - w).abs() <= 1e-9 * w.abs().max(1.0),
        _ => got == want,
    }
}

fn number(wb: &SheetsWorkbook, sheet: &str, a1: &str) -> f64 {
    match value(wb, sheet, a1) {
        Cell::Number(n) => n,
        other => panic!("{sheet}!{a1} is {other:?}"),
    }
}

/// Ten sales rows on `Data` (A1:D11: Region, Product, Units, Price) and an empty `Calc`, the
/// active sheet. Units add up to 550 and units times price to 1,760.
fn sales(wb: &mut SheetsWorkbook) {
    let rows = "Region\tProduct\tUnits\tPrice\nNorth\tTea\t10\t2.5\nSouth\tCoffee\t20\t3\nEast\tTea\t30\t2.5\nWest\tCocoa\t40\t4\nNorth\tCoffee\t50\t3\n\
                South\tTea\t60\t2.5\nEast\tCocoa\t70\t4\nWest\tTea\t80\t2.5\nNorth\tCocoa\t90\t4\nSouth\tCoffee\t100\t3";
    must(
        wb,
        json!([
            c("sheet.rename", json!({"sheet": 0, "name": "Data"})),
            c("edit.paste", json!({"at": "A1", "text": rows})),
            c("home.insertSheet", json!({"name": "Calc"}))
        ]),
    );
}

/// The sales workbook with everything on it: formulas, names, formats, rules, comments, a table,
/// a filter and three charts.
fn rich(wb: &mut SheetsWorkbook) {
    sales(wb);
    must(
        wb,
        json!([
            c("sheet.activate", json!({"sheet": "Data"})),
            set("E1", "Revenue"),
            set("E2", "=C2*D2"),
            c("edit.fillDown", json!({"range": "E2:E11"})),
            set("A13", "line1\nline2"),
            set("A14", "😀 שלום"),
            set("A15", "'007"),
            set("A16", "3/15/2023"),
            set("A17", "TRUE"),
            set("A18", "#N/A"),
            set("A19", "=1/0"),
            set("B13", "=B13"),
            set("B14", "1e308"),
            set("B15", "  pad  "),
            set("B16", "12:30"),
            set("B17", "=SEQUENCE(2,2)"),
            set("B20", "=HYPERLINK(\"https://senko.app\",\"Senko\")"),
            set("D13", "=LET(x,5,x*2)"),
            set("D14", "=LAMBDA(x,x*2)(4)"),
            set("D15", "=SUM(FILTER(C2:C11,A2:A11=\"North\"))"),
            set("D16", "=XLOOKUP(\"East\",A2:A11,C2:C11)"),
            c("formulas.defineName", json!({"name": "Units", "refersTo": "=Data!$C$2:$C$11"})),
            c("formulas.defineName", json!({"name": "TaxRate", "refersTo": "=0.2"})),
            c("formulas.defineName", json!({"name": "Local", "refersTo": "=Data!$A$1", "scope": "Calc"})),
            c("home.numberFormat", json!({"range": "D2:E11", "format": "Currency"})),
            c("home.numberFormat", json!({"range": "C2:C11", "code": "#,##0 \"u\""})),
            c("home.bold", json!({"range": "A1:E1", "on": true})),
            c("home.italic", json!({"range": "A1", "on": true})),
            c("home.underline", json!({"range": "B1", "on": true})),
            c("home.strikethrough", json!({"range": "C1", "on": true})),
            c("home.fontSize", json!({"range": "A1:E1", "size": 14})),
            c("home.fontName", json!({"range": "A1:E1", "name": "Arial"})),
            c("home.fontColor", json!({"range": "A1:E1", "color": "#C00000"})),
            c("home.fillColor", json!({"range": "A1:E1", "color": "#FFFF00"})),
            c("home.borders", json!({"range": "A1:E11", "preset": "all"})),
            c("home.alignCenter", json!({"range": "A1:E1"})),
            c("home.alignMiddle", json!({"range": "A1:E1"})),
            c("home.wrapText", json!({"range": "A13", "on": true})),
            c("home.increaseIndent", json!({"range": "A2:A11"})),
            c("home.mergeCenter", json!({"range": "G1:I2"})),
            set("G1", "Merged"),
            c("home.rowHeight", json!({"rows": "1:1", "height": 40})),
            c("home.columnWidth", json!({"cols": "A:A", "width": 120})),
            c("home.hideRows", json!({"rows": "18:18"})),
            c("home.hideColumns", json!({"cols": "K:K"})),
            c("view.freezePanes", json!({"cell": "B2"})),
            c(
                "home.conditionalFormat",
                json!({"range": "C2:C11", "rule": {"type": "cellIs", "operator": "greaterThan", "value": 50, "preset": "lightRedFill"}})
            ),
            c("home.conditionalFormat", json!({"range": "E2:E11", "rule": {"type": "colorScale"}})),
            c("home.conditionalFormat", json!({"range": "D2:D11", "rule": {"type": "dataBar"}})),
            c(
                "home.conditionalFormat",
                json!({"range": "C2:C11", "rule": {"type": "expression", "formula": "=$C2>AVERAGE($C$2:$C$11)", "preset": "greenFill"}})
            ),
            c("data.validation", json!({"range": "B2:B11", "type": "list", "formula1": "Tea,Coffee,Cocoa"})),
            c(
                "data.validation",
                json!({"range": "C2:C11", "type": "whole", "operator": "between", "formula1": "0", "formula2": "1000", "errorMessage": "0 to 1000"})
            ),
            c("review.newComment", json!({"cell": "A1", "text": "Check regions", "author": "Senko"})),
            c("review.newNote", json!({"cell": "B1", "text": "A note\nwith lines"})),
            c("insert.link", json!({"cell": "A2", "target": "https://example.com/north?x=1#top", "tooltip": "North"})),
            c("insert.link", json!({"cell": "Data!A3", "url": "Calc!A1"})),
            c("sheet.tabColor", json!({"sheet": "Data", "color": "#00B050"})),
            c("insert.chart", json!({"range": "B1:C11", "type": "column", "title": "Units", "at": "K2"})),
            c("insert.chart", json!({"range": "A1:E11", "type": "line", "subtype": "markers", "at": "K20"})),
            c("insert.chart", json!({"range": "B1:C11", "type": "pie", "at": "K40"})),
            c("sheet.activate", json!({"sheet": "Calc"})),
            set("A1", "=SUM(Units)*TaxRate"),
            set("A2", "=Local"),
            set("A3", "=SUM(Data!E2:E11)"),
            set("C1", "Item"),
            set("D1", "Qty"),
            set("C2", "Pen"),
            set("D2", "3"),
            set("C3", "Ink"),
            set("D3", "4"),
            c("home.formatAsTable", json!({"range": "C1:D3", "name": "Tiny"})),
            set("F1", "Key"),
            set("G1", "Val"),
            set("F2", "a"),
            set("G2", "1"),
            c("data.filter", json!({"range": "F1:G2"})),
        ]),
    );
}

/// Everything a file must keep, as text: the outline, every sheet's cells with formulas, and the
/// model's merges, panes, rules, comments, tables, charts, sizes and a few cell styles.
fn fingerprint(wb: &SheetsWorkbook) -> String {
    // The outline, without the file's own name and format.
    let mut outline = ask(wb, json!({"op": "outline"}));
    for key in ["name", "format"] {
        outline.as_object_mut().expect("an outline").remove(key);
    }
    let mut out = outline.to_string();
    let book = wb.workbook().expect("a workbook");
    for (index, sheet) in book.sheets.iter().enumerate() {
        let read = ask(wb, json!({"op": "read", "sheet": index, "formulas": true}));
        out.push_str(&format!("\n{}", read["markdown"].as_str().unwrap_or("(empty)")));
        out.push_str(&format!(
            "\n[{}] merges {:?} freeze {:?} tab {:?} filter {:?}",
            sheet.name,
            sheet.merges.iter().map(|m| m.a1()).collect::<Vec<_>>(),
            sheet.freeze,
            sheet.tab_color,
            sheet.autofilter.as_ref().map(|a| a.range.a1())
        ));
        for v in &sheet.validations {
            out.push_str(&format!("\nvalidation {v:?}"));
        }
        for cf in &sheet.cond_formats {
            out.push_str(&format!("\nrule {cf:?}"));
        }
        for (at, comment) in &sheet.comments {
            out.push_str(&format!("\ncomment {} {comment:?}", at.a1()));
        }
        for table in &sheet.tables {
            out.push_str(&format!(
                "\ntable {} {} {:?}",
                table.name,
                table.range.a1(),
                table.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>()
            ));
        }
        for chart in &sheet.charts {
            let series: Vec<_> = chart.series.iter().map(|s| (s.name.clone(), s.values.clone(), s.categories.clone())).collect();
            out.push_str(&format!("\nchart {:?} {:?} {:?} {series:?}", chart.kind, chart.title, chart.anchor));
        }
        out.push_str(&format!(
            "\nrows {:?}\ncols {:?}",
            sheet.rows.iter().take(40).collect::<Vec<_>>(),
            sheet.cols.iter().take(20).collect::<Vec<_>>()
        ));
        for a1 in ["A1", "B1", "C1", "C2", "D2", "A2", "A13", "G1"] {
            out.push_str(&format!("\nstyle {a1} {:?}", book.styles.get(sheet.style_id(CellRef::parse(a1).expect(a1)))));
        }
    }
    out
}

/// The first line where two fingerprints differ, for a failure message.
fn first_difference(a: &str, b: &str) -> String {
    let mut lines = a.lines().zip(b.lines()).enumerate();
    match lines.find(|(_, (x, y))| x != y) {
        Some((n, (x, y))) => format!("line {}:\n  {x}\n  {y}", n + 1),
        None => format!("{} lines against {}", a.lines().count(), b.lines().count()),
    }
}

fn assert_same_workbook(before: &str, after: &str, what: &str) {
    assert!(before == after, "{what} changed the workbook at {}", first_difference(before, after));
}

fn part(xlsx: &[u8], name: &str) -> String {
    use std::io::Read;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).expect("a zip");
    let mut out = String::new();
    zip.by_name(name).unwrap_or_else(|e| panic!("{name}: {e}")).read_to_string(&mut out).expect("text");
    out
}

// ------------------------------------------------------------------------------ sheets and names

#[test]
fn sheet_names_follow_excels_rules_and_formulas_reach_every_sheet() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let longest = "1234567890123456789012345678901";
    let good = ["Q1 Budget", "It's Q1", "Übersicht", "📊 Data", "مبيعات", longest, "A1", "TRUE", "a!b", "=x", "2024"];
    for name in good {
        must(&mut wb, json!([c("home.insertSheet", json!({"name": name}))]));
    }
    // Every name Excel refuses is refused with its reason, in the check and in the edit.
    for (name, says) in [
        ("12345678901234567890123456789012", "31"),
        // Sixteen emoji are 32 UTF-16 units, which is what Excel counts.
        ("📊📊📊📊📊📊📊📊📊📊📊📊📊📊📊📊", "31"),
        ("a/b", "/"),
        ("a\\b", "\\"),
        ("a?b", "?"),
        ("a*b", "*"),
        ("a[b", "["),
        ("a]b", "]"),
        ("a:b", ":"),
        ("'lead", "apostrophe"),
        ("trail'", "apostrophe"),
        ("History", "reserves"),
        ("HISTORY", "reserves"),
        ("", "name"),
        (" ", "A sheet name can't be"),
        ("  \u{a0} ", "A sheet name can't be"),
        ("a\nb", "control characters"),
        ("a\tb", "control characters"),
        ("x\u{0}y", "control characters"),
        ("a\u{1}b", "control characters"),
        ("a\u{7f}b", "control characters"),
    ] {
        refused(&mut wb, json!([c("home.insertSheet", json!({"name": name}))]), "sheet_name", says);
        refused(&mut wb, json!([c("sheet.rename", json!({"sheet": "Q1 Budget", "name": name}))]), "sheet_name", says);
    }
    // A name already in use, compared as Excel compares names, fails when the edit runs.
    for name in ["Sheet1", "sheet1", "ÜBERSICHT", "übersicht", "Q1 BUDGET"] {
        fails(&mut wb, json!([c("home.insertSheet", json!({"name": name}))]), "already");
        fails(&mut wb, json!([c("sheet.rename", json!({"sheet": "A1", "name": name}))]), "already");
    }
    let outline = ask(&wb, json!({"op": "outline"}));
    let names: Vec<&str> = outline["sheets"].as_array().expect("sheets").iter().map(|s| s["name"].as_str().expect("a name")).collect();
    assert_eq!(names.len(), good.len() + 1, "{names:?}");

    // A formula reaches each sheet by its quoted name, and `read` takes the same reference.
    let mut batch = Vec::new();
    for (i, name) in good.iter().enumerate() {
        batch.push(c("cell.set", json!({"sheet": name, "cell": "A1", "input": format!("{}", i + 1)})));
        let quoted = format!("'{}'!A1", name.replace('\'', "''"));
        batch.push(c("cell.set", json!({"sheet": "Sheet1", "cell": format!("B{}", i + 1), "input": format!("={quoted}+100")})));
    }
    must(&mut wb, json!(batch));
    for (i, name) in good.iter().enumerate() {
        assert_eq!(number(&wb, "Sheet1", &format!("B{}", i + 1)), 101.0 + i as f64, "{name}");
        let read = ask(&wb, json!({"op": "read", "range": format!("'{}'!A1", name.replace('\'', "''"))}));
        assert_eq!(read["markdown"], format!("| | A |\n|---|---|\n| 1 | {} |\n", i + 1), "{name}: {read}");
    }

    // Moving, copying, hiding and recolouring keep the references; a rename rewrites them; a
    // delete leaves #REF!.
    must(
        &mut wb,
        json!([
            c("sheet.move", json!({"sheet": "It's Q1", "to": 0})),
            c("sheet.move", json!({"sheet": "📊 Data", "to": 1, "copy": true})),
            c("sheet.hide", json!({"sheet": "Q1 Budget"})),
            c("sheet.tabColor", json!({"sheet": "Übersicht", "color": "#FF0000"})),
            c("sheet.rename", json!({"sheet": "مبيعات", "name": "Sales 'East' 2"})),
            c("home.deleteSheet", json!({"sheet": "Übersicht"})),
        ]),
    );
    assert_eq!(number(&wb, "Sheet1", "B2"), 102.0);
    assert_eq!(number(&wb, "Sheet1", "B4"), 104.0);
    assert_eq!(formula(&wb, "Sheet1", "B5"), "'Sales ''East'' 2'!A1+100");
    assert_eq!(number(&wb, "Sheet1", "B5"), 105.0);
    assert_eq!(value(&wb, "Sheet1", "B3"), Cell::Error(CellError::Ref));
    let outline = ask(&wb, json!({"op": "outline"}));
    let sheets = outline["sheets"].as_array().expect("sheets");
    assert_eq!(sheets[0]["name"], "It's Q1");
    assert_eq!(sheets.iter().filter(|s| s["name"].as_str().is_some_and(|n| n.starts_with("📊 Data"))).count(), 2, "{outline}");
    assert_eq!(sheets.iter().find(|s| s["name"] == "Q1 Budget").expect("the sheet")["visibility"], "hidden");
    // A copy of the 31-character sheet gets a name that still fits: the base is shortened to
    // make room for " (2)", as Excel does.
    must(&mut wb, json!([c("sheet.move", json!({"sheet": longest, "to": 1, "copy": true}))]));
    let copy = ask(&wb, json!({"op": "outline"}))["sheets"][1]["name"].as_str().expect("a name").to_string();
    assert_eq!(copy, "123456789012345678901234567 (2)");
    must(&mut wb, json!([c("home.deleteSheet", json!({"sheet": copy}))]));
    // A sheet that isn't there can't be renamed or deleted: each fails without changing anything.
    fails(&mut wb, json!([c("home.deleteSheet", json!({"sheet": "nope"}))]), "nope");
    fails(&mut wb, json!([c("sheet.rename", json!({"sheet": 99, "name": "x"}))]), "sheet.rename");

    // A name with a control character never reaches a file, where Excel would refuse the
    // workbook: the saved names are the ones on screen.
    let saved = wb.save_as("xlsx").expect("save");
    let reopened = SheetsWorkbook::open("Book1.xlsx", &saved.bytes).expect("reopen");
    assert_eq!(ask(&reopened, json!({"op": "outline"}))["sheets"], ask(&wb, json!({"op": "outline"}))["sheets"]);
}

// ------------------------------------------------------------------------------------- values

#[test]
fn typed_values_become_what_excel_would_make_of_them() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let long = "x".repeat(32_767);
    let cases: Vec<(&str, String)> = [
        ("42", "42"),
        ("-3.5", "-3.5"),
        ("1e308", "1e308"),
        ("0.1", "0.1"),
        ("1,234.5", "1234.5"),
        ("$1,234.50", "1234.5"),
        ("50%", "0.5"),
        ("(123)", "-123"),
        ("1E+5", "100000"),
        (".5", "0.5"),
        ("TRUE", "TRUE"),
        ("false", "FALSE"),
        ("3/15/2023", "45000"),
        ("2023-03-15", "45000"),
        ("15-Mar-2023", "45000"),
        ("12:30", "0.5208333333333334"),
        ("1:30 PM", "0.5625"),
        ("3/15/2023 12:00", "45000.5"),
        ("1/1/1900", "1"),
        ("2/30/2023", "\"2/30/2023\""),
        ("007", "7"),
        ("'007", "\"007\""),
        ("'=1+1", "\"=1+1\""),
        ("=1+1", "2"),
        ("1 1/2", "1.5"),
        ("#N/A", "#N/A"),
        ("#DIV/0!", "#DIV/0!"),
        ("=1/0", "#DIV/0!"),
        ("=\"a\"", "\"a\""),
        ("line1\nline2", "\"line1\nline2\""),
        ("tab\there", "\"tab\there\""),
        ("שלום עולם", "\"שלום עולם\""),
        ("😀👍🏽", "\"😀👍🏽\""),
        ("  padded  ", "\"  padded  \""),
        ("1.2.3", "\"1.2.3\""),
        ("10.0.26", "\"10.0.26\""),
        ("3.15.2023", "45000"),
        ("0x1F", "\"0x1F\""),
        ("NaN", "\"NaN\""),
        ("Infinity", "\"Infinity\""),
        ("\"quoted\"", "\"\"quoted\"\""),
    ]
    .into_iter()
    .map(|(input, want)| (input, want.to_string()))
    .chain([(long.as_str(), format!("\"{long}\""))])
    .collect();
    let batch: Vec<Value> = cases.iter().enumerate().map(|(i, (input, _))| set(&format!("A{}", i + 1), input)).collect();
    must(&mut wb, json!(batch));
    for (i, (input, want)) in cases.iter().enumerate() {
        let got = show(&value(&wb, "Sheet1", &format!("A{}", i + 1)));
        let shown: String = input.chars().take(40).collect();
        assert!(same(&got, want), "{shown:?} became {}, not {}", &got[..got.len().min(60)], &want[..want.len().min(60)]);
    }
    // A JSON number or boolean is the value itself, as a model writes `"input": 5`.
    must(
        &mut wb,
        json!([
            c("cell.set", json!({"cell": "C1", "input": 5})),
            c("cell.set", json!({"cell": "C2", "input": -0.25})),
            c("cell.set", json!({"cell": "C3", "input": true})),
            c("cell.set", json!({"cell": "C4", "value": 7})),
            c("cell.set", json!({"cell": "C5", "input": 12345678901234567890u64})),
        ]),
    );
    assert_eq!(value(&wb, "Sheet1", "C1"), Cell::Number(5.0));
    assert_eq!(value(&wb, "Sheet1", "C2"), Cell::Number(-0.25));
    assert_eq!(value(&wb, "Sheet1", "C3"), Cell::Bool(true));
    assert_eq!(value(&wb, "Sheet1", "C4"), Cell::Number(7.0));
    assert_eq!(value(&wb, "Sheet1", "C5"), Cell::Number(12345678901234567890.0));
    // Anything else for `input` is still refused, and says what it wanted.
    refused(&mut wb, json!([c("cell.set", json!({"cell": "C6", "input": [1, 2]}))]), "parameters", "missing `input`");
    refused(&mut wb, json!([c("cell.set", json!({"cell": "C6", "input": {"v": 1}}))]), "parameters", "missing `input`");
    refused(&mut wb, json!([c("cell.set", json!({"cell": "C6", "value": [1]}))]), "parameters", "missing `input`");

    // Text over a cell's 32,767 characters and a formula over 8,192 are refused before they run.
    refused(&mut wb, json!([set("D1", &"x".repeat(32_768))]), "text_length", "longer than 32767 characters");
    let fits = format!("={}", vec!["1"; 4096].join("+"));
    must(&mut wb, json!([set("D2", &fits)]));
    assert_eq!(value(&wb, "Sheet1", "D2"), Cell::Number(4096.0));
    let over = format!("={}", vec!["1"; 4097].join("+"));
    let error = edit(&mut wb, json!([set("D3", &over)])).expect_err("an over-long formula");
    assert!(error.contains("longer than 8192 characters"), "{error}");
    // Deep nesting evaluates to a point and is then refused in words, never a crash.
    let nested = |depth: usize| format!("={}1{}", "(".repeat(depth), ")".repeat(depth));
    must(&mut wb, json!([set("D4", &nested(100))]));
    assert_eq!(value(&wb, "Sheet1", "D4"), Cell::Number(1.0));
    let error = edit(&mut wb, json!([set("D5", &nested(2000))])).expect_err("2,000 parentheses");
    assert!(error.contains("nested too deeply"), "{error}");
    // A formula that can't be read says what is wrong with what was typed.
    for (input, says) in [
        ("=1+", "unexpected end of formula"),
        ("=", "unexpected end of formula"),
        ("=SUM(1,*", "unexpected `*`"),
        ("=1+)", "unexpected `)`"),
    ] {
        let error = edit(&mut wb, json!([set("D6", input)])).expect_err(input);
        assert!(error.contains("Command 1 of 1 (`cell.set`) failed") && error.contains(says), "{input}: {error}");
    }
    assert_eq!(value(&wb, "Sheet1", "D6"), Cell::Empty);

    // Pasted text is typed cell by cell the same way, quotes and all.
    must(
        &mut wb,
        json!([c("edit.paste", json!({"at": "F1", "text": "007\t=1+1\t3/15/2023\tTRUE\t'x\n\"multi\nline\"\t1,500\t\t$5\t50%"}))]),
    );
    let pasted: Vec<String> =
        ["F1", "G1", "H1", "I1", "J1", "F2", "G2", "H2", "I2", "J2"].iter().map(|a1| show(&value(&wb, "Sheet1", a1))).collect();
    assert_eq!(pasted, ["7", "2", "45000", "TRUE", "\"x\"", "\"multi\nline\"", "1500", "<empty>", "5", "0.5"]);
}

// ------------------------------------------------------------------------------------ formulas

#[test]
fn formulas_of_every_family_calculate() {
    let mut wb = SheetsWorkbook::create().expect("create");
    sales(&mut wb);
    must(
        &mut wb,
        json!([
            c("formulas.defineName", json!({"name": "TaxRate", "refersTo": "=0.2"})),
            c("formulas.defineName", json!({"name": "Units", "refersTo": "=Data!$C$2:$C$11"})),
            c("formulas.defineName", json!({"name": "Double", "refersTo": "=LAMBDA(x,x*2)"})),
        ]),
    );
    // Expected values are worked out from the ten sales rows, not read back from the engine.
    let cases: &[(&str, &str)] = &[
        // Aggregates and conditions.
        ("=SUM(Data!C2:C11)", "550"),
        ("=AVERAGE(Data!C2:C11)", "55"),
        ("=MEDIAN(Data!C2:C11)", "55"),
        ("=ROUND(STDEV.S(Data!C2:C11),6)", "30.276504"),
        ("=VAR.P(Data!C2:C11)", "825"),
        ("=SUMPRODUCT(Data!C2:C11,Data!D2:D11)", "1760"),
        ("=SUMIFS(Data!C2:C11,Data!A2:A11,\"North\",Data!B2:B11,\"Tea\")", "10"),
        ("=COUNTIF(Data!B2:B11,\"Tea\")", "4"),
        ("=AVERAGEIFS(Data!D2:D11,Data!B2:B11,\"Co*\")", "3.5"),
        ("=SUMIF(Data!C2:C11,\">50\")", "400"),
        ("=COUNTIFS(Data!C2:C11,\">=30\",Data!C2:C11,\"<=70\")", "5"),
        ("=MAXIFS(Data!C2:C11,Data!B2:B11,\"Tea\")", "80"),
        ("=LARGE(Data!C2:C11,2)", "90"),
        ("=SMALL(Data!C2:C11,3)", "30"),
        ("=RANK.EQ(50,Data!C2:C11)", "6"),
        ("=PERCENTILE.INC(Data!C2:C11,0.9)", "91"),
        ("=QUARTILE.INC(Data!C2:C11,1)", "32.5"),
        ("=MODE.SNGL(Data!D2:D11)", "2.5"),
        ("=ROUND(CORREL(Data!C2:C11,Data!D2:D11),6)", "0.306622"),
        ("=ROUND(SLOPE(Data!D2:D11,Data!C2:C11),8)", "0.00666667"),
        ("=FORECAST.LINEAR(11,{2,4,6},{1,2,3})", "22"),
        ("=SUBTOTAL(9,Data!C2:C11)", "550"),
        ("=AGGREGATE(9,6,Data!C2:C11)", "550"),
        ("=COUNTBLANK(Data!A1:E11)", "11"),
        ("=COUNTA(Data!A:D)", "44"),
        ("=PRODUCT(Data!D2:D3)", "7.5"),
        // Lookups and references.
        ("=VLOOKUP(\"West\",Data!A2:D11,3,FALSE)", "40"),
        ("=VLOOKUP(45,Data!C2:D11,2,TRUE)", "4"),
        ("=HLOOKUP(\"Units\",Data!A1:D11,3,FALSE)", "20"),
        ("=INDEX(Data!C2:C11,MATCH(\"Cocoa\",Data!B2:B11,0))", "40"),
        ("=INDEX(Data!A1:D11,3,2)", "\"Coffee\""),
        ("=MATCH(55,Data!C2:C11,1)", "5"),
        ("=XMATCH(\"Cocoa\",Data!B2:B11)", "4"),
        ("=XLOOKUP(\"East\",Data!A2:A11,Data!C2:C11)", "30"),
        ("=XLOOKUP(\"east\",Data!A2:A11,Data!C2:C11)", "30"),
        ("=XLOOKUP(\"Nope\",Data!A2:A11,Data!C2:C11,\"none\")", "\"none\""),
        ("=XLOOKUP(\"East\",Data!A2:A11,Data!C2:C11,,0,-1)", "70"),
        ("=LOOKUP(65,Data!C2:C11,Data!A2:A11)", "\"South\""),
        ("=CHOOSE(2,\"a\",\"b\",\"c\")", "\"b\""),
        ("=INDIRECT(\"Data!C2\")", "10"),
        ("=SUM(INDIRECT(\"Units\"))", "550"),
        ("=SUM(OFFSET(Data!C2,1,0,2,1))", "50"),
        ("=ADDRESS(1,1)", "\"$A$1\""),
        ("=ROW(Data!C5)+COLUMN(Data!C5)", "8"),
        ("=ROWS(Data!A1:D11)*COLUMNS(Data!A1:D11)", "44"),
        ("=AREAS((Data!A1,Data!B2))", "2"),
        ("=CELL(\"address\",Data!C2)", "\"$C$2\""),
        // Reference shapes: whole columns and rows, mixed anchors, intersection, union, names,
        // and the sheet written on both corners.
        ("=SUM(Data!C:C)", "550"),
        ("=COUNT(Data!1:1)", "0"),
        ("=SUM(Data!$C$2:C$3)", "30"),
        ("=SUM(Data!C2:C3 Data!C3:C4)", "20"),
        ("=SUM((Data!C2,Data!C4))", "40"),
        ("=SUM(Data!C2:Data!C11)", "550"),
        ("=SUM(Units)*TaxRate", "110"),
        ("=Double(4)", "8"),
        ("=sum(data!c2:c11)", "550"),
        ("= SUM( Data!C2 : C11 )", "550"),
        ("=+5", "5"),
        ("=@SUM(Data!C2:C3)", "30"),
        ("=_xlfn.XLOOKUP(\"East\",Data!A2:A11,Data!C2:C11)", "30"),
        // Logic.
        ("=IFERROR(1/0,\"div\")", "\"div\""),
        ("=IF(AND(1<2,OR(FALSE,TRUE)),\"y\",\"n\")", "\"y\""),
        ("=IFS(1>2,\"a\",2>1,\"b\")", "\"b\""),
        ("=SWITCH(3,1,\"one\",3,\"three\",\"other\")", "\"three\""),
        ("=IFNA(NA(),7)", "7"),
        ("=XOR(TRUE,TRUE,TRUE)", "TRUE"),
        ("=NOT(0)", "TRUE"),
        ("=IF(1,\"yes\")", "\"yes\""),
        ("=IF(0,\"yes\")", "FALSE"),
        ("=IF(TRUE,1,1/0)", "1"),
        // Text.
        ("=TEXT(1234.567,\"#,##0.00\")", "\"1,234.57\""),
        ("=TEXT(DATE(2024,2,29),\"yyyy-mm-dd\")", "\"2024-02-29\""),
        ("=TEXT(DATE(2024,2,29),\"dddd, mmmm d\")", "\"Thursday, February 29\""),
        ("=TEXT(0.256,\"0.0%\")", "\"25.6%\""),
        ("=TEXT(0.5,\"h:mm AM/PM\")", "\"12:00 PM\""),
        ("=TEXT(1.5,\"[h]:mm\")", "\"36:00\""),
        ("=TEXT(1234.5,\"$#,##0.00\")", "\"$1,234.50\""),
        ("=TEXT(-5,\"0;(0)\")", "\"(5)\""),
        ("=TEXT(5,\"000\")", "\"005\""),
        ("=TEXT(1e10,\"0.00E+00\")", "\"1.00E+10\""),
        ("=LEFT(\"Senko\",3)&MID(\"Sheets\",2,3)&RIGHT(\"abc\",1)", "\"Senheec\""),
        ("=TEXTJOIN(\"-\",TRUE,\"a\",\"\",\"b\")", "\"a-b\""),
        ("=CONCAT(\"a\",1,TRUE)", "\"a1TRUE\""),
        ("=LEN(\"héllo\")", "5"),
        ("=UPPER(\"straße\")", "\"STRAßE\""),
        ("=SUBSTITUTE(\"a-b-c\",\"-\",\"+\",2)", "\"a-b+c\""),
        ("=TRIM(\"  a   b  \")", "\"a b\""),
        ("=FIND(\"b\",\"abc\")", "2"),
        ("=SEARCH(\"B\",\"abc\")", "2"),
        ("=VALUE(\"1,234.5\")", "1234.5"),
        ("=NUMBERVALUE(\"1.234,5\",\",\",\".\")", "1234.5"),
        ("=FIXED(1234.567,1)", "\"1,234.6\""),
        ("=DOLLAR(1234.567)", "\"$1,234.57\""),
        ("=REPT(\"ab\",3)", "\"ababab\""),
        ("=PROPER(\"hello wORLD\")", "\"Hello World\""),
        ("=CHAR(65)&CODE(\"A\")", "\"A65\""),
        ("=UNICHAR(128512)", "\"😀\""),
        ("=TEXTBEFORE(\"a-b\",\"-\")&TEXTAFTER(\"a-b\",\"-\")", "\"ab\""),
        ("=EXACT(\"a\",\"A\")", "FALSE"),
        ("=\"a\"=\"A\"", "TRUE"),
        ("=REPLACE(\"abcdef\",2,3,\"X\")", "\"aXef\""),
        ("=REGEXTEST(\"abc\",\"b\")", "TRUE"),
        ("=HYPERLINK(\"https://senko.app\",\"Senko\")", "\"Senko\""),
        // Dates and times (serial 45351 is 29 February 2024).
        ("=DATE(2024,1,31)+1", "45323"),
        ("=EDATE(DATE(2024,1,31),1)", "45351"),
        ("=EOMONTH(DATE(2024,2,10),0)", "45351"),
        ("=DATEDIF(DATE(2020,1,15),DATE(2024,3,1),\"y\")", "4"),
        ("=NETWORKDAYS(DATE(2024,1,1),DATE(2024,1,31))", "23"),
        ("=WORKDAY(DATE(2024,2,29),1)", "45352"),
        ("=WEEKDAY(DATE(2024,2,29))", "5"),
        ("=ISOWEEKNUM(DATE(2024,12,30))", "1"),
        ("=WEEKNUM(DATE(2024,1,7))", "2"),
        ("=YEARFRAC(DATE(2024,1,1),DATE(2024,7,1))", "0.5"),
        ("=DAYS(DATE(2024,3,1),DATE(2024,2,1))", "29"),
        ("=TIME(13,30,0)", "0.5625"),
        ("=HOUR(0.75)", "18"),
        ("=TIMEVALUE(\"6:00 PM\")", "0.75"),
        ("=DATEVALUE(\"2024-02-29\")", "45351"),
        ("=YEAR(45351)&\"-\"&MONTH(45351)&\"-\"&DAY(45351)", "\"2024-2-29\""),
        ("=DATE(1900,3,1)", "61"),
        ("=DATE(2024,14,1)", "45689"),
        // Arithmetic, rounding and coercion.
        ("=ROUND(2.5,0)", "3"),
        ("=ROUND(-2.5,0)", "-3"),
        ("=ROUND(1.005,2)", "1.01"),
        ("=ROUND(1234.5,-2)", "1200"),
        ("=ROUNDUP(1.21,1)", "1.3"),
        ("=MROUND(7,3)", "6"),
        ("=INT(-1.5)", "-2"),
        ("=TRUNC(-1.7)", "-1"),
        ("=MOD(-7,3)", "2"),
        ("=CEILING(2.1,0.5)", "2.5"),
        ("=FLOOR(-2.1,-0.5)", "-2"),
        ("=CEILING.MATH(-2.5)", "-2"),
        ("=POWER(2,10)", "1024"),
        ("=10/3*3", "10"),
        ("=-2^2", "4"),
        ("=2^3^2", "64"),
        ("=5%", "0.05"),
        ("=2*-3", "-6"),
        ("=0.1+0.2=0.3", "TRUE"),
        ("=1-0.9-0.1", "0"),
        ("=\"3\"+4", "7"),
        ("=\"3\"&4", "\"34\""),
        ("=TRUE+TRUE", "2"),
        ("=--\"5\"", "5"),
        ("=SUM(\"3\",TRUE,4)", "8"),
        ("=1<\"a\"", "TRUE"),
        ("=TRUE>\"z\"", "TRUE"),
        ("=\"a\"<\"B\"", "TRUE"),
        ("=GCD(12,18)", "6"),
        ("=LCM(4,6)", "12"),
        ("=FACT(10)", "3628800"),
        ("=COMBIN(5,2)", "10"),
        ("=QUOTIENT(7,2)", "3"),
        ("=SUMSQ(3,4)", "25"),
        ("=ROUND(PI(),5)", "3.14159"),
        ("=ROUND(SIN(PI()/6),10)", "0.5"),
        ("=ROUND(EXP(LN(5)),10)", "5"),
        ("=LOG(8,2)", "3"),
        ("=MMULT({1,2},{3;4})", "11"),
        ("=MDETERM({1,2;3,4})", "-2"),
        ("=ROMAN(2024)", "\"MMXXIV\""),
        ("=ARABIC(\"XIV\")", "14"),
        ("=BASE(255,16)", "\"FF\""),
        ("=DEC2BIN(10)", "\"1010\""),
        ("=HEX2DEC(\"FF\")", "255"),
        ("=BITAND(12,10)", "8"),
        ("=CONVERT(1,\"mi\",\"km\")", "1.609344"),
        // Finance: a 30-year loan of 200,000 at 5%, and the textbook cases.
        ("=ROUND(PMT(0.05/12,360,200000),4)", "-1073.6432"),
        ("=ROUND(FV(0.06/12,120,-100),4)", "16387.9347"),
        ("=ROUND(PV(0.05,10,-100),4)", "772.1735"),
        ("=ROUND(NPV(0.1,-1000,500,600,700),4)", "433.0305"),
        ("=ROUND(NPV(IRR({-1000,500,600,700}),{-1000,500,600,700}),6)", "0"),
        ("=ROUND(NPER(0.01,-100,1000),4)", "10.5886"),
        ("=ROUND(IPMT(0.1,1,3,8000),2)", "-800"),
        ("=SLN(1000,100,5)", "180"),
        ("=ROUND(DB(1000,100,5,1),2)", "369"),
        ("=ROUND(DDB(1000,100,5,1),2)", "400"),
        ("=ROUND(EFFECT(0.12,12),6)", "0.126825"),
        // Arrays, LET and LAMBDA.
        ("=SUM({1,2,3}*2)", "12"),
        ("=SUM(SEQUENCE(10))", "55"),
        ("=INDEX(SORT(Data!C2:C11,1,-1),1)", "100"),
        ("=INDEX(SORTBY(Data!A2:A11,Data!C2:C11,-1),1)", "\"South\""),
        ("=ROWS(UNIQUE(Data!B2:B11))", "3"),
        ("=SUM(FILTER(Data!C2:C11,Data!A2:A11=\"North\"))", "150"),
        ("=SUM(TAKE(Data!C2:C11,2))", "30"),
        ("=SUM(DROP(Data!C2:C11,8))", "190"),
        ("=ROWS(VSTACK(Data!A2:A3,Data!A4:A6))", "5"),
        ("=COLUMNS(TRANSPOSE(Data!A2:A6))", "5"),
        ("=SUM(CHOOSECOLS(Data!C2:D3,2))", "5.5"),
        ("=COUNTA(TOCOL(Data!A2:B3))", "4"),
        ("=TEXTJOIN(\"|\",TRUE,TEXTSPLIT(\"a,b,c\",\",\"))", "\"a|b|c\""),
        ("=LET(x,5,y,x*2,x+y)", "15"),
        ("=LAMBDA(x,x*2)(21)", "42"),
        ("=REDUCE(0,SEQUENCE(10),LAMBDA(a,b,a+b))", "55"),
        ("=SUM(MAP(SEQUENCE(3),LAMBDA(v,v^2)))", "14"),
        ("=SUM(SCAN(0,SEQUENCE(4),LAMBDA(a,b,a+b)))", "20"),
        ("=SUM(BYROW(Data!C2:D3,LAMBDA(r,SUM(r))))", "35.5"),
        ("=SUM(MAKEARRAY(2,2,LAMBDA(r,c,r*c)))", "9"),
        // Information and errors.
        ("=ISNUMBER(1)", "TRUE"),
        ("=ISTEXT(\"a\")", "TRUE"),
        ("=ISBLANK(Data!Z99)", "TRUE"),
        ("=ISFORMULA(Data!A1)", "FALSE"),
        ("=TYPE(\"a\")", "2"),
        ("=N(\"x\")", "0"),
        ("=ERROR.TYPE(1/0)", "2"),
        ("=ISERR(NA())", "FALSE"),
        ("=ISNA(NA())", "TRUE"),
        ("=ISERROR(1/0)", "TRUE"),
        ("=COUNT(1/0,1)", "1"),
        ("=SHEET()", "2"),
        ("=SHEETS()", "2"),
        ("=1/0", "#DIV/0!"),
        ("=1/0+1", "#DIV/0!"),
        ("=NA()", "#N/A"),
        ("=SUM(1,NA())", "#N/A"),
        ("=SQRT(-1)", "#NUM!"),
        ("=1e308*10", "#NUM!"),
        ("=DATE(-1,1,1)", "#NUM!"),
        ("=\"a\"+1", "#VALUE!"),
        ("=nosuchfn(1)", "#NAME?"),
        ("=NoSuchName+1", "#NAME?"),
        ("=Nosuch!A1", "#REF!"),
        ("=INDEX(Data!A1:D11,99,1)", "#REF!"),
        ("=VLOOKUP(\"zzz\",Data!A2:D11,2,FALSE)", "#N/A"),
        ("=MATCH(\"q\",Data!A:A,0)", "#N/A"),
        // Volatile functions: only what must hold on any day.
        ("=NOW()>45000", "TRUE"),
        ("=TODAY()=INT(NOW())", "TRUE"),
        ("=AND(RAND()>=0,RAND()<1)", "TRUE"),
        ("=AND(RANDBETWEEN(1,3)>=1,RANDBETWEEN(1,3)<=3)", "TRUE"),
    ];
    // A range can't start on one sheet and end on another: the formula is refused as typed.
    fails(&mut wb, json!([set("A1", "=SUM(Data!C2:Calc!C11)")]), "expected a reference after the sheet name");
    // Two batches, as an edit takes at most 256 commands.
    let commands: Vec<Value> = cases.iter().enumerate().map(|(i, (f, _))| set(&format!("A{}", i + 1), f)).collect();
    for batch in commands.chunks(200) {
        must(&mut wb, json!(batch));
    }
    let wrong: Vec<String> = cases
        .iter()
        .enumerate()
        .filter_map(|(i, (f, want))| {
            let got = show(&value(&wb, "Calc", &format!("A{}", i + 1)));
            (!same(&got, want)).then(|| format!("{f} is {got}, not {want}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{} of {} formulas are wrong:\n{}", wrong.len(), cases.len(), wrong.join("\n"));

    // The same values come back through `read`, with the formulas beside them.
    let read = ask(&wb, json!({"op": "read", "sheet": "Calc", "range": "A1:A2", "formulas": true}));
    assert_eq!(read["markdown"], "| | A |\n|---|---|\n| 1 | =SUM(Data!C2:C11) → 550 |\n| 2 | =AVERAGE(Data!C2:C11) → 55 |\n", "{read}");
    // A change to the data reaches every dependent: one unit more in C2.
    must(&mut wb, json!([set_on("Data", "C2", "11")]));
    let at = |f: &str| format!("A{}", cases.iter().position(|(case, _)| *case == f).expect(f) + 1);
    assert_eq!(number(&wb, "Calc", &at("=SUM(Data!C2:C11)")), 551.0);
    assert_eq!(number(&wb, "Calc", &at("=SUMPRODUCT(Data!C2:C11,Data!D2:D11)")), 1762.5);
    assert_eq!(number(&wb, "Calc", &at("=SUM(Data!C2:Data!C11)")), 551.0);
    assert_eq!(number(&wb, "Calc", &at("=SUM(INDIRECT(\"Units\"))")), 551.0);
}

#[test]
fn spills_circles_three_d_references_and_names() {
    let mut wb = SheetsWorkbook::create().expect("create");
    sales(&mut wb);
    must(
        &mut wb,
        json!([
            set("A1", "=SEQUENCE(3,2)"),
            set("D1", "=SUM(A1#)"),
            set("F1", "=SORT(Data!C2:C11,1,-1)"),
            set("H1", "=UNIQUE(Data!B2:B11)"),
            set("J2", "blocker"),
            set("J1", "=SEQUENCE(3)"),
            set("N1", "=FILTER(Data!A2:D11,Data!C2:C11>80)"),
            set("A12", "=TRANSPOSE(Data!A1:D1)"),
        ]),
    );
    assert_eq!(number(&wb, "Calc", "B3"), 6.0);
    assert_eq!(number(&wb, "Calc", "D1"), 21.0);
    assert_eq!((number(&wb, "Calc", "F1"), number(&wb, "Calc", "F10")), (100.0, 10.0));
    assert_eq!(show(&value(&wb, "Calc", "H3")), "\"Cocoa\"");
    assert_eq!(value(&wb, "Calc", "J1"), Cell::Error(CellError::Spill));
    assert_eq!((show(&value(&wb, "Calc", "N2")), number(&wb, "Calc", "P2")), ("\"South\"".to_string(), 100.0));
    assert_eq!(show(&value(&wb, "Calc", "A15")), "\"Price\"");
    // Typing into a spill blocks it; clearing the cell brings it back; the blocked one spills
    // once its blocker goes.
    must(&mut wb, json!([set("B2", "x")]));
    assert_eq!(value(&wb, "Calc", "A1"), Cell::Error(CellError::Spill));
    assert!(matches!(value(&wb, "Calc", "D1"), Cell::Error(_)));
    must(&mut wb, json!([c("edit.clearContents", json!({"range": "B2"})), c("edit.clearContents", json!({"range": "J2"}))]));
    assert_eq!((number(&wb, "Calc", "D1"), number(&wb, "Calc", "J3")), (21.0, 3.0));

    // Circular references are reported in the cells, not as a failure or a hang, and a formula
    // that reads the circle is an error too.
    must(
        &mut wb,
        json!([set("A20", "=B20"), set("B20", "=A20"), set("C20", "=C20+1"), set("D20", "=A20+1"), set("E20", "=SUM(Data!C2:C11)")]),
    );
    for a1 in ["A20", "B20", "C20", "D20"] {
        assert_eq!(show(&value(&wb, "Calc", a1)), "#CIRC!", "{a1}");
    }
    assert_eq!(number(&wb, "Calc", "E20"), 550.0);
    must(&mut wb, json!([set("B20", "5")]));
    assert_eq!((number(&wb, "Calc", "A20"), number(&wb, "Calc", "D20")), (5.0, 6.0));

    // A 3D reference sums the same cell across the sheets between its ends.
    must(
        &mut wb,
        json!([
            c("home.insertSheet", json!({"name": "Jan"})),
            set("B2", "1"),
            c("home.insertSheet", json!({"name": "Feb"})),
            set("B2", "2"),
            c("home.insertSheet", json!({"name": "Mar"})),
            set("B2", "4"),
            set_on("Calc", "A22", "=SUM(Jan:Mar!B2)"),
            set_on("Calc", "A23", "=AVERAGE(Jan:Mar!B2:B3)"),
            set_on("Calc", "A24", "=SUM('Jan:Mar'!B2)"),
        ]),
    );
    assert_eq!((number(&wb, "Calc", "A22"), number(&wb, "Calc", "A24")), (7.0, 7.0));
    assert!(same(&show(&value(&wb, "Calc", "A23")), "2.3333333333333335"));
    must(&mut wb, json!([c("home.deleteSheet", json!({"sheet": "Feb"}))]));
    assert_eq!(number(&wb, "Calc", "A22"), 5.0);

    // Names: workbook and sheet scope, a constant, a relative reference, Unicode; the outline
    // lists them and `read` takes one as a range.
    must(
        &mut wb,
        json!([
            c("formulas.defineName", json!({"name": "ok_name.x", "refersTo": "=Data!$A$2"})),
            c("formulas.defineName", json!({"name": "Scoped", "refersTo": "=Data!$A$3", "scope": "Calc"})),
            c("formulas.defineName", json!({"name": "Ünï", "refersTo": "=5"})),
            c("formulas.defineName", json!({"name": "Units", "refersTo": "=Data!$C$2:$C$11"})),
            set_on("Calc", "A26", "=ok_name.x&Scoped&Ünï"),
            set_on("Calc", "A27", "=SUM(units)"),
        ]),
    );
    assert_eq!(show(&value(&wb, "Calc", "A26")), "\"NorthSouth5\"");
    assert_eq!(number(&wb, "Calc", "A27"), 550.0);
    let outline = ask(&wb, json!({"op": "outline"}));
    let names: Vec<&str> = outline["names"].as_array().expect("names").iter().map(|n| n["name"].as_str().expect("a name")).collect();
    for name in ["ok_name.x", "Scoped", "Ünï", "Units"] {
        assert!(names.contains(&name), "{name} is missing from {names:?}");
    }
    let read = ask(&wb, json!({"op": "read", "range": "Units"}));
    assert_eq!((read["rows"].clone(), read["range"].clone()), (json!(10), json!("C2:C11")), "{read}");
    assert!(read["markdown"].as_str().is_some_and(|m| m.ends_with("| 11 | 100 |\n")), "{read}");
    // Names Excel refuses fail in words, and deleting a name leaves #NAME? behind.
    for (bad, why) in [
        ("Bad Name", "can't contain a space"),
        ("A1", "reads as a cell reference"),
        ("R1C1", "reads as a cell reference"),
        ("1abc", "must start with a letter"),
        ("net-sales", "can't contain `-`"),
        ("", "can't be empty"),
    ] {
        fails(&mut wb, json!([c("formulas.defineName", json!({"name": bad, "refersTo": "=1"}))]), why);
    }
    must(&mut wb, json!([c("formulas.deleteName", json!({"name": "Units"}))]));
    assert_eq!(show(&value(&wb, "Calc", "A27")), "#NAME?");
}

// ---------------------------------------------------------------------------------- formatting

#[test]
fn formats_rules_comments_tables_and_charts_are_all_kept() {
    let mut wb = SheetsWorkbook::create().expect("create");
    rich(&mut wb);
    let book = wb.workbook().expect("a workbook");
    let data = &book.sheets[0];
    let style = |a1: &str| book.styles.get(data.style_id(CellRef::parse(a1).expect(a1)));
    // Cell formats: font, fill, alignment, number formats and the shown text they give.
    let header = style("A1");
    assert!(header.font.bold && header.font.italic, "{header:?}");
    assert_eq!((header.font.size, header.font.name.as_str()), (14.0, "Arial"));
    assert!(!style("B1").font.italic && style("C1").font.strike, "{:?}", style("C1"));
    assert!(style("A13").align.wrap, "{:?}", style("A13"));
    assert_eq!(style("C2").num_fmt.as_str(), "#,##0 \"u\"");
    let read = ask(&wb, json!({"op": "read", "sheet": "Data", "range": "C2:E3"}));
    assert_eq!(
        read["markdown"], "| | C | D | E |\n|---|---|---|---|\n| 2 | 10 u | $2.50 | $25.00 |\n| 3 | 20 u | $3.00 | $60.00 |\n",
        "{read}"
    );
    // Sheet layout: the merge, sizes, hidden lines, panes and tab colour.
    assert_eq!(data.merges.iter().map(|m| m.a1()).collect::<Vec<_>>(), ["G1:I2"]);
    assert_eq!(show(&value(&wb, "Data", "G1")), "\"Merged\"");
    assert!(data.rows.get(&17).is_some_and(|r| r.hidden) && data.cols.get(&10).is_some_and(|c| c.hidden));
    assert!(data.rows.get(&0).is_some_and(|r| r.size.is_some()) && data.cols.get(&0).is_some_and(|c| c.size.is_some()));
    assert!(data.freeze.is_some() && data.tab_color.is_some());
    // Rules, comments, the table, the filter and the charts.
    assert_eq!(data.cond_formats.len(), 4);
    assert_eq!(data.validations.len(), 2);
    assert_eq!(data.comments.len(), 2);
    // Links keep the cell's text and go where they were told.
    let links: Vec<(String, &str, Option<&str>)> =
        data.hyperlinks.iter().map(|(cell, link)| (cell.a1(), link.target.as_str(), link.tooltip.as_deref())).collect();
    assert_eq!(links, [("A2".to_string(), "https://example.com/north?x=1#top", Some("North")), ("A3".to_string(), "Calc!A1", None)]);
    assert_eq!((show(&value(&wb, "Data", "A2")), show(&value(&wb, "Data", "A3"))), ("\"North\"".to_string(), "\"South\"".to_string()));
    let calc = &book.sheets[1];
    assert_eq!(calc.tables.iter().map(|t| (t.name.as_str(), t.range.a1())).collect::<Vec<_>>(), [("Tiny", "C1:D3".to_string())]);
    assert_eq!(calc.autofilter.as_ref().map(|a| a.range.a1()).as_deref(), Some("F1:G2"));
    assert_eq!(number(&wb, "Calc", "A1"), 110.0);
    assert_eq!(show(&value(&wb, "Calc", "A2")), "\"Region\"");
    assert_eq!(number(&wb, "Calc", "A3"), 1760.0);
    let outline = ask(&wb, json!({"op": "outline"}));
    assert_eq!((outline["sheets"][0]["charts"].clone(), outline["sheets"][1]["tables"].clone()), (json!(3), json!(1)), "{outline}");
    // Each chart draws: a list of items, not an "unsupported" reason.
    let layout = wb.layout(&LayoutRequest { sheet: Some(0) }).expect("layout");
    let charts = layout["charts"].as_array().expect("charts");
    assert_eq!(charts.len(), 3);
    for chart in charts {
        let id = chart["id"].as_u64().expect("an id") as u32;
        let drawn = wb
            .chart_render(&RenderRequest { sheet: Some(0), chart: id, width: 400.0, height: 300.0, scale: None, appearance: None })
            .expect("a drawing");
        assert!(drawn["items"].as_array().is_some_and(|items| items.len() > 5), "chart {id}: {drawn}");
        assert!(drawn.get("unsupported").is_none_or(Value::is_null), "chart {id}: {drawn}");
    }

    // The rules apply to entries: the list takes its three products and the bounds hold.
    let entry = |a1: &str, input: &str| {
        gridcraft_engine::cmd::data::check_validation(book, 0, CellRef::parse(a1).expect(a1), input).map(|(_, message)| message)
    };
    assert_eq!(entry("B2", "Cocoa"), None);
    assert!(entry("B2", "Milk").is_some());
    assert_eq!(entry("C2", "1000"), None);
    assert_eq!(entry("C2", "1001").as_deref(), Some("0 to 1000"));

    // PivotTables stay the editors': an edit is told so, and the editor's own command makes one
    // that adds up to the same units.
    refused(&mut wb, json!([c("insert.pivotTable", json!({"source": "Data!A1:D11"}))]), "not_allowed", "insert.pivotTable");
    let made = wb
        .run(
            wb.revision(),
            "insert.pivotTable",
            json!({"source": "Data!$A$1:$D$11", "destination": "new", "rows": ["Region"], "values": [{"field": "Units", "func": "sum"}]}),
        )
        .expect("a PivotTable");
    let sheet = made["result"]["sheet"].as_str().expect("the PivotTable's sheet").to_string();
    let shown = ask(&wb, json!({"op": "read", "sheet": sheet}));
    let text = shown["markdown"].as_str().expect("the report");
    for row in ["| East | 100 u |", "| North | 150 u |", "| South | 180 u |", "| West | 120 u |", "| Grand Total | 550 u |"] {
        assert!(text.contains(row), "{row} is missing from\n{text}");
    }
    assert_eq!(ask(&wb, json!({"op": "outline"}))["sheets"].as_array().expect("sheets").iter().filter(|s| s["pivots"] == 1).count(), 1);
}

#[test]
fn parameters_are_read_as_written_or_refused_in_words() {
    let mut wb = SheetsWorkbook::create().expect("create");
    sales(&mut wb);
    must(&mut wb, json!([c("sheet.activate", json!({"sheet": "Data"}))]));
    let rules = |wb: &SheetsWorkbook| wb.workbook().expect("a workbook").sheets[0].cond_formats.len();
    let validations = |wb: &SheetsWorkbook| wb.workbook().expect("a workbook").sheets[0].validations.clone();

    // A conditional format written flat, as the help shows it, makes the rule.
    must(
        &mut wb,
        json!([c(
            "home.conditionalFormat",
            json!({"range": "C2:C11", "type": "cellIs", "operator": "greaterThan", "value": 50, "preset": "lightRedFill"})
        )]),
    );
    must(&mut wb, json!([c("home.conditionalFormat", json!({"range": "D2:D11", "type": "colorScale"}))]));
    must(&mut wb, json!([c("home.conditionalFormat", json!({"range": "C2:C11", "rule": {"type": "top10", "rank": 3}}))]));
    assert_eq!(rules(&wb), 3);
    // Commands that would only open a dialog on a desktop are refused: nothing would change.
    for (id, params) in [
        ("home.conditionalFormat", json!({"range": "C2:C11"})),
        ("data.validation", json!({"range": "C2:C11"})),
        ("data.sort", json!({"range": "A1:D11"})),
        ("data.sort", json!({"range": "A1:D11", "keys": []})),
        ("formulas.defineName", json!({})),
    ] {
        fails(&mut wb, json!([c(id, params)]), "needs more parameters");
    }
    assert_eq!(rules(&wb), 3);

    // One row or column may be written alone.
    must(
        &mut wb,
        json!([
            c("home.insertRows", json!({"rows": "2"})),
            c("home.insertRows", json!({"rows": 2})),
            c("home.insertColumns", json!({"cols": "A"}))
        ]),
    );
    assert_eq!(show(&value(&wb, "Data", "B4")), "\"North\"");
    must(
        &mut wb,
        json!([
            c("home.deleteRows", json!({"rows": "2:3"})),
            c("home.deleteColumns", json!({"cols": "A"})),
            c("home.rowHeight", json!({"rows": "1", "height": 30}))
        ]),
    );
    assert_eq!(show(&value(&wb, "Data", "A2")), "\"North\"");
    fails(&mut wb, json!([c("home.insertRows", json!({"rows": "A:B"}))]), "home.insertRows");
    fails(&mut wb, json!([c("home.insertRows", json!({"rows": "1048577"}))]), "home.insertRows");

    // A validation GridCraft would store as one that refuses everything is refused instead.
    for (params, says) in [
        (json!({"range": "C2:C11", "type": "integer", "formula1": "1"}), "type"),
        (json!({"range": "C2:C11", "type": "whole", "operator": "gt", "formula1": "1"}), "operator"),
        (json!({"range": "C2:C11", "type": "whole", "operator": "greater"}), "formula1"),
        (json!({"range": "C2:C11", "type": "whole", "operator": "between", "formula1": "1"}), "formula2"),
        (json!({"range": "C2:C11", "type": "list", "values": ["a", "b"]}), "formula1"),
    ] {
        refused(&mut wb, json!([c("data.validation", params)]), "parameters", says);
    }
    assert!(validations(&wb).is_empty());
    // Bounds written as numbers, and dates and times written as text, are the values meant.
    must(
        &mut wb,
        json!([
            c("data.validation", json!({"range": "C2:C11", "type": "whole", "operator": "between", "formula1": 0, "formula2": 1000})),
            c("data.validation", json!({"range": "F2:F11", "type": "date", "operator": "greaterOrEqual", "formula1": "1/1/2024"})),
            c(
                "data.validation",
                json!({"range": "G2:G11", "type": "time", "operator": "between", "formula1": "9:00", "formula2": "17:30"})
            ),
            c("data.validation", json!({"range": "H2:H11", "type": "list", "formula1": "Yes,No"})),
            c("data.validation", json!({"range": "I2:I11", "type": "list", "formula1": "=$B$2:$B$11"})),
        ]),
    );
    let book = wb.workbook().expect("a workbook");
    let entry =
        |a1: &str, input: &str| gridcraft_engine::cmd::data::check_validation(book, 0, CellRef::parse(a1).expect(a1), input).is_none();
    assert!(entry("C2", "500") && !entry("C2", "1001") && !entry("C2", "1.5"));
    assert!(entry("F2", "3/15/2024") && !entry("F2", "12/31/2023"));
    assert!(entry("G2", "12:00") && !entry("G2", "18:00"));
    assert!(entry("H2", "Yes") && !entry("H2", "Maybe"));
    assert!(entry("I2", "Cocoa") && !entry("I2", "Milk"));
    assert_eq!(validations(&wb).iter().map(|v| v.f1.as_str()).collect::<Vec<_>>(), ["0", "45292", "0.375", "\"Yes,No\"", "$B$2:$B$11"]);

    // A border preset GridCraft doesn't know is refused, not ignored.
    refused(&mut wb, json!([c("home.borders", json!({"range": "A1:D11", "preset": "everywhere"}))]), "parameters", "preset");
    must(&mut wb, json!([c("home.borders", json!({"range": "A1:D11", "preset": "thickOutside"}))]));
    // A link goes to the web, a mailbox or a cell: not to a file, a share or a script.
    for target in ["file:///etc/hosts", "\\\\server\\share\\book.xlsx", "javascript:alert(1)"] {
        refused(&mut wb, json!([c("insert.link", json!({"cell": "A2", "target": target}))]), "parameters", "can't link to");
    }
    fails(&mut wb, json!([c("insert.link", json!({"cell": "A2"}))]), "needs more parameters");
    must(&mut wb, json!([c("insert.link", json!({"cell": "A2", "target": "mailto:ann@example.com", "text": "Write to Ann"}))]));
    assert_eq!(show(&value(&wb, "Data", "A2")), "\"Write to Ann\"");
    must(&mut wb, json!([c("insert.link", json!({"cell": "A2", "remove": true})), set_on("Data", "A2", "North")]));
    assert!(wb.workbook().expect("a workbook").sheets[0].hyperlinks.is_empty());
    // A line style, a colour or a sort order GridCraft would read as another one is refused.
    refused(&mut wb, json!([c("home.borders", json!({"range": "A1:D11", "preset": "all", "style": "bold"}))]), "parameters", "no style");
    refused(&mut wb, json!([c("home.borders", json!({"range": "A1:D11", "preset": "all", "color": "red"}))]), "parameters", "#RRGGBB");
    refused(&mut wb, json!([c("sheet.tabColor", json!({"sheet": "Data", "color": "red"}))]), "parameters", "#RRGGBB");
    refused(&mut wb, json!([c("sheet.tabColor", json!({"sheet": "Data"}))]), "parameters", "needs `color`");
    refused(
        &mut wb,
        json!([c("data.sort", json!({"range": "A1:D11", "header": true, "keys": [{"column": "C", "order": "largest"}]}))]),
        "parameters",
        "\"asc\" or \"desc\"",
    );
    refused(&mut wb, json!([c("data.sort", json!({"range": "A1:D11", "keys": [{"col": "C"}]}))]), "parameters", "needs its `column`");
    // "descending" is read as "desc": the largest amount comes first.
    must(
        &mut wb,
        json!([
            c("sheet.tabColor", json!({"sheet": "Data", "color": "#C0504D"})),
            c("data.sort", json!({"range": "A1:D11", "header": true, "keys": [{"column": "C", "order": "Descending"}]})),
        ]),
    );
    let amounts: Vec<f64> = (2..=11).map(|row| number(&wb, "Data", &format!("C{row}"))).collect();
    assert!(amounts.windows(2).all(|pair| pair[0] >= pair[1]), "{amounts:?}");
    // Number formats: a name, a code, and a code Excel would refuse.
    must(&mut wb, json!([c("home.numberFormat", json!({"range": "D2:D11", "code": "[$€-407]#,##0.00"}))]));
    refused(&mut wb, json!([c("home.numberFormat", json!({"range": "D2:D11", "code": "0.00.00\"x"}))]), "number_format", "format");
}

#[test]
fn a_command_runs_on_the_sheet_it_names() {
    let mut wb = SheetsWorkbook::create().expect("create");
    sales(&mut wb);
    // The same rows on Calc, which stays the active sheet throughout.
    let rows = "Region\tProduct\tUnits\tPrice\nNorth\tTea\t10\t2.5\nSouth\tCoffee\t20\t3\nEast\tTea\t30\t2.5";
    must(&mut wb, json!([c("edit.paste", json!({"at": "A1", "text": rows}))]));
    let sheet = |wb: &SheetsWorkbook, index: usize| {
        let mut sheet = (*wb.workbook().expect("a workbook").sheets[index]).clone();
        sheet.name.clear();
        format!("{sheet:?}")
    };
    let calc = sheet(&wb, 1);
    // Each of these GridCraft would run on the active sheet whatever it names.
    let commands = [
        c("data.sort", json!({"range": "A1:D11", "header": true, "keys": [{"column": "C", "order": "desc"}]})),
        c("data.sortDescending", json!({"range": "A1:D11", "column": "D"})),
        c("data.sortAscending", json!({"range": "A1:D11", "column": "A"})),
        c("data.filter", json!({"range": "A1:D11"})),
        c("view.freezeTopRow", json!({})),
        c("view.freezePanes", json!({"cell": "B2"})),
        c("view.unfreezePanes", json!({})),
        c("home.hideRows", json!({"rows": "3:4"})),
        c("home.unhideRows", json!({"rows": "3:3"})),
        c("home.hideColumns", json!({"cols": "D:D"})),
        c("home.rowHeight", json!({"rows": "1:1", "height": 40})),
        c("home.columnWidth", json!({"cols": "A:A", "width": 120})),
        c("home.autofitColumnWidth", json!({"cols": "B:B"})),
        c("home.bold", json!({"range": "A1:D1", "on": true})),
        c("home.insertRows", json!({"rows": "2:2"})),
        c("cell.set", json!({"cell": "A2", "input": "new"})),
    ];
    for (how, name) in [("sheet", json!("Data")), ("sheet", json!(0)), ("sheet", json!("data")), ("prefix", json!("Data"))] {
        for command in &commands {
            let mut command = command.clone();
            if how == "sheet" {
                command["params"]["sheet"] = name.clone();
            } else if let Some(range) = command["params"].get("range").and_then(Value::as_str).map(str::to_string) {
                command["params"]["range"] = json!(format!("Data!{range}"));
            } else {
                continue;
            }
            let data = sheet(&wb, 0);
            must(&mut wb, json!([command.clone()]));
            assert_eq!(sheet(&wb, 1), calc, "{command} changed the active sheet, not the one it names");
            assert_eq!(wb.workbook().expect("a workbook").active_sheet(), 1, "{command} left another sheet active");
            let same = sheet(&wb, 0) == data;
            let id = command["id"].as_str().expect("an id");
            // Only a repeat of the same setting may leave the sheet as it was.
            assert!(!same || how != "sheet" || name != json!("Data") || id == "home.autofitColumnWidth", "{command} changed nothing");
        }
    }
    let new = |index: usize| {
        wb.workbook().expect("a workbook").sheets[index].cells.iter().filter(|(_, cell)| cell.value == Cell::text("new")).count()
    };
    assert_eq!((new(0), new(1)), (3, 0));
    // The editors' single commands go the same way, and a sheet that isn't there is refused by
    // name instead of the command running where the user happens to be.
    wb.run(
        wb.revision(),
        "data.sort",
        json!({"sheet": "Data", "range": "A1:D20", "header": true, "keys": [{"column": "C", "order": "asc"}]}),
    )
    .expect("a sort");
    assert_eq!(sheet(&wb, 1), calc);
    for command in [
        c("data.sort", json!({"sheet": "Nope", "range": "A1:D11", "keys": [{"column": "C"}]})),
        c("view.freezeTopRow", json!({"sheet": 7})),
        c("data.filter", json!({"range": "Nope!A1:D11"})),
    ] {
        let error = edit(&mut wb, json!([command.clone()])).expect_err("a sheet that isn't there");
        assert!(error.contains("sheet"), "{command}: {error}");
        assert_eq!(sheet(&wb, 1), calc, "{command}");
    }
    // Commands whose `sheet` is their subject still mean that sheet, and switching still switches.
    must(
        &mut wb,
        json!([c("sheet.tabColor", json!({"sheet": "Data", "color": "#FF0000"})), c("sheet.activate", json!({"sheet": "Data"}))]),
    );
    assert_eq!(wb.workbook().expect("a workbook").active_sheet(), 0);
}

// ----------------------------------------------------------------------------------- structure

#[test]
fn structure_edits_carry_formulas_names_rules_and_charts_along() {
    let mut wb = SheetsWorkbook::create().expect("create");
    rich(&mut wb);
    let rules = |wb: &SheetsWorkbook| -> Vec<String> {
        let book = wb.workbook().expect("a workbook");
        let mut out: Vec<String> = Vec::new();
        for cf in &book.sheets[0].cond_formats {
            let formula = match &cf.rule {
                gridcraft_model::CfRule::Expression { formula, .. } => formula.clone(),
                gridcraft_model::CfRule::CellIs { a, .. } => a.clone(),
                _ => String::new(),
            };
            out.push(format!("{} {formula}", cf.ranges[0].a1()).trim().to_string());
        }
        out.extend(book.sheets[0].validations.iter().map(|v| format!("{} {} {}", v.ranges[0].a1(), v.f1, v.f2.as_deref().unwrap_or("-"))));
        out.sort();
        out
    };
    assert_eq!(
        rules(&wb),
        ["B2:B11 \"Tea,Coffee,Cocoa\" -", "C2:C11 $C2>AVERAGE($C$2:$C$11)", "C2:C11 0 1000", "C2:C11 50", "D2:D11", "E2:E11"]
    );

    // A column before the data, then two rows inside it.
    must(&mut wb, json!([c("home.insertColumns", json!({"sheet": "Data", "cols": "B:B"}))]));
    must(&mut wb, json!([c("home.insertRows", json!({"sheet": "Data", "rows": "5:6"}))]));
    // Cell formulas, on the sheet and from the other one.
    assert_eq!(formula(&wb, "Data", "F2"), "D2*E2");
    assert_eq!(formula(&wb, "Data", "F13"), "D13*E13");
    assert_eq!(formula(&wb, "Calc", "A3"), "SUM(Data!F2:F13)");
    assert_eq!(number(&wb, "Calc", "A3"), 1760.0);
    assert_eq!(formula(&wb, "Data", "E17"), "SUM(FILTER(D2:D13,A2:A13=\"North\"))");
    assert_eq!(number(&wb, "Data", "E17"), 150.0);
    // Names.
    let outline = ask(&wb, json!({"op": "outline"}));
    let units = outline["names"].as_array().expect("names").iter().find(|n| n["name"] == "Units").expect("Units");
    assert_eq!(units["refersTo"], "=Data!$D$2:$D$13", "{units}");
    assert_eq!(number(&wb, "Calc", "A1"), 110.0);
    // Rules: the ranges moved and grew, and so did the references inside their formulas, so the
    // rule still compares each cell of the units column with that column's average.
    assert_eq!(
        rules(&wb),
        ["C2:C13 \"Tea,Coffee,Cocoa\" -", "D2:D13 $D2>AVERAGE($D$2:$D$13)", "D2:D13 0 1000", "D2:D13 50", "E2:E13", "F2:F13"]
    );
    let book = wb.workbook().expect("a workbook");
    let mut looks = gridcraft_engine::cf::CfCache::new();
    let mut lit = |a1: &str| looks.look(book, 0, CellRef::parse(a1).expect(a1)).is_some_and(|look| look.style.is_some());
    // Units over the average of 55 are 60 to 100, now in D9:D13; 10 to 50 are not.
    assert!(!lit("D2") && !lit("D8") && lit("D9") && lit("D13"));
    // The merge, the comments, the hidden row and the charts' series moved too.
    let data = &book.sheets[0];
    assert_eq!(data.merges.iter().map(|m| m.a1()).collect::<Vec<_>>(), ["H1:J2"]);
    assert_eq!(data.comments.keys().map(|k| k.a1()).collect::<Vec<_>>(), ["A1", "C1"]);
    assert!(data.rows.get(&19).is_some_and(|r| r.hidden) && data.rows.get(&17).is_none_or(|r| !r.hidden));
    assert_eq!(data.charts[0].series[0].values, "Data!$D$2:$D$13");
    assert_eq!(data.charts[0].series[0].categories.as_deref(), Some("Data!$C$2:$C$13"));

    // A rename reaches formulas, names, chart series and rules that read the sheet.
    must(
        &mut wb,
        json!([c(
            "home.conditionalFormat",
            json!({"sheet": "Calc", "range": "D2:D3", "rule": {"type": "expression", "formula": "=D2>Data!$D$2", "preset": "greenFill"}})
        )]),
    );
    must(&mut wb, json!([c("sheet.rename", json!({"sheet": "Data", "name": "Raw Data"}))]));
    assert_eq!(formula(&wb, "Calc", "A3"), "SUM('Raw Data'!F2:F13)");
    let book = wb.workbook().expect("a workbook");
    assert_eq!(book.sheets[0].charts[0].series[0].values, "'Raw Data'!$D$2:$D$13");
    assert!(
        matches!(&book.sheets[1].cond_formats[0].rule, gridcraft_model::CfRule::Expression { formula, .. } if formula == "D2>'Raw Data'!$D$2")
    );
    must(&mut wb, json!([c("sheet.rename", json!({"sheet": "Raw Data", "name": "Data"}))]));

    // Deleting what a formula reads leaves #REF! in the cell and in the rule; deleting rows
    // inside a range shrinks it.
    must(&mut wb, json!([c("home.deleteRows", json!({"sheet": "Data", "rows": "5:6"}))]));
    assert_eq!(formula(&wb, "Calc", "A3"), "SUM(Data!F2:F11)");
    must(&mut wb, json!([c("home.deleteColumns", json!({"sheet": "Data", "cols": "E:E"}))]));
    assert_eq!(formula(&wb, "Data", "E2"), "D2*#REF!");
    assert_eq!(value(&wb, "Calc", "A3"), Cell::Error(CellError::Ref));
    must(&mut wb, json!([c("home.deleteColumns", json!({"sheet": "Data", "cols": "D:D"}))]));
    assert_eq!(rules(&wb), ["C2:C11 \"Tea,Coffee,Cocoa\" -", "D2:D11"]);

    // Sorting moves whole rows, values and formulas together.
    let mut wb = SheetsWorkbook::create().expect("create");
    rich(&mut wb);
    must(
        &mut wb,
        json!([c("data.sort", json!({"sheet": "Data", "range": "A1:E11", "header": true, "keys": [{"column": "C", "order": "desc"}]}))]),
    );
    assert_eq!(
        (show(&value(&wb, "Data", "A2")), number(&wb, "Data", "C2"), number(&wb, "Data", "E2")),
        ("\"South\"".to_string(), 100.0, 300.0)
    );
    assert_eq!(formula(&wb, "Data", "E2"), "C2*D2");
    assert_eq!(number(&wb, "Calc", "A3"), 1760.0);
    // Rows and columns can't be pushed off the sheet, and the last cell takes a value.
    must(&mut wb, json!([set_on("Calc", "XFD1048576", "edge")]));
    fails(&mut wb, json!([c("home.insertRows", json!({"sheet": "Calc", "rows": "1:1"}))]), "home.insertRows");
    fails(&mut wb, json!([c("home.insertColumns", json!({"sheet": "Calc", "cols": "A:A"}))]), "home.insertColumns");
}

// --------------------------------------------------------------------------------------- files

#[test]
fn a_saved_workbook_reopens_the_same() {
    let mut wb = SheetsWorkbook::create().expect("create");
    rich(&mut wb);
    let before = fingerprint(&wb);
    for format in ["xlsx", "xlsm"] {
        let saved = wb.save_as(format).expect(format);
        assert!(saved.warnings.is_empty(), "{format}: {:?}", saved.warnings.iter().map(|w| w.code).collect::<Vec<_>>());
        let reopened = SheetsWorkbook::open(&format!("Book1.{format}"), &saved.bytes).expect("reopen");
        assert!(reopened.warnings().is_empty(), "{format}: {:?}", reopened.warnings().iter().map(|w| w.code).collect::<Vec<_>>());
        assert_same_workbook(&before, &fingerprint(&reopened), format);
        let links = |wb: &SheetsWorkbook| -> Vec<(String, String, Option<String>)> {
            let sheet = &wb.workbook().expect("a workbook").sheets[0];
            sheet.hyperlinks.iter().map(|(cell, link)| (cell.a1(), link.target.clone(), link.tooltip.clone())).collect()
        };
        assert_eq!(links(&reopened), links(&wb), "{format}");
        assert_eq!(links(&reopened).len(), 2, "{format}");
        // The charts still draw from the reopened file.
        let layout = reopened.layout(&LayoutRequest { sheet: Some(0) }).expect("layout");
        for chart in layout["charts"].as_array().expect("charts") {
            let request = RenderRequest {
                sheet: Some(0),
                chart: chart["id"].as_u64().expect("an id") as u32,
                width: 400.0,
                height: 300.0,
                scale: None,
                appearance: None,
            };
            assert!(reopened.chart_render(&request).expect("a drawing")["items"].as_array().is_some_and(|items| items.len() > 5));
        }
    }
    // What the file itself says: the list is a quoted literal, as Excel needs it, and the
    // circular formula and the text with a line break are there.
    let saved = wb.save_as("xlsx").expect("xlsx");
    let sheet = part(&saved.bytes, "xl/worksheets/sheet1.xml");
    assert!(sheet.contains("<formula1>\"Tea,Coffee,Cocoa\"</formula1>"), "the list validation isn't a literal list");
    assert!(sheet.contains("<f>B13</f>") && sheet.contains("$C2&gt;AVERAGE($C$2:$C$11)"));
    // A second save of the reopened file gives the same workbook again.
    let mut reopened = SheetsWorkbook::open("Book1.xlsx", &saved.bytes).expect("reopen");
    let again = reopened.save_as("xlsx").expect("xlsx");
    assert_same_workbook(&before, &fingerprint(&SheetsWorkbook::open("Book1.xlsx", &again.bytes).expect("reopen")), "a second save");

    // PDF: a document with pages, and the same pages for the same workbook.
    let pdf = wb.save_as("pdf").expect("pdf");
    assert!(pdf.bytes.starts_with(b"%PDF-1.") && pdf.bytes.ends_with(b"%%EOF\n"), "not a whole PDF");
    assert!(pdf.pages.is_some_and(|pages| pages >= 2), "{:?} pages", pdf.pages);
    // Formats Senko doesn't write are refused by name.
    for format in ["ods", "html", "xls", "json", ""] {
        let error = wb.save_as(format).expect_err(format);
        assert_eq!(error.code, ErrorCode::Invalid, "{format}: {error:?}");
    }
    assert_same_workbook(&before, &fingerprint(&wb), "saving");
}

#[test]
fn csv_and_tsv_hold_one_sheet_and_say_what_they_drop() {
    let mut wb = SheetsWorkbook::create().expect("create");
    rich(&mut wb);
    must(&mut wb, json!([c("sheet.activate", json!({"sheet": "Calc"}))]));
    let csv = wb.save_as("csv").expect("csv");
    // The active sheet, values as shown, and a warning for each thing a CSV can't hold.
    let text = String::from_utf8(csv.bytes.clone()).expect("UTF-8");
    assert!(
        text.starts_with("110,,Item,Qty,,Key,Val\r\nRegion,,Pen,3,,a,1\r\n")
            || text.starts_with("110,,Item,Qty,,Key,Val\nRegion,,Pen,3,,a,1\n"),
        "{text:?}"
    );
    let codes: Vec<&str> = csv.warnings.iter().map(|w| w.code).collect();
    assert!(codes.contains(&"csv_other_sheets") && codes.contains(&"csv_formulas_as_values"), "{codes:?}");

    must(&mut wb, json!([c("sheet.activate", json!({"sheet": "Data"}))]));
    let tsv = wb.save_as("tsv").expect("tsv");
    let text = String::from_utf8(tsv.bytes).expect("UTF-8");
    let first: Vec<&str> = text.lines().next().expect("a line").split('\t').collect();
    assert_eq!(&first[..5], ["Region", "Product", "Units", "Price", "Revenue"]);
    // Every cell is written as it shows, as Excel writes a text file: money with its sign and
    // the units with their `u`; the date and the time are a date and a time.
    assert!(text.contains("North\tTea\t10 u\t$2.50\t$25.00"), "{text}");
    assert!(text.contains("\n3/15/2023\t12:30\t"), "{text}");
    // A field with a line break or a quote is quoted, and reads back as it was.
    let mut odd = SheetsWorkbook::create().expect("create");
    must(
        &mut odd,
        json!([
            set("A1", "a,b"),
            set("B1", "say \"hi\""),
            set("C1", "two\nlines"),
            set("A2", "'007"),
            set("B2", "😀 שלום"),
            set("C2", "=1/0")
        ]),
    );
    let csv = odd.save_as("csv").expect("csv");
    assert_eq!(
        String::from_utf8_lossy(&csv.bytes).replace("\r\n", "\n"),
        "\"a,b\",\"say \"\"hi\"\"\",\"two\nlines\"\n007,😀 שלום,#DIV/0!\n"
    );
    let back = SheetsWorkbook::open("odd.csv", &csv.bytes).expect("reopen");
    assert_eq!((show(&value(&back, "odd", "A1")), show(&value(&back, "odd", "C1"))), ("\"a,b\"".to_string(), "\"two\nlines\"".to_string()));

    // A CSV file open for editing is one sheet: cell edits are saved, and an edit that would
    // add a sheet is refused, because saving it would write the new sheet over the data.
    let data = wb.save_as("csv").expect("csv");
    let mut file = SheetsWorkbook::open("Data.csv", &data.bytes).expect("open");
    assert_eq!(ask(&file, json!({"op": "outline"}))["sheets"].as_array().map(Vec::len), Some(1));
    for format in ["csv", "tsv"] {
        let mut file = SheetsWorkbook::open(
            &format!("Data.{format}"),
            &if format == "csv" { data.bytes.clone() } else { wb.save_as("tsv").expect("tsv").bytes },
        )
        .expect("open");
        refused(&mut file, json!([c("home.insertSheet", json!({"name": "Two"}))]), "one_sheet", &format!(".{format}"));
        refused(&mut file, json!([set("A1", "x"), c("sheet.move", json!({"sheet": 0, "to": 1, "copy": true}))]), "one_sheet", "one sheet");
        let add = [Command { id: "home.insertSheet".into(), params: json!({"name": "Two"}) }];
        let error = file.prepare_edit(file.revision(), &add).expect_err("a second sheet in a text file");
        assert!(error.message.contains("one sheet"), "{error:?}");
    }
    // Dates, times, money and percentages in a text file are written back as they read, not as
    // the numbers behind them.
    let source = "Date,Time,Price,Share,Big,Plain\r\n3/15/2023,12:30,$5.00,50%,\"1,234.50\",0.1234567890123\r\n";
    let mut typed = SheetsWorkbook::open("typed.csv", source.as_bytes()).expect("open");
    assert_eq!((number(&typed, "typed", "A2"), number(&typed, "typed", "D2")), (45_000.0, 0.5));
    let revision = typed.revision();
    let written = typed
        .prepare_edit(revision, &[Command { id: "cell.set".into(), params: json!({"cell": "G1", "input": "Note"}) }])
        .expect("prepare");
    assert_eq!(String::from_utf8_lossy(&written), source.replace("Plain\r\n", "Plain,Note\r\n").replace("0123\r\n", "0123,\r\n"));
    typed.cancel_edit().expect("cancel");

    let revision = file.revision();
    let change = [
        Command { id: "cell.set".into(), params: json!({"cell": "A2", "input": "Northwest"}) },
        Command { id: "cell.set".into(), params: json!({"cell": "F1", "input": "=1+1"}) },
    ];
    let bytes = file.prepare_edit(revision, &change).expect("prepare");
    let text = String::from_utf8(bytes).expect("UTF-8");
    assert!(text.starts_with("Region,Product,Units,Price,Revenue,2") && text.contains("\nNorthwest,Tea,10 u,$2.50,$25.00"), "{text}");
    file.commit_edit(revision).expect("commit");
    assert_eq!(show(&value(&file, "Data", "A2")), "\"Northwest\"");
    // The edit's summary says what of it the text file won't hold.
    let summary = ask(&file, json!({"op": "summarize", "before": revision}));
    assert_eq!(summary["notSaved"], json!(["formulas (saved as their values)"]), "{summary}");
    assert!(
        summary["summary"].as_str().is_some_and(|text| text.ends_with(
            " This is a .csv file, which holds one sheet's values as text. Not kept when it is saved: formulas (saved as their values)."
        )),
        "{summary}"
    );
    let revision = file.revision();
    must(
        &mut file,
        json!([
            set("A3", "Southeast"),
            c("home.bold", json!({"range": "A1:E1", "on": true})),
            c("home.columnWidth", json!({"cols": "A", "width": 200})),
            c("insert.chart", json!({"range": "B1:C11", "type": "column"})),
            c("home.conditionalFormat", json!({"range": "C2:C11", "type": "colorScale"})),
            c("review.newNote", json!({"cell": "B1", "text": "Kept?"})),
            c("insert.link", json!({"cell": "A2", "target": "https://example.com"})),
            c("formulas.defineName", json!({"name": "Units", "refersTo": "=Data!$C$2:$C$11"})),
        ]),
    );
    let summary = ask(&file, json!({"op": "summarize", "before": revision}));
    assert_eq!(
        summary["notSaved"],
        json!(["cell formats", "column widths", "charts", "conditional formats", "comments and notes", "links", "defined names"]),
        "{summary}"
    );
    // Values alone are all kept, and a workbook file keeps everything: nothing to say.
    let revision = file.revision();
    must(&mut file, json!([set("A4", "Far East"), set("C4", "31")]));
    let summary = ask(&file, json!({"op": "summarize", "before": revision}));
    assert!(summary.get("notSaved").is_none() && !summary["summary"].as_str().unwrap_or_default().contains("csv"), "{summary}");
    let revision = wb.revision();
    must(&mut wb, json!([c("home.bold", json!({"range": "A1:E1", "on": false})), set("F1", "=1+1")]));
    assert!(ask(&wb, json!({"op": "summarize", "before": revision})).get("notSaved").is_none());
}

/// What belongs to a cell goes where the cell goes, and what is read from a cell can be written
/// back as it was read.
#[test]
fn what_a_cell_holds_travels_with_it_and_reads_back() {
    let mut wb = SheetsWorkbook::create().expect("create");
    sales(&mut wb);
    must(
        &mut wb,
        json!([
            c("sheet.activate", json!({"sheet": "Data"})),
            c("review.newNote", json!({"cell": "A2", "text": "first North row"})),
            c("review.newComment", json!({"cell": "C11", "text": "the largest", "author": "Ann"})),
            c("insert.link", json!({"cell": "B3", "target": "https://example.com/coffee"})),
            c("data.sort", json!({"range": "A1:D11", "header": true, "keys": [{"column": "C", "order": "desc"}]})),
        ]),
    );
    // The row with 100 units is first now, and the row with 10 last: their note, comment and
    // link went with them.
    let data = &wb.workbook().expect("a workbook").sheets[0];
    let mut notes: Vec<(String, &str)> = data.comments.iter().map(|(cell, note)| (cell.a1(), note.text.as_str())).collect();
    notes.sort();
    assert_eq!(notes, [("A11".to_string(), "first North row"), ("C2".to_string(), "the largest")]);
    assert_eq!(data.hyperlinks.keys().map(|cell| cell.a1()).collect::<Vec<_>>(), ["B10"]);
    assert_eq!((number(&wb, "Data", "C2"), number(&wb, "Data", "C10"), number(&wb, "Data", "C11")), (100.0, 20.0, 10.0));

    // Text typed with an apostrophe reads back with it, so writing what was read keeps it text.
    must(&mut wb, json!([set("F1", "'007"), set("F2", "'=SUM(1,2)"), set("F3", "'3/15/2023"), set("F4", "plain"), set("F5", "12")]));
    for (cell, input, shown) in [
        ("F1", "'007", "\"007\""),
        ("F2", "'=SUM(1,2)", "\"=SUM(1,2)\""),
        ("F3", "'3/15/2023", "\"3/15/2023\""),
        ("F4", "plain", "\"plain\""),
        ("F5", "12", "12"),
    ] {
        let read = must(&mut wb, json!([c("cell.get", json!({"cell": cell}))]));
        let read = read["results"][0]["input"].as_str().expect("an input").to_string();
        assert_eq!(read, input, "{cell}");
        must(&mut wb, json!([set(cell, &read)]));
        assert_eq!(show(&value(&wb, "Data", cell)), shown, "{cell} written back as read");
    }

    // Text that doesn't fit on the sheet is refused whole, not cut at the edge.
    fails(&mut wb, json!([c("edit.paste", json!({"at": "XFD1", "text": "a\tb"}))]), "doesn't fit on the sheet");
    fails(&mut wb, json!([c("edit.paste", json!({"at": "A1048576", "text": "a\nb"}))]), "doesn't fit on the sheet");
    must(&mut wb, json!([c("edit.paste", json!({"at": "XFC1048576", "text": "a\tb"}))]));
    assert_eq!(show(&value(&wb, "Data", "XFD1048576")), "\"b\"");

    // In an editor, cells cut and pasted elsewhere take the rules and charts that read them along.
    must(
        &mut wb,
        json!([
            c(
                "home.conditionalFormat",
                json!({"range": "A2:A11", "rule": {"type": "expression", "formula": "=$C2>50", "preset": "greenFill"}})
            ),
            c("data.validation", json!({"range": "H2", "type": "list", "formula1": "=$B$2:$B$11"})),
            c("insert.chart", json!({"range": "C1:C11", "type": "column"})),
        ]),
    );
    for (id, params) in [("edit.cut", json!({"range": "B1:C11"})), ("edit.paste", json!({"at": "J1"}))] {
        let revision = wb.revision();
        wb.run(revision, id, params).expect(id);
    }
    let data = &wb.workbook().expect("a workbook").sheets[0];
    let rule = data.cond_formats.iter().find_map(|cf| match &cf.rule {
        gridcraft_model::CfRule::Expression { formula, .. } => Some(formula.as_str()),
        _ => None,
    });
    assert_eq!(rule, Some("$K2>50"));
    assert_eq!(data.validations.iter().map(|dv| dv.f1.as_str()).collect::<Vec<_>>(), ["$J$2:$J$11"]);
    assert!(data.charts[0].series.iter().all(|series| series.values.contains("$K$2:$K$11")), "{:?}", data.charts[0].series);
}

// ------------------------------------------------------------------------------------- history

#[test]
fn undo_and_redo_walk_the_whole_history() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let mut states = vec![fingerprint(&wb)];
    sales(&mut wb);
    states.push(fingerprint(&wb));
    let steps = [
        json!([
            c("sheet.activate", json!({"sheet": "Data"})),
            set("E1", "Revenue"),
            set("E2", "=C2*D2"),
            c("edit.fillDown", json!({"range": "E2:E11"}))
        ]),
        json!([c("formulas.defineName", json!({"name": "Units", "refersTo": "=Data!$C$2:$C$11"})), set_on("Calc", "A1", "=SUM(Units)")]),
        json!([
            c("home.bold", json!({"range": "A1:E1", "on": true})),
            c("home.fillColor", json!({"range": "A1:E1", "color": "#FFFF00"})),
            c("home.numberFormat", json!({"range": "D2:E11", "format": "Currency"}))
        ]),
        json!([
            c("home.mergeCenter", json!({"range": "G1:I2"})),
            c("view.freezePanes", json!({"cell": "B2"})),
            c("home.columnWidth", json!({"cols": "A:A", "width": 120}))
        ]),
        json!([
            c(
                "home.conditionalFormat",
                json!({"range": "C2:C11", "rule": {"type": "expression", "formula": "=$C2>50", "preset": "greenFill"}})
            ),
            c("data.validation", json!({"range": "B2:B11", "type": "list", "formula1": "Tea,Coffee,Cocoa"}))
        ]),
        json!([
            c("review.newComment", json!({"cell": "A1", "text": "Check"})),
            c("insert.chart", json!({"range": "B1:C11", "type": "column", "at": "K2"}))
        ]),
        json!([c("home.formatAsTable", json!({"sheet": "Calc", "range": "C1:D3", "name": "Tiny"}))]),
        json!([c("home.insertRows", json!({"sheet": "Data", "rows": "3:4"}))]),
        json!([c("home.insertColumns", json!({"sheet": "Data", "cols": "B:B"}))]),
        json!([c("data.sort", json!({"sheet": "Data", "range": "A1:F13", "header": true, "keys": [{"column": "D", "order": "desc"}]}))]),
        json!([c("home.deleteColumns", json!({"sheet": "Data", "cols": "E:E"}))]),
        json!([c("sheet.rename", json!({"sheet": "Data", "name": "Raw Data"}))]),
        json!([c("home.insertSheet", json!({"name": "New"})), set("A1", "='Raw Data'!A1")]),
        json!([c("home.deleteSheet", json!({"sheet": "Calc"}))]),
    ];
    for step in &steps {
        must(&mut wb, step.clone());
        states.push(fingerprint(&wb));
    }
    // Every batch is one step: undo goes back through each state to the empty workbook, and one
    // more undo is refused without changing anything.
    let undo = |wb: &mut SheetsWorkbook, id: &str| wb.run(wb.revision(), id, json!({}));
    for at in (0..states.len() - 1).rev() {
        undo(&mut wb, "edit.undo").unwrap_or_else(|e| panic!("undo to state {at}: {e:?}"));
        assert_same_workbook(&states[at], &fingerprint(&wb), &format!("undo to state {at}"));
    }
    let _ = undo(&mut wb, "edit.undo");
    assert_same_workbook(&states[0], &fingerprint(&wb), "an undo with nothing to undo");
    for (at, state) in states.iter().enumerate().skip(1) {
        undo(&mut wb, "edit.redo").unwrap_or_else(|e| panic!("redo to state {at}: {e:?}"));
        assert_same_workbook(state, &fingerprint(&wb), &format!("redo to state {at}"));
    }
    let _ = undo(&mut wb, "edit.redo");
    assert_same_workbook(states.last().expect("a state"), &fingerprint(&wb), "a redo with nothing to redo");
    // The file written after the walk is the one written before it would have been.
    let saved = wb.save_as("xlsx").expect("save");
    let reopened = SheetsWorkbook::open("Book1.xlsx", &saved.bytes).expect("reopen");
    assert_same_workbook(states.last().expect("a state"), &fingerprint(&reopened), "saving after the walk");
    // An edit may not undo or redo: the history is the user's.
    refused(&mut wb, json!([c("edit.undo", json!({}))]), "history", "edit.undo");
}

// ------------------------------------------------------------------------------------- batches

#[test]
fn a_batch_is_all_or_nothing_and_says_which_command_failed() {
    let mut wb = SheetsWorkbook::create().expect("create");
    sales(&mut wb);
    let before = fingerprint(&wb);
    // The third command fails: the two before it are undone and the failure names it.
    fails(
        &mut wb,
        json!([set("A1", "1"), set("A2", "2"), c("home.fontSize", json!({"range": "A1", "size": -1})), set("A3", "3")]),
        "Command 3 of 4 (`home.fontSize`) failed, so nothing was changed",
    );
    fails(
        &mut wb,
        json!([c("sheet.rename", json!({"sheet": "Calc", "name": "X"})), c("home.insertSheet", json!({"name": "x"}))]),
        "Command 2 of 2 (`home.insertSheet`) failed, so nothing was changed",
    );
    fails(&mut wb, json!([set("A1", "1"), set("A2", "=1+")]), "Command 2 of 2 (`cell.set`) failed, so nothing was changed");
    assert_same_workbook(&before, &fingerprint(&wb), "a failed batch");
    // One refused command refuses the batch, and the check lists every refusal with its place.
    let mixed = json!([
        set("A1", "1"),
        c("file.open", json!({})),
        set("A2", "2"),
        c("insert.pivotTable", json!({})),
        c("no.such", json!({})),
        c("edit.copy", json!({"range": "A1"}))
    ]);
    let checked = check(&wb, &mixed);
    assert_eq!(checked["allowed"], false);
    let listed: Vec<(u64, &str, &str)> = checked["refused"]
        .as_array()
        .expect("refused")
        .iter()
        .map(|r| (r["index"].as_u64().expect("an index"), r["id"].as_str().expect("an id"), r["reason"].as_str().expect("a reason")))
        .collect();
    assert_eq!(
        listed,
        [(1, "file.open", "blocked"), (3, "insert.pivotTable", "not_allowed"), (4, "no.such", "unknown"), (5, "edit.copy", "clipboard")]
    );
    assert!(checked["message"].as_str().is_some_and(|m| m.starts_with("Command 2: ") && m.contains("3 other commands")), "{checked}");
    refused(&mut wb, mixed, "blocked", "file.open");
    // A paste must bring its own text; a path is refused wherever it hides.
    refused(&mut wb, json!([c("edit.paste", json!({"at": "A1"}))]), "clipboard", "text");
    refused(&mut wb, json!([c("cell.set", json!({"cell": "A1", "input": "x", "extra": {"path": "/etc/passwd"}}))]), "path", "path");
    // From 1 to 256 commands, on the current revision.
    let many: Vec<Value> = (0..257).map(|i| set(&format!("A{}", i + 1), "x")).collect();
    let error = wb.agent(&json!({"op": "check_edit", "commands": many})).expect_err("257 commands");
    assert!(error.message.contains("1 to 256"), "{error:?}");
    let batch: Vec<Command> = serde_json::from_value(json!(many)).expect("a batch");
    assert!(wb.edit(wb.revision(), &batch).expect_err("257 commands").message.contains("1 to 256"));
    assert!(wb.edit(wb.revision(), &[]).expect_err("no commands").message.contains("1 to 256"));
    let stale = wb.edit(wb.revision() + 7, &batch[..1]).expect_err("a stale revision");
    assert_eq!(stale.code, ErrorCode::Stale, "{stale:?}");
    assert_same_workbook(&before, &fingerprint(&wb), "refused batches");
    // 256 commands run as one step and one undo takes them all back.
    let revision = wb.revision();
    must(&mut wb, json!(many[..256]));
    assert_eq!(wb.revision(), revision + 1);
    assert_eq!(show(&value(&wb, "Calc", "A256")), "\"x\"");
    wb.run(wb.revision(), "edit.undo", json!({})).expect("undo");
    assert_same_workbook(&before, &fingerprint(&wb), "undoing 256 commands");

    // The answer lists one result per command, and long ones are cut to fit, never dropped.
    let gets: Vec<Value> = (0..100).map(|_| c("cell.get", json!({"sheet": "Data", "cell": "A1"}))).collect();
    let answer = must(&mut wb, json!(gets));
    let results = answer["results"].as_array().expect("results");
    assert_eq!(results.len(), 100);
    assert_eq!(results[0]["value"], "Region");
    assert!(results.iter().any(|r| r.get("omitted").is_some()) && answer.to_string().len() < 40 * 1024);
    // `summarize` says what an edit changed.
    let revision = wb.revision();
    must(&mut wb, json!([set_on("Data", "C2", "11"), set_on("Data", "A12", "Total"), set_on("Data", "C12", "=SUM(C2:C11)")]));
    let summary = ask(&wb, json!({"op": "summarize", "before": revision}));
    let text = summary.to_string();
    assert!(text.contains("C12") && text.contains("Data"), "{summary}");
}

// --------------------------------------------------------------------------------------- sizes

#[test]
fn tens_of_thousands_of_formulas_fill_recalculate_and_survive_a_save() {
    let mut wb = SheetsWorkbook::create().expect("create");
    // A 20,000-step chain, 10,000 formulas beside it, and a wide block of 10,000 more.
    must(
        &mut wb,
        json!([
            set("A1", "1"),
            set("A2", "=A1+1"),
            c("edit.fillDown", json!({"range": "A2:A20000"})),
            set("B1", "=A1*2"),
            c("edit.fillDown", json!({"range": "B1:B10000"})),
            set("D1", "=$A1+COLUMN()"),
            c("edit.fillRight", json!({"range": "D1:M1"})),
            c("edit.fillDown", json!({"range": "D1:M1000"})),
            set("C1", "=SUM(A:A)"),
            set("C2", "=SUM(D1:M1000)"),
            set("C3", "=COUNTIF(B:B,\">10000\")"),
        ]),
    );
    assert_eq!(number(&wb, "Sheet1", "A20000"), 20_000.0);
    assert_eq!(number(&wb, "Sheet1", "B10000"), 20_000.0);
    assert_eq!(number(&wb, "Sheet1", "C1"), 200_010_000.0);
    // Row r, column c holds r + c: 10 columns (4 to 13) of rows 1 to 1,000.
    assert_eq!(number(&wb, "Sheet1", "C2"), 10.0 * 500_500.0 + 1000.0 * (4..=13).sum::<i32>() as f64);
    assert_eq!(number(&wb, "Sheet1", "C3"), 5_000.0);
    // One change at the head of the chain reaches the end of everything.
    must(&mut wb, json!([set("A1", "5")]));
    assert_eq!(number(&wb, "Sheet1", "A20000"), 20_004.0);
    assert_eq!(number(&wb, "Sheet1", "C1"), 200_010_000.0 + 4.0 * 20_000.0);
    // A row above 40,000 formulas moves them all.
    must(&mut wb, json!([c("home.insertRows", json!({"rows": "1:1"}))]));
    assert_eq!(formula(&wb, "Sheet1", "A20001"), "A20000+1");
    assert_eq!(formula(&wb, "Sheet1", "M1001"), "$A1001+COLUMN()");
    assert_eq!(number(&wb, "Sheet1", "A20001"), 20_004.0);
    // Saved and reopened, the formulas and their values are the same.
    let saved = wb.save_as("xlsx").expect("save");
    let reopened = SheetsWorkbook::open("Big.xlsx", &saved.bytes).expect("reopen");
    assert_eq!(formula(&reopened, "Sheet1", "B10001"), "A10001*2");
    assert_eq!(number(&reopened, "Sheet1", "B10001"), 20_008.0);
    assert_eq!(number(&reopened, "Sheet1", "C2"), number(&wb, "Sheet1", "C2"));
    assert_eq!(reopened.workbook().expect("a workbook").sheets[0].cells.len(), wb.workbook().expect("a workbook").sheets[0].cells.len());
    // Formulas past what a phone can open again (about a million characters of them) are a
    // limit the save names; the workbook stays open and one undo brings it back under.
    must(
        &mut wb,
        json!([
            set("N2", "=$A2+COLUMN()+ROW()"),
            c("edit.fillRight", json!({"range": "N2:AZ2"})),
            c("edit.fillDown", json!({"range": "N2:AZ1001"}))
        ]),
    );
    let error = wb.save_as("xlsx").expect_err("too many formulas for a save");
    assert_eq!(error.code, ErrorCode::Limit, "{error:?}");
    assert!(error.message.contains("more formulas than this device can hold"), "{error:?}");
    wb.run(wb.revision(), "edit.undo", json!({})).expect("undo");
    wb.save_as("xlsx").expect("a save under the limit");
    // And three undos empty the sheet again.
    for _ in 0..3 {
        wb.run(wb.revision(), "edit.undo", json!({})).expect("undo");
    }
    assert_eq!(wb.workbook().expect("a workbook").sheets[0].cells.len(), 0);
}

#[test]
fn a_paste_as_large_as_an_edit_may_be_lands_whole() {
    let mut wb = SheetsWorkbook::create().expect("create");
    // 1,500 rows of 100 cells, close to the megabyte an edit may carry.
    let text: String =
        (0..1500).map(|r| (0..100).map(|col| format!("{}", r * 100 + col)).collect::<Vec<_>>().join("\t")).collect::<Vec<_>>().join("\n");
    assert!(text.len() > 900_000 && text.len() < 1_048_576, "{}", text.len());
    let started = std::time::Instant::now();
    must(&mut wb, json!([c("edit.paste", json!({"at": "A1", "text": text})), set("CX1", "=SUM(A1:CV1500)")]));
    assert_eq!(number(&wb, "Sheet1", "CV1500"), 149_999.0);
    assert_eq!(number(&wb, "Sheet1", "CX1"), 149_999.0 * 150_000.0 / 2.0);
    // It used to take 40 s in a test build, reading 4,000 cells around every pasted cell.
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "the paste took {:?}", started.elapsed());
    // Wide and tall ranges at the sheet's edges read and write.
    must(
        &mut wb,
        json!([
            c("home.insertSheet", json!({"name": "Edges"})),
            set("A1048576", "7"),
            set("XFD1", "8"),
            set("B1", "=SUM(A:A)+SUM(1:1048576)-SUM(B1:B1)")
        ]),
    );
    // With cells in both far corners, the whole sheet is more cells than GridCraft lets one
    // formula read (16 times its cell limit), and it says so before it looks for the loop.
    assert_eq!(show(&value(&wb, "Edges", "B1")), "#CALC!");
    must(&mut wb, json!([set("B1", "=SUM(A:A)+SUM(1:1)-SUM(B1:B1)")]));
    assert_eq!(show(&value(&wb, "Edges", "B1")), "#CIRC!");
    must(&mut wb, json!([set("B1", "=SUM(A:A)+SUM(C1:XFD1)+COUNTA(C:XFD)")]));
    assert_eq!(number(&wb, "Edges", "B1"), 7.0 + 8.0 + 1.0);
    // What would run off the sheet is a refusal or an error value, not a wrap-around.
    must(&mut wb, json!([set("XFC2", "1"), set("XFD2", "=XFC2*2")]));
    assert_eq!(number(&wb, "Edges", "XFD2"), 2.0);
    must(&mut wb, json!([set("A3", "=A1048577+XFE1")]));
    assert_eq!(show(&value(&wb, "Edges", "A3")), "#NAME?");
    must(&mut wb, json!([set("A5", "=SEQUENCE(1048576,2)"), set("A7", "=REPT(\"x\",32768)")]));
    assert!(matches!(value(&wb, "Edges", "A5"), Cell::Error(_)), "{:?}", value(&wb, "Edges", "A5"));
    assert!(matches!(value(&wb, "Edges", "A7"), Cell::Error(_)), "{:?}", value(&wb, "Edges", "A7"));
}

/// A column of lookups into one table reads the table once for them all: each of 3,000
/// whole-column lookups into 10,000 rows used to copy the whole table out of the sheet.
#[test]
fn a_column_of_lookups_reads_its_table_once() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let rows: String = (1..=10_000).map(|i| format!("{i}\tname {i}\t{}\n", i * 3)).collect();
    let started = std::time::Instant::now();
    must(
        &mut wb,
        json!([
            c("edit.paste", json!({"at": "A1", "text": rows})),
            set("E1", "=VLOOKUP(A1,A:C,3,FALSE)"),
            c("edit.fillDown", json!({"range": "E1:E1000"})),
            set("F1", "=INDEX(B:B,MATCH(A1*10,A:A,0))"),
            c("edit.fillDown", json!({"range": "F1:F1000"})),
            set("G1", "=XLOOKUP(\"name \"&A1,B:B,C:C)"),
            c("edit.fillDown", json!({"range": "G1:G1000"})),
        ]),
    );
    assert_eq!(number(&wb, "Sheet1", "E1000"), 3_000.0);
    assert_eq!(show(&value(&wb, "Sheet1", "F1000")), "\"name 10000\"");
    assert_eq!(number(&wb, "Sheet1", "G1000"), 3_000.0);
    // A change in the table reaches every lookup that reads it.
    must(&mut wb, json!([set("C1000", "-1"), set("B10000", "last")]));
    assert_eq!((number(&wb, "Sheet1", "E1000"), number(&wb, "Sheet1", "G1000")), (-1.0, -1.0));
    assert_eq!(show(&value(&wb, "Sheet1", "F1000")), "\"last\"");
    assert_eq!(number(&wb, "Sheet1", "E999"), 2_997.0);
    assert!(started.elapsed() < std::time::Duration::from_secs(30), "the lookups took {:?}", started.elapsed());
}

/// Ranges that grow with their row are quadratic work for the calculator: 20,000 running sums
/// read 200 million cells.
#[test]
#[ignore = "minutes in a test build: every running sum reads all the cells above it"]
fn running_sums_and_whole_column_lookups_stay_correct_at_size() {
    let mut wb = SheetsWorkbook::create().expect("create");
    must(
        &mut wb,
        json!([
            set("A1", "1"),
            set("A2", "=A1+1"),
            c("edit.fillDown", json!({"range": "A2:A50000"})),
            set("B1", "=SUM(A$1:A1)"),
            c("edit.fillDown", json!({"range": "B1:B20000"})),
            set("C1", "=VLOOKUP(A1,A:B,2,FALSE)"),
            c("edit.fillDown", json!({"range": "C1:C5000"})),
        ]),
    );
    assert_eq!(number(&wb, "Sheet1", "A50000"), 50_000.0);
    assert_eq!(number(&wb, "Sheet1", "B20000"), 20_000.0 * 20_001.0 / 2.0);
    assert_eq!(number(&wb, "Sheet1", "C5000"), 5_000.0 * 5_001.0 / 2.0);
}
