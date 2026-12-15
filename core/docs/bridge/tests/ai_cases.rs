//! Runs Docs' shared AI cases once, in Rust, through `wd_call` (design §7.3 D3): the fixtures' ids,
//! agent read and Markdown export, and the cases of `src/shared/docs/wordcraft/ai/` (edit-cases,
//! command-cases, markdown-import, protection-cases) and `draft/requests.json`.
//!
//! The pins in `wordcraft/ai/` are WordCraft's own answers (the old Swift and Kotlin engine and its
//! expectations went in D4). An edit's or command's error code and Draft's text are behaviour: they
//! must pass as written. The rest (block ids, reads, exports, data) is checked against the pin.
//!
//! Every run is a generic case of `wd_call` steps, written to the `ai` list of
//! `src/shared/docs/senko-core-abi-cases.json` so Swift and Kotlin can replay them (D3b).
//! `SENKO_WRITE_AI_CASES=1 cargo test -p senko-docs-bridge --test ai_cases` regenerates both;
//! review the diff.
#![allow(unsafe_code)]
use std::collections::BTreeMap;
use std::path::PathBuf;

use senko_docs_bridge::*;
use serde_json::{Value, json};

fn shared(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs").join(rel)
}

fn read_json(rel: &str) -> Value {
    serde_json::from_slice(&std::fs::read(shared(rel)).expect(rel)).expect(rel)
}

fn read_text(rel: &str) -> String {
    String::from_utf8(std::fs::read(shared(rel)).expect(rel)).expect(rel)
}

fn writing() -> bool {
    std::env::var_os("SENKO_WRITE_AI_CASES").is_some()
}

struct Out {
    status: u32,
    session: u64,
    revision: u64,
    bytes: Vec<u8>,
}

fn call(action: u32, id: u64, revision: u64, input: &[u8]) -> Out {
    // SAFETY: `input` outlives the call; the buffer is copied before it is released.
    unsafe {
        let r = wd_call(action, id, revision, if input.is_empty() { std::ptr::null() } else { input.as_ptr() }, input.len());
        let bytes = if r.len == 0 { Vec::new() } else { std::slice::from_raw_parts(r.data, r.len).to_vec() };
        if r.buffer != 0 {
            wd_call(WD_RELEASE, r.buffer, 0, std::ptr::null(), 0);
        }
        Out { status: r.status, session: r.session, revision: r.revision, bytes }
    }
}

/// The actions the cases use, by their names in `senko_docs.h`.
const ACTIONS: &[(&str, u32)] = &[
    ("WD_COMMIT_EDIT", WD_COMMIT_EDIT),
    ("WD_CANCEL_EDIT", WD_CANCEL_EDIT),
    ("WD_INSPECT", WD_INSPECT),
    ("WD_READ_BLOCKS", WD_READ_BLOCKS),
    ("WD_OUTLINE", WD_OUTLINE),
    ("WD_AGENT_EDIT", WD_AGENT_EDIT),
    ("WD_PREPARE_AGENT_EDIT", WD_PREPARE_AGENT_EDIT),
    ("WD_MARKDOWN", WD_MARKDOWN),
    ("WD_SET_MARKDOWN", WD_SET_MARKDOWN),
    ("WD_PARSE_MARKDOWN", WD_PARSE_MARKDOWN),
    ("WD_DRAFT_REQUEST", WD_DRAFT_REQUEST),
    ("WD_DRAFT_KEEP", WD_DRAFT_KEEP),
    ("WD_DRAFT_TEXT", WD_DRAFT_TEXT),
    ("WD_HISTORY_MARK", WD_HISTORY_MARK),
    ("WD_HISTORY_SQUASH", WD_HISTORY_SQUASH),
    ("WD_HISTORY_UNMARK", WD_HISTORY_UNMARK),
];

fn action(name: &str) -> u32 {
    ACTIONS.iter().find(|(n, _)| *n == name).unwrap_or_else(|| panic!("unknown action {name}")).1
}

fn step(name: &str, input: impl Into<String>) -> Value {
    json!({"action": name, "input": input.into()})
}

/// One step's answer: the status, and the output (`json`, `text`, or a packet's `meta` with
/// `docx` when the bytes after it are a zip) or the error's `code` (and `ids`).
fn answer(name: &str, out: &Out) -> Value {
    let mut expect = json!({"status": out.status});
    if out.status != WD_OK {
        let error: Value = serde_json::from_slice(&out.bytes).unwrap_or(Value::Null);
        expect["error"] = json!(error["code"].as_str().unwrap_or(""));
        if let Some(message) = error.get("message") {
            expect["message"] = message.clone();
        }
        if let Some(ids) = error.get("ids") {
            expect["ids"] = ids.clone();
        }
        return expect;
    }
    match name {
        "WD_MARKDOWN" => expect["text"] = json!(String::from_utf8(out.bytes.clone()).expect("utf-8")),
        "WD_PREPARE_AGENT_EDIT" => {
            let n = u32::from_le_bytes(out.bytes[..4].try_into().expect("length")) as usize;
            expect["meta"] = serde_json::from_slice(&out.bytes[4..4 + n]).expect("metadata");
            expect["docx"] = json!(out.bytes[4 + n..].starts_with(b"PK"));
        }
        _ if out.bytes.is_empty() => {}
        _ => expect["json"] = serde_json::from_slice(&out.bytes).expect("json"),
    }
    expect
}

