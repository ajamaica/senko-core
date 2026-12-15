use senko_code_engine::workspace::*;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

struct Fixture {
    root: tempfile::TempDir,
    trash: tempfile::TempDir,
    ws: Workspace,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let trash = tempfile::tempdir().unwrap();
    let ws = Workspace::open(root.path().to_path_buf(), trash.path().to_path_buf()).unwrap();
    Fixture { root, trash, ws }
}

impl Fixture {
    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }
    fn write(&self, rel: &str, bytes: &[u8]) {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }
    fn search(&self, query: &Query) -> (Vec<Match>, bool) {
        self.ws.search(query, &AtomicBool::new(false)).unwrap()
    }
    fn all(&self, id: u64) -> String {
        let n = self.ws.info(id).unwrap().line_count;
        self.ws.text(id, 0, n).unwrap().join("\n")
    }
}

fn q(pattern: &str) -> Query {
    Query {
        pattern: pattern.into(),
        regex: false,
        case_sensitive: true,
        whole_word: false,
        include: vec![],
        exclude: vec![],
    }
}

fn paths(matches: &[Match]) -> BTreeSet<String> {
    matches.iter().map(|m| m.path.clone()).collect()
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn is_invalid<T: std::fmt::Debug>(r: Result<T, Error>) -> bool {
    matches!(r, Err(Error::Invalid(_) | Error::Refused { .. }))
}

#[test]
fn lists_with_gitignore() {
    let f = fixture();
    f.write(".gitignore", b"build/\n*.log\n");
    f.write("build/out.o", b"x");
    f.write("src/main.rs", b"fn main() {}");
    f.write("src/trace.log", b"x");
    f.write("b10.txt", b"");
    f.write("a.txt", b"");
    f.write("B2.txt", b"");
    fs::create_dir(f.path("docs")).unwrap();

    let list = f.ws.list_dir("").unwrap();
    let names: Vec<&str> = list.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        names,
        [
            "build",
            "docs",
            "src",
            ".gitignore",
            "a.txt",
            "B2.txt",
            "b10.txt"
        ]
    );
    let build = &list[0];
    assert!(build.dir && build.ignored);
    assert!(list[1].dir && !list[1].ignored);
    assert!(list[2].dir && !list[2].ignored);
    let a = list.iter().find(|e| e.path == "a.txt").unwrap();
    assert!(!a.dir && !a.ignored);

    // Rules from the root apply inside subfolders.
    let src = f.ws.list_dir("src").unwrap();
    let got: Vec<(&str, bool)> = src.iter().map(|e| (e.path.as_str(), e.ignored)).collect();
    assert_eq!(got, [("src/main.rs", false), ("src/trace.log", true)]);

    // Everything inside an ignored folder is ignored.
    let inside = f.ws.list_dir("build").unwrap();
    assert_eq!(inside.len(), 1);
    assert!(inside[0].ignored);

    assert!(is_invalid(f.ws.list_dir("../")));
    assert!(f.ws.list_dir("missing").is_err());
}

#[cfg(unix)]
#[test]
fn tree_skips_escaping_symlinks() {
    use std::os::unix::fs::symlink;
    let mut f = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), b"needle outside").unwrap();
    symlink("/", f.path("escape")).unwrap();
    symlink(outside.path(), f.path("out")).unwrap();
    symlink(outside.path().join("secret.txt"), f.path("secret.txt")).unwrap();
    f.write("inside.txt", b"needle inside");

    let list = f.ws.list_dir("").unwrap();
    for name in ["escape", "out", "secret.txt"] {
        let e = list.iter().find(|e| e.path == name).unwrap();
        assert!(!e.dir, "{name} should be a file entry");
        assert!(is_invalid(f.ws.open_file(name)), "{name} must not open");
    }
    assert!(is_invalid(f.ws.list_dir("escape")));
    assert!(is_invalid(f.ws.list_dir("out")));

    let (found, truncated) = f.search(&q("needle"));
    assert!(!truncated);
    assert_eq!(paths(&found), BTreeSet::from(["inside.txt".to_string()]));
}

#[test]
fn rescan_reports_changes() {
    let mut f = fixture();
    f.write("keep.txt", b"keep");
    f.write("mod.txt", b"one");
    f.write("del.txt", b"gone");
    f.write("sub/inner.txt", b"x");
    // The first scan of a folder is a baseline.
    assert_eq!(f.ws.rescan(&["".into(), "sub".into()]).unwrap(), []);

    f.write("new.txt", b"new");
    f.write("mod.txt", b"one and more");
    fs::remove_file(f.path("del.txt")).unwrap();
    let got: BTreeSet<Change> =
        f.ws.rescan(&["".into(), "sub".into()])
            .unwrap()
            .into_iter()
            .collect();
    assert_eq!(
        got,
        BTreeSet::from([
            Change::Created("new.txt".into()),
            Change::Modified("mod.txt".into()),
            Change::Deleted("del.txt".into()),
        ])
    );
    assert_eq!(f.ws.rescan(&["".into(), "sub".into()]).unwrap(), []);

    // Engine writes are known changes, not external ones.
    f.ws.create("made.txt", false).unwrap();
    f.ws.create("folder", true).unwrap();
    f.ws.rename("keep.txt", "kept.txt").unwrap();
    f.ws.delete("new.txt").unwrap();
    f.ws.rename("sub/inner.txt", "sub/renamed.txt").unwrap();
    let id = f.ws.open_file("mod.txt").unwrap().id;
    let rev =
        f.ws.edit(
            id,
            0,
            vec![TextEdit {
                start: Pos { line: 0, col: 0 },
                end: Pos { line: 0, col: 0 },
                text: "longer ".into(),
            }],
            Origin::User,
        )
        .unwrap();
    assert_eq!(rev, 1);
    f.ws.save(id, false).unwrap();
    assert_eq!(f.ws.rescan(&["".into(), "sub".into()]).unwrap(), []);

    // A rescanned folder that disappeared reports its files as deleted.
    fs::remove_dir_all(f.path("sub")).unwrap();
    let got: BTreeSet<Change> =
        f.ws.rescan(&["".into(), "sub".into()])
            .unwrap()
            .into_iter()
            .collect();
    assert_eq!(
        got,
        BTreeSet::from([
            Change::Deleted("sub".into()),
            Change::Deleted("sub/renamed.txt".into()),
        ])
    );
    assert!(is_invalid(f.ws.rescan(&["../x".into()])));
}

#[test]
fn rescan_scales() {
    let mut f = fixture();
    let mut dirs = vec![String::new()];
    let mut n = 0;
    for d in 0..400 {
        let dir = format!("d{d:03}");
        fs::create_dir(f.path(&dir)).unwrap();
        let count = if d < 200 { 33 } else { 32 };
        for i in 0..count {
            fs::write(f.path(&format!("{dir}/f{i}.txt")), b"x").unwrap();
            n += 1;
        }
        dirs.push(dir);
    }
    assert_eq!(n, 13_000);

    let t = Instant::now();
    assert_eq!(f.ws.rescan(&dirs).unwrap(), []);
    let first = t.elapsed();
    let t = Instant::now();
    assert_eq!(f.ws.rescan(&dirs).unwrap(), []);
    let second = t.elapsed();
    // CI budgets are 2 s and 300 ms; locally keep well inside them.
    assert!(
        first < Duration::from_secs(1),
        "first rescan took {first:?}"
    );
    assert!(
        second < Duration::from_millis(150),
        "no-change rescan took {second:?}"
    );
}

