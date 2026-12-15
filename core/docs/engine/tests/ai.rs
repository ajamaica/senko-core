//! The AI actions on an open document: undo steps, revisions, the caret after an agent edit,
//! section breaks kept through edits, and Draft's Keep.
use senko_docs_engine::DocsDocument;
use senko_docs_engine::agent::{KeepRequest, ReadRequest};
use senko_docs_engine::ai::draft;
use serde_json::{Value, json};

fn ids(document: &mut DocsDocument) -> Vec<String> {
    let read = document.read_blocks(&ReadRequest::default()).expect("read");
    read["ids"].as_array().expect("ids").iter().map(|i| i.as_str().expect("id").to_string()).collect()
}

fn inspect(document: &mut DocsDocument) -> Value {
    document.inspect().expect("inspect")
}

fn caret(document: &mut DocsDocument, block: usize, off: usize) {
    let pos = json!({"story": "body", "path": [block], "off": off});
    let revision = document.revision();
    document.run(revision, "select.range", json!({"anchor": pos, "focus": pos})).expect("caret");
}

#[test]
fn an_agent_edit_is_one_undo_step_and_moves_the_caret_with_its_block() {
    let mut document = DocsDocument::create().expect("create");
    let set = document.set_markdown(1, "One\n\nTwo\n\nThree").expect("markdown");
    assert_eq!((set["revision"].as_u64(), set["blocks"].as_u64()), (Some(2), Some(3)));
    caret(&mut document, 2, 2);
    let before = ids(&mut document);
    let ops = json!([{"op": "insert_after", "id": before[0], "markdown": "New"}]).to_string();
    let edited = document.agent_edit(2, ops.as_bytes()).expect("edit");
    assert_eq!(edited["revision"], json!(3));
    assert_eq!(edited["changed"].as_array().map(Vec::len), Some(1));
    assert_eq!(edited["plainText"], json!("One New Two Three"));
    let state = inspect(&mut document);
    assert_eq!(state["undo"], json!("Senko Edit"));
    assert_eq!(state["selection"]["focus"]["path"], json!([3]), "the caret moves with its block");
    assert_eq!(state["selection"]["focus"]["off"], json!(2));
    // Ids are positional: those after the insertion are stale now.
    let later = json!([{"op": "delete", "id": before[2]}]).to_string();
    let stale = document.agent_edit(3, later.as_bytes()).unwrap_err();
    assert_eq!((stale.code, stale.ids.len()), (senko_docs_engine::ErrorCode::StaleIds, 1), "{}", stale.message);
    document.run(3, "edit.undo", json!({})).expect("undo");
    assert_eq!(document.markdown().expect("markdown"), "One\n\nTwo\n\nThree\n");
    assert_eq!(ids(&mut document), before);
}

#[test]
fn an_edit_that_changes_nothing_keeps_the_revision() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "Plain").expect("markdown");
    let id = ids(&mut document)[0].clone();
    let ops = json!([{"op": "set_style", "id": id, "style": null}]).to_string();
    let edited = document.agent_edit(2, ops.as_bytes()).expect("edit");
    assert_eq!(edited["revision"], json!(2));
    assert_eq!(document.revision(), 2);
}

#[test]
fn section_breaks_survive_replace_and_delete() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "A\n\nB\n\nC").expect("markdown");
    caret(&mut document, 1, 1);
    document.run(2, "layout.break", json!({"kind": "nextPage"})).expect("section break");
    let sections = |d: &DocsDocument| d.document().sections().len();
    assert_eq!(sections(&document), 2);
    // B ends the first section; replacing it with a table keeps the break after the table.
    let ids_now = ids(&mut document);
    let revision = document.revision();
    let ops = json!([{"op": "replace", "id": ids_now[1], "markdown": "| x |\n|---|\n| 1 |"}]).to_string();
    document.agent_edit(revision, ops.as_bytes()).expect("replace");
    assert_eq!(sections(&document), 2);
    // Deleting the paragraph that ends the section moves the break to the paragraph before it,
    // or keeps an empty paragraph to end it.
    let ids_now = ids(&mut document);
    let with_break = document.document().sections()[0].0;
    let revision = document.revision();
    let ops = json!([{"op": "delete", "id": ids_now[with_break]}]).to_string();
    document.agent_edit(revision, ops.as_bytes()).expect("delete");
    assert_eq!(sections(&document), 2);
    // Draft's Keep over the paragraph that ends the section keeps the break too.
    let with_break = document.document().sections()[0].0;
    let request = draft::Request {
        instruction: Some("Rewrite.".into()),
        selection: Some(draft::Selection { anchor: json!({"block": 0, "off": 0}), focus: json!({"block": with_break, "off": 0}) }),
        ..draft::Request::default()
    };
    let asked = document.draft_request(&request).expect("request");
    let target: draft::Target = serde_json::from_value(asked["target"].clone()).expect("target");
    let revision = document.revision();
    document.draft_keep(revision, &KeepRequest { target, answer: "New text.".into() }).expect("keep");
    assert_eq!(sections(&document), 2);
}

#[test]
fn keep_replaces_the_selected_characters_in_their_look() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "We ship in May.\n\nNext.").expect("markdown");
    let request = draft::Request {
        action: Some("rewrite".into()),
        selection: Some(draft::Selection { anchor: json!({"block": 0, "off": 3}), focus: json!({"block": 0, "off": 7}) }),
        ..draft::Request::default()
    };
    let asked = document.draft_request(&request).expect("request");
    assert_eq!((asked["mode"].as_str(), asked["selected"].as_str()), (Some("inline"), Some("ship")));
    let target: draft::Target = serde_json::from_value(asked["target"].clone()).expect("target");
    let kept = document.draft_keep(2, &KeepRequest { target: target.clone(), answer: "```\n**sell**\n```".into() }).expect("keep");
    assert_eq!(kept["revision"], json!(3));
    assert_eq!(kept["selection"]["focus"]["off"], json!(7));
    assert_eq!(document.markdown().expect("markdown"), "We **sell** in May.\n\nNext.\n");
    assert_eq!(inspect(&mut document)["undo"], json!("Draft with Senko"));
    // The same target again: its block changed.
    let again = document.draft_keep(3, &KeepRequest { target, answer: "x".into() }).unwrap_err();
    assert_eq!(again.message, draft::CHANGED_MESSAGE);
}
