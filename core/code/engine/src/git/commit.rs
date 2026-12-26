//! Committing the index.

use super::{Git, GitChange, MAX_MESSAGE_BYTES, MAX_STATUS_FILES, Signature, bad_request};
use crate::workspace::{Code, Error, guard};
use serde::Serialize;

/// A name or email libgit2 would write as given into the commit header: one line, no `<` `>`.
pub(crate) fn check_identity(value: &str, what: &str) -> Result<(), Error> {
    if value.trim().is_empty()
        || value.len() > 256
        || value
            .chars()
            .any(|c| c.is_control() || c == '<' || c == '>')
    {
        return Err(bad_request(format!("invalid author {what}")));
    }
    Ok(())
}

/// What a commit must still match when it is made (a host card or form showed these): the
/// tree of the index's entries, the parents in order, and the checked-out branch. `None`
/// checks nothing. JSON (`SE_GIT_COMMIT`): `"expectTree":hex`, `"expectParents":[hex]`,
/// `"expectBranch":s`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitExpect {
    pub tree: Option<String>,
    pub parents: Option<Vec<String>>,
    pub branch: Option<String>,
}

/// One file of a commit-to-be, against its first parent (or nothing before the first commit).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitFile {
    pub path: String,
    pub change: GitChange,
}

/// What `SE_GIT_COMMIT` with `"dryRun": true` answers: the checked-out branch (`None` when HEAD
/// is detached), the tree the index's entries make, the
/// parents in order (HEAD's commit, then each merged one), and the files that differ from the
/// first parent (at most `MAX_STATUS_FILES`, `truncated` past that). Nothing is committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitPreview {
    pub branch: Option<String>,
    pub tree: String,
    pub parents: Vec<String>,
    pub files: Vec<CommitFile>,
    pub truncated: bool,
}

/// A full object id in hex, or `badRequest`.
fn check_hex(hex: &str) -> Result<git2::Oid, Error> {
    if !matches!(hex.len(), 40 | 64) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad_request(
            "an expected id must be a full object id in hex",
        ));
    }
    git2::Oid::from_str(hex)
        .map_err(|_| bad_request("an expected id must be a full object id in hex"))
}

fn stale() -> Error {
    Error::refused(
        Code::Stale,
        "the staged changes or the branch changed since they were shown: show them again",
    )
}

/// Everything a commit needs, checked: what `commit` writes and `preview` reports.
struct Planned<'r> {
    signature: git2::Signature<'static>,
    tree: git2::Tree<'r>,
    parents: Vec<git2::Commit<'r>>,
    merging: bool,
}

impl Git {
    /// Commits the index on HEAD with `author` as author and committer, and returns the new
    /// commit's id. During a merge the merged commits are its other parents and the merge
    /// ends. Refused: an empty message or a bad author (`badRequest`), conflicts left in the
    /// index (`conflict`, with the paths), nothing to commit (`nothingToCommit`).
    pub fn commit(&self, message: &str, author: &Signature) -> Result<String, Error> {
        self.commit_expecting(message, author, &CommitExpect::default())
    }

