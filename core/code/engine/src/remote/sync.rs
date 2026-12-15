//! Mirror sync: the project folder sent to a build machine over SFTP (no command and no shell
//! runs on the machine), into `<work folder>/<name>` (`mirror_path`).
//!
//! **The mirror is marked.** Its folder holds `.senko-mirror`, `{"project":id,"device":id}`,
//! written first when the folder is new or empty. A folder with files and no marker, another
//! project's or device's marker, a damaged one, a link or a file at the mirror's place is
//! `notMirror`, and nothing is written.
//!
//! **What is sent** (read from the device without ever following a link: every folder and file
//! is opened `O_NOFOLLOW` from its parent's descriptor, starting at the project root, so a link
//! the agent swaps in mid-sync is never followed):
//! - The working folder, hidden files included, minus what the project's `.gitignore` and
//!   `.ignore` files leave out (the same filters as the file tree: no parent, global or
//!   `info/exclude` rules). A link is sent only when it is relative and its target, read
//!   lexically from the link's folder, stays inside the project (not the project folder itself,
//!   never into anything a host could open as `.git`); it is made on the machine pointing at the
//!   target's absolute path in the mirror (`Remote::put_link`). Skipped and counted in
//!   `skipped`: every other link, pipes and devices, files over `MAX_SYNC_FILE_BYTES`, names that are not UTF-8, names ending in
//!   `.senko-tmp` or a `.senko-mirror` at the top, and any folder or file whose name a host
//!   could open as `.git` (`.GIT`, `.git` with an ignorable character, `git~1`, a nested
//!   repository's `.git`): on a case-insensitive machine it would land in the mirror's `.git`.
//! - From `.git`, only what a git there needs to see the same repository, and nothing that runs
//!   code: `HEAD`, `index`, `packed-refs`, `shallow`, `description`, the `*_HEAD`, `MERGE_*` and
//!   `COMMIT_EDITMSG` files, `refs/`, `logs/`, `objects/` (without `objects/info/alternates`
//!   and `http-alternates`, which point at other object stores), and `info/exclude`. Never
//!   `hooks/`, `config`, `config.worktree`, `info/attributes`, `modules/` (submodules have their
//!   own config and hooks), `worktrees/`, `commondir`, `rebase-merge/`, `rebase-apply/`,
//!   `sequencer/` (their todo lists hold `exec` lines a later `git rebase --continue` runs),
//!   `remotes/`, `branches/`, any `*.lock`, or anything else.
//! - `.git/config` from a fixed template (`config_template`), never the device's: that one can
//!   carry `core.sshCommand`, `core.fsmonitor`, `core.hooksPath`, filters and aliases, which
//!   would run on the person's machine. The template's remote is the one the app stored.
//!
//! **What changed** is decided against the manifest (`manifest.rs`): same size, time and
//! executable bit is unchanged; only the time differs: the bytes' BLAKE3 decides. Files the
//! manifest has and the device no longer sends are removed from the mirror.
//!
//! **On the machine** (`Remote`): the mirror's real path is taken once (`realpath`). Each folder
//! on a file's way is checked with `lstat`: made when missing, a link there is removed (never
//! followed) and a folder made instead. Before each write and each removal, the parent folder's
//! `realpath` must be inside the mirror's. A file is written to `<path>.senko-tmp`, made new
//! (`CREATE|EXCLUDE`, so nothing there is ever opened through), up to `MAX_WRITES_IN_FLIGHT`
//! writes outstanding, its mode (`0755` or `0644`) and time set, then renamed over the path
//! (`posix-rename@openssh.com`, which replaces it in one step; a server without it gets a remove
//! and a rename). A dropped connection leaves the old file whole and at most a `.senko-tmp`
//! beside it, removed when the file is next sent. Removals use `remove`, which never follows a
//! final link; folders are removed bottom-up only when they are empty (`rmdir` refuses others),
//! so the person's own files in the mirror stay. SFTP has no `openat`: a process on the machine
//! racing the sync between the check and the write could still swap a folder for a link; the
//! checks close everything but that window.
//!
//! **Resuming**: each file is recorded in the manifest's journal as soon as its rename is
//! confirmed, so the next sync after a drop sends only what was not.
//!
//! **One at a time**: a sync takes its manifest's turn (`turn`) before anything reads or writes
//! the manifest; a second sync of the same project to the same machine is `busy` untouched. A
//! damaged, cut-short or unreadable manifest is lost state (`Manifest::load_or_lost`): nothing
//! is removed on its word, everything is sent again, and the save replaces it whole.
//!
//! **Removals** of every kind (files, links in the way, emptied folders) go through the same
//! check as writes: the parent's `realpath` inside the mirror, and for an emptied folder its own
//! `realpath` exactly its path in the mirror, so no link anywhere on the way is followed.

use super::client::{self, Session, network, within};
use super::manifest::{Entry, Manifest, manifest_path, usable};
use super::{KnownHosts, Machine, check_work_folder};
use crate::git::{Credentials, worktree};
use crate::progress::{CancelToken, Progress};
use crate::workspace::{Code, Error};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use russh_sftp::client::RawSftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpString, StatusCode};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, fstat, openat, statat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// The marker file at the top of every mirror.
pub const MIRROR_MARKER: &str = ".senko-mirror";
/// Larger files are not sent (counted in `skipped`).
pub const MAX_SYNC_FILE_BYTES: u64 = 2 << 30;
/// Most files one sync looks at (`limit` past it).
pub const MAX_SYNC_FILES: usize = 200_000;
/// SFTP writes sent before the first is answered.
pub const MAX_WRITES_IN_FLIGHT: usize = 8;
/// What a file is written as before it is renamed into place.
pub const TEMP_SUFFIX: &str = ".senko-tmp";
/// Longest mirror folder name.
pub const MAX_MIRROR_NAME_BYTES: usize = 64;
const CHUNK: usize = 32 << 10;
const MAX_IGNORE_FILE_BYTES: u64 = 1 << 20;
const MAX_MARKER_BYTES: u64 = 4096;
const MAX_ID_BYTES: usize = 64;
const MAX_DEPTH: usize = 256;
/// Progress is reported at most every this many bytes within a file.
const PROGRESS_BYTES: u64 = 256 << 10;

/// The project being mirrored, as the host knows it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Mirror {
    /// The host's id for the project (`[A-Za-z0-9-]`, at most 64 bytes).
    pub project_id: String,
    /// The host's id for this device (the same rules).
    pub device_id: String,
    /// The project's name; the mirror's folder name is made from it (`mirror_path`).
    pub name: String,
    /// The remote the app stored for the project, written into the mirror's `.git/config`.
    #[serde(default)]
    pub remote: Option<MirrorRemote>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MirrorRemote {
    /// `[A-Za-z0-9._-]`, at most 64 bytes, not starting with `-` or `.`.
    pub name: String,
    /// A URL `git::remote_url` takes (https without a user name or password, or SSH).
    pub url: String,
}

