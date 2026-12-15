//! Writes the Excel for the web kit into `src/shared/sheets/excel-check/` (see its README): the
//! test workbooks in `files/` opened and saved by Senko on GridCraft, one untouched control copy
//! of the macro workbook, plus workbooks built with GridCraft commands.
//! cargo run --example make_excel_check             writes the kit
//! cargo run --example make_excel_check -- --check  regenerates into a temp folder and compares
//!                                                  the bytes with the committed kit
use senko_sheets_engine::{Command, SheetsWorkbook};
use serde_json::json;
use std::path::{Path, PathBuf};

/// How many .xlsx and .xlsm files the kit holds.
const KIT_FILES: usize = 15;

/// The inputs in `files/`, each opened and saved by Senko under its kit name. The numbers are
/// fixed here, so adding a file to `files/` can't renumber the kit.
const SAVED: [(&str, &str); 8] = [
    ("f01-values.xlsx", "k01-f01-values"),
    ("f02-formulas.xlsx", "k02-f02-formulas"),
    ("f03-formats.xlsx", "k03-f03-formats"),
    ("f04-layout.xlsx", "k04-f04-layout"),
    ("f05-macro.xlsm", "k05-f05-macro"),
    ("f06-names.xlsx", "k06-f06-names"),
    ("f07-unicode.xlsx", "k07-f07-unicode"),
    ("f08-data.csv", "k08-f08-data"),
];

type Failure = Box<dyn std::error::Error>;

fn shared(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../sheets").join(rel)
}

fn cmd(id: &str, params: serde_json::Value) -> Command {
    Command { id: id.into(), params }
}

fn built(out: &Path, name: &str, steps: Vec<Command>) -> Result<(), Failure> {
    let mut wb = SheetsWorkbook::create()?;
    wb.edit(1, &steps)?;
    let saved = wb.save_as("xlsx")?;
    std::fs::write(out.join(format!("{name}.xlsx")), saved.bytes)?;
    Ok(())
}

fn is_kit_file(name: &str) -> bool {
    name.starts_with('k') && (name.ends_with(".xlsx") || name.ends_with(".xlsm"))
}

fn kit_files(dir: &Path) -> Result<Vec<String>, Failure> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name().into_string().map_err(|n| format!("{n:?} is not a UTF-8 file name"))?;
        if is_kit_file(&name) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Writes the whole kit into `out`, after removing any old kit files there.
fn generate(out: &Path) -> Result<(), Failure> {
    std::fs::create_dir_all(out)?;
    for stale in kit_files(out)? {
        std::fs::remove_file(out.join(stale))?;
    }
    for (input, kit_name) in SAVED {
        let bytes = std::fs::read(shared(&format!("files/{input}")))?;
        let mut wb = SheetsWorkbook::open(input, &bytes)?;
        let format = if input.ends_with(".xlsm") { "xlsm" } else { "xlsx" };
        let saved = wb.save_as(format)?;
        std::fs::write(out.join(format!("{kit_name}.{format}")), saved.bytes)?;
    }
    // The control: the original macro workbook, byte for byte, never saved by Senko.
    std::fs::copy(shared("files/f05-macro.xlsm"), out.join("k05a-control-macro.xlsm"))?;
    built(
        out,
        "k09-formulas-and-formats",
        vec![
            cmd("range.setValues", json!({"range": "A1", "values": [[1, 2.5, "text"], [3, -4.25, true]]})),
            cmd("cell.set", json!({"cell": "D1", "input": "=SUM(A1:B2)"})),
            cmd("cell.set", json!({"cell": "D2", "input": "=AVERAGE(A1:A2)"})),
            cmd("home.numberFormat", json!({"range": "B1:B2", "code": "#,##0.00;[Red]-#,##0.00"})),
            cmd("cell.set", json!({"cell": "E1", "input": "45000"})),
            cmd("home.numberFormat", json!({"range": "E1", "code": "dddd, mmmm d, yyyy"})),
        ],
    )?;
    built(
        out,
        "k10-dynamic-array",
        vec![cmd("cell.set", json!({"cell": "A1", "input": "=SEQUENCE(5)"})), cmd("cell.set", json!({"cell": "B1", "input": "=SUM(A1#)"}))],
    )?;
    built(
        out,
        "k11-merge-and-freeze",
        vec![
            cmd("cell.set", json!({"cell": "A1", "input": "Title"})),
            cmd("home.mergeCells", json!({"range": "A1:C1"})),
            cmd("view.freezePanes", json!({"cell": "B2"})),
        ],
    )?;
    built(
        out,
        "k12-table",
        vec![
            cmd("range.setValues", json!({"range": "A1", "values": [["Region", "Sales"], ["North", 10], ["South", 20]]})),
            cmd("insert.table", json!({"range": "A1:B3"})),
        ],
    )?;
    built(
        out,
        "k13-chart",
        vec![
            cmd("range.setValues", json!({"range": "A1", "values": [["Month", "Sales"], ["Jan", 10], ["Feb", 14], ["Mar", 9]]})),
            cmd("insert.chart", json!({"range": "A1:B4", "type": "column"})),
        ],
    )?;
    built(
        out,
        "k14-unicode-sheet",
        vec![cmd("sheet.rename", json!({"name": "Données é"})), cmd("cell.set", json!({"cell": "A1", "input": "日本語 ✓ €"}))],
    )?;
    let count = kit_files(out)?.len();
    if count != KIT_FILES {
        return Err(format!("The kit should hold {KIT_FILES} files, but {count} were written.").into());
    }
    Ok(())
}

/// Regenerates into a temp folder and compares every kit file with the committed one.
fn check(committed: &Path) -> Result<(), Failure> {
    let temp = std::env::temp_dir().join(format!("senko-excel-check-{}", std::process::id()));
    let outcome = generate(&temp).and_then(|()| {
        let fresh = kit_files(&temp)?;
        let have = kit_files(committed)?;
        if fresh != have {
            return Err(format!("The committed kit has {have:?}, but the generator writes {fresh:?}.").into());
        }
        let stale: Vec<&String> = fresh
            .iter()
            .filter(|name| match (std::fs::read(temp.join(name)), std::fs::read(committed.join(name))) {
                (Ok(a), Ok(b)) => a != b,
                _ => true,
            })
            .collect();
        if stale.is_empty() {
            Ok(())
        } else {
            Err(format!("These committed kit files differ from the generator output: {stale:?}. Run the generator again.").into())
        }
    });
    let _ = std::fs::remove_dir_all(&temp);
    outcome
}

fn main() -> Result<(), Failure> {
    let out = shared("excel-check");
    match std::env::args().nth(1).as_deref() {
        None => {
            generate(&out)?;
            println!("Wrote the Excel check kit to {}", out.display());
        }
        Some("--check") => {
            check(&out)?;
            println!("The committed Excel check kit matches the generator ({KIT_FILES} files).");
        }
        Some(other) => return Err(format!("Unknown argument '{other}'. Use no argument or --check.").into()),
    }
    Ok(())
}
