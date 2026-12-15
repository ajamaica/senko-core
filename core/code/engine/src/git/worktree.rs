//! Reading and writing the working folder without following links on the way.
//!
//! The agent's shell can swap any folder of the project for a link at any moment, also while
//! a git call runs, so checking a path first and then opening it by name is not enough. Every
//! read and write here walks from the project root one folder at a time with `openat`
//! (`O_NOFOLLOW | O_DIRECTORY`) and acts on the last name relative to its folder's descriptor
//! (`openat`, `renameat`, `unlinkat`, `symlinkat`, `readlinkat`). A link on the way is
//! `unsafeRepo` with its path; a file is never read from or written to outside the root.
//! The last name itself is never followed either: a link there is read or replaced as a link.
//!
//! Every path is also checked here the way git checks a tree's paths before it writes them
//! (`safe_path`): no `.git` part in any spelling a host volume could open as `.git`, no `..`,
//! `.` or empty part, no backslash or NUL. Callers check whole trees first (nothing is written
//! then); this is the second guard, for every caller.

use crate::workspace::{Code, Error};
use rustix::{
    fs::{
        AtFlags, FileType, Mode, OFlags, Stat, fstat, mkdirat, openat, readlinkat, renameat,
        statat, symlinkat, unlinkat,
    },
    io::Errno,
};
use std::{
    fs::File,
    io::Write,
    os::fd::OwnedFd,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// What is at a path of the working folder.
pub(crate) enum Found {
    Missing,
    /// A regular file, opened (never through a link), and its stat.
    File(File, Stat),
    /// A link, with its target as stored.
    Link(Vec<u8>, Stat),
    Folder,
    /// Something that is not a file, link or folder (a pipe, a device).
    Other,
}

pub(crate) struct Worktree {
    root: OwnedFd,
}

fn io(e: Errno) -> Error {
    Error::Io(format!("git: {e}"))
}

fn link_on_the_way(at: &str) -> Error {
    Error::with_paths(
        Code::UnsafeRepo,
        "unsafe repository: a folder on the way is a link",
        vec![at.to_string()],
    )
}

fn not_a_folder(at: &str) -> Error {
    Error::with_paths(
        Code::Conflict,
        "a file is where a folder should be",
        vec![at.to_string()],
    )
}

/// The parts of a project-relative path, refused (`unsafeRepo`, with the path) unless
/// `safe_path` allows it.
fn parts(rel: &str) -> Result<Vec<&str>, Error> {
    if !safe_path(rel) {
        return Err(unsafe_path(vec![rel.to_string()]));
    }
    Ok(rel.split('/').collect())
}

/// `unsafeRepo` for paths no git would write.
pub(crate) fn unsafe_path(paths: Vec<String>) -> Error {
    Error::with_paths(
        Code::UnsafeRepo,
        "unsafe repository: a path git never writes (.git, .., or a name like them)",
        paths,
    )
}

/// HFS+ drops these when it compares names (git's `is_hfs_dot_git` list).
fn hfs_ignorable(c: char) -> bool {
    matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')
}

/// Whether a project-relative path is one git writes in a working folder (`verify_path`
/// with `core.protectHFS` and `core.protectNTFS`, on every system): at most 4096 bytes, no
/// empty, `.` or `..` part, no NUL or backslash, and no part that is `.git` once case is
/// folded (also the Kelvin sign, long s and Latin ligatures), HFS's ignorable characters and
/// combining marks are dropped, and NTFS's trailing dots and spaces and `:stream` suffix are
/// cut, nor its short name `git~1`. A part of only dots and spaces is refused too.
pub(crate) fn safe_path(rel: &str) -> bool {
    !rel.is_empty() && rel.len() <= 4096 && rel.split('/').all(safe_part)
}

fn safe_part(part: &str) -> bool {
    if part.is_empty() || part == "." || part == ".." || part.contains(['\0', '\\']) {
        return false;
    }
    let mut folded = String::with_capacity(part.len());
    for c in part.chars() {
        match c {
            c if hfs_ignorable(c) || ('\u{300}'..='\u{36f}').contains(&c) => {}
            '\u{17f}' => folded.push('s'),
            '\u{fb00}' => folded.push_str("ff"),
            '\u{fb01}' => folded.push_str("fi"),
            '\u{fb02}' => folded.push_str("fl"),
            '\u{fb03}' => folded.push_str("ffi"),
            '\u{fb04}' => folded.push_str("ffl"),
            '\u{fb05}' | '\u{fb06}' => folded.push_str("st"),
            c => folded.extend(c.to_lowercase()),
        }
    }
    let ntfs = folded
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches(['.', ' ']);
    !(ntfs.is_empty() || folded == ".git" || ntfs == ".git" || ntfs == "git~1")
}

pub(crate) fn is_link(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode as _) == FileType::Symlink
}

