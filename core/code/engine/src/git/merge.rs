//! Pull (fetch, then fast-forward or merge), the conflict list, resolving one file and
//! aborting a merge. Written for Senko.
//!
//! The merge is worked out in memory (`merge_commits` into an index of its own) on the
//! repository opened with an empty configuration, so nothing from the repository's config
//! (`merge.default`, rename limits, attribute files named there) changes it, and libgit2's
//! built-in text merge is the only one that runs: no merge driver, filter or hook. libgit2
//! never writes the working folder: the result goes through `switch` like a checkout (every
//! path checked as git checks paths, the whole change planned before the first write, local
//! changes and links in the way refused, undone on a failure).
//!
//! A merge with conflicts leaves git's own merging state, so it survives the app being killed
//! and real git reads it: the conflicted files with `<<<<<<<` markers in the folder (ours for
//! binary files, links and submodules), their three versions as conflict stages in the index,
//! and `MERGE_HEAD`, `MERGE_MSG`, `MERGE_MODE` and `ORIG_HEAD` in `.git`. A clean merge is
//! committed at once (author as given, parents HEAD and the remote branch). HEAD only moves
//! when the branch still points where it did when the pull began.
//!
//! Every write is planned first (`preflight` finds non-files at git's state names and locks)
//! and recorded before it starts: a `PullJournal` in the host's state folder (the record
//! checkout uses, out of the agent's reach) holds HEAD, the branch and each path's two
//! versions. A failure at any later step puts everything back from it (`rollback`); if that
//! can't finish, or the app dies, it stays, every call but abort is `checkoutIncomplete`, and
//! abort puts the project back from the journal alone. A merge left with conflicts keeps it
//! (`Merging`) so abort, status and the merge commit never depend on `.git/MERGE_HEAD`.
//!
//! Without a journal, abort puts HEAD's version of every path the merge changed back (the engine's writer again)
//! and removes the merging state; resolve writes one file's chosen side (or takes the folder's
//! copy once it has no markers left) and stages it.

use super::{
    Git, GitStatus, Repo, Signature, bad_request, check_ref,
    commit::check_identity,
    diff::{Content, worktree_blob},
    no_links_on_the_way,
    remote::{FetchRequest, Transfer, check_remote_name},
    switch::{self, IndexUpdate, Side, mode_of, zero_entry},
    worktree::{Worktree, index_entry, safe_path, unsafe_path},
};
use crate::workspace::{Code, Error, MAX_TEXT_BYTES, Workspace, guard};
use git2::{FileMode, IndexEntry, Oid, RepositoryState};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    io::Write,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// libgit2's own rename limit, given so that no configuration is read for it.
const RENAME_LIMIT: u32 = 1000;
/// The index entry's stage bits (`GIT_INDEX_ENTRY_STAGEMASK`, shift 12).
const STAGE_MASK: u16 = 0x3000;
const STAGE_SHIFT: u16 = 12;

/// `"ff"`: fast-forward only (a diverged branch is `rejected`); `"merge"`: fast-forward when
/// possible, else merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullMode {
    Ff,
    Merge,
}

/// `SE_GIT_PULL`: fetches `url` as `SE_GIT_FETCH` does, then brings
/// `<remoteName>/<branch>` (`branch` defaults to the checked-out branch's name) into HEAD.
/// `author` is the merge commit's author and committer; required with `mode: "merge"`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PullRequest {
    pub url: String,
    pub remote_name: String,
    #[serde(default)]
    pub branch: Option<String>,
    pub mode: PullMode,
    #[serde(default)]
    pub author: Option<Signature>,
}

impl PullRequest {
    /// The names and the author, checked before anything is fetched (`badRequest`). The URL
    /// is checked by the fetch (`remote_url`).
    pub fn check(&self) -> Result<(), Error> {
        check_remote_name(&self.remote_name)?;
        if let Some(branch) = &self.branch {
            check_ref(branch)?;
        }
        if self.mode == PullMode::Merge {
            let author = self
                .author
                .as_ref()
                .ok_or_else(|| bad_request("a merge needs an author"))?;
            check_identity(&author.name, "name")?;
            check_identity(&author.email, "email")?;
        }
        Ok(())
    }

    /// The fetch the pull starts with.
    pub fn fetch(&self) -> FetchRequest {
        FetchRequest {
            url: self.url.clone(),
            remote_name: self.remote_name.clone(),
            unshallow: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PullOutcome {
    UpToDate,
    FastForward,
    Merged,
    Conflicts,
}

/// What a pull did: `head` is HEAD's commit afterwards; `conflicts` the files left with
/// conflicts (sorted; empty unless `outcome` is `conflicts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullResult {
    pub outcome: PullOutcome,
    pub head: Option<String>,
    pub conflicts: Vec<String>,
}

/// How `git_resolve` settles a file: our side (HEAD's), theirs, or the folder's copy as the
/// person edited it (refused while it has conflict markers). A side that deleted the file
/// resolves by deleting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Take {
    Ours,
    Theirs,
    Working,
}

/// What `git_abort_merge` left: the status, and the files it kept because they no longer held
/// what the pull wrote (edited since: never overwritten). JSON: the status's fields and `kept`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AbortResult {
    #[serde(flatten)]
    pub status: GitStatus,
    pub kept: Vec<String>,
}

/// Which versions of a conflicted file exist (a side that deleted it has none).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Sides {
    pub base: bool,
    pub ours: bool,
    pub theirs: bool,
}

/// One conflicted file. The texts are there only for text files: `binary` (any version is
/// binary, a submodule, or not UTF-8) and `truncated` (a version over `MAX_TEXT_BYTES`, or past
/// the answer's budget of `MAX_TEXT_BYTES` in all: ask for this path alone) leave them out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConflictInfo {
    pub path: String,
    pub binary: bool,
    pub truncated: bool,
    pub present: Sides,
    pub base: Option<String>,
    pub ours: Option<String>,
    pub theirs: Option<String>,
}

/// A merge is in progress: `MERGE_HEAD` is there, or the journal records one.
pub(crate) fn merging(r: &Repo) -> bool {
    r.repo.state() == RepositoryState::Merge || recorded_merge(r).is_some()
}

