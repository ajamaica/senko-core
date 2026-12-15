//! On-device git for the project's own repository, through libgit2 (`git2`): status, diffs,
//! staging by file or hunk, commits, branches, checkout, stash, log and remotes; and the
//! network operations, fetch and push (`remote`), which take the remote's URL from the host;
//! and pull with its merge, conflicts, resolve and abort (`merge`).
//!
//! The repository is opened afresh for each call, at the project root only (no search of the
//! folders above it), and only after the checks in `open`: everything inside `.git` other than
//! `config`, `hooks/**`, `info/**` and `objects/info/**` can be written by the agent's shell, so
//! the engine treats it as untrusted input. It refuses (`unsafeRepo`) a `.git` that is a file
//! or a link, a `commondir`, alternates, links among the files libgit2 reads and writes, and a
//! configuration whose working folder is not the project. Only the repository's own `config`
//! is read: the bridge empties libgit2's global, XDG and system search paths before the first
//! git call, and `open` sets the repository's configuration to its own file as well. libgit2
//! runs no hooks, filters or other programs.
//!
//! libgit2 never writes the working folder and never reads a file's contents from it (diff,
//! stage, checkout, stash): `worktree` does, from the root one folder at a time without
//! following links (`openat`), so a folder the shell swaps for a link, even during the call, is
//! `unsafeRepo` and nothing outside the project is read or written. (Status, and the
//! local-change check before a checkout or stash apply, still let libgit2 stat and hash files
//! by path; every name status reports as in the folder is looked up again through `worktree`
//! before it is answered, so a swapped link fails the status rather than listing names from
//! outside.) The runtime keeps links out of git directories altogether (`protect_git`).
//!
//! Calls that change files in the working folder (checkout, branch create with checkout, stash,
//! pull, resolve, abort merge) are `Workspace` methods: they refuse while an open buffer has unsaved edits (`dirty`) or is
//! being saved (`busy`), and refuse a checkout that would write through a link in the project
//! (`unsafeRepo`). Clean buffers are not reloaded here: the host rescans and reloads them.
//! Everything else needs only the project root (`Git::at`), so the bridge runs it without the
//! workspace lock.

mod branch;
mod commit;
mod credentials;
mod diff;
mod log;
mod merge;
mod remote;
mod stash;
mod status;
mod switch;
pub(crate) mod worktree;

pub use commit::{CommitExpect, CommitFile, CommitPreview};
pub use credentials::{Credentials, NoCredentials, Purpose};
pub use log::{RemoteKind, clean_url};
pub use merge::{
    AbortResult, ConflictInfo, PullMode, PullOutcome, PullRequest, PullResult, Sides, Take,
};
pub(crate) use remote::Session;
pub use remote::{
    FetchRequest, FetchResult, GITHUB_HOST, MAX_FETCH_BYTES, MAX_OUTGOING_COUNTED,
    MAX_OUTGOING_LISTED, MAX_REMOTE_NAME_BYTES, OutgoingCommit, OutgoingRequest, OutgoingResult,
    OutgoingState, PushRequest, PushResult, PushShown, RemoteUrl, Transfer, remote_url,
};

