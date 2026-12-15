//! Senko's Docs fixtures (`src/shared/docs/fixtures`, `edge`) and the D1 files
//! (`src/shared/docs/wordcraft`) through the open policy and WordCraft, as pinned in
//! `src/shared/docs/wordcraft/cases.json`: each opens with its body text, or is refused with its
//! code and reason. Every file that opens takes an edit, saves in every format, and its `.docx`
//! reopens with the same text.
use senko_docs_engine::document::SAVE_FORMATS;
use senko_docs_engine::{DocsDocument, ErrorCode};
use serde_json::{Value, json};

fn docs(rel: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs").join(rel)
}

fn cases() -> Vec<Value> {
    let text = std::fs::read_to_string(docs("wordcraft/cases.json")).expect("cases.json");
    serde_json::from_str::<Value>(&text).expect("json")["cases"].as_array().expect("cases").clone()
}

fn open(case: &Value) -> senko_docs_engine::Result<DocsDocument> {
    let file = case["file"].as_str().expect("file");
    let name = file.rsplit('/').next().expect("name");
    DocsDocument::open(name, &std::fs::read(docs(file)).expect(file), case["password"].as_str())
}

fn body_text(document: &mut DocsDocument) -> String {
    let revision = document.revision();
    let text = document.run(revision, "document.text", json!({})).expect("text");
    assert_eq!(text["revision"], revision, "a query keeps the revision");
    text["result"]["text"].as_str().expect("text").to_string()
}

fn code_name(code: ErrorCode) -> String {
    serde_json::to_value(code).expect("code").as_str().expect("str").to_string()
}

#[test]
fn every_file_opens_or_is_refused_as_pinned() {
    let cases = cases();
    // Every fixture and edge package is listed.
    for folder in ["fixtures", "edge"] {
        for entry in std::fs::read_dir(docs(folder)).expect(folder).flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".docx") {
                let file = format!("{folder}/{name}");
                assert!(cases.iter().any(|c| c["file"] == file.as_str()), "{file} isn't in cases.json");
            }
        }
    }
    for case in &cases {
        let file = case["file"].as_str().expect("file");
        match open(case) {
            Ok(mut document) => {
                assert_eq!(case["expect"], "opened", "{file} opened");
                assert_eq!(body_text(&mut document), case["text"].as_str().expect("text"), "{file}");
                assert_eq!(document.is_encrypted(), case["password"].is_string(), "{file}");
            }
            Err(error) => {
                assert_eq!(json!(code_name(error.code)), case["error"], "{file}: {}", error.message);
                let reason = serde_json::to_value(error.reason).expect("reason");
                assert_eq!(reason, case["reason"], "{file}: {}", error.message);
            }
        }
    }
}

#[test]
fn files_that_open_edit_save_in_every_format_and_reopen() {
    for case in cases().iter().filter(|c| c["expect"] == "opened") {
        let file = case["file"].as_str().expect("file");
        let mut document = open(case).expect(file);
        let before = body_text(&mut document);
        document.run(1, "caret.docEnd", json!({})).expect("end");
        document.run(1, "text.insert", json!({"text": " Senko"})).expect(file);
        assert_eq!(document.revision(), 2, "{file}");
        let edited = body_text(&mut document);
        assert!(edited.len() > before.len(), "{file}: the edit shows");
        for format in SAVE_FORMATS {
            let saved = document.save_as(format).unwrap_or_else(|e| panic!("{file} as {format}: {}", e.message));
            assert!(!saved.bytes.is_empty(), "{file} as {format}");
            match *format {
                "pdf" => assert!(saved.bytes.starts_with(b"%PDF"), "{file} as pdf"),
                "docx" => {
                    let password = case["password"].as_str();
                    assert_eq!(saved.encrypted, password.is_some(), "{file}: a password is kept on .docx");
                    let mut again = DocsDocument::open("again.docx", &saved.bytes, password).expect(file);
                    assert_eq!(body_text(&mut again), edited, "{file}: the saved .docx reopens with the edit");
                }
                other => {
                    assert!(!saved.encrypted);
                    let mut again = DocsDocument::open(&format!("again.{other}"), &saved.bytes, None)
                        .unwrap_or_else(|e| panic!("{file} as {other} reopens: {}", e.message));
                    assert!(body_text(&mut again).contains("Senko"), "{file} as {other}");
                }
            }
        }
    }
}
