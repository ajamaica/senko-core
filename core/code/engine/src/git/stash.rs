//! The stash: push, pop, apply, drop and list.
//!
//! libgit2 makes the stash commits and merges the trees; it never touches the working folder
//! here. The files are read and written by `worktree` (never through a link): a push stores
//! the changed files and writes HEAD's version back, an apply merges the entry into the index's
//! tree in memory and writes what changed. The commits and `refs/stash` are as git makes them
//! (`WIP on <branch>: ...`, an index commit, an untracked-files commit), so git reads them too.
//! A push reads the changed files, then resets them: a change the agent's shell makes to one
//! in between is not stashed and is overwritten (the person's own edits are locked out by
//! `dirty`).

use super::{
    MAX_MESSAGE_BYTES, Repo, StashOp, bad_request,
    diff::{Content, worktree_blob},
    no_links_on_the_way,
    switch::{self, Change, IndexUpdate, Side, conflict},
    worktree::{Found, Worktree},
};
use crate::workspace::{Code, Error};
use git2::{
    FileMode, Status, StatusOptions, TreeWalkMode, TreeWalkResult, build::TreeUpdateBuilder,
};
use serde_json::{Value, json};

/// Who stashes: stash commits stay in this repository (they are not pushed).
const STASHER: (&str, &str) = ("Senko", "senko@localhost");

/// Runs `op`: the list for `List`, `None` when the caller answers with the status.
pub(crate) fn run(r: &mut Repo, op: StashOp) -> Result<Option<Value>, Error> {
    match op {
        StashOp::List => Ok(Some(Value::Array(
            entries(r)?
                .into_iter()
                .map(
                    |(index, message, oid)| json!({"index": index, "message": message, "oid": oid}),
                )
                .collect(),
        ))),
        StashOp::Push {
            message,
            include_untracked,
        } => {
            super::refuse_while_merging(r)?;
            if let Some(m) = &message
                && (m.len() > MAX_MESSAGE_BYTES || m.contains('\0'))
            {
                return Err(bad_request("the stash message is too long or has a NUL"));
            }
            let mut undone = false;
            let pushed = push(r, message.as_deref(), include_untracked, &mut undone);
            if undone {
                let _ = r.repo.stash_drop(0);
            }
            pushed.map(|()| None)
        }
        StashOp::Pop(index) | StashOp::Apply(index) => {
            super::refuse_while_merging(r)?;
            apply(r, index)?;
            if matches!(op, StashOp::Pop(_)) {
                let root = r.root.clone();
                r.repo
                    .stash_drop(index)
                    .map_err(|e| super::git_error(&root, e))?;
            }
            Ok(None)
        }
        StashOp::Drop(index) => {
            if index >= entries(r)?.len() {
                return Err(no_entry(index));
            }
            let root = r.root.clone();
            r.repo
                .stash_drop(index)
                .map(|_| None)
                .map_err(|e| super::git_error(&root, e))
        }
    }
}

fn file_mode(mode: u32) -> FileMode {
    match mode {
        0o100_755 => FileMode::BlobExecutable,
        0o120_000 => FileMode::Link,
        _ => FileMode::Blob,
    }
}