/// The commits a merge in progress brings in: only the engine's own pull record's (never a
/// `.git/MERGE_HEAD`, which the agent's shell can write); `None` when no recorded merge is in
/// progress. `SE_GIT_COMMIT` takes its extra parents from here, and nothing reads parents
/// from the file.
pub(crate) fn merged_commits(r: &Repo) -> Result<Option<Vec<git2::Oid>>, Error> {
    match recorded_merge(r) {
        Some(journal) => Ok(Some(vec![
            git2::Oid::from_str(&journal.theirs).map_err(|e| r.err(e))?,
        ])),
        None => Ok(None),
    }
}

/// The merge files git leaves in `.git` while merging.
pub(crate) const MERGE_STATE_FILES: [&str; 3] = ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE"];

/// A merge started outside Senko: a `.git/MERGE_HEAD` (any file or link by that name) with no
/// merge the engine's own pull recorded. Its commits are never parents of anything.
pub(crate) fn outside_merge(r: &Repo) -> bool {
    recorded_merge(r).is_none()
        && std::fs::symlink_metadata(r.repo.path().join("MERGE_HEAD")).is_ok()
}

/// Removes an outside merge's state files (`MERGE_HEAD`, `MERGE_MSG`, `MERGE_MODE`): each by
/// unlinking its own name in `.git` (a link is removed as a link, never followed; a folder by
/// that name is removed with its contents, never following a link inside). The working files
/// and the index are not touched.
pub(crate) fn discard_outside_merge(r: &Repo) -> Result<(), Error> {
    if recorded_merge(r).is_some() {
        return Err(Error::refused(
            Code::Merging,
            "Senko's own merge is in progress: commit or abort it",
        ));
    }
    if !outside_merge(r) {
        return Err(Error::refused(
            Code::NotMerging,
            "no merge state to discard",
        ));
    }
    let dir = r.repo.path();
    for name in MERGE_STATE_FILES {
        let path = dir.join(name);
        match std::fs::symlink_metadata(&path) {
            // A folder by that name (the shell can make one): removed with what is in it,
            // links as links (`remove_dir_all` never follows one).
            Ok(meta) if meta.is_dir() => {
                std::fs::remove_dir_all(&path).map_err(|e| Error::Io(format!("git: {e}")))?
            }
            Ok(_) => std::fs::remove_file(&path).map_err(|e| Error::Io(format!("git: {e}")))?,
            Err(_) => {}
        }
    }
    Ok(())
}

/// GitStatus `mergeParents`: HEAD's commit (when there is one), then `merged_commits`.
pub(crate) fn merge_parents(r: &Repo) -> Result<Option<Vec<String>>, Error> {
    let Some(merged) = merged_commits(r)? else {
        return Ok(None);
    };
    let mut parents: Vec<String> = r
        .repo
        .head()
        .ok()
        .and_then(|h| h.target())
        .map(|h| h.to_string())
        .into_iter()
        .collect();
    parents.extend(merged.iter().map(git2::Oid::to_string));
    Ok(Some(parents))
}

fn not_merging() -> Error {
    Error::refused(Code::NotMerging, "no merge is in progress")
}

fn stage_of(entry: &IndexEntry) -> u16 {
    (entry.flags & STAGE_MASK) >> STAGE_SHIFT
}

/// A copy of `entry` at conflict stage `stage` (1 base, 2 ours, 3 theirs).
fn at_stage(entry: &IndexEntry, stage: u16) -> IndexEntry {
    IndexEntry {
        ctime: entry.ctime,
        mtime: entry.mtime,
        dev: entry.dev,
        ino: entry.ino,
        mode: entry.mode,
        uid: entry.uid,
        gid: entry.gid,
        file_size: entry.file_size,
        id: entry.id,
        flags: (entry.flags & !STAGE_MASK) | (stage << STAGE_SHIFT),
        flags_extended: entry.flags_extended,
        path: entry.path.clone(),
    }
}

fn path_of(entry: &IndexEntry) -> String {
    String::from_utf8_lossy(&entry.path).into_owned()
}

fn side_of(entry: &IndexEntry) -> Side {
    Side {
        id: entry.id,
        mode: mode_of(entry.mode),
    }
}

/// The three versions of each conflict in `index`, sorted by path.
type Conflict = (Option<IndexEntry>, Option<IndexEntry>, Option<IndexEntry>);

fn conflicts_of(r: &Repo, index: &git2::Index) -> Result<Vec<Conflict>, Error> {
    let mut out = Vec::new();
    for c in index.conflicts().map_err(|e| r.err(e))? {
        let c = c.map_err(|e| r.err(e))?;
        out.push((c.ancestor, c.our, c.their));
    }
    out.sort_by_key(|(a, o, t)| {
        o.as_ref()
            .or(t.as_ref())
            .or(a.as_ref())
            .map(path_of)
            .unwrap_or_default()
    });
    Ok(out)
}

/// Every path a conflict names (any version).
fn conflict_paths(conflicts: &[Conflict]) -> BTreeSet<String> {
    conflicts
        .iter()
        .flat_map(|(a, o, t)| [a, o, t])
        .flatten()
        .map(path_of)
        .collect()
}

static TEMP: AtomicU64 = AtomicU64::new(0);