use crate::workspace::{Code, Error, Workspace, guard};
use git2::{Repository, RepositoryOpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

/// Most diff lines `git_diff` returns for one file; past it the diff is `truncated`.
pub const MAX_DIFF_LINES: usize = 20_000;
/// Most files `git_status` lists; past it the status is `truncated`.
pub const MAX_STATUS_FILES: usize = 5_000;
/// Most commits one `git_log` returns.
pub const MAX_LOG_LIMIT: usize = 200;
/// Most branches `git_branches` lists (local first, then remote, each by name).
pub const MAX_BRANCHES: usize = 2_000;
/// Most entries under `.git/refs` and `.git/logs` checked for links; a repository with more
/// loose refs than this is refused (`unsafeRepo`) rather than opened unchecked.
pub const MAX_REF_ENTRIES: usize = 100_000;
/// Longest branch name, ref, commit message and stash message accepted.
pub const MAX_REF_BYTES: usize = 1024;
pub const MAX_MESSAGE_BYTES: usize = 64 << 10;

/// How a file differs, in the index (from HEAD) or in the working folder (from the index).
/// JSON: lowercase (`"typechange"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GitChange {
    None,
    Added,
    Modified,
    Deleted,
    Renamed,
    Typechange,
    Untracked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileStatus {
    pub path: String,
    pub index: GitChange,
    pub worktree: GitChange,
    pub conflicted: bool,
}

/// `branch` is the checked-out branch (also when it has no commit yet), `None` when HEAD is
/// detached; `head` the commit id, `None` before the first commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitStatus {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub shallow: bool,
    pub merging: bool,
    /// While the engine's own merge is in progress: the parents the next commit gets, in order
    /// (HEAD's commit, absent before the first commit, then each merged commit), from the same
    /// source `SE_GIT_COMMIT` uses: only the engine's pull record (a `.git/MERGE_HEAD` is never
    /// read for parents). Not serialized otherwise. JSON `mergeParents`.
    #[serde(rename = "mergeParents", skip_serializing_if = "Option::is_none")]
    pub merge_parents: Option<Vec<String>>,
    /// A `.git/MERGE_HEAD` the engine's own pull did not record: a merge started outside Senko.
    /// No parents come from it (`mergeParents` absent, `merging` false), the commit refuses
    /// `outsideMerge`, and `SE_GIT_DISCARD_MERGE` clears it. JSON `outsideMerge`.
    #[serde(rename = "outsideMerge")]
    pub outside_merge: bool,
    /// Sorted by path; ignored files are not listed.
    pub files: Vec<FileStatus>,
    /// More than `MAX_STATUS_FILES` changed files: the first ones are listed.
    pub truncated: bool,
}

/// One file's diff. `binary`: no hunks. `truncated`: past `MAX_DIFF_LINES` lines; the last
/// hunk shown may be cut, and its id still stands for the whole hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileDiff {
    pub path: String,
    pub binary: bool,
    pub truncated: bool,
    pub hunks: Vec<Hunk>,
}

/// `id` names this hunk of this file's diff as it is now: a hash of the path, the header and
/// every line. Staging a hunk by id after the file changed is `staleHunk`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hunk {
    pub id: String,
    pub header: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<DiffLine>,
}

/// `kind` is `' '`, `'+'` or `'-'`; `text` has no line ending; `old`/`new` are 1-based line
/// numbers on each side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    pub kind: char,
    pub text: String,
    pub old: Option<u32>,
    pub new: Option<u32>,
}

/// A commit's author (also its committer). JSON: `{"name":s,"email":s}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signature {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BranchInfo {
    /// `main` for a local branch, `origin/main` for a remote one.
    pub name: String,
    pub current: bool,
    /// The local branch's upstream (`origin/main`), if it has one.
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub remote: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashOp {
    Push {
        message: Option<String>,
        include_untracked: bool,
    },
    Pop(usize),
    Apply(usize),
    Drop(usize),
    List,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitInfo {
    pub oid: String,
    pub summary: String,
    /// `Name <email>`.
    pub author: String,
    /// Seconds since 1970 (UTC), the author's time.
    pub time: i64,
    pub parents: Vec<String>,
}

/// A remote from the repository's configuration. `url` never holds a user name with a
/// password, a query or a fragment; `pushurl` is never listed. `source` is always
/// `"repoConfig"`: Senko uses only the remotes the app stores, which the host merges in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteInfo {
    pub name: String,
    pub url: String,
    /// Lowercase, without the port; empty when the URL names none.
    pub host: String,
    pub kind: RemoteKind,
    pub source: &'static str,
}

pub(crate) fn not_repo() -> Error {
    Error::refused(Code::NotRepo, "not a git repository")
}

fn unsafe_repo(why: &str) -> Error {
    Error::refused(Code::UnsafeRepo, format!("unsafe repository: {why}"))
}

pub(crate) fn bad_request(message: impl Into<String>) -> Error {
    Error::refused(Code::BadRequest, message)
}

/// The repository of one project folder. Cheap: it holds only the root, and opens the
/// repository (after its checks) for each call.
pub struct Git {
    root: PathBuf,
    /// The host's state folder (`with_state`): where an incomplete change is remembered.
    state: Option<PathBuf>,
}

