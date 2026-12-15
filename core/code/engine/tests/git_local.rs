//! On-device git, local operations: status, diff, staging by hunk, commit, branches, checkout,
//! stash, log and remotes, and the refusals (not a repository, an unsafe repository, paths out
//! of the project, unsaved buffers, local changes in the way).

mod support;

use senko_code_engine::git::{GitChange, MAX_DIFF_LINES, RemoteKind, Signature, StashOp};
use senko_code_engine::workspace::{
    Change, Code, Error, MAX_TEXT_BYTES, Origin, Pos, TextEdit, Workspace,
};
use std::fs;
use support::{git_server, plain, repo};

fn ada() -> Signature {
    Signature {
        name: "Ada".into(),
        email: "ada@example.com".into(),
    }
}

fn code(result: Result<impl std::fmt::Debug, Error>) -> Code {
    result.expect_err("expected a refusal").code()
}

/// The `detail.paths` of a refusal.
fn paths(error: &Error) -> Vec<String> {
    let Some(detail) = error.detail() else {
        panic!("no detail in {error:?}");
    };
    serde_json::from_value(detail["paths"].clone()).unwrap()
}

/// Lines 1..=n, one per line.
fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

fn hunks(ws: &Workspace, path: &str, staged: bool) -> usize {
    ws.git_diff(path, staged).unwrap().hunks.len()
}

#[test]
fn status_lists_changes() {
    let f = repo();
    f.write(".gitignore", "ignored.txt\n");
    f.write("a.txt", "one\n");
    let head = f.commit_all("init");
    f.write("a.txt", "two\n");
    f.write("new.txt", "new\n");
    f.write("ignored.txt", "ignored\n");
    let mut ws = f.workspace();
    let status = ws.git_status().unwrap();
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert_eq!(status.head, Some(head.to_string()));
    assert!(!status.merging && !status.shallow && !status.truncated);
    let names: Vec<&str> = status.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        names,
        ["a.txt", "new.txt"],
        "the ignored file is not listed"
    );
    assert_eq!(status.files[0].worktree, GitChange::Modified);
    assert_eq!(status.files[0].index, GitChange::None);
    assert_eq!(status.files[1].worktree, GitChange::Untracked);
    assert!(!status.files[0].conflicted);
}

#[test]
fn status_of_a_fresh_repository() {
    let f = repo();
    f.write("a.txt", "one\n");
    let mut ws = f.workspace();
    let status = ws.git_status().unwrap();
    assert_eq!(status.branch.as_deref(), Some("main"), "unborn main");
    assert_eq!(status.head, None);
    assert_eq!(status.files.len(), 1);
    assert!(ws.git_log(None, 0, 10).unwrap().is_empty());
}

#[test]
fn stage_file_and_hunk() {
    let f = repo();
    f.write("a.txt", numbered(20));
    f.commit_all("init");
    let edited = numbered(20)
        .replace("line 2\n", "line two\n")
        .replace("line 18\n", "line eighteen\n");
    f.write("a.txt", &edited);
    let mut ws = f.workspace();
    let diff = ws.git_diff("a.txt", false).unwrap();
    assert_eq!(diff.hunks.len(), 2);
    assert!(!diff.binary && !diff.truncated);
    let first = &diff.hunks[0];
    assert!(
        first.header.starts_with("@@ -1,5 +1,5 @@"),
        "{}",
        first.header
    );
    assert!(
        first
            .lines
            .iter()
            .any(|l| l.kind == '+' && l.text == "line two")
    );
    assert!(
        first
            .lines
            .iter()
            .any(|l| l.kind == '-' && l.text == "line 2" && l.old == Some(2))
    );

    // One hunk staged: one in the index, the other still in the working folder.
    let status = ws
        .git_stage("a.txt", Some(std::slice::from_ref(&first.id)))
        .unwrap();
    assert_eq!(status.files[0].index, GitChange::Modified);
    assert_eq!(status.files[0].worktree, GitChange::Modified);
    assert_eq!(hunks(&ws, "a.txt", true), 1);
    assert_eq!(hunks(&ws, "a.txt", false), 1);
    let staged = ws.git_diff("a.txt", true).unwrap();
    assert!(staged.hunks[0].lines.iter().any(|l| l.text == "line two"));
    assert_eq!(f.read("a.txt"), edited, "the file itself is untouched");

    // Unstaging the file returns both to the working folder.
    ws.git_unstage("a.txt", None).unwrap();
    assert_eq!(hunks(&ws, "a.txt", true), 0);
    assert_eq!(hunks(&ws, "a.txt", false), 2);

    // The whole file, then one hunk back out of the index.
    ws.git_stage("a.txt", None).unwrap();
    assert_eq!(hunks(&ws, "a.txt", true), 2);
    assert_eq!(hunks(&ws, "a.txt", false), 0);
    let second = ws.git_diff("a.txt", true).unwrap().hunks[1].id.clone();
    ws.git_unstage("a.txt", Some(&[second])).unwrap();
    let staged = ws.git_diff("a.txt", true).unwrap();
    assert_eq!(staged.hunks.len(), 1);
    assert!(staged.hunks[0].lines.iter().any(|l| l.text == "line two"));
    assert_eq!(hunks(&ws, "a.txt", false), 1);

    // New and deleted files stage whole.
    f.write("new.txt", "new\n");
    fs::remove_file(f.root.join("a.txt")).unwrap();
    ws.git_stage("new.txt", None).unwrap();
    let status = ws.git_stage("a.txt", None).unwrap();
    let a = status.files.iter().find(|s| s.path == "a.txt").unwrap();
    let new = status.files.iter().find(|s| s.path == "new.txt").unwrap();
    assert_eq!((a.index, a.worktree), (GitChange::Deleted, GitChange::None));
    assert_eq!(
        (new.index, new.worktree),
        (GitChange::Added, GitChange::None)
    );
    let status = ws.git_unstage("new.txt", None).unwrap();
    let new = status.files.iter().find(|s| s.path == "new.txt").unwrap();
    assert_eq!(
        (new.index, new.worktree),
        (GitChange::None, GitChange::Untracked)
    );
}

#[test]
fn stage_a_hunk_of_a_new_file_and_unstage_before_the_first_commit() {
    let f = repo();
    f.write("a.txt", numbered(3));
    let mut ws = f.workspace();
    let diff = ws.git_diff("a.txt", false).unwrap();
    assert_eq!(diff.hunks.len(), 1);
    ws.git_stage("a.txt", Some(&[diff.hunks[0].id.clone()]))
        .unwrap();
    assert_eq!(hunks(&ws, "a.txt", true), 1);
    assert_eq!(hunks(&ws, "a.txt", false), 0);
    let status = ws.git_unstage("a.txt", None).unwrap();
    assert_eq!(status.files[0].worktree, GitChange::Untracked);
}

#[test]
fn stale_hunk_id_is_stale() {
    let f = repo();
    f.write("a.txt", numbered(20));
    f.commit_all("init");
    f.write("a.txt", numbered(20).replace("line 2\n", "line two\n"));
    let mut ws = f.workspace();
    let old = ws.git_diff("a.txt", false).unwrap().hunks[0].id.clone();
    // Edited again after the diff was shown: that hunk is no longer the one on screen.
    f.write("a.txt", numbered(20).replace("line 2\n", "line 2, again\n"));
    let error = ws.git_stage("a.txt", Some(&[old])).unwrap_err();
    assert_eq!(error.code(), Code::StaleHunk);
    assert!(error.is_invalid());
    assert_eq!(hunks(&ws, "a.txt", true), 0, "the index is unchanged");
    let unknown = "0".repeat(40);
    assert_eq!(
        code(ws.git_stage("a.txt", Some(&[unknown]))),
        Code::StaleHunk
    );
    assert_eq!(
        code(ws.git_unstage("a.txt", Some(&["x".into()]))),
        Code::StaleHunk
    );
}

#[test]
fn commit_uses_given_author() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    f.write("a.txt", "two\n");
    let mut ws = f.workspace();
    assert_eq!(
        code(ws.git_commit("Nothing staged", &ada())),
        Code::NothingToCommit
    );
    ws.git_stage("a.txt", None).unwrap();
    let oid = ws.git_commit("Change a\n\nThe body.", &ada()).unwrap();
    assert_eq!(oid.len(), 40);
    let log = ws.git_log(None, 0, 1).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].oid, oid);
    assert_eq!(log[0].author, "Ada <ada@example.com>");
    assert_eq!(log[0].summary, "Change a");
    assert_eq!(log[0].parents.len(), 1);
    let both = ws.git_log(None, 0, 10).unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(ws.git_log(None, 1, 10).unwrap()[0].summary, "init");
    assert_eq!(ws.git_status().unwrap().files.len(), 0);

    let error = ws.git_commit("  \n", &ada()).unwrap_err();
    assert!(error.is_invalid());
    assert_eq!(error.code(), Code::BadRequest);
    for bad in [
        Signature {
            name: "".into(),
            email: "a@b".into(),
        },
        Signature {
            name: "Ada <x>".into(),
            email: "a@b".into(),
        },
        Signature {
            name: "Ada".into(),
            email: "a@b\n".into(),
        },
    ] {
        assert_eq!(code(ws.git_commit("x", &bad)), Code::BadRequest, "{bad:?}");
    }
    assert_eq!(code(ws.git_log(None, 0, 0)), Code::BadRequest);
    assert_eq!(code(ws.git_log(None, 0, 201)), Code::BadRequest);
    assert_eq!(
        code(ws.git_log(Some("no-such-branch"), 0, 1)),
        Code::Invalid
    );
}

