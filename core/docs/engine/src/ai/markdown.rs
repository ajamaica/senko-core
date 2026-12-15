//! Markdown export ("Export → Markdown", `senko-docs export --to md`, Draft's context and a
//! `.docx` attachment) and, with chips, the agent's reading of one block (SPEC C). Lossy by
//! design: only bold, italic and strikethrough set directly on runs survive.
use std::sync::Arc;

use wordcraft_doc::para::{COLUMN_BREAK, LINE_BREAK, PAGE_BREAK};
use wordcraft_doc::{Block, CharProps, Document, Paragraph, Table};

use super::{MAX_DEPTH, Piece, labels, list_info, pieces, symbols};

/// How objects other than pictures are written: left out (export) or as `[[preserved: LABEL]]`
/// chips (the agent's read).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Objects {
    Omit,
    Chips,
}

/// The Markdown export of `blocks`: each exported block separated from the one before by a blank
/// line, two list items by one newline; one final newline, or empty when nothing is exported.
pub fn export(doc: &Document, blocks: &[Arc<Block>]) -> String {
    let mut out = String::new();
    let mut previous_was_list = false;
    for block in blocks {
        let Some((text, is_list)) = block_markdown(doc, block, Objects::Omit) else { continue };
        if !out.is_empty() {
            out.push_str(if previous_was_list && is_list { "\n" } else { "\n\n" });
        }
        out.push_str(&text);
        previous_was_list = is_list;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// One block's Markdown, or `None` when it exports nothing.
pub fn block(doc: &Document, block: &Block, objects: Objects) -> Option<String> {
    block_markdown(doc, block, objects).map(|(text, _)| text)
}

fn block_markdown(doc: &Document, block: &Block, objects: Objects) -> Option<(String, bool)> {
    match block {
        Block::Para(p) => paragraph_markdown(doc, p, objects),
        Block::Table(t) => (!t.rows.is_empty()).then(|| (table_markdown(t, objects), false)),
    }
}

fn paragraph_markdown(doc: &Document, p: &Paragraph, objects: Objects) -> Option<(String, bool)> {
    if let Some(list) = list_info(doc, p) {
        let marker = if list.bullet { "- " } else { "1. " };
        return Some(("  ".repeat(list.level as usize) + marker + &inline(p, objects), true));
    }
    if is_page_break_only(p) {
        return Some(("---".into(), false));
    }
    let text = escape_line_start(inline(p, objects));
    if text.chars().all(|c| c == ' ' || c == '\t') {
        return None;
    }
    let prefix = match p.props.style.as_deref() {
        Some("Title" | "Heading1") => "# ",
        Some("Heading2") => "## ",
        Some("Heading3") => "### ",
        Some("Quote") => "> ",
        _ => "",
    };
    Some((prefix.to_string() + &text, false))
}

/// Text that is only page breaks (at least one); markers and other objects without a picture
/// don't count.
fn is_page_break_only(p: &Paragraph) -> bool {
    let mut saw_break = false;
    for piece in pieces(p) {
        match piece {
            Piece::Text(_, props) if props.del.is_some() => {}
            Piece::Text(text, _) => {
                if !text.chars().all(|c| c == PAGE_BREAK) {
                    return false;
                }
                saw_break = true;
            }
            Piece::Object(o, _) if labels::is_picture(o) => return false,
            Piece::Object(..) => {}
        }
    }
    saw_break
}

/// The inline Markdown being written: the open emphasis markers and the open link.
struct Writer<'a> {
    out: String,
    open: Vec<&'static str>,
    link: Option<&'a str>,
}

impl<'a> Writer<'a> {
    /// Closes the open markers in reverse order and opens `wanted`, when they differ.
    fn markers(&mut self, wanted: Vec<&'static str>) {
        if wanted != self.open {
            self.open.iter().rev().for_each(|m| self.out.push_str(m));
            wanted.iter().for_each(|m| self.out.push_str(m));
            self.open = wanted;
        }
    }

    /// Closes the open link (`](URL)`) and opens `wanted` (`[`), when they differ. Emphasis never
    /// crosses a link's brackets.
    fn link(&mut self, wanted: Option<&'a str>) {
        if wanted == self.link {
            return;
        }
        self.markers(Vec::new());
        if let Some(url) = self.link.take() {
            self.out.push_str("](");
            self.out.push_str(&link_target(url));
            self.out.push(')');
        }
        if wanted.is_some() {
            self.out.push('[');
        }
        self.link = wanted;
    }
}

/// A link's target in Markdown: `\`, `(` and `)` backslash-escaped, so the URL runs to the first
/// unescaped `)` (the import's rule) and comes back exactly. Links to a bookmark are `#NAME`.
pub fn link_target(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        if matches!(c, '\\' | '(' | ')') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Bold → `**`, italic → `*`, strike → `~~`, from the runs' own formatting, and hyperlinks as
/// `[TEXT](URL)`. Markers change only where the formatting changes; a link, a picture, a chip and
/// the end close them all. Tracked deletions are left out.
pub fn inline(p: &Paragraph, objects: Objects) -> String {
    let mut w = Writer { out: String::new(), open: Vec::new(), link: None };
    for piece in pieces(p) {
        match piece {
            Piece::Text(_, props) if props.del.is_some() => {}
            Piece::Text(text, props) => {
                let text = run_text(text, props.font.as_deref());
                if text.is_empty() {
                    continue;
                }
                w.link(props.link.as_deref());
                w.markers(markers(props));
                w.out.push_str(&text);
            }
            Piece::Object(o, props) if props.del.is_none() => {
                if let wordcraft_doc::InlineObject::Image { alt, .. } = o {
                    w.link(None);
                    w.markers(Vec::new());
                    w.out.push_str("![");
                    w.out.push_str(&escape(if alt.is_empty() { "image" } else { alt }));
                    w.out.push_str("]()");
                } else if objects == Objects::Chips
                    && let Some(label) = labels::object(o)
                {
                    w.link(None);
                    w.markers(Vec::new());
                    w.out.push_str(&chip(&label));
                }
            }
            Piece::Object(..) => {}
        }
    }
    w.link(None);
    w.markers(Vec::new());
    w.out
}

pub fn chip(label: &str) -> String {
    format!("[[preserved: {label}]]")
}

fn markers(props: &CharProps) -> Vec<&'static str> {
    let mut wanted = Vec::new();
    if props.bold == Some(true) {
        wanted.push("**");
    }
    if props.italic == Some(true) {
        wanted.push("*");
    }
    if props.strike == Some(true) {
        wanted.push("~~");
    }
    wanted
}

/// A line break becomes `<br>`, page and column breaks are dropped, tabs stay, a symbol font's
/// private-use character becomes its Unicode equivalent (or U+FFFD), and everything else is
/// escaped.
fn run_text(text: &str, font: Option<&str>) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            LINE_BREAK => out.push_str("<br>"),
            PAGE_BREAK | COLUMN_BREAK => {}
            c => push_escaped(&mut out, symbols::shown(c, font)),
        }
    }
    out
}

