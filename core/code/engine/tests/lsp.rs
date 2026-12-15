//! Language-server client, Task 1a: framing, the hub, events, limits, and the scripted server.
//!
//! Its own runner (`harness = false` in Cargo.toml): the pump starts this binary as the fake
//! server (`pump::serve_if_fake`). Run one test with `cargo test --profile fast -p
//! senko-code-engine --test lsp -- <name>`.

#[path = "support/pump.rs"]
mod pump;

use pump::{Pump, fixture, frame, unframe};
use senko_code_engine::lsp::{
    COMPLETION_TIMEOUT_MS, ClientId, DiagnosticsSource, Event, INITIALIZE_TIMEOUT_MS, Launch, Link,
    LspHub, LspKind, LspRequest, MAX_DIAGNOSTIC_MESSAGE_BYTES, MAX_DIAGNOSTIC_STORE_BYTES,
    MAX_DIAGNOSTICS_PER_FILE, MAX_EVENTS, MAX_SEND_BYTES, MAX_STDERR_TAIL, MAX_TITLE_BYTES,
    ManualClock, PathMap, REQUEST_TIMEOUT_MS, RESTART_DELAYS_SECS, ServerState, Severity,
    StopReason, Stream, Transport,
};
use senko_code_engine::workspace::Code;
use senko_code_engine::workspace::{
    CommandRequest, EditorCommand, Error, Origin, Pos, Sel, TextEdit, Workspace,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const ROOT: &str = "file:///work/demo";
const LONG: Duration = Duration::from_secs(30);

fn main() {
    if pump::serve_if_fake() {
        return;
    }
    let tests: &[(&str, fn())] = &[
        ("initialize_handshake", initialize_handshake),
        (
            "framing_survives_split_and_joined_feeds",
            framing_survives_split_and_joined_feeds,
        ),
        ("garbage_header_stops_client", garbage_header_stops_client),
        (
            "oversized_message_stops_client",
            oversized_message_stops_client,
        ),
        ("flood_is_bounded", flood_is_bounded),
        ("crash_loop_stops_after_three", crash_loop_stops_after_three),
        (
            "unknown_server_request_gets_method_not_found",
            unknown_server_request_gets_method_not_found,
        ),
        (
            "panic_in_feed_stops_only_that_client",
            panic_in_feed_stops_only_that_client,
        ),
        (
            "stop_sends_shutdown_then_exit",
            stop_sends_shutdown_then_exit,
        ),
        (
            "initialize_refuses_other_position_encodings",
            initialize_refuses_other_position_encodings,
        ),
        (
            "fake_scripts_load_and_are_listed",
            fake_scripts_load_and_are_listed,
        ),
        (
            "fake_server_plays_later_tasks_scripts",
            fake_server_plays_later_tasks_scripts,
        ),
        // 1a review fixes
        (
            "diagnostics_store_has_a_total_budget",
            diagnostics_store_has_a_total_budget,
        ),
        (
            "full_queue_drops_only_duplicates",
            full_queue_drops_only_duplicates,
        ),
        (
            "restarting_client_ignores_old_stdout",
            restarting_client_ignores_old_stdout,
        ),
        ("fail_stops_with_the_reason", fail_stops_with_the_reason),
        // 1b
        ("did_open_change_save_close", did_open_change_save_close),
        (
            "typing_command_sends_did_change",
            typing_command_sends_did_change,
        ),
        ("save_end_sends_no_did_save", save_end_sends_no_did_save),
        (
            "rename_and_delete_close_documents",
            rename_and_delete_close_documents,
        ),
        ("results_are_tagged_stale", results_are_tagged_stale),
        ("cancel_sends_cancel_request", cancel_sends_cancel_request),
        ("diagnostics_shift_with_edits", diagnostics_shift_with_edits),
        (
            "diagnostics_event_says_publish_and_its_version",
            diagnostics_event_says_publish_and_its_version,
        ),
        // final review I1
        (
            "diagnostics_events_are_bounded",
            diagnostics_events_are_bounded,
        ),
        (
            "diagnostics_event_from_an_edit_is_not_a_publish",
            diagnostics_event_from_an_edit_is_not_a_publish,
        ),
        (
            "versionless_publish_is_stamped_with_the_sent_version",
            versionless_publish_is_stamped_with_the_sent_version,
        ),
        (
            "bad_utf16_position_from_server_is_dropped",
            bad_utf16_position_from_server_is_dropped,
        ),
        (
            "server_message_text_is_capped",
            server_message_text_is_capped,
        ),
        ("initialize_times_out", initialize_times_out),
        ("requests_time_out", requests_time_out),
        (
            "oversized_document_is_not_sent",
            oversized_document_is_not_sent,
        ),
        // Task 2a
        (
            "publish_maps_through_the_path_map",
            publish_maps_through_the_path_map,
        ),
        // 1b fix round 1
        (
            "server_parse_never_blocks_edits_or_reads",
            server_parse_never_blocks_edits_or_reads,
        ),
        ("lone_cr_document_is_not_sent", lone_cr_document_is_not_sent),
        (
            "too_many_requests_are_refused_not_fatal",
            too_many_requests_are_refused_not_fatal,
        ),
        ("whole_text_fallbacks", whole_text_fallbacks),
        // Task 5a
        (
            "completion_items_are_normalized",
            completion_items_are_normalized,
        ),
        (
            "completion_result_is_normalized_and_capped",
            completion_result_is_normalized_and_capped,
        ),
        (
            "signature_help_is_shaped_and_capped",
            signature_help_is_shaped_and_capped,
        ),
        (
            "hover_is_parts_and_never_leaves_a_fence",
            hover_is_parts_and_never_leaves_a_fence,
        ),
        // Task 4a/5a review fixes
        (
            "hostile_snippets_answer_quickly",
            hostile_snippets_answer_quickly,
        ),
        (
            "completion_edits_stay_at_the_caret",
            completion_edits_stay_at_the_caret,
        ),
        (
            "answer_for_a_closed_file_is_dropped",
            answer_for_a_closed_file_is_dropped,
        ),
        (
            "signature_active_indexes_follow_drops",
            signature_active_indexes_follow_drops,
        ),
        ("hover_text_keeps_indentation", hover_text_keeps_indentation),
        // Task 7a
        (
            "definition_maps_to_project_path",
            definition_maps_to_project_path,
        ),
        (
            "references_are_capped_with_flag",
            references_are_capped_with_flag,
        ),
        (
            "refused_locations_are_dropped",
            refused_locations_are_dropped,
        ),
    ];
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        for (name, _) in tests {
            println!("{name}: test");
        }
        return;
    }
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let exact = args.iter().any(|a| a == "--exact");
    let chosen: Vec<_> = tests
        .iter()
        .filter(|(name, _)| {
            filters.is_empty()
                || filters.iter().any(|f| {
                    if exact {
                        name == f
                    } else {
                        name.contains(f.as_str())
                    }
                })
        })
        .collect();
    println!("\nrunning {} tests", chosen.len());
    let mut failed = Vec::new();
    for (name, test) in &chosen {
        let started = Instant::now();
        let ok = std::panic::catch_unwind(*test).is_ok();
        println!(
            "test {name} ... {} ({:.1} s)",
            if ok { "ok" } else { "FAILED" },
            started.elapsed().as_secs_f64()
        );
        if !ok {
            failed.push(*name);
        }
    }
    println!(
        "\ntest result: {}. {} passed; {} failed",
        if failed.is_empty() { "ok" } else { "FAILED" },
        chosen.len() - failed.len(),
        failed.len()
    );
    if !failed.is_empty() {
        println!("failures: {failed:?}");
        std::process::exit(101);
    }
}

// ---- helpers ----

fn launch() -> Launch {
    Launch {
        argv: vec!["server".into()],
        ..Launch::default()
    }
}

/// A hub with one outbox client whose `initialize` has been taken from the outbox.
fn direct() -> (Arc<LspHub>, ClientId) {
    let hub = Arc::new(LspHub::new());
    let client = hub
        .start(pump::spec("fake", ROOT, launch()), Link::Outbox)
        .unwrap();
    let sent = unframe(&hub.outbox(client, usize::MAX).unwrap());
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["method"], "initialize");
    assert_eq!(sent[0]["id"], 1);
    hub.wait(Duration::ZERO);
    (hub, client)
}

fn initialize_answer() -> Vec<u8> {
    frame(&json!({"jsonrpc": "2.0", "id": 1, "result": {"capabilities": {"textDocumentSync": 2}}}))
}

fn ready(hub: &LspHub, client: ClientId) {
    hub.feed(client, Stream::Stdout, &initialize_answer())
        .unwrap();
    assert_eq!(hub.state(client).unwrap(), ServerState::Ready);
    hub.outbox(client, usize::MAX).unwrap();
    hub.wait(Duration::ZERO);
}

fn outbox(hub: &LspHub, client: ClientId) -> Vec<Value> {
    unframe(&hub.outbox(client, usize::MAX).unwrap())
}

/// Feeds `bytes` in pieces the hub takes (64 KiB).
fn feed_all(hub: &LspHub, client: ClientId, stream: Stream, bytes: &[u8]) {
    for chunk in bytes.chunks(64 << 10) {
        hub.feed(client, stream, chunk).unwrap();
    }
}

fn stopped(hub: &LspHub, client: ClientId) -> Option<StopReason> {
    match hub.state(client).unwrap() {
        ServerState::Stopped { reason } => Some(reason),
        _ => None,
    }
}

fn is_protocol(reason: &Option<StopReason>) -> bool {
    matches!(reason, Some(StopReason::Protocol(_)))
}

fn publish(uri: &str, diagnostics: Value) -> Vec<u8> {
    frame(
        &json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": diagnostics}}),
    )
}

fn diagnostic(line: u32, severity: u8, message: &str) -> Value {
    json!({"range": {"start": {"line": line, "character": 0}, "end": {"line": line, "character": 1}}, "severity": severity, "message": message})
}

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

// ---- tests ----

/// The handshake as Task 1a builds it: `initialize` first (UTF-16 only, no `rootPath`, null
/// `processId`), the answer makes the client `Ready`, then `initialized`.
fn initialize_handshake() {
    let p = project(&[("a.py", "x = 1\n")]);
    let mut ws = p.workspace();
    ws.open_file("a.py").unwrap();
    let hub = ws.hub();
    let mut pump = Pump::start(hub.clone(), "basic.json", &p.root);
    let events = pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    let states: Vec<&ServerState> = events
        .iter()
        .filter_map(|e| match e {
            Event::State { state, .. } => Some(state),
            _ => None,
        })
        .collect();
    assert_eq!(states, [&ServerState::Starting, &ServerState::Ready]);
    let record = pump.record_until(LONG, |r| r.iter().filter(|m| m["dir"] == "in").count() >= 3);
    let sent = pump.sent();
    let init = &sent[0];
    assert_eq!(init["method"], "initialize");
    assert_eq!(
        init["params"]["capabilities"]["general"]["positionEncodings"],
        json!(["utf-16"])
    );
    assert!(
        init["params"].get("rootPath").is_none(),
        "no rootPath: {init}"
    );
    assert_eq!(init["params"]["processId"], Value::Null);
    assert_eq!(init["params"]["rootUri"], pump.root_uri.as_str());
    assert_eq!(init["params"]["clientInfo"]["name"], "Senko Code");
    let caps = &init["params"]["capabilities"];
    assert_eq!(
        caps["textDocument"]["completion"]["completionItem"]["snippetSupport"],
        true
    );
    assert_eq!(caps["workspace"]["applyEdit"], false);
    assert_eq!(
        caps["workspace"]["workspaceEdit"]["resourceOperations"],
        json!(["create", "rename"])
    );
    assert_eq!(
        caps["workspace"]["didChangeWatchedFiles"]["dynamicRegistration"],
        false
    );
    assert_eq!(caps["window"]["workDoneProgress"], true);
    // No save notices: the client says it sends none (2a N2).
    assert_eq!(
        caps["textDocument"]["synchronization"]["didSave"], false,
        "{caps}"
    );
    for absent in ["semanticTokens", "inlayHint", "codeLens"] {
        assert!(
            caps["textDocument"].get(absent).is_none_or(Value::is_null),
            "{absent} offered"
        );
    }
    assert_eq!(sent[1]["method"], "initialized");
    let got: Vec<&Value> = record
        .iter()
        .filter(|m| m["dir"] == "in")
        .map(|m| &m["message"]["method"])
        .collect();
    assert_eq!(
        got,
        [
            &json!("initialize"),
            &json!("initialized"),
            &json!("textDocument/didOpen")
        ]
    );
    // A file open before the server started is opened on it once it is ready.
    let open = &sent[2]["params"]["textDocument"];
    assert_eq!(open["uri"], format!("{}/a.py", pump.root_uri));
    assert_eq!(open["languageId"], "python");
    assert_eq!(open["version"], 0);
    assert_eq!(open["text"], "x = 1\n");
    let caps = hub.server_capabilities(pump.client).unwrap().unwrap();
    assert_eq!(caps["hoverProvider"], true);
}

/// The same messages fed one byte at a time and all at once give the same events, outbox and
/// store. Header names are case-insensitive and `Content-Type` is allowed.
fn framing_survives_split_and_joined_feeds() {
    let mut bytes = initialize_answer();
    bytes.extend(publish(
        &format!("{ROOT}/src/a.py"),
        json!([diagnostic(3, 1, "boom"), diagnostic(4, 2, "hmm")]),
    ));
    let body = json!({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "t", "value": {"kind": "begin", "title": "Indexing", "percentage": 140}}}).to_string();
    bytes
        .extend(format!("content-length: {}\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n{body}", body.len()).bytes());

    let run = |split: bool| {
        let (hub, client) = direct();
        if split {
            for b in &bytes {
                hub.feed(client, Stream::Stdout, std::slice::from_ref(b))
                    .unwrap();
            }
        } else {
            hub.feed(client, Stream::Stdout, &bytes).unwrap();
        }
        let events = hub.wait(Duration::ZERO);
        let out = hub.outbox(client, usize::MAX).unwrap();
        (
            events,
            out,
            hub.diagnostics(None, Severity::Hint),
            hub.state(client).unwrap(),
        )
    };
    let joined = run(false);
    let split = run(true);
    assert_eq!(joined, split);
    let (events, out, (diagnostics, truncated), state) = joined;
    assert_eq!(
        state,
        ServerState::Indexing {
            title: "Indexing".into(),
            percent: Some(100)
        }
    );
    assert!(
        events.iter().any(|e| matches!(e, Event::Diagnostics {
            path,
            errors: 1,
            warnings: 1,
            source: DiagnosticsSource::Publish,
            ..
        } if path == "src/a.py")),
        "{events:?}"
    );
    assert!(events.iter().any(|e| matches!(
        e,
        Event::State {
            state: ServerState::Ready,
            ..
        }
    )));
    assert_eq!(unframe(&out)[0]["method"], "initialized");
    assert_eq!(diagnostics.len(), 2);
    assert!(!truncated);
    assert_eq!(diagnostics[0].start, Pos { line: 3, col: 0 });
}

