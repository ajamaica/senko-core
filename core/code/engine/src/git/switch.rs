//! Moving the working folder (and the index) from one tree to another: what a checkout, a
//! stash push's reset and a stash apply do to files.
//!
//! In order, and nothing is written before the last check passes:
//! 1. `changes`: every path that differs, both sides, checked with `worktree::safe_path` (a
//!    tree naming `.git`, `..` or a look-alike is `unsafeRepo`), and refused when not UTF-8.
//! 2. `in_the_way`: local changes git would not overwrite (`conflict`).
//! 3. `plan`: what is on disk where each file goes: a link on the way (`unsafeRepo`), a file
//!    where a folder goes or a folder where a file goes, holding anything but tracked files that
//!    go too (ignored and untracked files included: `conflict`), names over 255 bytes.
//! 4. `write_changes`: removals, then writes, through `Worktree`. If one fails, every change
//!    made is undone from the starting tree and the error returned. If the undo fails too,
//!    the index is saved as the files now are and the answer is `checkoutIncomplete` with the
//!    paths left changed. With a state folder (`Workspace::set_git_state`, app data the
//!    agent's shell can't reach) a `Record` of it is kept there, per project: HEAD's commit,
//!    the target's, and each path left changed with the index entry it was left at. The next
//!    checkout honours it only while HEAD and every recorded entry still match (it is thrown
//!    away otherwise); it then starts those paths, and only those, from what they were left
//!    at, so checking out either side finishes the job; any success clears it. Nothing in
//!    `.git` plays a part.
//!
//! Submodules (gitlinks) are carried in the index only: their folders are never touched.

use super::{
    Repo,
    worktree::{Found, Worktree, index_entry, safe_path, unsafe_path},
};
use crate::workspace::{Code, Error};
use git2::{FileMode, Oid, Status};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// An incomplete checkout, as kept in the state folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Record {
    /// The project's root, to tell a reused key apart.
    root: String,
    /// HEAD's commit when it stopped (HEAD did not move); `None` before the first commit.
    head: Option<String>,
    /// The commit it was going to.
    to: String,
    /// Each path left changed, and the index entry it was left at (`None`: not in the index).
    paths: BTreeMap<String, Option<(String, u32)>>,
    /// A pull's journal (`PullJournal`): written before its first write and kept while its
    /// merge is in progress. A record holding one is never a checkout's to resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pull: Option<PullJournal>,
}

/// Where a pull is: still writing (or stopped partway: every git call but abort refuses with
/// `checkoutIncomplete` until abort puts it back), or done writing with its merge's conflicts
/// left for the person (abort and the merge commit go by this, never by `MERGE_HEAD`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PullPhase {
    Writing,
    Merging,
}

/// One path a pull changes: its index entry (id, mode) before and after (`None`: none).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct JournalChange {
    pub(crate) path: String,
    pub(crate) old: Option<(String, u32)>,
    pub(crate) new: Option<(String, u32)>,
}

/// Everything needed to put a pull back, from the state folder alone: HEAD's commit and branch
/// before it, the commit it merges, and every path it writes with both sides.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PullJournal {
    pub(crate) phase: PullPhase,
    pub(crate) ours: Option<String>,
    pub(crate) theirs: String,
    /// The branch HEAD named (`refs/heads/x`), `None` when detached.
    pub(crate) branch: Option<String>,
    pub(crate) changes: Vec<JournalChange>,
    /// The paths left with conflicts (empty unless `phase` is `Merging`).
    pub(crate) conflicts: Vec<String>,
    /// The commit the pull sets the branch (or a detached HEAD) to, if it moves it. The undo
    /// moves it back only while it is still exactly there.
    #[serde(default)]
    pub(crate) moved_to: Option<String>,
}

impl JournalChange {
    pub(crate) fn of(c: &Change) -> Self {
        let side = |s: Option<Side>| s.map(|s| (s.id.to_string(), s.index_mode()));
        Self {
            path: c.path.clone(),
            old: side(c.old),
            new: side(c.new),
        }
    }
}

