//! `ss_call` from Rust, as a foreign caller would use it. These tests share the one registry and
//! its `MAX_SESSIONS`, so each test that opens sessions holds [`SESSIONS`] while it runs.
#![allow(unsafe_code)]
use std::sync::{Arc, Barrier, Mutex, MutexGuard, PoisonError};

use senko_sheets_bridge::*;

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
        let r = ss_call(action, id, revision, if input.is_empty() { std::ptr::null() } else { input.as_ptr() }, input.len());
        let bytes = if r.len == 0 { Vec::new() } else { std::slice::from_raw_parts(r.data, r.len).to_vec() };
        let buffered = r.buffer != 0;
        if buffered {
            assert_eq!(ss_call(SS_RELEASE, r.buffer, 0, std::ptr::null(), 0).status, SS_OK);
        } else {
            assert!(r.data.is_null() && r.len == 0, "data without a buffer");
        }
        Out { status: r.status, session: r.session, revision: r.revision, buffered, bytes }
    }
}

fn envelope(name: &str, file: &[u8]) -> Vec<u8> {
    let mut packet = (name.len() as u16).to_le_bytes().to_vec();
    packet.extend(name.as_bytes());
    packet.extend(file);
    packet
}

fn json(out: &Out) -> serde_json::Value {
    serde_json::from_slice(&out.bytes).expect("json")
}

#[test]
fn pointers_lengths_and_handles_are_checked_before_use() {
    // SAFETY: every call below is rejected before memory is read.
    unsafe {
        assert_eq!(ss_call(SS_OPEN, 0, 0, std::ptr::null(), 1).status, SS_INVALID);
        assert_eq!(ss_call(SS_OPEN, 0, 0, b"x".as_ptr(), usize::MAX).status, SS_INVALID);
        assert_eq!(ss_call(SS_INSPECT, 0, 0, b"x".as_ptr(), 1).status, SS_INVALID);
        assert_eq!(ss_call(99, 0, 0, std::ptr::null(), 0).status, SS_INVALID);
        assert_eq!(SS_CHART_RENDER, SS_LAYOUT + 1, "R5's chart render is 18");
        assert_eq!(ss_call(SS_CHART_RENDER, u64::MAX, 0, std::ptr::null(), 0).status, SS_HANDLE);
        assert_eq!(ss_call(SS_CHART_RENDER, 0, 0, b"x".as_ptr(), MAX_JSON_BYTES + 1).status, SS_INVALID);
        assert_eq!(ss_call(SS_AGENT + 1, 0, 0, std::ptr::null(), 0).status, SS_INVALID);
        assert_eq!(ss_call(SS_AGENT, 0, 0, b"x".as_ptr(), MAX_AGENT_BYTES + 1).status, SS_INVALID);
        assert_eq!(ss_call(SS_AGENT, u64::MAX, 0, std::ptr::null(), 0).status, SS_HANDLE);
        assert_eq!(ss_call(SS_LAYOUT, 0, 0, b"x".as_ptr(), MAX_JSON_BYTES + 1).status, SS_INVALID);
        assert_eq!(ss_call(0, 0, 0, std::ptr::null(), 0).status, SS_INVALID);
        assert_eq!(ss_call(SS_RELEASE, 0, 0, std::ptr::null(), 0).status, SS_HANDLE);
        assert_eq!(ss_call(SS_INSPECT, u64::MAX, 0, std::ptr::null(), 0).status, SS_HANDLE);
    }
    let bad = call(SS_OPEN, 0, 0, &envelope("a/b.xlsx", b"x"));
    assert_eq!(bad.status, SS_INVALID);
    assert_eq!(json(&bad)["code"], "invalid");
    for packet in [&b"\x00\x00x"[..], b"\x05\x00ab", b"\x01"] {
        let malformed = call(SS_OPEN, 0, 0, packet);
        assert_eq!((malformed.status, json(&malformed)["code"].as_str()), (SS_INVALID, Some("invalid")), "{packet:?}");
    }
}

