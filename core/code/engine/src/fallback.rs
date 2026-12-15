//! What a project gets with no language server (Task 4a): word completion from the open
//! buffers and an outline from the engine's own grammars. Written for Senko; nothing here comes
//! from Lapce. Language servers run only on a build machine, so on the device this is what every
//! language has.
//!
//! Each call is two steps, so a host never makes typing wait on it: `word_input` and
//! `outline_input` take what they need under the workspace (cheap copies of the texts: a rope
//! shares its storage), and `word_complete` and `outline` do the work on those copies without
//! it. Both are bounded in what they read, how long they run and how much they answer.
//!
//! The texts are the person's own files but still bounded: buffers that opened read-only (over
//! 16 MiB, or a line over 64 KiB), binary ones and other buffers over `MAX_WORD_SCAN_BYTES` give
//! no words; only `MAX_WORD_SCAN_BYTES` around the caret of the buffer being typed in are read;
//! no file is read from disk (only open buffers).
//!
//! The outline's queries are the grammar crates' own `tags.scm` (`TAGS_QUERY`; Kotlin's is
//! copied byte for byte into `queries/kotlin/tags.scm`, see `queries/LICENSES.md`). TypeScript
//! and TSX add their grammar's tags to JavaScript's, and Objective-C uses C's, as their highlight
//! queries do. Languages whose grammar ships none (JSON, YAML, TOML, Markdown, HTML, CSS, Bash,
//! SQL, plain text) have no outline (`available: false`); no `locals.scm` adds one (the only
//! language without tags that bundles one, Objective-C, has an empty one).

use crate::{
    buffer::DocBuffer,
    languages::Language,
    lsp::docs,
    syntax::util::RopeProvider,
    workspace::{Code, Error, FileKind, Pos, Workspace},
};
use lapce_xi_rope::Rope;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ops::ControlFlow,
    sync::OnceLock,
    time::{Duration, Instant},
};
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, ParseOptions, Parser, Query, QueryCursor, QueryCursorOptions};

/// Most words one completion answers; past it the answer is `incomplete`.
pub const MAX_WORDS: usize = 50;
/// Shortest word offered, in characters.
pub const MIN_WORD_CHARS: usize = 3;
/// Longest identifier read (and longest prefix taken), in bytes; longer ones are skipped.
pub const MAX_WORD_BYTES: usize = 128;
/// Most of one buffer a completion reads: another buffer larger than this gives no words, and
/// in the buffer being typed in only this much around the caret is read.
pub const MAX_WORD_SCAN_BYTES: usize = 1 << 20;
/// Most other buffers one completion reads (the most recently used first).
pub const MAX_WORD_BUFFERS: usize = 16;
/// Longest a completion reads before it answers with what it has (`incomplete`).
pub const WORD_BUDGET: Duration = Duration::from_millis(50);

/// Most symbols one outline lists; past it the outline is `truncated`.
pub const MAX_OUTLINE_SYMBOLS: usize = 2_000;
/// Longest symbol name kept, in bytes (cut on a character boundary).
pub const MAX_SYMBOL_NAME_BYTES: usize = 128;
/// Deepest nesting kept; deeper symbols are listed at this depth.
pub const MAX_OUTLINE_DEPTH: usize = 16;
/// A buffer larger than this gets no outline (`truncated`, nothing parsed).
pub const MAX_OUTLINE_TEXT_BYTES: usize = 4 << 20;
/// Longest the parse of one outline may take, and its query after it; past either the
/// outline is `truncated` (empty after a parse that ran out, partial after a query).
pub const OUTLINE_PARSE_BUDGET: Duration = Duration::from_millis(500);
pub const OUTLINE_QUERY_BUDGET: Duration = Duration::from_millis(250);

// ---- word completion ----

