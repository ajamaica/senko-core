//! Reasons for GridCraft's PivotTable refusals (`editing-commands.md`, "Pivot tables"). GridCraft
//! refuses with English text only; the editors act on the `reason` (ask before replacing data,
//! point at the field), so no host matches messages. Every refusal of a PivotTable command gets
//! one: GridCraft's own (`engine`) by its message at the pin, the fallback `other`.
use crate::{Error, ErrorCode};

/// The commands whose refusals carry a PivotTable reason.
pub fn is_pivot_command(id: &str) -> bool {
    id.starts_with("pivot.")
        || matches!(
            id,
            "insert.pivotTable" | "insert.recommendedPivotTables" | "table.summarizePivot" | "insert.pivotChart" | "data.refreshAll"
        )
}

/// GridCraft's messages at the pin (`engine/src/pivot.rs`, `cmd/pivot.rs`) and their reasons.
/// GridCraft gives text only (`EngineError::BadParams`, `Other` and `Disabled` carry a string),
/// so each pattern is the fixed start of one of its messages, matched against the message's
/// body ([`body`]): the command prefix taken off and every backtick-quoted span (a field, a
/// name, a sheet, a parameter value: the user's text) emptied. A field named `protected`, or
/// any name holding one of these phrases, never picks a reason. First match wins.
const REASONS: [(&str, &str); 39] = [
    // The destination holds data; the sheet name after it is the user's, so this one is first.
    ("There's already data in ", "would_overwrite"),
    ("A PivotTable report cannot overlap another PivotTable report.", "overlaps_pivot"),
    ("The PivotTable report can't overlap its source data.", "overlaps_source"),
    ("A PivotTable report cannot overlap a table.", "overlaps_table"),
    ("The PivotTable report will not fit on the sheet.", "no_room"),
    ("The PivotTable report is too large.", "no_room"),
    ("The cell or chart you're trying to change is on a protected sheet.", "protected"),
    ("The workbook is protected and cannot be changed.", "protected"),
    ("The reference isn't valid.", "no_source"),
    ("The table needs a header row", "no_source"),
    ("The source range is too large for a PivotTable.", "source_too_large"),
    ("no PivotTable ``", "no_pivot"),
    ("select a cell in a PivotTable", "no_pivot"),
    // Show Details: the cell isn't a value, subtotal or grand total of a report, or the
    // PivotTable's Enable show details option is off.
    ("select a value cell in a PivotTable", "no_value_cell"),
    ("Show Details is turned off for this PivotTable.", "details_off"),
    ("There's no such PivotTable.", "no_pivot"),
    ("select a cell in a table", "no_source"),
    ("no field `` in the source data", "bad_field"),
    ("`` isn't in the ", "bad_field"),
    ("missing `field`", "bad_field"),
    ("a field object needs `field`", "bad_field"),
    ("fields are names or", "bad_field"),
    ("pass `field` or `index`", "bad_field"),
    ("no value field at that index", "bad_field"),
    ("There's no such calculated field.", "bad_field"),
    ("no calculated field ``", "bad_field"),
    ("A calculated field can only be placed in the Values area.", "bad_area"),
    ("unknown area ``", "bad_area"),
    ("missing `area`", "bad_area"),
    ("PivotTable field name already exists.", "name_taken"),
    ("A PivotTable with that name already exists.", "name_taken"),
    ("A PivotTable can have at most ", "too_many_fields"),
    ("You must select at least one item.", "empty_filter"),
    ("Cannot group that selection.", "cannot_group"),
    ("`` refers to itself through its formula", "bad_formula"),
    ("missing `formula`", "bad_formula"),
    ("The name isn't valid.", "bad_name"),
    ("`name` must be 1 to 255 characters", "bad_name"),
    // unknown function, showAs, order, grouping, layout, subtotals or mode: a bad parameter
    // value (not for a calculated field, whose formula errors are bad_formula).
    ("unknown ", "bad_param"),
];

