//! The Docs C ABI, `wd_call`. See `src/shared/core/include/senko_docs.h` for the contract.
//! The same shape as Sheets' `ss_call`: one entry point, a registry of sessions and output
//! buffers behind one lock, revision checks, and `catch_unwind` at the boundary.
//!
//! The registry lives on one long-lived worker, a thread with the 16 MiB stack WordCraft gets
//! (`senko_docs_engine::worker`). Each call takes the global lock, hands its job to the worker
//! and waits, so every WordCraft call, the open checks and font loading included, runs there in
//! place: no call starts a thread of Senko's.
#![allow(unsafe_code)]
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, PoisonError};

use senko_docs_engine::agent::{KeepRequest, ReadRequest};
use senko_docs_engine::fonts::{self, MAX_FONT_BYTES};
use senko_docs_engine::policy::{self, MAX_INPUT_BYTES, MAX_NAME_BYTES, MAX_PASSWORD_BYTES};
use senko_docs_engine::{
    Command, DocsDocument, Error, ErrorCode, HitRequest, PageOutput, PageRequest, SaveOutput, WORDCRAFT_REV, ai, worker,
};
use serde_json::json;

pub const WD_CREATE: u32 = 1;
pub const WD_OPEN: u32 = 2;
pub const WD_RUN: u32 = 3;
pub const WD_EDIT: u32 = 4;
pub const WD_PREPARE_EDIT: u32 = 5;
pub const WD_COMMIT_EDIT: u32 = 6;
pub const WD_CANCEL_EDIT: u32 = 7;
pub const WD_PAGE: u32 = 8;
pub const WD_HIT: u32 = 9;
pub const WD_INSPECT: u32 = 10;
pub const WD_COMMANDS: u32 = 11;
pub const WD_SAVE_AS: u32 = 12;
pub const WD_ADD_FONT: u32 = 13;
pub const WD_CLOSE: u32 = 14;
pub const WD_RELEASE: u32 = 15;
pub const WD_VERSION: u32 = 16;
// D3: the AI features (block ids, Markdown, agent edits, Draft with Senko).
pub const WD_READ_BLOCKS: u32 = 17;
pub const WD_OUTLINE: u32 = 18;
pub const WD_AGENT_EDIT: u32 = 19;
pub const WD_PREPARE_AGENT_EDIT: u32 = 20;
pub const WD_MARKDOWN: u32 = 21;
pub const WD_SET_MARKDOWN: u32 = 22;
pub const WD_PARSE_MARKDOWN: u32 = 23;
pub const WD_DRAFT_REQUEST: u32 = 24;
pub const WD_DRAFT_KEEP: u32 = 25;
pub const WD_DRAFT_TEXT: u32 = 26;
// D2a: fonts on demand and the host's languages. Never reuse or renumber.
/// The scripts the document's text needs that no loaded font covers (D2a).
pub const WD_FONT_NEEDS: u32 = 27;
/// The host's preferred languages, process-wide (D2a).
pub const WD_SET_LANGUAGES: u32 = 28;
// Ask Senko on the chat engine (phase 5): one Undo per message. Never reuse or renumber.
/// Remembers where the undo history stands (Senko's first change of a message).
pub const WD_HISTORY_MARK: u32 = 29;
/// Folds every undo step since the mark into one "Senko Edit" step.
pub const WD_HISTORY_SQUASH: u32 = 30;
/// Drops the mark without folding anything.
pub const WD_HISTORY_UNMARK: u32 = 31;
/// The highest action number.
pub const WD_LAST: u32 = WD_HISTORY_UNMARK;

pub const WD_OK: u32 = 0;
pub const WD_INVALID: u32 = 1;
pub const WD_HANDLE: u32 = 2;
pub const WD_STALE: u32 = 3;
pub const WD_LIMIT: u32 = 4;
pub const WD_ENGINE: u32 = 5;
pub const WD_PANIC: u32 = 6;
pub const WD_BLOCKED: u32 = 7;

