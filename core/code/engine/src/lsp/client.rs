//! One language-server client: its framing, handshake, server-to-client requests, stderr
//! tail and restart bookkeeping. Written for Senko. Every method runs under the hub's lock and
//! never calls into the workspace.

use super::{
    ClientId, ClientSpec, Host, INITIALIZE_TIMEOUT_MS, Link, MAX_OUTBOX_BYTES, MAX_PENDING,
    MAX_PROGRESS_TOKENS, MAX_REGISTRATIONS, MAX_SEND_BYTES, MAX_STDERR_TAIL, MAX_TITLE_BYTES,
    RESTART_LIMIT, RESTART_WINDOW_SECS, ServerState, StopReason, Ticket, Transport,
    apply::Baseline,
    diagnostics::{self, Store},
    docs::{self, Doc, MAX_SYNC_BYTES, Mirror, Taken},
    events::{DiagnosticsSource, Event, Queue},
    requests::{LspKind, LspRequest},
    results::{self, Externals, Shaping},
    rpc::{self, Message, ReadError, RpcId},
};
use crate::workspace::Pos;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    time::{Duration, SystemTime},
};

/// Restart delays after the first, second and third exit inside `RESTART_WINDOW_SECS`.
pub const RESTART_DELAYS_SECS: [u64; RESTART_LIMIT as usize] = [1, 4, 16];
/// Longest `window/showMessage` / `logMessage` text put in the tail.
pub const MAX_LOG_MESSAGE_BYTES: usize = 4 << 10;
/// Most `workspace/configuration` items answered in one request.
pub const MAX_CONFIGURATION_ITEMS: usize = 64;

/// What the hub holds while it runs: its events and diagnostics, and the time.
pub(crate) struct Ctx<'a> {
    pub events: &'a mut Queue,
    pub store: &'a mut Store,
    /// The open buffers as of the hub's last look (`LspHub::absorb`).
    pub mirror: &'a Mirror,
    /// The peek tokens answers mint (`results.rs`).
    pub externals: &'a mut Externals,
    pub now: Duration,
}

#[derive(Debug, Clone, PartialEq)]
enum Pending {
    Initialize {
        deadline: Duration,
    },
    Shutdown,
    Request {
        ticket: Ticket,
        buffer: u64,
        revision: u64,
        /// The request's method: how its answer is shaped.
        method: &'static str,
        /// What else its answer is shaped with.
        ask: Box<Asked>,
        deadline: Duration,
    },
}

impl Pending {
    fn deadline(&self) -> Option<Duration> {
        match self {
            Pending::Initialize { deadline } | Pending::Request { deadline, .. } => Some(*deadline),
            Pending::Shutdown => None,
        }
    }
}

/// What a request's answer is shaped with, besides its method.
#[derive(Debug, Clone, PartialEq)]
struct Asked {
    /// Where it was asked (a completion item's range must hold it).
    pos: Pos,
    /// The code-action kinds asked for.
    only: Vec<String>,
    /// For a kind whose answer may hold a workspace edit: what the server knew then.
    baseline: Option<Baseline>,
}

/// A document this client has open on its server: under which URI, at which version, and how
/// many of its saves the server was told about.
#[derive(Debug, Clone)]
struct Opened {
    uri: String,
    version: u64,
    saves: u64,
}

/// How the server wants documents synced (`textDocumentSync`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct SyncKind {
    open_close: bool,
    /// 0 none, 1 whole text, 2 incremental. (A server's `save` option is not read: no
    /// `didSave` is ever sent.)
    change: u64,
}

/// Longest `Failed` reason built from a server's error message.
const MAX_FAILED_REASON_BYTES: usize = rpc::MAX_ERROR_MESSAGE_BYTES;
/// Most diagnostics sent as a code action's context.
const MAX_CONTEXT_DIAGNOSTICS: usize = 100;

enum Wire {
    Outbox(VecDeque<u8>),
    Transport(Box<dyn Transport>),
}

/// A bounded byte tail.
#[derive(Debug, Default)]
pub(crate) struct Tail {
    bytes: VecDeque<u8>,
}

impl Tail {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let bytes = &bytes[bytes.len().saturating_sub(MAX_STDERR_TAIL)..];
        let over = (self.bytes.len() + bytes.len()).saturating_sub(MAX_STDERR_TAIL);
        self.bytes.drain(..over);
        self.bytes.extend(bytes);
    }

    /// Lossy UTF-8, starting at a character boundary.
    pub(crate) fn text(&self) -> String {
        let (a, b) = self.bytes.as_slices();
        let mut all = Vec::with_capacity(a.len() + b.len());
        all.extend_from_slice(a);
        all.extend_from_slice(b);
        let skip = all
            .iter()
            .take(3)
            .take_while(|&&b| (0x80..0xc0).contains(&b))
            .count();
        String::from_utf8_lossy(&all[skip..]).into_owned()
    }

    pub(crate) fn len(&self) -> usize {
        self.bytes.len()
    }
}

/// Complete message bodies framed from one feed (see `Client::frame`).
pub(crate) struct Framed {
    pub bodies: Vec<Vec<u8>>,
    pub read: Result<(), ReadError>,
    pub epoch: u64,
}

