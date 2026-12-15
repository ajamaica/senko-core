//! The project workspace: open buffers, edits with revisions, undo/redo, and saving. Project
//! files and change detection are in `project.rs`, search and replace in `search.rs`, editor
//! commands in `commands.rs`.

use crate::{
    buffer::{Applied, DocBuffer, SaveSnapshot, Stamp},
    commands,
    lsp::{Diagnostic, LspHub, LspRequest, Severity, Ticket, docs::Step},
    paths,
    project::Snapshot,
};
pub use crate::{
    commands::{CommandRequest, CommandResult, EditorCommand, LineChange, MAX_SELECTIONS, Sel},
    languages::{Language, language_for},
    project::{Change, Entry, FileHit, MAX_FIND_FILES},
    search::{
        LineHits, MAX_OPEN_REPLACE_BYTES, MAX_PREVIEW_REPLACEMENT_BYTES, MAX_REPLACEMENT_BYTES,
        MAX_REWRITE_BYTES, MAX_SEARCH_FILE_BYTES, MAX_SEARCH_MATCHES, Match, PreviewMatches,
        ProjectSearch, Query, Replaced, Replacer, SearchBatch, SearchJob, TextSnapshot,
    },
    syntax::{PARSE_SLICE, SCOPES, Span, StyledLines},
};
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub const MAX_TEXT_BYTES: u64 = 16 << 20; // larger text opens read-only
pub const MAX_LINE_BYTES: usize = 64 << 10; // longer lines: read-only, highlighting capped
pub const MAX_EDIT_BYTES: usize = 8 << 20;
pub const MAX_OPEN_BUFFERS: usize = 64;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("invalid: {0}")]
    Invalid(String),
    /// `Invalid` with a reason hosts can test for (`code`); the same text as `Invalid`.
    #[error("invalid: {message}")]
    Refused { code: Code, message: String },
    /// `Refused` with what the host needs to act on it (`{"paths":[rel,...]}`), sent as the
    /// failure's `detail`.
    #[error("invalid: {message}")]
    Detailed {
        code: Code,
        message: String,
        detail: serde_json::Value,
    },
    #[error("stale revision: expected {expected}, buffer is at {actual}")]
    Stale { expected: u64, actual: u64 },
    #[error("limit: {0}")]
    Limit(String),
    #[error("io: {0}")]
    Io(String),
    #[error("the file changed on disk")]
    DiskChanged,
    #[error("internal error")]
    Panic,
}