/// A header that is not one stops the client with `Protocol`; the app goes on.
fn garbage_header_stops_client() {
    let dir = tempdir();
    let hub = Arc::new(LspHub::new());
    let mut pump = Pump::start(hub.clone(), "garbage-header.json", dir.path());
    pump.wait_for_state(LONG, |s| {
        matches!(
            s,
            ServerState::Stopped {
                reason: StopReason::Protocol(_)
            }
        )
    });

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "length is a word",
            b"Content-Length: abc\r\n\r\n{}".to_vec(),
        ),
        ("no length", b"Content-Type: x\r\n\r\n{}".to_vec()),
        ("two lengths", {
            // A body that would be read fine with either one.
            let answer = initialize_answer();
            let body = &answer[answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4..];
            let mut bytes = format!(
                "Content-Length: {0}\r\nContent-Length: {0}\r\n\r\n",
                body.len()
            )
            .into_bytes();
            bytes.extend_from_slice(body);
            bytes
        }),
        ("negative length", b"Content-Length: -2\r\n\r\n{}".to_vec()),
        (
            "huge length digits",
            b"Content-Length: 99999999999999999999\r\n\r\n".to_vec(),
        ),
        (
            "line without colon",
            b"Content-Length: 2\r\nnonsense\r\n\r\n{}".to_vec(),
        ),
        ("header past 4 KiB", vec![b'X'; 5_000]),
        ("binary", b"\x00\x01\x02 garbage".to_vec()),
        (
            "non-ASCII header",
            "Content-L\u{e9}ngth: 2\r\n\r\n{}".as_bytes().to_vec(),
        ),
        ("body not JSON", b"Content-Length: 3\r\n\r\nabc".to_vec()),
        (
            "body not an object",
            b"Content-Length: 2\r\n\r\n[]".to_vec(),
        ),
        ("not JSON-RPC 2.0", frame(&json!({"id": 1, "result": null}))),
        (
            "id is an object",
            frame(&json!({"jsonrpc": "2.0", "id": {}, "method": "x"})),
        ),
        (
            "result and error",
            frame(
                &json!({"jsonrpc": "2.0", "id": 1, "result": 1, "error": {"code": 1, "message": ""}}),
            ),
        ),
    ];
    for (what, bytes) in cases {
        let (hub, client) = direct();
        feed_all(&hub, client, Stream::Stdout, &bytes);
        let reason = stopped(&hub, client);
        assert!(is_protocol(&reason), "{what}: {reason:?}");
        // The client is done; more bytes are ignored, the log still answers.
        hub.feed(client, Stream::Stdout, &initialize_answer())
            .unwrap();
        assert!(is_protocol(&stopped(&hub, client)), "{what}");
        hub.log(client).unwrap();
        let events = hub.wait(Duration::ZERO);
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::State {
                    state: ServerState::Stopped { .. },
                    ..
                }
            )),
            "{what}"
        );
    }
}

/// A 9 MiB message stops the client with `Flood` from its header alone: the hub never holds
/// the body.
fn oversized_message_stops_client() {
    let dir = tempdir();
    let hub = Arc::new(LspHub::new());
    let before = hub.memory_bytes();
    let mut pump = Pump::start(hub.clone(), "oversized.json", dir.path());
    pump.wait_for_state(LONG, |s| {
        *s == ServerState::Stopped {
            reason: StopReason::Flood,
        }
    });
    let after = hub.memory_bytes();
    assert!(
        after < before + (1 << 20),
        "hub holds {after} bytes, {before} before"
    );

    let (hub, client) = direct();
    let before = hub.memory_bytes();
    hub.feed(
        client,
        Stream::Stdout,
        format!("Content-Length: {}\r\n\r\n", 9 << 20).as_bytes(),
    )
    .unwrap();
    assert_eq!(stopped(&hub, client), Some(StopReason::Flood));
    assert!(hub.memory_bytes() < before + (1 << 20));
    // Exactly the limit is fine.
    let (hub, client) = direct();
    hub.feed(
        client,
        Stream::Stdout,
        format!("Content-Length: {}\r\n\r\n", 8 << 20).as_bytes(),
    )
    .unwrap();
    assert_eq!(stopped(&hub, client), None);
}

/// 50 MiB of stderr keeps a 64 KiB tail ending in the last line; 100,000 publishes for one path
/// give at most one `Diagnostics` per path per wait and a capped store; the queue stays under
/// `MAX_EVENTS`.
fn flood_is_bounded() {
    // stderr
    let dir = tempdir();
    let hub = Arc::new(LspHub::new());
    let mut pump = Pump::start(hub.clone(), "flood-stderr.json", dir.path());
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    let end = Instant::now() + LONG;
    let done = format!("{}\n", senko_fake_lsp::FLOOD_DONE);
    let log = loop {
        let log = hub.log(pump.client).unwrap();
        if log.ends_with(&done) {
            break log;
        }
        assert!(
            Instant::now() < end,
            "log never ended in the last line: {:?}",
            &log[log.len().saturating_sub(200)..]
        );
        pump.wait(Duration::from_millis(50));
    };
    assert!(log.len() <= MAX_STDERR_TAIL, "log is {} bytes", log.len());
    assert!(log.len() > MAX_STDERR_TAIL / 2);
    assert!(
        hub.memory_bytes() < 1 << 20,
        "hub holds {}",
        hub.memory_bytes()
    );
    drop(pump);

    // publishDiagnostics, through the fake
    let dir = tempdir();
    let hub = Arc::new(LspHub::new());
    let mut pump = Pump::start(hub.clone(), "flood-notify.json", dir.path());
    let end = Instant::now() + Duration::from_secs(120);
    let mut waits = 0;
    while !hub.log(pump.client).unwrap().contains("flood done") || waits == 0 {
        assert!(Instant::now() < end, "the flood never ended");
        let events = pump.wait(Duration::from_millis(20));
        let diagnostics = events
            .iter()
            .filter(|e| matches!(e, Event::Diagnostics { .. }))
            .count();
        assert!(
            diagnostics <= 2,
            "{diagnostics} Diagnostics events in one wait"
        );
        assert!(events.len() <= MAX_EVENTS);
        waits += 1;
    }
    let (stored, _) = hub.diagnostics(Some("flood.py"), Severity::Hint);
    assert_eq!(stored.len(), 3);
    assert_eq!(
        stopped(&hub, pump.client),
        None,
        "a flood of small messages is not an error"
    );
    assert!(
        hub.memory_bytes() < 1 << 20,
        "hub holds {}",
        hub.memory_bytes()
    );
    drop(pump);

    // One publish of 5,000 keeps 1,000; long messages are cut.
    let (hub, client) = direct();
    ready(&hub, client);
    let long = "é".repeat(10_000);
    let many: Vec<Value> = (0..5_000)
        .map(|i| diagnostic(i, 1, if i == 0 { &long } else { "x" }))
        .collect();
    feed_all(
        &hub,
        client,
        Stream::Stdout,
        &publish(&format!("{ROOT}/big.py"), Value::Array(many)),
    );
    let (stored, truncated) = hub.diagnostics(Some("big.py"), Severity::Hint);
    assert_eq!(stored.len(), MAX_DIAGNOSTICS_PER_FILE);
    assert!(truncated);
    assert!(
        stored[0].message.len() <= MAX_DIAGNOSTIC_MESSAGE_BYTES
            && stored[0].message.len() > MAX_DIAGNOSTIC_MESSAGE_BYTES - 2
    );
    let events = hub.wait(Duration::ZERO);
    assert_eq!(
        events,
        [Event::Diagnostics {
            path: "big.py".into(),
            errors: 1_000,
            warnings: 0,
            source: DiagnosticsSource::Publish,
            version: None,
        }]
    );

    // 3,000 paths without a wait: one event per path, none dropped (under the event cap; past
    // it, see `diagnostics_events_are_bounded`).
    for i in 0..3_000 {
        hub.feed(
            client,
            Stream::Stdout,
            &publish(&format!("{ROOT}/f{i}.py"), json!([diagnostic(0, 2, "w")])),
        )
        .unwrap();
    }
    let events = hub.wait(Duration::ZERO);
    assert_eq!(events.len(), 3_000);
    // URIs outside the project are dropped, not stored.
    for uri in [
        "file:///etc/passwd",
        &format!("{ROOT}/../x.py"),
        &format!("{ROOT}/a%2Fb.py"),
        &format!("{ROOT}//x.py"),
        "https://example.com/x.py",
    ] {
        hub.feed(
            client,
            Stream::Stdout,
            &publish(uri, json!([diagnostic(0, 1, "e")])),
        )
        .unwrap();
    }
    let (all, _) = hub.diagnostics(None, Severity::Error);
    assert!(
        all.iter().all(|d| d.path == "big.py"),
        "escaped: {:?}",
        all.iter().find(|d| d.path != "big.py")
    );
    // An encoded name is decoded.
    hub.feed(
        client,
        Stream::Stdout,
        &publish(
            &format!("{ROOT}/my%20file.py"),
            json!([diagnostic(0, 1, "e")]),
        ),
    )
    .unwrap();
    assert_eq!(
        hub.diagnostics(Some("my file.py"), Severity::Error).0.len(),
        1
    );
}

/// A server that dies on every start is relaunched after 1, 4 and 16 s (a fake clock), then
/// stopped with `RestartLimit`; editing goes on throughout.
fn crash_loop_stops_after_three() {
    let dir = tempdir();
    let root = dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(dir.path().join("trash")).unwrap();
    std::fs::write(root.join("a.py"), "x = 1\n").unwrap();
    let mut ws = Workspace::open(root.clone(), dir.path().join("trash")).unwrap();
    let info = ws.open_file("a.py").unwrap();
    let mut revision = info.revision;
    let mut edit = |ws: &mut Workspace| {
        let at = Pos { line: 0, col: 0 };
        revision = ws
            .edit(
                info.id,
                revision,
                vec![TextEdit {
                    start: at,
                    end: at,
                    text: "#".into(),
                }],
                Origin::User,
            )
            .expect("typing works while the server crashes");
    };

    let hub = ws.hub();
    let clock = Arc::new(ManualClock::default());
    hub.set_clock(clock.clone());
    let mut pump = Pump::start(hub.clone(), "crash-on-start.json", &root);
    for (i, delay) in RESTART_DELAYS_SECS.iter().enumerate() {
        let attempt = i as u32 + 1;
        pump.wait_for_state(LONG, |s| *s == ServerState::Restarting { attempt });
        edit(&mut ws);
        let relaunched =
            |events: &[Event]| events.iter().any(|e| matches!(e, Event::Relaunch { .. }));
        assert!(
            !relaunched(&pump.wait(Duration::from_millis(100))),
            "relaunched before any time passed"
        );
        clock.advance(Duration::from_secs(*delay) - Duration::from_millis(1));
        assert!(
            !relaunched(&pump.wait(Duration::from_millis(100))),
            "relaunched before {delay} s"
        );
        edit(&mut ws);
        clock.advance(Duration::from_millis(1));
        let events = pump.wait_until(LONG, |e| matches!(e, Event::Relaunch { .. }));
        let launch = events.iter().find_map(|e| match e {
            Event::Relaunch { launch, .. } => Some(launch),
            _ => None,
        });
        assert_eq!(launch.unwrap().argv[0], "senko-fake-lsp");
    }
    pump.wait_for_state(LONG, |s| {
        *s == ServerState::Stopped {
            reason: StopReason::RestartLimit,
        }
    });
    assert_eq!(pump.spawned, 4);
    edit(&mut ws);
    // Nothing more happens, however long.
    clock.advance(Duration::from_secs(3_600));
    assert!(
        pump.wait(Duration::from_millis(100))
            .iter()
            .all(|e| !matches!(e, Event::Relaunch { .. }))
    );
    assert!(hub.log(pump.client).unwrap().contains("exiting on start"));

    // Exits spread wider than the window never reach the limit.
    let (hub, client) = direct();
    let clock = Arc::new(ManualClock::default());
    hub.set_clock(clock.clone());
    for _ in 0..6 {
        assert!(matches!(
            hub.exited(client, Some(1)).unwrap(),
            ServerState::Restarting { .. }
        ));
        clock.advance(Duration::from_secs(100));
        assert!(
            hub.wait(Duration::ZERO)
                .iter()
                .any(|e| matches!(e, Event::Relaunch { .. }))
        );
    }
}

/// A server-to-client request the client does not know gets `MethodNotFound`; the known ones
/// get their answers (configuration from the settings, `applyEdit` refused); messages go to
/// the log, never to an event.
fn unknown_server_request_gets_method_not_found() {
    let dir = tempdir();
    let hub = Arc::new(LspHub::new());
    let mut pump = Pump::start_with(hub.clone(), "server-requests.json", dir.path(), |spec| {
        spec.settings = Some(json!({"fake": {"lint": {"enabled": true}}}));
    });
    let mut events = pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    let record = pump.record_until(LONG, |r| {
        r.iter()
            .filter(|m| {
                m["dir"] == "in"
                    && m["message"]["id"]
                        .as_str()
                        .is_some_and(|i| i.starts_with("fake-"))
            })
            .count()
            == 5
    });
    let answer = |id: &str| {
        record
            .iter()
            .find(|m| m["dir"] == "in" && m["message"]["id"] == id)
            .map(|m| m["message"].clone())
            .unwrap()
    };
    assert_eq!(answer("fake-1")["error"]["code"], -32601);
    assert_eq!(
        answer("fake-2")["result"],
        json!([{"enabled": true}, null, {"fake": {"lint": {"enabled": true}}}])
    );
    assert_eq!(answer("fake-3")["result"], Value::Null);
    assert_eq!(answer("fake-4")["result"], Value::Null);
    assert_eq!(answer("fake-5")["result"]["applied"], false);
    assert_eq!(
        hub.registrations(pump.client).unwrap(),
        [(
            "reg-1".to_string(),
            "workspace/didChangeWatchedFiles".to_string()
        )]
    );
    let end = Instant::now() + LONG;
    while !hub.log(pump.client).unwrap().contains("fake server shouts") {
        assert!(Instant::now() < end);
        events.extend(pump.wait(Duration::from_millis(50)));
    }
    assert!(
        hub.log(pump.client)
            .unwrap()
            .contains("fake server says hello")
    );
    events.extend(pump.wait(Duration::from_millis(100)));
    assert!(
        events
            .iter()
            .all(|e| matches!(e, Event::State { .. } | Event::Outbox { .. })),
        "server text reached an event: {events:?}"
    );

    // Numbered and string ids are echoed; a request id too long is a protocol error.
    let (hub, client) = direct();
    ready(&hub, client);
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": 7, "method": "senko/what"})),
    )
    .unwrap();
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": "s", "method": "workspace/executeCommand", "params": {"command": "rm"}})),
    )
    .unwrap();
    let out = outbox(&hub, client);
    assert_eq!(out[0]["id"], 7);
    assert_eq!(out[0]["error"]["code"], -32601);
    assert_eq!(out[1]["id"], "s");
    assert_eq!(out[1]["error"]["code"], -32601);
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": "x".repeat(300), "method": "a"})),
    )
    .unwrap();
    assert!(is_protocol(&stopped(&hub, client)));
}

/// A panic while handling a server's bytes stops that client only.
fn panic_in_feed_stops_only_that_client() {
    let hub = Arc::new(LspHub::new());
    let a = hub
        .start(pump::spec("a", ROOT, launch()), Link::Outbox)
        .unwrap();
    let b = hub
        .start(pump::spec("b", ROOT, launch()), Link::Outbox)
        .unwrap();
    hub.__panic_next_feed();
    hub.feed(a, Stream::Stdout, b"x").unwrap();
    assert_eq!(stopped(&hub, a), Some(StopReason::Protocol("panic".into())));
    hub.feed(b, Stream::Stdout, &initialize_answer()).unwrap();
    assert_eq!(hub.state(b).unwrap(), ServerState::Ready);
}