/// A recorded side as a `Side`.
pub(crate) fn side_from(entry: &Option<(String, u32)>) -> Option<Side> {
    entry.as_ref().and_then(|(id, mode)| {
        Oid::from_str(id).ok().map(|id| Side {
            id,
            mode: mode_of(*mode),
        })
    })
}

/// The one record file of the project at `root` in `state`.
fn record_file(state: &std::path::Path, root: &std::path::Path) -> Option<std::path::PathBuf> {
    let key = Oid::hash_object(git2::ObjectType::Blob, root.to_string_lossy().as_bytes()).ok()?;
    Some(state.join("git-checkout").join(format!("{key}.json")))
}

fn read_record(state: &std::path::Path, root: &std::path::Path) -> Option<Record> {
    let bytes = std::fs::read(record_file(state, root)?).ok()?;
    serde_json::from_slice::<Record>(&bytes)
        .ok()
        .filter(|rec| rec.root == root.to_string_lossy())
}

/// The project's pull journal, if one is kept.
pub(crate) fn load_pull(
    state: Option<&std::path::Path>,
    root: &std::path::Path,
) -> Option<PullJournal> {
    read_record(state?, root)?.pull
}

/// Keeps `journal` as the project's record (replacing any other), written to a temp file and
/// renamed. Without a state folder nothing is kept. A failure is `io`.
pub(crate) fn save_pull(
    state: Option<&std::path::Path>,
    root: &std::path::Path,
    journal: &PullJournal,
) -> Result<(), Error> {
    let Some(state) = state else { return Ok(()) };
    let Some(file) = record_file(state, root) else {
        return Err(Error::Io("git: no record name".into()));
    };
    let record = Record {
        root: root.to_string_lossy().into_owned(),
        head: journal.ours.clone(),
        to: journal.theirs.clone(),
        paths: BTreeMap::new(),
        pull: Some(journal.clone()),
    };
    let temp = file.with_extension("json.tmp");
    let bytes = serde_json::to_vec(&record).map_err(|e| Error::Io(format!("git: {e}")))?;
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&temp, bytes))
        .and_then(|()| std::fs::rename(&temp, &file));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        Error::Io(format!("git: the state folder could not be written: {e}"))
    })
}

/// Forgets the project's pull journal (only a record that holds one).
pub(crate) fn clear_pull(state: Option<&std::path::Path>, root: &std::path::Path) {
    if let Some(state) = state
        && read_record(state, root).is_some_and(|r| r.pull.is_some())
        && let Some(file) = record_file(state, root)
    {
        let _ = std::fs::remove_file(file);
    }
}

/// Where one project's `Record` is kept, and what this call would record.
pub(crate) struct Memory {
    file: std::path::PathBuf,
    root: String,
    head: Option<Oid>,
    to: Oid,
    /// Paths of the record this call starts from: still changed unless it writes them.
    carried: Vec<String>,
}

fn entry_of(index: &git2::Index, path: &str) -> Option<(String, u32)> {
    index
        .get_path(std::path::Path::new(path), 0)
        .map(|e| (e.id.to_string(), e.mode))
}

impl Memory {
    /// For the project at `root`, in `state` (none: nothing is remembered).
    pub(crate) fn of(
        state: Option<&std::path::Path>,
        root: &std::path::Path,
        head: Option<Oid>,
        to: Oid,
    ) -> Option<Self> {
        let file = record_file(state?, root)?;
        let root = root.to_string_lossy().into_owned();
        Some(Self {
            file,
            root,
            head,
            to,
            carried: Vec::new(),
        })
    }

    /// The record, if one is kept and still matches the repository (HEAD, and every path's
    /// index entry). One that doesn't is removed.
    pub(crate) fn load(&mut self, index: &git2::Index) -> Option<Record> {
        let bytes = std::fs::read(&self.file).ok()?;
        let parsed = serde_json::from_slice::<Record>(&bytes).ok();
        // A pull's journal is not a checkout's to resume or to throw away.
        if parsed.as_ref().is_some_and(|rec| rec.pull.is_some()) {
            return None;
        }
        let record = parsed.filter(|rec| {
            rec.root == self.root
                && rec.head == self.head.map(|h| h.to_string())
                && rec
                    .paths
                    .iter()
                    .all(|(path, entry)| entry_of(index, path) == *entry)
        });
        match &record {
            Some(rec) => self.carried = rec.paths.keys().cloned().collect(),
            None => self.clear(),
        }
        record
    }

