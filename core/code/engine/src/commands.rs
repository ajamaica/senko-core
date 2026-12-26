//! Editor commands (`Workspace::command`): typing with auto-closed pairs, new lines with
//! auto-indent, deletes, indent/outdent, line comments, line moves, and selection commands.
//!
//! Written for Senko on floem-editor-core's public API (MIT): its text queries (`RopeText`), word
//! and grapheme movement, char classes and bracket tables. No Lapce code is copied. The behaviour
//! follows floem's `Action::do_edit` with Lapce's defaults (auto-closing pairs and auto-indent
//! on), but `do_edit` itself is not called: it edits the buffer in place, often in several steps
//! (an auto-closed pair, a new line between brackets, each moved line), which would be several
//! undo steps and would bypass the syntax tree's edit ranges. Here every command is planned as
//! one batch of byte ranges in the current text, checked, and applied through
//! `DocBuffer::apply`, the path `Workspace::edit` uses: one revision, one undo step, line
//! endings normalised first. Nothing changes until the plan is complete, so a failing command
//! changes nothing.
//!
//! Work is proportional to the selections and their lines, never to the file, except
//! `SelectNextMatch`, which searches the text.

use crate::{
    buffer::{DocBuffer, Typing, TypingKind, is_one_grapheme, normalize_line_endings},
    workspace::{Code, Error, MAX_EDIT_BYTES, Origin, Pos},
};
use floem_editor_core::{
    buffer::rope_text::{RopeText, RopeTextRef},
    editor::EditType,
    util::{has_unmatched_pair, matching_char, matching_pair_direction},
    word::{CharClassification, get_char_property},
};
use lapce_xi_rope::{Cursor, Rope};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_SELECTIONS: usize = 1_000;
/// A closing bracket typed on a blank line looks this far back for its opener.
const OPENER_SCAN_LINES: usize = 1_000;
const OPENER_SCAN_BYTES: usize = 256 << 10;

/// A selection: `anchor` stays put, `head` is where the caret is. Equal for a caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sel {
    pub anchor: Pos,
    pub head: Pos,
}

/// JSON: `{"insert":{"text":s}}` or the camel-case name of the others (`"newLine"`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum EditorCommand {
    /// At every selection. A single typed character auto-closes pairs and steps over closers.
    Insert {
        text: String,
    },
    /// The keyboard bar's bracket and quote keys: `open` and `close` around every selection, or both at every caret
    /// with the caret between them, whatever the text around it. One undo step.
    InsertPair {
        open: String,
        close: String,
    },
    /// The keyboard bar's Tab: with only carets, the indent unit at each caret (a tab, or spaces to the next stop);
    /// with any selection, `Indent`.
    InsertTab,
    /// Auto-indents from the line above; between brackets the closer gets its own line.
    NewLine,
    DeleteBackward,
    DeleteForward,
    DeleteWordBackward,
    Indent,
    Outdent,
    ToggleLineComment,
    MoveLineUp,
    MoveLineDown,
    DuplicateLine,
    /// ⌘D: adds the next occurrence of the primary selection (an empty one selects its word).
    SelectNextMatch,
    ExpandSelection,
    SelectAll,
}

/// The selections are sorted and merged where they overlap before the command runs; the first
/// is the primary one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandRequest {
    pub buffer: u64,
    pub revision: u64,
    pub selections: Vec<Sel>,
    pub command: EditorCommand,
}

/// `changed` is `None` when the text did not change (and `revision` did not move).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandResult {
    pub revision: u64,
    pub selections: Vec<Sel>,
    pub changed: Option<LineChange>,
}

/// Lines `first..first + removed` of the old text became `first..first + inserted`; lines
/// outside that range have the same text (those after it moved by `inserted - removed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineChange {
    pub first: u32,
    pub removed: u32,
    pub inserted: u32,
}

/// A selection in byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Region {
    anchor: usize,
    head: usize,
}

impl Region {
    fn min(self) -> usize {
        self.anchor.min(self.head)
    }
    fn max(self) -> usize {
        self.anchor.max(self.head)
    }
    fn is_caret(self) -> bool {
        self.anchor == self.head
    }
}

/// Sorts by start and merges overlapping regions, and a caret touching a selection.
fn normalize(mut regions: Vec<Region>) -> Vec<Region> {
    regions.sort_by_key(|r| (r.min(), r.max()));
    let mut out: Vec<Region> = Vec::with_capacity(regions.len());
    for r in regions {
        if let Some(last) = out.last_mut() {
            let touch = r.min() == last.max() && (r.is_caret() || last.is_caret());
            if r.min() < last.max() || touch {
                let (lo, hi) = (last.min(), last.max().max(r.max()));
                *last = if last.anchor <= last.head {
                    Region {
                        anchor: lo,
                        head: hi,
                    }
                } else {
                    Region {
                        anchor: hi,
                        head: lo,
                    }
                };
                continue;
            }
        }
        out.push(r);
    }
    out
}

