//! Writes, creates and renames in the project reached by folder handles (fix round 1 of Tasks
//! 7a/8a/9a, I2 and the buffer-save escalation).
//!
//! A process in the project (a test, a build script, a language server's helper) can swap any
//! folder for a link at any moment. Checking a path and then writing to it by name lets such a
//! swap send the write elsewhere: into `.git/hooks`, `.git/config`, or out of the project. So
//! every engine write, create and rename of a project file goes through here, at the moment of
//! the write:
//!
//! - the project-relative path must be one a tool may touch (`git::worktree::safe_path`: no
//!   `.git` part in any case, Unicode or NTFS form a volume would open as `.git`, no `.`, `..`
//!   or empty part) — else `badPath` with the path;
//! - its folders are opened one by one from the project root with `O_DIRECTORY | O_NOFOLLOW`
//!   (as `git::worktree` does): a link on the way is `linkInPath` with the path, and nothing is
//!   written;
//! - the last name is acted on relative to its folder's handle (`openat`, `renameat`) and never
//!   followed: a file that became a link is `linkInPath` too.

use crate::buffer::{SAVE_TEMP, Stamp};
use crate::git::worktree::safe_path;
use crate::workspace::{Code, Error};
use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, Stat, fchmod, fstat, mkdirat, openat,
    readlinkat, renameat, renameat_with, statat, symlinkat, unlinkat,
};
use rustix::io::Errno;
use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn io(e: Errno) -> Error {
    Error::Io(e.to_string())
}

/// `linkInPath`: a folder on the way (or the file itself) is a link now; nothing was written.
pub(crate) fn link_in_path(rel: &str) -> Error {
    Error::with_paths(
        Code::LinkInPath,
        "a folder on the way to the file is a link now; nothing was written",
        vec![rel.to_string()],
    )
}

fn protected(rel: &str) -> Error {
    Error::with_paths(
        Code::BadPath,
        "Senko never writes inside .git or to a name like it",
        vec![rel.to_string()],
    )
}

/// The place of a project file: its folder, opened by handle from the root without following
/// a link, and its last name.
pub(crate) struct Entry {
    dir: OwnedFd,
    name: String,
    rel: String,
}

/// What is at an entry now (the last name not followed).
pub(crate) enum Now {
    Missing,
    File(Stat),
    Link,
    Folder,
    Other,
}

