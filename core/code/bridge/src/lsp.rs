//! Language servers (Task 3a): `SE_LSP_*`, actions 60-77 (`include/senko_code.h`). Task 8a
//! adds the person's apply of a server's workspace edit: `SE_LSP_PREVIEW_EDIT` (77) and
//! `SE_LSP_APPLY` (70), `lsp::apply`'s steps with the workspace lock only around the
//! in-memory ones.
//!
//! Every server runs on a build machine; the engine's own SSH thread carries its bytes
//! (`lsp::remote`), so the device-pump actions of the plan (63 feed, 64 outbox, 65 exited) are
//! not here and their numbers stay reserved.
//!
//! **Only the person's tap starts a server.** `SE_LSP_PLAN` answers the start card (and starts
//! nothing); `SE_LSP_START` and `SE_LSP_SYNC_RESTART` take that plan back and run it only if it
//! still matches (`stale` otherwise). No other action starts, restarts or configures a server:
//! the queries (`REQUEST`, `CANCEL`, `DIAGNOSTICS`, `LOG`, `PEEK`) answer `noServer` when none
//! runs. The hub's crash relaunch of the same line is part of the one tap.
//!
//! **Locks.** Each action takes the registry only to look the project up (and to hold room for
//! its answer), then works on the project's `Arc<LspHub>`, never under the workspace lock;
//! `SE_LSP_REQUEST` takes the workspace lock only to turn the host's buffer id into the
//! engine's, and calls the hub after releasing it. `SE_LSP_WAIT` holds no lock while it sleeps.
//! The blocking network actions (plan, start, sync-and-restart, peek) hold neither lock while
//! they run and stop when the project closes (its cancel token).

use crate::{
    Failure, HANDLE, INVALID, LIMIT, MAX_BUFFERS, OK, PANIC, SeResult, configured, credentials,
    locked, parse_clone, registry, to_bytes,
};
use senko_code_engine::lsp::{
    self, ClientId, Event, LspHub, LspKind, LspRequest, RESTART_LIMIT, ServerState, Severity,
    apply,
    remote::{self, ServerPlan, ServerTarget},
};
use senko_code_engine::progress::CancelToken;
use senko_code_engine::remote::{Machine, Mirror};
use senko_code_engine::workspace::{Code, Error, Pos};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub(crate) const LSP_SERVERS: u32 = 60;
pub(crate) const LSP_START: u32 = 61;
pub(crate) const LSP_STOP: u32 = 62;
pub(crate) const LSP_WAIT: u32 = 66;
pub(crate) const LSP_REQUEST: u32 = 67;
pub(crate) const LSP_CANCEL: u32 = 68;
pub(crate) const LSP_DIAGNOSTICS: u32 = 69;
pub(crate) const LSP_LOG: u32 = 71;
pub(crate) const LSP_PEEK: u32 = 72;
pub(crate) const LSP_PLAN: u32 = 75;
pub(crate) const LSP_SYNC_RESTART: u32 = 76;
pub(crate) const LSP_APPLY: u32 = 70;
pub(crate) const LSP_PREVIEW_EDIT: u32 = 77;
/// Room held for a preview's answer: 4 MiB of listed text, escaped at worst,
/// and up to 500 file entries.
const PREVIEW_OUTPUT_BYTES: usize = 32 << 20;

/// Largest input to `SE_LSP_REQUEST` (a resolve sends a handle, never the server's value).
pub(crate) const MAX_LSP_REQUEST_INPUT_BYTES: usize = 16 << 10;
/// Largest input to plan, start and sync-and-restart: a machine, a mirror and a plan.
pub(crate) const MAX_LSP_START_INPUT_BYTES: usize = 32 << 10;
/// Largest input to the other language-server actions.
pub(crate) const MAX_LSP_INPUT_BYTES: usize = 16 << 10;
/// Longest `SE_LSP_WAIT`.
pub const MAX_LSP_WAIT_MS: u64 = 1_000;
/// Longest `SE_LSP_STOP` `waitMs`.
pub const MAX_STOP_WAIT_MS: u64 = 5_000;
/// How long `SE_CLOSE_PROJECT` waits for its servers' connections to close on their machines.
pub const CLOSE_WAIT_MS: u64 = 3_000;
/// Most bytes one `SE_LSP_WAIT` answers; events past it wait for the next one (`more`). One
/// shaped result (at most `MAX_RESULT_BYTES`) always fits.
pub const MAX_LSP_WAIT_BYTES: usize = 4 << 20;
/// Longest peek token taken.
const MAX_TOKEN_BYTES: usize = 64;
/// Longest diagnostics path taken.
const MAX_PATH_BYTES: usize = 4096;
/// Room held for a peek's answer: its text escaped as JSON at worst.
const PEEK_OUTPUT_BYTES: usize = 6 * remote::MAX_PEEK_BYTES + 1024;
/// Room held for a short answer (`{"client":n}`, `{"ticket":n}`, a plan, a list).
const SHORT_OUTPUT_BYTES: usize = 64 << 10;