#[test]
fn delete_goes_to_trash() {
    let mut f = fixture();
    f.write("a.txt", b"first bytes");
    f.write("dir/b.txt", b"nested bytes");
    f.ws.delete("a.txt").unwrap();
    assert!(!f.path("a.txt").exists());
    f.write("a.txt", b"second bytes");
    f.ws.delete("a.txt").unwrap();
    f.ws.delete("dir").unwrap();
    assert!(!f.path("dir").exists());

    let trashed: BTreeSet<Vec<u8>> = files_under(f.trash.path())
        .iter()
        .map(|p| fs::read(p).unwrap())
        .collect();
    assert_eq!(
        trashed,
        BTreeSet::from([
            b"first bytes".to_vec(),
            b"second bytes".to_vec(),
            b"nested bytes".to_vec(),
        ])
    );
    // Everything lands in the project's own folder inside the trash.
    let project = f.root.path().file_name().unwrap();
    for p in files_under(f.trash.path()) {
        assert!(p.starts_with(f.trash.path().join(project)), "{p:?}");
    }

    assert!(is_invalid(f.ws.delete("")));
    assert!(is_invalid(f.ws.delete(".")));
    assert!(is_invalid(f.ws.delete("../x")));
    assert!(f.ws.delete("missing.txt").is_err());
    assert!(f.root.path().exists());
}

#[test]
fn delete_closes_open_buffers() {
    let mut f = fixture();
    f.write("a.txt", b"old");
    let old = f.ws.open_file("a.txt").unwrap().id;
    f.ws.edit(
        old,
        0,
        vec![TextEdit {
            start: Pos { line: 0, col: 0 },
            end: Pos { line: 0, col: 0 },
            text: "unsaved ".into(),
        }],
        Origin::User,
    )
    .unwrap();
    f.ws.delete("a.txt").unwrap();
    assert!(is_invalid(f.ws.info(old)));
    f.ws.create("a.txt", false).unwrap();
    let new = f.ws.open_file("a.txt").unwrap();
    assert_ne!(new.id, old);
    assert_eq!(new.revision, 0);
    assert!(!new.dirty);
    assert_eq!(f.all(new.id), "");

    // A deleted folder closes every buffer under it, and only those.
    f.write("dir/x.txt", b"x");
    f.write("dir/sub/y.txt", b"y");
    f.write("dirt.txt", b"keep");
    let x = f.ws.open_file("dir/x.txt").unwrap().id;
    let y = f.ws.open_file("dir/sub/y.txt").unwrap().id;
    let keep = f.ws.open_file("dirt.txt").unwrap().id;
    f.ws.delete("dir").unwrap();
    assert!(is_invalid(f.ws.info(x)));
    assert!(is_invalid(f.ws.info(y)));
    assert_eq!(f.all(keep), "keep");
    f.write("dir/x.txt", b"fresh");
    let reopened = f.ws.open_file("dir/x.txt").unwrap();
    assert_ne!(reopened.id, x);
    assert_eq!(f.all(reopened.id), "fresh");
}

#[cfg(unix)]
#[test]
fn delete_and_rename_act_on_links_not_targets() {
    use std::os::unix::fs::symlink;
    let mut f = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("keep.txt"), b"keep").unwrap();
    symlink(outside.path(), f.path("out")).unwrap();
    f.ws.rename("out", "moved").unwrap();
    assert!(f.path("moved").symlink_metadata().is_ok());
    f.ws.delete("moved").unwrap();
    assert!(f.path("moved").symlink_metadata().is_err());
    assert_eq!(fs::read(outside.path().join("keep.txt")).unwrap(), b"keep");
    // Paths through an escaping link are refused.
    symlink(outside.path(), f.path("out2")).unwrap();
    assert!(is_invalid(f.ws.delete("out2/keep.txt")));
    assert!(is_invalid(f.ws.create("out2/new.txt", false)));
    assert!(is_invalid(f.ws.rename("out2/keep.txt", "here.txt")));
}

#[test]
fn create_and_rename() {
    let mut f = fixture();
    f.ws.create("src", true).unwrap();
    f.ws.create("src/main.rs", false).unwrap();
    assert!(f.path("src").is_dir());
    assert_eq!(fs::read(f.path("src/main.rs")).unwrap(), b"");
    assert!(is_invalid(f.ws.create("src/main.rs", false)));
    assert!(is_invalid(f.ws.create("", true)));

    f.write("src/lib.rs", b"lib");
    let id = f.ws.open_file("src/lib.rs").unwrap().id;
    f.ws.rename("src", "core").unwrap();
    assert!(!f.path("src").exists());
    assert_eq!(fs::read(f.path("core/lib.rs")).unwrap(), b"lib");
    // An open file follows the rename.
    assert_eq!(f.ws.info(id).unwrap().path, "core/lib.rs");
    assert!(is_invalid(f.ws.rename("core/lib.rs", "core/main.rs")));
    assert!(is_invalid(f.ws.rename("core", "../core")));
}

#[test]
fn search_respects_ignore() {
    let f = fixture();
    f.write(".gitignore", b"build/\n");
    f.write("build/gen.swift", b"needle");
    f.write("src/a.swift", "first\nlet 😀 needle here\n".as_bytes());
    f.write("src/b.txt", b"needle needle\n");

    let (all, truncated) = f.search(&q("needle"));
    assert!(!truncated);
    assert_eq!(
        paths(&all),
        BTreeSet::from(["src/a.swift".to_string(), "src/b.txt".to_string()])
    );
    let a = all.iter().find(|m| m.path == "src/a.swift").unwrap();
    assert_eq!((a.line, a.start, a.end), (1, 7, 13));
    assert_eq!(a.preview, "let 😀 needle here");
    let b: Vec<(u32, u32)> = all
        .iter()
        .filter(|m| m.path == "src/b.txt")
        .map(|m| (m.start, m.end))
        .collect();
    assert_eq!(b, [(0, 6), (7, 13)]);

    let mut swift = q("needle");
    swift.include = vec!["*.swift".into()];
    let (only, _) = f.search(&swift);
    assert_eq!(paths(&only), BTreeSet::from(["src/a.swift".to_string()]));

    let mut no_txt = q("needle");
    no_txt.exclude = vec!["*.txt".into()];
    let (only, _) = f.search(&no_txt);
    assert_eq!(paths(&only), BTreeSet::from(["src/a.swift".to_string()]));

    let mut ci = q("NEEDLE");
    assert!(f.search(&ci).0.is_empty());
    ci.case_sensitive = false;
    assert_eq!(f.search(&ci).0.len(), 3);

    f.write("w.txt", b"needles needle");
    let mut word = q("needle");
    word.whole_word = true;
    word.include = vec!["w.txt".into()];
    let (w, _) = f.search(&word);
    assert_eq!(w.iter().map(|m| m.start).collect::<Vec<_>>(), [8]);

    let mut re = q(r"ne+dle\s+here");
    re.regex = true;
    let (r, _) = f.search(&re);
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].start, r[0].end), (7, 18));
}

#[test]
fn search_covers_hidden_files() {
    let f = fixture();
    f.write(".gitignore", b"needle-ignored/\n.secret\n");
    f.write(".github/workflows/ci.yml", b"run: needle");
    f.write(".env.example", b"KEY=needle");
    f.write(".hidden/c.swift", b"needle");
    f.write(".secret", b"needle");
    f.write("needle-ignored/a.txt", b"needle");
    f.write(".git/config", b"needle");
    f.write(".git/refs/heads/needle", b"needle");
    f.write("src/.git", b"gitdir: needle");
    f.write("src/a.txt", b"needle");

    let (all, _) = f.search(&q("needle"));
    assert_eq!(
        paths(&all),
        BTreeSet::from([
            ".env.example".to_string(),
            ".github/workflows/ci.yml".to_string(),
            ".gitignore".to_string(),
            ".hidden/c.swift".to_string(),
            "src/a.txt".to_string(),
        ])
    );

    // The tree still shows hidden entries dimmed.
    let list = f.ws.list_dir("").unwrap();
    let github = list.iter().find(|e| e.path == ".github").unwrap();
    assert!(github.dir && github.ignored);
}

