//! The Sheets C ABI, `ss_call`. See `src/shared/core/include/senko_sheets.h` for the contract.
//! Same shape as PhotoCraft's `si_call`: one entry point, a registry of sessions and output
//! buffers behind one lock, revision checks, and `catch_unwind` at the boundary.
//!
//! The registry lives on one long-lived worker, a thread with the 16 MiB stack GridCraft needs
//! (`senko_sheets_engine::worker`). Each call takes the global lock, hands its job to the
//! worker and waits, so every GridCraft call, the open checks and number formatting included,
//! runs there in place: no call starts a thread. GridCraft's per-thread state (the reader's
//! `read-stats` counters in tests) is the worker's.
#![allow(unsafe_code)]
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, PoisonError};

use gridcraft_core::{CellError, DateSystem, Value};
use senko_sheets_engine::charts::RenderRequest;
use senko_sheets_engine::layout::LayoutRequest;
use senko_sheets_engine::policy::{self, MAX_INPUT_BYTES, MAX_NAME_BYTES};
use senko_sheets_engine::viewport::ViewportRequest;
use senko_sheets_engine::{Command, Error, ErrorCode, GRIDCRAFT_REV, SaveOutput, SheetLocale, SheetsWorkbook, numfmt, worker};
use serde_json::{Value as Json, json};

pub const SS_CREATE: u32 = 1;
pub const SS_OPEN: u32 = 2;
pub const SS_RUN: u32 = 3;
pub const SS_EDIT: u32 = 4;
pub const SS_PREPARE_EDIT: u32 = 5;
pub const SS_COMMIT_EDIT: u32 = 6;
pub const SS_CANCEL_EDIT: u32 = 7;
pub const SS_VIEWPORT: u32 = 8;
pub const SS_INSPECT: u32 = 9;
pub const SS_COMMANDS: u32 = 10;
pub const SS_SAVE_AS: u32 = 11;
pub const SS_SET_LOCALE: u32 = 12;
pub const SS_FORMAT: u32 = 13;
pub const SS_CLOSE: u32 = 14;
pub const SS_RELEASE: u32 = 15;
pub const SS_VERSION: u32 = 16;
pub const SS_LAYOUT: u32 = 17;
pub const SS_CHART_RENDER: u32 = 18;
pub const SS_AGENT: u32 = 19;

pub const SS_OK: u32 = 0;
pub const SS_INVALID: u32 = 1;
pub const SS_HANDLE: u32 = 2;
pub const SS_STALE: u32 = 3;
pub const SS_LIMIT: u32 = 4;
pub const SS_ENGINE: u32 = 5;
pub const SS_PANIC: u32 = 6;
pub const SS_BLOCKED: u32 = 7;

pub const MAX_SESSIONS: usize = 4;
pub const MAX_BUFFERS: usize = 64;
pub const MAX_BUFFER_BYTES: usize = 256 << 20;
/// Largest JSON input (commands, viewport, layout and locale requests).
pub const MAX_JSON_BYTES: usize = 1 << 20;
/// Largest `SS_AGENT` request: a `check_edit` carries a whole batch (at most [`MAX_JSON_BYTES`],
/// as `SS_EDIT` takes it) inside `{"op":"check_edit","commands":…}`, so it gets room for that.
pub const MAX_AGENT_BYTES: usize = MAX_JSON_BYTES + 1024;

#[repr(C)]
pub struct SsResult {
    pub status: u32,
    pub reserved: u32,
    pub session: u64,
    pub revision: u64,
    pub buffer: u64,
    pub data: *const u8,
    pub len: usize,
}

impl SsResult {
    fn status(status: u32) -> SsResult {
        SsResult { status, reserved: 0, session: 0, revision: 0, buffer: 0, data: std::ptr::null(), len: 0 }
    }
}

fn status_of(code: ErrorCode) -> u32 {
    match code {
        ErrorCode::Invalid => SS_INVALID,
        ErrorCode::Stale => SS_STALE,
        ErrorCode::Limit => SS_LIMIT,
        ErrorCode::Blocked => SS_BLOCKED,
        ErrorCode::Broken | ErrorCode::Encrypted | ErrorCode::Unsupported | ErrorCode::Unreadable | ErrorCode::Engine => SS_ENGINE,
    }
}