pub(crate) struct Client {
    pub id: ClientId,
    pub spec: ClientSpec,
    pub state: ServerState,
    wire: Wire,
    reader: rpc::Reader,
    pub tail: Tail,
    next_id: i64,
    pending: HashMap<i64, Pending>,
    /// The server's `capabilities` from `initialize` (Task 1b reads them).
    pub capabilities: Option<Value>,
    /// `client/registerCapability` registrations: id → method. Recorded only.
    pub registrations: Vec<(String, String)>,
    progress: HashSet<String>,
    /// When the server exited, inside the restart window.
    exits: VecDeque<Duration>,
    pub relaunch_at: Option<Duration>,
    /// Messages dropped as unusable (unknown response ids, bad params), since start.
    pub dropped: u64,
    /// Documents open on the server (by buffer).
    open: BTreeMap<u64, Opened>,
    /// The `Docs` generation the open documents match; `None` until the first sync.
    synced_gen: Option<u64>,
    /// Ids of requests cancelled or timed out, whose late answers are swallowed.
    cancelled: HashSet<i64>,
    /// Moves on every exit: messages framed from the process before are dropped.
    epoch: u64,
    /// One stdout feed at a time per client (framing, parsing and handling stay in order
    /// though the parse runs without the hub's lock).
    pub(crate) feed_turn: std::sync::Arc<std::sync::Mutex<()>>,
    /// Buffers whose text at that version was too large to send: not serialised again.
    too_large: HashMap<u64, u64>,
    /// The order clients were stopped in, to forget the oldest first.
    pub stopped_seq: u64,
    /// When the server's copy of the project was made (the sync before its start; its start
    /// when no sync is known): a closed file changed since is stale for its edits.
    pub copied_at: SystemTime,
}

impl Client {
    pub(crate) fn new(id: ClientId, spec: ClientSpec, link: Link) -> Client {
        Client {
            id,
            spec,
            state: ServerState::Starting,
            wire: match link {
                Link::Outbox => Wire::Outbox(VecDeque::new()),
                Link::Transport(t) => Wire::Transport(t),
            },
            reader: rpc::Reader::new(),
            tail: Tail::default(),
            next_id: 0,
            pending: HashMap::new(),
            capabilities: None,
            registrations: Vec::new(),
            progress: HashSet::new(),
            exits: VecDeque::new(),
            relaunch_at: None,
            dropped: 0,
            stopped_seq: 0,
            open: BTreeMap::new(),
            synced_gen: None,
            cancelled: HashSet::new(),
            epoch: 0,
            feed_turn: Default::default(),
            too_large: HashMap::new(),
            copied_at: SystemTime::now(),
        }
    }

    /// Ready for requests and document notifications.
    pub(crate) fn is_running(&self) -> bool {
        matches!(
            self.state,
            ServerState::Ready | ServerState::Indexing { .. }
        )
    }

    /// Running, and its documents are not yet in line with generation `generation`.
    pub(crate) fn needs_sync(&self, generation: u64) -> bool {
        self.is_running() && self.synced_gen != Some(generation)
    }

    pub(crate) fn serves(&self, language: &str) -> bool {
        self.spec.languages.iter().any(|l| l == language)
    }

    /// Whether the server takes document notifications (`textDocumentSync.openClose`).
    pub(crate) fn opens_documents(&self) -> bool {
        self.sync_kind().open_close
    }

    /// Requests in flight.
    pub(crate) fn in_flight(&self) -> usize {
        self.pending.len()
    }

    /// Whether `buffer`'s text at `version` was too large to send to this server.
    pub(crate) fn too_large_for(&self, buffer: u64, version: u64) -> bool {
        self.too_large.get(&buffer) == Some(&version)
    }

    pub(crate) fn has_open(&self, buffer: u64) -> bool {
        self.open.contains_key(&buffer)
    }

    /// Whether the server said it answers `request`.
    pub(crate) fn supports(&self, request: &LspRequest) -> bool {
        self.capabilities
            .as_ref()
            .is_some_and(|c| request.kind.supported(c))
    }

