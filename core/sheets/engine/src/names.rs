//! Excel's rules for sheet names, which GridCraft doesn't fully apply (spec ruling 23). A name
//! is refused as `invalid` (reason `SheetName`) when it:
//!
//! - is empty, or longer than 31 UTF-16 code units;
//! - contains any of `[ ] : * ? / \`, or a control character (a line break, a tab, U+0000: a
//!   saved file can't hold most of them, so the sheet would come back under another name);
//! - starts or ends with an apostrophe;
//! - is `History`, in any case (Excel reserves it);
//! - equals another sheet's name once both are case-folded, as Excel compares them (`ÄBC` and
//!   `äbc` clash).
//!
//! Three checks apply them:
//! - [`commands::authorize`](crate::commands::authorize) checks the name a command gives a new
//!   or renamed sheet ([`new_name`]) before anything runs ([`check_params`]);
//! - the workbook checks that name against its other sheets just before GridCraft runs the
//!   command ([`check_command`]), so a clash is refused the same way in every script;
//! - [`check_new`] checks every sheet a command (or a batch) created or renamed afterwards, so
//!   names GridCraft makes itself (`Sheet2`, `Sheet1 (2)`) and names that arrive another way are
//!   held to the same rules.
//!
//! A refusal carries the rule it broke as the error's `reason` ([`NameRule`]), for the host's name
//! field.
use gridcraft_model::Workbook;
use serde_json::Value;

use crate::{Error, Reason, Result};

/// Excel's longest sheet name, in UTF-16 code units.
pub const MAX_UNITS: usize = 31;
/// Characters a sheet name can't hold.
pub const FORBIDDEN: [char; 7] = ['[', ']', ':', '*', '?', '/', '\\'];

/// The rule a refused name broke, sent as the error's `reason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameRule {
    Empty,
    TooLong,
    InvalidChar,
    Apostrophe,
    Reserved,
    Duplicate,
}

impl NameRule {
    pub fn as_str(self) -> &'static str {
        match self {
            NameRule::Empty => "empty",
            NameRule::TooLong => "too_long",
            NameRule::InvalidChar => "invalid_char",
            NameRule::Apostrophe => "apostrophe",
            NameRule::Reserved => "reserved",
            NameRule::Duplicate => "duplicate",
        }
    }
}

fn refuse(rule: NameRule, message: String) -> Error {
    let mut error = Error::invalid(message).because(Reason::SheetName);
    error.detail = Some(rule.as_str());
    error
}

