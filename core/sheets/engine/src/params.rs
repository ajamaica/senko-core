//! Command parameters as callers naturally write them, and the ones GridCraft would take without
//! a word and then do something else with.
//!
//! GridCraft reads a parameter only in the one shape it expects and treats any other as absent:
//! a number for `cell.set`'s `input` is "missing", `rows: "3"` is "not a range", a conditional
//! format written flat (as `senko-sheets --help` shows it) opens the desktop dialog instead of
//! making a rule, and a validation whose `type` or bound it can't read is stored as one that
//! refuses every entry. [`normalized`] rewrites the first kind into GridCraft's shape before a
//! command runs; [`check`] refuses the second kind as `invalid` before anything changes.
use std::borrow::Cow;

use gridcraft_core::{DateSystem, Value as Cell};
use serde_json::{Map, Value, json};

use crate::{Error, Reason, Result};

/// Commands whose `rows` names whole rows.
const ROW_COMMANDS: [&str; 6] =
    ["home.insertRows", "home.deleteRows", "home.hideRows", "home.unhideRows", "home.rowHeight", "home.autofitRowHeight"];
/// Commands whose `cols` names whole columns.
const COLUMN_COMMANDS: [&str; 6] =
    ["home.insertColumns", "home.deleteColumns", "home.hideColumns", "home.unhideColumns", "home.columnWidth", "home.autofitColumnWidth"];

/// `data.validation`'s `type` values.
const VALIDATION_TYPES: [&str; 8] = ["any", "whole", "decimal", "list", "date", "time", "textLength", "custom"];
/// `data.validation`'s `operator` values, as GridCraft reads them.
const VALIDATION_OPERATORS: [&str; 12] = [
    "between",
    "notBetween",
    "equal",
    "notEqual",
    "greater",
    "greaterThan",
    "less",
    "lessThan",
    "greaterOrEqual",
    "greaterThanOrEqual",
    "lessOrEqual",
    "lessThanOrEqual",
];
/// `home.borders`' `preset` values.
const BORDER_PRESETS: [&str; 18] = [
    "bottom",
    "top",
    "left",
    "right",
    "none",
    "all",
    "outside",
    "thickOutside",
    "thickBottom",
    "doubleBottom",
    "topBottom",
    "topThickBottom",
    "topDoubleBottom",
    "insideHorizontal",
    "insideVertical",
    "inside",
    "diagonalDown",
    "diagonalUp",
];

/// `home.borders`' `style` values.
const BORDER_STYLES: [&str; 13] = [
    "thin",
    "medium",
    "thick",
    "dashed",
    "dotted",
    "double",
    "hair",
    "mediumDashed",
    "dashDot",
    "mediumDashDot",
    "dashDotDot",
    "slantDashDot",
    "none",
];
/// What a `data.sort` key sorts `by`.
const SORT_BY: [&str; 3] = ["values", "cellColor", "fontColor"];

fn refuse(message: String) -> Error {
    Error::invalid(message).because(Reason::Parameters)
}

/// A JSON number or boolean as the text a user would type for it in en-US.
fn typed(value: &Value) -> Option<String> {
    match value {
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "TRUE" } else { "FALSE" }.to_string()),
        _ => None,
    }
}

/// `"3"` or `3` as `"3:3"`, and `"B"` as `"B:B"`: one whole row or column, as GridCraft's range
/// parser wants it. Anything else is left for GridCraft to read or refuse.
fn whole_line(value: &Value, rows: bool) -> Option<String> {
    let text = match value {
        Value::Number(n) if rows => n.as_u64()?.to_string(),
        Value::String(s) => s.trim().to_string(),
        _ => return None,
    };
    let fits =
        if rows { text.bytes().all(|b| b.is_ascii_digit()) } else { text.len() <= 3 && text.bytes().all(|b| b.is_ascii_alphabetic()) };
    (!text.is_empty() && fits).then(|| format!("{text}:{text}"))
}

