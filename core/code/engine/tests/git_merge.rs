//! Pull (fast-forward and merge), the conflict list, resolving and aborting a merge, against a
//! bare repository on this machine (`file://`, inside the test's own folder). The merge is
//! worked out in memory; the engine writes the working folder itself, and the merging state is
//! git's own (`MERGE_HEAD`, `MERGE_MSG`, conflict stages in the index), so it survives a restart
//! and real git reads it.

mod support;

use senko_code_engine::git::{
    ConflictInfo, NoCredentials, PullMode, PullOutcome, PullRequest, Signature, Take, Transfer,
};
use senko_code_engine::progress::{CancelToken, Progress};
use senko_code_engine::workspace::{Change, Code, Error, MAX_TEXT_BYTES, Origin, Pos, TextEdit};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use support::{Fixture, git_server};

fn ada() -> Signature {
    Signature {
        name: "Ada".into(),
        email: "ada@example.com".into(),
    }
}

fn code(result: Result<impl std::fmt::Debug, Error>) -> Code {
    result.expect_err("expected a refusal").code()
}

fn paths(error: &Error) -> Vec<String> {
    let Some(detail) = error.detail() else {
        panic!("no detail in {error:?}");
    };
    serde_json::from_value(detail["paths"].clone()).unwrap()
}

fn no_progress(_: Progress) {}

/// A project on `main` pushed to `remotes/r.git`, and that bare repository.
struct Setup {
    f: Fixture,
    bare: git2::Repository,
    remotes: PathBuf,
    url: String,
    cancel: CancelToken,
}

impl Setup {
    /// `files` committed on `main` in the project and pushed.
    fn new(files: &[(&str, &[u8])]) -> Setup {
        let f = support::repo();
        let remotes = git_server::remotes(f.dir.path());
        let bare = git_server::bare(&remotes.join("r.git"));
        for (path, bytes) in files {
            f.write(path, bytes);
        }
        f.commit_all("init");
        let url = git_server::file_url(&remotes.join("r.git"));
        let mut remote = f.repo.remote_anonymous(&url).unwrap();
        remote
            .push(&["refs/heads/main:refs/heads/main"], None)
            .unwrap();
        drop(remote);
        Setup {
            f,
            bare,
            remotes,
            url,
            cancel: CancelToken::new(),
        }
    }

    fn transfer(&self) -> Transfer<'_> {
        Transfer {
            credentials: &NoCredentials,
            file_root: Some(self.remotes.as_path()),
            cancel: &self.cancel,
            progress: &no_progress,
        }
    }

    fn request(&self, mode: PullMode) -> PullRequest {
        PullRequest {
            url: self.url.clone(),
            remote_name: "origin".into(),
            branch: None,
            mode,
            author: Some(ada()),
        }
    }

    /// A commit on the bare repository's `main` changing `files` (`None` removes one).
    fn theirs(&self, files: &[(&str, Option<&[u8]>)], message: &str) -> git2::Oid {
        commit_files(&self.bare, "refs/heads/main", files, message)
    }

    /// A commit in the project on HEAD changing `files` (written to the folder too).
    fn ours(&self, files: &[(&str, Option<&[u8]>)], message: &str) -> git2::Oid {
        for (path, bytes) in files {
            match bytes {
                Some(bytes) => self.f.write(path, bytes),
                None => fs::remove_file(self.f.root.join(path)).unwrap(),
            }
        }
        let oid = commit_files(&self.f.repo, "HEAD", files, message);
        let mut index = self.f.repo.index().unwrap();
        index
            .read_tree(&self.f.repo.find_commit(oid).unwrap().tree().unwrap())
            .unwrap();
        index.write().unwrap();
        oid
    }

    /// A commit object that is no part of the pull (for a forged MERGE_HEAD).
    fn ours_commit_elsewhere(&self) -> git2::Oid {
        let head = self.f.repo.head().unwrap().peel_to_commit().unwrap();
        let sig = git2::Signature::now("Agent", "a@example.com").unwrap();
        self.f
            .repo
            .commit(None, &sig, &sig, "forged", &head.tree().unwrap(), &[&head])
            .unwrap()
    }

    fn head(&self) -> git2::Oid {
        git2::Repository::open(&self.f.root)
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap()
    }

    fn git_dir(&self) -> PathBuf {
        self.f.root.join(".git")
    }
}

/// A commit on `refname` of `repo` with `files` changed on its tree (no folder is written).
fn commit_files(
    repo: &git2::Repository,
    refname: &str,
    files: &[(&str, Option<&[u8]>)],
    message: &str,
) -> git2::Oid {
    let parent = repo
        .find_reference(refname)
        .unwrap()
        .peel_to_commit()
        .unwrap();
    let mut update = git2::build::TreeUpdateBuilder::new();
    for (path, bytes) in files {
        match bytes {
            Some(bytes) => {
                let blob = repo.blob(bytes).unwrap();
                update.upsert(*path, blob, git2::FileMode::Blob);
            }
            None => {
                update.remove(*path);
            }
        }
    }
    let tree = update
        .create_updated(repo, &parent.tree().unwrap())
        .unwrap();
    let tree = repo.find_tree(tree).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    repo.commit(Some(refname), &sig, &sig, message, &tree, &[&parent])
        .unwrap()
}