/// What a word completion reads, taken under the workspace by `Workspace::word_input`.
pub struct WordInput {
    /// The buffer typed in (`None` when it opened read-only: it offers nothing).
    current: Option<Rope>,
    /// The caret's byte offset in `current`.
    caret: usize,
    pos: Pos,
    /// The other buffers that may give words, most recently used first.
    others: Vec<Rope>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WordCompletion {
    /// The identifier part before the caret that the words complete.
    pub prefix: String,
    /// Where `prefix` starts and ends (the caret): the range an accepted word replaces.
    pub start: Pos,
    pub end: Pos,
    pub items: Vec<String>,
    /// More words matched, or not all buffers were read in time.
    pub incomplete: bool,
}

impl WordCompletion {
    /// `{"prefix":s,"range":{"start":Pos,"end":Pos},"items":[{"label":s}],"incomplete":b}`.
    pub fn to_json(&self) -> Value {
        let pos = |p: Pos| json!({"line": p.line, "col": p.col});
        json!({
            "prefix": self.prefix,
            "range": {"start": pos(self.start), "end": pos(self.end)},
            "items": self.items.iter().map(|w| json!({"label": w})).collect::<Vec<_>>(),
            "incomplete": self.incomplete,
        })
    }
}

fn is_word_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// The largest character boundary of `s` at or below `at`.
fn floor(s: &str, mut at: usize) -> usize {
    at = at.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The identifiers of `text` (start offset, word), skipping ones too short, too long or
/// starting with a digit.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut rest = text.char_indices().peekable();
    std::iter::from_fn(move || {
        loop {
            let (start, c) = rest.next()?;
            if !is_word_char(c) {
                continue;
            }
            let mut end = start + c.len_utf8();
            let mut chars = 1;
            while let Some(&(i, c)) = rest.peek() {
                if !is_word_char(c) {
                    break;
                }
                end = i + c.len_utf8();
                chars += 1;
                rest.next();
            }
            let word = &text[start..end];
            if chars >= MIN_WORD_CHARS
                && word.len() <= MAX_WORD_BYTES
                && !word.starts_with(|c: char| c.is_numeric())
            {
                return Some((start, word));
            }
        }
    })
}

/// Lowercase by characters (for matching only).
fn lower(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// Completes the identifier before the caret from the words of `input`'s buffers: the buffer
/// typed in first (nearest the caret first), then the others in the order given; case-blind
/// prefix match, words in the typed case first; each word once, never the one being typed
/// or one equal to the prefix; at most `MAX_WORDS`; stops reading after `WORD_BUDGET`.
pub fn word_complete(input: &WordInput) -> WordCompletion {
    let deadline = Instant::now() + WORD_BUDGET;
    let mut answer = WordCompletion {
        prefix: String::new(),
        start: input.pos,
        end: input.pos,
        items: Vec::new(),
        incomplete: false,
    };
    let Some(current) = &input.current else {
        return answer;
    };
    // The identifier part before the caret, on its line.
    // A line of a buffer that is not read-only is at most 64 KiB.
    let line = current.line_of_offset(input.caret);
    // At most a little more than the longest word before the caret (4a/5a review m5): a
    // longer run only shortens the prefix, which is then over `MAX_WORD_BYTES` anyway.
    let near = input.caret.saturating_sub(MAX_WORD_BYTES + 4);
    let line_start = current
        .offset_of_line(line)
        .max(current.at_or_next_codepoint_boundary(near).unwrap_or(near));
    let before = current.slice_to_cow(line_start..input.caret);
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word_char(*c))
        .last()
        .map_or(before.len(), |(i, _)| i);
    let prefix = &before[start..];
    if prefix.is_empty()
        || prefix.len() > MAX_WORD_BYTES
        || prefix.starts_with(|c: char| c.is_numeric())
    {
        return answer;
    }
    let prefix_at = input.caret - (before.len() - start);
    answer.prefix = prefix.to_string();
    answer.start = docs::pos_at(current, prefix_at);
    let want = lower(prefix);

    let mut seen: HashSet<String> = HashSet::new();
    // (typed case?, order) per kept word.
    let mut found: Vec<(bool, String)> = Vec::new();
    let mut more = false;
    let mut take = |word: &str, found: &mut Vec<(bool, String)>| -> bool {
        if word == prefix || seen.contains(word) || !lower(word).starts_with(&want) {
            return true;
        }
        if found.len() == 2 * MAX_WORDS {
            more = true;
            return false;
        }
        seen.insert(word.to_string());
        found.push((word.starts_with(prefix), word.to_string()));
        true
    };

    // The buffer typed in: only `MAX_WORD_SCAN_BYTES` around the caret, nearest first.
    // Whole lines, so no word (or character) is cut at the window's edges.
    // Whole lines, but never past `MAX_WORD_SCAN_BYTES` (4a/5a review m5: a line that grew
    // long after the file opened): a window cut inside a line drops the words at its edges.
    let half = MAX_WORD_SCAN_BYTES / 2;
    let low = input.caret.saturating_sub(half);
    let high = (input.caret + half).min(current.len());
    let lo = current
        .offset_of_line(current.line_of_offset(low))
        .max(current.at_or_next_codepoint_boundary(low).unwrap_or(low));
    let last = current.line_of_offset(high);
    let hi = if last + 1 < docs::line_count(current) {
        current.offset_of_line(last + 1)
    } else {
        current.len()
    }
    .min(current.at_or_prev_codepoint_boundary(high).unwrap_or(high));
    let window = current.slice_to_cow(lo..hi);
    let caret_in = input.caret - lo;
    // A word touching a cut edge may be part of a longer one: left out.
    let cut_start = lo != current.offset_of_line(current.line_of_offset(lo))
        && current
            .prev_codepoint_offset(lo)
            .is_some_and(|p| current.slice_to_cow(p..lo).chars().all(is_word_char));
    let cut_end = hi < current.len()
        && current
            .slice_to_cow(hi..current.len().min(hi + 4))
            .chars()
            .next()
            .is_some_and(is_word_char);
    let mut near: Vec<(usize, &str)> = words(&window)
        .filter(|(at, w)| {
            let first = cut_start && *at == 0;
            let last = cut_end && at + w.len() == window.len();
            !(first || last)
        })
        .filter(|(at, _)| lo + at != prefix_at)
        .map(|(at, w)| (at.abs_diff(caret_in), w))
        .collect();
    near.sort_by_key(|(distance, _)| *distance);
    let mut full = false;
    for (_, word) in near {
        if !take(word, &mut found) {
            full = true;
            break;
        }
    }
    // The other buffers, most recent first.
    if !full {
        'buffers: for rope in &input.others {
            if Instant::now() > deadline {
                more = true;
                break;
            }
            let text = rope.slice_to_cow(..);
            for (n, (_, word)) in words(&text).enumerate() {
                if !take(word, &mut found) {
                    break 'buffers;
                }
                if n % 4096 == 4095 && Instant::now() > deadline {
                    more = true;
                    break 'buffers;
                }
            }
        }
    }
    // Words in the typed case first, each group in the order found.
    found.sort_by_key(|(typed, _)| !*typed);
    answer.incomplete = more || found.len() > MAX_WORDS;
    answer.items = found
        .into_iter()
        .take(MAX_WORDS)
        .map(|(_, word)| word)
        .collect();
    answer
}