/// A replacement in the old text.
struct Piece {
    start: usize,
    end: usize,
    text: String,
}

/// Where a selection end lands after the edit.
#[derive(Clone, Copy)]
enum Loc {
    /// An old offset, moved by the pieces before it (an insertion exactly there counts as
    /// before). One inside a replaced range lands at the end of its replacement.
    Old(usize),
    /// Byte `k` of piece `i`'s new text.
    In(usize, usize),
}

enum Undo {
    /// The command is an undo step of its own.
    Own(EditType),
    /// Typing that may join the previous step (see `Typing`).
    Typing {
        kind: TypingKind,
        starts_with_space: bool,
        ends_with_space: bool,
    },
}

struct Plan {
    pieces: Vec<Piece>,
    sels: Vec<(Loc, Loc)>,
    undo: Undo,
}

impl Plan {
    fn select(regions: impl IntoIterator<Item = Region>) -> Self {
        Plan {
            pieces: Vec::new(),
            sels: regions
                .into_iter()
                .map(|r| (Loc::Old(r.anchor), Loc::Old(r.head)))
                .collect(),
            undo: Undo::Own(EditType::Other),
        }
    }
    fn push(&mut self, start: usize, end: usize, text: String) -> usize {
        self.pieces.push(Piece { start, end, text });
        self.pieces.len() - 1
    }
    fn caret(&mut self, at: Loc) {
        self.sels.push((at, at));
    }
}

/// Read-only text queries over the buffer.
struct Text<'a> {
    b: &'a DocBuffer,
    le: &'static str,
    unit: &'static str,
}

impl<'a> Text<'a> {
    fn new(b: &'a DocBuffer) -> Self {
        Self {
            b,
            le: b.line_ending(),
            unit: b.lang.indent(),
        }
    }
    fn rope(&self) -> &'a Rope {
        self.b.inner.text()
    }
    fn len(&self) -> usize {
        self.b.inner.len()
    }
    fn line_of(&self, off: usize) -> usize {
        self.b.inner.line_of_offset(off)
    }
    fn last_line(&self) -> usize {
        self.b.inner.last_line()
    }
    /// The start of `line`; the end of the text past the last line.
    fn start(&self, line: usize) -> usize {
        if line > self.last_line() {
            self.len()
        } else {
            self.b.inner.offset_of_line(line)
        }
    }
    /// The end of `line` before its line ending.
    fn end(&self, line: usize) -> usize {
        self.b.inner.line_end_offset(line, true)
    }
    fn slice(&self, from: usize, to: usize) -> String {
        self.b.inner.slice_to_cow(from..to).into_owned()
    }
    /// `line` without its line ending.
    fn body(&self, line: usize) -> String {
        self.slice(self.start(line), self.end(line))
    }
    fn char_after(&self, off: usize) -> Option<char> {
        Cursor::new(self.rope(), off).next_codepoint()
    }
    fn char_before(&self, off: usize) -> Option<char> {
        Cursor::new(self.rope(), off).prev_codepoint()
    }
    fn prev_grapheme(&self, off: usize) -> usize {
        self.b.inner.prev_grapheme_offset(off, 1, 0)
    }
    fn next_grapheme(&self, off: usize) -> usize {
        self.b.inner.next_grapheme_offset(off, 1, self.len())
    }
    /// `off` moved back to the start of the grapheme it is in.
    fn grapheme_floor(&self, off: usize) -> usize {
        if off == 0 || off >= self.len() {
            return off;
        }
        let next = self.next_grapheme(off);
        self.prev_grapheme(next).min(off)
    }
    /// First and last line a region covers; a multi-line region ending at a line's start
    /// leaves that line out.
    fn lines_of(&self, r: Region) -> (usize, usize) {
        let first = self.line_of(r.min());
        let mut last = self.line_of(r.max());
        if last > first && r.max() == self.start(last) {
            last -= 1;
        }
        (first, last)
    }
    /// Every line any region covers, in order.
    fn lines(&self, regions: &[Region]) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        for &r in regions {
            let (a, b) = self.lines_of(r);
            out.extend(a..=b);
        }
        out
    }
    /// The opener matching `close` before `off`, looked for over a bounded stretch of text.
    fn opener_before(&self, close: char, off: usize) -> Option<usize> {
        let open = matching_char(close)?;
        let line = self.line_of(off);
        let from = self
            .start(line.saturating_sub(OPENER_SCAN_LINES))
            .max(off.saturating_sub(OPENER_SCAN_BYTES));
        let mut cursor = Cursor::new(self.rope(), off);
        let mut depth = 0usize;
        while cursor.pos() > from {
            let c = cursor.prev_codepoint()?;
            if c == close {
                depth += 1;
            } else if c == open {
                if depth == 0 {
                    return Some(cursor.pos());
                }
                depth -= 1;
            }
        }
        None
    }
}

