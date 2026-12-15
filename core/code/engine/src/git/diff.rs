//! One file's diff (working folder against the index, or the index against HEAD), and staging
//! or unstaging it whole or by hunk.
//!
//! A hunk is staged by writing a new index entry: the index's text with the chosen hunks of
//! the working-folder diff applied. Unstaging writes HEAD's text with every staged hunk applied
//! but the chosen ones. Both use the very diff whose hunk ids the host was shown (a reversed
//! diff can align lines differently, so its hunks are not the ones on screen), and check each
//! hunk's old lines against the text it applies to: anything that moved is `staleHunk`, with
//! the index unchanged.

use super::{
    DiffLine, FileDiff, Git, GitStatus, Hunk, MAX_DIFF_LINES, Repo,
    worktree::{Found, Worktree, index_entry, is_executable},
};
use crate::workspace::{Code, Error, MAX_TEXT_BYTES, guard};
use git2::{DiffOptions, IndexEntry, IndexTime, ObjectType, Oid, Patch};

/// A hunk with every line and its bytes, as libgit2 gave it.
struct FullHunk {
    id: String,
    header: String,
    old_start: u32,
    old_lines: u32,
    new_start: u32,
    new_lines: u32,
    lines: Vec<FullLine>,
}

struct FullLine {
    kind: char,
    content: Vec<u8>,
    old: Option<u32>,
    new: Option<u32>,
}

fn stale() -> Error {
    Error::refused(
        Code::StaleHunk,
        "the file changed since its diff was read: read it again",
    )
}

/// The file's diff: whether it is binary, and its hunks. Files and blobs over `MAX_TEXT_BYTES`
/// are binary and never loaded. The working folder's side is read by `worktree` (never through
/// a link) into a blob with the repository's clean filters (as `git add` would store it), so
/// libgit2 reads nothing in the working folder here.
fn file_diff(r: &Repo, rel: &str, staged: bool) -> Result<(bool, Vec<FullHunk>), Error> {
    let repo = &r.repo;
    let mut opts = DiffOptions::new();
    opts.pathspec(rel)
        .disable_pathspec_match(true)
        .context_lines(3)
        .interhunk_lines(0)
        .include_typechange(true)
        .ignore_submodules(true)
        .max_size(MAX_TEXT_BYTES as i64);
    let mut binary = false;
    let mut hunks = Vec::new();
    if staged {
        let head = head_tree(r)?;
        let diff = repo
            .diff_tree_to_index(head.as_ref(), None, Some(&mut opts))
            .map_err(|e| r.err(e))?;
        for at in 0..diff.deltas().len() {
            if diff.get_delta(at).is_some_and(|d| d.flags().is_binary()) {
                binary = true;
                continue;
            }
            if let Some(patch) = Patch::from_diff(&diff, at).map_err(|e| r.err(e))? {
                binary |= collect(r, rel, &patch, &mut hunks)?;
            }
        }
        return Ok((binary, hunks));
    }
    let index = repo.index().map_err(|e| r.err(e))?;
    let old = match index.get_path(std::path::Path::new(rel), 0) {
        Some(entry) if entry.mode == 0o160_000 => return Ok((false, hunks)),
        Some(entry) => {
            if blob_size(r, entry.id)? > MAX_TEXT_BYTES {
                return Ok((true, hunks));
            }
            Some(repo.find_blob(entry.id).map_err(|e| r.err(e))?)
        }
        None => None,
    };
    let new = match worktree_blob(r, rel, Some(MAX_TEXT_BYTES))? {
        Content::TooLarge => return Ok((true, hunks)),
        Content::Blob(oid, _) => Some(repo.find_blob(oid).map_err(|e| r.err(e))?),
        Content::Missing => None,
    };
    if old.is_none() && new.is_none() {
        return Ok((false, hunks));
    }
    // A side that is not there is the empty blob (an added or deleted file).
    let empty = || {
        let oid = repo.blob(b"").map_err(|e| r.err(e))?;
        repo.find_blob(oid).map_err(|e| r.err(e))
    };
    let old = match old {
        Some(blob) => blob,
        None => empty()?,
    };
    let new = match new {
        Some(blob) => blob,
        None => empty()?,
    };
    let patch = Patch::from_blobs(
        &old,
        Some(std::path::Path::new(rel)),
        &new,
        Some(std::path::Path::new(rel)),
        Some(&mut opts),
    )
    .map_err(|e| r.err(e))?;
    if patch.delta().flags().is_binary() {
        return Ok((true, hunks));
    }
    collect(r, rel, &patch, &mut hunks)?;
    Ok((binary, hunks))
}

