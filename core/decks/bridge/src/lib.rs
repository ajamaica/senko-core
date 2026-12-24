//! Opaque handles, bounded owned buffers and prepare/persist/commit transactions.
#![allow(unsafe_code)]
use senko_decks_engine::{Deck, MAX_FILE};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Mutex, OnceLock, mpsc},
};

#[repr(C)]
#[derive(Default)]
pub struct SdResult {
    pub status: u32,
    pub reserved: u32,
    pub session: u64,
    pub revision: u64,
    pub buffer: u64,
    pub data: *const u8,
    pub len: usize,
}
struct Owner {
    deck: Deck,
    prepared: Option<Deck>,
    show: Option<senko_decks_engine::DeckShow>,
    playback: senko_decks_engine::DeckPlayback,
    playback_slide: Option<usize>,
    preview: Option<Deck>,
    copied: bool,
    media_reset: bool,
    /// SD_HISTORY_MARK's mark for this session (Ask Senko's request); cleared by SD_HISTORY_SQUASH and by closing.
    mark: Option<senko_decks_engine::HistoryMark>,
}
#[derive(Default)]
struct Registry {
    sessions: HashMap<u64, Owner>,
    fonts: std::collections::HashSet<u64>,
    font_bytes: usize,
    preferences: Option<Value>,
    clipboard: deckcraft_engine::Clipboard,
}
#[derive(Default)]
struct Buffers {
    next: u64,
    buffers: HashMap<u64, Vec<u8>>,
    bytes: usize,
}
impl Buffers {
    fn id(&mut self) -> std::result::Result<u64, String> {
        self.next = self.next.checked_add(1).ok_or("Handle space exhausted.")?;
        Ok(self.next)
    }
}
fn buffers() -> &'static Mutex<Buffers> {
    static R: OnceLock<Mutex<Buffers>> = OnceLock::new();
    R.get_or_init(Default::default)
}
const BUFFER_BUDGET: usize = 256 << 20;

type WireResult = (u32, u64, u64, u64, usize, usize);
struct Request {
    action: u32,
    id: u64,
    revision: u64,
    address: usize,
    len: usize,
    reply: mpsc::SyncSender<WireResult>,
}
fn worker() -> &'static std::result::Result<Mutex<mpsc::SyncSender<Request>>, String> {
    static WORKER: OnceLock<std::result::Result<Mutex<mpsc::SyncSender<Request>>, String>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Request>(1);
        std::thread::Builder::new()
            .name("senko-deckcraft".into())
            .stack_size(16 << 20)
            .spawn(move || {
                // Sessions (including upstream's !Send audio-output host) never leave this thread.
                let mut registry = Registry::default();
                while let Ok(request) = rx.recv() {
                    // The caller waits for this reply, so its borrowed input remains valid.
                    let result = unsafe {
                        call_inner(&mut registry, request.action, request.id, request.revision, request.address as *const u8, request.len)
                    };
                    let _ = request.reply.send((
                        result.status,
                        result.session,
                        result.revision,
                        result.buffer,
                        result.data as usize,
                        result.len,
                    ));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Mutex::new(tx))
    })
}

