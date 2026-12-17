// Written for Senko; no code is copied from Lapce here. It takes the place of Lapce's
// lapce-core/src/syntax/mod.rs, which is MPL-2.0 (derived from Helix) and uses `unsafe`, so it
// is not forked. The language table is static (`languages.rs`), the tree is kept in step with
// edits (`edit.rs`) and reparsed lazily, and highlighting, brackets, folds and selection growth
// are computed on demand for the lines asked about.

pub(crate) mod edit;
mod highlight;
pub(crate) mod util;

pub use highlight::{SCOPES, Span};

use crate::{
    buffer::DocBuffer,
    languages::{self, Language},
    workspace::{Error, MAX_LINE_BYTES, Pos},
};
use floem_editor_core::buffer::rope_text::{RopeText, RopeTextRef};
use lapce_xi_rope::Rope;
use std::{
    cell::Cell,
    collections::BTreeSet,
    ops::ControlFlow,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tree_sitter::{InputEdit, Node, ParseOptions, Parser, Point, Tree};

/// A parse that takes longer than this in all (the work of every slice added up) is abandoned,
/// and the buffer stays unstyled until it is reopened: trying again on the next edit would
/// cost the whole budget per keystroke.
const PARSE_BUDGET: Duration = Duration::from_secs(2);

/// The parse work one sliced call does before it answers without a tree (`SE_LINES`): half a
/// frame, so a keystroke queued behind the call never waits a whole one for the parser.
pub const PARSE_SLICE: Duration = Duration::from_millis(8);

/// A slice looks at the clock only after this many progress reports (tree-sitter makes one
/// every 100 parse operations, so about 6,000 operations, under a millisecond). A small file,
/// and the reparse after a keystroke in most files, therefore finish in the call that started
/// them however loaded the machine is.
const MIN_SLICE_CHECKS: u32 = 64;

/// Edits a parse under way remembers to bring its tree up to date when it finishes. Past
/// this the parse is dropped and the next call starts one for the text as it is then.
const MAX_PENDING_EDITS: usize = 10_000;

thread_local! {
    /// Tests only (`__set_parse_budget`): a budget in place of `PARSE_BUDGET` on this thread.
    static BUDGET: Cell<Option<Duration>> = const { Cell::new(None) };
    /// Tests only (`__parses`): parses started on this thread.
    static PARSES: Cell<u64> = const { Cell::new(0) };
}

/// Test hook: the parse budget on this thread (`None`: the usual one).
#[doc(hidden)]
pub fn __set_parse_budget(budget: Option<Duration>) {
    BUDGET.with(|b| b.set(budget));
}

/// Test hook: how many parses were started on this thread (a resumed parse counts once).
#[doc(hidden)]
pub fn __parses() -> u64 {
    PARSES.with(Cell::get)
}
/// Brackets are looked for this far when there is no usable tree.
const BRACKET_SCAN_BYTES: usize = 256 << 10;
const BRACKET_SCAN_LINES: usize = 5000;
const MAX_FOLD_NODES: usize = 1_000_000;

static BLANK: [u8; 4096] = [b' '; 4096];

/// A parse under way. tree-sitter 0.27 keeps its place when the progress callback stops it
/// and goes on from there in the next `parse` call on the same parser, as long as it is given
/// the same text: so the job owns the parser and the text it started on (a rope shares its
/// storage with the buffer's, so the copy costs nothing). Edits made meanwhile are remembered
/// and applied to the finished tree, which then is the starting point of an incremental parse
/// of the text as it is by then.
struct Job {
    parser: Parser,
    /// The text being parsed: the buffer's at `rev`.
    text: Rope,
    rev: u64,
    /// The tree the parse started from (already edited to match `text`), never edited after.
    base: Option<Tree>,
    /// Edits since `rev`, in order.
    pending: Vec<InputEdit>,
    /// Parse work so far, against the give-up budget.
    spent: Duration,
}

#[derive(Default)]
pub(crate) struct SyntaxState {
    /// The last finished tree, with every later edit applied.
    tree: Option<Tree>,
    /// Revision the tree describes; `None` if edits were applied to it since.
    valid_rev: Option<u64>,
    /// A parse ran out of its budget: no more parses until the buffer is reopened.
    gave_up: bool,
    job: Option<Job>,
}

/// What a call found: the tree of the current revision, a parse still under way (ask again),
/// or nothing to wait for (plain text, or a parse that was given up).
pub(crate) enum Parsed {
    Ready(Tree),
    Pending,
    Absent,
}

impl Parsed {
    fn tree(self) -> Option<Tree> {
        match self {
            Parsed::Ready(tree) => Some(tree),
            _ => None,
        }
    }
}

/// Lines with their spans. `styled` is `false` while a parse is under way: the lines are then
/// plain (no spans, never spans of an older revision) and the caller asks again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledLines {
    pub lines: Vec<(String, Vec<Span>)>,
    pub styled: bool,
}

