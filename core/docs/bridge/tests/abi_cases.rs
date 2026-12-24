//! Builds and checks `src/shared/docs/senko-core-abi-cases.json`: every file in
//! `src/shared/docs/wordcraft/cases.json` (Docs' fixtures and edge packages, and the D1 files)
//! opened through `wd_call`, every blocked command and a file path run through it, and ordinary
//! requests that reach every other status in `senko_docs.h` but `WD_PANIC` (ok, invalid, handle,
//! stale, limit, engine, blocked), each with the answer the Rust core gives through the ABI. The
//! Swift and Kotlin conformance tests replay the same file through their wrappers, so all three
//! levels agree. A refusal pins both the error code ("" when the core sends no error buffer, as for
//! `WD_HANDLE`) and the ABI status. `SENKO_WRITE_ABI_CASES=1 cargo test --test abi_cases`
//! regenerates it; review the diff.
//!
//! Case actions (each starts from a fresh document and closes it):
//! - `open`: open `file` (as `as`, else its file name; with `password`), then run `request` (the
//!   file's `request`) -> `{text, encrypted, warnings}`.
//! - `run`: a blank document, `request` at `revision` (default 1) -> `{revision}`.
//! - `closed`: a blank document, closed, then `request` run on it.
//! - `page`: a blank document, `WD_PAGE` with `request` -> `{pages, width, height}` for a display
//!   list, `{width, height, format, premultiplied}` for a raster.
//! - `save`: a blank document saved as `format` -> `{format, warnings, encrypted}`.
//! - `sessions`: every session taken by blank documents, then one more create.
//! - `font`: `WD_ADD_FONT` with the UTF-8 bytes of `request` -> `{faces}`.
//! - `languages`: `WD_SET_LANGUAGES` (no session) with `request` -> its JSON; the languages are set
//!   back to none afterwards (the hosts set back their own).
//! - `needs`: a blank document, `request` run on it, then `WD_FONT_NEEDS` -> its JSON.
//! - `selection`: a blank document with "Hello world", then `WD_HIT` with `request` (an anchor and a
//!   focus) -> `{rects, pages}`: how many rectangles and on which pages (the geometry depends on the
//!   host's fonts, so it isn't pinned).
#![allow(unsafe_code)]
use senko_docs_bridge::*;
use senko_docs_engine::commands::BLOCKED;
use serde_json::{Value, json};
use std::path::PathBuf;

/// 26 files (17 fixtures, 4 edge packages, 5 D1 cases), 28 blocked commands and 1 file path, and
/// 21 status cases, and 6 D2 cases (WD_SET_LANGUAGES, WD_FONT_NEEDS, WD_HIT's selection form).
const CASES: usize = 120;

/// The text the `selection` cases select in.
const HELLO: &str = r#"{"id":"text.insert","params":{"text":"Hello world"}}"#;

fn shared(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs").join(rel)
}

fn read_json(rel: &str) -> Value {
    serde_json::from_slice(&std::fs::read(shared(rel)).expect(rel)).expect(rel)
}

struct Out {
    status: u32,
    session: u64,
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
        Out { status: r.status, session: r.session, bytes }
    }
}

fn body(out: &Out) -> Value {
    serde_json::from_slice(&out.bytes).unwrap_or(Value::Null)
}

/// A refusal: the error code ("" without an error buffer) and the status.
fn refusal(out: &Out) -> Value {
    json!({"error": body(out)["code"].as_str().unwrap_or(""), "status": out.status})
}

/// The metadata JSON that starts a WD_SAVE_AS or raster WD_PAGE answer.
fn meta(out: &Out) -> Value {
    let n = u32::from_le_bytes(out.bytes[..4].try_into().expect("length")) as usize;
    serde_json::from_slice(&out.bytes[4..4 + n]).expect("metadata")
}

/// The request every "open" case runs on the document it opened.
const TEXT: &str = r#"{"id":"document.text","params":{}}"#;