const ESCAPED: &[char] = &['\\', '*', '_', '`', '[', ']', '~', '<', '>', '|', '&'];

fn push_escaped(out: &mut String, c: char) {
    if ESCAPED.contains(&c) {
        out.push('\\');
    }
    out.push(c);
}

/// Backslash before `\ * _ ` [ ] ~ < > | &`, code point by code point.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    text.chars().for_each(|c| push_escaped(&mut out, c));
    out
}

/// A paragraph that starts like a heading, a list item or an ordered list item is escaped.
fn escape_line_start(text: String) -> String {
    match text.chars().next() {
        None => text,
        Some('#' | '-' | '+') => format!("\\{text}"),
        Some(_) => {
            let digits = text.chars().take_while(char::is_ascii_digit).count();
            if digits > 0 && text[digits..].starts_with('.') { format!("{}\\{}", &text[..digits], &text[digits..]) } else { text }
        }
    }
}

/// A GFM table: the first row is the header, then `---` in each column, then the other rows.
/// Every row has as many cells as the widest; a cell is its non-empty paragraphs (those of
/// tables nested in it too) joined with `<br>`.
fn table_markdown(t: &Table, objects: Objects) -> String {
    let width = t.rows.iter().map(|r| r.cells.len()).max().unwrap_or(1).max(1);
    let rows: Vec<Vec<String>> = t
        .rows
        .iter()
        .map(|row| {
            let mut cells: Vec<String> = row
                .cells
                .iter()
                .map(|cell| {
                    let mut texts = Vec::new();
                    for b in &cell.blocks {
                        cell_texts(b, objects, &mut texts, 0);
                    }
                    texts.join("<br>")
                })
                .collect();
            cells.resize(width, String::new());
            cells
        })
        .collect();
    let line = |cells: &[String]| format!("| {} |", cells.join(" | "));
    let mut lines = vec![line(&rows[0]), line(&vec!["---".to_string(); width])];
    lines.extend(rows[1..].iter().map(|r| line(r)));
    lines.join("\n")
}

fn cell_texts(block: &Block, objects: Objects, out: &mut Vec<String>, depth: usize) {
    match block {
        Block::Para(p) => {
            let text = inline(p, objects);
            if !text.is_empty() {
                out.push(text);
            }
        }
        Block::Table(t) if depth < MAX_DEPTH => {
            for b in t.rows.iter().flat_map(|r| &r.cells).flat_map(|c| &c.blocks) {
                cell_texts(b, objects, out, depth + 1);
            }
        }
        Block::Table(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordcraft_doc::para_block;

    fn run(text: &str, bold: bool, italic: bool) -> (String, CharProps) {
        (text.into(), CharProps { bold: bold.then_some(true), italic: italic.then_some(true), ..CharProps::default() })
    }

    fn paragraph(runs: &[(String, CharProps)]) -> Paragraph {
        let mut p = Paragraph::new();
        for (text, props) in runs {
            let at = p.text.len();
            p.insert_text(at, text, props).expect("insert");
        }
        p
    }

    #[test]
    fn markers_change_only_where_the_formatting_does() {
        let p = paragraph(&[run("a", false, false), run("b", true, false), run("c", true, true), run("d", true, false)]);
        assert_eq!(inline(&p, Objects::Omit), "a**b*****c*****d**");
        let escaped = paragraph(&[run("1. *x* <y> & z\nw\u{c}", false, false)]);
        assert_eq!(inline(&escaped, Objects::Omit), "1. \\*x\\* \\<y\\> \\& z<br>w");
    }

    #[test]
    fn export_separates_blocks_and_escapes_line_starts() {
        let doc = Document::new();
        let blocks = vec![
            para_block(paragraph(&[run("# not a heading", false, false)])),
            para_block(Paragraph::new()),
            para_block(paragraph(&[run("12. not a list", false, false)])),
            para_block(Paragraph::with_text("Title", CharProps::default()).styled("Heading2")),
            para_block(Paragraph::with_text("\u{c}", CharProps::default())),
        ];
        assert_eq!(export(&doc, &blocks), "\\# not a heading\n\n12\\. not a list\n\n## Title\n\n---\n");
        assert_eq!(export(&doc, &[]), "");
    }
}