/// # Safety
/// `bytes` must be readable for `len` throughout the call (or null with zero length).
/// The caller waits while a dedicated 16 MiB-stack worker borrows that input.
/// Returned bytes stay valid until RELEASE; never release while another caller is reading.
/// Caller serializes operations for each session and never writes returned memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sd_call(action: u32, id: u64, revision: u64, bytes: *const u8, len: usize) -> SdResult {
    catch_unwind(AssertUnwindSafe(|| {
        if len > MAX_FILE + 2050 || (bytes.is_null() && len != 0) {
            return error(1, "Invalid presentation input.");
        }
        let Ok(worker) = worker() else {
            return error(6, "Could not start the presentation engine worker.");
        };
        // Hold through reply: at most one request is in flight, without copying file buffers.
        let tx = worker.lock().unwrap_or_else(|e| e.into_inner());
        let (reply, rx) = mpsc::sync_channel(1);
        if tx.send(Request { action, id, revision, address: bytes as usize, len, reply }).is_err() {
            return error(6, "Presentation engine worker stopped.");
        }
        match rx.recv() {
            Ok((status, session, revision, buffer, address, len)) => {
                SdResult { status, reserved: 0, session, revision, buffer, data: address as *const u8, len }
            }
            Err(_) => error(6, "Presentation engine worker stopped."),
        }
    }))
    .unwrap_or_else(|_| error(6, "Presentation engine boundary failed."))
}
unsafe fn call_inner(registry: &mut Registry, action: u32, id: u64, revision: u64, bytes: *const u8, len: usize) -> SdResult {
    match catch_unwind(AssertUnwindSafe(|| {
        if len > MAX_FILE + 2050 || (bytes.is_null() && len != 0) {
            return error(1, "Invalid presentation input.");
        }
        let input = if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(bytes, len) } };
        let mut buffers = buffers().lock().unwrap_or_else(|e| e.into_inner());
        if action == 13 {
            if let Some(buffer) = buffers.buffers.remove(&id) {
                buffers.bytes -= buffer.len();
            }
            return SdResult::default();
        }
        if action == 12 {
            registry.sessions.remove(&id);
            return SdResult::default();
        }
        // Reserve a maximum-sized output before any state mutation.
        if buffers.buffers.len() >= 32 || buffers.bytes > BUFFER_BUDGET - MAX_FILE {
            return SdResult { status: 4, ..Default::default() };
        }
        match dispatch(registry, &mut buffers, action, id, revision, input) {
            Ok((session, rev, output)) => publish(&mut buffers, 0, session, rev, output),
            Err(message) => {
                let rev = registry.sessions.get(&id).map(|o| o.deck.revision()).unwrap_or(0);
                publish(&mut buffers, 1, id, rev, message.into_bytes())
            }
        }
    })) {
        Ok(result) => result,
        Err(_) => error(6, "Presentation engine failed. The last saved file is intact."),
    }
}
fn error(status: u32, message: &str) -> SdResult {
    let mut buffers = buffers().lock().unwrap_or_else(|e| e.into_inner());
    publish(&mut buffers, status, 0, 0, message.as_bytes().to_vec())
}
fn publish(buffers: &mut Buffers, status: u32, session: u64, revision: u64, output: Vec<u8>) -> SdResult {
    if output.len() > MAX_FILE || buffers.bytes.saturating_add(output.len()) > BUFFER_BUDGET || buffers.buffers.len() >= 32 {
        return SdResult { status: 4, session, revision, ..Default::default() };
    }
    let Ok(buffer) = buffers.id() else {
        return SdResult { status: 4, ..Default::default() };
    };
    let data = output.as_ptr();
    let len = output.len();
    buffers.bytes += len;
    buffers.buffers.insert(buffer, output);
    SdResult { status, session, revision, buffer, data, len, reserved: 0 }
}
fn parse(input: &[u8]) -> std::result::Result<Value, String> {
    if input.len() > 16 << 20 {
        return Err("Parameters exceed 16 MiB.".into());
    }
    serde_json::from_slice(input).map_err(|e| e.to_string())
}
fn dispatch(
    registry: &mut Registry,
    buffers: &mut Buffers,
    action: u32,
    id: u64,
    revision: u64,
    input: &[u8],
) -> std::result::Result<(u64, u64, Vec<u8>), String> {
    if action == 22 {
        let params = parse(input)?;
        senko_decks_engine::parse_preferences(&params)?;
        for owner in registry.sessions.values_mut() {
            owner.deck.set_preferences(&params)?;
        }
        registry.preferences = Some(params.clone());
        return Ok((0, 0, serde_json::to_vec(&params).map_err(|e| e.to_string())?));
    }
    if action == 17 {
        use std::hash::{Hash, Hasher};
        if input.is_empty() || input.len() > 32 << 20 {
            return Err("Choose a font of at most 32 MiB.".into());
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        input.hash(&mut hash);
        let key = hash.finish();
        if !registry.fonts.contains(&key) {
            if registry.font_bytes.saturating_add(input.len()) > 128 << 20 {
                return Err("The device font cache is full.".into());
            }
            senko_decks_engine::register_font(input)?;
            registry.fonts.insert(key);
            registry.font_bytes += input.len();
        }
        return Ok((0, 0, Vec::new()));
    }
    if action == 1 || action == 2 {
        if registry.sessions.len() >= 8 {
            return Err("Close a presentation before opening another.".into());
        }
        let mut deck = if action == 1 {
            Deck::create(&parse(input)?)?
        } else {
            if input.len() < 2 {
                return Err("Missing presentation file name.".into());
            }
            let length = u16::from_le_bytes([input[0], input[1]]) as usize;
            if length == 0 || length > 240 || input.len() < 2 + length {
                return Err("Invalid presentation file name.".into());
            }
            let name = std::str::from_utf8(&input[2..2 + length]).map_err(|e| e.to_string())?;
            Deck::open(name, &input[2 + length..])?
        };
        if let Some(prefs) = &registry.preferences {
            deck.set_preferences(prefs)?;
        }
        let output = serde_json::to_vec(&deck.inspect()?).map_err(|e| e.to_string())?;
        let session = buffers.id()?;
        let rev = deck.revision();
        registry.sessions.insert(
            session,
            Owner {
                deck,
                prepared: None,
                show: None,
                playback: Default::default(),
                playback_slide: None,
                preview: None,
                copied: false,
                media_reset: false,
                mark: None,
            },
        );
        return Ok((session, rev, output));
    }
    let owner = registry.sessions.get_mut(&id).ok_or("Presentation is closed.")?;
    let output = match action {
        3 => {
            let mut state = owner.deck.inspect()?;
            if !state["mediaAction"].is_null() {
                owner.deck.playback_control(&mut owner.playback, &state["mediaAction"])?;
            }
            state["videoComposited"] = json!(true);
            state["media"] = owner.playback.status();
            state["media"]["reset"] = json!(owner.media_reset);
            serde_json::to_vec(&state).map_err(|e| e.to_string())?
        }
        4 => serde_json::to_vec(&owner.deck.commands()).map_err(|e| e.to_string())?,
        5 => {
            owner.deck.check_revision(revision)?;
            if owner.prepared.is_some() {
                return Err("Finish saving the pending edit first.".into());
            }
            let ops = parse(input)?;
            let ops = ops.as_array().ok_or("Expected an array of presentation edits.")?;
            if ops.is_empty() || ops.len() > 100 {
                return Err("Choose 1–100 edits.".into());
            }
            if ops.len() > 1 && ops.iter().any(|op| matches!(op.get("id").and_then(Value::as_str), Some("edit.undo" | "edit.redo"))) {
                return Err("Undo and Redo must be separate edits.".into());
            }
            let mut draft = owner.deck.fork()?;
            if ops.iter().any(|op| op["id"].as_str().is_some_and(|id| id.starts_with("edit.paste"))) {
                draft.set_clipboard(registry.clipboard.clone());
            }
            apply_ops(&mut draft, ops)?;
            if ops.len() > 1 && ops.iter().all(|op| op.get("kind").and_then(Value::as_str).unwrap_or("command") == "command") {
                draft.coalesce_history(&owner.deck)?;
            }
            let inspection = serde_json::to_vec(&draft.fork()?.inspect()?).map_err(|e| e.to_string())?;
            if inspection.len() > MAX_FILE.saturating_sub(64) {
                return Err("Presentation inspection exceeds the mobile response budget.".into());
            }
            let output = draft.native_bytes()?;
            owner.copied = ops.iter().any(|op| matches!(op["id"].as_str(), Some("edit.copy" | "edit.cut")));
            owner.prepared = Some(draft);
            output
        }
        6 => {
            owner.preview = None;
            owner.deck.check_revision(revision)?;
            owner.deck = owner.prepared.take().ok_or("No prepared presentation edit.")?;
            owner.deck.mark_saved()?;
            if owner.copied {
                registry.clipboard = owner.deck.clipboard();
                owner.copied = false;
            }
            let mut state = owner.deck.inspect()?;
            let requests = state["requests"].as_array().cloned().unwrap_or_default();
            let mut warnings = Vec::new();
            let reset = match owner.deck.sync_playback(&mut owner.playback) {
                Ok(changed) => changed,
                Err(message) => {
                    warnings.push(message);
                    true
                }
            };
            for request in requests {
                if request["kind"] == "media" {
                    let params = json!({"action":request["action"],"id":request["shape"],"from":request["ms"],"ms":request["ms"]});
                    if let Err(message) = owner.deck.playback_control(&mut owner.playback, &params) {
                        warnings.push(message);
                    }
                }
            }
            state["videoComposited"] = json!(true);
            state["media"] = owner.playback.status();
            owner.media_reset |= reset;
            state["media"]["reset"] = json!(owner.media_reset);
            state["warnings"] = json!(warnings);
            serde_json::to_vec(&state).map_err(|e| e.to_string())?
        }
        7 => {
            owner.preview = None;
            owner.prepared = None;
            Vec::new()
        }
        8 => owner.deck.render_playback(&parse(input)?, &mut owner.playback)?.to_png(),
        9 => {
            let params = parse(input)?;
            owner.deck.export(params["format"].as_str().ok_or("Choose an export format.")?, params.get("options").unwrap_or(&json!({})))?
        }
        10 => owner.deck.native_bytes()?,
        11 => {
            let params = parse(input)?;
            serde_json::to_vec(
                &owner.deck.query(params["id"].as_str().ok_or("Choose a query.")?, params.get("params").unwrap_or(&json!({})))?,
            )
            .map_err(|e| e.to_string())?
        }
        14 => {
            owner.deck.check_revision(revision)?;
            let params = parse(input)?;
            if params["action"] == "start" {
                let mut show = owner.deck.start_show(params["from"].as_u64().map(|i| i as usize))?;
                show.configure(&params)?;
                owner.show = Some(show);
            }
            let show = owner.show.as_mut().ok_or("Start the presentation first.")?;
            if show.revision != revision {
                return Err("Presentation changed. Restart the slide show.".into());
            }
            let tick = json!({"action":"tick"});
            let mut state = show.control(if params["action"] == "start" { &tick } else { &params })?;
            if state["active"] == true && state["ended"] != true {
                let slide = state["slide"].as_u64().unwrap_or(0) as usize;
                if owner.playback_slide != Some(slide) || params["action"] == "start" {
                    owner.deck.playback_start_slide(&mut owner.playback, slide)?;
                    owner.playback_slide = Some(slide);
                }
            } else {
                owner.playback.stop_all();
                owner.playback_slide = None;
                if state["active"] != true {
                    owner.deck.finish_show(show)?;
                }
            }
            if !state["mediaAction"].is_null() {
                owner.deck.playback_control(&mut owner.playback, &state["mediaAction"])?;
            }
            state["videoComposited"] = json!(true);
            state["media"] = owner.playback.status();
            serde_json::to_vec(&state).map_err(|e| e.to_string())?
        }
        15 => {
            owner.deck.check_revision(revision)?;
            let params = parse(input)?;
            let show = owner.show.as_ref().ok_or("Start the presentation first.")?;
            if show.revision != revision {
                return Err("Presentation changed. Restart the slide show.".into());
            }
            show.frame_playback(params["maxSide"].as_u64().unwrap_or(960).min(u32::MAX as u64) as u32, &mut owner.playback)?.to_png()
        }
        16 => {
            owner.deck.check_revision(revision)?;
            if owner.prepared.is_some() {
                return Err("Finish saving the pending edit first.".into());
            }
            if input.len() < 2 {
                return Err("Missing media metadata.".into());
            }
            let length = u16::from_le_bytes([input[0], input[1]]) as usize;
            if length > 2048 || input.len() < 2 + length {
                return Err("Invalid media metadata.".into());
            }
            let meta = parse(&input[2..2 + length])?;
            let mut draft = owner.deck.fork()?;
            draft.import_media(&meta, &input[2 + length..], revision)?;
            let output = draft.native_bytes()?;
            owner.prepared = Some(draft);
            output
        }
        25 => owner.deck.clipboard_bytes()?,
        26 => {
            owner.deck.check_revision(revision)?;
            owner.deck.clipboard_from_bytes(input)?;
            registry.clipboard = owner.deck.clipboard();
            Vec::new()
        }
        23 => {
            owner.deck.check_revision(revision)?;
            let params = parse(input)?;
            let ops = params["ops"].as_array().ok_or("Expected gesture events.")?;
            if ops.is_empty() || ops.len() > 100 || ops.iter().any(|op| !matches!(op["kind"].as_str(), Some("pointer" | "tool"))) {
                return Err("Use 1–100 pointer or tool events for preview.".into());
            }
            let mut draft = owner.deck.fork()?;
            apply_ops(&mut draft, ops)?;
            let png = draft.render(&json!({"maxSide":params["maxSide"].as_u64().unwrap_or(640)}))?.to_png();
            owner.preview = Some(draft);
            png
        }
        24 => {
            owner.deck.check_revision(revision)?;
            serde_json::to_vec(&match owner.preview.as_mut() {
                Some(preview) => preview.inspect()?,
                None => owner.deck.fork()?.inspect()?,
            })
            .map_err(|e| e.to_string())?
        }
        19 => {
            owner.deck.check_revision(revision)?;
            let result = {
                let params = parse(input)?;
                if matches!(params["action"].as_str(), Some("flush" | "stopAll" | "pauseAll")) {
                    owner.media_reset = false;
                }
                owner.deck.playback_control(&mut owner.playback, &params)?
            };
            serde_json::to_vec(&result).map_err(|e| e.to_string())?
        }
        20 => {
            owner.deck.check_revision(revision)?;
            let output = owner.playback.mix(&parse(input)?)?;
            owner.deck.update_media_status(&owner.playback);
            output
        }
        21 => {
            owner.deck.check_revision(revision)?;
            owner.playback.frame(&parse(input)?)?
        }
        18 => {
            owner.deck.check_revision(revision)?;
            if owner.prepared.is_some() {
                return Err("Finish saving the pending edit first.".into());
            }
            let mut draft = owner.deck.fork()?;
            draft.native_text(&parse(input)?, revision)?;
            let output = draft.native_bytes()?;
            owner.prepared = Some(draft);
            output
        }
        27 => {
            let mark = owner.deck.history_mark()?;
            let depth = mark.depth();
            owner.mark = Some(mark);
            serde_json::to_vec(&json!({"revision": owner.deck.revision(), "depth": depth})).map_err(|e| e.to_string())?
        }
        28 => {
            if owner.prepared.is_some() {
                return Err("Finish saving the pending edit first.".into());
            }
            let mark = owner.mark.as_ref().ok_or("Mark the history before squashing it.")?;
            let squashed = owner.deck.squash_history(mark, revision, senko_decks_engine::SENKO_EDIT)?;
            owner.mark = None;
            serde_json::to_vec(&json!({"squashed": squashed, "revision": owner.deck.revision()})).map_err(|e| e.to_string())?
        }
        _ => return Err("Unknown presentation action.".into()),
    };
    Ok((id, owner.deck.revision(), output))
}

/// A batch is all or nothing, and its caller gets one message back. That message says which edit stopped the batch.
fn apply_ops(draft: &mut Deck, ops: &[Value]) -> std::result::Result<(), String> {
    for (index, op) in ops.iter().enumerate() {
        apply_op(draft, op).map_err(|message| {
            if ops.len() == 1 {
                return message;
            }
            let name = op.get("id").and_then(Value::as_str).or_else(|| op.get("kind").and_then(Value::as_str)).unwrap_or("edit");
            format!("Edit {} of {} (`{name}`) failed, so none of them were applied: {message}", index + 1, ops.len())
        })?;
    }
    Ok(())
}

fn apply_op(draft: &mut Deck, op: &Value) -> std::result::Result<(), String> {
    let expected = draft.revision();
    match op.get("kind").and_then(Value::as_str).unwrap_or("command") {
        "command" => {
            draft.execute(op["id"].as_str().ok_or("Missing command.")?, op.get("params").unwrap_or(&json!({})), expected)?;
        }
        "pointer" => {
            draft.pointer(serde_json::from_value(op["event"].clone()).map_err(|e| e.to_string())?, expected)?;
        }
        "ink" => draft.ink(op["points"].as_array().ok_or("Missing ink points.")?, expected)?,
        "tool" => {
            let tool = serde_json::from_value(op["tool"].clone()).map_err(|e| e.to_string())?;
            if op["resume"] == true {
                draft.resume_tool(tool, expected)?;
            } else {
                draft.set_tool(tool, expected)?;
            }
        }
        "finish" => draft.finish_path(op["closed"].as_bool().unwrap_or(false), op["cancel"].as_bool().unwrap_or(false), expected)?,
        _ => return Err("Unknown presentation edit kind.".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn call(action: u32, id: u64, revision: u64, input: &[u8]) -> (u32, u64, u64, Vec<u8>) {
        let r = unsafe { sd_call(action, id, revision, input.as_ptr(), input.len()) };
        let bytes = if r.len == 0 { vec![] } else { unsafe { std::slice::from_raw_parts(r.data, r.len).to_vec() } };
        if r.buffer != 0 {
            unsafe { sd_call(13, r.buffer, 0, std::ptr::null(), 0) };
        }
        (r.status, r.session, r.revision, bytes)
    }
    #[test]
    fn media_reset_survives_inspection_and_show_completion_stops_all_voices() {
        let (status, id, revision, _) = call(1, 0, 0, b"{}");
        assert_eq!(status, 0);
        let meta = serde_json::to_vec(&json!({"id":"insert.video","name":"clip.mp4"})).unwrap();
        let mut packet = (meta.len() as u16).to_le_bytes().to_vec();
        packet.extend(meta);
        packet.extend(include_bytes!("../../engine/tests/fixtures/clip-h264.mp4"));
        assert_eq!(call(16, id, revision, &packet).0, 0);
        let commit = call(6, id, revision, b"");
        assert_eq!(commit.0, 0);
        let revision = commit.2;
        assert_eq!(call(5, id, revision, br#"[{"id":"media.options","params":{"autoplay":true}}]"#).0, 0);
        let revision = call(6, id, revision, b"").2;
        assert_eq!(call(14, id, revision, br#"{"action":"start"}"#).0, 0);
        assert_eq!(call(5, id, revision, br#"[{"id":"media.options","params":{"volume":0.5}}]"#).0, 0);
        let commit = call(6, id, revision, b"");
        assert_eq!(commit.0, 0);
        let revision = commit.2;
        assert_eq!(serde_json::from_slice::<Value>(&commit.3).unwrap()["media"]["reset"], true);
        assert_eq!(serde_json::from_slice::<Value>(&call(3, id, 0, b"").3).unwrap()["media"]["reset"], true);
        assert_eq!(call(19, id, revision, br#"{"action":"flush"}"#).0, 0);
        assert_eq!(serde_json::from_slice::<Value>(&call(3, id, 0, b"").3).unwrap()["media"]["reset"], false);
        assert_eq!(call(14, id, revision, br#"{"action":"start"}"#).0, 0);
        let end = call(14, id, revision, br#"{"action":"next"}"#);
        assert_eq!(end.0, 0);
        let end: Value = serde_json::from_slice(&end.3).unwrap();
        assert_eq!(end["ended"], true);
        assert_eq!(end["media"]["voices"], json!([]));
        call(12, id, 0, b"");
    }
    #[test]
    fn prepare_cancel_commit_and_stale_revision_are_transactional() {
        let (status, id, revision, _) = call(1, 0, 0, b"{}");
        assert_eq!(status, 0);
        let before = call(10, id, revision, b"").3;
        let ops = br#"[{"id":"slide.notes","params":{"text":"New notes"}}]"#;
        let prepared = call(5, id, revision, ops);
        assert_eq!(prepared.0, 0);
        assert_ne!(prepared.3, before);
        assert_eq!(call(10, id, revision, b"").3, before);
        assert_ne!(call(5, id, revision, ops).0, 0);
        assert_eq!(call(7, id, revision, b"").0, 0);
        assert_eq!(call(10, id, revision, b"").3, before);
        assert_eq!(call(5, id, revision, ops).0, 0);
        assert_ne!(call(6, id, revision + 1, b"").0, 0);
        assert_eq!(call(6, id, revision, b"").0, 0);
        assert_ne!(call(10, id, 0, b"").3, before);
        let info: Value = serde_json::from_slice(&call(3, id, 0, b"").3).unwrap();
        assert_eq!(info["document"]["dirty"], json!(false));
        assert_ne!(call(5, id, revision, ops).0, 0);
        assert_eq!(call(12, id, 0, b"").0, 0);
        assert_eq!(call(12, id, 0, b"").0, 0);
        assert_ne!(call(3, id, 0, b"").0, 0);
    }
    #[test]
    fn failed_batch_does_not_publish_any_edit() {
        let (_, id, revision, _) = call(1, 0, 0, b"{}");
        let before = call(10, id, revision, b"").3;
        let ops = br#"[{"id":"slide.notes","params":{"text":"Should not persist"}},{"id":"missing","params":{}}]"#;
        assert_ne!(call(5, id, revision, ops).0, 0);
        assert_eq!(call(10, id, revision, b"").3, before);
        assert_ne!(call(6, id, revision, b"").0, 0);
        call(12, id, 0, b"");
    }
    #[test]
    fn a_failed_batch_names_the_edit_that_stopped_it() {
        let (_, id, revision, _) = call(1, 0, 0, b"{}");
        let ops = br##"[{"id":"slide.notes","params":{"text":"One"}},{"id":"slide.new","params":{"layout":"blank"}},{"id":"shape.fill","params":{"id":999999,"color":"#FF0000"}},{"id":"slide.notes","params":{"text":"Four"}}]"##;
        let failed = call(5, id, revision, ops);
        assert_eq!(failed.0, 1);
        assert_eq!(
            String::from_utf8(failed.3).unwrap(),
            "Edit 3 of 4 (`shape.fill`) failed, so none of them were applied: There is no object 999999 on this slide. Inspect the slide for the ids of its objects."
        );
        let alone = call(5, id, revision, br##"[{"id":"shape.fill","params":{"id":999999,"color":"#FF0000"}}]"##);
        assert_eq!(
            String::from_utf8(alone.3).unwrap(),
            "There is no object 999999 on this slide. Inspect the slide for the ids of its objects."
        );
        call(12, id, 0, b"");
    }
    #[test]
    fn a_pressure_stroke_is_one_edit_of_any_length_never_a_preview() {
        let (_, id, revision, _) = call(1, 0, 0, b"{}");
        let before = call(10, id, revision, b"").3;
        let points: Vec<Value> = (0..1000).map(|i| json!([f64::from(i) * 0.5, 40.0, f64::from(i) / 1000.0])).collect();
        let tool = json!({"kind":"tool","tool":{"kind":"ink","mode":"pen","color":{"r":194,"g":103,"b":66,"a":255},"width":2.0}});
        let ops = serde_json::to_vec(&json!([tool, {"kind":"ink","points":points}])).unwrap();
        assert_eq!(call(5, id, revision, &ops).0, 0);
        let (status, _, stroked, _) = call(6, id, revision, b"");
        assert_eq!(status, 0);
        assert_ne!(call(10, id, stroked, b"").3, before);
        assert_eq!(call(5, id, stroked, br#"[{"id":"edit.undo"}]"#).0, 0);
        let (_, _, undone, _) = call(6, id, stroked, b"");
        assert_eq!(call(10, id, undone, b"").3, before, "one undo removes the whole stroke");
        let preview = serde_json::to_vec(&json!({"ops":[{"kind":"ink","points":[[0,0],[1,1]]}]})).unwrap();
        assert_ne!(call(23, id, undone, &preview).0, 0);
        call(12, id, 0, b"");
    }
    #[test]
    fn a_multi_command_edit_has_one_undo_step() {
        let (_, id, revision, _) = call(1, 0, 0, b"{}");
        let before = call(10, id, revision, b"").3;
        let edits = br#"[{"id":"slide.notes","params":{"text":"Batch notes"}},{"id":"insert.textBox","params":{"text":"Batch text"}}]"#;
        assert_eq!(call(5, id, revision, edits).0, 0);
        let (_, _, next, _) = call(6, id, revision, b"");
        assert_eq!(call(5, id, next, br#"[{"id":"edit.undo","params":{}}]"#).0, 0);
        assert_eq!(call(6, id, next, b"").0, 0);
        assert_eq!(call(10, id, 0, b"").3, before);
        call(12, id, 0, b"");
    }

    #[test]
    fn gesture_preview_is_private_and_final_move_has_one_undo_step() {
        let (_, id, revision, _) = call(1, 0, 0, br#"{"blank":true}"#);
        let ops=br#"[{"id":"slide.new","params":{"layout":"blank"}},{"id":"shape.insert","params":{"preset":"rect","rect":[100,100,100,100]}}]"#;
        assert_eq!(call(5, id, revision, ops).0, 0);
        let (_, _, revision, _) = call(6, id, revision, b"");
        let before = call(10, id, revision, b"").3;
        let preview=br#"{"ops":[{"kind":"tool","tool":{"kind":"select"}},{"kind":"pointer","event":{"kind":"down","x":150,"y":150}},{"kind":"pointer","event":{"kind":"drag","x":220,"y":220}}],"maxSide":256}"#;
        let image = call(23, id, revision, preview);
        assert_eq!(image.0, 0);
        assert_eq!(image.2, revision);
        assert!(image.3.starts_with(b"\x89PNG"));
        assert_eq!(call(10, id, revision, b"").3, before);
        let view: Value = serde_json::from_slice(&call(24, id, revision, b"").3).unwrap();
        assert!(view["slide"]["shapes"][0]["box"][0].as_f64().unwrap() > 100.0);
        let mut ops: Value = serde_json::from_slice(preview).unwrap();
        ops["ops"].as_array_mut().unwrap().push(json!({"kind":"pointer","event":{"kind":"up","x":220,"y":220}}));
        assert_eq!(call(5, id, revision, &serde_json::to_vec(&ops["ops"]).unwrap()).0, 0);
        let (_, _, revision, _) = call(6, id, revision, b"");
        assert_eq!(call(5, id, revision, br#"[{"id":"edit.undo","params":{}}]"#).0, 0);
        call(6, id, revision, b"");
        assert_eq!(call(10, id, 0, b"").3, before);
        call(12, id, 0, b"");
    }

    #[test]
    fn native_reopen_is_safe_from_a_small_host_thread_stack() {
        std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(|| {
                let (status, id, _, _) = call(1, 0, 0, b"{}");
                assert_eq!(status, 0);
                let native = call(10, id, 0, b"").3;
                call(12, id, 0, b"");
                let name = b"Presentation.deckcraft";
                let mut packet = (name.len() as u16).to_le_bytes().to_vec();
                packet.extend_from_slice(name);
                packet.extend_from_slice(&native);
                let (status, id, _, _) = call(2, 0, 0, &packet);
                assert_eq!(status, 0);
                call(12, id, 0, b"");
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn invalid_null_and_oversized_inputs_are_errors() {
        for len in [1, MAX_FILE + 243] {
            let r = unsafe { sd_call(1, 0, 0, std::ptr::null(), len) };
            assert_ne!(r.status, 0);
            if r.buffer != 0 {
                unsafe { sd_call(13, r.buffer, 0, std::ptr::null(), 0) };
            }
        }
        assert_ne!(call(2, 0, 0, &[255, 255]).0, 0);
    }

    #[test]
    fn history_mark_and_squash_make_one_senko_edit_step() {
        let (_, id, revision, _) = call(1, 0, 0, b"{}");
        let before = call(10, id, revision, b"").3;
        let mark: Value = serde_json::from_slice(&call(27, id, revision, b"").3).unwrap();
        assert_eq!(mark["revision"], json!(revision), "a mark changes nothing");
        assert_eq!(mark["depth"], json!(0), "a new deck has no undo steps");
        assert_eq!(call(5, id, revision, br#"[{"id":"insert.textBox","params":{"text":"One","rect":[40,40,200,60]}}]"#).0, 0);
        let (_, _, revision, _) = call(6, id, revision, b"");
        assert_eq!(call(5, id, revision, br#"[{"id":"insert.textBox","params":{"text":"Two","rect":[40,140,200,60]}}]"#).0, 0);
        let (_, _, revision, _) = call(6, id, revision, b"");
        let (status, _, squashed, reply) = call(28, id, revision, b"");
        assert_eq!(status, 0);
        assert_eq!(serde_json::from_slice::<Value>(&reply).unwrap()["squashed"], json!(true));
        assert_eq!(squashed, revision + 1);
        let info: Value = serde_json::from_slice(&call(11, id, 0, br#"{"id":"document.inspect"}"#).3).unwrap();
        assert_eq!(info["undo"], json!("Senko edit"));
        assert_eq!(call(5, id, squashed, br#"[{"id":"edit.undo","params":{}}]"#).0, 0);
        let (_, _, undone, _) = call(6, id, squashed, b"");
        assert_eq!(call(10, id, 0, b"").3, before, "one undo takes both batches back");
        let (status, _, _, message) = call(28, id, undone, b"");
        assert_ne!(status, 0, "the squash cleared the mark");
        assert!(String::from_utf8_lossy(&message).contains("Mark the history"), "refused for the missing mark, not a stale revision");
        call(12, id, 0, b"");
    }

    #[test]
    fn history_squash_refuses_stale_revisions_pending_edits_and_no_mark() {
        let (_, id, revision, _) = call(1, 0, 0, b"{}");
        let (_, other, other_revision, _) = call(1, 0, 0, b"{}");
        call(27, other, other_revision, b"");
        let (status, _, _, message) = call(28, id, revision, b"");
        assert_ne!(status, 0, "no mark yet; another session's mark never applies here");
        assert!(String::from_utf8_lossy(&message).contains("Mark the history"));
        call(12, other, 0, b"");
        call(27, id, revision, b"");
        assert_eq!(call(5, id, revision, br#"[{"id":"insert.textBox","params":{"text":"Senko","rect":[40,40,200,60]}}]"#).0, 0);
        let (_, _, senko, _) = call(6, id, revision, b"");
        assert_eq!(call(5, id, senko, br#"[{"id":"insert.textBox","params":{"text":"Chat","rect":[40,140,200,60]}}]"#).0, 0);
        assert_ne!(call(28, id, senko, b"").0, 0, "refused while a prepared edit waits");
        let (_, _, now, _) = call(6, id, senko, b"");
        let (status, _, after, message) = call(28, id, senko, b"");
        assert_ne!(status, 0);
        assert!(String::from_utf8_lossy(&message).contains("Presentation changed"));
        assert_eq!(after, now, "a stale squash changes nothing");
        let info: Value = serde_json::from_slice(&call(11, id, 0, br#"{"id":"document.inspect"}"#).3).unwrap();
        assert_ne!(info["undo"], json!("Senko edit"));
        let (status, _, _, reply) = call(28, id, now, b"");
        assert_eq!(status, 0, "the mark stayed after the stale refusal");
        assert_eq!(serde_json::from_slice::<Value>(&reply).unwrap()["squashed"], json!(true));
        call(12, id, 0, b"");
    }

    #[test]
    fn history_mark_again_replaces_the_old_one() {
        let (_, id, revision, _) = call(1, 0, 0, b"{}");
        call(27, id, revision, b"");
        assert_eq!(call(5, id, revision, br#"[{"id":"insert.textBox","params":{"text":"Mine","rect":[40,40,200,60]}}]"#).0, 0);
        let (_, _, mine, _) = call(6, id, revision, b"");
        let after_mine = call(10, id, 0, b"").3;
        let mark: Value = serde_json::from_slice(&call(27, id, mine, b"").3).unwrap();
        assert_eq!(mark["depth"], json!(1), "the second mark sees the step before it");
        assert_eq!(call(5, id, mine, br#"[{"id":"insert.textBox","params":{"text":"One","rect":[40,140,200,60]}}]"#).0, 0);
        let (_, _, revision, _) = call(6, id, mine, b"");
        assert_eq!(call(5, id, revision, br#"[{"id":"insert.textBox","params":{"text":"Two","rect":[40,240,200,60]}}]"#).0, 0);
        let (_, _, revision, _) = call(6, id, revision, b"");
        let (status, _, squashed, reply) = call(28, id, revision, b"");
        assert_eq!(status, 0);
        assert_eq!(serde_json::from_slice::<Value>(&reply).unwrap()["squashed"], json!(true));
        assert_eq!(call(5, id, squashed, br#"[{"id":"edit.undo","params":{}}]"#).0, 0);
        let (_, _, undone, _) = call(6, id, squashed, b"");
        assert_eq!(call(10, id, 0, b"").3, after_mine, "only the steps after the second mark merged");
        let info: Value = serde_json::from_slice(&call(11, id, 0, br#"{"id":"document.inspect"}"#).3).unwrap();
        assert_ne!(info["undo"], json!("Senko edit"), "the step before the second mark stayed its own");
        assert!(!info["undo"].is_null(), "and is still there to undo at {undone}");
        call(12, id, 0, b"");
    }

    #[test]
    fn history_squash_with_nothing_since_the_mark_is_a_no_op() {
        let (_, id, revision, _) = call(1, 0, 0, b"{}");
        call(27, id, revision, b"");
        let (status, _, after, reply) = call(28, id, revision, b"");
        assert_eq!(status, 0);
        assert_eq!(after, revision);
        assert_eq!(serde_json::from_slice::<Value>(&reply).unwrap()["squashed"], json!(false));
        call(12, id, 0, b"");
    }
}