/// A blank document; `f` gets its session, and the document is closed afterwards.
fn blank(f: impl FnOnce(u64) -> Value) -> Value {
    let created = call(WD_CREATE, 0, 0, &[]);
    assert_eq!(created.status, WD_OK);
    let answer = f(created.session);
    call(WD_CLOSE, created.session, 0, &[]);
    answer
}

fn request(case: &Value) -> &str {
    case["request"].as_str().unwrap_or_default()
}

/// Answers one case through the ABI.
fn answer(case: &Value) -> Value {
    match case["action"].as_str().unwrap_or_default() {
        "open" => {
            let file = case["file"].as_str().unwrap_or_default();
            let name = case["as"].as_str().unwrap_or_else(|| file.rsplit('/').next().unwrap_or(file));
            let password = case["password"].as_str().unwrap_or("");
            let mut packet = (name.len() as u16).to_le_bytes().to_vec();
            packet.extend(name.as_bytes());
            packet.extend((password.len() as u16).to_le_bytes());
            packet.extend(password.as_bytes());
            packet.extend(std::fs::read(shared(file)).expect(file));
            let out = call(WD_OPEN, 0, 0, &packet);
            if out.status != WD_OK {
                return refusal(&out);
            }
            let opened = body(&out);
            let text = body(&call(WD_RUN, out.session, 1, TEXT.as_bytes()));
            assert_eq!(call(WD_CLOSE, out.session, 0, &[]).status, WD_OK);
            json!({"text": text["result"]["text"], "encrypted": opened["encrypted"], "warnings": opened["warnings"]})
        }
        "run" => blank(|session| {
            let revision = case["revision"].as_u64().unwrap_or(1);
            let out = call(WD_RUN, session, revision, request(case).as_bytes());
            if out.status != WD_OK {
                return refusal(&out);
            }
            json!({"revision": body(&out)["revision"]})
        }),
        "closed" => {
            let created = call(WD_CREATE, 0, 0, &[]);
            assert_eq!(call(WD_CLOSE, created.session, 0, &[]).status, WD_OK);
            refusal(&call(WD_RUN, created.session, 1, request(case).as_bytes()))
        }
        "page" => blank(|session| {
            let out = call(WD_PAGE, session, 0, request(case).as_bytes());
            if out.status != WD_OK {
                return refusal(&out);
            }
            if serde_json::from_str::<Value>(request(case)).expect("page request").get("raster").is_some() {
                let m = meta(&out);
                json!({"width": m["width"], "height": m["height"], "format": m["format"], "premultiplied": m["premultiplied"]})
            } else {
                let page = body(&out);
                json!({"pages": page["pages"], "width": page["width"], "height": page["height"]})
            }
        }),
        "save" => blank(|session| {
            let out = call(WD_SAVE_AS, session, 0, case["format"].as_str().unwrap_or_default().as_bytes());
            if out.status != WD_OK {
                return refusal(&out);
            }
            let m = meta(&out);
            json!({"format": m["format"], "warnings": m["warnings"], "encrypted": m["encrypted"]})
        }),
        "sessions" => {
            let taken: Vec<Out> = (0..MAX_SESSIONS).map(|_| call(WD_CREATE, 0, 0, &[])).collect();
            assert!(taken.iter().all(|o| o.status == WD_OK));
            let answer = refusal(&call(WD_CREATE, 0, 0, &[]));
            taken.iter().for_each(|o| assert_eq!(call(WD_CLOSE, o.session, 0, &[]).status, WD_OK));
            answer
        }
        "font" => {
            let out = call(WD_ADD_FONT, 0, 0, request(case).as_bytes());
            if out.status != WD_OK {
                return refusal(&out);
            }
            json!({"faces": body(&out)["faces"]})
        }
        "languages" => {
            let out = call(WD_SET_LANGUAGES, 0, 0, request(case).as_bytes());
            let answer = if out.status == WD_OK { body(&out) } else { refusal(&out) };
            assert_eq!(call(WD_SET_LANGUAGES, 0, 0, b"[]").status, WD_OK);
            answer
        }
        "needs" => blank(|session| {
            assert_eq!(call(WD_RUN, session, 1, request(case).as_bytes()).status, WD_OK);
            let out = call(WD_FONT_NEEDS, session, 0, &[]);
            if out.status != WD_OK {
                return refusal(&out);
            }
            body(&out)
        }),
        "selection" => blank(|session| {
            assert_eq!(call(WD_RUN, session, 1, HELLO.as_bytes()).status, WD_OK);
            let out = call(WD_HIT, session, 0, request(case).as_bytes());
            if out.status != WD_OK {
                return refusal(&out);
            }
            let rects = body(&out)["rects"].as_array().cloned().unwrap_or_default();
            let mut pages: Vec<u64> = rects.iter().filter_map(|r| r["page"].as_u64()).collect();
            pages.dedup();
            json!({"rects": rects.len(), "pages": pages})
        }),
        other => panic!("unknown action {other}"),
    }
}