/// An opened repository and the root it was opened for.
pub(crate) struct Repo {
    pub(crate) repo: Repository,
    pub(crate) root: PathBuf,
    /// Where an incomplete checkout is remembered (`Workspace::set_git_state`); `None` for
    /// calls that never write the working folder.
    pub(crate) state: Option<PathBuf>,
}

impl Repo {
    /// A libgit2 error as an engine error. libgit2's messages can name the project's absolute
    /// path, so that part is cut out.
    pub(crate) fn err(&self, e: git2::Error) -> Error {
        git_error(&self.root, e)
    }
}

pub(crate) fn git_error(root: &Path, e: git2::Error) -> Error {
    let mut message = e.message().to_string();
    let root = root.to_string_lossy();
    if !root.is_empty() {
        message = message.replace(&format!("{root}/"), "").replace(&*root, "");
    }
    let message = format!("git: {message}");
    match e.code() {
        git2::ErrorCode::Conflict | git2::ErrorCode::MergeConflict | git2::ErrorCode::Unmerged => {
            Error::with_paths(Code::Conflict, message, Vec::new())
        }
        git2::ErrorCode::Locked => Error::refused(Code::Busy, message),
        git2::ErrorCode::Owner => Error::refused(Code::UnsafeRepo, message),
        git2::ErrorCode::Exists => Error::refused(Code::Exists, message),
        git2::ErrorCode::InvalidSpec => Error::refused(Code::BadRequest, message),
        // The system's own text can name any path (a host folder): a fixed one instead.
        _ if e.class() == git2::ErrorClass::Os => {
            Error::Io("git: a file of the repository could not be read or written".into())
        }
        _ => Error::refused(Code::Invalid, message),
    }
}

impl Git {
    /// `root` is a project's canonical root (`Workspace`'s or `ProjectSearch`'s).
    pub fn at(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            state: None,
        }
    }

    /// With the host's state folder (`SE_CONFIGURE`'s `stateDir`). A pull that stopped partway
    /// is recorded there; while it is, every call but `git_abort_merge` is `checkoutIncomplete`.
    pub fn with_state(mut self, state: Option<PathBuf>) -> Self {
        self.state = state;
        self
    }

    /// Opens as `open_unchecked` does, then refuses while a pull that stopped partway is
    /// recorded (`checkoutIncomplete`, detail `{"paths":[...],"pull":true}`): only abort runs.
    pub(crate) fn open(&self) -> Result<Repo, Error> {
        if let Some(journal) = switch::load_pull(self.state.as_deref(), &self.root)
            && journal.phase == switch::PullPhase::Writing
        {
            let paths: Vec<String> = journal.changes.iter().map(|c| c.path.clone()).collect();
            return Err(Error::Detailed {
                code: Code::CheckoutIncomplete,
                message: "a pull stopped partway: abort the merge to put the files back".into(),
                detail: serde_json::json!({ "paths": paths, "pull": true }),
            });
        }
        self.open_unchecked()
    }

    /// Opens the project's repository after refusing what the engine does not work on (see the
    /// module notes): `notRepo` without a `.git` folder in the root, `unsafeRepo` for the rest.
    pub(crate) fn open_unchecked(&self) -> Result<Repo, Error> {
        let dot_git = self.root.join(".git");
        check_git_dir(&dot_git)?;
        let repo = Repository::open_ext(
            &self.root,
            RepositoryOpenFlags::NO_SEARCH,
            std::iter::empty::<&std::ffi::OsStr>(),
        )
        .map_err(|e| match e.code() {
            git2::ErrorCode::NotFound => not_repo(),
            _ => git_error(&self.root, e),
        })?;
        let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if !same(repo.path(), &dot_git) {
            return Err(unsafe_repo(
                "the repository is not the project's .git folder",
            ));
        }
        if repo.is_bare() || !repo.workdir().is_some_and(|w| same(w, &self.root)) {
            return Err(unsafe_repo(
                "the repository's configuration names another working folder",
            ));
        }
        if repo.is_worktree() {
            return Err(unsafe_repo("the repository is a linked worktree"));
        }
        // Only the repository's own configuration file, whatever the process-wide paths are.
        let config = git2::Config::open(&dot_git.join("config"))
            .or_else(|_| git2::Config::new())
            .map_err(|e| git_error(&self.root, e))?;
        repo.set_config(&config)
            .map_err(|e| git_error(&self.root, e))?;
        Ok(Repo {
            repo,
            root: self.root.clone(),
            state: self.state.clone(),
        })
    }

    /// A path for git: relative to the root with `/`, as written (`.` parts dropped), never
    /// `..`, absolute, or in a `.git`. Nothing on disk is looked at here: links on the way are
    /// refused where the file is read or written (`worktree`), at that moment.
    pub(crate) fn rel(&self, rel: &str) -> Result<String, Error> {
        if rel.is_empty() || rel.contains('\0') || rel.len() > 4096 {
            return Err(Error::refused(Code::BadPath, "empty or malformed path"));
        }
        let path = Path::new(rel);
        if path.has_root() {
            return Err(Error::refused(
                Code::BadPath,
                "path must be relative to the project",
            ));
        }
        let mut parts = Vec::new();
        for c in path.components() {
            match c {
                Component::Normal(part) => {
                    let part = part
                        .to_str()
                        .ok_or_else(|| Error::refused(Code::BadPath, "path is not UTF-8"))?;
                    if part.eq_ignore_ascii_case(".git") {
                        return Err(Error::refused(
                            Code::BadPath,
                            "paths inside .git are not files of the project",
                        ));
                    }
                    parts.push(part);
                }
                Component::CurDir => {}
                _ => return Err(Error::refused(Code::Escapes, "path escapes the project")),
            }
        }
        if parts.is_empty() {
            return Err(Error::refused(Code::BadPath, "empty path"));
        }
        Ok(parts.join("/"))
    }
}