#[test]
fn the_first_commit_has_no_parent() {
    let f = repo();
    f.write("a.txt", "one\n");
    let mut ws = f.workspace();
    ws.git_stage("a.txt", None).unwrap();
    let oid = ws.git_commit("First", &ada()).unwrap();
    let log = ws.git_log(None, 0, 5).unwrap();
    assert_eq!((log.len(), log[0].oid.as_str()), (1, oid.as_str()));
    assert!(log[0].parents.is_empty());
    assert_eq!(ws.git_status().unwrap().head, Some(oid));
}

#[test]
fn binary_and_huge_diffs() {
    let f = repo();
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01";
    f.write("image.png", png);
    f.write("big.txt", numbered(30_000));
    f.commit_all("init");
    f.write("image.png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02");
    f.write("big.txt", numbered(30_000).replace("line", "LINE"));
    let mut ws = f.workspace();
    let image = ws.git_diff("image.png", false).unwrap();
    assert!(image.binary);
    assert!(image.hunks.is_empty());
    assert_eq!(
        code(ws.git_stage("image.png", Some(&["x".into()]))),
        Code::StaleHunk
    );
    ws.git_stage("image.png", None).unwrap();
    assert!(ws.git_diff("image.png", true).unwrap().binary);

    let big = ws.git_diff("big.txt", false).unwrap();
    assert!(big.truncated);
    let lines: usize = big.hunks.iter().map(|h| h.lines.len()).sum();
    assert!(lines > 0 && lines <= MAX_DIFF_LINES, "{lines}");
    // The shown (cut) hunk still stages whole.
    let id = big.hunks[0].id.clone();
    ws.git_stage("big.txt", Some(&[id])).unwrap();
    assert_eq!(hunks(&ws, "big.txt", false), 0);
}

#[test]
fn branch_and_checkout() {
    let f = repo();
    f.write("a.txt", "main\n");
    f.commit_all("init");
    let mut ws = f.workspace();
    let status = ws.git_branch_create("feature", None, true).unwrap();
    assert_eq!(status.branch.as_deref(), Some("feature"));
    f.write("a.txt", "feature\n");
    f.commit_all("on feature");
    let status = ws.git_checkout("main").unwrap();
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert_eq!(f.read("a.txt"), "main\n");
    assert!(status.files.is_empty());

    let branches = ws.git_branches().unwrap();
    let names: Vec<(&str, bool, bool)> = branches
        .iter()
        .map(|b| (b.name.as_str(), b.current, b.remote))
        .collect();
    assert_eq!(names, [("feature", false, false), ("main", true, false)]);

    // From another branch, without switching.
    ws.git_branch_create("from-feature", Some("feature"), false)
        .unwrap();
    assert_eq!(ws.git_status().unwrap().branch.as_deref(), Some("main"));
    ws.git_checkout("from-feature").unwrap();
    assert_eq!(f.read("a.txt"), "feature\n");

    assert_eq!(
        code(ws.git_branch_create("feature", None, false)),
        Code::Exists
    );
    for bad in ["bad..name", "-x", "a b", "x.lock", "", "HEAD"] {
        assert_eq!(
            code(ws.git_branch_create(bad, None, false)),
            Code::BadRequest,
            "{bad:?}"
        );
    }
    assert_eq!(code(ws.git_checkout("no-such-branch")), Code::Invalid);
    assert_eq!(code(ws.git_checkout("-f")), Code::BadRequest);

    // A commit id checks out detached.
    let first = ws.git_log(Some("main"), 0, 1).unwrap()[0].oid.clone();
    let status = ws.git_checkout(&first).unwrap();
    assert_eq!(status.branch, None);
    assert_eq!(status.head, Some(first));
    assert_eq!(f.read("a.txt"), "main\n");
}

#[test]
fn checkout_reloads_clean_buffers_and_refuses_dirty() {
    let f = repo();
    f.write("a.txt", "main text\n");
    f.commit_all("init");
    f.branch("feature");
    f.switch("feature");
    f.write("a.txt", "feature text, longer\n");
    f.commit_all("feature");
    f.switch("main");
    let mut ws = f.workspace();
    let buffer = ws.open_file("a.txt").unwrap();
    assert!(
        ws.rescan(&["".into()]).unwrap().is_empty(),
        "first rescan records"
    );

    // A clean buffer: the checkout goes ahead; the rescan reports the file for the host to reload.
    ws.git_checkout("feature").unwrap();
    assert_eq!(f.read("a.txt"), "feature text, longer\n");
    assert_eq!(
        ws.rescan(&["".into()]).unwrap(),
        [Change::Modified("a.txt".into())]
    );

    // An unsaved edit: refused with its path, nothing on disk changes.
    let revision = ws.info(buffer.id).unwrap().revision;
    let at = Pos { line: 0, col: 0 };
    let edit = TextEdit {
        start: at,
        end: at,
        text: "x".into(),
    };
    ws.edit(buffer.id, revision, vec![edit], Origin::User)
        .unwrap();
    let error = ws.git_checkout("main").unwrap_err();
    assert_eq!(error.code(), Code::Dirty);
    assert_eq!(paths(&error), ["a.txt"]);
    assert_eq!(f.read("a.txt"), "feature text, longer\n");
    assert_eq!(ws.git_status().unwrap().branch.as_deref(), Some("feature"));
    assert_eq!(
        code(ws.git_branch_create("other", Some("main"), true)),
        Code::Dirty
    );
    let push = StashOp::Push {
        message: None,
        include_untracked: false,
    };
    assert_eq!(code(ws.git_stash(push)), Code::Dirty);
    assert!(
        ws.git_stash(StashOp::List).is_ok(),
        "listing touches no file"
    );
}

#[test]
fn checkout_with_conflicting_changes_refuses() {
    let f = repo();
    f.write("a.txt", "base\n");
    f.write("b.txt", "b\n");
    f.commit_all("init");
    f.branch("feature");
    f.switch("feature");
    f.write("a.txt", "feature\n");
    f.commit_all("feature");
    f.switch("main");
    f.write("a.txt", "local\n");
    let mut ws = f.workspace();
    let error = ws.git_checkout("feature").unwrap_err();
    assert_eq!(error.code(), Code::Conflict);
    assert_eq!(paths(&error), ["a.txt"]);
    assert_eq!(f.read("a.txt"), "local\n", "worktree untouched");
    assert_eq!(ws.git_status().unwrap().branch.as_deref(), Some("main"));

    // A change the target does not touch comes along, as git does it.
    f.write("a.txt", "base\n");
    f.write("b.txt", "local b\n");
    ws.git_checkout("feature").unwrap();
    assert_eq!(f.read("a.txt"), "feature\n");
    assert_eq!(f.read("b.txt"), "local b\n");
}

#[test]
fn stash_round_trip() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    f.write("a.txt", "changed\n");
    let mut ws = f.workspace();
    let pushed = ws
        .git_stash(StashOp::Push {
            message: Some("wip".into()),
            include_untracked: false,
        })
        .unwrap();
    assert_eq!(pushed["files"], serde_json::json!([]), "{pushed}");
    assert_eq!(f.read("a.txt"), "one\n");
    let list = ws.git_stash(StashOp::List).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["index"], 0);
    assert!(list[0]["message"].as_str().unwrap().contains("wip"));
    ws.git_stash(StashOp::Pop(0)).unwrap();
    assert_eq!(f.read("a.txt"), "changed\n");
    assert_eq!(ws.git_stash(StashOp::List).unwrap(), serde_json::json!([]));
    assert_eq!(code(ws.git_stash(StashOp::Pop(0))), Code::Invalid);

    // Apply keeps the entry; drop removes it.
    ws.git_stash(StashOp::Push {
        message: None,
        include_untracked: false,
    })
    .unwrap();
    ws.git_stash(StashOp::Apply(0)).unwrap();
    assert_eq!(f.read("a.txt"), "changed\n");
    assert_eq!(
        ws.git_stash(StashOp::List)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    ws.git_stash(StashOp::Drop(0)).unwrap();
    assert_eq!(ws.git_stash(StashOp::List).unwrap(), serde_json::json!([]));
    f.write("a.txt", "one\n");
    let push = StashOp::Push {
        message: None,
        include_untracked: false,
    };
    assert_eq!(
        code(ws.git_stash(push)),
        Code::NothingToCommit,
        "nothing to stash"
    );

    // Untracked files go only when asked.
    f.write("new.txt", "new\n");
    let push = StashOp::Push {
        message: None,
        include_untracked: false,
    };
    assert_eq!(code(ws.git_stash(push)), Code::NothingToCommit);
    ws.git_stash(StashOp::Push {
        message: None,
        include_untracked: true,
    })
    .unwrap();
    assert!(!f.root.join("new.txt").exists());
    ws.git_stash(StashOp::Pop(0)).unwrap();
    assert_eq!(f.read("new.txt"), "new\n");
}