/// Why a call failed, stable across releases: hosts test this, never the error text. JSON is
/// the camelCase name (`badGlob`). Documented in `senko_code.h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Code {
    /// Refused for a reason without a code of its own.
    Invalid,
    /// The request JSON is malformed, has unknown fields, or names an unknown action.
    BadRequest,
    /// No such buffer (closed, or from another project).
    NoBuffer,
    /// No such clone.
    NoClone,
    /// No such search job (never started, stopped, or polled to its end).
    NoSearch,
    /// No such job (`SE_JOB_*`: never started, or forgotten after its end was read).
    NoJob,
    /// A path that is empty, malformed, absolute or cannot be resolved.
    BadPath,
    /// A path that leaves the project (`..`, or a link out of it).
    Escapes,
    /// Something is already there (create, rename, a clone's name).
    Exists,
    /// A clone name that breaks the rules (hidden, slashes, too long).
    BadName,
    /// A clone URL that is not `https://` without a user name or password.
    BadUrl,
    /// An empty search or a regular expression that does not compile.
    BadPattern,
    /// An include or exclude glob that does not compile.
    BadGlob,
    /// The buffer or file opened read-only (too large, or a line too long).
    ReadOnly,
    /// The buffer or file is binary.
    Binary,
    /// The path is not a regular file.
    NotFile,
    /// A line or column outside the text, or a column inside a character.
    OutOfRange,
    /// An edit or command that cannot apply (no edits, overlapping, reversed, nothing to insert).
    BadEdit,
    NothingToUndo,
    NothingToRedo,
    /// A panic was caught while the buffer changed: close and reopen it.
    NeedsReopen,
    /// Save: the path no longer leads to the open file.
    PathChanged,
    /// The project or trash folder given to `SE_OPEN_PROJECT` cannot be used.
    BadProject,
    /// Save: the text has characters the file's encoding cannot hold.
    Unencodable,
    /// The file is being saved right now, so it cannot be renamed, deleted or saved again
    /// until that save is done: try again.
    Busy,
    /// A limit was reached (`SE_LIMIT`).
    Limit,
    /// A stale revision (`SE_STALE`).
    Stale,
    /// A file system error (`SE_IO`).
    Io,
    /// The file changed on disk since it was read (`SE_DISK_CHANGED`).
    DiskChanged,
    /// A caught panic (`SE_PANIC`).
    Internal,
    /// Git: the project folder holds no repository of its own (`.git` directly in it).
    NotRepo,
    /// Git: the repository is set up in a way the engine refuses to work on: `.git` is a file
    /// or a link, it has a `commondir` (a linked worktree), alternates, links inside `.git`, a
    /// configuration that moves the working folder, or a link in the way of a checkout
    /// (`detail.paths`).
    UnsafeRepo,
    /// Git: local changes, or an unresolved merge, are in the way (`detail.paths`).
    Conflict,
    /// Git: open buffers with unsaved edits would be overwritten (`detail.paths`): save or
    /// discard them first.
    Dirty,
    /// Git: a hunk id that is no longer in the file's diff (the file changed since it was shown).
    StaleHunk,
    /// Git: nothing to commit (the index matches HEAD), or nothing to stash.
    NothingToCommit,
    /// Git: a checkout or stash failed partway and could not be undone (`detail.paths`: what
    /// is left changed). The index records what is on disk; checking out either side again
    /// finishes it.
    CheckoutIncomplete,
    /// A job stopped because it was cancelled (a job's `result.failure`, never a status).
    Cancelled,
    /// Git: a remote URL the engine does not use: not `https://` (`file://` only inside the
    /// test folder), with a user name or password, a query, a fragment, spaces or control
    /// characters.
    BadRemote,
    /// Git (a job's `result.failure`): the server wants credentials and none were given, or it
    /// refused the ones given.
    Auth,
    /// Git (a job's `result.failure`): the connection failed or dropped, or the server answered
    /// in a way git cannot use (a redirect to another host among them).
    Network,
    /// Git (a job's `result.failure`): the server's certificate could not be verified.
    Tls,
    /// Git (a job's `result.failure`): no repository at that URL.
    NotFound,
    /// Git (a job's `result.failure`): the push was refused (not a fast-forward, or by the
    /// server); nothing changed on either side.
    Rejected,
    /// Git (a job's `result.failure`): the server sent more than the engine takes.
    TooLarge,
    /// Git: resolving a file as it is in the working folder while it still has conflict
    /// markers (`<<<<<<<`, `>>>>>>>`): edit them out first.
    MarkersRemain,
    /// Git: resolving or aborting when no merge is in progress.
    NotMerging,
    /// Git: a pull while a merge is in progress: commit or abort it first; also discarding an
    /// outside merge's state while the engine's own merge is in progress.
    Merging,
    /// Git: a `.git/MERGE_HEAD` the engine's own pull did not record (a merge started outside
    /// Senko): the commit refuses until the person discards that state (`SE_GIT_DISCARD_MERGE`).
    OutsideMerge,
    /// SSH: the build machine's host key is not pinned yet (`detail`: `{"host","port",
    /// "fingerprint"}`). Nothing was sent past the key exchange: show the fingerprint, and trust
    /// it only on the person's word.
    HostKeyUnknown,
    /// SSH: the build machine's host key differs from the pinned one (`detail`: `{"host","port",
    /// "expected","actual"}`). Nothing was sent past the key exchange and no authentication was
    /// tried; only forgetting the old key, then trusting anew, goes on.
    HostKeyChanged,
    /// The action needs what `SE_CONFIGURE` gives (its `stateDir`), and it has not been called.
    NotConfigured,
    /// Sync: something is at the mirror's place on the build machine that is not this
    /// project's Senko mirror from this device (a folder with files and no `.senko-mirror`
    /// marker, another project's or device's marker, a damaged marker, a link or a file).
    /// Nothing was written: pick another work folder or project name, or clear that folder.
    NotMirror,
    /// Language servers: no running server client handles that (no such client, or none for
    /// the buffer's language).
    NoServer,
    /// A folder on the way to the file (or the file itself) became a link since it was checked
    /// or opened (`detail.paths`): nothing was written. Save, create, rename, replace-all and
    /// the language-server apply reach files by folder handles and refuse links on the way.
    LinkInPath,
    /// The language-server apply failed after it changed something and could not put all of
    /// it back (`detail`: `{"paths":[rel],"changed":[rel]}`: what is left changed).
    ApplyIncomplete,
    /// The language-server apply of a preview that did not list every change (`detail`:
    /// `{"unlisted":n}`): never applied; nothing changed.
    PreviewTruncated,
    /// Language servers: another start (or sync-and-restart) of the project is under way, so
    /// this one ran nothing. Not SE_SYNC's `busy` (a sync of the project to that machine).
    Starting,
}

