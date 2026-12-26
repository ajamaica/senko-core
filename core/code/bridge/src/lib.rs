//! Bytes-only C ABI. See include/senko_code.h for foreign pointer contracts.
//!
//! The registry lock is held only to look things up and to keep output buffers. Each project's
//! workspace has its own lock, taken without the registry lock held. `SE_SEARCH` holds neither
//! while it runs: it searches the files on disk through the project's own `ProjectSearch`, so
//! the project keeps answering, and `SE_SEARCH_CANCEL` and `SE_CLOSE_PROJECT` (which need only
//! the registry) stop it through its flag. `SE_FIND_FILES` and `SE_LIST_DIR` walk the project
//! the same way, without either lock.
//!
//! No call holds a workspace across file IO or a long scan. `SE_OPEN_FILE`, `SE_SAVE`,
//! `SE_RESCAN`, `SE_FIND` and `SE_SAVE_COPY` take what they need under the workspace lock, do the slow part
//! with it free, and take it again to record the result (see each function); `SE_LINES`
//! parses in slices. What is left under the lock is work on text in memory.
//!
//! Search jobs (`SE_SEARCH_START`) run on the engine's own thread and belong to their
//! project, which keeps them for polling. Each has its own lock, taken without the registry
//! lock held. Closing the project drops them, which stops their threads at the next file.
//!
//! `SE_TEXT_DIFF` and `SE_CLASSIFY_COMMAND` need no project and take no lock while they run
//! (the classifier may read script files in the project's folder, through its root alone).
//!
//! Git actions (`SE_GIT_*`) open the project's repository afresh for each call. Those that
//! write files in the working folder hold the workspace lock for the call; the others run on
//! the project's root alone, without it.
//!
//! Clones (`SE_CLONE_*`) belong to no project. Each runs on the engine's own thread; the
//! registry keeps the job so its state can be polled, at most `MAX_KEPT_CLONES` of them, and
//! forgets the oldest finished one to make room.
//!
//! Jobs (`jobs.rs`: fetch, push and the other long network operations) run on threads of their
//! own and are followed with `SE_JOB_WAIT`; the credential provider (`credentials.rs`) is how a
//! credential reaches them. `SE_CONFIGURE` gives the bridge the host's state folder. Fetch and
//! push (`SE_GIT_FETCH`, `SE_GIT_PUSH`) check their request and its URL before the job starts
//! and run on the project's root alone, without the workspace lock (they never write the
//! working folder). A pull (`SE_GIT_PULL`) fetches the same way, then takes the workspace lock
//! for its local part (the merge writes the working folder). SSH remotes go through the
//! engine's own SSH transport, which `git_setup` registers with libgit2 for `ssh://` once,
//! before any git call (registering is `unsafe`, so it lives here).
//!
//! Language servers (`lsp.rs`, `SE_LSP_*`) run on a build machine through the engine's own SSH
//! thread; each project keeps its hub beside the workspace (`Project::lsp`), so those actions
//! never take the workspace lock (`SE_LSP_REQUEST` only to look its buffer up).
#![allow(unsafe_code)]

pub mod credentials;
mod fallback;
pub mod jobs;
mod lsp;

use senko_code_engine::clone::{CloneJob, MAX_CLONE_DEPTH};
use senko_code_engine::diff::{MAX_DIFF_BYTES, MAX_DIFF_CONTEXT, diff_text};
use senko_code_engine::git::{
    CommitExpect, FetchRequest, Git, OutgoingRequest, PullRequest, PushRequest, Signature, StashOp,
    Take, Transfer, remote_url,
};
use senko_code_engine::policy::{MAX_COMMAND_BYTES, classify_command_in};
use senko_code_engine::remote::{
    FolderRunRequest, KnownHosts, Machine, Mirror, RunRequest, SSH_SCHEME, mirror_path, public_key,
    run_controls, run_in_work_folder, run_machine, ssh_transport, sync_machine, test_machine,
};
use senko_code_engine::suggest::suggest;
use senko_code_engine::workspace::{
    BufferInfo, Change, Code, CommandRequest, Error, FileKind, LineHits, MAX_EDIT_BYTES,
    MAX_PREVIEW_REPLACEMENT_BYTES, MAX_SEARCH_MATCHES, Match, Origin, PARSE_SLICE, Pos,
    ProjectSearch, Query, Replacer, SCOPES, SearchJob, TextEdit, Workspace,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const MAX_PROJECTS: usize = 8;
const MAX_BUFFERS: usize = 64;
const MAX_BUFFER_BYTES: usize = 256 << 20;
/// Largest JSON input: an edit of `MAX_EDIT_BYTES`, with room for escaping.
const MAX_INPUT_BYTES: usize = 8 * MAX_EDIT_BYTES;
/// Largest input to the clone actions and `SE_FIND_FILES`: a URL, a parent path and a name, or a
/// quick-open query, fit well inside it.
const MAX_CLONE_INPUT_BYTES: usize = 16 << 10;
/// Clone jobs the registry keeps for polling, running or finished.
const MAX_KEPT_CLONES: usize = 16;
/// Largest input to `SE_CLASSIFY_COMMAND` (a command of `MAX_COMMAND_BYTES`, escaped a little)
/// and to `SE_TEXT_DIFF` (two texts of `MAX_DIFF_BYTES`); more is `SE_LIMIT`.
const MAX_CLASSIFY_INPUT_BYTES: usize = MAX_COMMAND_BYTES + 1024;
const MAX_DIFF_INPUT_BYTES: usize = 2 * MAX_DIFF_BYTES + 1024;
/// Largest input to the git actions (`SE_GIT_*`): a commit message of `MAX_MESSAGE_BYTES`, or a
/// list of hunk ids, fit well inside it.
const MAX_GIT_INPUT_BYTES: usize = 1 << 20;
/// Largest input to `SE_CONFIGURE` and the job actions: two paths, or a job id, fit well inside.
const MAX_JOB_INPUT_BYTES: usize = 16 << 10;
/// Largest input to `SE_RUN_REMOTE` (a command of up to 32 KiB, written as JSON) and
/// `SE_JOB_INPUT` (64 KiB of typed bytes in base64).
const MAX_RUN_INPUT_BYTES: usize = 96 << 10;
const DEFAULT_CLONE_DEPTH: u32 = 50;
/// Room held for `SE_CLONE_START`'s answer, `{"clone":n}`: at most 30 bytes.
const CLONE_OUTPUT_BYTES: usize = 32;
/// libgit2's limits on connecting to a server and on any one read or write after that. A
/// clone past either fails as `network`, which also ends a cancelled clone stuck on a server
/// that stopped answering (cancel is seen only between progress reports).
const CLONE_CONNECT_TIMEOUT_MS: i32 = 15_000;
const CLONE_IO_TIMEOUT_MS: i32 = 30_000;

const OPEN_PROJECT: u32 = 1;
const CLOSE_PROJECT: u32 = 2;
const RELEASE: u32 = 3;
const OPEN_FILE: u32 = 4;
const CLOSE_FILE: u32 = 5;
const INFO: u32 = 6;
const LINES: u32 = 7;
const EDIT: u32 = 8;
const UNDO: u32 = 9;
const REDO: u32 = 10;
const SAVE: u32 = 11;
const LIST_DIR: u32 = 12;
const RESCAN: u32 = 13;
const CREATE: u32 = 14;
const RENAME: u32 = 15;
const DELETE: u32 = 16;
const SEARCH: u32 = 17;
const SEARCH_CANCEL: u32 = 18;
const REPLACE_ALL: u32 = 19;
const BRACKET: u32 = 20;
const FOLDS: u32 = 21;
const EXPAND_SELECTION: u32 = 22;
const CLONE_START: u32 = 23;
const CLONE_POLL: u32 = 24;
const CLONE_CANCEL: u32 = 25;
const COMMAND: u32 = 26;
const FIND: u32 = 27;
const FIND_FILES: u32 = 28;
const SEARCH_START: u32 = 29;
const SEARCH_POLL: u32 = 30;
const SEARCH_STOP: u32 = 31;
const SAVE_COPY: u32 = 32;
const TEXT_DIFF: u32 = 40;
const CLASSIFY_COMMAND: u32 = 41;
const CONFIGURE: u32 = 90;
const JOB_WAIT: u32 = 91;
const JOB_CANCEL: u32 = 92;
const JOB_INPUT: u32 = 93;
const JOB_RESIZE: u32 = 94;
const GIT_STATUS: u32 = 95;
const GIT_DIFF: u32 = 96;
const GIT_STAGE: u32 = 97;
const GIT_UNSTAGE: u32 = 98;
const GIT_COMMIT: u32 = 99;
const GIT_BRANCHES: u32 = 100;
const GIT_BRANCH_CREATE: u32 = 101;
const GIT_CHECKOUT: u32 = 102;
const GIT_STASH: u32 = 103;
const GIT_LOG: u32 = 104;
const GIT_REMOTES: u32 = 105;
const GIT_FETCH: u32 = 106;
const GIT_PULL: u32 = 107;
const GIT_PUSH: u32 = 108;
const GIT_CONFLICTS: u32 = 109;
const GIT_RESOLVE: u32 = 110;
const GIT_ABORT_MERGE: u32 = 111;
const SSH_PUBLIC_KEY: u32 = 112;
const SSH_TRUST: u32 = 113;
const SSH_FORGET: u32 = 114;
const SSH_TEST: u32 = 115;
const SYNC: u32 = 116;
const RUN_REMOTE: u32 = 117;
const RUN_SUGGEST: u32 = 118;
const GIT_OUTGOING: u32 = 119;
const GIT_DISCARD_MERGE: u32 = 120;
const GIT_INIT: u32 = 122;
const SSH_RUN: u32 = 121;

/// Search jobs one project keeps, running or waiting to be polled to their end.
const MAX_SEARCH_JOBS: usize = 4;
/// Matches one `SE_SEARCH_POLL` hands over, by default and at most.
const DEFAULT_POLL_MATCHES: usize = 500;
const MAX_POLL_MATCHES: usize = 2000;

const OK: u32 = 0;
const INVALID: u32 = 1;
const HANDLE: u32 = 2;
const STALE: u32 = 3;
const LIMIT: u32 = 4;
const IO: u32 = 5;
const DISK_CHANGED: u32 = 6;
const PANIC: u32 = 7;

#[repr(C)]
pub struct SeResult {
    pub status: u32,
    pub reserved: u32,
    pub project: u64,
    pub revision: u64,
    pub buffer: u64,
    pub data: *const u8,
    pub len: usize,
}
impl SeResult {
    fn status(status: u32) -> Self {
        Self {
            status,
            reserved: 0,
            project: 0,
            revision: 0,
            buffer: 0,
            data: std::ptr::null(),
            len: 0,
        }
    }
}

/// A failed call: its status, its stable code and the text returned with it. The host gets
/// `{"code":code,"message":text}`, and `"detail"` when the engine gave one.
struct Failure {
    status: u32,
    code: Code,
    message: String,
    detail: Option<Value>,
    /// For `SE_STALE`: the buffer's revision now, as the result's `revision`.
    revision: Option<u64>,
}
impl Failure {
    /// With the code that stands for `status` alone; `with` names a finer one.
    fn new(status: u32, message: impl Into<String>) -> Self {
        let code = match status {
            HANDLE => Code::NoBuffer,
            STALE => Code::Stale,
            LIMIT => Code::Limit,
            IO => Code::Io,
            DISK_CHANGED => Code::DiskChanged,
            PANIC => Code::Internal,
            _ => Code::Invalid,
        };
        Self {
            status,
            code,
            message: message.into(),
            detail: None,
            revision: None,
        }
    }
    fn with(mut self, code: Code) -> Self {
        self.code = code;
        self
    }
    fn bytes(&self) -> Vec<u8> {
        let mut body = json!({"code": self.code, "message": self.message});
        if let Some(detail) = &self.detail {
            body["detail"] = detail.clone();
        }
        serde_json::to_vec(&body).unwrap_or_else(|_| self.message.clone().into_bytes())
    }
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let status = match error {
            Error::Invalid(_) | Error::Refused { .. } | Error::Detailed { .. } => INVALID,
            Error::Stale { .. } => STALE,
            Error::Limit(_) => LIMIT,
            Error::Io(_) => IO,
            Error::DiskChanged => DISK_CHANGED,
            Error::Panic => PANIC,
        };
        let detail = error.detail().cloned();
        let mut failure = Self::new(status, error.to_string()).with(error.code());
        failure.detail = detail;
        failure
    }
}

/// One open project. Buffer ids handed to the host are the bridge's own, unique in the process,
/// so an id from one project is never valid in another.
struct Open {
    workspace: Workspace,
    /// Host buffer id → engine buffer id.
    buffers: BTreeMap<u64, u64>,
    /// Host buffer id → the turn its saves take. A save holds it from before it reads the
    /// buffer until it has recorded the write, without the workspace lock in between, so two
    /// saves of one buffer run one after the other and the later one writes the later text.
    /// Lock order: a turn, then the workspace; never the reverse.
    saves: BTreeMap<u64, Arc<Mutex<()>>>,
}

/// A running search: the host's token for it (the call's `revision`, 0 for none) and its flag.
struct Running {
    token: u64,
    flag: Arc<AtomicBool>,
}

struct Project {
    open: Arc<Mutex<Open>>,
    /// The project's root, for the calls that need nothing else (`SE_SEARCH`, `SE_FIND_FILES`,
    /// `SE_LIST_DIR`): they run without the workspace lock, so a long call cannot hold them up.
    root: ProjectSearch,
    /// The folder `SE_SAVE_COPY` writes to, if the host named one at `SE_OPEN_PROJECT`.
    recovery: Option<PathBuf>,
    /// The searches running now, by the bridge's own key.
    searches: BTreeMap<u64, Running>,
    next_search: u64,
    /// Search jobs (`SE_SEARCH_START`) by id. Each has its own lock, so a poll converts its
    /// batch without the registry. Dropping one cancels it, so closing the project (which
    /// drops this) stops them all.
    jobs: BTreeMap<u64, Arc<Mutex<SearchRun>>>,
    /// Its language servers' hub (shared with the workspace), reached without the workspace
    /// lock (`lsp.rs`).
    lsp: lsp::ProjectLsp,
}