/// Real git's short status of the project (`XY path` lines), with no outside config.
fn real_git_status(root: &Path) -> String {
    let out = Command::new("git")
        .args(["status", "--porcelain=v1", "--untracked-files=no"])
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", root)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Both sides change line 1 of `a.txt`; theirs also adds `b.txt` (no conflict there).
fn conflicting() -> Setup {
    let s = Setup::new(&[("a.txt", b"base\nsame\n"), ("keep.txt", b"keep\n")]);
    s.theirs(
        &[
            ("a.txt", Some(b"theirs\nsame\n")),
            ("b.txt", Some(b"new\n")),
        ],
        "theirs",
    );
    s.ours(&[("a.txt", Some(b"ours\nsame\n"))], "ours");
    s
}

#[test]
fn pull_fast_forwards() {
    let s = Setup::new(&[("a.txt", b"one\n")]);
    let theirs = s.theirs(
        &[("a.txt", Some(b"two\n")), ("b.txt", Some(b"new\n"))],
        "two",
    );
    let mut ws = state_workspace(&s);
    let _buffer = ws.open_file("a.txt").unwrap();
    assert!(
        ws.rescan(&["".into()]).unwrap().is_empty(),
        "first rescan records"
    );

    let result = ws
        .git_pull(&s.request(PullMode::Ff), &s.transfer())
        .unwrap();
    assert_eq!(result.outcome, PullOutcome::FastForward);
    assert!(result.conflicts.is_empty());
    assert_eq!(result.head.as_deref(), Some(theirs.to_string().as_str()));
    assert_eq!(s.head(), theirs);
    assert_eq!(s.f.read("a.txt"), "two\n");
    assert_eq!(s.f.read("b.txt"), "new\n");
    let status = ws.git_status().unwrap();
    assert!(status.files.is_empty(), "{:?}", status.files);
    assert!(!status.merging);
    // The clean buffer's file changed: the rescan tells the host to reload it.
    let changes = ws.rescan(&["".into()]).unwrap();
    assert!(
        changes.contains(&Change::Modified("a.txt".into())),
        "{changes:?}"
    );
    // Nothing new: up to date, nothing written.
    let again = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(again.outcome, PullOutcome::UpToDate);
    assert_eq!(s.head(), theirs);
    // A merge-mode pull that can fast-forward does.
    let next = s.theirs(&[("a.txt", Some(b"three\n"))], "three");
    let result = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(result.outcome, PullOutcome::FastForward);
    assert_eq!(s.head(), next);
    assert_eq!(s.f.read("a.txt"), "three\n");
    let commit = s.f.repo.find_commit(next).unwrap();
    assert_eq!(commit.parent_count(), 1);
}

#[test]
fn pull_ff_only_refuses_divergence() {
    let s = Setup::new(&[("a.txt", b"one\n")]);
    s.theirs(&[("b.txt", Some(b"theirs\n"))], "theirs");
    let ours = s.ours(&[("c.txt", Some(b"ours\n"))], "ours");
    let mut ws = state_workspace(&s);
    let error = ws
        .git_pull(&s.request(PullMode::Ff), &s.transfer())
        .unwrap_err();
    assert_eq!(error.code(), Code::Rejected, "{error:?}");
    assert_eq!(s.head(), ours);
    assert!(!s.f.root.join("b.txt").exists());
    let status = ws.git_status().unwrap();
    assert!(status.files.is_empty());
    assert!(!status.merging);
    assert!(!s.git_dir().join("MERGE_HEAD").exists());
}

#[test]
fn pull_merge_clean() {
    let s = Setup::new(&[("a.txt", b"one\n")]);
    let theirs = s.theirs(&[("b.txt", Some(b"theirs\n"))], "theirs");
    let ours = s.ours(&[("c.txt", Some(b"ours\n"))], "ours");
    let mut ws = state_workspace(&s);
    // A merge commit needs an author.
    let mut anonymous = s.request(PullMode::Merge);
    anonymous.author = None;
    assert_eq!(
        code(ws.git_pull(&anonymous, &s.transfer())),
        Code::BadRequest
    );

    let result = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(result.outcome, PullOutcome::Merged);
    assert!(result.conflicts.is_empty());
    let head = s.head();
    assert_eq!(result.head.as_deref(), Some(head.to_string().as_str()));
    let merge = s.f.repo.find_commit(head).unwrap();
    assert_eq!(merge.parent_ids().collect::<Vec<_>>(), [ours, theirs]);
    assert_eq!(merge.author().name(), Ok("Ada"));
    assert_eq!(
        merge.summary(),
        Ok(Some("Merge remote-tracking branch 'origin/main'"))
    );
    assert_eq!(s.f.read("b.txt"), "theirs\n");
    assert_eq!(s.f.read("c.txt"), "ours\n");
    let status = ws.git_status().unwrap();
    assert!(status.files.is_empty(), "{:?}", status.files);
    assert!(!status.merging);
    assert!(real_git_status(&s.f.root).is_empty());
}

#[test]
fn pull_merge_conflicts() {
    let s = conflicting();
    let ours = s.head();
    let mut ws = state_workspace(&s);
    let result = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(result.outcome, PullOutcome::Conflicts);
    assert_eq!(result.conflicts, ["a.txt"]);
    assert_eq!(s.head(), ours, "HEAD stays until the merge is committed");
    let status = ws.git_status().unwrap();
    assert!(status.merging);
    let a = status.files.iter().find(|f| f.path == "a.txt").unwrap();
    assert!(a.conflicted);
    let text = s.f.read("a.txt");
    assert!(text.contains("<<<<<<< "), "{text}");
    assert!(text.contains("=======\n"), "{text}");
    assert!(text.contains(">>>>>>> "), "{text}");
    assert!(
        text.contains("ours\n") && text.contains("theirs\n"),
        "{text}"
    );
    // The clean part of the merge is in place and staged.
    assert_eq!(s.f.read("b.txt"), "new\n");
    let b = status.files.iter().find(|f| f.path == "b.txt").unwrap();
    assert!(!b.conflicted);

    let conflicts = ws.git_conflicts(None).unwrap();
    assert_eq!(conflicts.len(), 1);
    let ConflictInfo {
        path,
        ours: our_text,
        theirs: their_text,
        base,
        binary,
        truncated,
        ..
    } = &conflicts[0];
    assert_eq!(path, "a.txt");
    assert_eq!(our_text.as_deref(), Some("ours\nsame\n"));
    assert_eq!(their_text.as_deref(), Some("theirs\nsame\n"));
    assert_eq!(base.as_deref(), Some("base\nsame\n"));
    assert!(!binary && !truncated);
    // One file only.
    assert_eq!(ws.git_conflicts(Some("a.txt")).unwrap().len(), 1);
    assert!(ws.git_conflicts(Some("b.txt")).unwrap().is_empty());

    // git's own merging state.
    let merge_head = fs::read_to_string(s.git_dir().join("MERGE_HEAD")).unwrap();
    let theirs_oid = s.bare.refname_to_id("refs/heads/main").unwrap();
    assert_eq!(merge_head, format!("{theirs_oid}\n"));
    let message = fs::read_to_string(s.git_dir().join("MERGE_MSG")).unwrap();
    assert!(message.starts_with("Merge remote-tracking branch 'origin/main'\n"));
    assert!(message.contains("#\ta.txt\n"), "{message}");
    assert_eq!(
        fs::read_to_string(s.git_dir().join("ORIG_HEAD")).unwrap(),
        format!("{ours}\n")
    );

    // A pull while merging is refused, with nothing done.
    assert_eq!(
        code(ws.git_pull(&s.request(PullMode::Merge), &s.transfer())),
        Code::Merging
    );
}

#[test]
fn resolve_and_commit() {
    let s = conflicting();
    let ours = s.head();
    let mut ws = state_workspace(&s);
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let status = ws.git_resolve("a.txt", Take::Theirs).unwrap();
    assert_eq!(s.f.read("a.txt"), "theirs\nsame\n");
    assert!(ws.git_conflicts(None).unwrap().is_empty());
    assert!(status.merging, "still merging until the commit");
    assert!(status.files.iter().all(|f| !f.conflicted));
    // Resolving a path that has no conflict.
    assert_eq!(code(ws.git_resolve("b.txt", Take::Ours)), Code::Invalid);

    let oid = ws.git_commit("Merge origin/main", &ada()).unwrap();
    let merge =
        s.f.repo
            .find_commit(git2::Oid::from_str(&oid).unwrap())
            .unwrap();
    let theirs = s.bare.refname_to_id("refs/heads/main").unwrap();
    assert_eq!(merge.parent_ids().collect::<Vec<_>>(), [ours, theirs]);
    let status = ws.git_status().unwrap();
    assert!(!status.merging);
    assert!(status.files.is_empty(), "{:?}", status.files);
    assert!(!s.git_dir().join("MERGE_HEAD").exists());
    assert!(!s.git_dir().join("MERGE_MSG").exists());
    // Not merging any more.
    assert_eq!(code(ws.git_resolve("a.txt", Take::Ours)), Code::NotMerging);
    assert_eq!(code(ws.git_abort_merge()), Code::NotMerging);
}

#[test]
fn resolve_ours_and_working() {
    let s = conflicting();
    let mut ws = state_workspace(&s);
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    ws.git_resolve("a.txt", Take::Ours).unwrap();
    assert_eq!(s.f.read("a.txt"), "ours\nsame\n");
    assert!(ws.git_conflicts(None).unwrap().is_empty());
    let status = ws.git_status().unwrap();
    assert!(status.merging);
    assert!(
        status.files.iter().all(|f| f.path != "a.txt"),
        "a.txt equals HEAD"
    );
}

#[test]
fn resolve_working_needs_no_markers() {
    let s = conflicting();
    let mut ws = state_workspace(&s);
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let error = ws.git_resolve("a.txt", Take::Working).unwrap_err();
    assert_eq!(error.code(), Code::MarkersRemain, "{error:?}");
    assert!(error.to_string().contains("conflict markers remain"));
    assert_eq!(ws.git_conflicts(None).unwrap().len(), 1, "still conflicted");

    s.f.write("a.txt", "both\nsame\n");
    ws.git_resolve("a.txt", Take::Working).unwrap();
    assert!(ws.git_conflicts(None).unwrap().is_empty());
    assert_eq!(s.f.read("a.txt"), "both\nsame\n");
    let staged = ws.git_diff("a.txt", true).unwrap();
    assert!(!staged.hunks.is_empty(), "the edit is what is staged");
    assert!(ws.git_diff("a.txt", false).unwrap().hunks.is_empty());
}

#[test]
fn abort_restores_head() {
    let s = conflicting();
    let ours = s.head();
    let mut ws = state_workspace(&s);
    assert_eq!(code(ws.git_abort_merge()), Code::NotMerging);
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let status = ws.git_abort_merge().unwrap().status;
    assert!(!status.merging);
    assert!(status.files.is_empty(), "{:?}", status.files);
    assert_eq!(s.head(), ours);
    assert_eq!(s.f.read("a.txt"), "ours\nsame\n");
    assert_eq!(s.f.read("keep.txt"), "keep\n");
    assert!(
        !s.f.root.join("b.txt").exists(),
        "the merged-in file is gone"
    );
    assert!(ws.git_conflicts(None).unwrap().is_empty());
    assert!(!s.git_dir().join("MERGE_HEAD").exists());
    assert!(real_git_status(&s.f.root).is_empty());
}

#[test]
fn abort_keeps_a_half_resolved_merge_safe() {
    // A merged-in file the person edited after the pull is a local change: abort refuses.
    let s = conflicting();
    let mut ws = s.f.workspace();
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    s.f.write("b.txt", "edited after the pull\n");
    let error = ws.git_abort_merge().unwrap_err();
    assert_eq!(error.code(), Code::Conflict, "{error:?}");
    assert_eq!(paths(&error), ["b.txt"]);
    assert_eq!(s.f.read("b.txt"), "edited after the pull\n");
    // No state folder: the merge is git's state only, which status reports as an outside merge.
    assert!(ws.git_status().unwrap().outside_merge);
}

#[test]
fn conflict_state_survives_reopen() {
    let s = conflicting();
    let before = {
        let mut ws = state_workspace(&s);
        ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
            .unwrap();
        ws.git_conflicts(None).unwrap()
    };
    // The app was killed: a new workspace on the same folder.
    let mut ws = state_workspace(&s);
    let status = ws.git_status().unwrap();
    assert!(status.merging);
    assert_eq!(ws.git_conflicts(None).unwrap(), before);
    // Real git reads the same state: a.txt both modified, b.txt added.
    let git = real_git_status(&s.f.root);
    assert!(git.lines().any(|l| l == "UU a.txt"), "{git}");
    assert!(git.lines().any(|l| l == "A  b.txt"), "{git}");
    // And the merge can still be finished.
    ws.git_resolve("a.txt", Take::Theirs).unwrap();
    ws.git_commit("Merge", &ada()).unwrap();
    assert!(!ws.git_status().unwrap().merging);
    assert_eq!(
        s.f.repo
            .head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .parent_count(),
        2
    );
}

#[test]
fn pull_with_local_changes_in_the_way() {
    let s = Setup::new(&[("a.txt", b"one\n"), ("z.txt", b"z\n")]);
    s.theirs(&[("a.txt", Some(b"two\n"))], "two");
    let ours = s.head();
    s.f.write("a.txt", "my edit\n");
    let mut ws = state_workspace(&s);
    for mode in [PullMode::Ff, PullMode::Merge] {
        let error = ws.git_pull(&s.request(mode), &s.transfer()).unwrap_err();
        assert_eq!(error.code(), Code::Conflict, "{error:?}");
        assert_eq!(paths(&error), ["a.txt"]);
        assert_eq!(s.f.read("a.txt"), "my edit\n");
        assert_eq!(s.head(), ours);
    }
    // A diverged merge with an unrelated local edit goes ahead and keeps it; a staged change
    // anywhere is refused first (a merge commit would sweep it in).
    s.f.write("a.txt", "one\n");
    s.ours(&[("c.txt", Some(b"ours\n"))], "ours");
    s.f.write("z.txt", "edited z\n");
    let mut index = s.f.repo.index().unwrap();
    index.add_path(Path::new("z.txt")).unwrap();
    index.write().unwrap();
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    assert_eq!(error.code(), Code::Conflict, "{error:?}");
    assert_eq!(paths(&error), ["z.txt"]);
    let mut index = s.f.repo.index().unwrap();
    let head_tree = s.f.repo.head().unwrap().peel_to_tree().unwrap();
    index.read_tree(&head_tree).unwrap();
    index.write().unwrap();
    let result = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(result.outcome, PullOutcome::Merged);
    assert_eq!(s.f.read("a.txt"), "two\n");
    assert_eq!(s.f.read("z.txt"), "edited z\n");
}

#[test]
fn commit_refused_while_conflicted() {
    let s = conflicting();
    let ours = s.head();
    let mut ws = state_workspace(&s);
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let error = ws.git_commit("Merge", &ada()).unwrap_err();
    assert_eq!(error.code(), Code::Conflict);
    assert_eq!(paths(&error), ["a.txt"]);
    assert_eq!(s.head(), ours);
    assert!(ws.git_status().unwrap().merging);
}

#[test]
fn binary_conflict() {
    let png = |n: u8| -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend(std::iter::repeat_n(n, 64));
        bytes
    };
    let s = Setup::new(&[("img.png", &png(1))]);
    s.theirs(&[("img.png", Some(&png(2)))], "theirs");
    s.ours(&[("img.png", Some(&png(3)))], "ours");
    let mut ws = s.f.workspace();
    let result = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(result.conflicts, ["img.png"]);
    // The folder keeps our version, as git does for binary files.
    assert_eq!(fs::read(s.f.root.join("img.png")).unwrap(), png(3));
    let conflicts = ws.git_conflicts(None).unwrap();
    assert_eq!(conflicts.len(), 1);
    let c = &conflicts[0];
    assert!(c.binary);
    assert_eq!((&c.ours, &c.theirs, &c.base), (&None, &None, &None));
    assert!(c.present.ours && c.present.theirs && c.present.base);
    ws.git_resolve("img.png", Take::Theirs).unwrap();
    assert_eq!(fs::read(s.f.root.join("img.png")).unwrap(), png(2));
    ws.git_abort_merge().unwrap();
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    ws.git_resolve("img.png", Take::Ours).unwrap();
    assert_eq!(fs::read(s.f.root.join("img.png")).unwrap(), png(3));
    assert!(ws.git_conflicts(None).unwrap().is_empty());
    // Binary working copies are taken without a marker check. With no state folder nothing was
    // recorded, so the commit refuses to take parents from MERGE_HEAD (Task 10a fix round 1).
    assert_eq!(code(ws.git_commit("Merge", &ada())), Code::OutsideMerge);
}