/// A GridCraft message's fixed text: without `invalid parameters for `…`: ` or `command `…` is
/// not available right now: `, and with every backtick-quoted span emptied (`no field ``
/// in the source data`).
fn body(message: &str) -> String {
    let mut rest = message;
    for prefix in ["invalid parameters for `", "command `"] {
        if let Some(after) = rest.strip_prefix(prefix)
            && let Some(at) = after.find(['`'])
        {
            let tail = &after[at + 1..];
            rest = tail.strip_prefix(": ").or_else(|| tail.strip_prefix(" is not available right now: ")).unwrap_or(tail);
            break;
        }
    }
    let mut out = String::with_capacity(rest.len());
    let mut quoted = false;
    for c in rest.chars() {
        if c == '`' {
            quoted = !quoted;
            out.push(c);
        } else if !quoted {
            out.push(c);
        }
    }
    out
}

/// A PivotTable command's refusal with its `reason`. Senko's own refusals (limits, blocked
/// parameters, a stale revision) keep theirs.
pub fn with_reason(id: &str, error: Error) -> Error {
    if !is_pivot_command(id) || error.code != ErrorCode::Engine || error.detail.is_some() {
        return error;
    }
    let fixed = body(&error.message);
    let calculated = id == "pivot.calculatedField";
    let reason =
        REASONS.iter().filter(|(_, r)| !(calculated && *r == "bad_param")).find(|(text, _)| fixed.starts_with(text)).map(|(_, r)| *r);
    let reason = reason.unwrap_or(if calculated { "bad_formula" } else { "other" });
    Error { detail: Some(reason), ..error }
}

/// Every reason a PivotTable refusal can carry, for `editing-commands.md` and its test.
pub fn reasons() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for (_, r) in REASONS.iter().chain(&[("", "bad_formula"), ("", "other")]) {
        if !out.contains(r) {
            out.push(r);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gridcraft_messages_get_their_reasons() {
        let engine = |m: &str| Error::engine(m);
        let reason = |id: &str, m: &str| with_reason(id, engine(m)).detail;
        assert_eq!(
            reason(
                "insert.pivotTable",
                "There's already data in Sheet1!F3. Do you want to replace it? (Run again with replace: true to overwrite.)"
            ),
            Some("would_overwrite")
        );
        assert_eq!(
            reason("pivot.addField", "invalid parameters for `pivot.addField`: no field `Nope` in the source data"),
            Some("bad_field")
        );
        assert_eq!(reason("pivot.addField", "invalid parameters for `pivot`: no PivotTable `X`"), Some("no_pivot"));
        assert_eq!(reason("pivot.filter", "You must select at least one item."), Some("empty_filter"));
        assert_eq!(reason("pivot.refresh", "something new"), Some("other"));
        assert_eq!(
            reason("pivot.showDetails", "command `pivot.showDetails` is not available right now: select a value cell in a PivotTable"),
            Some("no_value_cell")
        );
        assert_eq!(reason("pivot.showDetails", "Show Details is turned off for this PivotTable."), Some("details_off"));
        // User text never picks a reason: a field named `protected`, a field or name holding a
        // phrase, a sheet named like one.
        assert_eq!(
            reason("pivot.addField", "invalid parameters for `pivot.addField`: no field `protected` in the source data"),
            Some("bad_field")
        );
        assert_eq!(
            reason("pivot.removeField", "invalid parameters for `pivot.removeField`: `unknown already exists` isn't in the rows area"),
            Some("bad_field")
        );
        assert_eq!(
            reason(
                "insert.pivotTable",
                "There's already data in 'protected sheet'!A1. Do you want to replace it? (Run again with replace: true to overwrite.)"
            ),
            Some("would_overwrite")
        );
        assert_eq!(reason("pivot.addField", "The cell or chart you're trying to change is on a protected sheet."), Some("protected"));
        assert_eq!(reason("pivot.sort", "invalid parameters for `pivot.sort`: unknown order `up` (asc|desc|none)"), Some("bad_param"));
        assert_eq!(
            reason("pivot.addField", "command `pivot` is not available right now: select a cell in a PivotTable (or pass `pivot`)"),
            Some("no_pivot")
        );
        // A calculated field's formula errors are bad_formula, whatever they say.
        assert_eq!(
            reason("pivot.calculatedField", "invalid parameters for `pivot.calculatedField`: unknown field protected"),
            Some("bad_formula")
        );
        // Not a PivotTable command, or not GridCraft's refusal: unchanged.
        assert_eq!(reason("cell.set", "There's already data in A1"), None);
        assert_eq!(with_reason("pivot.addField", Error::limit("too long")).detail, None);
    }
}
