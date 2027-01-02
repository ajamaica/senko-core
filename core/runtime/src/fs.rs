//! Guest filesystem. Guest paths never reach host filesystem calls.
mod confine;
mod data;
mod host;
mod legacy;
mod mounts;
mod store;
mod transfer;
use crate::Error;
pub use confine::Confinement;
pub(crate) use data::{DEMAND_PAGE_MIN, Data, DataKey, Spool, Stored};
pub use host::folder_name;
pub use legacy::LegacyEntry;
pub use mounts::{DirectoryMount, MountChange};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    io::Read,
    path::Path,
    rc::{Rc, Weak},
    sync::Arc,
};
pub(crate) use transfer::Transfer;
pub(crate) const ENOENT: i64 = -2;
pub(super) const MAX_ENTRIES: usize = 131_072;
pub(crate) type Result<T> = std::result::Result<T, i64>;
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Contents {
    File(Data),
    Dir,
    Null,
    /// Virtual special inode. Never open a host device, FIFO, or socket.
    Special(u32),
    Symlink(String),
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Node {
    pub contents: Contents,
    pub mode: u32,
    pub mtime: [u64; 2],
    pub atime: [u64; 2],
    pub ctime: [u64; 2],
    pub uid: u32,
    pub gid: u32,
    /// How many names the host has for a mounted file, as last read there; 0 for any other.
    pub links: u32,
}
impl Node {
    fn contents_len(&self) -> usize {
        if let Contents::File(data) = &self.contents { data.resident() } else { 0 }
    }
    pub(crate) fn device(&self) -> Option<u32> {
        match self.contents {
            Contents::Null => Some(0x103),
            Contents::Special(rdev) if self.mode & 0o170000 == 0o20000 => Some(rdev),
            _ => None,
        }
    }
    fn new(contents: Contents, mode: u32) -> Self {
        let time = now();
        Self { contents, mode, mtime: time, atime: time, ctime: time, uid: 0, gid: 0, links: 0 }
    }
}
pub(crate) fn now() -> [u64; 2] {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    [d.as_secs(), u64::from(d.subsec_nanos())]
}
type CachedFilePage = (Weak<RefCell<[u8; 4096]>>, Rc<Cell<bool>>);
pub(crate) struct InodeLease {
    host: Option<host::PinnedFile>,
}
/// Directory and link index over `Rootfs::names`. Built on first use, then kept in step by
/// `index_add` and `index_remove`, so a create or delete costs the entry it touches rather than a
/// rebuild over every name. Bulk changes drop it instead (`invalidate_index`).
#[derive(Default, Debug, PartialEq, Eq)]
struct FsIndex {
    names_len: usize,
    /// Names of each inode, sorted.
    paths: Vec<Vec<String>>,
    children: HashMap<String, Children>,
}
#[derive(Default, Debug, PartialEq, Eq)]
struct Children {
    names: BTreeSet<String>,
    /// How many of `names` are directories; each one links back to its parent.
    directories: u32,
}
impl FsIndex {
    /// The directory holding `name`; the root and a mount's own root have none.
    fn parent(name: &str) -> Option<&str> {
        let (parent, _) = name.rsplit_once('/').filter(|_| name != "/")?;
        Some(if parent.is_empty() { "/" } else { parent })
    }
    fn add(&mut self, name: &str, id: usize, directory: bool) {
        if self.paths.len() <= id {
            self.paths.resize_with(id + 1, Vec::new);
        }
        let paths = &mut self.paths[id];
        if let Err(at) = paths.binary_search_by(|path| path.as_str().cmp(name)) {
            paths.insert(at, name.to_owned());
        }
        if let Some(parent) = Self::parent(name) {
            if !self.children.contains_key(parent) {
                self.children.insert(parent.to_owned(), Children::default());
            }
            let children = self.children.get_mut(parent).unwrap();
            if children.names.insert(name.to_owned()) {
                children.directories += u32::from(directory);
            }
        }
    }
    fn remove(&mut self, name: &str, id: usize, directory: bool) {
        if let Some(paths) = self.paths.get_mut(id)
            && let Ok(at) = paths.binary_search_by(|path| path.as_str().cmp(name))
        {
            paths.remove(at);
        }
        if let Some(parent) = Self::parent(name)
            && let Some(children) = self.children.get_mut(parent)
        {
            if children.names.remove(name) {
                children.directories -= u32::from(directory);
            }
            if children.names.is_empty() {
                self.children.remove(parent);
            }
        }
    }
}

pub struct Rootfs {
    pub(crate) names: BTreeMap<String, usize>,
    pub(crate) nodes: Vec<Node>,
    cookies: BTreeMap<String, u64>,
    next_cookie: u64,
    used: usize,
    budget: usize,
    pub(crate) dirty: bool,
    store: Option<store::Store>,
    file_pages: BTreeMap<(usize, usize), CachedFilePage>,
    mounts: mounts::Mounts,
    leases: BTreeMap<usize, Weak<InodeLease>>,
    index: RefCell<Option<FsIndex>>,
    /// Files whose contents the runtime writes at each open, such as /proc/meminfo, by inode.
    generated: BTreeMap<usize, &'static str>,
    /// Inodes of the base filesystem that lost a name and may have none left: what
    /// `reclaim_unnamed` looks at, instead of at every inode.
    unnamed: Vec<usize>,
    /// Names were replaced in bulk: any inode may be without one.
    unnamed_anywhere: bool,
}
impl Rootfs {
    pub(crate) fn native_stub(&mut self, path: &str) -> Result<String> {
        if !store::valid_path(path) || path == "/" || path.len() > 4096 || self.mount_for(path).is_some() {
            return Err(-22);
        }
        let mut parent = String::new();
        let parts: Vec<_> = path[1..].split('/').collect();
        for part in &parts[..parts.len() - 1] {
            parent.push('/');
            parent.push_str(part);
            if self.lookup("/", &parent, true) == Err(ENOENT) {
                self.mkdir("/", &parent, 0o755)?;
            }
        }
        let resolved = self.resolve("/", path, true, true)?;
        if self.mount_for(&resolved).is_some() {
            return Err(-95);
        }
        if self.lookup("/", &resolved, true) == Err(ENOENT) {
            let (id, _) = self.open("/", &resolved, 0x41, 0o755)?;
            self.write(id, 0, b"#!/bin/sh\nprintf '%s\\n' 'Command unavailable in this session' >&2\nexit 127\n")?;
        }
        // A regular file, whatever it holds: its bytes are not read to know that.
        let id = self.lookup("/", &resolved, true)?;
        self.file_len(id)?;
        Ok(resolved)
    }
    /// Import a trusted rootfs directory without following symlinks. Guest changes stay in memory.
    pub fn import(path: &Path, budget: usize) -> std::result::Result<Self, Error> {
        Self::import_tree(path, budget, true)
    }
    fn import_tree(path: &Path, budget: usize, devices: bool) -> std::result::Result<Self, Error> {
        let mut fs = Self {
            names: BTreeMap::new(),
            nodes: Vec::new(),
            cookies: BTreeMap::new(),
            next_cookie: 3,
            used: 0,
            budget,
            dirty: false,
            store: None,
            file_pages: BTreeMap::new(),
            mounts: mounts::Mounts::default(),
            leases: BTreeMap::new(),
            index: RefCell::new(None),
            generated: BTreeMap::new(),
            unnamed: Vec::new(),
            unnamed_anywhere: false,
        };
        fs.insert("/".into(), Node::new(Contents::Dir, 0o40755)).map_err(|_| Error::Limit("rootfs entries"))?;
        if !std::fs::symlink_metadata(path).map_err(|e| Error::Io(e.to_string()))?.is_dir() {
            return Err(Error::UnsupportedElf("rootfs must be a directory"));
        }
        fs.import_dir(path, "/", 0, &mut BTreeMap::new())?;
        if devices {
            fs.ensure_devices().map_err(|_| Error::Limit("rootfs entries"))?;
        }
        Ok(fs)
    }
    /// The character devices the runtime implements (null, zero, full, random,
    /// urandom). Also run when a saved store loads, so stores written before a
    /// device existed gain it. Existing entries, including user replacements, stay.
    pub(crate) fn ensure_devices(&mut self) -> Result<()> {
        if self.lookup("/", "/dev", true).is_err() {
            return Ok(());
        }
        for (name, contents) in [
            ("null", Contents::Null),
            ("zero", Contents::Special(0x105)),
            ("full", Contents::Special(0x107)),
            ("random", Contents::Special(0x108)),
            ("urandom", Contents::Special(0x109)),
        ] {
            let path = format!("/dev/{name}");
            if !self.names.contains_key(&path) {
                self.insert(path, Node::new(contents, 0o20666))?;
            }
        }
        Ok(())
    }
    /// Frees the inodes that lost their last name since this was last asked, unless an open
    /// file or a mapping still holds one: it is looked at again next time. Costs what was
    /// unlinked, not what the filesystem holds.
    pub(super) fn reclaim_unnamed(&mut self) {
        if self.unnamed_anywhere || self.unnamed.len() > self.nodes.len() / 16 {
            // As many as a walk over every inode settles faster.
            self.reclaim_unreferenced_nodes();
        } else {
            self.reclaim_listed();
        }
    }
    fn reclaim_listed(&mut self) {
        if self.unnamed.is_empty() {
            return;
        }
        let mut unnamed = std::mem::take(&mut self.unnamed);
        unnamed.sort_unstable();
        unnamed.dedup();
        let named: Vec<bool> = {
            let index = self.ensure_index();
            unnamed.iter().map(|id| index.paths.get(*id).is_some_and(|paths| !paths.is_empty())).collect()
        };
        for (id, named) in unnamed.into_iter().zip(named) {
            // One freed already is in the free list, or has a name again.
            if named || self.mounts.owners.contains_key(&id) || self.mounts.free.contains(&id) {
                continue;
            }
            if self.leases.get(&id).is_some_and(|lease| lease.strong_count() > 0)
                || self.file_pages.range((id, 0)..=(id, usize::MAX)).any(|(_, (page, _))| page.strong_count() != 0)
            {
                self.unnamed.push(id);
                continue;
            }
            self.used = self.used.saturating_sub(self.nodes[id].contents_len());
            self.nodes[id] = Node::new(Contents::File(Data::empty()), 0o100600);
            self.leases.remove(&id);
            self.generated.remove(&id);
            let pages: Vec<_> = self.file_pages.range((id, 0)..=(id, usize::MAX)).map(|(key, _)| *key).collect();
            for key in pages {
                self.file_pages.remove(&key);
            }
            self.mounts.free.push(id);
        }
    }
    /// Frees every inode without a name that nothing holds: a walk over all of them.
    pub(super) fn reclaim_unreferenced_nodes(&mut self) {
        self.unnamed.clear();
        self.unnamed_anywhere = false;
        let mut live = vec![false; self.nodes.len()];
        for &id in self.names.values() {
            live[id] = true;
        }
        for &id in &self.mounts.free {
            live[id] = true;
        }
        let mut reclaimed = Vec::new();
        for (id, is_live) in live.iter().enumerate() {
            if *is_live || self.mounts.owners.contains_key(&id) {
                continue;
            }
            if self.leases.get(&id).is_some_and(|lease| lease.strong_count() > 0) {
                self.unnamed.push(id);
                continue;
            }
            if self.file_pages.range((id, 0)..=(id, usize::MAX)).any(|(_, (page, _))| page.strong_count() != 0) {
                self.unnamed.push(id);
                continue;
            }
            reclaimed.push(id);
        }
        for id in reclaimed {
            self.used = self.used.saturating_sub(self.nodes[id].contents_len());
            self.nodes[id] = Node::new(Contents::File(Data::empty()), 0o100600);
            self.leases.remove(&id);
            self.generated.remove(&id);
            self.file_pages.retain(|(node, _), _| *node != id);
            self.mounts.free.push(id);
        }
    }
    /// Inode `id` changed. Only the base filesystem is saved: a mounted folder's entries live in
    /// the folder itself, so a change to one of them leaves the saved index as it is.
    pub(crate) fn changed(&mut self, id: usize) {
        if !self.mounts.owners.contains_key(&id) {
            self.dirty = true;
        }
    }
    /// The name `physical` was added, removed or replaced (see `changed`).
    fn changed_name(&mut self, physical: &str) {
        if !physical.starts_with('\0') {
            self.dirty = true;
        }
    }
    fn insert(&mut self, path: String, node: Node) -> Result<usize> {
        if self.nodes.len() >= MAX_ENTRIES && self.mounts.free.is_empty() {
            self.reclaim_unreferenced_nodes();
        }
        if self.names.len() >= MAX_ENTRIES || self.nodes.len() >= MAX_ENTRIES && self.mounts.free.is_empty() {
            return Err(-28);
        }
        self.ensure_path_writable(&path)?;
        self.ensure_confined_creatable(&path, matches!(node.contents, Contents::Dir))?;
        let mount = self.mount_for(&path).map(|binding| binding.mount);
        self.host_create(&path, &node)?;
        // The host made the file, empty; it holds whatever is written from here on.
        let node = if mount.is_some() && matches!(node.contents, Contents::File(_)) {
            Node { contents: Contents::File(Data::hosted(0)), ..node }
        } else {
            node
        };
        let path = self.physical(&path).into_owned();
        let id = if let Some(id) = self.mounts.free.pop() {
            self.nodes[id] = node;
            id
        } else {
            let id = self.nodes.len();
            self.nodes.push(node);
            id
        };
        if let Some(mount) = mount {
            self.mounts.owners.insert(id, mount);
            self.mounts.unsettled.insert(id); // The host gave it its own times.
            self.made_in_mount(mount, &path, id);
        }
        self.changed_name(&path);
        self.note_added(&path, false);
        self.cookies.insert(path.clone(), self.next_cookie);
        self.next_cookie += 1;
        self.index_add(&path, id);
        self.names.insert(path, id);
        Ok(id)
    }
    /// Add read-only files whose contents `set_generated` supplies when they are opened. A name the
    /// guest already uses stays as it is, and so does a rootfs without the directory.
    pub(crate) fn add_generated(&mut self, paths: &[&'static str]) {
        // They are not saved, so adding them is not a change to save either.
        let dirty = self.dirty;
        for path in paths {
            let parent = path.rsplit_once('/').map_or("/", |(parent, _)| parent);
            let usable = self.lookup("/", parent, false).is_ok_and(|id| matches!(self.nodes[id].contents, Contents::Dir));
            if usable
                && self.mount_for(path).is_none()
                && !self.names.contains_key(*path)
                && let Ok(id) = self.insert((*path).into(), Node::new(Contents::File(Data::empty()), 0o100444))
            {
                self.generated.insert(id, path);
            }
        }
        self.dirty = dirty;
    }
    pub(crate) fn generated(&self, id: usize) -> Option<&'static str> {
        self.generated.get(&id).copied()
    }
    pub(crate) fn set_generated(&mut self, id: usize, contents: String) {
        self.used = self.used - self.nodes[id].contents_len() + contents.len();
        self.nodes[id].contents = Contents::File(contents.into_bytes().into());
        self.nodes[id].mtime = now();
        self.nodes[id].ctime = self.nodes[id].mtime;
        self.refresh_file_pages(id);
    }
    /// Room on the volume behind inode `id`, as (total, free) bytes: the store's or mounted folder's
    /// volume, or the byte budget of a filesystem held in memory.
    pub(crate) fn space(&self, id: usize) -> Result<(u64, u64)> {
        let directory = match self.mounts.owners.get(&id) {
            Some(mount) => Some(self.mounts.source(*mount)),
            None => self.store.as_ref().map(store::Store::directory),
        };
        let Some(directory) = directory else {
            return Ok((self.budget as u64, self.budget.saturating_sub(self.used) as u64));
        };
        let volume = rustix::fs::statvfs(directory).map_err(|_| -5i64)?;
        Ok((volume.f_blocks.saturating_mul(volume.f_frsize), volume.f_bavail.saturating_mul(volume.f_frsize)))
    }
    /// The mounted folders this view sees, as (target, read-only).
    pub(crate) fn mounted(&self) -> Vec<(String, bool)> {
        self.mounts.bindings().filter(|(target, _)| self.ensure_visible(target).is_ok()).map(|(t, r)| (t.to_owned(), r)).collect()
    }
    /// Names in use and the most there can be.
    pub(crate) fn entries_used(&self) -> (u64, u64) {
        (self.names.len() as u64, MAX_ENTRIES as u64)
    }
    fn import_dir(
        &mut self,
        host: &Path,
        guest: &str,
        depth: usize,
        links: &mut BTreeMap<(u64, u64), usize>,
    ) -> std::result::Result<(), Error> {
        if depth > 64 {
            return Err(Error::Limit("rootfs directory depth"));
        }
        for entry in std::fs::read_dir(host).map_err(|e| Error::Io(e.to_string()))? {
            let entry = entry.map_err(|e| Error::Io(e.to_string()))?;
            let name = entry.file_name().into_string().map_err(|_| Error::UnsupportedElf("non-UTF8 rootfs path"))?;
            let path = format!("{}{name}", if guest == "/" { "/".to_owned() } else { format!("{guest}/") });
            if path.len() > 4096 {
                return Err(Error::Limit("rootfs path length"));
            }
            let metadata = std::fs::symlink_metadata(entry.path()).map_err(|e| Error::Io(e.to_string()))?;
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                metadata.permissions().mode()
            };
            #[cfg(not(unix))]
            let mode = if metadata.is_dir() { 0o40755 } else { 0o100755 };
            #[cfg(unix)]
            let identity = {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            };
            #[cfg(not(unix))]
            let identity = (0, self.nodes.len() as u64);
            if !metadata.is_dir()
                && let Some(&id) = links.get(&identity)
            {
                if self.names.len() >= MAX_ENTRIES {
                    return Err(Error::Limit("rootfs entries"));
                }
                self.index_add(&path, id);
                self.names.insert(path.clone(), id);
                self.cookies.insert(path, self.next_cookie);
                self.next_cookie += 1;
                continue;
            }
            let contents = if metadata.file_type().is_symlink() {
                Contents::Symlink(
                    std::fs::read_link(entry.path())
                        .map_err(|e| Error::Io(e.to_string()))?
                        .into_os_string()
                        .into_string()
                        .map_err(|_| Error::UnsupportedElf("non-UTF8 rootfs symlink"))?,
                )
            } else if metadata.is_dir() {
                Contents::Dir
            } else if metadata.is_file() {
                if let Some(objects) = data::import_objects() {
                    // A persistent store's first import: stream to disk, never into memory.
                    let stored = data::store_file(&objects, &entry.path(), metadata.len()).map_err(|e| Error::Io(e.to_string()))?;
                    Contents::File(Data::Stored(Arc::new(stored)))
                } else {
                    let remaining = self.budget.saturating_sub(self.used);
                    if metadata.len() > remaining as u64 {
                        return Err(Error::Limit("rootfs bytes"));
                    }
                    let mut data = Vec::new();
                    std::fs::File::open(entry.path())
                        .map_err(|e| Error::Io(e.to_string()))?
                        .take(remaining as u64 + 1)
                        .read_to_end(&mut data)
                        .map_err(|e| Error::Io(e.to_string()))?;
                    if data.len() > remaining {
                        return Err(Error::Limit("rootfs bytes"));
                    }
                    self.used += data.len();
                    Contents::File(data.into())
                }
            } else {
                return Err(Error::UnsupportedElf("rootfs special file"));
            };
            self.insert(
                path.clone(),
                Node {
                    contents,
                    mode,
                    atime: metadata
                        .accessed()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or([0, 0], |d| [d.as_secs(), u64::from(d.subsec_nanos())]),
                    ctime: now(),
                    uid: 0,
                    gid: 0,
                    links: 0,
                    mtime: metadata
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or([0, 0], |d| [d.as_secs(), u64::from(d.subsec_nanos())]),
                },
            )
            .map_err(|_| Error::Limit("rootfs entries"))?;
            links.insert(identity, self.names[&path]);
            if metadata.is_dir() {
                self.import_dir(&entry.path(), &path, depth + 1, links)?;
            }
        }
        Ok(())
    }
    pub(super) fn invalidate_index(&self) {
        *self.index.borrow_mut() = None;
    }
    fn build_index(&self) -> FsIndex {
        let mut index = FsIndex { names_len: self.names.len(), ..Default::default() };
        index.paths.resize_with(self.nodes.len(), Vec::new);
        for (name, &id) in &self.names {
            index.add(name, id, matches!(self.nodes[id].contents, Contents::Dir));
        }
        index
    }
    fn ensure_index(&self) -> std::cell::Ref<'_, FsIndex> {
        {
            let mut slot = self.index.borrow_mut();
            if slot.as_ref().is_none_or(|index| index.names_len != self.names.len()) {
                *slot = Some(self.build_index());
            }
        }
        std::cell::Ref::map(self.index.borrow(), |slot| slot.as_ref().unwrap())
    }
    /// Record `name`, just added to `names` for inode `id`, in an index that is already built.
    fn index_add(&mut self, name: &str, id: usize) {
        if let Some(index) = self.index.get_mut() {
            index.add(name, id, matches!(self.nodes[id].contents, Contents::Dir));
            index.names_len += 1;
        }
    }
    /// Drop `name`, just removed from `names`, from an index that is already built.
    fn index_remove(&mut self, name: &str, id: usize) {
        if let Some(index) = self.index.get_mut() {
            index.remove(name, id, matches!(self.nodes[id].contents, Contents::Dir));
            index.names_len -= 1;
        }
    }
    pub(crate) fn resolve(&mut self, cwd: &str, path: &str, follow: bool, missing: bool) -> Result<String> {
        if path.is_empty() {
            return Err(ENOENT);
        }
        if path.contains('\0') {
            return Err(-22);
        }
        if path.len() > 4096 {
            return Err(-36);
        }
        let mut current = String::with_capacity(cwd.len() + path.len() + 2);
        if !path.starts_with('/') && cwd != "/" {
            current.push_str(cwd.trim_end_matches('/'));
        }
        let mut iter = path.split('/').peekable();
        let mut pending: Option<VecDeque<String>> = None;
        let mut links = 0;
        loop {
            let (part_owned, has_more): (Cow<'_, str>, bool) = if let Some(queue) = pending.as_mut() {
                let Some(p) = queue.pop_front() else {
                    break;
                };
                (Cow::Owned(p), !queue.is_empty())
            } else {
                let Some(p) = iter.next() else {
                    break;
                };
                (Cow::Borrowed(p), iter.peek().is_some())
            };
            let part = part_owned.as_ref();
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                if let Some(pos) = current.rfind('/') {
                    current.truncate(pos);
                }
                continue;
            }
            if part.len() > 255 {
                return Err(-36);
            }
            let prev_len = current.len();
            current.push('/');
            current.push_str(part);
            self.ensure_visible(&current)?;
            let id = {
                let phys = self.physical(&current);
                // A name in a mounted folder leads to what the host has there once a path goes
                // through it.
                if let Cow::Owned(phys) = &phys {
                    self.see_mounted(phys)?;
                }
                self.names.get(phys.as_ref()).copied()
            };
            let Some(id) = id else {
                if missing && !has_more {
                    return Ok(current);
                }
                return Err(ENOENT);
            };
            if let Contents::Symlink(target) = &self.nodes[id].contents
                && (follow || has_more)
            {
                links += 1;
                if links > 40 {
                    return Err(-40);
                }
                if target.starts_with('/') {
                    current.clear();
                } else {
                    current.truncate(prev_len);
                }
                let queue = pending.get_or_insert_with(|| iter.by_ref().map(str::to_owned).collect());
                for piece in target.split('/').rev() {
                    queue.push_front(piece.to_owned());
                }
            } else if has_more && !matches!(self.nodes[id].contents, Contents::Dir) {
                return Err(-20);
            }
        }
        if current.is_empty() {
            current.push('/');
        }
        self.ensure_visible(&current)?;
        Ok(current)
    }
    /// The bytes of the file at `path`, which must be there.
    #[cfg(test)]
    pub(crate) fn file_at(&mut self, path: &str, follow: bool) -> Result<&[u8]> {
        let id = self.lookup("/", path, follow).unwrap();
        self.file(id)
    }
    pub(crate) fn lookup(&mut self, cwd: &str, path: &str, follow: bool) -> Result<usize> {
        let path = self.resolve(cwd, path, follow, false)?;
        let id = self.names.get(self.physical(&path).as_ref()).copied().ok_or(ENOENT)?;
        self.ensure_confined_inode_readable(id)?;
        Ok(id)
    }
    /// Borrow resident file bytes directly when available in memory.
    pub(crate) fn file_slice(&self, id: usize) -> Result<Option<&[u8]>> {
        match &self.nodes[id].contents {
            Contents::File(data) => Ok(data.as_slice()),
            Contents::Dir => Err(-21),
            _ => Err(-40),
        }
    }
    pub(crate) fn file(&self, id: usize) -> Result<&[u8]> {
        match &self.nodes[id].contents {
            Contents::File(Data::Hosted(hosted)) => hosted.bytes(|buf| self.host_read(id, 0, buf)),
            Contents::File(data) => data.bytes(),
            Contents::Dir => Err(-21),
            _ => Err(-40),
        }
    }
    /// A regular file's length, without loading a stored object.
    pub(crate) fn file_len(&self, id: usize) -> Result<usize> {
        match &self.nodes[id].contents {
            Contents::File(data) => Ok(data.len()),
            Contents::Dir => Err(-21),
            _ => Err(-40),
        }
    }
    /// A file's bytes as they are now, which a later write can't change: in memory or a store
    /// object. A file still being spooled is sealed first, as it is before it executes.
    pub(crate) fn snapshot(&mut self, id: usize) -> Option<Data> {
        if let Contents::File(Data::Spool(spool)) = &self.nodes[id].contents {
            let store = self.store.as_ref()?;
            let stored = spool.seal(&store.objects_directory()).ok()?;
            store.remember(stored.hash);
            self.nodes[id].contents = Contents::File(Data::Stored(Arc::new(stored)));
        }
        match &self.nodes[id].contents {
            Contents::File(Data::Hosted(_)) => self.host_open(id).ok(),
            Contents::File(data) => Some(data.clone()),
            _ => None,
        }
    }
    /// Copy file bytes at `offset` into `buf`, reading a stored object by range and a mounted
    /// file where it is, up to the length its entry has.
    pub(crate) fn read_at(&self, id: usize, offset: usize, buf: &mut [u8]) -> Result<usize> {
        match &self.nodes[id].contents {
            Contents::File(data @ Data::Hosted(_)) if data.as_slice().is_none() => {
                let count = buf.len().min(data.len().saturating_sub(offset));
                if count == 0 { Ok(0) } else { self.host_read(id, offset, &mut buf[..count]) }
            }
            Contents::File(data) => data.read_at(offset, buf),
            Contents::Dir => Err(-21),
            _ => Err(-40),
        }
    }
    pub(crate) fn executable(&mut self, cwd: &str, path: &str) -> Result<Data> {
        let id = self.lookup(cwd, path, true)?;
        if self.nodes[id].mode & 0o111 == 0 {
            return Err(-13);
        }
        let Contents::File(data) = &self.nodes[id].contents else {
            return Err(if matches!(self.nodes[id].contents, Contents::Dir) { -21 } else { -40 });
        };
        let data = if matches!(data, Data::Hosted(_)) { self.host_open(id)? } else { data.clone() };
        // A small program is read whole once, which checks a stored object against its hash. The
        // store then knows the object is sound, and later runs read only the pages they touch.
        // A spool can't be executed unsealed.
        let checked = matches!((&data, &self.store), (Data::Stored(stored), Some(store)) if store.checked(&stored.hash));
        if (data.len() < DEMAND_PAGE_MIN && !checked) || matches!(data, Data::Spool(_)) {
            data.bytes()?;
            if let (Data::Stored(stored), Some(store)) = (&data, &self.store) {
                store.note_checked(stored.hash);
            }
        }
        Ok(data)
    }
    /// Resolve Linux script interpreters entirely inside this guest filesystem.
    /// The program `path` runs, following `#!` lines, with its arguments and its own absolute path.
    pub(crate) fn program(&mut self, cwd: &str, path: &str, args: &[String]) -> Result<(Data, Vec<String>, String)> {
        let mut path = path.to_owned();
        let mut args = args.to_vec();
        for depth in 0..=4 {
            let program = self.executable(cwd, &path)?;
            let mut start = [0; 256];
            let read = program.read_at(0, &mut start)?;
            let prefix = &start[..read];
            if !prefix.starts_with(b"#!") {
                let exe = match self.lookup(cwd, &path, true) {
                    Ok(id) => self.path(id).unwrap_or(path),
                    Err(_) => path,
                };
                return Ok((program, args, exe));
            }
            if depth == 4 {
                return Err(-40);
            }
            let end = prefix.iter().position(|b| *b == b'\n' || *b == 0);
            let line = &prefix[2..end.unwrap_or(prefix.len().min(255))];
            let text = std::str::from_utf8(line).map_err(|_| -8)?;
            let text = text.trim_matches([' ', '\t']);
            let split = text.find([' ', '\t']).unwrap_or(text.len());
            if split == 0 || (end.is_none() && program.len() >= 256 && split == text.len()) {
                return Err(-8);
            }
            let interpreter = &text[..split];
            let optional = text[split..].trim_start_matches([' ', '\t']);
            let mut next = vec![interpreter.to_owned()];
            if !optional.is_empty() {
                next.push(optional.to_owned());
            }
            next.push(path);
            next.extend(args.into_iter().skip(1));
            args = next;
            path = interpreter.to_owned();
        }
        unreachable!()
    }
    /// O_PATH: names a file without opening it for I/O, so only directory and no-follow flags
    /// matter, and a no-follow open can hold a symlink itself.
    pub(crate) fn open_path(&mut self, cwd: &str, path: &str, flags: u64) -> Result<usize> {
        let id = self.lookup(cwd, path, flags & 0x8000 == 0)?;
        if flags & 0x4000 != 0 && !matches!(self.nodes[id].contents, Contents::Dir) {
            return Err(-20);
        }
        Ok(id)
    }
    pub(crate) fn open(&mut self, cwd: &str, path: &str, flags: u64, mode: u32) -> Result<(usize, String)> {
        // AArch64 overrides O_DIRECTORY/O_NOFOLLOW/O_LARGEFILE in asm/fcntl.h.
        if flags & 3 == 3 || flags & !(3 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | 0x800 | 0x4000 | 0x8000 | 0x20000 | 0x80000) != 0 {
            return Err(-95);
        }
        if flags & 0xc0 == 0xc0 && self.lookup(cwd, path, false).is_ok() {
            return Err(-17);
        }
        if flags & 0x4040 == 0x4040 {
            return Err(-22);
        }
        let path = self.resolve(cwd, path, flags & 0x8000 == 0, flags & 0x40 != 0)?;
        let id = if let Some(id) = self.names.get(self.physical(&path).as_ref()).copied() {
            if flags & 0xc0 == 0xc0 {
                return Err(-17);
            }
            self.ensure_confined_inode_readable(id)?;
            id
        } else {
            let parent = path.rsplit_once('/').map(|(p, _)| if p.is_empty() { "/" } else { p }).ok_or(ENOENT)?;
            let p = self.lookup("/", parent, true)?;
            if !matches!(self.nodes[p].contents, Contents::Dir) {
                return Err(-20);
            }
            self.insert(path.clone(), Node::new(Contents::File(Data::empty()), 0o100000 | (mode & 0o777)))?
        };
        if flags & 3 != 0 {
            self.ensure_data_writable(id)?;
        }
        if flags & 0x200 == 0 {
            self.refresh_host_file(id)?;
        }
        if matches!(self.nodes[id].contents, Contents::Symlink(_)) {
            return Err(-40);
        }
        if let Contents::Special(_) = self.nodes[id].contents
            && !self.nodes[id].device().is_some_and(|dev| matches!(dev, 0x103 | 0x105 | 0x107 | 0x108 | 0x109))
        {
            return Err(-6); // Retain unsupported special inodes without opening host resources.
        }
        if flags & 0x4000 != 0 && !matches!(self.nodes[id].contents, Contents::Dir) {
            return Err(-20);
        }
        if flags & 3 != 0 && matches!(self.nodes[id].contents, Contents::Dir) {
            return Err(-21);
        }
        if flags & 0x200 != 0 && flags & 3 != 0 && matches!(self.nodes[id].contents, Contents::File(_)) {
            self.truncate(id, 0)?;
        }
        Ok((id, path))
    }
    /// `dir`: the new entry will be a directory.
    fn destination(&mut self, cwd: &str, path: &str, dir: bool) -> Result<String> {
        let path = self.resolve(cwd, path, false, true)?;
        self.ensure_path_writable(&path)?;
        if self.names.contains_key(self.physical(&path).as_ref()) {
            return Err(-17);
        }
        self.ensure_confined_creatable(&path, dir)?;
        let parent = path.rsplit_once('/').map(|(p, _)| if p.is_empty() { "/" } else { p }).ok_or(ENOENT)?;
        let id = self.lookup("/", parent, true)?;
        if !matches!(self.nodes[id].contents, Contents::Dir) {
            return Err(-20);
        }
        Ok(path)
    }
    pub(crate) fn mkdir(&mut self, cwd: &str, path: &str, mode: u32) -> Result<()> {
        if path.len() > 4096 {
            return Err(-36);
        }
        // mkdir creates a directory, so trailing separators are valid even
        // when the last component does not exist yet (BusyBox mkdir -p).
        let trimmed = path.trim_end_matches('/');
        let path = self.destination(cwd, if trimmed.is_empty() && !path.is_empty() { "/" } else { trimmed }, true)?;
        self.insert(path, Node::new(Contents::Dir, 0o40000 | (mode & 0o7777)))?;
        Ok(())
    }
    pub(crate) fn symlink(&mut self, cwd: &str, target: &str, path: &str) -> Result<()> {
        if target.is_empty() {
            return Err(-2);
        }
        if target.len() > 4096 {
            return Err(-36);
        }
        let path = self.destination(cwd, path, false)?;
        self.ensure_confined_link_allowed(&path)?;
        self.insert(path, Node::new(Contents::Symlink(target.into()), 0o120777))?;
        Ok(())
    }
    pub(crate) fn hardlink(&mut self, old_cwd: &str, old: &str, new_cwd: &str, new: &str, follow: bool) -> Result<()> {
        let old = self.resolve(old_cwd, old, follow, false)?;
        let id = self.lookup("/", &old, follow)?;
        if matches!(self.nodes[id].contents, Contents::Dir) {
            return Err(-1);
        }
        let path = self.destination(new_cwd, new, false)?;
        if matches!(self.nodes[id].contents, Contents::Symlink(_)) {
            self.ensure_confined_link_allowed(&path)?;
        }
        if !self.same_mount(&old, &path) {
            return Err(-18);
        }
        if self.confinement().is_some() {
            self.ensure_writable(id)?; // A new name must not reach an inode the view can't change.
        }
        let path = self.physical(&path).into_owned();
        if self.names.len() >= MAX_ENTRIES {
            return Err(-28);
        }
        let old_phys = self.physical(&old).into_owned();
        self.host_hardlink(&old_phys, &path)?;
        self.cookies.insert(path.clone(), self.next_cookie);
        self.next_cookie += 1;
        self.index_add(&path, id);
        self.changed_name(&path);
        self.note_added(&path, false);
        self.names.insert(path, id);
        self.settle(id);
        Ok(())
    }
    pub(crate) fn unlink(&mut self, cwd: &str, path: &str, directory: bool) -> Result<()> {
        if matches!(path.rsplit('/').next(), Some("." | "..")) {
            return Err(-22);
        }
        let path = self.resolve(cwd, path, false, false)?;
        if path == "/" {
            return Err(-16);
        }
        self.ensure_moveable(&path)?;
        let path = self.physical(&path).into_owned();
        let id = self.names[&path];
        let is_dir = matches!(self.nodes[id].contents, Contents::Dir);
        if directory && !is_dir {
            return Err(-20);
        }
        if !directory && is_dir {
            return Err(-21);
        }
        if is_dir {
            self.list_mounted(&path)?;
            let prefix = format!("{path}/");
            if self.names.range(prefix.clone()..).next().is_some_and(|(name, _)| name.starts_with(&prefix)) {
                return Err(-39);
            }
        }
        self.host_unlink(&path, directory)?;
        self.cookies.remove(&path);
        self.names.remove(&path);
        self.index_remove(&path, id);
        self.changed_name(&path);
        self.note_removed(&path);
        self.settle(id); // Its other names, if it has any, lead to a file the host has changed.
        self.lost_name(&path, id);
        Ok(())
    }
    pub(crate) fn rename(&mut self, old_cwd: &str, old: &str, new_cwd: &str, new: &str) -> Result<(String, String)> {
        self.rename_with(old_cwd, old, new_cwd, new, false)
    }
    /// Refuses any entry at `new` in the same step as the rename, including on mounted host folders.
    pub(crate) fn rename_no_replace(&mut self, old: &str, new: &str) -> Result<(String, String)> {
        self.rename_with("/", old, "/", new, true)
    }
    fn rename_with(&mut self, old_cwd: &str, old: &str, new_cwd: &str, new: &str, no_replace: bool) -> Result<(String, String)> {
        if matches!(old.rsplit('/').next(), Some("." | "..")) || matches!(new.rsplit('/').next(), Some("." | "..")) {
            return Err(-22);
        }
        let old = self.resolve(old_cwd, old, false, false)?;
        let new = self.resolve(new_cwd, new, false, true)?;
        if old == "/" || new == "/" {
            return Err(-16);
        }
        // A move takes everything below with it, and every check on it is made on all of that.
        let below = self.physical(&old).into_owned();
        self.list_mounted_tree(&below)?;
        let onto = self.physical(&new).into_owned();
        self.list_mounted(&onto)?;
        self.ensure_moveable(&old)?;
        self.ensure_moveable(&new)?;
        if !self.same_mount(&old, &new) {
            return Err(-18);
        }
        let logical = (old.clone(), new.clone());
        let old = self.physical(&old).into_owned();
        let new = self.physical(&new).into_owned();
        let id = self.names[&old];
        if no_replace && self.names.contains_key(&new) {
            return Err(-17);
        }
        if old == new || self.names.get(&new) == Some(&id) {
            return Ok((logical.0.clone(), logical.0));
        }
        if new.starts_with(&format!("{old}/")) {
            return Err(-22);
        }
        let directory = matches!(self.nodes[id].contents, Contents::Dir);
        if let Some(target) = self.names.get(&new) {
            let target_dir = matches!(self.nodes[*target].contents, Contents::Dir);
            if directory != target_dir {
                return Err(if directory { -20 } else { -21 });
            }
            if target_dir {
                let prefix = format!("{new}/");
                if self.names.range(prefix.clone()..).next().is_some_and(|(name, _)| name.starts_with(&prefix)) {
                    return Err(-39);
                }
            }
        }
        let old_prefix = format!("{old}/");
        let mut moved = vec![(old.clone(), new.clone(), id)];
        if directory {
            for (name, id) in self.names.range(old_prefix.clone()..).take_while(|(name, _)| name.starts_with(&old_prefix)) {
                moved.push((name.clone(), format!("{new}{}", &name[old.len()..]), *id));
            }
        }
        if moved.iter().any(|(_, name, _)| logical.1.len() + name.len() - new.len() > 4096) {
            return Err(-36);
        }
        // Protected git entries can't be planted whole: no moved entry may land on one
        // (`mv stage .git/modules/x` with stage/config or stage/hooks).
        if let Some(policy) = self.confinement()
            && moved.iter().any(|(_, name, _)| policy.git(&format!("{}{}", logical.1, &name[new.len()..])).is_some())
        {
            return Err(-30);
        }
        // Nor can a link: not moved into a git directory, alone or inside a folder.
        if moved.iter().any(|(_, name, id)| {
            matches!(self.nodes[*id].contents, Contents::Symlink(_))
                && self.ensure_confined_link_allowed(&format!("{}{}", logical.1, &name[new.len()..])).is_err()
        }) {
            return Err(-30);
        }
        self.host_rename(&old, &new, no_replace)?;
        self.cookies.remove(&new);
        let replaced = self.names.remove(&new);
        if let Some(replaced) = replaced {
            self.index_remove(&new, replaced);
            self.lost_name(&new, replaced);
        }
        for (from, to, id) in moved {
            let cookie = self.cookies.remove(&from).unwrap();
            self.names.remove(&from);
            self.index_remove(&from, id);
            self.note_removed(&from);
            self.note_added(&to, replaced.is_some() && to == new);
            self.moved_in_mount(&from, &to);
            self.cookies.insert(to.clone(), cookie);
            self.index_add(&to, id);
            self.names.insert(to, id);
        }
        self.changed_name(&new);
        if let Some(&id) = self.names.get(&new) {
            self.settle(id);
        }
        Ok(logical)
    }
    pub(crate) fn path(&self, id: usize) -> Result<String> {
        let index = self.ensure_index();
        index.paths.get(id).into_iter().flatten().find_map(|path| self.logical(path)).ok_or(ENOENT)
    }
    pub(crate) fn nlink(&self, id: usize) -> u32 {
        let index = self.ensure_index();
        let Some(path) = index.paths.get(id).and_then(|paths| paths.first()) else {
            return 0;
        };
        // A mounted file has the names the host has for it, whichever of them were read here
        // (and the ones made here since). A mounted folder's count is the host's too: the
        // folders in it are not all known.
        let host = if self.mounts.owners.contains_key(&id) { self.nodes[id].links } else { 0 };
        if matches!(self.nodes[id].contents, Contents::Dir) {
            host.max(2 + index.children.get(path).map_or(0, |children| children.directories))
        } else {
            host.max(index.paths[id].len() as u32)
        }
    }
    pub(crate) fn entries(&mut self, id: usize) -> Result<Vec<(u64, u64, String, u8)>> {
        if !matches!(self.nodes[id].contents, Contents::Dir) {
            return Err(-20);
        }
        let path = self.path(id)?;
        self.ensure_confined_listable(&path)?;
        let physical = self.physical(&path);
        self.list_mounted(&physical)?;
        let parent = path.rsplit_once('/').map(|(p, _)| if p.is_empty() { "/" } else { p }).unwrap_or("/");
        let mut entries = vec![(1, id as u64 + 1, ".".into(), 4), (2, self.lookup("/", parent, true)? as u64 + 1, "..".into(), 4)];
        let index = self.ensure_index();
        if let Some(kids) = index.children.get(physical.as_ref()) {
            entries.reserve(kids.names.len());
            let trimmed = path.trim_end_matches('/');
            let mut logical = String::new();
            for name in &kids.names {
                let Some((_, leaf)) = name.rsplit_once('/') else {
                    continue;
                };
                if self.mounts.active == 0 {
                    let node = self.names[name];
                    entries.push((self.cookies[name], node as u64 + 1, leaf.to_owned(), ((self.nodes[node].mode >> 12) & 15) as u8));
                } else {
                    logical.clear();
                    logical.push_str(trimmed);
                    logical.push('/');
                    logical.push_str(leaf);
                    let actual = self.physical(&logical);
                    let node = self.names[actual.as_ref()];
                    entries.push((
                        self.cookies[actual.as_ref()],
                        node as u64 + 1,
                        leaf.to_owned(),
                        ((self.nodes[node].mode >> 12) & 15) as u8,
                    ));
                }
            }
        }
        entries.sort_by_key(|entry| entry.0);
        Ok(entries)
    }
    pub(crate) fn truncate(&mut self, id: usize, len: usize) -> Result<()> {
        self.ensure_writable(id)?;
        if matches!(self.nodes[id].contents, Contents::File(Data::Hosted(_))) {
            self.host_truncate(id, len)?;
            self.host_changed(id, len);
            return Ok(());
        }
        if let Some(spool) = self.spool_for(id, len)? {
            spool.set_len(len)?;
            self.touch_file(id);
            return Ok(());
        }
        self.make_resident(id, len, len)?;
        let old = self.file_len(id)?;
        self.reserve_file(id, len)?;
        let Contents::File(Data::Memory(data)) = &mut self.nodes[id].contents else { unreachable!() };
        Arc::make_mut(data).resize(len, 0);
        self.used = self.used - old + len;
        self.nodes[id].mtime = now();
        self.nodes[id].ctime = self.nodes[id].mtime;
        self.changed(id);
        self.refresh_file_pages(id);
        Ok(())
    }
    pub(crate) fn write(&mut self, id: usize, offset: usize, bytes: &[u8]) -> Result<usize> {
        self.ensure_data_writable(id)?;
        if bytes.is_empty() {
            self.file_len(id)?;
            return Ok(0);
        }
        let end = offset.checked_add(bytes.len()).ok_or(-27i64)?;
        if matches!(self.nodes[id].contents, Contents::File(Data::Hosted(_))) {
            // A mounted file is written where it is; nothing of it is kept here.
            let count = self.host_write(id, offset, bytes)?;
            if count != 0 {
                self.host_changed(id, self.file_len(id)?.max(offset + count));
            }
            return Ok(count);
        }
        let size = end.max(self.file_len(id)?);
        if let Some(spool) = self.spool_for(id, size)? {
            spool.write_at(offset, bytes)?;
            self.touch_file(id);
            return Ok(bytes.len());
        }
        let keep = self.file_len(id)?;
        self.make_resident(id, end.max(keep), keep)?;
        let old = self.file_len(id)?;
        self.reserve_file(id, end)?;
        let length = old.max(end);
        let Contents::File(Data::Memory(data)) = &mut self.nodes[id].contents else { unreachable!() };
        let data = Arc::make_mut(data);
        data.resize(length, 0);
        data[offset..end].copy_from_slice(bytes);
        self.used = self.used - old + length;
        self.nodes[id].mtime = now();
        self.nodes[id].ctime = self.nodes[id].mtime;
        self.changed(id);
        self.refresh_file_pages(id);
        Ok(bytes.len())
    }
    fn reserve_file(&mut self, id: usize, length: usize) -> Result<()> {
        let Contents::File(Data::Memory(data)) = &mut self.nodes[id].contents else {
            return Err(-21);
        };
        let data = Arc::make_mut(data);
        data.try_reserve(length.saturating_sub(data.len())).map_err(|_| -12i64)
    }
    /// The spool to write file `id` through when it is already spooled, or when its
    /// resulting size `length` makes it a large file in a persistent store. Converting copies its current bytes once and
    /// releases their memory. In-memory filesystems never spool; a mounted file is written where it is.
    fn spool_for(&mut self, id: usize, length: usize) -> Result<Option<Arc<Spool>>> {
        let Contents::File(data) = &self.nodes[id].contents else {
            return Err(-21);
        };
        if let Data::Spool(spool) = data {
            return Ok(Some(spool.clone()));
        }
        let Some(store) = &self.store else {
            return Ok(None);
        };
        if length < data::SPOOL_MIN.min(self.budget / 2) {
            return Ok(None);
        }
        let spool = match data {
            Data::Memory(bytes) => Spool::create(&store.objects_directory(), bytes, None),
            Data::Stored(stored) => Spool::create(&store.objects_directory(), &[], Some(stored.path())),
            Data::Spool(_) | Data::Hosted(_) => unreachable!(), // Returned above.
        }
        .map(Arc::new)
        .map_err(|_| -5i64)?;
        self.used -= self.nodes[id].contents_len();
        self.nodes[id].contents = Contents::File(Data::Spool(spool.clone()));
        Ok(Some(spool))
    }
    fn touch_file(&mut self, id: usize) {
        self.nodes[id].mtime = now();
        self.nodes[id].ctime = self.nodes[id].mtime;
        self.changed(id);
        self.refresh_file_pages(id);
    }
    /// Seal every spooled file into a store object, so it can be saved or loaded whole.
    pub(crate) fn seal_spools(&mut self) -> std::result::Result<(), Error> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let objects = store.objects_directory();
        for node in &mut self.nodes {
            if let Contents::File(Data::Spool(spool)) = &node.contents {
                let stored = spool.seal(&objects).map_err(|e| Error::Io(format!("Sealing a large file failed: {e}")))?;
                store.remember(stored.hash);
                node.contents = Contents::File(Data::Stored(Arc::new(stored)));
            }
        }
        Ok(())
    }
    /// Make file `id` an in-memory file that may grow to `length` bytes, keeping its
    /// first `keep` bytes (a truncate keeps only what survives, so shrinking a large
    /// stored file never loads all of it). Spills other files to the store when the
    /// memory budget is short; ENOSPC when it cannot.
    fn make_resident(&mut self, id: usize, length: usize, keep: usize) -> Result<()> {
        let Contents::File(data) = &self.nodes[id].contents else {
            return Err(-21);
        };
        let resident = data.resident();
        let total = data.len();
        let stored = matches!(data, Data::Stored(_));
        let needed = length.max(if stored { keep.min(data.len()) } else { data.len() });
        let available = self.budget.saturating_sub(self.used - resident);
        if needed > available {
            self.spill(id, needed - available)?;
        }
        if let Contents::File(Data::Stored(stored)) = &self.nodes[id].contents {
            let mut bytes = vec![0; keep.min(total)];
            Data::Stored(stored.clone()).read_at(0, &mut bytes)?;
            self.used += bytes.len();
            self.nodes[id].contents = Contents::File(bytes.into());
        }
        Ok(())
    }
    /// Move in-memory files (largest first, never `keep`) into
    /// store objects until `needed` bytes of budget are free. Only a persistent store
    /// can spill; an in-memory filesystem reports ENOSPC as before.
    fn spill(&mut self, keep: usize, needed: usize) -> Result<()> {
        let Some(store) = &self.store else {
            return Err(-28);
        };
        let mut candidates: Vec<(usize, usize)> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(id, _)| *id != keep)
            .filter_map(|(id, node)| match &node.contents {
                Contents::File(Data::Memory(bytes)) if bytes.len() >= 4096 => Some((id, bytes.len())),
                _ => None,
            })
            .collect();
        candidates.sort_by_key(|(_, len)| std::cmp::Reverse(*len));
        let mut moved = Vec::new();
        let mut freed = 0;
        for (id, len) in candidates {
            if freed >= needed {
                break;
            }
            let Contents::File(Data::Memory(bytes)) = &self.nodes[id].contents else { unreachable!() };
            moved.push((id, store.spill(id, bytes).map_err(|_| -5i64)?));
            freed += len;
        }
        for (id, stored) in moved {
            self.used -= self.nodes[id].contents_len();
            self.nodes[id].contents = Contents::File(Data::Stored(Arc::new(stored)));
        }
        if freed < needed { Err(-28) } else { Ok(()) }
    }
    fn refresh_file_pages(&self, id: usize) {
        let Ok(len) = self.file_len(id) else {
            return;
        };
        for ((_, offset), (weak, valid)) in self.file_pages.range((id, 0)..=(id, usize::MAX)) {
            if let Some(page) = weak.upgrade() {
                valid.set(*offset < len);
                let mut bytes = page.borrow_mut();
                bytes.fill(0);
                let _ = self.read_at(id, *offset, &mut bytes[..]);
            }
        }
    }
    pub(crate) fn map_readonly_file(&mut self, id: usize, offset: usize, len: usize) -> Result<Vec<crate::memory::FilePage>> {
        let size = self.file_len(id)?;
        let inode = self.pin(id, false)?;
        self.file_pages.retain(|_, (page, _)| page.strong_count() != 0);
        let mut pages = Vec::new();
        for at in (offset..offset.checked_add(len).ok_or(-22i64)?).step_by(4096) {
            if let Some((weak, valid)) = self.file_pages.get(&(id, at))
                && let Some(bytes) = weak.upgrade()
            {
                pages.push(crate::memory::FilePage { bytes, valid: valid.clone(), inode: inode.clone() });
                continue;
            }
            let mut bytes = [0; 4096];
            self.read_at(id, at, &mut bytes)?;
            let valid = Rc::new(Cell::new(at < size));
            let bytes = Rc::new(RefCell::new(bytes));
            self.file_pages.insert((id, at), (Rc::downgrade(&bytes), valid.clone()));
            pages.push(crate::memory::FilePage { bytes, valid, inode: inode.clone() });
        }
        Ok(pages)
    }
}

