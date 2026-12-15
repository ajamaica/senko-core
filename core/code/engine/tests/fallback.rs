//! The no-server fallback (Task 4a): word completion from open buffers and an outline from the
//! engine's own grammars. No language server is involved in any of these tests.

use senko_code_engine::fallback::{
    MAX_OUTLINE_SYMBOLS, MAX_WORD_BYTES, MAX_WORD_SCAN_BYTES, MAX_WORDS, Outline, Symbol,
};
use senko_code_engine::workspace::*;
use std::fs;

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

fn ins(line: u32, col: u32, text: &str) -> TextEdit {
    TextEdit {
        start: p(line, col),
        end: p(line, col),
        text: text.into(),
    }
}

/// Words from the buffer being typed in come first, nearest the caret first; then the other
/// open buffers, the one used most recently first. Words under 3 characters, the word being
/// typed itself, words starting with a digit and repeats are left out.
#[test]
fn word_complete_prefers_current_buffer() {
    let mut f = fixture();
    let older = f.open("older.py", b"alphaOlder = 1\nalphaShared = 2\n").id;
    let newer = f.open("newer.py", b"alphaNewer = 3\n").id;
    let a = f
        .open(
            "a.py",
            b"alphaFar = 1\nal = 2\n9alphaNum = 3\nalphaNear = alp\n",
        )
        .id;
    // `older` was edited after `newer` was opened: it is the more recent of the two.
    f.ws.edit(older, 0, vec![ins(2, 0, "alphaEdited = 4\n")], Origin::User)
        .unwrap();
    let words = f.ws.word_complete(a, 0, p(3, 15)).unwrap();
    assert_eq!(words.prefix, "alp");
    assert_eq!((words.start, words.end), (p(3, 12), p(3, 15)));
    assert_eq!(
        words.items,
        [
            "alphaNear",
            "alphaFar",
            "alphaOlder",
            "alphaShared",
            "alphaEdited",
            "alphaNewer"
        ]
    );
    assert!(!words.incomplete);

    // Matching ignores case, but words with the typed case come first.
    // `alpaca` is nearer, but `Alpine` has the typed case.
    let b = f.open("b.py", b"Alpine = 1\nalpaca = 2\nAlp\n").id;
    let words = f.ws.word_complete(b, 0, p(2, 3)).unwrap();
    assert_eq!(words.prefix, "Alp");
    assert_eq!(words.items[..2], ["Alpine", "alpaca"]);
    assert!(
        words
            .items
            .iter()
            .all(|w| w.to_lowercase().starts_with("alp"))
    );

    // No prefix (the caret after a space), or a stale revision.
    assert!(f.ws.word_complete(a, 0, p(3, 11)).unwrap().items.is_empty());
    assert!(matches!(
        f.ws.word_complete(a, 7, p(3, 15)),
        Err(Error::Stale { .. })
    ));
    assert_eq!(
        f.ws.word_complete(a, 0, p(9, 0)).unwrap_err().code(),
        Code::OutOfRange
    );

    // At most MAX_WORDS, then `incomplete`.
    let many: String = (0..MAX_WORDS + 20)
        .map(|n| format!("wordy{n:03} "))
        .collect::<String>()
        + "\nword";
    let c = f.open("c.py", many.as_bytes()).id;
    let words = f.ws.word_complete(c, 0, p(1, 4)).unwrap();
    assert_eq!(words.items.len(), MAX_WORDS);
    assert!(words.incomplete);
    let _ = newer;
}

/// Read-only buffers (over 16 MiB, or a line over 64 KiB), binary ones and buffers over
/// `MAX_WORD_SCAN_BYTES` give no words; identifiers longer than `MAX_WORD_BYTES` are skipped.
#[test]
fn word_complete_skips_read_only_huge_buffers() {
    let mut f = fixture();
    let long_line = format!("zetaLongLine {}\n", "x".repeat(70 << 10));
    let ro = f.open("long.py", long_line.as_bytes());
    assert!(matches!(ro.kind, FileKind::ReadOnly { .. }));
    let big = "zetaBig ".repeat(MAX_WORD_SCAN_BYTES / 8 + 16);
    f.open("big.py", big.as_bytes());
    f.open("bin.dat", b"zetaBinary\0\0\0\x01\x02");
    let too_long = format!("zeta{} zetaFine\n", "q".repeat(MAX_WORD_BYTES));
    f.open("long_word.py", too_long.as_bytes());
    let a = f.open("a.py", b"zet\n").id;
    let words = f.ws.word_complete(a, 0, p(0, 3)).unwrap();
    assert_eq!(words.items, ["zetaFine"]);

    // In a huge current buffer only the part around the caret is read.
    let mut text = "omegaFarAway\n".to_string();
    text.push_str(&"filler\n".repeat(MAX_WORD_SCAN_BYTES / 7 + 1024));
    text.push_str("\nomegaClose ome");
    let big_current = f.open("big_current.py", text.as_bytes());
    assert_eq!(big_current.kind, FileKind::Text);
    let last = big_current.line_count - 1;
    let words = f.ws.word_complete(big_current.id, 0, p(last, 14)).unwrap();
    assert_eq!(words.items, ["omegaClose"]);
    // A read-only current buffer offers nothing.
    let words = f.ws.word_complete(ro.id, 0, p(0, 4)).unwrap();
    assert!(words.items.is_empty());
}

