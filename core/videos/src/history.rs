//! The undo history as the editors' History list shows it, and the one-revision jump to a row.
use crate::workspace::{Result, Workspace};
use filmcraft_engine::{Session, project::Project};
use serde_json::{Value, json};
use std::sync::Arc;

/// `{"past":[label…],"redo":[label…],"serial":n}`: `past` is oldest first (its last label is the
/// current step), `redo` has the next redo first, and `serial` counts History pushes (see
/// [`Serial`]).
pub fn snapshot_history(session: &Session, serial: &Serial) -> Value {
    json!({
        "past": session.history.undo.iter().map(|(label, _)| label).collect::<Vec<_>>(),
        "redo": session.history.redo.iter().rev().map(|(label, _)| label).collect::<Vec<_>>(),
        "serial": serial.count,
    })
}

/// A count of History pushes that only grows: one per new step (an edit, a batch, a squash),
/// none for undo, redo, a jump or the limit's trim. `past`'s length and last label stop changing
/// once History is full and two steps share a label; this keeps changing, so a host can tell
/// that someone else added a step.
///
/// FilmCraft has no push hook, so `observe` infers a push after each revisioned change: a push
/// leaves the previous current project on top of `undo` and a project that did not come off
/// `redo`.
#[derive(Clone)]
pub struct Serial {
    count: u64,
    current: Arc<Project>,
    redo_top: Option<Arc<Project>>,
}

impl Serial {
    /// Starts at the steps the session already has (none for a project just made or opened).
    pub(crate) fn new(session: &Session) -> Self {
        Self {
            count: session.history.undo.len() as u64,
            current: session.project.clone(),
            redo_top: session.history.redo.last().map(|(_, p)| p.clone()),
        }
    }
    /// Counts a push made since the last observation, then remembers where History is.
    pub(crate) fn observe(&mut self, session: &Session) {
        let project = &session.project;
        let pushed = !Arc::ptr_eq(project, &self.current)
            && session
                .history
                .undo
                .last()
                .is_some_and(|(_, before)| Arc::ptr_eq(before, &self.current))
            && !self
                .redo_top
                .as_ref()
                .is_some_and(|redone| Arc::ptr_eq(redone, project));
        if pushed {
            self.bump();
        }
        *self = Self {
            count: self.count,
            ..Self::new(session)
        };
    }
    /// One push the observation cannot see (a squash rewrites History under the same project).
    pub(crate) fn bump(&mut self) {
        self.count = self.count.saturating_add(1);
    }
}

/// The current row: 0 is the base (before `past[0]`), `k` is after `past[k-1]`, and
/// `past.len() + j` is after redo `j`.
fn rows(session: &Session) -> (usize, usize) {
    (session.history.undo.len(), session.history.redo.len())
}

/// Moves the project to row `index`: FilmCraft `undo`/`redo` |delta| times, then one revision and
/// one save. Any failure restores the project, state, history and revisions.
pub fn jump(workspace: &mut Workspace, index: usize) -> Result<Value> {
    let (past, redo) = rows(&workspace.session);
    if index > past + redo {
        return Err("Choose a step in the history.".into());
    }
    if index == past {
        return Err("That step is already current.".into());
    }
    let next = workspace
        .revision()
        .checked_add(1)
        .ok_or("Revision exhausted.")?;
    let backup = (
        workspace.session.project.clone(),
        workspace.session.state.clone(),
        workspace.session.history.clone(),
        workspace.session.revision,
        workspace.session.saved_revision,
    );
    let backup_luts = backup.0.luts.clone();
    let result = (|| -> Result<Value> {
        for _ in 0..past.abs_diff(index) {
            let moved = if index < past {
                workspace.session.undo()
            } else {
                workspace.session.redo()
            };
            moved.ok_or("The history changed.")?;
        }
        workspace.finish_edit(json!({"index":index,"revision":next}), next)
    })();
    match result {
        Ok(mut value) => {
            // Undoing or redoing an LUT import changes what Lumetri reads by id, which segment
            // hashes do not see (as in `Workspace::execute`).
            if workspace.session.project.luts != backup_luts {
                workspace.playback_cache.bump_epoch();
            }
            value["index"] = json!(index);
            Ok(value)
        }
        Err(error) => {
            (
                workspace.session.project,
                workspace.session.state,
                workspace.session.history,
                workspace.session.revision,
                workspace.session.saved_revision,
            ) = backup;
            Err(error)
        }
    }
}

