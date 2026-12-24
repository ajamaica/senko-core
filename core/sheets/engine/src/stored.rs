//! What a command may leave in a workbook: only what a saved file can hold and Senko can open
//! again. Excel refuses an edit that would make a formula longer than 8,192 characters (a
//! column insert or a sheet rename lengthens every reference) or a cell's text longer than
//! 32,767; so does Senko, by undoing the command.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gridcraft_formula::lexer::Tok;
use gridcraft_model::{CellStore, CfRule, CfValueKind, Sheet, Workbook};
use serde_json::Value as Json;

use crate::commands::MAX_TEXT_CHARS;
use crate::policy::MAX_FORMULA_LENGTH;
use crate::{Error, ErrorCode, Reason, Result};

fn formula_too_long() -> Error {
    Error::limit(format!("A formula would be longer than {MAX_FORMULA_LENGTH} characters, so Senko didn't make the change."))
        .because(Reason::FormulaLength)
}

fn text_too_long() -> Error {
    Error::limit(format!("A cell would hold more than {MAX_TEXT_CHARS} characters, so Senko didn't make the change."))
        .because(Reason::TextLength)
}

/// Formula text in the printed form the writer saves (a cell's formula text already is), counted
/// as `policy::open` counts it when the file is read again ([`saved_chars`]).
fn formula(text: &str) -> Result<()> {
    if text.len() as u64 > MAX_FORMULA_LENGTH && saved_chars(text) > MAX_FORMULA_LENGTH {
        return Err(formula_too_long());
    }
    Ok(())
}

const PARAM_PREFIX: &str = "_xlpm.";

fn is_param(name: &str) -> bool {
    name.get(..PARAM_PREFIX.len()).is_some_and(|p| p.eq_ignore_ascii_case(PARAM_PREFIX))
}

/// The length `policy::open` measures for this formula once GridCraft's writer has saved it: the
/// characters it shows (Senko patch 0010, `display_chars`), where a `_xlpm.` typed in front of a
/// name counts as shown. The writer puts its own `_xlpm.` in front of every LET and LAMBDA
/// parameter, so a typed one is saved as `_xlpm._xlpm.x`, and only the writer's is left out of
/// the count. Counted in full outside a LET or LAMBDA too (where the writer adds nothing and
/// the name can't resolve), which can only measure longer than the file.
fn saved_chars(text: &str) -> u64 {
    let body = text.strip_prefix('=').unwrap_or(text);
    let shown = gridcraft_formula::display_chars(body) as u64;
    if !body.as_bytes().windows(PARAM_PREFIX.len()).any(|w| w.eq_ignore_ascii_case(PARAM_PREFIX.as_bytes())) {
        return shown;
    }
    // The tokens `display_chars` takes a `_xlpm.` off (a failed tokenize takes none off).
    let typed = gridcraft_formula::lexer::tokenize(body).map_or(0, |toks| {
        toks.iter()
            .filter(|t| match &t.tok {
                Tok::Word(w) => is_param(w),
                Tok::Func(name) => is_param(&gridcraft_formula::normalize_function_name(name)),
                _ => false,
            })
            .count()
    });
    shown + (PARAM_PREFIX.len() * typed) as u64
}

/// Formula text a command stored outside a cell (a name, a conditional format, a validation, a
/// table column, a chart series), as GridCraft's writer saves it (`fmla::text_to_file`): printed
/// from its parse, which can be longer than what was sent (`1e5` is written `100000`, `.5` is
/// written `0.5`), or the text itself when it doesn't parse.
fn written(text: &str) -> Result<()> {
    let body = text.strip_prefix('=').unwrap_or(text);
    match gridcraft_formula::parse(body) {
        Ok(e) => formula(&gridcraft_formula::print(&e)),
        Err(_) => formula(body),
    }
}

/// A validation formula as the writer saves it: a quoted list as it is, else printed.
fn validation(text: &str) -> Result<()> {
    let text = text.trim();
    if text.starts_with('"') { formula(text) } else { written(text) }
}

/// A formula GridCraft writes around `text` (a conditional format's text rule), `copies` times,
/// with room for the wrapper (`NOT(ISERROR(SEARCH("…",XFD1048576)))` and the like).
fn wrapped(text: &str, copies: u64) -> Result<()> {
    let quoted = text.chars().count() as u64 + text.matches('"').count() as u64 + 2;
    if copies * quoted + 48 > MAX_FORMULA_LENGTH {
        return Err(formula_too_long());
    }
    Ok(())
}