struct Registry {
    next: u64,
    sessions: BTreeMap<u64, SheetsWorkbook>,
    buffers: BTreeMap<u64, Box<[u8]>>,
    bytes: usize,
}

impl Registry {
    fn new() -> Registry {
        Registry { next: 1, sessions: BTreeMap::new(), buffers: BTreeMap::new(), bytes: 0 }
    }

    fn id(&mut self) -> Option<u64> {
        let id = self.next;
        self.next = id.checked_add(1)?;
        Some(id)
    }

    fn buffer(&mut self, bytes: Vec<u8>, mut result: SsResult) -> SsResult {
        if bytes.is_empty() {
            return result;
        }
        if self.buffers.len() >= MAX_BUFFERS || bytes.len() > MAX_BUFFER_BYTES - self.bytes {
            return SsResult::status(SS_LIMIT);
        }
        let Some(id) = self.id() else { return SsResult::status(SS_LIMIT) };
        let bytes = bytes.into_boxed_slice();
        result.buffer = id;
        result.data = bytes.as_ptr();
        result.len = bytes.len();
        self.bytes += bytes.len();
        self.buffers.insert(id, bytes);
        result
    }

    fn error(&mut self, error: Error, session: u64, revision: u64) -> SsResult {
        let mut result = SsResult::status(status_of(error.code));
        result.session = session;
        result.revision = revision;
        self.buffer(error.to_json(), result)
    }

    /// Whether a new session would be over [`MAX_SESSIONS`] or out of ids.
    fn full(&self) -> bool {
        self.sessions.len() >= MAX_SESSIONS || self.next == u64::MAX
    }

    fn too_many_sessions(&mut self) -> SsResult {
        let message = format!("Senko keeps at most {MAX_SESSIONS} workbooks open. Close one and try again.");
        self.error(Error::limit(message), 0, 0)
    }

    /// The open envelope, the name and the file are checked before the session limit (preflight
    /// #8), so a bad input gets its own error even when every session is taken. When none is
    /// free, the file's pre-parse checks still run (on the worker), but GridCraft never parses it.
    fn open(&mut self, input: &[u8]) -> Result<SheetsWorkbook, SsResult> {
        let (name, bytes) =
            file_packet(input).and_then(|(n, b)| policy::check_name(n).map(|()| (n, b))).map_err(|e| self.error(e, 0, 0))?;
        if self.full() {
            return Err(match worker::run(|| policy::check_input(name, bytes)) {
                Ok(()) => self.too_many_sessions(),
                Err(e) => self.error(e, 0, 0),
            });
        }
        SheetsWorkbook::open(name, bytes).map_err(|e| self.error(e, 0, 0))
    }