pub(crate) fn is_executable(stat: &Stat) -> bool {
    // `as _`: the field is 16 bits on Apple platforms and already 32 elsewhere.
    let mode: u32 = stat.st_mode as _;
    mode & 0o111 != 0
}

static TEMP: AtomicU64 = AtomicU64::new(0);

impl Worktree {
    /// `root` is the project's canonical root.
    pub(crate) fn open(root: &Path) -> Result<Self, Error> {
        let root = openat(
            rustix::fs::CWD,
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io)?;
        Ok(Self { root })
    }

    /// The folders on the way to `rel`'s last name, opened one by one from the root (the root
    /// first), and that name. `None` when one is missing and `create` is false.
    fn folders<'a>(
        &self,
        rel: &'a str,
        create: bool,
    ) -> Result<Option<(Vec<OwnedFd>, &'a str)>, Error> {
        let parts = parts(rel)?;
        let (name, dirs) = parts.split_last().expect("parts is never empty");
        let mut chain = vec![rustix::io::dup(&self.root).map_err(io)?];
        let mut at = String::new();
        for dir in dirs {
            if !at.is_empty() {
                at.push('/');
            }
            at.push_str(dir);
            let parent = chain.last().expect("the root is first");
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let opened = match openat(parent, *dir, flags, Mode::empty()) {
                Err(Errno::NOENT) if create => {
                    match mkdirat(parent, *dir, Mode::from_raw_mode(0o755)) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(e) => return Err(io(e)),
                    }
                    openat(parent, *dir, flags, Mode::empty())
                }
                other => other,
            };
            match opened {
                Ok(fd) => chain.push(fd),
                Err(Errno::NOENT) => return Ok(None),
                Err(e) => {
                    // Not a folder: a link (never followed), or a file in the way.
                    return Err(match statat(parent, *dir, AtFlags::SYMLINK_NOFOLLOW) {
                        Ok(stat) if is_link(&stat) => link_on_the_way(&at),
                        Ok(_) if matches!(e, Errno::NOTDIR | Errno::LOOP) => not_a_folder(&at),
                        _ => io(e),
                    });
                }
            }
        }
        Ok(Some((chain, name)))
    }

    /// Whether `rel` names something in the working folder now, reached from the root one
    /// folder at a time without following a link on the way (a link there is `unsafeRepo`;
    /// the last name may be a link). Any name is accepted, as it is only looked at: a `.`,
    /// `..` or empty part, or a file where a folder should be, is simply not there.
    pub(crate) fn present_now(&self, rel: &str) -> Result<bool, Error> {
        let rel = rel.strip_suffix('/').unwrap_or(rel);
        let parts: Vec<&str> = rel.split('/').collect();
        if parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
        {
            return Ok(false);
        }
        let (name, dirs) = parts.split_last().expect("split never yields nothing");
        let mut dir = rustix::io::dup(&self.root).map_err(io)?;
        let mut at = String::new();
        for part in dirs {
            if !at.is_empty() {
                at.push('/');
            }
            at.push_str(part);
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            match openat(&dir, *part, flags, Mode::empty()) {
                Ok(next) => dir = next,
                Err(Errno::NOENT) => return Ok(false),
                Err(e) => {
                    return match statat(&dir, *part, AtFlags::SYMLINK_NOFOLLOW) {
                        Ok(stat) if is_link(&stat) => Err(link_on_the_way(&at)),
                        Ok(_) if matches!(e, Errno::NOTDIR | Errno::LOOP) => Ok(false),
                        Err(Errno::NOENT) => Ok(false),
                        _ => Err(io(e)),
                    };
                }
            }
        }
        match statat(&dir, *name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT | Errno::NOTDIR) => Ok(false),
            Err(e) => Err(io(e)),
        }
    }

    /// What is at `rel`, opened without following any link.
    pub(crate) fn read(&self, rel: &str) -> Result<Found, Error> {
        crate::hooks::at("git-read");
        self.read_now(rel)
    }

    /// `read` without the test hook (planning reads many paths).
    pub(crate) fn read_now(&self, rel: &str) -> Result<Found, Error> {
        let Some((chain, name)) = self.folders(rel, false)? else {
            return Ok(Found::Missing);
        };
        let dir = chain.last().expect("the root is first");
        let stat = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(Errno::NOENT) => return Ok(Found::Missing),
            Err(e) => return Err(io(e)),
        };
        match FileType::from_raw_mode(stat.st_mode as _) {
            FileType::Symlink => {
                let target = readlinkat(dir, name, Vec::new()).map_err(io)?;
                Ok(Found::Link(target.into_bytes(), stat))
            }
            FileType::RegularFile => {
                let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
                let fd = match openat(dir, name, flags, Mode::empty()) {
                    Ok(fd) => fd,
                    // Swapped for a link meanwhile, or gone.
                    Err(Errno::LOOP) => return Err(link_on_the_way(rel)),
                    Err(Errno::NOENT) => return Ok(Found::Missing),
                    Err(e) => return Err(io(e)),
                };
                let opened = fstat(&fd).map_err(io)?;
                if FileType::from_raw_mode(opened.st_mode as _) != FileType::RegularFile
                    || opened.st_ino != stat.st_ino
                    || opened.st_dev != stat.st_dev
                {
                    return Ok(Found::Other);
                }
                Ok(Found::File(File::from(fd), opened))
            }
            FileType::Directory => Ok(Found::Folder),
            _ => Ok(Found::Other),
        }
    }

    /// Writes `bytes` at `rel` as a new file (made next to it, then renamed over whatever is
    /// there, a link included), making missing folders. Its stat, for the index.
    pub(crate) fn write_file(
        &self,
        rel: &str,
        bytes: &[u8],
        executable: bool,
    ) -> Result<Stat, Error> {
        let (chain, name) = self.folders(rel, true)?.expect("folders are made");
        let dir = chain.last().expect("the root is first");
        let temp = format!(
            ".senko-git-{}-{}",
            std::process::id(),
            TEMP.fetch_add(1, Ordering::Relaxed)
        );
        let mode = Mode::from_raw_mode(if executable { 0o755 } else { 0o644 });
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = openat(dir, temp.as_str(), flags, mode).map_err(io)?;
        let mut file = File::from(fd);
        let written = file.write_all(bytes).and_then(|()| file.flush());
        drop(file);
        if let Err(e) = written {
            let _ = unlinkat(dir, temp.as_str(), AtFlags::empty());
            return Err(Error::Io(format!("git: {e}")));
        }
        self.clear_folder(dir, name)?;
        if let Err(e) = renameat(dir, temp.as_str(), dir, name) {
            let _ = unlinkat(dir, temp.as_str(), AtFlags::empty());
            return Err(io(e));
        }
        statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io)
    }

    /// Makes a link at `rel` pointing at `target` (replacing a file or link there).
    pub(crate) fn write_link(&self, rel: &str, target: &[u8]) -> Result<Stat, Error> {
        let (chain, name) = self.folders(rel, true)?.expect("folders are made");
        let dir = chain.last().expect("the root is first");
        self.clear_folder(dir, name)?;
        match unlinkat(dir, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => return Err(io(e)),
        }
        use std::os::unix::ffi::OsStrExt;
        symlinkat(std::ffi::OsStr::from_bytes(target), dir, name).map_err(io)?;
        statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io)
    }

    /// Every file, link or other entry below the folder at `rel` (folders themselves not
    /// listed), never following a link. A link on the way is `unsafeRepo`.
    pub(crate) fn list(&self, rel: &str) -> Result<Vec<String>, Error> {
        let Some((chain, name)) = self.folders(rel, false)? else {
            return Ok(Vec::new());
        };
        let parent = chain.last().expect("the root is first");
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let dir = match openat(parent, name, flags, Mode::empty()) {
            Ok(dir) => dir,
            Err(Errno::NOENT) => return Ok(Vec::new()),
            Err(_) => return Err(link_on_the_way(rel)),
        };
        let mut out = Vec::new();
        self.list_into(dir, rel, 0, &mut out)?;
        Ok(out)
    }

    fn list_into(
        &self,
        dir: OwnedFd,
        rel: &str,
        depth: usize,
        out: &mut Vec<String>,
    ) -> Result<(), Error> {
        if depth > 512 {
            return Err(Error::Limit("folders nested too deep".into()));
        }
        let mut entries = rustix::fs::Dir::read_from(&dir).map_err(io)?;
        let mut folders = Vec::new();
        while let Some(entry) = entries.read() {
            let entry = entry.map_err(io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "." || name == ".." {
                continue;
            }
            let path = format!("{rel}/{name}");
            if out.len() >= 100_000 {
                return Err(Error::Limit("too many files in the way".into()));
            }
            match statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) if FileType::from_raw_mode(stat.st_mode as _) == FileType::Directory => {
                    folders.push((name, path));
                }
                Ok(_) => out.push(path),
                Err(Errno::NOENT) => {}
                Err(e) => return Err(io(e)),
            }
        }
        for (name, path) in folders {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            match openat(&dir, name.as_str(), flags, Mode::empty()) {
                Ok(sub) => self.list_into(sub, &path, depth + 1, out)?,
                Err(Errno::NOENT) => {}
                Err(_) => return Err(link_on_the_way(&path)),
            }
        }
        Ok(())
    }

    /// An empty folder where a file is to go is removed; one with files in it is a conflict.
    fn clear_folder(&self, dir: &OwnedFd, name: &str) -> Result<(), Error> {
        match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode as _) == FileType::Directory => {
                unlinkat(dir, name, AtFlags::REMOVEDIR).map_err(|_| not_a_folder(name))
            }
            _ => Ok(()),
        }
    }

    /// Removes the file or link at `rel` (a missing one is fine), then the folders on its way
    /// that are left empty.
    pub(crate) fn remove(&self, rel: &str) -> Result<(), Error> {
        let Some((chain, name)) = self.folders(rel, false)? else {
            return Ok(());
        };
        let dir = chain.last().expect("the root is first");
        match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode as _) == FileType::Directory => {
                return Ok(());
            }
            Ok(_) => match unlinkat(dir, name, AtFlags::empty()) {
                Ok(()) | Err(Errno::NOENT) => {}
                Err(e) => return Err(io(e)),
            },
            Err(Errno::NOENT) => {}
            Err(e) => return Err(io(e)),
        }
        let parts = parts(rel)?;
        for depth in (1..chain.len()).rev() {
            if unlinkat(&chain[depth - 1], parts[depth - 1], AtFlags::REMOVEDIR).is_err() {
                break;
            }
        }
        Ok(())
    }
}