/// Writes `.git/<name>` as a new file renamed into place (a link there is replaced, never
/// followed).
fn write_state(r: &Repo, name: &str, contents: &str) -> Result<(), Error> {
    let dir = r.repo.path();
    let temp = dir.join(format!(
        ".senko-merge-{}-{}",
        std::process::id(),
        TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let io = |e: std::io::Error| Error::Io(format!("git: {e}"));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .and_then(|mut file| file.write_all(contents.as_bytes()))
        .and_then(|()| std::fs::rename(&temp, dir.join(name)));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(io(e));
    }
    Ok(())
}

/// The checked-out branch's full ref (`None`: HEAD detached) and HEAD's commit (`None` before
/// the first commit).
fn head_state(r: &Repo) -> Result<(Option<String>, Option<Oid>), Error> {
    let head = r.repo.find_reference("HEAD").map_err(|e| r.err(e))?;
    let local = head
        .symbolic_target()
        .ok()
        .flatten()
        .filter(|t| t.starts_with("refs/heads/"))
        .map(str::to_string);
    let oid = match r.repo.head() {
        Ok(head) => Some(head.peel_to_commit().map_err(|e| r.err(e))?.id()),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => None,
        Err(e) => return Err(r.err(e)),
    };
    Ok((local, oid))
}

/// Moves the checked-out branch (or a detached HEAD) to `to`, only if it is still at `from`.
fn move_head(
    r: &Repo,
    local: Option<&str>,
    from: Option<Oid>,
    to: Oid,
    message: &str,
) -> Result<(), Error> {
    let moved = match (local, from) {
        (Some(name), Some(from)) => r
            .repo
            .reference_matching(name, to, true, from, message)
            .map(drop),
        (Some(name), None) => r.repo.reference(name, to, false, message).map(drop),
        (None, _) => r.repo.set_head_detached(to),
    };
    moved.map_err(|e| match e.code() {
        git2::ErrorCode::Modified | git2::ErrorCode::Exists => Error::refused(
            Code::Conflict,
            "the branch moved while pulling: check the files and pull again",
        ),
        _ => r.err(e),
    })
}

/// Paths whose index entry differs from `tree` (staged changes).
fn staged_paths(
    r: &Repo,
    tree: &git2::Tree<'_>,
    index: &git2::Index,
) -> Result<Vec<String>, Error> {
    let diff = r
        .repo
        .diff_tree_to_index(Some(tree), Some(index), None)
        .map_err(|e| r.err(e))?;
    Ok(diff
        .deltas()
        .map(|d| {
            let file = if d.new_file().id().is_zero() {
                d.old_file()
            } else {
                d.new_file()
            };
            String::from_utf8_lossy(file.path_bytes().unwrap_or_default()).into_owned()
        })
        .collect())
}

/// Pulls `<remoteName>/<branch>` (already fetched) into HEAD. `r` is the repository as
/// opened for local work, `m` the same one with an empty configuration (for the merge).
pub(crate) fn pull(r: &Repo, m: &Repo, request: &PullRequest) -> Result<PullResult, Error> {
    if merging(r) {
        return Err(Error::refused(
            Code::Merging,
            "a merge is in progress: commit or abort it first",
        ));
    }
    let mut index = r.repo.index().map_err(|e| r.err(e))?;
    if index.has_conflicts() {
        let paths = conflict_paths(&conflicts_of(r, &index)?);
        return Err(Error::with_paths(
            Code::Conflict,
            "resolve the conflicts first",
            paths.into_iter().collect(),
        ));
    }
    let (local, ours) = head_state(r)?;
    let branch = match (&request.branch, &local) {
        (Some(branch), _) => branch.clone(),
        (None, Some(local)) => local["refs/heads/".len()..].to_string(),
        (None, None) => return Err(bad_request("HEAD is detached: name the branch to pull")),
    };
    let label = format!("{}/{}", request.remote_name, branch);
    let tracking = format!("refs/remotes/{label}");
    if !git2::Reference::is_valid_name(&tracking) {
        return Err(bad_request("invalid branch name"));
    }
    let theirs = r
        .repo
        .refname_to_id(&tracking)
        .map_err(|_| Error::refused(Code::NotFound, "the remote has no such branch"))?;
    let their_tree = r
        .repo
        .find_commit(theirs)
        .and_then(|c| c.tree())
        .map_err(|e| r.err(e))?;
    switch::check_tree(r, &their_tree)?;
    let up_to_date = || PullResult {
        outcome: PullOutcome::UpToDate,
        head: ours.map(|o| o.to_string()),
        conflicts: Vec::new(),
    };
    let Some(ours) = ours else {
        fast_forward(r, &mut index, local.as_deref(), None, theirs)?;
        return Ok(moved(PullOutcome::FastForward, theirs));
    };
    if ours == theirs {
        return Ok(up_to_date());
    }
    let base = r.repo.merge_base(ours, theirs).map_err(|e| match e.code() {
        git2::ErrorCode::NotFound => Error::refused(
            Code::Invalid,
            "the branch and the remote's share no history (or a shallow clone cut it off: fetch the full history)",
        ),
        _ => r.err(e),
    })?;
    if base == theirs {
        return Ok(up_to_date());
    }
    if base == ours {
        fast_forward(r, &mut index, local.as_deref(), Some(ours), theirs)?;
        return Ok(moved(PullOutcome::FastForward, theirs));
    }
    if request.mode == PullMode::Ff {
        return Err(Error::refused(
            Code::Rejected,
            "the branch and the remote's have diverged: pull with merge",
        ));
    }
    let author = request
        .author
        .as_ref()
        .ok_or_else(|| bad_request("a merge needs an author"))?;
    merge(
        r,
        m,
        &mut index,
        Merge {
            local: local.as_deref(),
            ours,
            theirs,
            label: &label,
            author,
        },
    )
}

fn moved(outcome: PullOutcome, head: Oid) -> PullResult {
    PullResult {
        outcome,
        head: Some(head.to_string()),
        conflicts: Vec::new(),
    }
}

/// HEAD's tree to `to`'s through `switch`, then the branch moves.
fn fast_forward(
    r: &Repo,
    index: &mut git2::Index,
    local: Option<&str>,
    ours: Option<Oid>,
    to: Oid,
) -> Result<(), Error> {
    let target = r
        .repo
        .find_commit(to)
        .and_then(|c| c.tree())
        .map_err(|e| r.err(e))?;
    let current = match ours {
        Some(ours) => Some(
            r.repo
                .find_commit(ours)
                .and_then(|c| c.tree())
                .map_err(|e| r.err(e))?,
        ),
        None => None,
    };
    let changes = switch::changes(r, current.as_ref(), &target)?;
    no_links_on_the_way(&r.root, changes.iter().map(|c| c.path.as_str()))?;
    let in_way = switch::in_the_way(r, index, &changes)?;
    if !in_way.is_empty() {
        return Err(switch::conflict(in_way));
    }
    apply(
        r,
        index,
        Apply {
            local,
            ours,
            theirs: to,
            new_head: Some(to),
            changes,
            conflicts: Vec::new(),
            merge_msg: None,
        },
    )
}

struct Merge<'a> {
    local: Option<&'a str>,
    ours: Oid,
    theirs: Oid,
    label: &'a str,
    author: &'a Signature,
}

