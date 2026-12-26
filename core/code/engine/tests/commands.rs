//! Editor commands (`Workspace::command`) and in-buffer find (`Workspace::find`).
use senko_code_engine::commands::*;
use senko_code_engine::workspace::*;
use std::fs;
use std::time::Instant;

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
    fn all(&self, id: u64) -> String {
        let n = self.ws.info(id).unwrap().line_count;
        self.ws.text(id, 0, n).unwrap().join("\n")
    }
    fn rev(&self, id: u64) -> u64 {
        self.ws.info(id).unwrap().revision
    }
    /// Runs `command` at the buffer's current revision.
    fn run(
        &mut self,
        id: u64,
        selections: Vec<Sel>,
        command: EditorCommand,
    ) -> Result<CommandResult, Error> {
        let revision = self.rev(id);
        self.ws.command(
            CommandRequest {
                buffer: id,
                revision,
                selections,
                command,
            },
            Origin::User,
        )
    }
    /// Types `text` one character at a time from `at`, following the returned caret.
    fn type_text(&mut self, id: u64, mut at: Sel, text: &str) -> Sel {
        for c in text.chars() {
            let r = self.run(id, vec![at], insert(&c.to_string())).unwrap();
            at = r.selections[0];
        }
        at
    }
    fn undo(&mut self, id: u64) {
        let rev = self.rev(id);
        self.ws.undo(id, rev).unwrap();
    }
    /// Highlights of every line, then of a fresh open of the saved text: they must agree.
    fn assert_highlights_match_fresh_parse(&mut self, id: u64, name: &str) {
        let n = self.ws.info(id).unwrap().line_count;
        let got = self.ws.styled_lines(id, 0, n).unwrap();
        self.ws.save(id, false).unwrap();
        let saved = fs::read(self.root.path().join(name)).unwrap();
        let fresh = self.open(&format!("fresh-{name}"), &saved).id;
        assert_eq!(self.ws.info(fresh).unwrap().line_count, n);
        assert_eq!(self.ws.styled_lines(fresh, 0, n).unwrap(), got);
    }
}

fn p(line: u32, col: u32) -> Pos {
    Pos { line, col }
}

fn caret(line: u32, col: u32) -> Sel {
    Sel {
        anchor: p(line, col),
        head: p(line, col),
    }
}

fn sel(al: u32, ac: u32, hl: u32, hc: u32) -> Sel {
    Sel {
        anchor: p(al, ac),
        head: p(hl, hc),
    }
}

fn insert(text: &str) -> EditorCommand {
    EditorCommand::Insert { text: text.into() }
}

fn change(first: u32, removed: u32, inserted: u32) -> Option<LineChange> {
    Some(LineChange {
        first,
        removed,
        inserted,
    })
}

#[test]
fn insert_at_every_cursor() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one\ntwo\nthree").id;
    let r = f
        .run(id, vec![caret(0, 1), caret(1, 1), caret(2, 1)], insert("x"))
        .unwrap();
    assert_eq!(f.all(id), "oxne\ntxwo\ntxhree");
    assert_eq!(r.revision, 1);
    assert_eq!(r.selections, vec![caret(0, 2), caret(1, 2), caret(2, 2)]);
    assert_eq!(r.changed, change(0, 3, 3));
    f.undo(id);
    assert_eq!(f.all(id), "one\ntwo\nthree");
    assert!(!f.ws.info(id).unwrap().dirty);
}

