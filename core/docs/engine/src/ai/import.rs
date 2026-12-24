//! Markdown import: the dialect the model writes (SPEC "Agent tool and Draft with Senko" E), into
//! WordCraft blocks. Works on code points. Linear in the input: every `]` search, every `(`'s
//! closing `)`, every code span's closing run and every closer's opener is found without rescanning.
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use wordcraft_doc::para::{LINE_BREAK, OBJ, PAGE_BREAK};
use wordcraft_doc::props::{Border, Borders, NumRef};
use wordcraft_doc::{Align, Block, CharProps, Paragraph, Rgb, Table};

pub const CODE_FONT: &str = "Courier New";
pub const CODE_SHADING: Rgb = Rgb(0xF3, 0xF4, 0xF6);
pub const CODE_BLOCK_SHADING: Rgb = Rgb(0xF5, 0xF5, 0xF5);
/// The space after the last line of a code block, points; its other lines have none.
pub const CODE_SPACE_AFTER: f32 = 6.0;
/// The left indent of a quote in a quote, points, for each level past the first.
pub const NESTED_QUOTE_INDENT: f32 = 24.0;
/// How deep quotes nest: deeper ones stay at this level.
pub const MAX_QUOTE_DEPTH: usize = 9;
pub const TABLE_HEADER_SHADING: Rgb = Rgb(0xF0, 0xF4, 0xF8);
pub const MAX_TABLE_ROWS: usize = 200;
pub const MAX_TABLE_COLUMNS: usize = 10;
/// The text width tables get without a document: Letter with 1-inch margins (9360 twips).
pub const DEFAULT_TEXT_WIDTH: f32 = 468.0;

/// What the target document offers the import.
#[derive(Clone, Debug)]
pub struct Target {
    /// The ids of the document's paragraph styles.
    pub styles: BTreeSet<String>,
    /// Whether the document defines the table style `TableGrid` (else tables get single borders).
    pub has_table_grid: bool,
    /// The section's text width, points.
    pub text_width: f32,
    /// Whether the document defines the character style `Hyperlink` (links take it).
    pub hyperlink_style: bool,
}

impl Target {
    pub fn of(doc: &wordcraft_doc::Document) -> Target {
        use wordcraft_doc::StyleKind;
        Target {
            styles: doc.styles.styles.iter().filter(|s| s.kind == StyleKind::Paragraph).map(|s| s.id.clone()).collect(),
            has_table_grid: doc.styles.get("TableGrid").is_some_and(|s| s.kind == StyleKind::Table),
            text_width: doc.last_section.text_width(),
            hyperlink_style: doc.styles.get("Hyperlink").is_some_and(|s| s.kind == StyleKind::Character),
        }
    }
}

/// The kind of list an item starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Bullet,
    Number,
}

/// What a newly started list asks its allocator for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListRequest {
    pub kind: ListKind,
    pub level: u8,
    /// Explicit starting number for an ordered list (e.g. `3. ` -> `Some(3)`).
    pub start: Option<u32>,
}

/// A new nine-level list of a kind: its `num` id, or `None` when no list can be made (the items
/// then become plain paragraphs with written markers, E.5).
pub type Allocate<'a> = dyn FnMut(ListRequest) -> Option<u32> + 'a;

/// Allocates a WordCraft list in `numbering` for `req`, applying `start_overrides` when a numbered
/// list explicitly starts above 1.
pub fn allocate_in(numbering: &mut wordcraft_doc::numbering::Numbering, req: ListRequest) -> u32 {
    use wordcraft_doc::numbering::ListKind as WordListKind;
    let id = numbering.add_list(match req.kind {
        ListKind::Bullet => WordListKind::Bullet,
        ListKind::Number => WordListKind::Numbered,
    });
    if req.kind == ListKind::Number
        && let Some(start) = req.start.filter(|s| *s > 1)
        && let Some(num) = numbering.nums.iter_mut().find(|n| n.id == id)
    {
        num.start_overrides.push((req.level, start));
    }
    id
}

/// The kind of list the first non-blank line of `markdown` starts, if any (used by `edits::apply`
/// to decide whether an edit continues an adjacent list).
pub fn starts_with_list_kind(markdown: &str) -> Option<ListKind> {
    let lines = lines(markdown);
    let first = lines.iter().find(|l| !l.iter().all(|c| is_space(*c)))?;
    if fence_at(first).is_some()
        || up_to_3_spaces(first).and_then(heading_text).is_some()
        || is_page_break(first)
        || up_to_3_spaces(first).is_some_and(|s| s.first() == Some(&'>'))
    {
        return None;
    }
    list_item(first).map(|item| item.kind)
}

pub fn blocks(markdown: &str, target: &Target, allocate: &mut Allocate<'_>) -> Vec<Block> {
    blocks_at_level(markdown, target, 0, allocate)
}

/// [`blocks`], with its list items `base_level` levels deeper: the Markdown that replaces a
/// nested list item (D.2), whose first item stays at that item's level.
pub fn blocks_at_level(markdown: &str, target: &Target, base_level: u8, allocate: &mut Allocate<'_>) -> Vec<Block> {
    let mut parser = BlockParser::new(target);
    parser.base_level = base_level as usize;
    let (lines, hard_breaks) = source_lines(markdown);
    parser.parse(&lines, &hard_breaks, allocate);
    parser.blocks
}

