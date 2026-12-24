//! One open workbook: a GridCraft `Session` holding exactly one document, a Senko revision,
//! the display locale, and at most one prepared (uncommitted) agent edit.
//!
//! Every method that runs GridCraft code runs it on a [`worker`] with 16 MiB of stack: in place
//! when the caller is on one, otherwise on a scoped worker for the length of the call. Dropping
//! a `SheetsWorkbook` frees its formulas on a worker too.
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError};

use gridcraft_engine::{DocState, HistoryEntry, Selection, Session, Trust, UiRequest, io};
use gridcraft_model::Workbook;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::autorows::AutoRows;
use crate::charts::{self, RenderRequest};
use crate::layout::{LayoutRequest, layout, sheet_at};
use crate::locale::SheetLocale;
use crate::viewport::{ViewportRequest, viewport};
use crate::warnings::{self, Warning};
use crate::{Error, ErrorCode, Reason, Result, agent, commands, names, params, pivots, policy, series, stored, tools, worker};

/// Most commands in one EDIT or PREPARE_EDIT batch.
pub const MAX_BATCH: usize = 256;
/// GridCraft's undo depth (`UNDO_LIMIT` in gridcraft-engine).
const UNDO_LIMIT: usize = 100;
/// GridCraft's budget for what its undo steps keep (`UNDO_BYTES_LIMIT` in gridcraft-engine).
const UNDO_BYTES_LIMIT: usize = 128 << 20;
/// The undo label of a batch.
pub const EDIT_LABEL: &str = "Senko Edit";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub id: String,
    #[serde(default)]
    pub params: Value,
}

/// Bytes of a saved file, with notes the host shows before sharing or overwriting: the
/// warnings from opening the file first (spec §5.6), then what this format left out or changed.
#[derive(Clone, Debug)]
pub struct SaveOutput {
    pub format: String,
    pub bytes: Vec<u8>,
    pub warnings: Vec<Warning>,
    /// A PDF's page count.
    pub pages: Option<usize>,
}

#[derive(Clone)]
struct Snapshot {
    /// The document's id in GridCraft's session.
    uid: u64,
    wb: Arc<Workbook>,
    /// The active sheet. GridCraft keeps it in the workbook as view state that a switch sets in
    /// place, through every `Arc` that shares the workbook, so `wb` alone doesn't remember it.
    active: usize,
    selection: Selection,
    /// Each sheet's remembered selection, which a switch of sheets rewrites with the active one.
    sheet_selections: Vec<Selection>,
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
}

pub struct SheetsWorkbook {
    session: Session,
    name: String,
    revision: u64,
    warnings: Vec<Warning>,
    locale: SheetLocale,
    pending: Option<Snapshot>,
    /// The per-command results of the pending edit, which `commit_edit` returns.
    prepared: Vec<Value>,
    /// The workbook as it was at each earlier revision, oldest first, at most
    /// [`agent::KEPT_REVISIONS`] of them, for the agent's change summary.
    past: VecDeque<(u64, Arc<Workbook>)>,
    /// Automatic row heights measured so far, per sheet (see [`autorows`](crate::autorows)).
    /// Only reads touch it; it checks itself against each sheet's current version.
    auto_rows: Mutex<AutoRows>,
    /// Charts GridCraft's reader skipped (an unsupported plot), tracked by hidden names, for the
    /// chart list (see [`charts::Tracked`]). Listed until a package save leaves them out.
    skipped_charts: Vec<charts::Tracked>,
    /// Whether an `.xlsx` or `.xlsm` save (or a kept prepared edit) wrote the workbook without
    /// the skipped charts.
    skipped_saved: bool,
    /// Each sheet's modelled charts, per workbook version.
    chart_lists: Mutex<charts::ListCache>,
    /// Each sheet's layout (without its charts), per workbook version: a grid asks for it on
    /// every open, rotation and edit, and it reads every row record.
    layouts: Mutex<Layouts>,
    /// Whether the file was an Excel 97-2003 (`.xls`) workbook, which Senko can't write.
    from_xls: bool,
}

/// Each sheet's layout for one workbook version (see `SheetsWorkbook::layout`).
type Layouts = (Option<Arc<Workbook>>, std::collections::HashMap<usize, Value>);

/// The refusal of a batch command that ran without the parameters it needs: GridCraft then asks
/// its desktop app for a dialog and changes nothing, which a batch would report as done.
fn needs_parameters(id: &str) -> Error {
    Error::invalid(format!(
        "`{id}` needs more parameters: without them it only opens a dialog, which an edit can't answer. See the command's parameters in senko-sheets --help."
    ))
    .because(Reason::Parameters)
}

/// A batch's command by its place, counted from 1, and its id: "Command 3 of 12 (`cell.set`)".
fn nth(index: usize, commands: &[Command]) -> String {
    let id = commands.get(index).map_or("", |c| c.id.as_str());
    format!("Command {} of {} (`{id}`)", index + 1, commands.len())
}

