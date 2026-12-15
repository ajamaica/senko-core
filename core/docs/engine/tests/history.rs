//! Ask Senko's one Undo per message (phase 5): a history mark at Senko's first change, then a
//! squash of every step since into one "Senko Edit" step, or an unmark when nothing should fold.
use senko_docs_engine::document::EDIT_LABEL;
use senko_docs_engine::{Command, DocsDocument, ErrorCode};
use serde_json::{Value, json};

fn text(document: &mut DocsDocument) -> String {
    let revision = document.revision();
    document.run(revision, "document.text", json!({})).expect("text")["result"]["text"].as_str().expect("text").to_string()
}

fn typed(s: &str) -> Command {
    Command { id: "text.insert".into(), params: json!({"text": s}) }
}

/// One batch typing `s` at the caret: one "Senko Edit" undo step.
fn edit(document: &mut DocsDocument, s: &str) {
    let revision = document.revision();
    document.edit(revision, &[typed(s)]).expect("edit");
}

fn inspect(document: &mut DocsDocument) -> Value {
    document.inspect().expect("inspect")
}

fn undo(document: &mut DocsDocument) {
    let revision = document.revision();
    document.run(revision, "edit.undo", json!({})).expect("undo");
}

/// A document holding "Before." as its own undo step, so the steps under the mark can be checked.
fn before() -> DocsDocument {
    let mut document = DocsDocument::create().expect("create");
    document.run(1, "text.insert", json!({"text": "Before."})).expect("type");
    document
}

#[test]
fn a_squash_folds_every_step_since_the_mark_into_one_senko_edit() {
    let mut document = before();
    let marked = document.history_mark().expect("mark");
    assert_eq!(marked, json!({"revision": 2}));
    edit(&mut document, " One.");
    edit(&mut document, " Two.");
    assert_eq!(document.revision(), 4);
    let squashed = document.history_squash(4, None).expect("squash");
    assert_eq!(squashed, json!({"revision": 5, "squashed": 2}));
    assert_eq!(document.revision(), 5);
    let state = inspect(&mut document);
    assert_eq!((state["undo"].clone(), state["redo"].clone()), (json!(EDIT_LABEL), Value::Null));
    assert_eq!(text(&mut document), "Before. One. Two.");
    // One Undo takes the whole message back, to the document exactly as it was at the mark.
    undo(&mut document);
    assert_eq!(text(&mut document), "Before.");
    assert_eq!(inspect(&mut document)["redo"], json!(EDIT_LABEL));
    // The step under it is still the one before the mark.
    undo(&mut document);
    assert_eq!(text(&mut document), "");
    assert_eq!(inspect(&mut document)["undo"], Value::Null);
}

#[test]
fn a_squash_takes_its_label() {
    let mut document = before();
    document.history_mark().expect("mark");
    edit(&mut document, " One.");
    document.history_squash(3, Some("Rewrite")).expect("squash");
    assert_eq!(inspect(&mut document)["undo"], json!("Rewrite"));
    assert_eq!(document.history_mark().and_then(|_| document.history_squash(4, Some(""))).unwrap_err().code, ErrorCode::Invalid);
}

#[test]
fn a_squash_at_a_stale_revision_is_refused_and_changes_nothing() {
    let mut document = before();
    document.history_mark().expect("mark");
    edit(&mut document, " One.");
    edit(&mut document, " Two.");
    let stale = document.history_squash(3, None).unwrap_err();
    assert_eq!(stale.code, ErrorCode::Stale);
    assert_eq!(document.revision(), 4);
    // History unchanged: each edit is still its own step.
    undo(&mut document);
    assert_eq!(text(&mut document), "Before. One.");
    // The mark is kept, so the host can squash at the right revision.
    assert_eq!(document.history_squash(5, None).expect("squash")["squashed"], json!(1));
}