/// What a sync did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    /// Files written (the marker and `.git/config` included).
    pub sent: u64,
    /// Files removed from the mirror.
    pub deleted: u64,
    /// Bytes written.
    pub bytes: u64,
    /// Entries of the working folder not sent (links, pipes, too large, unusable names).
    pub skipped: u64,
    /// The mirror's real path on the machine.
    pub mirror: String,
}

fn bad(message: &str) -> Error {
    Error::refused(Code::BadRequest, message)
}

fn not_mirror(why: &str) -> Error {
    Error::refused(Code::NotMirror, format!("not a Senko mirror: {why}"))
}

fn check_id(id: &str, what: &str) -> Result<(), Error> {
    if id.is_empty()
        || id.len() > MAX_ID_BYTES
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(bad(what));
    }
    Ok(())
}

impl Mirror {
    /// `badRequest` (naming the field only), or `badRemote` for the remote's URL.
    pub fn check(&self) -> Result<(), Error> {
        check_id(&self.project_id, "the project id is not usable")?;
        check_id(&self.device_id, "the device id is not usable")?;
        if self.name.is_empty() || self.name.len() > 1024 {
            return Err(bad("the project name is not usable"));
        }
        if let Some(remote) = &self.remote {
            let n = &remote.name;
            let name_ok = !n.is_empty()
                && n.len() <= 64
                && !n.starts_with(['-', '.'])
                && n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
            if !name_ok {
                return Err(bad("the remote name is not usable"));
            }
            crate::git::remote_url(&remote.url, None)?;
        }
        Ok(())
    }
}

/// The mirror's folder on the machine: the work folder (checked as `Machine::check` does:
/// `badRequest` for `/`, `~`, `~/`, a relative folder or one with a `..` part), its empty and
/// `.` parts dropped, then the project's name with every character outside `[A-Za-z0-9._-]`
/// made `-`, leading `.` and `-` dropped, at most `MAX_MIRROR_NAME_BYTES`, and `project` when
/// nothing is left. `~/…` stays `~/…` (SFTP and the machine's shell both start in the home
/// folder).
pub fn mirror_path(work_folder: &str, project_name: &str) -> Result<String, Error> {
    check_work_folder(work_folder)?;
    let (prefix, rest) = match work_folder.strip_prefix("~/") {
        Some(rest) => ("~/", rest),
        None => ("/", &work_folder[1..]),
    };
    let parts: Vec<&str> = rest
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let mut name: String = project_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    name = name.trim_start_matches(['.', '-']).to_string();
    name.truncate(MAX_MIRROR_NAME_BYTES);
    if name.is_empty() {
        name = "project".into();
    }
    Ok(format!("{prefix}{}/{name}", parts.join("/")))
}

/// The mirror's `.git/config`: the repository format, a working folder, links checked out as
/// plain files (as the device's clone does), and the app's remote if it stored one.
fn config_template(remote: Option<&MirrorRemote>) -> Vec<u8> {
    let mut text = String::from(
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\tlogallrefupdates = true\n\tsymlinks = false\n",
    );
    if let Some(remote) = remote {
        let url = remote.url.replace('\\', "\\\\").replace('"', "\\\"");
        text.push_str(&format!(
            "[remote \"{name}\"]\n\turl = \"{url}\"\n\tfetch = +refs/heads/*:refs/remotes/{name}/*\n",
            name = remote.name
        ));
    }
    text.into_bytes()
}

// ---------------------------------------------------------------------------------------------
// The device side: what is there to send, read without following links.

fn local_io(_: Errno) -> Error {
    Error::Io("the project folder could not be read".into())
}

/// Where a file's bytes come from.
#[derive(Debug, Clone)]
enum Source {
    /// The project-relative path, opened again (without following links) when sent.
    Disk,
    /// Bytes the engine makes (the marker, `.git/config`).
    Made(Vec<u8>),
    /// A relative link whose target stays inside the project: the target, project-relative.
    Link(String),
}

/// What a link at project-relative `rel` pointing at `target` points at, project-relative,
/// read lexically from the link's folder; `None` when the target is absolute, empty, not
/// UTF-8, leaves the project, is the project folder itself, or has a part a machine could
/// open as `.git` (`worktree::safe_path`).
fn link_target(rel: &str, target: &[u8]) -> Option<String> {
    let target = std::str::from_utf8(target).ok()?;
    if target.is_empty() || target.starts_with('/') || target.contains(['\0', '\\']) {
        return None;
    }
    let mut parts: Vec<&str> = rel.split('/').collect();
    parts.pop();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    let resolved = parts.join("/");
    worktree::safe_path(&resolved).then_some(resolved)
}

fn link_hash(target: &str) -> String {
    blake3::hash(format!("link:{target}").as_bytes())
        .to_hex()
        .to_string()
}

#[derive(Debug, Clone)]
struct Local {
    rel: String,
    size: u64,
    mtime_ns: i64,
    exec: bool,
    source: Source,
}

// `st_mtime` and `st_mtime_nsec` are not `i64` on every target.
#[allow(clippy::unnecessary_cast)]
fn mtime_ns(stat: &Stat) -> i64 {
    (stat.st_mtime as i64)
        .saturating_mul(1_000_000_000)
        .saturating_add(stat.st_mtime_nsec as i64)
}

fn kind(stat: &Stat) -> FileType {
    FileType::from_raw_mode(stat.st_mode as _)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// A regular file `name` in `dir`, opened without following a link and checked to be the
/// file `statat` saw; `None` when it is gone or was swapped for something else.
fn open_file(dir: &OwnedFd, name: &str) -> Result<Option<(File, Stat)>, Error> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match openat(dir, name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR | Errno::NXIO) => return Ok(None),
        Err(e) => return Err(local_io(e)),
    };
    let stat = fstat(&fd).map_err(local_io)?;
    if kind(&stat) != FileType::RegularFile {
        return Ok(None);
    }
    Ok(Some((File::from(fd), stat)))
}

/// The file at project-relative `rel`, every folder on the way opened `O_NOFOLLOW` from the
/// root; `None` when it is gone or anything on the way is not a real folder any more.
fn open_rel(root: &OwnedFd, rel: &str) -> Result<Option<(File, Stat)>, Error> {
    let parts: Vec<&str> = rel.split('/').collect();
    let (name, dirs) = parts.split_last().expect("split is never empty");
    let mut dir = rustix::io::dup(root).map_err(local_io)?;
    for part in dirs {
        dir = match openat(&dir, *part, dir_flags(), Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR) => return Ok(None),
            Err(e) => return Err(local_io(e)),
        };
    }
    open_file(&dir, name)
}

/// At most `max` bytes of a small regular file `name` in `dir` (an ignore file, the marker).
fn read_small(dir: &OwnedFd, name: &str, max: u64) -> Result<Option<Vec<u8>>, Error> {
    let Some((file, _)) = open_file(dir, name)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(max)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Io("the project folder could not be read".into()))?;
    Ok(Some(bytes))
}

