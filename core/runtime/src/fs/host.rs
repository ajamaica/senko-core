//! Directory-relative host mount operations. Guest names never become absolute
//! host paths, and every traversed directory rejects host symlinks.
use super::*;
use rustix::fs::{self as host, AtFlags, Mode, OFlags};
use std::{collections::BTreeSet, fs::File, os::unix::fs::FileExt};
pub(super) type Identity = (u64, u64);
pub(super) struct HostDirectory {
    root: File,
    identities: RefCell<BTreeMap<String, Identity>>,
    dirty: RefCell<BTreeSet<String>>,
    dirty_dirs: RefCell<BTreeSet<String>>,
    dirty_open: RefCell<BTreeMap<Identity, Rc<File>>>,
}
fn errno(error: impl Into<std::io::Error>) -> i64 {
    use std::io::ErrorKind;
    match error.into().kind() {
        ErrorKind::NotFound => -2,
        ErrorKind::PermissionDenied => -13,
        ErrorKind::AlreadyExists => -17,
        ErrorKind::NotADirectory => -20,
        ErrorKind::IsADirectory => -21,
        ErrorKind::DirectoryNotEmpty => -39,
        ErrorKind::ReadOnlyFilesystem => -30,
        ErrorKind::StorageFull => -28,
        ErrorKind::InvalidInput => -22,
        ErrorKind::OutOfMemory => -12,
        ErrorKind::Unsupported => -95,
        ErrorKind::WouldBlock => -11,
        _ => -5,
    }
}
fn flags(write: bool) -> OFlags {
    (if write { OFlags::WRONLY } else { OFlags::RDONLY }) | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK
}
/// The folder at `path`, open, and the one name the host has for it: every link on the way to
/// it resolved. `path` must end at the folder itself, never at a link to one. The open folder
/// is asked for its name, so the name is the name of what was opened, and it costs one call
/// where working it out costs one for every part of the path. A name the host cannot give, or
/// one that no longer leads to the folder, is worked out the long way.
pub(crate) fn open_folder(path: &Path) -> std::io::Result<(File, std::path::PathBuf)> {
    let folder = File::from(host::open(path, flags(false) | OFlags::DIRECTORY, Mode::empty())?);
    let named = name_of(&folder).ok().filter(|name| {
        name.is_absolute()
            && matches!((host::stat(name), host::fstat(&folder)), (Ok(a), Ok(b)) if (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino))
    });
    let name = match named {
        Some(name) => name,
        None => std::fs::canonicalize(path)?,
    };
    Ok((folder, name))
}
/// `open_folder`'s name alone. A `path` that is no folder, or ends at a link, is refused as
/// `NotADirectory`; one that is not there is `NotFound`.
pub fn folder_name(path: &Path) -> std::io::Result<std::path::PathBuf> {
    match open_folder(path) {
        Ok((_, name)) => Ok(name),
        Err(error) => Err(match std::fs::symlink_metadata(path) {
            Ok(metadata) if !metadata.is_dir() => std::io::ErrorKind::NotADirectory.into(),
            Ok(_) => error,
            Err(missing) => missing,
        }),
    }
}
#[cfg(target_vendor = "apple")]
fn name_of(folder: &File) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Ok(std::ffi::OsString::from_vec(host::getpath(folder)?.into_bytes()).into())
}
#[cfg(not(target_vendor = "apple"))]
fn name_of(folder: &File) -> std::io::Result<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", folder.as_raw_fd()))
}
pub(super) struct PinnedFile {
    read: Rc<File>,
    writer: RefCell<Option<Rc<File>>>,
    /// Which file this is, read once: every write names it among the files to save.
    identity: Identity,
}
impl PinnedFile {
    pub fn writable(&self) -> bool {
        self.writer.borrow().is_some()
    }
    pub fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize> {
        super::data::read_file_at(&self.read, offset, buf)
    }
    /// Another handle on the same open file, for a reader that outlives this pin.
    pub fn reader(&self) -> Result<File> {
        self.read.try_clone().map_err(errno)
    }
}
/// What a link cleanup did: how many links went, and the ones that could not
/// be removed, by path relative to the mount root.
#[derive(Default, Debug)]
pub(super) struct LinkSweep {
    pub removed: usize,
    pub failed: Vec<String>,
}
/// Whether a host symlink may stay: asked with the folder it is in, relative to the mount
/// root, and its target.
pub(super) type KeepLink<'a> = &'a dyn Fn(&str, &str) -> bool;
pub(super) struct Snapshot {
    pub entries: BTreeMap<String, (Identity, Node)>,
    pub bytes: usize,
    /// The links removed on the way, when the snapshot was asked to remove any.
    pub links: LinkSweep,
}
/// What one folder of a mount holds: each entry by its name in the folder.
#[derive(Default)]
pub(super) struct Listing {
    pub entries: Vec<(String, Identity, Node)>,
    /// The links removed on the way, when the listing was asked to remove any.
    pub links: LinkSweep,
}
fn identity(file: &File) -> Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata().map_err(errno)?;
    Ok((metadata.dev(), metadata.ino()))
}
/// The entry of a host file that stays where it is: its metadata, and how long it is.
// The fields of `stat` are narrower or signed on Apple platforms and already these types elsewhere.
#[allow(clippy::unnecessary_cast)]
fn hosted_node(stat: &host::Stat) -> Node {
    Node {
        contents: Contents::File(Data::hosted(stat.st_size as usize)),
        mode: stat.st_mode as u32,
        uid: 0,
        gid: 0,
        mtime: [stat.st_mtime as u64, stat.st_mtime_nsec as u64],
        atime: [stat.st_atime as u64, stat.st_atime_nsec as u64],
        ctime: [stat.st_ctime as u64, stat.st_ctime_nsec as u64],
        links: stat.st_nlink as u32,
    }
}
fn snapshot_node(metadata: &std::fs::Metadata, contents: Contents) -> Node {
    use std::os::unix::fs::MetadataExt;
    Node {
        contents,
        mode: metadata.mode(),
        uid: 0,
        gid: 0,
        mtime: [metadata.mtime() as u64, metadata.mtime_nsec() as u64],
        atime: [metadata.atime() as u64, metadata.atime_nsec() as u64],
        ctime: [metadata.ctime() as u64, metadata.ctime_nsec() as u64],
        links: metadata.nlink() as u32,
    }
}
impl HostDirectory {
    pub fn staging_dirs(&self, relative: &str, created: &mut Vec<(String, bool)>) -> Result<()> {
        let mut directory = self.root.try_clone().map_err(errno)?;
        let mut current = String::new();
        for part in relative.split('/').filter(|part| !part.is_empty()) {
            if part == "." || part == ".." || part.contains('\0') {
                return Err(-22);
            }
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            match host::statat(&directory, part, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) if host::FileType::from_raw_mode(stat.st_mode) == host::FileType::Directory => {}
                Err(error) if error == rustix::io::Errno::NOENT => {
                    host::mkdirat(&directory, part, Mode::from_raw_mode(0o700)).map_err(errno)?;
                    created.push((current.clone(), true));
                }
                _ => return Err(-20),
            }
            directory = File::from(host::openat(&directory, part, flags(false) | OFlags::DIRECTORY, Mode::empty()).map_err(errno)?);
            self.identities.borrow_mut().insert(current.clone(), identity(&directory)?);
        }
        Ok(())
    }

    pub fn validate_native_path(&self, source: &Path, relative: &str, missing: bool) -> Result<()> {
        let current = File::from(host::open(source, flags(false) | OFlags::DIRECTORY, Mode::empty()).map_err(errno)?);
        if identity(&current)? != identity(&self.root)? {
            return Err(-116);
        }
        if relative.is_empty() {
            return Ok(());
        }
        let (parent, leaf) = self.parent(relative)?;
        self.verify(relative, &parent, &leaf, missing)?;
        match host::statat(&parent, leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if matches!(host::FileType::from_raw_mode(stat.st_mode), host::FileType::RegularFile | host::FileType::Directory) => {
                Ok(())
            }
            Err(error) if missing && error == rustix::io::Errno::NOENT => Ok(()),
            _ => Err(-95),
        }
    }

    pub fn pin(&self, relative: &str, write: bool) -> Result<PinnedFile> {
        let read = Rc::new(self.file(relative, false)?);
        let writer = if write { Some(Rc::new(self.file(relative, true)?)) } else { None };
        let identity = identity(&read)?;
        Ok(PinnedFile { read, writer: RefCell::new(writer), identity })
    }
    pub fn upgrade(&self, relative: &str, pinned: &PinnedFile) -> Result<()> {
        if pinned.writer.borrow().is_none() {
            let file = self.file(relative, true)?;
            if identity(&file)? != pinned.identity {
                return Err(-116);
            }
            *pinned.writer.borrow_mut() = Some(Rc::new(file));
        }
        Ok(())
    }
    pub fn chmod_pinned(&self, pinned: &PinnedFile, mode: u32) -> Result<()> {
        if mode & 0o6000 != 0 {
            return Err(-95);
        }
        host::fchmod(&*pinned.read, Mode::from_raw_mode((mode & 0o1777) as _)).map_err(errno)?;
        self.dirty_open.borrow_mut().entry(pinned.identity).or_insert_with(|| pinned.read.clone());
        Ok(())
    }
    pub fn times_pinned(&self, pinned: &PinnedFile, atime: [u64; 2], mtime: [u64; 2]) -> Result<()> {
        let times = host::Timestamps {
            last_access: host::Timespec { tv_sec: atime[0] as _, tv_nsec: atime[1] as _ },
            last_modification: host::Timespec { tv_sec: mtime[0] as _, tv_nsec: mtime[1] as _ },
        };
        host::futimens(&*pinned.read, &times).map_err(errno)?;
        self.dirty_open.borrow_mut().entry(pinned.identity).or_insert_with(|| pinned.read.clone());
        Ok(())
    }
    pub fn write_pinned(&self, pinned: &PinnedFile, offset: usize, bytes: &[u8]) -> Result<usize> {
        let writer = pinned.writer.borrow();
        let file = writer.as_ref().ok_or(-9i64)?;
        let count = file.write_at(bytes, offset as u64).map_err(errno)?;
        self.dirty_open.borrow_mut().entry(pinned.identity).or_insert_with(|| file.clone());
        Ok(count)
    }
    pub fn truncate_pinned(&self, pinned: &PinnedFile, length: usize) -> Result<()> {
        let writer = pinned.writer.borrow();
        let file = writer.as_ref().ok_or(-9i64)?;
        file.set_len(length as u64).map_err(errno)?;
        self.dirty_open.borrow_mut().entry(pinned.identity).or_insert_with(|| file.clone());
        Ok(())
    }
    /// The host file the mount knows at `relative`.
    pub fn identity_at(&self, relative: &str) -> Option<Identity> {
        self.identities.borrow().get(relative).copied()
    }
    /// `relative` leads to host file `identity` now.
    pub fn know(&self, relative: &str, identity: Identity) {
        let mut identities = self.identities.borrow_mut();
        if identities.get(relative) != Some(&identity) {
            identities.insert(relative.to_owned(), identity);
        }
    }
    /// `relative` leads nowhere now.
    pub fn forget(&self, relative: &str) {
        self.identities.borrow_mut().remove(relative);
    }
    /// Whether `source` still names the folder this mount has open.
    pub fn same_folder(&self, source: &Path) -> Result<()> {
        let stat = host::stat(source).map_err(errno)?;
        if (stat.st_dev as u64, stat.st_ino as u64) == identity(&self.root)? { Ok(()) } else { Err(-116) }
    }
    /// The mount's own folder, as an entry.
    pub fn root_entry(&self) -> Result<(Identity, Node)> {
        let metadata = self.root.metadata().map_err(errno)?;
        Ok((identity(&self.root)?, snapshot_node(&metadata, Contents::Dir)))
    }
    /// What the folder at `relative` holds now, without going into the folders in it: one `stat`
    /// per entry. The folder is reached through the mount's own handle and must be the one the
    /// mount knows under that name (ESTALE otherwise); host links are never followed. `keep` is
    /// `snapshot`'s: a link it refuses is removed and left out.
    pub fn list(&self, relative: &str, keep: Option<KeepLink>) -> Result<Listing> {
        let directory = self.file(relative, false)?;
        let mut listing = Listing::default();
        let entries = host::Dir::read_from(&directory).map_err(errno)?;
        for entry in entries {
            let entry = entry.map_err(errno)?;
            let name = entry.file_name().to_str().map_err(|_| -84i64)?;
            if name == "." || name == ".." {
                continue;
            }
            // Removed between the read of the folder and the look at the entry: it is not there.
            if let Some((identity, node)) = Self::read_entry(&directory, relative, name, keep, &mut listing.links)? {
                listing.entries.push((name.to_owned(), identity, node));
            }
        }
        Ok(listing)
    }
    /// What the name `relative` leads to now, none when the host has nothing there: one `stat`.
    /// Its folder is reached and checked as `list` does, and a link is treated the same way.
    pub fn look(&self, relative: &str, keep: Option<KeepLink>, links: &mut LinkSweep) -> Result<Option<(Identity, Node)>> {
        let (folder, name) = relative.rsplit_once('/').unwrap_or(("", relative));
        let directory = self.file(folder, false)?;
        Self::read_entry(&directory, folder, name, keep, links)
    }
    /// The entry `name` of the open folder `directory`, which is `folder` in the mount.
    fn read_entry(
        directory: &File,
        folder: &str,
        name: &str,
        keep: Option<KeepLink>,
        links: &mut LinkSweep,
    ) -> Result<Option<(Identity, Node)>> {
        if folder.len() + 1 + name.len() > 4095 {
            return Err(-28);
        }
        let stat = match host::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(error) if error == rustix::io::Errno::NOENT => return Ok(None),
            Err(error) => return Err(errno(error)),
        };
        let identity = (stat.st_dev as u64, stat.st_ino as u64);
        let node = match host::FileType::from_raw_mode(stat.st_mode) {
            host::FileType::Symlink => {
                let target = host::readlinkat(directory, name, Vec::new());
                if let Some(keep) = keep {
                    let kept = target.as_ref().is_ok_and(|target| target.to_str().is_ok_and(|target| keep(folder, target)));
                    let gone = target.as_ref().is_err_and(|error| *error == rustix::io::Errno::NOENT || *error == rustix::io::Errno::INVAL);
                    if !kept {
                        if gone || Self::unlink_link(directory, name) {
                            links.removed += usize::from(!gone);
                        } else {
                            links.failed.push(if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") });
                        }
                        return Ok(None);
                    }
                }
                let target = target.map_err(errno)?.into_string().map_err(|_| -84i64)?;
                if target.len() > 4096 {
                    return Err(-36);
                }
                if Self::identity(directory, name)? != identity {
                    return Err(-116);
                }
                let mut node = Node::new(Contents::Symlink(target), stat.st_mode as u32);
                node.mtime = [stat.st_mtime as u64, stat.st_mtime_nsec as u64];
                node.atime = [stat.st_atime as u64, stat.st_atime_nsec as u64];
                node.links = stat.st_nlink as u32;
                node
            }
            host::FileType::RegularFile => hosted_node(&stat),
            host::FileType::Directory => Node { contents: Contents::Dir, ..hosted_node(&stat) },
            _ => return Err(-95),
        };
        Ok(Some((identity, node)))
    }
    /// Read only through retained directory capabilities. A concurrent host rename
    /// cannot turn a directory or regular file into a followed host symlink.
    /// With a `budget`, every file is read into memory, within that many bytes in all.
    /// Without, files stay on the host and the snapshot holds their entries (`Data::hosted`):
    /// one `stat` per file, whatever its size.
    /// With `keep`, a host symlink that `keep(parent, target)` refuses is removed as a name and
    /// left out, never followed. A link that is gone already counts as removed; one that cannot
    /// be removed is left out too and reported in `links.failed`, so it stays out of the guest.
    pub fn snapshot(&self, source: &Path, budget: Option<usize>, keep: Option<KeepLink>) -> Result<Snapshot> {
        let current = File::from(host::open(source, flags(false) | OFlags::DIRECTORY, Mode::empty()).map_err(errno)?);
        if identity(&current)? != identity(&self.root)? {
            return Err(-116);
        }
        let mut snapshot = Snapshot { entries: BTreeMap::new(), bytes: 0, links: LinkSweep::default() };
        let metadata = self.root.metadata().map_err(errno)?;
        snapshot.entries.insert(String::new(), (identity(&self.root)?, snapshot_node(&metadata, Contents::Dir)));
        Self::snapshot_dir(&self.root, "", 0, budget, keep, &mut snapshot, &mut BTreeMap::new())?;
        Ok(snapshot)
    }
    fn snapshot_dir(
        directory: &File,
        relative: &str,
        depth: usize,
        budget: Option<usize>,
        keep: Option<KeepLink>,
        snapshot: &mut Snapshot,
        links: &mut BTreeMap<Identity, Node>,
    ) -> Result<()> {
        if depth > 64 {
            return Err(-36);
        }
        let entries = host::Dir::read_from(directory).map_err(errno)?;
        for entry in entries {
            let entry = entry.map_err(errno)?;
            let name = entry.file_name().to_str().map_err(|_| -84i64)?;
            if name == "." || name == ".." {
                continue;
            }
            let path = if relative.is_empty() { name.to_owned() } else { format!("{relative}/{name}") };
            if path.len() > 4095 || snapshot.entries.len() >= super::MAX_ENTRIES {
                return Err(-28);
            }
            let stat = host::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW).map_err(errno)?;
            let expected = (stat.st_dev as u64, stat.st_ino as u64);
            let kind = host::FileType::from_raw_mode(stat.st_mode);
            if kind == host::FileType::Symlink {
                let target = host::readlinkat(directory, name, Vec::new());
                if let Some(keep) = keep {
                    // A target that is not UTF-8, or that cannot be read, cannot be checked, so it cannot be kept.
                    let kept = target.as_ref().is_ok_and(|target| target.to_str().is_ok_and(|target| keep(relative, target)));
                    let gone = target.as_ref().is_err_and(|error| *error == rustix::io::Errno::NOENT || *error == rustix::io::Errno::INVAL);
                    if !kept {
                        if gone || Self::unlink_link(directory, name) {
                            snapshot.links.removed += usize::from(!gone);
                        } else {
                            snapshot.links.failed.push(path);
                        }
                        continue;
                    }
                }
                let target = target.map_err(errno)?.into_string().map_err(|_| -84i64)?;
                if target.len() > 4096 {
                    return Err(-36);
                }
                if Self::identity(directory, name)? != expected {
                    return Err(-116);
                }
                let mut node = Node::new(Contents::Symlink(target), stat.st_mode as u32);
                node.mtime = [stat.st_mtime as u64, stat.st_mtime_nsec as u64];
                node.atime = [stat.st_atime as u64, stat.st_atime_nsec as u64];
                snapshot.entries.insert(path, (expected, node));
                continue;
            }
            if !matches!(kind, host::FileType::Directory | host::FileType::RegularFile) {
                return Err(-95);
            }
            if budget.is_none() && kind == host::FileType::RegularFile {
                let node = links.entry(expected).or_insert_with(|| hosted_node(&stat)).clone();
                snapshot.entries.insert(path, (expected, node));
                continue;
            }
            let file = File::from(
                host::openat(
                    directory,
                    name,
                    flags(false) | if kind == host::FileType::Directory { OFlags::DIRECTORY } else { OFlags::empty() },
                    Mode::empty(),
                )
                .map_err(errno)?,
            );
            let metadata = file.metadata().map_err(errno)?;
            if identity(&file)? != expected
                || metadata.is_dir() != (kind == host::FileType::Directory)
                || (!metadata.is_dir() && !metadata.is_file())
            {
                return Err(-116);
            }
            if metadata.is_dir() {
                snapshot.entries.insert(path.clone(), (expected, snapshot_node(&metadata, Contents::Dir)));
                Self::snapshot_dir(&file, &path, depth + 1, budget, keep, snapshot, links)?;
            } else if let Some(node) = links.get(&expected) {
                snapshot.entries.insert(path, (expected, node.clone()));
            } else {
                let remaining = budget.unwrap_or_default().saturating_sub(snapshot.bytes);
                if metadata.len() > remaining as u64 {
                    return Err(-28);
                }
                let mut bytes = Vec::new();
                (&file).take(remaining as u64 + 1).read_to_end(&mut bytes).map_err(errno)?;
                let after = file.metadata().map_err(errno)?;
                if bytes.len() > remaining {
                    return Err(-28);
                }
                if after.len() != metadata.len() || after.modified().ok() != metadata.modified().ok() {
                    return Err(-116);
                }
                snapshot.bytes += bytes.len();
                let node = snapshot_node(&metadata, Contents::File(bytes.into()));
                links.insert(expected, node.clone());
                snapshot.entries.insert(path, (expected, node));
            }
        }
        Ok(())
    }

    pub fn safe_link_target(&self, relative: &str) -> Result<()> {
        if relative.is_empty() {
            return Ok(());
        }
        let mut directory = self.root.try_clone().map_err(errno)?;
        let parts: Vec<_> = relative.split('/').collect();
        for (index, part) in parts.iter().enumerate() {
            let stat = match host::statat(&directory, *part, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(error) if error == rustix::io::Errno::NOENT => return Ok(()),
                Err(error) => return Err(errno(error)),
            };
            let kind = host::FileType::from_raw_mode(stat.st_mode);
            if !matches!(kind, host::FileType::RegularFile | host::FileType::Directory) {
                return Err(-95);
            }
            if index + 1 < parts.len() {
                directory = File::from(host::openat(&directory, *part, flags(false) | OFlags::DIRECTORY, Mode::empty()).map_err(errno)?);
            }
        }
        Ok(())
    }
    /// Unlink a link by name. ENOENT means it is gone already. On EACCES or EPERM
    /// the held folder gains owner write once and the unlink is tried again.
    fn unlink_link(directory: &File, name: &str) -> bool {
        match host::unlinkat(directory, name, AtFlags::empty()) {
            Ok(()) => true,
            Err(error) if error == rustix::io::Errno::NOENT => true,
            Err(error) if error == rustix::io::Errno::ACCESS || error == rustix::io::Errno::PERM => {
                let Ok(folder) = host::fstat(directory) else {
                    return false;
                };
                // `st_mode` is narrower than u32 on Apple platforms and already u32 elsewhere.
                #[allow(clippy::unnecessary_cast)]
                let mode = Mode::from_raw_mode((folder.st_mode as u32 & 0o7777 | 0o300) as _);
                host::fchmod(directory, mode).is_ok()
                    && match host::unlinkat(directory, name, AtFlags::empty()) {
                        Ok(()) => true,
                        Err(error) => error == rustix::io::Errno::NOENT,
                    }
            }
            Err(_) => false,
        }
    }
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self::hold(File::from(host::open(path, flags(false) | OFlags::DIRECTORY, Mode::empty()).map_err(errno)?)))
    }
    /// The mount of a folder that is already open.
    pub fn hold(root: File) -> Self {
        Self {
            root,
            identities: RefCell::new(BTreeMap::new()),
            dirty: RefCell::new(BTreeSet::new()),
            dirty_dirs: RefCell::new(BTreeSet::new()),
            dirty_open: RefCell::new(BTreeMap::new()),
        }
    }
    fn parent(&self, relative: &str) -> Result<(File, String)> {
        if relative.is_empty() || !relative.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains('\0')) {
            return Err(-22);
        }
        let mut parts: Vec<_> = relative.split('/').collect();
        let leaf = parts.pop().unwrap().to_owned();
        let mut directory = self.root.try_clone().map_err(errno)?;
        for part in parts {
            directory = File::from(host::openat(&directory, part, flags(false) | OFlags::DIRECTORY, Mode::empty()).map_err(errno)?);
        }
        Ok((directory, leaf))
    }
    fn identity(parent: &File, name: &str) -> Result<Identity> {
        let stat = host::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).map_err(errno)?;
        Ok((stat.st_dev as u64, stat.st_ino as u64))
    }
    fn verify(&self, relative: &str, parent: &File, leaf: &str, missing: bool) -> Result<()> {
        let expected = self.identities.borrow().get(relative).copied();
        match (Self::identity(parent, leaf), expected) {
            (Ok(actual), Some(expected)) if actual == expected => Ok(()),
            (Err(-2), None) if missing => Ok(()),
            _ => Err(-116), // ESTALE: do not overwrite host changes that have not been imported.
        }
    }
    fn file(&self, relative: &str, write: bool) -> Result<File> {
        if relative.is_empty() {
            return self.root.try_clone().map_err(errno);
        }
        let (parent, leaf) = self.parent(relative)?;
        self.verify(relative, &parent, &leaf, false)?;
        let file = File::from(host::openat(&parent, &leaf, flags(write), Mode::empty()).map_err(errno)?);
        let metadata = file.metadata().map_err(errno)?;
        use std::os::unix::fs::MetadataExt;
        if (!metadata.is_file() && !metadata.is_dir()) || self.identities.borrow().get(relative) != Some(&(metadata.dev(), metadata.ino()))
        {
            return Err(-116);
        }
        Ok(file)
    }
    pub fn write(&self, relative: &str, offset: usize, bytes: &[u8]) -> Result<usize> {
        let count = self.file(relative, true)?.write_at(bytes, offset as u64).map_err(errno)?;
        self.dirty.borrow_mut().insert(relative.into());
        Ok(count)
    }
    pub fn truncate(&self, relative: &str, length: usize) -> Result<()> {
        self.file(relative, true)?.set_len(length as u64).map_err(errno)?;
        self.dirty.borrow_mut().insert(relative.into());
        Ok(())
    }
    /// The regular file at `relative` as it is now, without opening it. ESTALE when the name no
    /// longer leads to the file the mount knows.
    pub fn entry(&self, relative: &str) -> Result<Node> {
        let (parent, leaf) = self.parent(relative)?;
        let stat = host::statat(&parent, &leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(errno)?;
        if self.identities.borrow().get(relative) != Some(&(stat.st_dev as u64, stat.st_ino as u64)) {
            return Err(-116);
        }
        if host::FileType::from_raw_mode(stat.st_mode) != host::FileType::RegularFile {
            return Err(-21);
        }
        Ok(hosted_node(&stat))
    }
    /// The regular file at `relative`, open for reading, and its length.
    pub fn open_file(&self, relative: &str) -> Result<(File, usize)> {
        let file = self.file(relative, false)?;
        let metadata = file.metadata().map_err(errno)?;
        if !metadata.is_file() {
            return Err(-21);
        }
        Ok((file, metadata.len() as usize))
    }
    pub fn read_at(&self, relative: &str, offset: usize, buf: &mut [u8]) -> Result<usize> {
        super::data::read_file_at(&self.open_file(relative)?.0, offset, buf)
    }
    pub fn chmod(&self, relative: &str, mode: u32) -> Result<()> {
        if mode & 0o6000 != 0 {
            return Err(-95);
        }
        host::fchmod(self.file(relative, false)?, Mode::from_raw_mode((mode & 0o1777) as _)).map_err(errno)?;
        if relative.is_empty() {
            self.dirty_dirs.borrow_mut().insert(String::new());
        } else {
            self.dirty.borrow_mut().insert(relative.into());
        }
        Ok(())
    }
    pub fn times(&self, relative: &str, atime: [u64; 2], mtime: [u64; 2]) -> Result<()> {
        let times = host::Timestamps {
            last_access: host::Timespec { tv_sec: atime[0] as _, tv_nsec: atime[1] as _ },
            last_modification: host::Timespec { tv_sec: mtime[0] as _, tv_nsec: mtime[1] as _ },
        };
        if relative.is_empty() {
            host::futimens(&self.root, &times).map_err(errno)?;
            self.dirty_dirs.borrow_mut().insert(String::new());
        } else {
            let (parent, leaf) = self.parent(relative)?;
            self.verify(relative, &parent, &leaf, false)?;
            let kind = host::FileType::from_raw_mode(host::statat(&parent, &leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(errno)?.st_mode);
            host::utimensat(&parent, leaf, &times, AtFlags::SYMLINK_NOFOLLOW).map_err(errno)?;
            if kind != host::FileType::Symlink {
                self.dirty.borrow_mut().insert(relative.into());
            }
            self.changed_parent(relative);
        }
        Ok(())
    }
    pub fn create(&self, relative: &str, contents: &Contents, mode: u32) -> Result<()> {
        if mode & 0o6000 != 0 {
            return Err(-95);
        }
        let (parent, leaf) = self.parent(relative)?;
        self.verify(relative, &parent, &leaf, true)?;
        match contents {
            Contents::File(_) => {
                let file =
                    host::openat(&parent, &leaf, flags(true) | OFlags::CREATE | OFlags::EXCL, Mode::from_raw_mode((mode & 0o777) as _))
                        .map_err(errno)?;
                host::fchmod(file, Mode::from_raw_mode((mode & 0o777) as _)).map_err(errno)?;
                self.dirty.borrow_mut().insert(relative.into());
            }
            Contents::Dir => {
                host::mkdirat(&parent, &leaf, Mode::from_raw_mode(0o700)).map_err(errno)?;
                let file = host::openat(&parent, &leaf, flags(false) | OFlags::DIRECTORY, Mode::empty()).map_err(errno)?;
                host::fchmod(file, Mode::from_raw_mode((mode & 0o1777) as _)).map_err(errno)?;
                self.dirty_dirs.borrow_mut().insert(relative.into());
            }
            Contents::Symlink(target) => host::symlinkat(target, &parent, &leaf).map_err(errno)?,
            _ => return Err(-95),
        }
        self.identities.borrow_mut().insert(relative.into(), Self::identity(&parent, &leaf)?);
        self.changed_parent(relative);
        Ok(())
    }
    pub fn unlink(&self, relative: &str, directory: bool) -> Result<()> {
        let (parent, leaf) = self.parent(relative)?;
        self.verify(relative, &parent, &leaf, false)?;
        host::unlinkat(&parent, &leaf, if directory { AtFlags::REMOVEDIR } else { AtFlags::empty() }).map_err(errno)?;
        self.identities.borrow_mut().remove(relative);
        self.dirty.borrow_mut().remove(relative);
        self.dirty_dirs.borrow_mut().remove(relative);
        self.changed_parent(relative);
        Ok(())
    }
    pub fn rename(&self, old: &str, new: &str, no_replace: bool) -> Result<()> {
        let (old_parent, old_leaf) = self.parent(old)?;
        let (new_parent, new_leaf) = self.parent(new)?;
        self.verify(old, &old_parent, &old_leaf, false)?;
        self.verify(new, &new_parent, &new_leaf, true)?;
        if no_replace {
            let flags = host::RenameFlags::NOREPLACE;
            host::renameat_with(&old_parent, &old_leaf, &new_parent, &new_leaf, flags).map_err(errno)?;
        } else {
            host::renameat(&old_parent, &old_leaf, &new_parent, &new_leaf).map_err(errno)?;
        }
        let mut identities = self.identities.borrow_mut();
        let moved: Vec<_> = identities
            .iter()
            .filter(|(path, _)| path.as_str() == old || path.starts_with(&format!("{old}/")))
            .map(|(path, id)| (path.clone(), format!("{new}{}", &path[old.len()..]), *id))
            .collect();
        identities.remove(new);
        for (from, to, id) in moved {
            identities.remove(&from);
            identities.insert(to.clone(), id);
            if self.dirty.borrow_mut().remove(&from) {
                self.dirty.borrow_mut().insert(to);
            }
        }
        let directories: Vec<_> =
            self.dirty_dirs.borrow().iter().filter(|path| path.as_str() == old || path.starts_with(&format!("{old}/"))).cloned().collect();
        for path in directories {
            self.dirty_dirs.borrow_mut().remove(&path);
            self.dirty_dirs.borrow_mut().insert(format!("{new}{}", &path[old.len()..]));
        }
        self.changed_parent(old);
        self.changed_parent(new);
        Ok(())
    }
    pub fn hardlink(&self, old: &str, new: &str) -> Result<()> {
        let (old_parent, old_leaf) = self.parent(old)?;
        let (new_parent, new_leaf) = self.parent(new)?;
        self.verify(old, &old_parent, &old_leaf, false)?;
        self.verify(new, &new_parent, &new_leaf, true)?;
        host::linkat(&old_parent, &old_leaf, &new_parent, &new_leaf, AtFlags::empty()).map_err(errno)?;
        let id = self.identities.borrow()[old];
        self.identities.borrow_mut().insert(new.into(), id);
        self.changed_parent(new);
        Ok(())
    }
    fn changed_parent(&self, relative: &str) {
        self.dirty_dirs.borrow_mut().insert(relative.rsplit_once('/').map_or("", |(parent, _)| parent).into());
    }
    /// Makes what was changed here durable. Each changed file and folder is handed to its
    /// storage device, then one flush per device makes them durable together: a flush empties
    /// the device's whole cache, so one after every file costs each time what one for all of
    /// them does. Nothing is forgotten until that flush is through, so a failed save is
    /// tried again in full.
    pub fn checkpoint(&self) -> Result<()> {
        if self.dirty_open.borrow().is_empty() && self.dirty.borrow().is_empty() && self.dirty_dirs.borrow().is_empty() {
            return Ok(());
        }
        let mut devices = BTreeMap::new();
        let mut hand_over = |file: Rc<File>, device: u64| -> Result<()> {
            super::data::flush_to_device(&file).map_err(errno)?;
            devices.insert(device, file);
            Ok(())
        };
        // A name the host has since removed, or given to something else, has nothing of ours
        // left to save: what the host did is what stands.
        let mut unless_gone = |found: Result<File>| match found {
            Ok(file) => {
                let device = identity(&file)?.0;
                hand_over(Rc::new(file), device)
            }
            Err(-2 | -20 | -116) => Ok(()),
            Err(error) => Err(error),
        };
        let files: Vec<_> = self.dirty.borrow().iter().cloned().collect();
        for path in &files {
            // A file made and then written through its handle is handed over once, below.
            let open = self.identities.borrow().get(path).is_some_and(|identity| self.dirty_open.borrow().contains_key(identity));
            if !open {
                unless_gone(self.file(path, false))?;
            }
        }
        let mut directories: Vec<_> = self.dirty_dirs.borrow().iter().cloned().collect();
        directories.sort_by_key(|path| std::cmp::Reverse(path.len()));
        for path in &directories {
            unless_gone(if path.is_empty() {
                self.root.try_clone().map_err(errno)
            } else {
                self.parent(path).and_then(|(parent, leaf)| {
                    self.verify(path, &parent, &leaf, false)?;
                    Ok(File::from(host::openat(&parent, leaf, flags(false) | OFlags::DIRECTORY, Mode::empty()).map_err(errno)?))
                })
            })?;
        }
        for (identity, file) in self.dirty_open.borrow().iter() {
            hand_over(file.clone(), identity.0)?;
        }
        for file in devices.values() {
            file.sync_all().map_err(errno)?;
        }
        self.dirty_open.borrow_mut().clear();
        self.dirty.borrow_mut().retain(|path| !files.contains(path));
        self.dirty_dirs.borrow_mut().retain(|path| !directories.contains(path));
        Ok(())
    }
}