    /// `commit`, made only if the index's tree is `expect.tree`, the parents are
    /// `expect.parents` and the checked-out branch is `expect.branch` (each when given): else
    /// `stale` and nothing is written. A malformed id or branch name is `badRequest`.
    pub fn commit_expecting(
        &self,
        message: &str,
        author: &Signature,
        expect: &CommitExpect,
    ) -> Result<String, Error> {
        guard(|| {
            let expected_tree = expect.tree.as_deref().map(check_hex).transpose()?;
            let expected_parents = expect
                .parents
                .as_ref()
                .map(|list| {
                    list.iter()
                        .map(|p| check_hex(p))
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?;
            if let Some(branch) = &expect.branch {
                super::check_ref(branch)?;
            }
            let r = self.open()?;
            let plan = Self::plan(&r, message, author, expect.branch.as_deref())?;
            if expected_tree.is_some_and(|tree| tree != plan.tree.id()) {
                return Err(stale());
            }
            if let Some(expected) = expected_parents {
                let actual: Vec<git2::Oid> = plan.parents.iter().map(|p| p.id()).collect();
                if actual != expected {
                    return Err(stale());
                }
            }
            let parents: Vec<&git2::Commit> = plan.parents.iter().collect();
            let oid = r
                .repo
                .commit(
                    Some("HEAD"),
                    &plan.signature,
                    &plan.signature,
                    message,
                    &plan.tree,
                    &parents,
                )
                .map_err(|e| r.err(e))?;
            if plan.merging {
                r.repo.cleanup_state().map_err(|e| r.err(e))?;
                super::switch::clear_pull(r.state.as_deref(), &r.root);
            }
            Ok(oid.to_string())
        })
    }

    /// The commit `commit` would make now, with the same checks and refusals, committing
    /// nothing (the index's tree objects are written to the object store, as `git write-tree`).
    pub fn commit_preview(
        &self,
        message: &str,
        author: &Signature,
    ) -> Result<CommitPreview, Error> {
        guard(|| {
            let r = self.open()?;
            let plan = Self::plan(&r, message, author, None)?;
            let base = match plan.parents.first() {
                Some(parent) => Some(parent.tree().map_err(|e| r.err(e))?),
                None => None,
            };
            let diff = r
                .repo
                .diff_tree_to_tree(base.as_ref(), Some(&plan.tree), None)
                .map_err(|e| r.err(e))?;
            let mut files = Vec::new();
            let mut truncated = false;
            for delta in diff.deltas() {
                if files.len() == MAX_STATUS_FILES {
                    truncated = true;
                    break;
                }
                let change = match delta.status() {
                    git2::Delta::Added => GitChange::Added,
                    git2::Delta::Deleted => GitChange::Deleted,
                    git2::Delta::Renamed => GitChange::Renamed,
                    git2::Delta::Typechange => GitChange::Typechange,
                    _ => GitChange::Modified,
                };
                let file = if change == GitChange::Deleted {
                    delta.old_file()
                } else {
                    delta.new_file()
                };
                let Some(path) = file.path_bytes() else {
                    continue;
                };
                files.push(CommitFile {
                    path: String::from_utf8_lossy(path).into_owned(),
                    change,
                });
            }
            Ok(CommitPreview {
                branch: super::status::head_of(&r)?.0,
                tree: plan.tree.id().to_string(),
                parents: plan.parents.iter().map(|p| p.id().to_string()).collect(),
                files,
                truncated,
            })
        })
    }

    /// Discards the state of a merge started outside Senko (`merge::discard_outside_merge`) and
    /// answers the status. `merging` while the engine's own merge is in progress, `notMerging`
    /// with no such state.
    pub fn discard_outside_merge(&self) -> Result<super::GitStatus, Error> {
        guard(|| {
            let r = self.open()?;
            super::merge::discard_outside_merge(&r)?;
            drop(r);
            self.status()
        })
    }

    /// Makes the project folder a repository: an empty `.git` on branch `main`, set up as a clone's
    /// is (links stored as files, no line-ending conversion), no commit and nothing staged. Refuses
    /// `badRequest` when the folder has a `.git` of any kind, which is left as it is. Answers the
    /// status. JSON: `SE_GIT_INIT`.
    pub fn init(&self) -> Result<super::GitStatus, Error> {
        guard(|| {
            let dot_git = self.root.join(".git");
            match std::fs::symlink_metadata(&dot_git) {
                Ok(_) => return Err(bad_request("the folder already has a .git")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::Io(format!("git: {e}"))),
            }
            let mut options = git2::RepositoryInitOptions::new();
            options
                .external_template(false)
                .no_reinit(true)
                .mkpath(false)
                .mkdir(false)
                .initial_head("main");
            let made = git2::Repository::init_opts(&self.root, &options)
                .and_then(|repo| {
                    let mut config = repo.config()?;
                    for (key, value) in [
                        ("core.symlinks", false),
                        ("core.protectHFS", true),
                        ("core.protectNTFS", true),
                        ("core.autocrlf", false),
                    ] {
                        config.set_bool(key, value)?;
                    }
                    Ok(())
                })
                .map_err(|e| Error::Io(format!("git: {}", e.message())));
            if let Err(error) = made {
                // Half a repository would read as an unsafe or broken one: none is left.
                let _ = std::fs::remove_dir_all(&dot_git);
                return Err(error);
            }
            self.status()
        })
    }

    fn plan<'r>(
        r: &'r super::Repo,
        message: &str,
        author: &Signature,
        expect_branch: Option<&str>,
    ) -> Result<Planned<'r>, Error> {
        let expect_branch = expect_branch.map(str::to_string);
        if message.trim().is_empty() {
            return Err(bad_request("the commit message is empty"));
        }
        if message.len() > MAX_MESSAGE_BYTES || message.contains('\0') {
            return Err(bad_request("the commit message is too long or has a NUL"));
        }
        check_identity(&author.name, "name")?;
        check_identity(&author.email, "email")?;
        if let Some(expected) = &expect_branch
            && super::status::head_of(r)?.0.as_deref() != Some(expected.as_str())
        {
            return Err(stale());
        }
        if super::merge::outside_merge(r) {
            return Err(Error::refused(
                Code::OutsideMerge,
                "a merge was started outside Senko: discard its state first",
            ));
        }
        let signature = git2::Signature::now(author.name.trim(), author.email.trim())
            .map_err(|_| bad_request("invalid author"))?;
        let index = r.repo.index().map_err(|e| r.err(e))?;
        if index.has_conflicts() {
            let mut paths: Vec<String> = index
                .conflicts()
                .map_err(|e| r.err(e))?
                .filter_map(Result::ok)
                .filter_map(|c| c.our.or(c.their).or(c.ancestor))
                .map(|e| String::from_utf8_lossy(&e.path).into_owned())
                .collect();
            paths.sort();
            paths.dedup();
            return Err(Error::with_paths(
                Code::Conflict,
                "resolve the conflicts before committing",
                paths,
            ));
        }
        let tree_id = super::entries_tree(r, &index)?;
        // A merge the engine's pull recorded goes by that record (its commit, never a
        // MERGE_HEAD the agent's shell may have written); any other by MERGE_HEAD.
        // The same source GitStatus `mergeParents` reports (`merge::merged_commits`).
        let merged = super::merge::merged_commits(r)?;
        let merging = merged.is_some();
        let merged = merged.unwrap_or_default();
        let repo = &r.repo;
        let parent = match repo.head() {
            Ok(head) => Some(head.peel_to_commit().map_err(|e| r.err(e))?),
            Err(e) if e.code() == git2::ErrorCode::UnbornBranch => None,
            Err(e) => return Err(r.err(e)),
        };
        let same_tree = match &parent {
            Some(p) => p.tree_id() == tree_id,
            None => repo.find_tree(tree_id).map_err(|e| r.err(e))?.is_empty(),
        };
        if same_tree && merged.is_empty() {
            return Err(Error::refused(Code::NothingToCommit, "nothing to commit"));
        }
        let tree = repo.find_tree(tree_id).map_err(|e| r.err(e))?;
        let mut parents = Vec::new();
        parents.extend(parent);
        for oid in &merged {
            parents.push(repo.find_commit(*oid).map_err(|e| r.err(e))?);
        }
        Ok(Planned {
            signature,
            tree,
            parents,
            merging,
        })
    }
}