    fn save(&self, index: &git2::Index, left: impl Iterator<Item = String>) {
        let paths = self
            .carried
            .iter()
            .cloned()
            .chain(left)
            .map(|path| {
                let entry = entry_of(index, &path);
                (path, entry)
            })
            .collect();
        let record = Record {
            root: self.root.clone(),
            head: self.head.map(|h| h.to_string()),
            to: self.to.to_string(),
            paths,
            pull: None,
        };
        let Some(dir) = self.file.parent() else {
            return;
        };
        let temp = self.file.with_extension("json.tmp");
        let written = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&temp, serde_json::to_vec(&record).unwrap_or_default()))
            .and_then(|()| std::fs::rename(&temp, &self.file));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
    }

    /// Forgets the record (a checkout finished, or it no longer matched).
    pub(crate) fn clear(&self) {
        let pull = std::fs::read(&self.file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
            .is_some_and(|rec| rec.pull.is_some());
        if !pull {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

pub(crate) fn mode_of(mode: u32) -> FileMode {
    match mode {
        0o100_755 => FileMode::BlobExecutable,
        0o120_000 => FileMode::Link,
        0o160_000 => FileMode::Commit,
        0o040_000 => FileMode::Tree,
        _ => FileMode::Blob,
    }
}

/// `changes` with the record's paths starting from the entries they were left at: those paths
/// change from there to `to`'s entry (dropped when already there). Other paths are untouched.
pub(crate) fn resume(
    r: &Repo,
    mut changes: Vec<Change>,
    record: &Record,
    to: &git2::Tree<'_>,
) -> Result<Vec<Change>, Error> {
    let side_of = |entry: &Option<(String, u32)>| -> Result<Option<Side>, Error> {
        entry
            .as_ref()
            .map(|(id, mode)| {
                let id = Oid::from_str(id).map_err(|e| r.err(e))?;
                Ok(Side {
                    id,
                    mode: mode_of(*mode),
                })
            })
            .transpose()
    };
    for (path, entry) in &record.paths {
        if !safe_path(path) {
            return Err(unsafe_path(vec![path.clone()]));
        }
        let left = side_of(entry)?;
        let target = to.get_path(std::path::Path::new(path)).ok().map(|e| Side {
            id: e.id(),
            mode: mode_of(e.filemode() as u32),
        });
        match changes.iter().position(|c| &c.path == path) {
            Some(at) => changes[at].old = left,
            None => changes.push(Change {
                path: path.clone(),
                old: left,
                new: target,
                tracked: true,
            }),
        }
    }
    changes.retain(|c| c.old != c.new);
    Ok(changes)
}

/// One side of a change: an entry of a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Side {
    pub(crate) id: Oid,
    pub(crate) mode: FileMode,
}

impl Side {
    pub(crate) fn gitlink(&self) -> bool {
        self.mode == FileMode::Commit
    }
    pub(crate) fn index_mode(&self) -> u32 {
        match self.mode {
            FileMode::BlobExecutable => 0o100_755,
            FileMode::Link => 0o120_000,
            FileMode::Commit => 0o160_000,
            _ => 0o100_644,
        }
    }
}

/// A path whose entry differs between two trees.
#[derive(Clone, Debug)]
pub(crate) struct Change {
    pub(crate) path: String,
    pub(crate) old: Option<Side>,
    pub(crate) new: Option<Side>,
    /// `false` for a file that stays out of the index (a stash's untracked files).
    pub(crate) tracked: bool,
}

fn side(file: git2::DiffFile<'_>) -> Option<Side> {
    (!file.id().is_zero()).then(|| Side {
        id: file.id(),
        mode: file.mode(),
    })
}

/// Every path that differs from `from` to `to`, checked as git checks paths it writes.
pub(crate) fn changes(
    r: &Repo,
    from: Option<&git2::Tree<'_>>,
    to: &git2::Tree<'_>,
) -> Result<Vec<Change>, Error> {
    let diff = r
        .repo
        .diff_tree_to_tree(from, Some(to), None)
        .map_err(|e| r.err(e))?;
    let mut out = Vec::new();
    let mut bad = Vec::new();
    for delta in diff.deltas() {
        let file = if side(delta.new_file()).is_some() {
            delta.new_file()
        } else {
            delta.old_file()
        };
        let bytes = file.path_bytes().unwrap_or_default();
        match std::str::from_utf8(bytes) {
            Ok(path) if safe_path(path) => out.push(Change {
                path: path.to_string(),
                old: side(delta.old_file()),
                new: side(delta.new_file()),
                tracked: true,
            }),
            _ => bad.push(String::from_utf8_lossy(bytes).into_owned()),
        }
    }
    if !bad.is_empty() {
        return Err(unsafe_path(bad));
    }
    Ok(out)
}

/// Refuses a tree that names a path git never writes (`unsafeRepo` with them).
pub(crate) fn check_tree(r: &Repo, tree: &git2::Tree<'_>) -> Result<(), Error> {
    let mut bad = Vec::new();
    tree.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
        let name = String::from_utf8_lossy(entry.name_bytes()).into_owned();
        let path = format!("{dir}{name}");
        if std::str::from_utf8(entry.name_bytes()).is_err() || !safe_path(&path) {
            bad.push(path);
            return git2::TreeWalkResult::Skip;
        }
        git2::TreeWalkResult::Ok
    })
    .map_err(|e| r.err(e))?;
    if bad.is_empty() {
        Ok(())
    } else {
        Err(unsafe_path(bad))
    }
}