/// The hunks of `patch`, with every line; `true` when it is binary.
fn collect(
    r: &Repo,
    rel: &str,
    patch: &Patch<'_>,
    hunks: &mut Vec<FullHunk>,
) -> Result<bool, Error> {
    if patch.delta().flags().is_binary() {
        return Ok(true);
    }
    for h in 0..patch.num_hunks() {
        let (hunk, count) = patch.hunk(h).map_err(|e| r.err(e))?;
        let header = String::from_utf8_lossy(hunk.header())
            .trim_end_matches(['\n', '\r'])
            .to_string();
        let mut lines = Vec::with_capacity(count);
        let mut hash = Vec::new();
        hash.extend_from_slice(rel.as_bytes());
        hash.push(0);
        hash.extend_from_slice(header.as_bytes());
        hash.push(b'\n');
        for l in 0..count {
            let line = patch.line_in_hunk(h, l).map_err(|e| r.err(e))?;
            let kind = line.origin();
            // `=`, `>` and `<` only mark a missing newline at the end of the file: the
            // line before them already has its bytes as they are.
            if !matches!(kind, ' ' | '+' | '-') {
                continue;
            }
            hash.push(kind as u8);
            hash.extend_from_slice(line.content());
            lines.push(FullLine {
                kind,
                content: line.content().to_vec(),
                old: line.old_lineno(),
                new: line.new_lineno(),
            });
        }
        let id = Oid::hash_object(ObjectType::Blob, &hash)
            .map_err(|e| r.err(e))?
            .to_string();
        hunks.push(FullHunk {
            id,
            header,
            old_start: hunk.old_start(),
            old_lines: hunk.old_lines(),
            new_start: hunk.new_start(),
            new_lines: hunk.new_lines(),
            lines,
        });
    }
    Ok(false)
}

/// What the working folder holds at a path, as a blob.
pub(crate) enum Content {
    Missing,
    /// Over the cap: not read.
    TooLarge,
    /// Stored with the clean filters, and the index entry for it (mode, stat).
    Blob(Oid, Option<(u32, rustix::fs::Stat)>),
}

/// Reads the file at `rel` (never through a link: `unsafeRepo`) into a blob, with the clean
/// filters for its path. A link is stored as its target; a folder or a pipe is `Missing`.
pub(crate) fn worktree_blob(r: &Repo, rel: &str, cap: Option<u64>) -> Result<Content, Error> {
    let tree = Worktree::open(&r.root)?;
    match tree.read(rel)? {
        Found::Missing | Found::Folder | Found::Other => Ok(Content::Missing),
        Found::Link(target, stat) => {
            let oid = r.repo.blob(&target).map_err(|e| r.err(e))?;
            Ok(Content::Blob(oid, Some((0o120_000, stat))))
        }
        Found::File(mut file, stat) => {
            if cap.is_some_and(|cap| stat.st_size as u64 > cap) {
                return Ok(Content::TooLarge);
            }
            let mut writer = r
                .repo
                .blob_writer(Some(std::path::Path::new(rel)))
                .map_err(|e| r.err(e))?;
            let limit = cap.map_or(u64::MAX, |cap| cap + 1);
            let copied = std::io::copy(&mut std::io::Read::take(&mut file, limit), &mut writer)
                .map_err(|e| Error::Io(format!("git: {e}")))?;
            if cap.is_some_and(|cap| copied > cap) {
                return Ok(Content::TooLarge);
            }
            let oid = writer.commit().map_err(|e| r.err(e))?;
            let mode = if is_executable(&stat) {
                0o100_755
            } else {
                0o100_644
            };
            Ok(Content::Blob(oid, Some((mode, stat))))
        }
    }
}