    fn call(&mut self, action: u32, id: u64, revision: u64, input: &[u8]) -> SsResult {
        match action {
            SS_RELEASE => {
                return match self.buffers.remove(&id) {
                    Some(bytes) => {
                        self.bytes -= bytes.len();
                        SsResult::status(SS_OK)
                    }
                    None => SsResult::status(SS_HANDLE),
                };
            }
            SS_CLOSE => return SsResult::status(if self.sessions.remove(&id).is_some() { SS_OK } else { SS_HANDLE }),
            _ => {}
        }
        // Reserve output room before any engine work, so a full registry never strands a result.
        if self.buffers.len() >= MAX_BUFFERS || self.bytes > MAX_BUFFER_BYTES - MAX_INPUT_BYTES {
            return SsResult::status(SS_LIMIT);
        }
        match action {
            SS_VERSION => {
                let body = json!({"core": env!("CARGO_PKG_VERSION"), "gridcraft": GRIDCRAFT_REV});
                return self.buffer(body.to_string().into_bytes(), SsResult::status(SS_OK));
            }
            SS_FORMAT => {
                return match worker::run(|| format_request(input)) {
                    Ok(body) => self.buffer(body, SsResult::status(SS_OK)),
                    Err(e) => self.error(e, 0, 0),
                };
            }
            SS_CREATE | SS_OPEN => {
                let opened = if action == SS_OPEN {
                    match self.open(input) {
                        Ok(workbook) => workbook,
                        Err(refused) => return refused,
                    }
                } else if self.full() {
                    return self.too_many_sessions();
                } else {
                    match SheetsWorkbook::create() {
                        Ok(workbook) => workbook,
                        Err(e) => return self.error(e, 0, 0),
                    }
                };
                let Some(session) = self.id() else { return SsResult::status(SS_LIMIT) };
                let warnings = json!({"warnings": opened.warnings()}).to_string().into_bytes();
                self.sessions.insert(session, opened);
                let mut result = SsResult::status(SS_OK);
                result.session = session;
                result.revision = 1;
                return self.buffer(warnings, result);
            }
            _ => {}
        }
        let Some(workbook) = self.sessions.get_mut(&id) else { return SsResult::status(SS_HANDLE) };
        let outcome: Result<Vec<u8>, Error> = match action {
            SS_RUN => parse::<Command>(input).and_then(|c| workbook.run(revision, &c.id, c.params)).map(|v| v.to_string().into_bytes()),
            SS_EDIT => parse::<Vec<Command>>(input).and_then(|c| workbook.edit(revision, &c)).map(|v| v.to_string().into_bytes()),
            SS_PREPARE_EDIT => parse::<Vec<Command>>(input).and_then(|c| workbook.prepare_edit(revision, &c)),
            SS_COMMIT_EDIT => workbook.commit_edit(revision).map(|v| v.to_string().into_bytes()),
            SS_CANCEL_EDIT => workbook.cancel_edit().map(|()| Vec::new()),
            SS_VIEWPORT => parse::<ViewportRequest>(input).and_then(|r| workbook.viewport_bytes(&r)),
            // No input is the active sheet.
            SS_LAYOUT => if input.is_empty() { Ok(LayoutRequest::default()) } else { parse::<LayoutRequest>(input) }
                .and_then(|r| workbook.layout(&r))
                .map(|v| v.to_string().into_bytes()),
            SS_CHART_RENDER => parse::<RenderRequest>(input).and_then(|r| workbook.chart_render(&r)).map(|v| v.to_string().into_bytes()),
            SS_INSPECT => workbook.inspect().map(|v| v.to_string().into_bytes()),
            // Reads only: no revision check, and allowed while an edit is pending.
            SS_AGENT => parse::<Json>(input).and_then(|r| workbook.agent(&r)).map(|v| v.to_string().into_bytes()),
            SS_COMMANDS => workbook.commands().map(|v| v.to_string().into_bytes()),
            SS_SET_LOCALE => {
                parse::<Json>(input).and_then(|v| SheetLocale::from_json(&v)).and_then(|l| workbook.set_locale(l)).map(|()| Vec::new())
            }
            // A format, or `{"format":"pdf", …}` with the PDF's options (engine pdf.rs).
            SS_SAVE_AS if input.first() == Some(&b'{') => parse::<Json>(input)
                .and_then(|mut request| {
                    let format = request.as_object_mut().and_then(|o| o.remove("format"));
                    match format.as_ref().and_then(Json::as_str) {
                        Some("pdf") => serde_json::from_value(request)
                            .map_err(|e| Error::invalid(format!("The PDF options aren't valid: {e}")))
                            .and_then(|options| workbook.save_pdf(&options)),
                        Some(other) if request.as_object().is_some_and(|o| o.is_empty()) => workbook.save_as(other),
                        Some(_) => Err(Error::invalid("Only a PDF takes options.")),
                        None => Err(Error::invalid("`format` is required.")),
                    }
                })
                .and_then(save_packet),
            SS_SAVE_AS => std::str::from_utf8(input)
                .map_err(|_| Error::invalid("The format must be UTF-8."))
                .and_then(|format| workbook.save_as(format))
                .and_then(save_packet),
            _ => Err(Error::invalid("Unknown action.")),
        };
        let current = workbook.revision();
        match outcome {
            Ok(bytes) => {
                let mut result = SsResult::status(SS_OK);
                result.session = id;
                result.revision = current;
                self.buffer(bytes, result)
            }
            Err(e) => self.error(e, id, current),
        }
    }
}

/// The SS_SAVE_AS output: u32 little-endian metadata length, the metadata JSON, the file bytes.
fn save_packet(saved: SaveOutput) -> Result<Vec<u8>, Error> {
    let mut meta = json!({"format": saved.format, "warnings": saved.warnings});
    if let Some(pages) = saved.pages {
        meta["pages"] = json!(pages);
    }
    let meta = meta.to_string().into_bytes();
    let meta_len = u32::try_from(meta.len()).map_err(|_| Error::engine("The save notes are too long to send."))?;
    let mut packet = Vec::with_capacity(4 + meta.len() + saved.bytes.len());
    packet.extend(meta_len.to_le_bytes());
    packet.extend(meta);
    packet.extend(saved.bytes);
    Ok(packet)
}