/// The rules one name must meet on its own.
pub fn check(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(refuse(NameRule::Empty, "A sheet name can't be empty.".into()));
    }
    // A name of spaces alone shows as no name at all, and GridCraft trims a rename to nothing.
    if name.chars().all(char::is_whitespace) {
        return Err(refuse(NameRule::Empty, "A sheet name can't be only spaces.".into()));
    }
    let units = name.encode_utf16().count();
    if units > MAX_UNITS {
        return Err(refuse(
            NameRule::TooLong,
            format!("The sheet name \"{name}\" is too long. A sheet name can have at most {MAX_UNITS} characters."),
        ));
    }
    if name.contains(FORBIDDEN) {
        return Err(refuse(
            NameRule::InvalidChar,
            format!("The sheet name \"{name}\" can't contain any of these characters: [ ] : * ? / \\"),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(refuse(
            NameRule::InvalidChar,
            format!("The sheet name \"{}\" can't contain line breaks, tabs or other control characters.", name.escape_default()),
        ));
    }
    if name.starts_with('\'') || name.ends_with('\'') {
        return Err(refuse(NameRule::Apostrophe, format!("The sheet name \"{name}\" can't start or end with an apostrophe (').")));
    }
    if fold(name) == fold("History") {
        return Err(refuse(NameRule::Reserved, format!("\"{name}\" is a name Excel reserves. Choose another sheet name.")));
    }
    Ok(())
}

/// A name as Excel compares sheet names, without regard to case in any script: each character's
/// simple uppercase (one character for one), so `σ`, `ς` and `Σ` are the same letter while `ß`,
/// whose uppercase is two letters, stays itself (`ß` and `SS` differ).
pub fn fold(name: &str) -> String {
    name.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

/// The name a command gives a new or renamed sheet, as GridCraft reads it, or `None` when it names
/// none (GridCraft then makes one up, and [`check_new`] checks that):
/// - `sheet.rename`: `name`, trimmed;
/// - `home.insertSheet`: `name`;
/// - `data.fromTextCsv`: `sheet`;
/// - `data.analysisToolPak`: `newSheet`, trimmed and when not blank, only when the report goes to a
///   new sheet (`outputTo: "newSheet"`, or no `output` or `outputRange` and `outputTo` isn't
///   `"range"`).
pub fn new_name(id: &str, params: &Value) -> Option<String> {
    let text = |key: &str| params.get(key).and_then(Value::as_str);
    match id {
        "sheet.rename" => text("name").map(|n| n.trim().to_string()),
        "home.insertSheet" => text("name").map(str::to_string),
        "data.fromTextCsv" => text("sheet").map(str::to_string),
        "data.analysisToolPak" => {
            let output = ["output", "outputRange"].iter().any(|k| text(k).is_some_and(|t| !t.trim().is_empty()));
            let to_new_sheet = match text("outputTo").map(str::to_ascii_lowercase).as_deref() {
                Some("newsheet") => true,
                Some("range") => false,
                _ => !output,
            };
            text("newSheet").map(str::trim).filter(|n| to_new_sheet && !n.is_empty()).map(str::to_string)
        }
        _ => None,
    }
}

/// The rules for the name a command's parameters give a new or renamed sheet ([`new_name`]).
pub fn check_params(id: &str, params: &Value) -> Result<()> {
    new_name(id, params).map_or(Ok(()), |name| check(&name))
}

/// [`check_params`], then whether the name clashes with another sheet of `wb`, the workbook the
/// command runs on, before GridCraft runs it: GridCraft refuses a clash in ASCII letters itself,
/// as an `engine` error, and misses one in other scripts. A rename may change only the case of
/// its own sheet's name.
pub fn check_command(wb: &Workbook, id: &str, params: &Value) -> Result<()> {
    let Some(name) = new_name(id, params) else { return Ok(()) };
    check(&name)?;
    let renamed = if id == "sheet.rename" { target(wb, params) } else { None };
    let folded = fold(&name);
    if let Some((_, other)) = wb.sheets.iter().enumerate().find(|(i, s)| Some(*i) != renamed && fold(&s.name) == folded) {
        return Err(clash(&other.name));
    }
    Ok(())
}

/// The sheet a `sheet` parameter picks as GridCraft reads it: an index, a name (ASCII letters
/// in any case), or the active sheet when there is none.
fn target(wb: &Workbook, params: &Value) -> Option<usize> {
    match params.get("sheet") {
        None | Some(Value::Null) => Some(wb.active_sheet()),
        Some(Value::Number(n)) => n.as_u64().and_then(|i| usize::try_from(i).ok()),
        Some(Value::String(name)) => wb.sheet_index(name),
        Some(_) => None,
    }
}

fn clash(existing: &str) -> Error {
    refuse(
        NameRule::Duplicate,
        format!("There is already a sheet named \"{existing}\". Sheet names must differ by more than capital letters."),
    )
}

/// Every sheet name in `after` that `before` didn't have (as often) meets [`check`] and clashes
/// with no other sheet's name. Names that were already there aren't blamed on the edit.
pub fn check_new(before: &Workbook, after: &Workbook) -> Result<()> {
    let count = |wb: &Workbook, name: &str| wb.sheets.iter().filter(|s| s.name == name).count();
    for (i, sheet) in after.sheets.iter().enumerate() {
        let name = sheet.name.as_str();
        if count(after, name) <= count(before, name) {
            continue;
        }
        check(name)?;
        let folded = fold(name);
        if let Some((_, other)) = after.sheets.iter().enumerate().find(|(j, s)| *j != i && fold(&s.name) == folded) {
            return Err(clash(&other.name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn refused(name: &str) -> bool {
        check(name).is_err_and(|e| e.reason == Some(Reason::SheetName) && e.code == crate::ErrorCode::Invalid)
    }

    #[test]
    fn names_follow_excels_rules() {
        for ok in ["Sheet1", "Sheet1 (2)", "Résumé", "R1C1", "Q1 2026", "日本語のシート", "a'b", &"x".repeat(31), &"é".repeat(31)]
        {
            assert!(check(ok).is_ok(), "{ok}");
        }
        for bad in ["", "a[b", "a]b", "a:b", "a*b", "a?b", "a/b", "a\\b", "'a", "a'", "History", "HISTORY", "history"] {
            assert!(refused(bad), "{bad}");
        }
        assert!(refused(&"x".repeat(32)));
        // A saved file can't hold U+0000 or U+0001 (the sheet would come back as "xy"), and
        // nobody can type a reference to a name with a line break or a tab in it.
        for bad in ["x\u{0}y", "x\u{1}y", "a\nb", "a\tb", "a\rb", "a\u{7f}b", "a\u{85}b"] {
            assert!(refused(bad), "{bad:?}");
        }
        // 31 UTF-16 units: an emoji outside the BMP is two.
        assert!(check(&format!("{}😀", "x".repeat(29))).is_ok());
        assert!(refused(&format!("{}😀", "x".repeat(30))));
    }

    #[test]
    fn folding_matches_excel_across_scripts() {
        assert_eq!(fold("ÄBC"), fold("äbc"));
        // Final sigma is the same letter as σ and Σ.
        assert_eq!(fold("ΣΊΣΥΦΟΣ"), fold("σίσυφος"));
        assert_eq!(fold("ΣΟΦΟΣ"), fold("σοφος"));
        // ß's uppercase is two letters: ß and SS stay different names.
        assert_ne!(fold("Straße"), fold("STRASSE"));
        assert_eq!(fold("straße"), fold("STRAßE"));
        assert_ne!(fold("Sheet1"), fold("Sheet2"));
    }

    #[test]
    fn each_refusal_names_its_rule() {
        let rule = |name: &str| check(name).unwrap_err().detail;
        assert_eq!(rule(""), Some("empty"));
        assert_eq!(rule("   "), Some("empty"));
        assert_eq!(check(" \u{a0}\u{3000}").unwrap_err().message, "A sheet name can't be only spaces.");
        assert_eq!(rule(&"x".repeat(32)), Some("too_long"));
        assert_eq!(rule("a/b"), Some("invalid_char"));
        assert_eq!(rule("a\nb"), Some("invalid_char"));
        assert_eq!(
            check("a\nb").unwrap_err().message,
            "The sheet name \"a\\nb\" can't contain line breaks, tabs or other control characters."
        );
        assert_eq!(rule("'a"), Some("apostrophe"));
        assert_eq!(rule("history"), Some("reserved"));
        let wb = Workbook::new();
        let error = check_command(&wb, "home.insertSheet", &serde_json::json!({"name": wb.sheets[0].name.to_lowercase()})).unwrap_err();
        assert_eq!(error.detail, Some("duplicate"));
        let sent: serde_json::Value = serde_json::from_slice(&error.to_json()).expect("json");
        assert_eq!((sent["code"].as_str(), sent["reason"].as_str()), (Some("invalid"), Some("duplicate")));
    }

    /// The name is read as GridCraft reads it: a rename trimmed; a Analysis ToolPak sheet name only
    /// when the report goes to a new sheet, trimmed, and not when blank (GridCraft names it).
    #[test]
    fn names_are_read_as_gridcraft_reads_them() {
        use serde_json::json;
        assert_eq!(new_name("sheet.rename", &json!({"name": "  Q1 "})), Some("Q1".into()));
        let tool = |p: serde_json::Value| new_name("data.analysisToolPak", &p);
        assert_eq!(tool(json!({"newSheet": " Stats "})), Some("Stats".into()));
        assert_eq!(tool(json!({"newSheet": "History", "output": "E1"})), None, "the report goes to E1");
        assert_eq!(tool(json!({"newSheet": "History", "outputTo": "range", "output": "E1"})), None);
        assert_eq!(tool(json!({"newSheet": "Stats", "outputTo": "newSheet", "output": "E1"})), Some("Stats".into()));
        assert_eq!(tool(json!({"newSheet": ""})), None, "GridCraft makes a name up");
        assert!(check_params("data.analysisToolPak", &json!({"newSheet": "", "tool": "descriptive"})).is_ok());
    }

    #[test]
    fn only_new_names_are_checked() {
        let named = |names: &[&str]| {
            let mut wb = Workbook::new();
            wb.sheets = names.iter().map(|n| Arc::new(gridcraft_model::Sheet::new(*n))).collect();
            wb
        };
        // A file's own bad name stays; a new sheet beside it is fine.
        assert!(check_new(&named(&["History"]), &named(&["History", "Sheet2"])).is_ok());
        let clash = check_new(&named(&["ÄBC"]), &named(&["ÄBC", "äbc"])).unwrap_err();
        assert_eq!(clash.reason, Some(Reason::SheetName));
        assert!(clash.message.contains("ÄBC"), "{}", clash.message);
        assert!(check_new(&named(&["A"]), &named(&["A", "A"])).is_err(), "an exact duplicate");
        assert!(check_new(&named(&["Sheet1"]), &named(&["sheet1"])).is_ok(), "a sheet renamed to its own name in other capitals");
    }
}
