//! Per-session mount views over one shared inode pool. Internal mount names are
//! unreachable by guest paths and are excluded from the base filesystem store.
use super::*;
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Clone, Debug)]
pub struct DirectoryMount {
    pub source: PathBuf,
    pub target: String,
    pub read_only: bool,
    /// The folder belongs to the app (not one the user connected): host links
    /// in it that break host_link_target's rule are removed on attach and on
    /// every refresh, so links made before the rule existed cannot stay.
    pub app_owned: bool,
}
pub(super) struct Binding {
    pub target: String,
    pub mount: u64,
    pub read_only: bool,
}
struct Directory {
    source: PathBuf,
    prefix: String,
    host: host::HostDirectory,
    app_owned: bool,
}
/// A path in a mounted folder that changed while a view had the folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountChange {
    /// The path in the view.
    pub path: String,
    /// The same entry on the host.
    pub host: PathBuf,
    /// The path had an entry and has none now. Otherwise it has one that is new or was changed.
    pub deleted: bool,
    /// The entry is a regular file.
    pub file: bool,
}
/// What changed in a view's mounted folders since the view last asked.
#[derive(Default)]
struct Journal {
    /// Files already noted as changed: one written in many steps is looked up once.
    files: BTreeSet<usize>,
    /// Every path with a change, and whether it had an entry before the first one.
    paths: BTreeMap<String, bool>,
}
#[derive(Default)]
pub(super) struct Mounts {
    pub active: u64,
    next: u64,
    directories: BTreeMap<u64, Directory>,
    namespaces: BTreeMap<u64, Vec<Binding>>,
    pub owners: BTreeMap<usize, u64>,
    pub free: Vec<usize>,
    /// Each confined view's policy, by namespace (`confine.rs`). Set once by the host.
    pub policies: BTreeMap<u64, Rc<super::confine::Confinement>>,
    /// Each view's journal, by namespace.
    journals: RefCell<BTreeMap<u64, Journal>>,
    /// Mounted files written here since their size and times were last read from the host: what
    /// this filesystem holds for them is its own guess until `settle` reads them again. Every
    /// view of their folder has them in its journal.
    pub unsettled: BTreeSet<usize>,
}
impl Mounts {
    /// The host folder behind mount `mount`, which owns at least one inode.
    pub(super) fn source(&self, mount: u64) -> &Path {
        &self.directories[&mount].source
    }
    /// The active view's mounts, as (target, read-only).
    pub(super) fn bindings(&self) -> impl Iterator<Item = (&str, bool)> {
        self.namespaces.get(&self.active).into_iter().flatten().map(|binding| (binding.target.as_str(), binding.read_only))
    }
}
/// The mount a name in the shared pool belongs to; none for a name of the base filesystem.
fn mount_of(physical: &str) -> Option<u64> {
    physical.strip_prefix('\0')?.split('/').next()?.parse().ok()
}
fn contains(parent: &str, path: &str) -> bool {
    path == parent || path.strip_prefix(parent).is_some_and(|rest| rest.starts_with('/'))
}
/// Where a host symlink in folder `parent` (relative to the mount root) points,
/// as a path relative to the mount root, or an error when it may not exist on
/// the host. Host apps read mounted folders through ordinary paths, so a host
/// link must stay inside the mount however it and the folders around it are
/// later renamed or replaced. Only a leading run of `..`, no longer than the
/// link's own depth, is allowed before plain names: it climbs real folders,
/// because the runtime only creates entries below real folders. A `..` after a
/// name climbs from wherever that name resolves on the host, which the guest
/// can change at any time by swapping a folder for a link (`s -> ../..`, then
/// `s/../x`), so it is never exported. Absolute links mean something else on
/// the host. Links with no `..` at all stay inside wherever they move.
fn host_link_target(parent: &str, target: &str) -> Result<String> {
    if target.starts_with('/') {
        return Err(-95);
    }
    let mut parts: Vec<_> = parent.split('/').filter(|part| !part.is_empty()).collect();
    let mut named = false;
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." if !named => {
                if parts.pop().is_none() {
                    return Err(-95);
                }
            }
            ".." => return Err(-95),
            part => {
                named = true;
                parts.push(part);
            }
        }
    }
    Ok(parts.join("/"))
}
fn parent_of(relative: &str) -> &str {
    relative.rsplit_once('/').map_or("", |(parent, _)| parent)
}
/// Whether two entries of a mounted folder say the same about their host file. Times the host
/// does not keep for the entry (a link's change time) and the access time are left out.
fn same_entry(old: &Node, new: &Node) -> bool {
    old.mode == new.mode
        && old.mtime == new.mtime
        && match (&old.contents, &new.contents) {
            (Contents::File(old_data), Contents::File(new_data)) => old_data.len() == new_data.len() && old.ctime == new.ctime,
            (Contents::Dir, Contents::Dir) => old.ctime == new.ctime,
            (Contents::Symlink(old_target), Contents::Symlink(new_target)) => old_target == new_target,
            _ => false,
        }
}
impl Rootfs {
    /// Host-owned preparation, before attaching a session view. Existing paths
    /// must be literal base directories: never follow a guest-planted symlink.
    pub(crate) fn prepare_mount_targets(&mut self, paths: &[String]) -> std::result::Result<(), Error> {
        if self.mounts.active != 0 || paths.len() > 64 {
            return Err(Error::UnsupportedElf("mount preparation requires the base view"));
        }
        let mut missing = BTreeSet::new();
        for path in paths {
            if path == "/" || !store::valid_path(path) || path.len() > 4096 {
                return Err(Error::UnsupportedElf("invalid mount target"));
            }
            let mut prefix = String::new();
            for part in path[1..].split('/') {
                prefix.push('/');
                prefix.push_str(part);
                if let Some(id) = self.names.get(&prefix) {
                    if !matches!(self.nodes[*id].contents, Contents::Dir) {
                        return Err(Error::UnsupportedElf("mount target ancestor is not a literal directory"));
                    }
                } else {
                    missing.insert(prefix.clone());
                }
            }
        }
        if self.nodes.len() + missing.len().saturating_sub(self.mounts.free.len()) > MAX_ENTRIES {
            self.reclaim_unreferenced_nodes();
        }
        if self.names.len() + missing.len() > MAX_ENTRIES
            || self.nodes.len() + missing.len().saturating_sub(self.mounts.free.len()) > MAX_ENTRIES
            || self.next_cookie.checked_add(missing.len() as u64).is_none()
        {
            return Err(Error::Limit("mount target entries"));
        }
        for path in missing {
            self.insert(path, Node::new(Contents::Dir, 0o40755)).map_err(|_| Error::Limit("mount target entries"))?;
        }
        Ok(())
    }

    pub(super) fn mounts_intersect(&self, path: &str) -> bool {
        self.mounts
            .namespaces
            .get(&self.mounts.active)
            .into_iter()
            .flatten()
            .any(|binding| contains(path, &binding.target) || contains(&binding.target, path))
    }
    pub(crate) fn native_host_path(&self, path: &str, write: bool) -> Result<Option<PathBuf>> {
        let Some(binding) = self.mount_for(path) else {
            return Ok(None);
        };
        if write && binding.read_only {
            return Err(-30);
        }
        let directory = &self.mounts.directories[&binding.mount];
        let relative = path[binding.target.len()..].trim_start_matches('/');
        directory.host.validate_native_path(&directory.source, relative, write)?;
        Ok(Some(directory.source.join(relative)))
    }