fn blob_size(r: &Repo, id: Oid) -> Result<u64, Error> {
    let odb = r.repo.odb().map_err(|e| r.err(e))?;
    let (size, _) = odb.read_header(id).map_err(|e| r.err(e))?;
    Ok(size as u64)
}

fn head_tree(r: &Repo) -> Result<Option<git2::Tree<'_>>, Error> {
    match r.repo.head() {
        Ok(head) => Ok(Some(head.peel_to_tree().map_err(|e| r.err(e))?)),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => Ok(None),
        Err(e) => Err(r.err(e)),
    }
}

fn text_of(content: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(content).into_owned();
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    text
}

/// The chosen hunks by position, or `staleHunk` when an id is not among them.
fn choose(hunks: &[FullHunk], ids: &[String]) -> Result<Vec<bool>, Error> {
    let mut chosen = vec![false; hunks.len()];
    for id in ids {
        let at = hunks.iter().position(|h| &h.id == id).ok_or_else(stale)?;
        chosen[at] = true;
    }
    Ok(chosen)
}

/// `old` with the hunks `take` picks applied. Each hunk's old lines must be in `old` where it
/// says (`staleHunk` otherwise).
fn apply(old: &[u8], hunks: &[FullHunk], take: impl Fn(usize) -> bool) -> Result<Vec<u8>, Error> {
    let lines: Vec<&[u8]> = old.split_inclusive(|&b| b == b'\n').collect();
    let mut out = Vec::with_capacity(old.len());
    let mut cursor = 0usize;
    for (at, h) in hunks.iter().enumerate() {
        let old_lines = h.old_lines as usize;
        // `-5,0` inserts after line 5; `-5,2` replaces lines 5 and 6.
        let start = match (h.old_start as usize, old_lines) {
            (start, 0) => start,
            (0, _) => return Err(stale()),
            (start, _) => start - 1,
        };
        let end = start.checked_add(old_lines).ok_or_else(stale)?;
        if start < cursor || end > lines.len() {
            return Err(stale());
        }
        let old_side = h.lines.iter().filter(|l| l.kind != '+');
        if !old_side
            .map(|l| l.content.as_slice())
            .eq(lines[start..end].iter().copied())
        {
            return Err(stale());
        }
        for line in &lines[cursor..start] {
            out.extend_from_slice(line);
        }
        if take(at) {
            for l in h.lines.iter().filter(|l| l.kind != '-') {
                out.extend_from_slice(&l.content);
            }
        } else {
            for line in &lines[start..end] {
                out.extend_from_slice(line);
            }
        }
        cursor = end;
    }
    for line in &lines[cursor..] {
        out.extend_from_slice(line);
    }
    Ok(out)
}

/// An index entry for `rel` with `mode`, its stat zeroed so the next status reads the file.
fn entry(rel: &str, mode: u32) -> IndexEntry {
    IndexEntry {
        ctime: IndexTime::new(0, 0),
        mtime: IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        file_size: 0,
        id: Oid::ZERO_SHA1,
        flags: 0,
        flags_extended: 0,
        path: rel.as_bytes().to_vec(),
    }
}

impl Git {
    pub fn diff(&self, path: &str, staged: bool) -> Result<FileDiff, Error> {
        guard(|| {
            let r = self.open()?;
            let rel = self.rel(path)?;
            let (binary, full) = file_diff(&r, &rel, staged)?;
            let mut budget = MAX_DIFF_LINES;
            let mut truncated = false;
            let mut hunks = Vec::new();
            for h in full {
                if budget == 0 {
                    truncated = true;
                    break;
                }
                let shown = h.lines.len().min(budget);
                truncated |= shown < h.lines.len();
                budget -= shown;
                let lines = h.lines[..shown]
                    .iter()
                    .map(|l| DiffLine {
                        kind: l.kind,
                        text: text_of(&l.content),
                        old: l.old,
                        new: l.new,
                    })
                    .collect();
                hunks.push(Hunk {
                    id: h.id,
                    header: h.header,
                    old_start: h.old_start,
                    old_lines: h.old_lines,
                    new_start: h.new_start,
                    new_lines: h.new_lines,
                    lines,
                });
            }
            Ok(FileDiff {
                path: rel,
                binary,
                truncated,
                hunks,
            })
        })
    }

