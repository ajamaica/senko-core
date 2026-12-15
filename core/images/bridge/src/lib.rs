//! Bytes-only C ABI. See include/senko_images.h for foreign pointer contracts.
use senko_images_engine::{
    Error,
    workspace::{Command, MAX_COMMAND_BYTES, MAX_FILE_BYTES, Workspace},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Mutex, OnceLock},
};

const MAX_SESSIONS: usize = 4;
const MAX_BUFFERS: usize = 64;
const MAX_BUFFER_BYTES: usize = 256 << 20;

#[repr(C)]
pub struct SiResult {
    pub status: u32,
    pub width: u32,
    pub height: u32,
    pub reserved: u32,
    pub session: u64,
    pub revision: u64,
    pub buffer: u64,
    pub data: *const u8,
    pub len: usize,
}
impl SiResult {
    fn status(status: u32) -> Self {
        Self {
            status,
            width: 0,
            height: 0,
            reserved: 0,
            session: 0,
            revision: 0,
            buffer: 0,
            data: std::ptr::null(),
            len: 0,
        }
    }
}
struct Registry {
    next: u64,
    sessions: BTreeMap<u64, Workspace>,
    buffers: BTreeMap<u64, Box<[u8]>>,
    bytes: usize,
}
impl Registry {
    fn new() -> Self {
        Self {
            next: 1,
            sessions: BTreeMap::new(),
            buffers: BTreeMap::new(),
            bytes: 0,
        }
    }
    fn id(&mut self) -> Result<u64, u32> {
        let id = self.next;
        self.next = id.checked_add(1).ok_or(4u32)?;
        Ok(id)
    }
    fn buffer(&mut self, bytes: Vec<u8>, mut result: SiResult) -> SiResult {
        if bytes.is_empty() {
            return result;
        }
        if self.buffers.len() >= MAX_BUFFERS || bytes.len() > MAX_BUFFER_BYTES - self.bytes {
            return SiResult::status(4);
        }
        let id = match self.id() {
            Ok(id) => id,
            Err(code) => return SiResult::status(code),
        };
        let bytes = bytes.into_boxed_slice();
        result.buffer = id;
        result.data = bytes.as_ptr();
        result.len = bytes.len();
        self.bytes += bytes.len();
        self.buffers.insert(id, bytes);
        result
    }
    fn error(&mut self, error: Error) -> SiResult {
        let code = match &error {
            Error::Stale { .. } => 3,
            Error::Invalid(_) => 1,
            Error::Upstream(_) => 5,
            Error::Panic => 6,
        };
        self.buffer(error.to_string().into_bytes(), SiResult::status(code))
    }
    fn call(&mut self, action: u32, id: u64, revision: u64, input: &[u8]) -> SiResult {
        if action == 8 {
            return match self.buffers.remove(&id) {
                Some(bytes) => {
                    self.bytes -= bytes.len();
                    SiResult::status(0)
                }
                None => SiResult::status(2),
            };
        }
        if action == 7 {
            return SiResult::status(if self.sessions.remove(&id).is_some() {
                0
            } else {
                2
            });
        }
        if !(1..=26).contains(&action) {
            return SiResult::status(1);
        }
        // Reserve output capacity before doing expensive engine work, including mutations.
        // No output-producing operation starts while the bounded buffer registry is full.
        if self.buffers.len() >= MAX_BUFFERS || self.bytes > MAX_BUFFER_BYTES - MAX_FILE_BYTES {
            return SiResult::status(4);
        }
        if matches!(action, 1 | 2 | 9 | 10) {
            if self.sessions.len() >= MAX_SESSIONS || self.next == u64::MAX {
                return SiResult::status(4);
            }
            let session = match action {
                1 => Workspace::import_png(input),
                2 => Workspace::open_native(input),
                9 => serde_json::from_slice(input)
                    .map_err(|e| Error::Invalid(e.to_string()))
                    .and_then(Workspace::create),
                10 => {
                    let name_len = input
                        .get(..2)
                        .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
                    match name_len.filter(|n| *n > 0 && *n <= 240 && 2 + n < input.len()) {
                        Some(n) => match std::str::from_utf8(&input[2..2 + n]) {
                            Ok(name) => Workspace::import(name, &input[2 + n..]),
                            Err(_) => Err(Error::Invalid("import name must be UTF-8".into())),
                        },
                        None => Err(Error::Invalid("invalid import file envelope".into())),
                    }
                }
                _ => return SiResult::status(1),
            };
            return match session {
                Ok(session) => {
                    let id = match self.id() {
                        Ok(id) => id,
                        Err(code) => return SiResult::status(code),
                    };
                    self.sessions.insert(id, session);
                    let mut r = SiResult::status(0);
                    r.session = id;
                    r.revision = 1;
                    r
                }
                Err(e) => self.error(e),
            };
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return SiResult::status(2);
        };
        let mut r = SiResult::status(0);
        r.session = id;
        let result = match action {
            3 => match std::str::from_utf8(input) {
                Ok(json) => session.apply_json(revision, json).map(|_| Vec::new()),
                Err(_) => Err(Error::Invalid("command must be UTF-8".into())),
            },
            4 | 22 => (if action == 22 {
                session.project_preview()
            } else {
                session.preview()
            })
            .map(|p| {
                r.width = p.width;
                r.height = p.height;
                p.rgba
            }),
            23 => serde_json::from_slice::<Vec<Command>>(input)
                .map_err(|e| Error::Invalid(e.to_string()))
                .and_then(|commands| session.stage_preview(revision, &commands))
                .map(|p| {
                    r.width = p.width;
                    r.height = p.height;
                    p.rgba
                }),
            24 => thumbnail_request(input)
                .and_then(|(layer, size)| session.layer_thumbnail(layer, size))
                .map(|p| {
                    r.width = p.width;
                    r.height = p.height;
                    p.rgba
                }),
            25 => serde_json::from_slice::<LayerPreviewRequest>(input)
                .map_err(|e| Error::Invalid(e.to_string()))
                .and_then(|request| {
                    session.layer_preview(request.layer, request.size, &request.steps)
                })
                .map(|p| {
                    r.width = p.width;
                    r.height = p.height;
                    p.rgba
                }),
            26 => serde_json::from_slice::<CommitStepsRequest>(input)
                .map_err(|e| Error::Invalid(e.to_string()))
                .and_then(|request| session.commit_steps(revision, &request.label, &request.steps))
                .and_then(json_bytes),
            5 => session.save_native(),
            6 => session.export_png(),
            11 => session.inspect().and_then(json_bytes),
            12 => session.commands().and_then(json_bytes),
            21 => serde_json::from_slice::<Vec<Vec<usize>>>(input)
                .map_err(|error| Error::Invalid(error.to_string()))
                .and_then(|paths| session.inspect_contents(&paths))
                .and_then(json_bytes),
            13 => serde_json::from_slice::<Command>(input)
                .map_err(|e| Error::Invalid(e.to_string()))
                .and_then(|command| session.run(revision, &command.id, command.params))
                .and_then(json_bytes),
            14 => serde_json::from_slice::<Vec<Command>>(input)
                .map_err(|e| Error::Invalid(e.to_string()))
                .and_then(|commands| session.batch(revision, &commands))
                .and_then(json_bytes),
            16 => serde_json::from_slice::<Vec<Command>>(input)
                .map_err(|e| Error::Invalid(e.to_string()))
                .and_then(|commands| session.prepare_batch(revision, &commands)),
            17 => session.commit_batch(revision).and_then(json_bytes),
            18 => {
                session.cancel_batch();
                Ok(Vec::new())
            }
            20 => file_packet(input)
                .and_then(|(name, bytes)| session.prepare_place(revision, name, bytes)),
            19 => file_packet(input)
                .and_then(|(name, bytes)| session.place(revision, name, bytes))
                .and_then(json_bytes),
            15 => std::str::from_utf8(input)
                .map_err(|_| Error::Invalid("export format must be UTF-8".into()))
                .and_then(|format| {
                    let output = session.export(format)?;
                    let metadata = json_bytes(json!({"format":format,"warnings":output.warnings}))?;
                    let mut packet = (metadata.len() as u32).to_le_bytes().to_vec();
                    packet.extend(metadata);
                    packet.extend(output.bytes);
                    Ok(packet)
                }),
            _ => Err(Error::Invalid("unknown session action".into())),
        };
        r.revision = session.revision();
        match result {
            Ok(bytes) => self.buffer(bytes, r),
            Err(e) => self.error(e),
        }
    }
}
/// `SI_LAYER_THUMBNAIL` input: `{"layer": <id>, "size": <1..=256>}` and nothing else.
fn thumbnail_request(input: &[u8]) -> Result<(u64, u32), Error> {
    let invalid = || Error::Invalid("thumbnail needs {\"layer\":id,\"size\":1..=256}".into());
    let request: Value = serde_json::from_slice(input).map_err(|_| invalid())?;
    let fields = request
        .as_object()
        .filter(|f| f.len() == 2)
        .ok_or_else(invalid)?;
    let layer = fields
        .get("layer")
        .and_then(Value::as_u64)
        .ok_or_else(invalid)?;
    let size = fields
        .get("size")
        .and_then(Value::as_u64)
        .and_then(|size| u32::try_from(size).ok())
        .ok_or_else(invalid)?;
    Ok((layer, size))
}