/// Whether a blob can be merged as text: a regular file, at most `MAX_TEXT_BYTES`, not binary.
fn text_blob<'r>(m: &'r Repo, entry: &IndexEntry) -> Result<Option<git2::Blob<'r>>, Error> {
    if !matches!(entry.mode, 0o100_644 | 0o100_755) {
        return Ok(None);
    }
    let odb = m.repo.odb().map_err(|e| m.err(e))?;
    let (size, _) = odb.read_header(entry.id).map_err(|e| m.err(e))?;
    if size as u64 > MAX_TEXT_BYTES {
        return Ok(None);
    }
    let blob = m.repo.find_blob(entry.id).map_err(|e| m.err(e))?;
    Ok((!blob.is_binary()).then_some(blob))
}

/// What the folder holds for one conflict: the text merged with markers when both sides are
/// text files at one path; otherwise our version (theirs when we deleted it), each side at its
/// own path when a rename split them.
fn in_folder(m: &Repo, conflict: &Conflict, label: &str) -> Result<Vec<(String, Side)>, Error> {
    let (ancestor, ours, theirs) = conflict;
    match (ours, theirs) {
        (Some(o), Some(t)) if o.path == t.path => {
            let path = path_of(o);
            if let (Some(ob), Some(tb)) = (text_blob(m, o)?, text_blob(m, t)?) {
                let ab = match ancestor {
                    Some(a) => text_blob(m, a)?,
                    None => None,
                };
                let empty: &[u8] = &[];
                let mut base = git2::MergeFileInput::new();
                base.content(ab.as_ref().map_or(empty, |b| b.content()))
                    .path(path.as_str());
                let mut mine = git2::MergeFileInput::new();
                mine.content(ob.content())
                    .path(path.as_str())
                    .mode(Some(mode_of(o.mode)));
                let mut other = git2::MergeFileInput::new();
                other
                    .content(tb.content())
                    .path(path.as_str())
                    .mode(Some(mode_of(t.mode)));
                let mut opts = git2::MergeFileOptions::new();
                opts.our_label("HEAD").their_label(label);
                let merged = git2::merge_file(&base, &mine, &other, Some(&mut opts))
                    .map_err(|e| m.err(e))?;
                let id = m.repo.blob(merged.content()).map_err(|e| m.err(e))?;
                return Ok(vec![(
                    path,
                    Side {
                        id,
                        mode: mode_of(o.mode),
                    },
                )]);
            }
            Ok(vec![(path, side_of(o))])
        }
        (Some(o), Some(t)) => Ok(vec![(path_of(o), side_of(o)), (path_of(t), side_of(t))]),
        (Some(o), None) => Ok(vec![(path_of(o), side_of(o))]),
        (None, Some(t)) => Ok(vec![(path_of(t), side_of(t))]),
        (None, None) => Ok(Vec::new()),
    }
}

fn merge(r: &Repo, m: &Repo, index: &mut git2::Index, job: Merge<'_>) -> Result<PullResult, Error> {
    let head_tree = r
        .repo
        .find_commit(job.ours)
        .and_then(|c| c.tree())
        .map_err(|e| r.err(e))?;
    switch::check_tree(r, &head_tree)?;
    let staged = staged_paths(r, &head_tree, index)?;
    if !staged.is_empty() {
        return Err(Error::with_paths(
            Code::Conflict,
            "staged changes: commit or unstage them before a merge",
            staged,
        ));
    }
    // In memory, with libgit2's defaults and nothing from the repository's configuration.
    let ours_commit = m.repo.find_commit(job.ours).map_err(|e| m.err(e))?;
    let theirs_commit = m.repo.find_commit(job.theirs).map_err(|e| m.err(e))?;
    let mut opts = git2::MergeOptions::new();
    opts.find_renames(true).target_limit(RENAME_LIMIT);
    let merged = m
        .repo
        .merge_commits(&ours_commit, &theirs_commit, Some(&opts))
        .map_err(|e| m.err(e))?;
    let mut bad = Vec::new();
    for entry in merged.iter() {
        match std::str::from_utf8(&entry.path) {
            Ok(path) if safe_path(path) => {}
            _ => bad.push(path_of(&entry)),
        }
    }
    if !bad.is_empty() {
        return Err(unsafe_path(bad));
    }
    let conflicts = conflicts_of(m, &merged)?;
    // The tree the folder is to hold: the merge's clean entries and each conflict's file.
    let collides = |path: String| {
        move |_| {
            Error::with_paths(
                Code::Conflict,
                "the merge puts a file where a folder is (or the other way round): merge on a computer",
                vec![path],
            )
        }
    };
    let mut folder = git2::Index::new().map_err(|e| m.err(e))?;
    for entry in merged.iter().filter(|e| stage_of(e) == 0) {
        folder.add(&entry).map_err(collides(path_of(&entry)))?;
    }
    for conflict in &conflicts {
        for (path, side) in in_folder(m, conflict, job.label)? {
            folder
                .add(&zero_entry(&path, side))
                .map_err(collides(path.clone()))?;
        }
    }
    let folder_tree = folder
        .write_tree_to(&r.repo)
        .and_then(|id| r.repo.find_tree(id))
        .map_err(|e| r.err(e))?;
    let message = format!("Merge remote-tracking branch '{}'", job.label);
    // A clean merge's commit is made first (no ref moves until the files are written).
    let commit = if conflicts.is_empty() {
        let signature = git2::Signature::now(job.author.name.trim(), job.author.email.trim())
            .map_err(|_| bad_request("invalid author"))?;
        let ours_commit = r.repo.find_commit(job.ours).map_err(|e| r.err(e))?;
        let theirs_commit = r.repo.find_commit(job.theirs).map_err(|e| r.err(e))?;
        Some(
            r.repo
                .commit(
                    None,
                    &signature,
                    &signature,
                    &message,
                    &folder_tree,
                    &[&ours_commit, &theirs_commit],
                )
                .map_err(|e| r.err(e))?,
        )
    } else {
        None
    };
    let changes = switch::changes(r, Some(&head_tree), &folder_tree)?;
    no_links_on_the_way(&r.root, changes.iter().map(|c| c.path.as_str()))?;
    let in_way = switch::in_the_way(r, index, &changes)?;
    if !in_way.is_empty() {
        return Err(switch::conflict(in_way));
    }
    let paths = conflict_paths(&conflicts);
    let merge_msg = (!conflicts.is_empty()).then(|| {
        let mut text = format!("{message}\n\n# Conflicts:\n");
        for path in &paths {
            text.push_str(&format!("#\t{path}\n"));
        }
        text
    });
    apply(
        r,
        index,
        Apply {
            local: job.local,
            ours: Some(job.ours),
            theirs: job.theirs,
            new_head: commit,
            changes,
            conflicts,
            merge_msg,
        },
    )?;
    Ok(match commit {
        Some(commit) => moved(PullOutcome::Merged, commit),
        None => PullResult {
            outcome: PullOutcome::Conflicts,
            head: Some(job.ours.to_string()),
            conflicts: paths.into_iter().collect(),
        },
    })
}