/// Runs a generic case: a document (`open` a shared file, else a blank one; then `setup`
/// Markdown through WD_SET_MARKDOWN), then each step at the current revision (or its own
/// `revision`; `session: false` sends id 0), then closes it. `closed: true` closes the document
/// before the steps. The pseudo-action `reopen` saves the document as .docx (WD_SAVE_AS), closes
/// it and opens the saved bytes as a new session (WD_OPEN, name `document.docx`), so later steps
/// read what a saved file gives; it answers `{status}`.
fn run(case: &Value) -> Vec<Value> {
    let opened = match case["open"].as_str() {
        Some(file) => {
            let name = file.rsplit('/').next().expect("name");
            let mut packet = (name.len() as u16).to_le_bytes().to_vec();
            packet.extend(name.as_bytes());
            packet.extend(0u16.to_le_bytes());
            packet.extend(std::fs::read(shared(file)).expect(file));
            call(WD_OPEN, 0, 0, &packet)
        }
        None => call(WD_CREATE, 0, 0, &[]),
    };
    assert_eq!(opened.status, WD_OK, "{}", case["name"]);
    let mut session = opened.session;
    let mut revision = opened.revision;
    if let Some(markdown) = case["setup"].as_str() {
        let set = call(WD_SET_MARKDOWN, session, revision, markdown.as_bytes());
        assert_eq!(set.status, WD_OK, "{}", case["name"]);
        revision = set.revision;
    }
    if case["closed"].as_bool() == Some(true) {
        assert_eq!(call(WD_CLOSE, session, 0, &[]).status, WD_OK);
    }
    let mut answers = Vec::new();
    for s in case["steps"].as_array().expect("steps") {
        let name = s["action"].as_str().expect("action");
        if name == "reopen" {
            let saved = call(WD_SAVE_AS, session, 0, b"docx");
            assert_eq!(saved.status, WD_OK, "{}", case["name"]);
            let n = u32::from_le_bytes(saved.bytes[..4].try_into().expect("length")) as usize;
            assert_eq!(call(WD_CLOSE, session, 0, &[]).status, WD_OK);
            let mut packet = 13u16.to_le_bytes().to_vec();
            packet.extend(b"document.docx");
            packet.extend(0u16.to_le_bytes());
            packet.extend(&saved.bytes[4 + n..]);
            let reopened = call(WD_OPEN, 0, 0, &packet);
            assert_eq!(reopened.status, WD_OK, "{}", case["name"]);
            (session, revision) = (reopened.session, reopened.revision);
            answers.push(json!({"status": reopened.status}));
            continue;
        }
        let sessionless = s["session"].as_bool() == Some(false);
        let at = s["revision"].as_u64().unwrap_or(revision);
        let out = call(action(name), if sessionless { 0 } else { session }, at, s["input"].as_str().unwrap_or("").as_bytes());
        if !sessionless && out.session == session {
            revision = out.revision;
        }
        answers.push(answer(name, &out));
    }
    if case["closed"].as_bool() != Some(true) {
        assert_eq!(call(WD_CLOSE, session, 0, &[]).status, WD_OK);
    }
    answers
}

/// The cases run so far, with their answers, for the ABI file.
#[derive(Default)]
struct Book {
    cases: Vec<Value>,
}

impl Book {
    fn run(&mut self, mut case: Value) -> Vec<Value> {
        let answers = run(&case);
        for (s, a) in case["steps"].as_array_mut().expect("steps").iter_mut().zip(&answers) {
            s["expect"] = a.clone();
        }
        self.cases.push(case);
        answers
    }
}

/// `<!-- b:N-hhhhhh -->` without the hash, so texts with old and new ids compare.
fn without_hashes(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("<!-- b:") {
        out.push_str(&rest[..at + 7]);
        rest = &rest[at + 7..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        out.push_str(&rest[..digits]);
        rest = &rest[digits..];
        if rest.len() >= 7 && rest.starts_with('-') {
            rest = &rest[7..];
        }
    }
    out.push_str(rest);
    out
}

/// A shared document's current ids.
fn ids_of(book: &mut Book, file: &str) -> Vec<String> {
    let answers = book.run(json!({"name": format!("ids/{file}"), "open": format!("{file}.docx"), "steps": [step("WD_READ_BLOCKS", "{}")]}));
    answers[0]["json"]["ids"].as_array().expect("ids").iter().map(|i| i.as_str().expect("id").to_string()).collect()
}

/// Writes (SENKO_WRITE_AI_CASES) or checks one regenerated file.
fn pin(rel: &str, content: &str) {
    let path = shared(rel);
    if writing() {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, content).expect("write");
    } else {
        assert_eq!(read_text(rel), content, "{rel} changed; regenerate with SENKO_WRITE_AI_CASES=1 and review");
    }
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("json") + "\n"
}

const FIXTURES: &[&str] = &[
    "01-plain",
    "02-run-props",
    "03-paragraph-props",
    "04-lists",
    "05-tabs-breaks",
    "06-table",
    "07-table-unsupported",
    "08-image",
    "09-word-noise",
    "10-hyperlink",
    "11-comments",
    "12-tracked-changes",
    "13-body-controls",
    "14-unicode",
    "15-extra-parts",
    "16-pages-lists",
    "17-pages-table",
];

