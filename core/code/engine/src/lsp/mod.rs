//! Language-server client (Phase 5), written for Senko on `lsp-types` with its own JSON-RPC
//! framing (`rpc.rs`). No Lapce code: this module is Senko's own.
//!
//! An `LspHub` per workspace owns the clients, a diagnostics store and an event queue behind
//! its own lock, apart from the buffers, so a slow or hostile server never blocks typing. The
//! engine never starts a process: a client's bytes go out through its `Link` (the hub's outbox,
//! drained by whoever carries the bytes, or a `Transport` such as Task 2b's SSH channel) and
//! come back through `feed`; `exited` reports the end of the process or channel.
//!
//! Everything a server sends is untrusted: sizes are bounded (constants below), positions and
//! paths are never trusted, a malformed or oversized message stops that client (`Protocol`,
//! `Flood`), and every entry that handles server bytes runs under `catch_unwind` (a panic
//! stops that client with `Protocol("panic")`, never the engine). `window/showMessage` and
//! `logMessage` go to the stderr tail only. `workspace/applyEdit` is always refused (a server
//! never edits files on its own word: its edits reach files only as held edits the person
//! previews and applies, `apply.rs`); `workspace/executeCommand` is never sent.
//!
//! The workspace tells the hub about its buffers through hooks (`doc_*`, Task 1b): they write
//! only the hub's small document table (`docs.rs`), never take the hub's main lock, and wake
//! `wait`, which sends the notifications. While a server runs, edits reach it only as these
//! in-memory notifications for open files (`didOpen`, `didChange`, `didClose`): nothing here
//! writes or syncs files, and no watched-file notices are sent. No `didSave` either: every
//! server runs on a build machine whose mirror is synced only at the person's tapped start or
//! "Sync and restart", so a save notice would make it re-read or check stale files there.
//!
//! Lock order: the workspace (the bridge's `Open`) before the hub; the hub never calls into the
//! workspace. Inside the hub: its main lock before the document table and the wake counter;
//! the hooks take only the latter two. `wait` holds no lock while it sleeps.

pub mod apply;
pub mod capabilities;
pub(crate) mod client;
pub mod config;
pub mod diagnostics;
pub mod docs;
pub mod events;
pub mod locations;
pub mod paths;
pub mod remote;
pub mod requests;
pub mod results;
pub mod rpc;
pub(crate) mod snippet;

pub use client::{MAX_CONFIGURATION_ITEMS, MAX_LOG_MESSAGE_BYTES, RESTART_DELAYS_SECS};
pub use config::{HostKind, RemoteConfig, ServerConfig, config_for, configs};
pub use diagnostics::Diagnostic;
pub use docs::{MAX_INCREMENTAL_BYTES, MAX_INCREMENTAL_SPANS, MAX_PENDING_STEPS, MAX_SYNC_BYTES};
pub use events::{DiagnosticsSource, Event};
pub use paths::{Mapped, PathMap};
pub use remote::{MAX_PEEK_BYTES, Peek, ServerPlan, ServerTarget};
pub use requests::{LspKind, LspRequest, MAX_HANDLE_ID_BYTES};
pub use results::{
    MAX_EXTERNAL_TOKENS, MAX_HANDLE_BYTES, MAX_HANDLES, MAX_RESULT_BYTES, MAX_RESULT_TEXT_BYTES,
};

use crate::workspace::{Code, Error};
use client::{Client, Ctx};
use docs::{Docs, Mirror, Step};
use lapce_xi_rope::Rope;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

pub const MAX_MESSAGE_BYTES: usize = 8 << 20;
pub const MAX_HEADER_BYTES: usize = 4 << 10;
pub const MAX_STDERR_TAIL: usize = 64 << 10;
pub const MAX_OUTBOX_BYTES: usize = 16 << 20;
pub const MAX_EVENTS: usize = 4_096;
pub const MAX_DIAGNOSTICS_PER_FILE: usize = 1_000;
pub const MAX_RESULT_ITEMS: usize = 2_000;
pub const MAX_CLIENTS: usize = 8;
pub const COMPLETION_TIMEOUT_MS: u64 = 5_000;
pub const REQUEST_TIMEOUT_MS: u64 = 15_000;
/// A server that has not answered `initialize` by then is stopped (`InitializeFailed`).
pub const INITIALIZE_TIMEOUT_MS: u64 = 60_000;
pub const RESTART_LIMIT: u32 = 3;
pub const RESTART_WINDOW_SECS: u64 = 180;
/// Most bytes one `feed` takes (the bridge's `SE_LSP_FEED` cap).
pub const MAX_FEED_BYTES: usize = 64 << 10;
/// Longest `wait`.
pub const MAX_WAIT_MS: u64 = 1_000;
/// A diagnostic's message is cut here.
pub const MAX_DIAGNOSTIC_MESSAGE_BYTES: usize = 4 << 10;
/// Most bytes the diagnostics store holds, across every path and client.
pub const MAX_DIAGNOSTIC_STORE_BYTES: usize = 16 << 20;
/// Most paths with diagnostics held at once (all clients).
pub const MAX_DIAGNOSTIC_FILES: usize = 10_000;
/// Most of the client's own requests in flight per client.
pub const MAX_PENDING: usize = 1_024;
/// Most `client/registerCapability` registrations recorded per client.
pub const MAX_REGISTRATIONS: usize = 256;
/// Most `$/progress` tokens followed per client.
pub const MAX_PROGRESS_TOKENS: usize = 64;
/// Longest progress title or stop reason text taken from a server.
pub const MAX_TITLE_BYTES: usize = 256;
/// Largest frame (header and body) the client sends: what `Transport::send` may be handed.
pub const MAX_SEND_BYTES: usize = MAX_MESSAGE_BYTES + 64;
/// Longest server id in a `ClientSpec`.
pub const MAX_SERVER_ID_BYTES: usize = 64;

pub type ClientId = u64;
pub type Ticket = u64;