#[cfg(test)]
impl Rootfs {
    pub(crate) fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
    }
    pub(crate) fn fixture() -> Self {
        let mut fs = Self {
            names: BTreeMap::new(),
            nodes: Vec::new(),
            cookies: BTreeMap::new(),
            next_cookie: 3,
            used: 0,
            budget: 4096,
            dirty: false,
            store: None,
            file_pages: BTreeMap::new(),
            mounts: mounts::Mounts::default(),
            leases: BTreeMap::new(),
            index: RefCell::new(None),
            generated: BTreeMap::new(),
            unnamed: Vec::new(),
            unnamed_anywhere: false,
        };
        for path in ["/", "/tmp", "/etc"] {
            fs.insert(path.into(), Node::new(Contents::Dir, 0o40755)).unwrap();
        }
        let (file, _) = fs.open("/", "/etc/value", 0x42, 0o644).unwrap();
        fs.write(file, 0, b"abc").unwrap();
        fs.insert("/tmp/absolute".into(), Node::new(Contents::Symlink("/etc/value".into()), 0o120777)).unwrap();
        fs.insert("/tmp/relative".into(), Node::new(Contents::Symlink("../../../../etc/value".into()), 0o120777)).unwrap();
        fs.insert("/tmp/loop".into(), Node::new(Contents::Symlink("loop".into()), 0o120777)).unwrap();
        fs
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn script_interpreters_preserve_optional_argument_and_limit_recursion() {
        let mut fs = Rootfs::fixture();
        for (path, bytes) in
            [("/tmp/script", b"#!/etc/value single argument\nignored".as_slice()), ("/tmp/loop-script", b"#!/tmp/loop-script\n".as_slice())]
        {
            let (id, _) = fs.open("/", path, 0x41, 0o755).unwrap();
            fs.write(id, 0, bytes).unwrap();
        }
        let id = fs.lookup("/", "/etc/value", true).unwrap();
        fs.nodes[id].mode |= 0o111;
        let (bytes, args, _) = fs.program("/", "/tmp/script", &["ignored-argv0".into(), "hello".into()]).unwrap();
        assert_eq!(bytes.bytes(), Ok(b"abc".as_slice()));
        assert_eq!(args, ["/etc/value", "single argument", "/tmp/script", "hello"]);
        assert!(matches!(fs.program("/", "/tmp/loop-script", &[]), Err(-40)));
    }
    #[test]
    fn symlinks_resolve_within_guest_root_and_loops_are_bounded() {
        let mut fs = Rootfs::fixture();
        let value = fs.lookup("/", "/etc/value", true).unwrap();
        assert_eq!(fs.lookup("/tmp", "absolute", true), Ok(value));
        assert_eq!(fs.lookup("/", "/tmp/relative", true), Ok(value));
        assert_eq!(fs.lookup("/", "/tmp/loop", true), Err(-40));
        assert_eq!(fs.lookup("/", "/etc/value/../value", true), Err(-20));
        let link = fs.lookup("/", "/tmp/absolute", false).unwrap();
        assert!(matches!(fs.nodes[link].contents, Contents::Symlink(_)));
    }
    #[test]
    fn hardlinks_rename_and_unlinked_open_nodes_keep_identity() {
        let mut fs = Rootfs::fixture();
        let id = fs.lookup("/", "/etc/value", true).unwrap();
        fs.hardlink("/", "/etc/value", "/", "/tmp/hard", false).unwrap();
        assert_eq!(fs.nlink(id), 2);
        fs.rename("/", "/etc/value", "/", "/tmp/moved").unwrap();
        assert_eq!(fs.lookup("/", "/tmp/hard", true), Ok(id));
        assert_eq!(fs.lookup("/", "/tmp/absolute", true), Err(-2));
        fs.unlink("/", "/tmp/hard", false).unwrap();
        assert_eq!(fs.nlink(id), 1);
        fs.unlink("/", "/tmp/moved", false).unwrap();
        assert_eq!(fs.nlink(id), 0);
        assert_eq!(fs.file(id).unwrap(), b"abc");
    }
    #[test]
    fn rename_no_replace_refuses_every_existing_entry() {
        let mut fs = Rootfs::fixture();
        fs.mkdir("/", "/tmp/source", 0o755).unwrap();
        fs.mkdir("/", "/tmp/empty", 0o755).unwrap();
        fs.symlink("/", "/missing", "/tmp/dangling").unwrap();
        for taken in ["/tmp/empty", "/tmp/dangling", "/etc/value", "/tmp/source"] {
            assert_eq!(fs.rename_no_replace("/tmp/source", taken), Err(-17));
        }
        assert!(fs.lookup("/", "/tmp/source", true).is_ok());
        fs.rename_no_replace("/tmp/source", "/tmp/free").unwrap();
        assert!(fs.lookup("/", "/tmp/free", true).is_ok());
    }
    #[test]
    fn directory_rename_errors_are_atomic_and_cookies_survive_removal() {
        let mut fs = Rootfs::fixture();
        fs.mkdir("/", "/tmp/a", 0o755).unwrap();
        fs.mkdir("/", "/tmp/a/sub", 0o755).unwrap();
        assert_eq!(fs.rename("/", "/tmp/a", "/", "/tmp/a/sub/child"), Err(-22));
        assert_eq!(fs.unlink("/", "/tmp/a", true), Err(-39));
        fs.mkdir("/", "/tmp/b", 0o755).unwrap();
        let id = fs.lookup("/", "/tmp", true).unwrap();
        let entries = fs.entries(id).unwrap();
        let cookie = entries.iter().find(|entry| entry.2 == "a").unwrap().0;
        fs.unlink("/", "/tmp/a/sub", true).unwrap();
        fs.unlink("/", "/tmp/a", true).unwrap();
        assert!(fs.entries(id).unwrap().iter().any(|entry| entry.0 > cookie && entry.2 == "b"));
        assert_eq!(fs.rename("/", "/tmp/b", "/", "/etc/value"), Err(-20));
        assert!(fs.lookup("/", "/tmp/b", true).is_ok());
        fs.rename("/", "/tmp/b", "/", "/tmp/new").unwrap();
        assert!(fs.lookup("/", "/tmp/b", true).is_err());
        assert!(fs.lookup("/", "/tmp/new", true).is_ok());
        let root = fs.lookup("/", "/", true).unwrap();
        assert_eq!(fs.nlink(root), 4);
        fs.symlink("/", "/missing", "/tmp/dangling").unwrap();
        assert_eq!(fs.open("/", "/tmp/dangling", 0xc2, 0o600), Err(-17));
        assert!(fs.lookup("/", "/missing", false).is_err());
    }
    #[test]
    fn aarch64_open_flags_and_file_growth_are_checked() {
        let mut fs = Rootfs::fixture();
        assert!(fs.open("/", "/tmp/absolute", 0x20000, 0).is_ok()); // O_LARGEFILE follows symlinks.
        assert_eq!(fs.open("/", "/tmp/absolute", 0x8000, 0), Err(-40)); // O_NOFOLLOW
        assert_eq!(fs.open("/", "/etc/value", 0x4000, 0), Err(-20)); // O_DIRECTORY
        assert_eq!(fs.open("/", "/etc/value", 0xc2, 0), Err(-17));
        let id = fs.lookup("/", "/etc/value", true).unwrap();
        assert_eq!(fs.write(id, 4096, b"x"), Err(-28));
        assert_eq!(fs.file(id).unwrap(), b"abc");
        fs.truncate(id, 0).unwrap();
        fs.write(id, 3, b"z").unwrap();
        assert_eq!(fs.file(id).unwrap(), b"\0\0\0z");
    }
    #[test]
    fn index_kept_in_step_matches_a_rebuild() {
        let mut fs = Rootfs::fixture();
        fs.set_budget(1 << 20);
        fs.ensure_index();
        // A fixed xorshift sequence over a small set of names, so operations collide often.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound) as usize
        };
        let names = ["/a", "/b", "/a/c", "/a/d", "/b/c", "/a/c/e", "/a/c/f", "/tmp/a", "/tmp/a/g"];
        let mut succeeded = [0; 7];
        for step in 0..20_000 {
            let (kind, one, two) = (next(7), names[next(9)], names[next(9)]);
            let done = match kind {
                0 => fs.open("/", one, 0x41, 0o644).is_ok(),
                1 => fs.mkdir("/", one, 0o755).is_ok(),
                2 => fs.symlink("/", "/etc/value", one).is_ok(),
                3 => fs.hardlink("/", one, "/", two, false).is_ok(),
                4 => fs.unlink("/", one, false).is_ok(),
                5 => fs.unlink("/", one, true).is_ok(),
                _ => fs.rename("/", one, "/", two).is_ok(),
            };
            succeeded[kind] += usize::from(done);
            if step % 997 == 0 {
                // The inodes noted as they lost a name are all the ones without one.
                fs.reclaim_listed();
                let free = fs.mounts.free.clone();
                fs.reclaim_unreferenced_nodes();
                assert_eq!(fs.mounts.free, free, "step {step}");
            }
            let mut kept = fs.index.take().expect("single operations keep the index");
            let mut rebuilt = fs.build_index();
            // Trailing inodes without names may or may not have a slot yet.
            let slots = kept.paths.len().max(rebuilt.paths.len());
            kept.paths.resize_with(slots, Vec::new);
            rebuilt.paths.resize_with(slots, Vec::new);
            assert_eq!(kept, rebuilt, "step {step}: {kind} {one} {two}");
            fs.index.replace(Some(kept));
        }
        assert!(succeeded.iter().all(|count| *count > 20), "{succeeded:?}");
    }
    #[test]
    fn unlinked_nodes_are_reclaimed_while_pinned_nodes_stay_alive() {
        let mut fs = Rootfs::fixture();
        let (reclaimable, _) = fs.open("/", "/tmp/drop", 0x42, 0o644).unwrap();
        fs.write(reclaimable, 0, b"drop-me").unwrap();
        let (pinned, _) = fs.open("/", "/tmp/keep", 0x42, 0o644).unwrap();
        fs.write(pinned, 0, b"keep-me").unwrap();
        let lease = fs.pin(pinned, false).unwrap();
        let used_before = fs.used;
        fs.unlink("/", "/tmp/drop", false).unwrap();
        fs.unlink("/", "/tmp/keep", false).unwrap();
        fs.reclaim_unreferenced_nodes();
        assert!(fs.mounts.free.contains(&reclaimable));
        assert!(!fs.mounts.free.contains(&pinned));
        assert_eq!(fs.used, used_before - b"drop-me".len());
        assert_eq!(fs.file(pinned).unwrap(), b"keep-me");
        let (reused, _) = fs.open("/", "/tmp/reused", 0x42, 0o644).unwrap();
        assert_eq!(reused, reclaimable);
        drop(lease);
        fs.reclaim_unreferenced_nodes();
        assert!(fs.mounts.free.contains(&pinned));
    }
    #[test]
    fn an_unlinked_inode_is_freed_without_a_walk_once_nothing_holds_it() {
        let mut fs = Rootfs::fixture();
        let before = fs.used;
        let (gone, _) = fs.open("/", "/tmp/gone", 0x42, 0o644).unwrap();
        fs.write(gone, 0, b"gone").unwrap();
        let (held, _) = fs.open("/", "/tmp/held", 0x42, 0o644).unwrap();
        fs.write(held, 0, b"held").unwrap();
        fs.hardlink("/", "/tmp/held", "/", "/tmp/other", false).unwrap();
        let lease = fs.pin(held, false).unwrap();
        // A file with a name left stays; one without goes, unless something holds it.
        fs.unlink("/", "/tmp/held", false).unwrap();
        fs.unlink("/", "/tmp/gone", false).unwrap();
        fs.reclaim_listed();
        assert_eq!((fs.mounts.free.as_slice(), fs.used), (&[gone][..], before + 4));
        fs.unlink("/", "/tmp/other", false).unwrap();
        fs.reclaim_listed();
        assert_eq!((fs.mounts.free.as_slice(), fs.file(held).unwrap()), (&[gone][..], &b"held"[..]));
        // It is looked at again each time, and freed once.
        drop(lease);
        fs.reclaim_listed();
        fs.reclaim_listed();
        assert_eq!((fs.mounts.free.as_slice(), fs.used), (&[gone, held][..], before));
        // A file a move replaced lost its name too.
        let (replaced, _) = fs.open("/", "/tmp/replaced", 0x42, 0o644).unwrap();
        assert_eq!(replaced, held);
        fs.open("/", "/tmp/new", 0x42, 0o644).unwrap();
        fs.rename("/", "/tmp/new", "/", "/tmp/replaced").unwrap();
        fs.reclaim_listed();
        assert_eq!(fs.mounts.free, [replaced]);
        assert!(fs.unnamed.is_empty());
    }
}