/// A date or time typed as a validation bound (`1/1/2024`, `9:00`), as the serial number Excel's
/// dialog stores for it. Left as written, GridCraft and Excel would both read `1/1/2024` as a
/// division. Formulas (`=TODAY()`), numbers and cell references stay as they are.
fn date_bound(text: &str, dates: DateSystem) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('=') || text.parse::<f64>().is_ok() {
        return None;
    }
    let parsed = gridcraft_core::parse::parse_input(text, dates);
    match (parsed.value, parsed.format) {
        (Cell::Number(n), Some(_)) => Some(n.to_string()),
        _ => None,
    }
}

/// Commands whose `sheet` is the sheet they change, make, move a thing to, or switch to, and
/// that GridCraft reads as such.
fn sheet_is_its_subject(id: &str) -> bool {
    id.starts_with("sheet.") || id.starts_with("selection.") || matches!(id, "home.insertSheet" | "home.deleteSheet")
}

/// The sheet a command of the agent's list names, when it isn't the active one: its `sheet` (a
/// name or a 0-based index), else the sheet written before its range (`Data!A1:C9`).
///
/// GridCraft runs many commands on the active sheet whatever they name: a sort, a filter, a
/// freeze, a row height or a hidden column sent with `sheet: "Data"` changed the sheet on screen
/// instead, without a word. [`SheetsWorkbook`](crate::SheetsWorkbook) makes the named sheet
/// active while such a command runs. A sheet that doesn't exist is refused here, since those
/// commands wouldn't notice.
pub fn other_sheet(wb: &gridcraft_model::Workbook, id: &str, params: &Value) -> Result<Option<usize>> {
    if !crate::agent::allowed(id) || sheet_is_its_subject(id) {
        return Ok(None);
    }
    let named = |name: &str| {
        wb.sheet_index(name)
            .ok_or_else(|| refuse(format!("`{id}` names the sheet \"{name}\", and the workbook has no sheet of that name.")))
    };
    let target = match params.get("sheet") {
        Some(Value::String(name)) => Some(named(name)?),
        Some(Value::Number(n)) => {
            let index = n.as_u64().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < wb.sheets.len());
            Some(index.ok_or_else(|| {
                refuse(format!(
                    "`{id}` names sheet {n}, and the workbook's sheets are numbered 0 to {}.",
                    wb.sheets.len().saturating_sub(1)
                ))
            })?)
        }
        _ => ["range", "cell", "at", "rows", "cols"]
            .iter()
            .filter_map(|key| params.get(*key).and_then(Value::as_str))
            .find_map(|text| text.rsplit_once('!'))
            .map(|(sheet, _)| named(&sheet.trim_matches('\'').replace("''", "'")))
            .transpose()?,
    };
    Ok(target.filter(|index| *index != wb.active_sheet()))
}

