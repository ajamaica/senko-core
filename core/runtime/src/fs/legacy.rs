//! Import iOS fakefs without changing its data tree or trusting host inode types.
//! The platform exports a read-only, quiescent schema-3 metadata transaction.
use super::*;
use std::{collections::BTreeSet, fs::Metadata, time::SystemTime};

/// One canonical guest path from the legacy `paths JOIN stats` database.
/// The empty legacy root path must be normalized to `/` by the exporter.
#[derive(Clone, Debug)]
pub struct LegacyEntry {
    pub path: String,
    pub inode: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u32,
}
fn invalid(reason: &str) -> Error {
    Error::Io(format!("Legacy filesystem import failed: {reason}"))
}
fn io(error: std::io::Error) -> Error {
    invalid(&error.to_string())
}
fn time(value: std::io::Result<SystemTime>) -> [u64; 2] {
    value.ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or([0, 0], |d| [d.as_secs(), u64::from(d.subsec_nanos())])
}
type Identity = (bool, u64, u64);
struct Import<'a> {
    metadata: BTreeMap<&'a str, &'a LegacyEntry>,
    links: BTreeMap<Identity, usize>,
    seen: BTreeSet<String>,
    mount_paths: BTreeSet<String>,
    skipped_mounts: BTreeSet<String>,
}
impl Rootfs {
    /// Import Android's old directory layout, converting PRoot link2symlink
    /// chains back into virtual hardlinks. Only entries already imported from
    /// `source` are consulted; absolute sentinel targets never open host paths.
    pub fn import_android(source: &Path, budget: usize) -> std::result::Result<Self, Error> {
        let roots = [std::fs::canonicalize(source).map_err(io)?, std::path::absolute(source).map_err(io)?];
        let mut fs = Self::import(source, budget)?;
        let mut replacements = Vec::new();
        let mut hidden = BTreeSet::new();
        let links: Vec<_> = fs
            .names
            .iter()
            .filter(|(path, _)| !sentinel(path))
            .filter_map(|(path, id)| match &fs.nodes[*id].contents {
                Contents::Symlink(target) if sentinel(target) => Some((path.clone(), target.clone())),
                _ => None,
            })
            .collect();
        for (path, target) in &links {
            let intermediate = sentinel_target(&mut fs, &roots, path, target)?;
            let intermediate_id = *fs.names.get(&intermediate).ok_or_else(|| invalid("missing Android hardlink sentinel"))?;
            let Contents::Symlink(target) = fs.nodes[intermediate_id].contents.clone() else {
                return Err(invalid("invalid Android hardlink intermediate"));
            };
            let final_path = sentinel_target(&mut fs, &roots, &intermediate, &target)?;
            let suffix = final_path.strip_prefix(&format!("{intermediate}.")).ok_or_else(|| invalid("Android hardlink target mismatch"))?;
            if suffix.len() < 4 || !suffix.bytes().all(|byte| byte.is_ascii_digit()) || suffix.bytes().all(|byte| byte == b'0') {
                return Err(invalid("Android hardlink count"));
            }
            let final_id = *fs.names.get(&final_path).ok_or_else(|| invalid("missing Android hardlink data"))?;
            if matches!(fs.nodes[final_id].contents, Contents::Dir) {
                return Err(invalid("Android directory hardlink"));
            }
            replacements.push((path.clone(), final_id));
            hidden.insert(intermediate);
            hidden.insert(final_path);
        }
        for (path, id) in replacements {
            fs.names.insert(path, id);
        }
        // Retain unrecognized/orphan sentinel files for recovery. Only the two
        // validated implementation entries of an imported group disappear.
        for path in hidden {
            fs.names.remove(&path);
            fs.cookies.remove(&path);
            fs.unnamed_anywhere = true;
        }
        fs.dirty = true;
        Ok(fs)
    }
    /// Read a trusted, quiescent fakefs data tree and its metadata. Files absent
    /// from the database are preserved using host metadata; database rows absent
    /// from the tree are ignored. Conflicting hardlinks and malformed entries are errors.
    /// Neither success nor failure removes or rewrites anything in `source`.
    pub fn import_legacy(source: &Path, entries: &[LegacyEntry], budget: usize) -> std::result::Result<Self, Error> {
        Self::import_legacy_with_mounts(source, entries, &[], budget)
    }
    /// App-declared former mount symlinks become empty virtual mount points.
    /// Never follow their host targets. Their data remains in the host directories
    /// that the app reconnects after import; stale descendant metadata is omitted.
    pub fn import_legacy_with_mounts(
        source: &Path,
        entries: &[LegacyEntry],
        mounts: &[String],
        budget: usize,
    ) -> std::result::Result<Self, Error> {
        if entries.is_empty() || entries.len() > MAX_ENTRIES || mounts.len() > 128 {
            return Err(invalid("metadata entry count"));
        }
        if mounts.iter().any(|path| path == "/" || path.len() > 4096 || !store::valid_path(path)) {
            return Err(invalid("invalid former mount path"));
        }
        let mut import = Import {
            metadata: BTreeMap::new(),
            links: BTreeMap::new(),
            seen: BTreeSet::new(),
            mount_paths: mounts.iter().cloned().collect(),
            skipped_mounts: BTreeSet::new(),
        };
        for entry in entries {
            if !store::valid_path(&entry.path)
                || entry.path.len() > 4096
                || entry.mode & !0o177777 != 0
                || !matches!(entry.mode & 0o170000, 0o10000 | 0o20000 | 0o40000 | 0o60000 | 0o100000 | 0o120000 | 0o140000)
                || import.metadata.insert(&entry.path, entry).is_some()
            {
                return Err(invalid("invalid or duplicate metadata path/type"));
            }
        }
        if import.metadata.get("/").is_none_or(|entry| entry.mode & 0o170000 != 0o40000) {
            return Err(invalid("missing root metadata"));
        }
        let mut fs = Self {
            names: BTreeMap::new(),
            nodes: Vec::new(),
            cookies: BTreeMap::new(),
            next_cookie: 3,
            used: 0,
            budget,
            dirty: true,
            store: None,
            file_pages: BTreeMap::new(),
            mounts: mounts::Mounts::default(),
            leases: BTreeMap::new(),
            index: RefCell::new(None),
            generated: BTreeMap::new(),
            unnamed: Vec::new(),
            unnamed_anywhere: false,
        };
        // Metadata rows without data are ignored, as iSH ignored them: real installs
        // keep rows for files deleted on disk and for host paths of old mounts.
        import.visit(&mut fs, source, "/", 0)?;
        Ok(fs)
    }
}
fn sentinel(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|name| name.starts_with(".l2s.") || name.starts_with(".proot.l2s."))
}
fn sentinel_target(fs: &mut Rootfs, roots: &[std::path::PathBuf; 2], from: &str, target: &str) -> std::result::Result<String, Error> {
    let target_path = Path::new(target);
    let guest = if target_path.is_absolute() {
        let relative = roots
            .iter()
            .find_map(|root| target_path.strip_prefix(root).ok())
            .ok_or_else(|| invalid("Android hardlink points outside legacy root"))?;
        if relative.components().any(|part| !matches!(part, std::path::Component::Normal(_))) {
            return Err(invalid("noncanonical Android hardlink target"));
        }
        format!("/{}", relative.to_str().ok_or_else(|| invalid("Android hardlink encoding"))?)
    } else {
        target.to_owned()
    };
    let parent = from.rsplit_once('/').map_or("/", |(parent, _)| if parent.is_empty() { "/" } else { parent });
    fs.resolve(parent, &guest, false, false).map_err(|_| invalid("unresolved Android hardlink target"))
}
impl Import<'_> {
    fn visit(&mut self, fs: &mut Rootfs, host: &Path, guest: &str, depth: usize) -> std::result::Result<(), Error> {
        if depth > 64 || guest.len() > 4096 || fs.names.len() >= MAX_ENTRIES {
            return Err(invalid("tree bounds"));
        }
        let metadata = std::fs::symlink_metadata(host).map_err(io)?;
        let legacy = self.metadata.get(guest).copied();
        let (mode, uid, gid, rdev) = if let Some(entry) = legacy {
            (entry.mode, entry.uid, entry.gid, entry.rdev)
        } else {
            #[cfg(unix)]
            let (mode, rdev) = {
                use std::os::unix::fs::MetadataExt;
                // Host special device numbers are not Linux device numbers. An
                // untracked special inode needs explicit metadata to migrate.
                if !metadata.is_file() && !metadata.is_dir() && !metadata.file_type().is_symlink() {
                    return Err(invalid("untracked host special inode"));
                }
                (metadata.mode(), 0)
            };
            #[cfg(not(unix))]
            let (mode, rdev) = (
                if metadata.is_dir() {
                    0o40755
                } else if metadata.file_type().is_symlink() {
                    0o120777
                } else {
                    0o100644
                },
                0,
            );
            (mode, 0, 0, rdev)
        };
        let kind = mode & 0o170000;
        let identity = if let Some(entry) = legacy {
            (true, 0, entry.inode)
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                (false, metadata.dev(), metadata.ino())
            }
            #[cfg(not(unix))]
            {
                (false, 0, fs.nodes.len() as u64)
            }
        };
        let existing = self.links.get(&identity).copied();
        if existing.is_some() && kind == 0o40000 {
            return Err(invalid("directory hardlink"));
        }
        let mount_placeholder =
            self.mount_paths.contains(guest) && metadata.file_type().is_symlink() && legacy.is_some() && matches!(kind, 0o40000 | 0o100000);
        if mount_placeholder {
            self.skipped_mounts.insert(guest.into());
        }
        let contents = match kind {
            0o40000 if mount_placeholder => Contents::Dir,
            0o100000 if mount_placeholder => Contents::File(Data::empty()),
            0o40000 if metadata.is_dir() => Contents::Dir,
            0o100000 if metadata.is_file() => match super::data::import_objects() {
                // A persistent store's first import streams to disk, never into memory.
                Some(objects) => {
                    Contents::File(Data::Stored(Arc::new(super::data::store_file(&objects, host, metadata.len()).map_err(io)?)))
                }
                None => {
                    let limit = if existing.is_some() { fs.budget } else { fs.budget.saturating_sub(fs.used) };
                    Contents::File(read_file(host, &metadata, limit)?.into())
                }
            },
            0o120000 => {
                let target = if metadata.file_type().is_symlink() {
                    std::fs::read_link(host).map_err(io)?.into_os_string().into_string().map_err(|_| invalid("symlink encoding"))?
                } else if metadata.is_file() {
                    String::from_utf8(read_file(host, &metadata, 4096)?).map_err(|_| invalid("symlink encoding"))?
                } else {
                    return Err(invalid("symlink host type"));
                };
                if target.is_empty() || target.len() > 4096 || target.contains('\0') {
                    return Err(invalid("symlink target"));
                }
                Contents::Symlink(target)
            }
            0o10000 | 0o20000 | 0o60000 | 0o140000 if !metadata.is_dir() && !metadata.file_type().is_symlink() => Contents::Special(rdev),
            _ => return Err(invalid(&format!("host and guest types disagree: {guest}"))),
        };
        let node =
            Node { contents, mode, uid, gid, mtime: time(metadata.modified()), atime: time(metadata.accessed()), ctime: now(), links: 0 };
        if let Some(id) = existing {
            let previous = &fs.nodes[id];
            if previous.contents != node.contents || previous.mode != mode || previous.uid != uid || previous.gid != gid {
                return Err(invalid(&format!("conflicting hardlink data or metadata: {guest}")));
            }
            fs.names.insert(guest.into(), id);
            fs.cookies.insert(guest.into(), fs.next_cookie);
            fs.next_cookie += 1;
        } else {
            if let Contents::File(data) = &node.contents {
                fs.used += data.resident();
            }
            let id = fs.insert(guest.into(), node).map_err(|_| invalid("entry budget"))?;
            self.links.insert(identity, id);
        }
        self.seen.insert(guest.into());
        if kind == 0o40000 && !mount_placeholder {
            let mut entries =
                std::fs::read_dir(host).map_err(io)?.take(MAX_ENTRIES + 1).collect::<std::io::Result<Vec<_>>>().map_err(io)?;
            if entries.len() > MAX_ENTRIES {
                return Err(invalid("directory entry bounds"));
            }
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let name = entry.file_name().into_string().map_err(|_| invalid("path encoding"))?;
                if name.len() > 255 {
                    return Err(invalid("name length"));
                }
                let path = format!("{}/{name}", guest.trim_end_matches('/'));
                self.visit(fs, &entry.path(), &path, depth + 1)?;
            }
        }
        Ok(())
    }
}
fn read_file(path: &Path, metadata: &Metadata, limit: usize) -> std::result::Result<Vec<u8>, Error> {
    if metadata.len() > limit as u64 {
        return Err(invalid("byte budget"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(io)?.take(metadata.len() + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() as u64 != metadata.len() {
        return Err(invalid("source changed while importing"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };
    struct Fixture {
        path: PathBuf,
        entries: Vec<LegacyEntry>,
    }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!("senko-legacy-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&path).unwrap();
            std::fs::create_dir(path.join("data")).unwrap();
            std::fs::create_dir(path.join("data/dir")).unwrap();
            for (name, bytes) in
                [("dir/value", "saved"), ("hard", "saved"), ("link", "dir/value"), ("untracked", "user"), ("zero", ""), ("fifo", "")]
            {
                std::fs::write(path.join("data").join(name), bytes).unwrap();
            }
            let entries = [
                ("/", 1, 0o40755, 0),
                ("/dir", 2, 0o40750, 0),
                ("/dir/value", 3, 0o100751, 0),
                ("/hard", 3, 0o100751, 0),
                ("/link", 4, 0o120777, 0),
                ("/zero", 5, 0o20666, 0x105),
                ("/fifo", 6, 0o10600, 0),
            ]
            .into_iter()
            .map(|(path, inode, mode, rdev)| LegacyEntry { path: path.into(), inode, mode, uid: 123, gid: 456, rdev })
            .collect();
            Self { path, entries }
        }
        fn import(&self) -> std::result::Result<Rootfs, Error> {
            Rootfs::import_legacy(&self.path.join("data"), &self.entries, 9)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
    #[test]
    #[cfg(unix)]
    fn declared_old_mounts_are_placeholders_without_following_host_links() {
        let mut fixture = Fixture::new();
        let outside = fixture.path.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret"), vec![42; 1024]).unwrap();
        std::os::unix::fs::symlink(&outside, fixture.path.join("data/mounted")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), fixture.path.join("data/dns")).unwrap();
        for (path, inode, mode) in [("/mounted", 100, 0o40755), ("/mounted/secret", 101, 0o100644), ("/dns", 102, 0o100644)] {
            fixture.entries.push(LegacyEntry { path: path.into(), inode, mode, uid: 0, gid: 0, rdev: 0 });
        }
        assert!(fixture.import().is_err()); // No implicit host-link allowance.
        let mut fs =
            Rootfs::import_legacy_with_mounts(&fixture.path.join("data"), &fixture.entries, &["/mounted".into(), "/dns".into()], 9)
                .unwrap();
        let mount = fs.lookup("/", "/mounted", false).unwrap();
        assert!(matches!(fs.nodes[mount].contents, Contents::Dir));
        assert_eq!(fs.lookup("/", "/mounted/secret", true), Err(ENOENT));
        let dns = fs.lookup("/", "/dns", false).unwrap();
        assert!(matches!(&fs.nodes[dns].contents, Contents::File(data) if data.len() == 0));
        assert_eq!(std::fs::read(outside.join("secret")).unwrap(), vec![42; 1024]);
        assert_eq!(std::fs::read_link(fixture.path.join("data/mounted")).unwrap(), outside);
        assert!(Rootfs::import_legacy_with_mounts(&fixture.path.join("data"), &fixture.entries, &["/".into()], 9).is_err());
        // Declaring an ordinary data directory must still import all its files.
        let plain = Fixture::new();
        let mut fs = Rootfs::import_legacy_with_mounts(&plain.path.join("data"), &plain.entries, &["/dir".into()], 9).unwrap();
        assert!(fs.lookup("/", "/dir/value", true).is_ok());
    }

    #[test]
    #[cfg(unix)]
    fn android_sentinels_become_hardlinks_without_following_host_paths() {
        let fixture = Fixture::new();
        let source = fixture.path.join("data");
        let intermediate = source.join(".l2s.package0001");
        let final_path = source.join(".l2s.package0001.0002");
        std::fs::write(&final_path, b"package").unwrap();
        std::os::unix::fs::symlink(&final_path, &intermediate).unwrap();
        std::os::unix::fs::symlink(&intermediate, source.join("one")).unwrap();
        std::os::unix::fs::symlink(&intermediate, source.join("two")).unwrap();
        std::fs::write(source.join(".l2s.orphan"), b"keep").unwrap();
        let store = fixture.path.join("store");
        let mut fs = Rootfs::persistent_with(&store, 4096, || Rootfs::import_android(&source, 4096)).unwrap();
        let id = fs.lookup("/", "/one", false).unwrap();
        assert_eq!(fs.lookup("/", "/two", false), Ok(id));
        assert_eq!(fs.nlink(id), 2);
        assert!(matches!(fs.nodes[id].contents, Contents::File(_)));
        assert_eq!(fs.lookup("/", "/.l2s.package0001", false), Err(ENOENT));
        assert_eq!(fs.lookup("/", "/.l2s.package0001.0002", false), Err(ENOENT));
        assert_eq!(fs.file_at("/.l2s.orphan", false).unwrap(), b"keep");
        fs.write(id, 0, b"changed").unwrap();
        fs.checkpoint().unwrap();
        drop(fs);
        let mut fs = Rootfs::persistent_with(&store, 4096, || panic!("source must not be needed")).unwrap();
        assert_eq!(fs.file_at("/two", true).unwrap(), b"changed");
        assert_eq!(std::fs::read(&final_path).unwrap(), b"package");
        drop(fs);
        std::fs::remove_file(&intermediate).unwrap();
        std::os::unix::fs::symlink(fixture.path.join(".l2s.outside0001.0002"), &intermediate).unwrap();
        assert!(Rootfs::import_android(&source, 4096).is_err());
        std::fs::remove_file(&intermediate).unwrap();
        std::fs::write(&intermediate, b"not a symlink").unwrap();
        assert!(Rootfs::import_android(&source, 4096).is_err());
        std::fs::remove_file(&intermediate).unwrap();
        assert!(Rootfs::import_android(&source, 4096).is_err());
    }
    #[test]
    fn fakefs_types_ownership_links_untracked_data_and_restart_survive() {
        let fixture = Fixture::new();
        let store = fixture.path.join("store");
        let mut fs = Rootfs::persistent_with(&store, 9, || fixture.import()).unwrap();
        let id = fs.lookup("/", "/dir/value", true).unwrap();
        assert_eq!(fs.lookup("/", "/hard", true), Ok(id));
        assert_eq!(fs.lookup("/", "/link", true), Ok(id));
        assert_eq!((fs.nodes[id].mode, fs.nodes[id].uid, fs.nodes[id].gid), (0o100751, 123, 456));
        assert_eq!(fs.nlink(id), 2);
        assert_eq!(fs.used, 0); // Imported data stays in store objects, outside the memory budget.
        let zero = fs.lookup("/", "/zero", false).unwrap();
        assert_eq!(fs.nodes[zero].device(), Some(0x105));
        assert!(fs.open("/", "/zero", 2, 0).is_ok());
        assert_eq!(fs.open("/", "/fifo", 0, 0), Err(-6));
        fs.write(id, 0, b"new!!").unwrap();
        fs.checkpoint().unwrap();
        drop(fs);
        let mut fs = Rootfs::persistent_with(&store, 9, || panic!("must not reimport an existing store")).unwrap();
        assert_eq!(fs.file_at("/hard", true).unwrap(), b"new!!");
        assert_eq!(fs.file_at("/untracked", true).unwrap(), b"user");
        let zero = fs.lookup("/", "/zero", false).unwrap();
        assert_eq!(fs.nodes[zero].device(), Some(0x105));
        assert_eq!(std::fs::read(fixture.path.join("data/dir/value")).unwrap(), b"saved");
        assert_eq!(std::fs::read(fixture.path.join("data/link")).unwrap(), b"dir/value");
    }
    #[test]
    fn invalid_or_inconsistent_migrations_never_publish_a_store() {
        for case in 0..8 {
            let mut fixture = Fixture::new();
            match case {
                0 => fixture.entries[1].path = "/../dir".into(),
                1 => fixture.entries[1].path = "relative".into(),
                2 => fixture.entries[1].inode = 1,
                3 => fixture.entries[3].uid = 999,
                4 => {
                    std::fs::write(fixture.path.join("data/hard"), b"other").unwrap();
                }
                5 => {
                    std::fs::write(fixture.path.join("data/link"), b"bad\0target").unwrap();
                }
                6 => fixture.entries[1].mode = 0o100644,
                7 => fixture.entries.push(fixture.entries[0].clone()),
                _ => unreachable!(),
            }
            let store = fixture.path.join("store");
            assert!(Rootfs::persistent_with(&store, 9, || fixture.import()).is_err(), "case {case}");
            assert!(!store.join("rootfs.bin").exists());
            assert_eq!(std::fs::read(fixture.path.join("data/dir/value")).unwrap(), b"saved");
        }
        let fixture = Fixture::new();
        assert!(Rootfs::import_legacy(&fixture.path.join("data"), &fixture.entries, 8).is_err());
        // Rows for files iSH deleted on disk (or old host mount paths) are skipped.
        let mut fixture = Fixture::new();
        let mut stale = fixture.entries[1].clone();
        stale.path = "/deleted-on-disk".into();
        stale.inode = 424242;
        fixture.entries.push(stale);
        let mut fs = Rootfs::persistent_with(&fixture.path.join("store"), 9, || fixture.import()).unwrap();
        assert_eq!(fs.lookup("/", "/deleted-on-disk", false), Err(-2));
        assert_eq!(fs.file_at("/dir/value", true).unwrap(), b"saved");
    }
}