impl SyntaxState {
    /// Keeps the tree in step with an edit batch; it is reparsed (incrementally) on next use.
    /// A parse under way goes on with the text it started on and remembers the edits.
    pub fn apply(&mut self, edits: &[InputEdit]) {
        if let Some(t) = &mut self.tree {
            for e in edits {
                t.edit(e);
            }
        }
        if let Some(job) = &mut self.job {
            if job.pending.len() + edits.len() > MAX_PENDING_EDITS {
                self.job = None;
            } else {
                job.pending.extend_from_slice(edits);
            }
        }
        self.valid_rev = None;
    }

    /// Drops the tree and any parse under way (after a caught panic), so the next use parses
    /// from scratch, unless a parse already gave up.
    pub fn reset(&mut self) {
        *self = Self {
            gave_up: self.gave_up,
            ..Self::default()
        };
    }

    pub fn has_tree(&self) -> bool {
        self.tree.is_some()
    }

    /// Whether edits must be reported through `apply`: there is a tree, or a parse under way
    /// that will become one.
    pub fn follows_edits(&self) -> bool {
        self.tree.is_some() || self.job.is_some()
    }
}

fn lock(m: &Mutex<SyntaxState>) -> MutexGuard<'_, SyntaxState> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How one `parse` call on a job ended.
enum Step {
    Done(Tree),
    /// The slice ran out; the parser keeps its place.
    Paused,
    /// The give-up budget ran out, or the parser failed.
    GaveUp,
}