/// `params` in the shape GridCraft reads, when the caller sent another natural one:
/// - `cell.set`: a JSON number or boolean `input` (or `value`) becomes the text typed for it;
/// - the whole-row and whole-column commands: `rows: "3"` (or `3`) and `cols: "B"` become `"3:3"`
///   and `"B:B"`;
/// - `home.conditionalFormat`: a rule written flat (`{range, type, operator, value, preset}`)
///   moves under `rule`;
/// - `data.validation`: numeric `formula1` and `formula2` become text, and a `date` or `time`
///   bound typed as a date or time becomes its serial number;
/// - `insert.link`: `url` is read as `target`;
/// - `data.sort`: a key's `order` written `"ascending"`, `"descending"` or in capitals becomes
///   `"asc"` or `"desc"`.
pub fn normalized<'a>(id: &str, params: &'a Value, dates: DateSystem) -> Cow<'a, Value> {
    let Value::Object(map) = params else { return Cow::Borrowed(params) };
    let mut changes: Vec<(&str, Value)> = Vec::new();
    match id {
        "cell.set" => {
            // GridCraft reads `input`, else `value`.
            let key = if map.contains_key("input") { "input" } else { "value" };
            if let Some(text) = map.get(key).and_then(typed) {
                changes.push((key, json!(text)));
            }
        }
        "home.conditionalFormat" if !map.get("rule").is_some_and(Value::is_object) && map.get("type").is_some_and(Value::is_string) => {
            let rule: Map<String, Value> = map
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "range" | "sheet" | "rule"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            changes.push(("rule", Value::Object(rule)));
        }
        "insert.link" => {
            if !map.contains_key("target")
                && let Some(url) = map.get("url").filter(|url| url.is_string())
            {
                changes.push(("target", url.clone()));
            }
        }
        "data.sort" => {
            if let Some(keys) = map.get("keys").and_then(Value::as_array) {
                let read = |key: &Value| key.get("order").and_then(Value::as_str).and_then(|o| sort_order(o).filter(|short| *short != o));
                if keys.iter().any(|key| read(key).is_some()) {
                    let keys: Vec<Value> = keys
                        .iter()
                        .map(|key| match (read(key), key) {
                            (Some(order), Value::Object(fields)) => {
                                let mut fields = fields.clone();
                                fields.insert("order".to_string(), json!(order));
                                Value::Object(fields)
                            }
                            _ => key.clone(),
                        })
                        .collect();
                    changes.push(("keys", Value::Array(keys)));
                }
            }
        }
        "data.validation" => {
            let kind = map.get("type").and_then(Value::as_str);
            for key in ["formula1", "formula2"] {
                let Some(value) = map.get(key) else { continue };
                if let Some(text) = typed(value).filter(|_| value.is_number()) {
                    changes.push((key, json!(text)));
                } else if let Some(serial) =
                    value.as_str().filter(|_| matches!(kind, Some("date" | "time"))).and_then(|text| date_bound(text, dates))
                {
                    changes.push((key, json!(serial)));
                }
            }
        }
        _ => {}
    }
    for (key, rows, commands) in [("rows", true, &ROW_COMMANDS), ("cols", false, &COLUMN_COMMANDS)] {
        if commands.contains(&id)
            && let Some(line) = map.get(key).and_then(|v| whole_line(v, rows))
        {
            changes.push((key, json!(line)));
        }
    }
    if changes.is_empty() {
        return Cow::Borrowed(params);
    }
    let mut map = map.clone();
    for (key, value) in changes {
        map.insert(key.to_string(), value);
    }
    Cow::Owned(Value::Object(map))
}

fn listed(values: &[&str]) -> String {
    values.join(", ")
}

/// Whether GridCraft reads `value` as a colour: `"#RRGGBB"` (the `#` may be left out, and eight
/// digits carry an alpha it drops), `"auto"`, `"automatic"` or `"none"`, or `{theme, tint?}`.
fn is_colour(value: &Value) -> bool {
    match value {
        Value::String(s) => {
            ["auto", "automatic", "none"].iter().any(|word| s.eq_ignore_ascii_case(word)) || gridcraft_model::Color::from_hex(s).is_some()
        }
        Value::Object(o) => o.get("theme").is_some_and(Value::is_u64),
        _ => false,
    }
}

/// A sort key's `order` as GridCraft reads it, for the words people write: `"descending"`,
/// `"DESC"`, `"Ascending"`.
fn sort_order(order: &str) -> Option<&'static str> {
    match order.trim().to_ascii_lowercase().as_str() {
        "asc" | "ascending" => Some("asc"),
        "desc" | "descending" => Some("desc"),
        _ => None,
    }
}

/// Whether a link's `target` is one an edit may write: a web address, a mailbox, or a cell or
/// range of this workbook (`Sheet2!A1`, `'My Data'!B2:C3`, `B7`, with or without a leading `#`).
/// GridCraft stores any text, and writes a `file:` address, a network share or any other scheme
/// into the saved workbook as an external link.
fn is_link_target(target: &str) -> bool {
    let target = target.trim();
    let lower = target.to_ascii_lowercase();
    if ["https://", "http://", "mailto:"].iter().any(|scheme| lower.strip_prefix(scheme).is_some_and(|rest| !rest.is_empty())) {
        return true;
    }
    let place = target.strip_prefix('#').unwrap_or(target);
    let cells = match place.rsplit_once('!') {
        Some((sheet, cells)) if !sheet.is_empty() && !sheet.contains(['/', '\\', '[', ']']) => cells,
        Some(_) => return false,
        None => place,
    };
    gridcraft_core::RangeRef::parse(cells).is_some()
}