/// A refusal of one command of a batch, before any ran, saying which one it was.
fn at(index: usize, commands: &[Command], error: Error) -> Error {
    Error { message: format!("{} was refused, so nothing was changed: {}", nth(index, commands), error.message), ..error }
}

fn guarded<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(Error::engine("GridCraft stopped unexpectedly; nothing was changed.")))
}

/// What an undo step holding `older` keeps beyond `newer`, the workbook that follows it:
/// GridCraft's own estimate for the steps it pushes (`history_retained_bytes` in
/// gridcraft-engine, which it doesn't export), so a batch's step counts against its undo budget
/// like any other. Sheets the two share cost nothing; a changed sheet costs the cells it no
/// longer shares, and its comment and link text.
fn retained_bytes(older: &Workbook, newer: &Workbook) -> usize {
    let mut bytes = std::mem::size_of::<Workbook>();
    let empty = gridcraft_model::CellStore::new();
    for (index, sheet) in older.sheets.iter().enumerate() {
        if newer.sheets.iter().any(|next| Arc::ptr_eq(sheet, next)) {
            continue;
        }
        let next = newer.sheets.get(index).map_or(&empty, |next| &next.cells);
        bytes = bytes.saturating_add(std::mem::size_of::<gridcraft_model::Sheet>());
        bytes = bytes.saturating_add(sheet.cells.retained_bytes_against(next));
        for c in sheet.comments.values() {
            let replies = c.replies.iter().fold(0usize, |n, (author, text)| n.saturating_add(author.len()).saturating_add(text.len()));
            let replies = replies.saturating_add(c.replies.capacity().saturating_mul(std::mem::size_of::<(String, String)>()));
            let dates = c.dates.iter().fold(0usize, |n, d| n.saturating_add(d.len()));
            let dates = dates.saturating_add(c.dates.capacity().saturating_mul(std::mem::size_of::<String>()));
            let own = std::mem::size_of::<gridcraft_model::Comment>() + c.author.len() + c.text.len();
            bytes = bytes.saturating_add(own).saturating_add(replies).saturating_add(dates);
        }
        for link in sheet.hyperlinks.values() {
            let own = std::mem::size_of::<gridcraft_model::Hyperlink>() + link.target.len() + link.tooltip.as_ref().map_or(0, String::len);
            bytes = bytes.saturating_add(own);
        }
    }
    if !older.macros.shares(&newer.macros) {
        bytes = bytes.saturating_add(older.macros.estimated_bytes());
    }
    bytes
}

impl SheetsWorkbook {
    /// A blank workbook named `Book1.xlsx`.
    pub fn create() -> Result<SheetsWorkbook> {
        worker::run(|| {
            guarded(|| {
                let mut session = Session::new();
                session.new_workbook();
                Ok(SheetsWorkbook::wrap(session, "Book1.xlsx".into(), Vec::new()))
            })
        })
    }

    /// Opens file bytes after the mobile checks. `name` picks the format when the bytes don't.
    pub fn open(name: &str, bytes: &[u8]) -> Result<SheetsWorkbook> {
        worker::run(|| {
            guarded(|| {
                let (mut wb, read) = policy::open(name, bytes)?;
                let mut warnings: Vec<Warning> = read.iter().map(|w| warnings::classify(w)).collect();
                // Only the archive's names are listed: GridCraft reads no part again.
                let mut skipped = Vec::new();
                if policy::is_zip(bytes) {
                    // GridCraft says itself whether it kept or dropped a Data Model it found.
                    let model_named = warnings.iter().any(|w| matches!(w.code, "data_model_kept" | "data_model_dropped"));
                    warnings.extend(warnings::unkept_parts(bytes).into_iter().filter(|w| !(model_named && w.code == "data_model")));
                    let parts: Vec<String> =
                        warnings.iter().filter(|w| w.code == "chart_unsupported").filter_map(|w| w.part.clone()).collect();
                    skipped = policy::skipped_charts(bytes, &parts);
                }
                // Hidden names keep the skipped charts' places through later edits.
                let tracked = charts::track_skipped(&mut wb, &skipped);
                let mut session = Session::new();
                session.add_document(DocState::new(wb, None, name.to_string(), Trust::FromFile));
                let mut opened = SheetsWorkbook::wrap(session, name.to_string(), warnings);
                opened.skipped_charts = tracked;
                opened.from_xls = policy::is_xls(bytes);
                Ok(opened)
            })
        })
    }