pub const MAX_SESSIONS: usize = 4;
pub const MAX_BUFFERS: usize = 64;
pub const MAX_BUFFER_BYTES: usize = 256 << 20;
/// Largest JSON input (commands, page and hit requests).
pub const MAX_JSON_BYTES: usize = 1 << 20;
/// Largest input of the AI actions: a 1 MiB ops or Markdown file, escaped in JSON (up to 6 bytes
/// for one), with room for the rest of the request.
pub const MAX_AI_BYTES: usize = 7 << 20;

#[repr(C)]
pub struct WdResult {
    pub status: u32,
    pub reserved: u32,
    pub session: u64,
    pub revision: u64,
    pub buffer: u64,
    pub data: *const u8,
    pub len: usize,
}

impl WdResult {
    fn status(status: u32) -> WdResult {
        WdResult { status, reserved: 0, session: 0, revision: 0, buffer: 0, data: std::ptr::null(), len: 0 }
    }
}

fn status_of(code: ErrorCode) -> u32 {
    match code {
        ErrorCode::Invalid | ErrorCode::InvalidOps | ErrorCode::UnknownStyle => WD_INVALID,
        ErrorCode::Stale | ErrorCode::StaleIds => WD_STALE,
        ErrorCode::Limit => WD_LIMIT,
        ErrorCode::Blocked | ErrorCode::ProtectedBlock => WD_BLOCKED,
        ErrorCode::Broken | ErrorCode::Encrypted | ErrorCode::Unsupported | ErrorCode::Unreadable | ErrorCode::Engine => WD_ENGINE,
    }
}

struct Registry {
    next: u64,
    sessions: BTreeMap<u64, DocsDocument>,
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

    fn buffer(&mut self, bytes: Vec<u8>, mut result: WdResult) -> WdResult {
        if bytes.is_empty() {
            return result;
        }
        if self.buffers.len() >= MAX_BUFFERS || bytes.len() > MAX_BUFFER_BYTES - self.bytes {
            return WdResult::status(WD_LIMIT);
        }
        let Some(id) = self.id() else { return WdResult::status(WD_LIMIT) };
        let bytes = bytes.into_boxed_slice();
        result.buffer = id;
        result.data = bytes.as_ptr();
        result.len = bytes.len();
        self.bytes += bytes.len();
        self.buffers.insert(id, bytes);
        result
    }

    fn error(&mut self, error: Error, session: u64, revision: u64) -> WdResult {
        let mut result = WdResult::status(status_of(error.code));
        result.session = session;
        result.revision = revision;
        self.buffer(error.to_json(), result)
    }

    /// Whether a new session would be over [`MAX_SESSIONS`] or out of ids.
    fn full(&self) -> bool {
        self.sessions.len() >= MAX_SESSIONS || self.next == u64::MAX
    }

    fn too_many_sessions(&mut self) -> WdResult {
        let message = format!("Senko keeps at most {MAX_SESSIONS} documents open. Close one and try again.");
        self.error(Error::limit(message), 0, 0)
    }

    /// The open envelope, the name and the file are checked before the session limit, so a bad
    /// input gets its own error even when every session is taken. When none is free, the file's
    /// pre-parse checks still run, but WordCraft never reads it.
    fn open(&mut self, input: &[u8]) -> Result<DocsDocument, WdResult> {
        let (name, password, bytes) =
            open_packet(input).and_then(|(n, p, b)| policy::check_name(n).map(|()| (n, p, b))).map_err(|e| self.error(e, 0, 0))?;
        if self.full() {
            return Err(match worker::run(|| policy::check_input(name, bytes).map(|_| ())) {
                Ok(()) => self.too_many_sessions(),
                Err(e) => self.error(e, 0, 0),
            });
        }
        let password = password.map(|p| zeroize::Zeroizing::new(p.to_string()));
        DocsDocument::open(name, bytes, password.as_deref().map(String::as_str)).map_err(|e| self.error(e, 0, 0))
    }