/// `.git` must be a real folder with no `commondir`, no alternates, and no links among the
/// files and folders libgit2 reads and writes (its own entries, `objects`' entries, everything
/// under `refs` and `logs`).
fn check_git_dir(dot_git: &Path) -> Result<(), Error> {
    let meta = match fs::symlink_metadata(dot_git) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(not_repo()),
        Err(e) => return Err(Error::Io(format!("git: {e}"))),
    };
    if meta.file_type().is_symlink() {
        return Err(unsafe_repo(".git is a link"));
    }
    if !meta.is_dir() {
        return Err(unsafe_repo(
            ".git is a file (a linked worktree or submodule)",
        ));
    }
    for (name, why) in [
        ("commondir", "it is a linked worktree (commondir)"),
        (
            "objects/info/alternates",
            "it borrows objects from elsewhere (alternates)",
        ),
        (
            "objects/info/http-alternates",
            "it borrows objects from elsewhere (http-alternates)",
        ),
    ] {
        if fs::symlink_metadata(dot_git.join(name)).is_ok() {
            return Err(unsafe_repo(why));
        }
    }
    let mut budget = MAX_REF_ENTRIES;
    no_links(dot_git, 0, &mut budget)?;
    for (dir, depth) in [
        ("objects", 0),
        ("objects/pack", 0),
        ("objects/info", 0),
        ("refs", usize::MAX),
        ("logs", usize::MAX),
    ] {
        no_links(&dot_git.join(dir), depth, &mut budget)?;
    }
    Ok(())
}

/// Refuses a link among the entries of `dir` (and below, `depth` levels more). A missing
/// folder has none.
fn no_links(dir: &Path, depth: usize, budget: &mut usize) -> Result<(), Error> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(());
        }
        Err(e) => return Err(Error::Io(format!("git: {e}"))),
    };
    for entry in entries {
        let entry = entry.map_err(|e| Error::Io(format!("git: {e}")))?;
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| unsafe_repo("too many loose refs to check"))?;
        let kind = entry
            .file_type()
            .map_err(|e| Error::Io(format!("git: {e}")))?;
        if kind.is_symlink() {
            return Err(unsafe_repo("a link inside .git"));
        }
        if kind.is_dir() && depth > 0 {
            no_links(&entry.path(), depth - 1, budget)?;
        }
    }
    Ok(())
}