/// `data.sort`'s checks, see [`check`].
fn check_sort(params: &Value) -> Result<()> {
    if let Some(orientation) = params.get("orientation").filter(|o| !o.is_null())
        && !matches!(orientation.as_str(), Some("rows" | "columns"))
    {
        return Err(refuse(format!("`data.sort` has no orientation {orientation}. Use \"rows\" or \"columns\".")));
    }
    let by_columns = params.get("orientation").and_then(Value::as_str) == Some("columns");
    let Some(keys) = params.get("keys").filter(|k| !k.is_null()) else { return Ok(()) };
    let Some(keys) = keys.as_array() else {
        return Err(refuse("`data.sort` needs `keys` as a list: [{\"column\": \"B\", \"order\": \"desc\"}].".to_string()));
    };
    for (index, key) in keys.iter().enumerate() {
        let n = index + 1;
        let column = match key.get("column") {
            Some(Value::String(letters)) => {
                let letters = letters.trim_start_matches('$');
                !letters.is_empty() && letters.len() <= 3 && letters.bytes().all(|b| b.is_ascii_alphabetic())
            }
            Some(Value::Number(offset)) => offset.is_u64(),
            _ => false,
        };
        let row = by_columns && key.get("row").and_then(Value::as_u64).is_some_and(|row| row >= 1);
        if !column && !row {
            return Err(refuse(format!(
                "`data.sort` key {n} needs its `column`: a letter (\"B\") or a number counted from the range's first column (0)."
            )));
        }
        if let Some(order) = key.get("order").filter(|o| !o.is_null())
            && !matches!(order.as_str(), Some("asc" | "desc"))
        {
            return Err(refuse(format!("`data.sort` key {n} has no order {order}. Use \"asc\" or \"desc\".")));
        }
        if let Some(by) = key.get("by").filter(|b| !b.is_null())
            && !by.as_str().is_some_and(|by| SORT_BY.contains(&by))
        {
            return Err(refuse(format!("`data.sort` key {n} can't sort by {by}. Use one of: {}.", listed(&SORT_BY))));
        }
    }
    Ok(())
}