#[test]
fn insert_replaces_selections_and_merges_overlaps() {
    let mut f = fixture();
    let id = f.open("a.txt", b"abcdef").id;
    // Overlapping and reversed selections merge; the result is sorted.
    let r = f
        .run(
            id,
            vec![sel(0, 5, 0, 4), sel(0, 0, 0, 2), sel(0, 1, 0, 3)],
            insert("_"),
        )
        .unwrap();
    assert_eq!(f.all(id), "_d_f");
    assert_eq!(r.selections, vec![caret(0, 1), caret(0, 3)]);
    // Multi-character text (a paste) lands at every caret, carets after it.
    let r = f.run(id, r.selections.clone(), insert("xy")).unwrap();
    assert_eq!(f.all(id), "_xyd_xyf");
    assert_eq!(r.selections, vec![caret(0, 3), caret(0, 7)]);
    assert!(matches!(
        f.run(id, vec![caret(0, 0)], insert("")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert!(matches!(
        f.run(id, vec![], insert("x")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

#[test]
fn insert_in_crlf_file_keeps_line_endings_and_highlights() {
    let mut src = String::new();
    for i in 0..20 {
        src.push_str(&format!("fn f{i}() {{ let s = \"x\"; return {i}; }}\r\n"));
    }
    let mut f = fixture();
    let id = f.open("crlf.rs", src.as_bytes()).id;
    f.ws.styled_lines(id, 0, 21).unwrap();
    let r = f
        .run(
            id,
            vec![caret(2, 0), caret(5, 3)],
            insert("let a = 1;\nlet b = \"y\";\n"),
        )
        .unwrap();
    assert_eq!(r.selections, vec![caret(4, 0), caret(9, 0)]);
    assert_eq!(r.changed, change(2, 4, 8));
    let info = f.ws.info(id).unwrap();
    assert_eq!(info.line_ending, "\r\n");
    assert_eq!(info.line_count, 25);
    let lines = f.ws.text(id, 0, 25).unwrap();
    assert_eq!(lines[2], "let a = 1;");
    assert_eq!(lines[3], "let b = \"y\";");
    assert_eq!(lines[7], "fn let a = 1;");
    assert_eq!(lines[9], "f5() { let s = \"x\"; return 5; }");
    assert!(lines.iter().all(|l| !l.contains('\r')));
    f.ws.styled_lines(id, 0, 25).unwrap();
    f.run(id, vec![caret(0, 0)], insert("// \r\n")).unwrap();
    f.assert_highlights_match_fresh_parse(id, "crlf.rs");
    let saved = fs::read(f.root.path().join("crlf.rs")).unwrap();
    let saved = String::from_utf8(saved).unwrap();
    assert_eq!(saved.matches("\r\n").count(), saved.matches('\n').count());
}

#[test]
fn auto_close_and_skip() {
    let mut f = fixture();
    let id = f.open("a.rs", b"x = \n").id;
    let r = f.run(id, vec![caret(0, 4)], insert("(")).unwrap();
    assert_eq!(f.all(id), "x = ()\n");
    assert_eq!(r.selections, vec![caret(0, 5)]);
    let rev = r.revision;
    let r = f.run(id, r.selections, insert(")")).unwrap();
    assert_eq!(f.all(id), "x = ()\n");
    assert_eq!(r.selections, vec![caret(0, 6)]);
    assert_eq!(r.revision, rev);
    assert_eq!(r.changed, None);
    // Quotes pair and step over the same way.
    let r = f.run(id, r.selections, insert("\"")).unwrap();
    assert_eq!(f.all(id), "x = ()\"\"\n");
    let r = f.run(id, r.selections, insert("\"")).unwrap();
    assert_eq!(r.selections, vec![caret(0, 8)]);
    assert_eq!(f.all(id), "x = ()\"\"\n");
    // No pair in front of a word; a selection is wrapped.
    let id = f.open("b.rs", b"foo").id;
    f.run(id, vec![caret(0, 0)], insert("(")).unwrap();
    assert_eq!(f.all(id), "(foo");
    let r = f.run(id, vec![sel(0, 1, 0, 4)], insert("[")).unwrap();
    assert_eq!(f.all(id), "([foo]");
    assert_eq!(r.selections, vec![sel(0, 2, 0, 5)]);
}

#[test]
fn newline_keeps_indent() {
    let mut f = fixture();
    let id = f.open("a.swift", b"    if x {").id;
    let r = f
        .run(id, vec![caret(0, 10)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "    if x {\n        ");
    assert_eq!(r.selections, vec![caret(1, 8)]);
    assert_eq!(r.changed, change(0, 1, 2));
    // Between a bracket pair the closing one goes to its own line.
    let id = f.open("b.swift", b"    if x {}").id;
    let r = f
        .run(id, vec![caret(0, 10)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "    if x {\n        \n    }");
    assert_eq!(r.selections, vec![caret(1, 8)]);
    // Without an open bracket the line's own indent is kept.
    let id = f.open("c.swift", b"    foo").id;
    let r = f
        .run(id, vec![caret(0, 7)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "    foo\n    ");
    assert_eq!(r.selections, vec![caret(1, 4)]);
    // A selection is replaced.
    let id = f.open("d.swift", b"abXYcd").id;
    let r = f
        .run(id, vec![sel(0, 2, 0, 4)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "ab\ncd");
    assert_eq!(r.selections, vec![caret(1, 0)]);
}

#[test]
fn newline_after_a_python_colon_goes_one_level_in() {
    let mut f = fixture();
    let id = f.open("a.py", b"    def f(self):").id;
    let r = f
        .run(id, vec![caret(0, 16)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "    def f(self):\n        ");
    assert_eq!(r.selections, vec![caret(1, 8)]);
    // A comment's colon, a slice's colon before the caret's own text, and another language keep the indent.
    let id = f.open("b.py", b"    # note:").id;
    f.run(id, vec![caret(0, 11)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "    # note:\n    ");
    let id = f.open("c.py", b"x = a[1:]").id;
    f.run(id, vec![caret(0, 9)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "x = a[1:]\n");
    let id = f.open("d.yaml", b"key:").id;
    f.run(id, vec![caret(0, 4)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "key:\n");
}

#[test]
fn newline_in_crlf_file_writes_crlf_and_keeps_highlights() {
    let mut f = fixture();
    let src = "func a() {\r\n    if x {}\r\n    let s = \"q\"\r\n}\r\n";
    let id = f.open("a.swift", src.as_bytes()).id;
    f.ws.styled_lines(id, 0, 5).unwrap();
    let r = f
        .run(id, vec![caret(1, 10), caret(2, 15)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(r.selections, vec![caret(2, 8), caret(5, 4)]);
    assert_eq!(
        f.all(id),
        "func a() {\n    if x {\n        \n    }\n    let s = \"q\"\n    \n}\n"
    );
    assert_eq!(f.ws.info(id).unwrap().line_ending, "\r\n");
    f.ws.styled_lines(id, 0, 8).unwrap();
    f.run(id, vec![caret(5, 4)], insert("let t = \"r\""))
        .unwrap();
    f.assert_highlights_match_fresh_parse(id, "a.swift");
    let saved = String::from_utf8(fs::read(f.root.path().join("a.swift")).unwrap()).unwrap();
    assert!(!saved.replace("\r\n", "").contains('\n'), "{saved:?}");
}

#[test]
fn toggle_comment_per_language() {
    let mut f = fixture();
    let id = f.open("a.swift", b"let a = 1\n    let b = 2\n\nx").id;
    let r = f
        .run(id, vec![sel(0, 0, 1, 3)], EditorCommand::ToggleLineComment)
        .unwrap();
    assert_eq!(f.all(id), "// let a = 1\n//     let b = 2\n\nx");
    assert_eq!(r.changed, change(0, 2, 2));
    f.run(id, vec![sel(0, 0, 1, 3)], EditorCommand::ToggleLineComment)
        .unwrap();
    assert_eq!(f.all(id), "let a = 1\n    let b = 2\n\nx");
    // Without a space after the token only the token goes.
    let id = f.open("b.swift", b"    //x").id;
    f.run(id, vec![caret(0, 0)], EditorCommand::ToggleLineComment)
        .unwrap();
    assert_eq!(f.all(id), "    x");

    let id = f.open("a.py", b"x = 1").id;
    f.run(id, vec![caret(0, 2)], EditorCommand::ToggleLineComment)
        .unwrap();
    assert_eq!(f.all(id), "# x = 1");

    let id = f.open("a.json", b"{\"a\": 1}").id;
    let r = f
        .run(id, vec![caret(0, 2)], EditorCommand::ToggleLineComment)
        .unwrap();
    assert_eq!(f.all(id), "{\"a\": 1}");
    assert_eq!(r.revision, 0);
    assert_eq!(r.changed, None);
    assert_eq!(r.selections, vec![caret(0, 2)]);
}

#[test]
fn move_and_duplicate_lines() {
    let mut f = fixture();
    let id = f.open("a.txt", b"a\nb\nc\n").id;
    let r = f
        .run(id, vec![caret(1, 0)], EditorCommand::MoveLineUp)
        .unwrap();
    assert_eq!(f.all(id), "b\na\nc\n");
    assert_eq!(r.selections, vec![caret(0, 0)]);
    assert_eq!(r.changed, change(0, 2, 2));
    let r = f
        .run(id, vec![caret(0, 0)], EditorCommand::MoveLineDown)
        .unwrap();
    assert_eq!(f.all(id), "a\nb\nc\n");
    assert_eq!(r.selections, vec![caret(1, 0)]);
    let r = f
        .run(id, vec![caret(1, 1)], EditorCommand::DuplicateLine)
        .unwrap();
    assert_eq!(f.all(id), "a\nb\nb\nc\n");
    assert_eq!(r.selections, vec![caret(2, 1)]);
    // Only a line is added: the text from line 2 on is unchanged, just moved down.
    assert_eq!(r.changed, change(2, 0, 1));
    // Each is one undo step.
    f.undo(id);
    assert_eq!(f.all(id), "a\nb\nc\n");
    f.undo(id);
    assert_eq!(f.all(id), "b\na\nc\n");
    // The first line cannot move up: no change, same revision.
    let rev = f.rev(id);
    let r = f
        .run(id, vec![caret(0, 0)], EditorCommand::MoveLineUp)
        .unwrap();
    assert_eq!((r.revision, r.changed), (rev, None));

    // A last line without a newline.
    let id = f.open("b.txt", b"a\nb").id;
    let r = f
        .run(id, vec![caret(1, 1)], EditorCommand::MoveLineUp)
        .unwrap();
    assert_eq!(f.all(id), "b\na");
    assert_eq!(r.selections, vec![caret(0, 1)]);
    let r = f
        .run(id, vec![caret(0, 1)], EditorCommand::MoveLineDown)
        .unwrap();
    assert_eq!(f.all(id), "a\nb");
    assert_eq!(r.selections, vec![caret(1, 1)]);
    let r = f
        .run(id, vec![caret(1, 1)], EditorCommand::DuplicateLine)
        .unwrap();
    assert_eq!(f.all(id), "a\nb\nb");
    assert_eq!(r.selections, vec![caret(2, 1)]);
    let r = f
        .run(id, vec![caret(2, 0)], EditorCommand::MoveLineDown)
        .unwrap();
    assert_eq!(r.changed, None);

    // Adjacent carets move as one block; a selection ending at a line start leaves that line.
    let id = f.open("c.txt", b"a\nb\nc\nd").id;
    let r = f
        .run(
            id,
            vec![caret(1, 0), caret(2, 0)],
            EditorCommand::MoveLineUp,
        )
        .unwrap();
    assert_eq!(f.all(id), "b\nc\na\nd");
    assert_eq!(r.selections, vec![caret(0, 0), caret(1, 0)]);
    let r = f
        .run(id, vec![sel(0, 0, 2, 0)], EditorCommand::MoveLineDown)
        .unwrap();
    assert_eq!(f.all(id), "a\nb\nc\nd");
    assert_eq!(r.selections, vec![sel(1, 0, 3, 0)]);
    f.undo(id);
    assert_eq!(f.all(id), "b\nc\na\nd");
}

#[test]
fn select_next_match_adds_selection() {
    let mut f = fixture();
    let id = f.open("a.txt", b"a b a b a").id;
    // An empty primary selection selects the word under it first.
    let r = f
        .run(id, vec![caret(0, 4)], EditorCommand::SelectNextMatch)
        .unwrap();
    assert_eq!(r.selections, vec![sel(0, 4, 0, 5)]);
    let r = f
        .run(id, r.selections, EditorCommand::SelectNextMatch)
        .unwrap();
    assert_eq!(r.selections, vec![sel(0, 4, 0, 5), sel(0, 8, 0, 9)]);
    // Past the last match it wraps to the start.
    let r = f
        .run(id, r.selections, EditorCommand::SelectNextMatch)
        .unwrap();
    let all = vec![sel(0, 0, 0, 1), sel(0, 4, 0, 5), sel(0, 8, 0, 9)];
    assert_eq!(r.selections, all);
    assert_eq!(r.selections.len(), 3);
    // Every match is selected: nothing more to add.
    let r = f
        .run(id, r.selections, EditorCommand::SelectNextMatch)
        .unwrap();
    assert_eq!(r.selections, all);
    assert_eq!((r.revision, r.changed), (0, None));
    // A caret on whitespace selects nothing.
    let r = f
        .run(id, vec![sel(0, 1, 0, 1)], EditorCommand::SelectNextMatch)
        .unwrap();
    assert_eq!(r.selections.len(), 1);
}

#[test]
fn command_utf16_and_surrogates() {
    let mut f = fixture();
    let id = f.open("a.txt", "a😀b".as_bytes()).id;
    for s in [caret(0, 2), sel(0, 2, 0, 4), sel(0, 0, 0, 2)] {
        assert!(matches!(
            f.run(id, vec![s], EditorCommand::DeleteBackward),
            Err(Error::Invalid(_) | Error::Refused { .. })
        ));
    }
    assert_eq!(f.rev(id), 0);
    let r = f
        .run(id, vec![caret(0, 3)], EditorCommand::DeleteBackward)
        .unwrap();
    assert_eq!(f.all(id), "ab");
    assert_eq!(r.selections, vec![caret(0, 1)]);
    // A combining mark goes with its base letter.
    let id = f.open("b.txt", "e\u{301}x".as_bytes()).id;
    let r = f
        .run(id, vec![caret(0, 2)], EditorCommand::DeleteBackward)
        .unwrap();
    assert_eq!(f.all(id), "x");
    assert_eq!(r.selections, vec![caret(0, 0)]);
    // Columns after an emoji count two units for it.
    let id = f.open("c.txt", "😀".as_bytes()).id;
    let r = f.run(id, vec![caret(0, 2)], insert("é")).unwrap();
    assert_eq!(f.all(id), "😀é");
    assert_eq!(r.selections, vec![caret(0, 3)]);
}

#[test]
fn delete_backward_cases() {
    let mut f = fixture();
    // Soft tabs: back to the previous indent stop.
    let id = f.open("a.swift", b"      x").id;
    let r = f
        .run(id, vec![caret(0, 6)], EditorCommand::DeleteBackward)
        .unwrap();
    assert_eq!(f.all(id), "    x");
    assert_eq!(r.selections, vec![caret(0, 4)]);
    // Joining lines in a CRLF file removes the whole line ending.
    let id = f.open("b.txt", b"ab\r\ncd").id;
    let r = f
        .run(id, vec![caret(1, 0)], EditorCommand::DeleteBackward)
        .unwrap();
    assert_eq!(f.all(id), "abcd");
    assert_eq!(r.selections, vec![caret(0, 2)]);
    assert_eq!(f.ws.info(id).unwrap().line_count, 1);
    // An empty pair goes together; at the start nothing happens.
    let id = f.open("c.rs", b"f()").id;
    f.run(id, vec![caret(0, 2)], EditorCommand::DeleteBackward)
        .unwrap();
    assert_eq!(f.all(id), "f");
    let r = f
        .run(id, vec![caret(0, 0)], EditorCommand::DeleteBackward)
        .unwrap();
    assert_eq!((r.revision, r.changed), (1, None));
    // A selection is deleted.
    let r = f
        .run(id, vec![sel(0, 1, 0, 0)], EditorCommand::DeleteBackward)
        .unwrap();
    assert_eq!(f.all(id), "");
    assert_eq!(r.selections, vec![caret(0, 0)]);
}

#[test]
fn deletes_from_nearby_carets_merge() {
    let mut f = fixture();
    // Soft-tab backspaces from two carets in one indent reach over each other.
    let id = f.open("a.swift", b"        x").id;
    let r = f
        .run(
            id,
            vec![caret(0, 3), caret(0, 4)],
            EditorCommand::DeleteBackward,
        )
        .unwrap();
    assert_eq!(f.all(id), "    x");
    assert_eq!(r.selections, vec![caret(0, 0)]);
    // An empty pair with a caret on each side of its closer.
    let id = f.open("b.rs", b"f()").id;
    let r = f
        .run(
            id,
            vec![caret(0, 2), caret(0, 3)],
            EditorCommand::DeleteBackward,
        )
        .unwrap();
    assert_eq!(f.all(id), "f");
    assert_eq!(r.selections, vec![caret(0, 1)]);
    // A later caret's word reaches back before an earlier caret's.
    let id = f.open("c.txt", b"abc def").id;
    let r = f
        .run(
            id,
            vec![caret(0, 2), caret(0, 3)],
            EditorCommand::DeleteWordBackward,
        )
        .unwrap();
    assert_eq!(f.all(id), " def");
    assert_eq!(r.selections, vec![caret(0, 0)]);
    f.undo(id);
    assert_eq!(f.all(id), "abc def");
}

#[test]
fn delete_forward_cases() {
    let mut f = fixture();
    let id = f.open("a.txt", "😀b\r\nc".as_bytes()).id;
    let r = f
        .run(id, vec![caret(0, 0)], EditorCommand::DeleteForward)
        .unwrap();
    assert_eq!(f.all(id), "b\nc");
    assert_eq!(r.selections, vec![caret(0, 0)]);
    let r = f
        .run(id, vec![caret(0, 1)], EditorCommand::DeleteForward)
        .unwrap();
    assert_eq!(f.all(id), "bc");
    assert_eq!(r.selections, vec![caret(0, 1)]);
    assert_eq!(f.ws.info(id).unwrap().line_count, 1);
    let rev = f.rev(id);
    let r = f
        .run(id, vec![caret(0, 2)], EditorCommand::DeleteForward)
        .unwrap();
    assert_eq!((r.revision, r.changed), (rev, None));
    let id = f.open("b.txt", "e\u{301}x".as_bytes()).id;
    f.run(id, vec![caret(0, 0)], EditorCommand::DeleteForward)
        .unwrap();
    assert_eq!(f.all(id), "x");
    let r = f
        .run(id, vec![sel(0, 0, 0, 1)], EditorCommand::DeleteForward)
        .unwrap();
    assert_eq!(f.all(id), "");
    assert_eq!(r.selections, vec![caret(0, 0)]);
}

#[test]
fn delete_word_backward_cases() {
    let mut f = fixture();
    let id = f.open("a.txt", "foo bar😀".as_bytes()).id;
    let r = f
        .run(id, vec![caret(0, 9)], EditorCommand::DeleteWordBackward)
        .unwrap();
    assert_eq!(f.all(id), "foo ");
    assert_eq!(r.selections, vec![caret(0, 4)]);
    let id = f.open("b.txt", "x e\u{301}".as_bytes()).id;
    f.run(id, vec![caret(0, 4)], EditorCommand::DeleteWordBackward)
        .unwrap();
    assert_eq!(f.all(id), "x ");
    // At a line start in a CRLF file the whole line ending goes.
    let id = f.open("c.txt", b"foo\r\nbar").id;
    let r = f
        .run(id, vec![caret(1, 0)], EditorCommand::DeleteWordBackward)
        .unwrap();
    assert_eq!(f.all(id), "foobar");
    assert_eq!(r.selections, vec![caret(0, 3)]);
    // Two carets, one undo step.
    let id = f.open("d.txt", b"one two\nthree four").id;
    f.run(
        id,
        vec![caret(0, 7), caret(1, 10)],
        EditorCommand::DeleteWordBackward,
    )
    .unwrap();
    assert_eq!(f.all(id), "one \nthree ");
    f.undo(id);
    assert_eq!(f.all(id), "one two\nthree four");
}

#[test]
fn indent_and_outdent() {
    let mut f = fixture();
    let id = f.open("a.swift", b"a\n\nb").id;
    let r = f
        .run(id, vec![sel(0, 0, 2, 1)], EditorCommand::Indent)
        .unwrap();
    assert_eq!(f.all(id), "    a\n\n    b");
    assert_eq!(r.selections, vec![sel(0, 4, 2, 5)]);
    assert_eq!(r.changed, change(0, 3, 3));
    let r = f.run(id, r.selections, EditorCommand::Outdent).unwrap();
    assert_eq!(f.all(id), "a\n\nb");
    assert_eq!(r.selections, vec![sel(0, 0, 2, 1)]);
    f.undo(id);
    assert_eq!(f.all(id), "    a\n\n    b");
    f.undo(id);
    assert_eq!(f.all(id), "a\n\nb");
    // Indents align to the next stop; outdent to the previous one.
    let id = f.open("b.swift", b"  a\n      b").id;
    f.run(id, vec![caret(0, 3)], EditorCommand::Indent).unwrap();
    assert_eq!(f.all(id), "    a\n      b");
    f.run(id, vec![caret(1, 0)], EditorCommand::Outdent)
        .unwrap();
    assert_eq!(f.all(id), "    a\n    b");
    let rev = f.rev(id);
    let id2 = f.open("c.swift", b"x").id;
    let r = f
        .run(id2, vec![caret(0, 0)], EditorCommand::Outdent)
        .unwrap();
    assert_eq!(r.changed, None);
    assert_eq!(f.rev(id), rev);
    // Go indents with a tab.
    let id = f.open("a.go", b"x").id;
    let r = f.run(id, vec![caret(0, 1)], EditorCommand::Indent).unwrap();
    assert_eq!(f.all(id), "\tx");
    assert_eq!(r.selections, vec![caret(0, 2)]);
    f.run(id, vec![caret(0, 2)], EditorCommand::Outdent)
        .unwrap();
    assert_eq!(f.all(id), "x");
}

#[test]
fn select_all_and_expand_selection() {
    let mut f = fixture();
    let id = f.open("a.txt", "a\nb😀".as_bytes()).id;
    let r = f
        .run(id, vec![caret(0, 1), caret(1, 0)], EditorCommand::SelectAll)
        .unwrap();
    assert_eq!(r.selections, vec![sel(0, 0, 1, 3)]);
    assert_eq!((r.revision, r.changed), (0, None));

    let id = f.open("a.rs", b"fn main() { let x = 1; let y = 2; }").id;
    let want_x = f.ws.expand_selection(id, p(0, 16), p(0, 16)).unwrap();
    let want_y = f.ws.expand_selection(id, p(0, 27), p(0, 27)).unwrap();
    assert_ne!(want_x, (p(0, 16), p(0, 16)));
    let r = f
        .run(
            id,
            vec![caret(0, 16), caret(0, 27)],
            EditorCommand::ExpandSelection,
        )
        .unwrap();
    assert_eq!(
        r.selections,
        vec![
            Sel {
                anchor: want_x.0,
                head: want_x.1
            },
            Sel {
                anchor: want_y.0,
                head: want_y.1
            },
        ]
    );
    assert_eq!(r.changed, None);
}

#[test]
fn stale_command_changes_nothing() {
    let mut f = fixture();
    let id = f.open("a.txt", b"abc").id;
    let stale = f.ws.command(
        CommandRequest {
            buffer: id,
            revision: 5,
            selections: vec![caret(0, 0)],
            command: insert("x"),
        },
        Origin::User,
    );
    assert_eq!(
        stale,
        Err(Error::Stale {
            expected: 5,
            actual: 0
        })
    );
    // A command with one bad selection among good ones changes nothing either.
    assert!(matches!(
        f.run(id, vec![caret(0, 1), caret(3, 0)], insert("x")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert_eq!(f.all(id), "abc");
    assert_eq!(f.rev(id), 0);
    assert!(matches!(
        f.ws.command(
            CommandRequest {
                buffer: 99,
                revision: 0,
                selections: vec![caret(0, 0)],
                command: insert("x"),
            },
            Origin::User,
        ),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

#[test]
fn read_only_buffer_refuses_commands() {
    let mut f = fixture();
    let long = "x".repeat(MAX_LINE_BYTES + 1);
    let info = f.open("long.txt", long.as_bytes());
    assert!(matches!(info.kind, FileKind::ReadOnly { .. }));
    for c in [
        insert("a"),
        EditorCommand::SelectAll,
        EditorCommand::NewLine,
    ] {
        assert!(matches!(
            f.run(info.id, vec![caret(0, 0)], c),
            Err(Error::Invalid(_) | Error::Refused { .. })
        ));
    }
    let bin = f.open("b.bin", b"ab\0cd");
    assert!(matches!(
        f.run(bin.id, vec![caret(0, 0)], insert("a")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert!(matches!(
        f.ws.find(
            bin.id,
            &Query {
                pattern: "a".into(),
                ..Query::default()
            }
        ),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

#[test]
fn too_many_selections_is_limit() {
    let mut f = fixture();
    let text = "x\n".repeat(MAX_SELECTIONS + 1);
    let id = f.open("a.txt", text.as_bytes()).id;
    let many: Vec<Sel> = (0..=MAX_SELECTIONS as u32).map(|l| caret(l, 0)).collect();
    assert!(matches!(
        f.run(id, many.clone(), insert("y")),
        Err(Error::Limit(_))
    ));
    assert_eq!(f.rev(id), 0);
    let r = f
        .run(id, many[..MAX_SELECTIONS].to_vec(), insert("y"))
        .unwrap();
    assert_eq!(r.selections.len(), MAX_SELECTIONS);
    // Text times carets past the edit limit is refused too.
    let big = "z".repeat(MAX_EDIT_BYTES / 2 + 1);
    let r2 = f.run(id, vec![caret(0, 0), caret(1, 0)], insert(&big));
    assert!(matches!(r2, Err(Error::Limit(_))));
    assert_eq!(f.rev(id), r.revision);
}

#[test]
fn find_sees_unsaved_text() {
    let mut f = fixture();
    let id = f.open("a.txt", "hay\n😀stack".as_bytes()).id;
    f.run(id, vec![caret(1, 2)], insert("needle ")).unwrap();
    let q = |pattern: &str| Query {
        pattern: pattern.into(),
        ..Query::default()
    };
    let (hits, truncated) = f.ws.find(id, &q("needle")).unwrap();
    assert_eq!(hits, vec![(p(1, 2), p(1, 8))]);
    assert!(!truncated);
    // The file on disk has no needle.
    let (on_disk, _) =
        f.ws.search(&q("needle"), &std::sync::atomic::AtomicBool::new(false))
            .unwrap();
    assert!(on_disk.is_empty());
    let regex = Query {
        regex: true,
        ..q("ne+dle|st.ck")
    };
    assert_eq!(f.ws.find(id, &regex).unwrap().0.len(), 2);
    assert_eq!(f.ws.find(id, &q("NEEDLE")).unwrap().0.len(), 1);
    let case = Query {
        case_sensitive: true,
        ..q("NEEDLE")
    };
    assert!(f.ws.find(id, &case).unwrap().0.is_empty());
    assert_eq!(f.ws.find(id, &q("need")).unwrap().0.len(), 1);
    let word = Query {
        whole_word: true,
        ..q("need")
    };
    assert!(f.ws.find(id, &word).unwrap().0.is_empty());
    assert!(matches!(
        f.ws.find(id, &q("")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    // At most MAX_SEARCH_MATCHES, then truncated.
    let many = "a ".repeat(MAX_SEARCH_MATCHES + 5);
    let id = f.open("many.txt", many.as_bytes()).id;
    let (hits, truncated) = f.ws.find(id, &q("a")).unwrap();
    assert_eq!(hits.len(), MAX_SEARCH_MATCHES);
    assert!(truncated);
}

#[test]
fn typing_groups_break_at_words_moves_and_other_commands() {
    let mut f = fixture();
    let id = f.open("a.txt", b"").id;
    f.type_text(id, caret(0, 0), "hello world");
    assert_eq!(f.all(id), "hello world");
    f.undo(id);
    assert_eq!(f.all(id), "hello ");
    f.undo(id);
    assert_eq!(f.all(id), "");

    // A caret that moved starts a new group.
    let id = f.open("b.txt", b"").id;
    f.type_text(id, caret(0, 0), "ab");
    f.type_text(id, caret(0, 0), "c");
    assert_eq!(f.all(id), "cab");
    f.undo(id);
    assert_eq!(f.all(id), "ab");

    // Any other command ends the group and is its own step.
    let id = f.open("c.swift", b"").id;
    let at = f.type_text(id, caret(0, 0), "ab");
    let r = f.run(id, vec![at], EditorCommand::Indent).unwrap();
    f.type_text(id, r.selections[0], "c");
    assert_eq!(f.all(id), "    abc");
    f.undo(id);
    assert_eq!(f.all(id), "    ab");
    f.undo(id);
    assert_eq!(f.all(id), "ab");
    f.undo(id);
    assert_eq!(f.all(id), "");

    // NewLine is a step of its own.
    let id = f.open("d.txt", b"").id;
    let at = f.type_text(id, caret(0, 0), "a");
    let r = f.run(id, vec![at], EditorCommand::NewLine).unwrap();
    f.type_text(id, r.selections[0], "b");
    assert_eq!(f.all(id), "a\nb");
    f.undo(id);
    assert_eq!(f.all(id), "a\n");
    f.undo(id);
    assert_eq!(f.all(id), "a");

    // Backspaces in a row are one step; typing after them starts another.
    let id = f.open("e.txt", b"abcd").id;
    let mut at = caret(0, 4);
    for _ in 0..3 {
        at = f
            .run(id, vec![at], EditorCommand::DeleteBackward)
            .unwrap()
            .selections[0];
    }
    assert_eq!(f.all(id), "a");
    f.type_text(id, at, "z");
    f.undo(id);
    assert_eq!(f.all(id), "a");
    f.undo(id);
    assert_eq!(f.all(id), "abcd");

    // Stepping over an auto-closed bracket keeps the group: one undo removes `(x)`.
    let id = f.open("f.rs", b"").id;
    f.type_text(id, caret(0, 0), "(x)");
    assert_eq!(f.all(id), "(x)");
    f.undo(id);
    assert_eq!(f.all(id), "");
}

#[test]
fn senko_commands_are_one_step_each() {
    let mut f = fixture();
    let id = f.open("a.txt", b"").id;
    for (i, c) in ["a", "b"].iter().enumerate() {
        let revision = f.rev(id);
        f.ws.command(
            CommandRequest {
                buffer: id,
                revision,
                selections: vec![caret(0, i as u32)],
                command: insert(c),
            },
            Origin::Senko,
        )
        .unwrap();
    }
    f.undo(id);
    assert_eq!(f.all(id), "a");
}

#[test]
fn keystroke_on_a_large_file_is_fast() {
    let mut src = String::new();
    for i in 0..20_000 {
        src.push_str(&format!("fn f{i}() {{ let s = \"x\"; return {i}; }}\n"));
    }
    let mut f = fixture();
    let id = f.open("big.rs", src.as_bytes()).id;
    f.ws.styled_lines(id, 10_000, 40).unwrap();
    let mut at = caret(10_000, 0);
    let mut times = Vec::new();
    for i in 0..300 {
        let c = match i % 3 {
            0 => insert("a"),
            1 => insert(" "),
            _ => EditorCommand::DeleteBackward,
        };
        let t = Instant::now();
        let r = f.run(id, vec![at], c).unwrap();
        times.push(t.elapsed());
        at = r.selections[0];
        // Keep the tree live, as the editor does while painting.
        f.ws.styled_lines(id, 9_990, 40).unwrap();
    }
    times.sort();
    let p95 = times[times.len() * 95 / 100];
    eprintln!("command p95 on 20 000 lines: {p95:?}");
    assert!(p95.as_millis() < 16, "p95 {p95:?}");
}

/// How long a refusal may take. Copying the text to every caret would move gigabytes and take far longer than either
/// bound. The unoptimised bound is loose: before refusing, the engine reads the text once to settle its line endings,
/// and that one pass over 8 MB took more than 2 s on a busy shared CI runner.
const REFUSAL_BUDGET_MS: u128 = if cfg!(debug_assertions) { 20_000 } else { 50 };

#[test]
fn text_times_carets_over_the_limit_is_refused_before_copying() {
    let mut f = fixture();
    let lines = "x\n".repeat(MAX_SELECTIONS);
    let id = f.open("a.txt", lines.as_bytes()).id;
    let carets: Vec<Sel> = (0..MAX_SELECTIONS as u32).map(|l| caret(l, 0)).collect();
    // Each copy is small and legal; together they pass MAX_EDIT_BYTES.
    let text = "y\n".repeat(MAX_EDIT_BYTES / MAX_SELECTIONS / 2 + 1);
    let t = Instant::now();
    let r = f.run(id, carets.clone(), insert(&text));
    let took = t.elapsed();
    assert!(matches!(r, Err(Error::Limit(_))), "{r:?}");
    assert!(took.as_millis() < REFUSAL_BUDGET_MS, "took {took:?}");
    // The largest input the bridge takes, at every caret: still refused at once.
    let huge = "z".repeat(MAX_EDIT_BYTES);
    let t = Instant::now();
    assert!(matches!(
        f.run(id, carets, insert(&huge)),
        Err(Error::Limit(_))
    ));
    assert!(t.elapsed().as_millis() < REFUSAL_BUDGET_MS);
    assert_eq!(f.rev(id), 0);
    assert_eq!(f.all(id), lines.trim_end_matches('\n').to_string() + "\n");
}

#[test]
fn commands_cannot_make_a_line_longer_than_the_limit() {
    let mut f = fixture();
    let half = "a".repeat(MAX_LINE_BYTES / 2 + 1);
    let src = format!("{half}\n{half}");
    let id = f.open("a.txt", src.as_bytes()).id;
    // Joining the two lines would pass the limit.
    let r = f.run(id, vec![caret(1, 0)], EditorCommand::DeleteBackward);
    assert!(matches!(r, Err(Error::Limit(_))), "{r:?}");
    let r = f.run(id, vec![caret(0, 3)], EditorCommand::DeleteForward);
    assert!(r.is_ok());
    let rev = f.rev(id);
    // Two carets on one line whose inserts only pass the limit together.
    let quarter = "b".repeat(MAX_LINE_BYTES / 4);
    let r = f.run(id, vec![caret(1, 0), caret(1, 5)], insert(&quarter));
    assert!(matches!(r, Err(Error::Limit(_))), "{r:?}");
    // A multi-line insert whose middle line is too long.
    let middle = format!("x\n{}\ny", "c".repeat(MAX_LINE_BYTES + 1));
    let r = f.run(id, vec![caret(0, 0)], insert(&middle));
    assert!(matches!(r, Err(Error::Limit(_))), "{r:?}");
    assert_eq!(f.rev(id), rev);
    assert_eq!(f.all(id), format!("{}\n{half}", &half[1..]));
    // Up to the limit is fine.
    let fill = "d".repeat(MAX_LINE_BYTES - half.len());
    f.run(id, vec![caret(1, 0)], insert(&fill)).unwrap();
    assert_eq!(f.ws.text(id, 1, 1).unwrap()[0].len(), MAX_LINE_BYTES);
    let r = f.run(id, vec![caret(1, 0)], insert("e"));
    assert!(matches!(r, Err(Error::Limit(_))));
}

#[test]
fn newline_inside_the_indent_keeps_the_text_column() {
    let mut f = fixture();
    let id = f.open("a.swift", b"    foo").id;
    let r = f
        .run(id, vec![caret(0, 2)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "  \n    foo");
    assert_eq!(r.selections, vec![caret(1, 2)]);
    let id = f.open("b.swift", b"    foo").id;
    let r = f
        .run(id, vec![caret(0, 4)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "    \n    foo");
    assert_eq!(r.selections, vec![caret(1, 4)]);
    let id = f.open("c.swift", b"    foo").id;
    let r = f
        .run(id, vec![caret(0, 0)], EditorCommand::NewLine)
        .unwrap();
    assert_eq!(f.all(id), "\n    foo");
    assert_eq!(r.selections, vec![caret(1, 0)]);
}

#[test]
fn one_grapheme_inserts_are_typing() {
    let mut f = fixture();
    let id = f.open("a.txt", b"").id;
    // A letter with a combining mark, then an emoji with a joiner, typed as one insert each.
    let at = f
        .run(id, vec![caret(0, 0)], insert("e\u{301}"))
        .unwrap()
        .selections[0];
    let at = f.run(id, vec![at], insert("👩‍💻")).unwrap().selections[0];
    assert_eq!(at, caret(0, 7));
    f.run(id, vec![at], insert("ab")).unwrap();
    f.undo(id);
    assert_eq!(f.all(id), "e\u{301}👩‍💻");
    f.undo(id);
    assert_eq!(f.all(id), "");
}

#[test]
fn redo_restores_commands_and_typing_runs() {
    let mut f = fixture();
    let id = f.open("a.swift", b"a\nb").id;
    f.run(id, vec![sel(0, 0, 1, 1)], EditorCommand::Indent)
        .unwrap();
    let indented = f.all(id);
    f.undo(id);
    assert_eq!(f.all(id), "a\nb");
    let rev = f.rev(id);
    f.ws.redo(id, rev).unwrap();
    assert_eq!(f.all(id), indented);
    assert_eq!(indented, "    a\n    b");

    let id = f.open("b.rs", b"").id;
    f.type_text(id, caret(0, 0), "f(ab)");
    assert_eq!(f.all(id), "f(ab)");
    f.undo(id);
    assert_eq!(f.all(id), "");
    let rev = f.rev(id);
    f.ws.redo(id, rev).unwrap();
    assert_eq!(f.all(id), "f(ab)");
    // Typing after a redo starts a new step.
    f.type_text(id, caret(0, 5), "x");
    f.undo(id);
    assert_eq!(f.all(id), "f(ab)");
}

#[test]
fn insert_pair_always_pairs_and_wraps() {
    let mut f = fixture();
    let id = f.open("a.swift", b"foo bar").id;
    let pair = |o: &str, c: &str| EditorCommand::InsertPair {
        open: o.into(),
        close: c.into(),
    };
    // Before an identifier, where typing `(` alone would not close: the pair goes in whole, caret inside.
    let r = f.run(id, vec![caret(0, 0)], pair("(", ")")).unwrap();
    assert_eq!(f.all(id), "()foo bar");
    assert_eq!(r.selections, vec![caret(0, 1)]);
    // Every caret gets its own; a quote pairs after a letter too.
    let r = f
        .run(id, vec![caret(0, 5), caret(0, 9)], pair("\"", "\""))
        .unwrap();
    assert_eq!(f.all(id), "()foo\"\" bar\"\"");
    assert_eq!(r.selections, vec![caret(0, 6), caret(0, 12)]);
    // A selection is wrapped and stays selected inside, backwards too.
    let r = f.run(id, vec![sel(0, 11, 0, 8)], pair("[", "]")).unwrap();
    assert_eq!(f.all(id), "()foo\"\" [bar]\"\"");
    assert_eq!(r.selections, vec![sel(0, 12, 0, 9)]);
    // Each is one undo step.
    f.undo(id);
    assert_eq!(f.all(id), "()foo\"\" bar\"\"");
    f.undo(id);
    assert_eq!(f.all(id), "()foo bar");
    // Empty or multi-line pieces are refused.
    assert!(matches!(
        f.run(id, vec![caret(0, 0)], pair("", ")")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert!(matches!(
        f.run(id, vec![caret(0, 0)], pair("(\n", ")")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

#[test]
fn insert_tab_puts_the_unit_at_carets_and_indents_selections() {
    let mut f = fixture();
    let id = f.open("a.swift", b"ab\ncd").id;
    // Spaces to the next stop at the caret (Swift's unit is four spaces).
    let r = f
        .run(id, vec![caret(0, 1)], EditorCommand::InsertTab)
        .unwrap();
    assert_eq!(f.all(id), "a   b\ncd");
    assert_eq!(r.selections, vec![caret(0, 4)]);
    let r = f.run(id, r.selections, EditorCommand::InsertTab).unwrap();
    assert_eq!(f.all(id), "a       b\ncd");
    assert_eq!(r.selections, vec![caret(0, 8)]);
    // With a selection it indents the lines.
    f.run(id, vec![sel(0, 0, 1, 1)], EditorCommand::InsertTab)
        .unwrap();
    assert_eq!(f.all(id), "    a       b\n    cd");
    // Go's unit is a tab.
    let id = f.open("a.go", b"xy").id;
    let r = f
        .run(id, vec![caret(0, 1)], EditorCommand::InsertTab)
        .unwrap();
    assert_eq!(f.all(id), "x\ty");
    assert_eq!(r.selections, vec![caret(0, 2)]);
}

#[test]
fn find_and_replacer_expand_replacements() {
    let mut f = fixture();
    let id = f
        .open("a.txt", "let a = 1\n😀 fetchNotes(fetchTask)".as_bytes())
        .id;
    let q = |pattern: &str, regex: bool| Query {
        pattern: pattern.into(),
        regex,
        ..Query::default()
    };
    // Literal: the replacement as typed (a `$1` stays `$1`); columns in UTF-16 after the emoji.
    let (hits, truncated) =
        f.ws.find_replacing(id, &q("fetch", false), "load$1")
            .unwrap();
    assert!(!truncated);
    assert_eq!(
        hits,
        vec![
            (p(1, 3), p(1, 8), Some("load$1".to_string())),
            (p(1, 14), p(1, 19), Some("load$1".to_string()))
        ]
    );
    // Regex: captures expand per match, the same matches `find` gives.
    let regex = q(r"fetch(\w+)", true);
    let (hits, _) = f.ws.find_replacing(id, &regex, "load$1").unwrap();
    assert_eq!(
        hits,
        vec![
            (p(1, 3), p(1, 13), Some("loadNotes".to_string())),
            (p(1, 14), p(1, 23), Some("loadTask".to_string()))
        ]
    );
    let plain: Vec<_> = f.ws.find(id, &regex).unwrap().0;
    assert_eq!(plain, hits.iter().map(|h| (h.0, h.1)).collect::<Vec<_>>());
    // The same expansion for one line of text (project search previews).
    let replacer = Replacer::new(&regex, "load${1}!").unwrap();
    assert_eq!(
        replacer.line("😀 fetchNotes(fetchTask)"),
        vec![
            (3, 13, "loadNotes!".to_string()),
            (14, 23, "loadTask!".to_string())
        ]
    );
    assert!(matches!(
        Replacer::new(&q("(", true), "x"),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert!(matches!(
        f.ws.find_replacing(id, &q("", false), "x"),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

/// In-file Replace previews are bounded: a replacement over 64 KiB is `Limit`, at most 10 000
/// matches come back from one line, and replacements past 8 MiB in all (or a capture expansion
/// that alone would pass it) come back as `None`, a match without a preview.
#[test]
fn find_replacing_is_bounded() {
    let mut f = fixture();
    let id = f.open("a.txt", "e".repeat(20_000).as_bytes()).id;
    let q = |pattern: &str, regex: bool| Query {
        pattern: pattern.into(),
        regex,
        ..Query::default()
    };
    let long = "x".repeat(MAX_LINE_BYTES + 1);
    let r = f.ws.find_replacing(id, &q("e", false), &long);
    assert!(matches!(r, Err(Error::Limit(_))), "{r:?}");
    assert!(matches!(
        Replacer::new(&q("e", false), &long),
        Err(Error::Limit(_))
    ));
    let (hits, truncated) = f.ws.find_replacing(id, &q("e", false), "x").unwrap();
    assert!(truncated);
    assert_eq!(hits.len(), MAX_SEARCH_MATCHES);
    assert!(hits.iter().all(|h| h.2.as_deref() == Some("x")));
    // 10 000 matches of a 1 KiB replacement: the first 8 MiB have their text.
    let kib = "k".repeat(1024);
    let (hits, _) = f.ws.find_replacing(id, &q("e", false), &kib).unwrap();
    assert_eq!(hits.len(), MAX_SEARCH_MATCHES);
    let shown = hits.iter().filter(|h| h.2.is_some()).count();
    assert_eq!(shown, MAX_EDIT_BYTES / 1024);
    assert!(hits[shown..].iter().all(|h| h.2.is_none()));
    // One 20 000 byte match with `$0` 1 000 times: 20 MB, so no preview.
    let (hits, _) =
        f.ws.find_replacing(id, &q("e+", true), &"$0".repeat(1000))
            .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].2, None);
    // The project search preview of one line has the same bound.
    let replacer = Replacer::new(&q("e", false), &kib).unwrap();
    let mut budget = 4096;
    let line = replacer.line_within(&"e".repeat(10), &mut budget);
    assert_eq!(line.len(), 10);
    assert_eq!(line.iter().filter(|h| h.2.is_some()).count(), 4);
    assert_eq!(budget, 0);
}

/// Two carets in the leading blanks of one line typing a closer: the first lines the closer up
/// with its opener, the second types it where it is (they used to overlap and fail).
#[test]
fn closer_at_two_carets_on_one_blank_line() {
    let mut f = fixture();
    let id = f.open("a.rs", b"fn a() {\n    \n}").id;
    let r = f.run(id, vec![caret(1, 2), caret(1, 4)], insert("}"));
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(f.all(id), "fn a() {\n}  }\n}");
}
