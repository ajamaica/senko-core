use senko_code_engine::workspace::*;
use std::fs;
use std::path::Path;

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
    fn write(&self, name: &str, bytes: &[u8]) {
        fs::write(self.root.path().join(name), bytes).unwrap();
    }
    fn open(&mut self, name: &str, bytes: &[u8]) -> BufferInfo {
        self.write(name, bytes);
        self.ws.open_file(name).unwrap()
    }
    fn all(&self, id: u64) -> String {
        let n = self.ws.info(id).unwrap().line_count;
        self.ws.text(id, 0, n).unwrap().join("\n")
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

#[test]
fn opens_and_reads() {
    let mut f = fixture();
    let info = f.open("a.txt", b"one\ntwo\nthree");
    assert_eq!(info.line_count, 3);
    assert_eq!(info.revision, 0);
    assert_eq!(info.kind, FileKind::Text);
    assert!(!info.dirty);
    assert_eq!(info.line_ending, "\n");
    assert_eq!(f.ws.text(info.id, 0, 3).unwrap(), ["one", "two", "three"]);
    assert_eq!(f.ws.text(info.id, 1, 100).unwrap(), ["two", "three"]);
}

#[test]
fn edit_bumps_revision() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one\ntwo\nthree").id;
    let rev =
        f.ws.edit(id, 0, vec![ins(1, 0, "X")], Origin::User)
            .unwrap();
    assert_eq!(rev, 1);
    let info = f.ws.info(id).unwrap();
    assert!(info.dirty);
    assert_eq!(info.revision, 1);
    assert_eq!(f.all(id), "one\nXtwo\nthree");
}

#[test]
fn utf16_columns() {
    let mut f = fixture();
    let id = f.open("a.txt", "a😀b".as_bytes()).id;
    let err =
        f.ws.edit(id, 0, vec![ins(0, 2, "X")], Origin::User)
            .unwrap_err();
    assert!(err.is_invalid());
    assert_eq!(f.ws.info(id).unwrap().revision, 0);
    f.ws.edit(id, 0, vec![ins(0, 3, "X")], Origin::User)
        .unwrap();
    assert_eq!(f.all(id), "a😀Xb");
}

#[test]
fn stale_revision_changes_nothing() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one").id;
    f.ws.edit(id, 0, vec![ins(0, 0, "A")], Origin::Senko)
        .unwrap();
    let err =
        f.ws.edit(id, 0, vec![ins(0, 0, "B")], Origin::Senko)
            .unwrap_err();
    assert_eq!(
        err,
        Error::Stale {
            expected: 0,
            actual: 1
        }
    );
    assert_eq!(f.all(id), "Aone");
}

