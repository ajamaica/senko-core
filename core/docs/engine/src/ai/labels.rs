//! Labels of the content Senko keeps but can't edit as text: the agent's `[[preserved: LABEL]]`
//! chips, protected blocks (SPEC D.7) and the outline. On WordCraft's model that content is an
//! inline object. Invisible markers (bookmarks, comment range starts, the two ends of a field whose
//! result is ordinary text) have no label.
use wordcraft_doc::graphic::GraphicKind;
use wordcraft_doc::para::{NoteKind, ShapeKind};
use wordcraft_doc::{Block, InlineObject, Paragraph};

use super::{Piece, paragraphs, pieces};

/// The label of an inline object, or `None` for an invisible marker.
pub fn object(o: &InlineObject) -> Option<String> {
    let with_alt = |noun: &str, alt: &str| if alt.is_empty() { noun.to_string() } else { format!("{noun}: {alt}") };
    Some(match o {
        InlineObject::Image { alt, .. } => with_alt("Image", alt),
        InlineObject::Graphic { alt, graphic, .. } => match graphic.kind {
            GraphicKind::Chart => with_alt("Chart", alt),
            GraphicKind::Diagram => with_alt("Diagram", alt),
        },
        InlineObject::Shape { kind, story, .. } => {
            if o.ink().is_some() {
                "Ink".into()
            } else if story.is_some() || *kind == ShapeKind::TextBox {
                "Text box".into()
            } else {
                "Shape".into()
            }
        }
        InlineObject::Group { canvas, .. } => if canvas.is_some() { "Drawing canvas" } else { "Group" }.into(),
        InlineObject::Field { result, .. } => text_or(result, "Field"),
        InlineObject::NoteRef { kind: NoteKind::Footnote, .. } => "Footnote".into(),
        InlineObject::NoteRef { kind: NoteKind::Endnote, .. } => "Endnote".into(),
        // WordCraft writes the comment's reference where its range ends.
        InlineObject::CommentEnd { .. } => "Comment".into(),
        InlineObject::Equation { .. } => "Equation".into(),
        InlineObject::Ruby { base, .. } => text_or(base, "Ruby"),
        InlineObject::Opaque { text, xml, .. } => {
            let shown = if text.is_empty() { visible_text(xml) } else { text.clone() };
            text_or(&shown, "Content")
        }
        InlineObject::FieldStart { .. }
        | InlineObject::FieldEnd
        | InlineObject::BookmarkStart { .. }
        | InlineObject::BookmarkEnd { .. }
        | InlineObject::CommentStart { .. } => return None,
    })
}

fn text_or(text: &str, fallback: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() { fallback.into() } else { trimmed.into() }
}

/// Whether the object is a picture: Markdown writes it as `![ALT]()`, not as a chip.
pub fn is_picture(o: &InlineObject) -> bool {
    matches!(o, InlineObject::Image { .. })
}

/// The label of tracked changes (SPEC D.7).
pub const TRACKED_CHANGE: &str = "Tracked change";
/// The label of a citation manager's field (Zotero, Mendeley, EndNote: `ADDIN`; Word's own
/// `CITATION` and `BIBLIOGRAPHY`).
pub const CITATION: &str = "Citation";
/// The label of any other field whose result is ordinary text.
pub const FIELD: &str = "Field";

/// The label of a field from its code.
pub fn field_label(instr: &str) -> &'static str {
    let code = instr.trim_start().to_ascii_uppercase();
    if ["ADDIN", "CITATION", "BIBLIOGRAPHY"].iter().any(|k| code.starts_with(k)) { CITATION } else { FIELD }
}

/// Whether the formatting carries a tracked change (insertion, deletion or formatting change).
pub fn is_tracked(props: &wordcraft_doc::CharProps) -> bool {
    props.ins.is_some() || props.del.is_some() || props.fmt_change.is_some()
}