    /// Stages the file as it is in the working folder (`None`: also a deletion), or only the
    /// hunks named (ids from `diff(path, false)`).
    pub fn stage(&self, path: &str, hunks: Option<&[String]>) -> Result<GitStatus, Error> {
        guard(|| {
            let r = self.open()?;
            let rel = self.rel(path)?;
            let mut index = r.repo.index().map_err(|e| r.err(e))?;
            match hunks {
                None => match worktree_blob(&r, &rel, None)? {
                    Content::Blob(oid, Some((mode, stat))) => {
                        index
                            .add(&index_entry(&rel, oid, mode, &stat))
                            .map_err(|e| r.err(e))?;
                    }
                    _ => {
                        index
                            .remove_path(std::path::Path::new(&rel))
                            .map_err(|e| r.err(e))?;
                    }
                },
                Some([]) => {}
                Some(ids) => {
                    self.no_conflict(&r, &index, &rel)?;
                    let (binary, full) = file_diff(&r, &rel, false)?;
                    if binary {
                        return Err(stale());
                    }
                    let chosen = choose(&full, ids)?;
                    let (old, mode) = match index.get_path(std::path::Path::new(&rel), 0) {
                        Some(e) => (blob(&r, e.id)?, e.mode),
                        None => (Vec::new(), self.worktree_mode(&rel)?),
                    };
                    let text = apply(&old, &full, |at| chosen[at])?;
                    index
                        .add_frombuffer(&entry(&rel, mode), &text)
                        .map_err(|e| r.err(e))?;
                }
            }
            index.write().map_err(|e| r.err(e))?;
            self.status_of(&r)
        })
    }

    /// Stages each file of `paths` whole, as `stage(path, None)` does, in one index write, and
    /// answers one status. Every path is checked first (a bad one refuses the call, nothing
    /// staged); 1 to `MAX_STATUS_FILES` paths.
    pub fn stage_paths(&self, paths: &[&str]) -> Result<GitStatus, Error> {
        guard(|| {
            let rels = self.many(paths)?;
            let r = self.open()?;
            let mut index = r.repo.index().map_err(|e| r.err(e))?;
            for rel in &rels {
                match worktree_blob(&r, rel, None)? {
                    Content::Blob(oid, Some((mode, stat))) => {
                        index
                            .add(&index_entry(rel, oid, mode, &stat))
                            .map_err(|e| r.err(e))?;
                    }
                    _ => {
                        index
                            .remove_path(std::path::Path::new(rel))
                            .map_err(|e| r.err(e))?;
                    }
                }
            }
            index.write().map_err(|e| r.err(e))?;
            self.status_of(&r)
        })
    }

    /// Puts each file of `paths` back to HEAD's entry, as `unstage(path, None)` does, and
    /// answers one status. Checked as `stage_paths`.
    pub fn unstage_paths(&self, paths: &[&str]) -> Result<GitStatus, Error> {
        guard(|| {
            let rels = self.many(paths)?;
            let r = self.open()?;
            let head = match r.repo.head() {
                Ok(head) => Some(head.peel_to_commit().map_err(|e| r.err(e))?),
                Err(e) if e.code() == git2::ErrorCode::UnbornBranch => None,
                Err(e) => return Err(r.err(e)),
            };
            r.repo
                .reset_default(
                    head.as_ref().map(|c| c.as_object()),
                    rels.iter().map(String::as_str),
                )
                .map_err(|e| r.err(e))?;
            self.status_of(&r)
        })
    }

