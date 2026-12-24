//! Markdown export ("Export → Markdown", `senko-docs export --to md`, Draft's context and a
//! `.docx` attachment) and, with chips, the agent's reading of one block (SPEC C). Lossy by
//! design: of the formatting, only bold, italic and strikethrough set directly on runs survive,
//! and the code blocks and code spans the import makes.
use std::collections::HashMap;
use std::sync::Arc;

use wordcraft_doc::numbering::{Counters, Level, Numbering};
use wordcraft_doc::para::{COLUMN_BREAK, LINE_BREAK, PAGE_BREAK};
use wordcraft_doc::section::NumFormat;
use wordcraft_doc::styles::StyleSheet;
use wordcraft_doc::{Block, CharProps, Document, Paragraph, Table};

use super::{MAX_DEPTH, Piece, import, labels, list_info, paragraphs, pieces, symbols};

/// How objects other than pictures are written: left out (export) or as `[[preserved: LABEL]]`
/// chips (the agent's read).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Objects {
    Omit,
    Chips,
}

/// The number each numbered list item of a document shows, counted as WordCraft lays the lists
/// out: start numbers, restarts and lists that go on after other blocks included. Counted once
/// for an export or a read, over the whole body (table cells too, whose items count).
pub struct Numbers(HashMap<usize, u32>);

impl Numbers {
    pub fn of(doc: &Document) -> Numbers {
        let numbering = counted(&doc.numbering);
        let mut counters = Counters::default();
        let mut numbers = HashMap::new();
        for p in doc.body.iter().flat_map(|b| paragraphs(b)) {
            let list = p.props.numbering.or_else(|| doc.styles.resolve_para(&p.props).numbering).filter(|n| n.num != 0);
            if let Some(list) = list
                && let Some((label, _)) = counters.next_label(&numbering, list.num, list.level)
                && let Ok(number) = label.parse()
            {
                numbers.insert(Self::key(p), number);
            }
        }
        Numbers(numbers)
    }

    fn key(p: &Paragraph) -> usize {
        std::ptr::from_ref(p) as usize
    }

    /// The number of a numbered item of the document's body; 1 for any other paragraph.
    fn of_item(&self, p: &Paragraph) -> u32 {
        self.0.get(&Self::key(p)).copied().unwrap_or(1)
    }
}

/// The [`Numbers`] of a document, kept from one read or export to the next: counting them walks
/// every paragraph through every list, which paging through a long document would pay again for
/// each page. They are counted again only when what they depend on is no longer the same: the
/// body's blocks (the very blocks, which the cache holds, so none is changed in place), the
/// numbering or the styles.
#[derive(Default)]
pub struct NumbersCache {
    counted: Option<Counted>,
    counts: u64,
}

struct Counted {
    body: Vec<Arc<Block>>,
    numbering: Arc<Numbering>,
    styles: Arc<StyleSheet>,
    numbers: Numbers,
}

impl NumbersCache {
    pub fn of(&mut self, doc: &Document) -> &Numbers {
        let current = self.counted.as_ref().is_some_and(|counted| {
            counted.body.len() == doc.body.len()
                && counted.body.iter().zip(doc.body.iter()).all(|(a, b)| Arc::ptr_eq(a, b))
                && counted.numbering == doc.numbering
                && counted.styles == doc.styles
        });
        if !current {
            self.counts += 1;
            self.counted = None;
        }
        &self
            .counted
            .get_or_insert_with(|| Counted {
                body: doc.body.to_vec(),
                numbering: doc.numbering.clone(),
                styles: doc.styles.clone(),
                numbers: Numbers::of(doc),
            })
            .numbers
    }

    /// How many times the numbers were counted so far.
    pub fn counts(&self) -> u64 {
        self.counts
    }
}

/// `numbering` with every numbered level's label reduced to its own counter in decimal, so the
/// label WordCraft's counters give is the item's number whatever the list shows (`c)`, `iv.`,
/// `2.1.3`). The starts, restarts and overrides that decide the count stay.
fn counted(numbering: &Numbering) -> Numbering {
    let mut counted = numbering.clone();
    let plain = |index: usize, level: &mut Level| {
        if !matches!(level.format, NumFormat::Bullet | NumFormat::None) {
            level.format = NumFormat::Decimal;
            level.text = format!("%{}", index + 1);
            level.legal = false;
        }
    };
    for list in &mut counted.abstracts {
        list.levels.iter_mut().enumerate().for_each(|(index, level)| plain(index, level));
    }
    for num in &mut counted.nums {
        num.level_overrides.iter_mut().for_each(|(index, level)| plain(*index as usize, level));
    }
    counted
}