// ---- outline ----

/// One outline entry, as a server's `DocumentSymbol` (positions in UTF-16 columns).
#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    pub name: String,
    /// LSP `SymbolKind`.
    pub kind: u32,
    /// The whole definition.
    pub range: (Pos, Pos),
    /// Its name.
    pub selection: (Pos, Pos),
    pub children: Vec<Symbol>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outline {
    /// The language has an outline query.
    pub available: bool,
    pub symbols: Vec<Symbol>,
    /// Not everything was listed: too many symbols, a text too large, or out of time.
    pub truncated: bool,
}

impl Symbol {
    /// The `documentSymbols` shape: `{"name","kind","range":R,"selectionRange":R,
    /// "children":[...]}`, `R = {"start":P,"end":P}`, `P = {"line","character"}`.
    pub fn to_json(&self) -> Value {
        let p = |p: Pos| json!({"line": p.line, "character": p.col});
        let r = |(a, b): (Pos, Pos)| json!({"start": p(a), "end": p(b)});
        json!({
            "name": self.name,
            "kind": self.kind,
            "range": r(self.range),
            "selectionRange": r(self.selection),
            "children": self.children.iter().map(Symbol::to_json).collect::<Vec<_>>(),
        })
    }
}

impl Outline {
    /// `{"available":b,"symbols":[Symbol],"truncated":b}`.
    pub fn to_json(&self) -> Value {
        json!({
            "available": self.available,
            "symbols": self.symbols.iter().map(Symbol::to_json).collect::<Vec<_>>(),
            "truncated": self.truncated,
        })
    }
}

/// What an outline reads, taken under the workspace by `Workspace::outline_input`.
pub struct OutlineInput {
    text: Rope,
    language: Language,
}

/// The tags query of `lang`, with the grammar it is for; `None` when it has none.
fn tags(lang: Language) -> Option<&'static (tree_sitter::Language, Query)> {
    static QUERIES: OnceLock<HashMap<usize, Option<(tree_sitter::Language, Query)>>> =
        OnceLock::new();
    let all = QUERIES.get_or_init(|| {
        Language::ALL
            .iter()
            .map(|&l| {
                let compiled = tags_source(l).and_then(|(grammar, source)| {
                    Query::new(&grammar, &source).ok().map(|q| (grammar, q))
                });
                (l.index(), compiled)
            })
            .collect()
    });
    all.get(&lang.index()).and_then(Option::as_ref)
}

