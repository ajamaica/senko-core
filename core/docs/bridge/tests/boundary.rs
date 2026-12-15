//! `wd_call` from Rust, as a foreign caller would use it. These tests share the one registry and
//! its `MAX_SESSIONS`, so each test that opens sessions holds [`SESSIONS`] while it runs.
#![allow(unsafe_code)]
use std::sync::{Arc, Barrier, Mutex, MutexGuard, PoisonError};

use senko_docs_bridge::*;
use serde_json::json;

static SESSIONS: Mutex<()> = Mutex::new(());

/// One session-holding test at a time, so none is refused by another's sessions.
fn sessions() -> MutexGuard<'static, ()> {
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Out {
    status: u32,
    session: u64,
    revision: u64,
    /// Whether the result came with a buffer (`data` is NULL and `len` 0 without one).
    buffered: bool,
    bytes: Vec<u8>,
}

fn call(action: u32, id: u64, revision: u64, input: &[u8]) -> Out {
    // SAFETY: `input` outlives the call; the buffer is copied before it is released.
    unsafe {
        let r = wd_call(action, id, revision, if input.is_empty() { std::ptr::null() } else { input.as_ptr() }, input.len());
        let bytes = if r.len == 0 { Vec::new() } else { std::slice::from_raw_parts(r.data, r.len).to_vec() };
        let buffered = r.buffer != 0;
        if buffered {
            assert_eq!(wd_call(WD_RELEASE, r.buffer, 0, std::ptr::null(), 0).status, WD_OK);
        } else {
            assert!(r.data.is_null() && r.len == 0, "data without a buffer");
        }
        Out { status: r.status, session: r.session, revision: r.revision, buffered, bytes }
    }
}

fn envelope(name: &str, password: &str, file: &[u8]) -> Vec<u8> {
    let mut packet = (name.len() as u16).to_le_bytes().to_vec();
    packet.extend(name.as_bytes());
    packet.extend((password.len() as u16).to_le_bytes());
    packet.extend(password.as_bytes());
    packet.extend(file);
    packet
}

fn json(out: &Out) -> serde_json::Value {
    serde_json::from_slice(&out.bytes).expect("json")
}

fn docs(rel: &str) -> Vec<u8> {
    std::fs::read(format!("{}/../../../docs/{rel}", env!("CARGO_MANIFEST_DIR"))).expect(rel)
}

/// The metadata and the bytes of a WD_SAVE_AS or raster WD_PAGE result.
fn split(out: &Out) -> (serde_json::Value, &[u8]) {
    let meta_len = u32::from_le_bytes(out.bytes[..4].try_into().expect("len")) as usize;
    (serde_json::from_slice(&out.bytes[4..4 + meta_len]).expect("meta"), &out.bytes[4 + meta_len..])
}