impl Job {
    /// Parses on until the tree is done, `stop` says the slice is over (it is asked at every
    /// progress report), or the job's work in all passes `budget`.
    fn step(&mut self, budget: Duration, mut stop: impl FnMut() -> bool) -> Step {
        let Job {
            parser,
            text,
            base,
            spent,
            ..
        } = self;
        let rope: &Rope = text;
        let len = rope.len();
        let rt = RopeTextRef::new(rope);
        // Text past `MAX_LINE_BYTES` of a line is fed to the parser as blanks of the same length,
        // so a minified or generated line costs nothing and offsets still match the buffer.
        let mut read = |byte: usize, _: Point| -> &[u8] {
            if byte >= len {
                return &[];
            }
            let Some(chunk) = rope.iter_chunks(byte..len).next() else {
                return &[];
            };
            let chunk = chunk.as_bytes();
            let line = rt.line_of_offset(byte);
            if byte - rt.offset_of_line(line) < MAX_LINE_BYTES {
                return chunk;
            }
            let eols = chunk.iter().take_while(|&&b| is_eol(b)).count();
            if eols > 0 {
                return &chunk[..eols];
            }
            let n = chunk
                .iter()
                .position(|&b| is_eol(b))
                .unwrap_or(chunk.len())
                .min(BLANK.len());
            &BLANK[..n]
        };
        let begun = Instant::now();
        let before = *spent;
        let (mut paused, mut over) = (false, false);
        let mut progress = |_: &tree_sitter::ParseState| {
            if before + begun.elapsed() > budget {
                over = true;
                return ControlFlow::Break(());
            }
            if stop() {
                paused = true;
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        };
        let tree = parser.parse_with_options(
            &mut read,
            base.as_ref(),
            Some(ParseOptions::new().progress_callback(&mut progress)),
        );
        *spent = before + begun.elapsed();
        match tree {
            Some(tree) => Step::Done(tree),
            None if paused && !over => Step::Paused,
            // Stopped by the budget, or by the parser itself (it then starts over on the next
            // call, so asking again would cost a whole parse each time).
            None => Step::GaveUp,
        }
    }
}

fn is_eol(b: u8) -> bool {
    b == b'\n' || b == b'\r'
}

fn open_close(kind: &str) -> Option<(&'static str, bool)> {
    // (the other bracket, whether `kind` is the opening one)
    Some(match kind {
        "(" => (")", true),
        "[" => ("]", true),
        "{" => ("}", true),
        ")" => ("(", false),
        "]" => ("[", false),
        "}" => ("{", false),
        _ => return None,
    })
}

impl DocBuffer {
    /// The tree for the current text, parsing (incrementally) if it is out of date. With a
    /// `slice`, the parse stops once that much time has gone by in this call and goes on in
    /// the next one (`Pending`); without one it runs to its end or to the give-up budget.
    pub(crate) fn parsed(&self, slice: Option<Duration>) -> Parsed {
        let Some(d) = languages::def(self.lang) else {
            return Parsed::Absent;
        };
        let mut st = lock(&self.syntax);
        let rev = self.revision();
        if st.valid_rev == Some(rev) {
            return st.tree.clone().map_or(Parsed::Absent, Parsed::Ready);
        }
        if st.gave_up {
            return Parsed::Absent;
        }
        let budget = BUDGET.with(Cell::get).unwrap_or(PARSE_BUDGET);
        let started = Instant::now();
        let mut checks = 0u32;
        let mut stop = || {
            checks += 1;
            checks > MIN_SLICE_CHECKS && slice.is_some_and(|s| started.elapsed() >= s)
        };
        loop {
            if st.job.is_none() {
                let mut parser = Parser::new();
                if parser.set_language(&d.grammar).is_err() {
                    return Parsed::Absent;
                }
                PARSES.with(|n| n.set(n.get() + 1));
                st.job = Some(Job {
                    parser,
                    text: self.inner.text().clone(),
                    rev,
                    base: st.tree.clone(),
                    pending: Vec::new(),
                    spent: Duration::ZERO,
                });
            }
            let step = match &mut st.job {
                Some(job) => job.step(budget, &mut stop),
                None => Step::GaveUp,
            };
            match step {
                Step::Paused => return Parsed::Pending,
                Step::GaveUp => {
                    st.job = None;
                    st.tree = None;
                    st.gave_up = true;
                    return Parsed::Absent;
                }
                Step::Done(mut tree) => {
                    let Some(job) = st.job.take() else {
                        return Parsed::Absent;
                    };
                    if job.rev == rev && job.pending.is_empty() {
                        st.tree = Some(tree.clone());
                        st.valid_rev = Some(rev);
                        return Parsed::Ready(tree);
                    }
                    // The text moved on while this parse ran. Its tree, brought up to date
                    // with the edits made since, is where the parse of the current text
                    // starts. (A revision that moved without edits cannot happen; if it did,
                    // the tree would be of unknown text, so it is dropped.)
                    if job.pending.is_empty() {
                        st.tree = None;
                    } else {
                        for e in &job.pending {
                            tree.edit(e);
                        }
                        st.tree = Some(tree);
                    }
                    if stop() {
                        return Parsed::Pending;
                    }
                }
            }
        }
    }

    pub fn reset_syntax(&self) {
        lock(&self.syntax).reset();
    }

    pub(crate) fn pos_of(&self, offset: usize) -> Pos {
        let rope = self.inner.text();
        let rt = RopeTextRef::new(rope);
        let offset = offset.min(rope.len());
        let line = rt.line_of_offset(offset);
        let ls = rt.offset_of_line(line);
        let text = rope.slice_to_cow(ls..offset);
        Pos {
            line: line as u32,
            col: text.encode_utf16().count() as u32,
        }
    }

