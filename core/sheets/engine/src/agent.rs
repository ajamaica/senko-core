//! The chat agent's queries, `SS_AGENT` (src/shared/sheets/agent.md): the outline, a capped
//! Markdown read, the allowlist check of an edit batch, and a summary of what changed since a
//! revision. They only read the workbook. Hosts parse the `senko-sheets` command, check
//! permissions and paths, and write files; everything the two platforms must answer alike is
//! here.
//!
//! Every output is bounded: a read stops at [`MAX_READ_CELLS`] cells or [`MAX_READ_BYTES`] of
//! text and cuts each text at [`MAX_CELL_CHARS`] characters before it is copied; the outline
//! lists at most [`MAX_NAMES`] names; a summary at most [`MAX_RANGES`] ranges per sheet.
//! Display text needs GridCraft's number formats, so call these on a [`worker`](crate::worker)
//! (as [`SheetsWorkbook::agent`](crate::SheetsWorkbook::agent) does).
use std::collections::{HashMap, HashSet};

use gridcraft_core::{CellRef, RangeRef, Value, col_to_letters};
use gridcraft_model::{CellStore, Sheet, Visibility, Workbook};
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};

use crate::warnings::{Effect, Warning};
use crate::workbook::{Command, MAX_BATCH};
use crate::{Error, ErrorCode, Reason, Result, commands, locale::SheetLocale, names, numfmt, stored};

/// Most cells one read covers, empty ones included.
pub const MAX_READ_CELLS: u64 = 2_000;
/// Most bytes of text (the Markdown table, or the grid's texts counted as the table would be)
/// one read returns.
pub const MAX_READ_BYTES: usize = 32 * 1024;
/// Longest text shown for one cell, in characters (each side of a formula's arrow); longer text
/// is cut with `…`.
pub const MAX_CELL_CHARS: usize = 1_000;
/// Most defined names an outline lists.
pub const MAX_NAMES: usize = 100;
/// Most ranges a summary lists per sheet.
pub const MAX_RANGES: usize = 20;
/// Most sheets a summary's sentence names.
pub const MAX_SUMMARY_SHEETS: usize = 10;
/// Most ranges a summary's sentence names per sheet.
const MAX_SENTENCE_RANGES: usize = 5;
/// The card preview: rows, columns and characters per text.
pub const PREVIEW_ROWS: u32 = 5;
pub const PREVIEW_COLS: u32 = 4;
pub const PREVIEW_CHARS: usize = 40;
/// Earlier revisions a session keeps for [`summarize`].
pub const KEPT_REVISIONS: usize = 32;

/// The command ids in the tables of src/shared/sheets/editing-commands.md, in its order (the test
/// `the_allowlist_is_the_editing_table` keeps them equal).
pub const EDITING_COMMANDS: &[&str] = &[
    "selection.set",
    "cell.get",
    "cell.set",
    "edit.copy",
    "edit.cut",
    "edit.paste",
    "edit.pasteSpecial",
    "edit.clearClipboard",
    "edit.fillDown",
    "edit.fillRight",
    "edit.autoFill",
    "edit.fillSeries",
    "home.insertRows",
    "home.insertColumns",
    "home.deleteRows",
    "home.deleteColumns",
    "edit.clearContents",
    "edit.clearFormats",
    "edit.clearAll",
    "home.insertSheet",
    "sheet.rename",
    "home.deleteSheet",
    "sheet.move",
    "sheet.hide",
    "sheet.unhide",
    "sheet.activate",
    "home.numberFormat",
    "home.percent",
    "home.bold",
    "home.italic",
    "home.underline",
    "home.strikethrough",
    "home.fontSize",
    "home.fontName",
    "home.fontColor",
    "home.fillColor",
    "home.borders",
    "home.alignLeft",
    "home.alignCenter",
    "home.alignRight",
    "home.alignTop",
    "home.alignMiddle",
    "home.alignBottom",
    "home.wrapText",
    "home.mergeCenter",
    "home.mergeCells",
    "home.mergeAcross",
    "home.unmergeCells",
    "data.sortAscending",
    "data.sortDescending",
    "data.sort",
    "data.filter",
    "data.clearFilter",
    "home.rowHeight",
    "home.columnWidth",
    "home.autofitRowHeight",
    "home.autofitColumnWidth",
    "edit.undo",
    "edit.redo",
    "history.list",
];

/// The read commands an agent edit may run: GridCraft `query` commands whose answer is bounded
/// (one cell, a few numbers, at most 100 history labels). The others (`sheet.read`,
/// `document.inspect`, `formulas.evaluate`, the catalogs and lists) can answer with a whole
/// sheet; the agent reads through [`read`] instead.
pub const READ_COMMANDS: &[&str] = &["cell.get", "selection.stats", "history.list", "data.validate", "review.workbookStatistics"];

/// Editing-table commands an agent edit may not run, because the agent shares a live editor's
/// session: the user's clipboard and undo history are the user's. `(id, reason, why)`.
pub const USER_STATE: &[(&str, &str, &str)] = &[
    ("edit.copy", "clipboard", "it would replace the user's clipboard"),
    ("edit.cut", "clipboard", "it would replace the user's clipboard"),
    ("edit.pasteSpecial", "clipboard", "it pastes the user's clipboard"),
    ("edit.clearClipboard", "clipboard", "it would clear the user's clipboard"),
    ("edit.undo", "history", "it would undo the user's own steps"),
    ("edit.redo", "history", "it would redo the user's own steps"),
];