/// A search job with what turns its matches into JSON.
struct SearchRun {
    job: SearchJob,
    previews: Previews,
    /// A poll's answer (and whether it was the last) that could not be returned for lack of
    /// output room: the next poll returns it, so no match is lost.
    unsent: Option<(Vec<u8>, bool)>,
}

impl Project {
    /// Stops the running searches started with `token`, or every one for 0.
    fn cancel_searches(&self, token: u64) {
        for search in self.searches.values() {
            if token == 0 || search.token == token {
                search.flag.store(true, Ordering::Relaxed);
            }
        }
    }
}

struct Registry {
    next: u64,
    projects: BTreeMap<u64, Project>,
    /// Clone jobs by id; ids grow, so the first finished one is the oldest.
    clones: BTreeMap<u64, CloneJob>,
    /// Jobs (`SE_JOB_*`) by id, oldest first.
    jobs: BTreeMap<u64, Arc<jobs::Job>>,
    buffers: BTreeMap<u64, Box<[u8]>>,
    /// Output slots promised to calls that are running without the registry lock.
    reserved: usize,
    /// Output bytes promised the same way (`SE_CLONE_START` and a waiting `SE_JOB_WAIT`).
    reserved_bytes: usize,
    bytes: usize,
}
impl Registry {
    fn new() -> Self {
        Self {
            next: 1,
            projects: BTreeMap::new(),
            clones: BTreeMap::new(),
            jobs: BTreeMap::new(),
            buffers: BTreeMap::new(),
            reserved: 0,
            reserved_bytes: 0,
            bytes: 0,
        }
    }
    fn id(&mut self) -> Result<u64, u32> {
        let id = self.next;
        self.next = id.checked_add(1).ok_or(LIMIT)?;
        Ok(id)
    }
    fn buffer(&mut self, bytes: Vec<u8>, mut result: SeResult) -> SeResult {
        if bytes.is_empty() {
            return result;
        }
        if self.buffers.len() >= MAX_BUFFERS
            || bytes.len() > MAX_BUFFER_BYTES - self.bytes - self.reserved_bytes
        {
            return SeResult::status(LIMIT);
        }
        let id = match self.id() {
            Ok(id) => id,
            Err(code) => return SeResult::status(code),
        };
        let bytes = bytes.into_boxed_slice();
        result.buffer = id;
        result.data = bytes.as_ptr();
        result.len = bytes.len();
        self.bytes += bytes.len();
        self.buffers.insert(id, bytes);
        result
    }
    /// Whether an answer of `len` bytes can be kept now.
    fn has_room(&self, len: usize) -> bool {
        self.buffers.len() < MAX_BUFFERS
            && len <= MAX_BUFFER_BYTES - self.bytes - self.reserved_bytes
    }
    fn finish(&mut self, result: Result<Vec<u8>, Failure>, mut r: SeResult) -> SeResult {
        match result {
            Ok(bytes) => self.buffer(bytes, r),
            Err(failure) => {
                r.status = failure.status;
                self.buffer(failure.bytes(), r)
            }
        }
    }
    fn release(&mut self, id: u64) -> SeResult {
        match self.buffers.remove(&id) {
            Some(bytes) => {
                self.bytes -= bytes.len();
                SeResult::status(OK)
            }
            None => SeResult::status(HANDLE),
        }
    }
    fn close(&mut self, id: u64) -> SeResult {
        match self.projects.remove(&id) {
            Some(project) => {
                project.cancel_searches(0);
                // A language-server plan, start or peek under way stops, and its servers are
                // told to stop now (final review M2: a wait or git call in flight can keep the
                // hub alive past this; dropping the last handle then closes the wires).
                project.lsp.cancel.cancel();
                project.lsp.hub.stop_all();
                jobs::cancel_project(self, id);
                SeResult::status(OK)
            }
            None => SeResult::status(HANDLE),
        }
    }
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

/// The registry. After an unexpected panic only release and close may use poisoned state.
fn registry(allow_poisoned: bool) -> Option<MutexGuard<'static, Registry>> {
    match REGISTRY.get_or_init(|| Mutex::new(Registry::new())).lock() {
        Ok(registry) => Some(registry),
        Err(poisoned) if allow_poisoned => Some(poisoned.into_inner()),
        Err(_) => None,
    }
}

fn parse<T: DeserializeOwned>(input: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(input)
        .map_err(|e| Failure::new(INVALID, format!("invalid: {e}")).with(Code::BadRequest))
}

