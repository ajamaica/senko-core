//! Which GridCraft commands may run through Senko. GridCraft's engine crates at the pinned
//! commit never start a process, speak, or open a network connection; what can't work on a
//! phone are host file paths, desktop dialogs and windows, scripts, macros and buttons that run
//! nested commands past this check, Python cells, objects no Senko editor draws yet, and the
//! desktop word list. `tests/command-ids.txt` pins the command list, so a
//! new upstream command fails a test until someone classifies it here.
use serde_json::Value;

use crate::{Error, ErrorCode, Reason, Result};

/// Commands the bridge owns or that can't work on mobile, with the reason shown to the caller.
pub const BLOCKED: &[(&str, &str)] = &[
    ("file.new", "Senko creates workbooks through the bridge."),
    ("file.open", "Senko opens files through the bridge, which checks them first."),
    ("file.save", "Senko saves through the bridge."),
    ("file.saveAs", "Senko saves through the bridge."),
    ("file.saveBytes", "Senko saves through the bridge."),
    ("file.close", "Senko closes workbooks through the bridge."),
    ("file.exportCsv", "Senko exports through the bridge."),
    ("file.exportHtml", "Senko exports through the bridge."),
    ("file.exportPdf", "Senko exports PDF through the bridge."),
    ("file.print", "Senko prints a PDF from the bridge with the system print sheet."),
    // Each opens, hides or switches to another document in GridCraft's session.
    ("window.activate", "Each Senko session holds one workbook."),
    ("view.newWindow", "Each Senko session holds one workbook."),
    ("view.hideWindow", "Each Senko session holds one workbook."),
    ("view.unhideWindow", "Each Senko session holds one workbook."),
    ("window.close", "Each Senko session holds one workbook, which Senko closes through the bridge."),
    ("window.list", "Each Senko session holds one workbook."),
    ("automate.recordActions", "Scripts run nested commands past Senko's checks."),
    ("automate.newScript", "Scripts run nested commands past Senko's checks."),
    ("automate.allScripts", "Scripts run nested commands past Senko's checks."),
    ("automate.runScript", "Scripts run nested commands past Senko's checks."),
    ("automate.deleteScript", "Scripts run nested commands past Senko's checks."),
    ("automate.trustScripts", "Scripts run nested commands past Senko's checks."),
    ("automate.stopAction", "Scripts run nested commands past Senko's checks."),
    // Macros are scripts kept in the workbook: running, checking or debugging one runs its
    // steps as nested commands, and the others only make or edit what can't run here.
    ("macro.list", "Macros run nested commands past Senko's checks."),
    ("macro.get", "Macros run nested commands past Senko's checks."),
    ("macro.save", "Macros run nested commands past Senko's checks."),
    ("macro.delete", "Macros run nested commands past Senko's checks."),
    ("macro.rename", "Macros run nested commands past Senko's checks."),
    ("macro.run", "Macros run nested commands past Senko's checks."),
    ("macro.check", "Macros run nested commands past Senko's checks."),
    ("macro.record", "Macros run nested commands past Senko's checks."),
    ("macro.debug", "Macros run nested commands past Senko's checks."),
    // A button runs a macro or any command by id when pressed.
    ("insert.button", "A button runs a macro or a nested command past Senko's checks."),
    ("control.assign", "A button runs a macro or a nested command past Senko's checks."),
    ("control.press", "A button runs a macro or a nested command past Senko's checks."),
    // The other form controls only write a number to their linked cell, but nothing in Senko
    // draws or moves them yet. A file's own controls are kept and saved.
    ("insert.slider", "Senko's editors don't show form controls yet."),
    ("insert.spinButton", "Senko's editors don't show form controls yet."),
    ("control.format", "Senko's editors don't show form controls yet."),
    ("control.setValue", "Senko's editors don't show form controls yet."),
    ("control.list", "Senko's editors don't show form controls yet."),
    // Python cells need Excel's Python service: here the cell would only show #BLOCKED!.
    ("python.set", "Python in cells can't run in Senko."),
    ("python.output", "Python in cells can't run in Senko."),
    // Opening a link is the app's to do, after asking the person.
    ("link.open", "Senko's apps open links themselves, after asking."),
    // Drawn objects no Senko editor shows yet. A file's own are kept and saved.
    ("insert.equation", "Senko's editors don't show equations yet."),
    ("equation.edit", "Senko's editors don't show equations yet."),
    ("insert.wordArt", "Senko's editors don't show WordArt yet."),
    ("wordArt.set", "Senko's editors don't show WordArt yet."),
    // The desktop window's own parts, which a Senko editor doesn't have, and what the editing
    // cell of a desktop formula bar holds.
    ("view.showOutlineSymbols", "This setting belongs to the desktop window."),
    ("view.showObjects", "This setting belongs to the desktop window."),
    ("view.showSheetTabs", "This setting belongs to the desktop window."),
    ("view.showHorizontalScrollBar", "This setting belongs to the desktop window."),
    ("view.showVerticalScrollBar", "This setting belongs to the desktop window."),
    ("view.statusBar", "This setting belongs to the desktop window."),
    ("formulas.pasteName", "Paste Names works on the desktop formula bar's editing cell."),
    ("review.spelling", "Spelling needs a word list, which Senko doesn't ship yet."),
    ("review.addToDictionary", "Spelling needs a word list, which Senko doesn't ship yet."),
    ("review.changeSpelling", "Spelling needs a word list, which Senko doesn't ship yet."),
    // Reads the host's word list (/usr/share/dict) like the spelling commands.
    ("review.thesaurus", "The thesaurus needs a word list, which Senko doesn't ship yet."),
    // One query on an 8 KB formula chain peaked at 1.6 GB: it copies each subtree (R5).
    (
        "formulas.evaluateFormula",
        "Evaluate Formula needs memory that grows with the square of the formula's length; it returns once that is fixed.",
    ),
];