/// Rich spreadsheet commands exposed to the agent beyond the basic editing table: charts,
/// Excel tables, conditional formatting, freeze panes, data validation, defined names, comments
/// and notes, links, tab colors, hide/unhide rows/columns, and cell indentation.
pub const RICH_COMMANDS: &[&str] = &[
    "insert.chart",
    "chart.set",
    "chart.delete",
    "chart.switchRowColumn",
    "home.formatAsTable",
    "table.style",
    "table.totalRow",
    "home.conditionalFormat",
    "home.clearRules",
    "view.freezeTopRow",
    "view.freezeFirstColumn",
    "view.freezePanes",
    "view.unfreezePanes",
    "data.validation",
    "formulas.defineName",
    "formulas.deleteName",
    "review.newComment",
    "review.newNote",
    "insert.link",
    "sheet.tabColor",
    "home.hideRows",
    "home.unhideRows",
    "home.hideColumns",
    "home.unhideColumns",
    "home.increaseIndent",
    "home.decreaseIndent",
];

/// Whether an agent edit may run `id`: a command of the editing table that leaves the user's
/// clipboard and history alone ([`USER_STATE`]), one of [`RICH_COMMANDS`], or one of the bounded
/// [`READ_COMMANDS`], unless Senko blocks it. `edit.paste` must carry `text` as well (see [`check_edit`]).
pub fn allowed(id: &str) -> bool {
    if commands::blocked_reason(id).is_some() {
        return false;
    }
    (EDITING_COMMANDS.contains(&id) && !USER_STATE.iter().any(|(u, _, _)| *u == id))
        || RICH_COMMANDS.contains(&id)
        || READ_COMMANDS.contains(&id)
}

/// Most bytes of JSON an edit's per-command results return together. A result that doesn't fit
/// in what is left is replaced by `{"omitted": <its size in bytes>}`, so an `SS_EDIT` or
/// `SS_COMMIT_EDIT` answer (at most this plus 256 short markers) always fits the room the bridge
/// reserved before the edit ran.
pub const MAX_RESULTS_BYTES: usize = 32 * 1024;

/// An edit's results within [`MAX_RESULTS_BYTES`], in order.
pub fn cap_results(results: Vec<Json>) -> Vec<Json> {
    let mut left = MAX_RESULTS_BYTES;
    results
        .into_iter()
        .map(|result| {
            let size = serde_json::to_string(&result).map_or(usize::MAX, |t| t.len());
            if size <= left {
                left -= size;
                return result;
            }
            json!({"omitted": size})
        })
        .collect()
}

/// One `SS_AGENT` request.
#[derive(Clone, Debug)]
pub enum Request {
    /// Whether the session is a Sheets editor's (`open`): only then is `revision` reported.
    Outline(bool),
    Read(ReadRequest),
    CheckEdit(Vec<Command>),
    /// The revision to compare with now.
    Summarize(u64),
}