fn leading_ws(s: &str) -> &str {
    &s[..s.len() - s.trim_start_matches([' ', '\t']).len()]
}

fn is_quote(c: char) -> bool {
    matches!(c, '"' | '\'' | '`')
}

/// floem's test for auto-closing: the neighbour is a space, line break or punctuation.
fn opens_pair_before(c: Option<char>) -> bool {
    c.is_none_or(|c| {
        matches!(
            get_char_property(c),
            CharClassification::Lf
                | CharClassification::Cr
                | CharClassification::Space
                | CharClassification::Punctuation
        )
    })
}

fn closer_of(c: char) -> Option<char> {
    if is_quote(c) {
        Some(c)
    } else if matching_pair_direction(c) == Some(true) {
        matching_char(c)
    } else {
        None
    }
}

fn plan_insert(t: &Text, regions: &[Region], text: &str) -> Result<Plan, Error> {
    if text.is_empty() {
        return Err(Error::refused(Code::BadEdit, "nothing to insert"));
    }
    let text = normalize_line_endings(t.b.inner.line_ending(), text);
    // Every selection gets its own copy: refuse before making any.
    if text.len().saturating_mul(regions.len()) > MAX_EDIT_BYTES {
        return Err(Error::Limit("command inserts too much text".into()));
    }
    let grapheme = is_one_grapheme(&text);
    let mut chars = text.chars();
    let typed = match (chars.next(), chars.next()) {
        (Some(c), None) if grapheme => Some(c),
        _ => None,
    };
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: if grapheme {
            // One keystroke (a letter with its marks, an emoji): typing, without pairs.
            Undo::Typing {
                kind: TypingKind::Insert,
                starts_with_space: text.starts_with(char::is_whitespace),
                ends_with_space: text.ends_with(char::is_whitespace),
            }
        } else {
            Undo::Own(EditType::Paste)
        },
    };
    let Some(c) = typed else {
        for &r in regions {
            let i = plan.push(r.min(), r.max(), text.to_string());
            plan.caret(Loc::In(i, text.len()));
        }
        return Ok(plan);
    };
    let cl = c.len_utf8();
    let closing = matching_pair_direction(c) == Some(false);
    for &r in regions {
        if !r.is_caret() {
            match closer_of(c) {
                // A selection with an opener or quote typed over it is wrapped.
                Some(close) => {
                    let a = plan.push(r.min(), r.min(), c.to_string());
                    let b = plan.push(r.max(), r.max(), close.to_string());
                    let (lo, hi) = (Loc::In(a, cl), Loc::In(b, 0));
                    plan.sels.push(if r.anchor <= r.head {
                        (lo, hi)
                    } else {
                        (hi, lo)
                    });
                }
                None => {
                    let i = plan.push(r.min(), r.max(), c.to_string());
                    plan.caret(Loc::In(i, cl));
                }
            }
            continue;
        }
        let off = r.head;
        let next = t.char_after(off);
        if (closing || is_quote(c)) && next == Some(c) {
            // Step over the closer that is already there.
            plan.caret(Loc::Old(off + cl));
            continue;
        }
        if closing {
            let line = t.line_of(off);
            let ls = t.start(line);
            // Only the first caret in a line's blanks lines the closer up: the piece it makes
            // covers the blanks before it, so a later caret there types a plain closer.
            let earlier = plan.pieces.last().is_some_and(|p| p.end > ls);
            if !earlier
                && t.slice(ls, off).trim().is_empty()
                && let Some(open) = t.opener_before(c, off)
            {
                // A closer on a blank line lines up with its opener's line.
                let indent = leading_ws(&t.body(t.line_of(open))).to_string();
                let text = format!("{indent}{c}");
                let n = text.len();
                let i = plan.push(ls, off, text);
                plan.caret(Loc::In(i, n));
                continue;
            }
        }
        if let Some(close) = closer_of(c)
            && opens_pair_before(next)
            && (!is_quote(c) || opens_pair_before(t.char_before(off)))
        {
            let i = plan.push(off, off, format!("{c}{close}"));
            plan.caret(Loc::In(i, cl));
            continue;
        }
        let i = plan.push(off, off, c.to_string());
        plan.caret(Loc::In(i, cl));
    }
    Ok(plan)
}