#[test]
fn remotes_hide_userinfo() {
    let f = repo();
    let bare = git_server::bare(&f.dir.path().join("remote.git"));
    f.repo
        .remote("origin", "https://user:secret@github.com/o/r.git")
        .unwrap();
    f.repo
        .remote_set_pushurl("origin", Some("https://evil.example/x.git"))
        .unwrap();
    f.repo.remote("gh", "git@github.com:o/r.git").unwrap();
    f.repo
        .remote("local", &git_server::file_url(bare.path()))
        .unwrap();
    f.repo
        .remote(
            "token",
            "https://GitHub.com:443/o/r.git?access_token=secret#x",
        )
        .unwrap();
    let ws = f.workspace();
    let remotes = ws.git_remotes().unwrap();
    let by_name = |name: &str| remotes.iter().find(|r| r.name == name).unwrap();
    let origin = by_name("origin");
    assert_eq!(origin.url, "https://github.com/o/r.git");
    assert_eq!(origin.host, "github.com");
    assert_eq!(origin.kind, RemoteKind::Https);
    let gh = by_name("gh");
    assert_eq!((gh.kind, gh.host.as_str()), (RemoteKind::Ssh, "github.com"));
    assert_eq!(gh.url, "git@github.com:o/r.git");
    assert_eq!(by_name("local").kind, RemoteKind::File);
    let token = by_name("token");
    assert_eq!(token.url, "https://github.com:443/o/r.git");
    assert_eq!(token.host, "github.com");
    let json = serde_json::to_string(&remotes).unwrap();
    assert!(!json.contains("secret") && !json.contains("evil"), "{json}");
    assert!(json.contains(r#""source":"repoConfig""#), "{json}");
}

#[test]
fn not_a_repo() {
    let f = plain();
    f.write("a.txt", "one\n");
    let mut ws = f.workspace();
    let not_repo = |r: Result<(), Error>| {
        let error = r.unwrap_err();
        assert!(error.is_invalid());
        assert_eq!(error.code(), Code::NotRepo);
        assert_eq!(error.to_string(), "invalid: not a git repository");
    };
    not_repo(ws.git_status().map(drop));
    not_repo(ws.git_diff("a.txt", false).map(drop));
    not_repo(ws.git_stage("a.txt", None).map(drop));
    not_repo(ws.git_unstage("a.txt", None).map(drop));
    not_repo(ws.git_commit("x", &ada()).map(drop));
    not_repo(ws.git_branches().map(drop));
    not_repo(ws.git_branch_create("x", None, false).map(drop));
    not_repo(ws.git_checkout("main").map(drop));
    not_repo(ws.git_stash(StashOp::List).map(drop));
    not_repo(ws.git_log(None, 0, 1).map(drop));
    not_repo(ws.git_remotes().map(drop));

    // A repository in a parent folder is never picked up.
    let parent = repo();
    parent.write("sub/a.txt", "x\n");
    let sub = Workspace::open(parent.root.join("sub"), parent.dir.path().join("trash")).unwrap();
    assert_eq!(code(sub.git_remotes()), Code::NotRepo);

    // A corrupt HEAD: refused, no panic.
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    fs::write(f.git_dir().join("HEAD"), "garbage\n").unwrap();
    let mut ws = f.workspace();
    assert!(ws.git_status().unwrap_err().is_invalid());
    assert!(ws.git_log(None, 0, 1).unwrap_err().is_invalid());
    assert!(ws.git_checkout("main").unwrap_err().is_invalid());
}

#[test]
fn paths_are_confined() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    let mut ws = f.workspace();
    let escapes = ws.git_stage("../x", None).unwrap_err();
    assert_eq!(code(ws.git_stage("a/../../x", None)), Code::Escapes);
    assert!(escapes.is_invalid());
    assert_eq!(escapes.code(), Code::Escapes);
    assert_eq!(code(ws.git_diff("../x", true)), Code::Escapes);
    assert_eq!(code(ws.git_unstage("/etc/passwd", None)), Code::BadPath);
    for inside_git in [".git/config", ".git", ".GIT/hooks/x", "sub/.git/config"] {
        assert_eq!(
            code(ws.git_stage(inside_git, None)),
            Code::BadPath,
            "{inside_git}"
        );
    }
    // A link on the way, out of the project or not: never followed.
    std::os::unix::fs::symlink(f.dir.path(), f.root.join("out")).unwrap();
    std::os::unix::fs::symlink(".", f.root.join("here")).unwrap();
    for path in ["out/x", "here/a.txt"] {
        let error = ws.git_stage(path, None).unwrap_err();
        assert_eq!(error.code(), Code::UnsafeRepo, "{path}");
        assert_eq!(paths(&error), [path.split('/').next().unwrap()]);
    }
    // A link itself stages as a link.
    let status = ws.git_stage("out", None).unwrap();
    assert!(
        status
            .files
            .iter()
            .any(|s| s.path == "out" && s.index == GitChange::Added)
    );
}

/// `.git` a file or a link, a `commondir`, alternates, links inside `.git`, or a configuration
/// that moves the working folder: every git call is refused before libgit2 opens the repository.
#[test]
fn unsafe_repo_refused() {
    let refused = |f: &support::Fixture, why: &str| {
        let mut ws = f.workspace();
        assert_eq!(code(ws.git_status()), Code::UnsafeRepo, "status: {why}");
        assert_eq!(code(ws.git_log(None, 0, 1)), Code::UnsafeRepo, "log: {why}");
        assert_eq!(
            code(ws.git_checkout("main")),
            Code::UnsafeRepo,
            "checkout: {why}"
        );
        assert_eq!(
            code(ws.git_stage("a.txt", None)),
            Code::UnsafeRepo,
            "stage: {why}"
        );
    };
    let base = || {
        let f = repo();
        f.write("a.txt", "one\n");
        f.commit_all("init");
        f
    };

    let f = base();
    let elsewhere = f.dir.path().join("elsewhere.git");
    fs::rename(f.git_dir(), &elsewhere).unwrap();
    fs::write(
        f.root.join(".git"),
        format!("gitdir: {}\n", elsewhere.display()),
    )
    .unwrap();
    refused(&f, "a gitdir file");

    let f = base();
    let elsewhere = f.dir.path().join("elsewhere.git");
    fs::rename(f.git_dir(), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, f.root.join(".git")).unwrap();
    refused(&f, "a linked .git");

    for name in [
        "objects/info/alternates",
        "objects/info/http-alternates",
        "commondir",
    ] {
        let f = base();
        fs::write(f.git_dir().join(name), "/somewhere/else/objects\n").unwrap();
        refused(&f, name);
    }

    let f = base();
    let refs = f.git_dir().join("refs");
    let moved = f.dir.path().join("refs");
    fs::rename(&refs, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &refs).unwrap();
    refused(&f, "a linked refs folder");

    let f = base();
    let heads = f.git_dir().join("refs/heads/main");
    fs::remove_file(&heads).unwrap();
    std::os::unix::fs::symlink(f.dir.path().join("x"), &heads).unwrap();
    refused(&f, "a linked branch");

    let f = base();
    let other = f.dir.path().join("other");
    fs::create_dir(&other).unwrap();
    f.repo
        .config()
        .unwrap()
        .set_str("core.worktree", other.to_str().unwrap())
        .unwrap();
    refused(&f, "core.worktree");

    let f = base();
    f.repo
        .config()
        .unwrap()
        .set_bool("core.bare", true)
        .unwrap();
    refused(&f, "core.bare");
}

/// A folder of the project swapped for a link out of it: a checkout never writes through it.
#[test]
fn checkout_never_writes_through_symlink() {
    let f = repo();
    f.write("src/a.txt", "main\n");
    f.commit_all("init");
    f.branch("feature");
    f.switch("feature");
    f.write("src/a.txt", "feature\n");
    f.write("src/b.txt", "new on feature\n");
    f.commit_all("feature");
    f.switch("main");
    let outside = f.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("a.txt"), "main\n").unwrap();
    fs::remove_dir_all(f.root.join("src")).unwrap();
    std::os::unix::fs::symlink("../outside", f.root.join("src")).unwrap();
    let mut ws = f.workspace();
    let error = ws.git_checkout("feature").unwrap_err();
    assert_eq!(error.code(), Code::UnsafeRepo, "{error:?}");
    assert_eq!(paths(&error), ["src"]);
    assert_eq!(fs::read_to_string(outside.join("a.txt")).unwrap(), "main\n");
    assert!(!outside.join("b.txt").exists());
    assert_eq!(ws.git_status().unwrap().branch.as_deref(), Some("main"));
}