fn to_bytes(value: Value) -> Result<Vec<u8>, Failure> {
    serde_json::to_vec(&value).map_err(|e| Failure::new(INVALID, e.to_string()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenProjectRequest {
    root: PathBuf,
    trash: PathBuf,
    /// The one folder `SE_SAVE_COPY` may write to for this project. It need not exist yet.
    #[serde(default)]
    recovery: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathRequest {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BufferRequest {
    buffer: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct LinesRequest {
    buffer: u64,
    first: u32,
    count: u32,
    /// Lines longer than this many UTF-16 columns come back cut, with their full `length`.
    #[serde(default)]
    max_cols: Option<u32>,
    /// The parse work this call may do, in milliseconds (default `PARSE_SLICE`).
    #[serde(default)]
    budget_ms: Option<u32>,
}

/// The largest `budgetMs`: the engine gives a parse up after this much work anyway.
const MAX_LINES_BUDGET_MS: u32 = 2000;

/// The most lines one `SE_LINES` returns (more is `SE_LIMIT`): hosts page through a file.
const MAX_LINES_PER_CALL: u32 = 2000;

#[derive(Serialize)]
struct LinesAnswer<'a> {
    lines: Vec<LineAnswer>,
    /// In every answer (about 700 bytes), so a host that dropped one keeps its highlighting.
    scopes: &'a [&'a str],
    /// `false` while the buffer's parse is under way: the lines are plain; ask again.
    styled: bool,
}

#[derive(Serialize)]
struct LineAnswer {
    text: String,
    spans: Vec<[u32; 3]>,
    /// The line's whole length in UTF-16 columns, when `text` was cut at `maxCols`.
    #[serde(skip_serializing_if = "Option::is_none")]
    length: Option<u32>,
    /// `false` on a line whose spans are still to come (see `LinesAnswer::styled`).
    #[serde(skip_serializing_if = "Option::is_none")]
    styled: Option<bool>,
}

/// `text` cut to at most `max` UTF-16 columns, never inside a character, and its spans clipped
/// to the cut, with the whole length when it was cut.
fn cut_line(
    text: String,
    spans: &[senko_code_engine::syntax::Span],
    max: Option<u32>,
) -> LineAnswer {
    let spans_of = |end: u32| -> Vec<[u32; 3]> {
        spans
            .iter()
            .filter(|s| s.start < end)
            .map(|s| [s.start, s.end.min(end), u32::from(s.scope)])
            .collect()
    };
    let Some(max) = max else {
        return LineAnswer {
            spans: spans_of(u32::MAX),
            text,
            length: None,
            styled: None,
        };
    };
    // Cheap first test: a line of at most `max` bytes has at most `max` columns.
    if text.len() <= max as usize {
        return LineAnswer {
            spans: spans_of(u32::MAX),
            text,
            length: None,
            styled: None,
        };
    }
    let mut cols = 0u32;
    let mut cut = None;
    for (i, c) in text.char_indices() {
        let w = c.len_utf16() as u32;
        if cut.is_none() && cols + w > max {
            cut = Some((i, cols));
        }
        cols += w;
    }
    match cut {
        None => LineAnswer {
            spans: spans_of(u32::MAX),
            text,
            length: None,
            styled: None,
        },
        Some((byte, at)) => LineAnswer {
            spans: spans_of(at),
            text: text[..byte].to_string(),
            length: Some(cols),
            styled: None,
        },
    }
}

#[derive(Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
struct PosJson {
    line: u32,
    col: u32,
}
impl From<PosJson> for Pos {
    fn from(p: PosJson) -> Self {
        Pos {
            line: p.line,
            col: p.col,
        }
    }
}
fn pos_json(p: Pos) -> Value {
    json!({"line": p.line, "col": p.col})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditJson {
    start: PosJson,
    end: PosJson,
    text: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum OriginJson {
    #[default]
    User,
    Senko,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditRequest {
    buffer: u64,
    edits: Vec<EditJson>,
    #[serde(default)]
    origin: OriginJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    buffer: u64,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RescanRequest {
    dirs: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    path: String,
    #[serde(default)]
    dir: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameRequest {
    from: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct QueryJson {
    pattern: String,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    case_sensitive: bool,
    #[serde(default)]
    whole_word: bool,
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
}
impl From<QueryJson> for Query {
    fn from(q: QueryJson) -> Self {
        Query {
            pattern: q.pattern,
            regex: q.regex,
            case_sensitive: q.case_sensitive,
            whole_word: q.whole_word,
            include: q.include,
            exclude: q.exclude,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct SearchRequest {
    query: QueryJson,
    /// When given, each match also carries what a replace by it would put there.
    #[serde(default)]
    replacement: Option<String>,
    /// Stop after this many matches (1 to 10 000; default 10 000), reported as truncated.
    #[serde(default)]
    max_matches: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplaceRequest {
    query: QueryJson,
    replacement: String,
    files: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BracketRequest {
    buffer: u64,
    at: PosJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectionRequest {
    buffer: u64,
    start: PosJson,
    end: PosJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindFilesRequest {
    query: String,
    limit: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindRequest {
    buffer: u64,
    query: QueryJson,
    /// As for `SearchRequest`.
    #[serde(default)]
    replacement: Option<String>,
}

fn info_json(buffer: u64, info: &BufferInfo) -> Value {
    let (kind, reason) = match &info.kind {
        FileKind::Text => ("text", None),
        FileKind::ReadOnly { reason } => ("readOnly", Some(*reason)),
        FileKind::Binary => ("binary", None),
    };
    let mut value = json!({
        "buffer": buffer,
        "path": info.path,
        "revision": info.revision,
        "kind": kind,
        "lineCount": info.line_count,
        "lineEnding": if info.line_ending == "\r\n" { "crlf" } else { "lf" },
        "dirty": info.dirty,
        "language": info.language.name(),
    });
    if let Some(reason) = reason {
        value["reason"] = json!(reason.text());
        value["readOnlyReason"] = json!(reason);
    }
    value
}

impl Open {
    fn engine_id(&self, buffer: u64) -> Result<u64, Failure> {
        self.buffers
            .get(&buffer)
            .copied()
            .ok_or_else(|| Failure::new(HANDLE, format!("no buffer {buffer}")))
    }

    fn host_id(&self, engine: u64) -> Option<u64> {
        self.buffers
            .iter()
            .find(|(_, e)| **e == engine)
            .map(|(host, _)| *host)
    }

    /// The answer to `SE_OPEN_FILE` for an engine buffer: its Info under the host's id for it,
    /// a new one for a newly opened file.
    fn opened(&mut self, info: BufferInfo, revision: &mut u64) -> Result<Vec<u8>, Failure> {
        *revision = info.revision;
        let host = match self.host_id(info.id) {
            Some(host) => host,
            None => {
                // Lock order: a workspace, then the registry; never the reverse.
                let host = match registry(false).map_or(Err(PANIC), |mut r| r.id()) {
                    Ok(host) => host,
                    Err(code) => {
                        let _ = self.workspace.close_file(info.id);
                        return Err(Failure::new(code, "no buffer id available"));
                    }
                };
                self.buffers.insert(host, info.id);
                host
            }
        };
        to_bytes(info_json(host, &info))
    }

    /// The current revision of an engine buffer (0 if it is gone).
    fn revision_of(&self, engine: u64) -> u64 {
        self.workspace.info(engine).map_or(0, |info| info.revision)
    }

    /// Runs one project action. `revision` is set to the named buffer's revision afterwards.
    fn run(
        &mut self,
        action: u32,
        expected: u64,
        input: &[u8],
        revision: &mut u64,
    ) -> Result<Vec<u8>, Failure> {
        let mut named = None;
        let result = self.dispatch(action, expected, input, &mut named);
        if let Some(engine) = named
            && let Ok(info) = self.workspace.info(engine)
        {
            *revision = info.revision;
        }
        result
    }

    fn dispatch(
        &mut self,
        action: u32,
        expected: u64,
        input: &[u8],
        named: &mut Option<u64>,
    ) -> Result<Vec<u8>, Failure> {
        match action {
            CLOSE_FILE => {
                let request: BufferRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                self.buffers.remove(&request.buffer);
                self.saves.remove(&request.buffer);
                self.workspace.close_file(engine)?;
                Ok(Vec::new())
            }
            INFO => {
                let request: BufferRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                *named = Some(engine);
                to_bytes(info_json(request.buffer, &self.workspace.info(engine)?))
            }
            LINES => {
                let request: LinesRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                *named = Some(engine);
                if request.count > MAX_LINES_PER_CALL {
                    return Err(Failure::new(
                        LIMIT,
                        format!("limit: at most {MAX_LINES_PER_CALL} lines per call"),
                    ));
                }
                let slice = match request.budget_ms {
                    None => PARSE_SLICE,
                    Some(ms) if ms <= MAX_LINES_BUDGET_MS => Duration::from_millis(ms.into()),
                    Some(_) => {
                        return Err(Failure::new(
                            INVALID,
                            format!("invalid: budgetMs must be 0 to {MAX_LINES_BUDGET_MS}"),
                        )
                        .with(Code::BadRequest));
                    }
                };
                let styled = self.workspace.styled_lines_within(
                    engine,
                    request.first,
                    request.count,
                    Some(slice),
                )?;
                let pending = (!styled.styled).then_some(false);
                let answer = LinesAnswer {
                    lines: styled
                        .lines
                        .into_iter()
                        .map(|(text, spans)| LineAnswer {
                            styled: pending,
                            ..cut_line(text, &spans, request.max_cols)
                        })
                        .collect(),
                    scopes: SCOPES,
                    styled: styled.styled,
                };
                serde_json::to_vec(&answer).map_err(|e| Failure::new(INVALID, e.to_string()))
            }
            EDIT => {
                let request: EditRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                *named = Some(engine);
                let edits = request
                    .edits
                    .into_iter()
                    .map(|e| TextEdit {
                        start: e.start.into(),
                        end: e.end.into(),
                        text: e.text,
                    })
                    .collect();
                let origin = match request.origin {
                    OriginJson::User => Origin::User,
                    OriginJson::Senko => Origin::Senko,
                };
                let done = self
                    .workspace
                    .edit_reporting(engine, expected, edits, origin)?;
                serde_json::to_vec(&done).map_err(|e| Failure::new(INVALID, e.to_string()))
            }
            UNDO | REDO => {
                let request: BufferRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                *named = Some(engine);
                let done = if action == UNDO {
                    self.workspace.undo_reporting(engine, expected)?
                } else {
                    self.workspace.redo_reporting(engine, expected)?
                };
                serde_json::to_vec(&done).map_err(|e| Failure::new(INVALID, e.to_string()))
            }
            CREATE => {
                let request: CreateRequest = parse(input)?;
                self.workspace.create(&request.path, request.dir)?;
                Ok(Vec::new())
            }
            RENAME => {
                let request: RenameRequest = parse(input)?;
                self.workspace.rename(&request.from, &request.to)?;
                Ok(Vec::new())
            }
            DELETE => {
                let request: PathRequest = parse(input)?;
                let deleted = self.workspace.delete(&request.path);
                // The engine closes buffers at or under the deleted path; forget their ids.
                let closed: Vec<u64> = self
                    .buffers
                    .iter()
                    .filter(|(_, engine)| self.workspace.info(**engine).is_err())
                    .map(|(host, _)| *host)
                    .collect();
                for host in &closed {
                    self.buffers.remove(host);
                    self.saves.remove(host);
                }
                deleted?;
                to_bytes(json!({"closed": closed}))
            }
            REPLACE_ALL => {
                let request: ReplaceRequest = parse(input)?;
                let replaced = self.workspace.replace_all_reporting(
                    &request.query.into(),
                    &request.replacement,
                    &request.files,
                )?;
                let mut out = Vec::new();
                for file in replaced {
                    let mut entry = json!({"path": file.path, "revision": file.revision});
                    if file.revision != 0
                        && let Some(host) = self.buffers.iter().find_map(|(host, engine)| {
                            let info = self.workspace.info(*engine).ok()?;
                            (info.path == file.path).then_some(*host)
                        })
                    {
                        entry["buffer"] = json!(host);
                    }
                    if let Some(changed) = file.changed {
                        entry["changed"] = json!(changed);
                    }
                    out.push(entry);
                }
                to_bytes(Value::Array(out))
            }
            BRACKET => {
                let request: BracketRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                *named = Some(engine);
                let found = self.workspace.bracket_match(engine, request.at.into())?;
                to_bytes(json!({"match": found.map(pos_json)}))
            }
            FOLDS => {
                let request: BufferRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                *named = Some(engine);
                let folds = self.workspace.folds(engine)?;
                to_bytes(json!(
                    folds.into_iter().map(|(a, b)| [a, b]).collect::<Vec<_>>()
                ))
            }
            EXPAND_SELECTION => {
                let request: SelectionRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                *named = Some(engine);
                let (start, end) = self.workspace.expand_selection(
                    engine,
                    request.start.into(),
                    request.end.into(),
                )?;
                to_bytes(json!({"start": pos_json(start), "end": pos_json(end)}))
            }
            // The JSON `revision` is the one checked; the call's `revision` argument is not used.
            COMMAND => {
                let mut request: CommandRequest = parse(input)?;
                let engine = self.engine_id(request.buffer)?;
                *named = Some(engine);
                request.buffer = engine;
                let result = self.workspace.command(request, Origin::User)?;
                serde_json::to_vec(&result).map_err(|e| Failure::new(INVALID, e.to_string()))
            }
            _ => Err(Failure::new(INVALID, "unknown project action").with(Code::BadRequest)),
        }
    }
}

/// A project's workspace, for one short step. A panic while it was held poisoned it.
fn locked(open: &Mutex<Open>) -> Result<MutexGuard<'_, Open>, Failure> {
    open.lock().map_err(|_| Failure::from(Error::Panic))
}

/// `SE_OPEN_FILE` reads its file without the workspace this many times (see `open_file`).
const OPEN_TRIES: usize = 2;

/// `SE_OPEN_FILE`: the file is resolved and read with the workspace free; the workspace is
/// held only to look the path up and to take the loaded buffer in.
fn open_file(
    open: &Mutex<Open>,
    root: &ProjectSearch,
    input: &[u8],
    revision: &mut u64,
) -> Result<Vec<u8>, Failure> {
    let request: PathRequest = parse(input)?;
    let path = root.resolve(&request.path)?;
    {
        let mut open = locked(open)?;
        if let Some(info) = open.workspace.opened(&path)? {
            return open.opened(info, revision);
        }
    }
    // A file loaded while the engine wrote to the project (a rename, a delete, a replace on
    // disk) may be out of date: it is loaded again, the last time with the workspace held.
    for _ in 0..OPEN_TRIES {
        let generation = locked(open)?.workspace.scan_generation();
        let loaded = root.load_file(path.clone())?;
        let mut open = locked(open)?;
        if let Some(info) = open.workspace.adopt_at(generation, loaded)? {
            return open.opened(info, revision);
        }
    }
    let mut open = locked(open)?;
    let info = open.workspace.open_file(&request.path)?;
    open.opened(info, revision)
}

/// `SE_SAVE`: the text is taken, the file is written with the workspace free, and the write
/// is recorded. Saves of one buffer take turns (see `Open::saves`).
fn save(open: &Mutex<Open>, input: &[u8], revision: &mut u64) -> Result<Vec<u8>, Failure> {
    let request: SaveRequest = parse(input)?;
    let turn = {
        let mut open = locked(open)?;
        let engine = open.engine_id(request.buffer)?;
        *revision = open.revision_of(engine);
        open.saves.entry(request.buffer).or_default().clone()
    };
    senko_code_engine::hooks::__at("save-turn");
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    let ticket = {
        let mut open = locked(open)?;
        let engine = open.engine_id(request.buffer)?;
        *revision = open.revision_of(engine);
        open.workspace.save_begin(engine, request.force)?
    };
    let written = ticket.write();
    let mut open = locked(open)?;
    if let Ok(engine) = open.engine_id(request.buffer) {
        *revision = open.revision_of(engine);
    }
    let saved = open.workspace.save_end(ticket, written?)?;
    *revision = saved.revision;
    to_bytes(json!({
        "savedRevision": saved.saved_revision,
        "revision": saved.revision,
        "dirty": saved.dirty,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveCopyRequest {
    buffer: u64,
    path: PathBuf,
}

/// `SE_SAVE_COPY`: the buffer's text is taken under the workspace lock and written with the
/// lock free to the host's path, which must be a file directly in the project's `recovery`
/// folder. `roots` are the roots of every open project, none of which the folder may be in. `revision` is the revision that was written.
fn save_copy(
    open: &Mutex<Open>,
    recovery: Option<&PathBuf>,
    roots: &[PathBuf],
    input: &[u8],
    revision: &mut u64,
) -> Result<Vec<u8>, Failure> {
    // A parse error could repeat a path outside the project: it names the shape only.
    let request: SaveCopyRequest = serde_json::from_slice(input).map_err(|_| {
        Failure::new(
            INVALID,
            r#"invalid: expected {"buffer":n,"path":absolute file}"#,
        )
        .with(Code::BadRequest)
    })?;
    let snapshot = {
        let open = locked(open)?;
        let engine = open.engine_id(request.buffer)?;
        *revision = open.revision_of(engine);
        open.workspace.snapshot(engine)?
    };
    *revision = snapshot.revision();
    let Some(recovery) = recovery else {
        return Err(Failure::new(
            INVALID,
            "invalid: the project was opened without a recovery folder",
        )
        .with(Code::BadPath));
    };
    snapshot.write_copy(&request.path, recovery, roots)?;
    Ok(Vec::new())
}

/// A rescan reads its folders without the workspace this many times; if the project was
/// written to during each of them, the next read holds the workspace, which cannot be
/// overtaken.
const RESCAN_TRIES: usize = 3;

/// `SE_RESCAN`: the folders are read with the workspace free and compared with the record
/// under it. Listings read before one of the engine's own writes are thrown away and read
/// again, so that write is not reported as a change from outside.
fn rescan(open: &Mutex<Open>, root: &ProjectSearch, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let request: RescanRequest = parse(input)?;
    let mut changes = None;
    for _ in 0..RESCAN_TRIES {
        let generation = locked(open)?.workspace.scan_generation();
        let scan = root.scan(&request.dirs)?;
        changes = locked(open)?.workspace.apply_scan(generation, scan);
        if changes.is_some() {
            break;
        }
    }
    let changes = match changes {
        Some(changes) => changes,
        None => locked(open)?.workspace.rescan(&request.dirs)?,
    };
    let changes: Vec<Value> = changes
        .into_iter()
        .map(|c| {
            let (kind, path) = match c {
                Change::Created(p) => ("created", p),
                Change::Modified(p) => ("modified", p),
                Change::Deleted(p) => ("deleted", p),
            };
            json!({"kind": kind, "path": path})
        })
        .collect();
    to_bytes(Value::Array(changes))
}

/// `SE_FIND`: the buffer's text is taken under the workspace lock (a rope shares its storage,
/// so nothing is copied) and searched with the lock free. `revision` is the revision the
/// matches are for.
fn find(open: &Mutex<Open>, input: &[u8], revision: &mut u64) -> Result<Vec<u8>, Failure> {
    let request: FindRequest = parse(input)?;
    let snapshot = {
        let open = locked(open)?;
        let engine = open.engine_id(request.buffer)?;
        *revision = open.revision_of(engine);
        open.workspace.snapshot(engine)?
    };
    let query: Query = request.query.into();
    let (matches, truncated): (Vec<Value>, bool) = match &request.replacement {
        None => {
            let (found, truncated) = snapshot.find(&query)?;
            let found = found
                .into_iter()
                .map(|(start, end)| json!({"start": pos_json(start), "end": pos_json(end)}));
            (found.collect(), truncated)
        }
        Some(replacement) => {
            let (found, truncated) = snapshot.find_replacing(&query, replacement)?;
            let found = found.into_iter().map(|(start, end, text)| {
                json!({"start": pos_json(start), "end": pos_json(end), "replacement": text})
            });
            (found.collect(), truncated)
        }
    };
    to_bytes(json!({"matches": matches, "truncated": truncated}))
}

fn open_project(input: &[u8]) -> SeResult {
    let reject = |failure: Failure| match registry(false) {
        Some(mut registry) => registry.finish(Err(failure), SeResult::status(OK)),
        None => SeResult::status(PANIC),
    };
    match registry(false) {
        Some(registry) if registry.projects.len() >= MAX_PROJECTS => {
            return SeResult::status(LIMIT);
        }
        Some(_) => {}
        None => return SeResult::status(PANIC),
    }
    let request: OpenProjectRequest = match parse(input) {
        Ok(request) => request,
        Err(failure) => return reject(failure),
    };
    let relative = request.recovery.as_ref().is_some_and(|r| !r.is_absolute());
    if !request.root.is_absolute() || !request.trash.is_absolute() || relative {
        return reject(
            Failure::new(
                INVALID,
                "project, trash and recovery paths must be absolute",
            )
            .with(Code::BadProject),
        );
    }
    let recovery = request.recovery;
    let mut workspace = match Workspace::open(request.root, request.trash) {
        Ok(workspace) => workspace,
        Err(error) => return reject(error.into()),
    };
    // No call parses for longer than a slice: folds, brackets and selection growth answer
    // without the tree while it is being built (`SE_LINES` reports when it is ready).
    workspace.set_parse_slice(Some(PARSE_SLICE));
    let root = workspace.project_search();
    let hub = workspace.hub();
    // Checked again, by folder identity, at every copy (the folder may not exist yet).
    if let Some(recovery) = &recovery {
        let resolved = recovery.canonicalize();
        if resolved
            .as_ref()
            .unwrap_or(recovery)
            .starts_with(root.root())
        {
            return reject(
                Failure::new(INVALID, "recovery folder is inside the project")
                    .with(Code::BadProject),
            );
        }
    }
    let Some(mut registry) = self::registry(false) else {
        return SeResult::status(PANIC);
    };
    if registry.projects.len() >= MAX_PROJECTS {
        return SeResult::status(LIMIT);
    }
    let id = match registry.id() {
        Ok(id) => id,
        Err(code) => return SeResult::status(code),
    };
    let open = Open {
        workspace,
        buffers: BTreeMap::new(),
        saves: BTreeMap::new(),
    };
    registry.projects.insert(
        id,
        Project {
            open: Arc::new(Mutex::new(open)),
            root,
            recovery,
            searches: BTreeMap::new(),
            next_search: 0,
            jobs: BTreeMap::new(),
            lsp: lsp::ProjectLsp::new(hub),
        },
    );
    let mut r = SeResult::status(OK);
    r.project = id;
    r
}

/// Turns matches into JSON, each with its replacement preview when the request has a
/// replacement. One answer (for a job: all its polls together) carries at most
/// `MAX_PREVIEW_REPLACEMENT_BYTES` of replacement text; later matches have null.
struct Previews {
    replacer: Option<Replacer>,
    budget: usize,
    /// One line's replacements, kept while its matches follow one another.
    line_hits: Option<((String, u32), LineHits)>,
}

impl Previews {
    /// `Limit` for a replacement that is too long; `Invalid` for a bad pattern.
    fn new(query: &Query, replacement: Option<&str>) -> Result<Self, Failure> {
        let replacer = match replacement {
            Some(text) => Some(Replacer::new(query, text)?),
            None => None,
        };
        Ok(Self {
            replacer,
            budget: MAX_PREVIEW_REPLACEMENT_BYTES,
            line_hits: None,
        })
    }

    fn json(&mut self, m: Match) -> Value {
        let mut value = json!({
            "path": m.path,
            "line": m.line,
            "start": m.start,
            "end": m.end,
            "preview": m.preview,
        });
        if let Some(replacer) = &self.replacer {
            let key = (m.path.clone(), m.line);
            if self.line_hits.as_ref().is_none_or(|(k, _)| *k != key) {
                let hits = replacer.line_within(&m.preview, &mut self.budget);
                self.line_hits = Some((key, hits));
            }
            // A match past the preview's first 1 KiB has none.
            let text = self.line_hits.as_ref().and_then(|(_, hits)| {
                hits.iter()
                    .find(|h| h.0 == m.start && h.1 == m.end)
                    .and_then(|h| h.2.clone())
            });
            value["replacement"] = json!(text);
        }
        value
    }
}

/// `SE_SEARCH`: registered (so a cancel or close reaches it) before it takes anything, then run
/// on the project's own `ProjectSearch` with no lock held.
fn search(search: &ProjectSearch, input: &[u8], cancel: &AtomicBool) -> Result<Vec<u8>, Failure> {
    let request: SearchRequest = parse(input)?;
    let query: Query = request.query.into();
    let mut previews = Previews::new(&query, request.replacement.as_deref())?;
    let max = request.max_matches.unwrap_or(MAX_SEARCH_MATCHES);
    let (matches, truncated, skipped) = search.search_counted(&query, cancel, max)?;
    let matches: Vec<Value> = matches.into_iter().map(|m| previews.json(m)).collect();
    to_bytes(json!({"matches": matches, "truncated": truncated, "skipped": skipped}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchPollRequest {
    search: u64,
    /// The most matches to hand over (1 to 2000, default 500).
    #[serde(default)]
    max: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchStopRequest {
    search: u64,
}

fn no_search(id: u64) -> Failure {
    Failure::new(HANDLE, format!("no search {id}")).with(Code::NoSearch)
}

/// Makes room for one more job of a project: with `MAX_SEARCH_JOBS` kept, the oldest one whose
/// search has ended is forgotten (ids grow, so the first found is the oldest). `false` when
/// every kept job is still searching.
fn room_for_job(jobs: &mut BTreeMap<u64, Arc<Mutex<SearchRun>>>) -> bool {
    if jobs.len() < MAX_SEARCH_JOBS {
        return true;
    }
    let ended = jobs
        .iter()
        .find(|(_, run)| {
            // A job being polled right now is in use: not that one.
            run.try_lock().is_ok_and(|run| run.job.finished())
        })
        .map(|(id, _)| *id);
    match ended {
        Some(id) => {
            jobs.remove(&id);
            true
        }
        None => false,
    }
}

/// `SE_SEARCH_START`: the query is checked and the search started on the engine's thread with
/// no lock held; the job is then kept under a new id. A project closed meanwhile, or one with
/// no room left, drops the job, which cancels it.
/// Whether `room_for_job` would find room, without forgetting anything.
fn has_room_for_job(jobs: &BTreeMap<u64, Arc<Mutex<SearchRun>>>) -> bool {
    jobs.len() < MAX_SEARCH_JOBS
        || jobs
            .values()
            .any(|run| run.try_lock().is_ok_and(|run| run.job.finished()))
}

fn search_start(id: u64, input: &[u8]) -> SeResult {
    let root = {
        let Some(mut registry) = registry(false) else {
            return SeResult::status(PANIC);
        };
        if registry.buffers.len() + registry.reserved >= MAX_BUFFERS {
            return SeResult::status(LIMIT);
        }
        let Some(project) = registry.projects.get_mut(&id) else {
            return SeResult::status(HANDLE);
        };
        // Nothing is forgotten until the request has passed its checks and started.
        if !has_room_for_job(&project.jobs) {
            let full = Failure::new(LIMIT, "limit: too many searches of this project");
            return registry.finish(Err(full), SeResult::status(OK));
        }
        let root = project.root.clone();
        registry.reserved += 1;
        root
    };
    let started = catch_unwind(AssertUnwindSafe(|| {
        let request: SearchRequest = parse(input)?;
        let query: Query = request.query.into();
        let previews = Previews::new(&query, request.replacement.as_deref())?;
        let max = request.max_matches.unwrap_or(MAX_SEARCH_MATCHES);
        let job = SearchJob::start(root, &query, max)?;
        Ok(SearchRun {
            job,
            previews,
            unsent: None,
        })
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.reserved -= 1;
    let mut r = SeResult::status(OK);
    r.project = id;
    // Closed while the search started: as for any call on a project that is gone (dropping
    // the job stops it).
    if started.is_ok() && !registry.projects.contains_key(&id) {
        return SeResult::status(HANDLE);
    }
    let kept = started.and_then(|run| {
        let job = registry
            .id()
            .map_err(|code| Failure::new(code, "no search id available"))?;
        let Some(project) = registry.projects.get_mut(&id) else {
            return Err(Failure::from(Error::Panic));
        };
        if !room_for_job(&mut project.jobs) {
            return Err(Failure::new(
                LIMIT,
                "limit: too many searches of this project",
            ));
        }
        project.jobs.insert(job, Arc::new(Mutex::new(run)));
        Ok(job)
    });
    match kept {
        Ok(job) => {
            let answered = registry.finish(to_bytes(json!({"search": job})), r);
            if answered.status != OK
                && let Some(project) = registry.projects.get_mut(&id)
            {
                // The host never learned the id: stop the search.
                project.jobs.remove(&job);
            }
            answered
        }
        Err(failure) => registry.finish(Err(failure), r),
    }
}

/// `SE_SEARCH_POLL` and `SE_SEARCH_STOP`. A poll takes its batch and converts it under the
/// job's own lock, without the registry; the poll that hands over the last matches forgets
/// the job.
fn search_job_call(action: u32, id: u64, input: &[u8]) -> SeResult {
    let request = if action == SEARCH_POLL {
        parse::<SearchPollRequest>(input).map(|r| (r.search, r.max))
    } else {
        parse::<SearchStopRequest>(input).map(|r| (r.search, None))
    };
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    // A stop returns no bytes (unless its input is malformed), so it needs no output room.
    let stop = action == SEARCH_STOP && request.is_ok();
    if !stop && registry.buffers.len() + registry.reserved >= MAX_BUFFERS {
        return SeResult::status(LIMIT);
    }
    let mut r = SeResult::status(OK);
    r.project = id;
    let Some(project) = registry.projects.get_mut(&id) else {
        return SeResult::status(HANDLE);
    };
    let (job, max) = match request {
        Ok(request) => request,
        Err(failure) => return registry.finish(Err(failure), r),
    };
    if action == SEARCH_STOP {
        // Dropping the job cancels it. An unknown id is fine: the job ended and was
        // forgotten, and ids are never reused.
        project.jobs.remove(&job);
        return r;
    }
    let max = max.unwrap_or(DEFAULT_POLL_MATCHES);
    if !(1..=MAX_POLL_MATCHES).contains(&max) {
        let bad = Failure::new(
            INVALID,
            format!("invalid: max must be 1 to {MAX_POLL_MATCHES}"),
        )
        .with(Code::BadRequest);
        return registry.finish(Err(bad), r);
    }
    let Some(run) = project.jobs.get(&job).cloned() else {
        return registry.finish(Err(no_search(job)), r);
    };
    registry.reserved += 1;
    drop(registry);
    let mut done = false;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut run = run.lock().map_err(|_| Failure::from(Error::Panic))?;
        if let Some((bytes, last)) = run.unsent.take() {
            done = last;
            return Ok(bytes);
        }
        let batch = run.job.poll(max)?;
        done = batch.done;
        let matches: Vec<Value> = batch
            .matches
            .into_iter()
            .map(|m| run.previews.json(m))
            .collect();
        to_bytes(
            json!({"matches": matches, "done": batch.done, "truncated": batch.truncated,
            "skipped": batch.skipped}),
        )
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let Some(mut registry) = self::registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.reserved -= 1;
    if let Ok(bytes) = &result
        && !registry.has_room(bytes.len())
    {
        // No room for the answer: it is kept for the next poll instead of being lost.
        drop(registry);
        if let (Ok(bytes), Ok(mut run)) = (result, run.lock()) {
            run.unsent = Some((bytes, done));
        }
        let mut full = SeResult::status(LIMIT);
        full.project = id;
        return full;
    }
    let answered = registry.finish(result, r);
    // Forgotten once its last matches are with the host (or it failed for good); if they
    // could not be returned, it stays so the poll can be made again.
    let over = (done && answered.status == OK) || answered.status == PANIC;
    if over && let Some(project) = registry.projects.get_mut(&id) {
        project.jobs.remove(&job);
    }
    answered
}

/// `SE_FIND_FILES`: like `search`, the walk runs on the project's root without the workspace
/// lock, so the project keeps answering.
fn find_files(finder: &ProjectSearch, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let request: FindFilesRequest = parse(input)?;
    let hits: Vec<Value> = finder
        .find_files(&request.query, request.limit)?
        .into_iter()
        .map(|h| json!({"path": h.path, "score": h.score, "hits": h.hits}))
        .collect();
    to_bytes(Value::Array(hits))
}

/// `SE_LIST_DIR`: one folder, read through the root alone, without the workspace lock.
fn list_dir(root: &ProjectSearch, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let request: PathRequest = parse(input)?;
    let entries: Vec<Value> = root
        .list_dir(&request.path)?
        .into_iter()
        .map(|e| json!({"path": e.path, "dir": e.dir, "ignored": e.ignored}))
        .collect();
    to_bytes(Value::Array(entries))
}

fn project_call(action: u32, id: u64, expected: u64, input: &[u8]) -> SeResult {
    let (open, root, search_flag, roots, recovery) = {
        let Some(mut registry) = registry(false) else {
            return SeResult::status(PANIC);
        };
        // Reserve output room before any engine work, so no mutation runs whose answer
        // could not be returned.
        if registry.buffers.len() + registry.reserved >= MAX_BUFFERS {
            return SeResult::status(LIMIT);
        }
        let Some(project) = registry.projects.get_mut(&id) else {
            return SeResult::status(HANDLE);
        };
        // A search's `revision` argument is the host's token for it (see `SE_SEARCH_CANCEL`).
        let search_flag = (action == SEARCH).then(|| {
            let key = project.next_search;
            project.next_search = key.wrapping_add(1);
            let flag = Arc::new(AtomicBool::new(false));
            let running = Running {
                token: expected,
                flag: flag.clone(),
            };
            project.searches.insert(key, running);
            (key, flag)
        });
        let open = project.open.clone();
        let root = project.root.clone();
        let recovery = project.recovery.clone();
        // `SE_SAVE_COPY` may not write into any open project, this one or another.
        let roots: Vec<PathBuf> = if action == SAVE_COPY {
            let all = registry.projects.values();
            all.map(|p| p.root.root().to_path_buf()).collect()
        } else {
            Vec::new()
        };
        registry.reserved += 1;
        (open, root, search_flag, roots, recovery)
    };
    let mut revision = 0;
    // A panic while the workspace is locked poisons it: later calls on it return SE_PANIC.
    let result = catch_unwind(AssertUnwindSafe(|| match &search_flag {
        Some((_, flag)) => search(&root, input, flag),
        None if action == FIND_FILES => find_files(&root, input),
        None if action == LIST_DIR => list_dir(&root, input),
        // The slow part of these runs between two short holds of the workspace.
        None if action == OPEN_FILE => open_file(&open, &root, input, &mut revision),
        None if action == SAVE => save(&open, input, &mut revision),
        None if action == RESCAN => rescan(&open, &root, input),
        None if action == FIND => find(&open, input, &mut revision),
        None if action == SAVE_COPY => {
            save_copy(&open, recovery.as_ref(), &roots, input, &mut revision)
        }
        None => locked(&open).and_then(|mut open| open.run(action, expected, input, &mut revision)),
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.reserved -= 1;
    if let Some((token, _)) = search_flag
        && let Some(project) = registry.projects.get_mut(&id)
    {
        project.searches.remove(&token);
    }
    let mut r = SeResult::status(OK);
    r.project = id;
    r.revision = revision;
    registry.finish(result, r)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloneStartRequest {
    url: String,
    parent: PathBuf,
    name: String,
    #[serde(default = "default_clone_depth")]
    depth: u32,
    /// `"github"`: the clone may use the GitHub token (from the credential provider);
    /// `"ssh"`: an SSH URL, cloned with the device key and the pinned host keys.
    #[serde(default)]
    auth: Option<CloneAuth>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum CloneAuth {
    Github,
    Ssh,
}

fn default_clone_depth() -> u32 {
    DEFAULT_CLONE_DEPTH
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloneRequest {
    clone: u64,
}

/// The input may hold a URL with a password, so a parse error never repeats any of it.
fn parse_clone<T: DeserializeOwned>(input: &[u8], shape: &str) -> Result<T, Failure> {
    serde_json::from_slice(input).map_err(|_| {
        Failure::new(INVALID, format!("invalid: expected {shape}")).with(Code::BadRequest)
    })
}

fn clone_state(job: &CloneJob) -> Result<Vec<u8>, Failure> {
    serde_json::to_vec(&job.state()).map_err(|e| Failure::new(INVALID, e.to_string()))
}

/// libgit2's process-wide options, set once before the first clone or other git call reaches
/// libgit2 (they are not safe to change while one runs): no git config is read from outside
/// the repository, so a `url.*.insteadOf` in the app's `$HOME/.gitconfig` (or a system or XDG
/// file) cannot rewrite the URL the engine checked, and a status or commit reads only the
/// repository's own settings; network timeouts; and on Android the system's trusted roots,
/// which the vendored OpenSSL does not find by itself (every HTTPS clone failed as `tls`).
/// Verification stays on everywhere. Also registers the engine's SSH transport for `ssh://`
/// (libgit2 also gives it scp-like `user@host:path` URLs); it serves only the engine's own
/// fetch, push, pull and clone, so a URL libgit2 meets any other way connects nowhere. `false`
/// when a config path could not be emptied or the transport could not be registered: the
/// caller then refuses (SE_IO).
fn git_setup() -> bool {
    static ONCE: Once = Once::new();
    static ISOLATED: AtomicBool = AtomicBool::new(false);
    // SAFETY: every clone start passes here before `CloneJob::start`, and every git action
    // before it opens a repository; `Once` makes the first caller finish before any other goes
    // on, so no clone thread exists (and no other libgit2 call reads these globals) while they
    // change.
    ONCE.call_once(|| unsafe {
        let mut isolated = true;
        for level in [
            git2::ConfigLevel::System,
            git2::ConfigLevel::XDG,
            git2::ConfigLevel::Global,
            git2::ConfigLevel::ProgramData,
        ] {
            isolated &= git2::opts::set_search_path(level, "").is_ok();
        }
        // SAFETY (as above): no transport is being created while this runs, since every
        // network git operation passes here first.
        isolated &= git2::transport::register(SSH_SCHEME, ssh_transport).is_ok();
        ISOLATED.store(isolated, Ordering::SeqCst);
        let _ = git2::opts::set_server_connect_timeout_in_milliseconds(CLONE_CONNECT_TIMEOUT_MS);
        let _ = git2::opts::set_server_timeout_in_milliseconds(CLONE_IO_TIMEOUT_MS);
        #[cfg(target_os = "android")]
        load_android_roots();
    });
    ISOLATED.load(Ordering::SeqCst)
}

/// Android: adds each of the system's trusted roots to libgit2's OpenSSL certificate store,
/// parsed from memory (the vendored OpenSSL has no file access there). A block that does not
/// parse is skipped.
///
/// # Safety
/// Only from `git_setup`'s `Once`, after libgit2 is initialized (its `set_search_path`
/// calls do that) and before any clone runs.
#[cfg(target_os = "android")]
unsafe fn load_android_roots() {
    use senko_code_engine::clone::{ANDROID_CA_DIRS, ca_certificates};
    use std::ffi::c_int;
    use std::path::Path;
    let dirs: Vec<&Path> = ANDROID_CA_DIRS.iter().map(Path::new).collect();
    for pem in ca_certificates(&dirs) {
        let Ok(len) = c_int::try_from(pem.len()) else {
            continue;
        };
        // SAFETY: the BIO reads `pem` (alive for this iteration) and is freed before it ends;
        // the store takes its own reference to the certificate, so ours is freed after adding.
        unsafe {
            let bio = openssl_sys::BIO_new_mem_buf(pem.as_ptr().cast(), len);
            if bio.is_null() {
                continue;
            }
            let cert = openssl_sys::PEM_read_bio_X509(
                bio,
                std::ptr::null_mut(),
                None,
                std::ptr::null_mut(),
            );
            openssl_sys::BIO_free_all(bio);
            if cert.is_null() {
                continue;
            }
            libgit2_sys::git_libgit2_opts(libgit2_sys::GIT_OPT_ADD_SSL_X509_CERT as c_int, cert);
            openssl_sys::X509_free(cert);
        }
    }
}

/// `SE_CLONE_START`. Room for the answer (a slot and its bytes) is reserved before the engine
/// starts anything, so a clone that started always gets its id back to the host. Refusals
/// happen in the engine before any thread starts. Should storing the answer still fail, the job
/// is dropped, which cancels it, so no clone runs on under an id nobody knows.
fn clone_start(input: &[u8]) -> SeResult {
    {
        let Some(mut r) = registry(false) else {
            return SeResult::status(PANIC);
        };
        if r.buffers.len() + r.reserved >= MAX_BUFFERS
            || MAX_BUFFER_BYTES - r.bytes < r.reserved_bytes + CLONE_OUTPUT_BYTES
        {
            return SeResult::status(LIMIT);
        }
        r.reserved += 1;
        r.reserved_bytes += CLONE_OUTPUT_BYTES;
    }
    let started = catch_unwind(AssertUnwindSafe(|| {
        let request = parse_clone::<CloneStartRequest>(
            input,
            r#"{"url":https or SSH URL,"parent":absolute folder,"name":folder name,"depth":n,"auth":"github"|"ssh" (optional)}"#,
        )?;
        if !request.parent.is_absolute() {
            return Err(
                Failure::new(INVALID, "invalid: the parent folder must be absolute")
                    .with(Code::BadPath),
            );
        }
        if request.depth == 0 || request.depth > MAX_CLONE_DEPTH {
            return Err(Failure::new(
                INVALID,
                format!("invalid: depth must be 1 to {MAX_CLONE_DEPTH}"),
            )
            .with(Code::BadRequest));
        }
        // Without the isolation a git config outside the repository could rewrite the URL:
        // no clone runs then.
        if !git_setup() {
            return Err(Failure::new(IO, "io: the clone could not be set up"));
        }
        match request.auth {
            // Project 0: a clone belongs to no project.
            Some(CloneAuth::Github) => CloneJob::start_with_github(
                &request.url,
                request.parent,
                &request.name,
                request.depth,
                Arc::new(credentials::HostCredentials::new(0)),
            ),
            Some(CloneAuth::Ssh) => {
                let state = configured().map(|c| c.state_dir.clone()).ok_or_else(|| {
                    Failure::new(INVALID, "invalid: SE_CONFIGURE's stateDir is needed first")
                        .with(Code::NotConfigured)
                })?;
                CloneJob::start_with_ssh(
                    &request.url,
                    request.parent,
                    &request.name,
                    request.depth,
                    Arc::new(credentials::HostCredentials::new(0)),
                    state,
                )
            }
            None => CloneJob::start(&request.url, request.parent, &request.name, request.depth),
        }
        .map_err(Failure::from)
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.reserved -= 1;
    registry.reserved_bytes -= CLONE_OUTPUT_BYTES;
    let kept = started.and_then(|job| {
        if registry.clones.len() >= MAX_KEPT_CLONES {
            let oldest = registry
                .clones
                .iter()
                .find(|(_, job)| job.state().finished())
                .map(|(id, _)| *id);
            match oldest {
                Some(id) => {
                    registry.clones.remove(&id);
                }
                // Dropping the job cancels it.
                None => return Err(Failure::new(LIMIT, "too many clones")),
            }
        }
        let id = registry
            .id()
            .map_err(|code| Failure::new(code, "no clone id available"))?;
        let bytes = to_bytes(json!({"clone": id}))?;
        registry.clones.insert(id, job);
        Ok((id, bytes))
    });
    match kept {
        Ok((id, bytes)) => {
            let r = registry.buffer(bytes, SeResult::status(OK));
            if r.status != OK {
                // Dropping the job cancels it; its thread removes its folder.
                registry.clones.remove(&id);
            }
            r
        }
        Err(failure) => registry.finish(Err(failure), SeResult::status(OK)),
    }
}

/// `SE_CLONE_POLL` and `SE_CLONE_CANCEL`.
fn clone_call(action: u32, input: &[u8]) -> SeResult {
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    if registry.buffers.len() + registry.reserved >= MAX_BUFFERS {
        return SeResult::status(LIMIT);
    }
    let result = parse_clone::<CloneRequest>(input, r#"{"clone":n}"#).and_then(|request| {
        let job = registry.clones.get(&request.clone).ok_or_else(|| {
            Failure::new(HANDLE, format!("no clone {}", request.clone)).with(Code::NoClone)
        })?;
        if action == CLONE_CANCEL {
            job.cancel();
        }
        clone_state(job)
    });
    registry.finish(result, SeResult::status(OK))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffRequest {
    old: String,
    new: String,
    #[serde(default = "default_diff_context")]
    context: u32,
}

fn default_diff_context() -> u32 {
    3
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifyRequest {
    command: String,
}

/// `SE_TEXT_DIFF` and `SE_CLASSIFY_COMMAND`: pure functions of their input, which hold no lock
/// while they run. `project` may be 0; for the classifier a project gives the folder its shell
/// starts in, where script files the command runs are read.
fn text_call(action: u32, project: u64, input: &[u8]) -> SeResult {
    let root = {
        let Some(mut registry) = registry(false) else {
            return SeResult::status(PANIC);
        };
        let limit = if action == TEXT_DIFF {
            MAX_DIFF_INPUT_BYTES
        } else {
            MAX_CLASSIFY_INPUT_BYTES
        };
        if input.len() > limit {
            let failure = Failure::new(LIMIT, "input too large");
            return registry.finish(Err(failure), SeResult::status(OK));
        }
        if registry.buffers.len() + registry.reserved >= MAX_BUFFERS {
            return SeResult::status(LIMIT);
        }
        let root = match project {
            0 => None,
            id => match registry.projects.get(&id) {
                Some(p) => Some(p.root.root().to_path_buf()),
                None => return SeResult::status(HANDLE),
            },
        };
        registry.reserved += 1;
        root
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        if action == TEXT_DIFF {
            let request: DiffRequest = parse(input)?;
            if request.context > MAX_DIFF_CONTEXT {
                return Err(Failure::new(INVALID, "context is 0 to 10").with(Code::BadRequest));
            }
            let diff = diff_text(&request.old, &request.new, request.context);
            serde_json::to_vec(&diff).map_err(|e| Failure::new(INVALID, e.to_string()))
        } else {
            let request: ClassifyRequest = parse(input)?;
            let risks = classify_command_in(&request.command, root.as_deref());
            to_bytes(json!({ "risks": risks }))
        }
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.reserved -= 1;
    let mut r = SeResult::status(OK);
    r.project = project;
    registry.finish(result, r)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoFields {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitDiffRequest {
    path: String,
    staged: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitStageRequest {
    #[serde(default)]
    path: Option<String>,
    /// Stage all / Unstage all: whole files, one call, one status (no "hunks" then).
    #[serde(default)]
    paths: Option<Vec<String>>,
    #[serde(default)]
    hunks: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitCommitRequest {
    message: String,
    author: Signature,
    /// The index's tree the person was shown (a host's commit card): `stale` when it differs.
    #[serde(rename = "expectTree", default)]
    expect_tree: Option<String>,
    /// The parents the person was shown, in order: `stale` when they differ.
    #[serde(rename = "expectParents", default)]
    expect_parents: Option<Vec<String>>,
    /// The checked-out branch the person was shown: `stale` when another one is.
    #[serde(rename = "expectBranch", default)]
    expect_branch: Option<String>,
    /// Report the commit (`CommitPreview`) instead of making it.
    #[serde(rename = "dryRun", default)]
    dry_run: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitBranchCreateRequest {
    name: String,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    checkout: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitCheckoutRequest {
    #[serde(rename = "ref")]
    reference: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum StashOpJson {
    Push,
    Pop,
    Apply,
    Drop,
    List,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GitStashRequest {
    op: StashOpJson,
    #[serde(default)]
    index: usize,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    include_untracked: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitConflictsRequest {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitResolveRequest {
    path: String,
    take: Take,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitLogRequest {
    #[serde(rename = "ref", default)]
    reference: Option<String>,
    #[serde(default)]
    skip: usize,
    limit: usize,
}

fn git_json<T: Serialize>(value: Result<T, Error>) -> Result<Vec<u8>, Failure> {
    serde_json::to_vec(&value?).map_err(|e| Failure::new(INVALID, e.to_string()))
}

/// `SE_GIT_*`. libgit2's process-wide isolation comes first (`git_setup`; SE_IO without it).
/// Calls that write files in the working folder (branch create with checkout, checkout,
/// stash, resolve, abort merge) hold the workspace for the call, so no buffer is edited or saved meanwhile; the
/// others need only the project's root and hold neither lock.
fn git_call(action: u32, id: u64, input: &[u8]) -> SeResult {
    let (open, root) = {
        let Some(mut registry) = registry(false) else {
            return SeResult::status(PANIC);
        };
        if registry.buffers.len() + registry.reserved >= MAX_BUFFERS {
            return SeResult::status(LIMIT);
        }
        let Some(project) = registry.projects.get(&id) else {
            return SeResult::status(HANDLE);
        };
        let found = (project.open.clone(), project.root.root().to_path_buf());
        registry.reserved += 1;
        found
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        if !git_setup() {
            return Err(Failure::new(IO, "io: git could not be set up"));
        }
        let git = Git::at(&root).with_state(configured().map(|c| c.state_dir.clone()));
        match action {
            GIT_STATUS => {
                parse::<NoFields>(input)?;
                git_json(git.status())
            }
            GIT_DIFF => {
                let request: GitDiffRequest = parse(input)?;
                git_json(git.diff(&request.path, request.staged))
            }
            GIT_STAGE | GIT_UNSTAGE => {
                let request: GitStageRequest = parse(input)?;
                let hunks = request.hunks.as_deref();
                match (&request.path, &request.paths, hunks) {
                    (Some(path), None, _) => {
                        if action == GIT_STAGE {
                            git_json(git.stage(path, hunks))
                        } else {
                            git_json(git.unstage(path, hunks))
                        }
                    }
                    (None, Some(paths), None) => {
                        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
                        if action == GIT_STAGE {
                            git_json(git.stage_paths(&paths))
                        } else {
                            git_json(git.unstage_paths(&paths))
                        }
                    }
                    _ => Err(Failure::new(
                        INVALID,
                        "invalid: give \"path\" (with \"hunks\" if any) or \"paths\"",
                    )
                    .with(Code::BadRequest)),
                }
            }
            GIT_COMMIT => {
                let request: GitCommitRequest = parse(input)?;
                if request.dry_run {
                    if request.expect_tree.is_some()
                        || request.expect_parents.is_some()
                        || request.expect_branch.is_some()
                    {
                        return Err(
                            Failure::new(INVALID, "invalid: dryRun takes no expectations")
                                .with(Code::BadRequest),
                        );
                    }
                    return git_json(git.commit_preview(&request.message, &request.author));
                }
                let expect = CommitExpect {
                    tree: request.expect_tree,
                    parents: request.expect_parents,
                    branch: request.expect_branch,
                };
                let oid = git.commit_expecting(&request.message, &request.author, &expect)?;
                to_bytes(json!({ "oid": oid }))
            }
            GIT_BRANCHES => {
                parse::<NoFields>(input)?;
                git_json(git.branches())
            }
            GIT_LOG => {
                let request: GitLogRequest = parse(input)?;
                git_json(git.log(request.reference.as_deref(), request.skip, request.limit))
            }
            GIT_REMOTES => {
                parse::<NoFields>(input)?;
                git_json(git.remotes())
            }
            GIT_CONFLICTS => {
                let request: GitConflictsRequest = parse(input)?;
                git_json(git.conflicts(request.path.as_deref()))
            }
            GIT_RESOLVE => {
                let request: GitResolveRequest = parse(input)?;
                let mut open = locked(&open)?;
                open.workspace
                    .set_git_state(configured().map(|c| c.state_dir.clone()));
                git_json(open.workspace.git_resolve(&request.path, request.take))
            }
            GIT_INIT => {
                // Only the person's tap in the hosts calls this; no agent tool reaches it.
                parse::<NoFields>(input)?;
                git_json(git.init())
            }
            GIT_DISCARD_MERGE => {
                // Only the person's tap in the hosts calls this; no agent tool reaches it.
                parse::<NoFields>(input)?;
                git_json(git.discard_outside_merge())
            }
            GIT_ABORT_MERGE => {
                parse::<NoFields>(input)?;
                let mut open = locked(&open)?;
                // An incomplete abort is remembered in the host's state folder only.
                open.workspace
                    .set_git_state(configured().map(|c| c.state_dir.clone()));
                git_json(open.workspace.git_abort_merge())
            }
            GIT_BRANCH_CREATE => {
                let request: GitBranchCreateRequest = parse(input)?;
                let mut open = locked(&open)?;
                // An incomplete checkout is remembered in the host's state folder only.
                open.workspace
                    .set_git_state(configured().map(|c| c.state_dir.clone()));
                git_json(open.workspace.git_branch_create(
                    &request.name,
                    request.from.as_deref(),
                    request.checkout,
                ))
            }
            GIT_CHECKOUT => {
                let request: GitCheckoutRequest = parse(input)?;
                let mut open = locked(&open)?;
                // An incomplete checkout is remembered in the host's state folder only.
                open.workspace
                    .set_git_state(configured().map(|c| c.state_dir.clone()));
                git_json(open.workspace.git_checkout(&request.reference))
            }
            GIT_STASH => {
                let request: GitStashRequest = parse(input)?;
                let op = match request.op {
                    StashOpJson::Push => StashOp::Push {
                        message: request.message,
                        include_untracked: request.include_untracked,
                    },
                    StashOpJson::Pop => StashOp::Pop(request.index),
                    StashOpJson::Apply => StashOp::Apply(request.index),
                    StashOpJson::Drop => StashOp::Drop(request.index),
                    StashOpJson::List => StashOp::List,
                };
                let mut open = locked(&open)?;
                // An incomplete checkout is remembered in the host's state folder only.
                open.workspace
                    .set_git_state(configured().map(|c| c.state_dir.clone()));
                git_json(open.workspace.git_stash(op))
            }
            _ => Err(Failure::new(INVALID, "unknown git action").with(Code::BadRequest)),
        }
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.reserved -= 1;
    let mut r = SeResult::status(OK);
    r.project = id;
    registry.finish(result, r)
}

/// What `SE_CONFIGURE` set: the host's state folder (known hosts and other app data the engine
/// keeps), and in tests the one folder `file://` remotes may be in.
pub(crate) struct Config {
    /// Also where an incomplete checkout is remembered (`git-checkout/`, per project).
    pub(crate) state_dir: PathBuf,
    pub(crate) test_remote_root: Option<PathBuf>,
}

static CONFIG: Mutex<Option<Arc<Config>>> = Mutex::new(None);

/// The configuration of the last `SE_CONFIGURE`, if any.
pub(crate) fn configured() -> Option<Arc<Config>> {
    CONFIG
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ConfigureRequest {
    state_dir: PathBuf,
    #[serde(default)]
    test_remote_root: Option<PathBuf>,
}

/// An absolute path to an existing folder, as the folder's real path.
fn configured_folder(path: &std::path::Path, what: &str) -> Result<PathBuf, Failure> {
    let refused = || {
        Failure::new(
            INVALID,
            format!("invalid: {what} must be an existing absolute folder"),
        )
        .with(Code::BadPath)
    };
    if !path.is_absolute() || !std::fs::metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(refused());
    }
    std::fs::canonicalize(path).map_err(|_| refused())
}

/// `SE_CONFIGURE`: project 0 only. Sets libgit2's process-wide options (`git_setup`) and keeps
/// the folders; a later call replaces them.
fn configure(project: u64, input: &[u8]) -> SeResult {
    let result = (|| {
        if project != 0 {
            return Err(
                Failure::new(INVALID, "invalid: SE_CONFIGURE takes project 0")
                    .with(Code::BadRequest),
            );
        }
        let request = parse_clone::<ConfigureRequest>(
            input,
            r#"{"stateDir":absolute folder,"testRemoteRoot":absolute folder (optional)}"#,
        )?;
        let state_dir = configured_folder(&request.state_dir, "stateDir")?;
        let test_remote_root = match &request.test_remote_root {
            Some(root) => Some(configured_folder(root, "testRemoteRoot")?),
            None => None,
        };
        if !git_setup() {
            return Err(Failure::new(IO, "io: git could not be set up"));
        }
        *CONFIG.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(Config {
            state_dir,
            test_remote_root,
        }));
        Ok(Vec::new())
    })();
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.finish(result, SeResult::status(OK))
}

enum NetworkRequest {
    Fetch(FetchRequest),
    Pull(PullRequest),
    Push(PushRequest),
    Outgoing(OutgoingRequest),
}

/// `SE_GIT_FETCH`, `SE_GIT_PULL` and `SE_GIT_PUSH`: the request, its URL (`file://` only
/// inside `testRemoteRoot`; SSH only once `SE_CONFIGURE` gave the `stateDir` its host keys are
/// pinned in) and names are checked here, so a refusal is the call's status and
/// no job starts; then the job runs on its own thread with the host's credential provider for
/// this project. Its result is the engine's `FetchResult`, `PullResult` or `PushResult`, or
/// `{"failure":code,...}`. A pull checks the workspace (unsaved buffers, a merge in progress)
/// under its lock, fetches without it, and takes it again for the merge.
fn git_network(action: u32, id: u64, input: &[u8]) -> SeResult {
    let (root, open) = {
        let Some(registry) = registry(false) else {
            return SeResult::status(PANIC);
        };
        match registry.projects.get(&id) {
            Some(project) => (project.root.root().to_path_buf(), project.open.clone()),
            None => return SeResult::status(HANDLE),
        }
    };
    let file_root = configured().and_then(|c| c.test_remote_root.clone());
    let checked = catch_unwind(AssertUnwindSafe(|| {
        // The input holds a URL: a parse error never repeats any of it.
        let request = if action == GIT_FETCH {
            NetworkRequest::Fetch(parse_clone(
                input,
                r#"{"url":s,"remoteName":s,"unshallow":b (optional)}"#,
            )?)
        } else if action == GIT_PULL {
            let request: PullRequest = parse_clone(
                input,
                r#"{"url":s,"remoteName":s,"mode":"ff"|"merge","branch":s (optional),"author":{"name":s,"email":s} (required for merge)}"#,
            )?;
            request.check().map_err(Failure::from)?;
            NetworkRequest::Pull(request)
        } else if action == GIT_OUTGOING {
            NetworkRequest::Outgoing(parse_clone(
                input,
                r#"{"url":s,"branch":s,"expect":hex}"#,
            )?)
        } else {
            let request: PushRequest = parse_clone(
                input,
                r#"{"url":s,"remoteName":s,"branch":s,"expect":hex,"setUpstream":b (optional),"outgoing":{"remoteOid":hex|null,"count":n,"digest":hex} (optional)}"#,
            )?;
            request.check().map_err(Failure::from)?;
            NetworkRequest::Push(request)
        };
        let url = match &request {
            NetworkRequest::Fetch(r) => &r.url,
            NetworkRequest::Pull(r) => &r.url,
            NetworkRequest::Push(r) => &r.url,
            NetworkRequest::Outgoing(r) => &r.url,
        };
        let checked = remote_url(url, file_root.as_deref()).map_err(Failure::from)?;
        // An SSH remote needs the pinned host keys: refused here, before a job starts.
        if checked.is_ssh() {
            state_dir()?;
        }
        Ok(request)
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let request = match checked {
        Ok(request) => request,
        Err(failure) => {
            let Some(mut registry) = registry(false) else {
                return SeResult::status(PANIC);
            };
            let mut r = SeResult::status(OK);
            r.project = id;
            return registry.finish(Err(failure), r);
        }
    };
    let mut r = jobs::start(id, move |job| {
        // Without the isolation a git config outside the repository could rewrite the URL.
        if !git_setup() {
            return Err(Error::Io("git could not be set up".into()));
        }
        let credentials = credentials::HostCredentials::new(id);
        let cancel = job.cancel_token();
        let progress = |p| job.progress(p);
        let transfer = Transfer {
            credentials: &credentials,
            file_root: file_root.as_deref(),
            cancel: &cancel,
            progress: &progress,
        };
        let git = Git::at(&root).with_state(configured().map(|c| c.state_dir.clone()));
        let value = match request {
            NetworkRequest::Fetch(request) => serde_json::to_value(git.fetch(&request, &transfer)?),
            NetworkRequest::Pull(request) => {
                let lock = || open.lock().map_err(|_| Error::Panic);
                let state = configured().map(|c| c.state_dir.clone());
                {
                    let mut open = lock()?;
                    open.workspace.set_git_state(state);
                    open.workspace.git_pull_check(&request)?;
                }
                git.fetch(&request.fetch(), &transfer)?;
                let mut open = lock()?;
                // An incomplete merge write is remembered in the host's state folder only.
                open.workspace
                    .set_git_state(configured().map(|c| c.state_dir.clone()));
                serde_json::to_value(open.workspace.git_merge_fetched(&request)?)
            }
            NetworkRequest::Push(request) => serde_json::to_value(git.push(&request, &transfer)?),
            NetworkRequest::Outgoing(request) => {
                serde_json::to_value(git.outgoing(&request, &transfer)?)
            }
        };
        value.map_err(|e| Error::Invalid(e.to_string()))
    });
    r.project = id;
    r
}

/// The comment `SE_SSH_PUBLIC_KEY` puts on the key line when the host gives none.
const DEFAULT_KEY_COMMENT: &str = "senko";

/// Serializes changes to the known-hosts file (`SE_SSH_TRUST`, `SE_SSH_FORGET`): each reads the
/// file, changes one pin and writes it back under this lock, so two taps never lose a pin.
static KNOWN_HOSTS: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicKeyRequest {
    #[serde(default)]
    comment: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustRequest {
    host: String,
    port: u16,
    fingerprint: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgetRequest {
    host: String,
    port: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestRequest {
    machine: Machine,
}

/// `SE_CONFIGURE`'s state folder, or `notConfigured`.
fn state_dir() -> Result<PathBuf, Failure> {
    configured().map(|c| c.state_dir.clone()).ok_or_else(|| {
        Failure::new(INVALID, "invalid: SE_CONFIGURE's stateDir is needed first")
            .with(Code::NotConfigured)
    })
}

/// `SE_SSH_PUBLIC_KEY`, `SE_SSH_TRUST`, `SE_SSH_FORGET` and `SE_SSH_TEST`: project 0 only. The
/// public key asks the credential provider for the seed on this thread and answers only the
/// public half; trust and forget change `<stateDir>/known_hosts.json`; the test checks the
/// machine here (a bad one is the call's `badRequest`, no job) and connects in a job, whose
/// result is `{"uname","workFolder"}` or the failure (`hostKeyUnknown`, `hostKeyChanged`,
/// `auth`, `network`, `cancelled`, ...).
fn ssh_call(action: u32, project: u64, input: &[u8]) -> SeResult {
    if action == SSH_TEST && project == 0 {
        let checked = catch_unwind(AssertUnwindSafe(|| {
            let request: TestRequest = parse_clone(
                input,
                r#"{"machine":{"id":s,"name":s,"host":s,"port":n,"user":s,"workFolder":s}}"#,
            )?;
            request.machine.check().map_err(Failure::from)?;
            Ok((request.machine, state_dir()?))
        }))
        .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
        let (machine, state) = match checked {
            Ok(checked) => checked,
            Err(failure) => {
                let Some(mut registry) = registry(false) else {
                    return SeResult::status(PANIC);
                };
                return registry.finish(Err(failure), SeResult::status(OK));
            }
        };
        return jobs::start(0, move |job| {
            let credentials = credentials::HostCredentials::new(0);
            let result = test_machine(&machine, &credentials, &state, &job.cancel_token())?;
            serde_json::to_value(result).map_err(|e| Error::Invalid(e.to_string()))
        });
    }
    let result = (|| {
        if project != 0 {
            return Err(
                Failure::new(INVALID, "invalid: the SSH actions take project 0")
                    .with(Code::BadRequest),
            );
        }
        match action {
            SSH_PUBLIC_KEY => {
                let request: PublicKeyRequest = parse_clone(input, r#"{"comment":s (optional)}"#)?;
                let comment = request.comment.as_deref().unwrap_or(DEFAULT_KEY_COMMENT);
                let credentials = credentials::HostCredentials::new(0);
                let (openssh, fingerprint) =
                    public_key(&credentials, comment).map_err(Failure::from)?;
                to_bytes(json!({"openssh": openssh, "fingerprint": fingerprint}))
            }
            SSH_TRUST => {
                let request: TrustRequest =
                    parse_clone(input, r#"{"host":s,"port":n,"fingerprint":s}"#)?;
                let state = state_dir()?;
                let _lock = KNOWN_HOSTS.lock().unwrap_or_else(PoisonError::into_inner);
                KnownHosts::open(&state)
                    .and_then(|mut hosts| {
                        hosts.trust(&request.host, request.port, &request.fingerprint)
                    })
                    .map_err(Failure::from)?;
                Ok(Vec::new())
            }
            SSH_FORGET => {
                let request: ForgetRequest = parse_clone(input, r#"{"host":s,"port":n}"#)?;
                let state = state_dir()?;
                let _lock = KNOWN_HOSTS.lock().unwrap_or_else(PoisonError::into_inner);
                KnownHosts::open(&state)
                    .and_then(|mut hosts| hosts.forget(&request.host, request.port))
                    .map_err(Failure::from)?;
                Ok(Vec::new())
            }
            // SSH_TEST with a project other than 0 was refused above.
            _ => Err(Failure::new(INVALID, "invalid: unknown action").with(Code::BadRequest)),
        }
    })();
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.finish(result, SeResult::status(OK))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncRequest {
    machine: Machine,
    mirror: Mirror,
}

/// `SE_SYNC`: sends project `id`'s folder to its mirror on a build machine. The machine, the
/// mirror's ids, name and remote, and the work folder are checked here (a refusal is the call's
/// status and no job starts), as is `SE_CONFIGURE`'s stateDir (the pins and the manifests are
/// there); then the job connects with the host's credential provider for this project and
/// syncs. No project lock is taken: the sync reads the folder as it is on disk (the host saves
/// first). Its result is the engine's `SyncReport`, or `{"failure":code,...}`.
fn sync_call(id: u64, input: &[u8]) -> SeResult {
    let root = {
        let Some(registry) = registry(false) else {
            return SeResult::status(PANIC);
        };
        match registry.projects.get(&id) {
            Some(project) if id != 0 => project.root.root().to_path_buf(),
            _ => return SeResult::status(HANDLE),
        }
    };
    let checked = catch_unwind(AssertUnwindSafe(|| {
        let request: SyncRequest = parse_clone(
            input,
            r#"{"machine":{"id":s,"name":s,"host":s,"port":n,"user":s,"workFolder":s},"mirror":{"projectId":s,"deviceId":s,"name":s,"remote":{"name":s,"url":s} (optional)}}"#,
        )?;
        request.machine.check().map_err(Failure::from)?;
        request.mirror.check().map_err(Failure::from)?;
        mirror_path(&request.machine.work_folder, &request.mirror.name).map_err(Failure::from)?;
        Ok((request, state_dir()?))
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let (request, state) = match checked {
        Ok(checked) => checked,
        Err(failure) => {
            let Some(mut registry) = registry(false) else {
                return SeResult::status(PANIC);
            };
            let mut r = SeResult::status(OK);
            r.project = id;
            return registry.finish(Err(failure), r);
        }
    };
    let mut r = jobs::start(id, move |job| {
        let credentials = credentials::HostCredentials::new(id);
        let report = sync_machine(
            &root,
            &request.mirror,
            &request.machine,
            &credentials,
            &state,
            &|p| job.progress(p),
            &job.cancel_token(),
        )?;
        serde_json::to_value(report).map_err(|e| Error::Invalid(e.to_string()))
    });
    r.project = id;
    r
}

/// The root of open project `id` (not 0), for the calls that read the folder without its lock.
fn project_root(id: u64) -> Option<PathBuf> {
    let registry = registry(false)?;
    match registry.projects.get(&id) {
        Some(project) if id != 0 => Some(project.root.root().to_path_buf()),
        _ => None,
    }
}

fn finish_for(id: u64, result: Result<Vec<u8>, Failure>) -> SeResult {
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    let mut r = SeResult::status(OK);
    r.project = id;
    registry.finish(result, r)
}

/// `SE_RUN_REMOTE`: runs the command the person approved on a build machine, in project `id`'s
/// mirror, after syncing it there (as `SE_SYNC`). The request is checked here (a refusal is the
/// call's status and no job starts), as is `SE_CONFIGURE`'s stateDir; then the job connects with
/// the host's credential provider for this project, syncs and runs. Its output is the
/// terminal's, unchanged; `SE_JOB_INPUT` and `SE_JOB_RESIZE` reach it; `SE_JOB_CANCEL` stops it
/// (`^C` and INT, KILL after `STOP_GRACE_MS`). Its result is `{"exit":n|null,"signal"?:s}`, or
/// `{"failure":code,...}`. No project lock is taken (the sync reads the folder on disk).
fn run_remote_call(id: u64, input: &[u8]) -> SeResult {
    let Some(root) = project_root(id) else {
        return SeResult::status(HANDLE);
    };
    let checked = catch_unwind(AssertUnwindSafe(|| {
        let request: RunRequest = parse_clone(
            input,
            r#"{"machine":{...as SE_SYNC...},"mirror":{...as SE_SYNC...},"command":s,"cols":1 to 500,"rows":1 to 300}"#,
        )?;
        request.check().map_err(Failure::from)?;
        Ok((request, state_dir()?))
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let (request, state) = match checked {
        Ok(checked) => checked,
        Err(failure) => return finish_for(id, Err(failure)),
    };
    let (typed, controls) = run_controls();
    let mut r = jobs::start_run(id, typed, move |job| {
        let credentials = credentials::HostCredentials::new(id);
        let result = run_machine(
            &root,
            &request,
            &credentials,
            &state,
            controls,
            &|bytes| job.output(bytes),
            &|p| job.progress(p),
            &job.cancel_token(),
        )?;
        serde_json::to_value(result).map_err(|e| Error::Invalid(e.to_string()))
    });
    r.project = id;
    r
}

/// `SE_SSH_RUN`: runs the command the person approved in a build machine's work folder, for a
/// chat that has no project: project 0 only, nothing is synced. Checked here (a refusal is the
/// call's status and no job starts), as is `SE_CONFIGURE`'s stateDir; then the job connects with
/// the host's credential provider and runs as `SE_RUN_REMOTE` does: the output is the
/// terminal's, `SE_JOB_CANCEL` stops it, and the result is `{"exit":n|null,"signal"?:s}` or
/// `{"failure":code,...}`.
fn ssh_run_call(project: u64, input: &[u8]) -> SeResult {
    let checked = catch_unwind(AssertUnwindSafe(|| {
        if project != 0 {
            return Err(
                Failure::new(INVALID, "invalid: the SSH actions take project 0")
                    .with(Code::BadRequest),
            );
        }
        let request: FolderRunRequest = parse_clone(
            input,
            r#"{"machine":{...as SE_SSH_TEST...},"command":s,"cols":1 to 500,"rows":1 to 300}"#,
        )?;
        request.check().map_err(Failure::from)?;
        Ok((request, state_dir()?))
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let (request, state) = match checked {
        Ok(checked) => checked,
        Err(failure) => {
            let Some(mut registry) = registry(false) else {
                return SeResult::status(PANIC);
            };
            return registry.finish(Err(failure), SeResult::status(OK));
        }
    };
    let (typed, controls) = run_controls();
    jobs::start_run(0, typed, move |job| {
        let credentials = credentials::HostCredentials::new(0);
        let result = run_in_work_folder(
            &request,
            &credentials,
            &state,
            controls,
            &|bytes| job.output(bytes),
            &|p| job.progress(p),
            &job.cancel_token(),
        )?;
        serde_json::to_value(result).map_err(|e| Error::Invalid(e.to_string()))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SuggestRequest {}

/// `SE_RUN_SUGGEST`: the project's run suggestions (`suggest::suggest`), plain data read
/// without following links; nothing runs. No project lock.
fn run_suggest_call(id: u64, input: &[u8]) -> SeResult {
    let Some(root) = project_root(id) else {
        return SeResult::status(HANDLE);
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _: SuggestRequest = parse_clone(input, "{}")?;
        let suggestions = suggest(&root).map_err(Failure::from)?;
        to_bytes(
            serde_json::to_value(suggestions)
                .map_err(|e| Failure::from(Error::Invalid(e.to_string())))?,
        )
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    finish_for(id, result)
}

/// Project `id`'s language-server hub. Tests only (the boundary tests hold a parse with it);
/// not in the shipped library (feature `test-hooks`, which the app never enables).
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn __lsp_hub(id: u64) -> Option<Arc<senko_code_engine::lsp::LspHub>> {
    let registry = registry(false)?;
    registry.projects.get(&id).map(|p| p.lsp.hub.clone())
}

/// Forgets `SE_CONFIGURE`'s folders. Tests only (feature `test-hooks`).
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn __unconfigure() {
    *CONFIG.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

fn guarded(f: impl FnOnce() -> SeResult) -> SeResult {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| SeResult::status(PANIC))
}

/// Execute a header-defined action.
///
/// # Safety
/// A nonnull input with accepted length must point to that many readable bytes,
/// remain valid through this call, and not be mutated concurrently. Returned
/// buffers must not be read concurrently with their release. Null/zero is safe.
/// Catching panics cannot validate arbitrary foreign pointers or recover aborts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn se_call(
    action: u32,
    project: u64,
    revision: u64,
    bytes: *const u8,
    len: usize,
) -> SeResult {
    guarded(|| {
        let accepts_input = !matches!(action, CLOSE_PROJECT | RELEASE | SEARCH_CANCEL);
        let max_input = match action {
            CLONE_START..=CLONE_CANCEL | FIND_FILES | SEARCH_POLL | SEARCH_STOP => {
                MAX_CLONE_INPUT_BYTES
            }
            GIT_STATUS..=GIT_REMOTES
            | GIT_CONFLICTS..=GIT_ABORT_MERGE
            | GIT_DISCARD_MERGE
            | GIT_INIT => MAX_GIT_INPUT_BYTES,
            JOB_INPUT | RUN_REMOTE | SSH_RUN => MAX_RUN_INPUT_BYTES,
            lsp::LSP_REQUEST => lsp::MAX_LSP_REQUEST_INPUT_BYTES,
            lsp::LSP_START | lsp::LSP_PLAN | lsp::LSP_SYNC_RESTART => {
                lsp::MAX_LSP_START_INPUT_BYTES
            }
            lsp::LSP_SERVERS
            | lsp::LSP_STOP
            | lsp::LSP_WAIT
            | lsp::LSP_CANCEL
            | lsp::LSP_DIAGNOSTICS
            | lsp::LSP_LOG
            | lsp::LSP_PEEK
            | lsp::LSP_PREVIEW_EDIT
            | lsp::LSP_APPLY => lsp::MAX_LSP_INPUT_BYTES,
            fallback::WORD_COMPLETE | fallback::OUTLINE => fallback::MAX_FALLBACK_INPUT_BYTES,
            CONFIGURE..=JOB_RESIZE
            | GIT_FETCH..=GIT_PUSH
            | GIT_OUTGOING
            | SSH_PUBLIC_KEY..=SYNC
            | RUN_SUGGEST => MAX_JOB_INPUT_BYTES,
            _ => MAX_INPUT_BYTES,
        };
        if len > max_input
            || (bytes.is_null() && len != 0)
            || (!accepts_input && (len != 0 || !bytes.is_null()))
        {
            return SeResult::status(INVALID);
        }
        let input = if len == 0 {
            &[]
        } else {
            // SAFETY: bounds/null checked above; caller guarantees valid readable
            // allocation and exclusive release lifetime as documented on this API.
            unsafe { std::slice::from_raw_parts(bytes, len) }
        };
        match action {
            RELEASE => registry(true).map_or(SeResult::status(PANIC), |mut r| r.release(project)),
            CLOSE_PROJECT => {
                // The project's language-server connections still open: dropping the project
                // (its hub) closes them; the call then waits, holding no lock, up to
                // `CLOSE_WAIT_MS` for them to have closed on their machines.
                let (result, open) = match registry(true) {
                    Some(mut r) => {
                        let open = r
                            .projects
                            .get(&project)
                            .map(|p| p.lsp.hub.open_connections())
                            .unwrap_or_default();
                        (r.close(project), open)
                    }
                    None => return SeResult::status(PANIC),
                };
                let end = std::time::Instant::now()
                    + std::time::Duration::from_millis(lsp::CLOSE_WAIT_MS);
                for finished in open {
                    finished.wait(end.saturating_duration_since(std::time::Instant::now()));
                }
                result
            }
            SEARCH_CANCEL => match registry(false) {
                Some(registry) => match registry.projects.get(&project) {
                    Some(p) => {
                        p.cancel_searches(revision);
                        SeResult::status(OK)
                    }
                    None => SeResult::status(HANDLE),
                },
                None => SeResult::status(PANIC),
            },
            OPEN_PROJECT => open_project(input),
            OPEN_FILE..=EXPAND_SELECTION | COMMAND | FIND | FIND_FILES | SAVE_COPY => {
                project_call(action, project, revision, input)
            }
            SEARCH_START => search_start(project, input),
            SEARCH_POLL | SEARCH_STOP => search_job_call(action, project, input),
            CLONE_START => clone_start(input),
            CLONE_POLL | CLONE_CANCEL => clone_call(action, input),
            TEXT_DIFF | CLASSIFY_COMMAND => text_call(action, project, input),
            GIT_STATUS..=GIT_REMOTES
            | GIT_CONFLICTS..=GIT_ABORT_MERGE
            | GIT_DISCARD_MERGE
            | GIT_INIT => git_call(action, project, input),
            GIT_FETCH..=GIT_PUSH | GIT_OUTGOING => git_network(action, project, input),
            CONFIGURE => configure(project, input),
            SSH_PUBLIC_KEY..=SSH_TEST => ssh_call(action, project, input),
            SYNC => sync_call(project, input),
            JOB_WAIT => jobs::wait_call(input),
            JOB_CANCEL => jobs::cancel_call(input),
            JOB_INPUT => jobs::input_call(input),
            JOB_RESIZE => jobs::resize_call(input),
            RUN_REMOTE => run_remote_call(project, input),
            SSH_RUN => ssh_run_call(project, input),
            RUN_SUGGEST => run_suggest_call(project, input),
            lsp::LSP_SERVERS
            | lsp::LSP_START
            | lsp::LSP_STOP
            | lsp::LSP_WAIT
            | lsp::LSP_REQUEST
            | lsp::LSP_CANCEL
            | lsp::LSP_DIAGNOSTICS
            | lsp::LSP_LOG
            | lsp::LSP_PEEK
            | lsp::LSP_PLAN
            | lsp::LSP_SYNC_RESTART
            | lsp::LSP_PREVIEW_EDIT
            | lsp::LSP_APPLY => lsp::call(action, project, input),
            fallback::WORD_COMPLETE | fallback::OUTLINE => fallback::call(action, project, input),
            // 63-65 (the device pump's feed, outbox, exited) are reserved and never served: no
            // server runs on the device.
            _ => SeResult::status(INVALID),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These tests read and hold the one process-wide registry (its byte and reservation
    /// counts), so they take turns: run together, one test's held bytes fail another.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `SE_CLONE_START` with the output bytes all held: refused before the engine starts, so no
    /// clone runs and nothing is created under the parent.
    #[test]
    fn clone_start_without_output_room_starts_nothing() {
        let _alone = alone();
        let dir = tempfile::TempDir::new().unwrap();
        let parent = dir.path().to_path_buf();
        let input = serde_json::to_vec(&json!({
            "url": "https://127.0.0.1:9/repo.git",
            "parent": parent,
            "name": "p",
        }))
        .unwrap();
        let held = {
            let mut r = registry(false).unwrap();
            let held = MAX_BUFFER_BYTES - r.bytes - (CLONE_OUTPUT_BYTES - 1);
            r.bytes += held;
            held
        };
        let result = clone_start(&input);
        {
            let mut r = registry(false).unwrap();
            r.bytes -= held;
            assert_eq!(r.reserved, 0);
            assert_eq!(r.reserved_bytes, 0);
            assert!(r.clones.is_empty());
        }
        assert_eq!(result.status, LIMIT);
        assert_eq!(senko_code_engine::clone::running(), 0);
        assert!(std::fs::read_dir(&parent).unwrap().next().is_none());
    }

    /// Before the first clone, libgit2 reads no git config outside the repository (a
    /// `url.*.insteadOf` in `$HOME/.gitconfig` could otherwise rewrite the checked URL) and has
    /// network timeouts, so a server that accepts and then stalls cannot hold a slot forever.
    #[test]
    fn git_setup_empties_config_paths_and_sets_timeouts() {
        let _alone = alone();
        assert!(git_setup());
        for level in [
            git2::ConfigLevel::System,
            git2::ConfigLevel::XDG,
            git2::ConfigLevel::Global,
            git2::ConfigLevel::ProgramData,
        ] {
            // SAFETY: read only, after the setup, with no clone running in this test.
            let path = unsafe { git2::opts::get_search_path(level) }.unwrap();
            assert_eq!(path.to_str().unwrap(), "", "{level:?}");
        }
        assert!(git2::Config::find_global().is_err());
        // SAFETY: as above.
        let (connect, server) = unsafe {
            (
                git2::opts::get_server_connect_timeout_in_milliseconds().unwrap(),
                git2::opts::get_server_timeout_in_milliseconds().unwrap(),
            )
        };
        assert_eq!(
            (connect, server),
            (CLONE_CONNECT_TIMEOUT_MS, CLONE_IO_TIMEOUT_MS)
        );
    }

    /// `SE_LIST_DIR`, `SE_FIND_FILES` and `SE_SEARCH` need only the project's root, so they
    /// answer while another call holds the workspace (a long parse, a save).
    #[test]
    fn tree_and_search_calls_answer_while_the_workspace_is_busy() {
        let _alone = alone();
        let dir = tempfile::TempDir::new().unwrap();
        let (root, trash) = (dir.path().join("root"), dir.path().join("trash"));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir(&trash).unwrap();
        std::fs::write(root.join("src/a.txt"), "needle\n").unwrap();
        let input = serde_json::to_vec(&json!({"root": root, "trash": trash})).unwrap();
        let project = open_project(&input).project;
        assert_ne!(project, 0);
        let open = registry(false).unwrap().projects[&project].open.clone();
        let held = open.lock().unwrap();
        let answers = std::thread::spawn(move || {
            let call = |action: u32, input: Value| {
                let bytes = serde_json::to_vec(&input).unwrap();
                let r = project_call(action, project, 0, &bytes);
                let mut registry = registry(false).unwrap();
                registry.release(r.buffer);
                r.status
            };
            [
                call(LIST_DIR, json!({"path": "src"})),
                call(FIND_FILES, json!({"query": "a", "limit": 5})),
                call(SEARCH, json!({"query": {"pattern": "needle"}})),
            ]
        });
        let started = std::time::Instant::now();
        while !answers.is_finished() && started.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let finished = answers.is_finished();
        drop(held);
        assert!(finished, "a call waited for the workspace");
        assert_eq!(answers.join().unwrap(), [OK; 3]);
        registry(true).unwrap().close(project);
    }

    /// A project keeps `MAX_SEARCH_JOBS` jobs. While all of them are searching there is no
    /// room for another; once some have ended, the oldest of those makes room.
    #[test]
    fn a_project_makes_room_for_a_search_job_by_forgetting_an_ended_one() {
        let _alone = alone();
        let dir = tempfile::TempDir::new().unwrap();
        let (root, trash) = (dir.path().join("root"), dir.path().join("trash"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir(&trash).unwrap();
        std::fs::write(root.join("a.txt"), "needle\n").unwrap();
        let files = Workspace::open(root, trash).unwrap().project_search();
        let query = Query {
            pattern: "needle".into(),
            ..Query::default()
        };
        // Each job's worker waits at its one file until the test lets them all go.
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        let mut jobs = BTreeMap::new();
        for id in 1..=MAX_SEARCH_JOBS as u64 {
            assert!(room_for_job(&mut jobs));
            let wait = wait.clone();
            let hook = Box::new(move |_: &'static str| {
                let _ = wait.lock().map(|wait| wait.recv());
            });
            let job = SearchJob::__start_hooked(files.clone(), &query, 10, hook).unwrap();
            let previews = Previews::new(&query, None).ok().unwrap();
            jobs.insert(
                id,
                Arc::new(Mutex::new(SearchRun {
                    job,
                    previews,
                    unsent: None,
                })),
            );
        }
        assert!(!room_for_job(&mut jobs));
        assert_eq!(jobs.len(), MAX_SEARCH_JOBS);
        drop(go);
        let started = std::time::Instant::now();
        while !jobs.values().all(|run| run.lock().unwrap().job.finished()) {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "jobs never ended"
            );
            std::thread::yield_now();
        }
        // A job in the middle of a poll is not the one forgotten.
        let polling = jobs[&1].clone();
        let held = polling.lock().unwrap();
        assert!(room_for_job(&mut jobs));
        assert_eq!(jobs.keys().copied().collect::<Vec<_>>(), [1, 3, 4]);
        drop(held);
        assert!(room_for_job(&mut jobs));
        assert_eq!(jobs.len(), 3);
    }

    /// A request that fails its checks forgets no job, and a poll whose answer cannot be
    /// kept for lack of output room hands the same matches to the next poll.
    #[test]
    fn a_refused_start_and_a_poll_without_room_lose_no_matches() {
        let _alone = alone();
        let dir = tempfile::TempDir::new().unwrap();
        let (root, trash) = (dir.path().join("root"), dir.path().join("trash"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir(&trash).unwrap();
        std::fs::write(root.join("a.txt"), "needle\nneedle\n").unwrap();
        let input = serde_json::to_vec(&json!({"root": root, "trash": trash})).unwrap();
        let project = open_project(&input).project;
        assert_ne!(project, 0);
        // An answer's JSON, with its buffer released.
        let answer = |r: SeResult| -> Value {
            let mut registry = registry(false).unwrap();
            let value = registry
                .buffers
                .get(&r.buffer)
                .map_or(Value::Null, |bytes| serde_json::from_slice(bytes).unwrap());
            registry.release(r.buffer);
            value
        };
        let start = |pattern: &str| {
            let input = serde_json::to_vec(&json!({"query": {"pattern": pattern}})).unwrap();
            search_start(project, &input)
        };
        let jobs = || -> Vec<u64> {
            let registry = registry(false).unwrap();
            registry.projects[&project].jobs.keys().copied().collect()
        };
        let mut ids = Vec::new();
        for _ in 0..MAX_SEARCH_JOBS {
            let started = start("needle");
            assert_eq!(started.status, OK);
            ids.push(answer(started)["search"].as_u64().unwrap());
        }
        let ended = || {
            let registry = registry(false).unwrap();
            let jobs = registry.projects[&project].jobs.values();
            jobs.into_iter()
                .all(|run| run.lock().unwrap().job.finished())
        };
        let began = std::time::Instant::now();
        while !ended() {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "jobs never ended"
            );
            std::thread::yield_now();
        }
        // A bad request: refused, and every job with its unread matches is still there.
        let bad = start("");
        assert_eq!(bad.status, INVALID);
        assert_eq!(answer(bad)["code"], "badPattern");
        assert_eq!(jobs(), ids);
        // A good one forgets the oldest ended job.
        let fifth = start("needle");
        assert_eq!(fifth.status, OK);
        answer(fifth);
        assert_eq!(jobs()[..MAX_SEARCH_JOBS - 1], ids[1..]);
        // No room for output bytes: the poll is SE_LIMIT and the matches wait.
        let poll = serde_json::to_vec(&json!({"search": ids[1]})).unwrap();
        let held = {
            let mut r = registry(false).unwrap();
            let held = MAX_BUFFER_BYTES - r.bytes - 8;
            r.bytes += held;
            held
        };
        let full = search_job_call(SEARCH_POLL, project, &poll);
        registry(false).unwrap().bytes -= held;
        assert_eq!((full.status, full.buffer), (LIMIT, 0));
        assert!(jobs().contains(&ids[1]));
        let again = search_job_call(SEARCH_POLL, project, &poll);
        assert_eq!(again.status, OK);
        let batch = answer(again);
        assert_eq!(batch["matches"].as_array().unwrap().len(), 2);
        assert_eq!(batch["done"], true);
        assert!(!jobs().contains(&ids[1]));
        // A stop needs no output slot.
        let stop = serde_json::to_vec(&json!({"search": ids[2]})).unwrap();
        registry(false).unwrap().reserved += MAX_BUFFERS;
        let stopped = search_job_call(SEARCH_STOP, project, &stop);
        registry(false).unwrap().reserved -= MAX_BUFFERS;
        assert_eq!(stopped.status, OK);
        assert!(!jobs().contains(&ids[2]));
        registry(true).unwrap().close(project);
    }

    #[test]
    fn panic_becomes_status() {
        let _alone = alone();
        assert_eq!(guarded(|| panic!("boundary probe")).status, PANIC);
    }

    #[test]
    fn checked_generation_and_buffer_limits() {
        let _alone = alone();
        let mut registry = Registry::new();
        registry.next = u64::MAX;
        assert_eq!(registry.id(), Err(LIMIT));
        assert_eq!(registry.id(), Err(LIMIT));
        registry.next = 1;
        for _ in 0..MAX_BUFFERS {
            assert_eq!(registry.buffer(vec![1], SeResult::status(OK)).status, OK);
        }
        assert_eq!(registry.buffer(vec![1], SeResult::status(OK)).status, LIMIT);
        assert_eq!(registry.buffers.len(), MAX_BUFFERS);
        for id in 1..=MAX_BUFFERS as u64 {
            assert_eq!(registry.release(id).status, OK);
            assert_eq!(registry.release(id).status, HANDLE);
        }
        assert_eq!(registry.bytes, 0);
        let empty = registry.buffer(Vec::new(), SeResult::status(OK));
        assert!(empty.data.is_null());
        assert_eq!(empty.buffer, 0);
        // Exercise aggregate-byte rejection without allocating that amount.
        registry.bytes = MAX_BUFFER_BYTES;
        assert_eq!(registry.buffer(vec![1], SeResult::status(OK)).status, LIMIT);
    }
}