/// What a pull writes, all of it known before its first write.
struct Apply<'a> {
    local: Option<&'a str>,
    ours: Option<Oid>,
    theirs: Oid,
    /// Where HEAD moves (a fast-forward, a clean merge's commit); `None`: it stays.
    new_head: Option<Oid>,
    changes: Vec<switch::Change>,
    /// The conflicts to stage, and git's message for them (`MERGE_MSG`).
    conflicts: Vec<Conflict>,
    merge_msg: Option<String>,
}

/// The names in `.git` a pull writes.
fn state_names(a: &Apply<'_>) -> Vec<&'static str> {
    let mut names = Vec::new();
    if a.ours.is_some() {
        names.push("ORIG_HEAD");
    }
    if a.merge_msg.is_some() {
        names.extend(["MERGE_MSG", "MERGE_MODE", "MERGE_HEAD"]);
    }
    names
}

/// What would make a later step fail, found before anything is written: something not a
/// file where a state file goes (`unsafeRepo`), a lock on the index or the branch (`busy`).
fn preflight(r: &Repo, a: &Apply<'_>) -> Result<(), Error> {
    let dir = r.repo.path();
    for name in state_names(a) {
        match std::fs::symlink_metadata(dir.join(name)) {
            Ok(meta) if meta.is_file() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                return Err(Error::with_paths(
                    Code::UnsafeRepo,
                    "unsafe repository: something other than a file is where git keeps its merge state",
                    vec![format!(".git/{name}")],
                ));
            }
        }
    }
    let mut locks = vec!["index.lock".to_string()];
    locks.extend(a.local.map(|b| format!("{b}.lock")));
    for lock in locks {
        if std::fs::symlink_metadata(dir.join(&lock)).is_ok() {
            return Err(Error::refused(
                Code::Busy,
                "git is in use (a .lock file is there): try again",
            ));
        }
    }
    Ok(())
}

/// Writes a planned pull: the journal in the state folder first, then git's state (ORIG_HEAD,
/// MERGE_*, the branch), then the folder, then the index. Any failure after the journal puts
/// everything back from the journal (`rollback`) and returns the failure; if that can't finish
/// the journal stays (`checkoutIncomplete`), and abort finishes it later. A merge left with
/// conflicts keeps its journal (`Merging`) until it is committed or aborted.
fn apply(r: &Repo, index: &mut git2::Index, a: Apply<'_>) -> Result<(), Error> {
    preflight(r, &a)?;
    let mut journal = switch::PullJournal {
        phase: switch::PullPhase::Writing,
        ours: a.ours.map(|o| o.to_string()),
        theirs: a.theirs.to_string(),
        branch: a.local.map(str::to_string),
        changes: a.changes.iter().map(switch::JournalChange::of).collect(),
        conflicts: Vec::new(),
        moved_to: a.new_head.map(|h| h.to_string()),
    };
    let state = r.state.as_deref();
    switch::save_pull(state, &r.root, &journal)?;
    crate::hooks::at("pull-journal");
    let paths = conflict_paths(&a.conflicts);
    let written = write_pull(r, index, &a).and_then(|()| {
        if a.merge_msg.is_some() {
            journal.phase = switch::PullPhase::Merging;
            journal.conflicts = paths.into_iter().collect();
            switch::save_pull(state, &r.root, &journal)
        } else {
            switch::clear_pull(state, &r.root);
            Ok(())
        }
    });
    written.map_err(|error| undo(r, &journal, error))
}

fn write_pull(r: &Repo, index: &mut git2::Index, a: &Apply<'_>) -> Result<(), Error> {
    if let Some(ours) = a.ours {
        write_state(r, "ORIG_HEAD", &format!("{ours}\n"))?;
    }
    if let Some(message) = &a.merge_msg {
        write_state(r, "MERGE_MSG", message)?;
        write_state(r, "MERGE_MODE", "")?;
        write_state(r, "MERGE_HEAD", &format!("{}\n", a.theirs))?;
    }
    if let Some(head) = a.new_head {
        move_head(r, a.local, a.ours, head, "pull")?;
    }
    crate::hooks::at("pull-state");
    switch::write_changes(r, index, &a.changes, IndexUpdate::All, None)?;
    crate::hooks::at("pull-written");
    // The conflicts' three versions as stages in the index.
    for path in conflict_paths(&a.conflicts) {
        index.remove_path(Path::new(&path)).map_err(|e| r.err(e))?;
    }
    for (ancestor, ours, theirs) in &a.conflicts {
        for (stage, entry) in [(1u16, ancestor), (2, ours), (3, theirs)] {
            if let Some(entry) = entry {
                index.add(&at_stage(entry, stage)).map_err(|e| r.err(e))?;
            }
        }
    }
    index.write().map_err(|e| r.err(e))
}