/// `historyMark` (Ask Senko): remembers the current project and `past.len()`. A second mark
/// replaces the first. The next edit cannot merge into the step below the mark through
/// FilmCraft's merge key (`graphics.setText`'s own `merge` can; Ask's batches are immune, as they
/// push their net change against the batch's backup). Hosts mark right before Ask runs: a mark
/// taken with redo steps lets a later redo of one of them count as Ask's.
pub fn mark(workspace: &mut Workspace) -> Value {
    let session = &mut workspace.session;
    session.history.merge_key = None;
    workspace.history_mark = Some((session.project.clone(), session.history.undo.len()));
    json!({"marked":true})
}

/// Where the marked project sits in `undo` (the step above the mark undoes to it), searched at or
/// below the mark length: the limit's trim moves it down. None once trimmed out or replaced.
fn mark_position(workspace: &Workspace) -> Option<usize> {
    let (marked, len) = workspace.history_mark.as_ref()?;
    let undo = &workspace.session.history.undo;
    undo.iter()
        .rposition(|(_, before)| Arc::ptr_eq(before, marked))
        .filter(|position| position <= len)
}

/// `historySquash`: folds every step since the mark into one step named `label`, so one undo
/// returns to the marked project. The mark is used up whatever the outcome.
///
/// - Nothing pushed since the mark (or every step undone again): `{"squashed":false,
///   "revision":r}` with the current revision, no revision change.
/// - Steps pushed that cancel out (the project equals the marked one again): they are dropped,
///   redo is cleared, one revision and one save, `{"squashed":false,"revision":r}`. No empty
///   step.
/// - The mark lost (trimmed out by the history limit, or History went below it and on): an
///   error, History unchanged.
/// - Otherwise the steps above the mark become one (`label`, marked project), redo is cleared,
///   the project stays: one revision and one save, `{"squashed":true,"revision":r}`.
pub fn squash(workspace: &mut Workspace, label: &str) -> Result<Value> {
    let position = mark_position(workspace);
    let (marked, _) = workspace
        .history_mark
        .take()
        .ok_or("There is no Senko edit to combine.")?;
    if Arc::ptr_eq(&workspace.session.project, &marked) {
        return Ok(json!({"squashed":false,"revision":workspace.revision()}));
    }
    let position = position.ok_or("The history changed, so Senko's edits stay separate steps.")?;
    let next = workspace
        .revision()
        .checked_add(1)
        .ok_or("Revision exhausted.")?;
    let backup = (workspace.session.history.clone(), workspace.serial.clone());
    // Edits that cancel out leave the project as marked: drop their steps rather than push an
    // empty one.
    let squashed = *workspace.session.project != *marked;
    let history = &mut workspace.session.history;
    history.undo.truncate(position);
    if squashed {
        history.undo.push((label.to_string(), marked));
        workspace.serial.bump();
    }
    history.redo.clear();
    history.merge_key = None;
    match workspace.finish_edit(json!({"squashed":squashed}), next) {
        Ok(mut value) => {
            value["squashed"] = json!(squashed);
            Ok(value)
        }
        Err(error) => {
            (workspace.session.history, workspace.serial) = backup;
            Err(error)
        }
    }
}

/// Uses the mark up once History went below it (an undo or a jump moves the marked project to
/// `redo`) or the limit trimmed it out: the steps above it are no longer the ones Ask made.
pub(crate) fn settle_mark(workspace: &mut Workspace) {
    let keep = workspace.history_mark.as_ref().is_some_and(|(marked, _)| {
        Arc::ptr_eq(&workspace.session.project, marked) || mark_position(workspace).is_some()
    });
    if !keep {
        workspace.history_mark = None;
    }
}