/// The person's stop sends `shutdown`, `exit` once it is answered, and the exit forgets the
/// client.
fn stop_sends_shutdown_then_exit() {
    let (hub, client) = direct();
    ready(&hub, client);
    feed_all(
        &hub,
        client,
        Stream::Stdout,
        &publish(&format!("{ROOT}/a.py"), json!([diagnostic(0, 1, "e")])),
    );
    hub.wait(Duration::ZERO);
    hub.stop(client).unwrap();
    assert_eq!(stopped(&hub, client), Some(StopReason::User));
    assert!(
        hub.diagnostics(None, Severity::Hint).0.is_empty(),
        "a stopped client's diagnostics are cleared"
    );
    let events = hub.wait(Duration::ZERO);
    assert!(events.contains(&Event::Diagnostics {
        path: "a.py".into(),
        errors: 0,
        warnings: 0,
        source: DiagnosticsSource::Cleared,
        version: None,
    }));
    let out = outbox(&hub, client);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["method"], "shutdown");
    // Other messages after the stop are ignored; the answer to shutdown sends exit.
    hub.feed(
        client,
        Stream::Stdout,
        &publish(&format!("{ROOT}/a.py"), json!([diagnostic(0, 1, "e")])),
    )
    .unwrap();
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": out[0]["id"], "result": null})),
    )
    .unwrap();
    assert!(hub.diagnostics(None, Severity::Hint).0.is_empty());
    let out = outbox(&hub, client);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["method"], "exit");
    assert_eq!(
        hub.exited(client, Some(0)).unwrap(),
        ServerState::Stopped {
            reason: StopReason::User
        }
    );
    let gone = hub.state(client).unwrap_err();
    assert_eq!(gone.code(), Code::NoServer);
}

/// Senko offers UTF-16 only: a server choosing another encoding, or failing `initialize`, is
/// stopped with `InitializeFailed`.
fn initialize_refuses_other_position_encodings() {
    let (hub, client) = direct();
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": 1, "result": {"capabilities": {"positionEncoding": "utf-8"}}})),
    )
    .unwrap();
    assert!(matches!(
        stopped(&hub, client),
        Some(StopReason::InitializeFailed(_))
    ));
    let (hub, client) = direct();
    hub.feed(client, Stream::Stdout, &frame(&json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32603, "message": "x".repeat(5000)}})))
        .unwrap();
    match stopped(&hub, client) {
        Some(StopReason::InitializeFailed(why)) => assert!(why.len() <= 256),
        other => panic!("{other:?}"),
    }
    // Not a clean absolute root: the path map refuses it before anything starts (Task 2a).
    assert_eq!(
        PathMap::new(PathBuf::from("/p"), vec!["example.com/p".into()])
            .unwrap_err()
            .code(),
        Code::BadPath
    );
}

/// Every script parses, and the README lists each one.
fn fake_scripts_load_and_are_listed() {
    let readme = std::fs::read_to_string(fixture("README.md")).unwrap();
    let mut names = Vec::new();
    for entry in std::fs::read_dir(fixture("")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            senko_fake_lsp::script::Script::load(&path).unwrap_or_else(|e| panic!("{e}"));
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                readme.contains(&format!("`{name}`")),
                "README does not list {name}"
            );
            names.push(name);
        }
    }
    for want in [
        "basic.json",
        "crash-on-start.json",
        "flood-stderr.json",
        "flood-notify.json",
        "oversized.json",
        "garbage-header.json",
        "slow-completion.json",
        "diagnostics.json",
        "rename.json",
        "code-actions.json",
    ] {
        assert!(names.iter().any(|n| n == want), "no {want}");
    }
    assert!(senko_fake_lsp::script::Script::parse(r#"{"modes": {"nope": 1}}"#).is_err());
}

/// The scripts later tasks need play as described: templates, a delayed answer and cancel
/// (slow completion), diagnostics on open, a two-file rename, code actions.
fn fake_server_plays_later_tasks_scripts() {
    let open = |uri: &str| json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {"uri": uri, "languageId": "python", "version": 0, "text": "x\n"}}});
    let at = |id: u64, method: &str, uri: &str, line: u32, col: u32| {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {"textDocument": {"uri": uri}, "position": {"line": line, "character": col}, "newName": "renamed",
               "range": {"start": {"line": line, "character": col}, "end": {"line": line, "character": col}}, "context": {"diagnostics": []}}})
    };
    let reply = |record: &[Value], id: u64| {
        record
            .iter()
            .find(|m| m["dir"] == "out" && m["message"]["id"] == id)
            .map(|m| m["message"].clone())
    };

    // slow completion
    let dir = tempdir();
    let hub = Arc::new(LspHub::new());
    let mut pump = Pump::start(hub.clone(), "slow-completion.json", dir.path());
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    let uri = format!("{}/a.py", pump.root_uri);
    let asked = Instant::now();
    pump.send_raw(&at(900, "textDocument/completion", &uri, 4, 7));
    pump.send_raw(&at(901, "textDocument/completion", &uri, 0, 0));
    pump.send_raw(&json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": 901}}));
    let record = pump.record_until(LONG, |r| reply(r, 900).is_some() && reply(r, 901).is_some());
    assert!(asked.elapsed() >= Duration::from_millis(300));
    let item = &reply(&record, 900).unwrap()["result"]["items"][0];
    assert_eq!(
        item["textEdit"]["range"]["start"],
        json!({"line": 4, "character": 7})
    );
    assert_eq!(reply(&record, 901).unwrap()["error"]["code"], -32800);
    // Answers to ids the client never sent are dropped, not delivered.
    pump.wait(Duration::from_millis(100));
    assert!(hub.dropped().1 >= 2);
    drop(pump);

    // diagnostics on open
    let dir = tempdir();
    let hub = Arc::new(LspHub::new());
    let mut pump = Pump::start(hub.clone(), "diagnostics.json", dir.path());
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    let uri = format!("{}/src/m.py", pump.root_uri);
    pump.send_raw(&open(&uri));
    pump.wait_until(LONG, |e| {
        matches!(e, Event::Diagnostics {
            path,
            errors: 1,
            warnings: 1,
            source: DiagnosticsSource::Publish,
            ..
        } if path == "src/m.py")
    });
    let (stored, _) = hub.diagnostics(Some("src/m.py"), Severity::Hint);
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[2].code.as_deref(), Some("E0001"));
    assert_eq!(stored[1].code.as_deref(), Some("401"));
    assert_eq!(
        stored[0].start,
        Pos { line: 0, col: 999 },
        "kept as sent; Task 1b clamps to the text"
    );
    drop(pump);

    // rename and code actions
    for (script, method) in [
        ("rename.json", "textDocument/rename"),
        ("code-actions.json", "textDocument/codeAction"),
    ] {
        let dir = tempdir();
        let hub = Arc::new(LspHub::new());
        let mut pump = Pump::start(hub.clone(), script, dir.path());
        pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
        let uri = format!("{}/a.py", pump.root_uri);
        pump.send_raw(&at(5, method, &uri, 2, 1));
        let record = pump.record_until(LONG, |r| reply(r, 5).is_some());
        let result = reply(&record, 5).unwrap()["result"].clone();
        if script == "rename.json" {
            let changes = result["changes"].as_object().unwrap();
            assert_eq!(
                changes[&uri][0]["range"]["start"],
                json!({"line": 2, "character": 1})
            );
            assert!(changes.contains_key(&format!("{}/other.py", pump.root_uri)));
        } else {
            assert_eq!(
                result[0]["edit"]["changes"][&uri][0]["newText"],
                "import os\n"
            );
            assert_eq!(result[1]["command"]["command"], "fake.applyFix");
        }
    }
}

// ---- 1a review fixes ----

/// I1: the store keeps at most `MAX_DIAGNOSTIC_STORE_BYTES` across every path and client; what
/// does not fit is dropped (the earlier publishes stay whole) and reported as truncated.
fn diagnostics_store_has_a_total_budget() {
    let (hub, client) = direct();
    ready(&hub, client);
    let long = "x".repeat(MAX_DIAGNOSTIC_MESSAGE_BYTES);
    let many = Value::Array(
        (0..MAX_DIAGNOSTICS_PER_FILE as u32)
            .map(|i| diagnostic(i, 1, &long))
            .collect(),
    );
    let paths =
        MAX_DIAGNOSTIC_STORE_BYTES / (MAX_DIAGNOSTICS_PER_FILE * MAX_DIAGNOSTIC_MESSAGE_BYTES) + 4;
    for i in 0..paths {
        feed_all(
            &hub,
            client,
            Stream::Stdout,
            &publish(&format!("{ROOT}/p{i}.py"), many.clone()),
        );
    }
    assert!(
        hub.memory_bytes() <= MAX_DIAGNOSTIC_STORE_BYTES + (1 << 20),
        "hub holds {} bytes",
        hub.memory_bytes()
    );
    let (_, truncated) = hub.diagnostics(None, Severity::Hint);
    assert!(truncated);
    assert_eq!(
        hub.diagnostics(Some("p0.py"), Severity::Hint).0.len(),
        MAX_DIAGNOSTICS_PER_FILE,
        "the first publish is kept whole"
    );
    let last = hub.diagnostics(Some(&format!("p{}.py", paths - 1)), Severity::Hint);
    assert!(
        last.0.len() < MAX_DIAGNOSTICS_PER_FILE && last.1,
        "the last publish is cut: {} {}",
        last.0.len(),
        last.1
    );
    assert_eq!(stopped(&hub, client), None);
    // Replacing a path's list frees its room first: a short list fits again.
    feed_all(
        &hub,
        client,
        Stream::Stdout,
        &publish(&format!("{ROOT}/p0.py"), json!([diagnostic(0, 1, "short")])),
    );
    feed_all(
        &hub,
        client,
        Stream::Stdout,
        &publish(&format!("{ROOT}/p1.py"), json!([])),
    );
    feed_all(
        &hub,
        client,
        Stream::Stdout,
        &publish(
            &format!("{ROOT}/late.py"),
            json!([diagnostic(0, 1, "fits")]),
        ),
    );
    assert_eq!(hub.diagnostics(Some("late.py"), Severity::Hint).0.len(), 1);
}

/// Final review I1: a server cannot queue diagnostics events without bound. An empty publish for
/// a path the store does not hold, for a file not open on that server, queues nothing; a server
/// that publishes for more than `MAX_EVENTS` new paths between two waits is stopped as a flood,
/// and what is past the cap is dropped and counted.
fn diagnostics_events_are_bounded() {
    let (hub, client) = direct();
    ready(&hub, client);
    let before = hub.memory_bytes();
    let count = |events: &[Event]| {
        events
            .iter()
            .filter(|e| matches!(e, Event::Diagnostics { .. }))
            .count()
    };
    for i in 0..10_000 {
        hub.feed(
            client,
            Stream::Stdout,
            &publish(&format!("{ROOT}/empty{i}.py"), json!([])),
        )
        .unwrap();
    }
    assert!(
        hub.memory_bytes() <= before + (64 << 10),
        "hub grew from {before} to {} bytes",
        hub.memory_bytes()
    );
    assert_eq!(count(&hub.wait(Duration::ZERO)), 0);
    assert_eq!(stopped(&hub, client), None);
    let (dropped_before, _) = hub.dropped();
    for i in 0..(MAX_EVENTS + 100) {
        hub.feed(
            client,
            Stream::Stdout,
            &publish(&format!("{ROOT}/q{i}.py"), json!([diagnostic(0, 1, "e")])),
        )
        .unwrap();
    }
    assert_eq!(stopped(&hub, client), Some(StopReason::Flood));
    let events = hub.wait(Duration::ZERO);
    assert!(count(&events) <= MAX_EVENTS, "{} events", count(&events));
    assert!(count(&events) > 0);
    assert!(hub.dropped().0 > dropped_before);
}

/// M1: past `MAX_EVENTS` only superseded `State` events go; every path keeps its one
/// `Diagnostics` event.
fn full_queue_drops_only_duplicates() {
    let (hub, client) = direct();
    ready(&hub, client);
    let progress = |kind: &str, percent: u32| {
        frame(
            &json!({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "t", "value": {"kind": kind, "title": "Indexing", "percentage": percent}}}),
        )
    };
    hub.feed(client, Stream::Stdout, &progress("begin", 0))
        .unwrap();
    for i in 0..(MAX_EVENTS as u32 + 2_000) {
        hub.feed(client, Stream::Stdout, &progress("report", i % 100 + 1))
            .unwrap();
        if i % 2 == 0 {
            hub.feed(
                client,
                Stream::Stdout,
                &publish(&format!("{ROOT}/q{i}.py"), json!([diagnostic(0, 1, "e")])),
            )
            .unwrap();
        }
    }
    let events = hub.wait(Duration::ZERO);
    let paths = events
        .iter()
        .filter(|e| matches!(e, Event::Diagnostics { .. }))
        .count();
    assert_eq!(
        paths,
        (MAX_EVENTS + 2_000) / 2,
        "a path's only Diagnostics event was dropped"
    );
    let states = events
        .iter()
        .filter(|e| matches!(e, Event::State { .. }))
        .count();
    assert!((1..=MAX_EVENTS).contains(&states), "{states} State events");
    assert!(hub.dropped().0 > 0);
    assert!(matches!(
        events
            .iter()
            .rev()
            .find(|e| matches!(e, Event::State { .. })),
        Some(Event::State {
            state: ServerState::Indexing { .. },
            ..
        })
    ));
}

/// M3 and M8: stdout from the process that exited is ignored while the client waits to
/// restart, so the relaunched process gets `initialize` first; a stop while restarting forgets
/// the client at once.
fn restarting_client_ignores_old_stdout() {
    let (hub, client) = direct();
    let clock = Arc::new(ManualClock::default());
    hub.set_clock(clock.clone());
    ready(&hub, client);
    assert_eq!(
        hub.exited(client, Some(1)).unwrap(),
        ServerState::Restarting { attempt: 1 }
    );
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": 5, "method": "window/workDoneProgress/create", "params": {"token": "x"}})),
    )
    .unwrap();
    assert!(outbox(&hub, client).is_empty(), "answered a dead process");
    clock.advance(Duration::from_secs(RESTART_DELAYS_SECS[0]));
    assert!(
        hub.wait(Duration::ZERO)
            .iter()
            .any(|e| matches!(e, Event::Relaunch { .. }))
    );
    let out = outbox(&hub, client);
    assert_eq!(out[0]["method"], "initialize", "{out:?}");

    let (hub, client) = direct();
    ready(&hub, client);
    hub.exited(client, Some(1)).unwrap();
    hub.stop(client).unwrap();
    assert_eq!(
        hub.state(client).unwrap_err().code(),
        Code::NoServer,
        "a stopped client with no process is forgotten"
    );
}

/// M6: a transport's thread stops a client with its own reason.
fn fail_stops_with_the_reason() {
    let (hub, client) = direct();
    ready(&hub, client);
    let why = StopReason::MachineUnreachable("the host key changed".into());
    hub.fail(client, why.clone()).unwrap();
    assert_eq!(stopped(&hub, client), Some(why.clone()));
    assert!(outbox(&hub, client).is_empty());
    assert!(
        hub.wait(Duration::ZERO).iter().any(|e| matches!(e, Event::State { state: ServerState::Stopped { reason }, .. } if *reason == why))
    );
    assert!(hub.fail(client, StopReason::User).is_err());
    assert_eq!(stopped(&hub, client), Some(why));
    assert_eq!(
        hub.fail(999, StopReason::Flood).unwrap_err().code(),
        Code::NoServer
    );
}

// ---- 1b helpers ----

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    trash: PathBuf,
}

impl Project {
    fn workspace(&self) -> Workspace {
        Workspace::open(self.root.clone(), self.trash.clone()).unwrap()
    }

    fn uri(&self, rel: &str) -> String {
        format!("file://{}/{rel}", self.root.display())
    }
}