/// Draft's inline mode (E.6): one run sequence; block markers dropped; lines joined with a space;
/// emphasis added on top of `base`.
pub fn inlines(markdown: &str, base: &CharProps, hyperlink_style: bool) -> Vec<(String, CharProps)> {
    let mut parts: Vec<Vec<char>> = Vec::new();
    for line in lines(markdown) {
        let mut s: &[char] = trimmed_leading(&line);
        if let Some((_, raw)) = heading_text(s) {
            s = raw;
        } else if s.first() == Some(&'>') {
            s = &s[1..];
            if s.first() == Some(&' ') {
                s = &s[1..];
            }
        }
        s = trimmed_leading(s);
        if let Some(item) = list_item(s) {
            s = item.text;
        }
        if !s.is_empty() {
            parts.push(s.to_vec());
        }
    }
    inline_parse(&parts.join(&' '), base, hyperlink_style)
}

// MARK: Lines

/// Allowed in XML 1.0.
fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{FFFE}' && c != '\u{FFFF}')
}

/// Rule 1: BOM dropped, characters XML 1.0 forbids dropped, CRLF and CR to LF, trailing spaces
/// trimmed.
pub fn lines(markdown: &str) -> Vec<Vec<char>> {
    source_lines(markdown).0
}

/// The lines of rule 1, and for each whether it ended with a hard break: text, then two or more
/// spaces.
fn source_lines(markdown: &str) -> (Vec<Vec<char>>, Vec<bool>) {
    let mut chars: Vec<char> = markdown.chars().collect();
    if chars.first() == Some(&'\u{FEFF}') {
        chars.remove(0);
    }
    chars.retain(|c| is_xml_char(*c));
    let mut out = Vec::new();
    let mut current = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\r' || c == '\n' {
            out.push(std::mem::take(&mut current));
            if c == '\r' && chars.get(i + 1) == Some(&'\n') {
                i += 1;
            }
        } else {
            current.push(c);
        }
        i += 1;
    }
    out.push(current);
    let mut hard_breaks = Vec::with_capacity(out.len());
    for line in &mut out {
        let length = line.len();
        while line.last() == Some(&' ') {
            line.pop();
        }
        hard_breaks.push(!line.is_empty() && length - line.len() >= 2);
    }
    (out, hard_breaks)
}

/// Adds the next line of a paragraph, a quote or a list item. After a hard break (the line before
/// ended with two or more spaces, or with a backslash that isn't escaped itself) it starts a new
/// line of the same paragraph, as U+2028; otherwise the lines join with a space.
fn push_line(parts: &mut Vec<Vec<char>>, text: Vec<char>, after_spaces: bool) {
    let Some(last) = parts.last_mut() else {
        parts.push(text);
        return;
    };
    if last.iter().rev().take_while(|c| **c == '\\').count() % 2 == 1 {
        last.pop();
    } else if !after_spaces {
        parts.push(text);
        return;
    }
    last.push('\u{2028}');
    last.extend(text);
}

fn is_space(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn trimmed_leading(s: &[char]) -> &[char] {
    let n = s.iter().take_while(|c| is_space(**c)).count();
    &s[n..]
}

fn trimmed_trailing(mut s: &[char]) -> &[char] {
    while s.last().is_some_and(|c| is_space(*c)) {
        s = &s[..s.len() - 1];
    }
    s
}

/// The line without up to 3 leading spaces, or `None` when it is indented further.
fn up_to_3_spaces(line: &[char]) -> Option<&[char]> {
    let n = line.iter().take_while(|c| **c == ' ').count();
    (n <= 3).then(|| &line[n..])
}

/// A space counts 1 and a tab 4.
fn indent_width(s: &[char]) -> usize {
    s.iter().take_while(|c| is_space(**c)).map(|c| if *c == '\t' { 4 } else { 1 }).sum()
}

/// `#{1,6}` + space + text, with trailing `#`s that follow a space dropped.
fn heading_text(s: &[char]) -> Option<(usize, &[char])> {
    let level = s.iter().take_while(|c| **c == '#').count();
    if !(1..=6).contains(&level) || s.get(level) != Some(&' ') {
        return None;
    }
    let mut text = trimmed_leading(&s[level..]);
    let hashes = text.iter().rev().take_while(|c| **c == '#').count();
    if hashes > 0 {
        let rest = &text[..text.len() - hashes];
        if rest.is_empty() || rest.last().is_some_and(|c| is_space(*c)) {
            text = rest;
        }
    }
    Some((level, trimmed_trailing(text)))
}

#[derive(Clone, Copy, Debug)]
struct ListItem<'a> {
    kind: ListKind,
    indent: usize,
    /// The indent width of the item's text: continuation lines need at least this.
    content_indent: usize,
    /// Explicit starting number when `kind == ListKind::Number`.
    start: Option<u32>,
    /// Task list checkbox (`- [ ]` / `- [x]`) when `kind == ListKind::Bullet`.
    task: Option<bool>,
    /// The item is in a block quote (`> - item`).
    quote: bool,
    text: &'a [char],
}

