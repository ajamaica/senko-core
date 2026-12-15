use senko_code_engine::languages::{Language, check_queries, language_for};
use senko_code_engine::syntax::{SCOPES, Span};
use senko_code_engine::workspace::*;
use std::fs;
use std::time::{Duration, Instant};

struct Fixture {
    root: tempfile::TempDir,
    _trash: tempfile::TempDir,
    ws: Workspace,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let trash = tempfile::tempdir().unwrap();
    let ws = Workspace::open(root.path().to_path_buf(), trash.path().to_path_buf()).unwrap();
    Fixture {
        root,
        _trash: trash,
        ws,
    }
}

impl Fixture {
    fn open(&mut self, name: &str, bytes: &[u8]) -> BufferInfo {
        fs::write(self.root.path().join(name), bytes).unwrap();
        self.ws.open_file(name).unwrap()
    }
}

fn p(line: u32, col: u32) -> Pos {
    Pos { line, col }
}

/// Scope name of the span covering `col` (UTF-16) on a styled line.
fn scope_at(spans: &[Span], col: u32) -> Option<&'static str> {
    spans
        .iter()
        .find(|s| s.start <= col && col < s.end)
        .map(|s| SCOPES[s.scope as usize])
}

fn is_keyword(scope: Option<&str>) -> bool {
    matches!(scope, Some(s) if s == "keyword" || s.starts_with("keyword."))
}

/// Styling a capped long line must stay interactive, CI included.
/// Unoptimised builds on a shared CI machine are several times slower; the bound there
/// only proves the work is capped, not how fast it is.
const LONG_LINE_BUDGET: Duration = Duration::from_secs(if cfg!(debug_assertions) { 15 } else { 1 });

#[test]
fn every_query_compiles() {
    for lang in Language::ALL {
        if lang == Language::Plain {
            continue;
        }
        check_queries(lang).unwrap_or_else(|e| panic!("{lang:?}: {e}"));
    }
}

#[test]
fn detects_languages() {
    assert_eq!(language_for("Foo.swift", ""), Language::Swift);
    assert_eq!(language_for("build.gradle.kts", ""), Language::Kotlin);
    assert_eq!(language_for("Cargo.toml", ""), Language::Toml);
    assert_eq!(language_for("x.tsx", ""), Language::Tsx);
    assert_eq!(
        language_for("src/a/run", "#!/usr/bin/env python3"),
        Language::Python
    );
    assert_eq!(language_for("run.sh", ""), Language::Bash);
    assert_eq!(language_for("deploy", "#!/bin/bash"), Language::Bash);
    assert_eq!(language_for("a.h", ""), Language::C);
    assert_eq!(language_for("a.mm", ""), Language::ObjC);
    assert_eq!(language_for("README", ""), Language::Plain);
    assert_eq!(language_for("README", "# title"), Language::Plain);
    // A known extension wins over a shebang.
    assert_eq!(language_for("x.rs", "#!/bin/bash"), Language::Rust);
}

#[test]
fn every_language_parses_and_highlights_something() {
    let samples: &[(&str, &str)] = &[
        ("a.swift", "func f() { let x = 1 }\n"),
        ("a.kt", "fun f(): Int { val x = 1; return x }\n"),
        ("a.rs", "fn f() { let x = 1; }\n"),
        ("a.ts", "function f(x: number): number { return x }\n"),
        ("a.tsx", "const a = <div className=\"x\">{1}</div>;\n"),
        ("a.js", "function f(x) { return x + 1 }\n"),
        ("a.py", "def f(x):\n    return x\n"),
        ("a.json", "{\"a\": [1, true, null]}\n"),
        ("a.yaml", "a: 1\nb:\n  - x\n"),
        ("a.toml", "[a]\nb = 1\n"),
        ("a.md", "# Title\n\ntext\n"),
        ("a.html", "<div class=\"a\">x</div>\n"),
        ("a.css", "a { color: red; }\n"),
        ("a.sh", "if true; then echo hi; fi\n"),
        ("a.c", "int main(void) { return 0; }\n"),
        ("a.m", "@interface A : NSObject\n@end\n"),
        ("a.java", "class A { int f() { return 1; } }\n"),
        ("a.go", "package a\nfunc f() int { return 1 }\n"),
        ("a.sql", "SELECT a FROM t WHERE b = 1;\n"),
    ];
    let mut f = fixture();
    for (name, src) in samples {
        let id = f.open(name, src.as_bytes()).id;
        let n = f.ws.info(id).unwrap().line_count;
        let lines = f.ws.styled_lines(id, 0, n).unwrap();
        let spans: usize = lines.iter().map(|(_, s)| s.len()).sum();
        assert!(spans > 0, "{name}: no spans");
    }
}