/// Ids, the agent's read, the outline and the Markdown export of every fixture.
fn fixtures(book: &mut Book) -> BTreeMap<String, Vec<String>> {
    let mut ids = BTreeMap::new();
    let mut ids_json = serde_json::Map::new();
    for name in FIXTURES {
        let answers = book.run(json!({
            "name": format!("fixture/{name}"),
            "open": format!("fixtures/{name}.docx"),
            "steps": [
                step("WD_READ_BLOCKS", r#"{"format":"markdown"}"#),
                step("WD_READ_BLOCKS", r#"{"format":"json"}"#),
                step("WD_OUTLINE", ""),
                step("WD_MARKDOWN", ""),
            ],
        }));
        let list: Vec<String> = answers[0]["json"]["ids"].as_array().expect("ids").iter().map(|i| i.as_str().expect("id").into()).collect();
        // The same file gives the same ids.
        assert_eq!(ids_of(book, &format!("fixtures/{name}")), list, "{name}: ids are stable");
        ids_json.insert(format!("{name}.docx"), json!(list));
        ids.insert(format!("fixtures/{name}"), list);
        let read = answers[0]["json"]["content"].as_str().expect("read").to_string();
        pin(&format!("wordcraft/ai/read/{name}.md"), &read);
        let export = answers[3]["text"].as_str().expect("export").to_string();
        pin(&format!("wordcraft/ai/export/{name}.md"), &export);
    }
    pin("wordcraft/ai/ids.json", &pretty(&Value::Object(ids_json)));
    ids
}

/// `wordcraft/ai/edit-cases.json`: each case's ops on its fixture. The outcome (the error code and its ids,
/// or success) is behaviour; the read after the edit and the changed ids are the pin.
fn edit_cases(book: &mut Book) {
    let mut regenerated = Vec::new();
    for case in read_json("wordcraft/ai/edit-cases.json").as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let fixture = case["fixture"].as_str().expect("fixture");
        let ops = case["ops"].to_string();
        let answers = book.run(json!({
            "name": format!("edit/{name}"),
            "open": format!("{fixture}.docx"),
            "steps": [step("WD_AGENT_EDIT", ops.clone()), step("WD_READ_BLOCKS", "{}"), step("reopen", ""), step("WD_READ_BLOCKS", "{}")],
        }));
        // Saving and opening the file again reads the same: same ids, same text.
        assert_eq!(answers[3]["json"], answers[1]["json"], "{name}: the saved file reads the same");
        let mut out = case.clone();
        let edited = &answers[0];
        if let Some(want) = case.get("error") {
            assert_eq!(edited["error"], *want, "{name}: the error code is behaviour");
            if let Some(ids) = case.get("ids") {
                // Stale ids stay the ids the case wrote.
                assert_eq!(edited["ids"], *ids, "{name}");
            }
            assert_eq!(answers[1]["status"], json!(WD_OK));
        } else {
            assert_eq!(edited["status"], json!(WD_OK), "{name}: {edited}");
            out["expected"] = answers[1]["json"]["content"].clone();
            if case.get("changed").is_some() {
                out["changed"] = edited["json"]["changed"].clone();
            }
        }
        regenerated.push(out);
    }
    pin("wordcraft/ai/edit-cases.json", &pretty(&Value::Array(regenerated)));
}

/// `wordcraft/ai/protection-cases.json`: hand-written behaviour (fix round 1): tracked changes
/// are protected, links read as Markdown and come back as hyperlinks, escapes round-trip. Each
/// succeeding case also reads the same after a save and reopen.
fn protection_cases(book: &mut Book) {
    let file = read_json("wordcraft/ai/protection-cases.json");
    for case in file["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let fixture = case["fixture"].as_str().expect("fixture");
        let ids = ids_of(book, fixture);
        let mut ops = case["ops"].to_string();
        for (i, id) in ids.iter().enumerate().rev() {
            ops = ops.replace(&format!("\"@{i}\""), &format!("\"{id}\""));
        }
        let answers = book.run(json!({
            "name": format!("protection/{name}"),
            "open": format!("{fixture}.docx"),
            "steps": [step("WD_AGENT_EDIT", ops), step("WD_READ_BLOCKS", "{}"), step("reopen", ""), step("WD_READ_BLOCKS", "{}")],
        }));
        match case.get("error") {
            Some(code) => {
                assert_eq!(answers[0]["error"], *code, "{name}: {}", answers[0]);
                let message = answers[0]["message"].as_str().unwrap_or_default();
                assert!(message.contains(case["message"].as_str().expect("message")), "{name}: {message}");
                assert_eq!(answers[1]["json"]["ids"], json!(ids), "{name}: nothing changed");
            }
            None => {
                assert_eq!(answers[0]["status"], json!(WD_OK), "{name}: {}", answers[0]);
                let read = answers[1]["json"]["content"].as_str().expect("read");
                assert_eq!(without_hashes(read), case["expected"].as_str().expect("expected"), "{name}");
                assert_eq!(answers[3]["json"], answers[1]["json"], "{name}: the saved file reads the same");
                if case["same_id"] == true {
                    assert_eq!(answers[1]["json"]["ids"][0], json!(ids[0]), "{name}: the same text and link give the same block");
                }
            }
        }
    }
    eprintln!("wordcraft/ai/protection-cases.json: {} cases pass", file["cases"].as_array().map_or(0, Vec::len));
}

/// `wordcraft/ai/markdown-import.json` through WD_PARSE_MARKDOWN (no document: the case gives the
/// styles; lists are numbered from 100, as the cases' allocator).
fn markdown_import(book: &mut Book) {
    let mut regenerated = Vec::new();
    for case in read_json("wordcraft/ai/markdown-import.json").as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let mut request = json!({"markdown": case["markdown"]});
        for key in ["styles", "hasTableGrid", "numbering", "mode", "base"] {
            if let Some(v) = case.get(key) {
                request[key] = v.clone();
            }
        }
        let answers = book.run(json!({
            "name": format!("markdown-import/{name}"),
            "steps": [{"action": "WD_PARSE_MARKDOWN", "session": false, "input": request.to_string()}],
        }));
        let key = if case["mode"] == "inlines" { "inlines" } else { "blocks" };
        let got = answers[0]["json"][key].clone();
        assert_eq!(answers[0]["status"], json!(WD_OK), "{name}");
        let mut out = case.clone();
        out["expected"] = got;
        regenerated.push(out);
    }
    pin("wordcraft/ai/markdown-import.json", &pretty(&Value::Array(regenerated)));
}