fn body_text(id: u64, revision: u64) -> String {
    json(&call(WD_RUN, id, revision, br#"{"id":"document.text","params":{}}"#))["result"]["text"].as_str().expect("text").to_string()
}

#[test]
fn pointers_lengths_and_handles_are_checked_before_use() {
    // SAFETY: every call below is rejected before memory is read.
    unsafe {
        assert_eq!(wd_call(WD_OPEN, 0, 0, std::ptr::null(), 1).status, WD_INVALID);
        assert_eq!(wd_call(WD_OPEN, 0, 0, b"x".as_ptr(), usize::MAX).status, WD_INVALID);
        assert_eq!(wd_call(WD_ADD_FONT, 0, 0, b"x".as_ptr(), usize::MAX).status, WD_INVALID);
        assert_eq!(wd_call(WD_INSPECT, 0, 0, b"x".as_ptr(), 1).status, WD_INVALID);
        assert_eq!(wd_call(99, 0, 0, std::ptr::null(), 0).status, WD_INVALID);
        assert_eq!(WD_LAST, WD_HISTORY_UNMARK);
        assert_eq!(wd_call(WD_LAST + 1, 0, 0, std::ptr::null(), 0).status, WD_INVALID);
        // The history actions: mark and unmark take no input, a squash at most 4 KiB.
        assert_eq!(wd_call(WD_HISTORY_MARK, 0, 0, b"x".as_ptr(), 1).status, WD_INVALID);
        assert_eq!(wd_call(WD_HISTORY_UNMARK, 0, 0, b"x".as_ptr(), 1).status, WD_INVALID);
        assert_eq!(wd_call(WD_HISTORY_SQUASH, 0, 0, b"x".as_ptr(), 4097).status, WD_INVALID);
        // The AI actions' inputs are capped before they are read; those without input take none.
        for action in [
            WD_READ_BLOCKS,
            WD_AGENT_EDIT,
            WD_PREPARE_AGENT_EDIT,
            WD_SET_MARKDOWN,
            WD_PARSE_MARKDOWN,
            WD_DRAFT_REQUEST,
            WD_DRAFT_KEEP,
            WD_DRAFT_TEXT,
        ] {
            assert_eq!(wd_call(action, 0, 0, b"x".as_ptr(), MAX_AI_BYTES + 1).status, WD_INVALID, "{action}");
        }
        assert_eq!(wd_call(WD_OUTLINE, 0, 0, b"x".as_ptr(), 1).status, WD_INVALID);
        assert_eq!(wd_call(WD_MARKDOWN, 0, 0, b"x".as_ptr(), 1).status, WD_INVALID);
        assert_eq!(wd_call(0, 0, 0, std::ptr::null(), 0).status, WD_INVALID);
        assert_eq!(wd_call(WD_RELEASE, 0, 0, std::ptr::null(), 0).status, WD_HANDLE);
        assert_eq!(wd_call(WD_INSPECT, u64::MAX, 0, std::ptr::null(), 0).status, WD_HANDLE);
    }
    let bad = call(WD_OPEN, 0, 0, &envelope("a/b.docx", "", b"x"));
    assert_eq!((bad.status, json(&bad)["code"].as_str()), (WD_INVALID, Some("invalid")));
    for packet in [&b"\x00\x00x"[..], b"\x05\x00ab", b"\x01", b"\x01\x00a\x09\x00x"] {
        let malformed = call(WD_OPEN, 0, 0, packet);
        assert_eq!((malformed.status, json(&malformed)["code"].as_str()), (WD_INVALID, Some("invalid")), "{packet:?}");
    }
}

#[test]
fn open_run_save_and_reopen_through_the_abi() {
    let _sessions = sessions();
    let opened = call(WD_OPEN, 0, 0, &envelope("01-plain.docx", "", &docs("fixtures/01-plain.docx")));
    assert_eq!((opened.status, opened.revision), (WD_OK, 1));
    assert_eq!((json(&opened)["warnings"].is_array(), json(&opened)["encrypted"].as_bool()), (true, Some(false)));
    let id = opened.session;
    let ran = call(WD_RUN, id, 1, br#"{"id":"text.insert","params":{"text":"Senko "}}"#);
    assert_eq!((ran.status, ran.revision, json(&ran)["revision"].as_u64()), (WD_OK, 2, Some(2)));
    assert!(body_text(id, 2).starts_with("Senko Hello"));
    let commands = call(WD_COMMANDS, id, 0, &[]);
    let ids: Vec<String> = json(&commands).as_array().expect("list").iter().map(|c| c["id"].as_str().expect("id").to_string()).collect();
    assert!(ids.iter().any(|c| c == "text.insert") && !ids.iter().any(|c| c == "review.readAloud"), "blocked commands are left out");
    let inspected = call(WD_INSPECT, id, 0, &[]);
    assert_eq!((json(&inspected)["name"].as_str(), json(&inspected)["revision"].as_u64()), (Some("01-plain.docx"), Some(2)));
    let page = call(WD_PAGE, id, 0, br#"{"page":0}"#);
    assert_eq!((page.status, json(&page)["pages"].as_u64()), (WD_OK, Some(1)));
    let raster = call(WD_PAGE, id, 0, br#"{"page":0,"raster":{"x":0,"y":0,"width":10,"height":10,"scale":3}}"#);
    let (meta, pixels) = split(&raster);
    assert_eq!((meta["width"].as_u64(), meta["format"].as_str(), pixels.len()), (Some(30), Some("rgba8"), 30 * 30 * 4));
    let hit = call(WD_HIT, id, 0, br#"{"pos":{"block":0,"off":0}}"#);
    assert!(json(&hit)["caret"]["height"].as_f64().is_some_and(|h| h > 0.0));
    let saved = call(WD_SAVE_AS, id, 0, b"docx");
    assert_eq!(saved.status, WD_OK);
    let (meta, file) = split(&saved);
    assert_eq!((meta["format"].as_str(), meta["encrypted"].as_bool(), meta["warnings"].is_array()), (Some("docx"), Some(false), true));
    let reopened = call(WD_OPEN, 0, 0, &envelope("saved.docx", "", file));
    assert_eq!(reopened.status, WD_OK);
    assert!(body_text(reopened.session, 1).starts_with("Senko Hello"));
    assert_eq!(call(WD_SAVE_AS, id, 0, b"xlsx").status, WD_INVALID);
    assert_eq!(call(WD_CLOSE, id, 0, &[]).status, WD_OK);
    assert_eq!(call(WD_CLOSE, id, 0, &[]).status, WD_HANDLE);
    assert_eq!(call(WD_CLOSE, reopened.session, 0, &[]).status, WD_OK);
}

/// A Word document encrypted with a password opens with it, and saves as `.docx` with it again.
#[test]
fn a_password_opens_an_encrypted_document_and_stays_with_it() {
    let _sessions = sessions();
    let file = docs("wordcraft/d02-encrypted.docx");
    for password in ["", "wrong"] {
        let refused = call(WD_OPEN, 0, 0, &envelope("d02-encrypted.docx", password, &file));
        assert_eq!((refused.status, json(&refused)["code"].as_str()), (WD_ENGINE, Some("encrypted")), "{password:?}");
    }
    let opened = call(WD_OPEN, 0, 0, &envelope("d02-encrypted.docx", "Senko-D1a", &file));
    assert_eq!((opened.status, json(&opened)["encrypted"].as_bool()), (WD_OK, Some(true)));
    let saved = call(WD_SAVE_AS, opened.session, 0, b"docx");
    let (meta, bytes) = split(&saved);
    assert_eq!(meta["encrypted"], true);
    let plain = call(WD_OPEN, 0, 0, &envelope("saved.docx", "", bytes));
    assert_eq!(json(&plain)["code"], "encrypted");
    let again = call(WD_OPEN, 0, 0, &envelope("saved.docx", "Senko-D1a", bytes));
    assert_eq!(again.status, WD_OK);
    let text = call(WD_SAVE_AS, opened.session, 0, b"txt");
    let (meta, _) = split(&text);
    assert_eq!(meta["encrypted"], false);
    assert!(meta["warnings"].to_string().contains("isn't protected"), "{meta}");
    for id in [opened.session, again.session] {
        assert_eq!(call(WD_CLOSE, id, 0, &[]).status, WD_OK);
    }
}

#[test]
fn errors_carry_a_code_and_blocked_commands_have_their_own_status() {
    let _sessions = sessions();
    let created = call(WD_CREATE, 0, 0, &[]);
    assert_eq!((created.status, created.revision), (WD_OK, 1));
    let id = created.session;
    for body in [&br#"{"id":"review.readAloud","params":{}}"#[..], br#"{"id":"insert.picture","params":{"path":"/etc/hosts"}}"#] {
        let blocked = call(WD_RUN, id, 1, body);
        assert_eq!((blocked.status, json(&blocked)["code"].as_str()), (WD_BLOCKED, Some("blocked")));
    }
    let stale = call(WD_RUN, id, 7, br#"{"id":"text.insert","params":{"text":"x"}}"#);
    assert_eq!((stale.status, stale.revision, json(&stale)["code"].as_str()), (WD_STALE, 1, Some("stale")));
    let not_json = call(WD_RUN, id, 1, b"{");
    assert_eq!((not_json.status, json(&not_json)["code"].as_str()), (WD_INVALID, Some("invalid")));
    let too_big = call(WD_PAGE, id, 0, br#"{"page":0,"raster":{"x":0,"y":0,"width":4000,"height":4000,"scale":1}}"#);
    assert_eq!((too_big.status, json(&too_big)["code"].as_str()), (WD_LIMIT, Some("limit")));
    let font = call(WD_ADD_FONT, 0, 0, b"not a font");
    assert_eq!((font.status, json(&font)["faces"].as_u64()), (WD_OK, Some(0)));
    let version = call(WD_VERSION, 0, 0, &[]);
    assert_eq!(json(&version)["wordcraft"].as_str().map(str::len), Some(40));
    assert_eq!(call(WD_CLOSE, id, 0, &[]).status, WD_OK);
}

#[test]
fn two_writers_at_one_revision_have_one_winner() {
    let _sessions = sessions();
    let id = call(WD_CREATE, 0, 0, &[]).session;
    let start = Arc::new(Barrier::new(2));
    let jobs: Vec<_> = (0..2)
        .map(|i| {
            let start = start.clone();
            std::thread::spawn(move || {
                let body = format!(r#"{{"id":"text.insert","params":{{"text":"{i}"}}}}"#);
                start.wait();
                let out = call(WD_RUN, id, 1, body.as_bytes());
                (out.status, out.revision)
            })
        })
        .collect();
    let mut outcomes: Vec<(u32, u64)> = jobs.into_iter().map(|j| j.join().expect("thread")).collect();
    outcomes.sort();
    // The winner moved the document to revision 2; the loser was told so.
    assert_eq!(outcomes, [(WD_OK, 2), (WD_STALE, 2)]);
    assert_eq!(call(WD_CLOSE, id, 0, &[]).status, WD_OK);
}

/// With `len` 0 the pointer is never read, so an empty array's non-null pointer is accepted by
/// every action; a non-zero length with no input to take is still refused.
#[test]
fn an_empty_input_may_come_with_any_pointer() {
    let _sessions = sessions();
    let empty = [0u8; 1];
    // SAFETY: `len` is 0, so `empty` is never read; buffers are read before they are released.
    unsafe {
        let created = wd_call(WD_CREATE, 0, 0, empty.as_ptr(), 0);
        assert_eq!(created.status, WD_OK);
        assert_eq!(wd_call(WD_RELEASE, created.buffer, 0, empty.as_ptr(), 0).status, WD_OK);
        assert_eq!(wd_call(WD_RELEASE, created.buffer, 0, empty.as_ptr(), 0).status, WD_HANDLE);
        let inspected = wd_call(WD_INSPECT, created.session, 0, empty.as_ptr(), 0);
        assert_eq!(inspected.status, WD_OK);
        assert_eq!(wd_call(WD_RELEASE, inspected.buffer, 0, empty.as_ptr(), 0).status, WD_OK);
        assert_eq!(wd_call(WD_CLOSE, created.session, 0, empty.as_ptr(), 0).status, WD_OK);
        assert_eq!(wd_call(WD_CLOSE, created.session, 0, empty.as_ptr(), 0).status, WD_HANDLE);
        assert_eq!(wd_call(WD_CLOSE, created.session, 0, empty.as_ptr(), 1).status, WD_INVALID);
    }
}

/// EDIT, PREPARE_EDIT, COMMIT_EDIT and CANCEL_EDIT through the ABI: each succeeds at the current
/// revision and is refused as stale otherwise (CANCEL_EDIT takes no revision; while an edit is
/// pending, writes are stale until it is kept or discarded).
#[test]
fn edits_and_prepared_edits_through_the_abi() {
    let _sessions = sessions();
    let id = call(WD_CREATE, 0, 0, &[]).session;
    let typed = |text: &str| format!(r#"[{{"id":"text.insert","params":{{"text":"{text}"}}}}]"#);

    let edited = call(WD_EDIT, id, 1, typed("One").as_bytes());
    assert_eq!((edited.status, edited.revision, json(&edited)["revision"].as_u64()), (WD_OK, 2, Some(2)));
    let stale = call(WD_EDIT, id, 1, typed("x").as_bytes());
    assert_eq!((stale.status, stale.revision, json(&stale)["code"].as_str()), (WD_STALE, 2, Some("stale")));

    let stale = call(WD_PREPARE_EDIT, id, 1, typed(" two").as_bytes());
    assert_eq!((stale.status, json(&stale)["code"].as_str()), (WD_STALE, Some("stale")));
    let prepared = call(WD_PREPARE_EDIT, id, 2, typed(" two").as_bytes());
    assert_eq!((prepared.status, prepared.revision), (WD_OK, 2));
    assert!(prepared.bytes.starts_with(b"PK\x03\x04"), "the .docx to persist");
    let stale = call(WD_COMMIT_EDIT, id, 1, &[]);
    assert_eq!((stale.status, stale.revision, json(&stale)["code"].as_str()), (WD_STALE, 2, Some("stale")));
    let committed = call(WD_COMMIT_EDIT, id, 2, &[]);
    assert_eq!((committed.status, committed.revision, json(&committed)["revision"].as_u64()), (WD_OK, 3, Some(3)));
    assert_eq!(body_text(id, 3), "One two");

    assert_eq!(call(WD_PREPARE_EDIT, id, 3, typed(" three").as_bytes()).status, WD_OK);
    assert_eq!(call(WD_RUN, id, 3, br#"{"id":"text.insert","params":{"text":"x"}}"#).status, WD_STALE);
    let cancelled = call(WD_CANCEL_EDIT, id, 0, &[]);
    assert_eq!((cancelled.status, cancelled.revision, cancelled.buffered), (WD_OK, 3, false));
    assert_eq!(body_text(id, 3), "One two", "the prepared text is gone");
    let again = call(WD_CANCEL_EDIT, id, 0, &[]);
    assert_eq!((again.status, again.buffered), (WD_OK, false), "nothing pending is not an error");
    assert_eq!(call(WD_CLOSE, id, 0, &[]).status, WD_OK);
}

/// D2a: the host's languages (process-wide) and a document's font needs. A Latin document needs
/// nothing; the answer always has its three fields.
#[test]
fn languages_and_font_needs() {
    let _sessions = sessions();
    let set = call(WD_SET_LANGUAGES, 0, 0, br#"["ja-JP","en-US"]"#);
    assert_eq!((set.status, json(&set)["languages"].as_u64()), (WD_OK, Some(2)));
    let bad = call(WD_SET_LANGUAGES, 0, 0, b"{}");
    assert_eq!((bad.status, json(&bad)["code"].as_str()), (WD_INVALID, Some("invalid")));
    let id = call(WD_CREATE, 0, 0, &[]).session;
    let typed = call(WD_RUN, id, 1, br#"{"id":"text.insert","params":{"text":"Hello"}}"#);
    assert_eq!(typed.status, WD_OK);
    let needs = call(WD_FONT_NEEDS, id, 0, &[]);
    assert_eq!(needs.status, WD_OK);
    let body = json(&needs);
    assert_eq!(body["scripts"], serde_json::json!([]), "the bundled fonts cover Latin");
    assert!(body["languages"].is_array() && body["checked"].is_u64());
    assert_eq!(call(WD_FONT_NEEDS, 0, 0, &[]).status, WD_HANDLE);
    assert_eq!(call(WD_SET_LANGUAGES, 0, 0, b"[]").status, WD_OK);
    assert_eq!(call(WD_CLOSE, id, 0, &[]).status, WD_OK);
}

#[test]
fn a_message_folds_into_one_undo_step_through_the_abi() {
    let _sessions = sessions();
    let id = call(WD_CREATE, 0, 0, &[]).session;
    let typed = |revision: u64, text: &str| {
        let out = call(WD_EDIT, id, revision, format!(r#"[{{"id":"text.insert","params":{{"text":"{text}"}}}}]"#).as_bytes());
        assert_eq!(out.status, WD_OK);
        out.revision
    };
    let revision = typed(1, "Before.");
    // The numbers are the header's.
    assert_eq!((WD_HISTORY_MARK, WD_HISTORY_SQUASH, WD_HISTORY_UNMARK), (29, 30, 31));
    let squash = |expected: u64| call(WD_HISTORY_SQUASH, id, 0, json!({"expected": expected}).to_string().as_bytes());
    // No mark yet.
    let refused = squash(revision);
    assert_eq!((refused.status, json(&refused)["code"].as_str()), (WD_INVALID, Some("invalid")));
    let marked = call(WD_HISTORY_MARK, id, 0, &[]);
    assert_eq!((marked.status, json(&marked)), (WD_OK, json!({"revision": revision})));
    let revision = typed(typed(revision, " One."), " Two.");
    // A mark survives reads.
    assert_eq!(call(WD_INSPECT, id, 0, &[]).status, WD_OK);
    // An old revision is stale and keeps the mark; unknown fields are invalid.
    let stale = squash(revision - 1);
    assert_eq!((stale.status, json(&stale)["code"].as_str()), (WD_STALE, Some("stale")));
    let unknown = call(WD_HISTORY_SQUASH, id, 0, json!({"expected": revision, "extra": 1}).to_string().as_bytes());
    assert_eq!(unknown.status, WD_INVALID);
    let squashed = squash(revision);
    assert_eq!((squashed.status, squashed.revision), (WD_OK, revision + 1));
    assert_eq!(json(&squashed), json!({"revision": revision + 1, "squashed": 2}));
    let state = json(&call(WD_INSPECT, id, 0, &[]));
    assert_eq!((state["undo"].as_str(), state["redo"].is_null()), (Some("Senko Edit"), true));
    assert_eq!(call(WD_RUN, id, revision + 1, br#"{"id":"edit.undo","params":{}}"#).status, WD_OK);
    assert_eq!(body_text(id, revision + 2), "Before.");
    // Unmark always succeeds, with no output, and the next squash needs a new mark.
    let revision = revision + 2;
    assert_eq!(call(WD_HISTORY_MARK, id, 0, &[]).status, WD_OK);
    let unmarked = call(WD_HISTORY_UNMARK, id, 0, &[]);
    assert_eq!((unmarked.status, unmarked.buffered), (WD_OK, false));
    assert_eq!(call(WD_HISTORY_UNMARK, id, 0, &[]).status, WD_OK);
    assert_eq!(squash(revision).status, WD_INVALID);
    // A label of its own.
    assert_eq!(call(WD_HISTORY_MARK, id, 0, &[]).status, WD_OK);
    let revision = typed(revision, " Three.");
    let labelled = call(WD_HISTORY_SQUASH, id, 0, json!({"expected": revision, "label": "Rewrite"}).to_string().as_bytes());
    assert_eq!(json(&labelled)["squashed"], json!(1));
    assert_eq!(json(&call(WD_INSPECT, id, 0, &[]))["undo"].as_str(), Some("Rewrite"));
    assert_eq!(call(WD_CLOSE, id, 0, &[]).status, WD_OK);
    assert_eq!(call(WD_HISTORY_MARK, id, 0, &[]).status, WD_HANDLE);
}