impl Error {
    /// `Invalid` with `code`; the text reads exactly as `Error::Invalid(message)` would.
    pub fn refused(code: Code, message: impl Into<String>) -> Self {
        Error::Refused {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> Code {
        match self {
            Error::Invalid(_) => Code::Invalid,
            Error::Refused { code, .. } | Error::Detailed { code, .. } => *code,
            Error::Stale { .. } => Code::Stale,
            Error::Limit(_) => Code::Limit,
            Error::Io(_) => Code::Io,
            Error::DiskChanged => Code::DiskChanged,
            Error::Panic => Code::Internal,
        }
    }

    /// `Invalid`, with or without a code (the `SE_INVALID` status).
    pub fn is_invalid(&self) -> bool {
        matches!(
            self,
            Error::Invalid(_) | Error::Refused { .. } | Error::Detailed { .. }
        )
    }

    /// `Refused` with `detail`: `{"paths":[...]}`, the project-relative paths it is about.
    pub fn with_paths(code: Code, message: impl Into<String>, paths: Vec<String>) -> Self {
        Error::Detailed {
            code,
            message: message.into(),
            detail: serde_json::json!({ "paths": paths }),
        }
    }

    /// The detail a `Detailed` refusal carries.
    pub fn detail(&self) -> Option<&serde_json::Value> {
        match self {
            Error::Detailed { detail, .. } => Some(detail),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FileKind {
    Text,
    ReadOnly { reason: ReadOnlyReason },
    Binary,
}

/// Why a file opened read-only. JSON (`readOnlyReason`) is the camelCase name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ReadOnlyReason {
    /// Larger than `MAX_TEXT_BYTES`.
    TooLarge,
    /// A line longer than `MAX_LINE_BYTES`.
    LongLine,
}

impl ReadOnlyReason {
    /// The English reason, as `Info.reason` has always carried it.
    pub fn text(self) -> &'static str {
        match self {
            ReadOnlyReason::TooLarge => "file is larger than 16 MiB",
            ReadOnlyReason::LongLine => "file has a line longer than 64 KiB",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Senko,
}

/// `col` counts UTF-16 code units. JSON: `{"line":n,"col":n}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextEdit {
    pub start: Pos,
    pub end: Pos,
    pub text: String,
}

/// `line_count` is the number of newlines plus one, so text ending in a newline has a final empty
/// line, and an empty file has one line.
#[derive(Debug, Clone, PartialEq)]
pub struct BufferInfo {
    pub id: u64,
    pub path: String,
    pub revision: u64,
    pub kind: FileKind,
    pub line_count: u32,
    pub line_ending: String,
    pub dirty: bool,
    /// From the file name or a `#!` line when opened; `Plain` for binary files.
    pub language: Language,
}

/// A file read from disk by `ProjectSearch::load_file`, for `Workspace::adopt`.
pub struct LoadedFile {
    pub(crate) root: PathBuf,
    pub(crate) buffer: DocBuffer,
}

/// A save under way: the text of one revision, to be written by `write` without the
/// workspace and recorded by `Workspace::save_end`. Dropping it abandons the save.
pub struct SaveTicket {
    buffer: u64,
    root: PathBuf,
    force: bool,
    snapshot: SaveSnapshot,
}

/// What `SaveTicket::write` left on disk.
#[derive(Debug)]
pub struct Written {
    stamp: Option<Stamp>,
}

/// How a save ended. `saved_revision` is the revision whose text is on disk now; `revision`
/// is the buffer's current one, and `dirty` whether its text differs from the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Saved {
    pub saved_revision: u64,
    pub revision: u64,
    pub dirty: bool,
}

impl SaveTicket {
    /// The revision this save writes.
    pub fn revision(&self) -> u64 {
        self.snapshot.revision
    }

    /// Writes the file atomically, in its own encoding. `DiskChanged` when the file changed
    /// on disk since the buffer read it (unless forced), and a refusal when its path no
    /// longer leads to the same file inside the project; nothing is written then.
    pub fn write(&self) -> Result<Written, Error> {
        guard(|| {
            if paths::resolve(&self.root, &self.snapshot.rel)? != self.snapshot.path {
                return Err(Error::refused(
                    Code::PathChanged,
                    "path no longer resolves to the open file",
                ));
            }
            Ok(Written {
                stamp: self.snapshot.write(&self.root, self.force)?,
            })
        })
    }
}

pub(crate) fn guard<T>(f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(Error::Panic))
}

pub struct Workspace {
    pub(crate) root: PathBuf,
    /// Supplied by the host; `delete` moves entries to `<trash>/<project>/`.
    pub(crate) trash: PathBuf,
    next_id: u64,
    pub(crate) buffers: HashMap<u64, DocBuffer>,
    pub(crate) by_path: HashMap<PathBuf, u64>,
    pub(crate) snapshot: Snapshot,
    /// See `set_parse_slice`.
    parse_slice: Option<Duration>,
    /// See `set_git_state`.
    pub(crate) git_state: Option<PathBuf>,
    /// The project's language servers (`lsp/`): its own lock, shared with the bridge. Lock
    /// order: the workspace before the hub, never the other way.
    pub(crate) hub: Arc<LspHub>,
    /// Counts opens and changes, for `DocBuffer::used`.
    pub(crate) uses: u64,
}

impl Workspace {
    /// `root` must be a folder. `trash` must be an absolute, existing folder outside `root`.
    pub fn open(root: PathBuf, trash: PathBuf) -> Result<Self, Error> {
        let root = root
            .canonicalize()
            .map_err(|e| Error::refused(Code::BadProject, format!("project folder: {e}")))?;
        if !root.is_dir() {
            return Err(Error::refused(Code::BadProject, "project is not a folder"));
        }
        if !trash.is_absolute() {
            return Err(Error::refused(
                Code::BadProject,
                "trash folder must be absolute",
            ));
        }
        let trash = trash
            .canonicalize()
            .map_err(|e| Error::refused(Code::BadProject, format!("trash folder: {e}")))?;
        if !trash.is_dir() {
            return Err(Error::refused(Code::BadProject, "trash is not a folder"));
        }
        if trash.starts_with(&root) {
            return Err(Error::refused(
                Code::BadProject,
                "trash folder is inside the project",
            ));
        }
        Ok(Self {
            root,
            trash,
            next_id: 1,
            buffers: HashMap::new(),
            by_path: HashMap::new(),
            snapshot: Snapshot::default(),
            parse_slice: None,
            git_state: None,
            hub: Arc::new(LspHub::new()),
            uses: 0,
        })
    }

    /// The project's language-server hub, for callers that must not hold the workspace while
    /// they use it (feeding bytes, waiting for events).
    pub fn hub(&self) -> Arc<LspHub> {
        self.hub.clone()
    }

    /// Bounds the parse work of one `folds`, `bracket_match`, `expand_selection` or
    /// `ExpandSelection` command: past it they answer as for text without a tree (no folds, a
    /// scan for the bracket, the selection unchanged) and the parse goes on in the next
    /// syntax call. `None` (the default) lets each run its parse to the end. `styled_lines`
    /// always runs to the end; `styled_lines_within` takes its own slice.
    pub fn set_parse_slice(&mut self, slice: Option<Duration>) {
        self.parse_slice = slice;
    }

    pub fn resolve(&self, rel: &str) -> Result<PathBuf, Error> {
        paths::resolve(&self.root, rel)
    }

    fn info_of(id: u64, b: &DocBuffer) -> BufferInfo {
        BufferInfo {
            id,
            path: b.rel.clone(),
            revision: b.revision(),
            kind: b.kind.clone(),
            line_count: b.line_count(),
            line_ending: b.line_ending().to_string(),
            dirty: b.dirty(),
            language: b.lang,
        }
    }

    fn buf(&self, id: u64) -> Result<&DocBuffer, Error> {
        self.buffers
            .get(&id)
            .ok_or_else(|| Error::refused(Code::NoBuffer, format!("no buffer {id}")))
    }

    fn buf_mut(&mut self, id: u64) -> Result<&mut DocBuffer, Error> {
        self.buffers
            .get_mut(&id)
            .ok_or_else(|| Error::refused(Code::NoBuffer, format!("no buffer {id}")))
    }

    /// Opens a file, or returns the buffer already open for it. The file is read here, with
    /// the workspace held; `opened`, `ProjectSearch::load_file` and `adopt` are the same in
    /// steps, with the read outside.
    pub fn open_file(&mut self, rel: &str) -> Result<BufferInfo, Error> {
        let files = self.project_search();
        let path = files.resolve(rel)?;
        if let Some(info) = self.opened(&path)? {
            return Ok(info);
        }
        let loaded = files.load_file(path)?;
        self.adopt(loaded)
    }

    /// The buffer open for `path` (from `ProjectSearch::resolve`), if any. `Limit` when there
    /// is none and no more files can be opened, before anything is read.
    pub fn opened(&self, path: &Path) -> Result<Option<BufferInfo>, Error> {
        if let Some(&id) = self.by_path.get(path) {
            return Ok(Some(Self::info_of(id, self.buf(id)?)));
        }
        self.room_to_open()?;
        Ok(None)
    }

    fn room_to_open(&self) -> Result<(), Error> {
        if self.buffers.len() >= MAX_OPEN_BUFFERS {
            return Err(Error::Limit(format!(
                "at most {MAX_OPEN_BUFFERS} files can be open"
            )));
        }
        Ok(())
    }

    /// `adopt`, for a file loaded after `generation` (`scan_generation`) was taken. `None`,
    /// with nothing taken in, when the engine wrote to the project since (a rename, a delete,
    /// a replace on disk): the loaded text or its path may be out of date, so load again.
    /// A file that was opened meanwhile is still the answer.
    pub fn adopt_at(
        &mut self,
        generation: u64,
        loaded: LoadedFile,
    ) -> Result<Option<BufferInfo>, Error> {
        if !self.by_path.contains_key(&loaded.buffer.path) && generation != self.scan_generation() {
            return Ok(None);
        }
        self.adopt(loaded).map(Some)
    }

    /// Takes in a file loaded by `ProjectSearch::load_file` of this project. If the same file
    /// was opened meanwhile, that buffer is the answer (with whatever was done to it since)
    /// and the loaded copy is dropped.
    pub fn adopt(&mut self, loaded: LoadedFile) -> Result<BufferInfo, Error> {
        guard(|| {
            let LoadedFile { root, buffer } = loaded;
            if root != self.root {
                return Err(Error::refused(
                    Code::BadPath,
                    "the file was loaded for another project",
                ));
            }
            if let Some(&id) = self.by_path.get(&buffer.path) {
                return Ok(Self::info_of(id, self.buf(id)?));
            }
            self.room_to_open()?;
            let id = self.next_id;
            self.next_id += 1;
            let mut buffer = buffer;
            self.uses += 1;
            buffer.used = self.uses;
            let info = Self::info_of(id, &buffer);
            if buffer.kind != FileKind::Binary {
                self.hub.doc_opened(
                    id,
                    buffer.rel.clone(),
                    buffer.lang.lsp_id(),
                    buffer.revision(),
                    buffer.rope(),
                );
            }
            self.by_path.insert(buffer.path.clone(), id);
            self.buffers.insert(id, buffer);
            Ok(info)
        })
    }

    pub fn info(&self, buffer: u64) -> Result<BufferInfo, Error> {
        Ok(Self::info_of(buffer, self.buf(buffer)?))
    }

    pub fn text(&self, buffer: u64, first: u32, count: u32) -> Result<Vec<String>, Error> {
        self.buf(buffer)?.lines(first, count)
    }

    /// The lines `first..first+count` with their style spans (UTF-16 columns, only within the
    /// first `MAX_LINE_BYTES` of each line). Plain text has no spans.
    pub fn styled_lines(
        &mut self,
        buffer: u64,
        first: u32,
        count: u32,
    ) -> Result<Vec<(String, Vec<Span>)>, Error> {
        self.syntax_op(buffer, |b| b.styled_lines(first, count))
    }

    /// `styled_lines` with the parse work of this call bounded by `slice` (`None`: to the
    /// end). While the parse of a large file, or of a large change, is still under way the
    /// lines come back plain with `styled: false`, never with the spans of an older revision;
    /// each further call does another slice of the same parse, and edits made meanwhile are
    /// kept. `styled` is `true` when there is nothing more to wait for: the spans are there,
    /// the text is plain, or the parse was given up.
    pub fn styled_lines_within(
        &mut self,
        buffer: u64,
        first: u32,
        count: u32,
        slice: Option<Duration>,
    ) -> Result<StyledLines, Error> {
        self.syntax_op(buffer, |b| b.styled_lines_within(first, count, slice))
    }

    /// The bracket matching the one at `at` (or just before it).
    pub fn bracket_match(&self, buffer: u64, at: Pos) -> Result<Option<Pos>, Error> {
        guard(|| self.syntax_ref(buffer)?.bracket_match(at, self.parse_slice))
    }

    /// Foldable line ranges `(first, last)`: `first` stays visible, the rest through `last` folds.
    pub fn folds(&mut self, buffer: u64) -> Result<Vec<(u32, u32)>, Error> {
        let slice = self.parse_slice;
        self.syntax_op(buffer, |b| b.folds(slice))
    }

    /// Grows the selection to the next enclosing syntax node.
    pub fn expand_selection(
        &mut self,
        buffer: u64,
        start: Pos,
        end: Pos,
    ) -> Result<(Pos, Pos), Error> {
        let slice = self.parse_slice;
        self.syntax_op(buffer, |b| b.expand_selection(start, end, slice))
    }

    /// Runs an editor command on the buffer at `request.revision`, as one revision and one undo
    /// step (consecutive typing and backspacing join one step; see `commands.rs`). A stale or
    /// failing command changes nothing. Read-only and binary buffers refuse every command.
    pub fn command(
        &mut self,
        request: CommandRequest,
        origin: Origin,
    ) -> Result<CommandResult, Error> {
        if request.command == EditorCommand::ExpandSelection {
            // The same function as `expand_selection`, under the same panic handling.
            if self.buf(request.buffer)?.poisoned {
                return Err(Error::refused(Code::NeedsReopen, "buffer needs reopening"));
            }
            let slice = self.parse_slice;
            return self.syntax_op(request.buffer, |b| commands::expand(b, &request, slice));
        }
        self.with_buf(request.buffer, |b| commands::run(b, request, origin))
    }

    /// Finds `query` in the buffer's current text, saved or not, line by line as `search` does
    /// on disk (`include`/`exclude` do not apply). At most `MAX_SEARCH_MATCHES`; the flag is
    /// `true` when there were more. `snapshot` then `TextSnapshot::find` is the same with the
    /// search outside the workspace.
    pub fn find(&self, buffer: u64, query: &Query) -> Result<(Vec<(Pos, Pos)>, bool), Error> {
        self.snapshot(buffer)?.find(query)
    }

    /// `find` with what a replace by `replacement` would put in place of each match (`$1` and
    /// `${name}` expand in regex mode): the in-file Replace and its preview, before anything changes.
    /// A match's text is `None` past `MAX_PREVIEW_REPLACEMENT_BYTES` of replacement text in all;
    /// a replacement over `MAX_REPLACEMENT_BYTES` is `Limit`.
    pub fn find_replacing(
        &self,
        buffer: u64,
        query: &Query,
        replacement: &str,
    ) -> Result<PreviewMatches, Error> {
        self.snapshot(buffer)?.find_replacing(query, replacement)
    }

    /// The buffer's text at its current revision, to find in (or copy out) without holding
    /// the workspace. It shares the buffer's storage, so taking it costs nothing, and later
    /// edits do not change it. Binary buffers have none.
    pub fn snapshot(&self, buffer: u64) -> Result<TextSnapshot, Error> {
        let b = self.syntax_ref(buffer)?;
        Ok(TextSnapshot::new(b.rope(), b.revision()))
    }

    fn syntax_ref(&self, id: u64) -> Result<&DocBuffer, Error> {
        let b = self.buf(id)?;
        if b.kind == FileKind::Binary {
            return Err(Error::refused(Code::Binary, "buffer is binary"));
        }
        Ok(b)
    }

    /// Runs a syntax query. The text is never touched, so a panic here (caught) does not
    /// poison the buffer; the syntax tree is dropped and rebuilt on the next call.
    fn syntax_op<T>(
        &mut self,
        id: u64,
        f: impl FnOnce(&DocBuffer) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let b = self.syntax_ref(id)?;
        match catch_unwind(AssertUnwindSafe(|| f(b))) {
            Ok(r) => r,
            Err(_) => {
                b.reset_syntax();
                Err(Error::Panic)
            }
        }
    }

    /// Runs `f` on a buffer. A caught panic poisons the buffer: later changes and saves fail
    /// until it is closed and reopened. Every change of text goes through here (typing,
    /// commands, edits, undo, redo, replace-all on open files), so this is where the language
    /// servers hear of it: one hook per call, with what each new revision did. The hook only
    /// writes the hub's document table (no server work under the workspace).
    fn with_buf<T>(
        &mut self,
        id: u64,
        f: impl FnOnce(&mut DocBuffer) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let hub = &self.hub;
        let b = self
            .buffers
            .get_mut(&id)
            .ok_or_else(|| Error::refused(Code::NoBuffer, format!("no buffer {id}")))?;
        if b.poisoned {
            return Err(Error::refused(Code::NeedsReopen, "buffer needs reopening"));
        }
        let before = b.revision();
        let result = catch_unwind(AssertUnwindSafe(|| f(&mut *b)));
        let mut steps = std::mem::take(&mut b.steps);
        if result.is_err() {
            b.poisoned = true;
            // What the panic left is not known piece by piece.
            steps = vec![Step::Full];
        }
        if b.revision() != before {
            hub.doc_changed(id, b.revision(), b.rope(), steps);
            self.uses += 1;
            b.used = self.uses;
        }
        result.unwrap_or(Err(Error::Panic))
    }

    /// Applies the batch as one revision and returns it. `revision` must be the current one.
    pub fn edit(
        &mut self,
        buffer: u64,
        revision: u64,
        edits: Vec<TextEdit>,
        origin: Origin,
    ) -> Result<u64, Error> {
        self.with_buf(buffer, |b| {
            b.check_revision(revision)?;
            b.edit(&edits, origin)
        })
    }

    /// `edit`, answering as a command does: the new revision, a caret after each edit's
    /// text (in edit order by position), and the lines that changed.
    pub fn edit_reporting(
        &mut self,
        buffer: u64,
        revision: u64,
        edits: Vec<TextEdit>,
        origin: Origin,
    ) -> Result<CommandResult, Error> {
        self.with_buf(buffer, |b| {
            b.check_revision(revision)?;
            let applied = b.edit_reporting(&edits, origin)?;
            Ok(Self::result_of(b, applied))
        })
    }

    /// Applies `edits` as the person's own change in one undo step of its own: it never joins
    /// the typing before it, and the typing after it never joins it (Task 8a: a rename, code
    /// action or format is undone in one step). Returns the new revision.
    pub(crate) fn edit_one_step(
        &mut self,
        buffer: u64,
        revision: u64,
        edits: Vec<TextEdit>,
    ) -> Result<u64, Error> {
        self.with_buf(buffer, |b| {
            b.check_revision(revision)?;
            b.typing = None;
            let applied = b.edit_reporting(&edits, Origin::User);
            b.typing = None;
            Ok(applied?.revision)
        })
    }

    /// `undo`, answering as a command does: one caret at the end of the text the step
    /// changed, and the lines from its first changed byte to its last.
    pub fn undo_reporting(&mut self, buffer: u64, revision: u64) -> Result<CommandResult, Error> {
        self.with_buf(buffer, |b| {
            b.check_revision(revision)?;
            let applied = b.undo_reporting()?;
            Ok(Self::result_of(b, applied))
        })
    }

    /// `redo`, answering as `undo_reporting` does.
    pub fn redo_reporting(&mut self, buffer: u64, revision: u64) -> Result<CommandResult, Error> {
        self.with_buf(buffer, |b| {
            b.check_revision(revision)?;
            let applied = b.redo_reporting()?;
            Ok(Self::result_of(b, applied))
        })
    }

    fn result_of(b: &DocBuffer, applied: Applied) -> CommandResult {
        CommandResult {
            revision: applied.revision,
            selections: commands::carets_of(b, &applied.carets),
            changed: applied.changed,
        }
    }

    pub fn undo(&mut self, buffer: u64, revision: u64) -> Result<u64, Error> {
        self.with_buf(buffer, |b| {
            b.check_revision(revision)?;
            b.undo()
        })
    }

    pub fn redo(&mut self, buffer: u64, revision: u64) -> Result<u64, Error> {
        self.with_buf(buffer, |b| {
            b.check_revision(revision)?;
            b.redo()
        })
    }

    /// Saves to the file's path, re-resolved now: a folder swapped for a symlink out of the
    /// project since the file was opened is refused. The file is written here, with the
    /// workspace held; `save_begin`, `SaveTicket::write` and `save_end` are the same in
    /// steps, with the write outside.
    pub fn save(&mut self, buffer: u64, force: bool) -> Result<(), Error> {
        let ticket = self.save_begin(buffer, force)?;
        let written = ticket.write()?;
        self.save_end(ticket, written).map(drop)
    }

    /// First step of a save: takes the buffer's text and revision. Until the ticket is
    /// handed to `save_end` or dropped, the file cannot be renamed, deleted or saved again
    /// (`Busy`); everything else, edits included, goes on.
    pub fn save_begin(&mut self, buffer: u64, force: bool) -> Result<SaveTicket, Error> {
        let root = self.root.clone();
        self.with_buf(buffer, |b| {
            Ok(SaveTicket {
                buffer,
                root,
                force,
                snapshot: b.save_snapshot()?,
            })
        })
    }

    /// Last step of a save: records what `SaveTicket::write` wrote. The buffer is marked
    /// saved only if it is still at the revision that was written. If it was edited
    /// meanwhile, no edit is lost and the newer revision is not marked saved: `dirty` stays
    /// `true` until the text is again what is on disk (an undo back to it, or the next save).
    /// The file on disk is the engine's own write either way, so the next save is not a
    /// `DiskChanged`. A buffer closed meanwhile was written all the same.
    pub fn save_end(&mut self, ticket: SaveTicket, written: Written) -> Result<Saved, Error> {
        let SaveTicket {
            buffer, snapshot, ..
        } = ticket;
        self.snapshot.note(&self.root, &snapshot.path);
        let saved_revision = snapshot.revision;
        let Some(b) = self.buffers.get_mut(&buffer) else {
            return Ok(Saved {
                saved_revision,
                revision: saved_revision,
                dirty: false,
            });
        };
        let SaveSnapshot { text, busy, .. } = snapshot;
        // Released first, so the buffer is no longer "being saved" in what follows.
        drop(busy);
        // After the write, never before: the server may read the file when told.
        self.hub.doc_saved(buffer);
        guard(|| {
            b.saved(saved_revision, text, written.stamp);
            Ok(Saved {
                saved_revision,
                revision: b.revision(),
                dirty: b.dirty(),
            })
        })
    }

    /// Test hook: whether the buffer holds a syntax tree now.
    #[doc(hidden)]
    pub fn __has_tree(&mut self, buffer: u64) -> bool {
        self.buf_mut(buffer)
            .is_ok_and(|b| b.syntax.get_mut().is_ok_and(|s| s.has_tree()))
    }

    /// Test hook: panics inside a buffer operation to exercise poisoning.
    #[doc(hidden)]
    pub fn __panic_in_buffer(&mut self, buffer: u64) -> Result<(), Error> {
        self.with_buf(buffer, |_| -> Result<(), Error> { panic!("test panic") })
    }

    pub fn close_file(&mut self, buffer: u64) -> Result<(), Error> {
        guard(|| {
            let b = self
                .buffers
                .remove(&buffer)
                .ok_or_else(|| Error::refused(Code::NoBuffer, format!("no buffer {buffer}")))?;
            self.by_path.remove(&b.path);
            self.hub.doc_closed(buffer);
            Ok(())
        })
    }

    /// Asks the language server that serves the buffer's language (`LspHub::request`): the
    /// revision must be the buffer's current one and the positions inside its text. The answer
    /// arrives as `Event::Result` from the hub's `wait`, `stale` if the buffer moved meanwhile.
    /// `noServer` when no running server takes it. Hosts should not hold the workspace for
    /// this: `hub().request` makes the same revision and position checks against the hub's own
    /// copy of the buffer, and `hub().diagnostics` reads without it, so neither ever puts the
    /// workspace behind the hub (which may be sending a large text).
    ///
    /// Tests and engine callers only: never call this from a host path that holds the
    /// workspace's lock (the bridge calls `hub().request` with it released).
    #[doc(hidden)]
    pub fn lsp_request(&mut self, request: LspRequest) -> Result<Ticket, Error> {
        let b = self.syntax_ref(request.buffer)?;
        b.check_revision(request.revision)?;
        b.offset_of(request.pos)?;
        if let Some(end) = request.kind.end() {
            b.offset_of(end)?;
            if (end.line, end.col) < (request.pos.line, request.pos.col) {
                return Err(Error::refused(
                    Code::BadEdit,
                    "the range ends before it starts",
                ));
            }
        }
        self.hub.request(&request)
    }

    /// Cancels a request (`$/cancelRequest`); no event follows for the ticket.
    pub fn lsp_cancel(&mut self, ticket: Ticket) -> Result<(), Error> {
        self.hub.cancel(ticket)
    }

    /// The servers' diagnostics at `min` severity or worse, for `path` (project-relative) or
    /// every path; positions in open files are clamped to their text and follow edits. At
    /// most `MAX_RESULT_ITEMS`; the flag says some were left out.
    ///
    /// Tests and engine callers only: never from a host path that holds the workspace's lock
    /// (the bridge calls `hub().diagnostics` with it released).
    #[doc(hidden)]
    pub fn diagnostics(
        &self,
        path: Option<&str>,
        min: Severity,
    ) -> Result<(Vec<Diagnostic>, bool), Error> {
        Ok(self.hub.diagnostics(path, min))
    }
}