    fn wrap(session: Session, name: String, warnings: Vec<Warning>) -> SheetsWorkbook {
        SheetsWorkbook {
            session,
            name,
            revision: 1,
            warnings,
            locale: SheetLocale::en_us(),
            pending: None,
            prepared: Vec::new(),
            past: VecDeque::new(),
            auto_rows: Mutex::new(AutoRows::default()),
            skipped_charts: Vec::new(),
            skipped_saved: false,
            chart_lists: Mutex::new(charts::ListCache::default()),
            layouts: Mutex::new((None, std::collections::HashMap::new())),
            from_xls: false,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    /// What GridCraft's reader reported when the file was opened, then what Senko found that
    /// the reader skips without a word (see [`warnings`](crate::warnings)).
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn workbook(&self) -> Result<&Workbook> {
        Ok(&self.session.doc().map_err(Error::engine)?.wb)
    }

    /// Refused as stale while an agent edit is pending, like a write (spec ruling 13).
    pub fn set_locale(&mut self, locale: SheetLocale) -> Result<()> {
        self.ready()?;
        self.locale = locale;
        Ok(())
    }
    pub fn locale(&self) -> &SheetLocale {
        &self.locale
    }

    fn ready(&self) -> Result<()> {
        if self.pending.is_some() {
            return Err(Error::new(ErrorCode::Stale, "An edit is waiting to be kept or discarded."));
        }
        Ok(())
    }

    fn check(&self, revision: u64) -> Result<()> {
        self.ready()?;
        if revision != self.revision {
            return Err(Error::new(
                ErrorCode::Stale,
                format!("The workbook changed (revision {} is now {}). Read it again and retry.", revision, self.revision),
            ));
        }
        Ok(())
    }

    fn snapshot(&self) -> Result<Snapshot> {
        let d = self.session.doc().map_err(Error::engine)?;
        Ok(Snapshot {
            uid: d.uid,
            wb: d.wb.clone(),
            active: d.wb.active_sheet(),
            selection: d.selection.clone(),
            sheet_selections: d.sheet_selections.clone(),
            undo: d.undo.clone(),
            redo: d.redo.clone(),
        })
    }

    /// A session holds one document in one window that isn't hidden (the commands that open,
    /// hide or switch windows are blocked). Should a command have changed that anyway, every
    /// other document and every other window on this one is closed, the window left is shown
    /// and made active again, and the command fails so the caller restores the workbook.
    fn keep_one_document(&mut self, uid: u64, id: &str) -> Result<()> {
        let one_window = self.session.windows().len() == 1 && self.session.windows().iter().all(|w| !w.hidden && w.doc_uid == uid);
        if self.session.documents().len() == 1 && self.session.active_index() == 0 && one_window {
            return Ok(());
        }
        for i in (0..self.session.documents().len()).rev() {
            if self.session.documents()[i].uid != uid {
                self.session.close_document(i);
            }
        }
        // `close_window` closes the document with its last window, so the first one stays.
        let extra: Vec<u64> = self.session.windows().iter().filter(|w| w.doc_uid == uid).skip(1).map(|w| w.id).collect();
        for window in extra {
            self.session.close_window(window);
        }
        let hidden: Vec<u64> = self.session.windows().iter().filter(|w| w.hidden).map(|w| w.id).collect();
        for window in hidden {
            self.session.unhide_window(window);
        }
        self.session.set_active(0);
        if self.session.documents().len() != 1 {
            return Err(Error::engine(format!("`{id}` closed the workbook.")));
        }
        Err(Error::engine(format!("`{id}` opened or switched windows, which Senko doesn't allow.")))
    }

    fn restore(&mut self, s: Snapshot) -> Result<()> {
        let d = self.session.doc_mut().map_err(Error::engine)?;
        if d.uid != s.uid {
            return Err(Error::engine("The workbook's document was replaced; Senko couldn't undo the command."));
        }
        d.wb = s.wb;
        d.wb.set_active_sheet(s.active);
        d.selection = s.selection;
        d.sheet_selections = s.sheet_selections;
        d.undo = s.undo;
        d.redo = s.redo;
        d.calc.rebuild(&d.wb);
        Ok(())
    }

    /// What the command (or batch) changed must fit a file Senko opens again (see [`stored`]),
    /// and every sheet it created or renamed must have a name Excel accepts (see [`names`]).
    fn check_stored(&self, before: &Snapshot) -> Result<()> {
        if !self.changed_since(before)? {
            return Ok(());
        }
        let after = &self.session.doc().map_err(Error::engine)?.wb;
        stored::check(&before.wb, after)?;
        names::check_new(&before.wb, after)
    }

    fn changed_since(&self, s: &Snapshot) -> Result<bool> {
        Ok(!Arc::ptr_eq(&s.wb, &self.session.doc().map_err(Error::engine)?.wb))
    }

    /// Moves to the next revision, keeping the workbook as it was at this one (`before`) for
    /// [`agent`]'s summaries. The oldest kept revision is freed on a worker.
    fn bump(&mut self, before: Arc<Workbook>) {
        self.past.push_back((self.revision, before));
        while self.past.len() > agent::KEPT_REVISIONS {
            worker::free(self.past.pop_front());
        }
        self.revision += 1;
    }

    /// The workbook at `revision` and at every revision after it, then now: the kept earlier
    /// revisions, the current one, and the pending edit when there is one. A revision that isn't
    /// kept (or 0, or one past now) is `stale`.
    fn since(&self, revision: u64) -> Result<Vec<Arc<Workbook>>> {
        let oldest = self.past.front().map_or(self.revision, |(r, _)| *r);
        if revision < oldest.max(1) || revision > self.revision {
            return Err(Error::new(
                ErrorCode::Stale,
                format!(
                    "Revision {revision} isn't available (this workbook is at revision {now}; Senko keeps revisions {oldest} to {now}). Read the workbook again.",
                    now = self.revision
                ),
            ));
        }
        let mut chain: Vec<Arc<Workbook>> = self.past.iter().filter(|(r, _)| *r >= revision).map(|(_, wb)| wb.clone()).collect();
        let now = self.session.doc().map_err(Error::engine)?.wb.clone();
        if let Some(before) = &self.pending {
            chain.push(before.wb.clone());
        }
        chain.push(now);
        Ok(chain)
    }

    /// Runs one command at the caller's revision. The revision goes up only when the workbook
    /// content changed. A failed command leaves the workbook, selection and history as they were.
    pub fn run(&mut self, revision: u64, id: &str, params: Value) -> Result<Value> {
        self.check(revision)?;
        commands::authorize(id, &params)?;
        worker::run(|| self.run_here(id, params))
    }

    fn run_here(&mut self, id: &str, params: Value) -> Result<Value> {
        let before = self.snapshot()?;
        let params = params::normalized(id, &params, before.wb.date_system).into_owned();
        names::check_command(&before.wb, id, &params)?;
        series::check(&before.wb, id, &params, before.selection.ranges.first().copied())?;
        let result = self
            .execute(id, &params)
            .map_err(|e| stored::classify(e, &params))
            .map_err(|e| tools::with_reason(id, pivots::with_reason(id, e)));
        let requests = self.session.take_ui_requests();
        // Checked whether the command succeeded or not, so a restore goes into this workbook.
        let documents = self.keep_one_document(before.uid, id);
        let result = result.and_then(|value| documents.map(|()| value)).and_then(|value| self.check_stored(&before).map(|()| value));
        match result {
            Ok(value) => {
                if self.changed_since(&before)? {
                    self.bump(before.wb);
                }
                Ok(json!({"result": value, "revision": self.revision, "requests": requests}))
            }
            Err(error) => {
                self.restore(before)?;
                Err(error)
            }
        }
    }

    /// Runs one command on the sheet it names ([`params::other_sheet`]): that sheet is made
    /// active for the command and the sheet that was active is active again after it, whether
    /// it succeeded or not. The active sheet is view state, so this alone changes nothing a
    /// file or the history keeps.
    ///
    /// GridCraft switches the active sheet in place, without a new copy of the workbook, so a
    /// command that changed nothing itself (a read, a copy) leaves the workbook it started from,
    /// and no revision. Should a switch ever copy the workbook again, that copy is dropped here.
    fn execute(&mut self, id: &str, params: &Value) -> Result<Value> {
        let Some(sheet) = params::other_sheet(self.workbook()?, id, params)? else {
            return guarded(|| self.session.execute(id, params.clone()).map_err(Error::engine));
        };
        let d = self.session.doc_mut().map_err(Error::engine)?;
        let (home, kept, saved) = (d.wb.active_sheet(), d.wb.clone(), d.saved.clone());
        d.wb_switch_sheet(sheet);
        let away = d.wb.clone();
        let result = guarded(|| self.session.execute(id, params.clone()).map_err(Error::engine));
        if let Ok(d) = self.session.doc_mut() {
            let untouched = Arc::ptr_eq(&d.wb, &away);
            d.wb_switch_sheet(home);
            if untouched {
                d.wb = kept;
                d.saved = saved;
            }
        }
        result
    }

    /// [`series::check`] against the session's workbook and selection.
    fn check_series(&self, id: &str, params: &Value) -> Result<()> {
        if id != "edit.fillSeries" {
            return Ok(());
        }
        let d = self.session.doc().map_err(Error::engine)?;
        series::check(&d.wb, id, params, d.selection.ranges.first().copied())
    }

    /// Checks every command, then runs them on the current thread (a worker).
    fn apply_batch(&mut self, commands: &[Command]) -> Result<(Snapshot, Vec<Value>)> {
        let before = self.snapshot()?;
        let mut results = Vec::with_capacity(commands.len());
        for (index, c) in commands.iter().enumerate() {
            // A paste of text in a batch is always a text paste: GridCraft's clipboard (in a live
            // editor, the user's copy or cut) is set aside while it runs, so equal text never
            // pastes it, or moves the user's cut cells.
            let aside = if c.id == "edit.paste" && c.params.get("text").is_some_and(Value::is_string) {
                self.session.clipboard.take()
            } else {
                None
            };
            let params = params::normalized(&c.id, &c.params, before.wb.date_system);
            let result = self
                .workbook()
                .and_then(|wb| names::check_command(wb, &c.id, &params))
                .and_then(|()| self.check_series(&c.id, &params))
                .and_then(|()| self.execute(&c.id, &params))
                .map_err(|e| stored::classify(e, &params))
                .map_err(|e| tools::with_reason(&c.id, pivots::with_reason(&c.id, e)));
            if aside.is_some() {
                self.session.clipboard = aside;
            }
            // A command that only asked for a dialog did nothing: a batch has nobody to answer.
            let asked = self.session.take_ui_requests().iter().any(|request| matches!(request, UiRequest::Dialog(..)));
            let result = result.and_then(|value| if asked { Err(needs_parameters(&c.id)) } else { Ok(value) });
            let documents = self.keep_one_document(before.uid, &c.id);
            let result = result.and_then(|value| documents.map(|()| value));
            match result {
                Ok(value) => results.push(value),
                Err(error) => {
                    self.restore(before)?;
                    let message = format!("{} failed, so nothing was changed: {}", nth(index, commands), error.message);
                    return Err(Error { message, ..error });
                }
            }
        }
        if let Err(error) = self.check_stored(&before) {
            self.restore(before)?;
            return Err(error);
        }
        if self.changed_since(&before)? {
            let d = self.session.doc_mut().map_err(Error::engine)?;
            d.undo = before.undo.clone();
            // The active sheet is set through the shared workbook, so a batch that switched
            // sheets before its first change switched the snapshot's too: the step undoes to
            // the sheet the batch started on.
            before.wb.set_active_sheet(before.active);
            let retained_bytes = retained_bytes(&before.wb, &d.wb);
            d.undo.push(HistoryEntry {
                label: EDIT_LABEL.into(),
                wb: before.wb.clone(),
                selection: before.selection.clone(),
                retained_bytes,
            });
            // GridCraft's `trim_to_budget`: the oldest steps go, never the latest.
            let mut kept = d.undo.iter().fold(0usize, |sum, entry| sum.saturating_add(entry.retained_bytes));
            while d.undo.len() > 1 && (d.undo.len() > UNDO_LIMIT || kept > UNDO_BYTES_LIMIT) {
                kept = kept.saturating_sub(d.undo.remove(0).retained_bytes);
            }
            d.redo.clear();
        }
        Ok((before, agent::cap_results(results)))
    }

    /// The size, blocked-command, path and formula-length checks of a batch, before any runs.
    fn authorize_batch(commands: &[Command]) -> Result<()> {
        if commands.is_empty() || commands.len() > MAX_BATCH {
            return Err(Error::invalid(format!("Send 1 to {MAX_BATCH} commands.")));
        }
        commands.iter().enumerate().try_for_each(|(index, c)| commands::authorize(&c.id, &c.params).map_err(|e| at(index, commands, e)))
    }

    /// All commands or none, as one undo step labelled "Senko Edit".
    pub fn edit(&mut self, revision: u64, commands: &[Command]) -> Result<Value> {
        self.check(revision)?;
        Self::authorize_batch(commands)?;
        worker::run(|| {
            let (before, results) = self.apply_batch(commands)?;
            if self.changed_since(&before)? {
                self.bump(before.wb);
            }
            Ok(json!({"results": results, "revision": self.revision}))
        })
    }

    /// The format a prepared edit is saved in: the file's own (`.xlsm`, `.csv`, `.tsv`), else
    /// `.xlsx` (an `.xlsx`, a blank workbook, and files Senko doesn't write: `.ods`, `.xlsb` and
    /// templates, which the host saves as a new `.xlsx`). A workbook opened from `.xls` is never
    /// prepared ([`prepare_edit`](Self::prepare_edit) refuses it).
    pub fn source_format(&self) -> &'static str {
        let lower = self.name.to_ascii_lowercase();
        match lower.rsplit_once('.').map(|(_, ext)| ext) {
            Some("xlsm") => "xlsm",
            Some("csv") => "csv",
            Some("tsv") => "tsv",
            _ => "xlsx",
        }
    }

    /// `csv` or `tsv` when the file is saved back as one: a text file of one sheet's values.
    fn text_format(&self) -> Option<&'static str> {
        Some(self.source_format()).filter(|format| matches!(*format, "csv" | "tsv"))
    }