/// `conflict` with `paths`.
pub(crate) fn conflict(mut paths: Vec<String>) -> Error {
    paths.sort();
    paths.dedup();
    Error::with_paths(
        Code::Conflict,
        "local changes would be overwritten: commit, stash or discard them first",
        paths,
    )
}

/// Paths with local changes git would not overwrite. A path is free when its file matches the
/// index and the index holds either side of the change. An untracked file where a file goes
/// is in the way; an ignored one is overwritten, as git does. Submodules are never in the way.
pub(crate) fn in_the_way(
    r: &Repo,
    index: &git2::Index,
    changes: &[Change],
) -> Result<Vec<String>, Error> {
    let mut found = Vec::new();
    for c in changes {
        if c.old.is_some_and(|s| s.gitlink()) || c.new.is_some_and(|s| s.gitlink()) {
            continue;
        }
        let status = match r.repo.status_file(std::path::Path::new(&c.path)) {
            Ok(status) => status,
            Err(e) if e.code() == git2::ErrorCode::NotFound => continue,
            // A folder where a file goes: `plan` looks inside it.
            Err(_) if std::fs::symlink_metadata(r.root.join(&c.path)).is_ok_and(|m| m.is_dir()) => {
                continue;
            }
            Err(_) => {
                found.push(c.path.clone());
                continue;
            }
        };
        if status.is_empty() || status == Status::IGNORED {
            continue;
        }
        let worktree_dirty = status.intersects(
            Status::WT_NEW
                | Status::WT_MODIFIED
                | Status::WT_DELETED
                | Status::WT_TYPECHANGE
                | Status::WT_RENAMED
                | Status::CONFLICTED,
        );
        let staged = index
            .get_path(std::path::Path::new(&c.path), 0)
            .map(|e| (e.id, e.mode));
        let holds = |side: Option<Side>| match (side, staged) {
            (None, None) => true,
            (Some(s), Some((id, mode))) => s.id == id && s.index_mode() == mode,
            _ => false,
        };
        if worktree_dirty || !(holds(c.old) || holds(c.new)) {
            found.push(c.path.clone());
        }
    }
    Ok(found)
}

fn parents(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(move |(at, _)| &path[..at])
}