#[test]
fn delete_and_modify_conflict() {
    // Ours deletes a file theirs changed: the folder holds theirs, and either side resolves.
    let s = Setup::new(&[("a.txt", b"one\n"), ("gone.txt", b"g\n")]);
    s.theirs(&[("gone.txt", Some(b"changed\n"))], "theirs");
    s.ours(&[("gone.txt", None)], "ours");
    let mut ws = state_workspace(&s);
    let result = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(result.conflicts, ["gone.txt"]);
    assert_eq!(s.f.read("gone.txt"), "changed\n");
    let c = &ws.git_conflicts(None).unwrap()[0];
    assert!(!c.present.ours && c.present.theirs && c.present.base);
    assert_eq!(c.ours, None);
    assert_eq!(c.theirs.as_deref(), Some("changed\n"));
    ws.git_resolve("gone.txt", Take::Ours).unwrap();
    assert!(!s.f.root.join("gone.txt").exists());
    ws.git_commit("Merge", &ada()).unwrap();
    let tree = s.f.repo.head().unwrap().peel_to_tree().unwrap();
    assert!(tree.get_path(Path::new("gone.txt")).is_err());
}

#[test]
fn conflict_text_over_the_cap_is_left_out() {
    // Theirs grows a file past MAX_TEXT_BYTES that ours deleted: listed, text left out.
    let s = Setup::new(&[("a.txt", b"one\n"), ("big.txt", b"small\n")]);
    let big = "x".repeat(MAX_TEXT_BYTES as usize + 1);
    s.theirs(&[("big.txt", Some(big.as_bytes()))], "theirs");
    s.ours(&[("big.txt", None)], "ours");
    let mut ws = state_workspace(&s);
    let result = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(result.conflicts, ["big.txt"]);
    let c = &ws.git_conflicts(None).unwrap()[0];
    assert!(c.truncated);
    assert!(!c.binary);
    assert_eq!((&c.ours, &c.theirs, &c.base), (&None, &None, &None));
    assert!(c.present.theirs && c.present.base && !c.present.ours);
}