    /// Applies a batch and returns the file's bytes, in its own format
    /// ([`source_format`](Self::source_format)), for the host to save before calling
    /// [`commit_edit`](Self::commit_edit). Until then only reads, `SS_SAVE_AS`, commit and cancel
    /// are allowed.
    pub fn prepare_edit(&mut self, revision: u64, commands: &[Command]) -> Result<Vec<u8>> {
        self.check(revision)?;
        // An agent edit never writes over an .xls (agent.md): only a copy, saved as .xlsx.
        if self.from_xls {
            let mut error = Error::new(ErrorCode::Blocked, agent::XLS_MESSAGE);
            error.detail = Some("xls");
            return Err(error);
        }
        Self::authorize_batch(commands)?;
        let format = self.source_format();
        // A .csv or .tsv keeps its one sheet (agent.md): the prepared bytes hold the active one.
        if let Some(error) = self.text_format().and_then(|text| {
            commands.iter().enumerate().find_map(|(index, c)| agent::one_sheet_refusal(c, text).map(|e| at(index, commands, e)))
        }) {
            return Err(error);
        }
        worker::run(|| {
            let (before, results) = self.apply_batch(commands)?;
            match self.save_here(format) {
                Ok(saved) => {
                    self.pending = Some(before);
                    self.prepared = results;
                    Ok(saved.bytes)
                }
                Err(error) => {
                    self.restore(before)?;
                    Err(error)
                }
            }
        })
    }