/// The grammar and the query source of `lang`'s outline.
fn tags_source(lang: Language) -> Option<(tree_sitter::Language, String)> {
    Some(match lang {
        Language::Swift => (
            tree_sitter_swift::LANGUAGE.into(),
            tree_sitter_swift::TAGS_QUERY.into(),
        ),
        Language::Rust => (
            tree_sitter_rust::LANGUAGE.into(),
            tree_sitter_rust::TAGS_QUERY.into(),
        ),
        Language::Python => (
            tree_sitter_python::LANGUAGE.into(),
            tree_sitter_python::TAGS_QUERY.into(),
        ),
        Language::JavaScript => (
            tree_sitter_javascript::LANGUAGE.into(),
            tree_sitter_javascript::TAGS_QUERY.into(),
        ),
        // TypeScript's tags only add to JavaScript's, as its highlights do.
        Language::TypeScript => (
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            format!(
                "{}\n{}",
                tree_sitter_javascript::TAGS_QUERY,
                tree_sitter_typescript::TAGS_QUERY
            ),
        ),
        Language::Tsx => (
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            format!(
                "{}\n{}",
                tree_sitter_javascript::TAGS_QUERY,
                tree_sitter_typescript::TAGS_QUERY
            ),
        ),
        Language::Go => (
            tree_sitter_go::LANGUAGE.into(),
            tree_sitter_go::TAGS_QUERY.into(),
        ),
        Language::C => (
            tree_sitter_c::LANGUAGE.into(),
            tree_sitter_c::TAGS_QUERY.into(),
        ),
        // The Objective-C queries inherit C's (`; inherits: c`); its crate ships no tags.
        Language::ObjC => (
            tree_sitter_objc::LANGUAGE.into(),
            tree_sitter_c::TAGS_QUERY.into(),
        ),
        Language::Java => (
            tree_sitter_java::LANGUAGE.into(),
            tree_sitter_java::TAGS_QUERY.into(),
        ),
        // The crate ships `queries/tags.scm` but does not export it: copied unchanged.
        Language::Kotlin => (
            tree_sitter_kotlin_sg::LANGUAGE.into(),
            include_str!("../queries/kotlin/tags.scm").into(),
        ),
        Language::Json
        | Language::Yaml
        | Language::Toml
        | Language::Markdown
        | Language::Html
        | Language::Css
        | Language::Bash
        | Language::Sql
        | Language::Plain => return None,
    })
}

/// Whether `lang` has an outline (its query compiles against its grammar).
pub fn has_outline(lang: Language) -> bool {
    tags(lang).is_some()
}

/// The LSP `SymbolKind` of a `@definition.<kind>` capture.
fn symbol_kind(kind: &str) -> u32 {
    match kind {
        "module" => 2,
        "namespace" => 3,
        "class" | "type" => 5,
        "method" => 6,
        "property" => 7,
        "field" => 8,
        "enum" => 10,
        "interface" => 11,
        "function" | "macro" => 12,
        "constant" => 14,
        "struct" => 23,
        _ => 13,
    }
}

/// A symbol before nesting: byte ranges of its definition and name.
struct Flat {
    name: String,
    kind: u32,
    def: (usize, usize),
    sel: (usize, usize),
}

/// How many levels `node` sits under `ancestor` (0 if it is it; `None` if not under it).
fn depth_under(node: Node, ancestor: Node) -> Option<usize> {
    let mut n = node;
    let mut depth = 0;
    while n.id() != ancestor.id() {
        n = n.parent()?;
        depth += 1;
    }
    Some(depth)
}

/// The definition node to use for a name: a match whose definition node is a whole container
/// (Swift's members are matched as `(class_declaration (class_body (function_declaration
/// name) @name)) @definition.method`) names the member inside it, two levels under it.
fn member_of<'t>(name: Node<'t>, def: Node<'t>) -> Node<'t> {
    match depth_under(name, def) {
        Some(d) if d >= 3 => {
            let mut n = name;
            for _ in 0..d - 2 {
                match n.parent() {
                    Some(p) => n = p,
                    None => return def,
                }
            }
            n
        }
        _ => def,
    }
}