/// A sheet by index (0-based) or by name.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum SheetArg {
    Index(usize),
    Name(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadFormat {
    #[default]
    Markdown,
    Grid,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    #[serde(default)]
    pub sheet: Option<SheetArg>,
    #[serde(default)]
    pub range: Option<String>,
    #[serde(default)]
    pub formulas: bool,
    #[serde(default)]
    pub format: ReadFormat,
    /// The session is a Sheets editor's: the reply carries `revision`.
    #[serde(default)]
    pub open: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlineRequest {
    #[serde(default)]
    open: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckEditRequest {
    commands: Vec<Json>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SummarizeRequest {
    before: u64,
}

fn fields<T: serde::de::DeserializeOwned>(op: &str, rest: Map<String, Json>) -> Result<T> {
    serde_json::from_value(Json::Object(rest)).map_err(|e| Error::invalid(format!("The `{op}` request isn't valid: {e}")))
}

impl Request {
    /// `{"op": "outline" | "read" | "check_edit" | "summarize", …}`. Anything else is `invalid`.
    pub fn parse(request: &Json) -> Result<Request> {
        let Json::Object(map) = request else {
            return Err(Error::invalid("The request must be a JSON object with an `op`."));
        };
        let mut rest = map.clone();
        let op = match rest.remove("op") {
            Some(Json::String(op)) => op,
            _ => return Err(Error::invalid("The request needs `op`: outline, read, check_edit or summarize.")),
        };
        match op.as_str() {
            "outline" => fields::<OutlineRequest>(&op, rest).map(|r| Request::Outline(r.open)),
            "read" => fields(&op, rest).map(Request::Read),
            "check_edit" => {
                let request: CheckEditRequest = fields(&op, rest)?;
                if request.commands.is_empty() || request.commands.len() > MAX_BATCH {
                    return Err(Error::invalid(format!("Send 1 to {MAX_BATCH} commands.")));
                }
                let commands = request
                    .commands
                    .into_iter()
                    .enumerate()
                    .map(|(i, c)| {
                        serde_json::from_value::<Command>(c)
                            .map_err(|e| Error::invalid(format!("Command {} isn't {{\"id\", \"params\"}}: {e}", i + 1)))
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(Request::CheckEdit(commands))
            }
            "summarize" => fields::<SummarizeRequest>(&op, rest).map(|r| Request::Summarize(r.before)),
            other => Err(Error::invalid(format!("Unknown op `{other}`. Use outline, read, check_edit or summarize."))),
        }
    }
}

fn visibility(sheet: &Sheet) -> &'static str {
    match sheet.visibility {
        Visibility::Visible => "visible",
        Visibility::Hidden => "hidden",
        Visibility::VeryHidden => "veryHidden",
    }
}

fn frozen(sheet: &Sheet) -> Json {
    sheet.freeze.map_or(Json::Null, |(rows, cols)| json!({"rows": rows, "cols": cols}))
}

/// The distinct merges of a sheet (a file can list one twice).
fn merges(sheet: &Sheet) -> Vec<RangeRef> {
    let mut seen = HashSet::new();
    sheet.merges.iter().filter(|m| seen.insert(**m)).copied().collect()
}

/// The format the editors save a file back in (as `SheetFiles.saveFormat`): `.csv` and `.tsv` stay
/// text, an `.xlsm` keeps its macros, anything else is `.xlsx`.
fn save_format(format: &str) -> &'static str {
    match format {
        "csv" => "csv",
        "tsv" => "tsv",
        "xlsm" => "xlsm",
        _ => "xlsx",
    }
}

/// `outline`: the file's name and format, whether it is open in an editor (and then its
/// revision), and each sheet's visibility, used range, frozen panes and counts; the names a user
/// sees; and U-3's list as the editors build it (`droppedList`): the open warnings that drop
/// content, once per code, plus the macros an `.xlsx` save leaves out.
pub fn outline(wb: &Workbook, name: &str, open: bool, revision: u64, pending: bool, warnings: &[Warning]) -> Json {
    let format = name.rsplit_once('.').map_or(String::new(), |(_, ext)| ext.to_lowercase());
    let sheets: Vec<Json> = wb
        .sheets
        .iter()
        .enumerate()
        .map(|(index, sheet)| {
            let used = sheet.used_range();
            json!({
                "index": index,
                "name": sheet.name,
                "visibility": visibility(sheet),
                "used": used.map(|u| u.a1()),
                "rows": used.map_or(0, |u| u.height()),
                "cols": used.map_or(0, |u| u.width()),
                "frozen": frozen(sheet),
                "merges": merges(sheet).len(),
                "tables": sheet.tables.len(),
                "charts": sheet.charts.len(),
                "pivots": sheet.pivots.len(),
            })
        })
        .collect();
    let shown: Vec<_> = wb.names.iter().filter(|n| !n.hidden).collect();
    let listed: Vec<Json> = shown
        .iter()
        .take(MAX_NAMES)
        .map(|n| {
            let scope = n.scope.and_then(|i| wb.sheets.get(i)).map(|s| s.name.clone());
            json!({"name": n.name, "refersTo": format!("={}", n.formula), "scope": scope})
        })
        .collect();
    let mut codes = HashSet::new();
    let mut dropped: Vec<Json> = warnings
        .iter()
        .filter(|w| w.effect == Effect::Dropped && codes.insert(w.code))
        .map(|w| json!({"code": w.code, "summary": w.summary}))
        .collect();
    let macros_go = ["macros_missing", "macros_unreadable", "macros_left_out"].iter().any(|c| codes.contains(c));
    if save_format(&format) == "xlsx" && warnings.iter().any(|w| w.code == "macros_kept") && !macros_go {
        let left_out = crate::warnings::macros_left_out();
        dropped.push(json!({"code": left_out.code, "summary": left_out.summary}));
    }
    let mut out = json!({
        "name": name,
        "format": format,
        "open": open,
        "pending": pending,
        "active": wb.active_sheet(),
        "sheets": sheets,
        "names": listed,
        "dropped": dropped,
    });
    if shown.len() > MAX_NAMES {
        out["moreNames"] = json!(shown.len() - MAX_NAMES);
    }
    if open {
        out["revision"] = json!(revision);
    }
    out
}

/// The sheet `arg` names: an index, or a name exactly, then as Excel compares names.
fn find_sheet(wb: &Workbook, arg: &SheetArg) -> Result<usize> {
    let found = match arg {
        SheetArg::Index(i) => (*i < wb.sheets.len()).then_some(*i),
        SheetArg::Name(name) => wb.sheets.iter().position(|s| s.name == *name).or_else(|| {
            let folded = names::fold(name);
            wb.sheets.iter().position(|s| names::fold(&s.name) == folded)
        }),
    };
    found.ok_or_else(|| {
        let listed: Vec<String> = wb.sheets.iter().take(20).map(|s| format!("'{}'", s.name)).collect();
        let what = match arg {
            SheetArg::Index(i) => format!("sheet {i}"),
            SheetArg::Name(name) => format!("sheet '{name}'"),
        };
        Error::invalid(format!("There is no {what}. The sheets are {}.", listed.join(", ")))
    })
}

/// Splits `'My Sheet'!A1` or `Data!A1:B2` into the sheet and the reference. A quoted name doubles
/// its apostrophes.
fn split_sheet(text: &str) -> Result<(Option<String>, &str)> {
    let text = text.trim();
    if let Some(quoted) = text.strip_prefix('\'') {
        let mut name = String::new();
        let mut chars = quoted.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if c != '\'' {
                name.push(c);
                continue;
            }
            if chars.peek().is_some_and(|(_, n)| *n == '\'') {
                chars.next();
                name.push('\'');
                continue;
            }
            return match quoted[i + 1..].strip_prefix('!') {
                Some(reference) => Ok((Some(name), reference)),
                None => Err(Error::invalid(format!("`{text}` isn't a range: a quoted sheet name must be followed by `!`."))),
            };
        }
        return Err(Error::invalid(format!("`{text}` isn't a range: the sheet name's quote isn't closed.")));
    }
    Ok(match text.rsplit_once('!') {
        Some((sheet, reference)) => (Some(sheet.to_string()), reference),
        None => (None, text),
    })
}

/// The sheet and range a read asks for (`None`: the sheet's used range).
fn target(wb: &Workbook, request: &ReadRequest) -> Result<(usize, Option<RangeRef>)> {
    let asked = request.sheet.as_ref().map(|s| find_sheet(wb, s)).transpose()?;
    let Some(text) = request.range.as_deref() else {
        return Ok((asked.unwrap_or(wb.active_sheet()), None));
    };
    let (sheet, reference) = split_sheet(text)?;
    let mut index = sheet.map(|s| find_sheet(wb, &SheetArg::Name(s))).transpose()?;
    let range = match RangeRef::parse(reference) {
        Some(range) => range,
        None => {
            // A defined name: one in the sheet's scope first, then the workbook's.
            let scope = index.or(asked).unwrap_or(wb.active_sheet());
            let name = wb
                .names
                .iter()
                .filter(|n| n.name.eq_ignore_ascii_case(reference.trim()))
                .min_by_key(|n| match n.scope {
                    Some(s) if s == scope => 0,
                    None => 1,
                    Some(_) => 2,
                })
                .ok_or_else(|| Error::invalid(format!("`{text}` isn't a range (A1, A1:C9, A:C or 2:5) or a defined name.")))?;
            let (sheet, reference) = split_sheet(&name.formula)?;
            let range = RangeRef::parse(reference)
                .ok_or_else(|| Error::invalid(format!("The name `{}` refers to `={}`, which isn't one range.", name.name, name.formula)))?;
            if index.is_none() {
                index = match sheet {
                    Some(s) => Some(find_sheet(wb, &SheetArg::Name(s))?),
                    None => name.scope,
                };
            }
            range
        }
    };
    if let (Some(a), Some(b)) = (asked, index)
        && a != b
    {
        return Err(Error::invalid(format!("`{text}` is on '{}', not on '{}'.", wb.sheets[b].name, wb.sheets[a].name)));
    }
    Ok((index.or(asked).unwrap_or(wb.active_sheet()), Some(range)))
}

/// `text` cut at `max` characters with `…`, and whether it was cut. Only what is kept is copied.
fn cut(text: &str, max: usize) -> (String, bool) {
    match text.char_indices().nth(max) {
        Some((at, _)) => (format!("{}…", &text[..at]), true),
        None => (text.to_string(), false),
    }
}

/// `text` in at most `max` characters: as it is, or its first `max - 1` and `…`.
fn fit(text: &str, max: usize) -> String {
    if text.char_indices().nth(max).is_none() { text.to_string() } else { cut(text, max.saturating_sub(1)).0 }
}

/// A cell's display text in the session locale, as the grid shows it.
fn display(wb: &Workbook, sheet: &Sheet, at: CellRef, locale: &SheetLocale) -> String {
    let value = sheet.value(at);
    if matches!(value, Value::Empty) {
        return String::new();
    }
    let style = wb.styles.get(sheet.style_id(at));
    numfmt::format(&value, &style.num_fmt.0, wb.date_system, locale).text
}

/// A cell as a read shows it: the display text, or `=FORMULA → text` with `formulas`, each part
/// cut at [`MAX_CELL_CHARS`]. Returns the text and whether any part was cut.
fn shown(wb: &Workbook, sheet: &Sheet, at: CellRef, locale: &SheetLocale, formulas: bool) -> (String, bool) {
    let (text, cut_text) = cut(&display(wb, sheet, at, locale), MAX_CELL_CHARS);
    let formula = formulas.then(|| sheet.cell(at).and_then(|c| c.formula.as_ref())).flatten();
    match formula {
        Some(f) => {
            let (formula, cut_formula) = cut(f.text.strip_prefix('=').unwrap_or(&f.text), MAX_CELL_CHARS);
            (format!("={formula} → {text}"), cut_text || cut_formula)
        }
        None => (text, cut_text),
    }
}

/// A text as a Markdown table cell: `|` escaped and line breaks as `<br>`.
fn escaped(text: &str) -> String {
    text.replace('|', "\\|").replace("\r\n", "<br>").replace(['\n', '\r'], "<br>")
}

/// What a read covers and returns.
struct Rendered {
    range: RangeRef,
    next: Option<RangeRef>,
    /// After a read that ended inside its first row: the rows below it.
    then: Option<RangeRef>,
    markdown: String,
    cells: Vec<Vec<String>>,
    clipped: usize,
}

fn header(c0: u32, c1: u32) -> (String, String) {
    let mut letters = String::from("| |");
    let mut rule = String::from("|---|");
    for c in c0..=c1 {
        letters.push_str(&format!(" {} |", col_to_letters(c)));
        rule.push_str("---|");
    }
    (letters, rule)
}

/// Reads `area` row by row until the cell or byte cap; when not even its first row fits, reads
/// that row cell by cell. Never holds more than the caps plus one cell's text.
fn render(wb: &Workbook, sheet: &Sheet, area: RangeRef, locale: &SheetLocale, formulas: bool) -> Rendered {
    let width = area.width();
    if u64::from(width) <= MAX_READ_CELLS {
        let (letters, rule) = header(area.start.col, area.end.col);
        let mut markdown = format!("{letters}\n{rule}\n");
        let mut cells = Vec::new();
        let mut clipped = 0;
        let fit = (MAX_READ_CELLS / u64::from(width)).min(u64::from(area.height())) as u32;
        let mut rows = 0;
        'rows: for r in area.start.row..area.start.row + fit {
            let mut line = format!("| {} |", u64::from(r) + 1);
            let mut texts = Vec::with_capacity(width as usize);
            let mut cut_here = 0;
            for c in area.start.col..=area.end.col {
                let (text, was_cut) = shown(wb, sheet, CellRef::new(r, c), locale, formulas);
                line.push_str(&format!(" {} |", escaped(&text)));
                if markdown.len() + line.len() + 1 > MAX_READ_BYTES {
                    break 'rows;
                }
                cut_here += usize::from(was_cut);
                texts.push(text);
            }
            line.push('\n');
            markdown.push_str(&line);
            cells.push(texts);
            clipped += cut_here;
            rows += 1;
        }
        if rows > 0 {
            let range = RangeRef::new(area.start, CellRef::new(area.start.row + rows - 1, area.end.col));
            let next = (rows < area.height()).then(|| RangeRef::new(CellRef::new(area.start.row + rows, area.start.col), area.end));
            return Rendered { range, next, then: None, markdown, cells, clipped };
        }
    }
    // The first row alone is over a cap: as many of its cells as fit.
    let r = area.start.row;
    let row_label = format!("| {} |", u64::from(r) + 1);
    let (mut letters, mut rule, mut line) = (String::from("| |"), String::from("|---|"), row_label);
    let mut texts = Vec::new();
    let mut clipped = 0;
    let mut c = area.start.col;
    while c <= area.end.col && (texts.len() as u64) < MAX_READ_CELLS {
        let (text, was_cut) = shown(wb, sheet, CellRef::new(r, c), locale, formulas);
        let (l, u, t) = (format!(" {} |", col_to_letters(c)), "---|", format!(" {} |", escaped(&text)));
        if !texts.is_empty() && letters.len() + l.len() + rule.len() + u.len() + line.len() + t.len() + 3 > MAX_READ_BYTES {
            break;
        }
        letters.push_str(&l);
        rule.push_str(u);
        line.push_str(&t);
        clipped += usize::from(was_cut);
        texts.push(text);
        c += 1;
    }
    let last = c - 1;
    let range = RangeRef::new(CellRef::new(r, area.start.col), CellRef::new(r, last));
    let next = (last < area.end.col).then(|| RangeRef::new(CellRef::new(r, last + 1), CellRef::new(r, area.end.col)));
    let then = (area.height() > 1).then(|| RangeRef::new(CellRef::new(r + 1, area.start.col), area.end));
    Rendered { range, next, then, markdown: format!("{letters}\n{rule}\n{line}\n"), cells: vec![texts], clipped }
}

/// `read`: the cells of a range as a Markdown table (or a grid) of display text, capped, at
/// `revision`.
pub fn read(wb: &Workbook, revision: u64, locale: &SheetLocale, request: &ReadRequest) -> Result<Json> {
    let (index, asked) = target(wb, request)?;
    let sheet = &wb.sheets[index];
    let used = sheet.used_range();
    let requested = asked.or(used);
    let mut out = json!({
        "open": request.open,
        "sheet": index,
        "name": sheet.name,
        "visibility": visibility(sheet),
        "requested": requested.map(|r| r.a1()),
    });
    let area = requested.zip(used).and_then(|(r, u)| r.intersection(&u));
    let Some(area) = area else {
        out["range"] = Json::Null;
        out["rows"] = json!(0);
        out["cols"] = json!(0);
        out["empty"] = json!(true);
        out["truncated"] = json!(false);
        out["next"] = Json::Null;
        out["clipped"] = json!(0);
        out["merges"] = json!([]);
        out["note"] = json!(match asked {
            Some(r) => format!("{} on '{}' is empty.", r.a1(), sheet.name),
            None => format!("'{}' is empty.", sheet.name),
        });
        if request.open {
            out["revision"] = json!(revision);
        }
        return Ok(out);
    };
    let read = render(wb, sheet, area, locale, request.formulas);
    let merged: Vec<String> = merges(sheet).iter().filter(|m| m.intersects(&read.range)).map(RangeRef::a1).collect();
    out["range"] = json!(read.range.a1());
    out["rows"] = json!(read.range.height());
    out["cols"] = json!(read.range.width());
    out["empty"] = json!(false);
    out["truncated"] = json!(read.next.is_some());
    out["next"] = json!(read.next.map(|n| n.a1()));
    if let Some(then) = read.then {
        out["then"] = json!(then.a1());
    }
    out["clipped"] = json!(read.clipped);
    out["merges"] = json!(merged);
    match request.format {
        ReadFormat::Markdown => out["markdown"] = json!(read.markdown),
        ReadFormat::Grid => out["cells"] = json!(read.cells),
    }
    let then = read.then.map_or(String::new(), |t| format!(", then {}", t.a1()));
    out["note"] = json!(match read.next {
        Some(next) => format!(
            "Showing {} of {} (Senko reads at most {} cells or {} KiB at a time). Read {} next{then}.",
            read.range.a1(),
            area.a1(),
            group(MAX_READ_CELLS),
            MAX_READ_BYTES / 1024,
            next.a1()
        ),
        None if Some(area) != requested => {
            format!(
                "Showing {} of '{}'; the rest of {} is empty.",
                read.range.a1(),
                sheet.name,
                requested.map_or(String::new(), |r| r.a1())
            )
        }
        None => format!("Showing {} of '{}'.", read.range.a1(), sheet.name),
    });
    if request.open {
        out["revision"] = json!(revision);
    }
    Ok(out)
}

/// `2000` as `2,000`.
fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// Whether a command makes a new sheet: `home.insertSheet`, and `sheet.move` when it copies.
fn adds_sheet(command: &Command) -> bool {
    match command.id.as_str() {
        "home.insertSheet" => true,
        "sheet.move" => command.params.get("copy").and_then(Json::as_bool) == Some(true),
        _ => false,
    }
}

/// Why an agent edit may not add a sheet to a `.csv` or `.tsv` file (`format`): the file holds
/// one sheet, the new sheet becomes the active one, and the save that follows the edit writes
/// the active sheet, so the file would lose the sheet it had.
pub fn one_sheet_refusal(command: &Command, format: &str) -> Option<Error> {
    if !adds_sheet(command) {
        return None;
    }
    let mut error = Error::invalid(format!(
        "`{}` can't run on a .{format} file: it holds one sheet, and saving the edit would keep only the new sheet and drop the one it has. Export the file to .xlsx first (senko-sheets export --to xlsx) and edit that.",
        command.id
    ))
    .because(Reason::OneSheet);
    error.detail = Some("one_sheet");
    Some(error)
}

/// One refused command: `(code, reason, message)`. `text_format` is `csv` or `tsv` for a
/// workbook that is saved back as one.
fn refusal(command: &Command, text_format: Option<&str>) -> Option<(ErrorCode, &'static str, String)> {
    let id = command.id.as_str();
    if gridcraft_engine::find_command(id).is_none() {
        return Some((ErrorCode::Invalid, "unknown", format!("`{id}` isn't a GridCraft command.")));
    }
    if let Some(why) = commands::blocked_reason(id) {
        return Some((ErrorCode::Blocked, "blocked", format!("`{id}` can't run in Senko: {why}")));
    }
    if let Some((_, reason, why)) = USER_STATE.iter().find(|(u, _, _)| *u == id) {
        return Some((ErrorCode::Blocked, reason, format!("`{id}` can't run in a Senko edit: {why}.")));
    }
    if !allowed(id) {
        return Some((
            ErrorCode::Blocked,
            "not_allowed",
            format!("`{id}` isn't a command senko-sheets edits may run; see the list in senko-sheets --help."),
        ));
    }
    if id == "edit.paste" && !command.params.get("text").is_some_and(Json::is_string) {
        return Some((
            ErrorCode::Blocked,
            "clipboard",
            "`edit.paste` needs `text` (tab-separated rows) in a Senko edit: it never pastes the user's clipboard.".to_string(),
        ));
    }
    if let Some(error) = text_format.and_then(|format| one_sheet_refusal(command, format)) {
        return Some((error.code, "one_sheet", error.message));
    }
    let error = commands::authorize(id, &command.params).err()?;
    let reason = match error.reason {
        Some(Reason::Path) => "path",
        Some(Reason::Depth) => "nested",
        Some(Reason::TextLength) => "text_length",
        Some(Reason::SheetName) => "sheet_name",
        Some(Reason::NumberFormat) => "number_format",
        Some(Reason::Parameters) => "parameters",
        _ => "blocked",
    };
    Some((error.code, reason, error.message))
}

fn code_name(code: ErrorCode) -> Json {
    serde_json::to_value(code).unwrap_or(Json::Null)
}

/// Why an agent edit of a workbook opened from `.xls` is refused (agent.md, "Excel 97-2003
/// files"): Senko doesn't write `.xls`, so only `--copy`, which writes `.xlsx`, edits one.
pub const XLS_MESSAGE: &str =
    "This is an Excel 97-2003 (.xls) workbook, which Senko can't save. Edit a copy with --copy (it is saved as .xlsx).";

/// `check_edit` on a workbook opened from `.xls`: refused whatever the batch, `blocked` with
/// reason `xls` (the host refuses it earlier, as `permission`, from the file's extension).
pub fn xls_refusal() -> Json {
    json!({"allowed": false, "code": code_name(ErrorCode::Blocked), "reason": "xls", "message": XLS_MESSAGE, "refused": []})
}

/// `check_edit`: each command against the allowlist and Senko's command checks, every refusal
/// listed with its reason. `text_format` is `csv` or `tsv` when the workbook is saved back as
/// one (a command that adds a sheet is then refused, see [`one_sheet_refusal`]).
pub fn check_edit(batch: &[Command], text_format: Option<&str>) -> Json {
    let refused: Vec<(usize, &Command, ErrorCode, &'static str, String)> = batch
        .iter()
        .enumerate()
        .filter_map(|(i, c)| refusal(c, text_format).map(|(code, reason, message)| (i, c, code, reason, message)))
        .collect();
    let Some((index, _, code, _, message)) = refused.first() else {
        return json!({"allowed": true, "count": batch.len()});
    };
    let mut top = format!("Command {}: {message}", index + 1);
    match refused.len() - 1 {
        0 => {}
        1 => top.push_str(" 1 other command was refused too; see refused."),
        n => top.push_str(&format!(" {n} other commands were refused too; see refused.")),
    }
    let listed: Vec<Json> = refused
        .iter()
        .map(
            |(i, c, code, reason, message)| json!({"index": i, "id": c.id, "code": code_name(*code), "reason": reason, "message": message}),
        )
        .collect();
    json!({"allowed": false, "code": code_name(*code), "message": top, "refused": listed})
}

/// The changed cells as rectangles, row-major by their top-left cell: runs of columns per row,
/// joined down while the next row has the same run.
fn rectangles(mut cells: Vec<CellRef>) -> (Vec<RangeRef>, usize) {
    cells.sort_unstable();
    cells.dedup();
    let count = cells.len();
    let mut out: Vec<RangeRef> = Vec::new();
    // The rectangles that end on the previous row, by their columns.
    let mut open: HashMap<(u32, u32), usize> = HashMap::new();
    let mut next_open = HashMap::new();
    let mut row = None;
    let mut i = 0;
    while i < cells.len() {
        let r = cells[i].row;
        if row != Some(r) {
            open = if row == r.checked_sub(1) { std::mem::take(&mut next_open) } else { HashMap::new() };
            next_open.clear();
            row = Some(r);
        }
        let c0 = cells[i].col;
        let mut c1 = c0;
        while i + 1 < cells.len() && cells[i + 1].row == r && cells[i + 1].col == c1 + 1 {
            i += 1;
            c1 += 1;
        }
        i += 1;
        let at = match open.remove(&(c0, c1)) {
            Some(at) => {
                out[at].end.row = r;
                at
            }
            None => {
                out.push(RangeRef::new(CellRef::new(r, c0), CellRef::new(r, c1)));
                out.len() - 1
            }
        };
        next_open.insert((c0, c1), at);
    }
    out.sort_by_key(|r| r.start);
    (out, count)
}

/// What else changed on a sheet, beside its cells.
fn also(before: &Sheet, after: &Sheet) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut check = |changed: bool, what: &'static str| {
        if changed {
            out.push(what);
        }
    };
    check(before.rows != after.rows || before.default_row_height != after.default_row_height, "row heights");
    check(before.cols != after.cols || before.default_col_width != after.default_col_width, "column widths");
    check(merges(before) != merges(after), "merges");
    check(before.freeze != after.freeze, "frozen panes");
    check(before.visibility != after.visibility, "visibility");
    check(before.tab_color != after.tab_color, "tab colour");
    check(before.tables != after.tables, "tables");
    check(before.charts != after.charts, "charts");
    check(before.pivots != after.pivots, "PivotTables");
    check(before.cond_formats != after.cond_formats, "conditional formats");
    check(before.validations != after.validations, "validations");
    check(before.autofilter != after.autofilter, "filter");
    out
}

/// What of a sheet's changes a `.csv` or `.tsv` file won't hold, added to `lost` once each: the
/// file is the sheet's values as text, so a formula is saved as its value and everything that is
/// not a value is left out. A number keeps the text its format shows (a date, a price) where
/// that reads back as the same number, so number formats are not counted apart from the others.
fn not_saved(before: &Sheet, after: &Sheet, differing: &[CellRef], also: &[&'static str], lost: &mut Vec<&'static str>) {
    let mut add = |what: &'static str| {
        if !lost.contains(&what) {
            lost.push(what);
        }
    };
    if differing.iter().any(|at| after.cell(*at).is_some_and(|c| c.formula.is_some())) {
        add("formulas (saved as their values)");
    }
    if differing.iter().any(|at| after.style_id(*at) != before.style_id(*at)) {
        add("cell formats");
    }
    for what in also {
        // Whether a sheet is shown is the app's to keep, and a text file's one sheet always is.
        if *what != "visibility" {
            add(what);
        }
    }
    if before.comments != after.comments {
        add("comments and notes");
    }
    if before.hyperlinks != after.hyperlinks {
        add("links");
    }
}

/// One changed sheet, for the reply and the sentence.
struct Change<'a> {
    index: Option<usize>,
    name: &'a str,
    was: Option<&'a str>,
    kind: &'static str,
    ranges: Vec<RangeRef>,
    cells: usize,
    also: Vec<&'static str>,
}