/// `SI_LAYER_PREVIEW` input: `{"layer": <id>, "size": <1..=256>, "steps": [{id, params}, ...]}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerPreviewRequest {
    layer: u64,
    size: u32,
    steps: Vec<Command>,
}

/// `SI_COMMIT_STEPS` input: `{"label": "...", "steps": [{id, params}, ...]}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitStepsRequest {
    label: String,
    steps: Vec<Command>,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

fn file_packet(input: &[u8]) -> Result<(&str, &[u8]), Error> {
    let n = input
        .get(..2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
        .filter(|n| *n > 0 && *n <= 240 && 2 + n < input.len())
        .ok_or_else(|| Error::Invalid("invalid import file envelope".into()))?;
    let name = std::str::from_utf8(&input[2..2 + n])
        .map_err(|_| Error::Invalid("import name must be UTF-8".into()))?;
    Ok((name, &input[2 + n..]))
}

fn json_bytes(value: Value) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(&value).map_err(|e| Error::Invalid(e.to_string()))
}

fn guarded(f: impl FnOnce() -> SiResult) -> SiResult {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| SiResult::status(6))
}

/// Execute a header-defined action. A global lock serializes all engine access,
/// including close; concurrent calls cannot resurrect a removed session.
///
/// # Safety
/// A nonnull input with accepted length must point to that many readable bytes,
/// remain valid through this call, and not be mutated concurrently. Returned
/// buffers must not be read concurrently with their release. Null/zero is safe.
/// Catching panics cannot validate arbitrary foreign pointers or recover aborts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn si_call(
    action: u32,
    id: u64,
    revision: u64,
    bytes: *const u8,
    len: usize,
) -> SiResult {
    guarded(|| {
        let accepts_input = matches!(
            action,
            1 | 2 | 3 | 9 | 10 | 13 | 14 | 15 | 16 | 19 | 20 | 21 | 23 | 24 | 25 | 26
        );
        let limit = match action {
            3 => 1024,
            9 | 13 | 14 | 16 | 21 | 23 | 25 | 26 => MAX_COMMAND_BYTES,
            15 => 12,
            24 => 256,
            10 | 19 | 20 => MAX_FILE_BYTES + 242,
            _ => MAX_FILE_BYTES,
        };
        if len > limit
            || (bytes.is_null() && len != 0)
            || (!accepts_input && (len != 0 || !bytes.is_null()))
        {
            return SiResult::status(1);
        }
        let input = if len == 0 {
            &[]
        } else {
            // SAFETY: bounds/null checked above; caller guarantees valid readable
            // allocation and exclusive release lifetime as documented on this API.
            unsafe { std::slice::from_raw_parts(bytes, len) }
        };
        match REGISTRY.get_or_init(|| Mutex::new(Registry::new())).lock() {
            Ok(mut registry) => registry.call(action, id, revision, input),
            // After an unexpected panic only release/close may access poisoned
            // state. No new engine operation runs against uncertain documents.
            Err(poisoned) if action == 7 || action == 8 => {
                poisoned.into_inner().call(action, id, revision, input)
            }
            Err(_) => SiResult::status(6),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panic_becomes_status() {
        assert_eq!(guarded(|| panic!("boundary probe")).status, 6);
    }

    #[test]
    fn checked_generation_and_buffer_limits() {
        let mut registry = Registry::new();
        registry.next = u64::MAX;
        assert_eq!(registry.id(), Err(4));
        assert_eq!(registry.id(), Err(4));
        registry.next = 1;
        for _ in 0..MAX_BUFFERS {
            assert_eq!(registry.buffer(vec![1], SiResult::status(0)).status, 0);
        }
        assert_eq!(registry.buffer(vec![1], SiResult::status(0)).status, 4);
        assert_eq!(registry.buffers.len(), MAX_BUFFERS);
        assert_eq!(registry.call(1, 0, 0, &[]).status, 4);
        for id in 1..=MAX_BUFFERS as u64 {
            assert_eq!(registry.call(8, id, 0, &[]).status, 0);
            assert_eq!(registry.call(8, id, 0, &[]).status, 2);
        }
        assert_eq!(registry.bytes, 0);
        let empty = registry.buffer(Vec::new(), SiResult::status(0));
        assert!(empty.data.is_null());
        assert_eq!(empty.buffer, 0);
        // Exercise aggregate-byte rejection without allocating that amount.
        registry.bytes = MAX_BUFFER_BYTES;
        assert_eq!(registry.buffer(vec![1], SiResult::status(0)).status, 4);
    }
}