/// Opens the folders of `rel` from the canonical `root`. `badPath` for a protected or malformed
/// path or a missing folder, `linkInPath` for a link on the way.
pub(crate) fn entry(root: &Path, rel: &str) -> Result<Entry, Error> {
    if !safe_path(rel) {
        return Err(protected(rel));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    let (name, dirs) = parts.split_last().expect("safe paths are not empty");
    let mut dir = openat(
        rustix::fs::CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io)?;
    for part in dirs {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match openat(&dir, *part, flags, Mode::empty()) {
            Ok(next) => dir = next,
            Err(Errno::NOENT) => {
                return Err(Error::with_paths(
                    Code::BadPath,
                    "a folder on the way is not there",
                    vec![rel.to_string()],
                ));
            }
            Err(e) => {
                return Err(match statat(&dir, *part, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(s) if FileType::from_raw_mode(s.st_mode as _) == FileType::Symlink => {
                        link_in_path(rel)
                    }
                    Ok(_) => Error::with_paths(
                        Code::BadPath,
                        "a file is where a folder should be",
                        vec![rel.to_string()],
                    ),
                    Err(_) => io(e),
                });
            }
        }
    }
    Ok(Entry {
        dir,
        name: name.to_string(),
        rel: rel.to_string(),
    })
}

/// `entry` for many files in a row (a search): the folder handle of the last file's folder is
/// kept in `last` and used again for the next file in the same folder (it was reached without
/// following a link, and stays that folder whatever is done to its path), so a folder of
/// thousands of files is walked once.
pub(crate) fn entry_reusing(
    root: &Path,
    rel: &str,
    last: &mut Option<(String, OwnedFd)>,
) -> Result<Entry, Error> {
    let folder = rel.rsplit_once('/').map_or("", |(f, _)| f);
    if let Some((at, dir)) = last.as_ref()
        && at == folder
        && safe_path(rel)
    {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        return Ok(Entry {
            dir: rustix::io::dup(dir).map_err(io)?,
            name: name.to_string(),
            rel: rel.to_string(),
        });
    }
    let entry = entry(root, rel)?;
    *last = Some((folder.to_string(), rustix::io::dup(&entry.dir).map_err(io)?));
    Ok(entry)
}

fn stamp_of_stat(s: &Stat) -> Stamp {
    let mtime = (s.st_mtime >= 0).then(|| {
        SystemTime::UNIX_EPOCH
            + Duration::from_secs(s.st_mtime as u64)
            + Duration::from_nanos(s.st_mtime_nsec as _)
    });
    Stamp::new(mtime, s.st_size as u64)
}

impl Entry {
    pub(crate) fn now(&self) -> Result<Now, Error> {
        match statat(&self.dir, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => Ok(match FileType::from_raw_mode(s.st_mode as _) {
                FileType::RegularFile => Now::File(s),
                FileType::Symlink => Now::Link,
                FileType::Directory => Now::Folder,
                _ => Now::Other,
            }),
            Err(Errno::NOENT) => Ok(Now::Missing),
            Err(e) => Err(io(e)),
        }
    }

    /// The file's stamp now; `None` when it is missing; `linkInPath` when it is a link.
    pub(crate) fn stamp(&self) -> Result<Option<Stamp>, Error> {
        match self.now()? {
            Now::File(s) => Ok(Some(stamp_of_stat(&s))),
            Now::Missing => Ok(None),
            Now::Link => Err(link_in_path(&self.rel)),
            _ => Err(Error::with_paths(
                Code::NotFile,
                "not a regular file",
                vec![self.rel.clone()],
            )),
        }
    }

    /// The regular file at the name, opened without following a link.
    pub(crate) fn open(&self) -> Result<File, Error> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = openat(&self.dir, self.name.as_str(), flags, Mode::empty()).map_err(|e| {
            if e == Errno::LOOP {
                link_in_path(&self.rel)
            } else {
                io(e)
            }
        })?;
        let file = File::from(fd);
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err(Error::with_paths(
                Code::NotFile,
                "not a regular file",
                vec![self.rel.clone()],
            ));
        }
        Ok(file)
    }

    /// The file's bytes, read without following a link.
    pub(crate) fn read(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut self.open()?, &mut out)
            .map_err(|e| Error::Io(e.to_string()))?;
        Ok(out)
    }

    /// Writes `bytes` as the file: a temporary file in the same folder (by handle), then
    /// renamed over the name. An existing file keeps its permissions; a link at the name is
    /// `linkInPath` (nothing written). The file's stamp afterwards.
    pub(crate) fn write_atomic(&self, bytes: &[u8]) -> Result<Option<Stamp>, Error> {
        let mode = match self.now()? {
            Now::File(s) => Mode::from_raw_mode(s.st_mode & 0o7777),
            Now::Missing => Mode::from_raw_mode(0o644),
            Now::Link => return Err(link_in_path(&self.rel)),
            _ => {
                return Err(Error::with_paths(
                    Code::NotFile,
                    "not a regular file",
                    vec![self.rel.clone()],
                ));
            }
        };
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = format!(".{}{SAVE_TEMP}{}-{n}", self.name, std::process::id());
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = openat(&self.dir, temp.as_str(), flags, mode).map_err(io)?;
        let _ = fchmod(&fd, mode);
        let mut file = File::from(fd);
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        crate::hooks::at("save-temp");
        let renamed = written
            .map_err(|e| Error::Io(e.to_string()))
            .and_then(|()| {
                renameat(&self.dir, temp.as_str(), &self.dir, self.name.as_str()).map_err(io)
            });
        if let Err(e) = renamed {
            let _ = unlinkat(&self.dir, temp.as_str(), AtFlags::empty());
            return Err(e);
        }
        self.stamp()
    }

    /// Makes the file with `bytes`; `exists` when anything is at the name (never followed).
    pub(crate) fn create_file(&self, bytes: &[u8]) -> Result<(), Error> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = openat(
            &self.dir,
            self.name.as_str(),
            flags,
            Mode::from_raw_mode(0o644),
        )
        .map_err(|e| match e {
            Errno::EXIST => {
                Error::with_paths(Code::Exists, "already exists", vec![self.rel.clone()])
            }
            e => io(e),
        })?;
        let mut file = File::from(fd);
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| Error::Io(e.to_string()))
    }

    pub(crate) fn create_folder(&self) -> Result<(), Error> {
        mkdirat(&self.dir, self.name.as_str(), Mode::from_raw_mode(0o755)).map_err(|e| match e {
            Errno::EXIST => {
                Error::with_paths(Code::Exists, "already exists", vec![self.rel.clone()])
            }
            e => io(e),
        })
    }

    /// Removes the file at the name (a link is removed as a link).
    pub(crate) fn remove_file(&self) -> Result<(), Error> {
        unlinkat(&self.dir, self.name.as_str(), AtFlags::empty()).map_err(io)
    }

    /// Renames this entry to `to`, never over anything (`exists`), except the same entry under
    /// another case on a case-insensitive volume: the same folder, the same name but for
    /// case, the same file. A second hard link to the file is something else (`exists`;
    /// renaming one link onto another is a no-op that would look like success, review N2).
    pub(crate) fn rename_to(&self, to: &Entry) -> Result<(), Error> {
        let same_folder = match (fstat(&self.dir), fstat(&to.dir)) {
            (Ok(a), Ok(b)) => a.st_dev == b.st_dev && a.st_ino == b.st_ino,
            _ => false,
        };
        let same_name = self.name.to_lowercase() == to.name.to_lowercase();
        let same = match (
            statat(&self.dir, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW),
            statat(&to.dir, to.name.as_str(), AtFlags::SYMLINK_NOFOLLOW),
        ) {
            (Ok(a), Ok(b)) => {
                if a.st_dev != b.st_dev || a.st_ino != b.st_ino || !same_folder || !same_name {
                    return Err(Error::with_paths(
                        Code::Exists,
                        "already exists",
                        vec![to.rel.clone()],
                    ));
                }
                true
            }
            (Err(e), _) => return Err(io(e)),
            _ => false,
        };
        let plain = || renameat(&self.dir, self.name.as_str(), &to.dir, to.name.as_str());
        let done = if same {
            plain()
        } else {
            match renameat_with(
                &self.dir,
                self.name.as_str(),
                &to.dir,
                to.name.as_str(),
                RenameFlags::NOREPLACE,
            ) {
                // An old kernel without the flag: the check above stands.
                Err(Errno::NOSYS | Errno::INVAL) => plain(),
                other => other,
            }
        };
        done.map_err(|e| match e {
            Errno::EXIST => Error::with_paths(Code::Exists, "already exists", vec![to.rel.clone()]),
            e => io(e),
        })
    }
}