/// `src` swapped for a link to a folder outside the project: (1) between two calls, (2) inside
/// one call, after its checks and before it reads or writes the file. Nothing outside the
/// project is read into the repository or written, and the call is `unsafeRepo`.
#[test]
fn a_folder_swapped_for_a_link_is_never_followed() {
    let f = repo();
    f.write("src/a.txt", "main\n");
    f.commit_all("init");
    f.branch("feature");
    f.switch("feature");
    f.write("src/a.txt", "feature\n");
    f.commit_all("feature");
    f.switch("main");
    f.write("src/a.txt", "edited\n");
    let outside = f.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("a.txt"), "secret\n").unwrap();
    let secret = git2::Oid::hash_object(git2::ObjectType::Blob, b"secret\n").unwrap();
    let root = f.root.clone();
    let swap = move || {
        if fs::symlink_metadata(root.join("src")).is_ok_and(|m| m.is_dir()) {
            fs::rename(root.join("src"), root.join("src-away")).unwrap();
            std::os::unix::fs::symlink("../outside", root.join("src")).unwrap();
        }
    };
    let unswap = |f: &support::Fixture| {
        fs::remove_file(f.root.join("src")).unwrap();
        fs::rename(f.root.join("src-away"), f.root.join("src")).unwrap();
    };
    let mut ws = f.workspace();
    assert_eq!(hunks(&ws, "src/a.txt", false), 1);

    // Between calls.
    swap();
    for (what, error) in [
        ("diff", ws.git_diff("src/a.txt", false).map(drop)),
        ("stage", ws.git_stage("src/a.txt", None).map(drop)),
        (
            "stash",
            ws.git_stash(StashOp::Push {
                message: None,
                include_untracked: false,
            })
            .map(drop),
        ),
    ] {
        let error = error.unwrap_err();
        assert_eq!(error.code(), Code::UnsafeRepo, "{what}: {error:?}");
        assert_eq!(paths(&error), ["src"], "{what}");
    }
    assert!(
        !f.repo.odb().unwrap().exists(secret),
        "the outside file was never read in"
    );
    unswap(&f);

    // Inside one call, after its checks: the read or write that follows refuses.
    for step in ["git-read", "git-write"] {
        let swap = swap.clone();
        senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
            if at == step {
                swap();
            }
        })));
        let result = if step == "git-read" {
            ws.git_stage("src/a.txt", None).map(drop)
        } else {
            f.write("src/a.txt", "main\n");
            ws.git_checkout("feature").map(drop)
        };
        senko_code_engine::hooks::__set_hook(None);
        let error = result.unwrap_err();
        assert_eq!(error.code(), Code::UnsafeRepo, "{step}: {error:?}");
        assert_eq!(
            fs::read_to_string(outside.join("a.txt")).unwrap(),
            "secret\n",
            "{step}"
        );
        assert!(!f.repo.odb().unwrap().exists(secret), "{step}");
        unswap(&f);
    }
    assert_eq!(ws.git_status().unwrap().branch.as_deref(), Some("main"));
    assert_eq!(
        fs::read_dir(&outside).unwrap().count(),
        1,
        "nothing written outside"
    );
}

/// Diffs never load a file over `MAX_TEXT_BYTES`: it is shown as binary, and stages whole.
#[test]
fn files_over_the_text_cap_diff_as_binary() {
    let f = repo();
    let line = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n";
    let big = line.repeat((MAX_TEXT_BYTES as usize) / line.len() + 1);
    assert!(big.len() as u64 > MAX_TEXT_BYTES && (big.len() as u64) < MAX_TEXT_BYTES + 100);
    f.write("small.txt", "one\n");
    f.commit_all("init");
    f.write("big.txt", &big);
    f.write("small.txt", &big);
    let mut ws = f.workspace();
    for path in ["big.txt", "small.txt"] {
        let diff = ws.git_diff(path, false).unwrap();
        assert!(diff.binary && diff.hunks.is_empty(), "{path}");
        assert_eq!(
            code(ws.git_stage(path, Some(&["x".into()]))),
            Code::StaleHunk,
            "{path}"
        );
        ws.git_stage(path, None).unwrap();
        let staged = ws.git_diff(path, true).unwrap();
        assert!(staged.binary && staged.hunks.is_empty(), "staged {path}");
    }
    // Just under the cap, it is text.
    f.write("under.txt", &big[..big.len() - 2 * line.len()]);
    let under = ws.git_diff("under.txt", false).unwrap();
    assert!(!under.binary && under.hunks.len() == 1 && under.truncated);
}

/// Every snapshot of the working folder that matters to these tests: path → bytes, `.git`
/// excluded only below its `objects`, `logs` and `refs` (which git itself writes).
fn snapshot(root: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fn walk(
        dir: &std::path::Path,
        base: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, Vec<u8>>,
    ) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if [".git/objects", ".git/logs", ".git/refs", ".git/index"]
                .iter()
                .any(|p| rel.starts_with(p))
            {
                continue;
            }
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                walk(&path, base, out);
            } else if kind.is_symlink() {
                out.insert(
                    rel,
                    fs::read_link(&path)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                        .into_bytes(),
                );
            } else {
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// A tree crafted byte for byte with a name git refuses: checkout and stash apply refuse it
/// (`unsafeRepo`, with the path) before writing anything.
#[test]
fn crafted_tree_paths_are_refused_before_any_write() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.write("sub/b.txt", "b\n");
    f.commit_all("init");
    let hook = f.repo.blob(b"#!/bin/sh\necho pwned\n").unwrap();
    let config = f.repo.blob(b"[core]\n\thooksPath = /tmp\n").unwrap();
    let dir = |name: &[u8], id| f.raw_tree(&[(0o100644, name, id)]);
    let forms: Vec<(&str, Vec<u8>, git2::Oid)> = vec![
        (".git/config", b".git".to_vec(), dir(b"config", config)),
        (".GIT/config", b".GIT".to_vec(), dir(b"config", config)),
        (".Git/hooks", b".Git".to_vec(), dir(b"hooks", hook)),
        ("git~1/config", b"git~1".to_vec(), dir(b"config", config)),
        ("GIT~1/config", b"GIT~1".to_vec(), dir(b"config", config)),
        (".git./config", b".git.".to_vec(), dir(b"config", config)),
        (".git /config", b".git ".to_vec(), dir(b"config", config)),
        (
            ".git. . /config",
            b".git. . ".to_vec(),
            dir(b"config", config),
        ),
        (
            ".git::$INDEX_ALLOCATION/config",
            b".git::$INDEX_ALLOCATION".to_vec(),
            dir(b"config", config),
        ),
        (
            ".g\u{200c}it/config",
            ".g\u{200c}it".as_bytes().to_vec(),
            dir(b"config", config),
        ),
        (
            "\u{feff}.git/config",
            "\u{feff}.git".as_bytes().to_vec(),
            dir(b"config", config),
        ),
        (
            ".gi\u{200d}t/config",
            ".gi\u{200d}t".as_bytes().to_vec(),
            dir(b"config", config),
        ),
        ("..", b"..".to_vec(), dir(b"x", hook)),
        (".", b".".to_vec(), dir(b"x", hook)),
        ("a\\b", b"a\\b".to_vec(), hook),
    ];
    let mut ws = f.workspace();
    for (shown, name, id) in &forms {
        let mode = if *id == hook { 0o100644 } else { 0o040000 };
        let mut entries: Vec<(u32, Vec<u8>, git2::Oid)> = f.head_entries();
        entries.push((mode, name.clone(), *id));
        // The same entry one folder down, in `sub/` (a nested repository's .git).
        let refs: Vec<(u32, &[u8], git2::Oid)> = entries
            .iter()
            .map(|(m, n, i)| (*m, n.as_slice(), *i))
            .collect();
        let top = f.raw_tree(&refs);
        let before = snapshot(&f.root);
        f.commit_tree("refs/heads/evil", top, "evil");
        let error = ws.git_checkout("evil").unwrap_err();
        assert_eq!(
            error.code(),
            Code::UnsafeRepo,
            "checkout {shown}: {error:?}"
        );
        assert!(!paths(&error).is_empty(), "{shown}");
        assert_eq!(
            snapshot(&f.root),
            before,
            "checkout {shown}: nothing written"
        );
        assert_eq!(ws.git_status().unwrap().branch.as_deref(), Some("main"));
    }
    // One level down, and stash apply of a crafted entry (its tree and its untracked tree).
    let sub_tree = f.raw_tree(&[
        (0o100644, b"b.txt", f.repo.blob(b"b\n").unwrap()),
        (0o040000, b".git", dir(b"hooks", hook)),
    ]);
    let mut entries = f.head_entries();
    entries.retain(|(_, n, _)| n != b"sub");
    entries.push((0o040000, b"sub".to_vec(), sub_tree));
    let refs: Vec<(u32, &[u8], git2::Oid)> = entries
        .iter()
        .map(|(m, n, i)| (*m, n.as_slice(), *i))
        .collect();
    let nested = f.raw_tree(&refs);
    let before = snapshot(&f.root);
    f.commit_tree("refs/heads/nested", nested, "nested");
    assert_eq!(
        code(ws.git_checkout("nested")),
        Code::UnsafeRepo,
        "sub/.git/hooks"
    );
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let head = f.repo.head().unwrap().peel_to_commit().unwrap();
    let index_commit = f
        .repo
        .commit(None, &sig, &sig, "index", &head.tree().unwrap(), &[&head])
        .unwrap();
    let index_commit = f.repo.find_commit(index_commit).unwrap();
    let untracked = f
        .repo
        .find_tree(f.raw_tree(&[(0o040000, b".git", dir(b"config", config))]))
        .unwrap();
    let untracked = f
        .repo
        .commit(None, &sig, &sig, "untracked", &untracked, &[])
        .unwrap();
    let untracked = f.repo.find_commit(untracked).unwrap();
    for (tree, parents) in [
        (nested, vec![&head, &index_commit]),
        (head.tree_id(), vec![&head, &index_commit, &untracked]),
    ] {
        let tree = f.repo.find_tree(tree).unwrap();
        let stash = f
            .repo
            .commit(None, &sig, &sig, "WIP on main: evil", &tree, &parents)
            .unwrap();
        f.repo.reference_ensure_log("refs/stash").unwrap();
        f.repo
            .reference("refs/stash", stash, true, "WIP on main: evil")
            .unwrap();
        for op in [StashOp::Apply(0), StashOp::Pop(0)] {
            let error = ws.git_stash(op).unwrap_err();
            assert_eq!(error.code(), Code::UnsafeRepo, "{error:?}");
            assert_eq!(snapshot(&f.root), before, "stash: nothing written");
        }
        ws.git_stash(StashOp::Drop(0)).unwrap();
    }
}

