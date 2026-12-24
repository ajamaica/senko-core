//! Docs' AI features over WordCraft's model (design §7.3 D3): block ids, Markdown read, export
//! and import, the agent's edit operations, Draft with Senko's context and result insertion, and
//! the document operations behind the `senko-docs` tool. The rules are Senko's own; the notes
//! for `src/shared/docs/SPEC.md` say where they differ from the old Swift and Kotlin engine.
//!
//! The body is `Document::body`: WordCraft keeps the last section's properties apart
//! (`Document::last_section`), so every top-level block is addressable. A block is a paragraph or
//! a table; content WordCraft keeps but Senko can't edit (pictures, charts, shapes, fields, notes,
//! comments, equations) sits in paragraphs as inline objects with a label.
pub mod canonical;
pub mod carry;
pub mod direction;
pub mod draft;
pub mod edits;
pub mod ids;
pub mod import;
pub mod labels;
pub mod markdown;
pub mod read;
pub mod symbols;
pub mod tools;

use wordcraft_doc::para::OBJ;
use wordcraft_doc::{Block, CharProps, Document, InlineObject, Paragraph};

/// Whether a block is a table.
pub fn is_table(block: &Block) -> bool {
    matches!(block, Block::Table(_))
}

/// A list paragraph's list: its numbering (direct, else from its style), when the document
/// defines that list's level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListInfo {
    pub num: u32,
    pub level: u8,
    pub bullet: bool,
}

pub fn list_info(doc: &Document, p: &Paragraph) -> Option<ListInfo> {
    let numbering = p.props.numbering.or_else(|| doc.styles.resolve_para(&p.props).numbering)?;
    if numbering.num == 0 {
        return None;
    }
    let level = doc.numbering.level(numbering.num, numbering.level)?;
    Some(ListInfo { num: numbering.num, level: numbering.level, bullet: level.format == wordcraft_doc::section::NumFormat::Bullet })
}

/// A length in points on the twip grid (1/20 pt), as a `.docx` holds it and as WordCraft reads it
/// back. Lengths Senko puts in a document are snapped to it, so a block is the same block, with
/// the same id, once the file is saved and opened again.
pub fn on_twips(points: f32) -> f32 {
    (wordcraft_geom::to_twips(points) as f64 / 20.0) as f32
}

/// The first `limit` code points of `text`.
pub fn cut(text: &str, limit: usize) -> &str {
    match text.char_indices().nth(limit) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

/// The last `limit` code points of `text`.
pub fn cut_end(text: &str, limit: usize) -> &str {
    let count = text.chars().count();
    if count <= limit {
        return text;
    }
    match text.char_indices().nth(count - limit) {
        Some((at, _)) => &text[at..],
        None => "",
    }
}

/// A stretch of a paragraph: text of one run (no U+FFFC in it), or one inline object with the
/// formatting of its run.
#[derive(Clone, Copy, Debug)]
pub enum Piece<'a> {
    Text(&'a str, &'a CharProps),
    Object(&'a InlineObject, &'a CharProps),
}

/// The paragraph as text stretches and objects, in order.
pub fn pieces(p: &Paragraph) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut k = 0;
    for (range, props) in p.run_ranges() {
        let Some(text) = p.text.get(range) else { continue };
        let mut rest = text;
        while let Some(at) = rest.find(OBJ) {
            if at > 0 {
                out.push(Piece::Text(&rest[..at], props));
            }
            match p.objects.get(k) {
                // An alignment tab reads as the tab it shows.
                Some(InlineObject::PositionalTab { .. }) => out.push(Piece::Text("\t", props)),
                Some(object) => out.push(Piece::Object(object, props)),
                None => {}
            }
            k += 1;
            rest = &rest[at + OBJ.len_utf8()..];
        }
        if !rest.is_empty() {
            out.push(Piece::Text(rest, props));
        }
    }
    out
}

/// Every paragraph of a block in document order: the block itself, or a table's cells row by row
/// (tables nested in cells included).
pub fn paragraphs(block: &Block) -> Vec<&Paragraph> {
    let mut out = Vec::new();
    collect(block, &mut out, 0);
    out
}

/// Tables nest at most this deep for Senko's walks.
pub const MAX_DEPTH: usize = 32;

fn collect<'a>(block: &'a Block, out: &mut Vec<&'a Paragraph>, depth: usize) {
    match block {
        Block::Para(p) => out.push(p),
        Block::Table(t) if depth < MAX_DEPTH => {
            for cell in t.rows.iter().flat_map(|r| &r.cells) {
                for b in &cell.blocks {
                    collect(b, out, depth + 1);
                }
            }
        }
        Block::Table(_) => {}
    }
}