#[test]
fn pull_and_merge_refuse_dirty_buffers() {
    let s = conflicting();
    let mut ws = state_workspace(&s);
    let buffer = ws.open_file("keep.txt").unwrap();
    let at = Pos { line: 0, col: 0 };
    let edit = TextEdit {
        start: at,
        end: at,
        text: "x".into(),
    };
    let revision = ws.info(buffer.id).unwrap().revision;
    ws.edit(buffer.id, revision, vec![edit], Origin::User)
        .unwrap();
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    assert_eq!(error.code(), Code::Dirty);
    assert_eq!(paths(&error), ["keep.txt"]);
    assert!(!s.git_dir().join("MERGE_HEAD").exists());
    // Pulled with the buffer clean, then edited: resolve and abort refuse too.
    ws.close_file(buffer.id).unwrap();
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let buffer = ws.open_file("keep.txt").unwrap();
    let revision = ws.info(buffer.id).unwrap().revision;
    let edit = TextEdit {
        start: at,
        end: at,
        text: "y".into(),
    };
    ws.edit(buffer.id, revision, vec![edit], Origin::User)
        .unwrap();
    assert_eq!(code(ws.git_resolve("a.txt", Take::Theirs)), Code::Dirty);
    assert_eq!(code(ws.git_abort_merge()), Code::Dirty);
    assert_eq!(ws.git_conflicts(None).unwrap().len(), 1, "nothing changed");
}

#[test]
fn repo_config_merge_settings_are_ignored() {
    // merge.default=union in the repository's config would merge the conflict away; the
    // engine merges with libgit2's defaults only.
    let s = conflicting();
    let mut config = git2::Config::open(&s.git_dir().join("config")).unwrap();
    config.set_str("merge.default", "union").unwrap();
    config.set_str("merge.renameLimit", "1").unwrap();
    drop(config);
    let mut ws = state_workspace(&s);
    let result = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(result.outcome, PullOutcome::Conflicts);
    assert_eq!(result.conflicts, ["a.txt"]);
}

#[test]
fn merge_never_writes_through_symlink() {
    let s = Setup::new(&[("src/a.txt", b"one\n"), ("top.txt", b"t\n")]);
    s.theirs(
        &[("src/a.txt", Some(b"two\n")), ("src/b.txt", Some(b"new\n"))],
        "theirs",
    );
    let ours = s.head();
    let outside = s.f.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("a.txt"), "one\n").unwrap();
    fs::remove_dir_all(s.f.root.join("src")).unwrap();
    std::os::unix::fs::symlink("../outside", s.f.root.join("src")).unwrap();
    let mut ws = state_workspace(&s);
    for mode in [PullMode::Ff, PullMode::Merge] {
        let error = ws.git_pull(&s.request(mode), &s.transfer()).unwrap_err();
        assert_eq!(error.code(), Code::UnsafeRepo, "{error:?}");
        assert_eq!(paths(&error), ["src"]);
        assert_eq!(fs::read_to_string(outside.join("a.txt")).unwrap(), "one\n");
        assert!(!outside.join("b.txt").exists());
        assert_eq!(s.head(), ours);
    }
    // Diverged, so the merge path itself is taken.
    s.ours(&[("top.txt", Some(b"t2\n"))], "ours");
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    assert_eq!(error.code(), Code::UnsafeRepo, "{error:?}");
    assert!(!outside.join("b.txt").exists());
    assert!(!s.git_dir().join("MERGE_HEAD").exists());
}