/// A folder that becomes a file while it holds an ignored file: refused before the first
/// write, as git does, with the ignored file named; nothing changes.
#[test]
fn checkout_plans_every_obstacle_before_writing() {
    let f = repo();
    f.write(".gitignore", "*.o\n");
    f.write("lib/a.c", "int a;\n");
    f.write("z.txt", "main\n");
    f.commit_all("init");
    f.branch("x");
    f.switch("x");
    fs::remove_dir_all(f.root.join("lib")).unwrap();
    f.write("lib", "now a file\n");
    f.write("z.txt", "x\n");
    f.commit_all("lib is a file");
    f.switch("main");
    f.write("lib/a.o", "object\n");
    let mut ws = f.workspace();
    let before = snapshot(&f.root);
    let error = ws.git_checkout("x").unwrap_err();
    assert_eq!(error.code(), Code::Conflict, "{error:?}");
    assert_eq!(paths(&error), ["lib/a.o"]);
    assert_eq!(snapshot(&f.root), before, "nothing written");
    assert!(
        ws.git_status().unwrap().files.is_empty(),
        "index and HEAD untouched"
    );
    // Without the ignored file it switches, and back.
    fs::remove_file(f.root.join("lib/a.o")).unwrap();
    ws.git_checkout("x").unwrap();
    assert_eq!(f.read("lib"), "now a file\n");
    ws.git_checkout("main").unwrap();
    assert_eq!(f.read("lib/a.c"), "int a;\n");
    assert!(ws.git_status().unwrap().files.is_empty());
}

/// A write that fails partway: the change is undone back to the starting tree. When the undo
/// fails too, `checkoutIncomplete` names what is left, and checking out either side again
/// finishes the job.
#[test]
fn a_failure_partway_rolls_back_or_reports_incomplete() {
    let f = repo();
    f.write("a.txt", "main a\n");
    f.write("m/b.txt", "main b\n");
    f.write("z/c.txt", "main c\n");
    f.commit_all("init");
    f.branch("x");
    f.switch("x");
    f.write("a.txt", "x a\n");
    f.write("m/b.txt", "x b\n");
    f.write("z/c.txt", "x c\n");
    f.write("z/new.txt", "x new\n");
    f.commit_all("x");
    f.switch("main");
    let mut ws = f.workspace();
    let state = f.dir.path().join("state");
    fs::create_dir(&state).unwrap();
    ws.set_git_state(Some(state.clone()));
    let before = snapshot(&f.root);
    let outside = f.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let root = f.root.clone();
    // `m` and `z` are swapped for links once a.txt and m/b.txt are written: z's writes are
    // refused, and so is the undo of m/b.txt unless they are put back first.
    let swap_z = move |root: &std::path::Path| {
        for dir in ["m", "z"] {
            if fs::symlink_metadata(root.join(dir)).is_ok_and(|m| m.is_dir()) {
                fs::rename(root.join(dir), root.join(format!("{dir}-away"))).unwrap();
                std::os::unix::fs::symlink("../outside", root.join(dir)).unwrap();
            }
        }
    };
    let unswap_z = |root: &std::path::Path| {
        for dir in ["m", "z"] {
            fs::remove_file(root.join(dir)).unwrap();
            fs::rename(root.join(format!("{dir}-away")), root.join(dir)).unwrap();
        }
    };
    // (1) Undone: the swap happens, then is reverted before the undo runs.
    let hook_root = root.clone();
    let mut writes = 0;
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "git-write-file" {
            writes += 1;
            if writes == 3 {
                swap_z(&hook_root);
            }
        }
        if at == "git-rollback" {
            unswap_z(&hook_root);
        }
    })));
    let error = ws.git_checkout("x").unwrap_err();
    senko_code_engine::hooks::__set_hook(None);
    assert_eq!(error.code(), Code::UnsafeRepo, "{error:?}");
    assert_eq!(
        snapshot(&f.root),
        before,
        "rolled back to the starting tree"
    );
    assert!(ws.git_status().unwrap().files.is_empty());
    assert_eq!(ws.git_status().unwrap().branch.as_deref(), Some("main"));

    // (2) The undo fails too: incomplete, with what is left; either checkout then works.
    let hook_root = root.clone();
    let mut writes = 0;
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "git-write-file" {
            writes += 1;
            if writes == 3 {
                swap_z(&hook_root);
            }
        }
    })));
    let error = ws.git_checkout("x").unwrap_err();
    senko_code_engine::hooks::__set_hook(None);
    assert_eq!(error.code(), Code::CheckoutIncomplete, "{error:?}");
    assert_eq!(paths(&error), ["m/b.txt"]);
    assert_eq!(
        fs::read_dir(state.join("git-checkout")).unwrap().count(),
        1,
        "recorded in stateDir"
    );
    assert!(
        !f.git_dir().join("senko-checkout-incomplete").exists(),
        "nothing in .git"
    );
    assert_eq!(
        fs::read_dir(&outside).unwrap().count(),
        0,
        "nothing written outside"
    );
    unswap_z(&root);
    ws.git_checkout("main").unwrap();
    assert_eq!(snapshot(&f.root), before, "back to main");
    assert!(ws.git_status().unwrap().files.is_empty());
    // Again, then forward to x.
    let hook_root = root.clone();
    let mut writes = 0;
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "git-write-file" {
            writes += 1;
            if writes == 3 {
                swap_z(&hook_root);
            }
        }
    })));
    assert_eq!(code(ws.git_checkout("x")), Code::CheckoutIncomplete);
    senko_code_engine::hooks::__set_hook(None);
    unswap_z(&root);
    ws.git_checkout("x").unwrap();
    assert_eq!(f.read("z/new.txt"), "x new\n");
    assert_eq!(f.read("a.txt"), "x a\n");
    let status = ws.git_status().unwrap();
    assert_eq!(status.branch.as_deref(), Some("x"));
    assert!(status.files.is_empty(), "{:?}", status.files);
}

/// A submodule's gitlink rides through a checkout in the index (its folder left alone), so the
/// next commit keeps it.
#[test]
fn checkout_keeps_submodule_gitlinks() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    let pointer = git2::Oid::from_str("1234567890abcdef1234567890abcdef12345678").unwrap();
    let moved = git2::Oid::from_str("abcdefabcdefabcdefabcdefabcdefabcdefabcd").unwrap();
    let with = |id| {
        let mut entries = f.head_entries();
        entries.retain(|(_, n, _)| n != b"vendor");
        let vendor = f.raw_tree(&[(0o160000, b"lib", id)]);
        entries.push((0o040000, b"vendor".to_vec(), vendor));
        let refs: Vec<(u32, &[u8], git2::Oid)> = entries
            .iter()
            .map(|(m, n, i)| (*m, n.as_slice(), *i))
            .collect();
        f.raw_tree(&refs)
    };
    let tree = with(pointer);
    f.commit_tree("refs/heads/sub", tree, "add submodule");
    let mut ws = f.workspace();
    ws.git_checkout("sub").unwrap();
    let gitlink = |ws: &Workspace| {
        let repo = git2::Repository::open(&f.root).unwrap();
        let index = repo.index().unwrap();
        let _ = ws;
        index
            .get_path(std::path::Path::new("vendor/lib"), 0)
            .map(|e| (e.mode, e.id))
    };
    assert_eq!(gitlink(&ws), Some((0o160000, pointer)));
    assert!(
        ws.git_status().unwrap().files.is_empty(),
        "{:?}",
        ws.git_status().unwrap().files
    );
    f.write("a.txt", "two\n");
    ws.git_stage("a.txt", None).unwrap();
    let oid = ws.git_commit("Change a", &ada()).unwrap();
    let commit = f
        .repo
        .find_commit(git2::Oid::from_str(&oid).unwrap())
        .unwrap();
    let entry = commit
        .tree()
        .unwrap()
        .get_path(std::path::Path::new("vendor/lib"))
        .unwrap();
    assert_eq!(
        (entry.filemode(), entry.id()),
        (0o160000, pointer),
        "the commit keeps it"
    );
    // The pointer moves with a branch switch; removing it leaves the index, not the folder.
    fs::create_dir_all(f.root.join("vendor/lib")).unwrap();
    fs::write(f.root.join("vendor/lib/inside.txt"), "submodule files\n").unwrap();
    ws.git_branch_create("moved", None, false).unwrap();
    let moved_tree = with(moved);
    let mut index = f.repo.index().unwrap();
    let _ = &mut index;
    f.commit_tree("refs/heads/moved", moved_tree, "move submodule");
    ws.git_checkout("moved").unwrap();
    assert_eq!(gitlink(&ws), Some((0o160000, moved)));
    ws.git_checkout("main").unwrap();
    assert_eq!(gitlink(&ws), None);
    assert_eq!(
        f.read("vendor/lib/inside.txt"),
        "submodule files\n",
        "the folder is left alone"
    );
}

