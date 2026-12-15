//! `git status`: the branch, its upstream and the changed files.

use super::{FileStatus, Git, GitChange, GitStatus, MAX_STATUS_FILES, Repo, worktree::Worktree};
use crate::workspace::{Error, guard};
use git2::{BranchType, Status, StatusOptions};

impl Git {
    pub fn status(&self) -> Result<GitStatus, Error> {
        guard(|| {
            let repo = self.open()?;
            self.status_of(&repo)
        })
    }

    pub(crate) fn status_of(&self, r: &Repo) -> Result<GitStatus, Error> {
        let repo = &r.repo;
        let (branch, head) = head_of(r)?;
        let (mut upstream, mut ahead, mut behind) = (None, 0, 0);
        if let Some(name) = &branch
            && let Ok(local) = repo.find_branch(name, BranchType::Local)
            && let Ok(up) = local.upstream()
        {
            upstream = up.name().ok().flatten().map(str::to_string);
            if let (Some(l), Some(u)) = (local.get().target(), up.get().target()) {
                let (a, b) = repo.graph_ahead_behind(l, u).map_err(|e| r.err(e))?;
                ahead = u32::try_from(a).unwrap_or(u32::MAX);
                behind = u32::try_from(b).unwrap_or(u32::MAX);
            }
        }
        let mut opts = StatusOptions::new();
        opts.include_untracked(true)
            .recurse_untracked_dirs(true)
            .include_ignored(false)
            .exclude_submodules(true)
            .renames_head_to_index(false)
            .include_unmodified(false);
        let statuses = repo.statuses(Some(&mut opts)).map_err(|e| r.err(e))?;
        crate::hooks::at("status-listed");
        // libgit2 opens each folder by path when its walk reaches it, which follows a folder
        // the agent's shell swapped for a link after the walk saw it: names from outside the
        // project could be listed. Each name said to be in the folder is looked up again from
        // the root without following links: a link on the way fails the status, a name not
        // found is left out (`worktree`).
        let worktree = Worktree::open(&r.root)?;
        let in_folder =
            Status::WT_NEW | Status::WT_MODIFIED | Status::WT_TYPECHANGE | Status::WT_RENAMED;
        let mut files = Vec::new();
        let mut truncated = false;
        for entry in statuses.iter() {
            let Ok(path) = entry.path() else { continue };
            let status = entry.status();
            if status.is_ignored() || status.is_empty() {
                continue;
            }
            if files.len() == MAX_STATUS_FILES {
                truncated = true;
                break;
            }
            if status.intersects(in_folder) && !worktree.present_now(path)? {
                continue;
            }
            files.push(FileStatus {
                path: path.to_string(),
                index: index_change(status),
                worktree: worktree_change(status),
                conflicted: status.is_conflicted(),
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let outside = super::merge::outside_merge(r);
        Ok(GitStatus {
            branch,
            head,
            upstream,
            ahead,
            behind,
            shallow: repo.is_shallow(),
            merging: super::merge::merging(r) && !outside,
            outside_merge: outside,
            merge_parents: super::merge::merge_parents(r).unwrap_or(None),
            files,
            truncated,
        })
    }
}

/// The checked-out branch (also before its first commit) and HEAD's commit id.
pub(crate) fn head_of(r: &Repo) -> Result<(Option<String>, Option<String>), Error> {
    let repo = &r.repo;
    let head_ref = repo.find_reference("HEAD").map_err(|e| r.err(e))?;
    let branch = head_ref
        .symbolic_target()
        .ok()
        .flatten()
        .and_then(|t| t.strip_prefix("refs/heads/"))
        .map(str::to_string);
    let head = match repo.head() {
        Ok(head) => Some(
            head.peel_to_commit()
                .map_err(|e| r.err(e))?
                .id()
                .to_string(),
        ),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => None,
        Err(e) => return Err(r.err(e)),
    };
    Ok((branch, head))
}

fn index_change(s: Status) -> GitChange {
    if s.is_index_new() {
        GitChange::Added
    } else if s.is_index_modified() {
        GitChange::Modified
    } else if s.is_index_deleted() {
        GitChange::Deleted
    } else if s.is_index_renamed() {
        GitChange::Renamed
    } else if s.is_index_typechange() {
        GitChange::Typechange
    } else {
        GitChange::None
    }
}

fn worktree_change(s: Status) -> GitChange {
    if s.is_wt_new() {
        GitChange::Untracked
    } else if s.is_wt_modified() {
        GitChange::Modified
    } else if s.is_wt_deleted() {
        GitChange::Deleted
    } else if s.is_wt_renamed() {
        GitChange::Renamed
    } else if s.is_wt_typechange() {
        GitChange::Typechange
    } else {
        GitChange::None
    }
}