    fn many(&self, paths: &[&str]) -> Result<Vec<String>, Error> {
        if paths.is_empty() || paths.len() > super::MAX_STATUS_FILES {
            return Err(super::bad_request(format!(
                "paths must hold 1 to {} paths",
                super::MAX_STATUS_FILES
            )));
        }
        paths.iter().map(|p| self.rel(p)).collect()
    }

    /// Puts the file's index entry back to HEAD's (`None`; a file HEAD lacks leaves the index),
    /// or takes only the hunks named (ids from `diff(path, true)`) out of the index.
    pub fn unstage(&self, path: &str, hunks: Option<&[String]>) -> Result<GitStatus, Error> {
        guard(|| {
            let r = self.open()?;
            let rel = self.rel(path)?;
            let head = match r.repo.head() {
                Ok(head) => Some(head.peel_to_commit().map_err(|e| r.err(e))?),
                Err(e) if e.code() == git2::ErrorCode::UnbornBranch => None,
                Err(e) => return Err(r.err(e)),
            };
            match hunks {
                None => {
                    r.repo
                        .reset_default(head.as_ref().map(|c| c.as_object()), [rel.as_str()])
                        .map_err(|e| r.err(e))?;
                }
                Some([]) => {}
                Some(ids) => {
                    let mut index = r.repo.index().map_err(|e| r.err(e))?;
                    self.no_conflict(&r, &index, &rel)?;
                    let (binary, full) = file_diff(&r, &rel, true)?;
                    if binary {
                        return Err(stale());
                    }
                    let chosen = choose(&full, ids)?;
                    let in_head = match &head {
                        Some(c) => {
                            let tree = c.tree().map_err(|e| r.err(e))?;
                            let found = tree.get_path(std::path::Path::new(&rel)).ok();
                            found.map(|e| (e.id(), e.filemode() as u32))
                        }
                        None => None,
                    };
                    let staged_mode = index
                        .get_path(std::path::Path::new(&rel), 0)
                        .map(|e| e.mode);
                    match in_head {
                        // Every hunk of a file HEAD lacks: the file leaves the index.
                        None if chosen.iter().all(|c| *c) => {
                            index
                                .remove_path(std::path::Path::new(&rel))
                                .map_err(|e| r.err(e))?;
                        }
                        _ => {
                            let (old, head_mode) = match in_head {
                                Some((id, mode)) => (blob(&r, id)?, mode),
                                None => (Vec::new(), self.worktree_mode(&rel)?),
                            };
                            let text = apply(&old, &full, |at| !chosen[at])?;
                            let mode = staged_mode.unwrap_or(head_mode);
                            index
                                .add_frombuffer(&entry(&rel, mode), &text)
                                .map_err(|e| r.err(e))?;
                        }
                    }
                    index.write().map_err(|e| r.err(e))?;
                }
            }
            self.status_of(&r)
        })
    }

    fn no_conflict(&self, r: &Repo, index: &git2::Index, rel: &str) -> Result<(), Error> {
        let conflicted = index
            .conflicts()
            .map_err(|e| r.err(e))?
            .filter_map(Result::ok)
            .any(|c| {
                [c.ancestor, c.our, c.their]
                    .into_iter()
                    .flatten()
                    .any(|e| e.path == rel.as_bytes())
            });
        if conflicted {
            return Err(Error::with_paths(
                Code::Conflict,
                "the file has merge conflicts: stage it whole once resolved",
                vec![rel.to_string()],
            ));
        }
        Ok(())
    }

    /// The mode a new file gets in the index: executable or not, as in the working folder.
    fn worktree_mode(&self, rel: &str) -> Result<u32, Error> {
        Ok(match Worktree::open(&self.root)?.read(rel)? {
            Found::File(_, stat) if is_executable(&stat) => 0o100_755,
            _ => 0o100_644,
        })
    }
}

fn blob(r: &Repo, id: Oid) -> Result<Vec<u8>, Error> {
    Ok(r.repo
        .find_blob(id)
        .map_err(|e| r.err(e))?
        .content()
        .to_vec())
}