    fn call(&mut self, action: u32, id: u64, revision: u64, input: &[u8]) -> WdResult {
        match action {
            WD_RELEASE => {
                return match self.buffers.remove(&id) {
                    Some(bytes) => {
                        self.bytes -= bytes.len();
                        WdResult::status(WD_OK)
                    }
                    None => WdResult::status(WD_HANDLE),
                };
            }
            WD_CLOSE => return WdResult::status(if self.sessions.remove(&id).is_some() { WD_OK } else { WD_HANDLE }),
            _ => {}
        }
        // Reserve output room before any engine work, so a full registry never strands a result.
        if self.buffers.len() >= MAX_BUFFERS || self.bytes > MAX_BUFFER_BYTES - MAX_INPUT_BYTES {
            return WdResult::status(WD_LIMIT);
        }
        match action {
            WD_VERSION => {
                let body = json!({"core": env!("CARGO_PKG_VERSION"), "wordcraft": WORDCRAFT_REV});
                return self.buffer(body.to_string().into_bytes(), WdResult::status(WD_OK));
            }
            WD_SET_LANGUAGES => {
                return match worker::run(|| senko_docs_engine::fontneeds::set_languages(input)) {
                    Ok(body) => {
                        // The languages pick East Asian fallback faces: lay every open document out again.
                        self.sessions.values_mut().for_each(DocsDocument::fonts_changed);
                        self.buffer(body.to_string().into_bytes(), WdResult::status(WD_OK))
                    }
                    Err(e) => self.error(e, 0, 0),
                };
            }
            WD_PARSE_MARKDOWN | WD_DRAFT_TEXT => {
                let answer = if action == WD_PARSE_MARKDOWN {
                    parse::<ai::tools::ParseRequest>(input).and_then(|r| worker::run(|| ai::tools::parse_markdown(&r)))
                } else {
                    parse::<ai::tools::DraftText>(input).and_then(|r| worker::run(|| ai::tools::draft_text(&r)))
                };
                return match answer {
                    Ok(body) => self.buffer(body.to_string().into_bytes(), WdResult::status(WD_OK)),
                    Err(e) => self.error(e, 0, 0),
                };
            }
            WD_ADD_FONT => {
                return match worker::run(|| fonts::add_font(input.to_vec())) {
                    Ok(body) => {
                        // Every open document lays out again with the new faces.
                        self.sessions.values_mut().for_each(DocsDocument::fonts_changed);
                        self.buffer(body.to_string().into_bytes(), WdResult::status(WD_OK))
                    }
                    Err(e) => self.error(e, 0, 0),
                };
            }
            WD_CREATE | WD_OPEN => {
                let opened = if action == WD_OPEN {
                    match self.open(input) {
                        Ok(document) => document,
                        Err(refused) => return refused,
                    }
                } else if self.full() {
                    return self.too_many_sessions();
                } else {
                    match DocsDocument::create() {
                        Ok(document) => document,
                        Err(e) => return self.error(e, 0, 0),
                    }
                };
                let Some(session) = self.id() else { return WdResult::status(WD_LIMIT) };
                let body = json!({"warnings": opened.warnings(), "encrypted": opened.is_encrypted()}).to_string().into_bytes();
                self.sessions.insert(session, opened);
                let mut result = WdResult::status(WD_OK);
                result.session = session;
                result.revision = 1;
                return self.buffer(body, result);
            }
            _ => {}
        }
        let Some(document) = self.sessions.get_mut(&id) else { return WdResult::status(WD_HANDLE) };
        let outcome: Result<Vec<u8>, Error> = match action {
            WD_RUN => parse::<Command>(input).and_then(|c| document.run(revision, &c.id, c.params)).map(|v| v.to_string().into_bytes()),
            WD_EDIT => parse::<Vec<Command>>(input).and_then(|c| document.edit(revision, &c)).map(|v| v.to_string().into_bytes()),
            WD_PREPARE_EDIT => parse::<Vec<Command>>(input).and_then(|c| document.prepare_edit(revision, &c)),
            WD_COMMIT_EDIT => document.commit_edit(revision).map(|v| v.to_string().into_bytes()),
            WD_CANCEL_EDIT => document.cancel_edit().map(|()| Vec::new()),
            WD_PAGE => parse::<PageRequest>(input).and_then(|r| document.page(&r)).and_then(page_packet),
            WD_HIT => parse::<HitRequest>(input).and_then(|r| document.hit(&r)).map(|v| v.to_string().into_bytes()),
            WD_INSPECT => document.inspect().map(|v| v.to_string().into_bytes()),
            WD_COMMANDS => document.commands().map(|v| v.to_string().into_bytes()),
            WD_READ_BLOCKS => parse::<ReadRequest>(input).and_then(|r| document.read_blocks(&r)).map(|v| v.to_string().into_bytes()),
            WD_OUTLINE => document.outline().map(|v| v.to_string().into_bytes()),
            WD_AGENT_EDIT => document.agent_edit(revision, input).map(|v| v.to_string().into_bytes()),
            WD_PREPARE_AGENT_EDIT => document.prepare_agent_edit(revision, input).and_then(|(meta, docx)| packet(meta, docx)),
            WD_MARKDOWN => document.markdown().map(String::into_bytes),
            WD_SET_MARKDOWN => utf8(input).and_then(|m| document.set_markdown(revision, m)).map(|v| v.to_string().into_bytes()),
            WD_DRAFT_REQUEST => {
                parse::<ai::draft::Request>(input).and_then(|r| document.draft_request(&r)).map(|v| v.to_string().into_bytes())
            }
            WD_DRAFT_KEEP => {
                parse::<KeepRequest>(input).and_then(|k| document.draft_keep(revision, &k)).map(|v| v.to_string().into_bytes())
            }
            // On the bridge's worker already (16 MiB stack), like every call here.
            WD_FONT_NEEDS => Ok(senko_docs_engine::fontneeds::needs(document.document()).to_string().into_bytes()),
            WD_HISTORY_MARK => document.history_mark().map(|v| v.to_string().into_bytes()),
            WD_HISTORY_SQUASH => parse::<SquashRequest>(input)
                .and_then(|r| document.history_squash(r.expected, r.label.as_deref()))
                .map(|v| v.to_string().into_bytes()),
            WD_HISTORY_UNMARK => {
                document.history_unmark();
                Ok(Vec::new())
            }
            WD_SAVE_AS => std::str::from_utf8(input)
                .map_err(|_| Error::invalid("The format must be UTF-8."))
                .and_then(|format| document.save_as(format))
                .and_then(save_packet),
            _ => Err(Error::invalid("Unknown action.")),
        };
        let current = document.revision();
        match outcome {
            Ok(bytes) => {
                let mut result = WdResult::status(WD_OK);
                result.session = id;
                result.revision = current;
                self.buffer(bytes, result)
            }
            Err(e) => self.error(e, id, current),
        }
    }
}