fn parse<T: serde::de::DeserializeOwned>(input: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(input).map_err(|e| Error::invalid(format!("The request isn't valid JSON for this action: {e}")))
}

/// Splits the open envelope: u16 little-endian name length (1 to `MAX_NAME_BYTES`), the UTF-8
/// name, then the file.
fn file_packet(input: &[u8]) -> Result<(&str, &[u8]), Error> {
    let n = input
        .get(..2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
        .filter(|n| *n > 0 && *n <= MAX_NAME_BYTES && 2 + n <= input.len())
        .ok_or_else(|| Error::invalid("The open envelope is malformed."))?;
    let name = std::str::from_utf8(&input[2..2 + n]).map_err(|_| Error::invalid("The file name must be UTF-8."))?;
    Ok((name, &input[2 + n..]))
}

fn format_request(input: &[u8]) -> Result<Vec<u8>, Error> {
    let request: Json = parse(input)?;
    let code = request["code"].as_str().ok_or_else(|| Error::invalid("`code` is required."))?;
    let value = match &request["value"] {
        Json::Number(n) => Value::Number(n.as_f64().unwrap_or(f64::NAN)),
        Json::Object(o) if o.contains_key("text") => Value::Text(o["text"].as_str().unwrap_or_default().into()),
        Json::Object(o) if o.contains_key("bool") => Value::Bool(o["bool"].as_bool().unwrap_or_default()),
        Json::Object(o) if o.contains_key("error") => {
            Value::Error(o["error"].as_str().and_then(CellError::parse).ok_or_else(|| Error::invalid("Unknown error value."))?)
        }
        _ => return Err(Error::invalid("`value` must be a number, {text}, {bool} or {error}.")),
    };
    let system = if request["date1904"] == json!(true) { DateSystem::D1904 } else { DateSystem::D1900 };
    let locale = match request.get("locale") {
        Some(l) if !l.is_null() => SheetLocale::from_json(l)?,
        _ => SheetLocale::en_us(),
    };
    serde_json::to_vec(&numfmt::format(&value, code, system, &locale)).map_err(Error::engine)
}

/// A job for the worker: the registry, and whether an earlier job panicked.
type Job = Box<dyn FnOnce(&mut Registry, bool) + Send>;

/// The worker's queue, started on first use. Holding this lock is the contract's one global
/// lock: a caller keeps it until the worker has answered.
static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);

/// Gives the calling thread (the worker) default QoS on Apple platforms. A new thread otherwise
/// takes the QoS of whichever thread started it, so the worker's priority would depend on the
/// first caller. Callers run at default QoS too (iOS: SheetsEngine's queue), so none of them
/// blocks on a worker below its own class (a priority inversion).
fn set_worker_qos() {
    #[cfg(target_vendor = "apple")]
    // SAFETY: changes only the calling thread's QoS class; it has no pointer arguments.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_DEFAULT, 0);
    }
}

/// Starts the worker. It owns the registry for the life of the process. A job that panics
/// leaves the registry poisoned: from then on only RELEASE and CLOSE may touch it.
fn start() -> std::io::Result<Sender<Job>> {
    let (queue, jobs) = mpsc::channel::<Job>();
    worker::spawn(move || {
        set_worker_qos();
        let mut registry = Registry::new();
        let mut poisoned = false;
        for job in jobs {
            poisoned |= catch_unwind(AssertUnwindSafe(|| job(&mut registry, poisoned))).is_err();
        }
    })?;
    Ok(queue)
}