/// A paragraph that continues a list item (E.5 "Loose items"): in the `ListParagraph` style, with
/// no list of its own.
fn is_loose(doc: &Document, p: &Paragraph) -> bool {
    p.props.style.as_deref() == Some("ListParagraph") && list_info(doc, p).is_none() && code_line(p).is_none()
}

/// For each block, the list that goes on after it: the `num` of the first list item that follows
/// with only code lines and loose paragraphs in between (itself, for a list item).
fn lists_after(doc: &Document, blocks: &[Arc<Block>]) -> Vec<Option<u32>> {
    let mut after = vec![None; blocks.len() + 1];
    for (at, block) in blocks.iter().enumerate().rev() {
        after[at] = match block.as_para() {
            Some(p) => match list_info(doc, p) {
                Some(list) => Some(list.num),
                None if code_line(p).is_some() || is_loose(doc, p) => after[at + 1],
                None => None,
            },
            None => None,
        };
    }
    after
}

/// `text` with every line that isn't empty indented by `width` spaces.
fn indented(text: &str, width: usize) -> String {
    let indent = " ".repeat(width);
    text.split('\n').map(|line| if line.is_empty() { String::new() } else { format!("{indent}{line}") }).collect::<Vec<_>>().join("\n")
}

/// The Markdown export of `blocks`: each exported block separated from the one before by a blank
/// line, two list items by one newline; one final newline, or empty when nothing is exported.
pub fn export(doc: &Document, blocks: &[Arc<Block>]) -> String {
    export_numbered(doc, blocks, &Numbers::of(doc))
}