#[test]
fn crafted_remote_trees_are_refused_before_any_write() {
    // A remote commit whose tree names .git/config: nothing is written, no merge state.
    let s = Setup::new(&[("a.txt", b"one\n")]);
    let evil = s.bare.blob(b"[core]\n\tfsmonitor = touch pwned\n").unwrap();
    let mut git_dir = s.bare.treebuilder(None).unwrap();
    git_dir.insert("config", evil, 0o100644).unwrap();
    let git_dir = git_dir.write().unwrap();
    let parent = s
        .bare
        .find_reference("refs/heads/main")
        .unwrap()
        .peel_to_commit()
        .unwrap();
    let mut entries: Vec<(u32, Vec<u8>, git2::Oid)> = parent
        .tree()
        .unwrap()
        .iter()
        .map(|e| (e.filemode() as u32, e.name_bytes().to_vec(), e.id()))
        .collect();
    entries.push((0o040000, b".GIT".to_vec(), git_dir));
    entries.sort_by(|a, b| a.1.cmp(&b.1));
    let mut bytes = Vec::new();
    for (mode, name, id) in &entries {
        bytes.extend_from_slice(format!("{mode:o} ").as_bytes());
        bytes.extend_from_slice(name);
        bytes.push(0);
        bytes.extend_from_slice(id.as_bytes());
    }
    let tree = s
        .bare
        .odb()
        .unwrap()
        .write(git2::ObjectType::Tree, &bytes)
        .unwrap();
    let tree = s.bare.find_tree(tree).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    s.bare
        .commit(
            Some("refs/heads/main"),
            &sig,
            &sig,
            "evil",
            &tree,
            &[&parent],
        )
        .unwrap();
    let config_before = fs::read(s.git_dir().join("config")).unwrap();
    let ours = s.head();
    let mut ws = state_workspace(&s);
    for mode in [PullMode::Ff, PullMode::Merge] {
        let error = ws.git_pull(&s.request(mode), &s.transfer()).unwrap_err();
        assert_eq!(error.code(), Code::UnsafeRepo, "{error:?}");
        assert_eq!(fs::read(s.git_dir().join("config")).unwrap(), config_before);
        assert_eq!(s.head(), ours);
    }
    s.ours(&[("c.txt", Some(b"c\n"))], "ours");
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    assert_eq!(error.code(), Code::UnsafeRepo, "{error:?}");
    assert_eq!(fs::read(s.git_dir().join("config")).unwrap(), config_before);
    assert!(!s.git_dir().join("MERGE_HEAD").exists());
}

#[test]
fn pull_names_the_branch_and_checks_the_request() {
    let s = Setup::new(&[("a.txt", b"one\n")]);
    commit_files(
        &s.bare,
        "refs/heads/main",
        &[("a.txt", Some(b"two\n"))],
        "two",
    );
    let mut ws = state_workspace(&s);
    let mut request = s.request(PullMode::Ff);
    request.branch = Some("nope".into());
    assert_eq!(code(ws.git_pull(&request, &s.transfer())), Code::NotFound);
    request.branch = Some("-x".into());
    assert_eq!(code(ws.git_pull(&request, &s.transfer())), Code::BadRequest);
    request.branch = Some("main".into());
    assert_eq!(
        ws.git_pull(&request, &s.transfer()).unwrap().outcome,
        PullOutcome::FastForward
    );
    let mut request = s.request(PullMode::Ff);
    request.url = "ssh://example.com/r.git".into();
    assert_eq!(code(ws.git_pull(&request, &s.transfer())), Code::BadRemote);
}

// ---- Fix round 1: every step after the first write is undone or recorded ----

/// `with_state`'s workspace alone: the engine records its merges only with a state folder, and
/// only a recorded merge has parents (Task 10a fix round 1).
fn state_workspace(s: &Setup) -> senko_code_engine::workspace::Workspace {
    with_state(s).0
}

/// A workspace that keeps its incomplete-change record in `state` (as `SE_CONFIGURE` sets it).
fn with_state(s: &Setup) -> (senko_code_engine::workspace::Workspace, PathBuf) {
    let state = s.f.dir.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let mut ws = s.f.workspace();
    ws.set_git_state(Some(state.clone()));
    (ws, state)
}

/// The records kept in the state folder.
fn records(state: &Path) -> usize {
    fs::read_dir(state.join("git-checkout")).map_or(0, |d| d.count())
}