/// `undone`: set when the reset failed after the entry was made and was undone.
fn push(
    r: &Repo,
    message: Option<&str>,
    include_untracked: bool,
    undone: &mut bool,
) -> Result<(), Error> {
    let repo = &r.repo;
    let head = match repo.head() {
        Ok(head) => head.peel_to_commit().map_err(|e| r.err(e))?,
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => {
            return Err(Error::refused(
                Code::Invalid,
                "there is no commit to stash on yet",
            ));
        }
        Err(e) => return Err(r.err(e)),
    };
    let head_tree = head.tree().map_err(|e| r.err(e))?;
    let mut index = repo.index().map_err(|e| r.err(e))?;
    if index.has_conflicts() {
        return Err(conflict(Vec::new()));
    }
    let index_tree = repo
        .find_tree(super::entries_tree(r, &index)?)
        .map_err(|e| r.err(e))?;
    // What changed: in the index or the working folder, and untracked files when asked.
    let mut opts = StatusOptions::new();
    opts.include_untracked(include_untracked)
        .recurse_untracked_dirs(include_untracked)
        .exclude_submodules(true);
    let statuses = repo.statuses(Some(&mut opts)).map_err(|e| r.err(e))?;
    let (mut tracked, mut untracked, mut worktree_changed) = (Vec::new(), Vec::new(), Vec::new());
    for entry in statuses.iter() {
        let (Ok(path), status) = (entry.path(), entry.status()) else {
            continue;
        };
        if status.is_ignored() || status == Status::CURRENT {
            continue;
        }
        if status.is_wt_new() {
            // An untracked nested repository shows as `name/`: never stashed.
            if !path.ends_with('/') {
                untracked.push(path.to_string());
            }
            continue;
        }
        tracked.push(path.to_string());
        if status.intersects(Status::WT_MODIFIED | Status::WT_DELETED | Status::WT_TYPECHANGE) {
            worktree_changed.push(path.to_string());
        }
    }
    no_links_on_the_way(
        &r.root,
        tracked.iter().chain(&untracked).map(String::as_str),
    )?;
    // The working folder's tree: the index's, with the changed files as they are now.
    let mut update = TreeUpdateBuilder::new();
    for path in &worktree_changed {
        match worktree_blob(r, path, None)? {
            Content::Blob(oid, Some((mode, _))) => {
                update.upsert(path.as_str(), oid, file_mode(mode));
            }
            _ => {
                update.remove(path.as_str());
            }
        }
    }
    let work_tree = update
        .create_updated(repo, &index_tree)
        .map_err(|e| r.err(e))?;
    let mut stashed = Vec::new();
    let untracked_tree = if untracked.is_empty() {
        None
    } else {
        let empty = repo
            .find_tree(
                repo.treebuilder(None)
                    .and_then(|b| b.write())
                    .map_err(|e| r.err(e))?,
            )
            .map_err(|e| r.err(e))?;
        let mut update = TreeUpdateBuilder::new();
        for path in &untracked {
            if let Content::Blob(oid, Some((mode, _))) = worktree_blob(r, path, None)? {
                update.upsert(path.as_str(), oid, file_mode(mode));
                stashed.push(Change {
                    path: path.clone(),
                    old: Some(Side {
                        id: oid,
                        mode: file_mode(mode),
                    }),
                    new: None,
                    tracked: false,
                });
            }
        }
        Some(update.create_updated(repo, &empty).map_err(|e| r.err(e))?)
    };
    if work_tree == head_tree.id() && index_tree.id() == head_tree.id() && untracked_tree.is_none()
    {
        return Err(Error::refused(
            Code::NothingToCommit,
            "there are no local changes to stash",
        ));
    }
    // The reset's paths, checked before any stash commit is made.
    let work = repo.find_tree(work_tree).map_err(|e| r.err(e))?;
    let mut changes = switch::changes(r, Some(&work), &head_tree)?;
    let signature = git2::Signature::now(STASHER.0, STASHER.1).map_err(|e| r.err(e))?;
    let branch = super::status::head_of(r)?
        .0
        .unwrap_or_else(|| "(no branch)".into());
    let short = head.id().to_string()[..7].to_string();
    let summary = String::from_utf8_lossy(head.summary_bytes().unwrap_or_default()).into_owned();
    let on = format!("{branch}: {short} {summary}");
    let commit = |message: &str, tree: git2::Oid, parents: &[&git2::Commit<'_>]| {
        let tree = repo.find_tree(tree).map_err(|e| r.err(e))?;
        repo.commit(None, &signature, &signature, message, &tree, parents)
            .and_then(|oid| repo.find_commit(oid))
            .map_err(|e| r.err(e))
    };
    let index_commit = commit(&format!("index on {on}"), index_tree.id(), &[&head])?;
    let untracked_commit = match untracked_tree {
        Some(tree) => Some(commit(&format!("untracked files on {on}"), tree, &[])?),
        None => None,
    };
    let message = match message {
        Some(m) => format!("On {branch}: {m}"),
        None => format!("WIP on {on}"),
    };
    let mut parents = vec![&head, &index_commit];
    parents.extend(untracked_commit.as_ref());
    let stash = commit(&message, work_tree, &parents)?;
    repo.reference_ensure_log("refs/stash")
        .map_err(|e| r.err(e))?;
    repo.reference("refs/stash", stash.id(), true, &message)
        .map_err(|e| r.err(e))?;
    // The working folder and the index back to HEAD (untracked files that were stashed go),
    // as one change: planned first, undone on a failure (the new entry is then dropped).
    changes.extend(stashed);
    let memory = switch::Memory::of(r.state.as_deref(), &r.root, Some(head.id()), head.id());
    switch::write_changes(r, &mut index, &changes, IndexUpdate::All, memory.as_ref()).inspect_err(
        |e| {
            // Undone: the folder is as it was, so the new entry goes too.
            *undone = e.code() != Code::CheckoutIncomplete;
        },
    )?;
    index.write().map_err(|e| r.err(e))
}