/// After a failed step: the journal's rollback, then `error`; or `checkoutIncomplete` when the
/// rollback could not finish (the journal stays for abort).
fn undo(r: &Repo, journal: &switch::PullJournal, error: Error) -> Error {
    crate::hooks::at("pull-rollback");
    match rollback(r, journal) {
        Ok(kept) if kept.is_empty() => error,
        Ok(kept) => with_kept(error, kept),
        Err(left) => incomplete(left),
    }
}

/// `error` with `detail.kept`: the files the undo left alone because they were edited meanwhile.
fn with_kept(error: Error, kept: Vec<String>) -> Error {
    let message = match &error {
        Error::Refused { message, .. } | Error::Detailed { message, .. } => message.clone(),
        Error::Invalid(m) | Error::Io(m) | Error::Limit(m) => m.clone(),
        other => other.to_string(),
    };
    let mut detail = error
        .detail()
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    detail["kept"] = serde_json::json!(kept);
    Error::Detailed {
        code: error.code(),
        message: format!("{message}; files edited meanwhile were kept"),
        detail,
    }
}

fn incomplete(paths: Vec<String>) -> Error {
    Error::Detailed {
        code: Code::CheckoutIncomplete,
        message: "the pull stopped partway and could not be put back yet: abort the merge".into(),
        detail: serde_json::json!({ "paths": paths, "pull": true }),
    }
}

/// Puts the project back where the pull found it, from the journal alone (never from
/// `MERGE_HEAD`, the index's stages or anything else in `.git`): each path's old version in the
/// folder (only where the file still holds what the pull wrote: anything else was saved since
/// and is kept, `Ok` lists those) and in the index; the branch back to its old commit only by
/// compare-and-swap from the commit the pull set (a branch the pull never moved, or one moved
/// again since, keeps its commits); git's merge state gone. Then the journal goes. `Err` with
/// what could not be put back (the journal stays).
pub(crate) fn rollback(r: &Repo, j: &switch::PullJournal) -> Result<Vec<String>, Vec<String>> {
    let all = || j.changes.iter().map(|c| c.path.clone()).collect::<Vec<_>>();
    let symlinks = r
        .repo
        .config()
        .and_then(|c| c.get_bool("core.symlinks"))
        .unwrap_or(true);
    let Ok(tree) = Worktree::open(&r.root) else {
        return Err(all());
    };
    let (mut left, mut kept) = (Vec::new(), Vec::new());
    for c in j.changes.iter().rev() {
        let (old, new) = (switch::side_from(&c.old), switch::side_from(&c.new));
        if old.is_some_and(|s| s.gitlink()) || new.is_some_and(|s| s.gitlink()) {
            continue;
        }
        // Only what the pull wrote is put back; anything else there was saved since.
        let now = match worktree_blob(r, &c.path, None) {
            Ok(Content::Blob(id, _)) => Some(id),
            Ok(_) => None,
            Err(_) => {
                left.push(c.path.clone());
                continue;
            }
        };
        if now == old.map(|s| s.id) {
            continue;
        }
        if now != new.map(|s| s.id) {
            kept.push(c.path.clone());
            continue;
        }
        if switch::put(r, &tree, &c.path, old, symlinks).is_err() {
            left.push(c.path.clone());
        }
    }
    let indexed = r.repo.index().and_then(|mut index| {
        index.read(true)?;
        for c in &j.changes {
            index.remove_path(Path::new(&c.path))?;
            if let Some(old) = switch::side_from(&c.old) {
                index.add(&zero_entry(&c.path, old))?;
            }
        }
        index.write()
    });
    if indexed.is_err() {
        left.extend(all());
    }
    // The branch goes back only from exactly where the pull set it (compare-and-swap): a branch
    // the pull never moved, or one moved again since, stays where it is.
    let parse = |o: &Option<String>| o.as_deref().and_then(|o| Oid::from_str(o).ok());
    let (ours, moved_to) = (parse(&j.ours), parse(&j.moved_to));
    if let Some(moved_to) = moved_to {
        let head = match &j.branch {
            Some(branch) if r.repo.refname_to_id(branch).ok() == Some(moved_to) => match ours {
                Some(ours) => r
                    .repo
                    .reference_matching(branch, ours, true, moved_to, "pull: put back")
                    .map(drop),
                None => r.repo.find_reference(branch).and_then(|mut b| b.delete()),
            },
            None if r.repo.head().ok().and_then(|h| h.target()) == Some(moved_to) => match ours {
                Some(ours) => r.repo.set_head_detached(ours),
                None => Ok(()),
            },
            _ => Ok(()),
        };
        if head.is_err() {
            left.push(j.branch.clone().unwrap_or_else(|| "HEAD".into()));
        }
    }
    let dir = r.repo.path();
    for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE"] {
        if std::fs::symlink_metadata(dir.join(name)).is_ok_and(|m| !m.is_dir())
            && std::fs::remove_file(dir.join(name)).is_err()
        {
            left.push(format!(".git/{name}"));
        }
    }
    if !left.is_empty() {
        left.sort();
        left.dedup();
        return Err(left);
    }
    switch::clear_pull(r.state.as_deref(), &r.root);
    kept.sort();
    Ok(kept)
}

/// The merge in progress the journal records, while HEAD is still where it began.
pub(crate) fn recorded_merge(r: &Repo) -> Option<switch::PullJournal> {
    let journal = switch::load_pull(r.state.as_deref(), &r.root)?;
    let head = r
        .repo
        .head()
        .ok()
        .and_then(|h| h.target())
        .map(|h| h.to_string());
    (journal.phase == switch::PullPhase::Merging && journal.ours == head).then_some(journal)
}