#[test]
fn highlights_swift_keyword() {
    let mut f = fixture();
    let id = f.open("a.swift", b"func resume() async {\n}\n").id;
    let lines = f.ws.styled_lines(id, 0, 2).unwrap();
    assert_eq!(lines[0].0, "func resume() async {");
    assert!(is_keyword(scope_at(&lines[0].1, 0)), "{:?}", lines[0].1);
    assert!(is_keyword(scope_at(&lines[0].1, 3)));
    assert_eq!(scope_at(&lines[0].1, 4), None);
}

#[test]
fn spans_use_utf16_columns() {
    let mut f = fixture();
    let id = f
        .open("a.rs", "fn a() { let s = \"😀\"; let y = 1; }\n".as_bytes())
        .id;
    let lines = f.ws.styled_lines(id, 0, 1).unwrap();
    // "fn a() { let s = \"😀\"; " is 22 UTF-16 units; the second `let` starts there.
    let col = "fn a() { let s = \"😀\"; ".encode_utf16().count() as u32;
    assert!(is_keyword(scope_at(&lines[0].1, col)), "{:?}", lines[0].1);
    assert_eq!(scope_at(&lines[0].1, col - 3), Some("string"));
}

#[test]
fn incremental_reparse() {
    let mut f = fixture();
    let mut src = String::new();
    for i in 0..60 {
        src.push_str(&format!("fn f{i}() {{ return {i}; }}\n"));
    }
    src.push_str("// tail\n");
    let id = f.open("a.rs", src.as_bytes()).id;
    let before = f.ws.styled_lines(id, 0, 62).unwrap();
    let rev = f.ws.info(id).unwrap().revision;
    f.ws.edit(
        id,
        rev,
        vec![TextEdit {
            start: p(30, 0),
            end: p(30, 0),
            text: "let x = 1\n".into(),
        }],
        Origin::User,
    )
    .unwrap();
    let after = f.ws.styled_lines(id, 0, 63).unwrap();
    assert_eq!(after[30].0, "let x = 1");
    assert!(is_keyword(scope_at(&after[30].1, 0)), "{:?}", after[30].1);
    for l in 0..30 {
        assert_eq!(before[l], after[l]);
    }
    for l in 31..63 {
        assert_eq!(before[l - 1], after[l]);
    }
    // Undo goes back to the original highlighting.
    let rev = f.ws.info(id).unwrap().revision;
    f.ws.undo(id, rev).unwrap();
    assert_eq!(f.ws.styled_lines(id, 0, 62).unwrap(), before);
}

#[test]
fn edit_with_multibyte_text_keeps_highlighting() {
    let mut f = fixture();
    let id = f
        .open("a.swift", "let a = \"é😀\"\nlet b = 2\n".as_bytes())
        .id;
    f.ws.styled_lines(id, 0, 2).unwrap();
    let rev = f.ws.info(id).unwrap().revision;
    f.ws.edit(
        id,
        rev,
        vec![TextEdit {
            start: p(0, 0),
            end: p(0, 0),
            text: "// é\n".into(),
        }],
        Origin::User,
    )
    .unwrap();
    let l = f.ws.styled_lines(id, 0, 3).unwrap();
    assert_eq!(
        scope_at(&l[0].1, 0).map(|s| s.starts_with("comment")),
        Some(true)
    );
    assert!(is_keyword(scope_at(&l[2].1, 0)));
}