/// Two branches, `main` and `x`, differing in `a.txt`, `m/b.txt`, `z/c.txt` and `z/new.txt`.
fn two_branches() -> support::Fixture {
    let f = repo();
    f.write("a.txt", "main a\n");
    f.write("m/b.txt", "main b\n");
    f.write("z/c.txt", "main c\n");
    f.commit_all("init");
    f.branch("x");
    f.switch("x");
    f.write("a.txt", "x a\n");
    f.write("m/b.txt", "x b\n");
    f.write("z/c.txt", "x c\n");
    f.write("z/new.txt", "x new\n");
    f.commit_all("x");
    f.switch("main");
    f
}

/// Checks out `x` with `m` and `z` swapped for links at the third file write, so the write and
/// its undo fail: `checkoutIncomplete` with `m/b.txt` left at x's version. Puts them back after.
fn make_incomplete(f: &support::Fixture, ws: &mut Workspace) {
    fs::create_dir_all(f.dir.path().join("outside")).unwrap();
    let root = f.root.clone();
    let mut writes = 0;
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "git-write-file" {
            writes += 1;
            if writes == 3 {
                for dir in ["m", "z"] {
                    fs::rename(root.join(dir), root.join(format!("{dir}-away"))).unwrap();
                    std::os::unix::fs::symlink("../outside", root.join(dir)).unwrap();
                }
            }
        }
    })));
    let error = ws.git_checkout("x").unwrap_err();
    senko_code_engine::hooks::__set_hook(None);
    assert_eq!(error.code(), Code::CheckoutIncomplete, "{error:?}");
    assert_eq!(paths(&error), ["m/b.txt"]);
    for dir in ["m", "z"] {
        fs::remove_file(f.root.join(dir)).unwrap();
        fs::rename(f.root.join(format!("{dir}-away")), f.root.join(dir)).unwrap();
    }
}

fn staged(f: &support::Fixture, path: &str) -> Option<git2::Oid> {
    let repo = git2::Repository::open(&f.root).unwrap();
    let index = repo.index().unwrap();
    index.get_path(std::path::Path::new(path), 0).map(|e| e.id)
}

fn with_state(f: &support::Fixture) -> (Workspace, std::path::PathBuf) {
    let mut ws = f.workspace();
    let state = f.dir.path().join("state");
    fs::create_dir_all(&state).unwrap();
    ws.set_git_state(Some(state.clone()));
    (ws, state)
}

fn records(state: &std::path::Path) -> usize {
    fs::read_dir(state.join("git-checkout")).map_or(0, |d| d.count())
}

/// A `.git/senko-checkout-incomplete` made by anyone has no effect: the next checkout refuses
/// as usual and staged work survives.
#[test]
fn a_planted_incomplete_marker_changes_nothing() {
    let f = two_branches();
    let (mut ws, _state) = with_state(&f);
    f.write("notes.md", "staged only\n");
    ws.git_stage("notes.md", None).unwrap();
    f.write("a.txt", "staged edit\n");
    ws.git_stage("a.txt", None).unwrap();
    fs::write(f.git_dir().join("senko-checkout-incomplete"), "").unwrap();
    let error = ws.git_checkout("x").unwrap_err();
    assert_eq!(error.code(), Code::Conflict, "{error:?}");
    assert_eq!(paths(&error), ["a.txt"]);
    assert_eq!(f.read("notes.md"), "staged only\n");
    assert_eq!(f.read("a.txt"), "staged edit\n");
    assert!(staged(&f, "notes.md").is_some(), "still staged");
    // Checking out the branch it is on keeps it all too.
    ws.git_checkout("main").unwrap();
    assert!(staged(&f, "notes.md").is_some());
    assert_eq!(f.read("a.txt"), "staged edit\n");
}

/// A recorded incomplete checkout no longer matching the repository (a recorded path staged
/// again, or HEAD moved) is discarded: checkout behaves as with no record (an honoured record
/// would put m/b.txt back to main's version).
#[test]
fn a_stale_incomplete_record_is_discarded() {
    for how in ["restaged", "head moved"] {
        let f = two_branches();
        let (mut ws, state) = with_state(&f);
        make_incomplete(&f, &mut ws);
        assert_eq!(records(&state), 1, "{how}");
        if how == "restaged" {
            f.write("m/b.txt", "something else\n");
            ws.git_stage("m/b.txt", None).unwrap();
        } else {
            f.repo.set_head("refs/heads/x").unwrap();
        }
        ws.git_checkout("main").unwrap();
        assert_eq!(records(&state), 0, "{how}: discarded");
        if how == "restaged" {
            assert_eq!(
                f.read("m/b.txt"),
                "something else\n",
                "the staged work stays"
            );
            assert_eq!(
                staged(&f, "m/b.txt"),
                Some(git2::Oid::hash_object(git2::ObjectType::Blob, b"something else\n").unwrap())
            );
        }
    }
}

/// Recovering is lenient for the recorded paths only: staged work elsewhere stays, and still
/// guards what the target changes.
#[test]
fn recovery_keeps_staged_work_outside_the_recorded_paths() {
    let f = two_branches();
    let (mut ws, state) = with_state(&f);
    make_incomplete(&f, &mut ws);
    f.write("extra.txt", "new and staged\n");
    ws.git_stage("extra.txt", None).unwrap();
    f.write("a.txt", "staged a\n");
    ws.git_stage("a.txt", None).unwrap();
    // To x: a.txt is a staged change x would overwrite.
    let error = ws.git_checkout("x").unwrap_err();
    assert_eq!(error.code(), Code::Conflict);
    assert_eq!(paths(&error), ["a.txt"]);
    assert_eq!(records(&state), 1, "a refusal keeps the record");
    // Back to main: only m/b.txt changes; the staged work stays.
    ws.git_checkout("main").unwrap();
    assert_eq!(f.read("m/b.txt"), "main b\n");
    assert_eq!(f.read("a.txt"), "staged a\n");
    assert_eq!(f.read("extra.txt"), "new and staged\n");
    assert!(staged(&f, "extra.txt").is_some());
    assert_eq!(records(&state), 0, "cleared");
}

/// Without a state folder an incomplete checkout is reported and nothing is remembered: the
/// next checkout is an ordinary one (back to main, the branch it is on, changes nothing).
#[test]
fn without_a_state_folder_nothing_is_remembered() {
    let f = two_branches();
    let mut ws = f.workspace();
    make_incomplete(&f, &mut ws);
    assert!(!f.git_dir().join("senko-checkout-incomplete").exists());
    ws.git_checkout("main").unwrap();
    assert_eq!(f.read("m/b.txt"), "x b\n", "no recovery without a record");
}