/// A project folder (canonical, as the workspace sees it) with `files`.
fn project(files: &[(&str, &str)]) -> Project {
    let dir = tempdir();
    let root = dir.path().join("project");
    let trash = dir.path().join("trash");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&trash).unwrap();
    for (rel, text) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let root = root.canonicalize().unwrap();
    Project {
        _dir: dir,
        root,
        trash,
    }
}

fn sync_caps(include_text: bool) -> Value {
    json!({
        "textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": include_text}},
        "completionProvider": {}, "hoverProvider": true, "codeActionProvider": true
    })
}

/// A ready outbox client for `ws`'s hub serving Python, answered with `caps`; the messages it
/// sent after `initialize` (`initialized` and any `didOpen`) are returned.
fn start_on(
    ws: &Workspace,
    root: &Path,
    caps: Value,
    clock: Option<Arc<ManualClock>>,
) -> (Arc<LspHub>, ClientId, Vec<Value>) {
    let hub = ws.hub();
    if let Some(clock) = clock {
        hub.set_clock(clock);
    }
    let client = hub
        .start(
            pump::spec("fake", &format!("file://{}", root.display()), launch()),
            Link::Outbox,
        )
        .unwrap();
    let init = outbox(&hub, client);
    assert_eq!(init[0]["method"], "initialize");
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": init[0]["id"], "result": {"capabilities": caps}})),
    )
    .unwrap();
    let after = take(&hub, client);
    assert_eq!(after[0]["method"], "initialized");
    (hub, client, after)
}

/// What the client sent since the last look, after a `wait` (which sends what the hooks left).
fn take(hub: &LspHub, client: ClientId) -> Vec<Value> {
    hub.wait(Duration::ZERO);
    outbox(hub, client)
}

fn methods(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .map(|m| m["method"].as_str().unwrap_or("(answer)"))
        .collect()
}

fn caret(line: u32, col: u32) -> Sel {
    Sel {
        anchor: Pos { line, col },
        head: Pos { line, col },
    }
}

fn command(ws: &mut Workspace, buffer: u64, selections: Vec<Sel>, command: EditorCommand) -> u64 {
    let revision = ws.info(buffer).unwrap().revision;
    ws.command(
        CommandRequest {
            buffer,
            revision,
            selections,
            command,
        },
        Origin::User,
    )
    .unwrap()
    .revision
}

fn whole(ws: &Workspace, buffer: u64) -> String {
    ws.text(buffer, 0, u32::MAX).unwrap().join("\n")
}

/// Byte offset of an LSP position (UTF-16 columns) in `text`.
fn lsp_offset(text: &str, p: &Value) -> usize {
    let (line, ch) = (
        p["line"].as_u64().unwrap(),
        p["character"].as_u64().unwrap(),
    );
    let mut start = 0;
    for _ in 0..line {
        start += text[start..].find('\n').expect("line in range") + 1;
    }
    let mut units = 0;
    for (i, c) in text[start..].char_indices() {
        if units == ch || c == '\n' {
            assert_eq!(units, ch, "column past the line");
            return start + i;
        }
        units += c.len_utf16() as u64;
    }
    assert_eq!(units, ch);
    text.len()
}

/// Applies a `didChange`'s content changes as a server would.
fn apply_changes(text: &mut String, changes: &Value) {
    for c in changes.as_array().unwrap() {
        let new = c["text"].as_str().unwrap();
        match c.get("range") {
            None => *text = new.to_string(),
            Some(r) => {
                let (s, e) = (lsp_offset(text, &r["start"]), lsp_offset(text, &r["end"]));
                text.replace_range(s..e, new);
            }
        }
    }
}

fn request(buffer: u64, revision: u64, line: u32, col: u32, kind: LspKind) -> LspRequest {
    LspRequest {
        buffer,
        revision,
        pos: Pos { line, col },
        kind,
    }
}

fn results(events: &[Event], ticket: u64) -> Vec<&Event> {
    events.iter().filter(|e| matches!(e, Event::Result { ticket: t, .. } | Event::Failed { ticket: t, .. } if *t == ticket)).collect()
}

// ---- 1b tests ----

/// Open, typed change (through `command`), save and close of a `.py` file reach the scripted
/// server in order: `didOpen` version 0, `didChange` version 1 with the incremental range,
/// then `didClose`; the save sends nothing (no `didSave` to a build-machine server: fix round
/// 1 for 2a).
fn did_open_change_save_close() {
    let p = project(&[("a.py", "x = 1\n")]);
    let mut ws = p.workspace();
    let hub = ws.hub();
    let mut pump = Pump::start(hub.clone(), "basic.json", &p.root);
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    let docs = |r: &[Value]| -> Vec<Value> {
        r.iter()
            .filter(|m| {
                m["dir"] == "in"
                    && m["message"]["method"]
                        .as_str()
                        .is_some_and(|x| x.starts_with("textDocument/"))
            })
            .map(|m| m["message"].clone())
            .collect()
    };
    let a = ws.open_file("a.py").unwrap().id;
    pump.record_until(LONG, |r| docs(r).len() == 1);
    let revision = command(
        &mut ws,
        a,
        vec![caret(0, 0)],
        EditorCommand::Insert { text: "y".into() },
    );
    assert_eq!(revision, 1);
    pump.record_until(LONG, |r| docs(r).len() == 2);
    ws.save(a, false).unwrap();
    ws.close_file(a).unwrap();
    let record = pump.record_until(LONG, |r| docs(r).len() == 3);
    let got = docs(&record);
    assert_eq!(
        methods(&got),
        [
            "textDocument/didOpen",
            "textDocument/didChange",
            "textDocument/didClose"
        ]
    );
    let uri = p.uri("a.py");
    assert_eq!(
        got[0]["params"]["textDocument"],
        json!({"uri": uri, "languageId": "python", "version": 0, "text": "x = 1\n"})
    );
    assert_eq!(
        got[1]["params"]["textDocument"],
        json!({"uri": uri, "version": 1})
    );
    assert_eq!(
        got[1]["params"]["contentChanges"],
        json!([{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "text": "y"}])
    );
    assert_eq!(got[2]["params"]["textDocument"]["uri"], uri);
}