/// Refuses (`unsafeRepo`, with the links in `detail.paths`) when a folder on the way to any of
/// `paths` (project-relative) is a link: libgit2 would read or write through it, possibly out
/// of the project.
pub(crate) fn no_links_on_the_way<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = &'a str>,
) -> Result<(), Error> {
    let mut links = std::collections::BTreeSet::new();
    let mut seen = std::collections::HashSet::new();
    for rel in paths {
        let mut at = String::new();
        let parts: Vec<&str> = rel.split('/').collect();
        for part in &parts[..parts.len().saturating_sub(1)] {
            if !at.is_empty() {
                at.push('/');
            }
            at.push_str(part);
            if !seen.insert(at.clone()) {
                continue;
            }
            if fs::symlink_metadata(root.join(&at)).is_ok_and(|m| m.file_type().is_symlink()) {
                links.insert(at.clone());
            }
        }
    }
    if links.is_empty() {
        Ok(())
    } else {
        Err(Error::with_paths(
            Code::UnsafeRepo,
            "unsafe repository: a folder on the way is a link",
            links.into_iter().collect(),
        ))
    }
}

/// The tree of `index`'s stage-0 entries, built from the entries alone. The index's cached
/// tree (its `TREE` extension) is never taken: `.git/index` is agent-written, and libgit2's
/// `write_tree` returns a cached root id without looking at the entries.
pub(crate) fn entries_tree(r: &Repo, index: &git2::Index) -> Result<git2::Oid, Error> {
    let mut fresh = git2::Index::new().map_err(|e| r.err(e))?;
    for entry in index.iter() {
        if (entry.flags >> 12) & 0x3 != 0 {
            continue;
        }
        fresh.add(&entry).map_err(|e| r.err(e))?;
    }
    fresh.write_tree_to(&r.repo).map_err(|e| r.err(e))
}

/// Most bytes of one string read from the repository or a remote into an answer (a commit
/// summary, an author's name or email, a stash message).
pub const MAX_SHOWN_TEXT_BYTES: usize = 4096;

/// `text` cut to `MAX_SHOWN_TEXT_BYTES` on a character boundary, with `…` after the cut.
pub(crate) fn shown_text(text: String) -> String {
    if text.len() <= MAX_SHOWN_TEXT_BYTES {
        return text;
    }
    let mut end = MAX_SHOWN_TEXT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = text;
    cut.truncate(end);
    cut.push('…');
    cut
}

/// `shown_text` of bytes that may not be UTF-8.
pub(crate) fn shown_bytes(bytes: &[u8]) -> String {
    let head = &bytes[..bytes.len().min(MAX_SHOWN_TEXT_BYTES + 4)];
    let text = String::from_utf8_lossy(head).into_owned();
    if bytes.len() > head.len() && text.len() <= MAX_SHOWN_TEXT_BYTES {
        return format!("{text}…");
    }
    shown_text(text)
}

/// `merging` while a merge is in progress: the engine's own (its pull record) or one started
/// outside Senko (a `.git/MERGE_HEAD`). Checkout and stash push, pop and apply refuse then:
/// they would reset files the merge commit is about to record.
pub(crate) fn refuse_while_merging(r: &Repo) -> Result<(), Error> {
    if merge::merging(r) {
        return Err(Error::refused(
            Code::Merging,
            "a merge is in progress: commit, abort or discard it first",
        ));
    }
    Ok(())
}

/// A ref, branch or revision from the host: not empty, not an option, no control characters.
pub(crate) fn check_ref(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > MAX_REF_BYTES
        || name.starts_with('-')
        || name.chars().any(char::is_control)
    {
        return Err(bad_request("invalid ref name"));
    }
    Ok(())
}

impl Workspace {
    /// Where an incomplete checkout is remembered (`SE_CONFIGURE`'s `stateDir`): app data out of
    /// the agent's reach. `None` (the default): an incomplete checkout is reported and nothing is
    /// remembered.
    pub fn set_git_state(&mut self, dir: Option<std::path::PathBuf>) {
        self.git_state = dir;
    }

    /// The project's repository, for calls that need no buffers.
    pub fn git(&self) -> Git {
        Git::at(&self.root).with_state(self.git_state.clone())
    }

    pub fn git_status(&mut self) -> Result<GitStatus, Error> {
        self.git().status()
    }

    pub fn git_diff(&self, path: &str, staged: bool) -> Result<FileDiff, Error> {
        self.git().diff(path, staged)
    }

    pub fn git_stage(&mut self, path: &str, hunks: Option<&[String]>) -> Result<GitStatus, Error> {
        self.git().stage(path, hunks)
    }

