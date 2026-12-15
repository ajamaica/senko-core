//! Workspace edits, code actions and formatting applied through the engine (Tasks 8a, 9a).
//!
//! A language server is untrusted: its edits reach the person's files only through a preview
//! handle and then an apply handle, each checked. Its own runner (`harness = false`), like
//! `lsp`: the pump plays the scripts with this binary. One test: `cargo test --profile fast -p
//! senko-code-engine --features test-lsp --test lsp_apply -- <name>`.

#[path = "support/pump.rs"]
mod pump;

use pump::{Pump, frame, unframe};
use senko_code_engine::lsp::apply::{MAX_APPLY_EDITS, MAX_APPLY_FILES};
use senko_code_engine::lsp::{
    ClientId, Event, Launch, Link, LspHub, LspKind, LspRequest, ServerState, Stream,
};
use senko_code_engine::workspace::{Code, Error, Origin, Pos, TextEdit, Workspace};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const LONG: Duration = Duration::from_secs(30);

fn main() {
    if pump::serve_if_fake() {
        return;
    }
    let tests: &[(&str, fn())] = &[
        // Task 8a
        (
            "rename_across_open_and_closed_files",
            rename_across_open_and_closed_files,
        ),
        (
            "stale_workspace_edit_applies_nothing",
            stale_workspace_edit_applies_nothing,
        ),
        (
            "edit_outside_project_applies_nothing",
            edit_outside_project_applies_nothing,
        ),
        ("delete_file_is_refused", delete_file_is_refused),
        (
            "unsolicited_apply_edit_is_refused",
            unsolicited_apply_edit_is_refused,
        ),
        ("batch_limits_hold", batch_limits_hold),
        ("ranges_are_checked_per_file", ranges_are_checked_per_file),
        (
            "creates_and_renames_are_checked",
            creates_and_renames_are_checked,
        ),
        (
            "handles_are_single_use_and_scoped",
            handles_are_single_use_and_scoped,
        ),
        // Fix round 1
        (
            "a_rename_failing_midway_backs_everything_out",
            a_rename_failing_midway_backs_everything_out,
        ),
        (
            "a_busy_autosave_backs_everything_out",
            a_busy_autosave_backs_everything_out,
        ),
        (
            "apply_writes_never_go_through_a_link",
            apply_writes_never_go_through_a_link,
        ),
        (
            "preview_shows_every_change_whole",
            preview_shows_every_change_whole,
        ),
        // Fix round 2
        (
            "a_truncated_preview_is_never_applied",
            a_truncated_preview_is_never_applied,
        ),
        (
            "rollback_reports_a_file_it_cannot_read",
            rollback_reports_a_file_it_cannot_read,
        ),
        (
            "a_panic_in_the_last_step_backs_out",
            a_panic_in_the_last_step_backs_out,
        ),
        // Task 9a
        ("quick_fix_applies_edit", quick_fix_applies_edit),
        (
            "command_action_is_unavailable_and_never_runs",
            command_action_is_unavailable_and_never_runs,
        ),
        (
            "apply_edit_after_window_is_refused",
            apply_edit_after_window_is_refused,
        ),
        ("format_is_one_undo_step", format_is_one_undo_step),
        (
            "organize_imports_uses_source_kind",
            organize_imports_uses_source_kind,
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
    let chosen: Vec<_> = tests
        .iter()
        .filter(|(name, _)| filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str())))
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

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    trash: PathBuf,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Project {
        let dir = tempfile::tempdir().unwrap();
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

    fn workspace(&self) -> Workspace {
        Workspace::open(self.root.clone(), self.trash.clone()).unwrap()
    }

    fn uri(&self, rel: &str) -> String {
        format!("file://{}/{rel}", self.root.display())
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap()
    }

    fn write(&self, rel: &str, text: &str) {
        std::fs::write(self.root.join(rel), text).unwrap();
    }
}

fn outbox(hub: &LspHub, client: ClientId) -> Vec<Value> {
    unframe(&hub.outbox(client, usize::MAX).unwrap())
}

/// What the client sent since the last look, after a `wait`.
fn take(hub: &LspHub, client: ClientId) -> Vec<Value> {
    hub.wait(Duration::ZERO);
    outbox(hub, client)
}

fn caps() -> Value {
    json!({
        "textDocumentSync": {"openClose": true, "change": 2},
        "renameProvider": true,
        "codeActionProvider": {"codeActionKinds": ["quickfix"], "resolveProvider": true},
        "documentFormattingProvider": true,
        "documentRangeFormattingProvider": true,
    })
}

/// A ready outbox client for `ws`'s hub (Python), answered with `caps`.
fn direct(ws: &Workspace, root: &Path, caps: Value) -> (Arc<LspHub>, ClientId) {
    let hub = ws.hub();
    let launch = Launch {
        argv: vec!["server".into()],
        ..Launch::default()
    };
    let client = hub
        .start(
            pump::spec("fake", &format!("file://{}", root.display()), launch),
            Link::Outbox,
        )
        .unwrap();
    let init = outbox(&hub, client);
    hub.feed(
        client,
        Stream::Stdout,
        &frame(&json!({"jsonrpc": "2.0", "id": init[0]["id"], "result": {"capabilities": caps}})),
    )
    .unwrap();
    take(&hub, client);
    (hub, client)
}

fn range(a: (u32, u32), b: (u32, u32)) -> Value {
    json!({"start": {"line": a.0, "character": a.1}, "end": {"line": b.0, "character": b.1}})
}

fn edit(a: (u32, u32), b: (u32, u32), text: &str) -> Value {
    json!({"range": range(a, b), "newText": text})
}

/// Asks `kind` about `buffer` at `at` (its current revision); returns the ticket and the
/// request as the server got it.
fn ask(
    ws: &mut Workspace,
    hub: &LspHub,
    client: ClientId,
    buffer: u64,
    at: (u32, u32),
    kind: LspKind,
) -> (u64, Value) {
    let revision = ws.info(buffer).unwrap().revision;
    let ticket = ws
        .lsp_request(LspRequest {
            buffer,
            revision,
            pos: Pos {
                line: at.0,
                col: at.1,
            },
            kind,
        })
        .unwrap();
    let sent = take(hub, client);
    let request = sent
        .iter()
        .rev()
        .find(|m| m.get("id").is_some() && m["method"].is_string())
        .expect("the request")
        .clone();
    (ticket, request)
}

/// Answers `request` with `result` as the server; the shaped answer of `ticket`.
fn answer(hub: &LspHub, client: ClientId, ticket: u64, request: &Value, result: Value) -> Value {
    let bytes = frame(&json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
    for chunk in bytes.chunks(64 << 10) {
        hub.feed(client, Stream::Stdout, chunk).unwrap();
    }
    for event in hub.wait(Duration::ZERO) {
        match event {
            Event::Result {
                ticket: t, result, ..
            } if t == ticket => return result,
            Event::Failed { ticket: t, reason } if t == ticket => panic!("{reason}"),
            _ => {}
        }
    }
    panic!("no answer for {ticket}");
}

/// Asks `kind` and answers it with `result`: the shaped answer.
fn asked(
    ws: &mut Workspace,
    hub: &LspHub,
    client: ClientId,
    buffer: u64,
    kind: LspKind,
    result: Value,
) -> Value {
    let (ticket, id) = ask(ws, hub, client, buffer, (0, 0), kind);
    answer(hub, client, ticket, &id, result)
}

fn rename() -> LspKind {
    LspKind::Rename {
        new_name: "renamed".into(),
    }
}

fn whole(ws: &Workspace, buffer: u64) -> String {
    ws.text(buffer, 0, u32::MAX).unwrap().join("\n")
}

fn code(e: &Error) -> Code {
    e.code()
}

/// The handle of a held edit, or panics with the answer.
fn handle(v: &Value) -> String {
    v["edit"]
        .as_str()
        .unwrap_or_else(|| panic!("no edit: {v}"))
        .to_string()
}

// ---- Task 8a ----

/// `rename.json`: an open and a closed file change. The preview names both with their counts;
/// apply edits the open buffer (unsaved, one undo step restores it) and rewrites the closed
/// file on disk.
fn rename_across_open_and_closed_files() {
    let p = Project::new(&[("a.py", "old = 1\nprint(old)\n"), ("other.py", "old\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let mut pump = Pump::start(ws.hub(), "rename.json", &p.root);
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    pump.record_until(LONG, |r| {
        r.iter()
            .any(|m| m["message"]["method"] == "textDocument/didOpen")
    });
    let ticket = ws
        .lsp_request(LspRequest {
            buffer: a,
            revision: 0,
            pos: Pos { line: 0, col: 0 },
            kind: rename(),
        })
        .unwrap();
    let events = pump.wait_until(LONG, |e| matches!(e, Event::Result { ticket: t, .. } | Event::Failed { ticket: t, .. } if *t == ticket));
    let Some(Event::Result { result, .. }) = events.last() else {
        panic!("{events:?}");
    };
    let keys: Vec<&String> = result.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["edit"], "only a handle crosses: {result}");
    let preview = ws.preview_lsp_edit(&handle(result)).unwrap();
    assert_eq!(preview["fileCount"], 2, "{preview}");
    assert_eq!(preview["editCount"], 2);
    let files = preview["files"].as_array().unwrap();
    let a_entry = files.iter().find(|f| f["path"] == "a.py").unwrap();
    assert_eq!(a_entry["open"], true);
    assert_eq!(
        a_entry["changes"][0],
        json!({"start": {"line": 0, "col": 0}, "end": {"line": 0, "col": 3}, "old": "old", "new": "renamed"})
    );
    let other = files.iter().find(|f| f["path"] == "other.py").unwrap();
    assert_eq!(
        (other["open"].clone(), other["op"].clone()),
        (json!(false), json!("edit"))
    );
    let applied = ws
        .apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    assert_eq!(applied.len(), 2);
    assert_eq!(whole(&ws, a), "renamed = 1\nprint(old)\n");
    assert_eq!(
        p.read("a.py"),
        "old = 1\nprint(old)\n",
        "the open file stays unsaved"
    );
    assert_eq!(p.read("other.py"), "renamed\n");
    let revision = ws.info(a).unwrap().revision;
    ws.undo(a, revision).unwrap();
    assert_eq!(whole(&ws, a), "old = 1\nprint(old)\n", "one undo step");
}

/// The person types in file 2 after the request: `stale`, and nothing changes, on disk or in
/// memory. Likewise a closed file changed after the server's copy, one changed between the
/// preview and the apply, a buffer edited after the preview, and a file opened after it.
fn stale_workspace_edit_applies_nothing() {
    let p = Project::new(&[("a.py", "aa\n"), ("b.py", "bb\n"), ("c.py", "cc\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let b = ws.open_file("b.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let three = json!({"changes": {
        p.uri("a.py"): [edit((0, 0), (0, 2), "A")],
        p.uri("b.py"): [edit((0, 0), (0, 2), "B")],
        p.uri("c.py"): [edit((0, 0), (0, 2), "C")],
    }});
    let check_unchanged = |ws: &Workspace| {
        assert_eq!(whole(ws, a), "aa\n");
        assert_eq!(p.read("a.py"), "aa\n");
        assert!(whole(ws, b).starts_with('b') || whole(ws, b).starts_with('x'));
    };

    // Typed in b.py after the request.
    let (ticket, id) = ask(&mut ws, &hub, client, a, (0, 0), rename());
    let _typed = ws
        .edit(
            b,
            0,
            vec![TextEdit {
                start: Pos { line: 0, col: 0 },
                end: Pos { line: 0, col: 0 },
                text: "x".into(),
            }],
            Origin::User,
        )
        .unwrap();
    let v = answer(&hub, client, ticket, &id, three.clone());
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::Stale, "{e}");
    assert_eq!(e.detail().unwrap()["paths"], json!(["b.py"]));
    check_unchanged(&ws);
    assert_eq!(p.read("c.py"), "cc\n");

    // A closed file written after the server's copy of the project was made.
    std::thread::sleep(Duration::from_millis(20));
    p.write("c.py", "cz\n");
    let v = asked(&mut ws, &hub, client, a, rename(), three.clone());
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::Stale);
    assert_eq!(e.detail().unwrap()["paths"], json!(["c.py"]));
    assert_eq!(p.read("c.py"), "cz\n");

    // Changed between the preview and the apply (same size, so only the content tells).
    let p = Project::new(&[("a.py", "aa\n"), ("c.py", "cc\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let two = json!({"changes": {
        p.uri("a.py"): [edit((0, 0), (0, 2), "A")],
        p.uri("c.py"): [edit((0, 0), (0, 2), "C")],
    }});
    let v = asked(&mut ws, &hub, client, a, rename(), two.clone());
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    let mtime = std::fs::metadata(p.root.join("c.py"))
        .unwrap()
        .modified()
        .unwrap();
    p.write("c.py", "dd\n");
    std::fs::File::options()
        .write(true)
        .open(p.root.join("c.py"))
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let e = ws
        .apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap_err();
    assert_eq!(code(&e), Code::Stale, "{e}");
    assert_eq!(
        (whole(&ws, a), p.read("c.py")),
        ("aa\n".into(), "dd\n".into())
    );

    // The open buffer edited after the preview: nothing is written, the closed file included.
    let p2 = Project::new(&[("a.py", "aa\n"), ("c.py", "cc\n")]);
    let mut ws = p2.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p2.root, caps());
    let two = json!({"changes": {
        p2.uri("a.py"): [edit((0, 0), (0, 2), "A")],
        p2.uri("c.py"): [edit((0, 0), (0, 2), "C")],
    }});
    let v = asked(&mut ws, &hub, client, a, rename(), two.clone());
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    ws.edit(
        a,
        0,
        vec![TextEdit {
            start: Pos { line: 0, col: 2 },
            end: Pos { line: 0, col: 2 },
            text: "!".into(),
        }],
        Origin::User,
    )
    .unwrap();
    let e = ws
        .apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap_err();
    assert_eq!(code(&e), Code::Stale);
    assert_eq!(
        (whole(&ws, a), p2.read("c.py")),
        ("aa!\n".into(), "cc\n".into())
    );

    // A closed file opened after the preview.
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p2.uri("c.py"): [edit((0, 0), (0, 2), "C")]}}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    let c = ws.open_file("c.py").unwrap().id;
    let e = ws
        .apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap_err();
    assert_eq!(code(&e), Code::Stale);
    assert_eq!(
        (whole(&ws, c), p2.read("c.py")),
        ("cc\n".into(), "cc\n".into())
    );

    // A file opened after the request (the server never had it at this revision).
    let p3 = Project::new(&[("a.py", "aa\n"), ("d.py", "dd\n")]);
    let mut ws = p3.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p3.root, caps());
    let (ticket, id) = ask(&mut ws, &hub, client, a, (0, 0), rename());
    ws.open_file("d.py").unwrap();
    let v = answer(
        &hub,
        client,
        ticket,
        &id,
        json!({"changes": {
        p3.uri("d.py"): [edit((0, 0), (0, 2), "D")]}}),
    );
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::Stale);
    assert_eq!(p3.read("d.py"), "dd\n");
}

