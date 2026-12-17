// Written for Senko; no code is copied from Lapce here. It takes the place of Lapce's
// lapce-core/src/syntax/highlight.rs, which is MPL-2.0 (derived from Helix) and so is not forked.
// Query captures resolve to a small set of named scopes. Captures are painted per line in
// pattern order, so a later pattern wins over an earlier one (the shipped queries put generic
// patterns such as `(identifier) @variable` first and expect this), and
// nothing is computed beyond `MAX_LINE_BYTES` of any line.

use crate::{languages::Language, workspace::MAX_LINE_BYTES};
use std::sync::OnceLock;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Query, QueryCursor, Tree};

use super::util::RopeProvider;
use lapce_xi_rope::Rope;

/// A styled run inside one line. `start`/`end` are UTF-16 columns; `scope` indexes `SCOPES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub scope: u16,
}

/// Stable scope names. The index is part of the contract with the hosts: append, never reorder.
pub const SCOPES: &[&str] = &[
    "attribute",             // 0
    "boolean",               // 1
    "comment",               // 2
    "comment.documentation", // 3
    "constant",              // 4
    "constant.builtin",      // 5
    "constructor",           // 6
    "embedded",              // 7
    "escape",                // 8
    "function",              // 9
    "function.builtin",      // 10
    "function.macro",        // 11
    "function.method",       // 12
    "keyword",               // 13
    "keyword.control",       // 14
    "keyword.directive",     // 15
    "keyword.function",      // 16
    "keyword.import",        // 17
    "keyword.modifier",      // 18
    "keyword.operator",      // 19
    "keyword.return",        // 20
    "keyword.type",          // 21
    "label",                 // 22
    "markup.bold",           // 23
    "markup.heading",        // 24
    "markup.italic",         // 25
    "markup.link",           // 26
    "markup.raw",            // 27
    "module",                // 28
    "number",                // 29
    "operator",              // 30
    "property",              // 31
    "punctuation",           // 32
    "punctuation.bracket",   // 33
    "punctuation.delimiter", // 34
    "punctuation.special",   // 35
    "string",                // 36
    "string.escape",         // 37
    "string.regex",          // 38
    "string.special",        // 39
    "tag",                   // 40
    "type",                  // 41
    "type.builtin",          // 42
    "variable",              // 43
    "variable.builtin",      // 44
    "variable.parameter",    // 45
];

/// Capture names the shipped queries use that are not scope names (older spellings, Objective-C
/// and CSS at-rule names), mapped to the scope they mean.
const ALIASES: &[(&str, &str)] = &[
    ("include", "keyword.import"),
    ("import", "keyword.import"),
    ("conditional", "keyword.control"),
    ("repeat", "keyword.control"),
    ("exception", "keyword.control"),
    ("keyword.conditional", "keyword.control"),
    ("keyword.repeat", "keyword.control"),
    ("keyword.exception", "keyword.control"),
    ("keyword.coroutine", "keyword.control"),
    ("try", "keyword.control"),
    ("throw", "keyword.control"),
    ("catch", "keyword.control"),
    ("finally", "keyword.control"),
    ("storageclass", "keyword.modifier"),
    ("type.qualifier", "keyword.modifier"),
    ("preproc", "keyword.directive"),
    ("method", "function.method"),
    ("method.call", "function.method"),
    ("function.call", "function"),
    ("function.special", "function"),
    ("parameter", "variable.parameter"),
    ("parameter.builtin", "variable.builtin"),
    ("variable.member", "property"),
    ("field", "property"),
    ("namespace", "module"),
    ("float", "number"),
    ("delimiter", "punctuation.delimiter"),
    ("string.regexp", "string.regex"),
    ("character", "string"),
    ("character.special", "string.special"),
    ("text.title", "markup.heading"),
    ("text.literal", "markup.raw"),
    ("text.uri", "markup.link"),
    ("text.reference", "markup.link"),
    ("text.emphasis", "markup.italic"),
    ("text.strong", "markup.bold"),
    ("interface", "keyword"),
    ("implementation", "keyword"),
    ("protocol", "keyword"),
    ("end", "keyword"),
    ("synthesize", "keyword"),
    ("dynamic", "keyword"),
    ("selector", "keyword"),
    ("required", "keyword"),
    ("optional", "keyword"),
    ("available", "keyword"),
    ("autoreleasepool", "keyword"),
    ("synchronized", "keyword"),
    ("defs", "keyword"),
    ("compatibility_alias", "keyword"),
    ("charset", "keyword"),
    ("media", "keyword"),
    ("supports", "keyword"),
    ("keyframes", "keyword"),
];