/// Every revision typing makes, through `command`, `edit_reporting`, undo and redo, is one
/// `didChange` with `version == revision`, and its changes (UTF-16 ranges) rebuild the buffer.
fn typing_command_sends_did_change() {
    let start = "h\u{e9}llo \u{1F600} w\u{f6}rld\nline two\n";
    let p = project(&[("t.py", start)]);
    let mut ws = p.workspace();
    let b = ws.open_file("t.py").unwrap().id;
    let (hub, client, opened) = start_on(&ws, &p.root, sync_caps(false), None);
    assert_eq!(methods(&opened), ["initialized", "textDocument/didOpen"]);
    let mut mirror = opened[1]["params"]["textDocument"]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(mirror, start);

    let mut check = |ws: &mut Workspace, revision: u64, what: &str| {
        let sent = take(&hub, client);
        assert_eq!(
            methods(&sent),
            ["textDocument/didChange"],
            "{what}: {sent:?}"
        );
        assert_eq!(
            sent[0]["params"]["textDocument"]["version"], revision,
            "{what}"
        );
        apply_changes(&mut mirror, &sent[0]["params"]["contentChanges"]);
        assert_eq!(mirror, whole(ws, b), "{what}");
    };
    // After the emoji: UTF-16 column 9 (the emoji is two units).
    let r = command(
        &mut ws,
        b,
        vec![caret(0, 9)],
        EditorCommand::Insert { text: "a".into() },
    );
    check(&mut ws, r, "insert after a surrogate pair");
    let r = command(
        &mut ws,
        b,
        vec![caret(0, 10)],
        EditorCommand::Insert { text: "b".into() },
    );
    check(&mut ws, r, "a second keystroke joining the undo step");
    let r = command(&mut ws, b, vec![caret(0, 11)], EditorCommand::NewLine);
    check(&mut ws, r, "new line");
    let r = command(&mut ws, b, vec![caret(1, 0)], EditorCommand::DeleteBackward);
    check(&mut ws, r, "backspace joins two lines");
    let r = command(
        &mut ws,
        b,
        vec![caret(0, 1), caret(1, 4)],
        EditorCommand::Insert { text: "Z".into() },
    );
    check(&mut ws, r, "two carets");
    let r = command(
        &mut ws,
        b,
        vec![caret(0, 1), caret(0, 3), caret(0, 9)],
        EditorCommand::Insert {
            text: "\u{1F600}".into(),
        },
    );
    check(&mut ws, r, "three carets on one line");
    let rev = ws.info(b).unwrap().revision;
    let r = ws
        .edit_reporting(
            b,
            rev,
            vec![TextEdit {
                start: Pos { line: 0, col: 0 },
                end: Pos { line: 1, col: 3 },
                text: "one\n\u{1F600}two".into(),
            }],
            Origin::Senko,
        )
        .unwrap()
        .revision;
    check(&mut ws, r, "an edit across lines");
    let r = ws.undo_reporting(b, r).unwrap().revision;
    check(&mut ws, r, "undo");
    let r = ws.redo_reporting(b, r).unwrap().revision;
    check(&mut ws, r, "redo");
    let r = ws.undo(b, r).unwrap();
    check(&mut ws, r, "plain undo");
    // A command that changes nothing sends nothing.
    let rev = ws.info(b).unwrap().revision;
    ws.command(
        CommandRequest {
            buffer: b,
            revision: rev,
            selections: vec![caret(0, 0)],
            command: EditorCommand::SelectAll,
        },
        Origin::User,
    )
    .unwrap();
    assert!(take(&hub, client).is_empty());
    // Several revisions between two waits: at most one didChange per revision (ruled): they are
    // folded into one didChange whose version is the latest revision and whose changes are
    // every revision's, in order, still rebuilding the text.
    for i in 0..5 {
        command(
            &mut ws,
            b,
            vec![caret(0, i)],
            EditorCommand::Insert {
                text: "\u{e9}".into(),
            },
        );
    }
    let sent = take(&hub, client);
    assert_eq!(sent.len(), 1, "folded into one didChange: {sent:?}");
    // The changes are the five revisions', in the order they were made.
    let starts: Vec<&Value> = sent[0]["params"]["contentChanges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["range"]["start"])
        .collect();
    let want: Vec<Value> = (0..5).map(|i| json!({"line": 0, "character": i})).collect();
    assert_eq!(starts, want.iter().collect::<Vec<_>>());
    apply_changes(&mut mirror, &sent[0]["params"]["contentChanges"]);
    assert_eq!(mirror, whole(&ws, b));
    assert_eq!(
        sent[0]["params"]["textDocument"]["version"],
        ws.info(b).unwrap().revision
    );
}

/// Fix round 1 for 2a: every server runs on a build machine, and the machine's mirror is not
/// synced on save (only at the person's tapped start or "Sync and restart"), so no `didSave` is
/// sent, even to a server that asked for saves with their text: a save notice would make it
/// re-read or check stale files on the machine. Edits still reach it as `didChange`.
fn save_end_sends_no_did_save() {
    let p = project(&[("s.py", "a\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("s.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(true), None);
    let at = Pos { line: 0, col: 0 };
    let insert = |text: &str| {
        vec![TextEdit {
            start: at,
            end: at,
            text: text.into(),
        }]
    };
    ws.edit(b, 0, insert("saved "), Origin::User).unwrap();
    assert_eq!(methods(&take(&hub, client)), ["textDocument/didChange"]);
    let ticket = ws.save_begin(b, false).unwrap();
    let written = ticket.write().unwrap();
    ws.save_end(ticket, written).unwrap();
    assert!(take(&hub, client).is_empty(), "no didSave after the write");
    assert_eq!(
        std::fs::read_to_string(p.root.join("s.py")).unwrap(),
        "saved a\n"
    );
    ws.save(b, true).unwrap();
    assert!(take(&hub, client).is_empty(), "no didSave from save either");
    // Later edits still go out, so the server's view of the open file stays current.
    ws.edit(b, 1, insert("x"), Origin::User).unwrap();
    assert_eq!(methods(&take(&hub, client)), ["textDocument/didChange"]);
}

/// A rename moves an open file to its new URI (close, then open); a delete closes it.
fn rename_and_delete_close_documents() {
    let p = project(&[("a.py", "x\n"), ("n.txt", "plain\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    ws.open_file("n.txt").unwrap();
    let (hub, client, opened) = start_on(&ws, &p.root, sync_caps(false), None);
    assert_eq!(
        methods(&opened),
        ["initialized", "textDocument/didOpen"],
        "only the Python file is this server's"
    );
    ws.edit(
        a,
        0,
        vec![TextEdit {
            start: Pos { line: 0, col: 0 },
            end: Pos { line: 0, col: 0 },
            text: "y".into(),
        }],
        Origin::User,
    )
    .unwrap();
    take(&hub, client);
    ws.rename("a.py", "b.py").unwrap();
    let sent = take(&hub, client);
    assert_eq!(
        methods(&sent),
        ["textDocument/didClose", "textDocument/didOpen"]
    );
    assert_eq!(sent[0]["params"]["textDocument"]["uri"], p.uri("a.py"));
    assert_eq!(sent[1]["params"]["textDocument"]["uri"], p.uri("b.py"));
    assert_eq!(sent[1]["params"]["textDocument"]["version"], 1);
    assert_eq!(sent[1]["params"]["textDocument"]["text"], "yx\n");
    // Renamed to a language the server does not serve: closed only.
    ws.rename("b.py", "b.txt").unwrap();
    assert_eq!(methods(&take(&hub, client)), ["textDocument/didClose"]);
    ws.rename("b.txt", "c.py").unwrap();
    assert_eq!(methods(&take(&hub, client)), ["textDocument/didOpen"]);
    ws.delete("c.py").unwrap();
    let sent = take(&hub, client);
    assert_eq!(methods(&sent), ["textDocument/didClose"]);
    assert_eq!(sent[0]["params"]["textDocument"]["uri"], p.uri("c.py"));
    // Nothing on disk changed for the server's sake: no watched-file notices.
    assert!(take(&hub, client).is_empty());
}

/// A request records the revision it was made at; its answer is `stale` once the buffer moved.
fn results_are_tagged_stale() {
    let p = project(&[("a.py", "pri\n"), ("m.rs", "fn main() {}\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let rs = ws.open_file("m.rs").unwrap().id;
    assert_eq!(
        ws.lsp_request(request(a, 0, 0, 3, LspKind::Completion))
            .unwrap_err()
            .code(),
        Code::NoServer,
        "no server yet"
    );
    let hub = ws.hub();
    let mut pump = Pump::start(hub.clone(), "slow-completion.json", &p.root);
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    pump.record_until(LONG, |r| {
        r.iter()
            .any(|m| m["message"]["method"] == "textDocument/didOpen")
    });
    assert_eq!(
        ws.lsp_request(request(rs, 0, 0, 0, LspKind::Completion))
            .unwrap_err()
            .code(),
        Code::NoServer,
        "no server for Rust"
    );
    assert!(matches!(
        ws.lsp_request(request(a, 5, 0, 0, LspKind::Completion)),
        Err(Error::Stale { .. })
    ));
    assert_eq!(
        ws.lsp_request(request(a, 0, 9, 0, LspKind::Completion))
            .unwrap_err()
            .code(),
        Code::OutOfRange
    );
    assert_eq!(
        ws.lsp_request(request(a, 0, 0, 0, LspKind::Hover))
            .unwrap_err()
            .code(),
        Code::NoServer,
        "no hover provider"
    );

    let ticket = ws
        .lsp_request(request(a, 0, 0, 3, LspKind::Completion))
        .unwrap();
    let mut revision = 0;
    for _ in 0..3 {
        revision = command(
            &mut ws,
            a,
            vec![caret(0, 3)],
            EditorCommand::Insert { text: "n".into() },
        );
    }
    assert_eq!(revision, 3);
    let events = pump.wait_until(LONG, |e| {
        !results(std::slice::from_ref(e), ticket).is_empty()
    });
    match results(&events, ticket)[..] {
        [
            Event::Result {
                revision,
                stale,
                result,
                ..
            },
        ] => {
            assert_eq!((*revision, *stale), (0, true));
            assert_eq!(result["items"][0]["label"], "slow_item");
        }
        ref other => panic!("{other:?}"),
    }
    let fresh = ws
        .lsp_request(request(a, 3, 0, 6, LspKind::Completion))
        .unwrap();
    assert_ne!(fresh, ticket);
    let events = pump.wait_until(LONG, |e| {
        !results(std::slice::from_ref(e), fresh).is_empty()
    });
    assert!(
        matches!(
            results(&events, fresh)[..],
            [Event::Result {
                revision: 3,
                stale: false,
                ..
            }]
        ),
        "{events:?}"
    );
    let asked = pump
        .sent()
        .into_iter()
        .rev()
        .find(|m| m["method"] == "textDocument/completion")
        .unwrap();
    assert_eq!(
        asked["params"]["position"],
        json!({"line": 0, "character": 6})
    );
    assert_eq!(asked["params"]["textDocument"]["uri"], p.uri("a.py"));
}

/// `lsp_cancel` sends `$/cancelRequest` with the request's id, and no `Result` (or `Failed`)
/// follows for that ticket.
fn cancel_sends_cancel_request() {
    let p = project(&[("a.py", "pri\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let hub = ws.hub();
    let mut pump = Pump::start(hub.clone(), "slow-completion.json", &p.root);
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    let ticket = ws
        .lsp_request(request(a, 0, 0, 3, LspKind::Completion))
        .unwrap();
    pump.wait(Duration::from_millis(20));
    let id = pump
        .sent()
        .into_iter()
        .find(|m| m["method"] == "textDocument/completion")
        .unwrap()["id"]
        .clone();
    ws.lsp_cancel(ticket).unwrap();
    let mut events = pump.wait(Duration::from_millis(50));
    let cancel = pump
        .sent()
        .into_iter()
        .find(|m| m["method"] == "$/cancelRequest")
        .expect("a cancel was sent");
    assert_eq!(cancel["params"]["id"], id);
    let record = pump.record_until(LONG, |r| {
        r.iter()
            .any(|m| m["dir"] == "out" && m["message"]["id"] == id)
    });
    assert!(record.iter().any(|m| m["dir"] == "out"
        && m["message"]["id"] == id
        && m["message"]["error"]["code"] == -32800));
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        events.extend(pump.wait(Duration::from_millis(50)));
    }
    assert!(results(&events, ticket).is_empty(), "{events:?}");
    // Cancelling again, or an unknown ticket, is harmless.
    ws.lsp_cancel(ticket).unwrap();
    ws.lsp_cancel(999_999).unwrap();
    // A direct answer after the cancel is swallowed, not counted as unusable.
    {
        let p2 = project(&[("b.py", "x\n")]);
        let mut ws2 = p2.workspace();
        let b = ws2.open_file("b.py").unwrap().id;
        let (hub, client, _) = start_on(&ws2, &p2.root, sync_caps(false), None);
        let t = ws2
            .lsp_request(request(b, 0, 0, 0, LspKind::Completion))
            .unwrap();
        let asked = take(&hub, client);
        ws2.lsp_cancel(t).unwrap();
        assert_eq!(methods(&take(&hub, client)), ["$/cancelRequest"]);
        let before = hub.dropped().1;
        hub.feed(
            client,
            Stream::Stdout,
            &frame(&json!({"jsonrpc": "2.0", "id": asked[0]["id"], "result": []})),
        )
        .unwrap();
        assert!(results(&hub.wait(Duration::ZERO), t).is_empty());
        assert_eq!(hub.dropped().1, before);
    }
}

/// An edit shifts the diagnostics below it by its line delta; one on a line it touches is
/// `stale` until the next publish.
fn diagnostics_shift_with_edits() {
    let text: String = (0..15).map(|i| format!("line {i}\n")).collect();
    let p = project(&[("d.py", &text)]);
    let mut ws = p.workspace();
    let b = ws.open_file("d.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    let publish_now = |version: u64| {
        let mut d = json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": p.uri("d.py"), "version": version,
            "diagnostics": [diagnostic(10, 1, "boom"), diagnostic(1, 2, "above")]}});
        d["params"]["diagnostics"][0]["range"]["end"]["character"] = json!(4);
        hub.feed(client, Stream::Stdout, &frame(&d)).unwrap();
    };
    publish_now(0);
    let find = |ws: &Workspace, message: &str| {
        ws.diagnostics(Some("d.py"), Severity::Hint)
            .unwrap()
            .0
            .into_iter()
            .find(|d| d.message == message)
            .unwrap()
    };
    assert_eq!(find(&ws, "boom").start, Pos { line: 10, col: 0 });
    hub.wait(Duration::ZERO);
    let at = Pos { line: 2, col: 0 };
    ws.edit(
        b,
        0,
        vec![TextEdit {
            start: at,
            end: at,
            text: "a\nb\n".into(),
        }],
        Origin::User,
    )
    .unwrap();
    let boom = find(&ws, "boom");
    assert_eq!(
        (boom.start, boom.end, boom.stale),
        (Pos { line: 12, col: 0 }, Pos { line: 12, col: 4 }, false)
    );
    let above = find(&ws, "above");
    assert_eq!((above.start, above.stale), (Pos { line: 1, col: 0 }, false));
    assert!(
        hub.wait(Duration::ZERO)
            .iter()
            .any(|e| matches!(e, Event::Diagnostics { path, .. } if path == "d.py"))
    );
    // Editing line 12 marks it stale; lines above stay as they were.
    let at = Pos { line: 12, col: 2 };
    ws.edit(
        b,
        1,
        vec![TextEdit {
            start: at,
            end: at,
            text: "!".into(),
        }],
        Origin::User,
    )
    .unwrap();
    let boom = find(&ws, "boom");
    assert_eq!((boom.start, boom.stale), (Pos { line: 12, col: 0 }, true));
    assert!(!find(&ws, "above").stale);
    // Deleting lines above moves it back up; it stays stale.
    ws.edit(
        b,
        2,
        vec![TextEdit {
            start: Pos { line: 2, col: 0 },
            end: Pos { line: 4, col: 0 },
            text: String::new(),
        }],
        Origin::User,
    )
    .unwrap();
    assert_eq!(find(&ws, "boom").start.line, 10);
    // The next publish replaces them, fresh.
    publish_now(3);
    assert!(!find(&ws, "boom").stale);
    // A publish for a version the buffer has moved past is stale at once.
    publish_now(1);
    assert!(find(&ws, "boom").stale);
}

/// A server's publish is `source: publish` with the version it was for: the server's own, else
/// the one the engine had last sent it for the open file; for a file not open, none. Several
/// publishes before a wait are one event with the latest version.
fn diagnostics_event_says_publish_and_its_version() {
    let p = project(&[("d.py", "x = 1\n"), ("closed.py", "y = 2\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("d.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    let at = Pos { line: 0, col: 0 };
    ws.edit(
        b,
        0,
        vec![TextEdit {
            start: at,
            end: at,
            text: "# a\n".into(),
        }],
        Origin::User,
    )
    .unwrap();
    hub.wait(Duration::ZERO);
    let send = |uri: String, version: Option<u64>| {
        let mut d = json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
            "params": {"uri": uri, "diagnostics": [diagnostic(0, 1, "e")]}});
        if let Some(v) = version {
            d["params"]["version"] = json!(v);
        }
        hub.feed(client, Stream::Stdout, &frame(&d)).unwrap();
    };
    let event = |events: &[Event], want: &str| {
        events
            .iter()
            .find_map(|e| match e {
                Event::Diagnostics {
                    path,
                    source,
                    version,
                    ..
                } if path == want => Some((*source, *version)),
                _ => None,
            })
            .unwrap()
    };
    // The server's own version, even an old one.
    send(p.uri("d.py"), Some(0));
    assert_eq!(
        event(&hub.wait(Duration::ZERO), "d.py"),
        (DiagnosticsSource::Publish, Some(0))
    );
    // No version: the engine's last sent one (the edit's revision, 1).
    send(p.uri("d.py"), None);
    assert_eq!(
        event(&hub.wait(Duration::ZERO), "d.py"),
        (DiagnosticsSource::Publish, Some(1))
    );
    // Two before a wait: one event, the latest version.
    send(p.uri("d.py"), Some(0));
    send(p.uri("d.py"), Some(1));
    let events = hub.wait(Duration::ZERO);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Diagnostics { path, .. } if path == "d.py"))
            .count(),
        1
    );
    assert_eq!(
        event(&events, "d.py"),
        (DiagnosticsSource::Publish, Some(1))
    );
    // A file not open in the engine: no version.
    send(p.uri("closed.py"), None);
    assert_eq!(
        event(&hub.wait(Duration::ZERO), "closed.py"),
        (DiagnosticsSource::Publish, None)
    );
    // Final review I1/M1: a version above the last one sent is clamped to it; a version for a
    // file not open on the server is never taken.
    send(p.uri("d.py"), Some(u64::MAX >> 11));
    assert_eq!(
        event(&hub.wait(Duration::ZERO), "d.py"),
        (DiagnosticsSource::Publish, Some(1))
    );
    send(p.uri("closed.py"), Some(7));
    assert_eq!(
        event(&hub.wait(Duration::ZERO), "closed.py"),
        (DiagnosticsSource::Publish, None)
    );
}

/// A publish with no `version` is stamped with the version this server was last SENT for the
/// file, never with a newer revision the engine holds but hasn't sent yet (fix round 2, N1): a
/// diagnostics read takes the edit in without syncing it to the server.
fn versionless_publish_is_stamped_with_the_sent_version() {
    let p = project(&[("d.py", "x = 1\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("d.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    hub.wait(Duration::ZERO);
    let at = Pos { line: 0, col: 0 };
    ws.edit(
        b,
        0,
        vec![TextEdit {
            start: at,
            end: at,
            text: "# a\n".into(),
        }],
        Origin::User,
    )
    .unwrap();
    // Taken in by a read, not sent: the server still has version 0.
    ws.diagnostics(Some("d.py"), Severity::Hint).unwrap();
    hub.feed(
        client,
        Stream::Stdout,
        &publish(&p.uri("d.py"), json!([diagnostic(0, 1, "e")])),
    )
    .unwrap();
    let events = hub.wait(Duration::ZERO);
    let version = events.iter().find_map(|e| match e {
        Event::Diagnostics {
            path,
            source: DiagnosticsSource::Publish,
            version,
            ..
        } if path == "d.py" => Some(*version),
        _ => None,
    });
    assert_eq!(version, Some(Some(0)), "{events:?}");
}

/// The engine moving stored diagnostics for an edit (no server involved) is `source: edit`
/// with no version; a publish after it in the same wait makes it a publish.
fn diagnostics_event_from_an_edit_is_not_a_publish() {
    let text: String = (0..5).map(|i| format!("line {i}\n")).collect();
    let p = project(&[("d.py", &text)]);
    let mut ws = p.workspace();
    let b = ws.open_file("d.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    let send = || {
        hub.feed(
            client,
            Stream::Stdout,
            &publish(&p.uri("d.py"), json!([diagnostic(3, 1, "e")])),
        )
        .unwrap();
    };
    send();
    hub.wait(Duration::ZERO);
    let at = Pos { line: 0, col: 0 };
    let insert = |ws: &mut Workspace, revision: u64| {
        ws.edit(
            b,
            revision,
            vec![TextEdit {
                start: at,
                end: at,
                text: "new\n".into(),
            }],
            Origin::User,
        )
        .unwrap();
    };
    insert(&mut ws, 0);
    let events = hub.wait(Duration::ZERO);
    assert!(
        events.iter().any(|e| matches!(e, Event::Diagnostics {
            path,
            source: DiagnosticsSource::Edit,
            version: None,
            ..
        } if path == "d.py")),
        "{events:?}"
    );
    insert(&mut ws, 1);
    send();
    let events = hub.wait(Duration::ZERO);
    assert!(
        events.iter().any(|e| matches!(e, Event::Diagnostics {
            path,
            source: DiagnosticsSource::Publish,
            version: Some(_),
            ..
        } if path == "d.py")),
        "{events:?}"
    );
}

/// Server positions are never trusted: a column past the line is clamped (col 999 on a 3-char
/// line), a column inside a surrogate pair moves to its start, a line past the end is dropped.
fn bad_utf16_position_from_server_is_dropped() {
    let text = format!("abc\n\u{1F600}x\n{}", "l\n".repeat(10));
    let p = project(&[("src/m.py", &text)]);
    let mut ws = p.workspace();
    let m = ws.open_file("src/m.py").unwrap().id;
    let hub = ws.hub();
    let mut pump = Pump::start(hub.clone(), "diagnostics.json", &p.root);
    pump.wait_until(
        LONG,
        |e| matches!(e, Event::Diagnostics { path, errors: 1, .. } if path == "src/m.py"),
    );
    let (stored, _) = ws.diagnostics(Some("src/m.py"), Severity::Hint).unwrap();
    assert_eq!(stored.len(), 3);
    let past = stored
        .iter()
        .find(|d| d.message == "past the end of the line")
        .unwrap();
    assert_eq!(
        (past.start, past.end),
        (Pos { line: 0, col: 3 }, Pos { line: 0, col: 3 })
    );
    drop(pump);

    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    let range = |l1: u64, c1: u64, l2: u64, c2: u64, message: &str| json!({"range": {"start": {"line": l1, "character": c1}, "end": {"line": l2, "character": c2}}, "severity": 1, "message": message});
    hub.feed(
        client,
        Stream::Stdout,
        &publish(
            &p.uri("src/m.py"),
            json!([
                range(1, 1, 1, 3, "inside the pair"),
                range(999, 0, 999, 1, "no such line"),
                range(5, 0, 400, 7, "ends past the text"),
                range(0, 4_000_000_000, 0, 4_000_000_001, "huge column"),
            ]),
        ),
    )
    .unwrap();
    let (stored, _) = ws.diagnostics(Some("src/m.py"), Severity::Hint).unwrap();
    let get = |m: &str| stored.iter().find(|d| d.message == m);
    assert!(
        get("no such line").is_none(),
        "a line past the end is dropped"
    );
    let pair = get("inside the pair").unwrap();
    assert_eq!(
        (pair.start, pair.end),
        (Pos { line: 1, col: 0 }, Pos { line: 1, col: 3 })
    );
    let ends = get("ends past the text").unwrap();
    assert_eq!(
        (ends.start, ends.end),
        (Pos { line: 5, col: 0 }, Pos { line: 12, col: 0 })
    );
    let huge = get("huge column").unwrap();
    assert_eq!(
        (huge.start, huge.end),
        (Pos { line: 0, col: 3 }, Pos { line: 0, col: 3 })
    );
    // Every stored position is one the buffer accepts.
    for d in &stored {
        for at in [d.start, d.end] {
            let line = ws.text(m, at.line, 1).unwrap();
            assert!(
                at.col as usize <= line.first().map_or(0, |l| l.encode_utf16().count()),
                "{d:?}"
            );
        }
    }
}

/// Text from a server is cut: diagnostic messages at 4 KiB, log lines at 4 KiB, a request's
/// error message at 1 KiB, progress titles at 256 bytes; always at a character boundary.
fn server_message_text_is_capped() {
    let p = project(&[("c.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("c.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    let long = "\u{e9}".repeat(10_000);
    let mut d = diagnostic(0, 1, &long);
    d["source"] = json!(long);
    d["code"] = json!(long);
    hub.feed(client, Stream::Stdout, &publish(&p.uri("c.py"), json!([d])))
        .unwrap();
    let (stored, _) = ws.diagnostics(Some("c.py"), Severity::Hint).unwrap();
    assert!(
        stored[0].message.len() <= MAX_DIAGNOSTIC_MESSAGE_BYTES
            && stored[0].message.len() > MAX_DIAGNOSTIC_MESSAGE_BYTES - 2
    );
    assert!(
        stored[0].source.as_ref().unwrap().len() <= 256
            && stored[0].code.as_ref().unwrap().len() <= 256
    );

    let msg = |method: &str| {
        frame(&json!({"jsonrpc": "2.0", "method": method, "params": {"type": 1, "message": long}}))
    };
    hub.feed(client, Stream::Stdout, &msg("window/showMessage"))
        .unwrap();
    hub.feed(client, Stream::Stdout, &msg("window/logMessage"))
        .unwrap();
    let log = hub.log(client).unwrap();
    for line in log.lines() {
        assert!(
            line.len() <= 4096 + 64,
            "a log line of {} bytes",
            line.len()
        );
    }

    let begin = json!({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "p", "value": {"kind": "begin", "title": long}}});
    hub.feed(client, Stream::Stdout, &frame(&begin)).unwrap();
    match hub.state(client).unwrap() {
        ServerState::Indexing { title, .. } => assert!(title.len() <= MAX_TITLE_BYTES),
        other => panic!("{other:?}"),
    }

    let ticket = ws
        .lsp_request(request(b, 0, 0, 0, LspKind::Completion))
        .unwrap();
    let asked = take(&hub, client);
    let id = asked
        .iter()
        .find(|m| m["method"] == "textDocument/completion")
        .unwrap()["id"]
        .clone();
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": long}})),
    )
    .unwrap();
    let events = hub.wait(Duration::ZERO);
    match results(&events, ticket)[..] {
        [Event::Failed { reason, .. }] => assert!(
            reason.len() <= 1100 && reason.contains('\u{e9}'),
            "{} bytes",
            reason.len()
        ),
        ref other => panic!("{other:?}"),
    }
}

/// A server that never answers `initialize` is stopped after `INITIALIZE_TIMEOUT_MS`.
fn initialize_times_out() {
    let hub = Arc::new(LspHub::new());
    let clock = Arc::new(ManualClock::default());
    hub.set_clock(clock.clone());
    let client = hub
        .start(pump::spec("slow", ROOT, launch()), Link::Outbox)
        .unwrap();
    outbox(&hub, client);
    clock.advance(Duration::from_millis(INITIALIZE_TIMEOUT_MS - 1));
    hub.wait(Duration::ZERO);
    assert_eq!(hub.state(client).unwrap(), ServerState::Starting);
    clock.advance(Duration::from_millis(1));
    let events = hub.wait(Duration::ZERO);
    assert!(
        matches!(stopped(&hub, client), Some(StopReason::InitializeFailed(_))),
        "{:?}",
        hub.state(client)
    );
    assert!(events.iter().any(|e| matches!(
        e,
        Event::State {
            state: ServerState::Stopped { .. },
            ..
        }
    )));
}

/// Completion gives up after `COMPLETION_TIMEOUT_MS`, other requests after
/// `REQUEST_TIMEOUT_MS`: a `Failed` event and a `$/cancelRequest`; a late answer is dropped. A
/// stop fails what is in flight.
fn requests_time_out() {
    let p = project(&[("r.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("r.py").unwrap().id;
    let clock = Arc::new(ManualClock::default());
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), Some(clock.clone()));
    let completion = ws
        .lsp_request(request(b, 0, 0, 0, LspKind::Completion))
        .unwrap();
    let hover = ws.lsp_request(request(b, 0, 0, 0, LspKind::Hover)).unwrap();
    let asked = take(&hub, client);
    assert_eq!(
        methods(&asked),
        ["textDocument/completion", "textDocument/hover"]
    );
    clock.advance(Duration::from_millis(COMPLETION_TIMEOUT_MS - 1));
    assert!(
        hub.wait(Duration::ZERO)
            .iter()
            .all(|e| !matches!(e, Event::Failed { .. }))
    );
    clock.advance(Duration::from_millis(1));
    let events = hub.wait(Duration::ZERO);
    assert!(
        matches!(results(&events, completion)[..], [Event::Failed { .. }]),
        "{events:?}"
    );
    assert!(results(&events, hover).is_empty());
    let cancel = outbox(&hub, client);
    assert_eq!(methods(&cancel), ["$/cancelRequest"]);
    assert_eq!(cancel[0]["params"]["id"], asked[0]["id"]);
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": asked[0]["id"], "result": []})),
    )
    .unwrap();
    assert!(
        results(&hub.wait(Duration::ZERO), completion).is_empty(),
        "a late answer is dropped"
    );
    clock.advance(Duration::from_millis(
        REQUEST_TIMEOUT_MS - COMPLETION_TIMEOUT_MS,
    ));
    assert!(matches!(
        results(&hub.wait(Duration::ZERO), hover)[..],
        [Event::Failed { .. }]
    ));
    let last = ws.lsp_request(request(b, 0, 0, 0, LspKind::Hover)).unwrap();
    hub.stop(client).unwrap();
    assert!(
        matches!(
            results(&hub.wait(Duration::ZERO), last)[..],
            [Event::Failed { .. }]
        ),
        "a stop fails requests in flight"
    );
}

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<usize>>>);

impl Transport for Recorder {
    fn send(&mut self, frame: Vec<u8>) -> Result<(), Error> {
        self.0.lock().unwrap().push(frame.len());
        Ok(())
    }
    fn close(&mut self) {}
    fn relaunch(&mut self, _: &Launch) -> Result<(), Error> {
        Ok(())
    }
}

/// A document whose text would not fit in one message is not opened on the server (and
/// requests on it answer `noServer`); a transport is never handed more than `MAX_SEND_BYTES`.
fn oversized_document_is_not_sent() {
    let big = "\u{1}".repeat(3 << 20);
    let p = project(&[("big.py", &big), ("small.py", "x\n")]);
    let mut ws = p.workspace();
    let big = ws.open_file("big.py").unwrap().id;
    ws.open_file("small.py").unwrap();
    let hub = ws.hub();
    let sizes = Recorder::default();
    let client = hub
        .start(
            pump::spec("t", &format!("file://{}", p.root.display()), launch()),
            Link::Transport(Box::new(sizes.clone())),
        )
        .unwrap();
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": 1, "result": {"capabilities": sync_caps(false)}})),
    )
    .unwrap();
    hub.wait(Duration::ZERO);
    assert_eq!(hub.state(client).unwrap(), ServerState::Ready);
    let sent = sizes.0.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        3,
        "initialize, initialized, the small file's didOpen: {sent:?}"
    );
    assert!(sent.iter().all(|n| *n <= MAX_SEND_BYTES));
    let refused = ws
        .lsp_request(request(big, 0, 0, 0, LspKind::Completion))
        .unwrap_err();
    assert_eq!(refused.code(), Code::NoServer);
    // The reason says which case it is (2a N1): size here, not the path.
    let reason = refused.to_string();
    assert!(
        reason.contains("too large") && !reason.contains("path"),
        "{reason}"
    );
    // An edit to the small file sends one message; the big one is not serialised again.
    let small = ws.info(big).unwrap().id + 1;
    let at = Pos { line: 0, col: 0 };
    ws.edit(
        small,
        0,
        vec![TextEdit {
            start: at,
            end: at,
            text: "y".into(),
        }],
        Origin::User,
    )
    .unwrap();
    hub.wait(Duration::ZERO);
    assert_eq!(sizes.0.lock().unwrap().len(), 4);
}

/// Task 2a: the client reads every URI through the project's `PathMap`: a publish under the
/// mirror's other root (its `pwd -P`) lands on the project path, one for the mirror's sibling
/// folder or with a hidden `..` is dropped, and `rootUri` is the first root.
fn publish_maps_through_the_path_map() {
    let hub = Arc::new(LspHub::new());
    let mut spec = pump::spec("fake", ROOT, launch());
    spec.paths = PathMap::new(
        PathBuf::from("/Users/me/demo"),
        vec!["/work/demo".into(), "/private/work/demo".into()],
    )
    .unwrap();
    let client = hub.start(spec, Link::Outbox).unwrap();
    let sent = outbox(&hub, client);
    assert_eq!(sent[0]["params"]["rootUri"], "file:///work/demo");
    hub.wait(Duration::ZERO);
    ready(&hub, client);
    hub.feed(
        client,
        Stream::Stdout,
        &publish(
            "file:///private/work/demo/src/a%20b.py",
            json!([diagnostic(0, 1, "e")]),
        ),
    )
    .unwrap();
    assert_eq!(
        hub.diagnostics(Some("src/a b.py"), Severity::Error).0.len(),
        1
    );
    for uri in [
        "file:///work/demo2/x.py",
        "file:///work/demo/%2e%2e/demo2/x.py",
        "file://mac/work/demo/x.py",
        "file:///work/demo/x.py?y",
    ] {
        hub.feed(
            client,
            Stream::Stdout,
            &publish(uri, json!([diagnostic(0, 1, "e")])),
        )
        .unwrap();
    }
    let (all, _) = hub.diagnostics(None, Severity::Hint);
    assert!(all.iter().all(|d| d.path == "src/a b.py"), "{all:?}");
}

// ---- 1b fix round 1 ----

/// I2: while a server's message is being parsed, an edit, a diagnostics read and a request made
/// straight to the hub (with no workspace lock around it) all finish without waiting for it.
fn server_parse_never_blocks_edits_or_reads() {
    let p = project(&[("w.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("w.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    hub.feed(
        client,
        Stream::Stdout,
        &publish(&p.uri("w.py"), json!([diagnostic(0, 1, "e")])),
    )
    .unwrap();
    let hold = hub.__hold_next_parse();
    let feeder = {
        let hub = hub.clone();
        let bytes = publish(&p.uri("w.py"), json!([diagnostic(0, 2, "w")]));
        std::thread::spawn(move || hub.feed(client, Stream::Stdout, &bytes).unwrap())
    };
    assert!(hold.wait_holding(LONG), "the parse never started");
    // A watchdog lets a blocked test end (and fail) instead of hanging.
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = {
        let (hold, done) = (hold.clone(), done.clone());
        std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(3);
            while Instant::now() < end && !done.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            hold.release();
        })
    };
    let started = Instant::now();
    let at = Pos { line: 0, col: 0 };
    ws.edit(
        b,
        0,
        vec![TextEdit {
            start: at,
            end: at,
            text: "y".into(),
        }],
        Origin::User,
    )
    .unwrap();
    let edit = started.elapsed();
    let (read, _) = ws.diagnostics(Some("w.py"), Severity::Hint).unwrap();
    let diagnostics = started.elapsed();
    let ticket = hub.request(&request(b, 1, 0, 1, LspKind::Completion));
    let asked = started.elapsed();
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    watchdog.join().unwrap();
    feeder.join().unwrap();
    assert!(
        edit < Duration::from_millis(500),
        "the edit waited {edit:?}"
    );
    assert!(
        diagnostics < Duration::from_millis(500),
        "the diagnostics read waited {diagnostics:?}"
    );
    assert!(
        asked < Duration::from_millis(500),
        "the request waited {asked:?}"
    );
    assert_eq!(read.len(), 1);
    ticket.unwrap();
    // The held message was handled after all, in order.
    let (now, _) = ws.diagnostics(Some("w.py"), Severity::Hint).unwrap();
    assert_eq!(now[0].message, "w");
    // The hub checks the revision and positions itself.
    assert!(matches!(
        hub.request(&request(b, 0, 0, 0, LspKind::Completion)),
        Err(Error::Stale { .. })
    ));
    assert_eq!(
        hub.request(&request(b, 1, 0, 9, LspKind::Completion))
            .unwrap_err()
            .code(),
        Code::OutOfRange
    );
    assert_eq!(
        hub.request(&request(b, 1, 5, 0, LspKind::Completion))
            .unwrap_err()
            .code(),
        Code::OutOfRange
    );
    let backwards = LspKind::CodeActions {
        end: Pos { line: 0, col: 0 },
        only: Vec::new(),
    };
    assert_eq!(
        hub.request(&request(b, 1, 0, 1, backwards))
            .unwrap_err()
            .code(),
        Code::BadEdit
    );
}

/// m2: a lone `\r` is a line break to a server but not to the buffer. The buffer writes it in
/// its own line ending when it loads the file, so the server gets exactly the buffer's lines and
/// ranges stay right (the hub's own guard against a lone `\r` is the unit test
/// `lsp::tests::lone_cr_text_is_not_opened`).
fn lone_cr_document_is_not_sent() {
    let p = project(&[("cr.py", "a\rb\n")]);
    let mut ws = p.workspace();
    let cr = ws.open_file("cr.py").unwrap().id;
    let (hub, client, opened) = start_on(&ws, &p.root, sync_caps(false), None);
    let text = opened[1]["params"]["textDocument"]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !text.contains('\r'),
        "a lone CR reached the server: {text:?}"
    );
    assert_eq!(text, whole(&ws, cr) + "");
    let mut mirror = text;
    let at = Pos { line: 1, col: 1 };
    ws.edit(
        cr,
        0,
        vec![TextEdit {
            start: at,
            end: at,
            text: "c\rd".into(),
        }],
        Origin::User,
    )
    .unwrap();
    let sent = take(&hub, client);
    apply_changes(&mut mirror, &sent[0]["params"]["contentChanges"]);
    assert!(!mirror.contains('\r'));
    assert_eq!(mirror, whole(&ws, cr));
}

/// m3: more requests in flight than `MAX_PENDING` are the host's doing: refused with `Limit`,
/// and the client keeps running.
fn too_many_requests_are_refused_not_fatal() {
    let p = project(&[("m.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("m.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    for _ in 0..senko_code_engine::lsp::MAX_PENDING {
        hub.request(&request(b, 0, 0, 0, LspKind::Completion))
            .unwrap();
    }
    let over = hub
        .request(&request(b, 0, 0, 0, LspKind::Completion))
        .unwrap_err();
    assert_eq!(over.code(), Code::Limit);
    assert_eq!(hub.state(client).unwrap(), ServerState::Ready);
}

/// m5: the whole text goes to a server that takes only whole texts, for a revision inserting
/// more than `MAX_INCREMENTAL_BYTES`, and when more than `MAX_PENDING_STEPS` revisions wait.
fn whole_text_fallbacks() {
    use senko_code_engine::lsp::{MAX_INCREMENTAL_BYTES, MAX_PENDING_STEPS};
    let whole_text = |sent: &[Value], ws: &Workspace, b: u64| {
        assert_eq!(methods(sent), ["textDocument/didChange"]);
        let changes = sent[0]["params"]["contentChanges"].as_array().unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert!(changes[0].get("range").is_none(), "a range was sent");
        assert_eq!(changes[0]["text"], whole(ws, b));
    };
    let at = Pos { line: 0, col: 0 };
    let insert = |ws: &mut Workspace, b: u64, text: String| {
        let r = ws.info(b).unwrap().revision;
        ws.edit(
            b,
            r,
            vec![TextEdit {
                start: at,
                end: at,
                text,
            }],
            Origin::User,
        )
        .unwrap();
    };

    // A server that takes whole texts only.
    let p = project(&[("f.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("f.py").unwrap().id;
    let caps = json!({"textDocumentSync": {"openClose": true, "change": 1}});
    let (hub, client, _) = start_on(&ws, &p.root, caps, None);
    insert(&mut ws, b, "y".into());
    whole_text(&take(&hub, client), &ws, b);

    // An incremental server.
    let p = project(&[("i.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("i.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, sync_caps(false), None);
    insert(&mut ws, b, "z\n".repeat(MAX_INCREMENTAL_BYTES / 2 + 1));
    whole_text(&take(&hub, client), &ws, b);
    for _ in 0..=MAX_PENDING_STEPS {
        insert(&mut ws, b, "q".into());
    }
    whole_text(&take(&hub, client), &ws, b);
    // And back to ranges for a small edit.
    insert(&mut ws, b, "r".into());
    let sent = take(&hub, client);
    assert!(
        sent[0]["params"]["contentChanges"][0]
            .get("range")
            .is_some()
    );
}

// ---- Task 5a: completion, resolve, hover and signature help as the host gets them ----

/// The shaped answer of `ticket` from the scripted server.
fn answered(pump: &mut Pump, ticket: u64) -> Value {
    let events = pump.wait_until(LONG, |e| {
        !results(std::slice::from_ref(e), ticket).is_empty()
    });
    match results(&events, ticket)[..] {
        [Event::Result { result, .. }] => result.clone(),
        ref other => panic!("{other:?}"),
    }
}

/// A workspace with `a.py` and the scripted `completion-shapes.json` server, ready and told of
/// the file.
fn shapes_server(text: &str) -> (Project, Workspace, u64, Pump) {
    let p = project(&[("a.py", text)]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let mut pump = Pump::start(ws.hub(), "completion-shapes.json", &p.root);
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    pump.record_until(LONG, |r| {
        r.iter()
            .any(|m| m["message"]["method"] == "textDocument/didOpen")
    });
    (p, ws, a, pump)
}

/// Asks `kind` of a ready outbox client and answers it with `result` as the server; the shaped
/// answer, or the reason it failed.
fn answer_directly(
    ws: &mut Workspace,
    hub: &LspHub,
    client: ClientId,
    buffer: u64,
    kind: LspKind,
    result: Value,
) -> Result<Value, String> {
    answer_at(ws, hub, client, buffer, (0, 0), kind, result)
}

/// `answer_directly` for a request at `at` (line, column) of the buffer's current revision.
fn answer_at(
    ws: &mut Workspace,
    hub: &LspHub,
    client: ClientId,
    buffer: u64,
    at: (u32, u32),
    kind: LspKind,
    result: Value,
) -> Result<Value, String> {
    let revision = ws.info(buffer).unwrap().revision;
    let ticket = ws
        .lsp_request(request(buffer, revision, at.0, at.1, kind))
        .unwrap();
    let asked = take(hub, client);
    let id = asked
        .iter()
        .rev()
        .find(|m| m.get("id").is_some() && m["method"].is_string())
        .unwrap()["id"]
        .clone();
    feed_all(
        hub,
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": id, "result": result})),
    );
    let events = hub.wait(Duration::ZERO);
    match results(&events, ticket)[..] {
        [Event::Result { result, .. }] => Ok(result.clone()),
        [Event::Failed { reason, .. }] => Err(reason.clone()),
        ref other => panic!("{other:?}"),
    }
}

fn all_caps() -> Value {
    json!({
        "textDocumentSync": {"openClose": true, "change": 2},
        "completionProvider": {"resolveProvider": true}, "hoverProvider": true,
        "signatureHelpProvider": {}
    })
}

fn lsp_range(a: (u32, u32), b: (u32, u32)) -> Value {
    json!({"start": {"line": a.0, "character": a.1}, "end": {"line": b.0, "character": b.1}})
}

/// Completion items reach the host as Task 5a's shape only: label, kind (1-25), detail,
/// documentation as plain text, sort and filter text, the text to insert with snippet syntax
/// stripped (first placeholder selected), the edit's range clamped into the text, auto-import
/// edits for this file clamped and those for other files dropped, and a handle. The item's
/// command and data never cross; a resolve by handle sends the server its own item back, and
/// its answer is shaped the same way.
fn completion_items_are_normalized() {
    let (_p, mut ws, a, mut pump) = shapes_server("fo\nline two\n");
    let ticket = ws
        .lsp_request(request(a, 0, 0, 2, LspKind::Completion))
        .unwrap();
    let mut result = answered(&mut pump, ticket);
    let text = result.to_string();
    assert!(
        !text.contains("/Users/me") && !text.contains("server.doThing") && !text.contains("evil"),
        "{text}"
    );
    let items = result["items"].as_array_mut().unwrap();
    let mut handles = Vec::new();
    for item in items.iter_mut() {
        let handle = item.as_object_mut().unwrap().remove("resolve").unwrap();
        assert_eq!(handle.as_str().unwrap().len(), 32);
        handles.push(handle.as_str().unwrap().to_string());
    }
    assert_eq!(
        result,
        json!({"incomplete": true, "items": [
            {"label": "for", "kind": 15, "detail": "for loop", "sortText": "0001", "filterText": "for",
                "insert": "for item in items {\n\tbody \n}", "snippet": true, "select": [4, 8],
                "range": lsp_range((0, 0), (0, 2))},
            {"label": "import_me", "kind": 3, "insert": "import_me", "snippet": false,
                "additional": [
                    {"range": lsp_range((0, 0), (0, 0)), "newText": "import x\n"},
                    {"range": lsp_range((2, 0), (2, 0)), "newText": "far"},
                ]},
            {"label": "plain", "documentation": "Plain **docs**", "insert": "plain${1:x}",
                "snippet": false},
            {"label": "escaped", "insert": "a$b}c\\d file  e", "snippet": true, "select": [14, 14]},
            {"label": "long", "detail": "long one", "insert": "long", "snippet": false},
        ]})
    );

    // Resolve by handle: the server gets its own item (data, command and all) back.
    let ticket = ws
        .lsp_request(request(
            a,
            0,
            0,
            2,
            LspKind::CompletionResolve {
                handle: handles[0].clone(),
            },
        ))
        .unwrap();
    let mut resolved = answered(&mut pump, ticket);
    let asked = pump
        .sent()
        .into_iter()
        .rev()
        .find(|m| m["method"] == "completionItem/resolve")
        .unwrap();
    assert_eq!(
        asked["params"]["data"],
        json!({"secret": "/Users/me/.ssh/id"})
    );
    assert_eq!(asked["params"]["command"]["command"], "server.doThing");
    assert!(
        resolved
            .as_object_mut()
            .unwrap()
            .remove("resolve")
            .is_some()
    );
    assert_eq!(
        resolved,
        json!({"label": "for", "documentation": "Loops.", "insert": "for", "snippet": false})
    );
    // A made-up handle is refused before anything is sent.
    assert_eq!(
        ws.lsp_request(request(
            a,
            0,
            0,
            2,
            LspKind::CompletionResolve {
                handle: "f".repeat(32)
            }
        ))
        .unwrap_err()
        .code(),
        Code::BadRequest
    );
}

/// Lists are cut at `MAX_RESULT_ITEMS` with `incomplete` kept (3,000 items → 2,000); display
/// text is cut at 1 KiB; an item whose text to insert (or an auto-import edit) is over
/// `MAX_INSERT_BYTES` is dropped, never inserted cut; a list whose items would pass the answer
/// cap is cut there (`incomplete`), never failed.
fn completion_result_is_normalized_and_capped() {
    use senko_code_engine::lsp::results::{MAX_COMPLETION_TEXT_BYTES, MAX_INSERT_BYTES};
    let p = project(&[("c.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("c.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, all_caps(), None);

    let many: Vec<Value> = (0..3000)
        .map(|n| json!({"label": format!("item{n}")}))
        .collect();
    let v = answer_directly(
        &mut ws,
        &hub,
        client,
        b,
        LspKind::Completion,
        json!({"isIncomplete": false, "items": many}),
    )
    .unwrap();
    assert_eq!(
        v["items"].as_array().unwrap().len(),
        senko_code_engine::lsp::MAX_RESULT_ITEMS
    );
    assert_eq!(v["incomplete"], true);
    assert_eq!(v["items"][1999]["label"], "item1999");

    let long = "\u{e9}".repeat(1000);
    let v = answer_directly(
        &mut ws,
        &hub,
        client,
        b,
        LspKind::Completion,
        json!([
            {"label": long, "detail": long, "sortText": long, "filterText": long,
                "documentation": long},
            {"label": "huge", "insertText": "y".repeat(MAX_INSERT_BYTES + 1)},
            {"label": "huge_edit", "additionalTextEdits": [
                {"range": lsp_range((0, 0), (0, 0)), "newText": "z".repeat(MAX_INSERT_BYTES + 1)}]},
            {"label": "ok", "insertText": "y".repeat(MAX_INSERT_BYTES)},
        ]),
    )
    .unwrap();
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{v}");
    // The label is cut for display; with no text of its own the item inserts its whole label.
    assert_eq!(items[0]["insert"], json!(long));
    for key in ["label", "detail", "sortText", "filterText", "documentation"] {
        let s = items[0][key].as_str().unwrap();
        assert!(
            s.len() <= MAX_COMPLETION_TEXT_BYTES && s.len() > MAX_COMPLETION_TEXT_BYTES - 2,
            "{key}: {}",
            s.len()
        );
    }
    assert_eq!(items[1]["insert"].as_str().unwrap().len(), MAX_INSERT_BYTES);
    assert_eq!(v["incomplete"], false);

    // 1,500 items of several KiB each (under the 8 MiB message limit): cut by bytes, not
    // failed.
    let fat: Vec<Value> = (0..1500)
        .map(|n| {
            json!({"label": format!("{n}{}", "x".repeat(1100)), "detail": "d".repeat(1100),
            "insertText": "i".repeat(2500)})
        })
        .collect();
    let v = answer_directly(&mut ws, &hub, client, b, LspKind::Completion, json!(fat)).unwrap();
    let n = v["items"].as_array().unwrap().len();
    assert!(n > 100 && n < 1500, "{n}");
    assert_eq!(v["incomplete"], true);
    assert!(v.to_string().len() <= senko_code_engine::lsp::MAX_RESULT_BYTES);
}

/// Signature help: labels and documentation plain and cut at 1 KiB, at most `MAX_SIGNATURES`
/// with at most `MAX_SIGNATURE_PARAMETERS` parameters each; every parameter as its text with
/// its UTF-16 offsets in the label (a string found in order, an offset pair ordered and
/// clamped into the label, anything else dropped); active indexes outside the lists dropped.
fn signature_help_is_shaped_and_capped() {
    use senko_code_engine::lsp::results::{
        MAX_SIGNATURE_PARAMETERS, MAX_SIGNATURE_TEXT_BYTES, MAX_SIGNATURES,
    };
    let (_p, mut ws, a, mut pump) = shapes_server("f(\n");
    let ticket = ws
        .lsp_request(request(a, 0, 0, 2, LspKind::SignatureHelp))
        .unwrap();
    let result = answered(&mut pump, ticket);
    assert_eq!(
        result,
        json!({"signatures": [
            {"label": "f(a, b)", "documentation": "Calls f.", "parameters": [
                {"label": "a", "start": 2, "end": 3},
                {"label": "b", "start": 5, "end": 6},
                {"label": ", b)", "start": 3, "end": 7},
                {"label": "a, b)", "start": 2, "end": 7},
            ], "activeParameter": 1},
            {"label": "g()", "parameters": []},
        ], "activeSignature": 0, "activeParameter": 1})
    );
    drop(pump);

    let p = project(&[("s.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("s.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, all_caps(), None);
    let params: Vec<String> = (0..100).map(|n| format!("p{n}")).collect();
    let label = format!("f({}) {}", params.join(", "), "z".repeat(3000));
    let signature = json!({"label": label, "documentation": "d".repeat(3000),
        "parameters": params.iter().map(|p| json!({"label": p})).collect::<Vec<_>>()});
    let v = answer_directly(
        &mut ws,
        &hub,
        client,
        b,
        LspKind::SignatureHelp,
        json!({"signatures": vec![signature; 40], "activeSignature": 30, "activeParameter": 2}),
    )
    .unwrap();
    let signatures = v["signatures"].as_array().unwrap();
    assert_eq!(signatures.len(), MAX_SIGNATURES);
    let first = &signatures[0];
    assert_eq!(
        first["label"].as_str().unwrap().len(),
        MAX_SIGNATURE_TEXT_BYTES
    );
    assert_eq!(
        first["documentation"].as_str().unwrap().len(),
        MAX_SIGNATURE_TEXT_BYTES
    );
    let parameters = first["parameters"].as_array().unwrap();
    assert_eq!(parameters.len(), MAX_SIGNATURE_PARAMETERS);
    assert_eq!(
        parameters[10],
        json!({"label": "p10", "start": 42, "end": 45})
    );
    assert!(
        v.get("activeSignature").is_none(),
        "{}",
        v["activeSignature"]
    );
    // 4a/5a review m3: the active signature was cut, so its active parameter is not shown
    // against another signature.
    assert!(v.get("activeParameter").is_none(), "{v}");
    // Final review M4: a text label is the parameter in the parameter list, never a match in the
    // function's name before it.
    let v = answer_directly(
        &mut ws,
        &hub,
        client,
        b,
        LspKind::SignatureHelp,
        json!({"signatures": [{"label": "print_value(value, sep=' ')",
            "parameters": [{"label": "value"}, {"label": "sep=' '"}]}]}),
    )
    .unwrap();
    assert_eq!(
        v["signatures"][0]["parameters"],
        json!([
            {"label": "value", "start": 12, "end": 17},
            {"label": "sep=' '", "start": 19, "end": 26},
        ])
    );
}

/// Hover reaches the host as parts, never as Markdown to trust: plain text parts and code
/// parts, whose language is kept only when it is a short `[A-Za-z0-9_+#.-]` id. A language
/// that tries to leave its fence is dropped; fence characters, links and HTML inside text and
/// code are data. At most `MAX_HOVER_PARTS` parts and `MAX_HOVER_BYTES` of text in all.
fn hover_is_parts_and_never_leaves_a_fence() {
    use senko_code_engine::lsp::results::{MAX_HOVER_BYTES, MAX_HOVER_PARTS};
    let (_p, mut ws, a, mut pump) = shapes_server("fo\n");
    let ticket = ws.lsp_request(request(a, 0, 0, 1, LspKind::Hover)).unwrap();
    let result = answered(&mut pump, ticket);
    assert_eq!(
        result,
        json!({"parts": [
            {"code": "def f(): ...\n```\nbroken"},
            {"code": "fn main() {}", "language": "rust"},
            {"text": "Some **text** with ```inline``` and [a link](https://evil.example)"},
            {"code": "let x = 1", "language": "swift"},
            {"text": "after"},
            {"code": "raw ~~~ code"},
            {"text": "<img src=x onerror=alert(1)>"},
        ], "range": lsp_range((0, 0), (0, 2))})
    );
    drop(pump);

    let p = project(&[("h.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("h.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, all_caps(), None);
    let mut hover = |contents: Value| {
        answer_directly(
            &mut ws,
            &hub,
            client,
            b,
            LspKind::Hover,
            json!({"contents": contents}),
        )
        .unwrap()
    };
    for language in ["", "a b", "x`y", "😀", &"l".repeat(33), "c++\u{202e}"] {
        let v = hover(json!({"language": language, "value": "v"}));
        assert_eq!(v["parts"], json!([{"code": "v"}]), "{language:?}");
    }
    for language in ["c++", "objective-c", "c#", "f.x", "a_b"] {
        let v = hover(json!({"language": language, "value": "v"}));
        assert_eq!(
            v["parts"],
            json!([{"code": "v", "language": language}]),
            "{language}"
        );
    }
    let v = hover(json!({"kind": "plaintext", "value": "```js\nnot code\n```"}));
    assert_eq!(v["parts"], json!([{"text": "```js\nnot code\n```"}]));
    let v = hover(json!({"kind": "markdown", "value": "```\nunclosed"}));
    assert_eq!(v["parts"], json!([{"code": "unclosed"}]));
    // Caps: many parts, much text.
    let parts: Vec<Value> = (0..200)
        .map(|n| json!({"language": "rust", "value": format!("{n}{}", "q".repeat(1000))}))
        .collect();
    let v = hover(json!(parts));
    assert_eq!(v["parts"].as_array().unwrap().len(), MAX_HOVER_PARTS);
    let v = hover(json!("w".repeat(100 << 10)));
    let total: usize = v["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["text"].as_str().or(p["code"].as_str()).unwrap().len())
        .sum();
    assert_eq!(total, MAX_HOVER_BYTES);
}

// ---- Task 4a/5a review fixes ----

/// I1: 2,000 items of unclosed nested placeholders (a 160 KB answer) are shaped in a blink: the
/// parser no longer backtracks level by level, and one step budget is shared by the answer.
/// Past the budget the rest of the list is cut (`incomplete`), never parsed.
fn hostile_snippets_answer_quickly() {
    let p = project(&[("c.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("c.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, all_caps(), None);
    let hostile = "${1:".repeat(20);
    let items: Vec<Value> = (0..2000)
        .map(|n| json!({"label": format!("h{n}"), "insertText": hostile, "insertTextFormat": 2}))
        .collect();
    let started = Instant::now();
    let v = answer_directly(&mut ws, &hub, client, b, LspKind::Completion, json!(items)).unwrap();
    let took = started.elapsed();
    assert!(took < Duration::from_millis(250), "{took:?}");
    let kept = v["items"].as_array().unwrap();
    assert!(!kept.is_empty());
    assert_eq!(kept[0]["insert"], json!(hostile), "kept as written");
    // A heavier answer (each snippet near the 16 KiB insert cap) runs out of the shared budget:
    // the rest is cut, and it still answers quickly.
    let heavy = "${1:".repeat(4000);
    let items: Vec<Value> = (0..400)
        .map(|n| json!({"label": format!("h{n}"), "insertText": heavy, "insertTextFormat": 2}))
        .collect();
    let started = Instant::now();
    let v = answer_directly(&mut ws, &hub, client, b, LspKind::Completion, json!(items)).unwrap();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert_eq!(v["incomplete"], true);
    assert!(v["items"].as_array().unwrap().len() < 400);
}

/// m1: an item's own range is kept only on the request's line around its position; its
/// auto-import edits never cross that range (or each other) and are capped in count.
fn completion_edits_stay_at_the_caret() {
    use senko_code_engine::lsp::results::MAX_ADDITIONAL_EDITS;
    let p = project(&[("c.py", "import a\nfoo.ba\nkeep me\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("c.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, all_caps(), None);
    let mut ask = |items: Value| {
        answer_at(&mut ws, &hub, client, b, (1, 6), LspKind::Completion, items).unwrap()
    };
    let import = json!({"range": lsp_range((0, 8), (0, 8)), "newText": ", b"});
    let v = ask(json!([
        {"label": "ok", "textEdit": {"range": lsp_range((1, 4), (1, 6)), "newText": "bar"},
            "additionalTextEdits": [import]},
        {"label": "far", "textEdit": {"range": lsp_range((2, 0), (2, 7)), "newText": "bar"}},
        {"label": "lines", "textEdit": {"range": lsp_range((0, 0), (1, 6)), "newText": "bar"}},
        {"label": "behind", "textEdit": {"range": lsp_range((1, 0), (1, 3)), "newText": "bar"}},
        {"label": "crossing", "textEdit": {"range": lsp_range((1, 4), (1, 6)), "newText": "bar"},
            "additionalTextEdits": [{"range": lsp_range((1, 0), (1, 5)), "newText": ""}]},
        {"label": "at_caret", "additionalTextEdits": [{"range": lsp_range((1, 2), (2, 1)), "newText": ""}]},
        {"label": "many", "additionalTextEdits": (0..=MAX_ADDITIONAL_EDITS)
            .map(|n| json!({"range": lsp_range((0, 0), (0, 0)), "newText": format!("{n}")}))
            .collect::<Vec<_>>()},
    ]));
    let items = v["items"].as_array().unwrap();
    let labels: Vec<&str> = items.iter().map(|i| i["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["ok", "far", "lines", "behind"], "{v}");
    assert_eq!(items[0]["range"], lsp_range((1, 4), (1, 6)));
    assert_eq!(items[0]["additional"][0]["newText"], ", b");
    for item in &items[1..] {
        assert!(
            item.get("range").is_none(),
            "only insert at the caret: {item}"
        );
        assert_eq!(item["insert"], "bar");
    }
}

/// m2: the answer for a file that closed meanwhile is dropped as stale (nothing to clamp it
/// into), never passed on.
fn answer_for_a_closed_file_is_dropped() {
    let p = project(&[("c.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("c.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, all_caps(), None);
    let ticket = ws.lsp_request(request(b, 0, 0, 0, LspKind::Hover)).unwrap();
    let asked = take(&hub, client);
    let id = asked
        .iter()
        .rev()
        .find(|m| m["method"] == "textDocument/hover")
        .unwrap()["id"]
        .clone();
    ws.close_file(b).unwrap();
    hub.wait(Duration::ZERO);
    feed_all(
        &hub,
        client,
        Stream::Stdout,
        &frame(
            &json!({"jsonrpc": "2.0", "id": id, "result": {"contents": "h",
            "range": lsp_range((90, 0), (99, 9))}}),
        ),
    );
    let events = hub.wait(Duration::ZERO);
    match results(&events, ticket)[..] {
        [Event::Failed { reason, .. }] => assert!(reason.starts_with("stale"), "{reason}"),
        ref other => panic!("{other:?}"),
    }
}

/// m3: after a dropped signature or parameter, the active indexes point at the same entry or
/// are left out, never at another entry.
fn signature_active_indexes_follow_drops() {
    let p = project(&[("c.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("c.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, all_caps(), None);
    let mut ask = |raw: Value| {
        answer_directly(&mut ws, &hub, client, b, LspKind::SignatureHelp, raw).unwrap()
    };
    // Signature 0 has no label (dropped): the active one (1) is now 0, and its active
    // parameter (2) is now 1, since parameter 1 is dropped (a label of 7).
    let v = ask(json!({"signatures": [
        {"parameters": []},
        {"label": "f(a, b, c)", "parameters": [{"label": "a"}, {"label": 7}, {"label": "c"}]},
    ], "activeSignature": 1, "activeParameter": 2}));
    assert_eq!(v["activeSignature"], 0, "{v}");
    assert_eq!(v["activeParameter"], 1, "{v}");
    assert_eq!(v["signatures"][0]["parameters"][1]["label"], "c");
    // An active parameter that was dropped is left out; so is an active signature that was.
    let v = ask(json!({"signatures": [
        {"label": "f(a, b)", "parameters": [{"label": "a"}, {"label": [1]}], "activeParameter": 1},
    ], "activeParameter": 1}));
    assert!(v.get("activeParameter").is_none(), "{v}");
    assert!(v["signatures"][0].get("activeParameter").is_none(), "{v}");
    let v = ask(json!({"signatures": [{"parameters": []}, {"label": "g()"}],
        "activeSignature": 0, "activeParameter": 0}));
    assert!(
        v.get("activeSignature").is_none() && v.get("activeParameter").is_none(),
        "{v}"
    );
}

/// m7: a hover text part keeps its first line's indentation; only blank lines around go.
fn hover_text_keeps_indentation() {
    let p = project(&[("c.py", "x\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("c.py").unwrap().id;
    let (hub, client, _) = start_on(&ws, &p.root, all_caps(), None);
    let v = answer_directly(
        &mut ws,
        &hub,
        client,
        b,
        LspKind::Hover,
        json!({"contents": {"kind": "markdown", "value": "\n\n    indented\n  two\n\n"}}),
    )
    .unwrap();
    assert_eq!(v["parts"][0]["text"], "    indented\n  two", "{v}");
}

// ---- Task 7a: go to definition and find references ----

/// A scripted server (written to `dir`) with `basic.json`'s capabilities answering `on`; the
/// absolute path, for `Pump::start` (an absolute script name is used as it is).
fn script_in(dir: &Path, name: &str, on: Value) -> String {
    let basic: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture("basic.json")).unwrap()).unwrap();
    let path = dir.join(name);
    std::fs::write(
        &path,
        json!({"capabilities": basic["capabilities"], "on": on}).to_string(),
    )
    .unwrap();
    path.display().to_string()
}

fn at_line(line: u32, a: u32, b: u32) -> Value {
    lsp_range((line, a), (line, b))
}

/// A project with `files`, `a.py` open and a scripted server answering `on`, ready and told of
/// `a.py`. The script lives outside the project.
fn located(
    files: &[(&str, &str)],
    on: Value,
) -> (Project, Workspace, u64, Pump, tempfile::TempDir) {
    let p = project(files);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let scripts = tempdir();
    let script = script_in(scripts.path(), "script.json", on);
    let mut pump = Pump::start(ws.hub(), &script, &p.root);
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    pump.record_until(LONG, |r| {
        r.iter()
            .any(|m| m["message"]["method"] == "textDocument/didOpen")
    });
    (p, ws, a, pump, scripts)
}

/// Definition: project files by their project path with the range and a preview line (cut at
/// 200 characters): an open file's from its buffer (unsaved text included), a closed file's
/// read from the project; a file outside the project only as a token and its name, with no
/// preview; a link inside the project that leads out of it, or a path in `.git`, keeps its
/// location but gets no preview (nothing outside is read).
fn definition_maps_to_project_path() {
    let long = format!("    def long_one(): {}", "x".repeat(400));
    let lib = format!("# lib\n{long}\n");
    let (p, mut ws, a, mut pump, _scripts) = located(
        &[
            ("a.py", "import lib\nlib.long_one()\n"),
            ("lib/b.py", &lib),
            (".git/config", "[core]\n"),
        ],
        json!({"textDocument/definition": {"result": [
            {"uri": "{{root}}/lib/b.py", "range": at_line(1, 8, 16)},
            {"targetUri": "{{uri}}", "targetRange": at_line(0, 0, 10),
                "targetSelectionRange": at_line(1, 0, 99)},
            {"uri": "file:///opt/elsewhere/dep.py", "range": at_line(3, 0, 3)},
            {"uri": "{{root}}/out.py", "range": at_line(0, 0, 1)},
            {"uri": "{{root}}/.git/config", "range": at_line(0, 0, 1)},
        ]}}),
    );
    let outside = tempdir();
    std::fs::write(outside.path().join("secret.py"), "TOP SECRET\n").unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.py"), p.root.join("out.py")).unwrap();
    // An unsaved edit: the open file's preview is its buffer, not the disk.
    let revision = ws
        .edit(
            a,
            0,
            vec![TextEdit {
                start: Pos { line: 1, col: 0 },
                end: Pos { line: 1, col: 3 },
                text: "LIB".into(),
            }],
            Origin::User,
        )
        .unwrap();
    pump.wait(Duration::from_millis(50));
    let ticket = ws
        .lsp_request(request(a, revision, 1, 5, LspKind::Definition))
        .unwrap();
    let v = answered(&mut pump, ticket);
    let text = v.to_string();
    assert!(
        !text.contains("TOP SECRET") && !text.contains("/opt/elsewhere") && !text.contains("file:"),
        "{text}"
    );
    assert_eq!(
        (v["truncated"].clone(), v["dropped"].clone()),
        (json!(false), json!(0)),
        "{v}"
    );
    let l = v["locations"].as_array().unwrap();
    assert_eq!(l.len(), 5, "{v}");
    let expected: String = long.trim_start().chars().take(200).collect();
    assert_eq!(
        l[0],
        json!({"path": "lib/b.py", "range": at_line(1, 8, 16), "preview": expected})
    );
    // A link's target selection range, clamped into the open buffer; its preview the buffer's.
    assert_eq!(
        l[1],
        json!({"path": "a.py", "range": at_line(1, 0, 14), "preview": "LIB.long_one()"})
    );
    assert_eq!(l[2]["name"], "dep.py");
    assert_eq!(l[2]["external"].as_str().unwrap().len(), 32);
    assert!(l[2].get("preview").is_none() && l[2].get("path").is_none());
    assert_eq!(l[3], json!({"path": "out.py", "range": at_line(0, 0, 1)}));
    assert_eq!(
        l[4],
        json!({"path": ".git/config", "range": at_line(0, 0, 1)})
    );
}

/// References: at most `MAX_RESULT_ITEMS` locations, with `truncated` saying more were sent.
fn references_are_capped_with_flag() {
    use senko_code_engine::lsp::MAX_RESULT_ITEMS;
    let many: Vec<Value> = (0..MAX_RESULT_ITEMS + 100)
        .map(|n| json!({"uri": "{{uri}}", "range": at_line((n % 2) as u32, 0, 1)}))
        .collect();
    let (_p, mut ws, a, mut pump, _scripts) = located(
        &[("a.py", "first\nsecond\n")],
        json!({"textDocument/references": {"result": many}}),
    );
    let kind = LspKind::References {
        include_declaration: true,
    };
    let ticket = ws.lsp_request(request(a, 0, 0, 0, kind)).unwrap();
    let v = answered(&mut pump, ticket);
    assert_eq!(v["locations"].as_array().unwrap().len(), MAX_RESULT_ITEMS);
    assert_eq!(v["truncated"], true);
    assert_eq!(v["locations"][1]["preview"], "second");
    // Fewer than the cap: not truncated.
    let (_p, mut ws, a, mut pump, _scripts) = located(
        &[("a.py", "first\n")],
        json!({"textDocument/references": {"result": [{"uri": "{{uri}}", "range": at_line(0, 0, 1)}]}}),
    );
    let kind = LspKind::References {
        include_declaration: false,
    };
    let ticket = ws.lsp_request(request(a, 0, 0, 0, kind)).unwrap();
    let v = answered(&mut pump, ticket);
    assert_eq!(
        (
            v["truncated"].clone(),
            v["locations"].as_array().unwrap().len()
        ),
        (json!(false), 1)
    );
}

/// Locations Senko does not follow (another scheme, a host, an escaped slash, `..`, a NUL, no
/// range) are dropped and counted, in the answer and in the hub's log count; the rest stay.
fn refused_locations_are_dropped() {
    let bad = [
        "https://example.com/x.py",
        "file://host/x.py",
        "{{root}}/a%2Fb.py",
        "{{root}}/../escape.py",
        "{{root}}/x%00.py",
        "not a uri",
    ];
    let mut result: Vec<Value> = bad
        .iter()
        .map(|uri| json!({"uri": uri, "range": at_line(0, 0, 1)}))
        .collect();
    result.push(json!({"uri": "{{uri}}"}));
    result.push(json!({"uri": "{{uri}}", "range": at_line(0, 0, 2)}));
    let (_p, mut ws, a, mut pump, _scripts) = located(
        &[("a.py", "ok\n")],
        json!({"textDocument/references": {"result": result}}),
    );
    let before = ws.hub().dropped().1;
    let kind = LspKind::References {
        include_declaration: true,
    };
    let ticket = ws.lsp_request(request(a, 0, 0, 0, kind)).unwrap();
    let v = answered(&mut pump, ticket);
    assert_eq!(v["dropped"], 7, "{v}");
    assert_eq!(
        v["locations"],
        json!([{"path": "a.py", "range": at_line(0, 0, 2), "preview": "ok"}])
    );
    assert_eq!(ws.hub().dropped().1 - before, 7);
}