/// Python opens a block with a colon at the end of the line (`def f():`, `if x:`, `class A:`): the
/// next line goes one unit in. A comment's colon opens nothing.
fn opens_block(t: &Text, before_caret: &str) -> bool {
    t.b.lang == crate::languages::Language::Python
        && before_caret.trim_end().ends_with(':')
        && !before_caret.trim_start().starts_with('#')
}

fn plan_new_line(t: &Text, regions: &[Region]) -> Plan {
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: Undo::Own(EditType::InsertNewline),
    };
    for &r in regions {
        let (lo, hi) = (r.min(), r.max());
        let ls = t.start(t.line_of(lo));
        let first_half = t.slice(ls, lo);
        let second_half = t.slice(hi, t.end(t.line_of(hi)));
        let indent = leading_ws(&first_half);
        let new_indent = if has_unmatched_pair(&first_half) || opens_block(t, &first_half) {
            format!("{indent}{}", t.unit)
        } else if first_half.len() == indent.len() {
            // The caret is in the indent: the text after it keeps its column.
            indent.to_string()
        } else if second_half.trim().is_empty() || !second_half.starts_with(indent) {
            indent.to_string()
        } else {
            String::new()
        };
        let mut text = format!("{}{new_indent}", t.le);
        let caret = text.len();
        if let Some(open) = first_half.trim_end().chars().next_back()
            && matching_pair_direction(open) == Some(true)
            && let Some(close) = matching_char(open)
            && second_half.trim_start().starts_with(close)
        {
            text.push_str(t.le);
            text.push_str(indent);
        }
        let i = plan.push(lo, hi, text);
        plan.caret(Loc::In(i, caret));
    }
    plan
}

fn plan_delete(t: &Text, regions: &[Region], forward: bool) -> Plan {
    let all_carets = regions.iter().all(|r| r.is_caret());
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: if all_carets {
            Undo::Typing {
                kind: if forward {
                    TypingKind::DeleteForward
                } else {
                    TypingKind::DeleteBackward
                },
                starts_with_space: false,
                ends_with_space: false,
            }
        } else {
            Undo::Own(EditType::DeleteSelection)
        },
    };
    let unit = t.unit.len();
    for &r in regions {
        let (start, end) = if !r.is_caret() {
            (r.min(), r.max())
        } else if forward {
            (r.head, t.next_grapheme(r.head))
        } else {
            let off = r.head;
            let before = t.slice(t.start(t.line_of(off)), off);
            let start = if t.unit != "\t" && !before.is_empty() && before.bytes().all(|b| b == b' ')
            {
                // Soft tabs: back to the previous indent stop.
                let rem = before.len() % unit;
                off - if rem == 0 { unit } else { rem }
            } else {
                t.prev_grapheme(off)
            };
            // An empty pair goes together.
            let mut end = off;
            if let Some(open) = t.char_after(start)
                && start + open.len_utf8() == off
                && let Some(close) = closer_of(open)
                && t.char_after(off) == Some(close)
            {
                end = off + close.len_utf8();
            }
            (start, end)
        };
        if start == end {
            plan.caret(Loc::Old(r.head));
        } else {
            let i = plan.push(start, end, String::new());
            plan.caret(Loc::In(i, 0));
        }
    }
    plan
}

fn plan_delete_word(t: &Text, regions: &[Region]) -> Plan {
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: Undo::Own(EditType::DeleteWord),
    };
    for &r in regions {
        let (start, end) = if r.is_caret() {
            let found = t.b.inner.move_word_backward_deletion(r.head).min(r.head);
            (t.grapheme_floor(found), r.head)
        } else {
            (r.min(), r.max())
        };
        if start == end {
            plan.caret(Loc::Old(r.head));
        } else {
            let i = plan.push(start, end, String::new());
            plan.caret(Loc::In(i, 0));
        }
    }
    plan
}

fn keep_regions(plan: &mut Plan, regions: &[Region]) {
    plan.sels = regions
        .iter()
        .map(|r| (Loc::Old(r.anchor), Loc::Old(r.head)))
        .collect();
}