/// Edits `name` (opened from `src`) with `batches`, one revision each, and checks its highlights
/// against a fresh parse of the text it ends up with.
fn edits_match_fresh_parse(name: &str, src: &str, batches: &[Vec<TextEdit>]) {
    let mut f = fixture();
    let id = f.open(name, src.as_bytes()).id;
    f.ws.styled_lines(id, 0, 1).unwrap();
    for batch in batches {
        let rev = f.ws.info(id).unwrap().revision;
        f.ws.edit(id, rev, batch.clone(), Origin::User).unwrap();
        // Read the highlights after every batch, so each edit is applied to a live tree.
        let n = f.ws.info(id).unwrap().line_count;
        f.ws.styled_lines(id, 0, n).unwrap();
    }
    let n = f.ws.info(id).unwrap().line_count;
    let got = f.ws.styled_lines(id, 0, n).unwrap();
    let path = f.root.path().join(name);
    f.ws.save(id, false).unwrap();
    let saved = fs::read(&path).unwrap();
    let fresh_name = format!("fresh-{name}");
    let fresh = f.open(&fresh_name, &saved).id;
    assert_eq!(f.ws.info(fresh).unwrap().line_count, n);
    assert_eq!(f.ws.styled_lines(fresh, 0, n).unwrap(), got);
}

#[test]
fn crlf_buffer_edits_with_newlines_keep_highlights_aligned() {
    let mut src = String::new();
    for i in 0..20 {
        src.push_str(&format!("fn f{i}() {{ let s = \"x\"; return {i}; }}\r\n"));
    }
    let ins = |line: u32, text: &str| TextEdit {
        start: p(line, 0),
        end: p(line, 0),
        text: text.into(),
    };
    // Each typed `\n` becomes `\r\n` in the buffer; the tree has to follow that.
    edits_match_fresh_parse(
        "crlf.rs",
        &src,
        &[
            vec![ins(2, "let a = 1;\n")],
            vec![ins(5, "// one\n// two\n"), ins(9, "\n\n")],
            vec![ins(12, "fn g() {\n    let b = \"y\";\n}\n")],
            vec![ins(0, "\r\n")],
        ],
    );
}

#[test]
fn crlf_pasted_into_lf_buffer_keeps_highlights_aligned() {
    let mut src = String::new();
    for i in 0..20 {
        src.push_str(&format!("fn f{i}() {{ let s = \"x\"; return {i}; }}\n"));
    }
    let ins = |line: u32, text: &str| TextEdit {
        start: p(line, 0),
        end: p(line, 0),
        text: text.into(),
    };
    edits_match_fresh_parse(
        "lf.rs",
        &src,
        &[
            vec![ins(3, "fn g() {\r\n    let b = 2;\r\n}\r\n")],
            vec![ins(8, "// a\r\n"), ins(10, "// b\r// c\r\n")],
        ],
    );
}

#[test]
fn plain_has_no_spans() {
    let mut f = fixture();
    let id = f.open("notes.txt", b"let x = 1\nfunc\n").id;
    let lines = f.ws.styled_lines(id, 0, 3).unwrap();
    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(|(_, s)| s.is_empty()));
    assert_eq!(f.ws.folds(id).unwrap(), vec![]);
}

#[test]
fn bad_source_no_panic() {
    let mut x: u64 = 0x9E3779B97F4A7C15;
    let mut bytes = Vec::new();
    for _ in 0..4000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let b = (x >> 24) as u8;
        // Keep it text-like (a lone NUL would make the file binary).
        bytes.push(if b == 0 {
            b'{'
        } else if b < 0x80 {
            b
        } else {
            b'('
        });
    }
    let mut f = fixture();
    let info = f.open("junk.rs", &bytes);
    let id = info.id;
    let lines = f.ws.styled_lines(id, 0, info.line_count).unwrap();
    assert_eq!(lines.len() as u32, info.line_count);
    let spans: usize = lines.iter().map(|(_, s)| s.len()).sum();
    assert!(spans > 0);
    f.ws.folds(id).unwrap();
    f.ws.expand_selection(id, p(0, 0), p(0, 0)).unwrap();
}