    pub(crate) fn pin(&mut self, id: usize, write: bool) -> Result<Rc<InodeLease>> {
        if let Some(lease) = self.leases.get(&id).and_then(Weak::upgrade) {
            if write && let (Some(file), Some((host, path))) = (&lease.host, self.host_node(id)) {
                host.upgrade(&path, file)?;
            }
            return Ok(lease);
        }
        let host = if matches!(self.nodes[id].contents, Contents::File(_) | Contents::Dir) {
            self.host_node(id).map(|(host, path)| host.pin(&path, write)).transpose()?
        } else {
            None
        };
        let lease = Rc::new(InodeLease { host });
        self.leases.insert(id, Rc::downgrade(&lease));
        Ok(lease)
    }
    /// Reconcile host edits at a host-controlled command boundary. Each mount is
    /// published atomically after bounded, no-follow import and capacity checks.
    pub(crate) fn refresh_mounts(&mut self) -> std::result::Result<(), Error> {
        let mounts: BTreeSet<_> =
            self.mounts.namespaces.get(&self.mounts.active).into_iter().flatten().map(|binding| binding.mount).collect();
        for mount in mounts {
            self.refresh_mount(mount)?;
        }
        Ok(())
    }
    fn refresh_mount(&mut self, mount: u64) -> std::result::Result<(), Error> {
        let directory = &self.mounts.directories[&mount];
        directory.host.checkpoint().map_err(|errno| Error::Io(format!("Mount checkpoint before refresh failed: {errno}")))?;
        // Entries only: the files stay in the folder, whatever they hold.
        // An app-owned folder loses the host links that break host_link_target's rule in the same
        // pass, so the guest loses each name with the host. Once every link in a mount keeps the
        // rule, no chain of them can leave it: each link sits in a real folder at depth d and
        // climbs at most d, then only descends, so every step of a resolution stays at depth 0
        // or below. Only the count is reported; which links, and where they pointed, is not.
        // The cleanup never fails the mount. A link that broke the rule but could not be removed
        // is left out of the snapshot, so the guest sees no entry there: lookup gets ENOENT;
        // creating that name or renaming onto it gets ESTALE (the host has an entry the runtime
        // never registered, so `verify` refuses it); removing the folder that holds it gets
        // ENOTEMPTY from the host.
        let keep = |parent: &str, target: &str| host_link_target(parent, target).is_ok();
        let snapshot = directory
            .host
            .snapshot(&directory.source, None, directory.app_owned.then_some(&keep))
            .map_err(|errno| Error::Io(format!("Mount refresh failed: {errno}")))?;
        if snapshot.links.removed > 0 || !snapshot.links.failed.is_empty() {
            // The bridge has no log channel to the apps; they log their own startup sweep.
            eprintln!("senko-runtime: mount link cleanup removed {}, failed {}", snapshot.links.removed, snapshot.links.failed.len());
        }
        let prefix = directory.prefix.clone();
        let physical = |path: &str| if path.is_empty() { prefix.clone() } else { format!("{prefix}/{path}") };
        let old_names: BTreeMap<_, _> = self
            .names
            .range(prefix.clone()..)
            .take_while(|(path, _)| contains(&prefix, path))
            .map(|(path, id)| (path.clone(), *id))
            .collect();
        if self.names.len() - old_names.len() + snapshot.entries.len() > MAX_ENTRIES {
            return Err(Error::Limit("mounted rootfs entries"));
        }
        let identities = directory.host.identities();
        let old_ids: BTreeMap<_, _> =
            identities.iter().filter_map(|(path, identity)| old_names.get(&physical(path)).map(|id| (*identity, *id))).collect();
        let mut ids = BTreeMap::new();
        for (identity, _) in snapshot.entries.values() {
            if let Some(id) = old_ids.get(identity) {
                ids.insert(*identity, *id);
            }
        }
        let matched: BTreeSet<_> = ids.values().copied().collect();
        let owners: Vec<_> = self.mounts.owners.iter().filter_map(|(id, owner)| (*owner == mount).then_some(*id)).collect();
        let released: Vec<_> = owners
            .iter()
            .copied()
            .filter(|id| {
                !matched.contains(id)
                    && self.leases.get(id).is_none_or(|lease| lease.strong_count() == 0)
                    && !self.file_pages.iter().any(|((node, _), (page, _))| node == id && page.strong_count() != 0)
            })
            .collect();
        let unique: BTreeSet<_> = snapshot.entries.values().map(|(identity, _)| *identity).collect();
        let needed = unique.len() - ids.len();
        if needed > self.mounts.free.len() + released.len() + MAX_ENTRIES.saturating_sub(self.nodes.len()) {
            self.reclaim_unreferenced_nodes();
        }
        if needed > self.mounts.free.len() + released.len() + MAX_ENTRIES.saturating_sub(self.nodes.len()) {
            return Err(Error::Limit("mounted rootfs inodes"));
        }
        // All fallible operations finish before changing the view. From here on only what
        // differs is touched, so looking again at a folder nobody changed costs its walk alone.
        let directory_at = |nodes: &[Node], id: usize| matches!(nodes[id].contents, Contents::Dir);
        // A name stays as it is when it still leads to the same inode, of the same kind.
        let stays = |nodes: &[Node], path: &str, id: usize| {
            snapshot.entries.get(path[prefix.len()..].trim_start_matches('/')).is_some_and(|(identity, node)| {
                ids.get(identity) == Some(&id) && directory_at(nodes, id) == matches!(node.contents, Contents::Dir)
            })
        };
        let gone: Vec<_> =
            old_names.iter().filter(|(path, id)| !stays(&self.nodes, path, **id)).map(|(path, id)| (path.clone(), *id)).collect();
        for (path, id) in &gone {
            self.names.remove(path);
            self.cookies.remove(path);
            self.index_remove(path, *id); // While the inode still says what kind the name was.
        }
        // A file written here differs from what was held for it by that write alone, which every
        // view was told of: only a file nobody here touched has news from the host.
        let written: BTreeSet<_> = owners.iter().copied().filter(|id| self.mounts.unsettled.remove(id)).collect();
        let mut changed = Vec::new();
        for id in released {
            self.nodes[id] = Node::new(Contents::File(Data::empty()), 0o100600);
            self.mounts.owners.remove(&id);
            self.mounts.free.push(id);
            self.leases.remove(&id);
            self.file_pages.retain(|(node, _), _| *node != id);
        }
        let mut new_identities = BTreeMap::new();
        let mut added = Vec::new();
        let mut seen = BTreeSet::new();
        for (path, (identity, node)) in snapshot.entries {
            let id = *ids.entry(identity).or_insert_with(|| {
                let id = self.mounts.free.pop().unwrap_or_else(|| {
                    self.nodes.push(Node::new(Contents::Dir, 0o40755));
                    self.nodes.len() - 1
                });
                self.mounts.owners.insert(id, mount);
                id
            });
            let path_in_pool = physical(&path);
            if self.names.get(&path_in_pool) != Some(&id) {
                added.push((path_in_pool, id));
            }
            if seen.insert(id) && !same_entry(&self.nodes[id], &node) {
                // A folder's own times change with its entries, which are noted themselves.
                if matches!(node.contents, Contents::File(_)) && !written.contains(&id) {
                    changed.push(id);
                }
                self.nodes[id] = node;
                self.refresh_file_pages(id);
            }
            new_identities.insert(path, identity);
        }
        let mut renamed = BTreeSet::new();
        for (path, id) in added {
            self.cookies.insert(path.clone(), self.next_cookie);
            self.next_cookie += 1;
            self.index_add(&path, id);
            self.note_added(&path, old_names.contains_key(&path));
            renamed.insert(path.clone());
            self.names.insert(path, id);
        }
        for (path, _) in gone.iter().filter(|(path, _)| !renamed.contains(path)) {
            self.note_removed(path);
        }
        for id in changed {
            self.note_changed(id);
        }
        self.mounts.directories[&mount].host.replace_identities(new_identities);
        Ok(())
    }