    /// Keeps the pending edit: `{"revision", "results"}`, with the batch's per-command results
    /// (capped at [`agent::MAX_RESULTS_BYTES`]). Once the revision matches it can't fail: the
    /// answer is small enough for the room the bridge reserves before any call.
    pub fn commit_edit(&mut self, revision: u64) -> Result<Value> {
        let Some(before) = self.pending.take() else {
            return Err(Error::invalid("There is no edit to keep."));
        };
        if revision != self.revision {
            self.pending = Some(before);
            return Err(Error::new(ErrorCode::Stale, "Keep the edit at the revision it was prepared on."));
        }
        if self.changed_since(&before)? {
            self.bump(before.wb.clone());
        }
        // The snapshot can hold the last reference to the workbook as it was before the edit.
        worker::free(before);
        // The host wrote the prepared file, without the charts GridCraft skipped.
        self.skipped_saved |= matches!(self.source_format(), "xlsx" | "xlsm");
        let results = std::mem::take(&mut self.prepared);
        Ok(json!({"revision": self.revision, "results": results}))
    }

    /// Discards a prepared edit. The revision stays where it was (the prepared content never had
    /// a revision of its own). If no worker can start, the edit stays pending.
    pub fn cancel_edit(&mut self) -> Result<()> {
        let mut pending = self.pending.take();
        if pending.is_none() {
            return Ok(());
        }
        self.prepared.clear();
        let restored = worker::run(|| match pending.take() {
            Some(before) => self.restore(before),
            None => Ok(()),
        });
        if pending.is_some() {
            self.pending = pending;
        }
        restored
    }