#[test]
fn long_line_highlight_is_bounded() {
    let mut line = String::from("var a = 1; ");
    while line.len() < 5 << 20 {
        line.push_str("var b = 2; ");
    }
    let mut f = fixture();
    let info = f.open("min.js", line.as_bytes());
    assert!(
        matches!(info.kind, FileKind::ReadOnly { .. }),
        "{:?}",
        info.kind
    );
    let t = Instant::now();
    let lines = f.ws.styled_lines(info.id, 0, 1).unwrap();
    let took = t.elapsed();
    assert!(took < LONG_LINE_BUDGET, "took {took:?}");
    let spans = &lines[0].1;
    assert!(!spans.is_empty());
    assert!(spans.iter().all(|s| s.end as usize <= MAX_LINE_BYTES));
    assert!(is_keyword(scope_at(spans, 0)));
}

#[test]
fn edit_cannot_make_a_line_past_the_cap() {
    let mut f = fixture();
    let id = f.open("a.js", b"var a = 1;\nvar b = 2;\n").id;
    let rev = f.ws.info(id).unwrap().revision;
    let at = |text: String| TextEdit {
        start: p(0, 10),
        end: p(0, 10),
        text,
    };
    // 220 KB on one line: refused, as a file with such a line opens read-only.
    let filler = "var c = 3; ".repeat(20_000);
    assert!(matches!(
        f.ws.edit(id, rev, vec![at(filler)], Origin::User),
        Err(Error::Limit(_))
    ));
    assert_eq!(f.ws.info(id).unwrap().revision, rev);
    // Up to the cap, the line is highlighted within the budget.
    let fill = "c".repeat(MAX_LINE_BYTES - 10);
    f.ws.edit(id, rev, vec![at(fill)], Origin::User).unwrap();
    let t = Instant::now();
    let lines = f.ws.styled_lines(id, 0, 2).unwrap();
    assert!(t.elapsed() < LONG_LINE_BUDGET);
    assert!(lines[0].1.iter().all(|s| s.end as usize <= MAX_LINE_BYTES));
    assert!(is_keyword(scope_at(&lines[1].1, 0)));
}

const CLASS: &str = "class Foo {\n    func a() {\n        print(1)\n    }\n}\n";

#[test]
fn brackets_and_folds() {
    let mut f = fixture();
    let id = f.open("Foo.swift", CLASS.as_bytes()).id;
    // `{` on line 0 matches the `}` on line 4, and back.
    assert_eq!(f.ws.bracket_match(id, p(0, 10)).unwrap(), Some(p(4, 0)));
    assert_eq!(f.ws.bracket_match(id, p(4, 0)).unwrap(), Some(p(0, 10)));
    assert_eq!(f.ws.bracket_match(id, p(2, 13)).unwrap(), Some(p(2, 15)));
    assert_eq!(f.ws.bracket_match(id, p(2, 8)).unwrap(), None);
    let folds = f.ws.folds(id).unwrap();
    assert!(folds.contains(&(0, 4)), "{folds:?}");
    assert!(folds.contains(&(1, 3)), "{folds:?}");
}

#[test]
fn brackets_ignore_strings_and_work_in_plain_text() {
    let mut f = fixture();
    let id = f.open("a.rs", b"fn a() { let s = \"}\"; }\n").id;
    assert_eq!(f.ws.bracket_match(id, p(0, 7)).unwrap(), Some(p(0, 22)));
    let id = f.open("n.txt", b"(a [b] c)\n").id;
    assert_eq!(f.ws.bracket_match(id, p(0, 0)).unwrap(), Some(p(0, 8)));
    assert_eq!(f.ws.bracket_match(id, p(0, 3)).unwrap(), Some(p(0, 5)));
}

#[test]
fn python_folds_by_indentation() {
    let mut f = fixture();
    let id = f
        .open("a.py", b"def f(x):\n    y = x\n    return y\n\nz = 1\n")
        .id;
    assert!(f.ws.folds(id).unwrap().contains(&(0, 2)));
}