/// Runs `f` on the worker with the registry and waits for its answer, under the global lock.
/// Fails with `SS_ENGINE` when the worker can't start and `SS_PANIC` when `f` panicked.
fn on_worker<T: Send + 'static>(f: impl FnOnce(&mut Registry, bool) -> T + Send + 'static) -> Result<T, u32> {
    let mut queue = WORKER.lock().unwrap_or_else(PoisonError::into_inner);
    if queue.is_none() {
        *queue = Some(start().map_err(|_| SS_ENGINE)?);
    }
    let (reply, answer) = mpsc::sync_channel(1);
    let job: Job = Box::new(move |registry, poisoned| {
        let _ = reply.send(f(registry, poisoned));
    });
    if queue.as_ref().is_none_or(|q| q.send(job).is_err()) {
        // The worker is gone (it never stops on its own); the next call starts another.
        *queue = None;
        return Err(SS_PANIC);
    }
    // A panic in `f` drops `reply` unsent.
    answer.recv().map_err(|_| SS_PANIC)
}

/// The caller's input, handed to the worker. `ss_call` checked the pointer and length (the
/// pointer is never read when the length is 0), and it
/// waits until the job has finished (or was dropped unrun) before it returns, so the bytes stay
/// valid for as long as the worker can read them.
struct Input {
    bytes: *const u8,
    len: usize,
}

// SAFETY: the bytes are only read during the call that sent them, while their caller waits.
unsafe impl Send for Input {}

impl Input {
    /// # Safety
    /// Only within the `ss_call` that made it (see [`Input`]).
    unsafe fn get(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // SAFETY: non-null with `len` readable bytes, checked by `ss_call`; see `Input`.
            unsafe { std::slice::from_raw_parts(self.bytes, self.len) }
        }
    }
}

/// A result coming back from the worker. Its data points into a registry buffer, which stays
/// put and unchanged until SS_RELEASE.
struct Reply(SsResult);

// SAFETY: the pointer is to an immutable heap buffer owned by the registry, not to thread state.
unsafe impl Send for Reply {}

fn guarded(f: impl FnOnce() -> SsResult) -> SsResult {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| SsResult::status(SS_PANIC))
}

fn input_limit(action: u32) -> Option<usize> {
    match action {
        SS_OPEN => Some(MAX_INPUT_BYTES + 2 + MAX_NAME_BYTES),
        SS_RUN | SS_EDIT | SS_PREPARE_EDIT | SS_VIEWPORT | SS_SET_LOCALE | SS_FORMAT | SS_LAYOUT | SS_CHART_RENDER => Some(MAX_JSON_BYTES),
        SS_AGENT => Some(MAX_AGENT_BYTES),
        SS_SAVE_AS => Some(4096),
        _ => None,
    }
}