/// Refuses, as `invalid` (reason `parameters`), parameters GridCraft would accept and then store
/// as something else:
/// - `data.validation` with a `type` (without one GridCraft asks for its dialog): a `type` or
///   `operator` it doesn't know (it would store `any`, removing the range's validation, or
///   `between`); no `formula1` for any type but `any` (a list of nothing, a bound of nothing:
///   every entry is refused); no `formula2` for `between` and `notBetween`;
/// - `home.borders` with a `preset` it doesn't know (it would draw nothing), a `style` it
///   doesn't know (a thin line) or a `color` it can't read (the automatic one);
/// - `sheet.tabColor` without a `color` it can read (it would clear the tab's colour);
/// - `insert.link` with a `target` that is not a web address, a mailbox or a cell of the
///   workbook (it would write a link to a file, a network share or a script into the file);
/// - `data.sort` with an `order` that is neither `asc` nor `desc` (it would sort ascending), a
///   key whose `column` it can't read (it would sort by the other keys), or a `by` or an
///   `orientation` it doesn't know (by values, by rows).
///
/// Call it on [`normalized`] parameters.
pub fn check(id: &str, params: &Value) -> Result<()> {
    let text = |key: &str| params.get(key).and_then(Value::as_str);
    match id {
        // GridCraft would type a list or an object into the cell as its JSON text.
        "cell.set" => {
            let input = params.get("input").or_else(|| params.get("value"));
            if input.is_some_and(|v| v.is_array() || v.is_object()) {
                return Err(refuse(
                    "`cell.set` is missing `input`: the text, number or true/false to type into the cell, not a list or an object."
                        .to_string(),
                ));
            }
            Ok(())
        }
        "data.validation" => {
            if params.get("clear").and_then(Value::as_bool) == Some(true) {
                return Ok(());
            }
            let Some(kind) = text("type") else { return Ok(()) };
            if !VALIDATION_TYPES.contains(&kind) {
                return Err(refuse(format!("`data.validation` has no type `{kind}`. Use one of: {}.", listed(&VALIDATION_TYPES))));
            }
            if let Some(operator) = params.get("operator").filter(|o| !o.is_null()) {
                let known = operator.as_str().is_some_and(|o| VALIDATION_OPERATORS.contains(&o));
                if !known {
                    return Err(refuse(format!(
                        "`data.validation` has no operator {operator}. Use one of: {}.",
                        listed(&VALIDATION_OPERATORS[..2]) + ", equal, notEqual, greater, less, greaterOrEqual, lessOrEqual"
                    )));
                }
            }
            if kind == "any" {
                return Ok(());
            }
            let given = |key: &str| text(key).is_some_and(|f| !f.trim().is_empty());
            if !given("formula1") {
                let what = match kind {
                    "list" => "the list as `formula1`: \"Tea,Coffee\" or a range such as \"=$A$1:$A$5\"",
                    "custom" => "the formula as `formula1`: \"=A1>0\"",
                    _ => "its bound as `formula1`",
                };
                return Err(refuse(format!("A `{kind}` validation needs {what}.")));
            }
            let between = matches!(text("operator").unwrap_or("between"), "between" | "notBetween");
            if between && !matches!(kind, "list" | "custom") && !given("formula2") {
                return Err(refuse(format!(
                    "A `{kind}` validation with `between` or `notBetween` (the default operator) needs both bounds: `formula1` and `formula2`."
                )));
            }
            Ok(())
        }
        "home.borders" => {
            let given = |key: &str| params.get(key).filter(|v| !v.is_null());
            if let Some(preset) = given("preset")
                && !preset.as_str().is_some_and(|p| BORDER_PRESETS.contains(&p))
            {
                return Err(refuse(format!("`home.borders` has no preset {preset}. Use one of: {}.", listed(&BORDER_PRESETS))));
            }
            if let Some(style) = given("style")
                && !style.as_str().is_some_and(|s| BORDER_STYLES.contains(&s))
            {
                return Err(refuse(format!("`home.borders` has no style {style}. Use one of: {}.", listed(&BORDER_STYLES))));
            }
            match given("color") {
                Some(colour) if !is_colour(colour) => Err(refuse(format!(
                    "`home.borders` can't read the color {colour}. Use \"#RRGGBB\", or \"auto\" for the automatic color."
                ))),
                _ => Ok(()),
            }
        }
        "sheet.tabColor" => match params.get("color").filter(|c| !c.is_null()) {
            None => Err(refuse("`sheet.tabColor` needs `color`: \"#RRGGBB\", or \"none\" to clear the tab's color.".to_string())),
            Some(colour) if !is_colour(colour) => Err(refuse(format!(
                "`sheet.tabColor` can't read the color {colour}. Use \"#RRGGBB\", or \"none\" to clear the tab's color."
            ))),
            Some(_) => Ok(()),
        },
        "data.sort" => check_sort(params),
        "insert.link" => match params.get("target").filter(|t| !t.is_null()) {
            Some(target) if !target.as_str().is_some_and(is_link_target) => Err(refuse(format!(
                "`insert.link` can't link to {target}. Use a web address (\"https://...\"), a mailbox (\"mailto:...\") or a cell of this workbook (\"Sheet2!A1\")."
            ))),
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaped(id: &str, params: Value) -> Value {
        normalized(id, &params, DateSystem::default()).into_owned()
    }

    #[test]
    fn numbers_and_booleans_are_typed_for_cell_set() {
        assert_eq!(shaped("cell.set", json!({"cell": "A1", "input": 5})), json!({"cell": "A1", "input": "5"}));
        assert_eq!(shaped("cell.set", json!({"cell": "A1", "input": -1234.5})), json!({"cell": "A1", "input": "-1234.5"}));
        assert_eq!(shaped("cell.set", json!({"cell": "A1", "input": true})), json!({"cell": "A1", "input": "TRUE"}));
        assert_eq!(shaped("cell.set", json!({"cell": "A1", "value": false})), json!({"cell": "A1", "value": "FALSE"}));
        // Text, a missing input and null are GridCraft's to read or refuse.
        for same in [json!({"cell": "A1", "input": "5"}), json!({"cell": "A1"}), json!({"cell": "A1", "input": null})] {
            assert!(matches!(normalized("cell.set", &same, DateSystem::default()), Cow::Borrowed(_)), "{same}");
        }
        // Only cell.set's input: another command's number stays a number.
        assert_eq!(shaped("home.fontSize", json!({"range": "A1", "size": 14})), json!({"range": "A1", "size": 14}));
    }

    #[test]
    fn one_row_or_column_is_a_whole_line() {
        assert_eq!(shaped("home.insertRows", json!({"rows": "3"})), json!({"rows": "3:3"}));
        assert_eq!(shaped("home.rowHeight", json!({"rows": 3, "height": 20})), json!({"rows": "3:3", "height": 20}));
        assert_eq!(shaped("home.deleteColumns", json!({"cols": "b"})), json!({"cols": "b:b"}));
        assert_eq!(shaped("home.columnWidth", json!({"cols": "XFD", "width": 80})), json!({"cols": "XFD:XFD", "width": 80}));
        for same in [
            ("home.insertRows", json!({"rows": "2:3"})),
            ("home.insertRows", json!({"rows": "B"})),
            ("home.insertRows", json!({"rows": ""})),
            ("home.insertColumns", json!({"cols": "3"})),
            ("home.insertColumns", json!({"cols": "ABCD"})),
            ("home.bold", json!({"rows": "3"})),
        ] {
            assert_eq!(shaped(same.0, same.1.clone()), same.1);
        }
    }

    #[test]
    fn a_flat_conditional_format_moves_under_rule() {
        let flat =
            json!({"range": "C2:C9", "sheet": "Data", "type": "cellIs", "operator": "greaterThan", "value": 50, "preset": "lightRedFill"});
        assert_eq!(
            shaped("home.conditionalFormat", flat),
            json!({"range": "C2:C9", "sheet": "Data", "type": "cellIs", "operator": "greaterThan", "value": 50, "preset": "lightRedFill",
                "rule": {"type": "cellIs", "operator": "greaterThan", "value": 50, "preset": "lightRedFill"}})
        );
        // A rule that is already there, and a command with neither (GridCraft's dialog), stay.
        for same in [json!({"range": "A1", "rule": {"type": "duplicate"}, "type": "unique"}), json!({"range": "A1"})] {
            assert_eq!(shaped("home.conditionalFormat", same.clone()), same);
        }
    }

    #[test]
    fn validation_bounds_are_text_and_dates_are_serials() {
        let whole = shaped("data.validation", json!({"range": "A1", "type": "whole", "formula1": 0, "formula2": 1000}));
        assert_eq!((&whole["formula1"], &whole["formula2"]), (&json!("0"), &json!("1000")));
        let date = shaped("data.validation", json!({"range": "A1", "type": "date", "operator": "greater", "formula1": "1/1/2024"}));
        assert_eq!(date["formula1"], "45292");
        let time = shaped("data.validation", json!({"range": "A1", "type": "time", "operator": "less", "formula1": "12:00"}));
        assert_eq!(time["formula1"], "0.5");
        // A formula, a number and a reference are not dates; a list's text is never one.
        for (kind, bound) in [("date", "=TODAY()"), ("date", "45292"), ("date", "$B$1"), ("list", "1/1/2024"), ("whole", "1/2")] {
            let same = json!({"range": "A1", "type": kind, "formula1": bound});
            assert_eq!(shaped("data.validation", same.clone()), same);
        }
    }

    #[test]
    fn a_validation_gridcraft_would_store_wrong_is_refused() {
        let refused = |params: Value| {
            let error = check("data.validation", &params).expect_err(&params.to_string());
            assert_eq!((error.code, error.reason), (crate::ErrorCode::Invalid, Some(Reason::Parameters)), "{params}");
            error.message
        };
        assert!(refused(json!({"range": "A1", "type": "integer", "formula1": "0"})).contains("no type `integer`"));
        assert!(
            refused(json!({"range": "A1", "type": "whole", "operator": "atLeast", "formula1": "0"})).contains("no operator \"atLeast\"")
        );
        assert!(refused(json!({"range": "A1", "type": "list", "values": ["Tea", "Coffee"]})).contains("the list as `formula1`"));
        assert!(refused(json!({"range": "A1", "type": "list", "formula1": " "})).contains("the list as `formula1`"));
        assert!(refused(json!({"range": "A1", "type": "custom"})).contains("the formula as `formula1`"));
        assert!(refused(json!({"range": "A1", "type": "whole", "formula1": "0"})).contains("needs both bounds"));
        assert!(
            refused(json!({"range": "A1", "type": "decimal", "operator": "notBetween", "formula1": "0"})).contains("needs both bounds")
        );
        for fine in [
            json!({"range": "A1", "type": "list", "formula1": "Tea,Coffee"}),
            json!({"range": "A1", "type": "whole", "formula1": "0", "formula2": "9"}),
            json!({"range": "A1", "type": "whole", "operator": "greaterThan", "formula1": "0"}),
            json!({"range": "A1", "type": "custom", "formula1": "=A1>0"}),
            json!({"range": "A1", "type": "any"}),
            json!({"range": "A1", "clear": true, "type": "nonsense"}),
            // Without a type GridCraft asks for its dialog.
            json!({"range": "A1"}),
        ] {
            assert_eq!(check("data.validation", &fine), Ok(()), "{fine}");
        }
    }

    #[test]
    fn a_border_preset_gridcraft_would_ignore_is_refused() {
        let error = check("home.borders", &json!({"range": "A1", "preset": "box"})).expect_err("refused");
        assert_eq!(error.reason, Some(Reason::Parameters));
        assert!(error.message.contains("no preset \"box\"") && error.message.contains("outside"), "{}", error.message);
        for fine in [json!({"range": "A1", "preset": "outside"}), json!({"range": "A1"}), json!({"range": "A1", "preset": null})] {
            assert_eq!(check("home.borders", &fine), Ok(()), "{fine}");
        }
    }

    #[test]
    fn a_border_style_or_colour_gridcraft_would_misread_is_refused() {
        let refused = |id: &str, params: Value| {
            let error = check(id, &params).expect_err(&params.to_string());
            assert_eq!((error.code, error.reason), (crate::ErrorCode::Invalid, Some(Reason::Parameters)), "{params}");
            error.message
        };
        // GridCraft draws a thin line for a style it doesn't know, and an automatic one for a
        // colour it can't read.
        let message = refused("home.borders", json!({"range": "A1", "preset": "all", "style": "bold"}));
        assert!(message.contains("no style \"bold\"") && message.contains("thin, medium, thick"), "{message}");
        let message = refused("home.borders", json!({"range": "A1", "preset": "all", "color": "red"}));
        assert!(message.contains("\"red\"") && message.contains("#RRGGBB"), "{message}");
        // It clears the tab's colour for one it can't read, and for none at all.
        let message = refused("sheet.tabColor", json!({"sheet": "Data", "color": "green"}));
        assert!(message.contains("\"green\"") && message.contains("#RRGGBB") && message.contains("\"none\""), "{message}");
        assert!(refused("sheet.tabColor", json!({"sheet": "Data"})).contains("needs `color`"));
        assert!(refused("sheet.tabColor", json!({"color": 255})).contains("#RRGGBB"));
        for (id, fine) in [
            ("home.borders", json!({"range": "A1", "preset": "all", "style": "double", "color": "#FF0000"})),
            ("home.borders", json!({"range": "A1", "preset": "all", "color": "auto"})),
            ("home.borders", json!({"range": "A1", "preset": "all", "color": {"theme": 4}})),
            ("sheet.tabColor", json!({"color": "#0F4761"})),
            ("sheet.tabColor", json!({"color": "0f4761"})),
            ("sheet.tabColor", json!({"color": "FF0F4761"})),
            ("sheet.tabColor", json!({"color": "none"})),
            ("sheet.tabColor", json!({"color": {"theme": 4, "tint": 0.4}})),
        ] {
            assert_eq!(check(id, &fine), Ok(()), "{fine}");
        }
    }

    #[test]
    fn a_sort_gridcraft_would_run_another_way_is_refused() {
        let refused = |params: Value| {
            let error = check("data.sort", &params).expect_err(&params.to_string());
            assert_eq!((error.code, error.reason), (crate::ErrorCode::Invalid, Some(Reason::Parameters)), "{params}");
            error.message
        };
        // Any `order` but "desc" sorted ascending.
        let message = refused(json!({"range": "A1:B9", "keys": [{"column": "B", "order": "down"}]}));
        assert!(message.contains("key 1") && message.contains("\"down\"") && message.contains("\"asc\" or \"desc\""), "{message}");
        // A key whose column can't be read was dropped, and the sort ran on the others.
        let message = refused(json!({"range": "A1:B9", "keys": [{"column": "A"}, {"col": "B", "order": "desc"}]}));
        assert!(message.contains("key 2") && message.contains("`column`"), "{message}");
        assert!(refused(json!({"range": "A1:B9", "keys": [{"column": "A", "by": "color"}]})).contains("values, cellColor, fontColor"));
        assert!(
            refused(json!({"range": "A1:B9", "orientation": "horizontal", "keys": [{"column": "A"}]})).contains("\"rows\" or \"columns\"")
        );
        assert!(refused(json!({"range": "A1:B9", "keys": {"column": "A"}})).contains("a list"));
        for fine in [
            json!({"range": "A1:B9", "keys": [{"column": "B", "order": "desc"}, {"column": 0, "order": "asc"}]}),
            json!({"range": "A1:B9", "keys": [{"column": "$B", "by": "cellColor"}]}),
            json!({"range": "A1:B9", "orientation": "columns", "keys": [{"row": 2}]}),
            // Without keys GridCraft asks for its dialog.
            json!({"range": "A1:B9"}),
        ] {
            assert_eq!(check("data.sort", &fine), Ok(()), "{fine}");
        }
        // The long words are read as the short ones.
        assert_eq!(
            shaped(
                "data.sort",
                json!({"range": "A1:B9", "keys": [{"column": "B", "order": "Descending"}, {"column": "A", "order": "ASC"}]})
            ),
            json!({"range": "A1:B9", "keys": [{"column": "B", "order": "desc"}, {"column": "A", "order": "asc"}]})
        );
    }

    #[test]
    fn a_link_goes_to_the_web_a_mailbox_or_a_cell() {
        let refused = |params: Value| {
            let error = check("insert.link", &params).expect_err(&params.to_string());
            assert_eq!((error.code, error.reason), (crate::ErrorCode::Invalid, Some(Reason::Parameters)), "{params}");
            error.message
        };
        // A link to a file or a network share is written into the saved workbook as one, and
        // opens it on whoever clicks; a name or a word is no place in the workbook.
        for target in ["file:///etc/passwd", "\\\\server\\share\\x.xlsx", "javascript:alert(1)", "ftp://host/x", "C:\\x.xlsx", "Totals", ""]
        {
            let message = refused(json!({"cell": "A1", "target": target}));
            assert!(message.contains("https://") && message.contains("mailto:") && message.contains("Sheet2!A1"), "{target}: {message}");
        }
        assert!(refused(json!({"cell": "A1", "target": 7})).contains("https://"));
        for target in [
            "https://example.com/a?b=1#c",
            "HTTP://example.com",
            "mailto:ann@example.com",
            "Sheet2!A1",
            "'My Data'!B2:C3",
            "#Sheet2!A1",
            "B7",
        ] {
            assert_eq!(check("insert.link", &json!({"cell": "A1", "target": target})), Ok(()), "{target}");
        }
        // Without a target GridCraft asks for its dialog; a removal has none.
        assert_eq!(check("insert.link", &json!({"cell": "A1"})), Ok(()));
        assert_eq!(check("insert.link", &json!({"cell": "A1", "remove": true})), Ok(()));
        // `url` is read as `target`.
        assert_eq!(
            shaped("insert.link", json!({"cell": "A1", "url": "https://example.com", "text": "Site"})),
            json!({"cell": "A1", "url": "https://example.com", "target": "https://example.com", "text": "Site"})
        );
    }
}