/// `draft/requests.json`: user-visible text, so every case passes as written.
fn draft(book: &mut Book) {
    let cases = read_json("draft/requests.json");
    let text = |book: &mut Book, name: String, request: Value| -> Value {
        let answers =
            book.run(json!({"name": name, "steps": [{"action": "WD_DRAFT_TEXT", "session": false, "input": request.to_string()}]}));
        assert_eq!(answers[0]["status"], json!(WD_OK), "{request}");
        answers[0]["json"].clone()
    };
    let prompt = text(book, "draft/prompt".into(), json!({"op": "prompt"}));
    assert_eq!(prompt["system"], cases["system"]);
    assert_eq!(prompt["maxTokens"], cases["maxTokens"]);
    assert_eq!(prompt["selectionLimit"], cases["selectionLimit"]);
    assert_eq!(prompt["attachmentLimit"], cases["attachmentLimit"]);
    assert_eq!(prompt["instructions"], cases["instructions"]);
    let mut count = 1;
    for m in cases["messages"].as_array().expect("messages") {
        let kind = if m["kind"] == "insert" { "insert" } else { "selection" };
        let mut request = json!({"op": "message", "kind": kind, "before": m["before"], "after": m["after"], "instruction": m["instruction"], "attachments": m["attachments"]});
        if let Some(selected) = m.get("selected") {
            request["selected"] = selected.clone();
        }
        let got = text(book, format!("draft/message/{}", m["name"].as_str().expect("name")), request);
        assert_eq!(got["text"], m["expected"], "{}", m["name"]);
        count += 1;
    }
    for c in cases["clean"].as_array().expect("clean") {
        let got = text(book, format!("draft/clean/{}", c[0].as_str().expect("name")), json!({"op": "clean", "text": c[1]}));
        assert_eq!(got["text"], c[2], "{}", c[0]);
        count += 1;
    }
    for c in cases["split"].as_array().expect("split") {
        let got = text(book, format!("draft/split/{}", c[0].as_str().expect("name")), json!({"op": "split", "text": c[1]}));
        assert_eq!((got["complete"].clone(), got["partial"].clone()), (c[2].clone(), c[3].clone()), "{}", c[0]);
        count += 1;
    }
    // BEFORE and AFTER come from a document: the paragraphs, with the caret after the last one
    // (before) or in an "Intro" paragraph above them (after).
    for c in cases["contexts"].as_array().expect("contexts") {
        let paragraphs: Vec<&str> = c["paragraphs"].as_array().expect("paragraphs").iter().map(|p| p.as_str().expect("text")).collect();
        let before = c["side"] == "before";
        let mut blocks: Vec<&str> = if before { Vec::new() } else { vec!["Intro"] };
        blocks.extend(&paragraphs);
        let caret = if before {
            let last = blocks.len().saturating_sub(1);
            json!({"block": last, "off": blocks.last().map_or(0, |p| p.len())})
        } else {
            json!({"block": 0, "off": 0})
        };
        let request = json!({"instruction": "Continue.", "selection": {"anchor": caret, "focus": caret}});
        let answers = book.run(json!({
            "name": format!("draft/context/{}", c["name"].as_str().expect("name")),
            "setup": blocks.join("\n\n"),
            "steps": [step("WD_DRAFT_REQUEST", request.to_string())],
        }));
        let side = if before { "before" } else { "after" };
        assert_eq!(answers[0]["json"][side], c["expected"], "{}", c["name"]);
        count += 1;
    }
    eprintln!("draft/requests.json: {count} cases pass as written (prompt, messages, clean, split, contexts)");
}