#[test]
fn a_squash_waits_for_a_prepared_edit() {
    let mut document = before();
    document.history_mark().expect("mark");
    edit(&mut document, " One.");
    document.prepare_edit(3, &[typed(" Two.")]).expect("prepare");
    assert_eq!(document.history_squash(3, None).unwrap_err().code, ErrorCode::Stale);
    document.cancel_edit().expect("cancel");
    assert_eq!(document.history_squash(3, None).expect("squash"), json!({"revision": 4, "squashed": 1}));
}

#[test]
fn a_mark_waits_for_a_prepared_edit() {
    let mut document = before();
    document.prepare_edit(2, &[typed(" Two.")]).expect("prepare");
    assert_eq!(document.history_mark().unwrap_err().code, ErrorCode::Stale);
}

#[test]
fn an_unmark_leaves_each_edit_its_own_step() {
    let mut document = before();
    document.history_mark().expect("mark");
    edit(&mut document, " One.");
    edit(&mut document, " Two.");
    document.history_unmark();
    assert_eq!(document.revision(), 4);
    assert_eq!(document.history_squash(4, None).unwrap_err().code, ErrorCode::Invalid, "the mark is gone");
    undo(&mut document);
    assert_eq!(text(&mut document), "Before. One.");
    undo(&mut document);
    assert_eq!(text(&mut document), "Before.");
    // Unmarking with no mark is fine too.
    document.history_unmark();
}

#[test]
fn a_squash_needs_a_mark() {
    let mut document = before();
    edit(&mut document, " One.");
    let refused = document.history_squash(3, None).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Invalid);
    assert_eq!(document.revision(), 3);
    // A squash uses the mark up.
    document.history_mark().expect("mark");
    edit(&mut document, " Two.");
    document.history_squash(4, None).expect("squash");
    assert_eq!(document.history_squash(5, None).unwrap_err().code, ErrorCode::Invalid);
}

#[test]
fn a_squash_with_nothing_since_the_mark_changes_nothing() {
    let mut document = before();
    document.history_mark().expect("mark");
    assert_eq!(document.history_squash(2, None).expect("squash"), json!({"revision": 2, "squashed": 0}));
    assert_eq!(inspect(&mut document)["undo"], json!("Typing"));
}

#[test]
fn a_mark_survives_inspect_reads_and_queries() {
    let mut document = before();
    document.history_mark().expect("mark");
    edit(&mut document, " One.");
    inspect(&mut document);
    text(&mut document);
    document.outline().expect("outline");
    edit(&mut document, " Two.");
    inspect(&mut document);
    assert_eq!(document.history_squash(4, None).expect("squash")["squashed"], json!(2));
}

#[test]
fn a_squash_is_exact_when_the_undo_limit_pushes_steps_out() {
    // WordCraft keeps 500 undo steps. Fill the stack, mark, then make more steps than an edit
    // snapshot can bring back, so the oldest steps (all before the mark) are pushed out.
    let mut document = DocsDocument::create().expect("create");
    for i in 0..510 {
        edit(&mut document, &format!("{} ", i % 10));
    }
    let at_mark = text(&mut document);
    let depth = |document: &mut DocsDocument| {
        let revision = document.revision();
        document.run(revision, "document.text", json!({})).expect("text");
        document.undo_depth()
    };
    let full = depth(&mut document);
    document.history_mark().expect("mark");
    for _ in 0..12 {
        edit(&mut document, "x");
    }
    let revision = document.revision();
    assert_eq!(document.history_squash(revision, None).expect("squash")["squashed"], json!(12));
    // The 12 oldest steps left the full stack for good; the 12 since the mark became one.
    assert_eq!(depth(&mut document), full - 12 + 1, "the steps since the mark became one");
    undo(&mut document);
    assert_eq!(text(&mut document), at_mark, "one Undo goes back to the mark");
    // The next Undo is the last step before the mark, not one of the folded ones.
    undo(&mut document);
    assert_eq!(text(&mut document), at_mark.strip_suffix("9 ").expect("last step"));
}