#[test]
fn open_run_save_and_reopen_through_the_abi() {
    let _sessions = sessions();
    let file = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../sheets/files/f02-formulas.xlsx")).expect("fixture");
    let opened = call(SS_OPEN, 0, 0, &envelope("f02-formulas.xlsx", &file));
    assert_eq!((opened.status, opened.revision), (SS_OK, 1));
    assert!(json(&opened)["warnings"].is_array());
    let id = opened.session;
    let ran = call(SS_RUN, id, 1, br#"{"id":"cell.set","params":{"cell":"A1","input":"5"}}"#);
    assert_eq!((ran.status, ran.revision), (SS_OK, 2));
    assert_eq!(json(&ran)["revision"], 2);
    let view = call(SS_VIEWPORT, id, 0, br#"{"row":0,"col":1,"rows":1,"cols":1}"#);
    assert_eq!(json(&view)["cells"][0]["text"], "10");
    let commands = call(SS_COMMANDS, id, 0, &[]);
    let ids: Vec<String> = json(&commands).as_array().expect("list").iter().map(|c| c["id"].as_str().expect("id").to_string()).collect();
    assert!(ids.iter().any(|c| c == "cell.set") && !ids.iter().any(|c| c == "file.open"), "blocked commands are left out");
    let inspected = call(SS_INSPECT, id, 0, &[]);
    assert_eq!((json(&inspected)["name"].as_str(), json(&inspected)["revision"].as_u64()), (Some("f02-formulas.xlsx"), Some(2)));
    assert_eq!(json(&inspected)["sheets"], serde_json::json!([{"name": "Formulas", "visibility": "visible", "kind": "worksheet"}]));
    // SS_LAYOUT takes `{"sheet"?}` or no input (the active sheet).
    let layout = call(SS_LAYOUT, id, 0, &[]);
    assert_eq!((layout.status, json(&layout)["name"].as_str()), (SS_OK, Some("Formulas")));
    assert_eq!(json(&call(SS_LAYOUT, id, 0, br#"{"sheet":0}"#)), json(&layout));
    for bad in [&br#"{"sheet":1}"#[..], br#"{"rows":1}"#, b"{"] {
        let refused = call(SS_LAYOUT, id, 0, bad);
        assert_eq!((refused.status, json(&refused)["code"].as_str()), (SS_INVALID, Some("invalid")), "{bad:?}");
    }
    assert_eq!(call(SS_LAYOUT, u64::MAX, 0, &[]).status, SS_HANDLE);
    let saved = call(SS_SAVE_AS, id, 0, b"xlsx");
    assert_eq!(saved.status, SS_OK);
    let meta_len = u32::from_le_bytes(saved.bytes[..4].try_into().expect("len")) as usize;
    let meta: serde_json::Value = serde_json::from_slice(&saved.bytes[4..4 + meta_len]).expect("meta");
    assert_eq!(meta["format"], "xlsx");
    assert!(meta["warnings"].is_array());
    let reopened = call(SS_OPEN, 0, 0, &envelope("saved.xlsx", &saved.bytes[4 + meta_len..]));
    assert_eq!(reopened.status, SS_OK);
    let again = call(SS_VIEWPORT, reopened.session, 0, br#"{"row":0,"col":0,"rows":1,"cols":2}"#);
    assert_eq!(json(&again)["cells"][1]["text"], "10");
    assert_eq!(call(SS_SAVE_AS, id, 0, b"docx").status, SS_INVALID);
    assert_eq!(call(SS_CLOSE, id, 0, &[]).status, SS_OK);
    assert_eq!(call(SS_CLOSE, id, 0, &[]).status, SS_HANDLE);
    assert_eq!(call(SS_CLOSE, reopened.session, 0, &[]).status, SS_OK);
}

#[test]
fn errors_carry_a_code_and_blocked_commands_have_their_own_status() {
    let _sessions = sessions();
    let created = call(SS_CREATE, 0, 0, &[]);
    assert_eq!((created.status, created.revision), (SS_OK, 1));
    let id = created.session;
    let blocked = call(SS_RUN, id, 1, br#"{"id":"file.open","params":{"path":"/etc/hosts"}}"#);
    assert_eq!(blocked.status, SS_BLOCKED);
    assert_eq!(json(&blocked)["code"], "blocked");
    let stale = call(SS_RUN, id, 7, br#"{"id":"cell.set","params":{"cell":"A1","input":"1"}}"#);
    assert_eq!((stale.status, stale.revision), (SS_STALE, 1));
    assert_eq!(json(&stale)["code"], "stale");
    let not_json = call(SS_RUN, id, 1, b"{");
    assert_eq!((not_json.status, json(&not_json)["code"].as_str()), (SS_INVALID, Some("invalid")));
    let format =
        call(SS_FORMAT, 0, 0, br##"{"value":1234.5,"code":"#,##0.00","locale":{"decimalSeparator":",","groupingSeparator":"."}}"##);
    assert_eq!(json(&format)["text"], "1.234,50");
    let error = call(SS_FORMAT, 0, 0, br##"{"value":{"error":"#N/A"},"code":"General"}"##);
    assert_eq!(json(&error)["text"], "#N/A");
    assert_eq!(call(SS_FORMAT, 0, 0, br##"{"value":{"error":"#OOPS"},"code":"General"}"##).status, SS_INVALID);
    let version = call(SS_VERSION, 0, 0, &[]);
    assert_eq!(json(&version)["gridcraft"].as_str().map(str::len), Some(40));
    assert_eq!(call(SS_CLOSE, id, 0, &[]).status, SS_OK);
}

#[test]
fn two_writers_at_one_revision_have_one_winner() {
    let _sessions = sessions();
    let id = call(SS_CREATE, 0, 0, &[]).session;
    let start = Arc::new(Barrier::new(2));
    let jobs: Vec<_> = (0..2)
        .map(|i| {
            let start = start.clone();
            std::thread::spawn(move || {
                let body = format!(r#"{{"id":"cell.set","params":{{"cell":"A1","input":"{i}"}}}}"#);
                start.wait();
                let out = call(SS_RUN, id, 1, body.as_bytes());
                (out.status, out.revision)
            })
        })
        .collect();
    let mut outcomes: Vec<(u32, u64)> = jobs.into_iter().map(|j| j.join().expect("thread")).collect();
    outcomes.sort();
    // The winner moved the workbook to revision 2; the loser was told so.
    assert_eq!(outcomes, [(SS_OK, 2), (SS_STALE, 2)]);
    assert_eq!(call(SS_CLOSE, id, 0, &[]).status, SS_OK);
}

/// With `len` 0 the pointer is never read, so an empty array's non-null pointer is accepted by
/// every action; a non-zero length with no input to take is still refused.
#[test]
fn an_empty_input_may_come_with_any_pointer() {
    let _sessions = sessions();
    let empty = [0u8; 1];
    // SAFETY: `len` is 0, so `empty` is never read; buffers are read before they are released.
    unsafe {
        let created = ss_call(SS_CREATE, 0, 0, empty.as_ptr(), 0);
        assert_eq!(created.status, SS_OK);
        assert_eq!(ss_call(SS_RELEASE, created.buffer, 0, empty.as_ptr(), 0).status, SS_OK);
        assert_eq!(ss_call(SS_RELEASE, created.buffer, 0, empty.as_ptr(), 0).status, SS_HANDLE);
        let inspected = ss_call(SS_INSPECT, created.session, 0, empty.as_ptr(), 0);
        assert_eq!(inspected.status, SS_OK);
        assert_eq!(ss_call(SS_RELEASE, inspected.buffer, 0, empty.as_ptr(), 0).status, SS_OK);
        assert_eq!(ss_call(SS_CLOSE, created.session, 0, empty.as_ptr(), 0).status, SS_OK);
        assert_eq!(ss_call(SS_CLOSE, created.session, 0, empty.as_ptr(), 0).status, SS_HANDLE);
        assert_eq!(ss_call(SS_CLOSE, created.session, 0, empty.as_ptr(), 1).status, SS_INVALID);
    }
}

fn cells(id: u64) -> serde_json::Value {
    json(&call(SS_VIEWPORT, id, 0, br#"{"row":0,"col":0,"rows":1,"cols":1}"#))["cells"].clone()
}

/// EDIT, PREPARE_EDIT, COMMIT_EDIT, CANCEL_EDIT and SET_LOCALE through the ABI: each succeeds at
/// the current revision and is refused as stale otherwise (CANCEL_EDIT takes no revision; while
/// an edit is pending, writes and SET_LOCALE are stale until it is kept or discarded).
#[test]
fn edits_prepared_edits_and_the_locale_through_the_abi() {
    let _sessions = sessions();
    let id = call(SS_CREATE, 0, 0, &[]).session;
    let set = |value: &str| format!(r#"[{{"id":"cell.set","params":{{"cell":"A1","input":"{value}"}}}}]"#);

    let edited = call(SS_EDIT, id, 1, set("1234.5").as_bytes());
    assert_eq!((edited.status, edited.revision, json(&edited)["revision"].as_u64()), (SS_OK, 2, Some(2)));
    let stale = call(SS_EDIT, id, 1, set("1").as_bytes());
    assert_eq!((stale.status, stale.revision, json(&stale)["code"].as_str()), (SS_STALE, 2, Some("stale")));

    let stale = call(SS_PREPARE_EDIT, id, 1, set("2").as_bytes());
    assert_eq!((stale.status, stale.revision, json(&stale)["code"].as_str()), (SS_STALE, 2, Some("stale")));
    let prepared = call(SS_PREPARE_EDIT, id, 2, set("2").as_bytes());
    assert_eq!((prepared.status, prepared.revision), (SS_OK, 2));
    assert!(prepared.bytes.starts_with(b"PK\x03\x04"), "the .xlsx to persist");

    let stale = call(SS_COMMIT_EDIT, id, 1, &[]);
    assert_eq!((stale.status, stale.revision, json(&stale)["code"].as_str()), (SS_STALE, 2, Some("stale")));
    let committed = call(SS_COMMIT_EDIT, id, 2, &[]);
    assert_eq!((committed.status, committed.revision, json(&committed)["revision"].as_u64()), (SS_OK, 3, Some(3)));
    assert_eq!(cells(id)[0]["text"], "2");

    assert_eq!(call(SS_PREPARE_EDIT, id, 3, set("3").as_bytes()).status, SS_OK);
    let pending = call(SS_SET_LOCALE, id, 0, br#"{"decimalSeparator":",","groupingSeparator":"."}"#);
    assert_eq!((pending.status, json(&pending)["code"].as_str()), (SS_STALE, Some("stale")));
    assert_eq!(call(SS_RUN, id, 3, br#"{"id":"cell.set","params":{"cell":"B1","input":"x"}}"#).status, SS_STALE);
    let cancelled = call(SS_CANCEL_EDIT, id, 0, &[]);
    assert_eq!((cancelled.status, cancelled.revision, cancelled.buffered), (SS_OK, 3, false));
    assert_eq!(cells(id)[0]["text"], "2", "the prepared value is gone");
    let again = call(SS_CANCEL_EDIT, id, 0, &[]);
    assert_eq!((again.status, again.buffered), (SS_OK, false), "nothing pending is not an error");

    assert_eq!(call(SS_EDIT, id, 3, set("1234.5").as_bytes()).status, SS_OK);
    let locale = call(SS_SET_LOCALE, id, 0, br#"{"decimalSeparator":",","groupingSeparator":"."}"#);
    assert_eq!((locale.status, locale.revision, locale.buffered), (SS_OK, 4, false));
    assert_eq!(cells(id)[0]["text"], "1234,5");
    let bad = call(SS_SET_LOCALE, id, 0, b"[]");
    assert_eq!((bad.status, json(&bad)["code"].as_str()), (SS_INVALID, Some("invalid")));
    assert_eq!(call(SS_CLOSE, id, 0, &[]).status, SS_OK);
}

/// SS_AGENT reads without a revision check, works while an edit is pending, and refuses a bad
/// request as invalid and an unavailable revision as stale.
#[test]
fn agent_queries_through_the_abi() {
    let _sessions = sessions();
    let id = call(SS_CREATE, 0, 0, &[]).session;
    let edited = call(SS_EDIT, id, 1, br#"[{"id":"cell.set","params":{"cell":"A1","input":"1234.5"}}]"#);
    assert_eq!(edited.status, SS_OK);
    let read = call(SS_AGENT, id, 0, br#"{"op":"read"}"#);
    assert_eq!((read.status, read.revision), (SS_OK, 2));
    assert_eq!(json(&read)["markdown"], "| | A |\n|---|---|\n| 1 | 1234.5 |\n");
    assert_eq!(call(SS_SET_LOCALE, id, 0, br#"{"decimalSeparator":",","groupingSeparator":"."}"#).status, SS_OK);
    assert_eq!(json(&call(SS_AGENT, id, 7, br#"{"op":"read","range":"A1"}"#))["markdown"], "| | A |\n|---|---|\n| 1 | 1234,5 |\n");

    let prepared = call(SS_PREPARE_EDIT, id, 2, br#"[{"id":"cell.set","params":{"cell":"B1","input":"x"}}]"#);
    assert_eq!(prepared.status, SS_OK);
    let outline = call(SS_AGENT, id, 0, br#"{"op":"outline"}"#);
    assert_eq!((outline.status, json(&outline)["pending"].as_bool()), (SS_OK, Some(true)));
    let committed = call(SS_COMMIT_EDIT, id, 2, &[]);
    assert_eq!(json(&committed), serde_json::json!({"revision": 3, "results": [{"cell": "B1", "value": "x"}]}));
    let summary = call(SS_AGENT, id, 0, br#"{"op":"summarize","before":2}"#);
    assert_eq!(json(&summary)["summary"], "'Sheet1': B1 (1 cell).");

    let stale = call(SS_AGENT, id, 0, br#"{"op":"summarize","before":4}"#);
    assert_eq!((stale.status, json(&stale)["code"].as_str()), (SS_STALE, Some("stale")));
    for bad in [&b"{"[..], b"[]", br#"{"op":"draw"}"#, br#"{"op":"read","sheet":3}"#, b""] {
        let refused = call(SS_AGENT, id, 0, bad);
        assert_eq!((refused.status, json(&refused)["code"].as_str()), (SS_INVALID, Some("invalid")), "{bad:?}");
    }
    assert_eq!(call(SS_CLOSE, id, 0, &[]).status, SS_OK);
}

/// A batch as big as `SS_EDIT` takes (1 MiB) still fits a `check_edit` request around it.
#[test]
fn a_full_size_batch_fits_check_edit() {
    let _sessions = sessions();
    let id = call(SS_CREATE, 0, 0, &[]).session;
    let one = r#"{"id":"cell.set","params":{"cell":"A1","input":"PADDING"}}"#;
    let mut batch = format!("[{one}]");
    let pad = MAX_JSON_BYTES - batch.len() + "PADDING".len();
    batch = batch.replace("PADDING", &"x".repeat(pad.min(32_000)));
    // Pad with whitespace up to exactly 1 MiB (JSON allows it between tokens).
    batch.insert_str(1, &" ".repeat(MAX_JSON_BYTES - batch.len()));
    assert_eq!(batch.len(), MAX_JSON_BYTES);
    let request = format!(r#"{{"op":"check_edit","commands":{batch}}}"#);
    let checked = call(SS_AGENT, id, 0, request.as_bytes());
    assert_eq!((checked.status, json(&checked)["allowed"].as_bool()), (SS_OK, Some(true)));
    assert_eq!(call(SS_EDIT, id, 1, batch.as_bytes()).status, SS_OK, "and SS_EDIT takes the same batch");
    assert_eq!(call(SS_CLOSE, id, 0, &[]).status, SS_OK);
}