#[test]
fn expand_selection_grows() {
    let mut f = fixture();
    let id = f.open("a.rs", b"fn main() { call(alpha + beta); }\n").id;
    // Cursor inside `alpha` (cols 17..22).
    let (s, e) = f.ws.expand_selection(id, p(0, 19), p(0, 19)).unwrap();
    assert_eq!((s, e), (p(0, 17), p(0, 22)));
    let (s, e) = f.ws.expand_selection(id, s, e).unwrap();
    assert_eq!((s, e), (p(0, 17), p(0, 29))); // `alpha + beta`
}

#[test]
fn syntax_calls_reject_bad_input() {
    let mut f = fixture();
    let id = f.open("a.rs", b"fn a() {}\n").id;
    assert!(f.ws.styled_lines(id, 99, 1).is_err());
    assert!(f.ws.styled_lines(999, 0, 1).is_err());
    assert!(f.ws.bracket_match(id, p(9, 0)).is_err());
    assert!(f.ws.expand_selection(id, p(0, 99), p(0, 99)).is_err());
    let bin = f.open("b.bin", &[0u8, 1, 2, 3]);
    assert!(f.ws.styled_lines(bin.id, 0, 1).is_err());
}

fn rust_source(fns: usize) -> String {
    (0..fns)
        .map(|i| format!("fn f{i}(x: u32) -> u32 {{\n    let y = x + {i};\n    y * 2\n}}\n"))
        .collect()
}

fn styled_count(f: &mut Fixture, id: u64) -> usize {
    let n = f.ws.info(id).unwrap().line_count;
    f.ws.styled_lines(id, 0, n)
        .unwrap()
        .iter()
        .filter(|(_, spans)| !spans.is_empty())
        .count()
}

/// A parse that runs out of its budget is not tried again on the next edit (which would cost
/// the whole budget per keystroke): the buffer stays unstyled until it is reopened.
#[test]
fn a_parse_that_gives_up_is_not_retried_until_reopen() {
    let mut f = fixture();
    let id = f.open("big.rs", rust_source(2000).as_bytes()).id;
    senko_code_engine::syntax::__set_parse_budget(Some(Duration::ZERO));
    let before = senko_code_engine::syntax::__parses();
    assert_eq!(styled_count(&mut f, id), 0);
    assert_eq!(senko_code_engine::syntax::__parses(), before + 1);
    senko_code_engine::syntax::__set_parse_budget(None);
    for i in 0..3 {
        let rev = f.ws.info(id).unwrap().revision;
        let edit = TextEdit {
            start: p(0, 0),
            end: p(0, 0),
            text: format!("// {i}\n"),
        };
        f.ws.edit(id, rev, vec![edit], Origin::User).unwrap();
        assert_eq!(styled_count(&mut f, id), 0);
        f.ws.undo(id, rev + 1).unwrap();
        assert_eq!(styled_count(&mut f, id), 0);
    }
    assert_eq!(
        senko_code_engine::syntax::__parses(),
        before + 1,
        "parsed again"
    );
    f.ws.close_file(id).unwrap();
    let id = f.ws.open_file("big.rs").unwrap().id;
    assert!(styled_count(&mut f, id) > 0);
}

/// Undo and redo keep the syntax tree and move it by the change they make, so the next parse is
/// incremental; the highlights match a fresh parse of the same text.
#[test]
fn undo_and_redo_keep_the_tree_in_step() {
    let mut f = fixture();
    let src = rust_source(50);
    let id = f.open("a.rs", src.as_bytes()).id;
    styled_count(&mut f, id);
    let edits = [
        TextEdit {
            start: p(1, 4),
            end: p(1, 7),
            text: "let z = \"(\";\n    let".into(),
        },
        TextEdit {
            start: p(10, 0),
            end: p(12, 0),
            text: String::new(),
        },
    ];
    for edit in edits {
        let rev = f.ws.info(id).unwrap().revision;
        f.ws.edit(id, rev, vec![edit], Origin::User).unwrap();
        styled_count(&mut f, id);
    }
    let check = |f: &mut Fixture, id: u64, name: &str| {
        assert!(f.ws.__has_tree(id), "{name}: tree dropped");
        let n = f.ws.info(id).unwrap().line_count;
        let got = f.ws.styled_lines(id, 0, n).unwrap();
        let text = f.ws.text(id, 0, n).unwrap().join("\n");
        let fresh = f.open(&format!("{name}.rs"), text.as_bytes()).id;
        assert_eq!(f.ws.styled_lines(fresh, 0, n).unwrap(), got, "{name}");
    };
    let rev = f.ws.info(id).unwrap().revision;
    f.ws.undo(id, rev).unwrap();
    check(&mut f, id, "undo1");
    f.ws.undo(id, rev + 1).unwrap();
    check(&mut f, id, "undo2");
    f.ws.redo(id, rev + 2).unwrap();
    check(&mut f, id, "redo1");
}