/// Checks what is on disk where each change goes, before anything is written.
fn plan(tree: &Worktree, changes: &[Change]) -> Result<(), Error> {
    // Files that go: what may stand where a folder is to be, or fill a folder that becomes a file.
    let leaving: BTreeSet<&str> = changes
        .iter()
        .filter(|c| c.old.is_some_and(|s| !s.gitlink()) && c.new.is_none_or(|s| s.gitlink()))
        .map(|c| c.path.as_str())
        .collect();
    let mut in_way = Vec::new();
    let mut long = Vec::new();
    let mut checked = BTreeSet::new();
    for c in changes {
        if c.path.split('/').any(|part| part.len() > 255) {
            long.push(c.path.clone());
            continue;
        }
        let Some(new) = c.new.filter(|s| !s.gitlink()) else {
            continue;
        };
        let _ = new;
        // Whether every folder on the way is there now (else the path itself isn't either).
        let mut reachable = true;
        for dir in parents(&c.path) {
            if !checked.insert(dir.to_string()) {
                reachable &= matches!(tree.read_now(dir)?, Found::Folder);
                continue;
            }
            match tree.read_now(dir)? {
                Found::Missing => {
                    reachable = false;
                    break;
                }
                Found::Folder => {}
                Found::File(..) | Found::Link(..) | Found::Other if leaving.contains(dir) => {
                    reachable = false;
                    break;
                }
                Found::Link(..) => {
                    return Err(Error::with_paths(
                        Code::UnsafeRepo,
                        "unsafe repository: a folder on the way is a link",
                        vec![dir.to_string()],
                    ));
                }
                _ => in_way.push(dir.to_string()),
            }
        }
        if reachable && let Found::Folder = tree.read_now(&c.path)? {
            for inside in tree.list(&c.path)? {
                if !leaving.contains(inside.as_str()) {
                    in_way.push(inside);
                }
            }
        }
    }
    if !long.is_empty() {
        return Err(Error::with_paths(
            Code::BadPath,
            "a name longer than 255 bytes",
            long,
        ));
    }
    if !in_way.is_empty() {
        return Err(conflict(in_way));
    }
    Ok(())
}

/// What `write_changes` records in the index.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexUpdate {
    /// Every path it writes or removes (a checkout, a stash push's reset).
    All,
    /// Only files it adds (a stash apply: changes to tracked files stay unstaged).
    Added,
}

/// Puts `side` (or nothing) at `path`; the stat of what is there now, if anything.
pub(crate) fn put(
    r: &Repo,
    tree: &Worktree,
    path: &str,
    side: Option<Side>,
    symlinks: bool,
) -> Result<Option<rustix::fs::Stat>, Error> {
    match side {
        None => {
            tree.remove(path)?;
            Ok(None)
        }
        Some(s) if s.gitlink() => Ok(None),
        Some(s) => {
            let blob = r.repo.find_blob(s.id).map_err(|e| r.err(e))?;
            let stat = match s.mode {
                FileMode::Link if symlinks => tree.write_link(path, blob.content())?,
                FileMode::Link => tree.write_file(path, blob.content(), false)?,
                mode => tree.write_file(path, blob.content(), mode == FileMode::BlobExecutable)?,
            };
            Ok(Some(stat))
        }
    }
}

/// Records `side` at `path` in the index (with `stat` when the file was just written).
fn record(
    r: &Repo,
    index: &mut git2::Index,
    path: &str,
    side: Option<Side>,
    stat: Option<&rustix::fs::Stat>,
) -> Result<(), Error> {
    match side {
        None => index
            .remove_path(std::path::Path::new(path))
            .map_err(|e| r.err(e)),
        Some(s) => {
            let entry = match stat {
                Some(stat) => index_entry(path, s.id, s.index_mode(), stat),
                None => zero_entry(path, s),
            };
            index.add(&entry).map_err(|e| r.err(e))
        }
    }
}

pub(crate) fn zero_entry(path: &str, s: Side) -> git2::IndexEntry {
    git2::IndexEntry {
        ctime: git2::IndexTime::new(0, 0),
        mtime: git2::IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode: s.index_mode(),
        uid: 0,
        gid: 0,
        file_size: 0,
        id: s.id,
        flags: 0,
        flags_extended: 0,
        path: path.as_bytes().to_vec(),
    }
}

