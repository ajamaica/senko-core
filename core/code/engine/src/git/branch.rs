//! Branches: listing, creating, and checking out a branch or a commit.

use super::{
    BranchInfo, Git, MAX_BRANCHES, Repo, bad_request, check_ref, no_links_on_the_way, switch,
};
use crate::workspace::{Code, Error, guard};
use git2::BranchType;

impl Git {
    /// Local branches by name, then remote-tracking ones (`origin/main`; `origin/HEAD` left
    /// out), at most `MAX_BRANCHES`.
    pub fn branches(&self) -> Result<Vec<BranchInfo>, Error> {
        guard(|| {
            let r = self.open()?;
            let repo = &r.repo;
            let mut out = Vec::new();
            for kind in [BranchType::Local, BranchType::Remote] {
                let mut found = Vec::new();
                for item in repo.branches(Some(kind)).map_err(|e| r.err(e))? {
                    let (branch, _) = item.map_err(|e| r.err(e))?;
                    let Ok(Some(name)) = branch.name() else {
                        continue;
                    };
                    if kind == BranchType::Remote && branch.get().symbolic_target_bytes().is_some()
                    {
                        continue;
                    }
                    let name = name.to_string();
                    let (mut upstream, mut ahead, mut behind) = (None, 0, 0);
                    if kind == BranchType::Local
                        && let Ok(up) = branch.upstream()
                    {
                        upstream = up.name().ok().flatten().map(str::to_string);
                        if let (Some(l), Some(u)) = (branch.get().target(), up.get().target())
                            && let Ok((a, b)) = repo.graph_ahead_behind(l, u)
                        {
                            ahead = u32::try_from(a).unwrap_or(u32::MAX);
                            behind = u32::try_from(b).unwrap_or(u32::MAX);
                        }
                    }
                    found.push(BranchInfo {
                        name,
                        current: branch.is_head(),
                        upstream,
                        ahead,
                        behind,
                        remote: kind == BranchType::Remote,
                    });
                }
                found.sort_by(|a, b| a.name.cmp(&b.name));
                out.extend(found);
            }
            out.truncate(MAX_BRANCHES);
            Ok(out)
        })
    }
}

/// The commit `reference` names, and the local branch's full name when it is one.
pub(crate) fn resolve<'r>(
    r: &'r Repo,
    reference: &str,
) -> Result<(git2::Commit<'r>, Option<String>), Error> {
    check_ref(reference)?;
    let repo = &r.repo;
    if let Ok(branch) = repo.find_branch(reference, BranchType::Local) {
        let name = branch
            .get()
            .name()
            .map_err(|_| bad_request("branch name is not UTF-8"))?
            .to_string();
        let commit = branch.get().peel_to_commit().map_err(|e| r.err(e))?;
        return Ok((commit, Some(name)));
    }
    let object = repo
        .revparse_single(reference)
        .map_err(|e| match e.code() {
            git2::ErrorCode::NotFound
            | git2::ErrorCode::InvalidSpec
            | git2::ErrorCode::Ambiguous => {
                Error::refused(Code::Invalid, "no such branch or commit")
            }
            _ => r.err(e),
        })?;
    let commit = object.peel_to_commit().map_err(|e| r.err(e))?;
    Ok((commit, None))
}

/// Creates the branch, and switches to it with `checkout`. A refused checkout removes the
/// branch it just made, so nothing changes.
pub(crate) fn create(
    r: &Repo,
    name: &str,
    from: Option<&str>,
    checkout: bool,
) -> Result<(), Error> {
    check_ref(name)?;
    if name == "HEAD" || !git2::Branch::name_is_valid(name).unwrap_or(false) {
        return Err(bad_request("invalid branch name"));
    }
    if checkout {
        super::refuse_while_merging(r)?;
    }
    let repo = &r.repo;
    if repo.find_branch(name, BranchType::Local).is_ok() {
        return Err(Error::refused(
            Code::Exists,
            "a branch with that name exists",
        ));
    }
    let commit = match from {
        Some(from) => resolve(r, from)?.0,
        None => match repo.head() {
            Ok(head) => head.peel_to_commit().map_err(|e| r.err(e))?,
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => {
                return Err(Error::refused(
                    Code::Invalid,
                    "there is no commit to start a branch from yet",
                ));
            }
            Err(e) => return Err(r.err(e)),
        },
    };
    let mut branch = repo.branch(name, &commit, false).map_err(|e| r.err(e))?;
    if checkout && let Err(e) = self::checkout(r, name) {
        let _ = branch.delete();
        return Err(e);
    }
    Ok(())
}

/// Checks out `reference` safely (local changes are never overwritten) and moves HEAD to it,
/// through `switch` (every path checked, the whole change planned before the first write, an
/// undo on failure). Refused (`merging`) while a merge is in progress. An incomplete checkout recorded in the state folder (and still matching) is
/// resumed: its paths start from what they were left at, so either side finishes it.
pub(crate) fn checkout(r: &Repo, reference: &str) -> Result<(), Error> {
    super::refuse_while_merging(r)?;
    let repo = &r.repo;
    let (target, local) = resolve(r, reference)?;
    let target_tree = target.tree().map_err(|e| r.err(e))?;
    switch::check_tree(r, &target_tree)?;
    let mut index = repo.index().map_err(|e| r.err(e))?;
    let head = match repo.head() {
        Ok(head) => Some(head.peel_to_commit().map_err(|e| r.err(e))?),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => None,
        Err(e) => return Err(r.err(e)),
    };
    let current = match &head {
        Some(commit) => Some(commit.tree().map_err(|e| r.err(e))?),
        None => None,
    };
    let mut memory = switch::Memory::of(
        r.state.as_deref(),
        &r.root,
        head.as_ref().map(|c| c.id()),
        target.id(),
    );
    let record = memory.as_mut().and_then(|m| m.load(&index));
    let mut changes = switch::changes(r, current.as_ref(), &target_tree)?;
    if let Some(record) = &record {
        changes = switch::resume(r, changes, record, &target_tree)?;
    }
    no_links_on_the_way(&r.root, changes.iter().map(|c| c.path.as_str()))?;
    let in_way = switch::in_the_way(r, &index, &changes)?;
    if !in_way.is_empty() {
        return Err(switch::conflict(in_way));
    }
    switch::write_changes(
        r,
        &mut index,
        &changes,
        switch::IndexUpdate::All,
        memory.as_ref(),
    )?;
    index.write().map_err(|e| r.err(e))?;
    match local {
        Some(name) => repo.set_head(&name),
        None => repo.set_head_detached(target.id()),
    }
    .map_err(|e| r.err(e))?;
    if let Some(memory) = &memory {
        memory.clear();
    }
    Ok(())
}