/// Deepest parameter nesting accepted.
pub const MAX_DEPTH: usize = 32;

/// Longest string a command may carry, in characters: Excel's limit for a cell's text.
/// Formulas are held to 8,192 characters by GridCraft's parser itself (Senko patch 0010),
/// wherever they come from.
pub const MAX_TEXT_CHARS: usize = 32_767;

pub fn blocked_reason(id: &str) -> Option<&'static str> {
    BLOCKED.iter().find(|(blocked, _)| *blocked == id).map(|(_, why)| *why)
}

/// Refuses, in this order: blocked ids; parameters nested more than [`MAX_DEPTH`] levels; any
/// `path` key with a value at any depth (GridCraft reads or writes the host file system for
/// those); any string longer than [`MAX_TEXT_CHARS`] (see `check_lengths`); a number-format code
/// Excel would refuse; parameters GridCraft would store as something else
/// ([`params::check`](crate::params::check)); and a sheet name
/// Excel would refuse in a command that names a new or renamed sheet
/// ([`names::check_params`](crate::names::check_params); the workbook checks every new name
/// again after the command, clashes included).
pub fn authorize(id: &str, params: &Value) -> Result<()> {
    if let Some(why) = blocked_reason(id) {
        return Err(Error::new(ErrorCode::Blocked, format!("`{id}` can't run in Senko: {why}")));
    }
    if too_deep(params, 0) {
        return Err(
            Error::invalid(format!("The parameters of `{id}` are nested more than {MAX_DEPTH} levels deep.")).because(Reason::Depth)
        );
    }
    if has_path(params) {
        return Err(
            Error::new(ErrorCode::Blocked, format!("`{id}` can't use a file path in Senko. Pass the data instead.")).because(Reason::Path)
        );
    }
    check_lengths(params)?;
    check_number_formats(id, params)?;
    // The date system only picks a date's serial number, which this check doesn't read.
    crate::params::check(id, &crate::params::normalized(id, params, gridcraft_core::DateSystem::default()))?;
    crate::names::check_params(id, params)
}

/// The ribbon's named formats, which `home.numberFormat {format}` turns into codes itself.
const NAMED_FORMATS: [&str; 12] = [
    "General",
    "Number",
    "Currency",
    "Accounting",
    "Short Date",
    "Long Date",
    "Time",
    "Percentage",
    "Fraction",
    "Scientific",
    "Text",
    "Comma",
];

/// A number-format code a command carries must be one Excel accepts (`numfmt::check_code`),
/// refused as `invalid` with the rule as `reason`. GridCraft would store any text.
fn check_number_formats(id: &str, params: &Value) -> Result<()> {
    let code = match id {
        "home.numberFormat" => params
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| params.get("format").and_then(Value::as_str).filter(|f| !NAMED_FORMATS.contains(f))),
        "home.formatCells" => params.get("style").and_then(|s| s.get("numFmt")).and_then(Value::as_str),
        // An empty or null numberFormat clears it.
        "pivot.valueSettings" => params.get("numberFormat").and_then(Value::as_str).filter(|f| !f.is_empty()),
        _ => None,
    };
    let Some(code) = code else { return Ok(()) };
    crate::numfmt::check_code(code).map_err(|rule| {
        let mut error = Error::invalid(format!("Excel can't use the number format `{code}` ({}).", rule.replace('_', " ")))
            .because(Reason::NumberFormat);
        error.detail = Some(rule);
        error
    })
}

fn too_deep(value: &Value, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    match value {
        Value::Object(map) => map.values().any(|v| too_deep(v, depth + 1)),
        Value::Array(items) => items.iter().any(|v| too_deep(v, depth + 1)),
        _ => false,
    }
}

/// Called after [`too_deep`], so the recursion is bounded.
fn has_path(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| (k == "path" && !v.is_null()) || has_path(v)),
        Value::Array(items) => items.iter().any(has_path),
        _ => false,
    }
}