/// The fields open around the walk: their labels, innermost last. A field whose result is
/// ordinary text can span paragraphs, so the walk carries them from block to block.
#[derive(Clone, Debug, Default)]
pub struct OpenFields(pub Vec<&'static str>);

/// SPEC D.7: the label of the first content in `p`, in document order, that makes it protected:
/// a picture or labelled object, a tracked change (on a run or the paragraph), or a field (its
/// markers, or text inside it). `open` is updated as the field markers go by.
fn scan(p: &Paragraph, open: &mut OpenFields, found: &mut Option<String>) {
    let set = |label: &str, found: &mut Option<String>| {
        if found.is_none() {
            *found = Some(label.to_string());
        }
    };
    if let Some(top) = open.0.last() {
        set(top, found);
    }
    if p.props.fmt_change.is_some() || p.props.num_change.is_some() || is_tracked(&p.mark) {
        set(TRACKED_CHANGE, found);
    }
    for piece in pieces(p) {
        match piece {
            Piece::Text(_, props) => {
                if is_tracked(props) {
                    set(TRACKED_CHANGE, found);
                } else if let Some(top) = open.0.last() {
                    set(top, found);
                }
            }
            Piece::Object(o, props) => {
                if is_tracked(props) {
                    set(TRACKED_CHANGE, found);
                }
                match o {
                    InlineObject::FieldStart { instr, .. } => {
                        let label = field_label(instr);
                        set(label, found);
                        open.0.push(label);
                    }
                    InlineObject::FieldEnd => {
                        set(open.0.last().copied().unwrap_or(FIELD), found);
                        open.0.pop();
                    }
                    _ => {
                        if let Some(label) = object(o) {
                            set(&label, found);
                        }
                    }
                }
            }
        }
    }
}

/// The protection label of each body block (SPEC D.7), `None` for an editable one: the first
/// picture, labelled object, tracked change or field content of a paragraph, or of a table's cells
/// row by row.
pub fn protection(body: &[std::sync::Arc<Block>]) -> Vec<Option<String>> {
    let mut open = OpenFields::default();
    body.iter()
        .map(|block| {
            let mut found = None;
            for p in paragraphs(block) {
                scan(p, &mut open, &mut found);
            }
            found
        })
        .collect()
}

/// The fields open at the start of body block `index`.
pub fn open_fields_before(body: &[std::sync::Arc<Block>], index: usize) -> OpenFields {
    let mut open = OpenFields::default();
    let mut ignored = None;
    for block in body.iter().take(index) {
        for p in paragraphs(block) {
            scan(p, &mut open, &mut ignored);
        }
    }
    open
}

/// The text inside `w:t` elements of kept XML: a start tag `<w:t` followed by `>`, `/` or XML
/// white space, with the five predefined entities decoded.
pub fn visible_text(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(open) = rest.find("<w:t") {
        rest = &rest[open + 4..];
        let Some(first) = rest.chars().next() else { break };
        if !matches!(first, '>' | '/' | ' ' | '\t' | '\n' | '\r') {
            continue;
        }
        let Some(close) = rest.find('>') else { break };
        if rest[..close].ends_with('/') {
            rest = &rest[close + 1..];
            continue;
        }
        let Some(end) = rest.find("</w:t>") else { break };
        if end > close {
            out.push_str(&rest[close + 1..end]);
        }
        rest = &rest[end + 6..];
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The visible-text cases the old engine's labels pinned that still apply: WordCraft keeps no XML
    /// element as such, but an opaque object's label is its kept XML's text.
    #[test]
    fn visible_text_reads_w_t_elements() {
        let cases = [
            ("<w:hyperlink r:id=\"r1\"><w:r><w:t>Senko &amp; co</w:t></w:r></w:hyperlink>", "Senko & co"),
            ("<w:ins><w:r><w:t xml:space=\"preserve\"/></w:r><w:r><w:t>ok</w:t></w:r></w:ins>", "ok"),
            ("<w:hyperlink><w:r><w:t xml:space=\"preserve\">a b</w:t></w:r></w:hyperlink>", "a b"),
            ("<w:hyperlink><w:r><w:t\nxml:space=\"preserve\">x</w:t></w:r></w:hyperlink>", "x"),
            ("<w:hyperlink><w:r><w:t\txml:space=\"preserve\">y</w:t></w:r></w:hyperlink>", "y"),
            ("<w:hyperlink><w:r><w:t\r\nxml:space=\"preserve\">z</w:t></w:r></w:hyperlink>", "z"),
            ("<w:r><w:tab/><w:pict/></w:r>", ""),
        ];
        for (xml, want) in cases {
            assert_eq!(visible_text(xml), want, "{xml:?}");
        }
        let opaque = |xml: &str| InlineObject::Opaque { format: "docx".into(), xml: xml.into(), text: String::new() };
        assert_eq!(object(&opaque("<w:r><w:tab/><w:pict/></w:r>")).as_deref(), Some("Content"));
        assert_eq!(object(&opaque("<w:hyperlink><w:r><w:t>a b</w:t></w:r></w:hyperlink>")).as_deref(), Some("a b"));
    }

    #[test]
    fn markers_have_no_label() {
        assert_eq!(object(&InlineObject::BookmarkStart { name: "x".into() }), None);
        assert_eq!(object(&InlineObject::CommentStart { id: 0 }), None);
        assert_eq!(object(&InlineObject::FieldEnd), None);
        assert_eq!(object(&InlineObject::CommentEnd { id: 0 }).as_deref(), Some("Comment"));
        let field = InlineObject::Field { instr: "PAGE".into(), result: " 3 ".into(), locked: false, code: false };
        assert_eq!(object(&field).as_deref(), Some("3"));
        let empty = InlineObject::Field { instr: "PAGE".into(), result: String::new(), locked: false, code: false };
        assert_eq!(object(&empty).as_deref(), Some("Field"));
    }
}
