//! Senko patch 0003's typed-text marking (review M-3): typed East Asian text takes the host's East Asian language and
//! typed right-to-left text its right-to-left language, when the run has none. The host's languages are process-wide,
//! so this file is its own test binary with one test, and it sets them back when it ends.
use senko_docs_engine::DocsDocument;
use senko_docs_engine::fontneeds::set_languages;
use serde_json::{Value, json};

/// The props of every run of the body, in order.
fn runs(document: &mut DocsDocument) -> Vec<Value> {
    let inspected = document.inspect().expect("inspect");
    inspected["document"]["blocks"]
        .as_array()
        .expect("blocks")
        .iter()
        .flat_map(|b| b["runs"].as_array().cloned().unwrap_or_default())
        .map(|r| r["props"].clone())
        .collect()
}

#[test]
fn typed_east_asian_and_right_to_left_text_take_the_hosts_languages() {
    set_languages(br#"["en-US","ja-JP","fa-IR"]"#).expect("languages");
    let mut document = DocsDocument::create().expect("create");
    let mut revision = document.run(1, "text.insert", json!({"text": "Hi "})).expect("latin")["revision"].as_u64().expect("revision");
    revision = document.run(revision, "text.insert", json!({"text": "日本語"})).expect("cjk")["revision"].as_u64().expect("revision");
    document.run(revision, "text.insert", json!({"text": " سلام"})).expect("rtl");
    let props = runs(&mut document);
    assert!(props.iter().any(|p| p["langEa"] == "ja-JP"), "{props:?}");
    assert!(props.iter().any(|p| p["langBidi"] == "fa-IR"), "{props:?}");
    assert!(props.iter().all(|p| p["langEa"] != "en-US"), "Latin text isn't marked East Asian");

    // A host with no East Asian or right-to-left language marks nothing.
    set_languages(b"[]").expect("languages");
    let mut plain = DocsDocument::create().expect("create");
    plain.run(1, "text.insert", json!({"text": "日本 سلام"})).expect("typed");
    assert!(runs(&mut plain).iter().all(|p| p.get("langEa").is_none() && p.get("langBidi").is_none()));
}
