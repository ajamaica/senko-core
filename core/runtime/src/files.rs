//! App file tools use the same filesystem view as guest processes. A checkout
//! owns its staging until commit or drop; it never exposes the legacy tree.
use crate::{Error, SharedRootfs, fs};
use std::path::{Path, PathBuf};

pub struct FileAccess {
    filesystem: SharedRootfs,
    staging: fs::Transfer,
    committed: bool,
    /// The mounted paths handed out for writing: what the host did there is read by `look_again`.
    lent: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub path: String,
    pub mode: u32,
    pub size: u64,
    pub modified: [u64; 2],
}

fn errno(code: i64) -> Error {
    Error::Io(format!("Guest file operation failed: {code}"))
}

impl SharedRootfs {
    /// Only trusted host callers may receive checkout paths. Host code must
    /// finish using them before committing or dropping the access object.
    pub fn file_access(&self, directory: &Path) -> Result<FileAccess, Error> {
        Ok(FileAccess { filesystem: self.clone(), staging: fs::Transfer::new(directory)?, committed: false, lent: Vec::new() })
    }

    pub fn file_info(&self, path: &str, follow: bool) -> Result<FileInfo, Error> {
        let mut fs = self.borrow_mut();
        let path = fs.resolve("/", path, follow, false).map_err(errno)?;
        let id = fs.lookup("/", &path, follow).map_err(errno)?;
        let node = &fs.nodes[id];
        let size = match &node.contents {
            fs::Contents::File(data) => data.len(),
            fs::Contents::Symlink(target) => target.len(),
            _ => 0,
        };
        Ok(FileInfo { path, mode: node.mode, size: size as u64, modified: node.mtime })
    }

    /// Bounded by the filesystem's existing entry limit. Names are returned
    /// through the active namespace, including mount roots, without staging.
    pub fn list_files(&self, path: &str) -> Result<Vec<FileInfo>, Error> {
        let paths = {
            let mut fs = self.borrow_mut();
            let path = fs.resolve("/", path, true, false).map_err(errno)?;
            let id = fs.lookup("/", &path, true).map_err(errno)?;
            fs.entries(id)
                .map_err(errno)?
                .into_iter()
                .filter_map(|(_, _, name, _)| (name != "." && name != "..").then(|| format!("{}/{name}", path.trim_end_matches('/'))))
                .collect::<Vec<_>>()
        };
        paths.iter().map(|path| self.file_info(path, false)).collect()
    }

    pub fn make_directory(&self, path: &str, parents: bool) -> Result<(), Error> {
        if path.is_empty() || path.contains('\0') {
            return Err(errno(-22));
        }
        if path.len() > 4096 {
            return Err(errno(-36));
        }
        let mut fs = self.borrow_mut();
        if !parents {
            return fs.mkdir("/", path, 0o755).map_err(errno);
        }
        let mut prefix = String::new();
        for component in path.split('/').filter(|part| !part.is_empty()) {
            prefix.push('/');
            prefix.push_str(component);
            match fs.lookup("/", &prefix, true) {
                Ok(id) if matches!(fs.nodes[id].contents, fs::Contents::Dir) => {}
                Ok(_) => return Err(errno(-20)),
                Err(fs::ENOENT) => fs.mkdir("/", &prefix, 0o755).map_err(errno)?,
                Err(error) => return Err(errno(error)),
            }
        }
        Ok(())
    }
    pub fn remove_file(&self, path: &str, directory: bool) -> Result<(), Error> {
        self.borrow_mut().unlink("/", path, directory).map_err(errno)
    }
    pub fn rename_file(&self, old: &str, new: &str) -> Result<(), Error> {
        self.borrow_mut().rename("/", old, "/", new).map(|_| ()).map_err(errno)
    }
    /// Fails with errno 17 when anything has the new path, checked in the same step as the rename.
    pub fn rename_file_exclusive(&self, old: &str, new: &str) -> Result<(), Error> {
        self.borrow_mut().rename_no_replace(old, new).map(|_| ()).map_err(errno)
    }

    pub fn read_file(&self, path: &str, offset: usize, maximum: usize) -> Result<Vec<u8>, Error> {
        if maximum > 65536 {
            return Err(Error::Limit("file read chunk"));
        }
        let mut fs = self.borrow_mut();
        let id = fs.lookup("/", path, true).map_err(errno)?;
        let size = fs.file_len(id).map_err(errno)?;
        let start = offset.min(size);
        let mut bytes = vec![0; maximum.min(size - start)];
        fs.read_at(id, start, &mut bytes).map_err(errno)?;
        Ok(bytes)
    }
}

impl FileAccess {
    pub fn path(&mut self, path: &str, write: bool) -> Result<PathBuf, Error> {
        if self.committed {
            return Err(Error::Io("File access was already committed".into()));
        }
        let mut fs = self.filesystem.borrow_mut();
        let path = fs.resolve("/", path, true, write).map_err(errno)?;
        if let Some(host) = fs.native_host_path(&path, write).map_err(errno)? {
            if write {
                // What the host makes of the path is told against what it holds now: all of
                // it, when it is a folder.
                fs.hold_lent(&path).map_err(errno)?;
                if !self.lent.contains(&path) {
                    self.lent.push(path);
                }
            }
            return Ok(host);
        }
        fs.stage_native(&mut self.staging, &path, write)
    }
    /// The host is done writing to the mounted paths it was given: they are read again, and
    /// what changed there is told to every view of their folders. The rest of the mounted
    /// folders is not looked at.
    pub fn look_again(&self) -> Result<(), Error> {
        self.filesystem.borrow_mut().look_again(&self.lent).map_err(errno)
    }