/// WD_HISTORY_SQUASH's input.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SquashRequest {
    /// The revision after Senko's last change.
    expected: u64,
    #[serde(default)]
    label: Option<String>,
}

/// u32 little-endian metadata length, the metadata JSON, then the bytes.
fn packet(meta: serde_json::Value, bytes: Vec<u8>) -> Result<Vec<u8>, Error> {
    let meta = meta.to_string().into_bytes();
    let meta_len = u32::try_from(meta.len()).map_err(|_| Error::engine("The notes are too long to send."))?;
    let mut packet = Vec::with_capacity(4 + meta.len() + bytes.len());
    packet.extend(meta_len.to_le_bytes());
    packet.extend(meta);
    packet.extend(bytes);
    Ok(packet)
}

/// The WD_SAVE_AS output: metadata `{format, warnings, encrypted}`, then the file bytes.
fn save_packet(saved: SaveOutput) -> Result<Vec<u8>, Error> {
    packet(json!({"format": saved.format, "warnings": saved.warnings, "encrypted": saved.encrypted}), saved.bytes)
}

/// The WD_PAGE output: the display list's JSON, or a raster's packet (metadata, then pixels).
fn page_packet(page: PageOutput) -> Result<Vec<u8>, Error> {
    match page {
        PageOutput::Display(list) => Ok(list.to_string().into_bytes()),
        PageOutput::Raster { meta, pixels } => packet(meta, pixels),
    }
}