fn too_long_text(t: &str) -> bool {
    t.len() > MAX_TEXT_CHARS && t.chars().nth(MAX_TEXT_CHARS).is_some()
}

/// A formula a sheet holds outside its cells, and how the writer saves it.
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum Home<'a> {
    Written(&'a str),
    Validation(&'a str),
    Wrapped(&'a str, u64),
}

impl Home<'_> {
    fn check(self) -> Result<()> {
        match self {
            Home::Written(f) => written(f),
            Home::Validation(f) => validation(f),
            Home::Wrapped(text, copies) => wrapped(text, copies),
        }
    }
}

/// Every conditional-format, validation, table and chart formula of `sheet`.
fn homes(sheet: &Sheet) -> Vec<Home<'_>> {
    fn threshold(k: &CfValueKind) -> Option<&str> {
        match k {
            CfValueKind::Formula(f) => Some(f),
            _ => None,
        }
    }
    let mut out = Vec::new();
    for cf in &sheet.cond_formats {
        match &cf.rule {
            CfRule::CellIs { a, b, .. } => out.extend([Some(a.as_str()), b.as_deref()].into_iter().flatten().map(Home::Written)),
            CfRule::Expression { formula: f, .. } => out.push(Home::Written(f)),
            CfRule::ContainsText { text, .. } | CfRule::NotContainsText { text, .. } => out.push(Home::Wrapped(text, 1)),
            CfRule::BeginsWith { text, .. } | CfRule::EndsWith { text, .. } => out.push(Home::Wrapped(text, 2)),
            CfRule::ColorScale { stops } => out.extend(stops.iter().filter_map(|(k, _)| threshold(k)).map(Home::Written)),
            CfRule::DataBar { min, max, .. } => out.extend([min, max].into_iter().filter_map(threshold).map(Home::Written)),
            CfRule::IconSet { thresholds, .. } => out.extend(thresholds.iter().filter_map(threshold).map(Home::Written)),
            _ => {}
        }
    }
    for v in &sheet.validations {
        out.extend([Some(v.f1.as_str()), v.f2.as_deref()].into_iter().flatten().map(Home::Validation));
    }
    for column in sheet.tables.iter().flat_map(|t| &t.columns) {
        out.extend([column.formula.as_deref(), column.totals_label.as_deref()].into_iter().flatten().map(Home::Written));
    }
    for s in sheet.charts.iter().flat_map(|c| &c.series) {
        out.extend(
            [Some(&s.values), s.name.as_ref(), s.categories.as_ref(), s.bubble_sizes.as_ref()]
                .into_iter()
                .flatten()
                .map(|f| Home::Written(f)),
        );
    }
    out
}