#[test]
fn search_skips_binary_and_huge() {
    let f = fixture();
    f.write("bin.dat", b"needle\0\x01\x02 needle");
    let mut huge = b"needle\n".to_vec();
    huge.resize(MAX_SEARCH_FILE_BYTES as usize + 1, b'a');
    f.write("huge.txt", &huge);
    f.write("ok.txt", b"needle");
    let (found, _) = f.search(&q("needle"));
    assert_eq!(paths(&found), BTreeSet::from(["ok.txt".to_string()]));
}

#[test]
fn search_caps_and_cancels() {
    let f = fixture();
    let lines = "needle\n".repeat(5000);
    for i in 0..4 {
        f.write(&format!("many{i}.txt"), lines.as_bytes());
    }
    let (found, truncated) = f.search(&q("needle"));
    assert_eq!(found.len(), MAX_SEARCH_MATCHES);
    assert!(truncated);

    // Cancelled before it starts: nothing, marked incomplete.
    let (found, truncated) = f.ws.search(&q("needle"), &AtomicBool::new(true)).unwrap();
    assert!(found.is_empty());
    assert!(truncated);

    let g = fixture();
    let body = format!("{}needle\n", "filler line without the word\n".repeat(200));
    for d in 0..40 {
        for i in 0..50 {
            g.write(&format!("d{d}/f{i}.txt"), body.as_bytes());
        }
    }
    let (full, truncated) = g.search(&q("needle"));
    assert_eq!(full.len(), 2000);
    assert!(!truncated);

    let cancel = AtomicBool::new(false);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (found, truncated, set_at, returned_at) = std::thread::scope(|s| {
        let cancel = &cancel;
        let setter = s.spawn(move || {
            rx.recv().unwrap();
            std::thread::sleep(Duration::from_millis(2));
            cancel.store(true, Ordering::Relaxed);
            Instant::now()
        });
        tx.send(()).unwrap();
        let (found, truncated) = g.ws.search(&q("needle"), cancel).unwrap();
        let returned_at = Instant::now();
        (found, truncated, setter.join().unwrap(), returned_at)
    });
    assert!(truncated, "cancelled search reports incomplete results");
    assert!(found.len() < 2000, "results are partial");
    let lag = returned_at.saturating_duration_since(set_at);
    assert!(
        lag < Duration::from_millis(200),
        "returned {lag:?} after cancel"
    );
}

#[test]
fn replace_uses_edits() {
    let mut f = fixture();
    f.write("open.txt", b"foo bar foo\nfoo");
    f.write("closed.txt", b"a foo\r\nfoo b\r\n");
    f.write("mail.txt", b"ann@x bob@y\n");
    f.write("none.txt", b"nothing here");
    assert_eq!(f.ws.rescan(&["".into()]).unwrap(), []);
    let id = f.ws.open_file("open.txt").unwrap().id;

    let got =
        f.ws.replace_all(
            &q("foo"),
            "qux",
            &["open.txt".into(), "closed.txt".into(), "none.txt".into()],
        )
        .unwrap();
    assert_eq!(
        got,
        [("open.txt".to_string(), 1), ("closed.txt".to_string(), 0)]
    );
    assert_eq!(f.all(id), "qux bar qux\nqux");
    assert!(f.ws.info(id).unwrap().dirty);
    assert_eq!(
        fs::read(f.path("closed.txt")).unwrap(),
        b"a qux\r\nqux b\r\n"
    );
    // The open file is not written until it is saved.
    assert_eq!(fs::read(f.path("open.txt")).unwrap(), b"foo bar foo\nfoo");

    // One undo restores the open buffer.
    let rev = f.ws.undo(id, 1).unwrap();
    assert_eq!(rev, 2);
    assert_eq!(f.all(id), "foo bar foo\nfoo");

    let mut re = q(r"(\w+)@(\w)");
    re.regex = true;
    let got =
        f.ws.replace_all(&re, "$2:$1", &["mail.txt".into()])
            .unwrap();
    assert_eq!(got, [("mail.txt".to_string(), 0)]);
    assert_eq!(fs::read(f.path("mail.txt")).unwrap(), b"x:ann y:bob\n");

    // The engine's own writes are not reported as external changes.
    assert_eq!(f.ws.rescan(&["".into()]).unwrap(), []);

    assert!(is_invalid(f.ws.replace_all(
        &q("foo"),
        "x",
        &["../x".into()]
    )));
}

#[test]
fn bad_regex_is_invalid() {
    let mut f = fixture();
    f.write("a.txt", b"(");
    let mut bad = q("(");
    bad.regex = true;
    assert!(is_invalid(f.ws.search(&bad, &AtomicBool::new(false))));
    assert!(is_invalid(f.ws.replace_all(&bad, "x", &["a.txt".into()])));
    assert!(is_invalid(f.ws.search(&q(""), &AtomicBool::new(false))));
    // As a literal the same text is fine.
    assert_eq!(f.search(&q("(")).0.len(), 1);
}

/// The trash on another file system: `rename` refuses with EXDEV, so the entry is copied (links as
/// links) and the source removed. A copy that fails leaves the source and no partial trash entry.
#[cfg(unix)]
#[test]
fn delete_falls_back_to_copy_across_file_systems() {
    use senko_code_engine::project::move_to_trash;
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().canonicalize().unwrap();
    let trash = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), b"outside").unwrap();

    let src = root.join("dir");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), b"a bytes").unwrap();
    fs::write(src.join("sub/b.txt"), b"b bytes").unwrap();
    std::os::unix::fs::symlink(outside.path(), src.join("link")).unwrap();
    let dest = trash.path().join("dir");
    // `false`: the copy, as across file systems.
    move_to_trash(&root, "dir", &dest, false).unwrap();
    assert!(src.symlink_metadata().is_err(), "the source is removed");
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"a bytes");
    assert_eq!(fs::read(dest.join("sub/b.txt")).unwrap(), b"b bytes");
    let link = dest.join("link").symlink_metadata().unwrap();
    assert!(link.file_type().is_symlink(), "a link is copied as a link");
    assert_eq!(fs::read_link(dest.join("link")).unwrap(), outside.path());
    assert!(
        outside.path().join("secret.txt").exists(),
        "the link's target is untouched"
    );

    // A single file.
    fs::write(root.join("one.txt"), b"one").unwrap();
    move_to_trash(&root, "one.txt", &trash.path().join("one.txt"), false).unwrap();
    assert!(!root.join("one.txt").exists());
    assert_eq!(fs::read(trash.path().join("one.txt")).unwrap(), b"one");

    // A destination folder that is not there: the source stays, nothing in the trash.
    fs::create_dir_all(root.join("again")).unwrap();
    fs::write(root.join("again/x.txt"), b"x").unwrap();
    let missing_parent = trash.path().join("no/such/folder/again");
    assert!(move_to_trash(&root, "again", &missing_parent, false).is_err());
    assert_eq!(fs::read(root.join("again/x.txt")).unwrap(), b"x");
    assert!(!trash.path().join("no").exists());

    // A copy that fails part-way (an unreadable file) keeps the source, leaves no half copy.
    let src2 = root.join("partial");
    fs::create_dir_all(src2.join("d")).unwrap();
    fs::write(src2.join("d/y.txt"), b"y").unwrap();
    fs::write(src2.join("z.txt"), b"z").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(src2.join("z.txt"), fs::Permissions::from_mode(0o000)).unwrap();
    let dest2 = trash.path().join("partial");
    let failed = move_to_trash(&root, "partial", &dest2, false);
    fs::set_permissions(src2.join("z.txt"), fs::Permissions::from_mode(0o644)).unwrap();
    if failed.is_err() {
        assert!(
            dest2.symlink_metadata().is_err(),
            "no half-copied entry stays in the trash"
        );
        assert_eq!(fs::read(src2.join("d/y.txt")).unwrap(), b"y");
        assert_eq!(fs::read(src2.join("z.txt")).unwrap(), b"z");
    } // as root, an unreadable file is still readable: then the move simply succeeds.
}