    pub fn styled_lines(&self, first: u32, count: u32) -> Result<Vec<(String, Vec<Span>)>, Error> {
        Ok(self.styled_lines_within(first, count, None)?.lines)
    }

    /// `styled_lines` whose parse work is bounded by `slice` (see `parsed`). While the parse
    /// is under way the lines come plain, with `styled: false`.
    pub fn styled_lines_within(
        &self,
        first: u32,
        count: u32,
        slice: Option<Duration>,
    ) -> Result<StyledLines, Error> {
        let lines = self.lines(first, count)?;
        if self.lang == Language::Sql {
            let spans = highlight::highlight_sql(&lines);
            return Ok(StyledLines {
                lines: lines.into_iter().zip(spans).collect(),
                styled: true,
            });
        }
        let parsed = self.parsed(slice);
        let styled = !matches!(parsed, Parsed::Pending);
        let spans = match (parsed.tree(), highlight::compiled(self.lang)) {
            (Some(tree), Some(c)) if !lines.is_empty() => {
                let rope = self.inner.text();
                let rt = RopeTextRef::new(rope);
                let starts: Vec<usize> = (0..lines.len())
                    .map(|i| rt.offset_of_line(first as usize + i))
                    .collect();
                highlight::highlight(c, &tree, rope, &starts, &lines)
            }
            _ => vec![Vec::new(); lines.len()],
        };
        Ok(StyledLines {
            lines: lines.into_iter().zip(spans).collect(),
            styled,
        })
    }

    /// The bracket matching the one at `at` (or just before it), if any.
    /// `slice` bounds the parse work as for `styled_lines_within`; without a tree yet, the
    /// text is scanned instead.
    pub fn bracket_match(&self, at: Pos, slice: Option<Duration>) -> Result<Option<Pos>, Error> {
        let rope = self.inner.text();
        let rt = RopeTextRef::new(rope);
        let here = self.offset_of(at)?;
        let ls = rt.offset_of_line(at.line as usize);
        let content = self.inner.line_content(at.line as usize);
        let local = here - ls;
        let is_bracket = |c: char| c.is_ascii() && open_close(c.encode_utf8(&mut [0; 4])).is_some();
        let (off, ch) = match content[local..].chars().next() {
            Some(c) if is_bracket(c) => (here, c),
            _ => match content[..local].chars().next_back() {
                Some(c) if is_bracket(c) => (here - 1, c),
                _ => return Ok(None),
            },
        };
        let mine = ch.to_string();
        let Some((other, opening)) = open_close(&mine) else {
            return Ok(None);
        };
        if let Some(tree) = self.parsed(slice).tree()
            && let Some(m) = tree_bracket(&tree, off, &mine, other, opening)
        {
            return Ok(Some(self.pos_of(m)));
        }
        Ok(self
            .scan_bracket(off, ch as u8, other.as_bytes()[0], opening)
            .map(|m| self.pos_of(m)))
    }

    /// Plain depth counting, for text without a tree (and when the tree has no answer).
    fn scan_bracket(&self, off: usize, mine: u8, other: u8, opening: bool) -> Option<usize> {
        let rope = self.inner.text();
        let mut depth = 0usize;
        if opening {
            let mut pos = off;
            for chunk in rope.iter_chunks(off..rope.len()) {
                for &b in chunk.as_bytes() {
                    if pos - off > BRACKET_SCAN_BYTES {
                        return None;
                    }
                    if b == mine {
                        depth += 1;
                    } else if b == other {
                        depth -= 1;
                        if depth == 0 {
                            return Some(pos);
                        }
                    }
                    pos += 1;
                }
            }
        } else {
            // Start at a line start so the slice cannot begin inside a character.
            let rt = RopeTextRef::new(rope);
            let line = rt.line_of_offset(off);
            let start = rt.offset_of_line(line.saturating_sub(BRACKET_SCAN_LINES));
            let text = rope.slice_to_cow(start..off + 1);
            for (i, &b) in text.as_bytes().iter().enumerate().rev() {
                if b == mine {
                    depth += 1;
                } else if b == other {
                    depth -= 1;
                    if depth == 0 {
                        return Some(start + i);
                    }
                }
            }
        }
        None
    }

