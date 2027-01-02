//! Private native-file staging for the content-addressed base filesystem.
//! Changes are validated against the original guest view before one publication.
use super::*;
use std::{collections::BTreeSet, os::unix::fs::DirBuilderExt, path::PathBuf};

struct Export {
    guest: String,
    baseline: BTreeMap<String, (usize, Node)>,
    writable: BTreeSet<String>,
}
pub(crate) struct Transfer {
    root: PathBuf,
    directory: host::HostDirectory,
    exports: Vec<Export>,
    original_ids: BTreeMap<host::Identity, usize>,
    links: BTreeMap<usize, String>,
    pins: BTreeMap<usize, Rc<InodeLease>>,
    /// Private hardlinks to every staged file, outside the staged tree. They keep the
    /// staged inodes allocated, so a host that reuses a deleted file's inode number at
    /// once (Linux) cannot make a new file look like an original one.
    held: PathBuf,
    held_count: usize,
    // Android app sandboxes can reject hardlinks even within the app's own data.
    // Open handles also keep an unlinked inode allocated until this transfer ends.
    held_files: Vec<host::PinnedFile>,
}
fn below(root: &str, path: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|suffix| suffix.starts_with('/'))
}
fn io(error: impl std::fmt::Display) -> Error {
    Error::Io(error.to_string())
}
fn guest_error(errno: i64) -> Error {
    io(format!("Native file access failed: {errno}"))
}
impl Transfer {
    pub fn new(parent: &Path) -> std::result::Result<Self, Error> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if !std::fs::symlink_metadata(parent).map_err(io)?.is_dir() {
            return Err(io("Native staging parent must be a trusted directory"));
        }
        let parent = std::fs::canonicalize(parent).map_err(io)?;
        let root = parent.join(format!("job-{}-{}-{}", std::process::id(), now()[0], NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::DirBuilder::new().mode(0o700).create(&root).map_err(io)?;
        let directory = host::HostDirectory::open(&root).map_err(guest_error)?;
        let held = root.with_extension("held");
        std::fs::DirBuilder::new().mode(0o700).create(&held).map_err(io)?;
        Ok(Self {
            root,
            directory,
            exports: Vec::new(),
            original_ids: BTreeMap::new(),
            links: BTreeMap::new(),
            pins: BTreeMap::new(),
            held,
            held_count: 0,
            held_files: Vec::new(),
        })
    }
}
impl Drop for Transfer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
        let _ = std::fs::remove_dir_all(&self.held);
    }
}
impl Rootfs {
    fn base_tree(&self, root: &str) -> std::result::Result<BTreeMap<String, (usize, Node)>, Error> {
        if root == "/" || self.mounts_intersect(root) {
            return Err(io("Native staging must select a base subtree without session mounts"));
        }
        Ok(self
            .names
            .iter()
            .filter(|(path, _)| below(root, path))
            .map(|(path, id)| (path.clone(), (*id, self.nodes[*id].clone())))
            .collect())
    }
    pub(crate) fn stage_native(&mut self, transfer: &mut Transfer, path: &str, write: bool) -> std::result::Result<PathBuf, Error> {
        let destination = transfer.root.join(&path[1..]);
        if let Some(export) = transfer.exports.iter_mut().find(|export| below(&export.guest, path)) {
            if write {
                export.writable.insert(path.into());
            }
            return Ok(destination);
        }
        if transfer.exports.len() >= 64 {
            return Err(Error::Limit("native file exports"));
        }
        let baseline = self.base_tree(path)?;
        if baseline.values().any(|(_, node)| !matches!(node.contents, Contents::File(_) | Contents::Dir)) {
            return Err(io("Native directory staging requires regular files and directories; resolve linked files individually"));
        }
        for (id, node) in baseline.values() {
            if transfer.exports.iter().flat_map(|export| export.baseline.values()).any(|(old_id, old)| id == old_id && node != old) {
                return Err(io("Guest inode changed during native staging"));
            }
        }
        let mut writable = if write { BTreeSet::from([path.into()]) } else { BTreeSet::new() };
        for export in transfer.exports.iter().filter(|export| below(path, &export.guest)) {
            if self.base_tree(&export.guest)? != export.baseline {
                return Err(io("Guest files changed during native staging"));
            }
            writable.extend(export.writable.iter().cloned());
        }
        let exported: BTreeSet<_> = transfer.pins.keys().chain(baseline.values().map(|(id, _)| id)).copied().collect();
        let bytes: usize =
            exported.iter().map(|id| if let Contents::File(data) = &self.nodes[*id].contents { data.len() } else { 0 }).sum();
        if bytes > self.budget || exported.len() > MAX_ENTRIES {
            return Err(Error::Limit("native staging bytes or entries"));
        }
        let mut created = Vec::new();
        let result = (|| {
            let parent = path[1..].rsplit_once('/').map_or("", |(parent, _)| parent);
            transfer.directory.staging_dirs(parent, &mut created).map_err(guest_error)?;
            let mut links = transfer.links.clone();
            let new: Vec<_> =
                baseline.iter().filter(|(guest, _)| !transfer.exports.iter().any(|export| below(&export.guest, guest))).collect();
            for (guest, (id, node)) in &new {
                let relative = &guest[1..];
                match &node.contents {
                    Contents::Dir => transfer.directory.staging_dirs(relative, &mut created).map_err(guest_error)?,
                    Contents::File(data) => {
                        let linked = links.get(id).is_some_and(|existing| transfer.directory.hardlink(existing, relative).is_ok());
                        if !linked {
                            transfer.directory.create(relative, &Contents::File(Data::empty()), 0o100600).map_err(guest_error)?;
                        }
                        created.push((relative.to_owned(), false));
                        if !linked {
                            // Copy in chunks so a large stored file is never loaded whole.
                            let mut chunk = vec![0; 1 << 16];
                            let mut offset = 0;
                            while offset < data.len() {
                                let filled = data.read_at(offset, &mut chunk).map_err(guest_error)?;
                                let mut written = 0;
                                while written < filled {
                                    let count = transfer
                                        .directory
                                        .write(relative, offset + written, &chunk[written..filled])
                                        .map_err(guest_error)?;
                                    if count == 0 {
                                        return Err(io("Native staging write made no progress"));
                                    }
                                    written += count;
                                }
                                offset += filled;
                            }
                        }
                        links.insert(*id, relative.to_owned());
                    }
                    _ => unreachable!(),
                }
            }
            let snapshot = transfer.directory.snapshot(&transfer.root, Some(self.budget), None).map_err(guest_error)?;
            for (guest, (id, _)) in new {
                let (identity, node) = snapshot.entries.get(&guest[1..]).ok_or_else(|| io("Native staging changed during export"))?;
                if matches!(node.contents, Contents::File(_)) && !transfer.original_ids.contains_key(identity) {
                    transfer.held_count += 1;
                    match std::fs::hard_link(transfer.root.join(&guest[1..]), transfer.held.join(transfer.held_count.to_string())) {
                        Ok(()) => {}
                        Err(error) if matches!(error.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::Unsupported) => {
                            // pin uses the directory-relative, identity-checked open;
                            // a replaced path must not be retained as the old inode.
                            transfer.held_files.push(transfer.directory.pin(&guest[1..], false).map_err(guest_error)?);
                        }
                        Err(error) => return Err(io(error)),
                    }
                }
                transfer.original_ids.insert(*identity, *id);
                transfer.pins.entry(*id).or_insert(self.pin(*id, false).map_err(guest_error)?);
            }
            transfer.links = links;
            transfer.exports.retain(|export| !below(path, &export.guest));
            transfer.exports.push(Export { guest: path.into(), baseline, writable });
            Ok(destination)
        })();
        if result.is_err() {
            for (relative, directory) in created.into_iter().rev() {
                let _ = transfer.directory.unlink(&relative, directory);
            }
        }
        result
    }
    pub(crate) fn commit_native(&mut self, transfer: &mut Transfer) -> std::result::Result<(), Error> {
        if transfer.exports.iter().all(|export| export.writable.is_empty()) {
            return Ok(());
        }
        let mut updates = BTreeMap::new();
        let mut removed = BTreeSet::new();
        let mut changed = false;
        let snapshot = transfer.directory.snapshot(&transfer.root, Some(self.budget), None).map_err(guest_error)?;
        for export in transfer.exports.iter().filter(|export| !export.writable.is_empty()) {
            let current = self.base_tree(&export.guest)?;
            if current != export.baseline {
                return Err(io("Guest files changed while a native command was using them"));
            }
            for path in export.baseline.keys().filter(|path| export.writable.iter().any(|root| below(root, path))) {
                removed.insert(path.clone());
            }
            for (relative, (identity, node)) in &snapshot.entries {
                let guest = format!("/{relative}");
                let mut node = node.clone();
                if !export.writable.iter().any(|root| below(root, &guest)) {
                    continue;
                }
                // An identity only names an original node of the same kind (a directory
                // never takes over a file's inode, whatever the host reused).
                let original = transfer
                    .original_ids
                    .get(identity)
                    .copied()
                    .filter(|id| matches!(self.nodes[*id].contents, Contents::Dir) == matches!(node.contents, Contents::Dir));
                if let Some(id) = original {
                    let before = &self.nodes[id];
                    node.mode = before.mode;
                    node.uid = before.uid;
                    node.gid = before.gid;
                    // Staging permissions are private host permissions, not guest metadata.
                    if node.contents == before.contents {
                        node = before.clone();
                    }
                } else {
                    node.mode = match node.contents {
                        Contents::Dir => 0o40755,
                        Contents::File(_) => 0o100644,
                        Contents::Symlink(_) => 0o120777,
                        _ => return Err(io("Native output contains unsupported special files")),
                    };
                }
                if export.baseline.get(&guest).is_none_or(|(id, before)| Some(*id) != original || before != &node) {
                    changed = true;
                }
                removed.remove(&guest);
                updates.insert(guest, (*identity, original, node));
            }
        }
        if !changed && removed.is_empty() {
            return Ok(());
        }
        // Hosts that deny hardlinks stage aliases as independent copies. Select
        // one edit per guest inode before publication, so an unchanged copy
        // cannot undo it and incompatible edits cannot silently overwrite it.
        let mut edited: BTreeMap<usize, Node> = BTreeMap::new();
        for (_, original, node) in updates.values() {
            if let Some(id) = original {
                if node.contents == self.nodes[*id].contents {
                    continue;
                }
                if let Some(previous) = edited.get(id) {
                    if previous.contents != node.contents {
                        return Err(io("Conflicting edits to staged guest hardlinks"));
                    }
                } else {
                    edited.insert(*id, node.clone());
                }
            }
        }
        for (_, original, node) in updates.values_mut() {
            if let Some(selected) = original.and_then(|id| edited.get(&id)) {
                *node = selected.clone();
            }
        }
        let mut names = self.names.clone();
        let mut nodes = self.nodes.clone();
        let mut cookies = self.cookies.clone();
        let mut next_cookie = self.next_cookie;
        for path in &removed {
            names.remove(path);
            cookies.remove(path);
        }
        let mut identities = BTreeMap::new();
        let mut changed_ids = BTreeSet::new();
        // Assign new inodes before reclaiming old nodes. Publication remains atomic;
        // capacity failures leave the live tree and the staging files untouched.
        let mut free = self.mounts.free.clone();
        for (path, (identity, original, node)) in updates {
            let id = if let Some(id) = identities.get(&identity) {
                *id
            } else if let Some(id) = original {
                id
            } else if let Some(id) = free.pop() {
                id
            } else {
                if nodes.len() >= MAX_ENTRIES {
                    return Err(Error::Limit("native output inodes"));
                }
                let id = nodes.len();
                nodes.push(Node::new(Contents::Dir, 0o40755));
                id
            };
            identities.insert(identity, id);
            nodes[id] = node;
            changed_ids.insert(id);
            if names.get(&path) != Some(&id) {
                cookies.insert(path.clone(), next_cookie);
                next_cookie += 1;
            }
            names.insert(path, id);
        }
        let structural: Vec<_> = names
            .iter()
            .filter(|(path, id)| self.names.get(*path) != Some(id))
            .map(|(path, _)| path)
            .chain(self.names.keys().filter(|path| !names.contains_key(*path)))
            .collect();
        for path in structural {
            let parent = path.rsplit_once('/').map_or("/", |(parent, _)| if parent.is_empty() { "/" } else { parent });
            if let Some(id) = names.get(parent) {
                nodes[*id].mtime = now();
                nodes[*id].ctime = nodes[*id].mtime;
            }
        }
        if names.len() > MAX_ENTRIES {
            return Err(Error::Limit("native output entries"));
        }
        let named: BTreeSet<_> = names.values().copied().collect();
        let mut released = Vec::new();
        for (id, node) in nodes.iter_mut().enumerate() {
            if named.contains(&id) || free.contains(&id) || self.mounts.owners.contains_key(&id) {
                continue;
            }
            let own_pin = usize::from(transfer.pins.contains_key(&id));
            if self.leases.get(&id).is_some_and(|lease| lease.strong_count() > own_pin) {
                continue;
            }
            *node = Node::new(Contents::File(Data::empty()), 0o100600);
            free.push(id);
            released.push(id);
        }
        let used: usize = nodes.iter().map(Node::contents_len).sum();
        if used > self.budget {
            return Err(Error::Limit("native output bytes"));
        }
        transfer.pins.clear();
        self.names = names;
        self.nodes = nodes;
        self.cookies = cookies;
        self.next_cookie = next_cookie;
        self.invalidate_index();
        self.unnamed_anywhere = true;
        self.used = used;
        self.mounts.free = free;
        self.dirty = true;
        for id in released {
            self.leases.remove(&id);
            self.generated.remove(&id);
            self.file_pages.retain(|(node, _), _| *node != id);
        }
        for id in changed_ids {
            self.refresh_file_pages(id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Parent(PathBuf);
    impl Parent {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!("senko-transfer-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Parent {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn read(fs: &mut Rootfs, path: &str) -> Vec<u8> {
        fs.file_at(path, true).unwrap().to_vec()
    }
    #[test]
    fn expanding_native_directory_exports_preserves_previously_returned_paths() {
        let parent = Parent::new();
        let mut fs = Rootfs::fixture();
        let mut transfer = Transfer::new(&parent.0).unwrap();
        let file = fs.stage_native(&mut transfer, "/etc/value", false).unwrap();
        let directory = fs.stage_native(&mut transfer, "/etc", true).unwrap();
        assert_eq!(file, directory.join("value"));
        std::fs::write(&file, b"expanded").unwrap();
        std::fs::write(directory.join("new"), b"created").unwrap();
        let other = fs.stage_native(&mut transfer, "/tmp/other", true).unwrap();
        std::fs::write(other, b"separate").unwrap();
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/etc/value"), b"expanded");
        assert_eq!(read(&mut fs, "/etc/new"), b"created");
        assert_eq!(read(&mut fs, "/tmp/other"), b"separate");
    }
    #[test]
    fn native_staging_updates_hardlinks_but_atomic_replacement_preserves_open_file() {
        let parent = Parent::new();
        let mut fs = Rootfs::fixture();
        fs.hardlink("/", "/etc/value", "/", "/etc/hard", false).unwrap();
        let old = fs.lookup("/", "/etc/value", true).unwrap();
        let pin = fs.pin(old, false).unwrap();
        let pages = fs.map_readonly_file(old, 0, 4096).unwrap();
        let mut transfer = Transfer::new(&parent.0).unwrap();
        let path = fs.stage_native(&mut transfer, "/etc", true).unwrap();
        std::fs::write(path.join("value"), b"in place").unwrap();
        assert_eq!(std::fs::read(path.join("hard")).unwrap(), b"in place");
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/etc/hard"), b"in place");
        assert_eq!(fs.lookup("/", "/etc/value", true).unwrap(), old);
        assert_eq!(&pages[0].bytes.borrow()[..8], b"in place");
        drop(transfer);
        let mut transfer = Transfer::new(&parent.0).unwrap();
        let path = fs.stage_native(&mut transfer, "/etc", true).unwrap();
        std::fs::write(path.join("next"), b"replacement").unwrap();
        std::fs::rename(path.join("next"), path.join("value")).unwrap();
        std::fs::remove_file(path.join("hard")).unwrap();
        std::fs::create_dir(path.join("created")).unwrap();
        std::fs::write(path.join("created/file"), b"new").unwrap();
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/etc/value"), b"replacement");
        assert_eq!(read(&mut fs, "/etc/created/file"), b"new");
        assert_eq!(fs.lookup("/", "/etc/hard", true), Err(ENOENT));
        assert_ne!(fs.lookup("/", "/etc/value", true).unwrap(), old);
        assert_eq!(fs.file(old).unwrap(), b"in place");
        drop(pin);
        drop(pages);
        drop(transfer);
        assert_eq!(std::fs::read_dir(&parent.0).unwrap().count(), 0);
    }
    fn copied_alias_fixture() -> (Parent, Rootfs, Transfer, PathBuf, PathBuf) {
        let parent = Parent::new();
        let mut fs = Rootfs::fixture();
        fs.hardlink("/", "/etc/value", "/", "/etc/alias-a", false).unwrap();
        fs.hardlink("/", "/etc/value", "/", "/etc/alias-b", false).unwrap();
        let mut transfer = Transfer::new(&parent.0).unwrap();
        let first = fs.stage_native(&mut transfer, "/etc/alias-a", true).unwrap();
        let removed = fs.stage_native(&mut transfer, "/etc/alias-b", true).unwrap();
        // Removing the most recently exported alias makes the next export use
        // the copy fallback. The first host inode is still live at alias-a.
        std::fs::remove_file(removed).unwrap();
        let copied = fs.stage_native(&mut transfer, "/etc/value", true).unwrap();
        (parent, fs, transfer, first, copied)
    }
    #[test]
    fn native_copied_hardlink_preserves_an_edit_over_an_unchanged_alias() {
        let (parent, mut fs, mut transfer, first, _copied) = copied_alias_fixture();
        std::fs::write(first, b"edited").unwrap();
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/etc/value"), b"edited");
        assert_eq!(read(&mut fs, "/etc/alias-a"), b"edited");
        assert_eq!(fs.lookup("/", "/etc/alias-b", true), Err(ENOENT));
        drop(transfer);
        assert_eq!(std::fs::read_dir(&parent.0).unwrap().count(), 0);
    }
    #[test]
    fn native_copied_hardlink_rejects_conflicting_edits_before_publication() {
        let (_parent, mut fs, mut transfer, first, copied) = copied_alias_fixture();
        std::fs::write(first, b"first edit").unwrap();
        std::fs::write(copied, b"second edit").unwrap();
        assert!(fs.commit_native(&mut transfer).is_err());
        for path in ["/etc/value", "/etc/alias-a", "/etc/alias-b"] {
            assert_eq!(read(&mut fs, path), b"abc");
        }
    }
    #[test]
    fn native_copied_hardlink_accepts_matching_edits() {
        let (_parent, mut fs, mut transfer, first, copied) = copied_alias_fixture();
        std::fs::write(first, b"same edit").unwrap();
        std::fs::write(copied, b"same edit").unwrap();
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/etc/value"), b"same edit");
        assert_eq!(read(&mut fs, "/etc/alias-a"), b"same edit");
    }
    #[test]
    fn native_staging_checks_all_conflicts_and_capacity_before_publication() {
        let parent = Parent::new();
        let mut fs = Rootfs::fixture();
        let mut transfer = Transfer::new(&parent.0).unwrap();
        let a = fs.stage_native(&mut transfer, "/etc/value", true).unwrap();
        let b = fs.stage_native(&mut transfer, "/tmp/new", true).unwrap();
        std::fs::write(&a, b"native").unwrap();
        std::fs::write(&b, b"created").unwrap();
        let id = fs.lookup("/", "/etc/value", true).unwrap();
        fs.write(id, 0, b"guest").unwrap();
        assert!(fs.commit_native(&mut transfer).is_err());
        assert_eq!(read(&mut fs, "/etc/value"), b"guest");
        assert_eq!(fs.lookup("/", "/tmp/new", true), Err(ENOENT));
        drop(transfer);
        let mut transfer = Transfer::new(&parent.0).unwrap();
        let a = fs.stage_native(&mut transfer, "/etc/value", true).unwrap();
        let b = fs.stage_native(&mut transfer, "/tmp/new", true).unwrap();
        std::fs::write(&a, b"native").unwrap();
        std::fs::write(&b, vec![b'x'; 5000]).unwrap();
        assert!(fs.commit_native(&mut transfer).is_err());
        assert_eq!(read(&mut fs, "/etc/value"), b"guest");
        assert_eq!(fs.lookup("/", "/tmp/new", true), Err(ENOENT));
        std::fs::write(&b, b"fits").unwrap();
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/etc/value"), b"native");
        assert_eq!(read(&mut fs, "/tmp/new"), b"fits");
    }
    #[test]
    fn a_native_commit_counts_only_the_bytes_held_in_memory() {
        let (parent, stored) = (Parent::new(), Parent::new());
        let source = stored.0.join("source");
        std::fs::create_dir_all(source.join("work")).unwrap();
        // Saved files that together are larger than the whole memory budget.
        std::fs::write(source.join("a"), vec![1; 3000]).unwrap();
        std::fs::write(source.join("b"), vec![2; 3000]).unwrap();
        let mut fs = Rootfs::persistent(&source, &stored.0.join("store"), 4096).unwrap();
        fs.rest();
        assert_eq!(fs.used, 0);
        let mut transfer = Transfer::new(&parent.0).unwrap();
        let path = fs.stage_native(&mut transfer, "/work/new", true).unwrap();
        std::fs::write(&path, b"made").unwrap();
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/work/new"), b"made");
        assert_eq!(fs.used, 4);
    }
    #[test]
    fn native_staging_write_access_does_not_expand_to_read_only_siblings() {
        let parent = Parent::new();
        let mut fs = Rootfs::fixture();
        let (id, _) = fs.open("/", "/etc/other", 0x41, 0o644).unwrap();
        fs.write(id, 0, b"original").unwrap();
        let mut transfer = Transfer::new(&parent.0).unwrap();
        let directory = fs.stage_native(&mut transfer, "/etc", false).unwrap();
        let value = fs.stage_native(&mut transfer, "/etc/value", true).unwrap();
        std::fs::write(value, b"allowed").unwrap();
        std::fs::write(directory.join("other"), b"ignored").unwrap();
        std::fs::write(directory.join("unexpected"), b"ignored").unwrap();
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/etc/value"), b"allowed");
        assert_eq!(read(&mut fs, "/etc/other"), b"original");
        assert_eq!(fs.lookup("/", "/etc/unexpected", true), Err(ENOENT));
    }
    #[test]
    fn native_staging_never_follows_host_output_links_or_exports_guest_absolute_links() {
        let parent = Parent::new();
        let mut fs = Rootfs::fixture();
        let mut transfer = Transfer::new(&parent.0).unwrap();
        assert!(fs.stage_native(&mut transfer, "/tmp", true).is_err());
        let path = fs.stage_native(&mut transfer, "/etc/new", true).unwrap();
        std::os::unix::fs::symlink("/etc/value", &path).unwrap();
        fs.commit_native(&mut transfer).unwrap();
        assert_eq!(read(&mut fs, "/etc/new"), b"abc"); // Virtual guest link, never a host read.
    }
}