fn plan_insert_pair(regions: &[Region], open: &str, close: &str) -> Result<Plan, Error> {
    if open.is_empty()
        || close.is_empty()
        || open.contains(['\n', '\r'])
        || close.contains(['\n', '\r'])
    {
        return Err(Error::refused(
            Code::BadEdit,
            "a pair is two non-empty pieces on one line",
        ));
    }
    if (open.len() + close.len()).saturating_mul(regions.len()) > MAX_EDIT_BYTES {
        return Err(Error::Limit("command inserts too much text".into()));
    }
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: Undo::Own(EditType::InsertChars),
    };
    for &r in regions {
        if r.is_caret() {
            let i = plan.push(r.head, r.head, format!("{open}{close}"));
            plan.caret(Loc::In(i, open.len()));
        } else {
            // A selection is wrapped and stays selected inside the pair.
            let a = plan.push(r.min(), r.min(), open.to_string());
            let b = plan.push(r.max(), r.max(), close.to_string());
            let (lo, hi) = (Loc::In(a, open.len()), Loc::In(b, 0));
            plan.sels.push(if r.anchor <= r.head {
                (lo, hi)
            } else {
                (hi, lo)
            });
        }
    }
    Ok(plan)
}

fn plan_insert_tab(t: &Text, regions: &[Region]) -> Plan {
    if regions.iter().any(|r| !r.is_caret()) {
        return plan_indent(t, regions, false);
    }
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: Undo::Own(EditType::Indent),
    };
    for &r in regions {
        let text = if t.unit == "\t" {
            "\t".to_string()
        } else {
            let unit = t.unit.len();
            let column = t.slice(t.start(t.line_of(r.head)), r.head).chars().count();
            " ".repeat(unit - column % unit)
        };
        let n = text.len();
        let i = plan.push(r.head, r.head, text);
        plan.caret(Loc::In(i, n));
    }
    plan
}

fn plan_indent(t: &Text, regions: &[Region], outdent: bool) -> Plan {
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: Undo::Own(if outdent {
            EditType::Outdent
        } else {
            EditType::Indent
        }),
    };
    let unit = t.unit.len();
    for line in t.lines(regions) {
        let body = t.body(line);
        if body.is_empty() {
            continue;
        }
        let ls = t.start(line);
        let lead = leading_ws(&body);
        let nonblank = ls + lead.len();
        if outdent {
            let n = if t.unit == "\t" || lead.ends_with('\t') {
                usize::from(!lead.is_empty())
            } else {
                let spaces = lead.len() - lead.trim_end_matches(' ').len();
                let rem = lead.len() % unit;
                spaces.min(if rem == 0 { unit } else { rem })
            };
            if n > 0 {
                plan.push(nonblank - n, nonblank, String::new());
            }
        } else if t.unit == "\t" {
            plan.push(nonblank, nonblank, "\t".into());
        } else {
            let n = unit - lead.len() % unit;
            plan.push(nonblank, nonblank, " ".repeat(n));
        }
    }
    keep_regions(&mut plan, regions);
    plan
}

fn plan_toggle_comment(t: &Text, regions: &[Region]) -> Plan {
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: Undo::Own(EditType::ToggleComment),
    };
    keep_regions(&mut plan, regions);
    let Some(token) = t.b.lang.line_comment() else {
        return plan;
    };
    let mut lines = Vec::new();
    let mut commented = true;
    let mut smallest = usize::MAX;
    for line in t.lines(regions) {
        let body = t.body(line);
        let indent = leading_ws(&body).len();
        let rest = &body[indent..];
        if rest.is_empty() {
            continue;
        }
        smallest = smallest.min(indent);
        commented &= rest.starts_with(token);
        let space = rest.strip_prefix(token).is_some_and(|r| r.starts_with(' '));
        lines.push((t.start(line), indent, space));
    }
    for (ls, indent, space) in lines {
        if commented {
            let at = ls + indent;
            plan.push(at, at + token.len() + usize::from(space), String::new());
        } else {
            let at = ls + smallest;
            plan.push(at, at, format!("{token} "));
        }
    }
    plan
}

/// Runs of whole lines the regions cover, adjacent runs joined, with the regions in each.
fn line_blocks(t: &Text, regions: &[Region]) -> Vec<(usize, usize, Vec<Region>)> {
    let mut blocks: Vec<(usize, usize, Vec<Region>)> = Vec::new();
    for &r in regions {
        let (a, b) = t.lines_of(r);
        match blocks.last_mut() {
            Some(last) if a <= last.1 + 1 => {
                last.1 = last.1.max(b);
                last.2.push(r);
            }
            _ => blocks.push((a, b, vec![r])),
        }
    }
    blocks
}

fn strip_le(s: &str) -> &str {
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s)
}