/// [`export`] with the document's numbers already counted.
pub fn export_numbered(doc: &Document, blocks: &[Arc<Block>], numbers: &Numbers) -> String {
    let lists_after = lists_after(doc, blocks);
    let mut out = String::new();
    let mut previous_was_list = false;
    // The last list item's list and the indent of its text, while only blocks of that item
    // (code blocks and loose paragraphs) have followed it.
    let mut item: Option<(u32, usize)> = None;
    let mut at = 0;
    while at < blocks.len() {
        // The lines of a code block are one fence. The block ends with the line that has space
        // after it (E.2), so two code blocks in a row stay two fences.
        let mut code = Vec::new();
        for p in blocks[at..].iter().map_while(|b| b.as_para()) {
            let Some(line) = code_line(p) else { break };
            code.push(line);
            if p.props.space_after.is_some_and(|space| space != 0.0) {
                break;
            }
        }
        let (text, is_list) = if code.is_empty() {
            at += 1;
            let block = &blocks[at - 1];
            let Some((text, is_list)) = block_markdown(doc, block, Objects::Omit, numbers) else {
                item = None;
                continue;
            };
            let para = block.as_para();
            if para.is_some_and(is_quote) {
                // A quote's items have no blocks of their own.
                item = None;
                (text, is_list)
            } else if let Some(list) = para.and_then(|p| list_info(doc, p)) {
                // Its text starts after the marker: as far as the item's own blocks are indented.
                let marker = if list.bullet { 2 } else { para.map_or(1, |p| numbers.of_item(p)).to_string().len() + 2 };
                item = Some((list.num, 2 * list.level as usize + marker));
                (text, is_list)
            } else if let Some((_, indent)) = item.filter(|_| para.is_some_and(|p| is_loose(doc, p))) {
                // A loose paragraph of the item, indented under its text (E.5).
                (indented(&text, indent), is_list)
            } else {
                item = None;
                (text, is_list)
            }
        } else {
            at += code.len();
            // A code block of an item whose list goes on after it is indented under the item's
            // text, so the list stays open and the next item keeps its place (E.2).
            match item {
                Some((num, indent)) if lists_after[at] == Some(num) => (indented(&fenced(&code), indent), false),
                _ => {
                    item = None;
                    (fenced(&code), false)
                }
            }
        };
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
pub fn block(doc: &Document, block: &Block, objects: Objects, numbers: &Numbers) -> Option<String> {
    block_markdown(doc, block, objects, numbers).map(|(text, _)| text)
}

fn block_markdown(doc: &Document, block: &Block, objects: Objects, numbers: &Numbers) -> Option<(String, bool)> {
    match block {
        Block::Para(p) => paragraph_markdown(doc, p, objects, numbers),
        Block::Table(t) => (!t.rows.is_empty()).then(|| (table_markdown(t, objects), false)),
    }
}

/// The text of a line of a code block, as the import makes them from a fence (E.2): a paragraph
/// with the code block's shading, no style and no list, whose text is all in the code font, with
/// no object and no break in it. Tracked deletions are left out.
pub fn code_line(p: &Paragraph) -> Option<String> {
    if p.props.shading != Some(import::CODE_BLOCK_SHADING) || p.props.style.is_some() || p.props.numbering.is_some() {
        return None;
    }
    let mut line = String::new();
    for piece in pieces(p) {
        match piece {
            Piece::Text(_, props) if props.del.is_some() => {}
            Piece::Text(text, props) if is_code(text, props) && props.link.is_none() => line.push_str(text),
            _ => return None,
        }
    }
    Some(line)
}

/// Text in the code font, with nothing a code span or a fence can't hold.
fn is_code(text: &str, props: &CharProps) -> bool {
    props.font.as_deref() == Some(import::CODE_FONT) && !text.contains([LINE_BREAK, PAGE_BREAK, COLUMN_BREAK])
}

/// The longest run of backticks in `text`.
fn backticks(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

/// Code lines in a fence of backticks, longer than any run of them in the code. The code is
/// written as it is: nothing is escaped and its indent stays.
fn fenced(lines: &[String]) -> String {
    let fence = "`".repeat(lines.iter().map(|l| backticks(l)).max().unwrap_or(0).max(2) + 1);
    format!("{fence}\n{}\n{fence}", lines.join("\n"))
}

/// Inline code as a code span: backticks, more than any run of them in the code, around the code
/// as it is. A space pads code that starts or ends with a backtick or with spaces on both sides
/// (the import takes one space off each side, E.3). In a table cell a `|` is written `\|`.
fn code_span(text: &str, cell: bool) -> String {
    let code = if cell { text.replace('|', "\\|") } else { text.to_string() };
    let ticks = "`".repeat(backticks(&code) + 1);
    let spaces = code.starts_with(' ') && code.ends_with(' ') && code.chars().any(|c| c != ' ');
    let pad = if code.starts_with('`') || code.ends_with('`') || spaces { " " } else { "" };
    format!("{ticks}{pad}{code}{pad}{ticks}")
}

fn paragraph_markdown(doc: &Document, p: &Paragraph, objects: Objects, numbers: &Numbers) -> Option<(String, bool)> {
    if let Some(line) = code_line(p) {
        return Some((fenced(&[line]), false));
    }
    if let Some(list) = list_info(doc, p) {
        let marker = if list.bullet { "- ".to_string() } else { format!("{}. ", numbers.of_item(p)) };
        // An item of a block quote is in the quote's style (E.2).
        let quote = if is_quote(p) { "> " } else { "" };
        return Some((quote.to_string() + &"  ".repeat(list.level as usize) + &marker + &inline(p, objects), true));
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
        Some("Quote") => &"> ".repeat(quote_depth(p)),
        _ => "",
    };
    Some((prefix.to_string() + &text, false))
}

fn is_quote(p: &Paragraph) -> bool {
    p.props.style.as_deref() == Some("Quote")
}

/// How deep a quote is nested: 1, and one more for each step of the import's indent (E.2).
fn quote_depth(p: &Paragraph) -> usize {
    let steps = p.props.indent_left.map_or(0.0, |indent| indent / import::NESTED_QUOTE_INDENT);
    if steps.fract() == 0.0 && (1.0..import::MAX_QUOTE_DEPTH as f32).contains(&steps) { 1 + steps as usize } else { 1 }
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
/// `[TEXT](URL)`. Emphasis is nested ([`emphasized`]) and never crosses a link's brackets; a
/// picture and a chip end it too. Tracked deletions are left out.
pub fn inline(p: &Paragraph, objects: Objects) -> String {
    inline_in(p, objects, false)
}

/// [`inline`], in a table cell or not.
fn inline_in(p: &Paragraph, objects: Objects, cell: bool) -> String {
    let mut out = String::new();
    // The text since the last link bracket, picture or chip: each run's text and its markers.
    let mut stretch: Vec<(String, u8)> = Vec::new();
    let mut link: Option<&str> = None;
    fn flush(out: &mut String, stretch: &mut Vec<(String, u8)>, link: Option<&str>) {
        if stretch.is_empty() {
            return;
        }
        let text = emphasized(stretch);
        stretch.clear();
        match link {
            Some(url) => {
                out.push('[');
                out.push_str(&text);
                out.push_str("](");
                out.push_str(&link_target(url));
                out.push(')');
            }
            None => out.push_str(&text),
        }
    }
    for piece in pieces(p) {
        match piece {
            Piece::Text(_, props) if props.del.is_some() => {}
            Piece::Text(text, props) => {
                let code = props.shading == Some(import::CODE_SHADING) && is_code(text, props);
                let text = if code { code_span(text, cell) } else { run_text(text, symbols::font(props)) };
                if text.is_empty() {
                    continue;
                }
                if props.link.as_deref() != link {
                    flush(&mut out, &mut stretch, link);
                    link = props.link.as_deref();
                }
                stretch.push((text, markers(props)));
            }
            Piece::Object(o, props) if props.del.is_none() => {
                let written = if let wordcraft_doc::InlineObject::Image { alt, .. } = o {
                    Some(format!("![{}]()", escape(if alt.is_empty() { "image" } else { alt })))
                } else if objects == Objects::Chips {
                    labels::object(o).map(|label| chip(&label))
                } else {
                    None
                };
                if let Some(written) = written {
                    flush(&mut out, &mut stretch, link);
                    link = None;
                    out.push_str(&written);
                }
            }
            Piece::Object(..) => {}
        }
    }
    flush(&mut out, &mut stretch, link);
    out
}

/// The markers, outermost first when a run opens several at once and nothing later decides.
const MARKERS: [&str; 3] = ["**", "*", "~~"];
const BOLD: u8 = 1;
const ITALIC: u8 = 2;
const STRIKE: u8 = 4;

fn markers(props: &CharProps) -> u8 {
    let on = |value: Option<bool>, marker: u8| if value == Some(true) { marker } else { 0 };
    on(props.bold, BOLD) | on(props.italic, ITALIC) | on(props.strike, STRIKE)
}

/// Every nesting of the markers in `set`, each as marker indices from the outermost in.
fn nestings(set: u8) -> Vec<Vec<u8>> {
    let members: Vec<u8> = (0..3).filter(|m| set & (1 << m) != 0).collect();
    match members[..] {
        [] => vec![Vec::new()],
        [a] => vec![vec![a]],
        [a, b] => vec![vec![a, b], vec![b, a]],
        _ => vec![vec![0, 1, 2], vec![0, 2, 1], vec![1, 0, 2], vec![1, 2, 0], vec![2, 0, 1], vec![2, 1, 0]],
    }
}

/// How many markers are written going from the nesting `from` to `to`: those of `from` past
/// their common start are closed, then those of `to` opened. `None` when the import would read
/// them otherwise: with no white space between them, a closing and an opening `*` with only `**`
/// between are one run of asterisks, which reads as `**` pairs.
fn change(from: &[u8], to: &[u8], apart: bool) -> Option<usize> {
    let keep = from.iter().zip(to).take_while(|(a, b)| a == b).count();
    let (closed, opened) = (&from[keep..], &to[keep..]);
    let (italic, strike) = (ITALIC.trailing_zeros() as u8, STRIKE.trailing_zeros() as u8);
    if !apart
        && let Some(c) = closed.iter().position(|m| *m == italic)
        && let Some(o) = opened.iter().position(|m| *m == italic)
        && !closed[..c].contains(&strike)
        && !opened[..o].contains(&strike)
    {
        return None;
    }
    Some(closed.len() + opened.len())
}

/// Text stretches with their markers as nested emphasis, with as few markers as can be: a marker
/// stays open while the text keeps it (`**bold *and italic* bold**`), and one that must close
/// around another is opened again after it. A marker opens right before text and closes right
/// after it, so the white space where formatting changes is written outside the markers (a
/// delimiter next to a space is not one, for the import or for other Markdown readers).
fn emphasized(stretch: &[(String, u8)]) -> String {
    // Each part: white space, text that starts and ends with none, white space; and its markers.
    let mut parts: Vec<(String, &str, String, u8)> = Vec::new();
    let mut before = String::new();
    for (text, set) in stretch {
        let core = text.trim_matches(char::is_whitespace);
        if core.is_empty() {
            // White space alone decides no marker: it goes between its neighbours'.
            match parts.last_mut() {
                Some(last) => last.2.push_str(text),
                None => before.push_str(text),
            }
            continue;
        }
        let start = text.len() - text.trim_start_matches(char::is_whitespace).len();
        let lead = std::mem::take(&mut before) + &text[..start];
        parts.push((lead, core, text[start + core.len()..].to_string(), *set));
    }
    if parts.is_empty() {
        return before;
    }
    // The cheapest nesting for every part: `best[i][n]` is the fewest markers written up to part
    // `i` when it is nested as `options[i][n]`, and the nesting of part `i - 1` that gives it.
    let options: Vec<Vec<Vec<u8>>> = parts.iter().map(|p| nestings(p.3)).collect();
    let mut best: Vec<Vec<(usize, usize)>> = vec![options[0].iter().map(|n| (n.len(), 0)).collect()];
    for i in 1..parts.len() {
        let apart = !parts[i - 1].2.is_empty() || !parts[i].0.is_empty();
        let row = options[i]
            .iter()
            .map(|to| {
                let mut least = (usize::MAX, 0);
                for (n, from) in options[i - 1].iter().enumerate() {
                    if let Some(cost) = change(from, to, apart)
                        && best[i - 1][n].0 != usize::MAX
                        && best[i - 1][n].0 + cost < least.0
                    {
                        least = (best[i - 1][n].0 + cost, n);
                    }
                }
                least
            })
            .collect();
        best.push(row);
    }
    let last = parts.len() - 1;
    let mut chosen = vec![0; parts.len()];
    chosen[last] = (0..options[last].len()).min_by_key(|n| best[last][*n].0.saturating_add(options[last][*n].len())).unwrap_or(0);
    for i in (1..parts.len()).rev() {
        chosen[i - 1] = best[i][chosen[i]].1;
    }
    let mut out = String::new();
    let mut open: &[u8] = &[];
    for (i, (lead, core, trail, _)) in parts.iter().enumerate() {
        let to = &options[i][chosen[i]][..];
        let keep = open.iter().zip(to).take_while(|(a, b)| a == b).count();
        let closers: String = open[keep..].iter().rev().map(|m| MARKERS[*m as usize]).collect();
        // The white space before this text: after the markers that close, before those that open.
        let at = out.len() - out.chars().rev().take_while(|c| c.is_whitespace()).map(char::len_utf8).sum::<usize>();
        out.insert_str(at, &closers);
        out.push_str(lead);
        to[keep..].iter().for_each(|m| out.push_str(MARKERS[*m as usize]));
        out.push_str(core);
        out.push_str(trail);
        open = to;
    }
    let closers: String = open.iter().rev().map(|m| MARKERS[*m as usize]).collect();
    let at = out.len() - out.chars().rev().take_while(|c| c.is_whitespace()).map(char::len_utf8).sum::<usize>();
    out.insert_str(at, &closers);
    out
}

pub fn chip(label: &str) -> String {
    format!("[[preserved: {label}]]")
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

/// A paragraph that starts like a heading, a list item or an ordered list item (`1.` or `1)`) is
/// escaped.
fn escape_line_start(text: String) -> String {
    match text.chars().next() {
        None => text,
        Some('#' | '-' | '+') => format!("\\{text}"),
        Some(_) => {
            let digits = text.chars().take_while(char::is_ascii_digit).count();
            if digits > 0 && text[digits..].starts_with(['.', ')']) { format!("{}\\{}", &text[..digits], &text[digits..]) } else { text }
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
            let text = inline_in(p, objects, true);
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
        assert_eq!(inline(&p, Objects::Omit), "a**b*c*d**");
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