fn hook(f: impl FnMut(&'static str) + 'static) {
    senko_code_engine::hooks::__set_hook(Some(Box::new(f)));
}

fn unhook() {
    senko_code_engine::hooks::__set_hook(None);
}

/// The project as it was before `conflicting()`'s pull: HEAD, the folder, the index, no merge.
fn assert_before_pull(
    s: &Setup,
    ws: &mut senko_code_engine::workspace::Workspace,
    ours: git2::Oid,
) {
    assert_eq!(s.head(), ours);
    assert_eq!(s.f.read("a.txt"), "ours\nsame\n");
    assert!(!s.f.root.join("b.txt").exists());
    let status = ws.git_status().unwrap();
    assert!(!status.merging, "{status:?}");
    assert!(status.files.is_empty(), "{:?}", status.files);
    assert!(!s.git_dir().join("MERGE_HEAD").exists());
    assert!(real_git_status(&s.f.root).is_empty());
}

#[test]
fn a_directory_at_merge_msg_is_refused_or_undone() {
    let s = conflicting();
    let ours = s.head();
    let (mut ws, state) = with_state(&s);
    // Planted before the pull: refused before anything is written.
    fs::create_dir(s.git_dir().join("MERGE_MSG")).unwrap();
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    assert_eq!(error.code(), Code::UnsafeRepo, "{error:?}");
    fs::remove_dir(s.git_dir().join("MERGE_MSG")).unwrap();
    assert_before_pull(&s, &mut ws, ours);
    assert_eq!(records(&state), 0);
    // Planted while the pull runs, after its checks: everything is undone.
    let dir = s.git_dir().join("MERGE_MSG");
    hook(move |at| {
        if at == "pull-journal" {
            let _ = fs::create_dir(&dir);
            fs::write(dir.join("x"), "x").unwrap();
        }
    });
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    unhook();
    assert_eq!(error.code(), Code::Io, "{error:?}");
    fs::remove_dir_all(s.git_dir().join("MERGE_MSG")).unwrap();
    assert_before_pull(&s, &mut ws, ours);
    assert_eq!(records(&state), 0, "the record goes once undone");
}

#[test]
fn a_stale_index_lock_is_refused_or_undone() {
    let s = conflicting();
    let ours = s.head();
    let (mut ws, state) = with_state(&s);
    let lock = s.git_dir().join("index.lock");
    fs::write(&lock, "").unwrap();
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    assert_eq!(error.code(), Code::Busy, "{error:?}");
    fs::remove_file(&lock).unwrap();
    assert_before_pull(&s, &mut ws, ours);

    // Locked after the folder was written, and freed before the undo: undone, `busy`.
    let (planted, freed) = (lock.clone(), lock.clone());
    hook(move |at| match at {
        "pull-written" => fs::write(&planted, "").unwrap(),
        "pull-rollback" => {
            let _ = fs::remove_file(&freed);
        }
        _ => {}
    });
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    unhook();
    assert_eq!(error.code(), Code::Busy, "{error:?}");
    assert_before_pull(&s, &mut ws, ours);
    assert_eq!(records(&state), 0);

    // Still locked when it undoes: the record stays, every call says so, and abort finishes
    // once the lock is gone.
    let planted = lock.clone();
    hook(move |at| {
        if at == "pull-written" {
            fs::write(&planted, "").unwrap();
        }
    });
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    unhook();
    assert_eq!(error.code(), Code::CheckoutIncomplete, "{error:?}");
    assert_eq!(records(&state), 1);
    fs::remove_file(&lock).unwrap();
    assert_eq!(code(ws.git_status()), Code::CheckoutIncomplete);
    assert_eq!(
        code(ws.git_pull(&s.request(PullMode::Merge), &s.transfer())),
        Code::CheckoutIncomplete
    );
    assert_eq!(code(ws.git_commit("m", &ada())), Code::CheckoutIncomplete);
    ws.git_abort_merge().unwrap();
    assert_before_pull(&s, &mut ws, ours);
    assert_eq!(records(&state), 0);
}

/// A commit on `refs/heads/main` of the project at `root`, made by someone else (the agent's
/// shell, or the person's own commit, which takes no lock).
fn commit_meanwhile(root: &Path) -> git2::Oid {
    let repo = git2::Repository::open(root).unwrap();
    let head = repo
        .find_reference("refs/heads/main")
        .unwrap()
        .peel_to_commit()
        .unwrap();
    let sig = git2::Signature::now("Meanwhile", "m@example.com").unwrap();
    repo.commit(
        Some("refs/heads/main"),
        &sig,
        &sig,
        "meanwhile",
        &head.tree().unwrap(),
        &[&head],
    )
    .unwrap()
}

fn branch_of(s: &Setup) -> git2::Oid {
    git2::Repository::open(&s.f.root)
        .unwrap()
        .refname_to_id("refs/heads/main")
        .unwrap()
}

#[test]
fn a_commit_made_during_the_pull_is_never_dropped() {
    // A clean merge and a fast-forward: a commit lands after the pull read HEAD, so the pull's
    // move fails; the undo leaves the branch where that commit put it.
    for mode in [PullMode::Merge, PullMode::Ff] {
        let s = Setup::new(&[("a.txt", b"one\n")]);
        if mode == PullMode::Merge {
            s.theirs(&[("b.txt", Some(b"theirs\n"))], "theirs");
            s.ours(&[("c.txt", Some(b"ours\n"))], "ours");
        } else {
            s.theirs(&[("b.txt", Some(b"theirs\n"))], "theirs");
        }
        let (mut ws, state) = with_state(&s);
        let root = s.f.root.clone();
        let made = std::rc::Rc::new(std::cell::Cell::new(None));
        let seen = made.clone();
        hook(move |at| {
            if at == "pull-journal" {
                seen.set(Some(commit_meanwhile(&root)));
            }
        });
        let error = ws.git_pull(&s.request(mode), &s.transfer()).unwrap_err();
        unhook();
        assert_eq!(error.code(), Code::Conflict, "{mode:?}: {error:?}");
        assert_eq!(
            Some(branch_of(&s)),
            made.get(),
            "{mode:?}: the new commit stays"
        );
        assert!(!s.f.root.join("b.txt").exists(), "{mode:?}");
        assert_eq!(records(&state), 0, "{mode:?}");
    }
}

#[test]
fn a_pull_that_never_moved_the_branch_leaves_it_alone() {
    // A conflicted merge never moves the branch: a commit made while it writes stays.
    let s = conflicting();
    let (mut ws, state) = with_state(&s);
    let (root, lock) = (s.f.root.clone(), s.git_dir().join("index.lock"));
    let freed = lock.clone();
    let made = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = made.clone();
    hook(move |at| match at {
        "pull-written" => {
            seen.set(Some(commit_meanwhile(&root)));
            fs::write(&lock, "").unwrap();
        }
        "pull-rollback" => {
            let _ = fs::remove_file(&freed);
        }
        _ => {}
    });
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    unhook();
    assert_eq!(error.code(), Code::Busy, "{error:?}");
    assert_eq!(Some(branch_of(&s)), made.get());
    assert!(!s.f.root.join("b.txt").exists());
    assert!(!s.git_dir().join("MERGE_HEAD").exists());
    assert_eq!(records(&state), 0);

    // A fast-forward that moved it, then the app died, then someone committed on top: abort
    // puts the files back and leaves that commit on the branch.
    let s = Setup::new(&[("a.txt", b"one\n")]);
    let theirs = s.theirs(&[("a.txt", Some(b"two\n"))], "two");
    let (mut ws, state) = with_state(&s);
    hook(|at| {
        if at == "pull-written" {
            panic!("killed");
        }
    });
    let _ = ws.git_pull(&s.request(PullMode::Ff), &s.transfer());
    unhook();
    assert_eq!(branch_of(&s), theirs, "the pull had moved it");
    let on_top = commit_meanwhile(&s.f.root);
    ws.git_abort_merge().unwrap();
    assert_eq!(branch_of(&s), on_top, "never dropped");
    assert_eq!(records(&state), 0);

    // Still where the pull put it: put back.
    let s = Setup::new(&[("a.txt", b"one\n")]);
    s.theirs(&[("a.txt", Some(b"two\n"))], "two");
    let ours = s.head();
    let (mut ws, _state) = with_state(&s);
    hook(|at| {
        if at == "pull-written" {
            panic!("killed");
        }
    });
    let _ = ws.git_pull(&s.request(PullMode::Ff), &s.transfer());
    unhook();
    ws.git_abort_merge().unwrap();
    assert_eq!(branch_of(&s), ours);
    assert_eq!(s.f.read("a.txt"), "one\n");
}

#[test]
fn files_edited_since_the_pull_are_kept() {
    // Killed after the folder write; after the restart the person saves an edit to a file the
    // pull wrote, then aborts: the edit stays and is listed, the rest is put back, and the
    // record is gone.
    let s = conflicting();
    let ours = s.head();
    let (mut ws, state) = with_state(&s);
    hook(|at| {
        if at == "pull-written" {
            panic!("killed");
        }
    });
    let _ = ws.git_pull(&s.request(PullMode::Merge), &s.transfer());
    unhook();
    drop(ws);
    let mut ws = state_workspace(&s);
    ws.set_git_state(Some(state.clone()));
    s.f.write("b.txt", "saved after the restart\n");
    let result = ws.git_abort_merge().unwrap();
    assert_eq!(result.kept, ["b.txt"]);
    assert_eq!(s.f.read("b.txt"), "saved after the restart\n");
    assert_eq!(
        s.f.read("a.txt"),
        "ours\nsame\n",
        "the pull's own write is put back"
    );
    assert_eq!(s.head(), ours);
    assert_eq!(records(&state), 0);
    let status = ws.git_status().unwrap();
    assert!(!status.merging);
    assert_eq!(
        status
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        ["b.txt"],
        "only the kept file shows, as an untracked file"
    );
    assert!(ws.git_status().is_ok(), "no longer incomplete");

    // The same in the undo of a failed pull: an edit made while it ran is kept and named.
    fs::remove_file(s.f.root.join("b.txt")).unwrap();
    let (root, lock) = (s.f.root.clone(), s.git_dir().join("index.lock"));
    let freed = lock.clone();
    hook(move |at| match at {
        "pull-written" => {
            fs::write(root.join("a.txt"), "edited while pulling\n").unwrap();
            fs::write(&lock, "").unwrap();
        }
        "pull-rollback" => {
            let _ = fs::remove_file(&freed);
        }
        _ => {}
    });
    let error = ws
        .git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap_err();
    unhook();
    assert_eq!(error.code(), Code::Busy, "{error:?}");
    assert_eq!(
        error.detail().unwrap()["kept"],
        serde_json::json!(["a.txt"])
    );
    assert_eq!(s.f.read("a.txt"), "edited while pulling\n");
    assert!(!s.f.root.join("b.txt").exists());
    assert_eq!(s.head(), ours);
    assert_eq!(records(&state), 0);
    assert!(ws.git_status().is_ok());

    // And a merge left with conflicts: a merged-in file edited since is kept, not refused.
    s.f.write("a.txt", "ours\nsame\n");
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    s.f.write("b.txt", "edited after the pull\n");
    let result = ws.git_abort_merge().unwrap();
    assert_eq!(result.kept, ["b.txt"]);
    assert_eq!(s.f.read("b.txt"), "edited after the pull\n");
    assert!(!result.status.merging);
    assert_eq!(records(&state), 0);
}

#[test]
fn a_kill_after_the_folder_write_is_recovered_by_abort() {
    for mode in ["conflict", "fast-forward"] {
        let (s, ours) = if mode == "conflict" {
            let s = conflicting();
            let ours = s.head();
            (s, ours)
        } else {
            let s = Setup::new(&[("a.txt", b"ours\nsame\n"), ("keep.txt", b"keep\n")]);
            s.theirs(
                &[("a.txt", Some(b"two\n")), ("b.txt", Some(b"new\n"))],
                "two",
            );
            let ours = s.head();
            (s, ours)
        };
        let (mut ws, state) = with_state(&s);
        // The process dies right after the folder is written: nothing after it runs.
        hook(|at| {
            if at == "pull-written" {
                panic!("killed");
            }
        });
        let error = ws
            .git_pull(&s.request(PullMode::Merge), &s.transfer())
            .unwrap_err();
        unhook();
        assert_eq!(error.code(), Code::Internal, "{mode}: {error:?}");
        assert_eq!(records(&state), 1, "{mode}");
        assert_eq!(s.f.read("b.txt"), "new\n", "{mode}: the folder was written");
        let _ = fs::remove_file(s.git_dir().join("MERGE_HEAD"));
        // The app starts again.
        drop(ws);
        let mut ws = state_workspace(&s);
        ws.set_git_state(Some(state.clone()));
        let error = ws.git_status().unwrap_err();
        assert_eq!(error.code(), Code::CheckoutIncomplete, "{mode}");
        assert_eq!(error.detail().unwrap()["pull"], true);
        assert_eq!(code(ws.git_checkout("main")), Code::CheckoutIncomplete);
        ws.git_abort_merge().unwrap();
        assert_before_pull(&s, &mut ws, ours);
        assert_eq!(records(&state), 0, "{mode}");
    }
}

#[test]
fn abort_and_commit_go_by_the_record_not_merge_head() {
    let s = conflicting();
    let ours = s.head();
    let theirs = s.bare.refname_to_id("refs/heads/main").unwrap();
    let (mut ws, state) = with_state(&s);
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    assert_eq!(records(&state), 1, "the merge in progress is recorded");
    // Deleted: still merging, and abort still works.
    fs::remove_file(s.git_dir().join("MERGE_HEAD")).unwrap();
    assert!(ws.git_status().unwrap().merging);
    ws.git_abort_merge().unwrap();
    assert_before_pull(&s, &mut ws, ours);
    assert_eq!(records(&state), 0);

    // Forged: abort and the merge commit ignore it.
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let forged = s.ours_commit_elsewhere();
    fs::write(s.git_dir().join("MERGE_HEAD"), format!("{forged}\n")).unwrap();
    ws.git_resolve("a.txt", Take::Theirs).unwrap();
    let oid = ws.git_commit("Merge", &ada()).unwrap();
    let merge =
        s.f.repo
            .find_commit(git2::Oid::from_str(&oid).unwrap())
            .unwrap();
    assert_eq!(merge.parent_ids().collect::<Vec<_>>(), [ours, theirs]);
    assert!(!ws.git_status().unwrap().merging);
    assert_eq!(records(&state), 0);
}

/// Review fix (Task 5a, Important 1): status reports the merge's parents from the source the
/// commit uses. With the pull record, a deleted or forged `.git/MERGE_HEAD` changes nothing,
/// and the commit gets exactly the parents status showed; with no merge, no field.
#[test]
fn status_merge_parents_are_what_the_commit_gets() {
    let s = conflicting();
    let ours = s.head();
    let theirs = s.bare.refname_to_id("refs/heads/main").unwrap();
    let (mut ws, _state) = with_state(&s);
    assert_eq!(
        ws.git_status().unwrap().merge_parents,
        None,
        "no merge, no parents"
    );
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let expected = Some(vec![ours.to_string(), theirs.to_string()]);
    assert_eq!(ws.git_status().unwrap().merge_parents, expected);
    // Deleted: the record still names them.
    fs::remove_file(s.git_dir().join("MERGE_HEAD")).unwrap();
    assert_eq!(ws.git_status().unwrap().merge_parents, expected);
    // Forged: still the record's.
    let forged = s.ours_commit_elsewhere();
    fs::write(s.git_dir().join("MERGE_HEAD"), format!("{forged}\n")).unwrap();
    let status = ws.git_status().unwrap();
    assert_eq!(status.merge_parents, expected);
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(
        json["mergeParents"],
        serde_json::json!([ours.to_string(), theirs.to_string()])
    );
    ws.git_resolve("a.txt", Take::Theirs).unwrap();
    assert_eq!(ws.git_status().unwrap().merge_parents, expected);
    let oid = ws.git_commit("Merge", &ada()).unwrap();
    let merge =
        s.f.repo
            .find_commit(git2::Oid::from_str(&oid).unwrap())
            .unwrap();
    let parents: Vec<String> = merge.parent_ids().map(|p| p.to_string()).collect();
    assert_eq!(
        Some(parents),
        expected,
        "the commit's parents are the ones status showed"
    );
    let after = serde_json::to_value(ws.git_status().unwrap()).unwrap();
    assert!(
        after.get("mergeParents").is_none(),
        "absent once the merge is committed"
    );
}

/// Task 10a fix round 1 (was: "without a record the parents follow MERGE_HEAD"). Without a
/// state folder the engine records nothing, so a pull's merge counts as one started outside
/// Senko: no parents, flagged, and the commit refuses. The hosts always configure a state folder.
#[test]
fn status_merge_parents_without_a_record_are_none() {
    let s = conflicting();
    let mut ws = s.f.workspace();
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let status = ws.git_status().unwrap();
    assert_eq!(status.merge_parents, None);
    assert!(status.outside_merge);
}

// ---- Task 10a fix round 1: a merge started outside Senko ----

/// A `.git/MERGE_HEAD` the engine's own pull did not record (the agent's shell can write
/// one) gives no parents: status flags it (`outsideMerge`, no `mergeParents`, not
/// `merging`), the commit and its dry run refuse `outsideMerge`, and only the discard (a
/// person's tap in the hosts) clears it, leaving the files and the index as they are; the
/// next commit has one parent.
#[test]
fn merge_started_outside_senko_gives_no_parents() {
    let s = Setup::new(&[("a.txt", b"one\n")]);
    let (mut ws, _state) = with_state(&s);
    let head = s.head();
    let forged = s.ours_commit_elsewhere();
    fs::write(s.git_dir().join("MERGE_HEAD"), format!("{forged}\n")).unwrap();
    fs::write(s.git_dir().join("MERGE_MSG"), "Merge something\n").unwrap();
    fs::write(s.git_dir().join("MERGE_MODE"), "").unwrap();
    s.f.write("a.txt", "two\n");
    ws.git_stage("a.txt", None).unwrap();
    let index_before = fs::read(s.git_dir().join("index")).unwrap();

    let status = ws.git_status().unwrap();
    assert!(status.outside_merge, "flagged");
    assert!(!status.merging, "not a merge Senko can finish");
    assert_eq!(status.merge_parents, None, "no parents from the file");
    assert_eq!(
        code(ws.git_commit_preview("Merge", &ada())),
        Code::OutsideMerge
    );
    assert_eq!(code(ws.git_commit("Merge", &ada())), Code::OutsideMerge);
    assert_eq!(s.head(), head, "nothing committed");

    ws.git_discard_outside_merge().unwrap();
    for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE"] {
        assert!(!s.git_dir().join(name).exists(), "{name} removed");
    }
    assert_eq!(s.f.read("a.txt"), "two\n", "the working file is as it was");
    assert_eq!(
        fs::read(s.git_dir().join("index")).unwrap(),
        index_before,
        "the index is as it was"
    );
    let status = ws.git_status().unwrap();
    assert!(!status.outside_merge);
    let oid = ws.git_commit("Ordinary", &ada()).unwrap();
    let commit =
        s.f.repo
            .find_commit(git2::Oid::from_str(&oid).unwrap())
            .unwrap();
    assert_eq!(
        commit.parent_ids().collect::<Vec<_>>(),
        [head],
        "one parent"
    );
    // Nothing left to discard.
    assert_eq!(code(ws.git_discard_outside_merge()), Code::NotMerging);
}