fn apply(r: &mut Repo, at: usize) -> Result<(), Error> {
    let Some((_, _, oid)) = entries(r)?.into_iter().find(|(i, _, _)| *i == at) else {
        return Err(no_entry(at));
    };
    let repo = &r.repo;
    let oid = git2::Oid::from_str(&oid).map_err(|e| r.err(e))?;
    let stash = repo.find_commit(oid).map_err(|e| r.err(e))?;
    let base = stash
        .parent(0)
        .and_then(|p| p.tree())
        .map_err(|e| r.err(e))?;
    let theirs = stash.tree().map_err(|e| r.err(e))?;
    let untracked = stash.parent(2).and_then(|p| p.tree()).ok();
    // Every path the entry names, checked before libgit2 merges anything.
    for tree in [Some(&base), Some(&theirs), untracked.as_ref()]
        .into_iter()
        .flatten()
    {
        switch::check_tree(r, tree)?;
    }
    let mut index = repo.index().map_err(|e| r.err(e))?;
    if index.has_conflicts() {
        return Err(conflict(Vec::new()));
    }
    let ours = repo
        .find_tree(super::entries_tree(r, &index)?)
        .map_err(|e| r.err(e))?;
    let mut merged = repo
        .merge_trees(&base, &ours, &theirs, None)
        .map_err(|e| r.err(e))?;
    if merged.has_conflicts() {
        let paths = merged
            .conflicts()
            .map_err(|e| r.err(e))?
            .filter_map(Result::ok)
            .filter_map(|c| c.our.or(c.their).or(c.ancestor))
            .map(|e| String::from_utf8_lossy(&e.path).into_owned())
            .collect();
        return Err(conflict(paths));
    }
    let result = repo
        .find_tree(merged.write_tree_to(repo).map_err(|e| r.err(e))?)
        .map_err(|e| r.err(e))?;
    let mut changes = switch::changes(r, Some(&ours), &result)?;
    // The index holds what the merge started from: only unstaged changes are in the way.
    let mut in_way = switch::in_the_way(r, &index, &changes)?;
    if let Some(tree) = &untracked {
        let worktree = Worktree::open(&r.root)?;
        let mut files = Vec::new();
        tree.walk(TreeWalkMode::PreOrder, |dir, entry| {
            if entry.kind() == Some(git2::ObjectType::Blob)
                && let Ok(name) = entry.name()
            {
                files.push((format!("{dir}{name}"), entry.id(), entry.filemode()));
            }
            TreeWalkResult::Ok
        })
        .map_err(|e| r.err(e))?;
        for (path, id, mode) in files {
            // Its own files go where nothing is: an existing file is in the way.
            if !matches!(worktree.read_now(&path)?, Found::Missing) {
                in_way.push(path.clone());
            }
            changes.push(Change {
                path,
                old: None,
                new: Some(Side {
                    id,
                    mode: file_mode(mode as u32),
                }),
                tracked: false,
            });
        }
    }
    no_links_on_the_way(&r.root, changes.iter().map(|c| c.path.as_str()))?;
    if !in_way.is_empty() {
        return Err(conflict(in_way));
    }
    let head = repo
        .head()
        .ok()
        .and_then(|h| h.peel_to_commit().ok())
        .map(|c| c.id());
    let memory = head.and_then(|h| switch::Memory::of(r.state.as_deref(), &r.root, Some(h), h));
    switch::write_changes(r, &mut index, &changes, IndexUpdate::Added, memory.as_ref())?;
    index.write().map_err(|e| r.err(e))
}

fn no_entry(index: usize) -> Error {
    Error::refused(Code::Invalid, format!("no stash entry {index}"))
}

/// `(index, message, oid)` of each stash entry, newest first.
fn entries(r: &mut Repo) -> Result<Vec<(usize, String, String)>, Error> {
    let mut out = Vec::new();
    let root = r.root.clone();
    r.repo
        .stash_foreach(|index, message, oid| {
            out.push((
                index,
                super::shown_text(message.to_string()),
                oid.to_string(),
            ));
            true
        })
        .map_err(|e| super::git_error(&root, e))?;
    Ok(out)
}