impl Change<'_> {
    fn json(&self) -> Json {
        let mut out = Map::new();
        if let Some(i) = self.index {
            out.insert("index".into(), json!(i));
        }
        out.insert("name".into(), json!(self.name));
        if let Some(was) = self.was {
            out.insert("was".into(), json!(was));
        }
        out.insert("change".into(), json!(self.kind));
        if self.kind != "removed" {
            out.insert("ranges".into(), json!(self.ranges.iter().take(MAX_RANGES).map(RangeRef::a1).collect::<Vec<_>>()));
            if self.ranges.len() > MAX_RANGES {
                out.insert("moreRanges".into(), json!(self.ranges.len() - MAX_RANGES));
                let bounds = self.ranges.iter().skip(1).fold(self.ranges[0], |b, r| b.union(r));
                out.insert("bounds".into(), json!(bounds.a1()));
            }
            out.insert("cells".into(), json!(self.cells));
            if !self.also.is_empty() {
                out.insert("also".into(), json!(self.also));
            }
        }
        Json::Object(out)
    }

    fn sentence(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.ranges.is_empty() {
            let mut ranges: Vec<String> = self.ranges.iter().take(MAX_SENTENCE_RANGES).map(RangeRef::a1).collect();
            if self.ranges.len() > MAX_SENTENCE_RANGES {
                ranges.push(format!("and {} more", self.ranges.len() - MAX_SENTENCE_RANGES));
            }
            let cells = if self.cells == 1 { "1 cell".to_string() } else { format!("{} cells", self.cells) };
            parts.push(format!("{} ({cells})", ranges.join(", ")));
        }
        parts.extend(self.also.iter().map(|a| a.to_string()));
        let detail = if parts.is_empty() { String::new() } else { format!(": {}", parts.join(", ")) };
        match (self.kind, self.was) {
            ("added", _) => format!("Added '{}'{detail}", self.name),
            ("removed", _) => format!("Removed '{}'", self.name),
            (_, Some(was)) => format!("'{was}' renamed to '{}'{detail}", self.name),
            _ => format!("'{}'{detail}", self.name),
        }
    }
}