/// The scope for a capture name, or `None` if it is not a style (`@spell`, `@_helper`, ...).
fn scope_of(capture: &str) -> Option<u16> {
    if capture.starts_with('_') {
        return None;
    }
    let find = |name: &str| SCOPES.iter().position(|s| *s == name).map(|i| i as u16);
    let mut name = capture;
    loop {
        if let Some(i) = find(name) {
            return Some(i);
        }
        if let Some(&(_, to)) = ALIASES.iter().find(|(from, _)| *from == name) {
            return find(to);
        }
        name = name.rsplit_once('.')?.0;
    }
}

pub(crate) struct Compiled {
    pub query: Query,
    /// Per capture index: its scope, if it styles anything.
    pub scopes: Vec<Option<u16>>,
}

/// The highlight query for a language, compiled once per process.
pub(crate) fn compiled(lang: Language) -> Option<&'static Compiled> {
    static CACHE: [OnceLock<Option<Compiled>>; Language::ALL.len()] =
        [const { OnceLock::new() }; Language::ALL.len()];
    CACHE[lang.index()]
        .get_or_init(|| {
            let d = crate::languages::def(lang)?;
            let query = Query::new(&d.grammar, d.highlights).ok()?;
            let scopes = query.capture_names().iter().map(|n| scope_of(n)).collect();
            Some(Compiled { query, scopes })
        })
        .as_ref()
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Styles `lines`, whose byte offsets in `rope` are `starts`. Only the first `MAX_LINE_BYTES` of
/// each line get spans.
pub(crate) fn highlight(
    c: &Compiled,
    tree: &Tree,
    rope: &Rope,
    starts: &[usize],
    lines: &[String],
) -> Vec<Vec<Span>> {
    if lines.is_empty() {
        return Vec::new();
    }
    let first_offset = starts[0];
    let range_end = (starts[starts.len() - 1] + lines[lines.len() - 1].len()).min(rope.len());
    let caps: Vec<usize> = lines
        .iter()
        .map(|l| floor_boundary(l, MAX_LINE_BYTES))
        .collect();

    // (pattern, start, end, scope) per line, relative to the line start.
    let mut found: Vec<Vec<(usize, usize, usize, u16)>> = vec![Vec::new(); lines.len()];
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(first_offset..range_end);
    cursor.set_match_limit(4096);
    let mut matches = cursor.matches(&c.query, tree.root_node(), RopeProvider(rope));
    while let Some(m) = matches.next() {
        for cap in m.captures() {
            let Some(scope) = c.scopes[cap.index as usize] else {
                continue;
            };
            let node = cap.node;
            let (ns, ne) = (node.start_byte(), node.end_byte());
            let mut i = starts.partition_point(|&s| s <= ns).saturating_sub(1);
            while i < lines.len() && starts[i] < ne {
                let ls = starts[i];
                let s = ns.max(ls) - ls;
                let e = (ne - ls).min(caps[i]);
                if s < e {
                    found[i].push((m.pattern_index, s, e, scope));
                }
                i += 1;
            }
        }
    }

    lines
        .iter()
        .zip(found)
        .map(|(text, mut caps)| paint(text, &mut caps))
        .collect()
}

const NONE: u16 = u16::MAX;