/// Ordinary requests for the statuses opening files and blocked commands don't reach.
fn status_cases() -> Vec<Value> {
    let insert = json!({"id": "text.insert", "params": {"text": "Hello"}}).to_string();
    let mut cases = vec![
        json!({"name": "ok/insert", "action": "run", "request": insert}),
        json!({"name": "invalid/unknown-command", "action": "run", "request": json!({"id": "no.such.command", "params": {}}).to_string()}),
        json!({"name": "invalid/not-json", "action": "run", "request": "{"}),
        json!({"name": "invalid/name-with-a-slash", "action": "open", "file": "fixtures/01-plain.docx", "as": "a/b.docx"}),
        json!({"name": "stale/old-revision", "action": "run", "request": insert, "revision": 2}),
        json!({"name": "handle/closed", "action": "closed", "request": TEXT}),
        json!({"name": "page/display", "action": "page", "request": r#"{"page":0}"#}),
        json!({"name": "invalid/missing-page", "action": "page", "request": r#"{"page":9}"#}),
        json!({"name": "page/raster", "action": "page", "request": r#"{"page":0,"raster":{"x":0,"y":0,"width":100,"height":50,"scale":2}}"#}),
        json!({"name": "limit/raster", "action": "page", "request": r#"{"page":0,"raster":{"x":0,"y":0,"width":600,"height":800,"scale":16}}"#}),
        json!({"name": "limit/sessions", "action": "sessions"}),
        json!({"name": "font/not-a-font", "action": "font", "request": "not a font"}),
        json!({"name": "invalid/empty-font", "action": "font", "request": ""}),
    ];
    // D2: the font gate's actions and WD_HIT's selection form.
    let pos = |off: u32| json!({"story": "body", "path": [0], "off": off});
    let long = format!("[{}\"en\"]", "\"en\",".repeat(1100));
    cases.extend([
        json!({"name": "languages/set", "action": "languages", "request": r#"["ja-JP","en"]"#}),
        json!({"name": "invalid/languages-not-an-array", "action": "languages", "request": r#"{"en":1}"#}),
        json!({"name": "input-limit/languages", "action": "languages", "request": long}),
        json!({"name": "needs/latin", "action": "needs", "request": json!({"id": "text.insert", "params": {"text": "Hello"}}).to_string()}),
        json!({"name": "selection/one-word", "action": "selection", "request": json!({"anchor": pos(0), "focus": pos(5)}).to_string()}),
        json!({"name": "selection/caret", "action": "selection", "request": json!({"anchor": pos(3), "focus": pos(3)}).to_string()}),
    ]);
    for format in ["docx", "pdf", "md", "odt", "rtf", "html", "txt", "xlsx"] {
        cases.push(json!({"name": format!("save/{format}"), "action": "save", "format": format}));
    }
    cases
}

fn build() -> Vec<Value> {
    let mut cases = Vec::new();
    for c in read_json("wordcraft/cases.json")["cases"].as_array().expect("cases") {
        let mut case = json!({"name": c["file"], "action": "open", "file": c["file"]});
        if let Some(password) = c.get("password") {
            case["password"] = password.clone();
            case["name"] = json!(format!("{} (password {password})", c["file"].as_str().expect("file")));
        }
        cases.push(case);
    }
    for (id, _) in BLOCKED {
        cases.push(json!({"name": format!("blocked/{id}"), "action": "run", "request": json!({"id": id, "params": {}}).to_string()}));
    }
    let path = json!({"id": "insert.picture", "params": {"path": "/etc/hosts"}}).to_string();
    cases.push(json!({"name": "blocked/path", "action": "run", "request": path}));
    cases.extend(status_cases());
    for case in &mut cases {
        let expect = answer(case);
        case["expect"] = expect;
    }
    cases
}

/// The ABI answers agree with what `wordcraft/cases.json` pins (the engine tests check the same
/// file), every blocked request is refused with WD_BLOCKED, each status case gets the status its
/// name says, and every status but WD_PANIC is pinned at least once.
fn check_against_the_folder(cases: &[Value]) {
    let pinned = read_json("wordcraft/cases.json");
    for (c, case) in pinned["cases"].as_array().expect("cases").iter().zip(cases) {
        assert_eq!(case["file"], c["file"]);
        match c["expect"].as_str() {
            Some("opened") => assert_eq!(case["expect"]["text"], c["text"], "{}", case["name"]),
            _ => {
                assert_eq!(case["expect"]["error"], c["error"], "{}", case["name"]);
                assert!(
                    case["expect"]["status"].as_u64().is_some_and(|s| s != u64::from(WD_OK)),
                    "{}: a refusal pins its status",
                    case["name"]
                );
            }
        }
    }
    let named =
        |prefix: &str| -> Vec<&Value> { cases.iter().filter(|c| c["name"].as_str().is_some_and(|n| n.starts_with(prefix))).collect() };
    for case in named("blocked/") {
        assert_eq!(case["expect"], json!({"error": "blocked", "status": WD_BLOCKED}), "{}", case["name"]);
    }
    for (prefix, status, code) in
        [("invalid/", WD_INVALID, "invalid"), ("stale/", WD_STALE, "stale"), ("limit/", WD_LIMIT, "limit"), ("handle/", WD_HANDLE, "")]
    {
        assert!(!named(prefix).is_empty(), "no {prefix} case");
        for case in named(prefix) {
            assert_eq!(case["expect"], json!({"error": code, "status": status}), "{}", case["name"]);
        }
    }
    for case in named("save/").into_iter().filter(|c| c["format"] != "xlsx") {
        assert_eq!(case["expect"]["format"], case["format"], "{}", case["name"]);
    }
    let statuses: std::collections::BTreeSet<u64> =
        cases.iter().map(|c| c["expect"]["status"].as_u64().unwrap_or(u64::from(WD_OK))).collect();
    let wanted: std::collections::BTreeSet<u64> =
        [WD_OK, WD_INVALID, WD_HANDLE, WD_STALE, WD_LIMIT, WD_ENGINE, WD_BLOCKED].into_iter().map(u64::from).collect();
    assert_eq!(statuses, wanted, "every status but WD_PANIC is pinned");
}

#[test]
fn abi_cases_match_the_pinned_file() {
    let cases = build();
    assert_eq!(cases.len(), CASES);
    check_against_the_folder(&cases);
    let mut file = json!({"request": TEXT, "cases": cases});
    let path = shared("senko-core-abi-cases.json");
    // The `ai` list belongs to `ai_cases.rs` (D3), which keeps it in step.
    let pinned = read_json("senko-core-abi-cases.json");
    if let Some(ai) = pinned.get("ai") {
        file["ai"] = ai.clone();
    }
    if std::env::var_os("SENKO_WRITE_ABI_CASES").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&file).expect("json") + "\n").expect("write");
        return;
    }
    assert_eq!(file, pinned, "ABI answers changed; regenerate and review");
}