// ---- outline ----

fn flat(symbols: &[Symbol], depth: usize, out: &mut Vec<(usize, String, u32)>) {
    for s in symbols {
        out.push((depth, s.name.clone(), s.kind));
        flat(&s.children, depth + 1, out);
    }
}

fn outline_of(name: &str, text: &str) -> Outline {
    let mut f = fixture();
    let b = f.open(name, text.as_bytes()).id;
    f.ws.outline(b, 0).unwrap()
}

/// `(depth, name, LSP SymbolKind)` of every symbol, in order.
fn names(outline: &Outline) -> Vec<(usize, String, u32)> {
    let mut out = Vec::new();
    flat(&outline.symbols, 0, &mut out);
    out
}

fn sym(depth: usize, name: &str, kind: u32) -> (usize, String, u32) {
    (depth, name.to_string(), kind)
}

// LSP SymbolKind numbers.
const MODULE: u32 = 2;
const CLASS: u32 = 5;
const METHOD: u32 = 6;
const PROPERTY: u32 = 7;
const INTERFACE: u32 = 11;
const FUNCTION: u32 = 12;
const CONSTANT: u32 = 14;

/// Swift, from the grammar's own `tags.scm`: types with their members nested, protocols,
/// free functions; a function's locals are not listed. Ranges are UTF-16 positions.
#[test]
fn outline_lists_swift_types_and_funcs() {
    let text = "struct Point {\n    var x: Int\n    func length() -> Double {\n        let tmp = 1\n        return 0\n    }\n}\nclass Shape {\n    init() {}\n}\nprotocol Drawable {\n    func draw()\n}\nfunc main() {}\n";
    let outline = outline_of("a.swift", text);
    assert!(outline.available && !outline.truncated);
    assert_eq!(
        names(&outline),
        [
            sym(0, "Point", CLASS),
            sym(1, "x", PROPERTY),
            sym(1, "length", METHOD),
            sym(0, "Shape", CLASS),
            sym(1, "init", METHOD),
            sym(0, "Drawable", INTERFACE),
            sym(1, "draw", METHOD),
            sym(0, "main", FUNCTION),
        ]
    );
    let point = &outline.symbols[0];
    assert_eq!(point.range, (p(0, 0), p(6, 1)));
    assert_eq!(point.selection, (p(0, 7), p(0, 12)));
    let length = &point.children[1];
    assert_eq!(length.range.0, p(2, 4));
    assert_eq!(length.selection, (p(2, 9), p(2, 15)));
    // UTF-16 columns.
    let outline = outline_of("b.swift", "let s = \"😀\"; func fg() {}\n");
    let f = outline.symbols.iter().find(|s| s.name == "fg").unwrap();
    assert_eq!(f.selection, (p(0, 19), p(0, 21)));
}

#[test]
fn outline_lists_python() {
    let text = "LIMIT = 3\nclass Box:\n    def open(self):\n        inner = 1\n        def helper():\n            pass\ndef main():\n    pass\n";
    assert_eq!(
        names(&outline_of("a.py", text)),
        [
            sym(0, "LIMIT", CONSTANT),
            sym(0, "Box", CLASS),
            sym(1, "open", FUNCTION),
            sym(2, "helper", FUNCTION),
            sym(0, "main", FUNCTION),
        ]
    );
}

#[test]
fn outline_lists_rust() {
    let text = "mod net {}\nstruct Conn;\nenum Mode { A }\ntrait Send2 { fn go(&self); }\nimpl Conn {\n    fn open() {}\n}\nfn main() {}\nmacro_rules! m { () => {} }\n";
    let found = names(&outline_of("a.rs", text));
    for want in [
        sym(0, "net", MODULE),
        sym(0, "Conn", CLASS),
        sym(0, "Mode", CLASS),
        sym(0, "Send2", INTERFACE),
        sym(0, "main", FUNCTION),
    ] {
        assert!(found.contains(&want), "{want:?} in {found:?}");
    }
    assert!(
        found.iter().any(|(_, n, k)| n == "open" && *k == METHOD),
        "{found:?}"
    );
}