/// Fix round 2: the trash's fallback copy never enters a `.git` inside the tree (the source
/// stays whole, nothing half-copied), and a folder on the way swapped for a link moves nothing:
/// neither the link's target tree (outside, or `.git`) nor anything under it is copied or
/// removed.
#[cfg(unix)]
#[test]
fn trash_fallback_never_follows_a_link_or_enters_git() {
    use senko_code_engine::project::move_to_trash;
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().canonicalize().unwrap();
    let trash = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.join("vendored/.git")).unwrap();
    fs::write(root.join("vendored/.git/config"), b"[core]").unwrap();
    fs::write(root.join("vendored/a.txt"), b"a").unwrap();
    let e = move_to_trash(&root, "vendored", &trash.path().join("vendored"), false).unwrap_err();
    assert_eq!(e.code(), Code::BadPath, "{e:?}");
    assert_eq!(
        fs::read(root.join("vendored/.git/config")).unwrap(),
        b"[core]"
    );
    assert_eq!(fs::read(root.join("vendored/a.txt")).unwrap(), b"a");
    assert!(trash.path().join("vendored").symlink_metadata().is_err());

    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(outside.path().join("tree")).unwrap();
    fs::write(outside.path().join("tree/keep.txt"), b"keep").unwrap();
    fs::create_dir_all(root.join(".git/hooks/tree")).unwrap();
    fs::write(root.join(".git/hooks/tree/keep.txt"), b"hook").unwrap();
    for (n, target) in [outside.path().to_path_buf(), root.join(".git/hooks")]
        .iter()
        .enumerate()
    {
        fs::create_dir_all(root.join("sub/tree")).unwrap();
        fs::rename(root.join("sub"), root.join(format!("sub.away{n}"))).unwrap();
        std::os::unix::fs::symlink(target, root.join("sub")).unwrap();
        for try_rename in [true, false] {
            let dest = trash.path().join(format!("tree{n}{try_rename}"));
            let e = move_to_trash(&root, "sub/tree", &dest, try_rename).unwrap_err();
            assert_eq!(e.code(), Code::LinkInPath, "{n} {try_rename}: {e:?}");
            assert!(
                target.join("tree/keep.txt").exists(),
                "{n}: the target untouched"
            );
            assert!(dest.symlink_metadata().is_err());
        }
        fs::remove_file(root.join("sub")).unwrap();
    }
}

/// Fix round 2: the fallback's removal never follows a folder swapped for a link while it
/// removes: the link is removed, the tree it leads to is untouched.
#[cfg(unix)]
#[test]
fn trash_fallback_removal_never_follows_a_swapped_folder() {
    use senko_code_engine::project::move_to_trash;
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().canonicalize().unwrap();
    let trash = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("keep.txt"), b"keep").unwrap();
    fs::create_dir_all(root.join("dir/sub")).unwrap();
    fs::write(root.join("dir/sub/x.txt"), b"x").unwrap();
    let (r, o) = (root.clone(), outside.path().to_path_buf());
    let mut swapped = false;
    let mut seen = 0;
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "trash-remove" {
            seen += 1;
            // The removal's second folder is `dir/sub`: swapped for a link just before it opens.
            if seen == 2 && !swapped {
                swapped = true;
                fs::rename(r.join("dir/sub"), r.join("sub.away")).unwrap();
                std::os::unix::fs::symlink(&o, r.join("dir/sub")).unwrap();
            }
        }
    })));
    let moved = move_to_trash(&root, "dir", &trash.path().join("dir"), false);
    senko_code_engine::hooks::__set_hook(None);
    moved.unwrap();
    assert_eq!(fs::read(outside.path().join("keep.txt")).unwrap(), b"keep");
    assert!(root.join("dir").symlink_metadata().is_err());
    assert_eq!(fs::read(trash.path().join("dir/sub/x.txt")).unwrap(), b"x");
}

/// Fix round 2: delete of a file whose folder was swapped for a link — before the call
/// (into `.git`), or at the moment of the move (into `.git` or out of the project) — moves
/// nothing to the trash; the link's target is untouched.
#[test]
fn delete_never_moves_through_a_link() {
    let mut f = fixture();
    let outside = tempfile::tempdir().unwrap();
    f.write(".git/config", b"[core]\n");
    fs::write(outside.path().join("config"), b"outside\n").unwrap();
    f.write("sub/config", b"mine\n");
    swap_for_link(&f, "sub", &f.path(".git"));
    let e = f.ws.delete("sub/config").unwrap_err();
    assert_eq!(e.code(), Code::BadPath, "{e:?}");
    assert_eq!(fs::read(f.path(".git/config")).unwrap(), b"[core]\n");
    fs::remove_file(f.path("sub")).unwrap();
    fs::rename(f.path("sub.away"), f.path("sub")).unwrap();
    for target in [f.path(".git"), outside.path().to_path_buf()] {
        let (root, t) = (f.root.path().to_path_buf(), target.clone());
        senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
            if at == "delete" {
                fs::rename(root.join("sub"), root.join("sub.raced")).unwrap();
                std::os::unix::fs::symlink(&t, root.join("sub")).unwrap();
            }
        })));
        let done = f.ws.delete("sub/config");
        senko_code_engine::hooks::__set_hook(None);
        let e = done.expect_err("refused");
        assert_eq!(e.code(), Code::LinkInPath, "{e:?}");
        assert!(
            target.join("config").exists(),
            "the link's target untouched"
        );
        assert!(
            files_under(f.trash.path()).is_empty(),
            "nothing in the trash"
        );
        fs::remove_file(f.path("sub")).unwrap();
        fs::rename(f.path("sub.raced"), f.path("sub")).unwrap();
    }
    assert_eq!(fs::read(f.path("sub/config")).unwrap(), b"mine\n");
}

/// Fix round 2: opening a file, and replace-all's read of a closed one, through a folder
/// swapped for a link (into `.git` or out of the project) at the moment of the read load
/// nothing: no buffer, no write.
#[test]
fn open_and_replace_all_never_read_through_a_link() {
    for to_git in [true, false] {
        let mut f = fixture();
        let outside = tempfile::tempdir().unwrap();
        f.write(".git/hooks/a.py", b"secret old\n");
        fs::write(outside.path().join("a.py"), b"secret old\n").unwrap();
        f.write("src/a.py", b"old\n");
        let target = if to_git {
            f.path(".git/hooks")
        } else {
            outside.path().to_path_buf()
        };
        let swap = |root: PathBuf, t: PathBuf| {
            senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
                if at == "load" && !root.join("src.away").exists() {
                    fs::rename(root.join("src"), root.join("src.away")).unwrap();
                    std::os::unix::fs::symlink(&t, root.join("src")).unwrap();
                }
            })));
        };
        swap(f.root.path().to_path_buf(), target.clone());
        let opened = f.ws.open_file("src/a.py");
        senko_code_engine::hooks::__set_hook(None);
        let e = opened.expect_err("nothing loaded");
        assert_eq!(e.code(), Code::LinkInPath, "{to_git}: {e:?}");
        fs::remove_file(f.path("src")).unwrap();
        fs::rename(f.path("src.away"), f.path("src")).unwrap();
        swap(f.root.path().to_path_buf(), target.clone());
        let replaced = f.ws.replace_all(&q("old"), "new", &["src/a.py".into()]);
        senko_code_engine::hooks::__set_hook(None);
        let e = replaced.expect_err("nothing read or written");
        assert_eq!(e.code(), Code::LinkInPath, "{to_git}: {e:?}");
        assert_eq!(fs::read(target.join("a.py")).unwrap(), b"secret old\n");
    }
}

/// Fix round 2 (review N2): renaming one hard link onto another of the same file is `exists`,
/// not a silent no-op reported as done.
#[cfg(unix)]
#[test]
fn rename_onto_a_hard_link_is_exists() {
    let mut f = fixture();
    f.write("a.py", b"a\n");
    fs::hard_link(f.path("a.py"), f.path("b.py")).unwrap();
    let e = f.ws.rename("a.py", "b.py").unwrap_err();
    assert_eq!(e.code(), Code::Exists, "{e:?}");
    assert!(f.path("a.py").exists() && f.path("b.py").exists());
}