    pub(crate) fn activate_namespace(&mut self, namespace: u64) {
        assert!(namespace == 0 || self.mounts.namespaces.contains_key(&namespace));
        self.mounts.active = namespace;
    }
    pub(crate) fn active_namespace(&self) -> u64 {
        self.mounts.active
    }
    pub(super) fn mount_for(&self, path: &str) -> Option<&Binding> {
        if self.mounts.active == 0 {
            return None;
        }
        self.mounts
            .namespaces
            .get(&self.mounts.active)?
            .iter()
            .filter(|binding| contains(&binding.target, path))
            .max_by_key(|b| b.target.len())
    }
    pub(super) fn physical<'a>(&self, logical: &'a str) -> Cow<'a, str> {
        self.mount_for(logical).map_or(Cow::Borrowed(logical), |b| {
            Cow::Owned(format!("{}{}", self.mounts.directories[&b.mount].prefix, &logical[b.target.len()..]))
        })
    }
    pub(super) fn logical(&self, physical: &str) -> Option<String> {
        if !physical.starts_with('\0') {
            return (self.physical(physical).as_ref() == physical).then(|| physical.to_owned());
        }
        for b in self.mounts.namespaces.get(&self.mounts.active)? {
            let prefix = &self.mounts.directories[&b.mount].prefix;
            if contains(prefix, physical) {
                let path = format!("{}{}", b.target, &physical[prefix.len()..]);
                if self.physical(&path).as_ref() == physical {
                    return Some(path);
                }
            }
        }
        None
    }
    pub(super) fn ensure_path_writable(&self, path: &str) -> Result<()> {
        if self.mount_for(path).is_some_and(|binding| binding.read_only) { Err(-30) } else { Ok(()) }
    }
    /// Metadata and other changes to inode `id` (chmod, chown, utimes, truncate).
    pub(crate) fn ensure_writable(&self, id: usize) -> Result<()> {
        self.ensure_mount_writable(id)?;
        self.ensure_confined_inode_writable(id, false)
    }
    /// A write of `id`'s data, or an open for one. A confined view lets device inodes take it.
    pub(crate) fn ensure_data_writable(&self, id: usize) -> Result<()> {
        self.ensure_mount_writable(id)?;
        self.ensure_confined_inode_writable(id, true)
    }
    fn ensure_mount_writable(&self, id: usize) -> Result<()> {
        if self.generated.contains_key(&id) {
            return Err(-13);
        }
        let Some(mount) = self.mounts.owners.get(&id) else {
            return Ok(());
        };
        if self
            .mounts
            .namespaces
            .get(&self.mounts.active)
            .is_some_and(|bindings| bindings.iter().any(|binding| binding.mount == *mount && !binding.read_only))
        {
            Ok(())
        } else {
            Err(-30)
        }
    }
    pub(super) fn ensure_moveable(&self, path: &str) -> Result<()> {
        if self
            .mounts
            .namespaces
            .get(&self.mounts.active)
            .is_some_and(|bindings| bindings.iter().any(|binding| contains(path, &binding.target)))
        {
            Err(-16)
        } else {
            self.ensure_path_writable(path)?;
            self.ensure_confined_removable(path)
        }
    }
    pub(super) fn same_mount(&self, a: &str, b: &str) -> bool {
        self.mount_for(a).map(|b| b.mount) == self.mount_for(b).map(|b| b.mount)
    }
    pub(crate) fn create_namespace(&mut self, mounts: &[DirectoryMount]) -> std::result::Result<u64, Error> {
        if mounts.len() > 64 {
            return Err(Error::Limit("session mounts"));
        }
        let previous = self.mounts.active;
        self.mounts.next = self.mounts.next.checked_add(1).ok_or(Error::Limit("mount identifiers"))?;
        let namespace = self.mounts.next;
        self.mounts.namespaces.insert(namespace, Vec::new());
        self.mounts.active = namespace;
        let result = self.populate_namespace(namespace, mounts);
        // From here on: what the folders held when the view got them is not a change.
        self.mounts.journals.get_mut().insert(namespace, Journal::default());
        self.mounts.active = previous;
        if let Err(error) = result {
            self.release_namespace(namespace);
            return Err(error);
        }
        Ok(namespace)
    }
    fn populate_namespace(&mut self, namespace: u64, mounts: &[DirectoryMount]) -> std::result::Result<(), Error> {
        let mut mounts: Vec<_> = mounts.iter().collect();
        mounts.sort_by_key(|mount| mount.target.len());
        for request in mounts {
            if request.target == "/"
                || !store::valid_path(&request.target)
                || request.target.len() > 4096
                || self.mounts.namespaces[&namespace].iter().any(|b| b.target == request.target)
            {
                return Err(Error::UnsupportedElf("invalid or duplicate mount target"));
            }
            let resolved = self.resolve("/", &request.target, true, false).map_err(|_| Error::UnsupportedElf("mount target missing"))?;
            let id = self.lookup("/", &resolved, true).map_err(|_| Error::UnsupportedElf("mount target missing"))?;
            if resolved != request.target || !matches!(self.nodes[id].contents, Contents::Dir) {
                return Err(Error::UnsupportedElf("mount target must be a canonical directory"));
            }
            if !std::fs::symlink_metadata(&request.source).map_err(|e| Error::Io(e.to_string()))?.is_dir() {
                return Err(Error::UnsupportedElf("mount source must be a trusted directory"));
            }
            let source = std::fs::canonicalize(&request.source).map_err(|e| Error::Io(e.to_string()))?;
            let mount = if let Some((&mount, directory)) = self.mounts.directories.iter_mut().find(|(_, dir)| dir.source == source) {
                directory.app_owned |= request.app_owned;
                mount
            } else {
                let host = host::HostDirectory::open(&source).map_err(|errno| Error::Io(format!("Mount open failed: {errno}")))?;
                self.mounts.next = self.mounts.next.checked_add(1).ok_or(Error::Limit("mount identifiers"))?;
                let mount = self.mounts.next;
                let prefix = format!("\0{mount}");
                self.mounts.directories.insert(mount, Directory { source, prefix, host, app_owned: request.app_owned });
                mount
            };
            // A view starts from the folder as it is now. For a folder no other view has, this
            // first look fills an empty mount; one that cannot be read goes again when the
            // namespace is released.
            self.refresh_mount(mount)?;
            // A directory descriptor currently retains inode identity; allowing
            // two aliases in one view would make openat(..) ambiguous.
            if self.mounts.namespaces[&namespace].iter().any(|b| b.mount == mount) {
                return Err(Error::UnsupportedElf("duplicate mount source in one namespace"));
            }
            self.mounts.namespaces.get_mut(&namespace).unwrap().push(Binding {
                target: request.target.clone(),
                mount,
                read_only: request.read_only,
            });
        }
        Ok(())
    }
    pub(crate) fn release_namespace(&mut self, namespace: u64) {
        self.mounts.namespaces.remove(&namespace);
        self.mounts.policies.remove(&namespace);
        self.mounts.journals.get_mut().remove(&namespace);
        if self.mounts.active == namespace {
            self.mounts.active = 0;
        }
        let retained: BTreeSet<_> = self.mounts.namespaces.values().flatten().map(|b| b.mount).collect();
        let removed: Vec<_> = self.mounts.directories.keys().filter(|id| !retained.contains(id)).copied().collect();
        for mount in removed {
            let directory = self.mounts.directories.remove(&mount).unwrap();
            let prefix = &directory.prefix;
            let names: Vec<_> = self
                .names
                .range(prefix.clone()..)
                .take_while(|(path, _)| contains(prefix, path))
                .map(|(path, id)| (path.clone(), *id))
                .collect();
            for (path, id) in names {
                self.names.remove(&path);
                self.cookies.remove(&path);
                self.index_remove(&path, id);
            }
            let nodes: Vec<_> = self.mounts.owners.iter().filter_map(|(node, owner)| (*owner == mount).then_some(*node)).collect();
            for id in nodes {
                self.used -= self.nodes[id].contents_len();
                self.nodes[id] = Node::new(Contents::File(Data::empty()), 0o100600);
                self.mounts.owners.remove(&id);
                self.leases.remove(&id);
                self.mounts.free.push(id);
                self.file_pages.retain(|(node, _), _| *node != id);
            }
        }
    }
    /// Each journal of a view that has mount `mount`.
    fn note(&self, mount: u64, mut note: impl FnMut(&mut Journal)) {
        let mut journals = self.mounts.journals.borrow_mut();
        for (namespace, journal) in journals.iter_mut() {
            if self.mounts.namespaces.get(namespace).is_some_and(|bindings| bindings.iter().any(|binding| binding.mount == mount)) {
                note(journal);
            }
        }
    }
    /// Mounted file `id` has other contents or times now.
    pub(super) fn note_changed(&self, id: usize) {
        let Some(&mount) = self.mounts.owners.get(&id) else {
            return;
        };
        self.note(mount, |journal| {
            if journal.files.insert(id) {
                for name in self.ensure_index().paths.get(id).into_iter().flatten() {
                    journal.paths.entry(name.clone()).or_insert(true);
                }
            }
        });
    }
    /// The name `physical` leads to an entry it did not lead to before; `replaced` when it led
    /// to another one.
    pub(super) fn note_added(&self, physical: &str, replaced: bool) {
        if let Some(mount) = mount_of(physical) {
            self.note(mount, |journal| {
                journal.paths.entry(physical.to_owned()).or_insert(replaced);
            });
        }
    }
    /// The name `physical` no longer leads to an entry.
    pub(super) fn note_removed(&self, physical: &str) {
        if let Some(mount) = mount_of(physical) {
            self.note(mount, |journal| {
                journal.paths.entry(physical.to_owned()).or_insert(true);
            });
        }
    }
    /// Mounted file `id` as the host has it now, after this filesystem changed it there. The
    /// host's size and times for it are then the ones held, so that looking at the folder again
    /// finds a difference only when somebody else made one.
    pub(crate) fn settle(&mut self, id: usize) {
        self.mounts.unsettled.remove(&id);
        if !matches!(self.nodes[id].contents, Contents::File(_)) {
            return;
        }
        let Some(read) = self.host_node(id).and_then(|(host, path)| host.entry(&path).ok()) else {
            return; // Gone or replaced on the host: the next look at the folder says so.
        };
        let resized = matches!(&read.contents, Contents::File(data) if self.file_len(id) != Ok(data.len()));
        let node = &mut self.nodes[id];
        (node.mode, node.mtime, node.atime, node.ctime) = (read.mode, read.mtime, read.atime, read.ctime);
        if resized {
            node.contents = read.contents;
            self.refresh_file_pages(id);
        }
    }
    /// What changed in the active view's mounted folders since it last asked, by path: entries
    /// that are new or changed, and paths that lost theirs. A path made and removed in between is
    /// left out. Changes the host made are known as of the last refresh.
    pub(crate) fn take_mount_changes(&mut self) -> Vec<MountChange> {
        // Whoever asks reads the files next: from here on a difference is news again.
        for id in std::mem::take(&mut self.mounts.unsettled) {
            self.settle(id);
        }
        let journal = self.mounts.journals.get_mut().get_mut(&self.mounts.active).map(std::mem::take).unwrap_or_default();
        let mut changes = Vec::new();
        for (physical, existed) in journal.paths {
            let id = self.names.get(&physical).copied();
            if id.is_none() && !existed {
                continue;
            }
            // A path under another mount of this view is that mount's to report.
            let (Some(path), Some(mount)) = (self.logical(&physical), mount_of(&physical)) else {
                continue;
            };
            let Some(directory) = self.mounts.directories.get(&mount) else {
                continue;
            };
            let relative = physical[directory.prefix.len()..].trim_start_matches('/');
            if relative.is_empty() {
                continue; // The folder itself.
            }
            changes.push(MountChange {
                path,
                host: directory.source.join(relative),
                deleted: id.is_none(),
                file: id.is_some_and(|id| matches!(self.nodes[id].contents, Contents::File(_))),
            });
        }
        changes
    }
    fn host_path(&self, physical: &str) -> Option<(&host::HostDirectory, String)> {
        self.mounts
            .directories
            .values()
            .find(|directory| contains(&directory.prefix, physical))
            .map(|directory| (&directory.host, physical[directory.prefix.len()..].trim_start_matches('/').to_owned()))
    }
    fn host_node(&self, id: usize) -> Option<(&host::HostDirectory, String)> {
        self.mounts.owners.get(&id)?;
        let index = self.ensure_index();
        self.host_path(index.paths.get(id)?.first()?)
    }
    /// Read a mounted file where it is: through the handle of whoever has it open, else by name.
    pub(super) fn host_read(&self, id: usize, offset: usize, buf: &mut [u8]) -> Result<usize> {
        if let Some(lease) = self.leases.get(&id).and_then(Weak::upgrade)
            && let Some(file) = &lease.host
        {
            return file.read_at(offset, buf);
        }
        let (host, path) = self.host_node(id).ok_or(-116i64)?;
        host.read_at(&path, offset, buf)
    }
    /// A mounted file to read on its own from here on, as a program or a mapping is.
    pub(super) fn host_open(&self, id: usize) -> Result<Data> {
        if let Some(lease) = self.leases.get(&id).and_then(Weak::upgrade)
            && let Some(file) = &lease.host
        {
            return Ok(Data::hosted_open(file.reader()?, self.file_len(id)?));
        }
        let (host, path) = self.host_node(id).ok_or(-116i64)?;
        let (file, len) = host.open_file(&path)?;
        Ok(Data::hosted_open(file, len))
    }
    /// The host already has a write or truncate of mounted file `id`, now `len` bytes long.
    pub(super) fn host_changed(&mut self, id: usize, len: usize) {
        self.nodes[id].contents = Contents::File(Data::hosted(len));
        self.nodes[id].mtime = now();
        self.nodes[id].ctime = self.nodes[id].mtime;
        self.refresh_file_pages(id);
        self.mounts.unsettled.insert(id);
        self.note_changed(id);
    }
    pub(super) fn host_create(&self, path: &str, node: &Node) -> Result<()> {
        let Some(binding) = self.mount_for(path) else {
            return Ok(());
        };
        let directory = &self.mounts.directories[&binding.mount];
        let relative = path[binding.target.len()..].trim_start_matches('/');
        let contents = if let Contents::Symlink(target) = &node.contents {
            // Preserve readlink bytes across restart, within host_link_target's rule.
            directory.host.safe_link_target(&host_link_target(parent_of(relative), target)?)?;
            Contents::Symlink(target.clone())
        } else {
            node.contents.clone()
        };
        directory.host.create(relative, &contents, node.mode)
    }
    /// Write mounted file `id` where it is: through the handle of whoever has it open for
    /// writing, else by name. ESTALE when neither leads to it any more.
    pub(super) fn host_write(&self, id: usize, offset: usize, bytes: &[u8]) -> Result<usize> {
        if let Some(lease) = self.leases.get(&id).and_then(Weak::upgrade)
            && let Some(file) = &lease.host
            && let Some(mount) = self.mounts.owners.get(&id)
            && file.writable()
        {
            return self.mounts.directories[mount].host.write_pinned(file, offset, bytes);
        }
        let (host, path) = self.host_node(id).ok_or(-116i64)?;
        host.write(&path, offset, bytes)
    }
    pub(super) fn host_truncate(&self, id: usize, length: usize) -> Result<()> {
        if let Some(lease) = self.leases.get(&id).and_then(Weak::upgrade)
            && let Some(file) = &lease.host
            && let Some(mount) = self.mounts.owners.get(&id)
            && file.writable()
        {
            return self.mounts.directories[mount].host.truncate_pinned(file, length);
        }
        let (host, path) = self.host_node(id).ok_or(-116i64)?;
        host.truncate(&path, length)
    }
    pub(crate) fn host_chmod(&self, id: usize, mode: u32) -> Result<()> {
        if let Some(lease) = self.leases.get(&id).and_then(Weak::upgrade)
            && let Some(file) = &lease.host
            && let Some(mount) = self.mounts.owners.get(&id)
        {
            return self.mounts.directories[mount].host.chmod_pinned(file, mode);
        }
        self.host_node(id).map_or(Ok(()), |(host, path)| host.chmod(&path, mode))
    }
    pub(crate) fn host_chown(&self, id: usize, uid: u32, gid: u32) -> Result<()> {
        if self.mounts.owners.contains_key(&id) && (!matches!(uid, 0 | u32::MAX) || !matches!(gid, 0 | u32::MAX)) {
            Err(-95)
        } else {
            Ok(())
        }
    }
    pub(crate) fn host_times(&self, id: usize, atime: [u64; 2], mtime: [u64; 2]) -> Result<()> {
        if let Some(lease) = self.leases.get(&id).and_then(Weak::upgrade)
            && let Some(file) = &lease.host
            && let Some(mount) = self.mounts.owners.get(&id)
        {
            self.mounts.directories[mount].host.times_pinned(file, atime, mtime)?;
        } else if let Some((host, path)) = self.host_node(id) {
            host.times(&path, atime, mtime)?;
        }
        self.note_changed(id);
        Ok(())
    }
    /// A mounted file is opened as long as the host has it now. ESTALE when its name no longer
    /// leads to the file the mount knows.
    pub(super) fn refresh_host_file(&mut self, id: usize) -> Result<()> {
        if !matches!(self.nodes[id].contents, Contents::File(_)) {
            return Ok(());
        }
        let Some((host, path)) = self.host_node(id) else {
            return Ok(());
        };
        self.nodes[id].contents = host.entry(&path)?.contents;
        self.refresh_file_pages(id);
        Ok(())
    }
    pub(super) fn host_unlink(&self, physical: &str, directory: bool) -> Result<()> {
        self.host_path(physical).map_or(Ok(()), |(host, path)| host.unlink(&path, directory))
    }
    /// A rename moves every link below `old` too: each must pass the same checks as
    /// a new link at its new place (host_link_target's rule at the new depth, and
    /// safe_link_target on where it then points), or a link made while a name in
    /// its target did not exist could be moved to where that name is a link. EXDEV,
    /// like a move across mounts, lets `mv` fall back to copying, which recreates
    /// each link through symlink() and its own checks. Only the errno is returned.
    pub(super) fn host_rename(&self, old: &str, new: &str, no_replace: bool) -> Result<()> {
        if let Some((host, old_relative)) = self.host_path(old) {
            let new_relative = self.host_path(new).ok_or(-18i64)?.1;
            for (path, id) in self.names.range(old.to_owned()..).take_while(|(path, _)| path.starts_with(old)) {
                if !contains(old, path) {
                    continue;
                }
                if let Contents::Symlink(target) = &self.nodes[*id].contents {
                    let moved = format!("{new_relative}{}", &path[old.len()..]);
                    let leads = host_link_target(parent_of(&moved), target).map_err(|_| -18i64)?;
                    host.safe_link_target(&leads).map_err(|_| -18i64)?;
                }
            }
            host.rename(&old_relative, &new_relative, no_replace)?;
        }
        Ok(())
    }
    /// A hard link to a symlink is a second link at a new place: same checks as rename.
    pub(super) fn host_hardlink(&self, old: &str, new: &str) -> Result<()> {
        if let Some((host, old_relative)) = self.host_path(old) {
            let new_relative = self.host_path(new).ok_or(-18i64)?.1;
            if let Some(Contents::Symlink(target)) = self.names.get(old).map(|id| &self.nodes[*id].contents) {
                let leads = host_link_target(parent_of(&new_relative), target).map_err(|_| -18i64)?;
                host.safe_link_target(&leads).map_err(|_| -18i64)?;
            }
            host.hardlink(&old_relative, &new_relative)?;
        }
        Ok(())
    }
    pub(super) fn checkpoint_mounts(&self) -> std::result::Result<(), Error> {
        for directory in self.mounts.directories.values() {
            directory.host.checkpoint().map_err(|errno| Error::Io(format!("Mount checkpoint failed: {errno}")))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SharedRootfs;
    use std::sync::atomic::{AtomicU64, Ordering};
    struct Sources(PathBuf);
    impl Sources {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!("senko-mount-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&root).unwrap();
            for name in ["one", "two"] {
                std::fs::create_dir(root.join(name)).unwrap();
                std::fs::write(root.join(name).join("value"), name).unwrap();
                std::fs::create_dir(root.join(name).join("nested")).unwrap();
                std::fs::write(root.join(name).join("nested/inner"), name).unwrap();
            }
            Self(root)
        }
        fn mount(&self, source: &str, target: &str, read_only: bool) -> DirectoryMount {
            DirectoryMount { source: self.0.join(source), target: target.into(), read_only, app_owned: false }
        }
    }
    impl Drop for Sources {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn read(fs: &SharedRootfs, path: &str) -> Vec<u8> {
        let fs = fs.borrow();
        fs.file(fs.lookup("/", path, true).unwrap()).unwrap().to_vec()
    }
    #[test]
    fn refresh_imports_native_changes_and_preserves_open_inodes_and_mappings() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let ro = base.with_mounts(&[sources.mount("one", "/tmp", true)]).unwrap();
        let (old, lease, pages) = {
            let mut fs = view.borrow_mut();
            let id = fs.lookup("/", "/tmp/value", true).unwrap();
            (id, fs.pin(id, true).unwrap(), fs.map_readonly_file(id, 0, 4096).unwrap())
        };
        let kept = sources.0.join("kept");
        std::fs::hard_link(sources.0.join("one/value"), &kept).unwrap();
        std::fs::write(sources.0.join("one/replacement"), "native").unwrap();
        std::fs::rename(sources.0.join("one/replacement"), sources.0.join("one/value")).unwrap();
        std::fs::remove_dir_all(sources.0.join("one/nested")).unwrap();
        std::fs::create_dir(sources.0.join("one/newdir")).unwrap();
        std::fs::write(sources.0.join("one/newdir/file"), "created").unwrap();
        std::fs::hard_link(sources.0.join("one/newdir/file"), sources.0.join("one/hard")).unwrap();
        view.refresh_mounts().unwrap();
        assert_eq!(read(&view, "/tmp/value"), b"native");
        assert_eq!(read(&ro, "/tmp/newdir/file"), b"created");
        {
            let mut fs = view.borrow_mut();
            assert_eq!(fs.lookup("/", "/tmp/nested", true), Err(ENOENT));
            let new = fs.lookup("/", "/tmp/value", true).unwrap();
            assert_ne!(new, old);
            assert_eq!(fs.file(old).unwrap(), b"one");
            let linked = fs.lookup("/", "/tmp/hard", true).unwrap();
            assert_eq!(fs.lookup("/", "/tmp/newdir/file", true).unwrap(), linked);
            fs.write(old, 0, b"old").unwrap();
            fs.host_chmod(old, 0o640).unwrap();
            fs.host_times(old, [111, 0], [222, 0]).unwrap();
            assert_eq!(&pages[0].bytes.borrow()[..3], b"old");
        }
        view.checkpoint().unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), b"old");
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&kept).unwrap().mode() & 0o777, 0o640);
        assert_eq!(std::fs::metadata(&kept).unwrap().mtime(), 222);
        assert_eq!(std::fs::read(sources.0.join("one/value")).unwrap(), b"native");
        drop(lease);
        view.refresh_mounts().unwrap();
        assert!(view.borrow().mounts.owners.contains_key(&old)); // A live mmap retains the inode.
        drop(pages);
        view.refresh_mounts().unwrap();
        assert!(!view.borrow().mounts.owners.contains_key(&old));
        let count = view.borrow().nodes.len();
        for _ in 0..100 {
            std::fs::write(sources.0.join("one/next"), "cycle").unwrap();
            std::fs::rename(sources.0.join("one/next"), sources.0.join("one/value")).unwrap();
            view.refresh_mounts().unwrap();
        }
        assert_eq!(view.borrow().nodes.len(), count);
    }
    #[test]
    fn refresh_is_atomic_on_failure_and_never_follows_host_links() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        // A mounted file stays in its folder: one larger than the whole budget needs none of it.
        let used = view.borrow().used;
        std::fs::write(sources.0.join("one/value"), vec![b'x'; 5000]).unwrap();
        std::fs::write(sources.0.join("one/created"), "new").unwrap();
        view.refresh_mounts().unwrap();
        assert_eq!(read(&view, "/tmp/value"), vec![b'x'; 5000]);
        assert_eq!(view.borrow().used, used);
        std::fs::remove_file(sources.0.join("one/value")).unwrap();
        std::os::unix::fs::symlink("/etc/value", sources.0.join("one/value")).unwrap();
        view.refresh_mounts().unwrap();
        assert_eq!(read(&view, "/tmp/value"), b"abc"); // Guest /etc, never host /etc.
        std::fs::rename(sources.0.join("one"), sources.0.join("old-one")).unwrap();
        std::fs::create_dir(sources.0.join("one")).unwrap();
        assert!(view.refresh_mounts().is_err());
        assert_eq!(read(&view, "/tmp/created"), b"new");
    }
    #[test]
    fn mounted_files_are_read_and_written_where_they_are() {
        use std::os::unix::fs::PermissionsExt;
        let sources = Sources::new();
        let folder = sources.0.join("one");
        std::fs::write(folder.join("tool"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(folder.join("tool"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let base = SharedRootfs::new(Rootfs::fixture());
        let used = base.borrow().used;
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let mut fs = view.borrow_mut();
        assert_eq!(fs.used, used);
        let id = fs.lookup("/", "/tmp/value", true).unwrap();
        // What the host writes over a file is what the next read gets, with no refresh between.
        std::fs::write(folder.join("value"), b"two").unwrap();
        let mut bytes = [0; 8];
        assert_eq!(fs.read_at(id, 0, &mut bytes), Ok(3));
        assert_eq!(&bytes[..3], b"two");
        assert_eq!(fs.read_at(id, 1, &mut bytes[..1]), Ok(1));
        assert_eq!(bytes[0], b'w');
        assert_eq!(fs.read_at(id, 3, &mut bytes), Ok(0));
        // A write and a truncate are the host's at once, and no byte is kept here.
        fs.write(id, 2, b"-step").unwrap();
        assert_eq!(std::fs::read(folder.join("value")).unwrap(), b"tw-step");
        assert_eq!(fs.file_len(id), Ok(7));
        fs.truncate(id, 4).unwrap();
        assert_eq!(std::fs::read(folder.join("value")).unwrap(), b"tw-s");
        assert_eq!(fs.read_at(id, 0, &mut bytes), Ok(4));
        assert_eq!(&bytes[..4], b"tw-s");
        let (created, _) = fs.open("/", "/tmp/made", 0x41, 0o644).unwrap();
        fs.write(created, 0, &[7; 5000]).unwrap(); // More than the whole budget.
        assert_eq!(std::fs::read(folder.join("made")).unwrap(), [7; 5000]);
        assert_eq!(fs.used, used);
        // A program runs from the folder, and goes on as it was loaded once the name is gone.
        let program = fs.executable("/", "/tmp/tool").unwrap();
        std::fs::remove_file(folder.join("tool")).unwrap();
        assert_eq!(program.bytes().unwrap(), b"#!/bin/sh\nexit 0\n");
    }
    #[test]
    fn a_refresh_of_an_unchanged_folder_changes_nothing_and_a_changed_file_changes_alone() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let state = |view: &SharedRootfs| {
            let fs = view.borrow();
            (fs.names.clone(), fs.cookies.clone(), fs.nodes.clone())
        };
        let before = state(&view);
        view.refresh_mounts().unwrap();
        // Entries of mounted files compare equal only when they are the very same entry.
        assert!(state(&view) == before);
        std::fs::write(sources.0.join("one/nested/inner"), b"longer").unwrap();
        view.refresh_mounts().unwrap();
        let after = state(&view);
        assert!(after.0 == before.0 && after.1 == before.1);
        let changed: Vec<_> = (0..after.2.len()).filter(|id| after.2[*id] != before.2[*id]).collect();
        assert_eq!(changed, [view.borrow().lookup("/", "/tmp/nested/inner", true).unwrap()]);
        assert_eq!(read(&view, "/tmp/nested/inner"), b"longer");
        // A second view of the folder attaches to what is there and looks again.
        std::fs::write(sources.0.join("one/late"), b"late").unwrap();
        let second = base.with_mounts(&[sources.mount("one", "/tmp", true)]).unwrap();
        assert_eq!(read(&second, "/tmp/late"), b"late");
        assert_eq!(read(&view, "/tmp/late"), b"late");
        let shared = view.borrow().lookup("/", "/tmp/value", true);
        assert_eq!(second.borrow().lookup("/", "/tmp/value", true), shared);
    }
    #[test]
    fn what_the_host_removed_after_a_write_does_not_fail_the_next_save() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        {
            let mut fs = view.borrow_mut();
            fs.mkdir("/", "/tmp/folder", 0o755).unwrap();
            let (inner, _) = fs.open("/", "/tmp/folder/inner", 0x41, 0o644).unwrap();
            fs.write(inner, 0, b"written").unwrap();
            let (made, _) = fs.open("/", "/tmp/made", 0x41, 0o644).unwrap();
            fs.write(made, 0, b"written").unwrap();
        }
        std::fs::remove_dir_all(sources.0.join("one/folder")).unwrap();
        std::fs::remove_file(sources.0.join("one/made")).unwrap();
        std::fs::write(sources.0.join("one/made"), b"the host's own").unwrap();
        view.refresh_mounts().unwrap();
        view.checkpoint().unwrap();
        assert_eq!(read(&view, "/tmp/made"), b"the host's own");
        assert_eq!(view.borrow().lookup("/", "/tmp/folder", true), Err(-2));
    }
    #[test]
    fn a_view_is_told_what_changed_in_its_mounted_folders() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let reader = base.with_mounts(&[sources.mount("one", "/tmp", true)]).unwrap();
        let apart = base.with_mounts(&[sources.mount("two", "/tmp", false)]).unwrap();
        let folder = view.borrow().mounts.directories.values().next().unwrap().source.clone();
        let change = |path: &str, deleted, file| MountChange { path: format!("/tmp/{path}"), host: folder.join(path), deleted, file };
        // What a folder held when the view got it is not a change.
        assert_eq!(view.take_mount_changes(), []);
        {
            let mut fs = view.borrow_mut();
            let id = fs.lookup("/", "/tmp/value", true).unwrap();
            fs.write(id, 0, b"a").unwrap();
            fs.write(id, 1, b"b").unwrap();
            fs.hardlink("/", "/tmp/value", "/", "/tmp/link", false).unwrap();
            let (made, _) = fs.open("/", "/tmp/made", 0x41, 0o644).unwrap();
            fs.write(made, 0, b"new").unwrap();
            fs.mkdir("/", "/tmp/folder", 0o755).unwrap();
            fs.rename("/", "/tmp/nested/inner", "/", "/tmp/folder/moved").unwrap();
            // A path made and removed in between never was, as far as the view can tell.
            fs.open("/", "/tmp/brief", 0x41, 0o644).unwrap();
            fs.unlink("/", "/tmp/brief", false).unwrap();
            // Nothing outside the mounted folders is told.
            fs.open("/", "/in-the-base", 0x41, 0o644).unwrap();
        }
        let expected = [
            change("folder", false, false),
            change("folder/moved", false, true),
            change("link", false, true),
            change("made", false, true),
            change("nested/inner", true, false),
            change("value", false, true),
        ];
        assert_eq!(view.take_mount_changes(), expected);
        // Asking takes them; another view of the folder has its own, and a view without it none.
        assert_eq!(view.take_mount_changes(), []);
        assert_eq!(reader.take_mount_changes(), expected);
        assert_eq!(apart.take_mount_changes(), []);
        // Looking at the folder again finds no news in what was done through this filesystem,
        // whether the view had asked before the look or not.
        {
            let mut fs = view.borrow_mut();
            let id = fs.lookup("/", "/tmp/made", true).unwrap();
            fs.write(id, 3, b" and more").unwrap();
        }
        assert_eq!(view.take_mount_changes(), [change("made", false, true)]);
        view.refresh_mounts().unwrap();
        assert_eq!(view.take_mount_changes(), []);
        assert_eq!(reader.take_mount_changes(), [change("made", false, true)]);
        // What the host did is told once the folder is looked at again, whoever looks.
        std::fs::write(folder.join("value"), b"longer than before").unwrap();
        std::fs::write(folder.join("late"), b"late").unwrap();
        std::fs::remove_file(folder.join("made")).unwrap();
        std::fs::remove_dir(folder.join("nested")).unwrap();
        reader.refresh_mounts().unwrap();
        assert_eq!(
            view.take_mount_changes(),
            [
                change("late", false, true),
                // Both names of the one file.
                change("link", false, true),
                change("made", true, false),
                change("nested", true, false),
                change("value", false, true),
            ]
        );
        // A file's times alone are a change too: they are what the host syncs by.
        {
            let fs = view.borrow_mut();
            let id = fs.lookup("/", "/tmp/late", true).unwrap();
            fs.host_times(id, [123456789, 0], [123456789, 0]).unwrap();
        }
        assert_eq!(view.take_mount_changes(), [change("late", false, true)]);
        // A view that is gone keeps no list.
        drop(reader);
        assert_eq!(view.borrow().mounts.journals.borrow().len(), 2);
    }
    #[test]
    fn namespaces_hide_other_mounts_share_base_and_enforce_read_only_per_view() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let a = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let b = base.with_mounts(&[sources.mount("two", "/tmp", false)]).unwrap();
        let ro = base.with_mounts(&[sources.mount("one", "/tmp", true)]).unwrap();
        assert_eq!(read(&a, "/tmp/value"), b"one");
        assert_eq!(read(&b, "/tmp/value"), b"two");
        assert_eq!(base.borrow().lookup("/", "/tmp/value", true), Err(ENOENT));
        {
            let mut fs = a.borrow_mut();
            let id = fs.lookup("/", "/tmp/value", true).unwrap();
            fs.write(id, 0, b"new").unwrap();
            fs.symlink("/", "value", "/tmp/link").unwrap();
            assert_eq!(fs.symlink("/", "../../etc/value", "/tmp/base-link"), Err(-95));
            let base_id = fs.lookup("/", "/etc/value", true).unwrap();
            fs.write(base_id, 0, b"shared").unwrap();
            assert_eq!(fs.hardlink("/", "/tmp/value", "/", "/etc/no", false), Err(-18));
            assert_eq!(fs.rename("/", "/tmp/value", "/", "/etc/no"), Err(-18));
            assert_eq!(fs.unlink("/", "/tmp", true), Err(-16));
            assert_eq!(fs.rename("/", "/tmp", "/", "/moved"), Err(-16));
            fs.rename("/", "/tmp/value", "/", "/tmp/renamed").unwrap();
            fs.hardlink("/", "/tmp/renamed", "/", "/tmp/hard", false).unwrap();
            assert_eq!(fs.nlink(id), 2);
            let root = fs.lookup("/", "/", true).unwrap();
            let entries = fs.entries(root).unwrap();
            assert_eq!(entries.iter().filter(|row| row.2 == "tmp").count(), 1);
            assert!(entries.iter().all(|row| !row.2.contains('\0')));
        }
        assert_eq!(read(&ro, "/tmp/renamed"), b"new");
        assert_eq!(read(&b, "/tmp/value"), b"two");
        assert_eq!(read(&b, "/etc/value"), b"shared");
        {
            let mut fs = ro.borrow_mut();
            let id = fs.lookup("/", "/tmp/renamed", true).unwrap();
            assert_eq!(fs.write(id, 0, b"no"), Err(-30));
            assert_eq!(fs.truncate(id, 0), Err(-30));
            assert_eq!(fs.ensure_writable(id), Err(-30));
            assert_eq!(fs.open("/", "/tmp/renamed", 2, 0), Err(-30));
            assert_eq!(fs.mkdir("/", "/tmp/newdir", 0o755), Err(-30));
            assert_eq!(fs.symlink("/", "x", "/tmp/newlink"), Err(-30));
            assert_eq!(fs.unlink("/", "/tmp/hard", false), Err(-30));
        }
        drop(a);
        assert_eq!(read(&ro, "/tmp/renamed"), b"new");
        drop(ro);
        drop(b);
        assert!(base.borrow().mounts.directories.is_empty());
        assert!(base.borrow().names.keys().all(|name| !name.contains('\0')));
    }
    #[test]
    fn mounted_changes_reach_host_and_stay_out_of_the_base_snapshot() {
        use std::os::unix::fs::MetadataExt;
        let sources = Sources::new();
        let store = sources.0.join("store");
        let base = SharedRootfs::new(Rootfs::persistent_with(&store, 4096, || Ok(Rootfs::fixture())).unwrap());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        {
            let mut fs = view.borrow_mut();
            let (id, _) = fs.open("/", "/tmp/new", 0x42, 0o640).unwrap();
            fs.write(id, 2, b"host-data").unwrap();
            fs.hardlink("/", "/tmp/new", "/", "/tmp/hard", false).unwrap();
            fs.symlink("/", "new", "/tmp/link").unwrap();
            fs.mkdir("/", "/tmp/created", 0o750).unwrap();
            fs.rename("/", "/tmp/nested", "/", "/tmp/moved").unwrap();
            fs.unlink("/", "/tmp/moved/inner", false).unwrap();
            fs.unlink("/", "/tmp/moved", true).unwrap();
            fs.host_chmod(id, 0o751).unwrap();
            fs.host_times(id, [123456789, 0], [123456789, 0]).unwrap();
            // The folder holds all of it, so the base has nothing new to save.
            assert!(!fs.dirty);
        }
        view.checkpoint().unwrap();
        let folder = sources.0.join("one");
        assert_eq!(std::fs::read(folder.join("new")).unwrap(), b"\0\0host-data");
        assert_eq!(std::fs::metadata(folder.join("new")).unwrap().ino(), std::fs::metadata(folder.join("hard")).unwrap().ino());
        assert_eq!(std::fs::metadata(folder.join("new")).unwrap().mode() & 0o777, 0o751);
        assert_eq!(std::fs::metadata(folder.join("new")).unwrap().mtime(), 123456789);
        assert_eq!(std::fs::read_link(folder.join("link")).unwrap(), PathBuf::from("new"));
        assert!(!folder.join("nested").exists() && !folder.join("moved").exists());
        std::fs::write(folder.join("value"), b"external").unwrap();
        {
            let mut fs = view.borrow_mut();
            fs.open("/", "/tmp/value", 0, 0).unwrap();
        }
        assert_eq!(read(&view, "/tmp/value"), b"external");
        drop(view);
        drop(base);
        let base = SharedRootfs::new(Rootfs::persistent_with(&store, 4096, || panic!("must reopen")).unwrap());
        assert_eq!(base.borrow().lookup("/", "/tmp/new", true), Err(ENOENT));
        assert!(base.borrow().lookup("/", "/tmp/loop", false).is_ok());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", true)]).unwrap();
        assert_eq!(read(&view, "/tmp/link"), b"\0\0host-data");
    }
    #[test]
    fn host_replacements_and_symlinked_parents_cannot_redirect_guest_writes() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let outside = sources.0.join("two/value");
        let folder = sources.0.join("one");
        std::fs::rename(folder.join("value"), folder.join("saved")).unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("value")).unwrap();
        {
            let mut fs = view.borrow_mut();
            let id = fs.lookup("/", "/tmp/value", true).unwrap();
            assert_eq!(fs.write(id, 0, b"bad"), Err(-116));
            assert_eq!(fs.open("/", "/tmp/value", 0, 0), Err(-116));
            // The name no longer leads to the file the mount knows: nothing is read through it.
            assert_eq!(fs.file(id), Err(-116));
            assert_eq!(fs.read_at(id, 0, &mut [0; 3]), Err(-116));
        }
        std::fs::rename(folder.join("nested"), folder.join("saved-nested")).unwrap();
        std::os::unix::fs::symlink(sources.0.join("two/nested"), folder.join("nested")).unwrap();
        {
            let mut fs = view.borrow_mut();
            let id = fs.lookup("/", "/tmp/nested/inner", true).unwrap();
            assert!(fs.write(id, 0, b"bad").is_err());
            assert!(fs.file(id).is_err());
            assert_eq!(fs.symlink("/", "../../two/value", "/tmp/escape"), Err(-95));
            assert_eq!(fs.symlink("/", "../../../tmp/value", "/tmp/reenter"), Err(-95));
            assert_eq!(fs.symlink("/", "value", "/tmp/indirect"), Err(-95));
        }
        assert_eq!(std::fs::read(&outside).unwrap(), b"two");
        assert_eq!(std::fs::read(sources.0.join("two/nested/inner")).unwrap(), b"two");
        assert!(!folder.join("escape").exists());
    }
    /// Every host path below `folder` that resolves at all resolves inside it.
    fn assert_host_links_stay_inside(folder: &std::path::Path) {
        let root = folder.canonicalize().unwrap();
        let mut pending = vec![folder.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if let Ok(resolved) = path.canonicalize() {
                    assert!(resolved.starts_with(&root), "{} resolves outside the mount to {}", path.display(), resolved.display());
                }
                if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                    pending.push(path);
                }
            }
        }
    }
    fn link_target(fs: &Rootfs, path: &str) -> String {
        match &fs.nodes[fs.lookup("/", path, false).unwrap()].contents {
            Contents::Symlink(target) => target.clone(),
            _ => panic!("{path} is not a link"),
        }
    }
    #[test]
    fn links_through_a_link_to_an_upper_folder_are_never_exported() {
        // Hole A: `s -> ../..` is fine alone, but `s/..` then climbs from the mount
        // root on the host, while a textual check cancels it against `s`.
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let folder = sources.0.join("one");
        {
            let mut fs = view.borrow_mut();
            fs.mkdir("/", "/tmp/a", 0o755).unwrap();
            fs.mkdir("/", "/tmp/a/b", 0o755).unwrap();
            fs.symlink("/", "../..", "/tmp/a/b/s").unwrap();
            assert_eq!(fs.symlink("/", "a/b/s/../two/value", "/tmp/escape"), Err(-95));
            assert_eq!(fs.symlink("/", "a/b/s/../../two/value", "/tmp/further"), Err(-95));
            assert_eq!(fs.symlink("/", "a/../a/b/s/../two/value", "/tmp/again"), Err(-95));
            assert_eq!(fs.symlink("/", "../../../two/value", "/tmp/a/b/over"), Err(-95));
            assert_eq!(fs.lookup("/", "/tmp/escape", false), Err(ENOENT));
        }
        view.checkpoint().unwrap();
        assert!(std::fs::symlink_metadata(folder.join("escape")).is_err());
        assert!(std::fs::symlink_metadata(folder.join("further")).is_err());
        assert_eq!(std::fs::read_link(folder.join("a/b/s")).unwrap(), PathBuf::from("../.."));
        assert_host_links_stay_inside(&folder);
    }
    #[test]
    fn rename_and_hard_link_keep_moved_links_inside_the_mount() {
        // Hole B: a link valid at its depth escapes once it, or a folder holding it,
        // moves closer to the mount root.
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let folder = sources.0.join("one");
        {
            let mut fs = view.borrow_mut();
            fs.mkdir("/", "/tmp/a", 0o755).unwrap();
            fs.mkdir("/", "/tmp/a/b", 0o755).unwrap();
            fs.symlink("/", "../../two/value", "/tmp/a/b/up").unwrap();
            assert_eq!(fs.rename("/", "/tmp/a/b/up", "/", "/tmp/a/up"), Err(-18));
            assert_eq!(fs.rename("/", "/tmp/a/b/up", "/", "/tmp/up"), Err(-18));
            assert_eq!(fs.rename_no_replace("/tmp/a/b/up", "/tmp/a/up"), Err(-18));
            assert_eq!(fs.hardlink("/", "/tmp/a/b/up", "/", "/tmp/a/up", false), Err(-18));
            assert_eq!(fs.hardlink("/", "/tmp/a/b/up", "/", "/tmp/up", false), Err(-18));
            // Moving the folder that holds the link shallower is refused the same way.
            assert_eq!(fs.rename("/", "/tmp/a/b", "/", "/tmp/b"), Err(-18));
            assert_eq!(link_target(&fs, "/tmp/a/b/up"), "../../two/value");
            // Deeper, or level, stays inside: allowed.
            fs.mkdir("/", "/tmp/a/c", 0o755).unwrap();
            fs.rename("/", "/tmp/a/b/up", "/", "/tmp/a/c/up").unwrap();
            fs.mkdir("/", "/tmp/a/c/d", 0o755).unwrap();
            fs.rename("/", "/tmp/a/c/up", "/", "/tmp/a/c/d/up").unwrap();
            fs.rename("/", "/tmp/a/c", "/", "/tmp/a/b/c").unwrap();
            assert_eq!(fs.rename("/", "/tmp/a/b/c/d", "/", "/tmp/d"), Err(-18));
            // The link's folder is back at depth two: it reaches the mount's own two/value.
            fs.rename("/", "/tmp/a/b/c", "/", "/tmp/c").unwrap();
        }
        view.checkpoint().unwrap();
        assert_eq!(std::fs::read_link(folder.join("c/d/up")).unwrap(), PathBuf::from("../../two/value"));
        assert!(std::fs::symlink_metadata(folder.join("a/up")).is_err());
        assert!(std::fs::symlink_metadata(folder.join("up")).is_err());
        assert!(std::fs::symlink_metadata(folder.join("d")).is_err());
        assert_host_links_stay_inside(&folder);
        assert_eq!(std::fs::read(sources.0.join("two/value")).unwrap(), b"two");
    }
    #[test]
    fn downward_and_leading_parent_links_still_work_and_host_links_still_import() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let folder = sources.0.join("one");
        {
            let mut fs = view.borrow_mut();
            // Package manager shapes: `.bin/x -> ../pkg/bin/x`, `alias -> pkg`.
            fs.mkdir("/", "/tmp/node_modules", 0o755).unwrap();
            fs.mkdir("/", "/tmp/node_modules/.bin", 0o755).unwrap();
            fs.mkdir("/", "/tmp/node_modules/pkg", 0o755).unwrap();
            fs.mkdir("/", "/tmp/node_modules/pkg/bin", 0o755).unwrap();
            let (id, _) = fs.open("/", "/tmp/node_modules/pkg/bin/cli", 0x41, 0o755).unwrap();
            fs.write(id, 0, b"cli").unwrap();
            fs.symlink("/", "pkg", "/tmp/node_modules/alias").unwrap();
            fs.symlink("/", "../pkg/bin/cli", "/tmp/node_modules/.bin/cli").unwrap();
            fs.symlink("/", "./nested/./inner", "/tmp/down").unwrap();
            fs.symlink("/", "../value", "/tmp/nested/up").unwrap();
            fs.symlink("/", "missing/later", "/tmp/dangling").unwrap();
            assert_eq!(fs.file(fs.lookup("/", "/tmp/node_modules/.bin/cli", true).unwrap()).unwrap(), b"cli");
            // Downward links move anywhere; a hard link to a link is allowed when it keeps the rule.
            fs.rename("/", "/tmp/down", "/", "/tmp/nested/down").unwrap();
            fs.hardlink("/", "/tmp/nested/up", "/", "/tmp/node_modules/up", false).unwrap();
        }
        view.checkpoint().unwrap();
        assert_eq!(std::fs::read(folder.join("node_modules/.bin/cli")).unwrap(), b"cli");
        assert_eq!(std::fs::read_link(folder.join("node_modules/.bin/cli")).unwrap(), PathBuf::from("../pkg/bin/cli"));
        assert_eq!(std::fs::read(folder.join("node_modules/up")).unwrap(), b"one");
        assert_host_links_stay_inside(&folder);
        // A link already on the host, even one that leaves the mount, imports as a
        // guest link, resolves in the guest's own tree, and can still be removed.
        std::os::unix::fs::symlink("../two/value", folder.join("planted")).unwrap();
        view.refresh_mounts().unwrap();
        {
            let mut fs = view.borrow_mut();
            assert_eq!(link_target(&fs, "/tmp/planted"), "../two/value");
            assert_eq!(fs.lookup("/", "/tmp/planted", true), Err(ENOENT)); // Guest /two, never the host folder.
            fs.unlink("/", "/tmp/planted", false).unwrap();
        }
        assert!(std::fs::symlink_metadata(folder.join("planted")).is_err());
    }
    #[test]
    fn moves_and_hard_links_recheck_where_a_link_leads_through_an_old_host_link() {
        // `up` was made on the host before the rule existed, in a mount that is not
        // cleaned. A link through `q/up` is accepted while `q/up` does not exist; moving
        // it to where `up` is that old link must be refused.
        let sources = Sources::new();
        let folder = sources.0.join("one");
        std::os::unix::fs::symlink("..", folder.join("up")).unwrap();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        {
            let mut fs = view.borrow_mut();
            fs.mkdir("/", "/tmp/q", 0o755).unwrap();
            fs.symlink("/", "up/two/value", "/tmp/q/f").unwrap();
            assert_eq!(fs.rename("/", "/tmp/q/f", "/", "/tmp/f"), Err(-18));
            assert_eq!(fs.rename_no_replace("/tmp/q/f", "/tmp/f"), Err(-18));
            assert_eq!(fs.hardlink("/", "/tmp/q/f", "/", "/tmp/f", false), Err(-18));
            fs.mkdir("/", "/tmp/q/r", 0o755).unwrap();
            fs.symlink("/", "../up/two/value", "/tmp/q/r/g").unwrap();
            assert_eq!(fs.rename("/", "/tmp/q/r", "/", "/tmp/r"), Err(-18));
            assert_eq!(link_target(&fs, "/tmp/q/r/g"), "../up/two/value");
            // The refused moves changed nothing in the guest.
            assert_eq!(fs.lookup("/", "/tmp/f", false), Err(ENOENT));
            assert_eq!(fs.lookup("/", "/tmp/r", false), Err(ENOENT));
        }
        view.checkpoint().unwrap();
        for name in ["f", "r"] {
            assert!(std::fs::symlink_metadata(folder.join(name)).is_err(), "{name} was moved");
        }
        assert!(folder.join("q/f").canonicalize().is_err());
        assert!(folder.join("q/r/g").canonicalize().is_err());
        assert_eq!(std::fs::read(sources.0.join("two/value")).unwrap(), b"two");
    }
    #[test]
    fn compliant_links_compose_without_leaving_the_mount() {
        // A tail through a name that does not exist yet, which later becomes a
        // compliant link: each link climbs at most its own depth from a real folder.
        let sources = Sources::new();
        let folder = sources.0.join("one");
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        {
            let mut fs = view.borrow_mut();
            fs.mkdir("/", "/tmp/d", 0o755).unwrap();
            fs.symlink("/", "../later/value", "/tmp/d/f").unwrap();
            fs.symlink("/", ".", "/tmp/later").unwrap();
            fs.symlink("/", "..", "/tmp/d/up").unwrap();
            fs.symlink("/", "d/up/d/up/nested/inner", "/tmp/chain").unwrap_err(); // Through an existing link: refused.
            fs.symlink("/", "d/later2/inner", "/tmp/chain").unwrap();
            fs.symlink("/", "../nested", "/tmp/d/later2").unwrap();
        }
        view.checkpoint().unwrap();
        assert_eq!(std::fs::read(folder.join("d/f")).unwrap(), b"one");
        assert_eq!(std::fs::read(folder.join("chain")).unwrap(), b"one");
        assert_host_links_stay_inside(&folder);
    }
    #[test]
    fn app_owned_mounts_remove_rule_breaking_host_links_on_attach_and_refresh() {
        let sources = Sources::new();
        let folder = sources.0.join("one");
        let outside = sources.0.join("two/value");
        std::os::unix::fs::symlink("../two/value", folder.join("escape")).unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("absolute")).unwrap();
        std::os::unix::fs::symlink("../x/../../two/value", folder.join("nested/mid")).unwrap();
        std::os::unix::fs::symlink("value", folder.join("good")).unwrap();
        std::os::unix::fs::symlink("../value", folder.join("nested/back")).unwrap();
        std::os::unix::fs::symlink("missing/later", folder.join("dangling")).unwrap();
        let base = SharedRootfs::new(Rootfs::fixture());
        let owned = DirectoryMount { app_owned: true, ..sources.mount("one", "/tmp", false) };
        let view = base.with_mounts(&[owned]).unwrap();
        for name in ["escape", "absolute", "nested/mid"] {
            assert!(std::fs::symlink_metadata(folder.join(name)).is_err(), "{name} kept");
            assert_eq!(view.borrow().lookup("/", &format!("/tmp/{name}"), false), Err(ENOENT));
        }
        for (name, target) in [("good", "value"), ("nested/back", "../value"), ("dangling", "missing/later")] {
            assert_eq!(std::fs::read_link(folder.join(name)).unwrap(), PathBuf::from(target));
            assert_eq!(link_target(&view.borrow(), &format!("/tmp/{name}")), target);
        }
        assert_eq!(read(&view, "/tmp/good"), b"one");
        assert_host_links_stay_inside(&folder);
        // A link the host gains later goes at the next refresh, with its guest name.
        std::os::unix::fs::symlink("../../two/value", folder.join("nested/late")).unwrap();
        view.refresh_mounts().unwrap();
        assert!(std::fs::symlink_metadata(folder.join("nested/late")).is_err());
        assert_eq!(view.borrow().lookup("/", "/tmp/nested/late", false), Err(ENOENT));
        assert_eq!(std::fs::read(&outside).unwrap(), b"two");
        // A connected folder (not app-owned) is left as the user has it.
        std::os::unix::fs::symlink("../one/value", sources.0.join("two/out")).unwrap();
        let connected = base.with_mounts(&[sources.mount("two", "/tmp", false)]).unwrap();
        connected.refresh_mounts().unwrap();
        assert_eq!(std::fs::read_link(sources.0.join("two/out")).unwrap(), PathBuf::from("../one/value"));
        assert_eq!(link_target(&connected.borrow(), "/tmp/out"), "../one/value");
    }
    #[test]
    fn link_cleanup_never_fails_the_mount() {
        use std::os::unix::fs::PermissionsExt;
        let sources = Sources::new();
        let folder = sources.0.join("one");
        // In a folder without owner write, the unlink is retried after adding it.
        std::os::unix::fs::symlink("../../two/value", folder.join("nested/escape")).unwrap();
        std::fs::set_permissions(folder.join("nested"), std::fs::Permissions::from_mode(0o555)).unwrap();
        let base = SharedRootfs::new(Rootfs::fixture());
        let owned = DirectoryMount { app_owned: true, ..sources.mount("one", "/tmp", false) };
        let view = base.with_mounts(&[owned]).unwrap();
        assert!(std::fs::symlink_metadata(folder.join("nested/escape")).is_err());
        assert_eq!(read(&view, "/tmp/nested/inner"), b"one");
        std::fs::set_permissions(folder.join("nested"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn a_link_cleanup_could_not_remove_is_kept_out_of_the_guest() {
        // An immutable link cannot be unlinked even with owner write on its folder.
        let sources = Sources::new();
        let folder = sources.0.join("one");
        let stuck = folder.join("stuck");
        std::os::unix::fs::symlink("../two/value", &stuck).unwrap();
        let flags = |flag: &str| assert!(std::process::Command::new("chflags").args(["-h", flag]).arg(&stuck).status().unwrap().success());
        flags("uchg");
        let base = SharedRootfs::new(Rootfs::fixture());
        let owned = DirectoryMount { app_owned: true, ..sources.mount("one", "/tmp", false) };
        let view = base.with_mounts(&[owned]).unwrap();
        assert!(std::fs::symlink_metadata(&stuck).is_ok());
        assert_eq!(view.borrow().lookup("/", "/tmp/stuck", false), Err(ENOENT));
        view.refresh_mounts().unwrap();
        assert_eq!(view.borrow().lookup("/", "/tmp/stuck", false), Err(ENOENT));
        assert_eq!(read(&view, "/tmp/value"), b"one");
        flags("nouchg");
    }
    #[test]
    fn nested_mounts_validate_and_failed_setup_releases_budget_and_slots() {
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        let start_bytes = base.borrow().used;
        let nested = base.with_mounts(&[sources.mount("two", "/tmp/nested", true), sources.mount("one", "/tmp", false)]).unwrap();
        assert_eq!(read(&nested, "/tmp/nested/value"), b"two");
        assert_eq!(nested.borrow().lookup("/", "/tmp/nested/inner", true), Err(ENOENT));
        assert_eq!(nested.borrow_mut().rename("/", "/tmp", "/", "/etc/moved"), Err(-16));
        drop(nested);
        assert_eq!(base.borrow().used, start_bytes);
        for _ in 0..100 {
            assert!(base.with_mounts(&[sources.mount("one", "/tmp", false), sources.mount("one", "/tmp/nested", false)]).is_err());
            assert_eq!(base.borrow().used, start_bytes);
            assert!(base.borrow().mounts.namespaces.is_empty());
        }
        assert!(base.borrow().nodes.len() < 30, "failed sessions must reuse released inode slots");
    }
    #[test]
    fn legacy_root_symlink_reaches_mounts_for_reads_writes_and_native_paths() {
        // The apps mount app folders under /var/senko and keep /var/minis -> /var/senko.
        let sources = Sources::new();
        let base = SharedRootfs::new(Rootfs::fixture());
        base.borrow_mut().mkdir("/", "/var", 0o755).unwrap();
        base.borrow_mut().mkdir("/", "/var/senko", 0o755).unwrap();
        base.borrow_mut().symlink("/", "/var/senko", "/var/minis").unwrap();
        base.prepare_mount_targets(&["/var/senko/workspace".into()]).unwrap();
        let view = base.with_mounts(&[sources.mount("one", "/var/senko/workspace", false)]).unwrap();
        assert_eq!(read(&view, "/var/minis/workspace/value"), b"one");
        assert_eq!(read(&view, "/var/minis/workspace/nested/inner"), b"one");
        {
            let mut fs = view.borrow_mut();
            let (id, _) = fs.open("/", "/var/minis/workspace/written", 0x41, 0o644).unwrap();
            fs.write(id, 0, b"through alias").unwrap();
        }
        view.checkpoint().unwrap();
        assert_eq!(std::fs::read(sources.0.join("one/written")).unwrap(), b"through alias");
        let fs = view.borrow();
        let resolved = fs.resolve("/", "/var/minis/workspace/value", true, false).unwrap();
        assert_eq!(resolved, "/var/senko/workspace/value");
        assert_eq!(fs.native_host_path(&resolved, false).unwrap(), Some(sources.0.join("one/value").canonicalize().unwrap()));
    }
    #[test]
    fn mount_preparation_is_atomic_and_refuses_guest_symlink_ancestors() {
        let base = SharedRootfs::new(Rootfs::fixture());
        base.prepare_mount_targets(&["/var/minis/workspace".into(), "/var/minis/offloads".into()]).unwrap();
        assert!(base.borrow().lookup("/", "/var/minis/workspace", true).is_ok());
        base.borrow_mut().symlink("/", "/tmp", "/var/redirect").unwrap();
        let names = base.borrow().names.clone();
        assert!(base.prepare_mount_targets(&["/new/path".into(), "/var/redirect/unsafe".into()]).is_err());
        assert_eq!(base.borrow().names, names);
        assert!(base.prepare_mount_targets(&["/var/../tmp".into()]).is_err());
        let sources = Sources::new();
        let view = base.with_mounts(&[sources.mount("one", "/var/minis/workspace", false)]).unwrap();
        assert!(view.prepare_mount_targets(&["/var/minis/workspace/escape".into()]).is_err());
        assert!(!sources.0.join("one/escape").exists());
    }
}