#[test]
fn bad_batch_rolls_back() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one\ntwo").id;
    let r =
        f.ws.edit(id, 0, vec![ins(0, 0, "A"), ins(999, 0, "B")], Origin::Senko);
    assert!(r.is_err());
    assert_eq!(f.all(id), "one\ntwo");
    assert_eq!(f.ws.info(id).unwrap().revision, 0);
    assert!(!f.ws.info(id).unwrap().dirty);
    // Overlapping edits are rejected too.
    let overlap = vec![
        TextEdit {
            start: p(0, 0),
            end: p(0, 2),
            text: "x".into(),
        },
        TextEdit {
            start: p(0, 1),
            end: p(0, 3),
            text: "y".into(),
        },
    ];
    assert!(matches!(
        f.ws.edit(id, 0, overlap, Origin::Senko),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

#[test]
fn senko_edit_is_one_undo_step() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one\ntwo\nthree").id;
    let edits = vec![ins(0, 0, "1:"), ins(1, 0, "2:"), ins(2, 0, "3:")];
    let r1 = f.ws.edit(id, 0, edits, Origin::Senko).unwrap();
    assert_eq!(f.all(id), "1:one\n2:two\n3:three");
    let r2 = f.ws.undo(id, r1).unwrap();
    assert_eq!(f.all(id), "one\ntwo\nthree");
    assert!(!f.ws.info(id).unwrap().dirty);
    f.ws.redo(id, r2).unwrap();
    assert_eq!(f.all(id), "1:one\n2:two\n3:three");
    // A second Senko batch is its own step.
    let r = f.ws.info(id).unwrap().revision;
    let r =
        f.ws.edit(id, r, vec![ins(0, 0, "!")], Origin::Senko)
            .unwrap();
    f.ws.undo(id, r).unwrap();
    assert_eq!(f.all(id), "1:one\n2:two\n3:three");
}

#[test]
fn user_typing_groups() {
    let mut f = fixture();
    let id = f.open("a.txt", b"").id;
    let mut rev = 0;
    for (i, c) in "hello".chars().enumerate() {
        rev =
            f.ws.edit(
                id,
                rev,
                vec![ins(0, i as u32, &c.to_string())],
                Origin::User,
            )
            .unwrap();
    }
    assert_eq!(rev, 5);
    assert_eq!(f.all(id), "hello");
    f.ws.undo(id, rev).unwrap();
    assert_eq!(f.all(id), "");
}

#[test]
fn file_kinds() {
    let mut f = fixture();
    let bin = f.open("b.bin", b"ab\0cd");
    assert_eq!(bin.kind, FileKind::Binary);
    assert!(matches!(
        f.ws.edit(bin.id, 0, vec![ins(0, 0, "x")], Origin::User),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));

    // "café" in Latin-1 is not valid UTF-8.
    let latin = f.open("l.txt", b"caf\xe9\nok");
    assert_eq!(latin.kind, FileKind::Text);
    assert_eq!(f.all(latin.id), "café\nok");
    f.ws.edit(latin.id, 0, vec![ins(1, 0, "-")], Origin::User)
        .unwrap();
    f.ws.save(latin.id, false).unwrap();
    assert_eq!(
        fs::read(f.root.path().join("l.txt")).unwrap(),
        b"caf\xe9\n-ok"
    );

    let mut big = vec![b'a'; MAX_TEXT_BYTES as usize + 1];
    for i in (79..big.len()).step_by(80) {
        big[i] = b'\n';
    }
    let big = f.open("big.txt", &big);
    assert_eq!(
        big.kind,
        FileKind::ReadOnly {
            reason: ReadOnlyReason::TooLarge
        }
    );
    let refused = f.ws.edit(big.id, 0, vec![ins(0, 0, "x")], Origin::User);
    let refused = refused.unwrap_err();
    assert_eq!(refused.code(), Code::ReadOnly);
    assert_eq!(
        refused.to_string(),
        "invalid: buffer is read-only: file is larger than 16 MiB"
    );

    let long = f.open("long.txt", "b".repeat(MAX_LINE_BYTES + 1).as_bytes());
    assert_eq!(
        long.kind,
        FileKind::ReadOnly {
            reason: ReadOnlyReason::LongLine
        }
    );
    assert!(matches!(
        f.ws.edit(long.id, 0, vec![ins(0, 0, "x")], Origin::User),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert!(matches!(
        f.ws.save(long.id, true),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

#[test]
fn utf8_bom_and_utf16_survive_save() {
    let mut f = fixture();
    let id = f.open("bom.txt", b"\xef\xbb\xbfhi").id;
    f.ws.edit(id, 0, vec![ins(0, 2, "!")], Origin::User)
        .unwrap();
    f.ws.save(id, false).unwrap();
    assert_eq!(
        fs::read(f.root.path().join("bom.txt")).unwrap(),
        b"\xef\xbb\xbfhi!"
    );

    let id = f.open("u16.txt", b"\xff\xfeh\0i\0").id;
    assert_eq!(f.all(id), "hi");
    f.ws.edit(id, 0, vec![ins(0, 2, "!")], Origin::User)
        .unwrap();
    f.ws.save(id, false).unwrap();
    assert_eq!(
        fs::read(f.root.path().join("u16.txt")).unwrap(),
        b"\xff\xfeh\0i\0!\0"
    );
}

#[test]
fn line_endings_preserved() {
    let mut f = fixture();
    let info = f.open("c.txt", b"one\r\ntwo\r\nthree\r\n");
    assert_eq!(info.line_ending, "\r\n");
    assert_eq!(f.ws.text(info.id, 0, 2).unwrap(), ["one", "two"]);
    // Inserting a newline written as LF becomes CRLF.
    f.ws.edit(info.id, 0, vec![ins(1, 3, "\nmore")], Origin::User)
        .unwrap();
    f.ws.save(info.id, false).unwrap();
    assert_eq!(
        fs::read(f.root.path().join("c.txt")).unwrap(),
        b"one\r\ntwo\r\nmore\r\nthree\r\n"
    );
}

#[test]
fn save_is_atomic() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = fixture();
    let id = f.open("a.txt", b"old").id;
    f.ws.edit(id, 0, vec![ins(0, 0, "new")], Origin::User)
        .unwrap();
    f.ws.save(id, false).unwrap();
    assert_eq!(fs::read(f.root.path().join("a.txt")).unwrap(), b"newold");
    let leftovers: Vec<_> = fs::read_dir(f.root.path()).unwrap().collect();
    assert_eq!(leftovers.len(), 1);

    f.ws.edit(id, 1, vec![ins(0, 0, "X")], Origin::User)
        .unwrap();
    fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let r = f.ws.save(id, false);
    fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(r, Err(Error::Io(_))), "{r:?}");
    assert_eq!(fs::read(f.root.path().join("a.txt")).unwrap(), b"newold");
    assert!(f.ws.info(id).unwrap().dirty);
}

#[test]
fn save_detects_disk_change() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one").id;
    f.ws.edit(id, 0, vec![ins(0, 0, "A")], Origin::User)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    f.write("a.txt", b"changed on disk");
    assert_eq!(f.ws.save(id, false), Err(Error::DiskChanged));
    assert_eq!(
        fs::read(f.root.path().join("a.txt")).unwrap(),
        b"changed on disk"
    );
    f.ws.save(id, true).unwrap();
    assert_eq!(fs::read(f.root.path().join("a.txt")).unwrap(), b"Aone");
    assert!(!f.ws.info(id).unwrap().dirty);
    // A normal save after a forced one works again.
    f.ws.edit(id, 1, vec![ins(0, 0, "B")], Origin::User)
        .unwrap();
    f.ws.save(id, false).unwrap();
}

#[test]
fn paths_are_confined() {
    let mut f = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(outside.path(), f.root.path().join("link")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.txt"),
        f.root.path().join("file-link"),
    )
    .unwrap();
    std::os::unix::fs::symlink("/nonexistent/target", f.root.path().join("dangling")).unwrap();
    fs::write(f.root.path().join("ok.txt"), "x").unwrap();
    for rel in [
        "../x",
        "a/../../x",
        "/etc/hosts",
        "link/secret.txt",
        "file-link",
        "dangling",
        "link",
        "",
    ] {
        assert!(
            matches!(
                f.ws.open_file(rel),
                Err(Error::Invalid(_) | Error::Refused { .. })
            ),
            "{rel}"
        );
    }
    assert!(matches!(
        f.ws.resolve("link/new.txt"),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    // Inside the root is fine, including not-yet-existing files and ./ prefixes.
    assert!(f.ws.open_file("./ok.txt").is_ok());
    let r = f.ws.resolve("sub/new.txt").unwrap();
    assert!(r.ends_with("sub/new.txt"));
    assert!(r.starts_with(f.root.path().canonicalize().unwrap()));
}

#[test]
fn long_non_ascii_first_line_opens() {
    let mut f = fixture();
    // 255 ASCII bytes, then "é" at bytes 255..257: byte 256 is inside it.
    let mut line = "a".repeat(255);
    line.push('é');
    line.push_str(&"b".repeat(40));
    assert!(!line.is_char_boundary(256));
    let info = f.open("script", format!("{line}\nsecond\n").as_bytes());
    assert_eq!(info.kind, FileKind::Text);
    assert_eq!(f.ws.text(info.id, 0, 1).unwrap(), [line]);
}

#[test]
fn files_over_64_mib_are_refused() {
    let mut f = fixture();
    let big = fs::File::create(f.root.path().join("big.txt")).unwrap();
    big.set_len((64 << 20) + 1).unwrap();
    drop(big);
    assert!(matches!(f.ws.open_file("big.txt"), Err(Error::Limit(_))));
}

#[test]
fn buffer_limit() {
    let mut f = fixture();
    for i in 0..MAX_OPEN_BUFFERS {
        f.open(&format!("f{i}.txt"), b"x");
    }
    f.write("extra.txt", b"x");
    assert!(matches!(f.ws.open_file("extra.txt"), Err(Error::Limit(_))));
    // Reopening an open file is not a new buffer; closing frees a slot.
    let first = f.ws.open_file("f0.txt").unwrap();
    f.ws.close_file(first.id).unwrap();
    assert!(f.ws.open_file("extra.txt").is_ok());
    assert!(matches!(
        f.ws.info(first.id),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

#[test]
fn open_validates_trash() {
    let root = tempfile::tempdir().unwrap();
    let ok = tempfile::tempdir().unwrap();
    let r = root.path().to_path_buf();
    assert!(Workspace::open(r.clone(), ok.path().to_path_buf()).is_ok());
    assert!(matches!(
        Workspace::open(r.clone(), Path::new("relative").to_path_buf()),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert!(matches!(
        Workspace::open(r.clone(), r.join("missing")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    fs::create_dir(r.join("trash")).unwrap();
    assert!(matches!(
        Workspace::open(r.clone(), r.join("trash")),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert!(matches!(
        Workspace::open(r.join("nope"), ok.path().to_path_buf()),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
}

#[test]
fn stale_undo_and_redo_are_rejected() {
    let mut f = fixture();
    let id = f.open("a.txt", b"x").id;
    let r =
        f.ws.edit(id, 0, vec![ins(0, 0, "A")], Origin::Senko)
            .unwrap();
    let stale = Error::Stale {
        expected: 0,
        actual: 1,
    };
    assert_eq!(f.ws.undo(id, 0), Err(stale.clone()));
    assert_eq!(f.ws.redo(id, 0), Err(stale));
    assert_eq!(f.all(id), "Ax");
    let r = f.ws.undo(id, r).unwrap();
    assert_eq!(
        f.ws.redo(id, 1),
        Err(Error::Stale {
            expected: 1,
            actual: 2
        })
    );
    f.ws.redo(id, r).unwrap();
}

#[test]
fn senko_batch_breaks_user_typing_group() {
    let mut f = fixture();
    let id = f.open("a.txt", b"").id;
    let mut rev = 0;
    for (i, c) in ["a", "b"].iter().enumerate() {
        rev =
            f.ws.edit(id, rev, vec![ins(0, i as u32, c)], Origin::User)
                .unwrap();
    }
    rev =
        f.ws.edit(id, rev, vec![ins(0, 2, "S")], Origin::Senko)
            .unwrap();
    rev =
        f.ws.edit(id, rev, vec![ins(0, 3, "c")], Origin::User)
            .unwrap();
    assert_eq!(f.all(id), "abSc");
    rev = f.ws.undo(id, rev).unwrap();
    assert_eq!(f.all(id), "abS");
    rev = f.ws.undo(id, rev).unwrap();
    assert_eq!(f.all(id), "ab");
    f.ws.undo(id, rev).unwrap();
    assert_eq!(f.all(id), "");
}

#[test]
fn save_refuses_a_folder_swapped_for_an_outside_symlink() {
    let mut f = fixture();
    fs::create_dir(f.root.path().join("sub")).unwrap();
    let id = f.open("sub/a.txt", b"one").id;
    f.ws.edit(id, 0, vec![ins(0, 0, "X")], Origin::User)
        .unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("a.txt"), "outside").unwrap();
    fs::remove_dir_all(f.root.path().join("sub")).unwrap();
    std::os::unix::fs::symlink(outside.path(), f.root.path().join("sub")).unwrap();
    assert!(matches!(
        f.ws.save(id, true),
        Err(Error::Invalid(_) | Error::Refused { .. })
    ));
    assert_eq!(fs::read(outside.path().join("a.txt")).unwrap(), b"outside");
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
}

#[test]
fn panic_poisons_only_that_buffer() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one").id;
    let other = f.open("b.txt", b"two").id;
    assert_eq!(f.ws.__panic_in_buffer(id), Err(Error::Panic));
    let poisoned = Error::refused(Code::NeedsReopen, "buffer needs reopening");
    assert_eq!(
        f.ws.edit(id, 0, vec![ins(0, 0, "x")], Origin::User),
        Err(poisoned.clone())
    );
    assert_eq!(f.ws.undo(id, 0), Err(poisoned.clone()));
    assert_eq!(f.ws.redo(id, 0), Err(poisoned.clone()));
    assert_eq!(f.ws.save(id, true), Err(poisoned));
    f.ws.edit(other, 0, vec![ins(0, 0, "x")], Origin::User)
        .unwrap();
    f.ws.close_file(id).unwrap();
    let again = f.ws.open_file("a.txt").unwrap();
    f.ws.edit(again.id, 0, vec![ins(0, 0, "x")], Origin::User)
        .unwrap();
}

#[test]
fn info_reports_language() {
    let mut f = fixture();
    let swift = f.open("Foo.swift", b"let x = 1\n");
    assert_eq!(swift.language, Language::Swift);
    assert_eq!(swift.language.name(), "swift");
    let readme = f.open("README", b"hello\n");
    assert_eq!(readme.language.name(), "plain");
    assert_eq!(f.ws.info(swift.id).unwrap().language.name(), "swift");
    let script = f.open("run", b"#!/bin/sh\necho hi\n");
    assert_eq!(script.language.name(), "bash");
    // Every language has its own lowercase name.
    let names: std::collections::HashSet<&str> = Language::ALL.iter().map(|l| l.name()).collect();
    assert_eq!(names.len(), Language::ALL.len());
    assert!(
        names
            .iter()
            .all(|n| n.chars().all(|c| c.is_ascii_lowercase()))
    );
}

fn del(line: u32, from: u32, to: u32) -> TextEdit {
    TextEdit {
        start: p(line, from),
        end: p(line, to),
        text: String::new(),
    }
}

/// Types `edits` one batch at a time through `edit`, as `SE_EDIT` does.
fn user_edits(f: &mut Fixture, id: u64, batches: Vec<Vec<TextEdit>>) {
    for batch in batches {
        let rev = f.ws.info(id).unwrap().revision;
        f.ws.edit(id, rev, batch, Origin::User).unwrap();
    }
}

fn undo_once(f: &mut Fixture, id: u64) {
    let rev = f.ws.info(id).unwrap().revision;
    f.ws.undo(id, rev).unwrap();
}

#[test]
fn edit_typing_splits_at_a_moved_caret_and_a_word() {
    let mut f = fixture();
    let id = f.open("a.txt", b"").id;
    user_edits(&mut f, id, vec![vec![ins(0, 0, "a")], vec![ins(0, 1, "b")]]);
    // The caret moved back to the start: a new step.
    user_edits(&mut f, id, vec![vec![ins(0, 0, "c")]]);
    assert_eq!(f.all(id), "cab");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "ab");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "");

    let id = f.open("b.txt", b"").id;
    user_edits(
        &mut f,
        id,
        vec![
            vec![ins(0, 0, "a")],
            vec![ins(0, 1, " ")],
            vec![ins(0, 2, "b")],
        ],
    );
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "a ");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "");
}

#[test]
fn edit_deletes_group_by_grapheme_and_direction() {
    let mut f = fixture();
    // Forward deletes at one caret are one step.
    let id = f.open("a.txt", "a😀cd".as_bytes()).id;
    user_edits(
        &mut f,
        id,
        vec![vec![del(0, 0, 1)], vec![del(0, 0, 2)], vec![del(0, 0, 1)]],
    );
    assert_eq!(f.all(id), "d");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "a😀cd");
    // Backspaces too.
    let id = f.open("b.txt", b"abcd").id;
    user_edits(
        &mut f,
        id,
        vec![vec![del(0, 3, 4)], vec![del(0, 2, 3)], vec![del(0, 1, 2)]],
    );
    assert_eq!(f.all(id), "a");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "abcd");
    // A cut (ranged delete) then a backspace: two steps.
    let id = f.open("c.txt", b"abcd").id;
    user_edits(&mut f, id, vec![vec![del(0, 1, 3)], vec![del(0, 0, 1)]]);
    assert_eq!(f.all(id), "d");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "ad");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "abcd");
}

#[test]
fn edit_multi_character_insert_is_its_own_step() {
    let mut f = fixture();
    let id = f.open("a.txt", b"").id;
    user_edits(
        &mut f,
        id,
        vec![
            vec![ins(0, 0, "a")],
            vec![ins(0, 1, "bc")],
            vec![ins(0, 3, "d")],
        ],
    );
    assert_eq!(f.all(id), "abcd");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "abc");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "a");
    undo_once(&mut f, id);
    assert_eq!(f.all(id), "");
}

#[test]
fn edit_cannot_make_a_line_longer_than_the_limit() {
    let mut f = fixture();
    let id = f.open("a.txt", b"ab\ncd").id;
    let long = "x".repeat(MAX_LINE_BYTES - 1);
    // Exactly at the limit is fine: "a" + long + "b" is MAX_LINE_BYTES + 1, so one less.
    let r = f.ws.edit(id, 0, vec![ins(0, 1, &long[1..])], Origin::Senko);
    assert!(r.is_ok());
    let rev = r.unwrap();
    for (edit, why) in [
        (vec![ins(0, 0, "y")], "one more byte"),
        (
            vec![ins(1, 0, &long), ins(1, 1, "zz")],
            "two edits on one line",
        ),
        (
            vec![TextEdit {
                start: p(0, MAX_LINE_BYTES as u32),
                end: p(1, 0),
                text: String::new(),
            }],
            "joining lines",
        ),
    ] {
        let r = f.ws.edit(id, rev, edit, Origin::User);
        assert!(matches!(r, Err(Error::Limit(_))), "{why}: {r:?}");
    }
    let r =
        f.ws.edit(id, rev, vec![ins(1, 0, &format!("{long}\n"))], Origin::User);
    assert!(r.is_ok(), "a long line ended by a newline fits");
    assert_eq!(f.ws.info(id).unwrap().revision, rev + 1);
}

/// A renamed file takes the language of its new name, and its highlighting follows.
#[test]
fn rename_takes_the_new_language() {
    let mut f = fixture();
    let id = f.open("notes.txt", b"fn main() {}\n").id;
    assert_eq!(f.ws.info(id).unwrap().language, Language::Plain);
    assert!(f.ws.styled_lines(id, 0, 1).unwrap()[0].1.is_empty());
    f.ws.rename("notes.txt", "main.rs").unwrap();
    assert_eq!(f.ws.info(id).unwrap().language, Language::Rust);
    assert!(!f.ws.styled_lines(id, 0, 1).unwrap()[0].1.is_empty());
}

/// Save writes through a temporary file next to the target. Ones a crash left behind (over an
/// hour old) are removed when the file is next opened; a recent one (a save running elsewhere)
/// is left alone, and a save leaves nothing behind.
#[test]
fn open_sweeps_old_save_temporaries() {
    let mut f = fixture();
    let dir = f.root.path().to_path_buf();
    let (old, recent) = (
        dir.join(".a.txt.senko-save-1"),
        dir.join(".a.txt.senko-save-2-0"),
    );
    let other = dir.join(".b.txt.senko-save-1");
    for p in [&old, &recent, &other] {
        fs::write(p, "x").unwrap();
    }
    let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    for p in [&old, &other] {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();
    }
    let id = f.open("a.txt", b"one").id;
    assert!(!old.exists());
    assert!(recent.exists());
    assert!(other.exists(), "another file's temporaries are its own");
    f.ws.edit(id, 0, vec![ins(0, 0, "x")], Origin::User)
        .unwrap();
    f.ws.save(id, false).unwrap();
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [".a.txt.senko-save-2-0", ".b.txt.senko-save-1", "a.txt"]
    );
}

fn senko(f: &mut Fixture, id: u64, edit: TextEdit) -> u64 {
    let rev = f.ws.info(id).unwrap().revision;
    f.ws.edit(id, rev, vec![edit], Origin::Senko).unwrap()
}

/// Opening reads the file with the workspace free: the path is resolved and the file loaded
/// through the project's root, and the workspace only takes the finished buffer in. A load
/// that lost a race to another open of the same file gives that buffer, edits and all.
#[test]
fn open_loads_outside_the_workspace_and_adopts() {
    let mut f = fixture();
    f.write("a.txt", b"one\n");
    f.write("b.txt", b"two\n");
    let files = f.ws.project_search();
    let path = files.resolve("a.txt").unwrap();
    assert_eq!(f.ws.opened(&path).unwrap(), None);
    let loaded = files.load_file(path.clone()).unwrap();
    // The workspace is used while the file is read.
    let b = f.ws.open_file("b.txt").unwrap();
    senko(&mut f, b.id, ins(0, 0, "x"));
    let a = f.ws.adopt(loaded).unwrap();
    assert_eq!((a.path.as_str(), a.revision, a.dirty), ("a.txt", 0, false));
    assert_eq!(f.all(a.id), "one\n");
    assert_eq!(f.ws.opened(&path).unwrap().unwrap().id, a.id);
    let again = files.load_file(path.clone()).unwrap();
    senko(&mut f, a.id, ins(0, 3, "!"));
    let same = f.ws.adopt(again).unwrap();
    assert_eq!((same.id, same.revision, same.dirty), (a.id, 1, true));
    assert_eq!(f.all(a.id), "one!\n");
    assert_eq!(f.ws.open_file("a.txt").unwrap().id, a.id);
    // Outside the project there is nothing to load.
    assert_eq!(files.resolve("../x").unwrap_err().code(), Code::Escapes);
    // At the limit, neither step takes another file.
    for i in 0..MAX_OPEN_BUFFERS - 2 {
        f.open(&format!("f{i}.txt"), b"x");
    }
    f.write("late.txt", b"late\n");
    let late = files.resolve("late.txt").unwrap();
    let loaded = files.load_file(late.clone()).unwrap();
    assert!(matches!(f.ws.opened(&late), Err(Error::Limit(_))));
    assert!(matches!(f.ws.adopt(loaded), Err(Error::Limit(_))));
    assert_eq!(f.ws.opened(&path).unwrap().unwrap().id, a.id);
}

/// A save in three steps: the text and revision are taken, the file is written with the
/// workspace free, and the result is committed. An edit made during the write is kept, the
/// buffer stays unsaved at the newer revision, and "unsaved" then means "differs from what
/// was written", whatever the undo history says.
#[test]
fn save_commits_the_revision_it_wrote_and_never_a_newer_one() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one\n").id;
    assert_eq!(senko(&mut f, id, ins(0, 3, "!")), 1);
    let ticket = f.ws.save_begin(id, false).unwrap();
    assert_eq!(senko(&mut f, id, ins(0, 4, "?")), 2);
    let written = ticket.write().unwrap();
    assert_eq!(fs::read(f.root.path().join("a.txt")).unwrap(), b"one!\n");
    let saved = f.ws.save_end(ticket, written).unwrap();
    assert_eq!(
        saved,
        Saved {
            saved_revision: 1,
            revision: 2,
            dirty: true
        }
    );
    assert!(f.ws.info(id).unwrap().dirty);
    assert_eq!(f.all(id), "one!?\n");
    // Back at the text that was written: saved. Further back, at the text of the save
    // before that (what the undo history calls pristine): not what is on disk, so unsaved.
    f.ws.undo(id, 2).unwrap();
    assert_eq!(f.all(id), "one!\n");
    assert!(!f.ws.info(id).unwrap().dirty);
    f.ws.undo(id, 3).unwrap();
    assert_eq!(f.all(id), "one\n");
    assert!(f.ws.info(id).unwrap().dirty);
    f.ws.redo(id, 4).unwrap();
    f.ws.redo(id, 5).unwrap();
    assert_eq!(f.all(id), "one!?\n");
    assert!(f.ws.info(id).unwrap().dirty);
    // The engine's own write is not a change on disk, and a save of the current revision
    // marks it saved.
    f.ws.save(id, false).unwrap();
    assert_eq!(fs::read(f.root.path().join("a.txt")).unwrap(), b"one!?\n");
    assert!(!f.ws.info(id).unwrap().dirty);
    f.ws.undo(id, 6).unwrap();
    assert!(f.ws.info(id).unwrap().dirty);
    f.ws.redo(id, 7).unwrap();
    assert!(!f.ws.info(id).unwrap().dirty);
}

/// A save with no edit in between marks its revision saved; one that finds the file changed
/// on disk writes nothing and leaves the buffer as it was.
#[test]
fn save_steps_without_a_race_and_with_a_disk_change() {
    let mut f = fixture();
    let id = f.open("a.txt", b"one\n").id;
    senko(&mut f, id, ins(0, 3, "!"));
    let ticket = f.ws.save_begin(id, false).unwrap();
    let written = ticket.write().unwrap();
    let saved = f.ws.save_end(ticket, written).unwrap();
    assert_eq!(
        saved,
        Saved {
            saved_revision: 1,
            revision: 1,
            dirty: false
        }
    );
    senko(&mut f, id, ins(0, 4, "?"));
    f.write("a.txt", b"changed elsewhere, and longer\n");
    let ticket = f.ws.save_begin(id, false).unwrap();
    assert_eq!(ticket.write().unwrap_err(), Error::DiskChanged);
    drop(ticket);
    assert!(f.ws.info(id).unwrap().dirty);
    assert_eq!(
        fs::read(f.root.path().join("a.txt")).unwrap(),
        b"changed elsewhere, and longer\n"
    );
    let ticket = f.ws.save_begin(id, true).unwrap();
    let written = ticket.write().unwrap();
    assert!(!f.ws.save_end(ticket, written).unwrap().dirty);
    assert_eq!(fs::read(f.root.path().join("a.txt")).unwrap(), b"one!?\n");
}

/// While a file is being written it cannot be renamed, deleted or saved a second time (the
/// write would land on the old path, or two writes would finish in an unknown order); other
/// files are not affected, and a save that is dropped frees the file again. A buffer closed
/// during its save is simply written.
#[test]
fn a_save_under_way_holds_its_file_in_place() {
    let mut f = fixture();
    fs::create_dir(f.root.path().join("dir")).unwrap();
    let id = f.open("dir/a.txt", b"one\n").id;
    let other = f.open("b.txt", b"two\n").id;
    senko(&mut f, id, ins(0, 0, "x"));
    let ticket = f.ws.save_begin(id, false).unwrap();
    let busy = |r: Result<(), Error>| assert_eq!(r.unwrap_err().code(), Code::Busy);
    busy(f.ws.rename("dir/a.txt", "dir/c.txt"));
    busy(f.ws.rename("dir", "moved"));
    busy(f.ws.delete("dir/a.txt"));
    busy(f.ws.delete("dir"));
    busy(f.ws.save_begin(id, false).map(drop));
    busy(f.ws.save(id, false));
    f.ws.rename("b.txt", "b2.txt").unwrap();
    f.ws.save(other, false).unwrap();
    assert_eq!(f.all(id), "xone\n");
    drop(ticket);
    f.ws.rename("dir/a.txt", "dir/c.txt").unwrap();
    assert!(f.ws.info(id).unwrap().dirty);
    let ticket = f.ws.save_begin(id, false).unwrap();
    f.ws.close_file(id).unwrap();
    let written = ticket.write().unwrap();
    let saved = f.ws.save_end(ticket, written).unwrap();
    assert_eq!((saved.saved_revision, saved.dirty), (1, false));
    assert_eq!(
        fs::read(f.root.path().join("dir/c.txt")).unwrap(),
        b"xone\n"
    );
}

/// In-file find runs on a copy of one revision's text, with the workspace free; edits made
/// meanwhile are not in its answer, and the answer says which revision it is for.
#[test]
fn find_runs_on_a_snapshot_of_one_revision() {
    let mut f = fixture();
    let id = f.open("a.txt", b"needle one\r\nan\xC3\xA9 needle\r\n").id;
    let query = Query {
        pattern: "needle".into(),
        ..Query::default()
    };
    let snapshot = f.ws.snapshot(id).unwrap();
    senko(&mut f, id, ins(0, 0, "needle zero\n"));
    assert_eq!(snapshot.revision(), 0);
    let (found, more) = snapshot.find(&query).unwrap();
    assert_eq!(found, [(p(0, 0), p(0, 6)), (p(1, 4), p(1, 10))]);
    assert!(!more);
    let (found, _) = snapshot.find_replacing(&query, "pin").unwrap();
    assert_eq!(found[1], (p(1, 4), p(1, 10), Some("pin".to_string())));
    assert_eq!(f.ws.find(id, &query).unwrap().0.len(), 3);
    assert_eq!(f.ws.snapshot(id).unwrap().revision(), 1);
    let bin = f.open("b.bin", &[0u8, 1, 2]).id;
    assert_eq!(f.ws.snapshot(bin).unwrap_err().code(), Code::Binary);
    assert_eq!(f.ws.snapshot(999).unwrap_err().code(), Code::NoBuffer);
}

/// A copy of a buffer's text goes to a path the host names, outside every open project:
/// UTF-8 whatever the file's encoding, atomically, and the buffer is left as it was (still
/// unsaved, same revision, same file).
#[test]
fn a_copy_is_written_outside_the_project_and_changes_nothing() {
    let mut f = fixture();
    let out = tempfile::tempdir().unwrap();
    let out_dir = out.path().canonicalize().unwrap();
    // UTF-16 with CRLF: the copy is UTF-8 without a mark, line endings kept.
    let mut utf16 = vec![0xFF, 0xFE];
    for u in "h\u{e9}llo\r\nw\u{f6}rld\r\n".encode_utf16() {
        utf16.extend_from_slice(&u.to_le_bytes());
    }
    let id = f.open("a.txt", &utf16).id;
    senko(&mut f, id, ins(0, 5, "!"));
    let before = f.ws.info(id).unwrap();
    assert!(before.dirty);
    let roots = [f.root.path().canonicalize().unwrap()];
    let dest = out_dir.join("recovery").join("a.txt.copy");
    fs::create_dir(out_dir.join("recovery")).unwrap();
    fs::write(&dest, "an older copy").unwrap();
    let snapshot = f.ws.snapshot(id).unwrap();
    // Taken before this edit: the copy is of the revision it was taken at.
    senko(&mut f, id, ins(1, 0, "later "));
    snapshot
        .write_copy(&dest, &out_dir.join("recovery"), &roots)
        .unwrap();
    assert_eq!(snapshot.revision(), 1);
    assert_eq!(
        fs::read(&dest).unwrap(),
        "h\u{e9}llo!\r\nw\u{f6}rld\r\n".as_bytes()
    );
    let names: Vec<_> = fs::read_dir(out_dir.join("recovery"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["a.txt.copy"], "a temporary file was left");
    let after = f.ws.info(id).unwrap();
    assert_eq!(
        (after.revision, after.dirty, after.path.as_str()),
        (2, true, "a.txt")
    );
    assert_eq!(fs::read(f.root.path().join("a.txt")).unwrap(), utf16);
    f.ws.save(id, false).unwrap();
    assert!(
        fs::read(f.root.path().join("a.txt"))
            .unwrap()
            .starts_with(&[0xFF, 0xFE])
    );
    assert_eq!(
        fs::read(&dest).unwrap(),
        "h\u{e9}llo!\r\nw\u{f6}rld\r\n".as_bytes()
    );
}

/// The copy's destination must be a file directly in the recovery folder, which must not be
/// inside an open project, however the path is spelled.
#[test]
fn a_copy_is_refused_outside_the_recovery_folder() {
    let mut f = fixture();
    let out = tempfile::tempdir().unwrap();
    let out_dir = out.path().canonicalize().unwrap();
    let recovery = out_dir.join("recovery");
    fs::create_dir(&recovery).unwrap();
    fs::create_dir(recovery.join("deeper")).unwrap();
    fs::create_dir(out_dir.join("elsewhere")).unwrap();
    let root = f.root.path().canonicalize().unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    let id = f.open("a.txt", b"one\n").id;
    let snapshot = f.ws.snapshot(id).unwrap();
    let roots = [root.clone()];
    let code = |dest: &Path| {
        snapshot
            .write_copy(dest, &recovery, &roots)
            .unwrap_err()
            .code()
    };
    // Anywhere but directly in the recovery folder: the project, other app folders, a
    // folder below the recovery folder, the recovery folder itself.
    for dest in [
        root.join("copy.txt"),
        root.join("sub/copy.txt"),
        out_dir.join("elsewhere/copy.txt"),
        out_dir.join("copy.txt"),
        recovery.join("deeper/copy.txt"),
        recovery.join("../elsewhere/copy.txt"),
        recovery.clone(),
    ] {
        assert_eq!(code(&dest), Code::Escapes, "{dest:?}");
        assert!(!dest.is_file(), "{dest:?} was written");
    }
    assert_eq!(code(Path::new("relative/copy.txt")), Code::BadPath);
    assert_eq!(code(Path::new("/")), Code::BadPath);
    assert_eq!(code(&recovery.join("..")), Code::BadPath);
    assert!(matches!(
        snapshot.write_copy(&out_dir.join("missing/copy.txt"), &recovery, &roots),
        Err(Error::Io(_))
    ));
    assert!(matches!(
        snapshot.write_copy(
            &out_dir.join("gone/copy.txt"),
            &out_dir.join("gone"),
            &roots
        ),
        Err(Error::Io(_))
    ));
    // The same folder by another spelling is fine.
    snapshot
        .write_copy(&recovery.join("deeper/../ok.txt"), &recovery, &roots)
        .unwrap();
    assert_eq!(fs::read(recovery.join("ok.txt")).unwrap(), b"one\n");
    #[cfg(unix)]
    {
        // A link to the recovery folder is the recovery folder; a link out of it is not.
        std::os::unix::fs::symlink(&recovery, out_dir.join("alias")).unwrap();
        snapshot
            .write_copy(&out_dir.join("alias/via.txt"), &recovery, &roots)
            .unwrap();
        assert!(recovery.join("via.txt").is_file());
        std::os::unix::fs::symlink(root.join("sub"), recovery.join("out")).unwrap();
        assert_eq!(code(&recovery.join("out/copy.txt")), Code::Escapes);
        // A link at the destination itself is replaced, not written through.
        std::os::unix::fs::symlink(root.join("a.txt"), recovery.join("to-a")).unwrap();
        snapshot
            .write_copy(&recovery.join("to-a"), &recovery, &roots)
            .unwrap();
        assert!(
            !recovery
                .join("to-a")
                .symlink_metadata()
                .unwrap()
                .is_symlink()
        );
    }
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"one\n");
    // A recovery folder inside an open project is no recovery folder.
    let inside = root.join("sub");
    assert_eq!(
        snapshot
            .write_copy(&inside.join("copy.txt"), &inside, &roots)
            .unwrap_err()
            .code(),
        Code::Escapes
    );
    assert!(!inside.join("copy.txt").exists());
}

fn all_lines(f: &Fixture, id: u64) -> Vec<String> {
    let n = f.ws.info(id).unwrap().line_count;
    f.ws.text(id, 0, n).unwrap()
}

/// What `changed` promises: the lines before it and after it kept their text.
fn assert_change(old: &[String], new: &[String], change: LineChange) {
    let (first, removed, inserted) = (
        change.first as usize,
        change.removed as usize,
        change.inserted as usize,
    );
    assert_eq!(old.len() - removed + inserted, new.len(), "{change:?}");
    assert_eq!(old[..first], new[..first], "{change:?}");
    assert_eq!(
        old[first + removed..],
        new[first + inserted..],
        "{change:?}"
    );
}

fn caret(line: u32, col: u32) -> Sel {
    Sel {
        anchor: p(line, col),
        head: p(line, col),
    }
}

/// Edits, undo and redo report what a command reports: the new revision, where the carets
/// are, and which lines changed, so a caller redraws those lines and need not guess.
#[test]
fn edit_undo_and_redo_report_changed_lines_and_carets() {
    let mut f = fixture();
    let id = f.open("a.txt", b"zero\none\ntwo\nthree\nfour\n").id;
    let old = all_lines(&f, id);
    let edits = vec![
        ins(1, 3, "!\nmore"),
        TextEdit {
            start: p(2, 0),
            end: p(3, 2),
            text: "X".into(),
        },
    ];
    let done = f.ws.edit_reporting(id, 0, edits, Origin::Senko).unwrap();
    let new = all_lines(&f, id);
    assert_eq!(new, ["zero", "one!", "more", "Xree", "four", ""]);
    assert_eq!(done.revision, 1);
    assert_eq!(done.selections, [caret(2, 4), caret(3, 1)]);
    let change = done.changed.unwrap();
    assert_eq!(
        change,
        LineChange {
            first: 1,
            removed: 3,
            inserted: 3
        }
    );
    assert_change(&old, &new, change);
    // Undo: back to the old lines, the caret at the end of what came back.
    let undone = f.ws.undo_reporting(id, 1).unwrap();
    assert_eq!(undone.revision, 2);
    assert_eq!(all_lines(&f, id), old);
    assert_change(&new, &old, undone.changed.unwrap());
    assert_eq!(undone.selections, [caret(3, 2)]);
    let redone = f.ws.redo_reporting(id, 2).unwrap();
    assert_eq!(redone.revision, 3);
    assert_eq!(all_lines(&f, id), new);
    assert_change(&old, &new, redone.changed.unwrap());
    assert_eq!(redone.selections, [caret(3, 1)]);
    // A change inside one line touches one line.
    let typed =
        f.ws.edit_reporting(id, 3, vec![ins(4, 4, "!")], Origin::User)
            .unwrap();
    assert_eq!(
        typed.changed,
        Some(LineChange {
            first: 4,
            removed: 1,
            inserted: 1
        })
    );
    assert_eq!(typed.selections, [caret(4, 5)]);
    // Failures are as before, and report nothing.
    assert!(matches!(
        f.ws.edit_reporting(id, 3, vec![ins(0, 0, "x")], Origin::User),
        Err(Error::Stale { .. })
    ));
    let rev = f.ws.info(id).unwrap().revision;
    assert!(f.ws.redo_reporting(id, rev).is_err());
}

/// `replace_all` reports the changed lines of each open file it edited.
#[test]
fn replace_all_reports_changed_lines_of_open_files() {
    let mut f = fixture();
    let id = f
        .open("a.txt", b"keep\nneedle one\nkeep\nneedle two\nkeep\n")
        .id;
    f.write("closed.txt", b"needle\n");
    let old = all_lines(&f, id);
    let query = Query {
        pattern: "needle".into(),
        ..Query::default()
    };
    let files = ["a.txt".to_string(), "closed.txt".to_string()];
    let replaced = f.ws.replace_all_reporting(&query, "pin", &files).unwrap();
    assert_eq!(replaced.len(), 2);
    assert_eq!(
        (replaced[0].path.as_str(), replaced[0].revision),
        ("a.txt", 1)
    );
    let change = replaced[0].changed.unwrap();
    assert_eq!(
        change,
        LineChange {
            first: 1,
            removed: 3,
            inserted: 3
        }
    );
    assert_change(&old, &all_lines(&f, id), change);
    assert_eq!(
        (
            replaced[1].path.as_str(),
            replaced[1].revision,
            replaced[1].changed
        ),
        ("closed.txt", 0, None)
    );
}

/// A file loaded before the engine wrote to the project is not taken in (its text or path
/// may be out of date); loaded again, it is. A file opened meanwhile is the answer anyway.
#[test]
fn a_file_loaded_before_an_engine_write_is_loaded_again() {
    let mut f = fixture();
    f.write("a.txt", b"one\n");
    let files = f.ws.project_search();
    let path = files.resolve("a.txt").unwrap();
    let generation = f.ws.scan_generation();
    let loaded = files.load_file(path.clone()).unwrap();
    f.ws.rename("a.txt", "b.txt").unwrap();
    assert_eq!(f.ws.adopt_at(generation, loaded).unwrap(), None);
    assert_eq!(f.ws.opened(&path).unwrap(), None);
    let path = files.resolve("b.txt").unwrap();
    let generation = f.ws.scan_generation();
    let loaded = files.load_file(path.clone()).unwrap();
    let b = f.ws.adopt_at(generation, loaded).unwrap().unwrap();
    assert_eq!(b.path, "b.txt");
    let again = files.load_file(path).unwrap();
    f.ws.create("c.txt", false).unwrap();
    assert_eq!(f.ws.adopt_at(generation, again).unwrap().unwrap().id, b.id);
}
