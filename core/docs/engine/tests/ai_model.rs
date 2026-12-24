//! AI rules checked on documents built in code: citations (fields whose result is ordinary text),
//! bookmarks, and links through the Markdown dialect.
use std::sync::Arc;

use senko_docs_engine::ErrorCode;
use senko_docs_engine::ai::{draft, edits, ids, import, labels, markdown, read};
use wordcraft_doc::{Block, CharProps, Document, InlineObject, Paragraph, Pos, para_block};

enum Part<'a> {
    Text(&'a str),
    Object(Box<InlineObject>),
}

fn paragraph(parts: Vec<Part<'_>>) -> Paragraph {
    let mut p = Paragraph::new();
    for part in parts {
        let at = p.text.len();
        match part {
            Part::Text(t) => {
                p.insert_text(at, t, &CharProps::default()).expect("text");
            }
            Part::Object(o) => p.insert_object(at, *o, &CharProps::default()).expect("object"),
        }
    }
    p
}

fn object(o: InlineObject) -> Part<'static> {
    Part::Object(Box::new(o))
}

fn field(instr: &str) -> Part<'static> {
    object(InlineObject::FieldStart { instr: instr.into(), locked: false, dirty: false })
}

fn document(paragraphs: Vec<Paragraph>) -> Document {
    let mut doc = Document::new();
    doc.body = paragraphs.into_iter().map(para_block).collect();
    doc
}

fn ops(json: serde_json::Value) -> Vec<edits::Op> {
    edits::parse(json.to_string().as_bytes()).expect("ops")
}

#[test]
fn citations_are_protected_across_their_paragraphs() {
    use Part::*;
    let doc = document(vec![
        paragraph(vec![Text("Before")]),
        paragraph(vec![Text("As shown "), field(" ADDIN ZOTERO_ITEM {}"), Text("(Smith 2020)"), object(InlineObject::FieldEnd), Text(".")]),
        paragraph(vec![field("ADDIN ZOTERO_BIBL"), Text("Smith, J.")]),
        paragraph(vec![Text("Jones, K.")]),
        paragraph(vec![Text("Lee, M."), object(InlineObject::FieldEnd)]),
        paragraph(vec![field("TOC \\o"), Text("Contents"), object(InlineObject::FieldEnd)]),
        paragraph(vec![Text("After")]),
    ]);
    let citation = Some(labels::CITATION.to_string());
    assert_eq!(
        labels::protection(&doc.body),
        vec![None, citation.clone(), citation.clone(), citation.clone(), citation, Some(labels::FIELD.to_string()), None]
    );
    let ids = ids::ids(&doc.body);
    for (i, op) in [(1, "replace"), (3, "delete"), (5, "replace")] {
        let request = if op == "replace" {
            ops(serde_json::json!([{"op": "replace", "id": ids[i], "markdown": "x"}]))
        } else {
            ops(serde_json::json!([{"op": "delete", "id": ids[i]}]))
        };
        let refused = edits::apply(&doc, &request).expect_err("protected");
        assert_eq!(refused.code, ErrorCode::ProtectedBlock, "{i}: {}", refused.message);
    }
    assert!(edits::apply(&doc, &ops(serde_json::json!([{"op": "delete", "id": ids[6]}]))).is_ok());
    // Read shows the citation's current text.
    assert_eq!(read::block_text(&doc, &doc.body[1], &senko_docs_engine::ai::markdown::Numbers::of(&doc)), "As shown (Smith 2020).");
    // Draft can't rewrite text inside a citation, but it can beside it.
    let at = |off: usize| Pos::body(1, off);
    let inside = draft::target(&doc, &at(14), &at(18), false).expect_err("protected");
    assert_eq!(inside.code, ErrorCode::ProtectedBlock);
    assert!(draft::target(&doc, &at(0), &at(5), false).is_ok());
    let middle = |off: usize| Pos::body(3, off);
    assert_eq!(draft::target(&doc, &middle(0), &middle(5), false).err().map(|e| e.code), Some(ErrorCode::ProtectedBlock));
}

#[test]
fn bookmarks_follow_their_text_through_a_replace_and_ranges_stay_whole() {
    use Part::*;
    let start = |n: &str| InlineObject::BookmarkStart { name: n.into() };
    let end = |n: &str| InlineObject::BookmarkEnd { name: n.into() };
    let doc = document(vec![
        paragraph(vec![Text("See "), object(start("plan")), Text("the plan"), object(end("plan")), Text(".")]),
        paragraph(vec![Text("A "), object(start("span")), Text("starts here")]),
        paragraph(vec![Text("and ends"), object(end("span")), Text(" here")]),
    ]);
    let ids = ids::ids(&doc.body);
    let edited =
        edits::apply(&doc, &ops(serde_json::json!([{"op": "replace", "id": ids[0], "markdown": "Read the plan now"}]))).expect("replace");
    let p = edited.doc.body[0].as_para().expect("para");
    assert_eq!(p.objects, vec![start("plan"), end("plan")], "kept around its text");
    assert_eq!(p.text.find('\u{FFFC}'), Some(5));
    let gone =
        edits::apply(&doc, &ops(serde_json::json!([{"op": "replace", "id": ids[0], "markdown": "Something else"}]))).expect("replace");
    assert!(gone.doc.body[0].as_para().expect("para").objects.is_empty(), "gone with its text");
    // Deleting the paragraph with a range's start moves the start to the next paragraph.
    let deleted = edits::apply(&doc, &ops(serde_json::json!([{"op": "delete", "id": ids[1]}]))).expect("delete");
    let next = deleted.doc.body[1].as_para().expect("para");
    assert_eq!(next.objects, vec![start("span"), end("span")]);
    assert_eq!(deleted.changed.len(), 1, "the paragraph that took the start changed");
}