    /// Conflicting guest edits fail without publishing staged base changes.
    /// Mounted host writes already occurred and are reconciled at this boundary.
    /// A checkpoint failure retains this object so commit can be retried.
    pub fn commit(&mut self) -> Result<(), Error> {
        if !self.committed {
            self.filesystem.borrow_mut().commit_native(&mut self.staging)?;
            self.committed = true;
        }
        self.look_again()?;
        self.filesystem.checkpoint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Temporary(PathBuf);
    impl Temporary {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path =
                std::env::temp_dir().join(format!("senko-file-access-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn file_tools_share_guest_state_and_detect_concurrent_edits() {
        let directory = Temporary::new();
        let shared = SharedRootfs::new(fs::Rootfs::fixture());
        let mut access = shared.file_access(&directory.0).unwrap();
        let host = access.path("/tmp/absolute", true).unwrap();
        std::fs::write(&host, b"host edit").unwrap();
        assert_eq!(shared.read_file("/etc/value", 0, 64).unwrap(), b"abc");
        access.commit().unwrap();
        assert_eq!(shared.read_file("/etc/value", 0, 64).unwrap(), b"host edit");
        assert!(access.path("/etc/value", true).is_err());
        drop(access);
        assert!(!host.exists());

        let mut first = shared.file_access(&directory.0).unwrap();
        let mut second = shared.file_access(&directory.0).unwrap();
        std::fs::write(first.path("/etc/value", true).unwrap(), b"first").unwrap();
        std::fs::write(second.path("/etc/value", true).unwrap(), b"second").unwrap();
        second.commit().unwrap();
        assert!(first.commit().is_err());
        assert_eq!(shared.read_file("/etc/value", 2, 3).unwrap(), b"con");
        assert_eq!(shared.read_file("/etc/value", usize::MAX, 64).unwrap(), b"");
        assert!(shared.read_file("/etc/value", 0, 65537).is_err());
        let entries = shared.list_files("/tmp").unwrap();
        assert_eq!(entries.iter().find(|entry| entry.path == "/tmp/absolute").unwrap().mode & 0o170000, 0o120000);
    }

    #[test]
    fn file_metadata_mutations_obey_guest_paths_and_mount_permissions() {
        let shared = SharedRootfs::new(fs::Rootfs::fixture());
        shared.make_directory("/tmp/a/b", true).unwrap();
        shared.make_directory("/tmp/a/b", true).unwrap();
        assert!(shared.make_directory("/tmp/a/b", false).is_err());
        assert!(shared.make_directory("/etc/value/child", true).is_err());
        assert!(shared.make_directory("/tmp/invalid/child\0tail", true).is_err());
        assert!(shared.file_info("/tmp/invalid", false).is_err());
        assert!(shared.file_info("/etc/value\0ignored", true).is_err());
        shared.rename_file("/etc/value", "/tmp/a/b/value").unwrap();
        assert_eq!(shared.read_file("/tmp/a/b/value", 0, 64).unwrap(), b"abc");
        assert!(shared.remove_file("/tmp/a/b", true).is_err());
        assert!(shared.remove_file("/tmp/a/b/value", true).is_err());
        shared.remove_file("/tmp/a/b/value", false).unwrap();
        shared.remove_file("/tmp/a/b", true).unwrap();
        shared.remove_file("/tmp/absolute", false).unwrap();
        assert!(shared.file_info("/tmp/absolute", false).is_err());

        let mounted = Temporary::new();
        std::fs::write(mounted.0.join("value"), b"original").unwrap();
        let view = shared
            .with_mounts(&[crate::DirectoryMount { source: mounted.0.clone(), target: "/etc".into(), read_only: true, app_owned: false }])
            .unwrap();
        assert!(view.make_directory("/etc/new/child", true).is_err());
        assert!(view.remove_file("/etc/value", false).is_err());
        assert!(view.rename_file("/etc/value", "/etc/renamed").is_err());
        assert!(view.rename_file("/tmp/a", "/etc/new").is_err());
        assert_eq!(std::fs::read(mounted.0.join("value")).unwrap(), b"original");
        assert!(!mounted.0.join("new").exists());
    }

    #[test]
    fn file_tools_keep_session_mounts_and_read_only_policy() {
        let directory = Temporary::new();
        let mounted = Temporary::new();
        std::fs::write(mounted.0.join("value"), b"mounted").unwrap();
        let shared = SharedRootfs::new(fs::Rootfs::fixture());
        let view = shared
            .with_mounts(&[crate::DirectoryMount { source: mounted.0.clone(), target: "/etc".into(), read_only: true, app_owned: false }])
            .unwrap();
        assert_eq!(view.read_file("/etc/value", 0, 64).unwrap(), b"mounted");
        assert_eq!(shared.read_file("/etc/value", 0, 64).unwrap(), b"abc");
        let mut access = view.file_access(&directory.0).unwrap();
        assert!(access.path("/etc/value", true).is_err());
        assert_eq!(access.path("/etc/value", false).unwrap(), std::fs::canonicalize(mounted.0.join("value")).unwrap());
        assert_eq!(view.list_files("/").unwrap().iter().filter(|entry| entry.path == "/etc").count(), 1);
    }
}
