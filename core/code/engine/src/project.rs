//! Project files: one-level listings with ignore rules, change detection by snapshot, create,
//! rename and delete (to the trash folder), and quick-open file finding. Written for Senko on the
//! `ignore` crate.
//!
//! Change detection never watches the file system (iOS has no FSEvents for apps): `rescan`
//! compares each folder's `{name → (mtime, size)}` with the last scan. The engine's own writes
//! update the snapshot, so they are not reported back as external changes.

use crate::{
    buffer::DocBuffer,
    paths::{self, rel_of},
    search::ProjectSearch,
    workspace::{Code, Error, FileKind, LoadedFile, Workspace, guard},
};
use ignore::WalkBuilder;
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, HashSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// `path` is relative to the project root. Symlinks are file entries (`dir: false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub dir: bool,
    pub ignored: bool,
}

/// A file `find_files` matched: `hits` are the UTF-16 indexes in `path` of the matched characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHit {
    pub path: String,
    pub score: u32,
    pub hits: Vec<u32>,
}

/// `find_files` returns at most this many hits; `limit` must be 1 to this.
pub const MAX_FIND_FILES: usize = 200;
/// Longer queries are refused.
pub const MAX_FIND_QUERY_CHARS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Change {
    Created(String),
    Modified(String),
    Deleted(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stat {
    mtime: Option<SystemTime>,
    len: u64,
    dir: bool,
}

fn stat_of(m: &fs::Metadata) -> Stat {
    Stat {
        mtime: m.modified().ok(),
        len: m.len(),
        dir: m.is_dir(),
    }
}

type Listing = HashMap<OsString, Stat>;

/// The last scan of each rescanned folder, keyed by its path relative to the root.
#[derive(Default)]
pub(crate) struct Snapshot {
    dirs: HashMap<String, Listing>,
    /// Moves on every change to `dirs`: a scan read before the change is stale (`apply_scan`).
    generation: u64,
}

/// Folders read from disk by `ProjectSearch::scan`, for `Workspace::apply_scan`.
#[derive(Debug)]
pub struct Scan {
    /// Each folder's path relative to the root, and its listing (`None`: gone).
    folders: Vec<(String, Option<Listing>)>,
}

impl Snapshot {
    /// Records the engine's own write to `abs` (created, changed or now missing) in its folder's
    /// listing, if that folder has been scanned.
    pub(crate) fn note(&mut self, root: &Path, abs: &Path) {
        let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
            return;
        };
        let Some(dir) = rel_of(root, parent) else {
            return;
        };
        self.generation += 1;
        if let Some(listing) = self.dirs.get_mut(&dir) {
            match abs.symlink_metadata() {
                Ok(m) => listing.insert(name.to_owned(), stat_of(&m)),
                Err(_) => listing.remove(name),
            };
        }
    }

    /// Moves the listings of folder `from` and everything under it to `to` (`None`: drops them).
    fn move_tree(&mut self, from: &str, to: Option<&str>) {
        self.generation += 1;
        let under: Vec<String> = self
            .dirs
            .keys()
            .filter(|k| within(k, from))
            .cloned()
            .collect();
        for key in under {
            let listing = self.dirs.remove(&key);
            if let (Some(to), Some(listing)) = (to, listing) {
                self.dirs
                    .insert(format!("{to}{}", &key[from.len()..]), listing);
            }
        }
    }
}

/// Whether relative path `path` is `dir` or inside it.
fn within(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn io_err(e: io::Error) -> Error {
    Error::Io(e.to_string())
}

/// The walker for listings: `.gitignore` and `.ignore` files inside the project (with or without
/// a git repository), hidden files skipped (the tree shows them dimmed), links never followed.
/// Nothing outside the root is read: no parent ignore files, no global gitignore, and no
/// `info/exclude` (a worktree's `.git` file points at a git folder elsewhere).
pub(crate) fn walker(root: &Path) -> WalkBuilder {
    let mut w = WalkBuilder::new(root);
    w.standard_filters(true)
        .parents(false)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .follow_links(false);
    w
}

/// The walker for search: as `walker`, but hidden files and folders (`.github/`, `.gitignore`,
/// `.env.example`) are searched too. Only a `.git` folder or file is skipped; ignore rules still
/// apply.
pub(crate) fn search_walker(root: &Path) -> WalkBuilder {
    let mut w = walker(root);
    w.hidden(false)
        .filter_entry(|e| e.depth() == 0 || e.file_name() != ".git");
    w
}

/// Orders names as people do: case-insensitive, with digit runs compared as numbers.
fn human_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let n = digits(&mut x);
                let m = digits(&mut y);
                let (n, m) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                let o = n.len().cmp(&m.len()).then_with(|| n.cmp(m));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

fn digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(c) = it.next_if(char::is_ascii_digit) {
        s.push(c);
    }
    s
}

/// A folder's entries with their stats, read by folder handles from the root (`confined`:
/// never through a link, a link listed by its name only); `None` when the folder is gone, no
/// longer a folder, or reached through a link now (its names are never read).
fn read_listing(root: &Path, rel: &str) -> Result<Option<Listing>, Error> {
    let dir = match crate::confined::folder(root, rel) {
        Ok(Some(dir)) => dir,
        Ok(None) => return Ok(None),
        Err(e) if e.code() == Code::LinkInPath => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut listing = Listing::new();
    for e in crate::confined::listing(&dir)? {
        listing.insert(
            OsString::from(&e.name),
            Stat {
                mtime: e.modified(),
                len: e.stat.st_size as u64,
                dir: e.is_dir(),
            },
        );
    }
    Ok(Some(listing))
}

fn diff(dir: &str, before: &Listing, now: &Listing, out: &mut Vec<Change>) {
    for (name, s) in now {
        let path = || join_rel(dir, &name.to_string_lossy());
        match before.get(name) {
            None => out.push(Change::Created(path())),
            Some(b) if b.dir != s.dir => {
                out.push(Change::Deleted(path()));
                out.push(Change::Created(path()));
            }
            Some(b) if !s.dir && (b.mtime != s.mtime || b.len != s.len) => {
                out.push(Change::Modified(path()))
            }
            Some(_) => {}
        }
    }
    for name in before.keys() {
        if !now.contains_key(name) {
            out.push(Change::Deleted(join_rel(dir, &name.to_string_lossy())));
        }
    }
}

/// `<stem> 2<.ext>`, `<stem> 3<.ext>`, … next to `path` until one is free.
fn unused_name(path: PathBuf) -> PathBuf {
    if path.symlink_metadata().is_err() {
        return path;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (&name[..], ""),
    };
    (2u64..)
        .map(|n| path.with_file_name(format!("{stem} {n}{ext}")))
        .find(|p| p.symlink_metadata().is_err())
        .unwrap_or(path)
}

/// Deepest folder tree the trash's copy-then-remove walks (review N8); a deeper one is `limit`.
/// Each level holds a folder handle and a stack frame: 128 stays far inside the smallest
/// thread stack (512 KiB) and descriptor budget (256) a host gives.
pub const MAX_TREE_DEPTH: usize = 128;

/// Moves the project entry `rel` (a file, link or folder) to `dest` (a free path in the trash)
/// by folder handles (`confined`): the walk from the canonical `root` follows no link (a link
/// on the way is `linkInPath`) and never enters `.git` (`badPath`). When the rename fails
/// because the two are on different file systems (a project on shared storage, the trash in
/// app data) — or `try_rename` is false (tests) — the entry is copied by folder handles without
/// following a link (a link is copied as a link; a `.git` inside the tree is refused) and then
/// removed by folder handles the same way. A failed copy removes what it wrote, so the source
/// is never lost and nothing half-copied stays in the trash.
pub fn move_to_trash(root: &Path, rel: &str, dest: &Path, try_rename: bool) -> Result<(), Error> {
    crate::confined::entry(root, rel)?.move_out(dest, try_rename)
}

// Quick-open scoring, written for Senko: the query must be a case-insensitive subsequence of the
// path. Every matched character scores `MATCH`, more when it follows the previous match directly,
// starts a word (after `/ _ - . space`, or a lower-to-upper case step) or sits in the file name;
// a match made entirely in the file name gets `ALL_IN_NAME` on top, and shorter paths get up to
// `SHORT` more. The best placement is found by dynamic programming over (query character, path
// character).
const MATCH: u32 = 16;
const CONSECUTIVE: u32 = 24;
const WORD_START: u32 = 16;
const AFTER_SLASH: u32 = 8;
const IN_NAME: u32 = 24;
const ALL_IN_NAME: u32 = 32;
const SHORT: u32 = 64;

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// The bonus for matching path character `j` (`chars` is the path, `name` its file name's start).
fn char_bonus(chars: &[char], j: usize, name: usize) -> u32 {
    let mut b = MATCH;
    let prev = j.checked_sub(1).map(|i| chars[i]);
    match prev {
        None | Some('/') => b += WORD_START + AFTER_SLASH,
        Some('_' | '-' | '.' | ' ') => b += WORD_START,
        Some(p) if p.is_lowercase() && chars[j].is_uppercase() => b += WORD_START,
        Some(p) if !p.is_alphanumeric() && chars[j].is_alphanumeric() => b += WORD_START,
        _ => {}
    }
    if j >= name {
        b += IN_NAME;
    }
    b
}

/// Scores `path` against the folded query, or `None` when it is not a subsequence. Reuses
/// `scores`/`from` as scratch.
fn score_path(
    path: &str,
    query: &[char],
    scores: &mut Vec<u32>,
    from: &mut Vec<u32>,
) -> Option<(u32, Vec<u32>)> {
    // Cheap check first: most paths do not contain the query at all.
    let mut q = query.iter().peekable();
    for c in path.chars() {
        if q.peek().is_some_and(|&&x| x == fold(c)) {
            q.next();
        }
    }
    if q.peek().is_some() {
        return None;
    }
    let chars: Vec<char> = path.chars().collect();
    let folded: Vec<char> = chars.iter().map(|&c| fold(c)).collect();
    let name = chars.iter().rposition(|&c| c == '/').map_or(0, |i| i + 1);
    let (m, n) = (query.len(), chars.len());
    const NONE: u32 = 0;
    // scores[i * n + j]: best score with query[i] matched at j (0 = impossible, real ones are
    // at least MATCH); from[i * n + j]: where query[i - 1] was matched, plus one.
    scores.clear();
    scores.resize(m * n, NONE);
    from.clear();
    from.resize(m * n, 0);
    for i in 0..m {
        // Best score of row i - 1 at any k < j - 1, and where.
        let (mut best, mut best_at) = (NONE, 0u32);
        for j in 0..n {
            if i > 0 && j >= 2 {
                let s = scores[(i - 1) * n + j - 2];
                if s > best {
                    best = s;
                    best_at = (j - 1) as u32;
                }
            }
            if folded[j] != query[i] {
                continue;
            }
            let bonus = char_bonus(&chars, j, name);
            if i == 0 {
                scores[j] = bonus;
                continue;
            }
            let mut s = NONE;
            let mut at = 0;
            if best != NONE {
                s = best + bonus;
                at = best_at;
            }
            if j >= 1 {
                let prev = scores[(i - 1) * n + j - 1];
                if prev != NONE && prev + bonus + CONSECUTIVE > s {
                    s = prev + bonus + CONSECUTIVE;
                    at = j as u32;
                }
            }
            scores[i * n + j] = s;
            from[i * n + j] = at;
        }
    }
    let last = (m - 1) * n;
    let (mut j, mut score) = (0, NONE);
    for k in 0..n {
        if scores[last + k] > score {
            score = scores[last + k];
            j = k;
        }
    }
    if score == NONE {
        return None;
    }
    let mut at = vec![0usize; m];
    for i in (0..m).rev() {
        at[i] = j;
        if i > 0 {
            j = from[i * n + j] as usize - 1;
        }
    }
    if at[0] >= name {
        score += ALL_IN_NAME;
    }
    score += SHORT.saturating_sub(n as u32);
    // Char indexes to UTF-16 indexes.
    let mut utf16 = Vec::with_capacity(n);
    let mut u = 0u32;
    for c in &chars {
        utf16.push(u);
        u += c.len_utf16() as u32;
    }
    Some((score, at.into_iter().map(|j| utf16[j]).collect()))
}

#[cfg(unix)]
pub(crate) fn same_entry(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
pub(crate) fn same_entry(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

impl ProjectSearch {
    /// A folder (`""` is the root), resolved and confined, with its path relative to the root.
    pub(crate) fn folder(&self, rel: &str) -> Result<(PathBuf, String), Error> {
        let abs = if rel.is_empty() || rel == "." {
            self.root.clone()
        } else {
            paths::resolve(&self.root, rel)?
        };
        let rel = rel_of(&self.root, &abs)
            .ok_or_else(|| Error::refused(Code::Escapes, "path escapes"))?;
        Ok((abs, rel))
    }

    /// `rel` resolved inside the project, links followed: the path a file is opened by.
    pub fn resolve(&self, rel: &str) -> Result<PathBuf, Error> {
        paths::resolve(&self.root, rel)
    }

    /// Reads the file at `path` (from `resolve`) for `Workspace::adopt`. This is the slow
    /// part of opening a file (up to 64 MiB read and decoded), and needs only the root.
    pub fn load_file(&self, path: PathBuf) -> Result<LoadedFile, Error> {
        guard(|| {
            let shown = rel_of(&self.root, &path)
                .ok_or_else(|| Error::refused(Code::Escapes, "path escapes"))?;
            Ok(LoadedFile {
                root: self.root.clone(),
                buffer: DocBuffer::open(&self.root, path, shown)?,
            })
        })
    }

    /// Reads each folder's listing (one level, `""` is the root) for `Workspace::apply_scan`:
    /// the slow part of a rescan, which needs only the root.
    pub fn scan(&self, rel_dirs: &[String]) -> Result<Scan, Error> {
        guard(|| {
            let mut folders = Vec::with_capacity(rel_dirs.len());
            for rel in rel_dirs {
                let (_, rel) = self.folder(rel)?;
                crate::hooks::at("scan");
                folders.push((rel.clone(), read_listing(&self.root, &rel)?));
            }
            Ok(Scan { folders })
        })
    }

    /// Names in the folder `abs` that the ignore rules keep. Only the folder's ancestors (inside
    /// the root) are walked, so their ignore files apply too.
    fn kept_names(&self, abs: &Path) -> HashSet<OsString> {
        let depth = abs
            .strip_prefix(&self.root)
            .map_or(0, |r| r.components().count());
        let target = abs.to_path_buf();
        let mut w = walker(&self.root);
        w.max_depth(Some(depth + 1))
            .filter_entry(move |e| e.depth() > depth || target.starts_with(e.path()));
        w.build()
            .filter_map(Result::ok)
            .filter(|e| e.depth() == depth + 1)
            .map(|e| e.file_name().to_owned())
            .collect()
    }

    /// One level of a folder (`""` is the root): folders first, then files, in human order. It
    /// needs only the root, so it runs without the workspace.
    pub fn list_dir(&self, rel: &str) -> Result<Vec<Entry>, Error> {
        guard(|| {
            let (abs, rel) = self.folder(rel)?;
            crate::hooks::at("list");
            // By folder handles (`confined`): a folder reached through a link now is
            // `linkInPath`, and its names are never read.
            let dir = crate::confined::folder(&self.root, &rel)?
                .ok_or_else(|| Error::Io("not a folder".into()))?;
            let read = crate::confined::listing(&dir)?;
            let kept = self.kept_names(&abs);
            let mut out = Vec::new();
            for e in read {
                let name = OsString::from(&e.name);
                out.push((
                    e.name.clone(),
                    Entry {
                        path: join_rel(&rel, &e.name),
                        dir: e.is_dir(),
                        ignored: !kept.contains(&name),
                    },
                ));
            }
            out.sort_by(|(a, x), (b, y)| y.dir.cmp(&x.dir).then_with(|| human_cmp(a, b)));
            Ok(out.into_iter().map(|(_, e)| e).collect())
        })
    }
}

impl Workspace {
    fn rel(&self, abs: &Path) -> String {
        rel_of(&self.root, abs).unwrap_or_default()
    }

    /// Files whose path contains `query` as a case-insensitive subsequence; see
    /// `ProjectSearch::find_files`.
    pub fn find_files(&self, query: &str, limit: usize) -> Result<Vec<FileHit>, Error> {
        self.project_search().find_files(query, limit)
    }

    /// One level of a folder (`""` is the root); see `ProjectSearch::list_dir`.
    pub fn list_dir(&self, rel: &str) -> Result<Vec<Entry>, Error> {
        self.project_search().list_dir(rel)
    }

    /// Compares each folder (one level, `""` is the root) with its last scan. A folder scanned for
    /// the first time is recorded and reports nothing; a folder that is gone reports its last
    /// known entries as deleted. Changes are sorted. The folders are read here, with the
    /// workspace held; `scan_generation`, `ProjectSearch::scan` and `apply_scan` are the same
    /// in steps, with the reading outside.
    pub fn rescan(&mut self, rel_dirs: &[String]) -> Result<Vec<Change>, Error> {
        let scan = self.project_search().scan(rel_dirs)?;
        Ok(self.commit_scan(scan))
    }

    /// Where the record of scanned folders stands. Take it before `ProjectSearch::scan`.
    pub fn scan_generation(&self) -> u64 {
        self.snapshot.generation
    }

    /// Compares a scan with the last one and records it, as `rescan` does. `None`, with
    /// nothing recorded, when the record moved since `generation` was taken: the engine wrote
    /// to the project (a save, a create, a rename, a delete) or another scan was applied, so
    /// these listings may be older than what is recorded and would report the engine's own
    /// writes as changes. Scan again (or call `rescan`).
    pub fn apply_scan(&mut self, generation: u64, scan: Scan) -> Option<Vec<Change>> {
        (generation == self.snapshot.generation).then(|| self.commit_scan(scan))
    }

    fn commit_scan(&mut self, scan: Scan) -> Vec<Change> {
        let mut changes = Vec::new();
        self.snapshot.generation += 1;
        // Files being saved right now, by folder. A save renames its file with the workspace
        // free and records the new stat only when it commits, so a listing read in between
        // shows the engine's own write (or its temporary file). For those files the record
        // stays as it was; the save's commit then notes the real stat.
        let mut saving: HashMap<String, Vec<OsString>> = HashMap::new();
        for b in self.buffers.values().filter(|b| b.saving()) {
            if let (Some(parent), Some(name)) = (b.path.parent(), b.path.file_name())
                && let Some(dir) = rel_of(&self.root, parent)
            {
                saving.entry(dir).or_default().push(name.to_owned());
            }
        }
        for (rel, now) in scan.folders {
            let before = self.snapshot.dirs.remove(&rel);
            let now = now.map(|mut now| {
                for name in saving.get(&rel).into_iter().flatten() {
                    now.retain(|entry, _| !crate::buffer::is_save_temp(entry, name));
                    match before.as_ref().and_then(|b| b.get(name)) {
                        Some(stat) => now.insert(name.clone(), *stat),
                        None => now.remove(name),
                    };
                }
                now
            });
            match (before, now) {
                (None, None) => {}
                (None, Some(now)) => {
                    self.snapshot.dirs.insert(rel, now);
                }
                (Some(before), None) => diff(&rel, &before, &Listing::new(), &mut changes),
                (Some(before), Some(now)) => {
                    diff(&rel, &before, &now, &mut changes);
                    self.snapshot.dirs.insert(rel, now);
                }
            }
        }
        changes.sort();
        changes.dedup();
        changes
    }

    /// `Busy` when a file at or under `abs` is being saved: moving it away now would leave
    /// the save writing to the old path.
    pub(crate) fn none_saving_under(&self, abs: &Path) -> Result<(), Error> {
        let saving = self
            .by_path
            .iter()
            .any(|(p, id)| p.starts_with(abs) && self.buffers.get(id).is_some_and(|b| b.saving()));
        if saving {
            return Err(Error::refused(
                Code::Busy,
                "a file there is being saved; try again",
            ));
        }
        Ok(())
    }

    /// Creates an empty file or a folder; its parent must exist and nothing may be there yet.
    /// Reached by folder handles (`confined`): never in `.git` or a name like it (`badPath`),
    /// never through a link on the way (`linkInPath`).
    pub fn create(&mut self, rel: &str, dir: bool) -> Result<(), Error> {
        guard(|| {
            let abs = paths::resolve_entry(&self.root, rel)?;
            let real = self.real_rel(&abs, rel)?;
            let entry = crate::confined::entry(&self.root, &real)?;
            if dir {
                entry.create_folder()
            } else {
                entry.create_file(&[])
            }
            .map_err(|e| match e.code() {
                Code::Exists => Error::refused(Code::Exists, "already exists"),
                _ => e,
            })?;
            self.snapshot.note(&self.root, &abs);
            Ok(())
        })
    }

    /// `abs` (from `resolve_entry`) relative to the root, for `confined`.
    fn real_rel(&self, abs: &Path, rel: &str) -> Result<String, Error> {
        rel_of(&self.root, abs)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| {
                Error::with_paths(
                    Code::BadPath,
                    "not a path in the project",
                    vec![rel.to_string()],
                )
            })
    }

    /// Renames or moves a file, folder or link within the project; open files follow it.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), Error> {
        guard(|| {
            let a = paths::resolve_entry(&self.root, from)?;
            let b = paths::resolve_entry(&self.root, to)?;
            let am = a.symlink_metadata().map_err(io_err)?;
            if let Ok(bm) = b.symlink_metadata() {
                // A case-only rename on a case-insensitive volume finds the same entry.
                if !same_entry(&am, &bm) {
                    return Err(Error::refused(Code::Exists, "already exists"));
                }
            }
            self.none_saving_under(&a)?;
            // At this moment, by folder handles: never into or out of `.git`, never through a
            // link that appeared on the way since the names were resolved.
            let from_entry = crate::confined::entry(&self.root, &self.real_rel(&a, from)?)?;
            let to_entry = crate::confined::entry(&self.root, &self.real_rel(&b, to)?)?;
            from_entry
                .rename_to(&to_entry)
                .map_err(|e| match e.code() {
                    Code::Exists => Error::refused(Code::Exists, "already exists"),
                    _ => e,
                })?;
            self.snapshot.note(&self.root, &a);
            self.snapshot.note(&self.root, &b);
            let (ra, rb) = (self.rel(&a), self.rel(&b));
            self.snapshot.move_tree(&ra, Some(&rb));
            let moved: Vec<u64> = self
                .by_path
                .iter()
                .filter(|(p, _)| p.starts_with(&a))
                .map(|(_, &id)| id)
                .collect();
            for id in moved {
                let buf = self.buffers.get_mut(&id).expect("indexed buffer");
                self.by_path.remove(&buf.path);
                // The moved entry itself keeps `b` as is: joining an empty tail would add a trailing slash.
                let new = match buf.path.strip_prefix(&a) {
                    Ok(tail) if !tail.as_os_str().is_empty() => b.join(tail),
                    _ => b.clone(),
                };
                buf.rel = rel_of(&self.root, &new).unwrap_or_default();
                buf.path = new.clone();
                buf.relabel();
                if buf.kind != FileKind::Binary {
                    self.hub.doc_moved(id, buf.rel.clone(), buf.lang.lsp_id());
                }
                self.by_path.insert(new, id);
            }
            Ok(())
        })
    }

    /// Moves a file, folder or link to `<trash>/<project>/`, renamed `name 2.ext` and so on if
    /// that name is taken there. The trash folder is the one place outside the root the engine
    /// writes to. Buffers open at or under the deleted path are closed, unsaved changes included,
    /// so a file later created at the same path opens fresh.
    pub fn delete(&mut self, rel: &str) -> Result<(), Error> {
        guard(|| {
            let abs = paths::resolve_entry(&self.root, rel)?;
            abs.symlink_metadata().map_err(io_err)?;
            self.none_saving_under(&abs)?;
            let project = self
                .root
                .file_name()
                .map_or_else(|| "project".into(), |n| n.to_owned());
            let bin = self.trash.join(project);
            fs::create_dir_all(&bin).map_err(io_err)?;
            let real = self.real_rel(&abs, rel)?;
            crate::hooks::at("delete");
            // By folder handles at this moment: never `.git`, never through a link that
            // appeared on the way, the cross-device copy and removal included; never over an
            // earlier trash entry (a name taken meanwhile: the next free one).
            let name = bin.join(abs.file_name().unwrap_or_default());
            let mut tries = 0;
            loop {
                let dest = unused_name(name.clone());
                match move_to_trash(&self.root, &real, &dest, true) {
                    Err(e) if e.code() == Code::Exists && tries < 16 => tries += 1,
                    other => break other?,
                }
            }
            self.snapshot.note(&self.root, &abs);
            let r = self.rel(&abs);
            self.snapshot.move_tree(&r, None);
            let gone: Vec<PathBuf> = self
                .by_path
                .keys()
                .filter(|p| p.starts_with(&abs))
                .cloned()
                .collect();
            for p in gone {
                if let Some(id) = self.by_path.remove(&p) {
                    self.buffers.remove(&id);
                    self.hub.doc_closed(id);
                }
            }
            Ok(())
        })
    }
}

/// Quick open's order: higher score first, then the shorter path, then path order.
fn rank(a: &FileHit, b: &FileHit) -> Ordering {
    b.score
        .cmp(&a.score)
        .then_with(|| a.path.len().cmp(&b.path.len()))
        .then_with(|| a.path.cmp(&b.path))
}

/// A hit ordered by `rank`: in a max-heap the worst one kept is on top.
struct Ranked(FileHit);

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        rank(&self.0, &other.0) == Ordering::Equal
    }
}
impl Eq for Ranked {}
impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        rank(&self.0, &other.0)
    }
}