fn plan_move_lines(t: &Text, regions: &[Region], up: bool) -> Plan {
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: Undo::Own(EditType::MoveLine),
    };
    let last_line = t.last_line();
    for (first, last, rs) in line_blocks(t, regions) {
        let bs = t.start(first);
        let be = t.start(last + 1);
        let block = t.slice(bs, be);
        let block_has_le = last < last_line;
        let movable = if up { first > 0 } else { last < last_line };
        if !movable {
            for r in rs {
                plan.sels.push((Loc::Old(r.anchor), Loc::Old(r.head)));
            }
            continue;
        }
        let (start, end, text, shift) = if up {
            let above_start = t.start(first - 1);
            let above = t.slice(above_start, bs);
            let text = if block_has_le {
                format!("{block}{above}")
            } else {
                format!("{block}{}{}", t.le, strip_le(&above))
            };
            (above_start, be, text, 0)
        } else {
            let below_end = t.start(last + 2);
            let below = t.slice(be, below_end);
            if last + 1 < last_line {
                let shift = below.len();
                (bs, below_end, format!("{below}{block}"), shift)
            } else {
                let shift = below.len() + t.le.len();
                let text = format!("{below}{}{}", t.le, strip_le(&block));
                (bs, below_end, text, shift)
            }
        };
        let n = text.len();
        let i = plan.push(start, end, text);
        for r in rs {
            let at = |o: usize| Loc::In(i, (shift + o - bs).min(n));
            plan.sels.push((at(r.anchor), at(r.head)));
        }
    }
    plan
}

fn plan_duplicate(t: &Text, regions: &[Region]) -> Plan {
    let mut plan = Plan {
        pieces: Vec::new(),
        sels: Vec::new(),
        undo: Undo::Own(EditType::Other),
    };
    let last_line = t.last_line();
    for (first, last, rs) in line_blocks(t, regions) {
        let bs = t.start(first);
        let be = t.start(last + 1);
        let block = t.slice(bs, be);
        let text = if last < last_line {
            block
        } else {
            format!("{}{block}", t.le)
        };
        // The selections move to the copy, which ends where the inserted text ends.
        let lead = text.len() - (be - bs);
        let i = plan.push(be, be, text);
        for r in rs {
            let at = |o: usize| Loc::In(i, lead + o - bs);
            plan.sels.push((at(r.anchor), at(r.head)));
        }
    }
    plan
}

fn plan_select_next(t: &Text, regions: &[Region]) -> Plan {
    let primary = regions[0];
    if primary.is_caret() {
        let (s, e) = t.b.inner.select_word(primary.head);
        let mut out = regions.to_vec();
        if s < e && t.slice(s, e).chars().any(|c| !c.is_whitespace()) {
            out[0] = Region { anchor: s, head: e };
        }
        return Plan::select(normalize(out));
    }
    if regions.len() >= MAX_SELECTIONS {
        return Plan::select(regions.iter().copied());
    }
    let needle = t.slice(primary.min(), primary.max());
    let overlaps = |s: usize, e: usize| {
        let i = regions.partition_point(|r| r.max() <= s);
        regions.get(i).is_some_and(|r| r.min() < e)
    };
    let len = t.len();
    let from = regions.iter().map(|r| r.max()).max().unwrap_or(0);
    let found = [(from, len), (0, len)].into_iter().find_map(|(a, b)| {
        let hay = t.slice(a, b);
        hay.match_indices(needle.as_str())
            .map(|(i, m)| (a + i, a + i + m.len()))
            .find(|&(s, e)| !overlaps(s, e))
    });
    let mut out = regions.to_vec();
    if let Some((s, e)) = found {
        out.push(Region { anchor: s, head: e });
    }
    Plan::select(normalize(out))
}

/// Revision, kind and selection checks shared by every command. Selections come back sorted
/// and merged.
fn prepare(b: &DocBuffer, request: &CommandRequest) -> Result<Vec<Region>, Error> {
    b.check_revision(request.revision)?;
    b.require_text()?;
    if request.selections.is_empty() {
        return Err(Error::refused(Code::BadEdit, "no selections"));
    }
    if request.selections.len() > MAX_SELECTIONS {
        return Err(Error::Limit(format!("at most {MAX_SELECTIONS} selections")));
    }
    let mut regions = Vec::with_capacity(request.selections.len());
    for s in &request.selections {
        regions.push(Region {
            anchor: b.offset_of(s.anchor)?,
            head: b.offset_of(s.head)?,
        });
    }
    Ok(normalize(regions))
}

fn sels_of(b: &DocBuffer, regions: &[Region]) -> Vec<Sel> {
    regions
        .iter()
        .map(|r| Sel {
            anchor: b.pos_of(r.anchor),
            head: b.pos_of(r.head),
        })
        .collect()
}

/// `ExpandSelection`, read-only: each selection grows through `DocBuffer::expand_selection`,
/// the function behind `Workspace::expand_selection`.
/// Carets at byte offsets, as selections.
pub(crate) fn carets_of(b: &DocBuffer, carets: &[usize]) -> Vec<Sel> {
    carets
        .iter()
        .map(|&at| {
            let at = b.pos_of(at);
            Sel {
                anchor: at,
                head: at,
            }
        })
        .collect()
}