/// Where a server runs. Phase 5 runs servers on a build machine only (`Machine`); `Device` is
/// kept for the tests' pump and for later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Host {
    Device,
    Machine { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    /// `SE_LSP_FEED`'s stream byte: 1 stdout, 2 stderr.
    pub fn from_byte(b: u8) -> Option<Stream> {
        match b {
            1 => Some(Stream::Stdout),
            2 => Some(Stream::Stderr),
            _ => None,
        }
    }
}

/// LSP's `DiagnosticSeverity`. Ordered worst first (`Error < Hint`). JSON: lowercase name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error = 1,
    Warning = 2,
    Info = 3,
    Hint = 4,
}

impl Severity {
    pub fn from_lsp(n: u64) -> Option<Severity> {
        match n {
            1 => Some(Severity::Error),
            2 => Some(Severity::Warning),
            3 => Some(Severity::Info),
            4 => Some(Severity::Hint),
            _ => None,
        }
    }
}

/// JSON: `{"state": "starting" | "indexing" | "ready" | "restarting" | "stopped", ...}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ServerState {
    Starting,
    Indexing { title: String, percent: Option<u8> },
    Ready,
    Restarting { attempt: u32 },
    Stopped { reason: StopReason },
}

/// JSON: `{"kind": "<camelCase>", "detail": ...}` (no `detail` for the unit variants).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "camelCase")]
pub enum StopReason {
    User,
    Crashed { code: Option<i32> },
    RestartLimit,
    Flood,
    Protocol(String),
    InitializeFailed(String),
    NotInstalled,
    MachineUnreachable(String),
}

/// How to start a server's process again after a crash: given to `Event::Relaunch` (outbox
/// links) or `Transport::relaunch`. Built by Task 2 from the server's compiled config; the
/// host passes it on exactly, adding nothing. (The plan's `DeviceLaunch`; the runtime has no
/// task or descriptor limits to pass, so only memory is here.)
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: String,
    pub memory_mib: Option<u32>,
}

/// The plan's name for `Launch`.
pub type DeviceLaunch = Launch;

/// Carries a client's bytes to a server that is not pumped through the outbox (Task 2b: an
/// SSH exec channel). Called under the hub's lock: no method may block or call into the hub.
pub trait Transport: Send {
    /// Queues one framed message for the server's input: never more than `MAX_SEND_BYTES`. The
    /// transport's own queue must be bounded too: past it, return an error (the client stops
    /// with `MachineUnreachable`), or stop the client with `LspHub::fail` (`Flood`).
    fn send(&mut self, frame: Vec<u8>) -> Result<(), Error>;
    /// The client stopped: end the channel. Frames already queued (the `exit` after a
    /// `shutdown` answer) may still go out first.
    fn close(&mut self);
    /// The person stopped the client and `shutdown` went out: the process should end on its
    /// own once it is answered; if it has not within 2 s, the transport ends it. `close`
    /// follows when the answer comes.
    fn stopping(&mut self) {}
    /// The restart backoff passed after an exit: start the server again with `launch`. Its
    /// bytes come back through `feed` as before; a fresh `initialize` follows through `send`.
    fn relaunch(&mut self, launch: &Launch) -> Result<(), Error>;
}

/// How a client's bytes travel.
pub enum Link {
    /// Into the hub's outbox, read with `LspHub::outbox` after `Event::Outbox`.
    Outbox,
    Transport(Box<dyn Transport>),
}

/// What a client is started with. Task 2 fills it from a server's config and `PathMap`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientSpec {
    /// The config's server id (`pyright`, `sourcekit-lsp`).
    pub server: String,
    pub host: Host,
    /// The LSP language ids this client serves (Task 1b routes requests by them).
    pub languages: Vec<String>,
    /// The project on the device and as the server sees it (Task 2a): `rootUri` and every
    /// document URI come from it, and every URI the server sends is mapped back through it.
    pub paths: PathMap,
    /// What `workspace/configuration` answers from (by section).
    pub settings: Option<Value>,
    pub initialization_options: Option<Value>,
    pub launch: Launch,
}

/// The hub's time, so tests can drive the restart backoff. `now` is monotonic.
pub trait Clock: Send + Sync {
    fn now(&self) -> Duration;
}

pub struct SystemClock {
    start: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        SystemClock {
            start: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }
}

/// A clock that moves only when told (tests; feature `test-lsp`).
#[cfg(feature = "test-lsp")]
#[derive(Debug, Default)]
pub struct ManualClock {
    now: Mutex<Duration>,
}

#[cfg(feature = "test-lsp")]
impl ManualClock {
    pub fn advance(&self, by: Duration) {
        *self.now.lock().unwrap_or_else(|e| e.into_inner()) += by;
    }
}