    /// `xlsx`, `xlsm`, `csv`, `tsv` or `pdf`. Never touches the file system.
    ///
    /// A workbook file is first put through Senko's own open checks (`policy::check_input`,
    /// under the name and kind it is saved as). If Senko couldn't open it again, the save is
    /// refused as `limit`/`save_check` with the reason, and no bytes come back, so the file the
    /// host would have written stays as it was. Commands keep each formula and cell in bounds
    /// ([`stored`]); this catches what they don't, such as the workbook-wide formula total
    /// (spec §5.2).
    pub fn save_as(&mut self, format: &str) -> Result<SaveOutput> {
        let saved = worker::run(|| self.save_here(format))?;
        self.skipped_saved |= matches!(format, "xlsx" | "xlsm");
        Ok(saved)
    }

    /// A PDF with options (see [`pdf`](crate::pdf)): a sheet or a range, fit, orientation and
    /// paper, for this export only.
    pub fn save_pdf(&mut self, options: &crate::pdf::PdfOptions) -> Result<SaveOutput> {
        worker::run(|| {
            let mut wb = self.workbook()?.clone();
            charts::strip_tracking(&mut wb);
            let (bytes, pages) = guarded(|| crate::pdf::export(&wb, &self.name, options))?;
            Ok(SaveOutput { format: "pdf".into(), bytes, warnings: self.warnings.clone(), pages: Some(pages) })
        })
    }