/// An indent, then a bullet (`-`, `*`, `+`, or Unicode bullet `•`, `◦`, `▪`, `‣`, `–`) and a space
/// or tab, or 1–9 digits, `.` or `)` and a space or tab.
fn list_item(line: &[char]) -> Option<ListItem<'_>> {
    let indent = indent_width(line);
    let s = trimmed_leading(line);
    let (kind, marker, start) = match s.first() {
        Some('-' | '*' | '+' | '•' | '◦' | '▪' | '‣' | '–') => (ListKind::Bullet, 1, None),
        _ => {
            let digits = s.iter().take_while(|c| c.is_ascii_digit()).count();
            if !(1..=9).contains(&digits) || !matches!(s.get(digits), Some('.' | ')')) {
                return None;
            }
            let num_str: String = s[..digits].iter().collect();
            let start = num_str.parse::<u32>().ok().filter(|n| *n > 0);
            (ListKind::Number, digits + 1, start)
        }
    };
    let after = &s[marker..];
    if !after.first().is_some_and(|c| is_space(*c)) {
        return None;
    }
    let mut text = trimmed_leading(after);
    let mut task = None;
    if kind == ListKind::Bullet && text.len() >= 4 && text[0] == '[' && text[2] == ']' && is_space(text[3]) {
        match text[1] {
            ' ' => {
                task = Some(false);
                text = trimmed_leading(&text[4..]);
            }
            'x' | 'X' => {
                task = Some(true);
                text = trimmed_leading(&text[4..]);
            }
            _ => {}
        }
    }
    Some(ListItem { kind, indent, content_indent: indent + marker + indent_width(after), start, task, quote: false, text })
}

fn is_page_break(line: &[char]) -> bool {
    let Some(s) = up_to_3_spaces(line) else { return false };
    let marks: Vec<char> = s.iter().copied().filter(|c| !is_space(*c)).collect();
    marks.len() >= 3 && matches!(marks[0], '-' | '*' | '_') && marks.iter().all(|c| *c == marks[0])
}

/// The underline of a setext heading: three or more `=` and nothing else, after up to 3 spaces.
/// (A line of `-` is a page break, never an underline.)
fn is_heading_underline(line: &[char]) -> bool {
    up_to_3_spaces(line).is_some_and(|s| s.len() >= 3 && s.iter().all(|c| *c == '='))
}

fn is_table_row(line: &[char]) -> bool {
    up_to_3_spaces(line).and_then(|s| s.first()) == Some(&'|')
}

/// Only `|`, `-`, `:` and spaces, with at least one `|` and one `-`.
fn is_table_separator(line: &[char]) -> bool {
    line.contains(&'|') && line.contains(&'-') && line.iter().all(|c| matches!(c, '|' | '-' | ':') || is_space(*c))
}

fn has_unescaped_pipe(line: &[char]) -> bool {
    line.iter().enumerate().any(|(i, c)| *c == '|' && !(i > 0 && line[i - 1] == '\\'))
}

/// A table's header row written without its outer pipes (`Name | Value`): it has a pipe, and the
/// separator line under it has as many cells.
fn is_bare_table_header(line: &[char], next: &[char]) -> bool {
    has_unescaped_pipe(line) && is_table_separator(next) && table_cells(line).len() == table_cells(next).len()
}

/// Column alignments parsed from a GFM separator row (`:---`, `:---:`, `---:`).
fn table_alignments(line: &[char]) -> Vec<Option<Align>> {
    table_cells(line)
        .into_iter()
        .map(|cell| {
            let left = cell.first() == Some(&':');
            let right = cell.last() == Some(&':');
            match (left, right) {
                (true, true) => Some(Align::Center),
                (false, true) => Some(Align::Right),
                (true, false) => Some(Align::Left),
                (false, false) => None,
            }
        })
        .collect()
}

/// Cells split on unescaped `|`, outer pipes dropped, each trimmed; `\|` is the cell's `|`.
fn table_cells(line: &[char]) -> Vec<Vec<char>> {
    let mut s: &[char] = trimmed_leading(line);
    if s.first() == Some(&'|') {
        s = &s[1..];
    }
    if s.last() == Some(&'|') && !(s.len() >= 2 && s[s.len() - 2] == '\\') {
        s = &s[..s.len() - 1];
    }
    let mut cells = Vec::new();
    let mut current = Vec::new();
    for (i, c) in s.iter().enumerate() {
        if *c == '|' && !(i > 0 && s[i - 1] == '\\') {
            cells.push(std::mem::take(&mut current));
        } else if *c == '\\' && s.get(i + 1) == Some(&'|') {
            // `\|` is a pipe in the cell, in a code span too, where a backslash is no escape.
        } else {
            current.push(*c);
        }
    }
    cells.push(current);
    cells.into_iter().map(|cell| trimmed_trailing(trimmed_leading(&cell)).to_vec()).collect()
}

// MARK: Blocks

#[derive(Clone, Copy, Debug)]
struct OpenList {
    kind: ListKind,
    num: Option<u32>,
    count: usize,
}

enum Pending<'a> {
    None,
    Paragraph(Vec<Vec<char>>),
    /// A quote's lines, and how deep it is nested (1 for `> text`).
    Quote(Vec<Vec<char>>, usize),
    Item(ListItem<'a>, Vec<Vec<char>>),
    /// A loose item's continuation paragraph (E.5).
    Loose(Vec<Vec<char>>),
}

struct Fence {
    mark: char,
    count: usize,
    indent: usize,
}

/// A paragraph with runs.
fn paragraph(style: Option<&str>, runs: Vec<(String, CharProps)>) -> Paragraph {
    let mut p = Paragraph::new();
    for (text, props) in runs {
        let at = p.text.len();
        // `insert_text` drops U+FFFC, which marks objects in WordCraft's text.
        let _ = p.insert_text(at, &text, &props);
    }
    p.props.style = style.map(str::to_string);
    p
}

struct BlockParser<'t> {
    target: &'t Target,
    blocks: Vec<Block>,
    open: [Option<OpenList>; 9],
    /// Indentation widths of the currently open nesting levels (so 2-space, 3-space, 4-space and
    /// tab indents all step cleanly one level at a time without skipping levels).
    indent_stack: Vec<usize>,
    /// The last list item's text indent while its lists are open (E.5 "Loose items").
    item_text_indent: Option<usize>,
    /// A blank line was seen since the last item or loose paragraph started.
    blank_since_item: bool,
    /// The open lists are those of a block quote: its items and the ones outside never share one.
    quoted_lists: bool,
    /// The level of an item with no indent: 0, or the level of the list item being replaced.
    base_level: usize,
}