pub(crate) fn expand(
    b: &DocBuffer,
    request: &CommandRequest,
    slice: Option<std::time::Duration>,
) -> Result<CommandResult, Error> {
    let regions = prepare(b, request)?;
    let mut out = Vec::with_capacity(regions.len());
    for r in regions {
        let (s, e) = b.expand_selection(b.pos_of(r.min()), b.pos_of(r.max()), slice)?;
        let (s, e) = (b.offset_of(s)?, b.offset_of(e)?);
        out.push(if r.anchor <= r.head {
            Region { anchor: s, head: e }
        } else {
            Region { anchor: e, head: s }
        });
    }
    Ok(CommandResult {
        revision: b.revision(),
        selections: sels_of(b, &normalize(out)),
        changed: None,
    })
}

/// Sorts the pieces and joins those that touch (two insertions at one offset, a range ending
/// where the next starts) or that are deletions overlapping each other (backspaces from carets
/// close together), pointing the locations at the joined pieces. Any other overlap is refused.
fn join_pieces(pieces: Vec<Piece>, sels: &mut [(Loc, Loc)]) -> Result<Vec<Piece>, Error> {
    let mut order: Vec<(usize, Piece)> = pieces.into_iter().enumerate().collect();
    // Stable, so insertions at one offset keep their order.
    order.sort_by_key(|(_, p)| (p.start, p.end));
    let mut out: Vec<Piece> = Vec::with_capacity(order.len());
    // Piece index as planned -> (joined index, bytes of joined text before it).
    let mut moved = vec![(0, 0); order.len()];
    for (i, p) in order {
        let at = out.len().saturating_sub(1);
        if let Some(last) = out.last_mut() {
            if p.start < last.end {
                if !(p.text.is_empty() && last.text.is_empty()) {
                    return Err(Error::Invalid("internal: command edits overlap".into()));
                }
                last.end = last.end.max(p.end);
                moved[i] = (at, 0);
                continue;
            }
            if p.start == last.end {
                moved[i] = (at, last.text.len());
                last.end = p.end;
                last.text.push_str(&p.text);
                continue;
            }
        }
        moved[i] = (out.len(), 0);
        out.push(p);
    }
    for (a, h) in sels.iter_mut() {
        for loc in [a, h] {
            if let Loc::In(i, k) = *loc {
                let (j, base) = moved[i];
                *loc = Loc::In(j, base + k);
            }
        }
    }
    Ok(out)
}

/// The lines the pieces touch, before and after.
fn line_change(t: &Text, pieces: &[Piece]) -> Option<LineChange> {
    let ranges: Vec<(usize, usize, &str)> = pieces
        .iter()
        .map(|p| (p.start, p.end, p.text.as_str()))
        .collect();
    line_change_of(t.rope(), &ranges)
}

/// The lines that replacing `ranges` (sorted, not overlapping, with their new text) in `old`
/// touches, before and after.
pub(crate) fn line_change_of(old: &Rope, ranges: &[(usize, usize, &str)]) -> Option<LineChange> {
    let (first, last) = (ranges.first()?, ranges.last()?);
    let t = RopeTextRef::new(old);
    let at_line_start = |off: usize| off == 0 || old.byte_at(off - 1) == b'\n';
    let first_line = t.line_of_offset(first.0) as isize;
    let mut last_line = t.line_of_offset(last.1) as isize;
    // A last piece that ends at a line start in both texts leaves the line after it untouched.
    let new_ends_line = if last.2.is_empty() {
        at_line_start(last.0)
    } else {
        last.2.ends_with('\n')
    };
    if at_line_start(last.1) && new_ends_line {
        last_line -= 1;
    }
    let mut delta = 0isize;
    for &(start, end, text) in ranges {
        let old = (t.line_of_offset(end) - t.line_of_offset(start)) as isize;
        delta += text.matches('\n').count() as isize - old;
    }
    let removed = last_line + 1 - first_line;
    Some(LineChange {
        first: first_line as u32,
        removed: removed as u32,
        inserted: (removed + delta) as u32,
    })
}