    /// Foldable line ranges `(first, last)`: `first` stays visible, the rest through `last` (the
    /// line with the closing bracket, or the last line of an indented block) folds away.
    /// None while a sliced parse is under way.
    pub fn folds(&self, slice: Option<Duration>) -> Result<Vec<(u32, u32)>, Error> {
        let Some(tree) = self.parsed(slice).tree() else {
            return Ok(Vec::new());
        };
        let python = self.lang == Language::Python;
        let mut out = BTreeSet::new();
        let mut cursor = tree.walk();
        let mut visited = 0usize;
        'walk: loop {
            let node = cursor.node();
            visited += 1;
            if visited > MAX_FOLD_NODES {
                break;
            }
            if let Some(f) = fold_of(node, python) {
                out.insert(f);
            }
            if cursor.goto_first_child() {
                continue;
            }
            loop {
                if cursor.goto_next_sibling() {
                    continue 'walk;
                }
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        let mut v: Vec<_> = out.into_iter().collect();
        v.sort_by_key(|&(a, b)| (a, std::cmp::Reverse(b)));
        Ok(v)
    }

    /// Grows the selection to the smallest named syntax node that strictly contains it.
    /// The selection comes back as it is while a sliced parse is under way.
    pub fn expand_selection(
        &self,
        start: Pos,
        end: Pos,
        slice: Option<Duration>,
    ) -> Result<(Pos, Pos), Error> {
        let (s, e) = (self.offset_of(start)?, self.offset_of(end)?);
        let (s, e) = if s <= e { (s, e) } else { (e, s) };
        let Some(tree) = self.parsed(slice).tree() else {
            return Ok((start, end));
        };
        let mut node = tree.root_node().descendant_for_byte_range(s, e);
        while let Some(n) = node {
            let (ns, ne) = (n.start_byte(), n.end_byte());
            let contains = ns <= s && e <= ne;
            let grows = ns < s || e < ne;
            if n.is_named() && contains && grows {
                return Ok((self.pos_of(ns), self.pos_of(ne)));
            }
            node = n.parent();
        }
        Ok((self.pos_of(s), self.pos_of(e)))
    }
}

fn tree_bracket(tree: &Tree, off: usize, mine: &str, other: &str, opening: bool) -> Option<usize> {
    let leaf = tree.root_node().descendant_for_byte_range(off, off + 1)?;
    if leaf.kind() != mine || leaf.start_byte() != off {
        return None;
    }
    let parent = leaf.parent()?;
    let mut cur = leaf;
    let mut depth = 0usize;
    loop {
        cur = if opening {
            cur.next_sibling()?
        } else {
            cur.prev_sibling()?
        };
        if cur.kind() == mine {
            depth += 1;
        } else if cur.kind() == other {
            if depth == 0 {
                return Some(cur.start_byte());
            }
            depth -= 1;
        }
        if cur.parent() != Some(parent) {
            return None;
        }
    }
}

fn fold_of(node: Node, python: bool) -> Option<(u32, u32)> {
    let n = node.child_count();
    if n >= 2 {
        let first = node.child(0)?;
        let last = node.child(n - 1)?;
        if let Some((close, true)) = open_close(first.kind())
            && last.kind() == close
        {
            let (a, b) = (first.start_position().row, last.start_position().row);
            if a < b {
                return Some((a as u32, b as u32));
            }
        }
    }
    if python && node.kind() == "block" {
        let header = node.prev_sibling()?.end_position().row;
        let mut end = node.end_position();
        if end.column == 0 && end.row > 0 {
            end.row -= 1;
        }
        if header < end.row {
            return Some((header as u32, end.row as u32));
        }
    }
    None
}