impl ProjectSearch {
    /// Files whose path contains `query` as a case-insensitive subsequence, best first (ties:
    /// shorter path, then path order), at most `limit` (1 to `MAX_FIND_FILES`). The walk keeps
    /// the ignore rules, includes hidden files (as search does; `.git` is skipped) and lists only
    /// regular files, never links. An empty query lists files with score 0, so shorter paths come
    /// first, then path order. Only the best `limit` are kept while walking.
    pub fn find_files(&self, query: &str, limit: usize) -> Result<Vec<FileHit>, Error> {
        guard(|| {
            if !(1..=MAX_FIND_FILES).contains(&limit) {
                return Err(Error::refused(
                    Code::BadRequest,
                    format!("limit must be 1 to {MAX_FIND_FILES}"),
                ));
            }
            let query: Vec<char> = query
                .chars()
                .filter(|c| !c.is_whitespace())
                .map(fold)
                .collect();
            if query.len() > MAX_FIND_QUERY_CHARS {
                return Err(Error::refused(Code::BadRequest, "query is too long"));
            }
            // At most `limit` hits are kept: the heap's top is the worst one kept.
            let mut kept: BinaryHeap<Ranked> = BinaryHeap::with_capacity(limit + 1);
            let mut keep = |hit: FileHit| {
                if kept.len() == limit
                    && kept
                        .peek()
                        .is_some_and(|worst| rank(&hit, &worst.0) != Ordering::Less)
                {
                    return;
                }
                kept.push(Ranked(hit));
                if kept.len() > limit {
                    kept.pop();
                }
            };
            let (mut scores, mut from) = (Vec::new(), Vec::new());
            for e in search_walker(&self.root).build().filter_map(Result::ok) {
                if !e.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                let Some(path) = rel_of(&self.root, e.path()) else {
                    continue;
                };
                if query.is_empty() {
                    keep(FileHit {
                        path,
                        score: 0,
                        hits: Vec::new(),
                    });
                    continue;
                }
                if let Some((score, hits)) = score_path(&path, &query, &mut scores, &mut from) {
                    keep(FileHit { path, score, hits });
                }
            }
            let found: Vec<FileHit> = kept.into_sorted_vec().into_iter().map(|r| r.0).collect();
            Ok(found)
        })
    }
}