/// Runs one action from `senko_sheets.h`.
///
/// # Safety
/// When `len` is not 0, `bytes` must point to `len` readable bytes that stay valid and unchanged
/// for the call; when it is 0, `bytes` is never read and may be anything. A returned buffer must not be read after, or concurrently with, its `SS_RELEASE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ss_call(action: u32, id: u64, revision: u64, bytes: *const u8, len: usize) -> SsResult {
    guarded(|| {
        if !matches!(action, SS_CREATE..=SS_AGENT) {
            return SsResult::status(SS_INVALID);
        }
        // With `len == 0` the pointer is never read, so any value is accepted: an empty Kotlin
        // array or Swift `Data` can come with a non-null pointer.
        if len > input_limit(action).unwrap_or(0) || (bytes.is_null() && len != 0) {
            return SsResult::status(SS_INVALID);
        }
        let input = Input { bytes, len };
        let answer = on_worker(move |registry, poisoned| {
            if poisoned && action != SS_RELEASE && action != SS_CLOSE {
                return Reply(SsResult::status(SS_PANIC));
            }
            // SAFETY: this job runs inside this `ss_call`, which waits for it (see `Input`).
            let input = unsafe { input.get() };
            Reply(registry.call(action, id, revision, input))
        });
        answer.map_or_else(SsResult::status, |reply| reply.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gridcraft_xlsx::read_stats;

    fn shared(rel: &str) -> Vec<u8> {
        std::fs::read(format!("{}/../../../sheets/{rel}", env!("CARGO_MANIFEST_DIR"))).expect(rel)
    }

    fn envelope(name: &str, file: &[u8]) -> Vec<u8> {
        let mut packet = (name.len() as u16).to_le_bytes().to_vec();
        packet.extend(name.as_bytes());
        packet.extend(file);
        packet
    }

    /// The `code` in an error result's buffer.
    fn code(registry: &Registry, result: &SsResult) -> String {
        let bytes = registry.buffers.get(&result.buffer).expect("an error buffer");
        serde_json::from_slice::<Json>(bytes).expect("json")["code"].as_str().expect("code").to_string()
    }

    /// The calling thread's QoS class.
    #[cfg(target_vendor = "apple")]
    fn qos() -> u32 {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut priority = 0;
        // SAFETY: both out-pointers are valid locals; pthread_self() is the calling thread.
        assert_eq!(unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut priority) }, 0);
        class as u32
    }

    /// The worker runs at default QoS whichever thread starts it, so a caller of a known QoS
    /// never waits on a worker below it by accident (iOS: SheetsEngine's queue is default too).
    #[test]
    #[cfg(target_vendor = "apple")]
    fn the_worker_runs_at_default_qos() {
        let high = std::thread::spawn(|| {
            // SAFETY: sets the QoS of this test thread only.
            assert_eq!(unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0) }, 0);
            assert_eq!(qos(), libc::qos_class_t::QOS_CLASS_USER_INITIATED as u32);
            set_worker_qos();
            let own = qos();
            (own, on_worker(|_, _| qos()).expect("worker"))
        })
        .join()
        .expect("join");
        let default = libc::qos_class_t::QOS_CLASS_DEFAULT as u32;
        assert_eq!(high, (default, default));
    }

    #[test]
    fn a_panic_becomes_a_status() {
        assert_eq!(guarded(|| panic!("boundary probe")).status, SS_PANIC);
    }

    #[test]
    fn ids_and_buffers_are_bounded() {
        let mut registry = Registry::new();
        registry.next = u64::MAX;
        assert_eq!(registry.id(), None);
        registry.next = 1;
        for _ in 0..MAX_BUFFERS {
            assert_eq!(registry.buffer(vec![1], SsResult::status(SS_OK)).status, SS_OK);
        }
        assert_eq!(registry.buffer(vec![1], SsResult::status(SS_OK)).status, SS_LIMIT);
        assert_eq!(registry.call(SS_CREATE, 0, 0, &[]).status, SS_LIMIT);
        for id in 1..=MAX_BUFFERS as u64 {
            assert_eq!(registry.call(SS_RELEASE, id, 0, &[]).status, SS_OK);
            assert_eq!(registry.call(SS_RELEASE, id, 0, &[]).status, SS_HANDLE);
        }
        assert_eq!(registry.bytes, 0);
        registry.bytes = MAX_BUFFER_BYTES;
        assert_eq!(registry.buffer(vec![1], SsResult::status(SS_OK)).status, SS_LIMIT);
    }

    /// Preflight #8: with every session taken, a bad envelope, a bad name and a hostile file
    /// each get their own error; only a good file gets `limit`. Runs on a worker of its own,
    /// with a registry of its own, as the bridge's worker would.
    #[test]
    fn bad_inputs_get_their_own_error_when_every_session_is_taken() {
        worker::spawn(|| {
            let mut registry = Registry::new();
            for _ in 0..MAX_SESSIONS {
                let created = registry.call(SS_CREATE, 0, 0, &[]);
                assert_eq!(created.status, SS_OK);
                registry.call(SS_RELEASE, created.buffer, 0, &[]);
            }
            let good = envelope("f02-formulas.xlsx", &shared("files/f02-formulas.xlsx"));
            let cases: [(Vec<u8>, u32, &str); 5] = [
                (b"\x00\x00x".to_vec(), SS_INVALID, "invalid"),
                (envelope("a/b.xlsx", b"x"), SS_INVALID, "invalid"),
                (envelope("h01-not-a-zip.xlsx", &shared("hostile/h01-not-a-zip.xlsx")), SS_ENGINE, "broken"),
                (envelope("h13-too-many-entries.xlsx", &shared("hostile/h13-too-many-entries.xlsx")), SS_LIMIT, "limit"),
                (good.clone(), SS_LIMIT, "limit"),
            ];
            for (packet, status, want) in cases {
                let refused = registry.call(SS_OPEN, 0, 0, &packet);
                assert_eq!((refused.status, code(&registry, &refused)), (status, want.to_string()));
                registry.call(SS_RELEASE, refused.buffer, 0, &[]);
            }
            let created = registry.call(SS_CREATE, 0, 0, &[]);
            assert_eq!((created.status, code(&registry, &created)), (SS_LIMIT, "limit".to_string()));
            registry.call(SS_RELEASE, created.buffer, 0, &[]);
            assert_eq!(registry.sessions.len(), MAX_SESSIONS);
            registry.call(SS_CLOSE, 1, 0, &[]);
            let opened = registry.call(SS_OPEN, 0, 0, &good);
            assert_eq!(opened.status, SS_OK, "opens once a session is free");
            registry.call(SS_RELEASE, opened.buffer, 0, &[]);
            assert_eq!(registry.buffers.len(), 0);
        })
        .expect("spawn")
        .join()
        .expect("join");
    }

    /// `SS_COMMIT_EDIT` keeps an edit, so it must never fail once it has: with the buffer table
    /// full it is refused before it runs (the edit stays pending), and with one buffer free its
    /// answer always fits, because an edit's results are capped (`agent::MAX_RESULTS_BYTES`).
    #[test]
    fn a_commit_is_refused_before_it_applies_never_after() {
        worker::spawn(|| {
            let mut registry = Registry::new();
            let created = registry.call(SS_CREATE, 0, 0, &[]);
            let id = created.session;
            registry.call(SS_RELEASE, created.buffer, 0, &[]);
            let prepared =
                registry.call(SS_PREPARE_EDIT, id, 1, br#"[{"id":"cell.set","params":{"cell":"A1","input":"1"}},{"id":"history.list"}]"#);
            assert_eq!(prepared.status, SS_OK);
            registry.call(SS_RELEASE, prepared.buffer, 0, &[]);
            let held: Vec<u64> = (0..MAX_BUFFERS).map(|_| registry.buffer(vec![0], SsResult::status(SS_OK)).buffer).collect();
            assert_eq!(registry.call(SS_COMMIT_EDIT, id, 1, &[]).status, SS_LIMIT);
            assert!(registry.sessions.get(&id).is_some_and(SheetsWorkbook::is_pending), "refused before it ran");
            registry.call(SS_RELEASE, held[0], 0, &[]);
            let committed = registry.call(SS_COMMIT_EDIT, id, 1, &[]);
            assert_eq!((committed.status, committed.revision), (SS_OK, 2));
            assert!(!registry.sessions.get(&id).is_some_and(SheetsWorkbook::is_pending));
        })
        .expect("spawn")
        .join()
        .expect("join");
    }

    #[test]
    fn every_call_runs_on_one_long_lived_worker() {
        let here = std::thread::current().id();
        let first = on_worker(|_, _| (std::thread::current().id(), worker::is_worker())).expect("worker");
        let second = on_worker(|_, _| (std::thread::current().id(), worker::is_worker())).expect("worker");
        assert!(first.1, "the worker has GridCraft's stack");
        assert_eq!(first, second, "one thread for every call");
        assert_ne!(first.0, here);
    }

    /// The reader's counters are per thread: an open through `ss_call` reads on the worker,
    /// nothing on the caller, and exactly what one `policy::open` reads (each sheet part once),
    /// so the envelope, name and session checks never make GridCraft read the file again.
    #[test]
    fn an_open_reads_once_on_the_worker() {
        let file = shared("files/f02-formulas.xlsx");
        let packet = envelope("f02-formulas.xlsx", &file);
        let once = worker::spawn(move || {
            read_stats::take();
            policy::open("f02-formulas.xlsx", &file).expect("opens");
            read_stats::take()
        })
        .expect("spawn")
        .join()
        .expect("join");
        assert_eq!(once.get("xl/worksheets/sheet1.xml"), Some(&1), "{once:?}");
        on_worker(|_, _| read_stats::take()).expect("clear");
        read_stats::take();
        // SAFETY: `packet` outlives the call.
        let opened = unsafe { ss_call(SS_OPEN, 0, 0, packet.as_ptr(), packet.len()) };
        assert_eq!(opened.status, SS_OK);
        let reads = on_worker(|_, _| read_stats::take()).expect("counts");
        assert!(read_stats::take().is_empty(), "nothing is read on the caller's thread");
        assert_eq!(reads, once);
        // SAFETY: no input; the buffer isn't read.
        unsafe {
            assert_eq!(ss_call(SS_RELEASE, opened.buffer, 0, std::ptr::null(), 0).status, SS_OK);
            assert_eq!(ss_call(SS_CLOSE, opened.session, 0, std::ptr::null(), 0).status, SS_OK);
        }
    }
}