/// The entries of `dir` as UTF-8 names (others counted in `skipped`), `.` and `..` left out.
fn names(dir: &OwnedFd, skipped: &mut u64) -> Result<Vec<String>, Error> {
    let mut entries = rustix::fs::Dir::read_from(dir).map_err(local_io)?;
    let mut out = Vec::new();
    while let Some(entry) = entries.read() {
        let entry = entry.map_err(local_io)?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        match std::str::from_utf8(name) {
            Ok(name) => out.push(name.to_string()),
            Err(_) => *skipped += 1,
        }
    }
    out.sort();
    Ok(out)
}

/// One folder's ignore rules: its `.ignore`, then its `.gitignore` (the first match wins).
struct Rules {
    files: Vec<Gitignore>,
}

impl Rules {
    fn read(dir: &OwnedFd, rel: &str) -> Result<Rules, Error> {
        let base = Path::new("/").join(rel);
        let mut files = Vec::new();
        for name in [".ignore", ".gitignore"] {
            let Some(bytes) = read_small(dir, name, MAX_IGNORE_FILE_BYTES)? else {
                continue;
            };
            let mut builder = GitignoreBuilder::new(&base);
            for line in String::from_utf8_lossy(&bytes).lines() {
                // A line the matcher cannot read is left out, as git does.
                let _ = builder.add_line(None, line);
            }
            if let Ok(rules) = builder.build() {
                files.push(rules);
            }
        }
        Ok(Rules { files })
    }
}

/// Whether `rel` is ignored by the rules of the folders on its way (deepest first).
fn ignored(stack: &[Rules], rel: &str, is_dir: bool) -> bool {
    let path = Path::new("/").join(rel);
    for rules in stack.iter().rev() {
        for file in &rules.files {
            match file.matched(&path, is_dir) {
                ignore::Match::Ignore(_) => return true,
                ignore::Match::Whitelist(_) => return false,
                ignore::Match::None => {}
            }
        }
    }
    false
}

fn skipped_name(name: &str) -> bool {
    name.len() >= TEMP_SUFFIX.len()
        && name[name.len() - TEMP_SUFFIX.len()..].eq_ignore_ascii_case(TEMP_SUFFIX)
}

struct Scan<'c> {
    files: Vec<Local>,
    skipped: u64,
    /// Checked at each folder: a stop ends the walk (`cancelled`).
    cancel: &'c CancelToken,
}

impl Scan<'_> {
    fn add(&mut self, local: Local) -> Result<(), Error> {
        if self.files.len() >= MAX_SYNC_FILES {
            return Err(Error::Limit(
                "the project has too many files to sync".into(),
            ));
        }
        self.files.push(local);
        Ok(())
    }

    fn file(&mut self, rel: String, stat: &Stat) -> Result<(), Error> {
        if stat.st_size as u64 > MAX_SYNC_FILE_BYTES {
            self.skipped += 1;
            return Ok(());
        }
        self.add(Local {
            rel,
            size: stat.st_size as u64,
            mtime_ns: mtime_ns(stat),
            exec: crate::git::worktree::is_executable(stat),
            source: Source::Disk,
        })
    }

    /// The working folder below `dir` (project-relative `rel`).
    fn worktree(
        &mut self,
        dir: &OwnedFd,
        rel: &str,
        stack: &mut Vec<Rules>,
        depth: usize,
    ) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(Error::Limit("folders nested too deep".into()));
        }
        crate::hooks::at("sync-folder");
        if self.cancel.is_cancelled() {
            return Err(Error::refused(Code::Cancelled, "cancelled"));
        }
        stack.push(Rules::read(dir, rel)?);
        for name in names(dir, &mut self.skipped)? {
            let path = join(rel, &name);
            if rel.is_empty() && name == ".git" {
                // The repository itself: sent by its own rules (`git`).
                if let Ok(stat) = statat(dir, ".git", AtFlags::SYMLINK_NOFOLLOW)
                    && kind(&stat) == FileType::Directory
                    && let Ok(git) = openat(dir, ".git", dir_flags(), Mode::empty())
                {
                    self.git(&git, ".git", 0)?;
                    self.add(made(".git/config", config_template(None)))?;
                }
                continue;
            }
            let stat = match statat(dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(Errno::NOENT) => continue,
                Err(e) => return Err(local_io(e)),
            };
            let is_dir = kind(&stat) == FileType::Directory;
            if ignored(stack, &path, is_dir) {
                continue;
            }
            if !worktree::safe_path(&path)
                || skipped_name(&name)
                || (rel.is_empty() && name.eq_ignore_ascii_case(MIRROR_MARKER))
            {
                self.skipped += 1;
                continue;
            }
            match kind(&stat) {
                FileType::Directory => match openat(dir, name.as_str(), dir_flags(), Mode::empty())
                {
                    Ok(sub) => self.worktree(&sub, &path, stack, depth + 1)?,
                    // Gone, or swapped for a link meanwhile: never followed.
                    Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR) => {}
                    Err(e) => return Err(local_io(e)),
                },
                FileType::RegularFile => self.file(path, &stat)?,
                FileType::Symlink => {
                    let target = match rustix::fs::readlinkat(dir, name.as_str(), Vec::new()) {
                        Ok(target) => link_target(&path, target.as_bytes()),
                        Err(Errno::NOENT | Errno::INVAL) => continue,
                        Err(e) => return Err(local_io(e)),
                    };
                    match target {
                        Some(target) => self.add(Local {
                            rel: path,
                            size: 0,
                            mtime_ns: 0,
                            exec: false,
                            source: Source::Link(target),
                        })?,
                        // Absolute, escaping, into `.git`: never sent.
                        None => self.skipped += 1,
                    }
                }
                // Pipes, sockets, devices.
                _ => self.skipped += 1,
            }
        }
        stack.pop();
        Ok(())
    }

    /// What of `.git` is sent (see the module's list): `rel` is `.git` or below it.
    fn git(&mut self, dir: &OwnedFd, rel: &str, depth: usize) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(Error::Limit("folders nested too deep".into()));
        }
        let mut ignored_names = 0;
        for name in names(dir, &mut ignored_names)? {
            let path = join(rel, &name);
            if name.ends_with(".lock") || skipped_name(&name) || !git_sent(&path) {
                continue;
            }
            let stat = match statat(dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(Errno::NOENT) => continue,
                Err(e) => return Err(local_io(e)),
            };
            match kind(&stat) {
                FileType::Directory if git_folder(&path) => {
                    match openat(dir, name.as_str(), dir_flags(), Mode::empty()) {
                        Ok(sub) => self.git(&sub, &path, depth + 1)?,
                        Err(Errno::NOENT | Errno::LOOP | Errno::NOTDIR) => {}
                        Err(e) => return Err(local_io(e)),
                    }
                }
                FileType::RegularFile if stat.st_size as u64 <= MAX_SYNC_FILE_BYTES => {
                    self.file(path, &stat)?;
                }
                // Links and anything else inside `.git` are not sent.
                _ => {}
            }
        }
        Ok(())
    }
}