/// What a project keeps for its language servers.
pub(crate) struct ProjectLsp {
    pub(crate) hub: Arc<LspHub>,
    /// Cancelled when the project closes: a plan, start or peek under way stops.
    pub(crate) cancel: CancelToken,
    /// Events a wait took from the hub that did not fit its answer, for the next one.
    pending: Arc<Mutex<VecDeque<Vec<u8>>>>,
    /// Set while a start or sync-and-restart of the project runs (`Starting`): one at a time,
    /// so a double tap never runs the project's build code twice on the machine.
    starting: Arc<AtomicBool>,
    /// Set while an `SE_OUTLINE` of the project runs (one at a time).
    outlining: Arc<AtomicBool>,
    /// Set while an `SE_LSP_APPLY` of the project runs (one at a time).
    applying: Arc<AtomicBool>,
}

impl ProjectLsp {
    pub(crate) fn new(hub: Arc<LspHub>) -> Self {
        Self {
            hub,
            cancel: CancelToken::new(),
            pending: Arc::default(),
            starting: Arc::default(),
            outlining: Arc::default(),
            applying: Arc::default(),
        }
    }
}

/// What a call takes from the registry before it works without it.
pub(crate) struct Ctx {
    hub: Arc<LspHub>,
    cancel: CancelToken,
    pending: Arc<Mutex<VecDeque<Vec<u8>>>>,
    starting: Arc<AtomicBool>,
    outlining: Arc<AtomicBool>,
    applying: Arc<AtomicBool>,
    root: PathBuf,
    pub(crate) open: Arc<Mutex<crate::Open>>,
}

impl Ctx {
    /// The project's one outline turn, or `busy` while another outline of it runs.
    pub(crate) fn outline_turn(&self) -> Result<Turn, Failure> {
        if self.outlining.swap(true, Ordering::AcqRel) {
            return Err(Failure::from(Error::refused(
                Code::Busy,
                "an outline of this project is being made",
            )));
        }
        Ok(Turn(self.outlining.clone()))
    }

    /// The project's one apply turn, or `busy` while another apply of it runs.
    pub(crate) fn apply_turn(&self) -> Result<Turn, Failure> {
        if self.applying.swap(true, Ordering::AcqRel) {
            return Err(Failure::from(Error::refused(
                Code::Busy,
                "another edit of this project is being applied",
            )));
        }
        Ok(Turn(self.applying.clone()))
    }
}

/// A one-at-a-time turn, released when dropped.
pub(crate) struct Turn(Arc<AtomicBool>);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The project's one start or sync-and-restart under way; released when dropped.
struct Starting(Arc<AtomicBool>);