/// An index entry for `rel` from the stat of what is at it now.
pub(crate) fn index_entry(rel: &str, id: git2::Oid, mode: u32, stat: &Stat) -> git2::IndexEntry {
    git2::IndexEntry {
        ctime: git2::IndexTime::new(stat.st_ctime as i32, stat.st_ctime_nsec as u32),
        mtime: git2::IndexTime::new(stat.st_mtime as i32, stat.st_mtime_nsec as u32),
        dev: stat.st_dev as u32,
        ino: stat.st_ino as u32,
        mode,
        uid: stat.st_uid,
        gid: stat.st_gid,
        file_size: stat.st_size as u32,
        id,
        flags: 0,
        flags_extended: 0,
        path: rel.as_bytes().to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_git_never_writes_are_refused() {
        for bad in [
            ".git/config",
            "sub/.git/hooks/x",
            ".GIT/config",
            ".Git",
            "git~1/config",
            "GIT~1",
            ".git.",
            ".git ",
            ".git. .",
            ".git::$INDEX_ALLOCATION",
            ".git:x",
            ".g\u{200c}it",
            "\u{feff}.git",
            ".gi\u{200d}t/x",
            ".gi\u{0307}t",
            "..",
            "a/../b",
            ".",
            "a/./b",
            "",
            "a//b",
            "/abs",
            "a\\b",
            "a\0b",
            "...",
            " . ",
        ] {
            assert!(!safe_path(bad), "{bad:?}");
        }
        for good in [
            ".gitignore",
            ".github/x",
            "git",
            "a.git",
            ".git2",
            "x~1",
            "a:b",
            "caf\u{e9}",
            "..x",
        ] {
            assert!(safe_path(good), "{good:?}");
        }
    }

    /// The writer itself refuses them, whatever the caller checked.
    #[test]
    fn the_writer_refuses_git_paths_itself() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let tree = Worktree::open(dir.path()).unwrap();
        for path in [".git/config", ".GIT/hooks/x", "sub/.git/config", "../x"] {
            let error = tree.write_file(path, b"x", false).unwrap_err();
            assert_eq!(error.code(), Code::UnsafeRepo, "{path}");
            assert_eq!(
                tree.write_link(path, b"x").unwrap_err().code(),
                Code::UnsafeRepo
            );
            assert_eq!(tree.remove(path).unwrap_err().code(), Code::UnsafeRepo);
        }
        assert_eq!(
            std::fs::read_dir(dir.path().join(".git")).unwrap().count(),
            0
        );
        assert!(!dir.path().join("sub").exists());
    }
}