fn paint(text: &str, caps: &mut [(usize, usize, usize, u16)]) -> Vec<Span> {
    if caps.is_empty() {
        return Vec::new();
    }
    // Later patterns win; within one pattern an outer node is painted before an inner one.
    caps.sort_by_key(|&(pat, s, e, _)| (pat, s, std::cmp::Reverse(e)));
    let len = caps.iter().map(|c| c.2).max().unwrap_or(0);
    let mut cells = vec![NONE; len];
    for &(_, s, e, scope) in caps.iter() {
        cells[s..e].fill(scope);
    }
    let mut spans: Vec<Span> = Vec::new();
    let mut col = 0u32;
    let mut run: Option<Span> = None;
    for (i, ch) in text[..floor_boundary(text, len)].char_indices() {
        let w = ch.len_utf16() as u32;
        let scope = cells[i];
        if let Some(r) = &mut run
            && r.scope == scope
        {
            r.end = col + w;
        } else {
            if let Some(r) = run.take()
                && r.scope != NONE
            {
                spans.push(r);
            }
            run = Some(Span {
                start: col,
                end: col + w,
                scope,
            });
        }
        col += w;
    }
    if let Some(r) = run
        && r.scope != NONE
    {
        spans.push(r);
    }
    spans
}

/// Lightweight lexical SQL highlighter replacing the 12.8 MB `tree-sitter-sequel` parse table.
pub(crate) fn highlight_sql(lines: &[String]) -> Vec<Vec<Span>> {
    const COMMENT: u16 = 2;
    const BOOLEAN: u16 = 1;
    const CONSTANT_BUILTIN: u16 = 5;
    const KEYWORD: u16 = 13;
    const NUMBER: u16 = 29;
    const OPERATOR: u16 = 30;
    const PUNCT_BRACKET: u16 = 33;
    const PUNCT_DELIM: u16 = 34;
    const STRING: u16 = 36;
    const TYPE_BUILTIN: u16 = 42;

    const KEYWORDS: &[&str] = &[
        "ADD",
        "ALL",
        "ALTER",
        "AND",
        "AS",
        "ASC",
        "BETWEEN",
        "BY",
        "CASE",
        "CAST",
        "CHECK",
        "COLUMN",
        "COMMIT",
        "CONFLICT",
        "CONSTRAINT",
        "CREATE",
        "CROSS",
        "DATABASE",
        "DEFAULT",
        "DELETE",
        "DESC",
        "DISTINCT",
        "DO",
        "DROP",
        "ELSE",
        "END",
        "EXCEPT",
        "EXISTS",
        "EXPLAIN",
        "FOREIGN",
        "FROM",
        "FULL",
        "GROUP",
        "HAVING",
        "IF",
        "ILIKE",
        "IN",
        "INDEX",
        "INNER",
        "INSERT",
        "INTERSECT",
        "INTO",
        "IS",
        "JOIN",
        "KEY",
        "LEFT",
        "LIKE",
        "LIMIT",
        "NOT",
        "OFFSET",
        "ON",
        "OR",
        "ORDER",
        "OUTER",
        "OVER",
        "PARTITION",
        "PRIMARY",
        "REFERENCES",
        "RENAME",
        "REPLACE",
        "RETURNING",
        "RIGHT",
        "ROLLBACK",
        "SCHEMA",
        "SELECT",
        "SET",
        "TABLE",
        "TEMP",
        "TEMPORARY",
        "THEN",
        "TO",
        "TRANSACTION",
        "TRIGGER",
        "UNION",
        "UNIQUE",
        "UPDATE",
        "USING",
        "VALUES",
        "VIEW",
        "WHEN",
        "WHERE",
        "WINDOW",
        "WITH",
    ];
    const TYPES: &[&str] = &[
        "BIGINT",
        "BINARY",
        "BIT",
        "BLOB",
        "BOOL",
        "BOOLEAN",
        "BYTEA",
        "CHAR",
        "CHARACTER",
        "CLOB",
        "DATE",
        "DATETIME",
        "DECIMAL",
        "DOUBLE",
        "FLOAT",
        "INT",
        "INT2",
        "INT4",
        "INT8",
        "INTEGER",
        "JSON",
        "JSONB",
        "NUMERIC",
        "REAL",
        "SERIAL",
        "SMALLINT",
        "TEXT",
        "TIME",
        "TIMESTAMP",
        "TIMESTAMPTZ",
        "TINYINT",
        "UUID",
        "VARBINARY",
        "VARCHAR",
    ];

    let mut in_block_comment = false;
    lines
        .iter()
        .map(|line| {
            let cap = floor_boundary(line, MAX_LINE_BYTES);
            let s = &line[..cap];
            let b = s.as_bytes();
            let mut spans = Vec::new();
            let mut i = 0usize;
            let mut col = 0u32;

            let advance = |from: usize, to: usize, cur_col: &mut u32| {
                *cur_col += s[from..to].encode_utf16().count() as u32;
            };

            while i < b.len() {
                if in_block_comment {
                    let start_col = col;
                    let start = i;
                    while i < b.len() {
                        if i + 1 < b.len() && b[i] == b'*' && b[i + 1] == b'/' {
                            i += 2;
                            in_block_comment = false;
                            break;
                        }
                        i += 1;
                    }
                    advance(start, i, &mut col);
                    spans.push(Span {
                        start: start_col,
                        end: col,
                        scope: COMMENT,
                    });
                    continue;
                }
                if i + 1 < b.len() && b[i] == b'-' && b[i + 1] == b'-' {
                    let start_col = col;
                    advance(i, b.len(), &mut col);
                    spans.push(Span {
                        start: start_col,
                        end: col,
                        scope: COMMENT,
                    });
                    break;
                }
                if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
                    let start_col = col;
                    let start = i;
                    i += 2;
                    in_block_comment = true;
                    while i < b.len() {
                        if i + 1 < b.len() && b[i] == b'*' && b[i + 1] == b'/' {
                            i += 2;
                            in_block_comment = false;
                            break;
                        }
                        i += 1;
                    }
                    advance(start, i, &mut col);
                    spans.push(Span {
                        start: start_col,
                        end: col,
                        scope: COMMENT,
                    });
                    continue;
                }
                if b[i] == b'\'' {
                    let start_col = col;
                    let start = i;
                    i += 1;
                    while i < b.len() {
                        if b[i] == b'\'' {
                            i += 1;
                            if i < b.len() && b[i] == b'\'' {
                                i += 1;
                                continue;
                            }
                            break;
                        }
                        i += 1;
                    }
                    advance(start, i, &mut col);
                    spans.push(Span {
                        start: start_col,
                        end: col,
                        scope: STRING,
                    });
                    continue;
                }
                if b[i].is_ascii_digit() {
                    let start_col = col;
                    let start = i;
                    i += 1;
                    while i < b.len()
                        && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_')
                    {
                        i += 1;
                    }
                    advance(start, i, &mut col);
                    spans.push(Span {
                        start: start_col,
                        end: col,
                        scope: NUMBER,
                    });
                    continue;
                }
                if b[i].is_ascii_alphabetic() || b[i] == b'_' {
                    let start_col = col;
                    let start = i;
                    i += 1;
                    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                        i += 1;
                    }
                    let word = &s[start..i];
                    advance(start, i, &mut col);
                    let upper = word.to_ascii_uppercase();
                    let scope = if upper == "TRUE" || upper == "FALSE" {
                        Some(BOOLEAN)
                    } else if upper == "NULL" {
                        Some(CONSTANT_BUILTIN)
                    } else if KEYWORDS.binary_search(&upper.as_str()).is_ok() {
                        Some(KEYWORD)
                    } else if TYPES.binary_search(&upper.as_str()).is_ok() {
                        Some(TYPE_BUILTIN)
                    } else {
                        None
                    };
                    if let Some(scope) = scope {
                        spans.push(Span {
                            start: start_col,
                            end: col,
                            scope,
                        });
                    }
                    continue;
                }
                let ch = s[i..].chars().next().unwrap();
                let next = i + ch.len_utf8();
                let start_col = col;
                col += ch.len_utf16() as u32;
                let scope = match ch {
                    '(' | ')' | '[' | ']' => Some(PUNCT_BRACKET),
                    ',' | ';' | '.' => Some(PUNCT_DELIM),
                    '=' | '<' | '>' | '!' | '+' | '-' | '*' | '/' | '%' | '|' => Some(OPERATOR),
                    _ => None,
                };
                if let Some(scope) = scope {
                    spans.push(Span {
                        start: start_col,
                        end: col,
                        scope,
                    });
                }
                i = next;
            }
            spans
        })
        .collect()
}