fn utf16_hits(path: &str, hits: &[u32]) -> String {
    let units: Vec<u16> = path.encode_utf16().collect();
    hits.iter()
        .map(|&i| String::from_utf16(&units[i as usize..i as usize + 1]).unwrap())
        .collect()
}

#[test]
fn find_files_ranks_basename_first() {
    let f = fixture();
    f.write(".gitignore", b"build/\n*.log\n");
    f.write("src/ios/CodeViewModel.swift", b"");
    f.write("docs/c/v/m.md", b"");
    f.write("build/cvm.swift", b"");
    f.write("cvm.log", b"");
    f.write("notes/caf\u{e9} \u{1f600} vm.txt", b"");
    f.write("README.md", b"");

    let hits = f.ws.find_files("cvm", 50).unwrap();
    let order: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
    let a = order
        .iter()
        .position(|p| *p == "src/ios/CodeViewModel.swift")
        .unwrap();
    let b = order.iter().position(|p| *p == "docs/c/v/m.md").unwrap();
    assert!(a < b, "{order:?}");
    assert!(hits[a].score > hits[b].score);
    // Ignored files never appear.
    assert!(
        !order
            .iter()
            .any(|p| p.starts_with("build/") || p.ends_with(".log")),
        "{order:?}"
    );
    // `hits` index the matched UTF-16 units, case-insensitively.
    assert_eq!(
        utf16_hits(&hits[a].path, &hits[a].hits).to_lowercase(),
        "cvm"
    );
    let emoji = hits.iter().find(|h| h.path.starts_with("notes/")).unwrap();
    assert_eq!(utf16_hits(&emoji.path, &emoji.hits).to_lowercase(), "cvm");
    // The emoji is two UTF-16 units: "v" comes after it.
    let units: Vec<u16> = emoji.path.encode_utf16().collect();
    let v = *emoji.hits.last().unwrap() as usize - 1;
    assert_eq!(units[v], u16::from(b'v'));
    assert!(emoji.path.encode_utf16().count() > emoji.path.chars().count());

    let readme = f.ws.find_files("readme", 10).unwrap();
    assert_eq!(readme[0].path, "README.md");
    assert!(f.ws.find_files("zzzz", 10).unwrap().is_empty());
    // A limit keeps the best ones, in the same order as the full list.
    let all = f.ws.find_files("e", 200).unwrap();
    assert!(all.len() > 3);
    assert_eq!(f.ws.find_files("e", 3).unwrap(), all[..3]);
    assert_eq!(f.ws.find_files("cvm", 1).unwrap()[0], hits[0]);
    // An empty query: score 0, shortest paths first, then path order.
    let empty: Vec<String> =
        f.ws.find_files("", 3)
            .unwrap()
            .into_iter()
            .map(|h| h.path)
            .collect();
    assert_eq!(empty, ["README.md", ".gitignore", "docs/c/v/m.md"]);
    assert!(is_invalid(f.ws.find_files("cvm", 0)));
    assert!(is_invalid(f.ws.find_files("cvm", 201)));
}

#[cfg(unix)]
#[test]
fn find_files_skips_links_and_escapes() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), b"x").unwrap();
    symlink(outside.path(), f.path("out")).unwrap();
    symlink(outside.path().join("secret.txt"), f.path("secret.txt")).unwrap();
    f.write("inside.txt", b"x");
    let found: Vec<String> =
        f.ws.find_files("t", 200)
            .unwrap()
            .into_iter()
            .map(|h| h.path)
            .collect();
    assert_eq!(found, ["inside.txt"]);
}

#[test]
fn find_files_scales() {
    let f = fixture();
    let mut n = 0;
    for d in 0..400 {
        let dir = format!("d{d:03}");
        fs::create_dir(f.path(&dir)).unwrap();
        let count = if d < 200 { 33 } else { 32 };
        for i in 0..count {
            fs::write(f.path(&format!("{dir}/file_{i}.txt")), b"x").unwrap();
            n += 1;
        }
    }
    assert_eq!(n, 13_000);
    // Warm the file system cache once, then time a real query.
    f.ws.find_files("f1", 200).unwrap();
    let t = Instant::now();
    let hits = f.ws.find_files("d12f3", 200).unwrap();
    let took = t.elapsed();
    assert!(!hits.is_empty());
    assert!(hits.len() <= 200);
    assert!(
        took < Duration::from_millis(100),
        "find_files took {took:?}"
    );
}

#[test]
fn renamed_open_file_saves_and_save_recreates_it() {
    let mut f = fixture();
    f.write("src/a.swift", b"let a = 1\n");
    f.ws.rescan(&["".into(), "src".into()]).unwrap();
    let info = f.ws.open_file("src/a.swift").unwrap();
    f.ws.rename("src/a.swift", "src/main.swift").unwrap();
    f.ws.create("lib", true).unwrap();
    f.ws.rename("src/main.swift", "lib/main.swift").unwrap();
    assert_eq!(f.ws.info(info.id).unwrap().path, "lib/main.swift");
    let edit = TextEdit {
        start: Pos { line: 0, col: 0 },
        end: Pos { line: 0, col: 0 },
        text: "// k\n".into(),
    };
    let rev =
        f.ws.edit(info.id, info.revision, vec![edit], Origin::User)
            .unwrap();
    f.ws.save(info.id, false).unwrap();
    assert_eq!(
        fs::read_to_string(f.path("lib/main.swift")).unwrap(),
        "// k\nlet a = 1\n"
    );
    // Deleted outside the app: the buffer stays; a forced save writes the file again once its folder is back.
    let edit = TextEdit {
        start: Pos { line: 0, col: 0 },
        end: Pos { line: 0, col: 0 },
        text: "x".into(),
    };
    f.ws.edit(info.id, rev, vec![edit], Origin::User).unwrap();
    fs::remove_dir_all(f.path("lib")).unwrap();
    assert_eq!(
        f.ws.rescan(&["".into()]).unwrap(),
        [Change::Deleted("lib".into())]
    );
    assert_eq!(f.ws.save(info.id, false), Err(Error::DiskChanged));
    f.ws.create("lib", true).unwrap();
    f.ws.save(info.id, true).unwrap();
    assert_eq!(
        fs::read_to_string(f.path("lib/main.swift")).unwrap(),
        "x// k\nlet a = 1\n"
    );
}

/// Replace work is bounded before anything is allocated: a replacement over 64 KiB, a closed
/// file whose rewrite would pass 16 MiB, an open file whose edits would pass 8 MiB, and a regex
/// replacement whose captures would expand past the budget are `Limit`, and nothing changes.
#[test]
fn replace_all_is_bounded_before_it_allocates() {
    let mut f = fixture();
    let line = format!("{}\n", "e".repeat(1000));
    let text = line.repeat(1000); // 1 MB, a million matches of `e`
    f.write("closed.txt", text.as_bytes());
    f.write("open.txt", text.as_bytes());
    let id = f.ws.open_file("open.txt").unwrap().id;
    let limit = |r: Result<Vec<(String, u64)>, Error>| {
        assert!(matches!(r, Err(Error::Limit(_))), "{r:?}");
        assert_eq!(r.unwrap_err().code(), Code::Limit);
    };
    let long = "x".repeat(MAX_LINE_BYTES + 1);
    limit(f.ws.replace_all(&q("e"), &long, &["closed.txt".into()]));
    // 32 bytes for each of a million matches: a 32 MB rewrite.
    let wide = "y".repeat(32);
    limit(f.ws.replace_all(&q("e"), &wide, &["closed.txt".into()]));
    assert_eq!(fs::read(f.path("closed.txt")).unwrap(), text.as_bytes());
    limit(f.ws.replace_all(&q("e"), &wide, &["open.txt".into()]));
    assert_eq!(f.ws.info(id).unwrap().revision, 0);
    // `$0` 10 000 times on a 1 000 byte match: 10 MB for one match.
    let mut re = q("e+");
    re.regex = true;
    limit(f.ws.replace_all(&re, &"$0".repeat(10_000), &["closed.txt".into()]));
    assert_eq!(fs::read(f.path("closed.txt")).unwrap(), text.as_bytes());
    // Within the bounds the same files are replaced: 10 000 matches in each.
    let hundred = "e".repeat(100);
    let got =
        f.ws.replace_all(&q(&hundred), "", &["closed.txt".into(), "open.txt".into()]);
    assert_eq!(got.unwrap().len(), 2);
    assert_eq!(
        fs::read(f.path("closed.txt")).unwrap(),
        "\n".repeat(1000).as_bytes()
    );
    assert_eq!(f.all(id), "\n".repeat(1000));
}