fn utf8(input: &[u8]) -> Result<&str, Error> {
    std::str::from_utf8(input).map_err(|_| Error::invalid("The text must be UTF-8."))
}

fn parse<T: serde::de::DeserializeOwned>(input: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(input).map_err(|e| Error::invalid(format!("The request isn't valid JSON for this action: {e}")))
}

fn u16_at(input: &[u8], at: usize) -> Option<usize> {
    input.get(at..at.checked_add(2)?).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
}

/// Splits the open envelope: u16 little-endian name length (1 to `MAX_NAME_BYTES`), the UTF-8
/// name, u16 little-endian password length (0 for none, up to `MAX_PASSWORD_BYTES`), the UTF-8
/// password, then the file.
fn open_packet(input: &[u8]) -> Result<(&str, Option<&str>, &[u8]), Error> {
    let malformed = || Error::invalid("The open envelope is malformed.");
    let n = u16_at(input, 0).filter(|n| *n > 0 && *n <= MAX_NAME_BYTES).ok_or_else(malformed)?;
    let p = u16_at(input, 2 + n).filter(|p| *p <= MAX_PASSWORD_BYTES).ok_or_else(malformed)?;
    if input.len() < 4 + n + p {
        return Err(malformed());
    }
    let name = std::str::from_utf8(&input[2..2 + n]).map_err(|_| Error::invalid("The file name must be UTF-8."))?;
    let password = std::str::from_utf8(&input[4 + n..4 + n + p]).map_err(|_| Error::invalid("The password must be UTF-8."))?;
    Ok((name, (p > 0).then_some(password), &input[4 + n + p..]))
}

/// A job for the worker: the registry, and whether an earlier job panicked.
type Job = Box<dyn FnOnce(&mut Registry, bool) + Send>;

/// The worker's queue, started on first use. Holding this lock is the contract's one global
/// lock: a caller keeps it until the worker has answered.
static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);

/// Gives the calling thread (the worker) default QoS on Apple platforms, as Sheets' worker does,
/// so its priority doesn't depend on the first caller (DocsEngine's queue is default too).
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
/// Fails with `WD_ENGINE` when the worker can't start and `WD_PANIC` when `f` panicked.
fn on_worker<T: Send + 'static>(f: impl FnOnce(&mut Registry, bool) -> T + Send + 'static) -> Result<T, u32> {
    let mut queue = WORKER.lock().unwrap_or_else(PoisonError::into_inner);
    if queue.is_none() {
        *queue = Some(start().map_err(|_| WD_ENGINE)?);
    }
    let (reply, answer) = mpsc::sync_channel(1);
    let job: Job = Box::new(move |registry, poisoned| {
        let _ = reply.send(f(registry, poisoned));
    });
    if queue.as_ref().is_none_or(|q| q.send(job).is_err()) {
        // The worker is gone (it never stops on its own); the next call starts another.
        *queue = None;
        return Err(WD_PANIC);
    }
    // A panic in `f` drops `reply` unsent.
    answer.recv().map_err(|_| WD_PANIC)
}

/// The caller's input, handed to the worker. `wd_call` checked the pointer and length (the
/// pointer is never read when the length is 0), and it waits until the job has finished (or was
/// dropped unrun) before it returns, so the bytes stay valid for as long as the worker can read
/// them.
struct Input {
    bytes: *const u8,
    len: usize,
}

// SAFETY: the bytes are only read during the call that sent them, while their caller waits.
unsafe impl Send for Input {}

impl Input {
    /// # Safety
    /// Only within the `wd_call` that made it (see [`Input`]).
    unsafe fn get(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            // SAFETY: non-null with `len` readable bytes, checked by `wd_call`; see `Input`.
            unsafe { std::slice::from_raw_parts(self.bytes, self.len) }
        }
    }
}

/// A result coming back from the worker. Its data points into a registry buffer, which stays
/// put and unchanged until WD_RELEASE.
struct Reply(WdResult);