/// The same with no state folder at all (no record can exist): still no parents from the file.
#[test]
fn merge_head_without_state_folder_gives_no_parents() {
    let s = Setup::new(&[("a.txt", b"one\n")]);
    let mut ws = s.f.workspace();
    let forged = s.ours_commit_elsewhere();
    fs::write(s.git_dir().join("MERGE_HEAD"), format!("{forged}\n")).unwrap();
    s.f.write("a.txt", "two\n");
    ws.git_stage("a.txt", None).unwrap();
    assert!(ws.git_status().unwrap().outside_merge);
    assert_eq!(code(ws.git_commit("Merge", &ada())), Code::OutsideMerge);
}

/// With a real engine pull record a forged `.git/MERGE_HEAD` changes nothing: not flagged,
/// the record's parents, and the discard refuses (`merging`: commit or abort that merge).
#[test]
fn forged_merge_head_during_a_recorded_merge_changes_nothing() {
    let s = conflicting();
    let ours = s.head();
    let theirs = s.bare.refname_to_id("refs/heads/main").unwrap();
    let (mut ws, _state) = with_state(&s);
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    let forged = s.ours_commit_elsewhere();
    fs::write(s.git_dir().join("MERGE_HEAD"), format!("{forged}\n")).unwrap();
    let status = ws.git_status().unwrap();
    assert!(!status.outside_merge);
    assert!(status.merging);
    assert_eq!(
        status.merge_parents,
        Some(vec![ours.to_string(), theirs.to_string()])
    );
    assert_eq!(code(ws.git_discard_outside_merge()), Code::Merging);
    ws.git_resolve("a.txt", Take::Theirs).unwrap();
    let preview = ws.git_commit_preview("Merge", &ada()).unwrap();
    assert_eq!(preview.parents, vec![ours.to_string(), theirs.to_string()]);
}