/// Every command but `ExpandSelection`.
pub(crate) fn run(
    b: &mut DocBuffer,
    request: CommandRequest,
    origin: Origin,
) -> Result<CommandResult, Error> {
    let regions = prepare(b, &request)?;
    let t = Text::new(b);
    let mut plan = match &request.command {
        EditorCommand::Insert { text } => plan_insert(&t, &regions, text)?,
        EditorCommand::InsertPair { open, close } => plan_insert_pair(&regions, open, close)?,
        EditorCommand::InsertTab => plan_insert_tab(&t, &regions),
        EditorCommand::NewLine => plan_new_line(&t, &regions),
        EditorCommand::DeleteBackward => plan_delete(&t, &regions, false),
        EditorCommand::DeleteForward => plan_delete(&t, &regions, true),
        EditorCommand::DeleteWordBackward => plan_delete_word(&t, &regions),
        EditorCommand::Indent => plan_indent(&t, &regions, false),
        EditorCommand::Outdent => plan_indent(&t, &regions, true),
        EditorCommand::ToggleLineComment => plan_toggle_comment(&t, &regions),
        EditorCommand::MoveLineUp => plan_move_lines(&t, &regions, true),
        EditorCommand::MoveLineDown => plan_move_lines(&t, &regions, false),
        EditorCommand::DuplicateLine => plan_duplicate(&t, &regions),
        EditorCommand::SelectNextMatch => plan_select_next(&t, &regions),
        EditorCommand::SelectAll => Plan::select([Region {
            anchor: 0,
            head: t.len(),
        }]),
        EditorCommand::ExpandSelection => return expand(b, &request, None),
    };
    let pieces = join_pieces(std::mem::take(&mut plan.pieces), &mut plan.sels)?;
    let total: usize = pieces.iter().map(|p| p.text.len()).sum();
    if total > MAX_EDIT_BYTES {
        return Err(Error::Limit("command inserts too much text".into()));
    }
    let changed = line_change(&t, &pieces);
    // `shifts[i]`: how far the pieces before piece `i` move the text after them.
    let mut shifts = Vec::with_capacity(pieces.len() + 1);
    let mut shift = 0isize;
    shifts.push(0);
    for p in &pieces {
        shift += p.text.len() as isize - (p.end - p.start) as isize;
        shifts.push(shift);
    }
    let moved = |off: usize, i: usize| (off as isize + shifts[i]) as usize;
    let resolve = |loc: Loc| -> usize {
        match loc {
            Loc::In(i, k) => moved(pieces[i].start, i) + k.min(pieces[i].text.len()),
            Loc::Old(o) => {
                // The first piece that ends after `o`; insertions at `o` count as before it.
                let i = pieces.partition_point(|p| p.end <= o);
                match pieces.get(i) {
                    Some(p) if p.start < o => moved(p.start, i) + p.text.len(),
                    _ => moved(o, i),
                }
            }
        }
    };
    let after: Vec<Region> = plan
        .sels
        .iter()
        .map(|&(a, h)| Region {
            anchor: resolve(a),
            head: resolve(h),
        })
        .collect();
    let after = normalize(after);
    let carets_before: Vec<usize> = regions.iter().map(|r| r.head).collect();
    let all_carets = regions.iter().all(|r| r.is_caret()) && after.iter().all(|r| r.is_caret());
    let (edit_type, typing) = match (origin, plan.undo) {
        (
            Origin::User,
            Undo::Typing {
                kind,
                starts_with_space,
                ends_with_space,
            },
        ) if all_carets => {
            let join = b
                .typing
                .as_ref()
                .is_some_and(|run| run.continues(kind, &carets_before, starts_with_space));
            let edit_type = if kind == TypingKind::Insert {
                EditType::InsertChars
            } else {
                EditType::Delete
            };
            let run = Typing {
                kind,
                carets: after.iter().map(|r| r.head).collect(),
                after_space: ends_with_space,
            };
            (edit_type, Some((join, run)))
        }
        (Origin::User, Undo::Typing { kind, .. }) => (
            if kind == TypingKind::Insert {
                EditType::InsertChars
            } else {
                EditType::DeleteSelection
            },
            None,
        ),
        (Origin::User, Undo::Own(edit_type)) => (edit_type, None),
        (Origin::Senko, _) => (EditType::Other, None),
    };
    if pieces.is_empty() {
        // No text change: a step over a closer keeps its typing run going; anything else ends it.
        b.typing = match typing {
            Some((true, run)) => Some(run),
            _ => None,
        };
        return Ok(CommandResult {
            revision: b.revision(),
            selections: sels_of(b, &after),
            changed: None,
        });
    }
    let ranges: Vec<(usize, usize, &str)> = pieces
        .iter()
        .map(|p| (p.start, p.end, p.text.as_str()))
        .collect();
    let join = typing.as_ref().is_some_and(|(join, _)| *join);
    let revision = b.apply(&ranges, edit_type, join)?;
    b.typing = typing.map(|(_, run)| run);
    Ok(CommandResult {
        revision,
        selections: sels_of(b, &after),
        changed,
    })
}