/// A rescan reads its folders with the workspace free and commits the listings afterwards.
/// If the engine wrote to the project in between (a save, a create), the listings are stale
/// and are not committed, so the engine's own writes are never reported as outside changes.
#[test]
fn rescan_reads_folders_outside_the_workspace() {
    let mut f = fixture();
    f.write("a.txt", b"a");
    let root = vec![String::new()];
    assert_eq!(f.ws.rescan(&root).unwrap(), []);
    f.write("new.txt", b"n");
    let files = f.ws.project_search();
    let generation = f.ws.scan_generation();
    let scan = files.scan(&root).unwrap();
    assert_eq!(
        f.ws.apply_scan(generation, scan),
        Some(vec![Change::Created("new.txt".into())])
    );
    // Applying a scan moves the generation: a second scan read before it is stale too.
    let stale = files.scan(&root).unwrap();
    assert_eq!(f.ws.apply_scan(generation, stale), None);
    let generation = f.ws.scan_generation();
    let scan = files.scan(&root).unwrap();
    f.ws.create("made.txt", false).unwrap();
    assert_eq!(f.ws.apply_scan(generation, scan), None);
    assert_eq!(f.ws.rescan(&root).unwrap(), []);
    // A folder that escapes is refused before anything is read.
    assert!(is_invalid(files.scan(&["..".to_string()])));
}

/// A search job's worker held at the `n`th file it is about to read, with a way to let it go
/// and a way to see its thread end.
struct HeldJob {
    job: SearchJob,
    go: std::sync::mpsc::Sender<()>,
    /// Disconnects when the worker thread has ended (its hook, which owns the other end, is
    /// dropped with the thread).
    ended: std::sync::mpsc::Receiver<()>,
}

const PROMPT: Duration = Duration::from_secs(20);

fn held_job(f: &Fixture, query: &Query, max: usize, n: usize) -> HeldJob {
    let (reached, at_file) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (alive, ended) = std::sync::mpsc::channel::<()>();
    let mut files = 0;
    let job = SearchJob::__start_hooked(
        f.ws.project_search(),
        query,
        max,
        Box::new(move |step| {
            let _alive = &alive;
            if step == "search" {
                files += 1;
                if files == n {
                    let _ = reached.send(());
                    let _ = wait.recv();
                }
            }
        }),
    )
    .unwrap();
    at_file
        .recv_timeout(PROMPT)
        .expect("the worker reached its file");
    HeldJob { job, go, ended }
}

impl HeldJob {
    /// Waits for the worker thread to end.
    fn ended(&self) {
        assert_eq!(
            self.ended.recv_timeout(PROMPT),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "the search thread is still running"
        );
    }
}

fn thirty_files(f: &Fixture) {
    for i in 0..30 {
        f.write(
            &format!("f{i:02}.txt"),
            b"a needle here\nand a needle there\n",
        );
    }
}

/// A search job hands over the matches it has found so far while it goes on searching, in
/// the order the one-shot search returns them.
#[test]
fn a_search_job_yields_matches_while_it_runs() {
    let f = fixture();
    thirty_files(&f);
    let query = q("needle");
    let held = held_job(&f, &query, MAX_SEARCH_MATCHES, 11);
    // Ten files are done and the eleventh is not read yet.
    let first = held.job.poll(7).unwrap();
    assert_eq!(
        (first.matches.len(), first.done, first.truncated),
        (7, false, false)
    );
    let more = held.job.poll(500).unwrap();
    assert_eq!((more.matches.len(), more.done), (13, false));
    assert_eq!(held.job.poll(500).unwrap().matches, []);
    held.go.send(()).unwrap();
    held.ended();
    let rest = held.job.poll(39).unwrap();
    assert_eq!(
        (rest.matches.len(), rest.done, rest.truncated),
        (39, false, false)
    );
    let last = held.job.poll(500).unwrap();
    assert_eq!(
        (last.matches.len(), last.done, last.truncated),
        (1, true, false)
    );
    let all: Vec<Match> = [first.matches, more.matches, rest.matches, last.matches].concat();
    assert_eq!(all, f.search(&query).0);
    // Polling a finished, drained job keeps saying so.
    let after = held.job.poll(500).unwrap();
    assert_eq!((after.matches.len(), after.done), (0, true));
}