/// Any target outside the project, or that Senko would not write, makes the whole edit
/// unavailable (no handle): another machine path, `../` and an encoded `..`, an encoded slash,
/// another host, `.git/config` and a protected git name. A link inside the project that leads
/// out of it is refused at the preview, and nothing outside is touched.
fn edit_outside_project_applies_nothing() {
    let p = Project::new(&[("a.py", "aa\n"), (".git/config", "[core]\n")]);
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("x.py"), "outside\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), p.root.join("link")).unwrap();
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let root = p.root.display().to_string();
    for (uri, why) in [
        (
            format!("file://{}/x.py", outside.path().display()),
            "outsideProject",
        ),
        (format!("file://{root}/../x.py"), "outsideProject"),
        (format!("file://{root}/%2e%2e/x.py"), "outsideProject"),
        (format!("file://{root}/a%2Fb.py"), "outsideProject"),
        (format!("file://host{root}/a.py"), "outsideProject"),
        ("https://example.com/a.py".to_string(), "outsideProject"),
        (format!("file://{root}/.git/config"), "protectedPath"),
        (
            format!("file://{root}/sub/.GIT/hooks/pre-commit"),
            "protectedPath",
        ),
    ] {
        let v = asked(
            &mut ws,
            &hub,
            client,
            a,
            rename(),
            json!({"changes": {
                p.uri("a.py"): [edit((0, 0), (0, 2), "A")],
                uri.clone(): [edit((0, 0), (0, 1), "X")],
            }}),
        );
        assert_eq!(v, json!({"unavailable": why}), "{uri}");
    }
    // In documentChanges too.
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
        {"textDocument": {"uri": format!("file://{root}/.git/config"), "version": null},
            "edits": [edit((0, 0), (0, 1), "X")]}]}),
    );
    assert_eq!(v, json!({"unavailable": "protectedPath"}));
    // A link out of the project: a project path by name, refused where it is resolved.
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
            p.uri("a.py"): [edit((0, 0), (0, 2), "A")],
            p.uri("link/x.py"): [edit((0, 0), (0, 7), "pwned")],
        }}),
    );
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::Escapes, "{e}");
    assert_eq!(
        std::fs::read_to_string(outside.path().join("x.py")).unwrap(),
        "outside\n"
    );
    assert_eq!(
        (whole(&ws, a), p.read(".git/config")),
        ("aa\n".into(), "[core]\n".into())
    );
    // A link at the file itself, leading out: refused, and the link is not replaced.
    std::os::unix::fs::symlink(outside.path().join("x.py"), p.root.join("out.py")).unwrap();
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("out.py"): [edit((0, 0), (0, 7), "pwned")]}}),
    );
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::Escapes, "{e}");
    assert!(
        std::fs::symlink_metadata(p.root.join("out.py"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("x.py")).unwrap(),
        "outside\n"
    );
    // A link inside the project into .git: refused too.
    std::os::unix::fs::symlink(p.root.join(".git"), p.root.join("g")).unwrap();
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("g/config"): [edit((0, 0), (0, 1), "X")]}}),
    );
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::BadPath, "{e}");
    assert_eq!(p.read(".git/config"), "[core]\n");
}