impl Entry {
    /// Moves this entry (a file, link or folder) out of the project to `dest` (a free path in
    /// the trash, a folder the host owns). `rename` first (by this entry's folder handle); when
    /// the two are on different file systems (or `try_rename` is false, for tests), a copy made
    /// by folder handles that never follows a link (a link is copied as a link) and refuses to
    /// enter a `.git` in the tree, then a removal by folder handles that never follows a link.
    /// A failed copy removes what it wrote, so the source is never lost.
    pub(crate) fn move_out(&self, dest: &Path, try_rename: bool) -> Result<(), Error> {
        let (Some(parent), Some(dname)) = (dest.parent(), dest.file_name()) else {
            return Err(Error::refused(Code::BadPath, "no trash folder"));
        };
        let dname = dname.to_string_lossy().into_owned();
        let bin = openat(
            rustix::fs::CWD,
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io)?;
        let exists = || {
            Error::with_paths(
                Code::Exists,
                "something of that name is already in the trash",
                vec![self.rel.clone()],
            )
        };
        if try_rename {
            // Never over an earlier trash entry (review N7).
            match renameat_with(
                &self.dir,
                self.name.as_str(),
                &bin,
                dname.as_str(),
                RenameFlags::NOREPLACE,
            ) {
                Err(Errno::XDEV) => {}
                Err(Errno::EXIST) => return Err(exists()),
                Err(Errno::NOSYS | Errno::INVAL) => {
                    if statat(&bin, dname.as_str(), AtFlags::SYMLINK_NOFOLLOW).is_ok() {
                        return Err(exists());
                    }
                    match renameat(&self.dir, self.name.as_str(), &bin, dname.as_str()) {
                        Err(Errno::XDEV) => {}
                        other => return other.map_err(io),
                    }
                }
                other => return other.map_err(io),
            }
        }
        match copy_at(&self.dir, &self.name, &bin, &dname, &self.rel, 0) {
            // Something of that name was there first: it is not ours to remove.
            Err(e) if e.code() == Code::Exists => return Err(exists()),
            Err(e) => {
                let _ = remove_at(&bin, &dname, 0);
                return Err(e);
            }
            Ok(()) => {}
        }
        remove_at(&self.dir, &self.name, 0)
    }
}