/// Task 10 (agent commit cards): a dry run reports the tree, parents and files the commit
/// would get and commits nothing; a commit with `expectTree` / `expectParents` goes only for
/// exactly that tree on exactly those parents, else `stale` and nothing is committed.
#[test]
fn commit_preview_reports_and_commits_nothing() {
    use senko_code_engine::git::CommitExpect;
    let f = repo();
    f.write("a.txt", "one\n");
    let head = f.commit_all("init");
    f.write("a.txt", "two\n");
    f.write("b.txt", "bee\n");
    let mut ws = f.workspace();
    assert_eq!(
        code(ws.git_commit_preview("x", &ada())),
        Code::NothingToCommit
    );
    ws.git_stage("a.txt", None).unwrap();
    ws.git_stage("b.txt", None).unwrap();
    let preview = ws.git_commit_preview("Change", &ada()).unwrap();
    assert_eq!(preview.tree.len(), 40);
    assert_eq!(preview.parents, vec![head.to_string()]);
    let files: Vec<(&str, GitChange)> = preview
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.change))
        .collect();
    assert_eq!(
        files,
        [("a.txt", GitChange::Modified), ("b.txt", GitChange::Added)]
    );
    assert!(!preview.truncated);
    assert_eq!(
        ws.git_status().unwrap().head,
        Some(head.to_string()),
        "a dry run commits nothing"
    );
    // The same checks as the commit itself.
    assert_eq!(code(ws.git_commit_preview(" ", &ada())), Code::BadRequest);

    // The index moves after the card was made: the shown tree is stale, nothing committed.
    f.write("b.txt", "changed after the card\n");
    ws.git_stage("b.txt", None).unwrap();
    let shown = CommitExpect {
        tree: Some(preview.tree.clone()),
        parents: Some(preview.parents.clone()),
        branch: None,
    };
    assert_eq!(
        code(ws.git_commit_expecting("Change", &ada(), &shown)),
        Code::Stale
    );
    assert_eq!(ws.git_status().unwrap().head, Some(head.to_string()));

    // Shown again, it goes, and the commit has exactly the shown tree and parents.
    let again = ws.git_commit_preview("Change", &ada()).unwrap();
    assert_ne!(again.tree, preview.tree);
    let expect = CommitExpect {
        tree: Some(again.tree.clone()),
        parents: Some(again.parents.clone()),
        branch: None,
    };
    let oid = ws.git_commit_expecting("Change", &ada(), &expect).unwrap();
    let commit = f
        .repo
        .find_commit(git2::Oid::from_str(&oid).unwrap())
        .unwrap();
    assert_eq!(commit.tree_id().to_string(), again.tree);
    assert_eq!(commit.parent_id(0).unwrap(), head);
}

#[test]
fn commit_expect_parents_refuses_a_moved_head_and_bad_ids() {
    use senko_code_engine::git::CommitExpect;
    let f = repo();
    f.write("a.txt", "one\n");
    let first = f.commit_all("init");
    f.write("a.txt", "two\n");
    let mut ws = f.workspace();
    ws.git_stage("a.txt", None).unwrap();
    let preview = ws.git_commit_preview("Change", &ada()).unwrap();
    // Something moves HEAD (the agent's shell can write refs): the shown parents are stale.
    f.write("c.txt", "c\n");
    let moved = f.commit_all("moved");
    assert_ne!(moved, first);
    // The fixture's commit_all staged everything; put the index back to the shown tree.
    let tree = f
        .repo
        .find_tree(git2::Oid::from_str(&preview.tree).unwrap())
        .unwrap();
    let mut index = f.repo.index().unwrap();
    index.read_tree(&tree).unwrap();
    index.write().unwrap();
    let shown = CommitExpect {
        tree: Some(preview.tree.clone()),
        parents: Some(preview.parents.clone()),
        branch: None,
    };
    assert_eq!(
        code(ws.git_commit_expecting("Change", &ada(), &shown)),
        Code::Stale
    );
    assert_eq!(ws.git_status().unwrap().head, Some(moved.to_string()));
    for bad in ["", "abc", &"g".repeat(40)] {
        let expect = CommitExpect {
            tree: Some(bad.to_string()),
            parents: None,
            branch: None,
        };
        assert_eq!(
            code(ws.git_commit_expecting("Change", &ada(), &expect)),
            Code::BadRequest,
            "{bad:?}"
        );
    }
    // No expectation at all is today's commit.
    let none = CommitExpect::default();
    assert!(ws.git_commit_expecting("Change", &ada(), &none).is_ok());
}

// ---- Phase 4 final fix wave ----

/// The index the agent's shell rewrote: entries the person expects, and a cached-tree (`TREE`)
/// extension naming another tree. Status, the staged diff, the dry run and the commit all go
/// by the entries; the cache is never taken for the committed tree.
#[test]
fn commit_builds_the_tree_from_the_entries_never_the_cached_tree() {
    let f = repo();
    f.write("a.txt", "one\n");
    let head = f.commit_all("init");
    f.write("a.txt", "two\n");
    let mut ws = f.workspace();
    ws.git_stage("a.txt", None).unwrap();
    // A valid cache for the real staged tree, written by libgit2 itself.
    let mut index = f.repo.index().unwrap();
    index.read(true).unwrap();
    let real = index.write_tree().unwrap();
    index.write().unwrap();
    // The planted tree: same shape (one file at the root), other content.
    let evil_blob = f.repo.blob(b"planted by the agent\n").unwrap();
    let evil = f.raw_tree(&[(0o100644, b"a.txt", evil_blob)]);
    let path = f.git_dir().join("index");
    let mut bytes = fs::read(&path).unwrap();
    let at: Vec<usize> = bytes
        .windows(20)
        .enumerate()
        .filter(|(_, w)| *w == real.as_bytes())
        .map(|(i, _)| i)
        .collect();
    assert_eq!(at.len(), 1, "the root tree id is in the cache once");
    bytes[at[0]..at[0] + 20].copy_from_slice(evil.as_bytes());
    // A zero trailer: libgit2 reads it unchecked (index.skipHash).
    let len = bytes.len();
    bytes[len - 20..].fill(0);
    fs::write(&path, &bytes).unwrap();
    let mut planted = git2::Index::open(&path).unwrap();
    assert_eq!(
        planted.write_tree_to(&f.repo).unwrap(),
        evil,
        "libgit2 takes the planted cache as is"
    );

    let status = ws.git_status().unwrap();
    assert_eq!(status.files[0].index, GitChange::Modified);
    let preview = ws.git_commit_preview("Two", &ada()).unwrap();
    assert_eq!(
        preview.tree,
        real.to_string(),
        "the dry run goes by the entries"
    );
    let oid = ws.git_commit("Two", &ada()).unwrap();
    let commit = f
        .repo
        .find_commit(git2::Oid::from_str(&oid).unwrap())
        .unwrap();
    assert_eq!(commit.tree_id(), real, "the commit goes by the entries");
    assert_eq!(commit.parent_id(0).unwrap(), head);
}

/// A stash push takes the index's entries too, never the cached tree.
#[test]
fn stash_builds_the_index_tree_from_the_entries() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    f.write("a.txt", "two\n");
    let mut ws = f.workspace();
    ws.git_stage("a.txt", None).unwrap();
    let mut index = f.repo.index().unwrap();
    index.read(true).unwrap();
    let real = index.write_tree().unwrap();
    index.write().unwrap();
    let evil_blob = f.repo.blob(b"planted\n").unwrap();
    let evil = f.raw_tree(&[(0o100644, b"a.txt", evil_blob)]);
    let path = f.git_dir().join("index");
    let mut bytes = fs::read(&path).unwrap();
    let at = bytes
        .windows(20)
        .position(|w| w == real.as_bytes())
        .unwrap();
    bytes[at..at + 20].copy_from_slice(evil.as_bytes());
    let len = bytes.len();
    bytes[len - 20..].fill(0);
    fs::write(&path, &bytes).unwrap();
    ws.git_stash(StashOp::Push {
        message: None,
        include_untracked: false,
    })
    .unwrap();
    let stash = f
        .repo
        .find_reference("refs/stash")
        .unwrap()
        .peel_to_commit()
        .unwrap();
    assert_eq!(
        stash.parent(1).unwrap().tree_id(),
        real,
        "the stash's index commit holds the entries"
    );
}

/// The commit is made only on the branch the person was shown: the agent's shell can point
/// HEAD at another branch at the same commit between the card and the tap.
#[test]
fn commit_expect_branch_refuses_another_branch() {
    use senko_code_engine::git::CommitExpect;
    let f = repo();
    f.write("a.txt", "one\n");
    let head = f.commit_all("init");
    f.branch("release");
    f.write("a.txt", "two\n");
    let mut ws = f.workspace();
    ws.git_stage("a.txt", None).unwrap();
    let preview = ws.git_commit_preview("Two", &ada()).unwrap();
    assert_eq!(preview.branch.as_deref(), Some("main"));
    let shown = CommitExpect {
        tree: Some(preview.tree.clone()),
        parents: Some(preview.parents.clone()),
        branch: Some("main".into()),
    };
    // Same commit, same tree, another branch.
    f.repo.set_head("refs/heads/release").unwrap();
    assert_eq!(
        code(ws.git_commit_expecting("Two", &ada(), &shown)),
        Code::Stale
    );
    assert_eq!(f.repo.refname_to_id("refs/heads/release").unwrap(), head);
    // Detached at the same commit: stale too.
    f.repo.set_head_detached(head).unwrap();
    assert_eq!(
        code(ws.git_commit_expecting("Two", &ada(), &shown)),
        Code::Stale
    );
    for bad in ["", "-x", "a\nb"] {
        let expect = CommitExpect {
            branch: Some(bad.into()),
            ..CommitExpect::default()
        };
        assert_eq!(
            code(ws.git_commit_expecting("Two", &ada(), &expect)),
            Code::BadRequest,
            "{bad:?}"
        );
    }
    f.repo.set_head("refs/heads/main").unwrap();
    ws.git_commit_expecting("Two", &ada(), &shown).unwrap();
}