/// Draft's modes, Keep and its refusals, on a small document.
fn draft_keep(book: &mut Book) {
    let setup = "# Plan\n\nWe ship in May.\n\nNext steps follow.";
    let at = |block: u32, off: usize| json!({"block": block, "off": off});
    let request = |anchor: Value, focus: Value, extra: Value| {
        let mut r = json!({"selection": {"anchor": anchor, "focus": focus}});
        for (k, v) in extra.as_object().expect("extra") {
            r[k] = v.clone();
        }
        r.to_string()
    };
    let cases = [
        ("insert", request(at(1, 15), at(1, 15), json!({"instruction": "Add a line."})), "Later."),
        ("inline", request(at(1, 3), at(1, 7), json!({"action": "rewrite"})), "**sell**"),
        ("blocks", request(at(1, 0), at(2, 4), json!({"action": "shorten"})), "## New\n\n- a\n- b"),
        ("summarize", request(at(1, 0), at(2, 4), json!({"action": "summarize"})), "In short: May."),
        ("table", request(at(1, 0), at(1, 0), json!({"instruction": "A table."})), "| A | B |\n|---|---|\n| 1 | 2 |"),
    ];
    for (name, req, answer) in cases {
        let answers = run(&json!({"name": "probe", "setup": setup, "steps": [step("WD_DRAFT_REQUEST", req.clone())]}));
        let target = answers[0]["json"]["target"].clone();
        assert_eq!(answers[0]["status"], json!(WD_OK), "{name}: {}", answers[0]);
        let keep = json!({"target": target, "answer": answer}).to_string();
        let answers = book.run(json!({
            "name": format!("draft/keep/{name}"),
            "setup": setup,
            "steps": [step("WD_DRAFT_REQUEST", req), step("WD_DRAFT_KEEP", keep), step("WD_MARKDOWN", ""), step("WD_INSPECT", "")],
        }));
        assert_eq!(answers[1]["status"], json!(WD_OK), "{name}: {}", answers[1]);
        assert_eq!(answers[3]["json"]["undo"], json!("Draft with Senko"), "{name}");
    }
    // A target whose block changed since the request is refused, and so is an empty answer.
    let req = request(at(1, 3), at(1, 7), json!({"action": "rewrite"}));
    let probe = run(&json!({"name": "probe", "setup": setup, "steps": [step("WD_DRAFT_REQUEST", req)]}));
    let target = probe[0]["json"]["target"].clone();
    let ids = run(&json!({"name": "probe", "setup": setup, "steps": [step("WD_READ_BLOCKS", "{}")]}));
    let ops = json!([{"op": "replace", "id": ids[0]["json"]["ids"][1], "markdown": "Changed."}]).to_string();
    let answers = book.run(json!({
        "name": "draft/keep/stale",
        "setup": setup,
        "steps": [step("WD_AGENT_EDIT", ops), step("WD_DRAFT_KEEP", json!({"target": target, "answer": "x"}).to_string())],
    }));
    assert_eq!(answers[1]["error"], json!("stale"));
    let answers = book.run(json!({
        "name": "draft/keep/empty-answer",
        "setup": setup,
        "steps": [step("WD_DRAFT_KEEP", json!({"target": target, "answer": "```\n```"}).to_string())],
    }));
    assert_eq!(answers[0]["error"], json!("invalid"));
    let answers = book.run(json!({
        "name": "draft/request/in-a-table",
        "setup": "| A |\n|---|\n| 1 |",
        "steps": [step("WD_DRAFT_REQUEST", json!({"instruction": "x", "selection": {"anchor": {"story": "body", "path": [0, 0, 0, 0], "off": 0}, "focus": {"story": "body", "path": [0, 0, 0, 0], "off": 0}}}).to_string())],
    }));
    assert_eq!(answers[0]["error"], json!("invalid"));
    // A formatting change to the paragraph doesn't stale an inline target (its text and objects
    // are the same); the answer keeps the new look of the selection's first character.
    let bold = json!([{"op": "set_run_props", "id": ids[0]["json"]["ids"][1], "props": {"bold": true}}]).to_string();
    let answers = book.run(json!({
        "name": "draft/keep/after-a-formatting-change",
        "setup": setup,
        "steps": [step("WD_AGENT_EDIT", bold), step("WD_DRAFT_KEEP", json!({"target": target, "answer": "sell"}).to_string()), step("WD_MARKDOWN", "")],
    }));
    assert_eq!(answers[1]["status"], json!(WD_OK), "{}", answers[1]);
    assert_eq!(answers[2]["text"], json!("# Plan\n\n**We sell in May.**\n\nNext steps follow.\n"));
    // Tracked changes (fixture 12: "Coffee is " + deleted "bad" + inserted "great"): an inline
    // selection in them is refused; one beside them is rewritten, the tracked runs untouched, and
    // the new text takes no revision mark.
    let at12 = |off: usize| json!({"block": 0, "off": off});
    let answers = book.run(json!({
        "name": "draft/request/in-a-tracked-change",
        "open": "fixtures/12-tracked-changes.docx",
        "steps": [step("WD_DRAFT_REQUEST", request(at12(13), at12(16), json!({"action": "rewrite"})))],
    }));
    assert_eq!(answers[0]["error"], json!("protected_block"), "{}", answers[0]);
    let req = request(at12(0), at12(6), json!({"action": "rewrite"}));
    let probe =
        run(&json!({"name": "probe", "open": "fixtures/12-tracked-changes.docx", "steps": [step("WD_DRAFT_REQUEST", req.clone())]}));
    assert_eq!((probe[0]["json"]["mode"].clone(), probe[0]["json"]["selected"].clone()), (json!("inline"), json!("Coffee")));
    let keep = json!({"target": probe[0]["json"]["target"], "answer": "Tea"}).to_string();
    let answers = book.run(json!({
        "name": "draft/keep/beside-a-tracked-change",
        "open": "fixtures/12-tracked-changes.docx",
        "steps": [step("WD_DRAFT_REQUEST", req), step("WD_DRAFT_KEEP", keep), step("WD_READ_BLOCKS", r#"{"format":"json"}"#), step("WD_MARKDOWN", "")],
    }));
    assert_eq!(answers[1]["status"], json!(WD_OK), "{}", answers[1]);
    assert_eq!(answers[3]["text"], json!("Tea is great\n"));
    let inlines = &answers[2]["json"]["content"]["blocks"][0]["block"]["inlines"];
    assert_eq!(inlines[0], json!({"type": "run", "text": "Tea is "}), "no revision mark on the new text");
    // The paragraph is still protected: the tracked runs are there.
    let id = answers[2]["json"]["content"]["blocks"][0]["id"].clone();
    let answers = book.run(json!({
        "name": "draft/keep/tracked-paragraph-still-protected",
        "open": "fixtures/12-tracked-changes.docx",
        "steps": [step("WD_DRAFT_REQUEST", request(at12(0), at12(6), json!({"action": "rewrite"}))), step("WD_DRAFT_KEEP", json!({"target": probe[0]["json"]["target"], "answer": "Tea"}).to_string()), step("WD_AGENT_EDIT", json!([{"op": "delete", "id": id}]).to_string())],
    }));
    assert_eq!(answers[2]["error"], json!("protected_block"), "{}", answers[2]);
    // A link in the answer becomes a hyperlink.
    let answers = book.run(json!({
        "name": "draft/keep/with-a-link",
        "setup": setup,
        "steps": [step("WD_DRAFT_KEEP", json!({"target": target, "answer": "[ship](https://example.com/ship)"}).to_string()), step("WD_MARKDOWN", "")],
    }));
    assert_eq!(answers[1]["text"], json!("# Plan\n\nWe [ship](https://example.com/ship) in May.\n\nNext steps follow.\n"));
}

/// Prepared agent edits, and the new actions' refusals.
fn statuses(book: &mut Book, new_ids: &BTreeMap<String, Vec<String>>) {
    let plain = &new_ids["fixtures/01-plain"];
    let ops = json!([{"op": "insert_after", "id": plain[0], "markdown": "Inserted"}]).to_string();
    let answers = book.run(json!({
        "name": "prepare/commit",
        "open": "fixtures/01-plain.docx",
        "steps": [step("WD_PREPARE_AGENT_EDIT", ops.clone()), step("WD_READ_BLOCKS", "{}"), {"action": "WD_AGENT_EDIT", "input": ops.clone()}, step("WD_COMMIT_EDIT", ""), step("WD_INSPECT", "")],
    }));
    assert_eq!(answers[0]["docx"], json!(true));
    assert_eq!(answers[2]["error"], json!("stale"), "writes wait for the prepared edit");
    assert_eq!(answers[3]["json"]["revision"], json!(2));
    assert_eq!(answers[4]["json"]["undo"], json!("Senko Edit"));
    let answers = book.run(json!({
        "name": "prepare/cancel",
        "open": "fixtures/01-plain.docx",
        "steps": [step("WD_PREPARE_AGENT_EDIT", ops.clone()), step("WD_CANCEL_EDIT", ""), step("WD_READ_BLOCKS", "{}")],
    }));
    assert_eq!(answers[2]["json"]["ids"], json!(plain));
    let answers = book.run(json!({
        "name": "status/agent-edit-at-an-old-revision",
        "open": "fixtures/01-plain.docx",
        "steps": [step("WD_AGENT_EDIT", ops.clone()), {"action": "WD_AGENT_EDIT", "input": ops.clone(), "revision": 1}],
    }));
    assert_eq!(answers[1]["error"], json!("stale"));
    let answers = book.run(json!({"name": "status/closed", "closed": true, "steps": [step("WD_OUTLINE", "")]}));
    assert_eq!(answers[0]["status"], json!(WD_HANDLE));
    let answers = book.run(json!({
        "name": "status/bad-requests",
        "steps": [
            step("WD_READ_BLOCKS", "{"),
            step("WD_READ_BLOCKS", r#"{"format":"html"}"#),
            step("WD_READ_BLOCKS", r#"{"blocks":[]}"#),
            step("WD_SET_MARKDOWN", ""),
            {"action": "WD_PARSE_MARKDOWN", "session": false, "input": r#"{"markdown":"x","mode":"lines"}"#},
            {"action": "WD_DRAFT_TEXT", "session": false, "input": r#"{"op":"poem"}"#},
            step("WD_DRAFT_REQUEST", r#"{"action":"rewrite"}"#),
        ],
    }));
    for (i, want) in ["invalid", "invalid", "invalid", "", "invalid", "invalid", "invalid"].iter().enumerate() {
        if want.is_empty() {
            assert_eq!(answers[i]["status"], json!(WD_OK));
        } else {
            assert_eq!(answers[i]["error"], json!(want), "bad request {i}: {}", answers[i]);
        }
    }
}

/// Ask Senko's one Undo per message (phase 5): a mark, Senko's edits, then a squash into one
/// "Senko Edit" step (or an unmark); a squash's refusals keep the mark.
fn history(book: &mut Book) {
    let squash = |expected: u64| json!({"expected": expected}).to_string();
    let answers = book.run(json!({
        "name": "history/squash",
        "setup": "Before.",
        "steps": [
            step("WD_HISTORY_MARK", ""),
            step("WD_SET_MARKDOWN", "One."),
            step("WD_SET_MARKDOWN", "Two."),
            step("WD_HISTORY_SQUASH", squash(4)),
            step("WD_INSPECT", ""),
            step("WD_HISTORY_SQUASH", squash(5)),
        ],
    }));
    assert_eq!(answers[0]["json"], json!({"revision": 2}));
    assert_eq!(answers[3]["json"], json!({"revision": 5, "squashed": 2}));
    assert_eq!((answers[4]["json"]["undo"].clone(), answers[4]["json"]["redo"].clone()), (json!("Senko Edit"), Value::Null));
    assert_eq!(answers[5]["error"], json!("invalid"), "a squash uses the mark up");
    let answers = book.run(json!({
        "name": "history/refusals",
        "setup": "Before.",
        "steps": [
            step("WD_HISTORY_SQUASH", squash(2)),
            step("WD_HISTORY_MARK", ""),
            step("WD_SET_MARKDOWN", "One."),
            step("WD_HISTORY_SQUASH", squash(2)),
            step("WD_HISTORY_SQUASH", r#"{"expected":3,"label":""}"#),
            step("WD_HISTORY_SQUASH", r#"{"revision":3}"#),
            step("WD_HISTORY_SQUASH", json!({"expected": 3, "label": "Rewrite"}).to_string()),
            step("WD_INSPECT", ""),
        ],
    }));
    assert_eq!(answers[0]["error"], json!("invalid"), "no mark");
    assert_eq!(answers[3]["error"], json!("stale"));
    assert_eq!((answers[4]["error"].clone(), answers[5]["error"].clone()), (json!("invalid"), json!("invalid")));
    assert_eq!(answers[6]["json"], json!({"revision": 4, "squashed": 1}), "the refusals kept the mark");
    assert_eq!(answers[7]["json"]["undo"], json!("Rewrite"));
    let answers = book.run(json!({
        "name": "history/unmark",
        "setup": "Before.",
        "steps": [
            step("WD_HISTORY_MARK", ""),
            step("WD_SET_MARKDOWN", "One."),
            step("WD_HISTORY_UNMARK", ""),
            step("WD_HISTORY_UNMARK", ""),
            step("WD_HISTORY_SQUASH", squash(3)),
        ],
    }));
    assert_eq!((answers[2].clone(), answers[3].clone()), (json!({"status": WD_OK}), json!({"status": WD_OK})));
    assert_eq!(answers[4]["error"], json!("invalid"));
}

/// The document work of `wordcraft/ai/command-cases.json` (the command layer itself is Swift's and
/// Kotlin's: DocsCommandCoreTests replays the file there). Each case that reads, outlines, edits,
/// appends, creates or exports gets the data this layer produces; the card is built from its plain
/// text as `DocsCard.fence` does. An agent error's code is behaviour.
fn command_cases(book: &mut Book, new_ids: &BTreeMap<String, Vec<String>>) {
    let file = read_json("wordcraft/ai/command-cases.json");
    let mut regenerated = Vec::new();
    for case in file["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let mut out = case.clone();
        let (command, options) = parse_args(case["args"].as_array().expect("args"));
        let ok = case.get("code").is_none();
        let agent_error =
            case["code"].as_str().is_some_and(|c| ["stale_ids", "invalid_ops", "protected_block", "unknown_style"].contains(&c));
        let fixture =
            case["files"].as_object().and_then(|f| f.values().next()).and_then(Value::as_str).filter(|f| f.starts_with("fixtures/"));
        if !(ok || agent_error) || !["create", "read", "outline", "edit", "append", "export"].contains(&command.as_str()) {
            regenerated.push(out);
            continue;
        }
        let tr = |text: &str| text.to_string();
        let input = |flag: &str| options.get(flag).and_then(|p| case["inputs"][p].as_str()).map(|s| s.to_string());
        let mut steps = Vec::new();
        let open = match command.as_str() {
            "create" => {
                let template = options.get("--template").cloned().unwrap_or_else(|| "blank".into());
                if let Some(markdown) = input("--from-markdown") {
                    steps.push(step("WD_SET_MARKDOWN", markdown));
                }
                // The command layer saves the new file and reads it back: the saved file outlines the same.
                steps.push(step("WD_OUTLINE", ""));
                steps.push(step("reopen", ""));
                steps.push(step("WD_OUTLINE", ""));
                format!("templates/{template}.docx")
            }
            "read" => {
                let mut request = json!({"format": options.get("--format").cloned().unwrap_or_else(|| "markdown".into())});
                if let Some(list) = options.get("--blocks") {
                    let ids: Vec<String> = tr(list).split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                    request["blocks"] = json!(ids);
                }
                if let Some(from) = options.get("--from") {
                    request["from"] = json!(from);
                }
                steps.push(step("WD_READ_BLOCKS", request.to_string()));
                format!("{}.docx", fixture.expect("fixture"))
            }
            "outline" => {
                steps.push(step("WD_OUTLINE", ""));
                format!("{}.docx", fixture.expect("fixture"))
            }
            "edit" | "append" => {
                let ops = if command == "edit" {
                    tr(&input("--ops").expect("ops"))
                } else {
                    let last = new_ids[fixture.expect("fixture")].last().cloned().unwrap_or_else(|| "start".into());
                    json!([{"op": "insert_after", "id": last, "markdown": input("--markdown").expect("markdown")}]).to_string()
                };
                steps.push(step("WD_AGENT_EDIT", ops));
                steps.push(step("WD_OUTLINE", ""));
                format!("{}.docx", fixture.expect("fixture"))
            }
            _ => {
                steps.push(step("WD_MARKDOWN", ""));
                format!("{}.docx", fixture.expect("fixture"))
            }
        };
        let answers = book.run(json!({"name": format!("command/{name}"), "open": open, "steps": steps}));
        if agent_error {
            let first = &answers[0];
            assert_eq!(first["error"], case["code"], "{name}: the error code is behaviour");
            // The host writes the message; for stale ids it adds the ids after the fixed text.
            let message = match first["ids"].as_array() {
                Some(ids) => format!(
                    "Document changed, run `senko-docs read` again: {}",
                    ids.iter().map(|i| i.as_str().expect("id")).collect::<Vec<_>>().join(", ")
                ),
                None => first["message"].as_str().expect("message").to_string(),
            };
            out["message"] = json!(message);
            if let Some(p) = options.get("--ops") {
                out["inputs"][p] = json!(tr(case["inputs"][p].as_str().expect("ops")));
            }
            if command == "read"
                && let Some(i) = case["args"].as_array().expect("args").iter().position(|a| a == "--blocks")
            {
                out["args"][i + 1] = json!(tr(case["args"][i + 1].as_str().expect("blocks")));
            }
            regenerated.push(out);
            continue;
        }
        let data = &mut out["data"];
        let last = answers.last().expect("answer");
        assert_eq!(last["status"], json!(WD_OK), "{name}: {last}");
        if command == "create" {
            assert_eq!(answers[answers.len() - 3]["json"], last["json"], "{name}: the saved file outlines the same");
        }
        match command.as_str() {
            "create" => {
                let outline = &last["json"];
                let words = words(outline["plainText"].as_str().expect("text"));
                data["blocks"] = json!(outline["blocks"].as_array().expect("blocks").len());
                data["words"] = json!(words);
                data["card"] = json!(card(data, outline["plainText"].as_str().expect("text"), words));
            }
            "read" => {
                data["content"] = last["json"]["content"].clone();
                if let Some(i) = case["args"].as_array().expect("args").iter().position(|a| a == "--blocks") {
                    out["args"][i + 1] = json!(tr(case["args"][i + 1].as_str().expect("blocks")));
                }
            }
            "outline" => data["blocks"] = last["json"]["blocks"].clone(),
            "edit" | "append" => {
                let outline = &last["json"];
                let words = words(outline["plainText"].as_str().expect("text"));
                data["blocks"] = json!(outline["blocks"].as_array().expect("blocks").len());
                data["changed"] = answers[0]["json"]["changed"].clone();
                data["card"] = json!(card(data, outline["plainText"].as_str().expect("text"), words));
                if let Some(p) = options.get("--ops") {
                    out["inputs"][p] = json!(tr(case["inputs"][p].as_str().expect("ops")));
                }
            }
            _ => {
                let exported = out["exported"].as_object_mut().expect("exported");
                for v in exported.values_mut() {
                    *v = last["text"].clone();
                }
            }
        }
        regenerated.push(out);
    }
    pin("wordcraft/ai/command-cases.json", &pretty(&json!({"cases": regenerated})));
}

/// The subcommand and its options, as `DocsCommand.parse` reads them (output flags dropped).
fn parse_args(args: &[Value]) -> (String, BTreeMap<String, String>) {
    let args: Vec<&str> = args.iter().map(|a| a.as_str().expect("arg")).collect();
    let end = args.iter().position(|a| *a == "--").unwrap_or(args.len());
    let mut rest: Vec<&str> = args[..end].iter().copied().filter(|a| !["--compact", "-q", "--quiet"].contains(a)).collect();
    rest.extend(&args[end..]);
    let command = rest.first().map(|s| s.to_string()).unwrap_or_default();
    let mut options = BTreeMap::new();
    let mut i = 1;
    while i < rest.len() {
        let arg = rest[i];
        i += 1;
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            continue;
        }
        match arg.split_once('=') {
            Some((name, value)) => {
                options.insert(name.to_string(), value.to_string());
            }
            None if i < rest.len() => {
                options.insert(arg.to_string(), rest[i].to_string());
                i += 1;
            }
            None => {}
        }
    }
    (command, options)
}

/// `DocsCard.words`: tokens separated by `White_Space`.
fn words(text: &str) -> usize {
    text.split(char::is_whitespace).filter(|w| !w.is_empty()).count()
}

/// `DocsCard.fence` (src/shared/blocks/document/README.md) for the case's path and title.
fn card(data: &Value, plain: &str, words: usize) -> String {
    let quoted = |s: &str| {
        let mut out = String::new();
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\u{8}' => out.push_str("\\b"),
                '\u{c}' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out
    };
    let trim = |s: &str| s.trim_matches(char::is_whitespace).to_string();
    let preview = trim(&trim(plain).chars().take(280).collect::<String>());
    let mut json = format!(
        "{{\"v\":1,\"path\":\"{}\",\"title\":\"{}\"",
        quoted(data["path"].as_str().expect("path")),
        quoted(data["title"].as_str().expect("title"))
    );
    if !preview.is_empty() {
        json.push_str(&format!(",\"preview\":\"{}\"", quoted(&preview)));
    }
    json.push_str(&format!(",\"words\":{words}}}"));
    format!("```document\n{json}\n```")
}

/// Keeps the `ai` list of the ABI file in step with this run; `cases` and `request` belong to
/// `abi_cases.rs`.
fn pin_abi(book: &Book) {
    let rel = "senko-core-abi-cases.json";
    let mut file = read_json(rel);
    let ai = Value::Array(book.cases.clone());
    if writing() {
        file["ai"] = ai;
        std::fs::write(shared(rel), pretty(&file)).expect("write");
    } else {
        assert_eq!(file["ai"], ai, "the ai cases changed; regenerate with SENKO_WRITE_AI_CASES=1 and review");
    }
}

/// B.4: `read` shows whole blocks up to a limit; `next` names the first block left out and `from`
/// continues there, so the pages together are the whole read. An unknown `from` is `stale_ids`.
fn read_paging() {
    let setup = (0..12).map(|i| format!("Paragraph number {i} with some words in it.")).collect::<Vec<_>>().join("\n\n");
    let read = |request: Value| {
        let answers = run(&json!({"name": "probe", "setup": setup, "steps": [step("WD_READ_BLOCKS", request.to_string())]}));
        answers[0].clone()
    };
    let full = read(json!({}));
    assert_eq!(full["status"], json!(WD_OK));
    assert!(full["json"].get("next").is_none(), "the whole document fits");
    let ids: Vec<String> = full["json"]["ids"].as_array().expect("ids").iter().map(|i| i.as_str().expect("id").into()).collect();
    let marker = |id: &str| format!("<!-- b:{id} -->");

    let first = read(json!({"limit": 200}));
    let shown = first["json"]["content"].as_str().expect("content").to_string();
    let next = first["json"]["next"].as_str().expect("next").to_string();
    assert!(shown.chars().count() <= 200, "{}", shown.chars().count());
    assert!(shown.contains(&marker(&ids[0])) && !shown.contains(&marker(&next)));
    let mut pages = vec![shown];
    let mut from = next;
    loop {
        let page = read(json!({"limit": 200, "from": from}));
        assert_eq!(page["status"], json!(WD_OK), "{page}");
        pages.push(page["json"]["content"].as_str().expect("content").to_string());
        match page["json"]["next"].as_str() {
            Some(id) => from = id.to_string(),
            None => break,
        }
    }
    assert!(pages.len() > 1);
    assert_eq!(pages.join("\n"), full["json"]["content"].as_str().expect("content"), "the pages are the whole read");

    // JSON pages the same way; a block over the limit still shows on its own.
    let json_page = read(json!({"format": "json", "limit": 300}));
    assert!(json_page["json"]["next"].is_string());
    assert!(json_page["json"]["content"]["blocks"].as_array().expect("blocks").len() < ids.len());
    let one = read(json!({"limit": 1}));
    assert!(one["json"]["content"].as_str().expect("content").contains(&marker(&ids[0])));
    assert_eq!(one["json"]["next"], json!(ids[1]));

    // `from` with `blocks` keeps the chosen blocks from there on; an unknown `from` is stale.
    let some = read(json!({"blocks": [ids[1], ids[5]], "from": ids[3]}));
    let content = some["json"]["content"].as_str().expect("content");
    assert!(content.contains(&marker(&ids[5])) && !content.contains(&marker(&ids[1])));
    assert!(some["json"].get("next").is_none());
    let stale = read(json!({"from": "9-abcdef"}));
    assert_eq!(stale["error"], json!("stale_ids"));
    assert_eq!(stale["ids"], json!(["9-abcdef"]));
}

#[test]
fn shared_ai_cases_run_through_wd_call() {
    let mut book = Book::default();
    let ids = fixtures(&mut book);
    edit_cases(&mut book);
    protection_cases(&mut book);
    markdown_import(&mut book);
    draft(&mut book);
    draft_keep(&mut book);
    read_paging();
    statuses(&mut book, &ids);
    command_cases(&mut book, &ids);
    history(&mut book);
    pin_abi(&book);
    eprintln!("{} ABI cases in the ai list", book.cases.len());
}