fn cut_name(s: &str) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    line[..floor(line, MAX_SYMBOL_NAME_BYTES)].to_string()
}

/// The outline of `input`'s text from its language's tags query: definitions nested by
/// where they sit, a function's own constants and properties left out; bounded in symbols,
/// text size, parse time and query time.
pub fn outline(input: &OutlineInput) -> Outline {
    let Some((grammar, query)) = tags(input.language) else {
        return Outline::default();
    };
    let mut out = Outline {
        available: true,
        ..Outline::default()
    };
    let rope = &input.text;
    if rope.len() > MAX_OUTLINE_TEXT_BYTES {
        out.truncated = true;
        return out;
    }
    let mut parser = Parser::new();
    if parser.set_language(grammar).is_err() {
        return Outline::default();
    }
    let len = rope.len();
    let mut read = |byte: usize, _: tree_sitter::Point| -> &[u8] {
        if byte >= len {
            return &[];
        }
        rope.iter_chunks(byte..len)
            .next()
            .map_or(&[][..], str::as_bytes)
    };
    let started = Instant::now();
    let mut progress = |_: &tree_sitter::ParseState| {
        if started.elapsed() > OUTLINE_PARSE_BUDGET {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let Some(tree) = parser.parse_with_options(
        &mut read,
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    ) else {
        out.truncated = true;
        return out;
    };

    let names = query.capture_names();
    let name_index = names.iter().position(|n| *n == "name");
    let queried = Instant::now();
    let mut query_progress = |_: &tree_sitter::QueryCursorState| {
        if queried.elapsed() > OUTLINE_QUERY_BUDGET {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(4096);
    let mut matches = cursor.matches_with_options(
        query,
        tree.root_node(),
        RopeProvider(rope),
        QueryCursorOptions::new().progress_callback(&mut query_progress),
    );
    // By name: (kind, definition, name node range), the narrowest definition kept.
    let mut by_name: HashMap<(usize, usize), Flat> = HashMap::new();
    let mut order: Vec<(usize, usize)> = Vec::new();
    while let Some(m) = matches.next() {
        let mut name = None;
        let mut def = None;
        for c in m.captures() {
            let capture = names[c.index as usize];
            if Some(c.index as usize) == name_index {
                name = Some(c.node);
            } else if let Some(kind) = capture.strip_prefix("definition.") {
                def = Some((kind, c.node));
            }
        }
        let (Some(name), Some((kind, def))) = (name, def) else {
            continue;
        };
        let def = member_of(name, def);
        let key = (name.start_byte(), name.end_byte());
        let range = (def.start_byte(), def.end_byte());
        let kind = symbol_kind(kind);
        match by_name.get_mut(&key) {
            Some(known) => {
                if range.1 - range.0 < known.def.1 - known.def.0 {
                    known.def = range;
                }
                // A member matched as a method and as a function is a method.
                if kind == 6 {
                    known.kind = 6;
                }
            }
            None => {
                if by_name.len() == MAX_OUTLINE_SYMBOLS {
                    out.truncated = true;
                    break;
                }
                let text = rope.slice_to_cow(key.0..key.1.min(len));
                by_name.insert(
                    key,
                    Flat {
                        name: cut_name(&text),
                        kind,
                        def: range,
                        sel: key,
                    },
                );
                order.push(key);
            }
        }
    }
    drop(matches);
    if queried.elapsed() > OUTLINE_QUERY_BUDGET || cursor.did_exceed_match_limit() {
        out.truncated = true;
    }
    let mut flat: Vec<Flat> = order
        .into_iter()
        .filter_map(|k| by_name.remove(&k))
        .filter(|f| !f.name.is_empty())
        .collect();
    // Outer first: by start, then the longer first.
    flat.sort_by_key(|f| (f.def.0, std::cmp::Reverse(f.def.1), f.sel.0));
    out.symbols = nest(rope, flat);
    out
}

/// Nests `flat` (outer first) by containment, at most `MAX_OUTLINE_DEPTH` deep; a constant,
/// property or variable inside a function or method is a local and left out.
fn nest(rope: &Rope, flat: Vec<Flat>) -> Vec<Symbol> {
    struct Entry {
        symbol: Symbol,
        def: (usize, usize),
        children: Vec<usize>,
    }
    let pos = |at: usize| docs::pos_at(rope, at);
    let mut nodes: Vec<Entry> = Vec::with_capacity(flat.len());
    let mut roots: Vec<usize> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for f in flat {
        while let Some(&top) = stack.last() {
            let (s, e) = nodes[top].def;
            if s <= f.def.0 && f.def.1 <= e {
                break;
            }
            stack.pop();
        }
        let parent = stack.last().copied();
        let local = matches!(f.kind, 7 | 13 | 14)
            && parent.is_some_and(|p| matches!(nodes[p].symbol.kind, 6 | 12));
        if local {
            continue;
        }
        let id = nodes.len();
        nodes.push(Entry {
            symbol: Symbol {
                name: f.name,
                kind: f.kind,
                range: (pos(f.def.0), pos(f.def.1)),
                selection: (pos(f.sel.0), pos(f.sel.1)),
                children: Vec::new(),
            },
            def: f.def,
            children: Vec::new(),
        });
        match parent {
            Some(p) => nodes[p].children.push(id),
            None => roots.push(id),
        }
        // Deeper than the limit: listed beside the deepest kept parent.
        if stack.len() < MAX_OUTLINE_DEPTH - 1 {
            stack.push(id);
        }
    }
    fn build(nodes: &mut [Entry], id: usize) -> Symbol {
        let children = std::mem::take(&mut nodes[id].children);
        let mut symbol = std::mem::replace(
            &mut nodes[id].symbol,
            Symbol {
                name: String::new(),
                kind: 0,
                range: (Pos { line: 0, col: 0 }, Pos { line: 0, col: 0 }),
                selection: (Pos { line: 0, col: 0 }, Pos { line: 0, col: 0 }),
                children: Vec::new(),
            },
        );
        symbol.children = children.into_iter().map(|c| build(nodes, c)).collect();
        symbol
    }
    roots.into_iter().map(|r| build(&mut nodes, r)).collect()
}

// ---- inputs, under the workspace ----

impl Workspace {
    fn fallback_buffer(&self, buffer: u64, revision: u64) -> Result<&DocBuffer, Error> {
        let b = self
            .buffers
            .get(&buffer)
            .ok_or_else(|| Error::refused(Code::NoBuffer, format!("no buffer {buffer}")))?;
        if b.kind == FileKind::Binary {
            return Err(Error::refused(Code::Binary, "buffer is binary"));
        }
        b.check_revision(revision)?;
        Ok(b)
    }

    /// What `word_complete` reads for a caret at `pos` in `buffer` (whose revision must be
    /// `revision`): copies of the texts, taken in time proportional to the number of open
    /// buffers. `Stale`, `OutOfRange` (a position outside the text), `Binary`, `NoBuffer`.
    pub fn word_input(&self, buffer: u64, revision: u64, pos: Pos) -> Result<WordInput, Error> {
        let b = self.fallback_buffer(buffer, revision)?;
        let caret = b.offset_of(pos)?;
        let current = (b.kind == FileKind::Text).then(|| b.rope());
        let mut others: Vec<&DocBuffer> = self
            .buffers
            .iter()
            .filter(|(id, o)| {
                **id != buffer && o.kind == FileKind::Text && o.rope().len() <= MAX_WORD_SCAN_BYTES
            })
            .map(|(_, o)| o)
            .collect();
        others.sort_by_key(|o| std::cmp::Reverse(o.used));
        others.truncate(MAX_WORD_BUFFERS);
        Ok(WordInput {
            current,
            caret,
            pos,
            others: others.into_iter().map(DocBuffer::rope).collect(),
        })
    }

    /// What `outline` reads for `buffer` at `revision`: a copy of its text and its language.
    pub fn outline_input(&self, buffer: u64, revision: u64) -> Result<OutlineInput, Error> {
        let b = self.fallback_buffer(buffer, revision)?;
        Ok(OutlineInput {
            text: b.rope(),
            language: b.lang,
        })
    }

    /// `word_input` then `word_complete` (tests and engine callers; a host takes the input
    /// under its lock and completes without it).
    pub fn word_complete(
        &self,
        buffer: u64,
        revision: u64,
        pos: Pos,
    ) -> Result<WordCompletion, Error> {
        Ok(word_complete(&self.word_input(buffer, revision, pos)?))
    }

    /// `outline_input` then `outline` (tests and engine callers).
    pub fn outline(&self, buffer: u64, revision: u64) -> Result<Outline, Error> {
        Ok(outline(&self.outline_input(buffer, revision)?))
    }
}