    fn save_here(&mut self, format: &str) -> Result<SaveOutput> {
        let mut wb = self.workbook()?.clone();
        charts::strip_tracking(&mut wb);
        let mut warnings = self.warnings.clone();
        let bytes = match format {
            "xlsx" | "xlsm" | "csv" | "tsv" => {
                if format == "xlsx" && wb.vba_project.is_some() {
                    warnings.push(warnings::macros_left_out());
                }
                if self.from_xls && matches!(format, "xlsx" | "xlsm") {
                    warnings.push(warnings::xls_saved_as(format));
                }
                // A CSV or TSV file holds the active sheet's values.
                if let Some(active) = wb.sheets.get(wb.active_sheet()).filter(|_| matches!(format, "csv" | "tsv")) {
                    if wb.sheets.len() > 1 {
                        warnings.push(warnings::other_sheets_left_out(&active.name));
                    }
                    if active.cells.iter().any(|(_, cell)| cell.formula.is_some()) {
                        warnings.push(warnings::formulas_as_values(&active.name));
                    }
                }
                let name = format!("book.{format}");
                let bytes = guarded(|| io::save_bytes(&wb, &name).map_err(Error::engine))?;
                policy::check_input(&name, &bytes).map_err(|e| {
                    Error::limit(format!(
                        "Senko didn't save this workbook as {format}, because it couldn't open the file again: {}",
                        e.message
                    ))
                    .because(Reason::SaveCheck)
                })?;
                bytes
            }
            "pdf" => {
                let (bytes, pages) = guarded(|| crate::pdf::export(&wb, &self.name, &crate::pdf::PdfOptions::default()))?;
                return Ok(SaveOutput { format: format.into(), bytes, warnings, pages: Some(pages) });
            }
            other => return Err(Error::invalid(format!("Senko can't save as '{other}'. Use xlsx, xlsm, csv, tsv or pdf."))),
        };
        Ok(SaveOutput { format: format.into(), bytes, warnings, pages: None })
    }

    /// One agent query (`SS_AGENT`; see [`agent`] and src/shared/sheets/agent.md). It only reads:
    /// no revision check, and allowed while an edit is pending.
    pub fn agent(&self, request: &Value) -> Result<Value> {
        let request = agent::Request::parse(request)?;
        worker::run(|| {
            guarded(|| {
                let wb = self.workbook()?;
                match &request {
                    agent::Request::Outline(open) => {
                        Ok(agent::outline(wb, &self.name, *open, self.revision, self.is_pending(), &self.warnings))
                    }
                    agent::Request::Read(read) => agent::read(wb, self.revision, &self.locale, read),
                    agent::Request::CheckEdit(_) if self.from_xls => Ok(agent::xls_refusal()),
                    agent::Request::CheckEdit(commands) => Ok(agent::check_edit(commands, self.text_format())),
                    agent::Request::Summarize(before) => {
                        let chain = self.since(*before)?;
                        let chain: Vec<&Workbook> = chain.iter().map(|wb| &**wb).collect();
                        Ok(agent::summarize(&chain, *before, self.revision, self.is_pending(), &self.locale, self.text_format()))
                    }
                }
            })
        })
    }

    /// The workbook's name, revision, pending edit, open warnings and locale, the sheet list for
    /// a tab strip, and GridCraft's `document.inspect`.
    pub fn inspect(&mut self) -> Result<Value> {
        let (document, sheets, active) = worker::run(|| {
            guarded(|| {
                let document = self.session.execute("document.inspect", json!({})).map_err(Error::engine)?;
                let wb = self.workbook()?;
                Ok((document, sheet_list(wb), wb.active_sheet()))
            })
        })?;
        Ok(json!({
            "name": self.name,
            "revision": self.revision,
            "pending": self.pending.is_some(),
            "warnings": self.warnings,
            "locale": self.locale,
            "sheets": sheets,
            "active": active,
            "document": document,
        }))
    }

    /// GridCraft's catalog without the commands Senko blocks.
    pub fn commands(&self) -> Result<Value> {
        worker::run(|| {
            guarded(|| {
                let list: Vec<_> = self.session.commands().into_iter().filter(|c| commands::blocked_reason(c.id).is_none()).collect();
                Ok(json!(list))
            })
        })
    }

    /// A rectangle of cells with their styles and sizes (see [`viewport`](crate::viewport)); rows
    /// without a stored size get their automatic height (see [`autorows`](crate::autorows)).
    pub fn viewport(&self, request: &ViewportRequest) -> Result<Value> {
        worker::run(|| {
            guarded(|| {
                let wb = self.workbook()?;
                viewport(wb, request, &self.locale, |index, first, last| {
                    self.auto_rows.lock().unwrap_or_else(PoisonError::into_inner).rows(wb, index, first, last)
                })
            })
        })
    }

    /// [`viewport`](Self::viewport) as the JSON text the bridge sends.
    pub fn viewport_bytes(&self, request: &ViewportRequest) -> Result<Vec<u8>> {
        worker::run(|| {
            guarded(|| {
                let wb = self.workbook()?;
                crate::viewport::viewport_bytes(wb, request, &self.locale, |index, first, last| {
                    self.auto_rows.lock().unwrap_or_else(PoisonError::into_inner).rows(wb, index, first, last)
                })
            })
        })
    }