    pub fn git_unstage(
        &mut self,
        path: &str,
        hunks: Option<&[String]>,
    ) -> Result<GitStatus, Error> {
        self.git().unstage(path, hunks)
    }

    pub fn git_commit(&mut self, message: &str, author: &Signature) -> Result<String, Error> {
        self.git().commit(message, author)
    }

    pub fn git_commit_expecting(
        &mut self,
        message: &str,
        author: &Signature,
        expect: &CommitExpect,
    ) -> Result<String, Error> {
        self.git().commit_expecting(message, author, expect)
    }

    pub fn git_discard_outside_merge(&mut self) -> Result<GitStatus, Error> {
        self.git().discard_outside_merge()
    }

    pub fn git_commit_preview(
        &mut self,
        message: &str,
        author: &Signature,
    ) -> Result<CommitPreview, Error> {
        self.git().commit_preview(message, author)
    }

    pub fn git_branches(&self) -> Result<Vec<BranchInfo>, Error> {
        self.git().branches()
    }

    pub fn git_log(
        &self,
        reference: Option<&str>,
        skip: usize,
        limit: usize,
    ) -> Result<Vec<CommitInfo>, Error> {
        self.git().log(reference, skip, limit)
    }

    pub fn git_remotes(&self) -> Result<Vec<RemoteInfo>, Error> {
        self.git().remotes()
    }

    /// Creates branch `name` at `from` (a branch, tag or commit; default HEAD). With
    /// `checkout`, switches to it as `git_checkout` does (and refuses as it does).
    pub fn git_branch_create(
        &mut self,
        name: &str,
        from: Option<&str>,
        checkout: bool,
    ) -> Result<GitStatus, Error> {
        guard(|| {
            let git = self.git();
            let mut repo = git.open()?;
            repo.state = self.git_state.clone();
            if checkout {
                self.no_unsaved_buffers()?;
            }
            branch::create(&repo, name, from, checkout)?;
            git.status_of(&repo)
        })
    }

    /// Switches to a local branch, or to any other revision detached. Refused with `dirty`
    /// while an open buffer has unsaved edits, `busy` while one is being saved, `conflict`
    /// (with the paths) when local changes are in the way, and `unsafeRepo` when a folder on
    /// the way is a link. Nothing is written then. Local changes the target does not touch
    /// stay, as git does it.
    pub fn git_checkout(&mut self, reference: &str) -> Result<GitStatus, Error> {
        guard(|| {
            let git = self.git();
            let mut repo = git.open()?;
            repo.state = self.git_state.clone();
            check_ref(reference)?;
            self.no_unsaved_buffers()?;
            branch::checkout(&repo, reference)?;
            git.status_of(&repo)
        })
    }

    /// `List` answers `[{"index","message","oid"}]`; the others answer the new `GitStatus`.
    /// Push, pop and apply change files in the working folder and refuse as `git_checkout`
    /// does; push with nothing to stash is `nothingToCommit`.
    pub fn git_stash(&mut self, op: StashOp) -> Result<Value, Error> {
        guard(|| {
            let git = self.git();
            let mut repo = git.open()?;
            repo.state = self.git_state.clone();
            if matches!(
                op,
                StashOp::Push { .. } | StashOp::Pop(_) | StashOp::Apply(_)
            ) {
                self.no_unsaved_buffers()?;
            }
            if let Some(list) = stash::run(&mut repo, op)? {
                return Ok(list);
            }
            serde_json::to_value(git.status_of(&repo)?).map_err(|e| Error::Invalid(e.to_string()))
        })
    }

    /// `dirty` with the unsaved buffers' paths, or `busy` while one is being saved.
    fn no_unsaved_buffers(&self) -> Result<(), Error> {
        let mut dirty: Vec<String> = self
            .buffers
            .values()
            .filter(|b| b.dirty())
            .map(|b| b.rel.clone())
            .collect();
        if !dirty.is_empty() {
            dirty.sort();
            return Err(Error::with_paths(
                Code::Dirty,
                "open files have unsaved changes",
                dirty,
            ));
        }
        if self.buffers.values().any(|b| b.saving()) {
            return Err(Error::refused(
                Code::Busy,
                "a file is being saved: try again",
            ));
        }
        Ok(())
    }
}