/// Back to HEAD: every path the merge changed gets HEAD's version again (conflicted files
/// whatever they hold now; other files only while they still match the index, else
/// `conflict`), and the merging state goes.
pub(crate) fn abort(r: &Repo) -> Result<(), Error> {
    if !merging(r) {
        return Err(not_merging());
    }
    let head = r
        .repo
        .head()
        .and_then(|h| h.peel_to_commit())
        .map_err(|e| r.err(e))?;
    let head_tree = head.tree().map_err(|e| r.err(e))?;
    switch::check_tree(r, &head_tree)?;
    let mut index = r.repo.index().map_err(|e| r.err(e))?;
    let conflicted = conflict_paths(&conflicts_of(r, &index)?);
    let bad: Vec<String> = conflicted
        .iter()
        .filter(|p| !safe_path(p))
        .cloned()
        .collect();
    if !bad.is_empty() {
        return Err(unsafe_path(bad));
    }
    // What is there now: the index's entries, and each conflicted file as it is in the folder.
    let mut current = git2::Index::new().map_err(|e| r.err(e))?;
    for entry in index.iter() {
        if stage_of(&entry) == 0 && !conflicted.contains(&path_of(&entry)) {
            current.add(&entry).map_err(|e| r.err(e))?;
        }
    }
    for path in &conflicted {
        if let Content::Blob(id, Some((mode, _))) = worktree_blob(r, path, None)? {
            let side = Side {
                id,
                mode: mode_of(mode),
            };
            current.add(&zero_entry(path, side)).map_err(|e| r.err(e))?;
        }
    }
    let current_tree = current
        .write_tree_to(&r.repo)
        .and_then(|id| r.repo.find_tree(id))
        .map_err(|e| r.err(e))?;
    let changes = switch::changes(r, Some(&current_tree), &head_tree)?;
    no_links_on_the_way(&r.root, changes.iter().map(|c| c.path.as_str()))?;
    let others: Vec<switch::Change> = changes
        .iter()
        .filter(|c| !conflicted.contains(&c.path))
        .cloned()
        .collect();
    let in_way = switch::in_the_way(r, &index, &others)?;
    if !in_way.is_empty() {
        return Err(switch::conflict(in_way));
    }
    // The conflict stages go; HEAD's entry stands for each such path unless it changes below.
    for path in &conflicted {
        index.remove_path(Path::new(path)).map_err(|e| r.err(e))?;
        if let Ok(entry) = head_tree.get_path(Path::new(path)) {
            let side = Side {
                id: entry.id(),
                mode: mode_of(entry.filemode() as u32),
            };
            index.add(&zero_entry(path, side)).map_err(|e| r.err(e))?;
        }
    }
    let memory = switch::Memory::of(r.state.as_deref(), &r.root, Some(head.id()), head.id());
    switch::write_changes(r, &mut index, &changes, IndexUpdate::All, memory.as_ref())?;
    index.write().map_err(|e| r.err(e))?;
    r.repo.cleanup_state().map_err(|e| r.err(e))
}

/// A line of the file starts with `<<<<<<<` or `>>>>>>>`.
fn has_markers(text: &[u8]) -> bool {
    text.split(|&b| b == b'\n')
        .any(|line| line.starts_with(b"<<<<<<<") || line.starts_with(b">>>>>>>"))
}

/// Settles the conflict at `rel` as `take` says and stages the result.
pub(crate) fn resolve(r: &Repo, rel: &str, take: Take) -> Result<(), Error> {
    if !merging(r) {
        return Err(not_merging());
    }
    let mut index = r.repo.index().map_err(|e| r.err(e))?;
    let conflict = index
        .conflict_get(Path::new(rel))
        .map_err(|_| Error::refused(Code::Invalid, "that file has no conflict"))?;
    let tree = Worktree::open(&r.root)?;
    let gitlink = [&conflict.ancestor, &conflict.our, &conflict.their]
        .into_iter()
        .flatten()
        .any(|e| e.mode == 0o160_000);
    let entry = match take {
        Take::Ours | Take::Theirs => {
            let chosen = if take == Take::Ours {
                conflict.our
            } else {
                conflict.their
            };
            match chosen.map(|e| side_of(&e)) {
                None => {
                    if !gitlink {
                        tree.remove(rel)?;
                    }
                    None
                }
                Some(side) if side.gitlink() => Some(zero_entry(rel, side)),
                Some(side) => {
                    let symlinks = r
                        .repo
                        .config()
                        .and_then(|c| c.get_bool("core.symlinks"))
                        .unwrap_or(true);
                    let blob = r.repo.find_blob(side.id).map_err(|e| r.err(e))?;
                    let stat = match side.mode {
                        FileMode::Link if symlinks => tree.write_link(rel, blob.content())?,
                        mode => {
                            tree.write_file(rel, blob.content(), mode == FileMode::BlobExecutable)?
                        }
                    };
                    Some(index_entry(rel, side.id, side.index_mode(), &stat))
                }
            }
        }
        Take::Working => {
            if gitlink {
                return Err(Error::refused(
                    Code::Invalid,
                    "a submodule conflict: take ours or theirs",
                ));
            }
            match worktree_blob(r, rel, None)? {
                Content::Blob(id, Some((mode, stat))) => {
                    let odb = r.repo.odb().map_err(|e| r.err(e))?;
                    let (size, _) = odb.read_header(id).map_err(|e| r.err(e))?;
                    if mode != 0o120_000 && size as u64 <= MAX_TEXT_BYTES {
                        let blob = r.repo.find_blob(id).map_err(|e| r.err(e))?;
                        if !blob.is_binary() && has_markers(blob.content()) {
                            return Err(Error::refused(
                                Code::MarkersRemain,
                                "conflict markers remain: edit them out first",
                            ));
                        }
                    }
                    Some(index_entry(rel, id, mode, &stat))
                }
                _ => None,
            }
        }
    };
    index.remove_path(Path::new(rel)).map_err(|e| r.err(e))?;
    if let Some(entry) = entry {
        index.add(&entry).map_err(|e| r.err(e))?;
    }
    index.write().map_err(|e| r.err(e))
}