/// Phase 4 final fix wave (engine I4): a stash or a checkout during the engine's own merge
/// would reset the folder while the record still says "merging", and the next commit would
/// claim a merge that brought nothing in. Both refuse `merging` until it is committed or
/// aborted, also once every conflict is resolved.
#[test]
fn stash_and_checkout_refuse_during_a_recorded_merge() {
    use senko_code_engine::git::StashOp;
    let s = conflicting();
    let mut ws = state_workspace(&s);
    ws.git_pull(&s.request(PullMode::Merge), &s.transfer())
        .unwrap();
    ws.git_resolve("a.txt", Take::Theirs).unwrap();
    assert!(ws.git_conflicts(None).unwrap().is_empty());
    s.f.branch("elsewhere");
    let push = StashOp::Push {
        message: None,
        include_untracked: false,
    };
    assert_eq!(code(ws.git_stash(push)), Code::Merging);
    assert_eq!(code(ws.git_checkout("elsewhere")), Code::Merging);
    assert_eq!(s.f.read("a.txt"), "theirs\nsame\n", "nothing reset");
    assert_eq!(s.f.read("b.txt"), "new\n");
    let status = ws.git_status().unwrap();
    assert!(status.merging);
    // The merge commit still brings the pulled changes in.
    let oid = ws.git_commit("Merge", &ada()).unwrap();
    let merge =
        s.f.repo
            .find_commit(git2::Oid::from_str(&oid).unwrap())
            .unwrap();
    let tree = merge.tree().unwrap();
    assert!(tree.get_name("b.txt").is_some());
}