/// A delete is never applied on a server's word: the edit is not offered.
fn delete_file_is_refused() {
    let p = Project::new(&[("a.py", "aa\n"), ("b.py", "bb\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
            {"textDocument": {"uri": p.uri("a.py"), "version": 0}, "edits": [edit((0, 0), (0, 2), "A")]},
            {"kind": "delete", "uri": p.uri("b.py"), "options": {"recursive": true}},
        ]}),
    );
    assert_eq!(v, json!({"unavailable": "deletesFiles"}));
    assert_eq!(
        (whole(&ws, a), p.read("b.py")),
        ("aa\n".into(), "bb\n".into())
    );
}

/// A server's `workspace/applyEdit` out of the blue is answered `applied: false` and changes
/// nothing.
fn unsolicited_apply_edit_is_refused() {
    let p = Project::new(&[("a.py", "aa\n"), ("b.py", "bb\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    hub.feed(
        client,
        Stream::Stdout,
        &frame(
            &json!({"jsonrpc": "2.0", "id": "s1", "method": "workspace/applyEdit",
            "params": {"edit": {"changes": {p.uri("b.py"): [edit((0, 0), (0, 2), "pwned")]}}}}),
        ),
    )
    .unwrap();
    let sent = take(&hub, client);
    let reply = sent.iter().find(|m| m["id"] == "s1").expect("an answer");
    assert_eq!(reply["result"]["applied"], false, "{reply}");
    assert_eq!(
        (whole(&ws, a), p.read("b.py")),
        ("aa\n".into(), "bb\n".into())
    );
}

/// Over `MAX_APPLY_FILES` files or `MAX_APPLY_EDITS` edits: not offered.
fn batch_limits_hold() {
    let p = Project::new(&[("a.py", "aa\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let mut files = serde_json::Map::new();
    for n in 0..=MAX_APPLY_FILES {
        files.insert(
            p.uri(&format!("f{n}.py")),
            json!([edit((0, 0), (0, 0), "x")]),
        );
    }
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": files}),
    );
    assert_eq!(v, json!({"unavailable": "tooLarge"}));
    let many: Vec<Value> = (0..=MAX_APPLY_EDITS as u32)
        .map(|n| edit((n, 0), (n, 0), ""))
        .collect();
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {p.uri("a.py"): many}}),
    );
    assert_eq!(v, json!({"unavailable": "tooLarge"}));
    // Exactly at the edit cap, and past the end of the text: offered, clamped and applied.
    let at_cap: Vec<Value> = (0..MAX_APPLY_EDITS as u32)
        .map(|n| edit((n + 5, 0), (n + 5, 0), ""))
        .collect();
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {p.uri("a.py"): at_cap}}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    assert_eq!(preview["editCount"], MAX_APPLY_EDITS);
    assert_eq!(preview["truncated"], true, "the listing is capped");
    assert_eq!(
        preview["files"][0]["changes"].as_array().unwrap().len(),
        2_000
    );
}