/// The cells that differ between `before` and `after` (GridCraft's `CellStore::diff`, which
/// skips the 64-row bands both still share). Text over the cell limit that one of those cells
/// already held before (a row insert, a sort or a cut moved it) is not new, so it passes, as
/// often as it was there: content a file brought in is never blamed on an edit, and an edit
/// can't make more copies of it.
fn cells(before: &CellStore, after: &CellStore) -> Result<()> {
    let changed = after.diff(before);
    // How often each long text was in a changed cell before, made on the first long text found.
    let mut moved: Option<HashMap<&str, usize>> = None;
    for at in &changed {
        let Some(cell) = after.get(*at) else { continue };
        match (&cell.formula, &cell.value) {
            (Some(f), _) => formula(&f.text)?,
            (None, gridcraft_core::Value::Text(t)) if too_long_text(t) => {
                let moved = moved.get_or_insert_with(|| {
                    let mut counts = HashMap::new();
                    for p in &changed {
                        if let Some((None, gridcraft_core::Value::Text(old))) = before.get(*p).map(|c| (&c.formula, &c.value))
                            && too_long_text(old)
                        {
                            *counts.entry(&**old).or_insert(0) += 1;
                        }
                    }
                    counts
                });
                match moved.get_mut(&**t) {
                    Some(left) if *left > 0 => *left -= 1,
                    _ => return Err(text_too_long()),
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The sheet each sheet of `after` was in `before`: the one with its name (matched as
/// GridCraft's `sheet_index` matches); else, for a renamed sheet, the sheet whose name is gone
/// from `after` and whose cells differ least from it, each used once; else none (a new sheet,
/// checked whole). Never by position: inserting or deleting a sheet moves the ones after it.
pub(crate) fn earlier<'a>(before: &'a Workbook, after: &Workbook) -> Vec<Option<&'a Sheet>> {
    let mut pairs: Vec<Option<&Sheet>> =
        after.sheets.iter().map(|s| before.sheet_index(&s.name).and_then(|i| before.sheets.get(i)).map(|s| &**s)).collect();
    for old in before.sheets.iter().filter(|s| after.sheet_index(&s.name).is_none()) {
        let renamed = (0..after.sheets.len())
            .filter(|&i| pairs[i].is_none())
            .min_by_key(|&i| after.sheets.get(i).map_or(usize::MAX, |s| s.cells.diff(&old.cells).len()));
        if let Some(i) = renamed {
            pairs[i] = Some(old);
        }
    }
    pairs
}

/// Checks what changed between `before` and `after`: every defined name whose formula is new,
/// and on each sheet the command touched (sheets it didn't touch are still shared, possibly
/// moved, and skipped), compared with its own earlier version ([`earlier`]): the cells that
/// differ, every conditional-format, validation, table and chart formula that is new, and every
/// sparkline source.
pub fn check(before: &Workbook, after: &Workbook) -> Result<()> {
    let names: HashSet<&str> = before.names.iter().map(|n| n.formula.as_str()).collect();
    for name in after.names.iter().filter(|n| !names.contains(n.formula.as_str())) {
        written(&name.formula)?;
    }
    let empty = CellStore::new();
    for (sheet, old) in after.sheets.iter().zip(earlier(before, after)) {
        if before.sheets.iter().any(|old| Arc::ptr_eq(old, sheet)) {
            continue;
        }
        cells(old.map_or(&empty, |s| &s.cells), &sheet.cells)?;
        let kept: HashSet<Home> = old.map(|s| homes(s).into_iter().collect()).unwrap_or_default();
        homes(sheet).into_iter().filter(|h| !kept.contains(h)).try_for_each(Home::check)?;
        // Written with the sheet's own name in front when the source has none, so a rename
        // lengthens it without changing the source.
        for sp in &sheet.sparklines {
            if sp.source.contains('!') {
                formula(&sp.source)?;
            } else {
                formula(&format!("{}!{}", gridcraft_formula::quote_sheet(&sheet.name), sp.source))?;
            }
        }
    }
    Ok(())
}

/// GridCraft's parser refuses a formula over 8,192 characters with an ordinary parse error,
/// which is a `limit`, not an engine failure. It is relabelled only when that length check is
/// what failed: the parser's message says so, or the command reports only "There's a problem
/// with this formula." (`formulas.defineName`) and a formula it was sent fails the parser's
/// length check. GridCraft's Replace refuses text grown past the cell limit in the same way, and
/// that is a `limit` too. Any other error (a bad cell address, say) is reported as it is.
pub fn classify(error: Error, params: &Json) -> Error {
    if error.code != ErrorCode::Engine {
        return error;
    }
    let length = format!("formula is longer than {} characters", gridcraft_formula::MAX_FORMULA_LEN);
    if error.message.contains(&length) || (error.message == GENERIC && sends_long_formula(params, &length, 0)) {
        return formula_too_long();
    }
    // `edit.replace` refuses a replacement that grows a cell's text past the cell limit.
    if error.message.starts_with("The replacement makes the text of ") && error.message.ends_with(" too long.") {
        return text_too_long();
    }
    error
}

/// What GridCraft's `formulas.defineName` says about any formula its parser refuses.
const GENERIC: &str = "There's a problem with this formula.";

/// Whether a string in `params` fails GridCraft's parser on its length.
fn sends_long_formula(params: &Json, length: &str, depth: usize) -> bool {
    match params {
        Json::String(s) => {
            s.len() as u64 > MAX_FORMULA_LENGTH
                && gridcraft_formula::parse(s.trim_start().trim_start_matches('=')).is_err_and(|e| e.msg.contains(length))
        }
        Json::Array(items) if depth < crate::commands::MAX_DEPTH => items.iter().any(|v| sends_long_formula(v, length, depth + 1)),
        Json::Object(map) if depth < crate::commands::MAX_DEPTH => map.values().any(|v| sends_long_formula(v, length, depth + 1)),
        _ => false,
    }
}