#[cfg(feature = "test-lsp")]
impl Clock for ManualClock {
    fn now(&self) -> Duration {
        *self.now.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Inner {
    clients: BTreeMap<ClientId, Client>,
    next_client: ClientId,
    next_ticket: Ticket,
    /// The open buffers as of the last `take_in`.
    mirror: Mirror,
    /// Changes taken in but not yet sent to the clients (`sync_clients`).
    unsynced: Option<Vec<docs::Taken>>,
    next_stop: u64,
    events: events::Queue,
    store: diagnostics::Store,
    /// Peek tokens and the machines they are read on (`results.rs`).
    externals: results::Externals,
    /// Each machine client's connection thread, set once it is done (`remote::start`).
    finished: BTreeMap<ClientId, Arc<Finished>>,
    clock: Arc<dyn Clock>,
    /// Tests only (`__panic_next_feed`).
    #[cfg(feature = "test-lsp")]
    panic_next_feed: bool,
}

/// Set once a machine client's connection thread is done: `shutdown`/`exit` written or
/// attempted, the channel closed, the thread ended.
#[derive(Default)]
pub struct Finished {
    done: Mutex<bool>,
    changed: Condvar,
}

impl Finished {
    pub(crate) fn set(&self) {
        *self.done.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_all();
    }

    pub fn is_set(&self) -> bool {
        *self.done.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits up to `limit` for it; whether it is set.
    pub fn wait(&self, limit: Duration) -> bool {
        let done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        let (done, _) = self
            .changed
            .wait_timeout_while(done, limit, |d| !*d)
            .unwrap_or_else(|e| e.into_inner());
        *done
    }
}

/// The language-server hub of one workspace. Shared (`Arc`) by the workspace and the bridge;
/// every method takes the hub's own lock briefly.
pub struct LspHub {
    /// Tests only: the next stdout parse waits here (`__hold_next_parse`).
    #[cfg(feature = "test-lsp")]
    hold: Mutex<Option<ParseHold>>,
    inner: Mutex<Inner>,
    /// The workspace's hooks write here (see the module doc).
    docs: Mutex<Docs>,
    /// Moves whenever there may be something for `wait`; `ready` is its condition.
    wake: Mutex<u64>,
    ready: Condvar,
}

impl Default for LspHub {
    fn default() -> Self {
        Self::new()
    }
}

fn no_server() -> Error {
    Error::refused(Code::NoServer, "no such language server client")
}

impl Inner {
    fn ctx_client(&mut self, client: ClientId) -> Result<(&mut Client, Ctx<'_>), Error> {
        let now = self.clock.now();
        let c = self.clients.get_mut(&client).ok_or_else(no_server)?;
        Ok((
            c,
            Ctx {
                events: &mut self.events,
                store: &mut self.store,
                mirror: &self.mirror,
                externals: &mut self.externals,
                now,
            },
        ))
    }

    /// Runs `f` on one client; a panic inside stops that client with `Protocol("panic")`.
    fn guarded<T>(
        &mut self,
        client: ClientId,
        f: impl FnOnce(&mut Client, &mut Ctx) -> T,
    ) -> Result<Option<T>, Error> {
        let result = {
            let (c, mut ctx) = self.ctx_client(client)?;
            catch_unwind(AssertUnwindSafe(|| f(c, &mut ctx)))
        };
        match result {
            Ok(v) => Ok(Some(v)),
            Err(_) => {
                if let Ok((c, mut ctx)) = self.ctx_client(client) {
                    // Whatever the panic left half done, the client is finished.
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        c.stop(StopReason::Protocol("panic".into()), &mut ctx)
                    }));
                    if !c.is_stopped() {
                        c.state = ServerState::Stopped {
                            reason: StopReason::Protocol("panic".into()),
                        };
                    }
                }
                Ok(None)
            }
        }
    }

    fn mark_stops(&mut self) {
        for c in self.clients.values_mut() {
            if c.is_stopped() && c.stopped_seq == 0 {
                self.next_stop += 1;
                c.stopped_seq = self.next_stop;
            }
        }
        // A stopped client's peek tokens and machine go with it.
        let clients = &self.clients;
        self.externals
            .retain(|id| clients.get(&id).is_some_and(|c| !c.is_stopped()));
        // Keep at most MAX_CLIENTS stopped records (for their logs), oldest forgotten first.
        let mut stopped: Vec<(u64, ClientId)> = self
            .clients
            .values()
            .filter(|c| c.is_stopped())
            .map(|c| (c.stopped_seq, c.id))
            .collect();
        if stopped.len() > MAX_CLIENTS {
            stopped.sort();
            for (_, id) in &stopped[..stopped.len() - MAX_CLIENTS] {
                self.clients.remove(id);
            }
        }
    }

    fn tick(&mut self) {
        let now = self.clock.now();
        let due: Vec<ClientId> = self
            .clients
            .values()
            .filter(|c| c.relaunch_due().is_some_and(|at| at <= now))
            .map(|c| c.id)
            .collect();
        for id in due {
            let _ = self.guarded(id, |c, ctx| c.tick(ctx));
        }
        let late: Vec<ClientId> = self
            .clients
            .values()
            .filter(|c| c.next_deadline().is_some_and(|at| at <= now))
            .map(|c| c.id)
            .collect();
        for id in late {
            let _ = self.guarded(id, |c, ctx| c.deadlines(ctx));
        }
        self.mark_stops();
    }

    /// When the next relaunch or deadline falls due, on the hub's clock.
    fn next_due(&self) -> Option<Duration> {
        self.clients
            .values()
            .flat_map(|c| [c.relaunch_due(), c.next_deadline()])
            .flatten()
            .min()
    }
}