// SAFETY: the pointer is to an immutable heap buffer owned by the registry, not to thread state.
unsafe impl Send for Reply {}

fn guarded(f: impl FnOnce() -> WdResult) -> WdResult {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| WdResult::status(WD_PANIC))
}

fn input_limit(action: u32) -> Option<usize> {
    match action {
        WD_OPEN => Some(MAX_INPUT_BYTES + 4 + MAX_NAME_BYTES + MAX_PASSWORD_BYTES),
        WD_RUN | WD_EDIT | WD_PREPARE_EDIT | WD_PAGE | WD_HIT => Some(MAX_JSON_BYTES),
        // An ops or Markdown file is at most 1 MiB (SPEC B.2); the JSON around it adds a little.
        WD_READ_BLOCKS
        | WD_AGENT_EDIT
        | WD_PREPARE_AGENT_EDIT
        | WD_SET_MARKDOWN
        | WD_PARSE_MARKDOWN
        | WD_DRAFT_REQUEST
        | WD_DRAFT_KEEP
        | WD_DRAFT_TEXT => Some(MAX_AI_BYTES),
        WD_SAVE_AS => Some(8),
        WD_ADD_FONT => Some(MAX_FONT_BYTES),
        WD_SET_LANGUAGES => Some(4096),
        WD_HISTORY_SQUASH => Some(4096),
        _ => None,
    }
}