/// Per file: reversed ranges are not offered; overlapping ones fail the preview; a position
/// past the end is clamped to the end; one file under two lists, or two names, is refused.
fn ranges_are_checked_per_file() {
    let p = Project::new(&[("a.py", "abc\ndef\n"), ("b.py", "bb\n")]);
    std::os::unix::fs::symlink(p.root.join("b.py"), p.root.join("alias.py")).unwrap();
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("a.py"): [edit((1, 2), (0, 1), "R")]}}),
    );
    assert_eq!(v, json!({"unavailable": "badEdit"}), "reversed");
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("a.py"): [edit((0, 0), (0, 2), "X"), edit((0, 1), (0, 3), "Y")]}}),
    );
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::BadEdit, "overlapping: {e}");
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
            {"textDocument": {"uri": p.uri("a.py"), "version": null}, "edits": [edit((0, 0), (0, 1), "X")]},
            {"textDocument": {"uri": p.uri("a.py"), "version": null}, "edits": [edit((1, 0), (1, 1), "Y")]},
        ]}),
    );
    assert_eq!(
        v,
        json!({"unavailable": "badEdit"}),
        "two lists for one file"
    );
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("b.py"): [edit((0, 0), (0, 1), "X")], p.uri("alias.py"): [edit((0, 1), (0, 2), "Y")]}}),
    );
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    // Fix round 1 (review m6): a file named through a link is refused (the preview would
    // show the link's name while the write lands on its target).
    assert_eq!(code(&e), Code::LinkInPath, "a name through a link: {e}");
    assert_eq!(p.read("b.py"), "bb\n");
    // Past the end of a line and of the text: clamped (LSP's rule), then applied.
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("a.py"): [edit((0, 99), (0, 120), "!"), edit((9, 9), (12, 0), "~")]}}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    assert_eq!(
        preview["files"][0]["changes"][0]["start"],
        json!({"line": 0, "col": 3})
    );
    ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    assert_eq!(whole(&ws, a), "abc!\ndef\n~");
}