/// Cancelling a job, or dropping it (which is what closing its project does), stops its
/// thread at the next file; what it had found stays there to poll, marked incomplete.
#[test]
fn a_cancelled_or_dropped_search_job_stops_its_thread() {
    let f = fixture();
    thirty_files(&f);
    let held = held_job(&f, &q("needle"), MAX_SEARCH_MATCHES, 6);
    held.job.cancel();
    held.go.send(()).unwrap();
    held.ended();
    let got = held.job.poll(500).unwrap();
    assert_eq!(
        (got.matches.len(), got.done, got.truncated),
        (10, true, true)
    );

    let HeldJob { job, go, ended } = held_job(&f, &q("needle"), MAX_SEARCH_MATCHES, 3);
    drop(job);
    go.send(()).unwrap();
    assert_eq!(
        ended.recv_timeout(PROMPT),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
}

/// The match cap and the checks of the one-shot search hold for a job: it stops at the cap,
/// marked incomplete, and a bad query is refused before any thread starts.
#[test]
fn a_search_job_keeps_the_cap_and_refuses_bad_queries() {
    let f = fixture();
    thirty_files(&f);
    let job = SearchJob::start(f.ws.project_search(), &q("needle"), 5).unwrap();
    let mut found = Vec::new();
    let started = Instant::now();
    let truncated = loop {
        let batch = job.poll(2).unwrap();
        assert!(batch.matches.len() <= 2);
        found.extend(batch.matches);
        if batch.done {
            break batch.truncated;
        }
        assert!(started.elapsed() < PROMPT, "the job never finished");
        std::thread::yield_now();
    };
    assert!(truncated);
    assert_eq!(found, f.search(&q("needle")).0[..5]);
    let files = f.ws.project_search();
    let code = |r: Result<SearchJob, Error>| r.err().map(|e| e.code());
    assert_eq!(
        code(SearchJob::start(files.clone(), &q(""), 5)),
        Some(Code::BadPattern)
    );
    let bad_regex = Query {
        regex: true,
        ..q("(")
    };
    assert_eq!(
        code(SearchJob::start(files.clone(), &bad_regex, 5)),
        Some(Code::BadPattern)
    );
    let bad_glob = Query {
        include: vec!["{".into()],
        ..q("needle")
    };
    assert_eq!(
        code(SearchJob::start(files.clone(), &bad_glob, 5)),
        Some(Code::BadGlob)
    );
    for max in [0, MAX_SEARCH_MATCHES + 1] {
        assert_eq!(
            code(SearchJob::start(files.clone(), &q("needle"), max)),
            Some(Code::BadRequest)
        );
    }
    assert!(matches!(job.poll(0), Err(e) if e.code() == Code::BadRequest));
}

/// A rescan that runs while a save is between its write and its commit must not report that
/// save as a change from outside: not the saved file, and not the save's temporary file.
#[test]
fn a_rescan_during_a_save_does_not_report_the_save() {
    let mut f = fixture();
    f.write("a.txt", b"one\n");
    f.write("b.txt", b"two\n");
    let root = vec![String::new()];
    assert_eq!(f.ws.rescan(&root).unwrap(), []);
    let id = f.ws.open_file("a.txt").unwrap().id;
    let edit = TextEdit {
        start: Pos { line: 0, col: 0 },
        end: Pos { line: 0, col: 0 },
        text: "a much longer first line, so the size changes\n".into(),
    };
    f.ws.edit(id, 0, vec![edit], Origin::Senko).unwrap();
    let files = f.ws.project_search();
    let ticket = f.ws.save_begin(id, false).unwrap();
    let generation = f.ws.scan_generation();
    let written = ticket.write().unwrap();
    // A temporary file of this save, as a scan in the middle of the write would list it,
    // and a real outside change next to it.
    f.write(".a.txt.senko-save-1-0", b"partial");
    f.write("b.txt", b"two, changed outside\n");
    let scan = files.scan(&root).unwrap();
    assert_eq!(
        f.ws.apply_scan(generation, scan),
        Some(vec![Change::Modified("b.txt".into())])
    );
    // The fallback that reads under the lock has the same window.
    fs::remove_file(f.path(".a.txt.senko-save-1-0")).unwrap();
    assert_eq!(f.ws.rescan(&root).unwrap(), []);
    f.ws.save_end(ticket, written).unwrap();
    assert_eq!(f.ws.rescan(&root).unwrap(), []);
    // After the save, a change to the file from outside is reported as before.
    f.write("a.txt", b"changed outside\n");
    assert_eq!(
        f.ws.rescan(&root).unwrap(),
        vec![Change::Modified("a.txt".into())]
    );
}

// ---- Fix round 1 of Tasks 7a/8a/9a (I2): writes reach their file by folder handles ----

/// Swaps folder `dir` of the project for a link to `target`.
fn swap_for_link(f: &Fixture, dir: &str, target: &Path) {
    fs::rename(f.path(dir), f.path(&format!("{dir}.away"))).unwrap();
    std::os::unix::fs::symlink(target, f.path(dir)).unwrap();
}

/// The two places a swapped folder may lead: `.git/hooks` and a folder outside the project.
fn link_targets(f: &Fixture, outside: &Path) -> Vec<PathBuf> {
    f.write(".git/hooks/a.py", b"hook\n");
    fs::write(outside.join("a.py"), b"outside\n").unwrap();
    vec![f.path(".git/hooks"), outside.to_path_buf()]
}

/// A save (forced, as after the person's "Save anyway") whose folder is swapped for a link
/// after the file was opened and right before the write: refused, nothing written there, the
/// text still in the buffer, unsaved. Also when the swap happens before the save starts.
#[test]
fn save_never_writes_through_a_folder_swapped_for_a_link() {
    for racing in [true, false] {
        for n in 0..2 {
            let mut f = fixture();
            let outside = tempfile::tempdir().unwrap();
            let target = link_targets(&f, outside.path()).remove(n);
            f.write("src/a.py", b"old\n");
            let b = f.ws.open_file("src/a.py").unwrap();
            let edit = TextEdit {
                start: Pos { line: 0, col: 0 },
                end: Pos { line: 0, col: 3 },
                text: "new".into(),
            };
            f.ws.edit(b.id, b.revision, vec![edit], Origin::User)
                .unwrap();
            let before = fs::read(target.join("a.py")).unwrap();
            if racing {
                let (root, t) = (f.root.path().to_path_buf(), target.clone());
                senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
                    if at == "save" {
                        fs::rename(root.join("src"), root.join("src.away")).unwrap();
                        std::os::unix::fs::symlink(&t, root.join("src")).unwrap();
                    }
                })));
            } else {
                swap_for_link(&f, "src", &target);
            }
            let saved = f.ws.save(b.id, true);
            senko_code_engine::hooks::__set_hook(None);
            let e = saved.expect_err("refused");
            assert!(
                matches!(
                    e.code(),
                    Code::LinkInPath | Code::PathChanged | Code::Escapes
                ),
                "{racing} {n}: {e:?}"
            );
            if racing {
                assert_eq!(e.code(), Code::LinkInPath, "{e:?}");
            }
            assert_eq!(
                fs::read(target.join("a.py")).unwrap(),
                before,
                "{racing} {n}"
            );
            assert!(f.ws.info(b.id).unwrap().dirty);
            assert_eq!(f.all(b.id), "new\n");
        }
    }
}

/// Create and rename never land in `.git` (any spelling of it) or through a folder swapped for
/// a link to `.git/hooks` or out of the project.
#[test]
fn create_and_rename_never_reach_git_or_through_a_link() {
    for n in 0..2 {
        let mut f = fixture();
        let outside = tempfile::tempdir().unwrap();
        let target = link_targets(&f, outside.path()).remove(n);
        f.write("src/keep.py", b"k\n");
        f.write("move.py", b"m\n");
        swap_for_link(&f, "src", &target);
        let listing = |p: &Path| -> BTreeSet<String> {
            fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        };
        let before = listing(&target);
        assert!(f.ws.create("src/new.py", false).is_err(), "{n}");
        assert!(f.ws.create("src/newdir", true).is_err(), "{n}");
        assert!(f.ws.rename("move.py", "src/moved.py").is_err(), "{n}");
        assert_eq!(listing(&target), before, "{n}");
        assert!(f.path("move.py").exists());
    }
    let mut f = fixture();
    f.write(".git/config", b"[core]\n");
    f.write("a.py", b"a\n");
    for name in [
        ".git/hooks/x",
        ".GIT/x",
        ".git\u{200c}/x",
        "sub/.Git/config",
    ] {
        let e = f.ws.create(name, false).expect_err(name);
        assert_eq!(e.code(), Code::BadPath, "{name}: {e:?}");
        let e = f.ws.rename("a.py", name).expect_err(name);
        assert_eq!(e.code(), Code::BadPath, "{name}: {e:?}");
    }
    assert!(!f.path(".git/hooks/x").exists());
    assert_eq!(fs::read(f.path(".git/config")).unwrap(), b"[core]\n");
    assert_eq!(fs::read(f.path("a.py")).unwrap(), b"a\n");
}

/// Replace-all's closed-file write too: a folder swapped for a link is refused.
#[test]
fn replace_all_never_writes_through_a_link() {
    let mut f = fixture();
    let outside = tempfile::tempdir().unwrap();
    link_targets(&f, outside.path());
    f.write(".git/hooks/a.py", b"old\n");
    f.write("src/a.py", b"old\n");
    let (root, t) = (f.root.path().to_path_buf(), f.path(".git/hooks"));
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "load" {
            fs::rename(root.join("src"), root.join("src.away")).unwrap();
            std::os::unix::fs::symlink(&t, root.join("src")).unwrap();
        }
    })));
    let done = f.ws.replace_all(&q("old"), "new", &["src/a.py".into()]);
    senko_code_engine::hooks::__set_hook(None);
    let e = done.expect_err("refused");
    assert_eq!(e.code(), Code::LinkInPath, "{e:?}");
    assert_eq!(fs::read(f.path(".git/hooks/a.py")).unwrap(), b"old\n");
}

// ---- Hardening (rules: every engine file operation on a project path by folder handles) ----