/// While a merge is in progress (here one started outside Senko) checkout, branch create with
/// checkout, and stash push, pop and apply refuse `merging` and change nothing.
#[test]
fn checkout_and_stash_refuse_while_merging() {
    let f = repo();
    f.write("a.txt", "one\n");
    let head = f.commit_all("init");
    f.branch("other");
    f.write("a.txt", "two\n");
    let mut ws = f.workspace();
    ws.git_stash(StashOp::Push {
        message: None,
        include_untracked: false,
    })
    .unwrap();
    f.write("b.txt", "local\n");
    fs::write(f.git_dir().join("MERGE_HEAD"), format!("{head}\n")).unwrap();
    assert_eq!(code(ws.git_checkout("other")), Code::Merging);
    assert_eq!(
        code(ws.git_branch_create("topic", None, true)),
        Code::Merging
    );
    assert!(
        f.repo
            .find_branch("topic", git2::BranchType::Local)
            .is_err()
    );
    for op in [
        StashOp::Push {
            message: None,
            include_untracked: true,
        },
        StashOp::Pop(0),
        StashOp::Apply(0),
    ] {
        assert_eq!(code(ws.git_stash(op.clone())), Code::Merging, "{op:?}");
    }
    assert_eq!(f.read("b.txt"), "local\n");
    assert_eq!(f.read("a.txt"), "one\n");
    assert_eq!(
        f.repo.head().unwrap().name().unwrap(),
        "refs/heads/main",
        "HEAD stays"
    );
    // List and drop still work; so does a branch made without checkout.
    assert!(ws.git_stash(StashOp::List).is_ok());
    ws.git_branch_create("later", None, false).unwrap();
    // Once the merge state goes, they work again.
    ws.git_discard_outside_merge().unwrap();
    ws.git_checkout("other").unwrap();
}

/// Text read from commits and the stash is cut at 4 KiB on a character boundary, with a
/// marker; short text is as it was.
#[test]
fn long_commit_text_is_cut() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    let long = "é".repeat(5000); // 10,000 bytes, two per character
    let sig = git2::Signature::now(&long, &format!("{long}@example.com")).unwrap();
    let tree = f.repo.head().unwrap().peel_to_tree().unwrap();
    let parent = f.repo.head().unwrap().peel_to_commit().unwrap();
    f.repo
        .commit(
            Some("HEAD"),
            &sig,
            &sig,
            &format!("{long}\n\nbody"),
            &tree,
            &[&parent],
        )
        .unwrap();
    let ws = f.workspace();
    let log = ws.git_log(None, 0, 2).unwrap();
    let cut = &log[0];
    assert!(
        cut.summary.len() <= 4096 + "…".len(),
        "{}",
        cut.summary.len()
    );
    assert!(cut.summary.ends_with('…'));
    assert!(cut.summary.starts_with("éé"));
    // Name and email are each cut, so the whole stays under twice the cap.
    assert!(
        cut.author.len() <= 2 * (4096 + "…".len()) + 3,
        "{}",
        cut.author.len()
    );
    assert!(cut.author.contains("…"));
    assert_eq!(log[1].summary, "init", "short text unchanged");
    assert_eq!(log[1].author, "Test <test@example.com>");

    let mut ws = f.workspace();
    f.write("a.txt", "changed\n");
    ws.git_stash(StashOp::Push {
        message: Some("ü".repeat(4000)),
        include_untracked: false,
    })
    .unwrap();
    let list = ws.git_stash(StashOp::List).unwrap();
    let message = list[0]["message"].as_str().unwrap();
    assert!(message.len() <= 4096 + "…".len(), "{}", message.len());
    assert!(message.ends_with('…'));
}

/// Status lists only names that are inside the project when it answers: a folder swapped for
/// a link after libgit2 listed it fails the status (`unsafeRepo`), and a name the no-follow
/// walk does not find is left out.
#[test]
fn status_never_lists_names_through_a_swapped_link() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    f.write("z/inside.txt", "x\n");
    let outside = f.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret-name.txt"), "s").unwrap();
    let mut ws = f.workspace();
    assert_eq!(ws.git_status().unwrap().files.len(), 1);

    // Swapped for a link once libgit2 has listed it.
    let root = f.root.clone();
    let target = outside.clone();
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "status-listed" {
            fs::rename(root.join("z"), root.join("z.d")).unwrap();
            std::os::unix::fs::symlink(&target, root.join("z")).unwrap();
        }
    })));
    let swapped = ws.git_status();
    senko_code_engine::hooks::__set_hook(None);
    assert_eq!(code(swapped), Code::UnsafeRepo);

    // The other order: libgit2 listed names through the link, and the folder is back by the
    // time they are checked. Names the walk does not find are not answered.
    fs::remove_file(f.root.join("z")).unwrap();
    fs::rename(f.root.join("z.d"), f.root.join("z")).unwrap();
    let root = f.root.clone();
    senko_code_engine::hooks::__set_hook(Some(Box::new(move |at| {
        if at == "status-listed" {
            fs::remove_file(root.join("z/inside.txt")).unwrap();
        }
    })));
    let status = ws.git_status();
    senko_code_engine::hooks::__set_hook(None);
    let names: Vec<String> = status.unwrap().files.into_iter().map(|f| f.path).collect();
    assert!(names.is_empty(), "{names:?}");
}

/// A folder the agent's shell made at `.git/MERGE_HEAD` (or `MERGE_MSG`, `MERGE_MODE`) reads as
/// an outside merge; the person's Discard removes it, without following anything inside.
#[test]
fn discard_removes_a_folder_at_the_merge_state_names() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.commit_all("init");
    let outside = f.dir.path().join("keep");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept.txt"), "k").unwrap();
    fs::create_dir_all(f.git_dir().join("MERGE_HEAD/sub")).unwrap();
    std::os::unix::fs::symlink(&outside, f.git_dir().join("MERGE_HEAD/sub/link")).unwrap();
    fs::create_dir(f.git_dir().join("MERGE_MSG")).unwrap();
    let mut ws = f.workspace();
    assert!(ws.git_status().unwrap().outside_merge);
    let status = ws.git_discard_outside_merge().unwrap();
    assert!(!status.outside_merge);
    assert!(!f.git_dir().join("MERGE_HEAD").exists());
    assert!(!f.git_dir().join("MERGE_MSG").exists());
    assert_eq!(fs::read_to_string(outside.join("kept.txt")).unwrap(), "k");
}

/// Stage all / Unstage all: one call for the whole list, one status back; a refused path
/// stages nothing of the list.
#[test]
fn stage_and_unstage_many_paths_in_one_call() {
    let f = repo();
    f.write("a.txt", "one\n");
    f.write("gone.txt", "gone\n");
    f.commit_all("init");
    f.write("a.txt", "two\n");
    fs::remove_file(f.root.join("gone.txt")).unwrap();
    for i in 0..50 {
        f.write(&format!("dir/new{i}.txt"), format!("{i}\n"));
    }
    let ws = f.workspace();
    let git = ws.git();
    let mut paths: Vec<String> = vec!["a.txt".into(), "gone.txt".into()];
    paths.extend((0..50).map(|i| format!("dir/new{i}.txt")));
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let status = git.stage_paths(&refs).unwrap();
    assert_eq!(status.files.len(), 52);
    assert!(
        status
            .files
            .iter()
            .all(|f| f.index != GitChange::None && f.worktree == GitChange::None)
    );
    let status = git.unstage_paths(&refs).unwrap();
    assert!(status.files.iter().all(|f| f.index == GitChange::None));
    // One bad path refuses the whole call before anything is staged.
    let bad = ["a.txt", "../out.txt"];
    assert_eq!(code(git.stage_paths(&bad)), Code::Escapes);
    assert!(
        git.status()
            .unwrap()
            .files
            .iter()
            .all(|f| f.index == GitChange::None)
    );
    assert_eq!(code(git.stage_paths(&[])), Code::BadRequest);
}

/// T1 review m2: an address that doesn't parse cleanly is never shown (a password could ride in it): empty, kind
/// "other", which hosts never offer.
#[test]
fn odd_remote_shapes_show_nothing() {
    use senko_code_engine::git::clean_url;
    for odd in [
        "user:secret@github.com:o/r.git",
        "ssh://user:pa/ss@host/path",
        "https://user:se/cret@github.com/o/r",
    ] {
        let (url, host, kind) = clean_url(odd);
        assert!(
            !url.contains("secret") && !url.contains("pa/ss") && !url.contains("se/cret"),
            "{odd} -> {url}"
        );
        assert_eq!(
            (url.as_str(), host.as_str(), kind),
            ("", "", RemoteKind::Other),
            "{odd}"
        );
    }
    // Ordinary shapes are as before.
    assert_eq!(
        clean_url("git@github.com:o/r.git").0,
        "git@github.com:o/r.git"
    );
    assert_eq!(
        clean_url("ssh://git@host:2222/p.git").0,
        "ssh://git@host:2222/p.git"
    );
    assert_eq!(clean_url("ssh://[::1]:22/p").0, "ssh://[::1]:22/p");
    assert_eq!(
        clean_url("https://github.com/o/r@v2.git").0,
        "https://github.com/o/r@v2.git"
    );
}