/// Which sheet of `chain[0]` each sheet of the last workbook was, traced one revision at a time
/// (by name, else as a rename: see [`stored::earlier`]), so a sheet renamed in one step and
/// another deleted in the next are never confused. `None`: a sheet added since.
fn origins(chain: &[&Workbook]) -> Vec<Option<usize>> {
    let mut origin: Vec<Option<usize>> = (0..chain[0].sheets.len()).map(Some).collect();
    for step in chain.windows(2) {
        let (then, now) = (step[0], step[1]);
        origin = stored::earlier(then, now)
            .into_iter()
            .map(|old| old.and_then(|old| then.sheets.iter().position(|s| std::ptr::eq(&**s, old))).and_then(|i| origin[i]))
            .collect();
    }
    origin
}

/// `summarize`: what changed between the first workbook of `chain` (revision `from`) and the last
/// (now), through every kept revision between them: sheets added, removed, renamed or edited,
/// with their changed cells as ranges; other sheet and workbook changes by name; one sentence;
/// and the card's preview. For a workbook saved back as a text file (`text_format`: `csv` or
/// `tsv`), also what of those changes the file won't hold ([`not_saved`]).
pub fn summarize(chain: &[&Workbook], from: u64, revision: u64, pending: bool, locale: &SheetLocale, text_format: Option<&str>) -> Json {
    let (before, after) = (chain[0], chain[chain.len() - 1]);
    let origin = origins(chain);
    let empty = CellStore::new();
    let mut changes: Vec<Change> = Vec::new();
    let mut lost: Vec<&'static str> = Vec::new();
    for (index, (sheet, old)) in after.sheets.iter().zip(&origin).enumerate() {
        let old = old.map(|i| &*before.sheets[i]);
        if old.is_some_and(|o| std::ptr::eq(o, &**sheet)) {
            continue;
        }
        let change = match old {
            None => {
                let (ranges, cells) = rectangles(sheet.cells.diff(&empty));
                Change { index: Some(index), name: &sheet.name, was: None, kind: "added", ranges, cells, also: Vec::new() }
            }
            Some(old) => {
                let differing = sheet.cells.diff(&old.cells);
                let also = also(old, sheet);
                if text_format.is_some() {
                    not_saved(old, sheet, &differing, &also, &mut lost);
                }
                let (ranges, cells) = rectangles(differing);
                let was = (old.name != sheet.name).then_some(old.name.as_str());
                if ranges.is_empty() && also.is_empty() && was.is_none() {
                    continue;
                }
                Change { index: Some(index), name: &sheet.name, was, kind: "edited", ranges, cells, also }
            }
        };
        changes.push(change);
    }
    let kept: HashSet<usize> = origin.iter().flatten().copied().collect();
    for (_, old) in before.sheets.iter().enumerate().filter(|(i, _)| !kept.contains(i)) {
        changes.push(Change { index: None, name: &old.name, was: None, kind: "removed", ranges: Vec::new(), cells: 0, also: Vec::new() });
    }

    let mut workbook: Vec<&str> = Vec::new();
    fn shown(wb: &Workbook) -> Vec<&gridcraft_model::DefinedName> {
        wb.names.iter().filter(|n| !crate::charts::is_tracking(n)).collect()
    }
    if shown(before) != shown(after) {
        workbook.push("defined names");
    }
    let order: Vec<usize> = origin.iter().flatten().copied().collect();
    if order.windows(2).any(|w| w[0] > w[1]) {
        workbook.push("sheet order");
    }
    if origin.get(after.active_sheet()).copied().flatten() != Some(before.active_sheet()) {
        workbook.push("active sheet");
    }

    let mut sentences: Vec<String> = changes.iter().take(MAX_SUMMARY_SHEETS).map(Change::sentence).collect();
    if changes.len() > MAX_SUMMARY_SHEETS {
        sentences.push(format!("And {} more sheets", changes.len() - MAX_SUMMARY_SHEETS));
    }
    for what in &workbook {
        sentences.push(match *what {
            "defined names" => "Defined names changed".to_string(),
            "sheet order" => "The sheet order changed".to_string(),
            _ => "The active sheet changed".to_string(),
        });
    }
    let changed = !sentences.is_empty();
    let mut summary = if changed { format!("{}.", sentences.join(". ")) } else { "Nothing changed.".to_string() };
    if text_format.is_some() && workbook.contains(&"defined names") {
        lost.push("defined names");
    }
    if let Some(format) = text_format.filter(|_| !lost.is_empty()) {
        summary.push_str(&format!(
            " This is a .{format} file, which holds one sheet's values as text. Not kept when it is saved: {}.",
            lost.join(", ")
        ));
    }

    let mut out = json!({
        "before": from,
        "revision": revision,
        "pending": pending,
        "changed": changed,
        "sheetCount": after.sheets.len(),
        "sheets": changes.iter().map(Change::json).collect::<Vec<_>>(),
        "workbook": workbook,
        "summary": summary,
    });
    if !lost.is_empty() {
        out["notSaved"] = json!(lost);
    }
    if let Some((index, first)) = changes.iter().find_map(|c| c.index.zip(c.ranges.first())) {
        let sheet = &after.sheets[index];
        let end =
            CellRef::new(first.end.row.min(first.start.row + PREVIEW_ROWS - 1), first.end.col.min(first.start.col + PREVIEW_COLS - 1));
        let range = RangeRef::new(first.start, end);
        let cells: Vec<Vec<String>> = (range.start.row..=range.end.row)
            .map(|r| {
                (range.start.col..=range.end.col).map(|c| fit(&display(after, sheet, CellRef::new(r, c), locale), PREVIEW_CHARS)).collect()
            })
            .collect();
        out["preview"] = json!({"sheet": index, "name": sheet.name, "range": range.a1(), "cells": cells});
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(a1: &str) -> CellRef {
        CellRef::parse(a1).expect("cell")
    }

    #[test]
    fn changed_cells_join_into_rectangles() {
        let cells = ["C7", "A1", "B1", "A2", "B2", "D2", "A3", "C5", "D5", "C6", "D6", "A1"].map(at).to_vec();
        let (ranges, count) = rectangles(cells);
        let got: Vec<String> = ranges.iter().map(RangeRef::a1).collect();
        assert_eq!((got, count), (["A1:B2", "D2", "A3", "C5:D6", "C7"].map(str::to_string).to_vec(), 11));
        assert!(rectangles(Vec::new()).0.is_empty());
    }

    #[test]
    fn sheet_prefixes_and_cuts() {
        assert_eq!(split_sheet("'It''s'!A1").expect("split"), (Some("It's".to_string()), "A1"));
        assert_eq!(split_sheet("Data!B2:C3").expect("split"), (Some("Data".to_string()), "B2:C3"));
        assert_eq!(split_sheet("B2").expect("split"), (None, "B2"));
        assert!(split_sheet("'Open!A1").is_err());
        assert_eq!(cut("abcdef", 3), ("abc…".to_string(), true));
        assert_eq!(cut("abc", 3), ("abc".to_string(), false));
        assert_eq!((fit("abcd", 4), fit("abcde", 4)), ("abcd".to_string(), "abc…".to_string()));
        assert_eq!(escaped("a|b\r\nc\nd"), "a\\|b<br>c<br>d");
        assert_eq!((group(2000), group(999), group(1_234_567)), ("2,000".to_string(), "999".to_string(), "1,234,567".to_string()));
    }
}