impl LspHub {
    pub fn new() -> Self {
        LspHub {
            #[cfg(feature = "test-lsp")]
            hold: Mutex::new(None),
            inner: Mutex::new(Inner {
                clients: BTreeMap::new(),
                next_client: 0,
                next_ticket: 0,
                mirror: Mirror::default(),
                unsynced: None,
                next_stop: 0,
                events: events::Queue::default(),
                store: diagnostics::Store::default(),
                externals: results::Externals::default(),
                finished: BTreeMap::new(),
                clock: Arc::new(SystemClock::default()),
                #[cfg(feature = "test-lsp")]
                panic_next_feed: false,
            }),
            docs: Mutex::new(Docs::default()),
            wake: Mutex::new(0),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn docs(&self) -> MutexGuard<'_, Docs> {
        self.docs.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wake_gen(&self) -> MutexGuard<'_, u64> {
        self.wake.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn poke(&self) {
        *self.wake_gen() += 1;
        self.ready.notify_all();
    }

    fn wake(&self, inner: &mut Inner) {
        let live = inner.clients.values().any(|c| !c.is_stopped());
        self.docs().live = live;
        if !inner.events.is_empty() {
            self.poke();
        }
    }

    /// Takes in what the hooks recorded: moves and clamps the stored diagnostics of the
    /// buffers that changed, and syncs every running client's open documents. Called first
    /// (and, where a client may have become ready, last) in every call that touches clients.
    fn absorb(&self, inner: &mut Inner) {
        self.take_in(inner);
        self.sync_clients(inner);
    }

    /// The first half of `absorb`, all a diagnostics read needs: takes the hooks' changes in,
    /// moves and clamps the stored diagnostics, updates the mirror. Builds no message, so it is
    /// short. The changes wait in `unsynced` for `sync_clients`.
    fn take_in(&self, inner: &mut Inner) {
        let (generation, mut taken) = {
            let mut docs = self.docs();
            let generation = docs.generation;
            if inner.mirror.generation == Some(generation) {
                return;
            }
            (generation, docs.take())
        };
        for t in &mut taken {
            let before = inner.mirror.docs.get(&t.buffer);
            let known = before.is_some_and(|d| d.rel == t.doc.rel);
            t.doc.lone_cr = match before {
                Some(d) if known && !docs::touches_cr(t.steps.as_deref()) => d.lone_cr,
                _ => docs::has_lone_cr(&t.doc.text),
            };
        }
        let _ = catch_unwind(AssertUnwindSafe(|| Self::follow_edits(inner, &taken)));
        inner.mirror.generation = Some(generation);
        inner.mirror.docs = taken.iter().map(|t| (t.buffer, t.doc.clone())).collect();
        inner.mirror.by_path = taken
            .iter()
            .map(|t| (t.doc.rel.clone(), t.buffer))
            .collect();
        // Changes taken in earlier and not yet sent come first.
        inner.unsynced = Some(match inner.unsynced.take() {
            None => taken,
            Some(earlier) => docs::merge(earlier, taken),
        });
    }

    /// The second half of `absorb`: brings every running client's open documents in line with
    /// the mirror (`Client::sync`).
    fn sync_clients(&self, inner: &mut Inner) {
        let Some(generation) = inner.mirror.generation else {
            return;
        };
        if !inner.clients.values().any(|c| c.needs_sync(generation)) {
            // Nobody is behind: a client that becomes ready later opens everything anew.
            inner.unsynced = None;
            return;
        }
        let taken = match inner.unsynced.take() {
            Some(taken) => taken,
            // Nothing changed since the last sync: a client that became ready opens them all.
            None => inner
                .mirror
                .docs
                .iter()
                .map(|(&buffer, doc)| docs::Taken {
                    buffer,
                    doc: doc.clone(),
                    base: doc.version,
                    steps: Some(Vec::new()),
                })
                .collect(),
        };
        let ids: Vec<ClientId> = inner.clients.keys().copied().collect();
        for id in ids {
            let _ = inner.guarded(id, |c, ctx| c.sync(&taken, generation, ctx));
        }
        inner.mark_stops();
    }

    /// Moves the diagnostics of each buffer that changed by its edits (ranges below an edit
    /// shift by its line delta, ones on lines it touched turn `stale`), and clamps them to the
    /// new text (a buffer that just opened or moved included).
    fn follow_edits(inner: &mut Inner, taken: &[docs::Taken]) {
        for t in taken {
            let before = inner.mirror.docs.get(&t.buffer);
            let moved = before.is_none_or(|d| d.rel != t.doc.rel);
            let edited = t.base != t.doc.version;
            if !moved && !edited {
                continue;
            }
            let edits = if edited {
                t.steps.as_deref().and_then(docs::line_edits)
            } else {
                Some(Vec::new())
            };
            let text = &t.doc.text;
            let changed = inner.store.edit(&t.doc.rel, |list| {
                for d in list.iter_mut() {
                    match &edits {
                        None => d.stale = true,
                        Some(edits) => {
                            for &(first, last, delta) in edits {
                                if d.start.line > last {
                                    d.start.line = (d.start.line as i64 + delta).max(0) as u32;
                                    d.end.line = (d.end.line as i64 + delta).max(0) as u32;
                                } else if d.end.line >= first {
                                    d.stale = true;
                                }
                            }
                        }
                    }
                }
                list.retain_mut(|d| docs::clamp(d, text));
            });
            // Moved, edited or clamped on opening: the counts may have changed.
            if changed {
                inner
                    .events
                    .diagnostics(t.doc.rel.clone(), DiagnosticsSource::Edit, None);
            }
        }
    }

    /// Replaces the hub's clock (tests: `ManualClock`; feature `test-lsp`).
    #[cfg(feature = "test-lsp")]
    pub fn set_clock(&self, clock: Arc<dyn Clock>) {
        self.lock().clock = clock;
    }

    /// Starts a client: queues `initialize` through `link` and emits `State Starting`. The
    /// caller starts the process itself (the engine never does). `Limit` past `MAX_CLIENTS`
    /// running clients.
    pub fn start(&self, spec: ClientSpec, link: Link) -> Result<ClientId, Error> {
        if spec.server.is_empty() || spec.server.len() > MAX_SERVER_ID_BYTES {
            return Err(Error::Invalid("server id length".into()));
        }
        if capabilities::initialize_params(spec.paths.root_uri().as_str(), None).is_none() {
            return Err(Error::refused(
                Code::BadPath,
                "the project root is not a file URI",
            ));
        }
        let mut inner = self.lock();
        if inner.clients.values().filter(|c| !c.is_stopped()).count() >= MAX_CLIENTS {
            return Err(Error::Limit(format!(
                "at most {MAX_CLIENTS} language servers run at once"
            )));
        }
        inner.next_client += 1;
        let id = inner.next_client;
        inner.clients.insert(id, Client::new(id, spec, link));
        // `begin` emits Starting only on a change, and a new client already is Starting.
        let _ = inner.guarded(id, |c, ctx| {
            ctx.events.push(Event::State {
                client: c.id,
                server: c.spec.server.clone(),
                host: c.host(),
                state: ServerState::Starting,
            });
            c.begin(ctx)
        })?;
        inner.mark_stops();
        self.wake(&mut inner);
        Ok(id)
    }

    /// The person's stop: `shutdown` now, `exit` when it is answered; the state is
    /// `Stopped User` at once. The host ends the process 2 s later if it has not exited.
    /// A client waiting to restart has no process to answer `shutdown`, so it is forgotten at
    /// once (no `exited` will follow).
    pub fn stop(&self, client: ClientId) -> Result<(), Error> {
        let mut inner = self.lock();
        let dead = inner
            .clients
            .get(&client)
            .is_some_and(|c| matches!(c.state, ServerState::Restarting { .. }));
        inner.guarded(client, |c, ctx| c.stop(StopReason::User, ctx))?;
        if dead {
            inner.clients.remove(&client);
        }
        inner.mark_stops();
        self.wake(&mut inner);
        Ok(())
    }

    /// Stops every client as the person's stop (`shutdown`, `exit`, the 2 s grace): the
    /// project is closing. Called by the close itself, so the servers end even while another
    /// holder (a wait in flight, a git call) keeps the hub alive a little longer.
    pub fn stop_all(&self) {
        let mut inner = self.lock();
        let ids: Vec<ClientId> = inner.clients.keys().copied().collect();
        for id in ids {
            let restarting = inner
                .clients
                .get(&id)
                .is_some_and(|c| matches!(c.state, ServerState::Restarting { .. }));
            let _ = inner.guarded(id, |c, ctx| c.stop(StopReason::User, ctx));
            if restarting {
                inner.clients.remove(&id);
            }
        }
        inner.mark_stops();
        self.wake(&mut inner);
    }

    /// Bytes the server wrote: stdout is LSP, stderr goes to the log tail. At most
    /// `MAX_FEED_BYTES` per call. Bytes for a stopped client are ignored (stderr still logs).
    pub fn feed(&self, client: ClientId, stream: Stream, bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() > MAX_FEED_BYTES {
            return Err(Error::Limit(format!(
                "feed at most {MAX_FEED_BYTES} bytes at once"
            )));
        }
        if stream == Stream::Stderr {
            let mut inner = self.lock();
            inner.guarded(client, |c, _| c.feed_stderr(bytes))?;
            return Ok(());
        }
        // One stdout feed per client at a time, so its messages are handled in order although
        // they are parsed with no lock held.
        let turn = self
            .lock()
            .clients
            .get(&client)
            .ok_or_else(no_server)?
            .feed_turn
            .clone();
        let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
        // 1. Framing (cheap) under the hub's lock.
        let framed = {
            let mut inner = self.lock();
            inner.guarded(client, |c, _| c.frame(bytes))?.flatten()
        };
        let Some(framed) = framed else {
            return Ok(());
        };
        // 2. Parsing (up to MAX_MESSAGE_BYTES of JSON) with no lock held: typing, diagnostics
        // reads and requests never wait for it.
        #[cfg(feature = "test-lsp")]
        if !framed.bodies.is_empty() {
            self.held();
        }
        let parsed: Vec<_> = framed
            .bodies
            .iter()
            .map(|body| {
                catch_unwind(AssertUnwindSafe(|| rpc::parse(body)))
                    .unwrap_or_else(|_| Err(rpc::ReadError::Protocol("panic".into())))
            })
            .collect();
        drop(framed.bodies);
        // 3. Handling under the lock, against the buffers as they are now, so a publish lands
        // on the text it is about.
        let mut inner = self.lock();
        self.take_in(&mut inner);
        #[cfg(feature = "test-lsp")]
        let panic = std::mem::take(&mut inner.panic_next_feed);
        #[cfg(not(feature = "test-lsp"))]
        let panic = false;
        inner.guarded(client, |c, ctx| {
            if panic {
                panic!("test: panic in feed");
            }
            c.handle_parsed(parsed, framed.read, framed.epoch, ctx)
        })?;
        inner.mark_stops();
        // A client that just became ready opens the buffers.
        self.absorb(&mut inner);
        self.wake(&mut inner);
        Ok(())
    }

    /// Stops a client for a reason the host found (a transport's thread: the machine went
    /// away, its host key changed, its queue overflowed). Not for the person's stop (`stop`).
    /// The client's channel is closed and its requests fail.
    pub fn fail(&self, client: ClientId, reason: StopReason) -> Result<(), Error> {
        if reason == StopReason::User {
            return Err(Error::Invalid("the person's stop is `stop`".into()));
        }
        let mut inner = self.lock();
        inner.guarded(client, |c, ctx| c.stop(reason, ctx))?;
        inner.mark_stops();
        self.wake(&mut inner);
        Ok(())
    }

    /// Up to `max` bytes for the server's input (outbox links; empty for a transport).
    pub fn outbox(&self, client: ClientId, max: usize) -> Result<Vec<u8>, Error> {
        let mut inner = self.lock();
        let c = inner.clients.get_mut(&client).ok_or_else(no_server)?;
        let out = c.outbox(max);
        if c.has_outbox() {
            // More is left: say so again, so a host that reads once per event keeps going.
            inner.events.outbox(client);
            self.wake(&mut inner);
        }
        Ok(out)
    }

    /// The server's process (or channel) ended with `code`. Call it after every byte that
    /// process wrote has been fed: stdout fed after it (while `Restarting`) is ignored. Returns the client's state after
    /// it: `Restarting` (a relaunch follows after the backoff, as `Event::Relaunch` or
    /// `Transport::relaunch`) or `Stopped` (`RestartLimit` on the fourth exit inside
    /// `RESTART_WINDOW_SECS`). A client stopped by the person is forgotten here.
    pub fn exited(&self, client: ClientId, code: Option<i32>) -> Result<ServerState, Error> {
        let mut inner = self.lock();
        inner.guarded(client, |c, ctx| c.exited(code, ctx))?;
        let c = inner.clients.get(&client).ok_or_else(no_server)?;
        let state = c.state.clone();
        if let Some(code) = code {
            let line = format!("[exited {code}]\n");
            if let Some(c) = inner.clients.get_mut(&client) {
                c.tail.push(line.as_bytes());
            }
        }
        if state
            == (ServerState::Stopped {
                reason: StopReason::User,
            })
        {
            inner.clients.remove(&client);
        }
        inner.mark_stops();
        self.wake(&mut inner);
        Ok(state)
    }

    /// Events since the last call, waiting up to `timeout` (at most `MAX_WAIT_MS`) for the
    /// first. Due relaunches happen here. Holds no lock while it sleeps.
    ///
    /// The hooks' notifications go out here: an edit leaves an `Outbox` event for the next
    /// `wait` (which it wakes).
    pub fn wait(&self, timeout: Duration) -> Vec<Event> {
        let timeout = timeout.min(Duration::from_millis(MAX_WAIT_MS));
        let deadline = Instant::now() + timeout;
        loop {
            let (seen, sleep_for) = {
                let mut inner = self.lock();
                // Read before looking, so anything after the look moves it and ends the sleep.
                let seen = *self.wake_gen();
                self.absorb(&mut inner);
                inner.tick();
                let live = inner.clients.values().any(|c| !c.is_stopped());
                self.docs().live = live;
                if !inner.events.is_empty() {
                    // A snapshot, so the hooks never wait while the counts are read.
                    let versions = self.docs().versions();
                    let (mut events, roots) = {
                        let inner = &mut *inner;
                        let events = inner
                            .events
                            .drain(&inner.store, |b| versions.get(&b).copied());
                        let roots: BTreeMap<ClientId, std::path::PathBuf> = inner
                            .clients
                            .values()
                            .map(|c| (c.id, c.spec.paths.local_root().to_path_buf()))
                            .collect();
                        (events, roots)
                    };
                    drop(inner);
                    // Closed files' previews are read with no lock held (Task 7a).
                    locations::fill_previews(&mut events, &roots);
                    return events;
                }
                let clock_now = inner.clock.now();
                (
                    seen,
                    inner
                        .next_due()
                        .map(|due| due.saturating_sub(clock_now).max(Duration::from_millis(1))),
                )
            };
            let now = Instant::now();
            if now >= deadline {
                return Vec::new();
            }
            let mut sleep = deadline - now;
            if let Some(due) = sleep_for {
                sleep = sleep.min(due);
            }
            let generation = self.wake_gen();
            let _ = self
                .ready
                .wait_timeout_while(generation, sleep, |g| *g == seen)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The server's stderr tail and its `showMessage`/`logMessage` lines: at most
    /// `MAX_STDERR_TAIL` bytes, lossy UTF-8.
    pub fn log(&self, client: ClientId) -> Result<String, Error> {
        let inner = self.lock();
        Ok(inner
            .clients
            .get(&client)
            .ok_or_else(no_server)?
            .tail
            .text())
    }

    /// How many more exits of `client` inside `RESTART_WINDOW_SECS` still restart it (0: the
    /// next `exited` stops it with `RestartLimit`). A transport that will report an exit for a
    /// reason of its own past the limit (`fail`) asks first.
    pub fn restarts_left(&self, client: ClientId) -> Result<u32, Error> {
        let inner = self.lock();
        let now = inner.clock.now();
        Ok(inner
            .clients
            .get(&client)
            .ok_or_else(no_server)?
            .restarts_left(now))
    }

    pub fn state(&self, client: ClientId) -> Result<ServerState, Error> {
        let inner = self.lock();
        Ok(inner
            .clients
            .get(&client)
            .ok_or_else(no_server)?
            .state
            .clone())
    }

    /// `(client, server, host, state)` for every client the hub holds.
    pub fn clients(&self) -> Vec<(ClientId, String, Host, ServerState)> {
        let inner = self.lock();
        inner
            .clients
            .values()
            .map(|c| (c.id, c.spec.server.clone(), c.host(), c.state.clone()))
            .collect()
    }

    /// The server's `capabilities` from its `initialize` answer.
    pub fn server_capabilities(&self, client: ClientId) -> Result<Option<Value>, Error> {
        let inner = self.lock();
        Ok(inner
            .clients
            .get(&client)
            .ok_or_else(no_server)?
            .capabilities
            .clone())
    }

    /// `client/registerCapability` registrations recorded (id, method).
    pub fn registrations(&self, client: ClientId) -> Result<Vec<(String, String)>, Error> {
        let inner = self.lock();
        Ok(inner
            .clients
            .get(&client)
            .ok_or_else(no_server)?
            .registrations
            .clone())
    }

    /// Stored diagnostics at `min` or worse, for `path` or every path; the flag says some were
    /// left out. Task 1b wraps this as `Workspace::diagnostics`.
    ///
    /// Short: it takes in the latest edits (to move the diagnostics with them) but sends
    /// nothing, and server messages are parsed outside the hub's lock, so it never waits for a
    /// server. Callers need not hold the workspace.
    pub fn diagnostics(&self, path: Option<&str>, min: Severity) -> (Vec<Diagnostic>, bool) {
        let mut inner = self.lock();
        self.take_in(&mut inner);
        inner.store.list(path, min)
    }

    /// Sends `request` to the first running client that serves the buffer's language, has the
    /// buffer open and says it answers that kind; the answer comes as `Event::Result` (or
    /// `Failed`) with the returned ticket. `noServer` when there is none. The caller has checked
    /// the buffer, revision and positions (`Workspace::lsp_request`).
    pub fn request(&self, request: &LspRequest) -> Result<Ticket, Error> {
        if request
            .kind
            .handle()
            .is_some_and(|h| h.len() > MAX_HANDLE_ID_BYTES)
        {
            return Err(Error::refused(Code::BadRequest, "not a handle"));
        }
        if request
            .kind
            .format_options()
            .is_some_and(|(tab, _)| !(1..=requests::MAX_TAB_SIZE).contains(&tab))
        {
            return Err(Error::refused(Code::BadRequest, "tabSize must be 1 to 16"));
        }
        let mut inner = self.lock();
        self.absorb(&mut inner);
        let doc = inner
            .mirror
            .docs
            .get(&request.buffer)
            .cloned()
            .ok_or_else(|| {
                Error::refused(Code::NoServer, "the file is not open for language servers")
            })?;
        // Checked here, against the hub's own copy of the buffer, so a host can call this
        // without holding the workspace.
        if request.revision != doc.version {
            return Err(Error::Stale {
                expected: request.revision,
                actual: doc.version,
            });
        }
        for at in std::iter::once(request.pos).chain(request.kind.end()) {
            if docs::clamp_pos(&doc.text, at) != Some(at) {
                return Err(Error::refused(
                    Code::OutOfRange,
                    format!("line {} column {} is not in the text", at.line, at.col),
                ));
            }
        }
        if let Some(end) = request.kind.end()
            && (end.line, end.col) < (request.pos.line, request.pos.col)
        {
            return Err(Error::refused(
                Code::BadEdit,
                "the range ends before it starts",
            ));
        }
        let serving: Vec<ClientId> = inner
            .clients
            .values()
            .filter(|c| c.is_running() && c.serves(doc.language))
            .map(|c| c.id)
            .collect();
        if serving.is_empty() {
            return Err(Error::refused(
                Code::NoServer,
                format!("no language server is running for {}", doc.language),
            ));
        }
        let Some(id) = serving
            .iter()
            .copied()
            .find(|id| inner.clients[id].has_open(request.buffer))
        else {
            let why = if !serving.iter().any(|id| inner.clients[id].opens_documents()) {
                "the language server does not take open files"
            } else if doc.text.len() > MAX_SYNC_BYTES
                || serving
                    .iter()
                    .any(|id| inner.clients[id].too_large_for(request.buffer, doc.version))
            {
                "the file is too large for the language server"
            } else if doc.lone_cr {
                "the file has line breaks the language server would count differently"
            } else {
                "the file is not open on the language server (its path can't be named on the machine)"
            };
            return Err(Error::refused(Code::NoServer, why));
        };
        if inner.clients[&id].in_flight() >= MAX_PENDING {
            // The host asked too much at once: refused here, the server is not at fault.
            return Err(Error::Limit(format!(
                "at most {MAX_PENDING} requests wait for a language server"
            )));
        }
        if !inner.clients[&id].supports(request) {
            return Err(Error::refused(
                Code::NoServer,
                format!(
                    "the language server does not answer {}",
                    request.kind.method()
                ),
            ));
        }
        // A resolve sends back the server value its handle stands for: only one this client's
        // own answer gave.
        let held = match request.kind.handle() {
            Some(handle) => Some(inner.externals.held(id, handle).ok_or_else(|| {
                Error::refused(
                    Code::BadRequest,
                    "no such item of this language server's answers",
                )
            })?),
            None => None,
        };
        inner.next_ticket += 1;
        let ticket = inner.next_ticket;
        let sent = inner.guarded(id, |c, ctx| {
            match c.request(ticket, request, &doc, held, ctx) {
                Ok(()) => true,
                Err(reason) => {
                    c.stop(reason, ctx);
                    false
                }
            }
        })?;
        inner.mark_stops();
        self.wake(&mut inner);
        match sent {
            Some(true) => Ok(ticket),
            _ => Err(Error::refused(
                Code::NoServer,
                "the language server stopped",
            )),
        }
    }

    /// Records the build machine a client runs on (`remote::start`), for its peeks, and when
    /// its copy of the project was made (the sync before it started), for its edits.
    pub(crate) fn set_machine(
        &self,
        client: ClientId,
        machine: crate::remote::Machine,
        copied_at: std::time::SystemTime,
    ) {
        let mut inner = self.lock();
        if let Some(c) = inner.clients.get_mut(&client)
            && !c.is_stopped()
        {
            c.copied_at = copied_at;
            inner.externals.set_machine(client, machine);
        }
    }

    /// Records the connection thread of machine client `client` (`remote::start`).
    pub(crate) fn set_finished(&self, client: ClientId, finished: Arc<Finished>) {
        let mut inner = self.lock();
        inner.finished.retain(|_, f| !f.is_set());
        inner.finished.insert(client, finished);
    }

    /// Waits, holding no lock, up to `limit` for `client`'s connection to have closed on its
    /// machine (after `stop`): `true` once its thread is done; `true` at once for a client with
    /// no connection thread (an outbox client, or one already forgotten when it was done).
    /// `noServer` for a client the hub never had.
    pub fn wait_closed(&self, client: ClientId, limit: Duration) -> Result<bool, Error> {
        let finished = {
            let inner = self.lock();
            match inner.finished.get(&client) {
                Some(f) => f.clone(),
                None if client != 0 && client <= inner.next_client => {
                    return Ok(true);
                }
                None => return Err(no_server()),
            }
        };
        Ok(finished.wait(limit))
    }

    /// The connection threads not done yet (for a project close to wait on after it drops the
    /// hub, which closes them).
    pub fn open_connections(&self) -> Vec<Arc<Finished>> {
        self.lock()
            .finished
            .values()
            .filter(|f| !f.is_set())
            .cloned()
            .collect()
    }

    /// Runs `f` on the held tokens, handles and edits, with whether a client is running.
    pub(crate) fn with_externals<T>(
        &self,
        f: impl FnOnce(&mut results::Externals, &dyn Fn(ClientId) -> bool) -> T,
    ) -> T {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let clients = &inner.clients;
        let running = |c: ClientId| clients.get(&c).is_some_and(|c| c.is_running());
        f(&mut inner.externals, &running)
    }

    /// The machine and path behind a peek token: only a token this hub minted for an `External`
    /// location in a definition or references answer of `client`, while `client` runs.
    /// `noServer` when the client is not running; `badRequest` for any other token.
    pub(crate) fn peek_target(
        &self,
        client: ClientId,
        token: &str,
    ) -> Result<(crate::remote::Machine, String), Error> {
        let inner = self.lock();
        if !inner.clients.get(&client).is_some_and(|c| c.is_running()) {
            return Err(Error::refused(
                Code::NoServer,
                "the language server that gave this result is not running",
            ));
        }
        inner.externals.lookup(client, token).ok_or_else(|| {
            Error::refused(
                Code::BadRequest,
                "no such result of this language server to show",
            )
        })
    }

    /// Cancels a request: `$/cancelRequest` goes to its server and no event follows for the
    /// ticket. A ticket already answered (or unknown) is left alone.
    pub fn cancel(&self, ticket: Ticket) -> Result<(), Error> {
        let mut inner = self.lock();
        let ids: Vec<ClientId> = inner.clients.keys().copied().collect();
        for id in ids {
            if inner.guarded(id, |c, ctx| c.cancel(ticket, ctx))? == Some(true) {
                break;
            }
        }
        inner.mark_stops();
        self.wake(&mut inner);
        Ok(())
    }

    // ---- the workspace's hooks: the document table only, never the main lock ----

    /// A buffer opened (`language` is its LSP id).
    pub(crate) fn doc_opened(
        &self,
        buffer: u64,
        rel: String,
        language: &'static str,
        revision: u64,
        text: Rope,
    ) {
        self.docs().opened(buffer, rel, language, revision, text);
        self.poke();
    }

    /// A buffer moved to `revision` with `text`, by `steps` (what each revision did).
    pub(crate) fn doc_changed(&self, buffer: u64, revision: u64, text: Rope, steps: Vec<Step>) {
        self.docs().changed(buffer, revision, text, steps);
        self.poke();
    }

    /// A save of `buffer` finished writing.
    pub(crate) fn doc_saved(&self, buffer: u64) {
        self.docs().saved(buffer);
        self.poke();
    }

    /// A buffer's file was renamed or moved.
    pub(crate) fn doc_moved(&self, buffer: u64, rel: String, language: &'static str) {
        self.docs().moved(buffer, rel, language);
        self.poke();
    }

    pub(crate) fn doc_closed(&self, buffer: u64) {
        self.docs().closed(buffer);
        self.poke();
    }

    /// About how many bytes the hub holds for its clients, diagnostics and events (tests).
    pub fn memory_bytes(&self) -> usize {
        let inner = self.lock();
        inner.clients.values().map(Client::memory).sum::<usize>()
            + inner.store.bytes()
            + inner.events.len() * std::mem::size_of::<Event>()
            + inner.events.path_bytes()
    }

    /// Events dropped to keep the queue under `MAX_EVENTS`, and messages dropped as unusable,
    /// since the hub began.
    pub fn dropped(&self) -> (u64, u64) {
        let inner = self.lock();
        let messages =
            inner.clients.values().map(|c| c.dropped).sum::<u64>() + inner.store.dropped_paths;
        (inner.events.dropped, messages)
    }

    /// Tests only (feature `test-lsp`): the next stdout `feed` stops where it parses until the
    /// returned hold is released.
    #[cfg(feature = "test-lsp")]
    #[doc(hidden)]
    pub fn __hold_next_parse(&self) -> ParseHold {
        let hold = ParseHold::default();
        *self.hold.lock().unwrap_or_else(|e| e.into_inner()) = Some(hold.clone());
        hold
    }

    #[cfg(feature = "test-lsp")]
    fn held(&self) {
        let hold = self.hold.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(hold) = hold {
            hold.hold();
        }
    }

    /// Tests only (feature `test-lsp`): the next `feed` panics inside the client's handler.
    #[cfg(feature = "test-lsp")]
    #[doc(hidden)]
    pub fn __panic_next_feed(&self) {
        self.lock().panic_next_feed = true;
    }
}

/// Tests only (feature `test-lsp`): see `LspHub::__hold_next_parse`.
#[cfg(feature = "test-lsp")]
#[derive(Clone, Default)]
pub struct ParseHold(Arc<(Mutex<u8>, Condvar)>);

#[cfg(feature = "test-lsp")]
impl ParseHold {
    fn hold(&self) {
        let (state, changed) = &*self.0;
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        if *s == 0 {
            *s = 1;
        }
        changed.notify_all();
        while *s == 1 {
            s = changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until a parse is held (true) or `limit` passes (false).
    pub fn wait_holding(&self, limit: Duration) -> bool {
        let (state, changed) = &*self.0;
        let s = state.lock().unwrap_or_else(|e| e.into_inner());
        let (s, _) = changed
            .wait_timeout_while(s, limit, |s| *s == 0)
            .unwrap_or_else(|e| e.into_inner());
        *s == 1
    }

    pub fn release(&self) {
        let (state, changed) = &*self.0;
        *state.lock().unwrap_or_else(|e| e.into_inner()) = 2;
        changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The buffer never holds a lone `\r` today (it writes line breaks in its own ending), so
    /// the guard is reached through the hook directly: such a text is not opened on a server,
    /// and opens once it is gone.
    #[test]
    fn lone_cr_text_is_not_opened() {
        let root = std::path::PathBuf::from("/work/demo");
        let spec = ClientSpec {
            server: "fake".into(),
            host: Host::Device,
            languages: vec!["python".into()],
            paths: PathMap::new(root.clone(), vec![root.display().to_string()]).unwrap(),
            settings: None,
            initialization_options: None,
            launch: Launch::default(),
        };
        let hub = LspHub::new();
        let client = hub.start(spec, Link::Outbox).unwrap();
        hub.outbox(client, usize::MAX).unwrap();
        let answer = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"capabilities":
            {"textDocumentSync": {"openClose": true, "change": 2}}}});
        hub.feed(client, Stream::Stdout, &rpc::frame(&answer))
            .unwrap();
        hub.doc_opened(7, "cr.py".into(), "python", 0, Rope::from("a\rb\n"));
        hub.doc_opened(8, "ok.py".into(), "python", 0, Rope::from("x\r\n"));
        hub.wait(Duration::ZERO);
        let sent = String::from_utf8(hub.outbox(client, usize::MAX).unwrap()).unwrap();
        assert!(sent.contains("ok.py") && !sent.contains("cr.py"), "{sent}");
        hub.doc_changed(7, 1, Rope::from("a b\n"), vec![Step::Full]);
        hub.wait(Duration::ZERO);
        let sent = String::from_utf8(hub.outbox(client, usize::MAX).unwrap()).unwrap();
        assert!(
            sent.contains("textDocument/didOpen") && sent.contains("cr.py"),
            "{sent}"
        );
    }
}