#[test]
fn outline_lists_javascript() {
    let text = "class Cart {\n  add(item) { const n = 1; }\n}\nfunction total() {}\nconst fmt = () => 1;\n";
    assert_eq!(
        names(&outline_of("a.js", text)),
        [
            sym(0, "Cart", CLASS),
            sym(1, "add", METHOD),
            sym(0, "total", FUNCTION),
            sym(0, "fmt", FUNCTION),
        ]
    );
}

#[test]
fn outline_lists_typescript_and_tsx() {
    let text = "interface Shape { area(): number }\nclass Sq implements Shape {\n  area() { return 1 }\n}\nfunction make(): Sq { return new Sq() }\n";
    let want = [
        sym(0, "Shape", INTERFACE),
        sym(1, "area", METHOD),
        sym(0, "Sq", CLASS),
        sym(1, "area", METHOD),
        sym(0, "make", FUNCTION),
    ];
    assert_eq!(names(&outline_of("a.ts", text)), want);
    let tsx = format!("{text}function View() {{ return <div /> }}\n");
    let found = names(&outline_of("a.tsx", &tsx));
    assert_eq!(found[..5], want);
    assert_eq!(found[5], sym(0, "View", FUNCTION));
}

#[test]
fn outline_lists_go() {
    let text = "package main\ntype Server struct{}\nfunc (s *Server) Run() {}\nfunc main() {}\n";
    let found = names(&outline_of("a.go", text));
    for want in ["Server", "Run", "main"] {
        assert!(
            found.iter().any(|(_, n, _)| n == want),
            "{want} in {found:?}"
        );
    }
    assert!(found.contains(&sym(0, "Run", METHOD)), "{found:?}");
    assert!(found.contains(&sym(0, "main", FUNCTION)), "{found:?}");
}

/// C, and Objective-C through the same `tags.scm` (its queries inherit C's).
#[test]
fn outline_lists_c_and_objc() {
    let text = "struct point { int x; };\ntypedef int count;\nint area(int w) { return w; }\n";
    for name in ["a.c", "a.m"] {
        let found = names(&outline_of(name, text));
        assert!(found.contains(&sym(0, "point", CLASS)), "{name}: {found:?}");
        assert!(
            found.contains(&sym(0, "area", FUNCTION)),
            "{name}: {found:?}"
        );
        assert!(
            found.iter().any(|(_, n, _)| n == "count"),
            "{name}: {found:?}"
        );
    }
}

#[test]
fn outline_lists_java() {
    let text = "interface Shape {}\nclass Box {\n  void open() {}\n}\n";
    assert_eq!(
        names(&outline_of("A.java", text)),
        [
            sym(0, "Shape", INTERFACE),
            sym(0, "Box", CLASS),
            sym(1, "open", METHOD),
        ]
    );
}

#[test]
fn outline_lists_kotlin() {
    let text = "class Box {\n    fun open() {\n        val inner = 1\n    }\n}\nobject Registry\nfun main() {}\nval limit = 3\n";
    assert_eq!(
        names(&outline_of("a.kt", text)),
        [
            sym(0, "Box", CLASS),
            sym(1, "open", FUNCTION),
            sym(0, "Registry", CLASS),
            sym(0, "main", FUNCTION),
            sym(0, "limit", CONSTANT),
        ]
    );
}

/// JSON (and the other languages whose grammar ships no tags query) has no outline: an empty
/// answer that says so, not an error.
#[test]
fn outline_is_unavailable_without_a_query() {
    for (name, text) in [
        ("a.json", "{\"a\": 1}\n"),
        ("a.md", "# Title\n"),
        ("a.txt", "plain\n"),
    ] {
        let outline = outline_of(name, text);
        assert!(!outline.available, "{name}");
        assert!(outline.symbols.is_empty(), "{name}");
    }
}

/// An outline is bounded: at most `MAX_OUTLINE_SYMBOLS`, then `truncated`; a stale revision is
/// refused; binary buffers have none.
#[test]
fn outline_is_bounded_and_checked() {
    let text: String = (0..MAX_OUTLINE_SYMBOLS + 50)
        .map(|n| format!("def f{n}():\n    pass\n"))
        .collect();
    let outline = outline_of("many.py", &text);
    assert_eq!(names(&outline).len(), MAX_OUTLINE_SYMBOLS);
    assert!(outline.truncated);

    let mut f = fixture();
    let b = f.open("a.py", b"def f():\n    pass\n").id;
    assert!(matches!(f.ws.outline(b, 3), Err(Error::Stale { .. })));
    let bin = f.open("b.dat", b"\0\x01\x02").id;
    assert_eq!(f.ws.outline(bin, 0).unwrap_err().code(), Code::Binary);
}