impl Git {
    /// The index's conflicts (all of them, or the one at `only`), sorted by path, with their
    /// texts as `ConflictInfo` says.
    pub fn conflicts(&self, only: Option<&str>) -> Result<Vec<ConflictInfo>, Error> {
        guard(|| {
            let only = only.map(|p| self.rel(p)).transpose()?;
            let r = self.open()?;
            let index = r.repo.index().map_err(|e| r.err(e))?;
            let odb = r.repo.odb().map_err(|e| r.err(e))?;
            let mut budget = MAX_TEXT_BYTES;
            let mut out = Vec::new();
            for (ancestor, ours, theirs) in conflicts_of(&r, &index)? {
                let path = ours
                    .as_ref()
                    .or(theirs.as_ref())
                    .or(ancestor.as_ref())
                    .map(path_of)
                    .unwrap_or_default();
                if only.as_ref().is_some_and(|p| *p != path) {
                    continue;
                }
                let sides = [&ancestor, &ours, &theirs];
                let mut info = ConflictInfo {
                    path,
                    binary: false,
                    truncated: false,
                    present: Sides {
                        base: ancestor.is_some(),
                        ours: ours.is_some(),
                        theirs: theirs.is_some(),
                    },
                    base: None,
                    ours: None,
                    theirs: None,
                };
                let mut sizes = 0u64;
                for entry in sides.iter().copied().flatten() {
                    if entry.mode == 0o160_000 {
                        info.binary = true;
                        continue;
                    }
                    let (size, _) = odb.read_header(entry.id).map_err(|e| r.err(e))?;
                    if size as u64 > MAX_TEXT_BYTES {
                        info.truncated = true;
                    }
                    sizes += size as u64;
                }
                if !info.binary && !info.truncated && sizes > budget {
                    info.truncated = true;
                }
                if !info.binary && !info.truncated {
                    let mut texts = [None, None, None];
                    for (at, entry) in sides.iter().enumerate() {
                        let Some(entry) = entry else { continue };
                        let blob = r.repo.find_blob(entry.id).map_err(|e| r.err(e))?;
                        match std::str::from_utf8(blob.content()) {
                            Ok(text) if !blob.is_binary() => texts[at] = Some(text.to_string()),
                            _ => info.binary = true,
                        }
                    }
                    if !info.binary {
                        budget -= sizes;
                        let [base, ours, theirs] = texts;
                        (info.base, info.ours, info.theirs) = (base, ours, theirs);
                    }
                }
                out.push(info);
            }
            Ok(out)
        })
    }
}

impl Workspace {
    /// Fetches as `SE_GIT_FETCH` does, then pulls (`git_merge_fetched`). Checks the request,
    /// unsaved buffers and a merge in progress before anything is fetched.
    pub fn git_pull(&mut self, request: &PullRequest, t: &Transfer) -> Result<PullResult, Error> {
        self.git_pull_check(request)?;
        self.git().fetch(&request.fetch(), t)?;
        self.git_merge_fetched(request)
    }

    /// What `git_pull` refuses before it fetches: a bad request (`badRequest`), unsaved
    /// buffers (`dirty`, `busy`), no repository, a merge in progress (`merging`).
    pub fn git_pull_check(&self, request: &PullRequest) -> Result<(), Error> {
        guard(|| {
            request.check()?;
            self.no_unsaved_buffers()?;
            let r = self.git().open()?;
            if merging(&r) {
                return Err(Error::refused(
                    Code::Merging,
                    "a merge is in progress: commit or abort it first",
                ));
            }
            Ok(())
        })
    }

    /// The pull's local part, after its fetch: up to date, a fast-forward, a merge commit, or a
    /// merge left with conflicts (see the module notes). Refused, with nothing written:
    /// `dirty`/`busy`, `merging`, `conflict` (local or staged changes in the way, with the
    /// paths), `unsafeRepo`, `notFound` (no such remote branch), `rejected` (diverged with
    /// `mode: "ff"`), `badRequest`.
    pub fn git_merge_fetched(&mut self, request: &PullRequest) -> Result<PullResult, Error> {
        guard(|| {
            request.check()?;
            let git = self.git();
            let mut r = git.open()?;
            r.state = self.git_state.clone();
            let m = git.open_for_network()?;
            self.no_unsaved_buffers()?;
            pull(&r, &m, request)
        })
    }

    pub fn git_conflicts(&self, only: Option<&str>) -> Result<Vec<ConflictInfo>, Error> {
        self.git().conflicts(only)
    }

    /// Settles one conflicted file (`take`) and stages it. `notMerging`, `markersRemain`,
    /// `invalid` (no conflict at that path), `dirty`/`busy`, `unsafeRepo` (a link on the way).
    pub fn git_resolve(&mut self, path: &str, take: Take) -> Result<GitStatus, Error> {
        guard(|| {
            let git = self.git();
            let rel = git.rel(path)?;
            let r = git.open()?;
            self.no_unsaved_buffers()?;
            resolve(&r, &rel, take)?;
            git.status_of(&r)
        })
    }

    /// Ends the merge in progress with HEAD's files. `notMerging`, `dirty`/`busy`, `conflict`
    /// (a merged-in file changed since the pull), `unsafeRepo`; undone or `checkoutIncomplete`
    /// on a failed write, as a checkout.
    ///
    /// A pull the state folder records is put back from that record alone (`rollback`),
    /// whatever `.git/MERGE_HEAD` or the index's stages say: one that stopped partway, and a
    /// merge left with conflicts. A file is put back only while it still holds what the pull
    /// wrote; one edited since is left as it is and named in `kept`. The index, MERGE_* and
    /// the branch (only from exactly where the pull set it) are put back and the record goes.
    /// Without a record (no state folder) it goes by `MERGE_HEAD` and the index.
    pub fn git_abort_merge(&mut self) -> Result<AbortResult, Error> {
        guard(|| {
            let git = self.git();
            let r = git.open_unchecked()?;
            self.no_unsaved_buffers()?;
            let mut kept = Vec::new();
            match switch::load_pull(r.state.as_deref(), &r.root) {
                Some(journal) if journal.phase == switch::PullPhase::Writing => {
                    kept = rollback(&r, &journal).map_err(incomplete)?;
                }
                Some(_) if let Some(journal) = recorded_merge(&r) => {
                    kept = rollback(&r, &journal).map_err(incomplete)?;
                }
                stale => {
                    if stale.is_some() {
                        // HEAD moved on since: the record no longer describes the project.
                        switch::clear_pull(r.state.as_deref(), &r.root);
                    }
                    abort(&r)?;
                }
            }
            Ok(AbortResult {
                status: git.status_of(&r)?,
                kept,
            })
        })
    }
}