#[test]
fn links_round_trip_through_markdown() {
    let doc = document(vec![]);
    let mut allocate = |_| None;
    let target = import::Target::of(&doc);
    let blocks = import::blocks("Go [here](https://a.b/c_\\(d\\)) or [*there*](#mark), not [x] (y).", &target, &mut allocate);
    let body: Vec<Arc<Block>> = blocks.into_iter().map(Arc::new).collect();
    let p = body[0].as_para().expect("para");
    let links: Vec<Option<&str>> = p.runs.iter().map(|r| r.props.link.as_deref()).collect();
    assert_eq!(links, vec![None, Some("https://a.b/c_(d)"), None, Some("#mark"), None]);
    assert_eq!(p.runs[1].props.style.as_deref(), Some("Hyperlink"));
    assert_eq!(markdown::export(&doc, &body), "Go [here](https://a.b/c_\\(d\\)) or [*there*](#mark), not \\[x\\] (y).\n");
}

/// E.3: a link's target may hold balanced parentheses, a title after it is not part of it, and
/// `<URL>` loses its angle brackets.
#[test]
fn link_targets_take_balanced_parentheses_and_leave_titles_out() {
    let doc = document(vec![]);
    let target = import::Target::of(&doc);
    let links = |markdown: &str| -> Vec<(String, Option<String>)> {
        let blocks = import::blocks(markdown, &target, &mut |_| None);
        let Block::Para(p) = &blocks[0] else { panic!("a paragraph") };
        p.run_ranges().map(|(range, props)| (p.text[range].to_string(), props.link.clone())).collect()
    };
    let wiki = "https://en.wikipedia.org/wiki/Rust_(programming_language)";
    assert_eq!(
        links(&format!("See [Rust]({wiki}) (the language).")),
        vec![("See ".into(), None), ("Rust".into(), Some(wiki.into())), (" (the language).".into(), None)]
    );
    assert_eq!(links("[a](https://a.b/c \"A (title)\")"), vec![("a".into(), Some("https://a.b/c".into()))]);
    assert_eq!(links("[a](https://a.b/c 'Title')"), vec![("a".into(), Some("https://a.b/c".into()))]);
    assert_eq!(links("[a](<https://a.b/c d>)"), vec![("a".into(), Some("https://a.b/c d".into()))]);
    // Escaped parentheses still read as before, and an unclosed target is no link.
    assert_eq!(links("[a](https://a.b/\\(c)"), vec![("a".into(), Some("https://a.b/(c".into()))]);
    assert_eq!(links("[a](https://a.b/(c"), vec![("[a](https://a.b/(c".into(), None)]);
    // The export escapes parentheses, so the target reads back exactly.
    let body: Vec<Arc<Block>> = import::blocks(&format!("[Rust]({wiki})"), &target, &mut |_| None).into_iter().map(Arc::new).collect();
    let exported = markdown::export(&doc, &body);
    assert_eq!(links(exported.trim_end()), vec![("Rust".into(), Some(wiki.into()))]);
}

/// "Markdown export": emphasis is nested, with the white space where it changes outside the
/// markers, so what is written reads back as the same formatting on the same text. Every
/// sequence of four runs over the eight combinations of bold, italic and strike, apart or not.
#[test]
fn exported_emphasis_reads_back_as_written() {
    let doc = document(vec![]);
    let target = import::Target::of(&doc);
    let props = |set: usize| CharProps {
        bold: (set & 1 != 0).then_some(true),
        italic: (set & 2 != 0).then_some(true),
        strike: (set & 4 != 0).then_some(true),
        ..CharProps::default()
    };
    // Per character that isn't a space: its formatting.
    let look = |p: &Paragraph| -> Vec<(char, usize)> {
        let mut out = Vec::new();
        for (range, props) in p.run_ranges() {
            let set = usize::from(props.bold == Some(true))
                | usize::from(props.italic == Some(true)) << 1
                | usize::from(props.strike == Some(true)) << 2;
            out.extend(p.text[range].chars().filter(|c| *c != ' ').map(|c| (c, set)));
        }
        out
    };
    for texts in [["a", "b", "c", "d"], ["a ", "b", " c", "d"], ["a ", " b ", "c", " d"], [" a", " ", "c ", "d "]] {
        for sets in 0..8usize.pow(4) {
            let mut p = Paragraph::new();
            for (i, text) in texts.iter().enumerate() {
                let at = p.text.len();
                p.insert_text(at, text, &props(sets >> (3 * i) & 7)).expect("insert");
            }
            let written = markdown::inline(&p, markdown::Objects::Omit);
            let blocks = import::blocks(&written, &target, &mut |_| None);
            let Some(Block::Para(read)) = blocks.first() else { panic!("{written:?} is no paragraph") };
            assert_eq!(read.text, p.text.trim(), "{written:?}");
            assert_eq!(look(read), look(&p), "{written:?}");
        }
    }
    // A marker stays open while the text keeps it.
    let mut p = Paragraph::new();
    for (text, set) in [("bold with ", 1), ("nested italic", 3), (" inside, ", 1), ("struck ", 4), ("bold", 5), (" text", 4)] {
        let at = p.text.len();
        p.insert_text(at, text, &props(set)).expect("insert");
    }
    assert_eq!(markdown::inline(&p, markdown::Objects::Omit), "**bold with *nested italic* inside,** ~~struck **bold** text~~");
}