/// Writes `changes` (from `changes`, already checked for local changes) into the working
/// folder, as the module notes say, and records them in `index` as `update` says. The caller
/// saves the index after; on `checkoutIncomplete` it has been saved already.
pub(crate) fn write_changes(
    r: &Repo,
    index: &mut git2::Index,
    changes: &[Change],
    update: IndexUpdate,
    memory: Option<&Memory>,
) -> Result<(), Error> {
    let symlinks = r
        .repo
        .config()
        .and_then(|c| c.get_bool("core.symlinks"))
        .unwrap_or(true);
    let tree = Worktree::open(&r.root)?;
    plan(&tree, changes)?;
    crate::hooks::at("git-write");
    // Removals first (a file that leaves can make room for a folder), then by path.
    let mut order: Vec<usize> = (0..changes.len()).collect();
    order.sort_by_key(|&i| (changes[i].new.is_some(), changes[i].path.clone()));
    let mut done: Vec<(usize, Option<rustix::fs::Stat>)> = Vec::new();
    for &i in &order {
        let c = &changes[i];
        crate::hooks::at("git-write-file");
        // A submodule that takes a file's place: the file goes; its folder is never made.
        let wanted = match c.new {
            Some(s) if s.gitlink() && c.old.is_some_and(|o| !o.gitlink()) => None,
            other => other,
        };
        match put(r, &tree, &c.path, wanted, symlinks) {
            Ok(stat) => done.push((i, stat)),
            Err(error) => {
                return Err(undo(
                    r, index, &tree, changes, &done, symlinks, memory, error,
                ));
            }
        }
    }
    for (i, stat) in &done {
        let c = &changes[*i];
        let added = c.old.is_none() && c.new.is_some();
        if c.tracked && (update == IndexUpdate::All || (update == IndexUpdate::Added && added)) {
            record(r, index, &c.path, c.new, stat.as_ref())?;
        }
    }
    Ok(())
}

/// Undoes `done`, newest first, from each change's old side. Returns `error` when that worked;
/// otherwise saves the index as the files are, records it in `memory` (when there is one) and
/// returns `checkoutIncomplete` with the paths still changed.
#[allow(clippy::too_many_arguments)]
fn undo(
    r: &Repo,
    index: &mut git2::Index,
    tree: &Worktree,
    changes: &[Change],
    done: &[(usize, Option<rustix::fs::Stat>)],
    symlinks: bool,
    memory: Option<&Memory>,
    error: Error,
) -> Error {
    crate::hooks::at("git-rollback");
    let mut left: HashMap<usize, Option<rustix::fs::Stat>> = HashMap::new();
    for (i, stat) in done.iter().rev() {
        let c = &changes[*i];
        let wanted = match c.old {
            Some(s) if s.gitlink() => continue,
            other => other,
        };
        if c.new.is_some_and(|s| s.gitlink()) && c.old.is_none() {
            continue;
        }
        if put(r, tree, &c.path, wanted, symlinks).is_err() {
            left.insert(*i, *stat);
        }
    }
    if left.is_empty() {
        return error;
    }
    // The index as the files now are: those left at their new side, the rest at their old.
    for (i, stat) in &left {
        let c = &changes[*i];
        if !c.tracked {
            continue;
        }
        if record(r, index, &c.path, c.new, stat.as_ref()).is_err() {
            let _ = index.remove_path(std::path::Path::new(&c.path));
        }
    }
    let _ = index.write();
    let mut paths: Vec<String> = left.keys().map(|i| changes[*i].path.clone()).collect();
    paths.sort();
    if let Some(memory) = memory {
        memory.save(
            index,
            paths
                .iter()
                .filter(|&p| changes.iter().any(|c| &c.path == p && c.tracked))
                .cloned(),
        );
    }
    Error::with_paths(
        Code::CheckoutIncomplete,
        "the change stopped partway and could not be undone: check out either side again",
        paths,
    )
}