    fn sync_kind(&self) -> SyncKind {
        let none = SyncKind {
            open_close: false,
            change: 0,
        };
        match self
            .capabilities
            .as_ref()
            .and_then(|c| c.get("textDocumentSync"))
        {
            Some(Value::Number(n)) => {
                let change = n.as_u64().filter(|k| *k <= 2).unwrap_or(0);
                SyncKind {
                    open_close: change > 0,
                    change,
                }
            }
            Some(Value::Object(o)) => SyncKind {
                open_close: o.get("openClose") == Some(&Value::Bool(true)),
                change: o
                    .get("change")
                    .and_then(Value::as_u64)
                    .filter(|k| *k <= 2)
                    .unwrap_or(0),
            },
            _ => none,
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        matches!(self.state, ServerState::Stopped { .. })
    }

    pub(crate) fn host(&self) -> Host {
        self.spec.host.clone()
    }

    pub(crate) fn memory(&self) -> usize {
        let wire = match &self.wire {
            Wire::Outbox(b) => b.capacity(),
            Wire::Transport(_) => 0,
        };
        std::mem::size_of::<Client>() + wire + self.reader.buffered() + self.tail.len()
    }

    fn set_state(&mut self, state: ServerState, ctx: &mut Ctx) {
        if self.state == state {
            return;
        }
        self.state = state.clone();
        ctx.events.push(Event::State {
            client: self.id,
            server: self.spec.server.clone(),
            host: self.host(),
            state,
        });
    }

    /// Queues one message for the server.
    fn send(&mut self, message: &Value, ctx: &mut Ctx) -> Result<(), StopReason> {
        let frame = rpc::frame(message);
        // Never more than a server is allowed to send back; whole texts go through
        // `send_doc`, which checks first, so this is the last guard, and a transport can rely
        // on it.
        if frame.len() > MAX_SEND_BYTES {
            return Err(StopReason::Flood);
        }
        self.send_frame(frame, ctx)
    }

    /// Sends a document notification; `Ok(false)` (nothing sent) when it is too large.
    fn send_doc(&mut self, message: &Value, ctx: &mut Ctx) -> Result<bool, StopReason> {
        let frame = rpc::frame(message);
        if frame.len() > MAX_SEND_BYTES {
            return Ok(false);
        }
        self.send_frame(frame, ctx).map(|()| true)
    }

    fn send_frame(&mut self, frame: Vec<u8>, ctx: &mut Ctx) -> Result<(), StopReason> {
        match &mut self.wire {
            Wire::Outbox(bytes) => {
                // A server that stops reading its input is as stuck as one that floods.
                if bytes.len() + frame.len() > MAX_OUTBOX_BYTES {
                    return Err(StopReason::Flood);
                }
                bytes.extend(frame);
                ctx.events.outbox(self.id);
                Ok(())
            }
            Wire::Transport(t) => t.send(frame).map_err(|e| {
                StopReason::MachineUnreachable(rpc::cut(&e.to_string(), MAX_TITLE_BYTES))
            }),
        }
    }

    fn send_request(
        &mut self,
        method: &str,
        params: Value,
        pending: Pending,
        ctx: &mut Ctx,
    ) -> Result<(), StopReason> {
        if self.pending.len() >= MAX_PENDING {
            return Err(StopReason::Protocol("too many requests in flight".into()));
        }
        self.next_id += 1;
        let id = self.next_id;
        self.send(&rpc::request(id, method, params), ctx)?;
        self.pending.insert(id, pending);
        Ok(())
    }

    /// Sends `initialize` and enters `Starting`. The server is taken to have no document open.
    pub(crate) fn begin(&mut self, ctx: &mut Ctx) {
        self.set_state(ServerState::Starting, ctx);
        self.open.clear();
        self.synced_gen = None;
        self.cancelled.clear();
        self.too_large.clear();
        let params = super::capabilities::initialize_params(
            self.spec.paths.root_uri().as_str(),
            self.spec.initialization_options.clone(),
        );
        let deadline = ctx.now + Duration::from_millis(INITIALIZE_TIMEOUT_MS);
        let result = match params {
            Some(params) => {
                self.send_request("initialize", params, Pending::Initialize { deadline }, ctx)
            }
            None => Err(StopReason::InitializeFailed(
                "the project root is not a file URI".into(),
            )),
        };
        if let Err(reason) = result {
            self.stop(reason, ctx);
        }
    }

    /// Stops the client: no more messages are read or sent (a `User` stop still sends
    /// `shutdown`, then `exit` when it is answered). Its diagnostics are cleared and its
    /// requests in flight dropped. The host ends the process when it sees `Stopped` (after 2 s
    /// for a `User` stop).
    pub(crate) fn stop(&mut self, reason: StopReason, ctx: &mut Ctx) {
        if self.is_stopped() {
            return;
        }
        self.relaunch_at = None;
        self.progress.clear();
        self.fail_requests("the language server stopped", ctx);
        self.pending.clear();
        self.open.clear();
        self.reader.reset();
        for path in ctx.store.clear_client(self.id) {
            ctx.events
                .diagnostics(path, DiagnosticsSource::Cleared, None);
        }
        let dead = matches!(self.state, ServerState::Restarting { .. });
        if reason == StopReason::User && !dead {
            let sent = self.send_request("shutdown", Value::Null, Pending::Shutdown, ctx);
            if sent.is_err() {
                self.close_wire(ctx);
            } else if let Wire::Transport(t) = &mut self.wire {
                t.stopping();
            }
        } else {
            self.close_wire(ctx);
        }
        self.set_state(ServerState::Stopped { reason }, ctx);
    }

    fn close_wire(&mut self, ctx: &mut Ctx) {
        match &mut self.wire {
            Wire::Outbox(bytes) => {
                *bytes = VecDeque::new();
                ctx.events.forget_outbox(self.id);
            }
            Wire::Transport(t) => t.close(),
        }
    }

    pub(crate) fn outbox(&mut self, max: usize) -> Vec<u8> {
        match &mut self.wire {
            Wire::Outbox(bytes) => {
                let n = bytes.len().min(max);
                let out: Vec<u8> = bytes.drain(..n).collect();
                if bytes.is_empty() && bytes.capacity() > (64 << 10) {
                    *bytes = VecDeque::new();
                }
                out
            }
            Wire::Transport(_) => Vec::new(),
        }
    }

    pub(crate) fn has_outbox(&self) -> bool {
        matches!(&self.wire, Wire::Outbox(b) if !b.is_empty())
    }

    /// Stderr goes to the log tail.
    pub(crate) fn feed_stderr(&mut self, bytes: &[u8]) {
        self.tail.push(bytes);
    }

    /// Whether stdout is read at all now: not while restarting (late bytes from the process
    /// that exited are never answered, so the relaunched one gets `initialize` first), and
    /// after a stop only while a `User` stop waits for the answer to `shutdown`.
    fn reads_stdout(&self) -> bool {
        match &self.state {
            ServerState::Restarting { .. } => false,
            ServerState::Stopped {
                reason: StopReason::User,
            } => self.pending.values().any(|p| *p == Pending::Shutdown),
            ServerState::Stopped { .. } => false,
            _ => true,
        }
    }

    /// First step of reading stdout, under the hub's lock: the framing only (cheap). Returns the
    /// complete message bodies, how the framing ended, and which process they came from; `None`
    /// when stdout is not read now. The bodies are parsed with no lock held, then handed to
    /// `handle_parsed`.
    pub(crate) fn frame(&mut self, bytes: &[u8]) -> Option<Framed> {
        if !self.reads_stdout() {
            return None;
        }
        let mut bodies = Vec::new();
        let read = self.reader.push(bytes, &mut bodies);
        Some(Framed {
            bodies,
            read,
            epoch: self.epoch,
        })
    }

    /// Last step of reading stdout, under the hub's lock: handles the parsed messages in order,
    /// then the framing's end. Dropped if the process changed or stdout is no longer read.
    pub(crate) fn handle_parsed(
        &mut self,
        parsed: Vec<Result<Message, ReadError>>,
        read: Result<(), ReadError>,
        epoch: u64,
        ctx: &mut Ctx,
    ) {
        if epoch != self.epoch {
            return;
        }
        for message in parsed {
            if !self.reads_stdout() {
                return;
            }
            let user_stop = self.is_stopped();
            match message {
                Ok(message) if user_stop => self.after_stop(message, ctx),
                Ok(message) => self.handle(message, ctx),
                Err(ReadError::Protocol(why)) => self.stop(StopReason::Protocol(why), ctx),
                Err(ReadError::Flood) => self.stop(StopReason::Flood, ctx),
            }
        }
        if !self.reads_stdout() || self.is_stopped() {
            return;
        }
        match read {
            Ok(()) => {}
            Err(ReadError::Protocol(why)) => self.stop(StopReason::Protocol(why), ctx),
            Err(ReadError::Flood) => self.stop(StopReason::Flood, ctx),
        }
    }

    /// After a `User` stop only the answer to `shutdown` counts: it sends `exit`.
    fn after_stop(&mut self, message: Message, ctx: &mut Ctx) {
        if let Message::Response {
            id: Some(RpcId::Number(n)),
            ..
        } = message
            && self.pending.get(&n) == Some(&Pending::Shutdown)
        {
            self.pending.remove(&n);
            let _ = self.send(&rpc::notification("exit", Value::Null), ctx);
            if let Wire::Transport(t) = &mut self.wire {
                t.close();
            }
        }
    }

    fn handle(&mut self, message: Message, ctx: &mut Ctx) {
        match message {
            Message::Response { id, outcome } => self.answered(id, outcome, ctx),
            Message::Request { id, method, params } => {
                let reply = self.server_request(&method, &params);
                let message = match reply {
                    Ok(result) => rpc::response(&id, result),
                    Err((code, text)) => rpc::error_response(&id, code, text),
                };
                if let Err(reason) = self.send(&message, ctx) {
                    self.stop(reason, ctx);
                }
            }
            Message::Notification { method, params } => self.notified(&method, &params, ctx),
        }
    }

    fn answered(
        &mut self,
        id: Option<RpcId>,
        outcome: Result<Value, rpc::ResponseError>,
        ctx: &mut Ctx,
    ) {
        let Some(RpcId::Number(n)) = id else {
            self.dropped += 1;
            return;
        };
        match self.pending.remove(&n) {
            Some(Pending::Initialize { .. }) => match outcome {
                Ok(result) => self.initialized(result, ctx),
                Err(e) => self.stop(
                    StopReason::InitializeFailed(rpc::cut(&e.message, MAX_TITLE_BYTES)),
                    ctx,
                ),
            },
            // Answered only after a `User` stop (`after_stop`).
            Some(Pending::Shutdown) => {}
            Some(Pending::Request {
                ticket,
                buffer,
                revision,
                method,
                ask,
                ..
            }) => match outcome {
                // The file closed meanwhile: nothing to clamp the answer into, so it is dropped
                // as stale (4a/5a review m2), never passed on unclamped.
                Ok(_) if !ctx.mirror.docs.contains_key(&buffer) => {
                    ctx.events.push(Event::Failed {
                        ticket,
                        reason: "stale: the file closed".into(),
                    });
                }
                Ok(result) => {
                    let doc = ctx.mirror.docs.get(&buffer);
                    let stale = doc.map(|d| d.version) != Some(revision);
                    // Untrusted: capped, clamped and its paths mapped before the host sees it.
                    let mut shaping = Shaping {
                        client: self.id,
                        method,
                        pos: Some(ask.pos),
                        only: &ask.only,
                        resolve_actions: self.capabilities.as_ref().is_some_and(|c| {
                            c.get("codeActionProvider")
                                .and_then(|p| p.get("resolveProvider"))
                                == Some(&Value::Bool(true))
                        }),
                        baseline: ask.baseline.as_ref(),
                        paths: &self.spec.paths,
                        doc: doc.map(|d| (d.rel.as_str(), &d.text)),
                        mirror: Some(ctx.mirror),
                        externals: ctx.externals,
                    };
                    match results::shape(result, &mut shaping) {
                        Ok((result, dropped)) => {
                            self.dropped += dropped;
                            ctx.events.result(
                                buffer,
                                Event::Result {
                                    client: self.id,
                                    ticket,
                                    revision,
                                    stale,
                                    result,
                                },
                            );
                        }
                        Err(reason) => ctx.events.push(Event::Failed { ticket, reason }),
                    }
                }
                Err(e) => {
                    let reason = match e.code {
                        rpc::REQUEST_CANCELLED => "cancelled by the language server".to_string(),
                        rpc::CONTENT_MODIFIED => "the text changed".to_string(),
                        code => format!(
                            "error {code}: {}",
                            rpc::cut(&e.message, MAX_FAILED_REASON_BYTES)
                        ),
                    };
                    ctx.events.push(Event::Failed { ticket, reason });
                }
            },
            // A request cancelled or timed out: its answer is expected, and nobody waits for it.
            None if self.cancelled.remove(&n) => {}
            None => self.dropped += 1,
        }
    }

    fn initialized(&mut self, result: Value, ctx: &mut Ctx) {
        let Some(capabilities) = result
            .get("capabilities")
            .filter(|c| c.is_object())
            .cloned()
        else {
            self.stop(
                StopReason::InitializeFailed("no capabilities in the answer".into()),
                ctx,
            );
            return;
        };
        // Senko offers UTF-16 only; a server that picks anything else would misplace every
        // position.
        if let Some(encoding) = capabilities.get("positionEncoding")
            && encoding != "utf-16"
        {
            let shown = rpc::cut(&encoding.to_string(), MAX_TITLE_BYTES);
            self.stop(
                StopReason::InitializeFailed(format!("position encoding {shown}")),
                ctx,
            );
            return;
        }
        self.capabilities = Some(capabilities);
        if let Err(reason) = self.send(&rpc::notification("initialized", json!({})), ctx) {
            self.stop(reason, ctx);
            return;
        }
        self.set_state(ServerState::Ready, ctx);
    }

    /// The answer to a server-to-client request: a result, or an error code and message.
    fn server_request(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<Value, (i64, &'static str)> {
        match method {
            "window/workDoneProgress/create" => Ok(Value::Null),
            "workspace/configuration" => {
                let items = params
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or((rpc::INVALID_PARAMS, "no items"))?;
                if items.len() > MAX_CONFIGURATION_ITEMS {
                    return Err((rpc::INVALID_PARAMS, "too many items"));
                }
                Ok(Value::Array(
                    items
                        .iter()
                        .map(|item| self.setting(item.get("section").and_then(Value::as_str)))
                        .collect(),
                ))
            }
            "client/registerCapability" => {
                let list = params
                    .get("registrations")
                    .and_then(Value::as_array)
                    .ok_or((rpc::INVALID_PARAMS, "no registrations"))?;
                for r in list {
                    if self.registrations.len() >= MAX_REGISTRATIONS {
                        break;
                    }
                    let id = r.get("id").and_then(Value::as_str).unwrap_or("");
                    let method = r.get("method").and_then(Value::as_str).unwrap_or("");
                    self.registrations.push((
                        rpc::cut(id, rpc::MAX_ID_BYTES),
                        rpc::cut(method, rpc::MAX_METHOD_BYTES),
                    ));
                }
                Ok(Value::Null)
            }
            "client/unregisterCapability" => {
                let list = params
                    .get("unregisterations")
                    .or_else(|| params.get("unregistrations"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for r in list {
                    if let Some(id) = r.get("id").and_then(Value::as_str) {
                        self.registrations.retain(|(i, _)| i != id);
                    }
                }
                Ok(Value::Null)
            }
            "workspace/workspaceFolders" => Ok(super::capabilities::initialize_params(
                self.spec.paths.root_uri().as_str(),
                None,
            )
            .map(|p| p["workspaceFolders"].clone())
            .unwrap_or(Value::Null)),
            // Never applied (Task 8a ruling): no window, no ticket. A server's edits reach files
            // only as held edits in its answers, previewed and applied by the person.
            "workspace/applyEdit" => Ok(
                json!({"applied": false, "failureReason": "Senko applies edits only from the person's own action"}),
            ),
            // Never shown: the message goes to the log, and no action is chosen.
            "window/showMessageRequest" => {
                self.log_message("showMessageRequest", params);
                Ok(Value::Null)
            }
            "window/showDocument" => Ok(json!({"success": false})),
            _ => Err((rpc::METHOD_NOT_FOUND, "method not found")),
        }
    }

    /// `settings[section]` with a dotted section walked as a path; the whole settings for no
    /// section; `null` when absent.
    fn setting(&self, section: Option<&str>) -> Value {
        let Some(settings) = &self.spec.settings else {
            return Value::Null;
        };
        let Some(section) = section.filter(|s| !s.is_empty()) else {
            return settings.clone();
        };
        if let Some(v) = settings.get(section) {
            return v.clone();
        }
        let mut at = settings;
        for part in section.split('.') {
            match at.get(part) {
                Some(v) => at = v,
                None => return Value::Null,
            }
        }
        at.clone()
    }

    fn log_message(&mut self, kind: &str, params: &Value) {
        let level = params.get("type").and_then(Value::as_u64).unwrap_or(0);
        let text = params.get("message").and_then(Value::as_str).unwrap_or("");
        let line = format!(
            "[{kind} {level}] {}\n",
            rpc::cut(text, MAX_LOG_MESSAGE_BYTES)
        );
        self.tail.push(line.as_bytes());
    }

    fn notified(&mut self, method: &str, params: &Value, ctx: &mut Ctx) {
        match method {
            // Never the UI or the model: the log the person may open in the server sheet.
            "window/showMessage" => self.log_message("showMessage", params),
            "window/logMessage" => self.log_message("logMessage", params),
            "$/progress" => self.progressed(params, ctx),
            "textDocument/publishDiagnostics" => {
                match diagnostics::read_publish(&self.spec.paths, params) {
                    Some((path, mut list, truncated, version)) => {
                        // An open file's positions are clamped to its text now; a publish for a
                        // version the buffer has moved past is stale at once.
                        if let Some(doc) = ctx.mirror.by_path(&path) {
                            list.retain_mut(|d| docs::clamp(d, &doc.text));
                            if version.is_some_and(|v| v != doc.version) {
                                list.iter_mut().for_each(|d| d.stale = true);
                            }
                        }
                        // No version from the server: the last one this client SENT it for the file
                        // (never a newer revision the engine holds but hasn't sent); none when the
                        // file isn't open on this server.
                        let sent = ctx
                            .mirror
                            .by_path
                            .get(&path)
                            .and_then(|b| self.open.get(b))
                            .map(|o| o.version);
                        // The server's own version is never taken above what was sent (final
                        // review I1): a higher one is clamped to the last version sent; none
                        // counts for a file not open on this server.
                        let published = match (version, sent) {
                            (Some(v), Some(s)) => Some(v.min(s)),
                            (_, sent) => sent,
                        };
                        // An empty list for a path the store does not hold changes nothing: it
                        // is reported only for a file open on this server (so a clean file's
                        // report can settle), never for any path a server names.
                        let quiet =
                            list.is_empty() && !ctx.store.holds(&path) && published.is_none();
                        if ctx.store.publish(self.id, &path, list, truncated)
                            && !quiet
                            && !ctx.events.publish(self.id, path, published)
                        {
                            // More new paths than `MAX_EVENTS` since the last wait.
                            self.stop(StopReason::Flood, ctx);
                        }
                    }
                    None => self.dropped += 1,
                }
            }
            _ => {}
        }
    }

    fn progressed(&mut self, params: &Value, ctx: &mut Ctx) {
        if !matches!(
            self.state,
            ServerState::Ready | ServerState::Indexing { .. }
        ) {
            return;
        }
        let token = match params.get("token") {
            Some(Value::String(s)) => rpc::cut(s, rpc::MAX_ID_BYTES),
            Some(Value::Number(n)) => n.to_string(),
            _ => return,
        };
        let value = params.get("value").cloned().unwrap_or(Value::Null);
        let percent = value
            .get("percentage")
            .and_then(Value::as_u64)
            .map(|p| p.min(100) as u8);
        match value.get("kind").and_then(Value::as_str) {
            Some("begin") => {
                if self.progress.len() >= MAX_PROGRESS_TOKENS && !self.progress.contains(&token) {
                    return;
                }
                self.progress.insert(token);
                let title = rpc::cut(
                    value.get("title").and_then(Value::as_str).unwrap_or(""),
                    MAX_TITLE_BYTES,
                );
                self.set_state(ServerState::Indexing { title, percent }, ctx);
            }
            Some("report") if self.progress.contains(&token) => {
                if let ServerState::Indexing { title, .. } = &self.state {
                    let title = title.clone();
                    self.set_state(ServerState::Indexing { title, percent }, ctx);
                }
            }
            Some("end") => {
                let ended = self.progress.remove(&token);
                if ended && self.progress.is_empty() {
                    self.set_state(ServerState::Ready, ctx);
                }
            }
            _ => {}
        }
    }

    /// How many more exits inside the restart window still restart (0: the next one stops it).
    pub(crate) fn restarts_left(&self, now: Duration) -> u32 {
        let recent = self.exits.iter().filter(|t| in_window(**t, now)).count() as u32;
        RESTART_LIMIT.saturating_sub(recent)
    }

    /// The process (or channel) ended. Inside the restart window the first three exits
    /// schedule a relaunch (`RESTART_DELAYS_SECS`); the fourth stops the client with
    /// `RestartLimit`.
    pub(crate) fn exited(&mut self, code: Option<i32>, ctx: &mut Ctx) {
        if self.is_stopped() {
            return;
        }
        while self.exits.front().is_some_and(|t| !in_window(*t, ctx.now)) {
            self.exits.pop_front();
        }
        self.exits.push_back(ctx.now);
        let attempt = self.exits.len() as u32;
        if attempt > RESTART_LIMIT {
            self.stop(StopReason::RestartLimit, ctx);
            return;
        }
        let _ = code; // Shown through the log; the state says `Restarting`.
        self.epoch += 1;
        self.fail_requests("the language server exited", ctx);
        self.pending.clear();
        self.open.clear();
        self.progress.clear();
        self.reader.reset();
        self.close_wire_bytes(ctx);
        for path in ctx.store.clear_client(self.id) {
            ctx.events
                .diagnostics(path, DiagnosticsSource::Cleared, None);
        }
        self.relaunch_at =
            Some(ctx.now + Duration::from_secs(RESTART_DELAYS_SECS[attempt as usize - 1]));
        self.set_state(ServerState::Restarting { attempt }, ctx);
    }

    /// Throws away bytes queued for a process that is gone (an outbox only; a transport is
    /// told on relaunch).
    fn close_wire_bytes(&mut self, ctx: &mut Ctx) {
        if let Wire::Outbox(bytes) = &mut self.wire {
            *bytes = VecDeque::new();
            ctx.events.forget_outbox(self.id);
        }
    }

    /// Relaunches when due: an outbox client gets `Event::Relaunch`, a transport its
    /// `relaunch`; then a fresh `initialize`.
    pub(crate) fn tick(&mut self, ctx: &mut Ctx) {
        match self.relaunch_at {
            Some(at) if at <= ctx.now => {}
            _ => return,
        }
        self.relaunch_at = None;
        // Whatever was queued for the old process is not for the new one, and neither are the
        // values its answers left behind handles (3a re-review N-m4).
        self.close_wire_bytes(ctx);
        ctx.externals.forget_handles(self.id);
        match &mut self.wire {
            Wire::Outbox(_) => ctx.events.push(Event::Relaunch {
                client: self.id,
                launch: self.spec.launch.clone(),
            }),
            Wire::Transport(t) => {
                if let Err(e) = t.relaunch(&self.spec.launch) {
                    let why = rpc::cut(&e.to_string(), MAX_TITLE_BYTES);
                    self.stop(StopReason::MachineUnreachable(why), ctx);
                    return;
                }
            }
        }
        self.begin(ctx);
    }

    pub(crate) fn relaunch_due(&self) -> Option<Duration> {
        self.relaunch_at
    }

    /// The next request or `initialize` deadline.
    pub(crate) fn next_deadline(&self) -> Option<Duration> {
        self.pending.values().filter_map(Pending::deadline).min()
    }

    /// `Failed` for every request in flight (they will get no answer).
    fn fail_requests(&mut self, reason: &str, ctx: &mut Ctx) {
        let mut tickets: Vec<Ticket> = self
            .pending
            .values()
            .filter_map(|p| {
                if let Pending::Request { ticket, .. } = p {
                    Some(*ticket)
                } else {
                    None
                }
            })
            .collect();
        tickets.sort_unstable();
        for ticket in tickets {
            ctx.events.push(Event::Failed {
                ticket,
                reason: reason.to_string(),
            });
        }
    }

    /// Past its deadline: `initialize` stops the client; a request is cancelled and fails.
    pub(crate) fn deadlines(&mut self, ctx: &mut Ctx) {
        if self.is_stopped() {
            return;
        }
        let mut due: Vec<(i64, Pending)> = self
            .pending
            .iter()
            .filter(|(_, p)| p.deadline().is_some_and(|d| d <= ctx.now))
            .map(|(id, p)| (*id, p.clone()))
            .collect();
        due.sort_by_key(|(id, _)| *id);
        for (id, pending) in due {
            match pending {
                Pending::Initialize { .. } => {
                    self.stop(
                        StopReason::InitializeFailed(format!(
                            "no answer to initialize in {} s",
                            INITIALIZE_TIMEOUT_MS / 1000
                        )),
                        ctx,
                    );
                    return;
                }
                Pending::Request { ticket, .. } => {
                    self.forget_request(id);
                    ctx.events.push(Event::Failed {
                        ticket,
                        reason: "timeout".into(),
                    });
                    if let Err(reason) = self.send(
                        &rpc::notification("$/cancelRequest", json!({"id": id})),
                        ctx,
                    ) {
                        self.stop(reason, ctx);
                        return;
                    }
                }
                Pending::Shutdown => {}
            }
        }
    }

    fn forget_request(&mut self, id: i64) {
        self.pending.remove(&id);
        if self.cancelled.len() >= MAX_PENDING {
            self.cancelled.clear();
        }
        self.cancelled.insert(id);
    }

    /// Cancels `ticket` if this client has it in flight: `$/cancelRequest`, and no event follows.
    pub(crate) fn cancel(&mut self, ticket: Ticket, ctx: &mut Ctx) -> bool {
        let Some(id) = self
            .pending
            .iter()
            .find(|(_, p)| matches!(p, Pending::Request { ticket: t, .. } if *t == ticket))
            .map(|(id, _)| *id)
        else {
            return false;
        };
        self.forget_request(id);
        if let Err(reason) = self.send(
            &rpc::notification("$/cancelRequest", json!({"id": id})),
            ctx,
        ) {
            self.stop(reason, ctx);
        }
        true
    }

    /// What this server knows now (Task 8a): the version of each document it has open, by
    /// project path, and when its copy of the project was made.
    fn baseline(&self, ctx: &Ctx) -> Baseline {
        let open = self
            .open
            .iter()
            .filter_map(|(buffer, o)| {
                let doc = ctx.mirror.docs.get(buffer)?;
                Some((doc.rel.clone(), (*buffer, o.version)))
            })
            .collect();
        Baseline {
            open,
            copied_at: self.copied_at,
        }
    }

    /// Sends `request` about `doc` as `ticket`.
    pub(crate) fn request(
        &mut self,
        ticket: Ticket,
        request: &LspRequest,
        doc: &Doc,
        held: Option<Value>,
        ctx: &mut Ctx,
    ) -> Result<(), StopReason> {
        // The URI the document was opened with (`hub.request` checked it is open here).
        let uri = match self.open.get(&request.buffer) {
            Some(o) => o.uri.clone(),
            None => {
                return Err(StopReason::Protocol(
                    "a request for a document the server does not have open".into(),
                ));
            }
        };
        let context = match request.kind.end() {
            Some(end) => ctx.store.context(
                &doc.rel,
                request.pos.line,
                end.line,
                MAX_CONTEXT_DIAGNOSTICS,
            ),
            None => Vec::new(),
        };
        let params = request.kind.params(
            &uri,
            request.pos,
            context,
            docs::pos_at(&doc.text, doc.text.len()),
            held,
        );
        let deadline = ctx.now + Duration::from_millis(request.kind.timeout_ms());
        let pending = Pending::Request {
            ticket,
            buffer: request.buffer,
            revision: request.revision,
            method: request.kind.method(),
            ask: Box::new(Asked {
                pos: request.pos,
                only: match &request.kind {
                    LspKind::CodeActions { only, .. } => only.clone(),
                    LspKind::OrganizeImports => vec!["source.organizeImports".into()],
                    _ => Vec::new(),
                },
                baseline: request.kind.edits().then(|| self.baseline(ctx)),
            }),
            deadline,
        };
        self.send_request(request.kind.method(), params, pending, ctx)
    }

    /// Brings the server's open documents in line with `taken` (the hub's latest look at the
    /// buffers, generation `generation`): closes what closed, moved or stopped being its language,
    /// opens what is new and sends each changed one's `didChange` (never `didSave`: see below).
    pub(crate) fn sync(&mut self, taken: &[Taken], generation: u64, ctx: &mut Ctx) {
        if !self.is_running() || self.synced_gen == Some(generation) {
            return;
        }
        self.synced_gen = Some(generation);
        let kind = self.sync_kind();
        if !kind.open_close {
            return;
        }
        if let Err(reason) = self.sync_docs(taken, kind, ctx) {
            self.stop(reason, ctx);
        }
    }

    fn sync_docs(
        &mut self,
        taken: &[Taken],
        kind: SyncKind,
        ctx: &mut Ctx,
    ) -> Result<(), StopReason> {
        let wanted: HashMap<u64, (String, &Taken)> = taken
            .iter()
            // Not sent: a text over `MAX_SYNC_BYTES`, or one with a lone `\r` (a line break to
            // the server, not to the buffer, so every range would land on the wrong line).
            .filter(|t| {
                self.serves(t.doc.language)
                    && t.doc.text.len() <= MAX_SYNC_BYTES
                    && !t.doc.lone_cr
                    && self.too_large.get(&t.buffer) != Some(&t.doc.version)
            })
            // A path the map can't name under the mirror is never opened on the server.
            .filter_map(|t| {
                Some((
                    t.buffer,
                    (self.spec.paths.to_server(&t.doc.rel).ok()?.to_string(), t),
                ))
            })
            .collect();
        let open: Vec<(u64, String)> = self.open.iter().map(|(b, o)| (*b, o.uri.clone())).collect();
        for (buffer, uri) in open {
            if wanted.get(&buffer).map(|w| &w.0) != Some(&uri) {
                self.open.remove(&buffer);
                self.send(
                    &rpc::notification(
                        "textDocument/didClose",
                        json!({"textDocument": {"uri": uri}}),
                    ),
                    ctx,
                )?;
            }
        }
        for t in taken {
            let Some((uri, _)) = wanted.get(&t.buffer) else {
                continue;
            };
            let doc = &t.doc;
            match self.open.get(&t.buffer).cloned() {
                None => {
                    let text = String::from(&doc.text);
                    let message = rpc::notification(
                        "textDocument/didOpen",
                        json!({"textDocument": {"uri": uri, "languageId": doc.language, "version": doc.version, "text": text}}),
                    );
                    // Too large to send: not opened (requests on it answer `noServer`), and not
                    // serialised again until its text changes.
                    if !self.send_doc(&message, ctx)? {
                        self.too_large.insert(t.buffer, doc.version);
                    } else {
                        self.open.insert(
                            t.buffer,
                            Opened {
                                uri: uri.clone(),
                                version: doc.version,
                                saves: doc.saves,
                            },
                        );
                    }
                    continue;
                }
                Some(o) if o.version != doc.version => {
                    if kind.change != 0 {
                        let pieces = (kind.change == 2 && o.version == t.base)
                            .then(|| t.steps.as_deref().and_then(docs::content_changes))
                            .flatten();
                        let changes = pieces
                            .unwrap_or_else(|| vec![json!({"text": String::from(&doc.text)})]);
                        let message = rpc::notification(
                            "textDocument/didChange",
                            json!({"textDocument": {"uri": uri, "version": doc.version}, "contentChanges": changes}),
                        );
                        if !self.send_doc(&message, ctx)? {
                            self.too_large.insert(t.buffer, doc.version);
                            self.open.remove(&t.buffer);
                            self.send(
                                &rpc::notification(
                                    "textDocument/didClose",
                                    json!({"textDocument": {"uri": uri}}),
                                ),
                                ctx,
                            )?;
                            continue;
                        }
                    }
                    if let Some(o) = self.open.get_mut(&t.buffer) {
                        o.version = doc.version;
                    }
                }
                Some(_) => {}
            }
            // Saves: the hook seam stays (`doc_saved` counts them, and the count is followed
            // here), but no `didSave` is sent. Every server runs on a build machine whose
            // mirror is synced only at the person's tapped start or "Sync and restart", never
            // on save, so a save notice would make the server re-read or check stale files
            // there (fix round 1 for 2a). Edits reach it as `didChange` only.
            if let Some(o) = self.open.get_mut(&t.buffer) {
                o.saves = o.saves.max(doc.saves);
            }
        }
        Ok(())
    }
}

/// An exit at `at` still counts toward the restart limit at `now` (inside
/// `RESTART_WINDOW_SECS`): the one rule `exited` and `restarts_left` share.
fn in_window(at: Duration, now: Duration) -> bool {
    now.saturating_sub(at) < Duration::from_secs(RESTART_WINDOW_SECS)
}