impl Starting {
    /// The turn, or `busy` (nothing runs) while another start of the project runs.
    fn take(flag: &Arc<AtomicBool>) -> Result<Starting, Failure> {
        if flag.swap(true, Ordering::AcqRel) {
            return Err(Failure::from(Error::refused(
                Code::Starting,
                "a language server of this project is being started",
            )));
        }
        Ok(Starting(flag.clone()))
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn no_server(message: &str) -> Failure {
    Failure::from(Error::refused(Code::NoServer, message))
}

/// Whether some client of the hub is not stopped.
fn any_running(hub: &LspHub) -> bool {
    hub.clients()
        .iter()
        .any(|(_, _, _, state)| !matches!(state, ServerState::Stopped { .. }))
}

fn state_dir() -> Option<PathBuf> {
    configured().map(|c| c.state_dir.clone())
}

fn not_configured() -> Failure {
    Failure::from(Error::refused(
        Code::NotConfigured,
        "SE_CONFIGURE's stateDir is needed first",
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoFields {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientRequest {
    client: ClientId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct StopRequest {
    client: ClientId,
    /// 0 (the default): answer at once. Up to `MAX_STOP_WAIT_MS`: also wait for the server's
    /// connection to close on its machine.
    #[serde(default)]
    wait_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WaitRequest {
    timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketRequest {
    ticket: u64,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum SeverityJson {
    Error,
    Warning,
    Info,
    Hint,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DiagnosticsRequest {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    min_severity: Option<SeverityJson>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PeekRequest {
    client: ClientId,
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct HostRequest {
    buffer: u64,
    revision: u64,
    pos: Pos,
    kind: LspKind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewEditRequest {
    edit: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyRequest {
    preview: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRequest {
    server: String,
    machine: Machine,
    mirror: Mirror,
    plan: ServerPlan,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartRequest {
    client: ClientId,
    server: String,
    machine: Machine,
    mirror: Mirror,
    plan: ServerPlan,
}

/// The fixed facts the start card states, as stable codes the hosts word and translate: what
/// every start does, then what this server's project files can make it run.
pub(crate) fn facts(server: &str) -> Vec<&'static str> {
    let mut facts = vec![
        // The project folder is copied to the mirror on the machine first.
        "syncsProject",
        // It runs as the machine's user in the plan's destination.
        "runsWithYourAccount",
        // It may run the project's build files and the tools they name, on the machine.
        "mayRunProjectCode",
        // The command line is fixed; the project's files (toolchain files, plugins, wrappers,
        // build definitions) and the machine's login shell files decide what it then runs.
        "projectFilesChooseWhatRuns",
        // A crash is relaunched with the same line, up to `restartLimit` times, without a tap.
        "restartsAfterCrash",
    ];
    facts.extend_from_slice(match server {
        "rust-analyzer" => &["rustToolchainFile", "cargoConfig", "buildScriptsOff"][..],
        "typescript" => &["projectTypescript", "tsconfigPlugins"],
        "pyright" => &["projectInterpreter"],
        "sourcekit-lsp" => &["xcodeSelection", "packageManifest", "buildServer"],
        "kotlin" | "jdtls" => &["gradleOrMaven"],
        "gopls" => &["goToolchain"],
        "clangd" => &["compileCommands"],
        _ => &[],
    });
    facts
}

/// Looks project `id` up, holds an output slot and `bytes` of room for its answer, and runs
/// `work` without the registry; then answers.
pub(crate) fn with_project(
    id: u64,
    bytes: usize,
    work: impl FnOnce(&Ctx) -> Result<Vec<u8>, Failure>,
) -> SeResult {
    let ctx = {
        let Some(mut registry) = registry(false) else {
            return SeResult::status(PANIC);
        };
        let Some(project) = registry.projects.get(&id).filter(|_| id != 0) else {
            return SeResult::status(HANDLE);
        };
        let ctx = Ctx {
            hub: project.lsp.hub.clone(),
            cancel: project.lsp.cancel.clone(),
            pending: project.lsp.pending.clone(),
            starting: project.lsp.starting.clone(),
            outlining: project.lsp.outlining.clone(),
            applying: project.lsp.applying.clone(),
            root: project.root.root().to_path_buf(),
            open: project.open.clone(),
        };
        if registry.buffers.len() + registry.reserved >= MAX_BUFFERS || !registry.has_room(bytes) {
            return SeResult::status(LIMIT);
        }
        registry.reserved += 1;
        registry.reserved_bytes += bytes;
        ctx
    };
    let mut revision = 0;
    let result = catch_unwind(AssertUnwindSafe(|| work(&ctx)))
        .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    if let Err(failure) = &result
        && failure.status == crate::STALE
    {
        revision = failure.revision.unwrap_or(0);
    }
    drop(ctx);
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.reserved -= 1;
    registry.reserved_bytes -= bytes;
    // A start that finished after the close: its project (and so its server) is gone.
    if !registry.projects.contains_key(&id) {
        return SeResult::status(HANDLE);
    }
    let mut r = SeResult::status(OK);
    r.project = id;
    r.revision = revision;
    registry.finish(result, r)
}

fn json_bytes(value: impl serde::Serialize) -> Result<Vec<u8>, Failure> {
    to_bytes(serde_json::to_value(value).map_err(|e| Failure::new(INVALID, e.to_string()))?)
}

/// `SE_LSP_*` for project `id`.
pub(crate) fn call(action: u32, id: u64, input: &[u8]) -> SeResult {
    match action {
        LSP_WAIT => with_project(id, MAX_LSP_WAIT_BYTES, |ctx| wait(ctx, input)),
        // 1 MiB of text, every byte escaped at worst.
        LSP_PEEK => with_project(id, PEEK_OUTPUT_BYTES, |ctx| short(action, id, ctx, input)),
        LSP_PREVIEW_EDIT => with_project(id, PREVIEW_OUTPUT_BYTES, |ctx| preview_edit(ctx, input)),
        LSP_APPLY => with_project(id, SHORT_OUTPUT_BYTES, |ctx| apply_edit(ctx, input)),
        _ => with_project(id, SHORT_OUTPUT_BYTES, |ctx| short(action, id, ctx, input)),
    }
}

fn short(action: u32, id: u64, ctx: &Ctx, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let hub = &ctx.hub;
    match action {
        LSP_SERVERS => {
            let _: NoFields = parse_clone(input, "{}")?;
            servers(ctx)
        }
        LSP_PLAN => {
            let target: ServerTarget = parse_clone(
                input,
                r#"{"server":s,"machine":{...as SE_SYNC...},"mirror":{...as SE_SYNC...}}"#,
            )?;
            let state = state_dir();
            let creds = credentials::HostCredentials::new(id);
            let plan = remote::plan(&target, &creds, state.as_deref(), &ctx.cancel)?;
            to_bytes(json!({
                "plan": plan,
                "facts": facts(&target.server),
                "restartLimit": RESTART_LIMIT,
            }))
        }
        LSP_START => {
            let r: StartRequest = parse_clone(
                input,
                r#"{"server":s,"machine":{...},"mirror":{...},"plan":{...as SE_LSP_PLAN answered}}"#,
            )?;
            let _turn = Starting::take(&ctx.starting)?;
            let target = ServerTarget {
                server: r.server,
                machine: r.machine,
                mirror: r.mirror,
            };
            let client = remote::start(
                hub,
                &ctx.root,
                &target,
                &r.plan,
                Arc::new(credentials::HostCredentials::new(id)),
                state_dir().as_deref(),
                &|_| {},
                &ctx.cancel,
            )?;
            to_bytes(json!({ "client": client }))
        }
        LSP_SYNC_RESTART => {
            let r: RestartRequest = parse_clone(
                input,
                r#"{"client":n,"server":s,"machine":{...},"mirror":{...},"plan":{...}}"#,
            )?;
            let _turn = Starting::take(&ctx.starting)?;
            let Some(state) = state_dir() else {
                return Err(not_configured());
            };
            let known = hub.clients().into_iter().find(|(c, ..)| *c == r.client);
            match known {
                None => return Err(no_server("no such language server client")),
                Some((_, server, ..)) if server != r.server => {
                    return Err(Failure::from(Error::refused(
                        Code::BadRequest,
                        "that client runs another server",
                    )));
                }
                Some(_) => {}
            }
            let target = ServerTarget {
                server: r.server,
                machine: r.machine,
                mirror: r.mirror,
            };
            let client = remote::sync_and_restart(
                hub,
                r.client,
                &ctx.root,
                &target,
                &r.plan,
                Arc::new(credentials::HostCredentials::new(id)),
                Some(&state),
                &|_| {},
                &ctx.cancel,
            )?;
            to_bytes(json!({ "client": client }))
        }
        LSP_STOP => {
            let r: StopRequest =
                parse_clone(input, r#"{"client":n,"waitMs":0 to 5000 (optional)}"#)?;
            if r.wait_ms > MAX_STOP_WAIT_MS {
                return Err(Failure::new(INVALID, "invalid: waitMs must be 0 to 5000")
                    .with(Code::BadRequest));
            }
            hub.stop(r.client)?;
            if r.wait_ms == 0 {
                return Ok(Vec::new());
            }
            // No lock is held here (`with_project` let go of the registry; the hub's lock is
            // taken only to find the client's connection).
            let closed = hub.wait_closed(r.client, Duration::from_millis(r.wait_ms))?;
            to_bytes(json!({ "closed": closed }))
        }
        LSP_REQUEST => request(ctx, input),
        LSP_CANCEL => {
            let r: TicketRequest = parse_clone(input, r#"{"ticket":n}"#)?;
            if !any_running(hub) {
                return Err(no_server("no language server is running"));
            }
            hub.cancel(r.ticket)?;
            Ok(Vec::new())
        }
        LSP_DIAGNOSTICS => {
            let r: DiagnosticsRequest = parse_clone(
                input,
                r#"{"path":rel (optional),"minSeverity":"error"|"warning"|"info"|"hint" (optional)}"#,
            )?;
            if r.path.as_ref().is_some_and(|p| p.len() > MAX_PATH_BYTES) {
                return Err(Failure::from(Error::refused(
                    Code::BadRequest,
                    "the path is too long",
                )));
            }
            if !any_running(hub) {
                return Err(no_server("no language server is running"));
            }
            let min = match r.min_severity.unwrap_or(SeverityJson::Hint) {
                SeverityJson::Error => Severity::Error,
                SeverityJson::Warning => Severity::Warning,
                SeverityJson::Info => Severity::Info,
                SeverityJson::Hint => Severity::Hint,
            };
            // The hub's own lock only: never under the workspace's.
            let (diagnostics, truncated) = hub.diagnostics(r.path.as_deref(), min);
            json_bytes(json!({"diagnostics": diagnostics, "truncated": truncated}))
        }
        LSP_LOG => {
            let r: ClientRequest = parse_clone(input, r#"{"client":n}"#)?;
            to_bytes(json!({"text": hub.log(r.client)?}))
        }
        LSP_PEEK => {
            let r: PeekRequest = parse_clone(input, r#"{"client":n,"token":s}"#)?;
            if r.token.len() > MAX_TOKEN_BYTES {
                return Err(Failure::from(Error::refused(
                    Code::BadRequest,
                    "not a peek token",
                )));
            }
            let creds = credentials::HostCredentials::new(id);
            let peek = remote::peek(
                hub,
                r.client,
                &r.token,
                &creds,
                state_dir().as_deref(),
                &ctx.cancel,
            )?;
            json_bytes(peek)
        }
        _ => Err(Failure::new(INVALID, "unknown language-server action").with(Code::BadRequest)),
    }
}

/// `SE_LSP_SERVERS`: every catalogue row, the root markers found in the project's top folder,
/// and the hub's clients of that row with their states.
fn servers(ctx: &Ctx) -> Result<Vec<u8>, Failure> {
    let clients = ctx.hub.clients();
    let rows: Vec<Value> = lsp::configs()
        .iter()
        .map(|c| {
            let found: Vec<&String> = c
                .root_markers
                .iter()
                .filter(|m| {
                    std::fs::symlink_metadata(ctx.root.join(m)).is_ok_and(|m| !m.is_symlink())
                })
                .collect();
            let mine: Vec<Value> = clients
                .iter()
                .filter(|(_, server, ..)| *server == c.id)
                .map(|(client, _, _, state)| json!({"client": client, "state": state}))
                .collect();
            json!({
                "server": c.id,
                "displayName": c.display_name,
                "languages": c.languages.iter().map(|l| l.name()).collect::<Vec<_>>(),
                "host": "machine",
                "rootMarkers": c.root_markers,
                "found": found,
                "clients": mine,
            })
        })
        .collect();
    to_bytes(Value::Array(rows))
}

/// `SE_LSP_REQUEST`: the host's buffer id is turned into the engine's under the workspace lock,
/// which is then released; the hub checks the revision and positions against its own copy.
fn request(ctx: &Ctx, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let r: HostRequest = parse_clone(
        input,
        r#"{"buffer":n,"revision":n,"pos":Pos,"kind":LspKind}"#,
    )?;
    let buffer = {
        let open = locked(&ctx.open)?;
        *open.buffers.get(&r.buffer).ok_or_else(|| {
            Failure::new(HANDLE, format!("no buffer {}", r.buffer)).with(Code::NoBuffer)
        })?
    };
    let request = LspRequest {
        buffer,
        revision: r.revision,
        pos: r.pos,
        kind: r.kind,
    };
    let ticket = ctx.hub.request(&request).map_err(|e| {
        let actual = match &e {
            Error::Stale { actual, .. } => Some(*actual),
            _ => None,
        };
        let mut failure = Failure::from(e);
        failure.revision = actual;
        failure
    })?;
    to_bytes(json!({ "ticket": ticket }))
}

fn not_a_handle() -> Failure {
    Failure::from(Error::refused(Code::BadRequest, "not an edit handle"))
}

/// `SE_LSP_PREVIEW_EDIT`: the person's preview of a held workspace edit (rename, code action,
/// format). The edit is used up; paths are resolved and closed files read without any lock;
/// the workspace is held only to look the open buffers up.
fn preview_edit(ctx: &Ctx, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let r: PreviewEditRequest = parse_clone(input, r#"{"edit":handle}"#)?;
    if r.edit.len() > lsp::MAX_HANDLE_ID_BYTES {
        return Err(not_a_handle());
    }
    let held = ctx.hub.take_edit(&r.edit)?;
    let resolved = apply::resolve(&ctx.root, &held.edit)?;
    let open = {
        let open = locked(&ctx.open)?;
        apply::look(&open.workspace, &resolved)
    };
    let (json, plan) = apply::preview(&held, resolved, &open, &ctx.root)?;
    to_bytes(ctx.hub.keep_preview(json, plan)?)
}

/// `SE_LSP_APPLY`: applies exactly what a preview showed, as the person's own change. The
/// workspace is held only to check and edit open buffers (and for a rename's one syscall);
/// closed files are checked and written without it, and put back if a later check fails.
fn apply_edit(ctx: &Ctx, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let r: ApplyRequest = parse_clone(input, r#"{"preview":handle}"#)?;
    if r.preview.len() > lsp::MAX_HANDLE_ID_BYTES {
        return Err(not_a_handle());
    }
    // One apply of a project at a time (review m1): two would each check, then write.
    let _turn = ctx.apply_turn()?;
    let plan = ctx.hub.take_preview(&r.preview)?;
    apply::recheck_paths(&ctx.root, &plan)?;
    {
        let open = locked(&ctx.open)?;
        apply::check_open(&open.workspace, &plan)?;
    }
    // Put back when dropped unless committed: a poisoned lock or a panic below rolls back.
    let written = apply::write_closed(&ctx.root, &plan)?;
    let finished = {
        let mut open = locked(&ctx.open)?;
        apply::finish(&mut open.workspace, &plan, &written).map(|applied| {
            applied
                .into_iter()
                .map(|a| {
                    let mut entry = json!({"path": a.path, "revision": a.revision});
                    if let Some(host) = a.buffer.and_then(|engine| {
                        open.buffers
                            .iter()
                            .find_map(|(host, e)| (*e == engine).then_some(*host))
                    }) {
                        entry["buffer"] = json!(host);
                    }
                    entry
                })
                .collect::<Vec<Value>>()
        })
    };
    match finished {
        Ok(files) => {
            written.commit();
            to_bytes(json!({ "files": files }))
        }
        Err(f) => Err(Failure::from(apply::failed(f, written))),
    }
}

/// `SE_LSP_WAIT`: events left over from an earlier wait first; otherwise the hub's, waiting up
/// to `timeoutMs` with no lock held. Device-pump events (`outbox`, `relaunch`) never reach the
/// host: no server runs through it.
fn wait(ctx: &Ctx, input: &[u8]) -> Result<Vec<u8>, Failure> {
    let r: WaitRequest = parse_clone(input, r#"{"timeoutMs":0 to 1000}"#)?;
    if r.timeout_ms > MAX_LSP_WAIT_MS {
        return Err(
            Failure::new(INVALID, "invalid: timeoutMs must be 0 to 1000").with(Code::BadRequest),
        );
    }
    let lock = || ctx.pending.lock().unwrap_or_else(PoisonError::into_inner);
    if lock().is_empty() {
        let events = ctx.hub.wait(Duration::from_millis(r.timeout_ms));
        let mut pending = lock();
        for event in events {
            if matches!(event, Event::Outbox { .. } | Event::Relaunch { .. }) {
                continue;
            }
            if let Ok(bytes) = serde_json::to_vec(&event) {
                pending.push_back(bytes);
            }
        }
    }
    let mut pending = lock();
    let mut out = b"{\"events\":[".to_vec();
    let mut first = true;
    // Room for the closing part.
    let budget = MAX_LSP_WAIT_BYTES - 32;
    while let Some(event) = pending.front() {
        if !first && out.len() + event.len() + 1 > budget {
            break;
        }
        let event = pending.pop_front().unwrap_or_default();
        if !first {
            out.push(b',');
        }
        out.extend_from_slice(&event);
        first = false;
    }
    out.extend_from_slice(if pending.is_empty() {
        b"],\"more\":false}"
    } else {
        b"],\"more\":true}"
    });
    Ok(out)
}