    /// A sheet's geometry for a virtualized grid (see [`layout`](crate::layout)). It reads row
    /// and column records, and the cells once per sheet version for the automatic row heights
    /// (see [`autorows`](crate::autorows)).
    pub fn layout(&self, request: &LayoutRequest) -> Result<Value> {
        worker::run(|| {
            guarded(|| {
                let shared = &self.session.doc().map_err(Error::engine)?.wb;
                let wb: &Workbook = shared;
                let (index, _) = sheet_at(wb, request.sheet)?;
                let mut out = {
                    let mut cache = self.layouts.lock().unwrap_or_else(PoisonError::into_inner);
                    if !cache.0.as_ref().is_some_and(|of| Arc::ptr_eq(of, shared)) {
                        *cache = (Some(shared.clone()), std::collections::HashMap::new());
                    }
                    match cache.1.get(&index) {
                        Some(cached) => cached.clone(),
                        None => {
                            let auto = self.auto_rows.lock().unwrap_or_else(PoisonError::into_inner).sheet(wb, index);
                            let fresh = layout(wb, &LayoutRequest { sheet: Some(index) }, &auto)?;
                            cache.1.insert(index, fresh.clone());
                            fresh
                        }
                    }
                };
                let mut list = self.chart_lists.lock().unwrap_or_else(PoisonError::into_inner).modelled(shared, index);
                if !self.skipped_saved {
                    list.extend(charts::unsupported(wb, index, &self.skipped_charts));
                }
                out["charts"] = Value::Array(list);
                Ok(out)
            })
        })
    }

    /// One chart as a display list (`SS_CHART_RENDER`; see [`charts`]). It only reads.
    pub fn chart_render(&self, request: &RenderRequest) -> Result<Value> {
        worker::run(|| guarded(|| charts::render(self.workbook()?, request)))
    }
}

/// Each sheet's name, visibility (`visible`, `hidden`, `veryHidden`), tab colour (`#RRGGBB`,
/// left out when automatic) and kind. GridCraft drops chart sheets when it reads a file (with a
/// warning), so every sheet is a `worksheet` at this pin.
fn sheet_list(wb: &Workbook) -> Vec<Value> {
    wb.sheets
        .iter()
        .map(|s| {
            let visibility = match s.visibility {
                gridcraft_model::Visibility::Visible => "visible",
                gridcraft_model::Visibility::Hidden => "hidden",
                gridcraft_model::Visibility::VeryHidden => "veryHidden",
            };
            let mut sheet = json!({"name": s.name, "visibility": visibility, "kind": "worksheet"});
            if let Some(color) = s.tab_color.and_then(|c| c.hex(&wb.theme)) {
                sheet["tabColor"] = json!(color);
            }
            sheet
        })
        .collect()
}

impl Drop for SheetsWorkbook {
    /// Frees the workbook, its history, any pending snapshot and the measured rows (which hold
    /// sheet versions too) on a worker (or leaks them if none can start; see [`worker::free`]).
    fn drop(&mut self) {
        let measured = std::mem::take(self.auto_rows.get_mut().unwrap_or_else(PoisonError::into_inner));
        let lists = std::mem::take(self.chart_lists.get_mut().unwrap_or_else(PoisonError::into_inner));
        let layouts = std::mem::take(self.layouts.get_mut().unwrap_or_else(PoisonError::into_inner));
        worker::free((std::mem::take(&mut self.session), self.pending.take(), measured, std::mem::take(&mut self.past), lists, layouts));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Window commands are blocked, but a command that opened or switched documents anyway is
    /// undone: one document again, the active one, with its content, selection and history.
    #[test]
    fn a_command_that_opens_another_document_is_undone() {
        let mut wb = SheetsWorkbook::create().expect("create");
        wb.run(1, "cell.set", json!({"cell": "A1", "input": "kept"})).expect("set");
        worker::run(|| {
            let error = wb.run_here("view.newWindow", json!({})).unwrap_err();
            assert!(error.message.contains("switched windows"), "{}", error.message);
            // In a batch, after a change: the whole batch is undone.
            let batch = [
                Command { id: "cell.set".into(), params: json!({"cell": "B1", "input": "x"}) },
                Command { id: "view.newWindow".into(), params: Value::Null },
            ];
            assert!(wb.apply_batch(&batch).is_err());
            Ok(())
        })
        .expect("worker");
        assert_eq!((wb.session.documents().len(), wb.session.active_index()), (1, 0));
        assert_eq!(wb.revision(), 2);
        let cells = wb.viewport(&ViewportRequest { sheet: None, row: 0, col: 0, rows: 1, cols: 2 }).expect("view");
        assert_eq!(cells["cells"].as_array().map(Vec::len), Some(1));
        assert_eq!(cells["cells"][0]["text"], "kept");
        wb.run(2, "edit.undo", json!({})).expect("undo the first edit");
        assert_eq!(wb.viewport(&ViewportRequest { sheet: None, row: 0, col: 0, rows: 1, cols: 1 }).expect("view")["cells"], json!([]));
    }
}