/// Runs sliced `styled_lines_within` calls until the answer is styled; returns the answer and
/// how many calls it took. Every unstyled answer must be plain lines of the current text.
fn pump(f: &mut Fixture, id: u64) -> (Vec<(String, Vec<Span>)>, usize) {
    let n = f.ws.info(id).unwrap().line_count;
    for calls in 1..100_000 {
        let got =
            f.ws.styled_lines_within(id, 0, n, Some(Duration::ZERO))
                .unwrap();
        if got.styled {
            return (got.lines, calls);
        }
        assert!(
            got.lines.iter().all(|(_, spans)| spans.is_empty()),
            "spans before the tree was ready"
        );
        let plain: Vec<String> = got.lines.into_iter().map(|(text, _)| text).collect();
        assert_eq!(plain, f.ws.text(id, 0, n).unwrap());
    }
    panic!("the parse never finished");
}

/// What a fresh buffer with the same text highlights to, parsed in one go.
fn fresh(f: &mut Fixture, id: u64, name: &str) -> Vec<(String, Vec<Span>)> {
    let n = f.ws.info(id).unwrap().line_count;
    let text = f.ws.text(id, 0, n).unwrap().join("\n");
    let other = f.open(name, text.as_bytes()).id;
    f.ws.styled_lines(other, 0, n).unwrap()
}

/// A call's parse work is bounded: a large file comes back as plain lines marked unstyled, the
/// same parse goes on in the next call (it is not started over), and the finished highlights
/// equal a parse in one go.
#[test]
fn a_large_parse_is_sliced_and_resumed() {
    let mut f = fixture();
    let id = f.open("big.rs", rust_source(5000).as_bytes()).id;
    let before = senko_code_engine::syntax::__parses();
    let first =
        f.ws.styled_lines_within(id, 0, 60, Some(Duration::ZERO))
            .unwrap();
    assert!(!first.styled);
    assert_eq!(first.lines.len(), 60);
    assert_eq!(first.lines[0].0, "fn f0(x: u32) -> u32 {");
    assert!(first.lines.iter().all(|(_, spans)| spans.is_empty()));
    let (lines, calls) = pump(&mut f, id);
    assert!(calls > 10, "the rest took {calls} calls");
    assert_eq!(
        senko_code_engine::syntax::__parses(),
        before + 1,
        "the parse was started over"
    );
    assert_eq!(lines, fresh(&mut f, id, "big2.rs"));
    assert!(is_keyword(scope_at(&lines[0].1, 0)));
}

/// A slice always does some work before it looks at the clock, so a small file is styled by
/// the first call however short the slice (or however loaded the machine).
#[test]
fn a_small_file_is_styled_by_the_first_call() {
    let mut f = fixture();
    let id = f.open("small.rs", rust_source(20).as_bytes()).id;
    let got =
        f.ws.styled_lines_within(id, 0, 80, Some(Duration::ZERO))
            .unwrap();
    assert!(got.styled);
    assert!(is_keyword(scope_at(&got.lines[0].1, 0)));
    // Plain text has nothing to wait for.
    let plain = f.open("notes.txt", b"just words\n").id;
    let got =
        f.ws.styled_lines_within(plain, 0, 1, Some(Duration::ZERO))
            .unwrap();
    assert!(got.styled);
    assert!(got.lines[0].1.is_empty());
}