/// Search over the 13,000-file layout of `find_files_scales` / `rescan_scales`, timed (the
/// handle walk's cost is measured with this, before and after; the bound is generous).
#[test]
fn search_scales() {
    let f = fixture();
    for d in 0..400 {
        let dir = format!("d{d:03}");
        fs::create_dir(f.path(&dir)).unwrap();
        let count = if d < 200 { 33 } else { 32 };
        for i in 0..count {
            fs::write(
                f.path(&format!("{dir}/file_{i}.txt")),
                format!("line {d} {i}\n"),
            )
            .unwrap();
        }
    }
    f.search(&q("line 1"));
    let mut best = Duration::MAX;
    for _ in 0..5 {
        let t = Instant::now();
        let (hits, _) = f.search(&q("line 12 30"));
        best = best.min(t.elapsed());
        assert_eq!(hits.len(), 1);
    }
    let (hits, _) = f.search(&q("line 123 4"));
    assert_eq!(hits.len(), 1);
    eprintln!("search_scales: best of 5 over 13,000 files: {best:?}");
    assert!(best < Duration::from_secs(5), "search took {best:?}");
}

/// Search never reads a file through a folder swapped for a link at the moment it is read
/// (to a folder outside the project, or into `.git`): no line of it appears; the rest of the
/// search answers. A file that is itself a link is not searched either.
#[test]
fn search_never_reads_through_a_link() {
    use std::os::unix::fs::symlink;
    for to_git in [true, false] {
        let f = fixture();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("s.py"), b"NEEDLE outside\n").unwrap();
        fs::write(outside.path().join("t.py"), b"NEEDLE outside link\n").unwrap();
        f.write(".git/hooks/s.py", b"NEEDLE git\n");
        f.write("a/s.py", b"NEEDLE mine a\n");
        f.write("x.py", b"NEEDLE mine x\n");
        symlink(outside.path().join("t.py"), f.path("t.py")).unwrap();
        let target = if to_git {
            f.path(".git/hooks")
        } else {
            outside.path().to_path_buf()
        };
        let (root, t) = (f.root.path().to_path_buf(), target.clone());
        let mut swapped = false;
        senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
            if at == "search" && !swapped {
                swapped = true;
                fs::rename(root.join("a"), root.join("a.away")).unwrap();
                symlink(&t, root.join("a")).unwrap();
            }
        })));
        let (found, _, skipped) =
            f.ws.project_search()
                .search_counted(&q("NEEDLE"), &AtomicBool::new(false), 100)
                .unwrap();
        senko_code_engine::hooks::__set_hook(None);
        assert_eq!(skipped, 1, "the swapped file is counted as skipped");
        let text: Vec<String> = found
            .iter()
            .map(|m| format!("{}: {}", m.path, m.preview))
            .collect();
        assert!(
            !text
                .iter()
                .any(|t| t.contains("outside") || t.contains("git")),
            "{to_git}: {text:?}"
        );
        assert!(text.iter().any(|t| t.contains("mine x")), "{text:?}");
    }
}

/// Folder listings never name what is in a folder swapped for a link (outside the project):
/// listing it is refused, and a rescan reports its old entries gone, never the link's names.
#[test]
fn listings_never_name_what_a_link_leads_to() {
    use std::os::unix::fs::symlink;
    let mut f = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), b"x").unwrap();
    f.write("a/inside.txt", b"i");
    assert_eq!(f.ws.rescan(&["a".into()]).unwrap(), []);
    let swap = |root: PathBuf, t: PathBuf, step: &'static str| {
        let mut swapped = false;
        senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
            if at == step && !swapped {
                swapped = true;
                fs::rename(root.join("a"), root.join("a.away")).unwrap();
                symlink(&t, root.join("a")).unwrap();
            }
        })));
    };
    swap(
        f.root.path().to_path_buf(),
        outside.path().to_path_buf(),
        "list",
    );
    let listed = f.ws.list_dir("a");
    senko_code_engine::hooks::__set_hook(None);
    assert!(
        listed.as_ref().is_err()
            || listed
                .as_ref()
                .unwrap()
                .iter()
                .all(|e| !e.path.contains("secret")),
        "{listed:?}"
    );
    assert!(listed.is_err(), "{listed:?}");
    fs::remove_file(f.path("a")).unwrap();
    fs::rename(f.path("a.away"), f.path("a")).unwrap();
    swap(
        f.root.path().to_path_buf(),
        outside.path().to_path_buf(),
        "scan",
    );
    let changes = f.ws.rescan(&["a".into()]);
    senko_code_engine::hooks::__set_hook(None);
    let changes = changes.unwrap();
    assert!(
        !changes.iter().any(|c| format!("{c:?}").contains("secret")),
        "{changes:?}"
    );
    // A link inside a listed folder is listed by its name only, never as a folder.
    fs::remove_file(f.path("a")).unwrap();
    fs::rename(f.path("a.away"), f.path("a")).unwrap();
    symlink(outside.path(), f.path("a/link")).unwrap();
    let listed = f.ws.list_dir("a").unwrap();
    let link = listed.iter().find(|e| e.path == "a/link").unwrap();
    assert!(!link.dir);
    assert!(!listed.iter().any(|e| e.path.contains("secret")));
}

/// N8: the trash's copy-then-remove refuses a tree nested deeper than its limit with a stable
/// code (`limit`), leaving the source whole and nothing in the trash, instead of overflowing
/// (before the limit, this test's 2 MiB thread overflowed at 130 levels... and at 1,026).
#[cfg(unix)]
#[test]
fn trash_fallback_refuses_a_tree_too_deep() {
    use rustix::fs::{CWD, Mode, OFlags, mkdirat, openat};
    use senko_code_engine::project::{MAX_TREE_DEPTH, move_to_trash};
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().canonicalize().unwrap();
    let trash = tempfile::tempdir().unwrap();
    let flags = OFlags::RDONLY | OFlags::DIRECTORY;
    let mut dir = openat(CWD, &root, flags, Mode::empty()).unwrap();
    mkdirat(&dir, "deep", Mode::from_raw_mode(0o755)).unwrap();
    dir = openat(&dir, "deep", flags, Mode::empty()).unwrap();
    for _ in 0..MAX_TREE_DEPTH + 2 {
        mkdirat(&dir, "d", Mode::from_raw_mode(0o755)).unwrap();
        dir = openat(&dir, "d", flags, Mode::empty()).unwrap();
    }
    let e = move_to_trash(&root, "deep", &trash.path().join("deep"), false).unwrap_err();
    assert_eq!(e.code(), Code::Limit, "{e:?}");
    assert!(root.join("deep/d/d").is_dir());
    assert!(trash.path().join("deep").symlink_metadata().is_err());
}

/// N7: a move into the trash never replaces an earlier entry of the same name (another
/// project's, or one that appeared meanwhile): `exists`, both kept.
#[cfg(unix)]
#[test]
fn trash_move_never_replaces_an_entry() {
    use senko_code_engine::project::move_to_trash;
    let root_dir = tempfile::tempdir().unwrap();
    let root = root_dir.path().canonicalize().unwrap();
    let trash = tempfile::tempdir().unwrap();
    fs::write(trash.path().join("a.txt"), b"earlier").unwrap();
    fs::create_dir(trash.path().join("dir")).unwrap();
    fs::write(trash.path().join("dir/old.txt"), b"earlier").unwrap();
    fs::write(root.join("a.txt"), b"now").unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("dir/new.txt"), b"now").unwrap();
    for try_rename in [true, false] {
        for (rel, keep) in [("a.txt", "a.txt"), ("dir", "dir/old.txt")] {
            let e = move_to_trash(&root, rel, &trash.path().join(rel), try_rename).unwrap_err();
            assert_eq!(e.code(), Code::Exists, "{rel} {try_rename}: {e:?}");
            assert_eq!(fs::read(trash.path().join(keep)).unwrap(), b"earlier");
            assert!(root.join(rel).exists());
        }
    }
    // Two deletes of one name both stay in the trash.
    let mut f = fixture();
    f.write("x.txt", b"1");
    f.ws.delete("x.txt").unwrap();
    f.write("x.txt", b"2");
    f.ws.delete("x.txt").unwrap();
    assert_eq!(files_under(f.trash.path()).len(), 2);
}