/// Top-level files of `.git` that are sent.
const GIT_FILES: &[&str] = &[
    "HEAD",
    "index",
    "packed-refs",
    "shallow",
    "description",
    "FETCH_HEAD",
    "ORIG_HEAD",
    "MERGE_HEAD",
    "MERGE_MODE",
    "MERGE_MSG",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "AUTO_MERGE",
    "COMMIT_EDITMSG",
];
/// Top-level folders of `.git` sent with everything below them.
const GIT_FOLDERS: &[&str] = &["refs", "logs", "objects"];

/// Whether `.git`-relative `path` is a folder the walk goes into.
fn git_folder(path: &str) -> bool {
    let rest = path.strip_prefix(".git/").unwrap_or("");
    let top = rest.split('/').next().unwrap_or("");
    GIT_FOLDERS.contains(&top) || rest == "info"
}

/// Whether `path` (`.git/...`) may be sent at all: the allowlist, exact names only.
fn git_sent(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(".git/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let top = parts.next().unwrap_or("");
    let second = parts.next();
    match top {
        _ if GIT_FILES.contains(&top) => second.is_none(),
        "info" => matches!(second, None | Some("exclude")) && parts.next().is_none(),
        "objects" => !matches!(
            rest,
            "objects/info/alternates" | "objects/info/http-alternates"
        ),
        "refs" | "logs" => true,
        _ => false,
    }
}

fn made(rel: &str, bytes: Vec<u8>) -> Local {
    Local {
        rel: rel.to_string(),
        size: bytes.len() as u64,
        mtime_ns: 0,
        exec: false,
        source: Source::Made(bytes),
    }
}

fn hash_hex(hasher: &blake3::Hasher) -> String {
    hasher.finalize().to_hex().to_string()
}

/// The BLAKE3 of the file at `rel` now; `None` when it is gone.
fn hash_of(root: &OwnedFd, rel: &str) -> Result<Option<String>, Error> {
    let Some((mut file, _)) = open_rel(root, rel)? else {
        return Ok(None);
    };
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|_| Error::Io("the project folder could not be read".into()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(Some(hash_hex(&hasher)))
}

// ---------------------------------------------------------------------------------------------
// The plan: what to send and remove, decided before anything connects.

struct Plan {
    root: OwnedFd,
    manifest: Manifest,
    sends: Vec<Local>,
    removes: Vec<String>,
    /// Every folder a file the device has lives in (never removed as "left empty").
    folders: BTreeSet<String>,
    skipped: u64,
    marker: Vec<u8>,
    place: String,
    total: u64,
}

fn plan(
    root: &Path,
    mirror: &Mirror,
    machine: &Machine,
    state_dir: &Path,
    cancel: &CancelToken,
) -> Result<Plan, Error> {
    machine.check()?;
    mirror.check()?;
    let place = mirror_path(&machine.work_folder, &mirror.name)?;
    // Damaged, cut short or unreadable: lost state, never a reason to stop syncing.
    let (mut manifest, _lost) =
        Manifest::load_or_lost(&manifest_path(state_dir, &machine.id, &mirror.project_id));
    let root = rustix::fs::openat(
        rustix::fs::CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(local_io)?;
    let mut scan = Scan {
        files: Vec::new(),
        skipped: 0,
        cancel,
    };
    scan.worktree(&root, "", &mut Vec::new(), 0)?;
    // The device's config was never read; the template carries the app's remote.
    for local in &mut scan.files {
        if local.rel == ".git/config" {
            *local = made(".git/config", config_template(mirror.remote.as_ref()));
        }
    }
    let mut sends = Vec::new();
    let mut seen = HashSet::new();
    let mut folders = BTreeSet::new();
    for local in scan.files {
        seen.insert(local.rel.clone());
        let mut parent = local.rel.as_str();
        while let Some((up, _)) = parent.rsplit_once('/') {
            folders.insert(up.to_string());
            parent = up;
        }
        let send = match (manifest.get(&local.rel).cloned(), &local.source) {
            (None, _) => true,
            (Some(entry), Source::Made(bytes)) => {
                entry.link || entry.blake3 != blake3::hash(bytes).to_hex().as_str()
            }
            (Some(entry), Source::Link(target)) => !entry.link || entry.blake3 != link_hash(target),
            (Some(entry), Source::Disk) => {
                if entry.link || entry.size != local.size || entry.exec != local.exec {
                    true
                } else if entry.mtime_ns == local.mtime_ns {
                    false
                } else {
                    if cancel.is_cancelled() {
                        return Err(Error::refused(Code::Cancelled, "cancelled"));
                    }
                    match hash_of(&root, &local.rel)? {
                        Some(hash) if hash == entry.blake3 => {
                            manifest.put(
                                &local.rel,
                                Entry {
                                    mtime_ns: local.mtime_ns,
                                    ..entry
                                },
                            )?;
                            false
                        }
                        Some(_) => true,
                        // Gone since the walk: removed next time.
                        None => false,
                    }
                }
            }
        };
        if send {
            sends.push(local);
        }
    }
    // Links last: the files they point at are there by then.
    sends.sort_by_key(|local| matches!(local.source, Source::Link(_)));
    let mut removes: Vec<String> = manifest
        .paths()
        .into_iter()
        .filter(|rel| !seen.contains(rel))
        .collect();
    // Deepest first, so folders empty out before their parents are tried.
    removes.sort_by(|a, b| {
        b.matches('/')
            .count()
            .cmp(&a.matches('/').count())
            .then(b.cmp(a))
    });
    let marker = serde_json::to_vec(
        &serde_json::json!({"project": mirror.project_id, "device": mirror.device_id}),
    )
    .map_err(|e| Error::Invalid(e.to_string()))?;
    let total = sends.iter().map(|s| s.size).sum();
    Ok(Plan {
        root,
        manifest,
        sends,
        removes,
        folders,
        skipped: scan.skipped,
        marker,
        place,
        total,
    })
}

// ---------------------------------------------------------------------------------------------
// The machine side, over SFTP.

/// A refusal the machine answered (`Err`), apart from the connection failing (outer `Err`).
type Answer<T> = Result<Result<T, StatusCode>, Error>;

struct Remote<'a> {
    sftp: RawSftpSession,
    cancel: &'a CancelToken,
    stall: Duration,
    posix_rename: bool,
    /// The mirror's real path, without a final `/`.
    real: String,
}

fn remote_io(what: &str) -> Error {
    Error::Io(format!("the build machine refused to {what}"))
}

fn path(s: &str) -> SftpString {
    SftpString::from(s.to_string())
}

fn is_dir(attrs: &FileAttributes) -> bool {
    attrs.file_type().is_dir()
}

fn is_link(attrs: &FileAttributes) -> bool {
    attrs.file_type().is_symlink()
}

impl Remote<'_> {
    async fn ask<T>(
        &self,
        work: impl std::future::Future<Output = Result<T, SftpError>>,
    ) -> Answer<T> {
        let answer = within(async { Ok(work.await) }, self.stall, self.cancel).await?;
        match answer {
            Ok(value) => Ok(Ok(value)),
            Err(SftpError::Status(status)) => Ok(Err(status.status_code)),
            // The connection went, timed out, or the machine spoke nonsense.
            Err(_) => Err(network()),
        }
    }

    fn full(&self, rel: &str) -> String {
        if rel.is_empty() {
            self.real.clone()
        } else {
            format!("{}/{rel}", self.real)
        }
    }

    fn inside(&self, real: &str) -> bool {
        real == self.real
            || real
                .strip_prefix(self.real.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    }

    async fn lstat(&self, at: &str) -> Answer<FileAttributes> {
        Ok(self.ask(self.sftp.lstat(path(at))).await?.map(|a| a.attrs))
    }

    async fn realpath(&self, at: &str) -> Answer<String> {
        let name = match self.ask(self.sftp.realpath(path(at))).await? {
            Ok(name) => name,
            Err(code) => return Ok(Err(code)),
        };
        let real = name
            .files
            .into_iter()
            .next()
            .and_then(|f| String::from_utf8(f.filename.into_bytes()).ok())
            .filter(|p| p.starts_with('/'))
            .ok_or_else(|| {
                // It answered, with something no path can be read from: not the network.
                Error::refused(
                    Code::Invalid,
                    "the build machine's SFTP server answered a path that can't be used",
                )
            })?;
        let real = real.trim_end_matches('/');
        Ok(Ok(if real.is_empty() {
            "/".into()
        } else {
            real.into()
        }))
    }

    async fn mkdir(&self, at: &str) -> Answer<()> {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(0o755);
        Ok(self
            .ask(self.sftp.mkdir(path(at), attrs))
            .await?
            .map(|_| ()))
    }

    async fn remove(&self, at: &str) -> Answer<()> {
        Ok(self.ask(self.sftp.remove(path(at))).await?.map(|_| ()))
    }

    /// Whether the folder at `at` holds nothing.
    async fn empty(&self, at: &str) -> Result<bool, Error> {
        let handle = match self.ask(self.sftp.opendir(path(at))).await? {
            Ok(handle) => handle.handle,
            Err(_) => return Ok(false),
        };
        let mut empty = true;
        while let Ok(name) = self.ask(self.sftp.readdir(handle.clone())).await? {
            if name
                .files
                .iter()
                .any(|f| f.filename.as_bytes() != b"." && f.filename.as_bytes() != b"..")
            {
                empty = false;
                break;
            }
        }
        let _ = self.ask(self.sftp.close(handle)).await?;
        Ok(empty)
    }

    /// The marker at `at`, at most `MAX_MARKER_BYTES`; `None` when there is none.
    async fn read_marker(&self, at: &str) -> Result<Option<Vec<u8>>, Error> {
        match self.lstat(at).await? {
            Err(StatusCode::NoSuchFile) => return Ok(None),
            Err(_) => return Err(remote_io("read the mirror's marker")),
            Ok(attrs) if !attrs.file_type().is_file() => {
                return Err(not_mirror("its marker is not a file"));
            }
            Ok(_) => {}
        }
        let handle = match self
            .ask(
                self.sftp
                    .open(path(at), OpenFlags::READ, FileAttributes::empty()),
            )
            .await?
        {
            Ok(handle) => handle.handle,
            Err(_) => return Err(remote_io("read the mirror's marker")),
        };
        let mut bytes = Vec::new();
        loop {
            match self
                .ask(self.sftp.read(handle.clone(), bytes.len() as u64, 4096))
                .await?
            {
                Ok(data) if !data.data.is_empty() => {
                    bytes.extend_from_slice(&data.data);
                    if bytes.len() as u64 > MAX_MARKER_BYTES {
                        break;
                    }
                }
                _ => break,
            }
        }
        let _ = self.ask(self.sftp.close(handle)).await?;
        Ok(Some(bytes))
    }

    /// The work folder's parts made where missing (the person's own folders and links on the
    /// way are used as they are), then the mirror's place checked or made. `true` when the
    /// mirror is new (no marker yet).
    async fn place(&mut self, place: &str, marker: &[u8]) -> Result<bool, Error> {
        let sftp_place = place.strip_prefix("~/").unwrap_or(place);
        let parts: Vec<&str> = sftp_place.split('/').filter(|p| !p.is_empty()).collect();
        let absolute = sftp_place.starts_with('/');
        let (name, folders) = parts.split_last().expect("mirror_path has a name");
        let mut at = String::new();
        for part in folders {
            if absolute || !at.is_empty() {
                at.push('/');
            }
            at.push_str(part);
            match self.ask(self.sftp.stat(path(&at))).await? {
                Ok(attrs) if is_dir(&attrs.attrs) => {}
                Ok(_) => return Err(not_mirror("the work folder is not a folder")),
                Err(StatusCode::NoSuchFile) => {
                    if self.mkdir(&at).await?.is_err() {
                        return Err(remote_io("make the work folder"));
                    }
                }
                Err(_) => return Err(remote_io("read the work folder")),
            }
        }
        let at = if at.is_empty() && !absolute {
            name.to_string()
        } else {
            format!("{at}/{name}")
        };
        let new = match self.lstat(&at).await? {
            Err(StatusCode::NoSuchFile) => {
                if self.mkdir(&at).await?.is_err() {
                    return Err(remote_io("make the mirror's folder"));
                }
                true
            }
            Err(_) => return Err(remote_io("read the mirror's folder")),
            Ok(attrs) if !is_dir(&attrs) => {
                return Err(not_mirror("a link or a file is at its place"));
            }
            Ok(_) => match self.read_marker(&format!("{at}/{MIRROR_MARKER}")).await? {
                None if self.empty(&at).await? => true,
                None => return Err(not_mirror("the folder has files and no marker")),
                Some(found) => {
                    let ours: serde_json::Value =
                        serde_json::from_slice(marker).expect("made by plan");
                    match serde_json::from_slice::<serde_json::Value>(&found) {
                        Ok(theirs) if theirs == ours => false,
                        _ => return Err(not_mirror("it belongs to another project or device")),
                    }
                }
            },
        };
        self.real = match self.realpath(&at).await? {
            Ok(real) => real,
            Err(_) => return Err(remote_io("read the mirror's folder")),
        };
        // Taken once: from here on every path is the real one plus project-relative names.
        match self.lstat(&self.real.clone()).await? {
            Ok(attrs) if is_dir(&attrs) => Ok(new),
            _ => Err(not_mirror("a link or a file is at its place")),
        }
    }

    /// The folder at project-relative `rel` (and those above it) as real folders of the
    /// mirror: made when missing, a link there removed (never followed) and replaced.
    async fn folder(&self, rel: &str, verified: &mut HashSet<String>) -> Result<(), Error> {
        let mut at = String::new();
        for part in rel.split('/') {
            at = join(&at, part);
            if verified.contains(&at) {
                continue;
            }
            let full = self.full(&at);
            match self.lstat(&full).await? {
                Ok(attrs) if is_dir(&attrs) => {}
                Ok(attrs) if is_link(&attrs) => {
                    // A removal like any other: only inside the mirror.
                    if self.parent_inside(&at).await? != Some(true) {
                        return Err(Error::with_paths(
                            Code::Escapes,
                            "a folder on the build machine leads out of the mirror",
                            vec![at],
                        ));
                    }
                    if self.remove(&full).await?.is_err() || self.mkdir(&full).await?.is_err() {
                        return Err(remote_io("replace a link with a folder"));
                    }
                }
                Ok(_) => {
                    return Err(Error::with_paths(
                        Code::Conflict,
                        "a file on the build machine is where a folder is to go",
                        vec![at],
                    ));
                }
                Err(StatusCode::NoSuchFile) => {
                    if self.mkdir(&full).await?.is_err() {
                        return Err(remote_io("make a folder"));
                    }
                }
                Err(_) => return Err(remote_io("read a folder")),
            }
            verified.insert(at.clone());
        }
        Ok(())
    }

    /// Whether the folder at project-relative `rel` really is inside the mirror now.
    async fn parent_inside(&self, rel: &str) -> Result<Option<bool>, Error> {
        let parent = rel.rsplit_once('/').map_or("", |(p, _)| p);
        Ok(match self.realpath(&self.full(parent)).await? {
            Ok(real) => Some(self.inside(&real)),
            Err(StatusCode::NoSuchFile) => None,
            Err(_) => return Err(remote_io("read a folder")),
        })
    }

    /// Writes one file to `<rel>.senko-tmp` and renames it over `rel`. Returns its entry and
    /// the bytes written; `None` when the device file went away meanwhile.
    async fn put(
        &self,
        root: &OwnedFd,
        local: &Local,
        done: &mut u64,
        progress: &dyn Fn(u64),
    ) -> Result<Option<(Entry, u64)>, Error> {
        let escapes = || {
            Error::with_paths(
                Code::Escapes,
                "a folder on the build machine leads out of the mirror",
                vec![local.rel.clone()],
            )
        };
        if self.parent_inside(&local.rel).await? != Some(true) {
            return Err(escapes());
        }
        let (mut file, before) = match &local.source {
            Source::Made(_) => (None, None),
            Source::Link(_) => unreachable!("links are made by put_link"),
            Source::Disk => match open_rel(root, &local.rel)? {
                Some((file, stat)) => (Some(file), Some(stat)),
                None => return Ok(None),
            },
        };
        let full = self.full(&local.rel);
        let temp = format!("{full}{TEMP_SUFFIX}");
        // A temporary file left by an earlier drop (or anything else by that name) goes first;
        // `remove` never follows a link.
        match self.remove(&temp).await? {
            Ok(()) | Err(StatusCode::NoSuchFile) => {}
            Err(_) => {
                return Err(Error::with_paths(
                    Code::Conflict,
                    "something on the build machine is in the way of a file",
                    vec![format!("{}{TEMP_SUFFIX}", local.rel)],
                ));
            }
        }
        let mode = if local.exec { 0o755 } else { 0o644 };
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(mode);
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
        let handle = match self.ask(self.sftp.open(path(&temp), flags, attrs)).await? {
            Ok(handle) => handle.handle,
            Err(_) => return Err(remote_io("write a file")),
        };
        let mut hasher = blake3::Hasher::new();
        let mut offset = 0u64;
        let mut pending = VecDeque::new();
        let mut buf = vec![0u8; CHUNK];
        let mut reported = *done;
        let mut changed = false;
        loop {
            let n = match (&mut file, &local.source) {
                (Some(file), _) => file
                    .read(&mut buf)
                    .map_err(|_| Error::Io("the project folder could not be read".into()))?,
                (None, Source::Made(bytes)) => {
                    let start = offset as usize;
                    let n = (bytes.len() - start).min(CHUNK);
                    buf[..n].copy_from_slice(&bytes[start..start + n]);
                    n
                }
                (None, _) => unreachable!("a disk file is open"),
            };
            if n == 0 {
                break;
            }
            if offset + n as u64 > MAX_SYNC_FILE_BYTES {
                changed = true;
                break;
            }
            hasher.update(&buf[..n]);
            let write = match self.sftp.write_nowait(handle.as_bytes(), offset, &buf[..n]) {
                Ok(write) => write,
                Err(_) => return Err(network()),
            };
            pending.push_back(write);
            offset += n as u64;
            *done += n as u64;
            if pending.len() >= MAX_WRITES_IN_FLIGHT
                && self
                    .ask(pending.pop_front().expect("not empty"))
                    .await?
                    .is_err()
            {
                return Err(remote_io("write a file"));
            }
            if *done - reported >= PROGRESS_BYTES {
                reported = *done;
                progress(*done);
            }
        }
        while let Some(write) = pending.pop_front() {
            if self.ask(write).await?.is_err() {
                return Err(remote_io("write a file"));
            }
        }
        if let (Some(file), Some(before)) = (&file, &before) {
            let after = fstat(file).map_err(local_io)?;
            changed |= after.st_size != before.st_size
                || mtime_ns(&after) != mtime_ns(before)
                || offset != before.st_size as u64;
        }
        let secs = (local.mtime_ns.max(0) / 1_000_000_000).min(u32::MAX as i64) as u32;
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(mode);
        if local.mtime_ns > 0 {
            attrs.atime = Some(secs);
            attrs.mtime = Some(secs);
        }
        if self
            .ask(self.sftp.fsetstat(handle.clone(), attrs))
            .await?
            .is_err()
            || self.ask(self.sftp.close(handle)).await?.is_err()
        {
            return Err(remote_io("write a file"));
        }
        // The file is whole under its temporary name: only now does it take the real one.
        if self.parent_inside(&local.rel).await? != Some(true) {
            let _ = self.remove(&temp).await?;
            return Err(escapes());
        }
        let renamed = if self.posix_rename {
            self.ask(self.sftp.posix_rename(path(&temp), path(&full)))
                .await?
                .map(|_| ())
        } else {
            match self.lstat(&full).await? {
                Ok(attrs) if !is_dir(&attrs) => {
                    let _ = self.remove(&full).await?;
                }
                _ => {}
            }
            self.ask(self.sftp.rename(path(&temp), path(&full)))
                .await?
                .map(|_| ())
        };
        if renamed.is_err() {
            let _ = self.remove(&temp).await?;
            return Err(Error::with_paths(
                Code::Conflict,
                "a folder on the build machine is where a file is to go",
                vec![local.rel.clone()],
            ));
        }
        let entry = Entry {
            size: offset,
            mtime_ns: if changed { 0 } else { local.mtime_ns },
            blake3: hash_hex(&hasher),
            exec: local.exec,
            link: false,
        };
        Ok(Some((entry, offset)))
    }

    /// The text of the link at `at`; `None` when there is none.
    async fn readlink(&self, at: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(match self.ask(self.sftp.readlink(path(at))).await? {
            Ok(name) => name
                .files
                .into_iter()
                .next()
                .map(|f| f.filename.into_bytes()),
            Err(_) => None,
        })
    }

    /// Makes the link `local` (pointing at project-relative `target`) at `<rel>.senko-tmp`
    /// and renames it over `rel`. SFTP servers read `SYMLINK`'s two paths in opposite orders
    /// (OpenSSH: target first; the draft and `russh-sftp`: link first), so both are absolute
    /// paths inside the mirror (the link's temporary path and the target's path), checked to be
    /// inside it first: either reading makes something inside the mirror. The link is then read
    /// back; when it is not the link wanted, exactly what was made is removed (a link at the
    /// target's path pointing at the temporary path, or whatever is at the temporary path) and
    /// the other order is tried once, the same way. `None` when neither made it (counted in
    /// `skipped`), or the target's folder leads out of the mirror.
    async fn put_link(&self, local: &Local, target: &str) -> Result<Option<Entry>, Error> {
        if self.parent_inside(&local.rel).await? != Some(true) {
            return Err(Error::with_paths(
                Code::Escapes,
                "a folder on the build machine leads out of the mirror",
                vec![local.rel.clone()],
            ));
        }
        if self.parent_inside(target).await? == Some(false) {
            return Ok(None);
        }
        let full = self.full(&local.rel);
        let temp = format!("{full}{TEMP_SUFFIX}");
        let aim = self.full(target);
        match self.remove(&temp).await? {
            Ok(()) | Err(StatusCode::NoSuchFile) => {}
            Err(_) => {
                return Err(Error::with_paths(
                    Code::Conflict,
                    "something on the build machine is in the way of a file",
                    vec![format!("{}{TEMP_SUFFIX}", local.rel)],
                ));
            }
        }
        let mut made = false;
        for (first, second) in [(&temp, &aim), (&aim, &temp)] {
            // The packet's first path, then its second (russh-sftp sends them in this order).
            let _ = self
                .ask(self.sftp.symlink(path(first), path(second)))
                .await?;
            if self.readlink(&temp).await?.as_deref() == Some(aim.as_bytes()) {
                made = true;
                break;
            }
            // Read the other way round: a link at the target's path pointing at the
            // temporary path. Removed only when it is exactly that.
            if let Ok(attrs) = self.lstat(&aim).await?
                && is_link(&attrs)
                && self.readlink(&aim).await?.as_deref() == Some(temp.as_bytes())
            {
                let _ = self.remove(&aim).await?;
            }
            if let Ok(attrs) = self.lstat(&temp).await?
                && !is_dir(&attrs)
            {
                let _ = self.remove(&temp).await?;
            }
        }
        if !made {
            return Ok(None);
        }
        if self.parent_inside(&local.rel).await? != Some(true) {
            let _ = self.remove(&temp).await?;
            return Err(Error::with_paths(
                Code::Escapes,
                "a folder on the build machine leads out of the mirror",
                vec![local.rel.clone()],
            ));
        }
        let renamed = if self.posix_rename {
            self.ask(self.sftp.posix_rename(path(&temp), path(&full)))
                .await?
                .map(|_| ())
        } else {
            match self.lstat(&full).await? {
                Ok(attrs) if !is_dir(&attrs) => {
                    let _ = self.remove(&full).await?;
                }
                _ => {}
            }
            self.ask(self.sftp.rename(path(&temp), path(&full)))
                .await?
                .map(|_| ())
        };
        if renamed.is_err() {
            let _ = self.remove(&temp).await?;
            return Err(Error::with_paths(
                Code::Conflict,
                "a folder on the build machine is where a file is to go",
                vec![local.rel.clone()],
            ));
        }
        Ok(Some(Entry {
            size: 0,
            mtime_ns: 0,
            blake3: link_hash(target),
            exec: false,
            link: true,
        }))
    }

    /// Removes the file at project-relative `rel` if it is in the mirror. `true` when one was
    /// removed. A file whose folder now leads out of the mirror, or that is a folder now, is
    /// left alone (and forgotten).
    async fn delete(&self, rel: &str) -> Result<bool, Error> {
        if self.parent_inside(rel).await? != Some(true) {
            return Ok(false);
        }
        let full = self.full(rel);
        let removed = match self.lstat(&full).await? {
            Ok(attrs) if is_dir(&attrs) => false,
            Ok(_) => match self.remove(&full).await? {
                Ok(()) => true,
                Err(StatusCode::NoSuchFile) => false,
                Err(_) => return Err(remote_io("remove a file")),
            },
            Err(StatusCode::NoSuchFile) => false,
            Err(_) => return Err(remote_io("read a file")),
        };
        let _ = self.remove(&format!("{full}{TEMP_SUFFIX}")).await?;
        Ok(removed)
    }

    /// The folders above `rel` that no device file needs, removed while they are empty.
    async fn prune(&self, rel: &str, needed: &BTreeSet<String>) -> Result<(), Error> {
        let mut at = rel;
        while let Some((up, _)) = at.rsplit_once('/') {
            if needed.contains(up) {
                break;
            }
            let full = self.full(up);
            // Only the mirror's own folder: its real path is exactly this path, so no link sits
            // anywhere on the way (an `lstat` would follow one above the last part).
            match self.realpath(&full).await? {
                Ok(real) if real == full => {}
                _ => break,
            }
            match self.lstat(&full).await? {
                Ok(attrs) if is_dir(&attrs) => {}
                _ => break,
            }
            if self.ask(self.sftp.rmdir(path(&full))).await?.is_err() {
                break;
            }
            at = up;
        }
        Ok(())
    }
}

/// Only one sync at a time for a manifest.
static RUNNING: Mutex<BTreeMap<PathBuf, ()>> = Mutex::new(BTreeMap::new());

struct Running(PathBuf);

impl Running {
    fn take(path: PathBuf) -> Result<Running, Error> {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if running.contains_key(&path) {
            return Err(Error::refused(
                Code::Busy,
                "this project is already being sent to that machine",
            ));
        }
        running.insert(path.clone(), ());
        Ok(Running(path))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// This sync's turn at its manifest, taken before anything reads or writes the manifest: the
/// ids it is named by are checked first, then a second sync of the same project to the same
/// machine is `busy` without touching it.
fn turn(mirror: &Mirror, machine: &Machine, state_dir: &Path) -> Result<Running, Error> {
    machine.check()?;
    mirror.check()?;
    let running = Running::take(manifest_path(state_dir, &machine.id, &mirror.project_id))?;
    crate::hooks::at("sync-turn");
    Ok(running)
}

async fn run(
    mut plan: Plan,
    session: &Session,
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<SyncReport, Error> {
    let channel = session.open_sftp(cancel).await?;
    let sftp = RawSftpSession::new(channel.into_stream());
    sftp.set_timeout(session.stall().as_secs().max(1));
    let version = within(
        async { sftp.init().await.map_err(|_| network()) },
        session.stall(),
        cancel,
    )
    .await?;
    let mut remote = Remote {
        posix_rename: version
            .extensions
            .get(russh_sftp::extensions::POSIX_RENAME)
            .is_some_and(|v| v == "1"),
        sftp,
        cancel,
        stall: session.stall(),
        real: String::new(),
    };
    let result = run_on(&mut remote, &mut plan, progress).await;
    let _ = remote.sftp.close_session();
    let saved = plan.manifest.save();
    let report = result?;
    saved?;
    Ok(report)
}

async fn run_on(
    remote: &mut Remote<'_>,
    plan: &mut Plan,
    progress: &dyn Fn(Progress),
) -> Result<SyncReport, Error> {
    let new = remote.place(&plan.place, &plan.marker).await?;
    let mut report = SyncReport {
        sent: 0,
        deleted: 0,
        bytes: 0,
        skipped: plan.skipped,
        mirror: remote.real.clone(),
    };
    let mut done = 0u64;
    let total = plan.total + if new { plan.marker.len() as u64 } else { 0 };
    let tell = |done: u64| {
        progress(Progress {
            phase: "syncing".into(),
            done,
            total,
        })
    };
    tell(0);
    if new {
        // The marker first: a mirror cut off after this is still recognised as this one.
        let marker = made(MIRROR_MARKER, plan.marker.clone());
        if let Some((_, bytes)) = remote.put(&plan.root, &marker, &mut done, &tell).await? {
            report.sent += 1;
            report.bytes += bytes;
        }
        tell(done);
    }
    for rel in std::mem::take(&mut plan.removes) {
        if !usable(&rel) {
            return Err(Error::Invalid("the sync manifest is damaged".into()));
        }
        if remote.delete(&rel).await? {
            report.deleted += 1;
        }
        plan.manifest.remove(&rel)?;
        remote.prune(&rel, &plan.folders).await?;
    }
    let mut verified = HashSet::new();
    for local in std::mem::take(&mut plan.sends) {
        if let Some((folder, _)) = local.rel.rsplit_once('/') {
            remote.folder(folder, &mut verified).await?;
        }
        if let Source::Link(target) = &local.source {
            match remote.put_link(&local, target).await? {
                Some(entry) => {
                    plan.manifest.put(&local.rel, entry)?;
                    report.sent += 1;
                }
                None => report.skipped += 1,
            }
        } else if let Some((entry, bytes)) =
            remote.put(&plan.root, &local, &mut done, &tell).await?
        {
            plan.manifest.put(&local.rel, entry)?;
            report.sent += 1;
            report.bytes += bytes;
        }
        tell(done);
    }
    Ok(report)
}

/// Sends the project at `root` to its mirror on `machine` over `session` (connected and
/// authenticated), and records what the machine confirmed in the manifest under `state_dir`.
/// Failures: `badRequest`/`badRemote` (the inputs), `invalid` (a damaged manifest), `notMirror`,
/// `conflict` and `escapes` (with `detail.paths`), `busy` (this project is already syncing to
/// that machine), `limit`, `network`, `cancelled`, `io`.
pub async fn sync(
    root: &Path,
    mirror: &Mirror,
    machine: &Machine,
    session: &Session,
    state_dir: &Path,
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<SyncReport, Error> {
    let _running = turn(mirror, machine, state_dir)?;
    let plan = plan(root, mirror, machine, state_dir, cancel)?;
    run(plan, session, progress, cancel).await
}

/// The real paths of `paths` on the machine (links followed, as the SFTP server's `realpath`
/// gives them), over one SFTP channel of `session`; `None` for a path it cannot resolve (one
/// that does not exist). Read-only: nothing is written, no command or shell runs. Language
/// servers check their program and `PATH` with it (`lsp::remote`).
pub(crate) async fn real_paths(
    session: &Session,
    paths: &[String],
    cancel: &CancelToken,
) -> Result<Vec<Option<String>>, Error> {
    let channel = session.open_sftp(cancel).await?;
    let sftp = RawSftpSession::new(channel.into_stream());
    sftp.set_timeout(session.stall().as_secs().max(1));
    within(
        async { sftp.init().await.map_err(|_| network()) },
        session.stall(),
        cancel,
    )
    .await?;
    let remote = Remote {
        posix_rename: false,
        sftp,
        cancel,
        stall: session.stall(),
        real: String::new(),
    };
    let mut real = Vec::with_capacity(paths.len());
    for at in paths {
        real.push(remote.realpath(at).await?.ok());
    }
    let _ = remote.sftp.close_session();
    Ok(real)
}

/// A sync decided and holding its manifest's turn (`busy` for a second one), not yet connected:
/// `prepare` checks the inputs, the manifest and the device folder without touching the
/// network, `send` then sends it over a session (a run syncs this way first, on its own
/// connection).
pub(crate) struct Prepared {
    plan: Plan,
    _running: Running,
}

pub(crate) fn prepare(
    root: &Path,
    mirror: &Mirror,
    machine: &Machine,
    state_dir: &Path,
    cancel: &CancelToken,
) -> Result<Prepared, Error> {
    let running = turn(mirror, machine, state_dir)?;
    let plan = plan(root, mirror, machine, state_dir, cancel)?;
    Ok(Prepared {
        plan,
        _running: running,
    })
}

pub(crate) async fn send(
    prepared: Prepared,
    session: &Session,
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<SyncReport, Error> {
    let Prepared { plan, _running } = prepared;
    run(plan, session, progress, cancel).await
}

/// `sync`, blocking, with its own connection: the inputs and the manifest are checked and the
/// project read first (nothing connects for a refusal), then the host key is checked against
/// the pins in `state_dir` and the seed is asked of `creds`, then the sync runs. Makes its own
/// runtime and ends it before returning.
pub fn sync_machine(
    root: &Path,
    mirror: &Mirror,
    machine: &Machine,
    creds: &dyn Credentials,
    state_dir: &Path,
    progress: &dyn Fn(Progress),
    cancel: &CancelToken,
) -> Result<SyncReport, Error> {
    let _running = turn(mirror, machine, state_dir)?;
    let plan = plan(root, mirror, machine, state_dir, cancel)?;
    let hosts = KnownHosts::open(state_dir)?;
    let runtime = client::runtime()?;
    let result = runtime.block_on(async {
        let session = client::connect(machine, creds, &hosts, cancel).await?;
        let result = run(plan, &session, progress, cancel).await;
        session.close().await;
        result
    });
    // A name lookup still blocked in the system resolver is left to finish on its own.
    runtime.shutdown_background();
    result
}