impl<'t> BlockParser<'t> {
    fn new(target: &'t Target) -> Self {
        BlockParser {
            target,
            blocks: Vec::new(),
            open: [None; 9],
            indent_stack: Vec::new(),
            item_text_indent: None,
            blank_since_item: false,
            quoted_lists: false,
            base_level: 0,
        }
    }

    fn style(&self, id: &'static str) -> Option<&'static str> {
        self.target.styles.contains(id).then_some(id)
    }

    fn parse(&mut self, lines: &[Vec<char>], hard_breaks: &[bool], allocate: &mut Allocate<'_>) {
        let mut pending = Pending::None;
        let mut i = 0;
        while i < lines.len() {
            let line = &lines[i][..];
            let after_spaces = i > 0 && hard_breaks[i - 1];
            if let Some(fence) = fence_at(line) {
                self.flush(&mut pending, allocate);
                // A fence indented as far as the last item's text is that item's: its lists stay
                // open, so the next item goes on with its number.
                let in_item = self.item_text_indent.is_some_and(|indent| indent_width(line) >= indent);
                if !in_item {
                    self.close_lists();
                }
                i += 1;
                let mut code_lines: Vec<&[char]> = Vec::new();
                while i < lines.len() && !is_fence_close(&lines[i], &fence) {
                    let content = &lines[i][..];
                    let strip = fence.indent.min(content.iter().take_while(|c| is_space(**c)).count());
                    code_lines.push(&content[strip..]);
                    i += 1;
                }
                let total = code_lines.len();
                for (idx, content) in code_lines.into_iter().enumerate() {
                    let mut p = if content.is_empty() {
                        Paragraph::new()
                    } else {
                        let code = CharProps { font: Some(CODE_FONT.into()), ..CharProps::default() };
                        paragraph(None, vec![(content.iter().collect(), code)])
                    };
                    p.props.indent_left = Some(12.0);
                    p.props.shading = Some(CODE_BLOCK_SHADING);
                    p.props.space_after = Some(if idx + 1 == total { CODE_SPACE_AFTER } else { 0.0 });
                    self.blocks.push(Block::Para(p));
                }
                i += 1;
                continue;
            }
            if let Some((level, raw)) = up_to_3_spaces(line).and_then(heading_text) {
                self.flush(&mut pending, allocate);
                self.append_heading(level, raw);
            } else if is_heading_underline(line) && matches!(pending, Pending::Paragraph(_)) {
                // A setext heading: the paragraph above a line of `=` is a level 1 heading.
                if let Pending::Paragraph(parts) = std::mem::replace(&mut pending, Pending::None) {
                    self.append_heading(1, &parts.join(&' '));
                }
            } else if is_page_break(line) {
                self.flush(&mut pending, allocate);
                self.append_block(Block::Para(paragraph(None, vec![(PAGE_BREAK.to_string(), CharProps::default())])));
            } else if let Some(s) = up_to_3_spaces(line).filter(|s| s.first() == Some(&'>')) {
                // Every `>` (each with the space after it) is one level of quote; what follows
                // the last is the quote's text, or a list item of the quote.
                let mut text = s;
                let mut depth = 0;
                while let Some(inner) = up_to_3_spaces(text).filter(|inner| inner.first() == Some(&'>')) {
                    text = &inner[1..];
                    if text.first() == Some(&' ') {
                        text = &text[1..];
                    }
                    depth += 1;
                }
                let depth = depth.min(MAX_QUOTE_DEPTH);
                let words = trimmed_leading(text);
                if words.is_empty() {
                    self.flush(&mut pending, allocate);
                } else if let Some(mut item) = list_item(text) {
                    self.flush(&mut pending, allocate);
                    if !self.quoted_lists {
                        self.close_lists();
                    }
                    self.quoted_lists = true;
                    item.quote = true;
                    pending = Pending::Item(item, vec![item.text.to_vec()]);
                } else if let Pending::Quote(parts, open) = &mut pending
                    && *open == depth
                {
                    push_line(parts, words.to_vec(), after_spaces);
                } else {
                    self.flush(&mut pending, allocate);
                    pending = Pending::Quote(vec![words.to_vec()], depth);
                }
            } else if let Some(item) = list_item(line) {
                self.flush(&mut pending, allocate);
                if self.quoted_lists {
                    self.close_lists();
                }
                pending = Pending::Item(item, vec![item.text.to_vec()]);
                self.item_text_indent = Some(item.content_indent);
                self.blank_since_item = false;
            } else if matches!(&pending, Pending::Item(item, _) if !line.iter().all(|c| is_space(*c)) && indent_width(line) >= item.content_indent)
            {
                if let Pending::Item(_, parts) = &mut pending {
                    push_line(parts, trimmed_leading(line).to_vec(), after_spaces);
                }
            } else if lines
                .get(i + 1)
                .is_some_and(|next| is_table_row(line) && is_table_separator(next) || is_bare_table_header(line, next))
            {
                self.flush(&mut pending, allocate);
                // A table written without its outer pipes goes on while its lines have a pipe.
                let bare = !is_table_row(line);
                let alignments = table_alignments(&lines[i + 1]);
                let mut rows = vec![table_cells(line)];
                i += 2;
                while i < lines.len() && (is_table_row(&lines[i]) || bare && has_unescaped_pipe(&lines[i])) {
                    rows.push(table_cells(&lines[i]));
                    i += 1;
                }
                self.append_tables(&rows, &alignments);
                continue;
            } else if line.iter().all(|c| is_space(*c)) {
                self.flush(&mut pending, allocate);
                self.blank_since_item = true;
            } else {
                let text = trimmed_leading(line).to_vec();
                match &mut pending {
                    Pending::Paragraph(parts) | Pending::Loose(parts) => push_line(parts, text, after_spaces),
                    _ => {
                        self.flush(&mut pending, allocate);
                        if self.blank_since_item && self.item_text_indent.is_some_and(|indent| indent_width(line) >= indent) {
                            pending = Pending::Loose(vec![text]);
                            self.blank_since_item = false;
                        } else {
                            pending = Pending::Paragraph(vec![text]);
                        }
                    }
                }
            }
            i += 1;
        }
        self.flush(&mut pending, allocate);
    }

    fn append_heading(&mut self, level: usize, text: &[char]) {
        let style = match level {
            1 => "Heading1",
            2 => "Heading2",
            _ => "Heading3",
        };
        let mut runs = inline_parse(text, &CharProps::default(), self.target.hyperlink_style);
        let defined = self.style(style);
        if defined.is_none() {
            runs.iter_mut().for_each(|(_, props)| props.bold = Some(true));
        }
        self.append_block(Block::Para(paragraph(defined, runs)));
    }

    fn flush(&mut self, pending: &mut Pending<'_>, allocate: &mut Allocate<'_>) {
        match std::mem::replace(pending, Pending::None) {
            Pending::None => {}
            Pending::Paragraph(parts) => {
                let runs = inline_parse(&parts.join(&' '), &CharProps::default(), self.target.hyperlink_style);
                self.append_block(Block::Para(paragraph(None, runs)));
            }
            Pending::Quote(parts, depth) => {
                let runs = inline_parse(&parts.join(&' '), &CharProps::default(), self.target.hyperlink_style);
                let mut p = paragraph(self.style("Quote"), runs);
                if depth > 1 {
                    p.props.indent_left = Some(NESTED_QUOTE_INDENT * (depth - 1) as f32);
                }
                self.append_block(Block::Para(p));
            }
            Pending::Item(item, parts) => self.append_item(&item, &parts.join(&' '), allocate),
            Pending::Loose(parts) => {
                // E.5: it continues the item, so no list closes.
                let runs = inline_parse(&parts.join(&' '), &CharProps::default(), self.target.hyperlink_style);
                let style = self.style("ListParagraph");
                self.blocks.push(Block::Para(paragraph(style, runs)));
            }
        }
    }

    /// Rule 5: nesting follows the observed indent stack (2-space, 3-space, 4-space or tab all
    /// step one level at a time). Same-kind nested items share their ancestor's multilevel list id.
    fn append_item(&mut self, item: &ListItem<'_>, text: &[char], allocate: &mut Allocate<'_>) {
        if self.indent_stack.is_empty() {
            self.indent_stack.push(item.indent);
        } else if item.indent > *self.indent_stack.last().unwrap() {
            self.indent_stack.push(item.indent);
        } else {
            while self.indent_stack.len() > 1 && *self.indent_stack.last().unwrap() > item.indent {
                self.indent_stack.pop();
            }
            if *self.indent_stack.last().unwrap() < item.indent {
                self.indent_stack.push(item.indent);
            }
        }
        let level = (self.base_level + self.indent_stack.len() - 1).min(8);
        for deeper in self.open.iter_mut().skip(level + 1) {
            *deeper = None;
        }
        let list = match self.open[level] {
            Some(mut list) if list.kind == item.kind => {
                list.count += 1;
                list
            }
            _ => {
                let inherited = (0..level).rev().find_map(|l| self.open[l].filter(|p| p.kind == item.kind).and_then(|p| p.num));
                let num = inherited.or_else(|| allocate(ListRequest { kind: item.kind, level: level as u8, start: item.start }));
                let start_count = item.start.filter(|_| item.kind == ListKind::Number && inherited.is_none()).unwrap_or(1) as usize;
                OpenList { kind: item.kind, num, count: start_count }
            }
        };
        self.open[level] = Some(list);
        let body_chars: Vec<char> = match item.task {
            Some(true) => ['\u{2611}', ' '].into_iter().chain(text.iter().copied()).collect(),
            Some(false) => ['\u{2610}', ' '].into_iter().chain(text.iter().copied()).collect(),
            None => text.to_vec(),
        };
        let Some(num) = list.num else {
            let marker: Vec<char> = match item.kind {
                ListKind::Bullet => "\u{2022} ".chars().collect(),
                ListKind::Number => format!("{}. ", list.count).chars().collect(),
            };
            let runs = inline_parse(&[marker, body_chars].concat(), &CharProps::default(), self.target.hyperlink_style);
            self.blocks.push(Block::Para(paragraph(None, runs)));
            return;
        };
        // A quote's item is in the quote's style, so it reads and exports as part of the quote.
        let style = if item.quote { self.style("Quote").or(self.style("ListParagraph")) } else { self.style("ListParagraph") };
        let mut p = paragraph(style, inline_parse(&body_chars, &CharProps::default(), self.target.hyperlink_style));
        p.props.numbering = Some(NumRef { num, level: level as u8 });
        self.blocks.push(Block::Para(p));
    }

    fn close_lists(&mut self) {
        self.open = [None; 9];
        self.indent_stack.clear();
        self.item_text_indent = None;
        self.quoted_lists = false;
    }

    /// Any block other than a list item closes every open list.
    fn append_block(&mut self, block: Block) {
        self.close_lists();
        self.blocks.push(block);
    }

    /// The rows as tables of at most 200 rows each, an empty paragraph between two of them. Only
    /// the first row of the first table is the (bold, shaded, repeating) header.
    fn append_tables(&mut self, rows: &[Vec<Vec<char>>], alignments: &[Option<Align>]) {
        let columns = rows[0].len().clamp(1, MAX_TABLE_COLUMNS);
        let mut start = 0;
        while start < rows.len() {
            if start > 0 {
                self.append_block(Block::Para(Paragraph::new()));
            }
            let end = (start + MAX_TABLE_ROWS).min(rows.len());
            let table = self.table(&rows[start..end], columns, start == 0, alignments);
            self.append_block(Block::Table(table));
            start = end;
        }
    }

    /// Cells past `columns` are joined into the row's last cell with " | ", so no text is lost.
    fn table(&self, rows: &[Vec<Vec<char>>], columns: usize, header: bool, alignments: &[Option<Align>]) -> Table {
        let mut table = Table::new(1, columns, self.target.text_width);
        if !self.target.has_table_grid {
            table.props.style = None;
            let line = Border::single(0.5);
            table.props.borders = Some(Borders { between: Some(line), inside_v: Some(line), ..Borders::all(line) });
        }
        // `Table::new` divides the width evenly; a `.docx` holds whole twips.
        table.grid.iter_mut().for_each(|w| *w = super::on_twips(*w));
        for cell in table.rows.iter_mut().flat_map(|r| &mut r.cells) {
            cell.props.width = cell.props.width.map(super::on_twips);
        }
        let template = table.rows[0].clone();
        table.rows = rows
            .iter()
            .enumerate()
            .map(|(r, cells)| {
                let mut row = template.clone();
                let is_header = header && r == 0;
                if is_header {
                    row.props.header = true;
                }
                for (c, cell) in row.cells.iter_mut().enumerate().take(columns) {
                    let text: Vec<char> = if c == columns - 1 && cells.len() > columns {
                        cells[c..].join(&[' ', '|', ' '][..])
                    } else {
                        cells.get(c).cloned().unwrap_or_default()
                    };
                    let mut runs = inline_parse(&text, &CharProps::default(), self.target.hyperlink_style);
                    if is_header {
                        runs.iter_mut().for_each(|(_, props)| props.bold = Some(true));
                        cell.props.shading = Some(TABLE_HEADER_SHADING);
                    }
                    let mut p = paragraph(None, runs);
                    if let Some(align) = alignments.get(c).copied().flatten() {
                        p.props.align = Some(align);
                    }
                    cell.blocks = vec![wordcraft_doc::para_block(p)];
                }
                row
            })
            .collect();
        table
    }
}

fn fence_opener(s: &[char], indent: usize) -> Option<Fence> {
    let mark = *s.first()?;
    if mark != '`' && mark != '~' {
        return None;
    }
    let count = s.iter().take_while(|c| **c == mark).count();
    (count >= 3).then_some(Fence { mark, count, indent })
}

/// The fence a line opens, after any indent: in a list item a fence is indented as far as the
/// item's text, which is often 4 spaces or more.
fn fence_at(line: &[char]) -> Option<Fence> {
    let s = trimmed_leading(line);
    fence_opener(s, line.len() - s.len())
}

fn is_fence_close(line: &[char], fence: &Fence) -> bool {
    let s = trimmed_leading(line);
    s.len() >= fence.count && s.iter().all(|c| *c == fence.mark)
}

// MARK: Inline text (rule 3)

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Delimiter {
    StrongStar,
    StrongUnderscore,
    Star,
    Underscore,
    Tilde,
}

#[derive(Clone, Debug, Default)]
struct Piece {
    text: Vec<char>,
    delimiter: Option<Delimiter>,
    can_open: bool,
    can_close: bool,
    matched: bool,
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    /// The target of the link the piece is in.
    link: Option<Rc<str>>,
}

/// Runs for inline Markdown, each from `base` plus the emphasis, inline code and links
/// (`[TEXT](URL)` is a hyperlink, in the `Hyperlink` character style when `hyperlink_style`). A
/// literal U+2028 and `<br>` are WordCraft line breaks.
fn inline_parse(s: &[char], base: &CharProps, hyperlink_style: bool) -> Vec<(String, CharProps)> {
    let mut pieces = tokenize(s);
    match_delimiters(&mut pieces);
    let mut runs: Vec<(String, CharProps)> = Vec::new();
    let mut text = String::new();
    type Flags = (bool, bool, bool, bool, Option<Rc<str>>);
    let mut flags: Option<Flags> = None;
    let flush = |runs: &mut Vec<(String, CharProps)>, text: &mut String, flags: &Option<Flags>| {
        if let Some((b, i, k, code, link)) = flags
            && !text.is_empty()
        {
            let mut props = base.clone();
            if let Some(url) = link {
                props.link = Some(url.to_string());
                if hyperlink_style && props.style.is_none() {
                    props.style = Some("Hyperlink".into());
                }
            }
            let (b, i, k, code) = (*b, *i, *k, *code);
            if b {
                props.bold = Some(true);
            }
            if i {
                props.italic = Some(true);
            }
            if k {
                props.strike = Some(true);
            }
            if code {
                props.font = Some(CODE_FONT.into());
                props.shading = Some(CODE_SHADING);
            }
            runs.push((std::mem::take(text), props));
        }
    };
    for piece in pieces.iter().filter(|p| !p.matched && !p.text.is_empty()) {
        let piece_flags = (piece.bold, piece.italic, piece.strike, piece.code, piece.link.clone());
        if flags.as_ref().is_some_and(|f| *f != piece_flags) {
            flush(&mut runs, &mut text, &flags);
        }
        flags = Some(piece_flags);
        text.extend(piece.text.iter().map(|c| if *c == '\u{2028}' { LINE_BREAK } else { *c }).filter(|c| *c != OBJ));
    }
    flush(&mut runs, &mut text, &flags);
    runs
}

/// A link target as written: a backslash before ASCII punctuation is an escape.
fn unescape(s: &[char]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == '\\' && i + 1 < s.len() && ASCII_PUNCTUATION.contains(s[i + 1]) {
            i += 1;
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

/// The target between a link's parentheses: `<URL>` without its angle brackets, a title after
/// the URL (`URL "Title"`, `URL 'Title'`, `URL (Title)`) left out, and escapes removed.
fn link_target(raw: &[char]) -> String {
    let mut target = trimmed_trailing(trimmed_leading(raw));
    if let Some(space) = target.iter().position(|c| is_space(*c)) {
        let title = trimmed_leading(&target[space..]);
        let quoted = title.len() >= 2
            && matches!((title[0], title[title.len() - 1]), ('"', '"') | ('\'', '\'') | ('(', ')'))
            && !title[1..title.len() - 1].contains(&title[title.len() - 1]);
        if quoted {
            target = &target[..space];
        }
    }
    if target.len() >= 2 && target[0] == '<' && target[target.len() - 1] == '>' {
        target = &target[1..target.len() - 1];
    }
    unescape(target)
}

const ASCII_PUNCTUATION: &str = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~";

/// General categories L and Nd.
fn is_word_character(c: char) -> bool {
    use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
    matches!(
        c.general_category(),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
            | GeneralCategory::DecimalNumber
    )
}

fn tokenize(s: &[char]) -> Vec<Piece> {
    let n = s.len();
    let mut pieces: Vec<Piece> = Vec::new();
    let literal = |pieces: &mut Vec<Piece>, text: &[char]| pieces.push(Piece { text: text.to_vec(), ..Piece::default() });
    let starts = |prefix: &str, at: usize| {
        let p: Vec<char> = prefix.chars().collect();
        at + p.len() <= n && s[at..at + p.len()] == p[..]
    };
    // The scan for `]` or `)` from index p: stop there, step over a `\` and the character after
    // it, else move on. One backward pass answers every start (n when there is none).
    let next_unescaped = |target: char| {
        let mut next = vec![n; n + 2];
        for p in (0..n).rev() {
            next[p] = if s[p] == target {
                p
            } else if s[p] == '\\' {
                next[p + 2]
            } else {
                next[p + 1]
            };
        }
        next
    };
    let next_bracket = next_unescaped(']');
    // The `)` that closes each unescaped `(`, so a target may hold balanced parentheses
    // (`https://en.wikipedia.org/wiki/Rust_(programming_language)`). One pass with a stack.
    let mut closing_paren = vec![n; n];
    let mut open_parens: Vec<usize> = Vec::new();
    let mut p = 0;
    while p < n {
        match s[p] {
            '\\' => p += 1,
            '(' => open_parens.push(p),
            ')' => {
                if let Some(open) = open_parens.pop() {
                    closing_paren[open] = p;
                }
            }
            _ => {}
        }
        p += 1;
    }
    // `[text](url)` starting at `i`: the index of `]` and the index after `)`.
    let link = |i: usize| -> Option<(usize, usize)> {
        let j = *next_bracket.get(i + 1)?;
        if j + 1 >= n || s[j + 1] != '(' {
            return None;
        }
        let k = closing_paren[j + 1];
        (k < n).then_some((j, k + 1))
    };
    // Code spans: the maximal backtick runs, by length, in order. A span from a run closes at the
    // first later run of the same length.
    let mut backtick_runs: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut r = 0;
    while r < n {
        if s[r] != '`' {
            r += 1;
            continue;
        }
        let len = s[r..].iter().take_while(|c| **c == '`').count();
        backtick_runs.entry(len).or_default().push(r);
        r += len;
    }
    let mut backtick_cursor: HashMap<usize, usize> = HashMap::new();
    let mut closing_run = |len: usize, from: usize| -> Option<usize> {
        let runs = backtick_runs.get(&len)?;
        let c = backtick_cursor.entry(len).or_insert(0);
        while *c < runs.len() && runs[*c] < from {
            *c += 1;
        }
        runs.get(*c).copied()
    };
    let mut skips: HashMap<usize, usize> = HashMap::new();
    // Links: the first piece of their text, the piece after it (once the `]` is reached) and the
    // target; and which link a `]` closes.
    let mut links: Vec<(usize, Option<usize>, Rc<str>)> = Vec::new();
    let mut closing: HashMap<usize, usize> = HashMap::new();
    let mut i = 0;
    while i < n {
        if let Some(next) = skips.remove(&i) {
            if let Some(l) = closing.remove(&i) {
                links[l].1 = Some(pieces.len());
            }
            i = next;
            continue;
        }
        let c = s[i];
        match c {
            // An escape; a backslash before anything else is literal (the last arm).
            '\\' if i + 1 < n && ASCII_PUNCTUATION.contains(s[i + 1]) => {
                literal(&mut pieces, &s[i + 1..i + 2]);
                i += 2;
            }
            '`' => {
                let len = s[i..].iter().take_while(|c| **c == '`').count();
                if let Some(close) = closing_run(len, i + len) {
                    // One space off each side when both have one, so code can start or end with
                    // a backtick (`` ` `` is a backtick); code that is only spaces stays.
                    let mut code = &s[i + len..close];
                    if code.len() >= 2 && code[0] == ' ' && code[code.len() - 1] == ' ' && code.iter().any(|c| *c != ' ') {
                        code = &code[1..code.len() - 1];
                    }
                    pieces.push(Piece { text: code.to_vec(), code: true, ..Piece::default() });
                    i = close + len;
                } else {
                    literal(&mut pieces, &s[i..i + len]);
                    i += len;
                }
            }
            '<' => {
                if let Some(br) = ["<br>", "<br/>", "<br />"].into_iter().find(|br| starts(br, i)) {
                    literal(&mut pieces, &['\u{2028}']);
                    i += br.chars().count();
                } else {
                    literal(&mut pieces, &s[i..i + 1]);
                    i += 1;
                }
            }
            '&' => {
                if let Some((entity, value)) = [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>')].into_iter().find(|(e, _)| starts(e, i)) {
                    literal(&mut pieces, &[value]);
                    i += entity.chars().count();
                } else {
                    literal(&mut pieces, &s[i..i + 1]);
                    i += 1;
                }
            }
            '!' if i + 1 < n && s[i + 1] == '[' && link(i + 1).is_some() => {
                // A picture by URL can't be fetched: its alt text stays, as plain text. With no
                // alt text nothing stays, and of a space on each side only one.
                let (close, end) = link(i + 1).unwrap_or((i + 1, i + 1));
                let alt: Vec<char> = unescape(&s[i + 2..close]).chars().collect();
                let after_space = pieces.last().is_none_or(|p| p.text.last() == Some(&' '));
                i = if alt.is_empty() && after_space && s.get(end) == Some(&' ') { end + 1 } else { end };
                if !alt.is_empty() {
                    literal(&mut pieces, &alt);
                }
            }
            '[' => {
                if let Some((close, end)) = link(i) {
                    skips.insert(close, end);
                    closing.insert(close, links.len());
                    links.push((pieces.len(), None, Rc::from(link_target(&s[close + 2..end - 1]))));
                } else {
                    literal(&mut pieces, &s[i..i + 1]);
                }
                i += 1;
            }
            '*' | '_' | '~' => {
                let len = s[i..].iter().take_while(|x| **x == c).count();
                let before = i.checked_sub(1).map(|b| s[b]);
                let after = s.get(i + len).copied();
                let mut can_open = after.is_some_and(|a| !is_space(a));
                let mut can_close = before.is_some_and(|b| !is_space(b));
                if c == '_'
                    && let (Some(b), Some(a)) = (before, after)
                    && is_word_character(b)
                    && is_word_character(a)
                {
                    can_open = false;
                    can_close = false;
                }
                if (!can_open && !can_close) || (c == '~' && len < 2) {
                    literal(&mut pieces, &s[i..i + len]);
                } else {
                    let strong = match c {
                        '*' => Delimiter::StrongStar,
                        '_' => Delimiter::StrongUnderscore,
                        _ => Delimiter::Tilde,
                    };
                    for _ in 0..len / 2 {
                        pieces.push(Piece { text: vec![c, c], delimiter: Some(strong), can_open, can_close, ..Piece::default() });
                    }
                    if len % 2 == 1 {
                        if c == '~' {
                            literal(&mut pieces, &[c]);
                        } else {
                            let single = if c == '*' { Delimiter::Star } else { Delimiter::Underscore };
                            pieces.push(Piece { text: vec![c], delimiter: Some(single), can_open, can_close, ..Piece::default() });
                        }
                    }
                }
                i += len;
            }
            _ => {
                literal(&mut pieces, &s[i..i + 1]);
                i += 1;
            }
        }
    }
    // Inner links come later and win over the outer one for their pieces.
    for (start, end, url) in links {
        if let Some(end) = end {
            pieces.iter_mut().take(end).skip(start).for_each(|p| p.link = Some(url.clone()));
        }
    }
    pieces
}

/// Each closer takes the nearest unmatched opener of the same delimiter; the text between gets
/// that formatting. Unmatched delimiters stay literal. One opener stack per delimiter, and the
/// formatting goes through difference arrays, so this is linear.
fn match_delimiters(pieces: &mut [Piece]) {
    let mut openers: HashMap<Delimiter, Vec<usize>> = HashMap::new();
    let mut bold = vec![0i64; pieces.len() + 1];
    let mut italic = bold.clone();
    let mut strike = bold.clone();
    for index in 0..pieces.len() {
        let Some(delimiter) = pieces[index].delimiter else { continue };
        let opener = if pieces[index].can_close { openers.get_mut(&delimiter).and_then(Vec::pop) } else { None };
        if let Some(opener) = opener {
            pieces[opener].matched = true;
            pieces[index].matched = true;
            let marks = match delimiter {
                Delimiter::StrongStar | Delimiter::StrongUnderscore => &mut bold,
                Delimiter::Star | Delimiter::Underscore => &mut italic,
                Delimiter::Tilde => &mut strike,
            };
            marks[opener + 1] += 1;
            marks[index] -= 1;
        } else if pieces[index].can_open {
            openers.entry(delimiter).or_default().push(index);
        }
    }
    let (mut b, mut i, mut k) = (0, 0, 0);
    for (index, piece) in pieces.iter_mut().enumerate() {
        b += bold[index];
        i += italic[index];
        k += strike[index];
        piece.bold |= b > 0;
        piece.italic |= i > 0;
        piece.strike |= k > 0;
    }
}
