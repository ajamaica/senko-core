//! The layout cap on ordinary documents: many short paragraphs, as in a long list. Each package
//! is refused before WordCraft reads it once its markup holds more than `MAX_LAYOUT_UNITS`.
use std::io::Write;

use senko_docs_engine::policy::markup::{PARAGRAPH_UNITS, RUN_UNITS};
use senko_docs_engine::policy::{self, MAX_LAYOUT_UNITS};
use senko_docs_engine::{ErrorCode, Reason};

/// A .docx of `paragraphs` paragraphs, each one run holding `text`.
fn docx(paragraphs: usize, text: &str) -> Vec<u8> {
    let body: String = (0..paragraphs).map(|_| format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>")).collect();
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
    );
    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    let parts = [
        (
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#.to_string(),
        ),
        (
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#.to_string(),
        ),
        ("word/document.xml", document),
    ];
    for (name, body) in parts {
        out.start_file(name, options).expect("start");
        out.write_all(body.as_bytes()).expect("write");
    }
    out.finish().expect("finish").into_inner()
}

#[test]
fn a_long_list_is_refused_once_it_passes_the_layout_cap() {
    let text = "Buy coffee beans";
    let per_paragraph = text.len() as u64 + PARAGRAPH_UNITS + RUN_UNITS;
    let small = docx(100, text);
    let counts = policy::package_counts(&small, false).expect("counts");
    assert_eq!((counts.paragraphs, counts.runs, counts.text), (100, 100, 100 * text.len() as u64));
    assert_eq!(counts.units(), 100 * per_paragraph);
    // Just under the cap: checked, and read by WordCraft.
    let fits = (MAX_LAYOUT_UNITS / per_paragraph) as usize;
    assert!(policy::check_input("list.docx", &docx(fits, text)).is_ok());
    // Over it: refused before WordCraft reads it.
    let refused = policy::check_input("list.docx", &docx(fits + 1, text)).unwrap_err();
    assert_eq!((refused.code, refused.reason), (ErrorCode::Limit, Some(Reason::Layout)));
}