/// Copies `name` in folder `src` to `dname` in folder `dst`, by handles, never following a
/// link; a `.git` (any spelling) inside the tree is refused (`badPath`).
fn copy_at(
    src: &OwnedFd,
    name: &str,
    dst: &OwnedFd,
    dname: &str,
    rel: &str,
    depth: usize,
) -> Result<(), Error> {
    if depth > crate::project::MAX_TREE_DEPTH {
        return Err(too_deep(rel));
    }
    let made = |e: Errno| match e {
        Errno::EXIST => Error::with_paths(Code::Exists, "already exists", vec![rel.to_string()]),
        e => io(e),
    };
    let stat = statat(src, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io)?;
    match FileType::from_raw_mode(stat.st_mode as _) {
        FileType::Symlink => {
            let target = readlinkat(src, name, Vec::new()).map_err(io)?;
            symlinkat(target.as_c_str(), dst, dname).map_err(made)
        }
        FileType::Directory => {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let from = openat(src, name, flags, Mode::empty()).map_err(|e| match e {
                Errno::LOOP | Errno::NOTDIR => link_in_path(rel),
                e => io(e),
            })?;
            mkdirat(dst, dname, Mode::from_raw_mode(0o755)).map_err(made)?;
            let to = openat(dst, dname, flags, Mode::empty()).map_err(io)?;
            for child in children(&from)? {
                let child_rel = format!("{rel}/{child}");
                if !safe_path(&child) {
                    return Err(protected(&child_rel));
                }
                copy_at(&from, &child, &to, &child, &child_rel, depth + 1)?;
            }
            Ok(())
        }
        FileType::RegularFile => {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            let from = openat(src, name, flags, Mode::empty()).map_err(|e| match e {
                Errno::LOOP => link_in_path(rel),
                e => io(e),
            })?;
            let mode = Mode::from_raw_mode(stat.st_mode & 0o7777);
            let wflags =
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let to = openat(dst, dname, wflags, mode).map_err(made)?;
            let (mut from, mut to) = (File::from(from), File::from(to));
            std::io::copy(&mut from, &mut to)
                .and_then(|_| to.sync_all())
                .map(drop)
                .map_err(|e| Error::Io(e.to_string()))
        }
        _ => Err(Error::with_paths(
            Code::NotFile,
            "not a file, folder or link",
            vec![rel.to_string()],
        )),
    }
}

