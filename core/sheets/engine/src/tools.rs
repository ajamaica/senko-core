//! Reasons for the refusals of the editors' analysis, auditing, moving and Solver commands
//! (`editing-commands.md`, "Analysis, auditing, outlines and Solver"). GridCraft refuses with
//! English text only; the editors act on the `reason` (ask before replacing data, say that a
//! cell has no list), so no host matches messages. Only the refusals listed here get one;
//! every other refusal of these commands keeps GridCraft's message and no reason.
use crate::{Error, ErrorCode};

/// The cells a command would write already hold data: ask, then send it again with
/// `overwrite: true`.
pub const WOULD_OVERWRITE: &str = "would_overwrite";
/// The selection holds no numbers to total (or no data at all).
pub const NO_NUMBERS: &str = "no_numbers";
/// The cell has no list validation.
pub const NO_LIST: &str = "no_list";
/// The cell has no precedents (or no dependents) to select.
pub const NO_CELLS: &str = "no_cells";

/// GridCraft's messages at the pin (`cmd/edit/clipboard.rs`, `cmd/quick_analysis.rs`,
/// `cmd/solver.rs`, `cmd/data/validation.rs`, `cmd/formulas.rs`). None of them quotes the
/// user's text: the only variable parts are cell references GridCraft wrote itself.
fn reason(id: &str, message: &str) -> Option<&'static str> {
    match id {
        "range.move" => message.starts_with("confirm: There's already data here.").then_some(WOULD_OVERWRITE),
        "analysis.addTotal" | "analysis.addSparklines" => {
            if message.starts_with("The cells next to the selection already hold data") {
                Some(WOULD_OVERWRITE)
            } else if message == "The selection holds no numbers." || message.starts_with("There is no data to analyse") {
                Some(NO_NUMBERS)
            } else {
                None
            }
        }
        "data.solverSaveModel" => {
            (message.starts_with("The range ") && message.contains(" already holds data (")).then_some(WOULD_OVERWRITE)
        }
        "data.validationList" => message.ends_with(" has no list validation").then_some(NO_LIST),
        "formulas.selectPrecedents" => message.ends_with(": No precedent cells.").then_some(NO_CELLS),
        "formulas.selectDependents" => message.ends_with(": No dependent cells.").then_some(NO_CELLS),
        _ => None,
    }
}

/// An editor tool's refusal with its `reason`, when it has one. Senko's own refusals (limits,
/// blocked parameters, a stale revision) and refusals that already carry a reason keep theirs.
pub fn with_reason(id: &str, error: Error) -> Error {
    if error.code != ErrorCode::Engine || error.detail.is_some() {
        return error;
    }
    match reason(id, &error.message) {
        Some(reason) => Error { detail: Some(reason), ..error },
        None => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gridcraft_messages_get_their_reasons() {
        let reason = |id: &str, m: &str| with_reason(id, Error::engine(m)).detail;
        assert_eq!(
            reason("range.move", "confirm: There's already data here. Do you want to replace it? (run again with `overwrite: true`)"),
            Some(WOULD_OVERWRITE)
        );
        assert_eq!(
            reason("analysis.addTotal", "The cells next to the selection already hold data; clear them first."),
            Some(WOULD_OVERWRITE)
        );
        assert_eq!(reason("analysis.addSparklines", "The selection holds no numbers."), Some(NO_NUMBERS));
        assert_eq!(reason("analysis.addTotal", "There is no data to analyse in the selection."), Some(NO_NUMBERS));
        assert_eq!(
            reason("data.solverSaveModel", "The range R1:R5 already holds data (R1 isn't empty); pass overwrite: true to replace it."),
            Some(WOULD_OVERWRITE)
        );
        assert_eq!(reason("data.validationList", "L3 has no list validation"), Some(NO_LIST));
        assert_eq!(reason("formulas.selectDependents", "invalid parameters for `cell`: No dependent cells."), Some(NO_CELLS));
        assert_eq!(reason("formulas.selectPrecedents", "invalid parameters for `cell`: No precedent cells."), Some(NO_CELLS));
        // Another command, another message, or not GridCraft's refusal: unchanged.
        assert_eq!(reason("cell.set", "confirm: There's already data here."), None);
        assert_eq!(reason("range.move", "invalid parameters for `range.move`: missing `to`"), None);
        assert_eq!(with_reason("range.move", Error::limit("confirm: There's already data here.")).detail, None);
    }
}
