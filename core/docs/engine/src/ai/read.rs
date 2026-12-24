//! What `senko-docs read` and `outline` show of a document, and the plain text its card previews.
use std::sync::Arc;

use serde_json::{Map, Value, json};
use wordcraft_doc::para::{COLUMN_BREAK, LINE_BREAK, PAGE_BREAK};
use wordcraft_doc::{Block, Document, Paragraph};

use super::markdown::{self, Numbers, Objects};
use super::{Piece, canonical, ids, list_info, paragraphs, pieces, symbols};

/// Section C: one block's text: its Markdown with chips, or `(empty)` when it exports nothing.
pub fn block_text(doc: &Document, block: &Block, numbers: &Numbers) -> String {
    markdown::block(doc, block, Objects::Chips, numbers).unwrap_or_else(|| "(empty)".into())
}

/// Section C: for each selected block, `<!-- b:ID -->`, its text and a blank line; one final
/// newline (empty text for no blocks).
pub fn markdown(doc: &Document, body: &[Arc<Block>], ids: &[String], selected: &[usize], numbers: &Numbers) -> String {
    selected.iter().map(|&i| format!("<!-- b:{} -->\n{}\n", ids[i], block_text(doc, &body[i], numbers))).collect::<Vec<_>>().join("\n")
}

/// `--format json`: `{"blocks":[{"id","block"}]}` with each block's canonical JSON.
pub fn json(doc: &Document, body: &[Arc<Block>], ids: &[String], selected: &[usize]) -> Value {
    let blocks: Vec<Value> = selected.iter().map(|&i| json!({"id": ids[i], "block": canonical::block(doc, &body[i])})).collect();
    json!({"blocks": blocks})
}

/// A paragraph's run text: objects and tracked deletions left out.
fn run_text(p: &Paragraph) -> String {
    let mut out = String::new();
    for piece in pieces(p) {
        if let Piece::Text(text, props) = piece
            && props.del.is_none()
        {
            out.push_str(&symbols::text(text, props.font.as_deref()));
        }
    }
    out
}

/// Tabs, line, page and column breaks each become a space.
fn spaced(text: &str) -> String {
    text.chars().map(|c| if matches!(c, '\t' | LINE_BREAK | PAGE_BREAK | COLUMN_BREAK | '\u{2028}') { ' ' } else { c }).collect()
}

/// `White_Space` trimmed from both ends.
pub fn trimmed(text: &str) -> &str {
    text.trim_matches(char::is_whitespace)
}

/// B.5: one entry per body block: `{id, type, style?, list?: {kind, level}, text}`, the text
/// spaced, trimmed and cut to 80 code points.
pub fn outline(doc: &Document, body: &[Arc<Block>]) -> Vec<Value> {
    let ids = ids::ids(body);
    body.iter()
        .zip(ids)
        .map(|(block, id)| {
            let mut entry = Map::new();
            entry.insert("id".into(), json!(id));
            let text = match &**block {
                Block::Para(p) => {
                    entry.insert("type".into(), json!("paragraph"));
                    if let Some(style) = &p.props.style {
                        entry.insert("style".into(), json!(style));
                    }
                    if let Some(list) = list_info(doc, p) {
                        entry.insert("list".into(), json!({"kind": if list.bullet { "bullet" } else { "number" }, "level": list.level}));
                    }
                    run_text(p)
                }
                Block::Table(t) => {
                    entry.insert("type".into(), json!("table"));
                    t.rows
                        .iter()
                        .map(|row| {
                            let cells: Vec<String> = row
                                .cells
                                .iter()
                                .map(|cell| cell.blocks.iter().flat_map(|b| paragraphs(b)).map(run_text).collect::<Vec<_>>().join(" "))
                                .collect();
                            cells.join("\t") + "\n"
                        })
                        .collect()
                }
            };
            entry.insert("text".into(), json!(super::cut(trimmed(&spaced(&text)), 80)));
            Value::Object(entry)
        })
        .collect()
}

/// The card's preview text (`src/shared/blocks/document/README.md`): every paragraph of the body,
/// those of table cells row by row, as run text with tabs and breaks as spaces; empty ones
/// skipped and the rest joined with single spaces.
pub fn plain_text(body: &[Arc<Block>]) -> String {
    body.iter().flat_map(|b| paragraphs(b)).map(|p| spaced(&run_text(p))).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}