/// Runs one action from `senko_docs.h`.
///
/// # Safety
/// When `len` is not 0, `bytes` must point to `len` readable bytes that stay valid and unchanged
/// for the call; when it is 0, `bytes` is never read and may be anything. A returned buffer must
/// not be read after, or concurrently with, its `WD_RELEASE`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wd_call(action: u32, id: u64, revision: u64, bytes: *const u8, len: usize) -> WdResult {
    guarded(|| {
        if !(WD_CREATE..=WD_LAST).contains(&action) {
            return WdResult::status(WD_INVALID);
        }
        // With `len == 0` the pointer is never read, so any value is accepted: an empty Kotlin
        // array or Swift `Data` can come with a non-null pointer.
        if len > input_limit(action).unwrap_or(0) || (bytes.is_null() && len != 0) {
            return WdResult::status(WD_INVALID);
        }
        let input = Input { bytes, len };
        let answer = on_worker(move |registry, poisoned| {
            if poisoned && action != WD_RELEASE && action != WD_CLOSE {
                return Reply(WdResult::status(WD_PANIC));
            }
            // SAFETY: this job runs inside this `wd_call`, which waits for it (see `Input`).
            let input = unsafe { input.get() };
            Reply(registry.call(action, id, revision, input))
        });
        answer.map_or_else(WdResult::status, |reply| reply.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(rel: &str) -> Vec<u8> {
        std::fs::read(format!("{}/../../../docs/{rel}", env!("CARGO_MANIFEST_DIR"))).expect(rel)
    }

    fn envelope(name: &str, password: &str, file: &[u8]) -> Vec<u8> {
        let mut packet = (name.len() as u16).to_le_bytes().to_vec();
        packet.extend(name.as_bytes());
        packet.extend((password.len() as u16).to_le_bytes());
        packet.extend(password.as_bytes());
        packet.extend(file);
        packet
    }

    /// The `code` in an error result's buffer.
    fn code(registry: &Registry, result: &WdResult) -> String {
        let bytes = registry.buffers.get(&result.buffer).expect("an error buffer");
        serde_json::from_slice::<serde_json::Value>(bytes).expect("json")["code"].as_str().expect("code").to_string()
    }

    #[test]
    fn a_panic_becomes_a_status() {
        assert_eq!(guarded(|| panic!("boundary probe")).status, WD_PANIC);
    }

    #[test]
    fn the_open_envelope_is_parsed_strictly() {
        let file = b"text";
        let plain = envelope("a.txt", "", file);
        let (name, password, bytes) = open_packet(&plain).expect("parses");
        assert_eq!((name, password, bytes), ("a.txt", None, file.as_slice()));
        let protected = envelope("a.docx", "pässword", file);
        let (_, password, _) = open_packet(&protected).expect("parses");
        assert_eq!(password, Some("pässword"));
        assert!(open_packet(b"\x00\x00").is_err(), "no name");
        assert!(open_packet(b"\x01\x00a").is_err(), "no password length");
        assert!(open_packet(b"\x01\x00a\x05\x00ab").is_err(), "a short password");
        let mut long = envelope("a.txt", "", b"");
        long[7..9].copy_from_slice(&((MAX_PASSWORD_BYTES + 1) as u16).to_le_bytes());
        assert!(open_packet(&long).is_err(), "a password over the limit");
    }

    #[test]
    fn ids_and_buffers_are_bounded() {
        let mut registry = Registry::new();
        registry.next = u64::MAX;
        assert_eq!(registry.id(), None);
        registry.next = 1;
        for _ in 0..MAX_BUFFERS {
            assert_eq!(registry.buffer(vec![1], WdResult::status(WD_OK)).status, WD_OK);
        }
        assert_eq!(registry.buffer(vec![1], WdResult::status(WD_OK)).status, WD_LIMIT);
        assert_eq!(registry.call(WD_CREATE, 0, 0, &[]).status, WD_LIMIT);
        for id in 1..=MAX_BUFFERS as u64 {
            assert_eq!(registry.call(WD_RELEASE, id, 0, &[]).status, WD_OK);
            assert_eq!(registry.call(WD_RELEASE, id, 0, &[]).status, WD_HANDLE);
        }
        assert_eq!(registry.bytes, 0);
        registry.bytes = MAX_BUFFER_BYTES;
        assert_eq!(registry.buffer(vec![1], WdResult::status(WD_OK)).status, WD_LIMIT);
    }

    /// With every session taken, a bad envelope, a bad name and a refused file each get their own
    /// error; only a good file gets `limit`. Runs on a worker of its own, with a registry of its
    /// own, as the bridge's worker would.
    #[test]
    fn bad_inputs_get_their_own_error_when_every_session_is_taken() {
        worker::spawn(|| {
            let mut registry = Registry::new();
            for _ in 0..MAX_SESSIONS {
                let created = registry.call(WD_CREATE, 0, 0, &[]);
                assert_eq!(created.status, WD_OK);
                registry.call(WD_RELEASE, created.buffer, 0, &[]);
            }
            let good = envelope("01-plain.docx", "", &fixture("fixtures/01-plain.docx"));
            let cases: [(Vec<u8>, u32, &str); 5] = [
                (b"\x00\x00x".to_vec(), WD_INVALID, "invalid"),
                (envelope("a/b.docx", "", b"x"), WD_INVALID, "invalid"),
                (envelope("plain.docx", "", b"not a zip"), WD_ENGINE, "broken"),
                (envelope("19-legacy-word.docx", "", &fixture("edge/19-legacy-word.docx")), WD_ENGINE, "unsupported"),
                (good.clone(), WD_LIMIT, "limit"),
            ];
            for (packet, status, want) in cases {
                let refused = registry.call(WD_OPEN, 0, 0, &packet);
                assert_eq!((refused.status, code(&registry, &refused)), (status, want.to_string()));
                registry.call(WD_RELEASE, refused.buffer, 0, &[]);
            }
            let created = registry.call(WD_CREATE, 0, 0, &[]);
            assert_eq!((created.status, code(&registry, &created)), (WD_LIMIT, "limit".to_string()));
            registry.call(WD_RELEASE, created.buffer, 0, &[]);
            assert_eq!(registry.sessions.len(), MAX_SESSIONS);
            registry.call(WD_CLOSE, 1, 0, &[]);
            let opened = registry.call(WD_OPEN, 0, 0, &good);
            assert_eq!(opened.status, WD_OK, "opens once a session is free");
            registry.call(WD_RELEASE, opened.buffer, 0, &[]);
            assert_eq!(registry.buffers.len(), 0);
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
        assert!(first.1, "the worker has WordCraft's stack");
        assert_eq!(first, second, "one thread for every call");
        assert_ne!(first.0, here);
    }
}
