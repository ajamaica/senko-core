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
    /// in it that break host_link_target's rule are removed when the folder
    /// they are in is listed for a view and on every refresh, so links made
    /// before the rule existed cannot stay where the guest goes.
    pub app_owned: bool,
}
pub(super) struct Binding {
    pub target: String,
    pub mount: u64,
    pub read_only: bool,
}
/// A mounted host folder. Only the part of it a view has gone into is held: a name in it is read
/// (one `stat`) when a path is resolved through it, and a folder is listed when its entries are
/// asked for, so what a session pays follows what it touches, not how much the folder holds.
struct Directory {
    source: PathBuf,
    prefix: String,
    host: host::HostDirectory,
    app_owned: bool,
    /// Goes up each time a view attaches the folder and each time it is looked at whole. What
    /// was read in this round is held as the host had it then; what was read in an earlier one
    /// is read again before it is used.
    round: u64,
    /// The round each name in it was last read in.
    seen: BTreeMap<String, u64>,
    /// The round each folder in it (by inode) was last listed in: every name the host had in it
    /// then was read, and it had no other.
    listed: BTreeMap<usize, u64>,
    /// The last round that listed every folder in it: while it is the current one, no part of
    /// the folder is unknown.
    whole: u64,
    /// The inode of each host file held, and the host file of each inode.
    inodes: BTreeMap<host::Identity, usize>,
    files: BTreeMap<usize, host::Identity>,
    /// Inodes without a name that an open file or a mapping was still holding.
    unnamed: BTreeSet<usize>,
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
    /// The round each mount was in when the view got it. A folder last listed before that round
    /// is new to the view: what is found in it then is what it held, not a change.
    since: BTreeMap<u64, u64>,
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
    /// Set while a name is read from the host: the round it was read in before (0 for never).
    /// What is found is a change only to the views that had the folder by then.
    listing: Cell<Option<u64>>,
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
        && old.links == new.links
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
    /// Look at every folder of this view's mounts again, whole: what the host changed behind
    /// this filesystem is held, and is a change to each view that had the folder it is in. Each
    /// mount is published atomically after bounded, no-follow import and capacity checks.
    pub(crate) fn refresh_mounts(&mut self) -> std::result::Result<(), Error> {
        let mounts: BTreeSet<_> =
            self.mounts.namespaces.get(&self.mounts.active).into_iter().flatten().map(|binding| binding.mount).collect();
        for mount in mounts {
            self.refresh_mount(mount)?;
        }
        Ok(())
    }
    /// Hold every folder of this view's mounts, so that what a host program changes from here on
    /// is told by the next `refresh_mounts`. Nothing is read when all of it is held already.
    pub(crate) fn hold_mounts_whole(&mut self) -> std::result::Result<(), Error> {
        let mounts: BTreeSet<_> =
            self.mounts.namespaces.get(&self.mounts.active).into_iter().flatten().map(|binding| binding.mount).collect();
        for mount in mounts {
            let directory = &self.mounts.directories[&mount];
            if directory.whole != directory.round {
                self.refresh_mount(mount)?;
            }
        }
        Ok(())
    }
    fn mount_mapped(&self, id: usize) -> bool {
        self.leases.get(&id).is_some_and(|lease| lease.strong_count() != 0)
            || self.file_pages.range((id, 0)..=(id, usize::MAX)).any(|(_, (page, _))| page.strong_count() != 0)
    }
    /// An inode for a host file the mount did not hold.
    fn mount_inode(&mut self, mount: u64, identity: host::Identity, node: Node) -> usize {
        let id = if let Some(id) = self.mounts.free.pop() {
            self.nodes[id] = node;
            id
        } else {
            self.nodes.push(node);
            self.nodes.len() - 1
        };
        self.mounts.owners.insert(id, mount);
        let directory = self.mounts.directories.get_mut(&mount).unwrap();
        if let Some(other) = directory.inodes.insert(identity, id) {
            // Another file had the number before: it goes once its names have.
            directory.files.remove(&other);
            directory.unnamed.insert(other);
        }
        directory.files.insert(id, identity);
        id
    }
    /// Mounted inode `id` may have lost its last name: it goes, unless an open file or a mapping
    /// still holds it, in which case it is looked at again later.
    fn unname(&mut self, mount: u64, id: usize) {
        if self.ensure_index().paths.get(id).is_some_and(|paths| !paths.is_empty()) {
            self.mounts.directories.get_mut(&mount).unwrap().unnamed.remove(&id);
            return;
        }
        if self.mount_mapped(id) {
            self.mounts.directories.get_mut(&mount).unwrap().unnamed.insert(id);
            return;
        }
        self.nodes[id] = Node::new(Contents::File(Data::empty()), 0o100600);
        self.mounts.owners.remove(&id);
        self.mounts.unsettled.remove(&id);
        self.mounts.free.push(id);
        self.leases.remove(&id);
        let pages: Vec<_> = self.file_pages.range((id, 0)..=(id, usize::MAX)).map(|(key, _)| *key).collect();
        for key in pages {
            self.file_pages.remove(&key);
        }
        let directory = self.mounts.directories.get_mut(&mount).unwrap();
        directory.listed.remove(&id);
        directory.unnamed.remove(&id);
        if let Some(identity) = directory.files.remove(&id)
            && directory.inodes.get(&identity) == Some(&id)
        {
            directory.inodes.remove(&identity);
        }
    }
    fn sweep_unnamed(&mut self, mount: u64) {
        for id in self.mounts.directories[&mount].unnamed.clone() {
            self.unname(mount, id);
        }
    }
    /// The name `path` of mount `mount` leads nowhere now; `tell` when that is news to the views.
    /// Returns the inode it led to, which `unname` then looks at.
    fn drop_mount_name(&mut self, mount: u64, path: &str, tell: bool) -> Option<usize> {
        let id = self.names.remove(path)?;
        self.cookies.remove(path);
        self.index_remove(path, id); // While the inode still says what kind the name was.
        let directory = self.mounts.directories.get_mut(&mount).unwrap();
        directory.seen.remove(path);
        directory.host.forget(path[directory.prefix.len()..].trim_start_matches('/'));
        if tell {
            self.note_removed(path);
        }
        Some(id)
    }
    /// The round the name `path` was last read in, alone or with its folder; 0 for never. A view
    /// that got the mount after it never had the name.
    fn known_round(&self, mount: u64, path: &str) -> u64 {
        let directory = &self.mounts.directories[&mount];
        let folder = FsIndex::parent(path).and_then(|folder| self.names.get(folder));
        let listed = folder.and_then(|id| directory.listed.get(id)).copied().unwrap_or(0);
        listed.max(directory.seen.get(path).copied().unwrap_or(0))
    }
    /// Every name at or below `path` goes, each news to the views that had its folder, and
    /// each inode left without a name.
    fn drop_mount_tree(&mut self, mount: u64, path: &str) {
        let names: Vec<_> = self
            .names
            .range(path.to_owned()..)
            .take_while(|(name, _)| name.starts_with(path))
            .filter(|(name, _)| contains(path, name))
            .map(|(name, _)| (name.clone(), self.known_round(mount, name)))
            .collect();
        let outer = self.mounts.listing.get();
        let mut inodes = BTreeSet::new();
        for (name, round) in &names {
            self.mounts.listing.set(Some(*round));
            inodes.extend(self.drop_mount_name(mount, name, true));
        }
        self.mounts.listing.set(outer);
        for id in inodes {
            self.unname(mount, id);
        }
    }
    /// The folder at `folder` (a name in the pool) holds the entries `listing`, by their names
    /// in it. Only what differs from what was held is touched. With `whole`, names the listing
    /// lacks stay: the caller, who has every folder of the mount, has taken them away already.
    fn hold_listing(&mut self, mount: u64, folder: &str, listing: Vec<(String, host::Identity, Node)>, whole: bool) -> Result<()> {
        let folder_id = self.names[folder];
        let held: BTreeSet<String> = self.ensure_index().children.get(folder).map(|children| children.names.clone()).unwrap_or_default();
        if !whole {
            let names = listing.iter().filter(|(name, ..)| !held.contains(&format!("{folder}/{name}"))).count();
            let inodes = {
                let known = &self.mounts.directories[&mount].inodes;
                listing.iter().filter(|(_, identity, _)| !known.contains_key(identity)).count()
            };
            if inodes > self.mounts.free.len() + MAX_ENTRIES.saturating_sub(self.nodes.len()) {
                self.reclaim_unreferenced_nodes();
            }
            if self.names.len() + names > MAX_ENTRIES || inodes > self.mounts.free.len() + MAX_ENTRIES.saturating_sub(self.nodes.len()) {
                return Err(-12);
            }
        }
        let mut found = BTreeSet::new();
        let mut met = BTreeSet::new();
        let mut changed = Vec::new();
        for (name, identity, node) in listing {
            let path = format!("{folder}/{name}");
            let before = self.known_round(mount, &path);
            self.hold_name(mount, &path, identity, node, whole, before, &mut met, &mut changed);
            found.insert(path);
        }
        if !whole {
            for gone in held.difference(&found) {
                self.drop_mount_tree(mount, gone);
            }
        }
        for (id, before) in changed {
            self.mounts.listing.set(Some(before));
            self.note_changed(id);
        }
        self.mounts.listing.set(None);
        let directory = self.mounts.directories.get_mut(&mount).unwrap();
        directory.listed.insert(folder_id, directory.round);
        Ok(())
    }
    /// The name `path` of mount `mount` leads to host file `identity`, which is `node` now. Only
    /// what differs from what was held is touched, and is news to the views that had the name
    /// by round `before`. `met` and `changed` are the caller's for the whole of one look: the
    /// inodes it came across, and the files whose change it notes when every name is in place.
    /// `whole` is `hold_listing`'s. Leaves `before` set for the notes.
    #[allow(clippy::too_many_arguments)]
    fn hold_name(
        &mut self,
        mount: u64,
        path: &str,
        identity: host::Identity,
        node: Node,
        whole: bool,
        before: u64,
        met: &mut BTreeSet<usize>,
        changed: &mut Vec<(usize, u64)>,
    ) {
        // What is found is news to a view that had this name before, and to no other.
        self.mounts.listing.set(Some(before));
        let directory = matches!(node.contents, Contents::Dir);
        // A host file that was a folder and is none now (or the other way) is another file
        // under a number the host used again.
        let known = self.mounts.directories[&mount]
            .inodes
            .get(&identity)
            .copied()
            .filter(|id| matches!(self.nodes[*id].contents, Contents::Dir) == directory);
        let id = match known {
            Some(id) => {
                let written = self.mounts.unsettled.remove(&id);
                if met.insert(id) && !same_entry(&self.nodes[id], &node) {
                    // A file written here differs from what was held for it by that write
                    // alone, which every view was told of; a folder's own times change with
                    // its entries, which are noted themselves.
                    if matches!(node.contents, Contents::File(_)) && !written {
                        changed.push((id, before));
                    }
                    self.nodes[id] = node;
                    self.refresh_file_pages(id);
                }
                id
            }
            None => {
                let id = self.mount_inode(mount, identity, node);
                met.insert(id);
                id
            }
        };
        if directory && !whole {
            // A folder has one name: the host moved it here, with all it holds.
            let elsewhere: Vec<_> = self.ensure_index().paths.get(id).into_iter().flatten().filter(|held| *held != path).cloned().collect();
            for old in elsewhere {
                self.drop_mount_tree(mount, &old);
            }
        }
        let at = self.names.get(path).copied();
        if at != Some(id) {
            if let Some(other) = at {
                if !whole && matches!(self.nodes[other].contents, Contents::Dir) {
                    // What the folder that was here held is not in the one that is here now.
                    let below: Vec<_> =
                        self.ensure_index().children.get(path).map(|children| children.names.iter().cloned().collect()).unwrap_or_default();
                    for name in below {
                        self.drop_mount_tree(mount, &name);
                    }
                }
                self.drop_mount_name(mount, path, false);
                self.unname(mount, other);
            }
            self.cookies.insert(path.to_owned(), self.next_cookie);
            self.next_cookie += 1;
            self.index_add(path, id);
            self.note_added(path, at.is_some());
            self.names.insert(path.to_owned(), id);
        }
        let held = self.mounts.directories.get_mut(&mount).unwrap();
        held.host.know(path[held.prefix.len()..].trim_start_matches('/'), identity);
        match held.seen.get_mut(path) {
            Some(round) => *round = held.round,
            None => {
                held.seen.insert(path.to_owned(), held.round);
            }
        }
    }
    /// A file or folder was just made at `path` in mount `mount`, as inode `id`: the mount holds
    /// the host file made for it, and a new folder is known to hold nothing.
    pub(super) fn made_in_mount(&mut self, mount: u64, path: &str, id: usize) {
        let folder = matches!(self.nodes[id].contents, Contents::Dir);
        let directory = self.mounts.directories.get_mut(&mount).unwrap();
        directory.seen.insert(path.to_owned(), directory.round);
        if let Some(identity) = directory.host.identity_at(path[directory.prefix.len()..].trim_start_matches('/')) {
            if let Some(other) = directory.inodes.insert(identity, id) {
                directory.files.remove(&other);
                directory.unnamed.insert(other);
            }
            directory.files.insert(id, identity);
        }
        if folder {
            directory.listed.insert(id, directory.round);
        }
    }
    /// Inode `id` just lost its name `path`: a mounted one goes with its last (see `unname`),
    /// and any other is looked at when inodes are next reclaimed.
    pub(super) fn lost_name(&mut self, path: &str, id: usize) {
        if let Some(&mount) = self.mounts.owners.get(&id) {
            self.mounts.directories.get_mut(&mount).unwrap().seen.remove(path);
            self.unname(mount, id);
        } else {
            self.unnamed.push(id);
        }
    }
    /// The name `from` was just moved to `to` here, on the host too: it is as well known there.
    pub(super) fn moved_in_mount(&mut self, from: &str, to: &str) {
        if let Some(directory) = mount_of(from).and_then(|mount| self.mounts.directories.get_mut(&mount))
            && let Some(round) = directory.seen.remove(from)
        {
            directory.seen.insert(to.to_owned(), round);
        }
    }
    /// Before the name `path` (a name in the pool) is looked up: a name of a mount that was not
    /// read in the mount's current round is read, and leads to what the host has there now. A
    /// name made here in this round is known without a look, and so is every name of a folder
    /// listed in it.
    pub(super) fn see_mounted(&mut self, path: &str) -> Result<()> {
        self.see_entry(path, false)
    }
    /// `again`: also when the name was read in this round, because the host was given it to
    /// write to.
    fn see_entry(&mut self, path: &str, again: bool) -> Result<()> {
        let Some(mount) = mount_of(path) else {
            return Ok(());
        };
        let (Some((folder, _)), Some(directory)) = (path.rsplit_once('/'), self.mounts.directories.get(&mount)) else {
            return Ok(());
        };
        let seen = directory.seen.get(path).copied().unwrap_or(0);
        if !again && seen == directory.round {
            return Ok(());
        }
        let Some(&folder_id) = self.names.get(folder) else {
            return Ok(());
        };
        let listed = directory.listed.get(&folder_id).copied().unwrap_or(0);
        if !again && listed == directory.round && !self.names.contains_key(path) || !matches!(self.nodes[folder_id].contents, Contents::Dir)
        {
            return Ok(());
        }
        let keep = |parent: &str, target: &str| host_link_target(parent, target).is_ok();
        let mut links = host::LinkSweep::default();
        let found = directory.host.look(
            path[directory.prefix.len()..].trim_start_matches('/'),
            directory.app_owned.then_some(&keep),
            &mut links,
        )?;
        if links.removed > 0 || !links.failed.is_empty() {
            eprintln!("senko-runtime: mount link cleanup removed {}, failed {}", links.removed, links.failed.len());
        }
        let Some((identity, node)) = found else {
            if self.names.contains_key(path) {
                self.drop_mount_tree(mount, path);
            }
            return Ok(());
        };
        let name = !self.names.contains_key(path);
        let inode = directory
            .inodes
            .get(&identity)
            .is_none_or(|id| matches!(self.nodes[*id].contents, Contents::Dir) != matches!(node.contents, Contents::Dir));
        if inode && self.mounts.free.is_empty() && self.nodes.len() >= MAX_ENTRIES {
            self.reclaim_unreferenced_nodes();
        }
        if name && self.names.len() >= MAX_ENTRIES || inode && self.mounts.free.is_empty() && self.nodes.len() >= MAX_ENTRIES {
            return Err(-12);
        }
        let mut changed = Vec::new();
        self.hold_name(mount, path, identity, node, false, seen.max(listed), &mut BTreeSet::new(), &mut changed);
        for (id, _) in changed {
            self.note_changed(id);
        }
        self.mounts.listing.set(None);
        Ok(())
    }
    /// Before the entries of `folder` (a name in the pool) are used as a whole: a folder of a
    /// mount that was not listed in the mount's current round is listed (one `stat` per entry),
    /// and holds what the host has in it now. A folder made here in this round is known without
    /// a look.
    pub(super) fn list_mounted(&mut self, folder: &str) -> Result<()> {
        self.list_mounted_folder(folder, false)
    }
    /// `again`: also when the folder was listed in this round, because the host was given a
    /// path in it to write to.
    fn list_mounted_folder(&mut self, folder: &str, again: bool) -> Result<()> {
        let Some(mount) = mount_of(folder) else {
            return Ok(());
        };
        let (Some(&id), Some(directory)) = (self.names.get(folder), self.mounts.directories.get(&mount)) else {
            return Ok(());
        };
        if !again && directory.listed.get(&id) == Some(&directory.round) || !matches!(self.nodes[id].contents, Contents::Dir) {
            return Ok(());
        }
        let keep = |parent: &str, target: &str| host_link_target(parent, target).is_ok();
        let listing =
            directory.host.list(folder[directory.prefix.len()..].trim_start_matches('/'), directory.app_owned.then_some(&keep))?;
        if listing.links.removed > 0 || !listing.links.failed.is_empty() {
            eprintln!("senko-runtime: mount link cleanup removed {}, failed {}", listing.links.removed, listing.links.failed.len());
        }
        self.hold_listing(mount, folder, listing.entries, false)
    }
    /// `list_mounted` for `folder` and every folder below it: what a caller needs who is about
    /// to act on all of it at once (a rename moves every entry; a host program writes into it).
    pub(super) fn list_mounted_tree(&mut self, folder: &str) -> Result<()> {
        self.list_mounted_folders(folder, false)
    }
    fn list_mounted_folders(&mut self, folder: &str, again: bool) -> Result<()> {
        if mount_of(folder).is_none() {
            return Ok(());
        }
        let mut folders = vec![folder.to_owned()];
        while let Some(folder) = folders.pop() {
            self.list_mounted_folder(&folder, again)?;
            let index = self.ensure_index();
            if let Some(children) = index.children.get(&folder) {
                folders
                    .extend(children.names.iter().filter(|name| matches!(self.nodes[self.names[*name]].contents, Contents::Dir)).cloned());
            }
        }
        Ok(())
    }
    /// The host is about to be given the mounted path `path` (as the view names it) to write to:
    /// all it holds is held here first, so that `look_again` can tell what the host changed. A
    /// path with nothing at it is held as that: what the host makes there is a change.
    pub(crate) fn hold_lent(&mut self, path: &str) -> Result<()> {
        let physical = self.physical(path).into_owned();
        self.see_entry(&physical, false)?;
        if !self.names.contains_key(&physical)
            && let Some(directory) = mount_of(&physical).and_then(|mount| self.mounts.directories.get_mut(&mount))
        {
            directory.seen.insert(physical.clone(), directory.round);
        }
        self.list_mounted_tree(&physical)
    }
    /// The host was given the mounted paths `paths` (as the view names them) to write to and is
    /// done: what it made, changed or removed there is held now, and is a change to each view
    /// that has the folder. A path that is a folder is looked at with all it holds.
    pub(crate) fn look_again(&mut self, paths: &[String]) -> Result<()> {
        for path in paths {
            let physical = self.physical(path).into_owned();
            // A folder above it that the host removed or replaced is read first: the path is
            // then what the folder there now holds under its name.
            let mut at = physical.as_str();
            while let Err(error) = self.see_entry(at, true) {
                if !matches!(error, -2 | -20 | -116) {
                    return Err(error);
                }
                let Some(folder) = FsIndex::parent(at) else {
                    break;
                };
                at = folder;
            }
            if at != physical {
                match self.see_entry(&physical, true) {
                    Err(-2 | -20 | -116) => {}
                    seen => seen?,
                }
            }
            match self.list_mounted_folders(&physical, true) {
                Err(-2 | -20 | -116) => {}
                listed => listed?,
            }
            if !self.names.contains_key(&physical)
                && let Some(directory) = mount_of(&physical).and_then(|mount| self.mounts.directories.get_mut(&mount))
            {
                directory.seen.remove(&physical); // Still nothing there, and nobody waits for it now.
            }
        }
        Ok(())
    }
    /// A view attaches mount `mount`: the folder must still be where it was, and from here on
    /// each name in it is read again before a path is resolved through it.
    fn attach_mount(&mut self, mount: u64) -> std::result::Result<(), Error> {
        let directory = &self.mounts.directories[&mount];
        directory.host.same_folder(&directory.source).map_err(|errno| Error::Io(format!("Mount refresh failed: {errno}")))?;
        directory.host.checkpoint().map_err(|errno| Error::Io(format!("Mount checkpoint before refresh failed: {errno}")))?;
        let (identity, node) = directory.host.root_entry().map_err(|errno| Error::Io(format!("Mount refresh failed: {errno}")))?;
        let prefix = directory.prefix.clone();
        if let Some(&id) = self.names.get(&prefix) {
            if !same_entry(&self.nodes[id], &node) {
                self.nodes[id] = node;
            }
        } else {
            if self.nodes.len() >= MAX_ENTRIES && self.mounts.free.is_empty() {
                self.reclaim_unreferenced_nodes();
            }
            if self.names.len() >= MAX_ENTRIES || self.nodes.len() >= MAX_ENTRIES && self.mounts.free.is_empty() {
                return Err(Error::Limit("mounted rootfs entries"));
            }
            let id = self.mount_inode(mount, identity, node);
            self.cookies.insert(prefix.clone(), self.next_cookie);
            self.next_cookie += 1;
            self.index_add(&prefix, id);
            self.names.insert(prefix, id);
            self.mounts.directories[&mount].host.know("", identity);
        }
        self.mounts.directories.get_mut(&mount).unwrap().round += 1;
        self.sweep_unnamed(mount);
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
        let relative = |name: &str| name[prefix.len()..].trim_start_matches('/').to_owned();
        let held: Vec<_> = self
            .names
            .range(prefix.clone()..)
            .take_while(|(path, _)| contains(&prefix, path))
            .map(|(path, id)| (path.clone(), *id))
            .collect();
        if self.names.len() - held.len() + snapshot.entries.len() > MAX_ENTRIES {
            return Err(Error::Limit("mounted rootfs entries"));
        }
        // An inode goes with its host file, unless an open file or a mapping holds it; one is
        // needed for each host file not held, or held as the other kind.
        let mut kinds = BTreeMap::new();
        for (identity, node) in snapshot.entries.values() {
            kinds.entry(*identity).or_insert(matches!(node.contents, Contents::Dir));
        }
        let leaving: Vec<_> = directory.files.iter().filter(|(_, identity)| !kinds.contains_key(identity)).map(|(id, _)| *id).collect();
        let released = leaving.iter().filter(|id| !self.mount_mapped(**id)).count();
        let needed = kinds
            .iter()
            .filter(|(identity, folder)| {
                directory.inodes.get(identity).is_none_or(|id| matches!(self.nodes[*id].contents, Contents::Dir) != **folder)
            })
            .count();
        if needed > self.mounts.free.len() + released + MAX_ENTRIES.saturating_sub(self.nodes.len()) {
            self.reclaim_unreferenced_nodes();
        }
        if needed > self.mounts.free.len() + released + MAX_ENTRIES.saturating_sub(self.nodes.len()) {
            return Err(Error::Limit("mounted rootfs inodes"));
        }
        // All fallible operations finish before changing the view. From here on only what
        // differs is touched, so looking again at a folder nobody changed costs its walk alone.
        self.mounts.directories.get_mut(&mount).unwrap().round += 1;
        // Names the host no longer has go first, each news to the views that had its folder.
        let gone: Vec<_> = held
            .iter()
            .filter(|(path, _)| !snapshot.entries.contains_key(&relative(path)))
            .map(|(path, _)| (path, self.known_round(mount, path)))
            .collect();
        for (path, round) in gone {
            self.mounts.listing.set(Some(round));
            self.drop_mount_name(mount, path, true);
        }
        self.mounts.listing.set(None);
        for id in leaving {
            self.unname(mount, id);
        }
        let mut folders: BTreeMap<String, Vec<(String, host::Identity, Node)>> = BTreeMap::new();
        for (path, (identity, node)) in snapshot.entries {
            if path.is_empty() {
                let root = self.names[&prefix];
                if !same_entry(&self.nodes[root], &node) {
                    self.nodes[root] = node;
                }
                folders.entry(path).or_default();
                continue;
            }
            if matches!(node.contents, Contents::Dir) {
                folders.entry(path.clone()).or_default();
            }
            let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
            folders.entry(folder.to_owned()).or_default().push((name.to_owned(), identity, node));
        }
        // A folder's name is there once the folder above it is held: they come in that order.
        for (folder, listing) in folders {
            let folder = if folder.is_empty() { prefix.clone() } else { format!("{prefix}/{folder}") };
            self.hold_listing(mount, &folder, listing, true).map_err(|_| Error::Limit("mounted rootfs entries"))?;
        }
        self.sweep_unnamed(mount);
        let directory = self.mounts.directories.get_mut(&mount).unwrap();
        directory.whole = directory.round;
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
        let since = self.mounts.namespaces[&namespace].iter().map(|b| (b.mount, self.mounts.directories[&b.mount].round)).collect();
        self.mounts.journals.get_mut().insert(namespace, Journal { since, ..Journal::default() });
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
            // The folder is opened once and names itself: its name is not worked out from the
            // path first, a call for every part of it, and then opened by that name.
            let (folder, source) = match host::open_folder(&request.source) {
                Ok(opened) => opened,
                Err(error) => {
                    return Err(match std::fs::symlink_metadata(&request.source) {
                        Ok(metadata) if !metadata.is_dir() => Error::UnsupportedElf("mount source must be a trusted directory"),
                        Ok(_) => Error::Io(format!("Mount open failed: {error}")),
                        Err(missing) => Error::Io(missing.to_string()),
                    });
                }
            };
            let mount = if let Some((&mount, directory)) = self.mounts.directories.iter_mut().find(|(_, dir)| dir.source == source) {
                directory.app_owned |= request.app_owned;
                mount
            } else {
                let host = host::HostDirectory::hold(folder);
                self.mounts.next = self.mounts.next.checked_add(1).ok_or(Error::Limit("mount identifiers"))?;
                let mount = self.mounts.next;
                let prefix = format!("\0{mount}");
                self.mounts.directories.insert(
                    mount,
                    Directory {
                        source,
                        prefix,
                        host,
                        app_owned: request.app_owned,
                        round: 0,
                        seen: BTreeMap::new(),
                        listed: BTreeMap::new(),
                        whole: 0,
                        inodes: BTreeMap::new(),
                        files: BTreeMap::new(),
                        unnamed: BTreeSet::new(),
                    },
                );
                mount
            };
            // A view starts from the folder as it is now: nothing in it is read until a path
            // goes there. A mount that cannot be attached goes again when the namespace is
            // released.
            self.attach_mount(mount)?;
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
        let listing = self.mounts.listing.get();
        let mut journals = self.mounts.journals.borrow_mut();
        for (namespace, journal) in journals.iter_mut() {
            if self.mounts.namespaces.get(namespace).is_some_and(|bindings| bindings.iter().any(|binding| binding.mount == mount))
                && listing.is_none_or(|round| journal.since.get(&mount).is_some_and(|since| *since <= round))
            {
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
        (node.mode, node.mtime, node.atime, node.ctime, node.links) = (read.mode, read.mtime, read.atime, read.ctime, read.links);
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
        let paths = self.mounts.journals.get_mut().get_mut(&self.mounts.active).map(|journal| {
            journal.files.clear();
            std::mem::take(&mut journal.paths)
        });
        let mut changes = Vec::new();
        for (physical, existed) in paths.unwrap_or_default() {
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
        let mut fs = fs.borrow_mut();
        fs.file_at(path, true).unwrap().to_vec()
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
        view.refresh_mounts().unwrap(); // All of the folder is held from here on.
        let before = state(&view);
        view.refresh_mounts().unwrap();
        // Entries of mounted files compare equal only when they are the very same entry.
        assert!(state(&view) == before);
        std::fs::write(sources.0.join("one/nested/inner"), b"longer").unwrap();
        view.refresh_mounts().unwrap();
        let after = state(&view);
        assert!(after.0 == before.0 && after.1 == before.1);
        let changed: Vec<_> = (0..after.2.len()).filter(|id| after.2[*id] != before.2[*id]).collect();
        assert_eq!(changed, [view.borrow_mut().lookup("/", "/tmp/nested/inner", true).unwrap()]);
        assert_eq!(read(&view, "/tmp/nested/inner"), b"longer");
        // A second view of the folder attaches to what is there and looks again.
        std::fs::write(sources.0.join("one/late"), b"late").unwrap();
        let second = base.with_mounts(&[sources.mount("one", "/tmp", true)]).unwrap();
        assert_eq!(read(&second, "/tmp/late"), b"late");
        assert_eq!(read(&view, "/tmp/late"), b"late");
        let shared = view.borrow_mut().lookup("/", "/tmp/value", true);
        assert_eq!(second.borrow_mut().lookup("/", "/tmp/value", true), shared);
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
        assert_eq!(view.borrow_mut().lookup("/", "/tmp/folder", true), Err(-2));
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
            let mut fs = view.borrow_mut();
            let id = fs.lookup("/", "/tmp/late", true).unwrap();
            fs.host_times(id, [123456789, 0], [123456789, 0]).unwrap();
        }
        assert_eq!(view.take_mount_changes(), [change("late", false, true)]);
        // A view that is gone keeps no list.
        drop(reader);
        assert_eq!(view.borrow().mounts.journals.borrow().len(), 2);
    }
    /// The names of the mounted folders held, as the host names them from the folder.
    fn held(fs: &SharedRootfs) -> Vec<String> {
        let fs = fs.borrow();
        fs.names
            .keys()
            .filter(|name| name.starts_with('\0'))
            .filter_map(|name| name.split_once('/'))
            .map(|(_, rest)| rest.to_owned())
            .collect()
    }
    #[test]
    fn a_name_is_read_when_a_path_reaches_it_and_a_folder_when_it_is_listed() {
        let sources = Sources::new();
        let folder = sources.0.join("one");
        for name in ["a", "b", "c"] {
            std::fs::write(folder.join("nested").join(name), name).unwrap();
        }
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        // Nothing in the folder is read for a view that goes nowhere in it.
        assert_eq!(held(&view), [""; 0]);
        assert!(view.borrow_mut().lookup("/", "/elsewhere", true).is_err());
        assert_eq!(held(&view), [""; 0]);
        // A path is read name by name, and nothing beside it.
        assert_eq!(read(&view, "/tmp/nested/b"), b"b");
        assert_eq!(held(&view), ["nested", "nested/b"]);
        // A name the host lacks is not there, and is not held.
        assert_eq!(view.borrow_mut().lookup("/", "/tmp/nested/none", true), Err(ENOENT));
        assert_eq!(held(&view), ["nested", "nested/b"]);
        // The entries of a folder are the ones the host has in it, and no folder below is read.
        let listed = {
            let mut fs = view.borrow_mut();
            let id = fs.lookup("/", "/tmp", true).unwrap();
            let mut names: Vec<_> = fs.entries(id).unwrap().into_iter().map(|(_, _, name, _)| name).collect();
            names.sort();
            names
        };
        assert_eq!(listed, [".", "..", "nested", "value"]);
        assert_eq!(held(&view), ["nested", "nested/b", "value"]);
        // Within one view's time a name read once is not read again: the folder is as it was
        // when the view went there. The next view reads it again.
        std::fs::write(folder.join("nested/b"), b"changed").unwrap();
        std::fs::remove_file(folder.join("value")).unwrap();
        assert!(view.borrow_mut().lookup("/", "/tmp/value", true).is_ok());
        let next = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        assert_eq!(read(&next, "/tmp/nested/b"), b"changed");
        assert_eq!(next.borrow_mut().lookup("/", "/tmp/value", true), Err(ENOENT));
        assert_eq!(held(&next), ["nested", "nested/b"]);
    }
    #[test]
    fn a_mounted_file_has_the_names_the_host_has_for_it() {
        let sources = Sources::new();
        let folder = sources.0.join("one");
        std::fs::hard_link(folder.join("value"), folder.join("nested/other")).unwrap();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let mut fs = view.borrow_mut();
        // Its count is the host's, whichever of its names a path has reached.
        let id = fs.lookup("/", "/tmp/value", true).unwrap();
        assert_eq!(fs.nlink(id), 2);
        assert_eq!(fs.lookup("/", "/tmp/nested/other", true), Ok(id));
        fs.hardlink("/", "/tmp/value", "/", "/tmp/third", false).unwrap();
        assert_eq!(fs.nlink(id), 3);
        fs.unlink("/", "/tmp/nested/other", false).unwrap();
        fs.unlink("/", "/tmp/third", false).unwrap();
        assert_eq!(fs.nlink(id), 1);
    }
    #[test]
    fn what_a_view_finds_first_is_not_a_change_and_what_changed_since_is_one() {
        let sources = Sources::new();
        let folder = sources.0.join("one");
        let base = SharedRootfs::new(Rootfs::fixture());
        let first = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let source = first.borrow().mounts.directories.values().next().unwrap().source.clone();
        let change = |path: &str, deleted, file| MountChange { path: format!("/tmp/{path}"), host: source.join(path), deleted, file };
        assert_eq!(read(&first, "/tmp/value"), b"one");
        assert_eq!(read(&first, "/tmp/nested/inner"), b"one");
        assert_eq!(first.take_mount_changes(), []);
        // The host changes what the first view read, and something it never read.
        std::fs::write(folder.join("value"), b"longer").unwrap();
        std::fs::remove_file(folder.join("nested/inner")).unwrap();
        std::fs::write(folder.join("unread"), b"new").unwrap();
        // A second view reads the folder as it is now: nothing in it is a change to that view,
        // and what differs from what the first one read is a change to the first.
        let second = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        assert_eq!(read(&second, "/tmp/value"), b"longer");
        assert_eq!(second.borrow_mut().lookup("/", "/tmp/nested/inner", true), Err(ENOENT));
        assert_eq!(read(&second, "/tmp/unread"), b"new");
        assert_eq!(second.take_mount_changes(), []);
        assert_eq!(first.take_mount_changes(), [change("nested/inner", true, false), change("value", false, true)]);
        assert_eq!(read(&first, "/tmp/value"), b"longer");
        // What the second view writes is a change to both.
        {
            let mut fs = second.borrow_mut();
            let id = fs.lookup("/", "/tmp/unread", true).unwrap();
            fs.write(id, 0, b"old").unwrap();
        }
        assert_eq!(first.take_mount_changes(), [change("unread", false, true)]);
        assert_eq!(second.take_mount_changes(), [change("unread", false, true)]);
    }
    #[test]
    fn a_path_lent_to_the_host_is_read_again_alone() {
        let sources = Sources::new();
        let folder = sources.0.join("one");
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        let source = view.borrow().mounts.directories.values().next().unwrap().source.clone();
        let change = |path: &str, deleted, file| MountChange { path: format!("/tmp/{path}"), host: source.join(path), deleted, file };
        let lent = ["/tmp/value".to_owned(), "/tmp/made".to_owned(), "/tmp/nested".to_owned()];
        {
            let mut fs = view.borrow_mut();
            for path in &lent {
                fs.resolve("/", path, true, true).unwrap();
                fs.hold_lent(path).unwrap();
            }
        }
        assert_eq!(held(&view), ["nested", "nested/inner", "value"]);
        // The host writes where it was lent a path, and beside it.
        std::fs::write(folder.join("value"), b"written by the host").unwrap();
        std::fs::write(folder.join("made"), b"made").unwrap();
        std::fs::write(folder.join("nested/more"), b"more").unwrap();
        std::fs::remove_file(folder.join("nested/inner")).unwrap();
        std::fs::write(folder.join("beside"), b"beside").unwrap();
        view.borrow_mut().look_again(&lent).unwrap();
        assert_eq!(held(&view), ["made", "nested", "nested/more", "value"]);
        assert_eq!(
            view.take_mount_changes(),
            [
                change("made", false, true),
                change("nested/inner", true, false),
                change("nested/more", false, true),
                change("value", false, true)
            ]
        );
        assert_eq!(read(&view, "/tmp/value"), b"written by the host");
        // A lent path whose folder the host removed is gone with the folder.
        std::fs::remove_dir_all(folder.join("nested")).unwrap();
        view.borrow_mut().look_again(&["/tmp/nested/more".to_owned()]).unwrap();
        assert_eq!(held(&view), ["made", "value"]);
        assert_eq!(view.take_mount_changes(), [change("nested", true, false), change("nested/more", true, false)]);
    }
    #[test]
    fn a_folder_nobody_listed_is_moved_and_removed_with_all_it_holds() {
        let sources = Sources::new();
        let folder = sources.0.join("one");
        std::fs::create_dir(folder.join("nested/deep")).unwrap();
        std::fs::write(folder.join("nested/deep/leaf"), b"leaf").unwrap();
        let base = SharedRootfs::new(Rootfs::fixture());
        let view = base.with_mounts(&[sources.mount("one", "/tmp", false)]).unwrap();
        {
            let mut fs = view.borrow_mut();
            // A folder that holds something is not removed, whether anyone looked into it or not.
            assert_eq!(fs.unlink("/", "/tmp/nested", true), Err(-39));
            // A move takes every entry along, also the ones no path went to.
            fs.rename("/", "/tmp/nested", "/", "/tmp/moved").unwrap();
        }
        assert_eq!(held(&view), ["moved", "moved/deep", "moved/deep/leaf", "moved/inner"]);
        assert_eq!(read(&view, "/tmp/moved/deep/leaf"), b"leaf");
        assert_eq!(std::fs::read(folder.join("moved/deep/leaf")).unwrap(), b"leaf");
        assert!(!folder.join("nested").exists());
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
        assert_eq!(base.borrow_mut().lookup("/", "/tmp/value", true), Err(ENOENT));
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
        assert_eq!(base.borrow_mut().lookup("/", "/tmp/new", true), Err(ENOENT));
        assert!(base.borrow_mut().lookup("/", "/tmp/loop", false).is_ok());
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
        // The view has the folders as they were before the host swaps what is in them.
        assert!(view.borrow_mut().lookup("/", "/tmp/value", true).is_ok());
        assert!(view.borrow_mut().lookup("/", "/tmp/nested/inner", true).is_ok());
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
    fn link_target(fs: &mut Rootfs, path: &str) -> String {
        let id = fs.lookup("/", path, false).unwrap();
        match &fs.nodes[id].contents {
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
            assert_eq!(link_target(&mut fs, "/tmp/a/b/up"), "../../two/value");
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
            assert_eq!(fs.file_at("/tmp/node_modules/.bin/cli", true).unwrap(), b"cli");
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
            assert_eq!(link_target(&mut fs, "/tmp/planted"), "../two/value");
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
            assert_eq!(link_target(&mut fs, "/tmp/q/r/g"), "../up/two/value");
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
    fn app_owned_mounts_remove_rule_breaking_host_links_where_the_guest_goes_and_on_refresh() {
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
        // A link goes when a path reaches it, which is before the guest can see it.
        assert!(std::fs::symlink_metadata(folder.join("nested/mid")).is_ok());
        for name in ["escape", "absolute", "nested/mid"] {
            assert_eq!(view.borrow_mut().lookup("/", &format!("/tmp/{name}"), false), Err(ENOENT));
            assert!(std::fs::symlink_metadata(folder.join(name)).is_err(), "{name} kept");
        }
        for (name, target) in [("good", "value"), ("nested/back", "../value"), ("dangling", "missing/later")] {
            assert_eq!(std::fs::read_link(folder.join(name)).unwrap(), PathBuf::from(target));
            assert_eq!(link_target(&mut view.borrow_mut(), &format!("/tmp/{name}")), target);
        }
        assert_eq!(read(&view, "/tmp/good"), b"one");
        assert_host_links_stay_inside(&folder);
        // A link the host gains later goes at the next refresh, with its guest name.
        std::os::unix::fs::symlink("../../two/value", folder.join("nested/late")).unwrap();
        view.refresh_mounts().unwrap();
        assert!(std::fs::symlink_metadata(folder.join("nested/late")).is_err());
        assert_eq!(view.borrow_mut().lookup("/", "/tmp/nested/late", false), Err(ENOENT));
        assert_eq!(std::fs::read(&outside).unwrap(), b"two");
        // A connected folder (not app-owned) is left as the user has it.
        std::os::unix::fs::symlink("../one/value", sources.0.join("two/out")).unwrap();
        let connected = base.with_mounts(&[sources.mount("two", "/tmp", false)]).unwrap();
        connected.refresh_mounts().unwrap();
        assert_eq!(std::fs::read_link(sources.0.join("two/out")).unwrap(), PathBuf::from("../one/value"));
        assert_eq!(link_target(&mut connected.borrow_mut(), "/tmp/out"), "../one/value");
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
        assert_eq!(view.borrow_mut().lookup("/", "/tmp/nested/escape", false), Err(ENOENT));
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
        assert_eq!(view.borrow_mut().lookup("/", "/tmp/stuck", false), Err(ENOENT));
        view.refresh_mounts().unwrap();
        assert_eq!(view.borrow_mut().lookup("/", "/tmp/stuck", false), Err(ENOENT));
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
        assert_eq!(nested.borrow_mut().lookup("/", "/tmp/nested/inner", true), Err(ENOENT));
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
    fn a_mounted_folder_is_named_by_the_folder_itself_and_a_link_to_one_is_refused() {
        let sources = Sources::new();
        std::os::unix::fs::symlink(sources.0.join("one"), sources.0.join("link")).unwrap();
        std::fs::create_dir(sources.0.join("through")).unwrap();
        std::os::unix::fs::symlink(sources.0.join("one"), sources.0.join("through/one")).unwrap();
        std::os::unix::fs::symlink(&sources.0, sources.0.join("around")).unwrap();
        let real = sources.0.join("one").canonicalize().unwrap();
        // A link on the way to the folder is resolved, and the name is the one the host has.
        assert_eq!(host::folder_name(&sources.0.join("around/one")).unwrap(), real);
        assert_eq!(host::folder_name(&sources.0.join("around/around/one/../one/.")).unwrap(), real);
        let base = SharedRootfs::new(Rootfs::fixture());
        let view =
            base.with_mounts(&[DirectoryMount { source: sources.0.join("around/one"), ..sources.mount("one", "/tmp", false) }]).unwrap();
        assert_eq!(read(&view, "/tmp/value"), b"one");
        assert_eq!(view.borrow().mounts.directories.values().next().unwrap().source, real);
        // The same folder by two names is one mount.
        assert!(
            base.with_mounts(&[
                DirectoryMount { source: sources.0.join("around/one"), ..sources.mount("one", "/tmp", false) },
                sources.mount("one", "/etc", false)
            ])
            .is_err()
        );
        drop(view);
        // The last name must be the folder: not a link to it, a file, or nothing.
        assert_eq!(host::folder_name(&sources.0.join("link")).unwrap_err().kind(), std::io::ErrorKind::NotADirectory);
        assert_eq!(host::folder_name(&sources.0.join("one/value")).unwrap_err().kind(), std::io::ErrorKind::NotADirectory);
        assert_eq!(host::folder_name(&sources.0.join("none")).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        for name in ["link", "through/one", "one/value"] {
            let refused = base.with_mounts(&[DirectoryMount { source: sources.0.join(name), ..sources.mount("one", "/tmp", false) }]);
            assert!(matches!(refused, Err(Error::UnsupportedElf("mount source must be a trusted directory"))), "{name}");
        }
        assert!(matches!(
            base.with_mounts(&[DirectoryMount { source: sources.0.join("none"), ..sources.mount("one", "/tmp", false) }]),
            Err(Error::Io(_))
        ));
        assert!(base.borrow().mounts.namespaces.is_empty());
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
        let mut fs = view.borrow_mut();
        let resolved = fs.resolve("/", "/var/minis/workspace/value", true, false).unwrap();
        assert_eq!(resolved, "/var/senko/workspace/value");
        assert_eq!(fs.native_host_path(&resolved, false).unwrap(), Some(sources.0.join("one/value").canonicalize().unwrap()));
    }
    #[test]
    fn mount_preparation_is_atomic_and_refuses_guest_symlink_ancestors() {
        let base = SharedRootfs::new(Rootfs::fixture());
        base.prepare_mount_targets(&["/var/minis/workspace".into(), "/var/minis/offloads".into()]).unwrap();
        assert!(base.borrow_mut().lookup("/", "/var/minis/workspace", true).is_ok());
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