/// Edits, an undo and a redo made while a parse is under way are all kept: no answer carries
/// spans until the tree describes the current revision, and then they equal a fresh parse of
/// the current text.
#[test]
fn edits_during_a_sliced_parse_are_never_lost_or_styled_stale() {
    let mut f = fixture();
    let id = f.open("big.rs", rust_source(5000).as_bytes()).id;
    let slice = Some(Duration::ZERO);
    let step = |f: &mut Fixture| {
        let got = f.ws.styled_lines_within(id, 0, 40, slice).unwrap();
        if !got.styled {
            assert!(got.lines.iter().all(|(_, spans)| spans.is_empty()));
        }
        got.styled
    };
    assert!(!step(&mut f));
    let edits = [
        (p(0, 0), p(0, 0), "/* note */\n"),
        (p(2, 4), p(2, 7), "let s = \"{\";\n    let"),
        (p(9000, 0), p(9004, 0), ""),
        (p(1, 0), p(1, 2), "pub fn"),
    ];
    for (start, end, text) in edits {
        let rev = f.ws.info(id).unwrap().revision;
        let edit = TextEdit {
            start,
            end,
            text: text.into(),
        };
        f.ws.edit(id, rev, vec![edit], Origin::User).unwrap();
        assert!(!step(&mut f), "styled in one slice after an edit");
    }
    let rev = f.ws.info(id).unwrap().revision;
    f.ws.undo(id, rev).unwrap();
    assert!(!step(&mut f));
    f.ws.redo(id, rev + 1).unwrap();
    assert!(!step(&mut f));
    f.ws.undo(id, rev + 2).unwrap();
    let (lines, _) = pump(&mut f, id);
    assert_eq!(lines[0].0, "/* note */");
    assert_eq!(lines[1].0, "fn f0(x: u32) -> u32 {");
    assert_eq!(lines, fresh(&mut f, id, "edited.rs"));
    // Typing after the tree is ready is an incremental parse: a call or two even with no
    // time at all (the whole parse took dozens), and one parse, not a new one per call.
    let rev = f.ws.info(id).unwrap().revision;
    let edit = TextEdit {
        start: p(1, 0),
        end: p(1, 0),
        text: "pub ".into(),
    };
    f.ws.edit(id, rev, vec![edit], Origin::User).unwrap();
    let before = senko_code_engine::syntax::__parses();
    let (lines, calls) = pump(&mut f, id);
    assert!(calls <= 3, "an incremental parse took {calls} calls");
    assert_eq!(senko_code_engine::syntax::__parses(), before + 1);
    assert_eq!(lines, fresh(&mut f, id, "typed.rs"));
}

/// The give-up budget counts the work of every slice of one parse, and folds, brackets and
/// selection growth answer without a tree while one is under way.
#[test]
fn the_parse_budget_spans_slices_and_other_queries_do_not_wait() {
    let mut f = fixture();
    let id = f.open("big.rs", rust_source(5000).as_bytes()).id;
    f.ws.set_parse_slice(Some(Duration::ZERO));
    assert_eq!(f.ws.folds(id).unwrap(), []);
    assert_eq!(f.ws.bracket_match(id, p(0, 21)).unwrap(), Some(p(3, 0)));
    assert_eq!(
        f.ws.expand_selection(id, p(1, 5), p(1, 5)).unwrap(),
        (p(1, 5), p(1, 5))
    );
    // Some slices in, the budget is spent: the parse is given up for good.
    senko_code_engine::syntax::__set_parse_budget(Some(Duration::from_nanos(1)));
    let before = senko_code_engine::syntax::__parses();
    let got =
        f.ws.styled_lines_within(id, 0, 10, Some(Duration::ZERO))
            .unwrap();
    senko_code_engine::syntax::__set_parse_budget(None);
    assert!(got.styled, "a given-up buffer has nothing more to wait for");
    assert!(got.lines.iter().all(|(_, spans)| spans.is_empty()));
    assert_eq!(senko_code_engine::syntax::__parses(), before);
    assert_eq!(styled_count(&mut f, id), 0);
    f.ws.set_parse_slice(None);
    let small = f.open("small.rs", rust_source(3).as_bytes()).id;
    assert_eq!(f.ws.folds(small).unwrap().len(), 3);
}