/// Holds every string a command carries, keys included (`data.getData` turns keys into header
/// cells), to Excel's cell limit. Three keys carry data instead of one cell's text:
/// - `base64`: decoded to bytes (a picture), never a cell. Not checked.
/// - `text`: clipboard or CSV text. Each field (between tabs, line breaks, commas and
///   semicolons) is checked.
/// - `html`: the clipboard's HTML, used for number hints. Each run of text between tags and
///   separators is checked.
fn check_lengths(params: &Value) -> Result<()> {
    match params {
        Value::Object(map) => {
            for (key, value) in map {
                check_length(key)?;
                match (key.as_str(), value) {
                    ("base64", Value::String(_)) => {}
                    ("text", Value::String(text)) => check_fields(text, &[])?,
                    ("html", Value::String(html)) => check_fields(html, &['<', '>'])?,
                    _ => check_lengths(value)?,
                }
            }
            Ok(())
        }
        Value::Array(items) => items.iter().try_for_each(check_lengths),
        Value::String(text) => check_length(text),
        _ => Ok(()),
    }
}

fn check_fields(text: &str, more: &[char]) -> Result<()> {
    text.split(|c: char| matches!(c, '\t' | '\r' | '\n' | ',' | ';') || more.contains(&c)).try_for_each(check_length)
}

fn check_length(text: &str) -> Result<()> {
    // Counting stops one past the limit, so a long string costs no more than a short one.
    if text.len() > MAX_TEXT_CHARS && text.chars().nth(MAX_TEXT_CHARS).is_some() {
        return Err(Error::limit(format!(
            "A cell entry or parameter is longer than {MAX_TEXT_CHARS} characters, so Senko didn't run the command."
        ))
        .because(Reason::TextLength));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn blocks_ids_and_paths_at_any_depth() {
        assert_eq!(authorize("file.open", &json!({"base64": ""})).unwrap_err().code, ErrorCode::Blocked);
        assert_eq!(authorize("automate.runScript", &json!({"name": "x"})).unwrap_err().code, ErrorCode::Blocked);
        assert_eq!(authorize("insert.picture", &json!({"path": "/etc/hosts"})).unwrap_err().code, ErrorCode::Blocked);
        assert_eq!(authorize("cell.set", &json!({"x": [{"path": "/tmp"}]})).unwrap_err().code, ErrorCode::Blocked);
        assert!(authorize("insert.picture", &json!({"base64": "AA==", "path": null})).is_ok());
        assert!(authorize("cell.set", &json!({"cell": "A1", "input": "path"})).is_ok());
        for id in ["view.newWindow", "view.hideWindow", "view.unhideWindow", "window.activate"] {
            assert_eq!(authorize(id, &json!({})).unwrap_err().code, ErrorCode::Blocked, "{id}");
        }
    }

    #[test]
    fn deep_parameters_are_invalid_not_a_file_path() {
        let mut deep = json!("x");
        for _ in 0..=MAX_DEPTH {
            deep = json!([deep]);
        }
        let refused = authorize("cell.set", &json!({"input": "x", "more": deep})).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Invalid);
        assert!(refused.message.contains("nested"), "{}", refused.message);
        let mut fits = json!("x");
        for _ in 0..MAX_DEPTH - 1 {
            fits = json!([fits]);
        }
        assert!(authorize("cell.set", &json!({"input": "x", "more": fits})).is_ok());
    }

    #[test]
    fn holds_command_strings_to_the_cell_limit() {
        let max = MAX_TEXT_CHARS;
        let refused = |id: &str, params: Value| authorize(id, &params).unwrap_err().reason == Some(Reason::TextLength);
        // Any string at any depth, counted in characters, not bytes. Formulas are the parser's.
        assert!(authorize("cell.set", &json!({"input": "x".repeat(max)})).is_ok());
        assert!(authorize("cell.set", &json!({"input": format!("={}", "1".repeat(max - 1))})).is_ok());
        assert!(refused("cell.set", json!({"input": "x".repeat(max + 1)})));
        assert!(authorize("cell.set", &json!({"input": "é".repeat(max)})).is_ok());
        assert!(refused("cf.add", json!({"rules": [{"formula": "1+".repeat(max)}]})));
        // Keys too.
        assert!(refused("data.getData", json!({"rows": [{"x".repeat(max + 1): 1}]})));
        // A picture's bytes are never a cell.
        assert!(authorize("insert.picture", &json!({"base64": "A".repeat(4 * max)})).is_ok());
        // Clipboard and CSV text: per field.
        let row = vec!["x".repeat(max); 3];
        assert!(authorize("edit.paste", &json!({"text": format!("{}\n{}", row.join("\t"), row.join(","))})).is_ok());
        assert!(refused("data.fromTextCsv", json!({"text": format!("a,{}", "x".repeat(max + 1))})));
        assert!(authorize("edit.paste", &json!({"html": format!("<td>{}</td>", "x".repeat(max))})).is_ok());
        assert!(refused("edit.paste", json!({"html": format!("<td>{}</td>", "x".repeat(max + 1))})));
        // Blocked ids come first.
        assert_eq!(authorize("file.open", &json!({"name": "x".repeat(max + 1)})).unwrap_err().code, ErrorCode::Blocked);
    }
}