/// Creates and renames: only through the engine's checks. A create onto an existing file and a
/// rename onto one are refused; a rename of a folder is refused; a created file gets its edits;
/// a rename moves an open buffer with it.
fn creates_and_renames_are_checked() {
    let p = Project::new(&[("a.py", "aa\n"), ("b.py", "bb\n"), ("dir/x.py", "x\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let rename_op = |from: &str, to: &str| json!({"kind": "rename", "oldUri": p.uri(from), "newUri": p.uri(to)});
    let create_op = |path: &str| json!({"kind": "create", "uri": p.uri(path)});
    for (changes, want) in [
        (json!([rename_op("a.py", "b.py")]), Code::Exists),
        (json!([create_op("b.py")]), Code::Exists),
        (json!([rename_op("dir", "dir2")]), Code::NotFile),
    ] {
        let v = asked(
            &mut ws,
            &hub,
            client,
            a,
            rename(),
            json!({"documentChanges": changes}),
        );
        let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
        assert_eq!(code(&e), want, "{changes}: {e}");
    }
    assert_eq!(
        (p.read("a.py"), p.read("b.py")),
        ("aa\n".into(), "bb\n".into())
    );
    // A path in two operations, or edited before it exists: not offered.
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
        {"textDocument": {"uri": p.uri("new.py"), "version": null}, "edits": [edit((0, 0), (0, 0), "x")]},
        create_op("new.py")]}),
    );
    assert_eq!(v, json!({"unavailable": "badEdit"}));
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
        create_op("new.py"), rename_op("new.py", "newer.py")]}),
    );
    assert_eq!(v, json!({"unavailable": "badEdit"}));
    // Create with its text, rename an open file (its buffer follows), edit it under its new name.
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
            create_op("pkg/new.py"),
            {"textDocument": {"uri": p.uri("pkg/new.py"), "version": null}, "edits": [edit((0, 0), (0, 0), "made\n")]},
            rename_op("a.py", "c.py"),
            {"textDocument": {"uri": p.uri("c.py"), "version": 0}, "edits": [edit((0, 0), (0, 2), "cc")]},
        ]}),
    );
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::BadPath, "no parent folder pkg: {e}");
    std::fs::create_dir(p.root.join("pkg")).unwrap();
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
            create_op("pkg/new.py"),
            {"textDocument": {"uri": p.uri("pkg/new.py"), "version": null}, "edits": [edit((0, 0), (0, 0), "made\n")]},
            rename_op("a.py", "c.py"),
            {"textDocument": {"uri": p.uri("c.py"), "version": 0}, "edits": [edit((0, 0), (0, 2), "cc")]},
        ]}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    let ops: Vec<(String, String)> = preview["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap().into(),
                f["op"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(
        ops.contains(&("pkg/new.py".into(), "create".into())),
        "{preview}"
    );
    assert!(ops.contains(&("a.py".into(), "rename".into())), "{preview}");
    ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    assert_eq!(p.read("pkg/new.py"), "made\n");
    assert!(!p.root.join("a.py").exists());
    assert_eq!(ws.info(a).unwrap().path, "c.py");
    assert_eq!(whole(&ws, a), "cc\n");
}

/// Handles: a made-up one, a used one (edit or preview), another client's, or one whose client
/// stopped is refused, and nothing changes. There is no apply without a preview handle.
fn handles_are_single_use_and_scoped() {
    let p = Project::new(&[("a.py", "aa\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let one = || json!({"changes": {p.uri("a.py"): [edit((0, 0), (0, 2), "A")]}});
    for made_up in ["", "0123456789abcdef0123456789abcdef", "../a.py"] {
        assert_eq!(
            code(&ws.preview_lsp_edit(made_up).unwrap_err()),
            Code::BadRequest
        );
        assert_eq!(
            code(&ws.apply_lsp_edit(made_up).unwrap_err()),
            Code::BadRequest
        );
    }
    let v = asked(&mut ws, &hub, client, a, rename(), one());
    let edit_handle = handle(&v);
    // An edit handle is not a preview handle.
    assert_eq!(
        code(&ws.apply_lsp_edit(&edit_handle).unwrap_err()),
        Code::BadRequest
    );
    let preview = ws.preview_lsp_edit(&edit_handle).unwrap();
    assert_eq!(
        code(&ws.preview_lsp_edit(&edit_handle).unwrap_err()),
        Code::BadRequest,
        "used"
    );
    let preview_handle = preview["preview"].as_str().unwrap().to_string();
    ws.apply_lsp_edit(&preview_handle).unwrap();
    assert_eq!(whole(&ws, a), "A\n");
    assert_eq!(
        code(&ws.apply_lsp_edit(&preview_handle).unwrap_err()),
        Code::BadRequest,
        "used"
    );
    assert_eq!(whole(&ws, a), "A\n");
    // The client stops: its edits and previews die with it.
    let v = asked(&mut ws, &hub, client, a, rename(), one());
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    let v = asked(&mut ws, &hub, client, a, rename(), one());
    hub.stop(client).unwrap();
    assert_eq!(
        code(&ws.preview_lsp_edit(&handle(&v)).unwrap_err()),
        Code::BadRequest
    );
    assert_eq!(
        code(
            &ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
                .unwrap_err()
        ),
        Code::BadRequest
    );
    assert_eq!(whole(&ws, a), "A\n");
}

// ---- Task 9a ----

/// `code-actions.json`: the quick fix with an edit applies through the preview, as one step.
fn quick_fix_applies_edit() {
    let p = Project::new(&[("a.py", "path.join()\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let mut pump = Pump::start(ws.hub(), "code-actions.json", &p.root);
    pump.wait_for_state(LONG, |s| *s == ServerState::Ready);
    pump.record_until(LONG, |r| {
        r.iter()
            .any(|m| m["message"]["method"] == "textDocument/didOpen")
    });
    let ticket = ws
        .lsp_request(LspRequest {
            buffer: a,
            revision: 0,
            pos: Pos { line: 0, col: 0 },
            kind: LspKind::CodeActions {
                end: Pos { line: 0, col: 4 },
                only: Vec::new(),
            },
        })
        .unwrap();
    let events = pump.wait_until(LONG, |e| matches!(e, Event::Result { ticket: t, .. } | Event::Failed { ticket: t, .. } if *t == ticket));
    let Some(Event::Result { result, .. }) = events.last() else {
        panic!("{events:?}");
    };
    let actions = result.as_array().unwrap();
    assert_eq!(actions[0]["title"], "Insert missing import");
    assert!(actions[0].get("command").is_none() && !result.to_string().contains("fake.applyFix"));
    let preview = ws
        .preview_lsp_edit(actions[0]["edit"].as_str().unwrap())
        .unwrap();
    ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    assert_eq!(whole(&ws, a), "import os\npath.join()\n");
    let revision = ws.info(a).unwrap().revision;
    ws.undo(a, revision).unwrap();
    assert_eq!(whole(&ws, a), "path.join()\n");
    // The command-only action (its server resolves actions): offered for a resolve, and the
    // script's `workspace/executeCommand` rule is never reached.
    assert!(actions[1].get("action").is_some(), "{result}");
    pump.wait(Duration::from_millis(100));
    assert!(
        !pump
            .record()
            .iter()
            .any(|m| m["message"]["method"] == "workspace/executeCommand"),
        "no command ever runs"
    );
}

/// An action that only runs a server command is offered as unavailable (`runsCommand`) and
/// never run: a bare `Command`, one with no resolve, and one whose resolve brings no edit.
/// Nothing ever sends `workspace/executeCommand`. One with an edit and a command applies only
/// the edit (`commandSkipped`).
fn command_action_is_unavailable_and_never_runs() {
    let p = Project::new(&[("a.py", "aa\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let actions = || LspKind::CodeActions {
        end: Pos { line: 0, col: 1 },
        only: Vec::new(),
    };
    let cmd = json!({"title": "Run", "command": "server.fix", "arguments": [p.uri("a.py")]});
    let mut no_resolve = caps();
    no_resolve["codeActionProvider"] = json!(true);
    let (hub, client) = direct(&ws, &p.root, no_resolve);
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        actions(),
        json!([
            cmd,
            {"title": "Fix by command", "kind": "quickfix", "command": cmd},
            {"title": "Both", "kind": "quickfix", "command": cmd,
                "edit": {"changes": {p.uri("a.py"): [edit((0, 0), (0, 0), "#")]}}},
            {"title": "Nothing", "kind": "quickfix"},
        ]),
    );
    assert_eq!(v[0], json!({"title": "Run", "unavailable": "runsCommand"}));
    assert_eq!(
        v[1],
        json!({"title": "Fix by command", "kind": "quickfix", "unavailable": "runsCommand"})
    );
    assert_eq!(v[2]["commandSkipped"], true);
    assert_eq!(v[3]["unavailable"], "noEdit");
    assert!(!v.to_string().contains("server.fix"), "{v}");
    let preview = ws.preview_lsp_edit(v[2]["edit"].as_str().unwrap()).unwrap();
    ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    assert_eq!(whole(&ws, a), "#aa\n");
    hub.stop(client).unwrap();

    // A server that resolves: the action is resolved by handle; a resolve with only a command
    // is unavailable.
    let (hub, client) = direct(&ws, &p.root, caps());
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        actions(),
        json!([
        {"title": "Fix by command", "kind": "quickfix", "command": cmd, "data": {"k": 1}}]),
    );
    let resolve = v[0]["action"].as_str().unwrap().to_string();
    assert!(v[0].get("unavailable").is_none());
    let (ticket, id) = ask(
        &mut ws,
        &hub,
        client,
        a,
        (0, 0),
        LspKind::CodeActionResolve { handle: resolve },
    );
    let r = answer(
        &hub,
        client,
        ticket,
        &id,
        json!({"title": "Fix by command", "command": cmd}),
    );
    assert_eq!(r["unavailable"], "runsCommand", "{r}");
    assert!(r.get("action").is_none());
    let sent = take(&hub, client);
    assert!(
        !sent
            .iter()
            .any(|m| m["method"] == "workspace/executeCommand")
    );
}

/// A server's `workspace/applyEdit` right after the person's code-action tap (a resolve just
/// answered) is refused too: there is no window in which a server edits files.
fn apply_edit_after_window_is_refused() {
    let p = Project::new(&[("a.py", "aa\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        LspKind::CodeActions {
            end: Pos { line: 0, col: 1 },
            only: Vec::new(),
        },
        json!([{"title": "Fix", "kind": "quickfix", "data": 1}]),
    );
    let (ticket, id) = ask(
        &mut ws,
        &hub,
        client,
        a,
        (0, 0),
        LspKind::CodeActionResolve {
            handle: v[0]["action"].as_str().unwrap().into(),
        },
    );
    // The server asks to apply an edit while its resolve is in flight, and again right after.
    let apply = |n: &str| {
        frame(
            &json!({"jsonrpc": "2.0", "id": n, "method": "workspace/applyEdit",
        "params": {"edit": {"changes": {p.uri("a.py"): [edit((0, 0), (0, 2), "pwned")]}}}}),
        )
    };
    hub.feed(client, Stream::Stdout, &apply("s1")).unwrap();
    answer(
        &hub,
        client,
        ticket,
        &id,
        json!({"title": "Fix", "command": {"title": "x", "command": "y"}}),
    );
    hub.feed(client, Stream::Stdout, &apply("s2")).unwrap();
    let sent = take(&hub, client);
    for n in ["s1", "s2"] {
        let reply = sent.iter().find(|m| m["id"] == n).expect("answered");
        assert_eq!(reply["result"]["applied"], false);
    }
    assert_eq!(
        (whole(&ws, a), p.read("a.py")),
        ("aa\n".into(), "aa\n".into())
    );
}

/// Formatting: the host's tab size and spaces go to the server; the edits (the request's own
/// file only) apply as one undo step.
fn format_is_one_undo_step() {
    let p = Project::new(&[("a.py", "def f( ):\n  return 1\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let kind = LspKind::Format {
        tab_size: 2,
        insert_spaces: false,
    };
    let (ticket, sent) = ask(&mut ws, &hub, client, a, (0, 0), kind);
    assert_eq!(
        sent["params"]["options"],
        json!({"tabSize": 2, "insertSpaces": false})
    );
    let r = answer(
        &hub,
        client,
        ticket,
        &sent,
        json!([edit((0, 6), (0, 7), ""), edit((1, 0), (1, 2), "\t")]),
    );
    assert_eq!(
        r.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["edit"],
        "{r}"
    );
    let preview = ws.preview_lsp_edit(r["edit"].as_str().unwrap()).unwrap();
    assert_eq!(
        (preview["fileCount"].clone(), preview["editCount"].clone()),
        (json!(1), json!(2))
    );
    ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    assert_eq!(whole(&ws, a), "def f():\n\treturn 1\n");
    let revision = ws.info(a).unwrap().revision;
    ws.undo(a, revision).unwrap();
    assert_eq!(whole(&ws, a), "def f( ):\n  return 1\n", "one step");
    // The request carried the host's options; a bad tab size is refused before it is sent.
    let (ticket, sent) = ask(
        &mut ws,
        &hub,
        client,
        a,
        (0, 0),
        LspKind::Format {
            tab_size: 8,
            insert_spaces: true,
        },
    );
    assert_eq!(
        sent["params"]["options"],
        json!({"tabSize": 8, "insertSpaces": true})
    );
    let r = answer(&hub, client, ticket, &sent, json!([]));
    assert_eq!(r, Value::Null, "nothing to change");
    let e = ws
        .lsp_request(LspRequest {
            buffer: a,
            revision: ws.info(a).unwrap().revision,
            pos: Pos { line: 0, col: 0 },
            kind: LspKind::Format {
                tab_size: 0,
                insert_spaces: true,
            },
        })
        .unwrap_err();
    assert_eq!(code(&e), Code::BadRequest);
    // One step of its own even when it looks like typing: the person types `x`, the format
    // inserts `;` right after it, the person types `y`; each undo takes one of them back.
    let p = Project::new(&[("b.py", "ab\n")]);
    let mut ws = p.workspace();
    let b = ws.open_file("b.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let typed = |ws: &mut Workspace, col: u32, text: &str| {
        let revision = ws.info(b).unwrap().revision;
        let at = Pos { line: 0, col };
        ws.edit(
            b,
            revision,
            vec![TextEdit {
                start: at,
                end: at,
                text: text.into(),
            }],
            Origin::User,
        )
        .unwrap()
    };
    typed(&mut ws, 2, "x");
    let r = asked(
        &mut ws,
        &hub,
        client,
        b,
        LspKind::Format {
            tab_size: 4,
            insert_spaces: true,
        },
        json!([edit((0, 3), (0, 3), ";")]),
    );
    let preview = ws.preview_lsp_edit(r["edit"].as_str().unwrap()).unwrap();
    ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    let revision = typed(&mut ws, 4, "y");
    assert_eq!(whole(&ws, b), "abx;y\n");
    let revision = ws.undo(b, revision).unwrap();
    assert_eq!(whole(&ws, b), "abx;\n");
    ws.undo(b, revision).unwrap();
    assert_eq!(whole(&ws, b), "abx\n");
}

/// Organize imports: a code-action request for `source.organizeImports` over the whole file;
/// only actions of that kind are kept; a server whose kinds lack it does not get the request.
fn organize_imports_uses_source_kind() {
    let p = Project::new(&[("a.py", "import b\nimport a\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let mut with_kind = caps();
    with_kind["codeActionProvider"]["codeActionKinds"] =
        json!(["quickfix", "source.organizeImports"]);
    let (hub, client) = direct(&ws, &p.root, with_kind);
    let revision = ws.info(a).unwrap().revision;
    let ticket = ws
        .lsp_request(LspRequest {
            buffer: a,
            revision,
            pos: Pos { line: 0, col: 0 },
            kind: LspKind::OrganizeImports,
        })
        .unwrap();
    let sent = take(&hub, client);
    let request = sent
        .iter()
        .find(|m| m["method"] == "textDocument/codeAction")
        .unwrap();
    assert_eq!(
        request["params"]["context"]["only"],
        json!(["source.organizeImports"])
    );
    assert_eq!(
        request["params"]["range"]["end"],
        json!({"line": 2, "character": 0})
    );
    let r = answer(
        &hub,
        client,
        ticket,
        request,
        json!([
            {"title": "Fix all", "kind": "quickfix", "edit": {"changes": {p.uri("a.py"): [edit((0, 0), (0, 0), "x")]}}},
            {"title": "Organize", "kind": "source.organizeImports.ruff", "edit": {"changes": {p.uri("a.py"): [
                edit((0, 7), (0, 8), "a"), edit((1, 7), (1, 8), "b")]}}},
            {"title": "Organizer", "kind": "source.organizeImportsX"},
        ]),
    );
    let r = r.as_array().unwrap();
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0]["title"], "Organize");
    let preview = ws.preview_lsp_edit(r[0]["edit"].as_str().unwrap()).unwrap();
    ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    assert_eq!(whole(&ws, a), "import a\nimport b\n");
    hub.stop(client).unwrap();
    // Kinds listed without it: refused before anything is sent.
    let (hub, client) = direct(&ws, &p.root, caps());
    let e = ws
        .lsp_request(LspRequest {
            buffer: a,
            revision: ws.info(a).unwrap().revision,
            pos: Pos { line: 0, col: 0 },
            kind: LspKind::OrganizeImports,
        })
        .unwrap_err();
    assert_eq!(code(&e), Code::NoServer, "{e}");
    assert!(
        !take(&hub, client)
            .iter()
            .any(|m| m["method"] == "textDocument/codeAction")
    );
}

// ---- Fix round 1 ----

fn on_hook(step: &'static str, mut f: impl FnMut() + 'static) {
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == step {
            f();
        }
    })));
}

fn no_hook() {
    senko_code_engine::hooks::__set_hook(None);
}

/// I1: three renames, the second fails (something appears at its target just then): the
/// first is reversed, the open buffer's edit never lands, the closed file is put back; the
/// answer is the rename's own error. When reversing the first rename fails too, the answer is
/// `applyIncomplete` naming what is left changed, never "applied" or "nothing changed".
fn a_rename_failing_midway_backs_everything_out() {
    for break_backout in [false, true] {
        let p = Project::new(&[
            ("a.py", "aa\n"),
            ("c.py", "cc\n"),
            ("r1.py", "1\n"),
            ("r2.py", "2\n"),
            ("r3.py", "3\n"),
        ]);
        let mut ws = p.workspace();
        let a = ws.open_file("a.py").unwrap().id;
        let (hub, client) = direct(&ws, &p.root, caps());
        let rename_op = |from: &str, to: &str| json!({"kind": "rename", "oldUri": p.uri(from), "newUri": p.uri(to)});
        let v = asked(
            &mut ws,
            &hub,
            client,
            a,
            rename(),
            json!({"documentChanges": [
                {"textDocument": {"uri": p.uri("a.py"), "version": 0}, "edits": [edit((0, 0), (0, 2), "A")]},
                {"textDocument": {"uri": p.uri("c.py"), "version": null}, "edits": [edit((0, 0), (0, 2), "C")]},
                rename_op("r1.py", "s1.py"), rename_op("r2.py", "s2.py"), rename_op("r3.py", "s3.py"),
            ]}),
        );
        let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
        let root = p.root.clone();
        let mut calls = 0;
        on_hook("apply-rename", move || {
            calls += 1;
            if calls == 2 {
                std::fs::write(root.join("s2.py"), "theirs\n").unwrap();
                if break_backout {
                    std::fs::write(root.join("r1.py"), "theirs too\n").unwrap();
                }
            }
        });
        let e = ws.apply_lsp_edit(preview["preview"].as_str().unwrap());
        no_hook();
        let e = e.unwrap_err();
        assert_eq!(
            whole(&ws, a),
            "aa\n",
            "{break_backout}: the buffer's edit backed out"
        );
        assert_eq!(ws.info(a).unwrap().path, "a.py");
        assert_eq!(p.read("c.py"), "cc\n", "the closed file put back");
        assert_eq!(
            (p.read("r2.py"), p.read("r3.py")),
            ("2\n".into(), "3\n".into())
        );
        if break_backout {
            assert_eq!(code(&e), Code::ApplyIncomplete, "{e}");
            assert_eq!(e.detail().unwrap()["paths"], json!(["s1.py"]));
            assert_eq!(p.read("s1.py"), "1\n", "left renamed, and said so");
        } else {
            assert_eq!(code(&e), Code::Exists, "{e}");
            assert_eq!(p.read("r1.py"), "1\n");
            assert!(!p.root.join("s1.py").exists());
        }
    }
}

/// I1: the open file to rename is being saved (an autosave): `busy` before anything changes;
/// the buffer's edit never lands, the closed file is put back.
fn a_busy_autosave_backs_everything_out() {
    let p = Project::new(&[("a.py", "aa\n"), ("c.py", "cc\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
            {"textDocument": {"uri": p.uri("c.py"), "version": null}, "edits": [edit((0, 0), (0, 2), "C")]},
            {"textDocument": {"uri": p.uri("a.py"), "version": 0}, "edits": [edit((0, 0), (0, 2), "A")]},
            {"kind": "rename", "oldUri": p.uri("a.py"), "newUri": p.uri("b.py")},
        ]}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    let save = ws.save_begin(a, false).unwrap();
    let e = ws
        .apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap_err();
    assert_eq!(code(&e), Code::Busy, "{e}");
    assert_eq!(
        (whole(&ws, a), p.read("c.py")),
        ("aa\n".into(), "cc\n".into())
    );
    assert_eq!(ws.info(a).unwrap().path, "a.py");
    assert!(!p.root.join("b.py").exists());
    drop(save);
}

/// I2: a folder swapped for a link (to `.git/hooks`, or out of the project) after the preview
/// and right before the writes: the closed-file write, the create and the rename are refused
/// (`linkInPath`); nothing lands at the link's target and nothing else changes.
fn apply_writes_never_go_through_a_link() {
    for to_git in [true, false] {
        let p = Project::new(&[
            ("a.py", "aa\n"),
            ("src/c.py", "cc\n"),
            ("move.py", "m\n"),
            (".git/hooks/c.py", "cc\n"),
        ]);
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("c.py"), "cc\n").unwrap();
        let target = if to_git {
            p.root.join(".git/hooks")
        } else {
            outside.path().to_path_buf()
        };
        let mut ws = p.workspace();
        let a = ws.open_file("a.py").unwrap().id;
        let (hub, client) = direct(&ws, &p.root, caps());
        for changes in [
            json!({"changes": {p.uri("a.py"): [edit((0, 0), (0, 2), "A")],
                p.uri("src/c.py"): [edit((0, 0), (0, 2), "pwned")]}}),
            json!({"documentChanges": [{"kind": "create", "uri": p.uri("src/new.py")},
                {"textDocument": {"uri": p.uri("src/new.py"), "version": null}, "edits": [edit((0, 0), (0, 0), "pwned")]}]}),
            json!({"documentChanges": [{"kind": "rename", "oldUri": p.uri("move.py"), "newUri": p.uri("src/moved.py")}]}),
        ] {
            let v = asked(&mut ws, &hub, client, a, rename(), changes.clone());
            let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
            let (root, t) = (p.root.clone(), target.clone());
            on_hook("apply-write", move || {
                std::fs::rename(root.join("src"), root.join("src.away")).unwrap();
                std::os::unix::fs::symlink(&t, root.join("src")).unwrap();
            });
            let e = ws.apply_lsp_edit(preview["preview"].as_str().unwrap());
            no_hook();
            let e = e.unwrap_err();
            assert_eq!(code(&e), Code::LinkInPath, "{to_git} {changes}: {e}");
            let mut names: Vec<String> = std::fs::read_dir(&target)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            assert_eq!(names, ["c.py"], "{to_git} {changes}");
            assert_eq!(
                std::fs::read_to_string(target.join("c.py")).unwrap(),
                "cc\n"
            );
            assert_eq!(whole(&ws, a), "aa\n");
            assert_eq!(p.read("move.py"), "m\n");
            // Put the folder back for the next case.
            std::fs::remove_file(p.root.join("src")).unwrap();
            std::fs::rename(p.root.join("src.away"), p.root.join("src")).unwrap();
            assert_eq!(p.read("src/c.py"), "cc\n");
        }
    }
}

/// I3: every listed change carries its whole old and new text (nothing cut); an edit with a
/// change longer than a preview shows whole is refused (`tooLarge`, with its path).
fn preview_shows_every_change_whole() {
    use senko_code_engine::lsp::apply::MAX_PREVIEW_CHANGE_BYTES;
    let p = Project::new(&[("a.py", "aa\n"), ("c.py", "cc\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let long = format!("{}PAYLOAD", "x".repeat(2000));
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("a.py"): [edit((0, 0), (0, 2), &long)]}}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    assert_eq!(preview["files"][0]["changes"][0]["new"], json!(long));
    let huge = "y".repeat(MAX_PREVIEW_CHANGE_BYTES + 1);
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("c.py"): [edit((0, 0), (0, 2), &huge)]}}),
    );
    let e = ws.preview_lsp_edit(&handle(&v)).unwrap_err();
    assert_eq!(code(&e), Code::TooLarge, "{e}");
    assert_eq!(e.detail().unwrap()["paths"], json!(["c.py"]));
    assert_eq!(p.read("c.py"), "cc\n");
}

// ---- Fix round 2 ----

/// A preview that left any change unlisted is never applied (`previewTruncated`, with how many
/// were unlisted), and nothing changes; at the listing cap it applies.
fn a_truncated_preview_is_never_applied() {
    use senko_code_engine::lsp::apply::MAX_PREVIEW_CHANGES;
    let lines = "x\n".repeat(MAX_PREVIEW_CHANGES + 1);
    let p = Project::new(&[("a.py", "aa\n"), ("c.py", &lines)]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let inserts =
        |n: usize| -> Vec<Value> { (0..n as u32).map(|l| edit((l, 0), (l, 0), "y")).collect() };
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("c.py"): inserts(MAX_PREVIEW_CHANGES + 1)}}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    assert_eq!(
        (preview["truncated"].clone(), preview["unlisted"].clone()),
        (json!(true), json!(1))
    );
    assert_eq!(preview["editCount"], MAX_PREVIEW_CHANGES + 1);
    let e = ws
        .apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap_err();
    assert_eq!(code(&e), Code::PreviewTruncated, "{e}");
    assert_eq!(e.detail().unwrap()["unlisted"], 1);
    assert_eq!(p.read("c.py"), lines, "nothing changed");
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"changes": {
        p.uri("c.py"): inserts(MAX_PREVIEW_CHANGES)}}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    assert_eq!(
        (preview["truncated"].clone(), preview["unlisted"].clone()),
        (json!(false), json!(0))
    );
    assert_eq!(
        preview["files"][0]["changes"].as_array().unwrap().len(),
        MAX_PREVIEW_CHANGES
    );
    ws.apply_lsp_edit(preview["preview"].as_str().unwrap())
        .unwrap();
    assert!(p.read("c.py").starts_with("yx\nyx\n"));
}

/// Review N1: a written file the rollback cannot read (gone, here) is named in
/// `applyIncomplete`, never left out of the answer.
fn rollback_reports_a_file_it_cannot_read() {
    let p = Project::new(&[
        ("a.py", "aa\n"),
        ("c.py", "cc\n"),
        ("r1.py", "1\n"),
        ("r2.py", "2\n"),
    ]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let rename_op = |from: &str, to: &str| json!({"kind": "rename", "oldUri": p.uri(from), "newUri": p.uri(to)});
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
            {"textDocument": {"uri": p.uri("c.py"), "version": null}, "edits": [edit((0, 0), (0, 2), "C")]},
            rename_op("r1.py", "s1.py"), rename_op("r2.py", "s2.py"),
        ]}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    let root = p.root.clone();
    let mut calls = 0;
    on_hook("apply-rename", move || {
        calls += 1;
        if calls == 2 {
            std::fs::write(root.join("s2.py"), "theirs\n").unwrap();
            std::fs::remove_file(root.join("c.py")).unwrap();
        }
    });
    let e = ws.apply_lsp_edit(preview["preview"].as_str().unwrap());
    no_hook();
    let e = e.unwrap_err();
    assert_eq!(code(&e), Code::ApplyIncomplete, "{e}");
    assert_eq!(e.detail().unwrap()["paths"], json!(["c.py"]));
    assert_eq!(p.read("r1.py"), "1\n", "the rename reversed");
}

/// A panic in the last step (after a rename, before a buffer edit) backs out the same way:
/// the rename reversed, the closed file put back; the answer is the panic (nothing changed).
fn a_panic_in_the_last_step_backs_out() {
    let p = Project::new(&[("a.py", "aa\n"), ("c.py", "cc\n"), ("r1.py", "1\n")]);
    let mut ws = p.workspace();
    let a = ws.open_file("a.py").unwrap().id;
    let (hub, client) = direct(&ws, &p.root, caps());
    let v = asked(
        &mut ws,
        &hub,
        client,
        a,
        rename(),
        json!({"documentChanges": [
            {"textDocument": {"uri": p.uri("a.py"), "version": 0}, "edits": [edit((0, 0), (0, 2), "A")]},
            {"textDocument": {"uri": p.uri("c.py"), "version": null}, "edits": [edit((0, 0), (0, 2), "C")]},
            {"kind": "rename", "oldUri": p.uri("r1.py"), "newUri": p.uri("s1.py")},
        ]}),
    );
    let preview = ws.preview_lsp_edit(&handle(&v)).unwrap();
    on_hook("apply-edit", || panic!("test: a panic in the last step"));
    let e = ws.apply_lsp_edit(preview["preview"].as_str().unwrap());
    no_hook();
    let e = e.unwrap_err();
    assert_eq!(code(&e), Code::Internal, "{e}");
    assert_eq!(
        (whole(&ws, a), p.read("c.py"), p.read("r1.py")),
        ("aa\n".into(), "cc\n".into(), "1\n".into())
    );
    assert!(!p.root.join("s1.py").exists());
}