/// The names in an open folder (not `.` or `..`).
fn children(dir: &OwnedFd) -> Result<Vec<String>, Error> {
    let mut out = Vec::new();
    for entry in Dir::read_from(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name != "." && name != ".." {
            out.push(name);
        }
    }
    Ok(out)
}

/// Removes `name` in folder `dir` (a file, link or folder tree) by handles, never following a
/// link: a folder swapped for a link meanwhile is removed as the link.
fn too_deep(rel: &str) -> Error {
    Error::with_paths(
        Code::Limit,
        "the folder is nested too deep to move to the trash across file systems",
        vec![rel.to_string()],
    )
}

fn remove_at(dir: &OwnedFd, name: &str, depth: usize) -> Result<(), Error> {
    if depth > crate::project::MAX_TREE_DEPTH {
        return Err(too_deep(name));
    }
    let stat = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(()),
        Err(e) => return Err(io(e)),
    };
    if FileType::from_raw_mode(stat.st_mode as _) == FileType::Directory {
        crate::hooks::at("trash-remove");
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match openat(dir, name, flags, Mode::empty()) {
            Ok(sub) => {
                for child in children(&sub)? {
                    remove_at(&sub, &child, depth + 1)?;
                }
                return unlinkat(dir, name, AtFlags::REMOVEDIR).map_err(io);
            }
            Err(Errno::LOOP | Errno::NOTDIR) => {}
            Err(e) => return Err(io(e)),
        }
    }
    unlinkat(dir, name, AtFlags::empty()).map_err(io)
}

/// The folder `rel` (`""`: the root), opened by handles from the canonical `root` without
/// following a link (`linkInPath`), outside `.git` (`badPath`); `Ok(None)` when it is not
/// there or not a folder.
pub(crate) fn folder(root: &Path, rel: &str) -> Result<Option<OwnedFd>, Error> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut dir = openat(rustix::fs::CWD, root, flags, Mode::empty()).map_err(io)?;
    if rel.is_empty() {
        return Ok(Some(dir));
    }
    if !safe_path(rel) {
        return Err(protected(rel));
    }
    for part in rel.split('/') {
        match openat(&dir, part, flags | OFlags::NOFOLLOW, Mode::empty()) {
            Ok(next) => dir = next,
            Err(Errno::NOENT | Errno::NOTDIR) => return Ok(None),
            Err(e) => {
                return match statat(&dir, part, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(s) if FileType::from_raw_mode(s.st_mode as _) == FileType::Symlink => {
                        Err(link_in_path(rel))
                    }
                    Ok(_) => Ok(None),
                    Err(_) => Err(io(e)),
                };
            }
        }
    }
    Ok(Some(dir))
}

/// One entry of a folder read by handle: its name and its own stat (a link is a link).
pub(crate) struct Listed {
    pub name: String,
    pub stat: Stat,
}

impl Listed {
    pub(crate) fn is_dir(&self) -> bool {
        FileType::from_raw_mode(self.stat.st_mode as _) == FileType::Directory
    }

    pub(crate) fn is_file(&self) -> bool {
        FileType::from_raw_mode(self.stat.st_mode as _) == FileType::RegularFile
    }

    pub(crate) fn modified(&self) -> Option<SystemTime> {
        stamp_of_stat(&self.stat).modified()
    }
}

/// The entries of an open folder with their stats (never following a link); an entry gone
/// meanwhile is left out.
pub(crate) fn listing(dir: &OwnedFd) -> Result<Vec<Listed>, Error> {
    let mut out = Vec::new();
    for name in children(dir)? {
        match statat(dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => out.push(Listed { name, stat }),
            Err(Errno::NOENT) => {}
            Err(e) => return Err(io(e)),
        }
    }
    Ok(out)
}

/// Removes the regular file `name` in the open folder `dir` (never a link's target).
pub(crate) fn remove_in(dir: &OwnedFd, name: &str) -> Result<(), Error> {
    unlinkat(dir, name, AtFlags::empty()).map_err(io)
}
