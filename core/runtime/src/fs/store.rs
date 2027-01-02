//! Versioned, bounded snapshots in an app-owned directory. Never materialize guest
//! names or symlinks on the host. A lifetime lock prevents lost updates by another
//! runtime; a flushed temporary + rename + directory flush commits atomically.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    fs::{File, OpenOptions},
    io::{self, BufReader, BufWriter, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

const MAGIC: &[u8; 8] = b"SENKOFS1";
const OBJECT_MAGIC: &[u8; 8] = b"SENKOFS2";
static TEMP_ID: AtomicU64 = AtomicU64::new(0);
type CachedHash = (std::sync::Weak<Vec<u8>>, [u8; 32]);

pub(super) struct Store {
    directory: PathBuf,
    _lock: File,
    hashes: RefCell<BTreeMap<usize, CachedHash>>,
    /// Every object that may exist on disk, so a save removes unused ones without
    /// listing the directory. `None` until the first save, which does list it and
    /// so also finds what an interrupted run left behind.
    present: RefCell<Option<HashSet<[u8; 32]>>>,
    /// The committed index file as this store last read or wrote it.
    index: Cell<Option<IndexStamp>>,
    /// Objects read whole and found to match their hash while this store has been open. Nothing
    /// else writes here (the lock), and an object is only ever put in place whole, under the
    /// name of what it holds.
    checked: RefCell<HashSet<[u8; 32]>>,
}
/// Device, inode, length, and modification and change times of an index file. A file put in
/// its place, by a save or by the host, differs in at least the change time.
type IndexStamp = (u64, u64, u64, [i64; 2], [i64; 2]);
fn index_stamp(directory: &Path) -> Option<IndexStamp> {
    use std::os::unix::fs::MetadataExt;
    let index = std::fs::symlink_metadata(directory.join("rootfs.bin")).ok()?;
    Some((index.dev(), index.ino(), index.size(), [index.mtime(), index.mtime_nsec()], [index.ctime(), index.ctime_nsec()]))
}
fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("Invalid runtime filesystem: {reason}"))
}
fn regular(path: &Path) -> io::Result<()> {
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("store entry must be a regular file"));
    }
    Ok(())
}
impl Rootfs {
    /// Open a persistent filesystem, importing `source` only on first creation.
    /// Both paths must be trusted, quiescent, app-owned paths. An existing invalid
    /// store is an error: it is never replaced with a fresh filesystem implicitly.
    /// Guest mutations commit at `checkpoint`; dropping never hides a save error.
    pub fn persistent(source: &Path, directory: &Path, budget: usize) -> std::result::Result<Self, Error> {
        Self::persistent_with(directory, budget, || Self::import(source, budget))
    }
    /// The importer runs only when no committed index exists, under the store
    /// lock. Failed imports never publish a store or modify the legacy source.
    pub fn persistent_with(
        directory: &Path,
        budget: usize,
        importer: impl FnOnce() -> std::result::Result<Self, Error>,
    ) -> std::result::Result<Self, Error> {
        Self::open_store(directory, budget, importer).map_err(|e| Error::Io(e.to_string()))
    }
    fn open_store(directory: &Path, budget: usize, importer: impl FnOnce() -> std::result::Result<Self, Error>) -> io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        if !std::fs::symlink_metadata(directory)?.is_dir() {
            return Err(invalid("store must be a directory"));
        }
        let directory = std::fs::canonicalize(directory)?;
        let lock_path = directory.join("lock");
        let lock = match OpenOptions::new().write(true).read(true).create_new(true).open(&lock_path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                regular(&lock_path)?;
                OpenOptions::new().write(true).read(true).open(&lock_path)?
            }
            Err(e) => return Err(e),
        };
        // std::fs::File::try_lock is unsupported on Android in our pinned Rust
        // toolchain. rustix provides the same lifetime-owned flock on all hosts.
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            .map_err(|e| io::Error::other(format!("Runtime filesystem already open or cannot be locked: {e}")))?;
        let path = directory.join("rootfs.bin");
        let mut fs = match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                regular(&path)?;
                let mut fs = Self::decode(BufReader::new(File::open(&path)?), budget, Some(&directory))?;
                fs.ensure_devices().map_err(|e| io::Error::other(format!("device nodes: {e}")))?;
                fs
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Stream imported file contents straight into objects so an install larger
                // than the memory budget still imports. Objects of a failed import stay
                // unreferenced and are collected by the next successful save.
                let objects = directory.join("objects");
                match std::fs::create_dir(&objects) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && std::fs::symlink_metadata(&objects)?.is_dir() => {}
                    Err(e) => return Err(e),
                }
                let guard = super::data::ImportIntoObjects::begin(objects);
                let imported = importer();
                drop(guard);
                let mut imported = imported.map_err(io::Error::other)?;
                if imported.budget != budget || imported.store.is_some() {
                    return Err(invalid("import budget or store"));
                }
                imported.dirty = true;
                imported
            }
            Err(e) => return Err(e),
        };
        // Spool files belong to a previous run that ended before sealing them.
        if let Ok(entries) = std::fs::read_dir(directory.join("objects")) {
            for entry in entries.flatten() {
                if entry.file_name().to_str().is_some_and(|name| name.starts_with(".spool-")) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let index = Cell::new(index_stamp(&directory));
        fs.store = Some(Store {
            directory,
            _lock: lock,
            hashes: RefCell::new(BTreeMap::new()),
            present: RefCell::new(None),
            index,
            checked: RefCell::new(HashSet::new()),
        });
        fs.checkpoint().map_err(io::Error::other)?;
        Ok(fs)
    }
    /// Whether the index on disk is still the one this filesystem read or wrote last. False once
    /// the host removed or replaced the store's directory: what is held here then describes a
    /// store that no longer exists, and must not serve another session.
    pub(crate) fn store_intact(&self) -> bool {
        self.store.as_ref().is_none_or(|store| store.index.get().is_some() && store.index.get() == index_stamp(&store.directory))
    }
    /// Let go of what only running sessions need, once none is left: object handles, loaded
    /// file contents and the in-memory copies of saved files. The names and metadata stay, so
    /// the next session starts without reading the store again. Unsaved files stay in memory.
    pub(crate) fn rest(&mut self) {
        self.reclaim_unreferenced_nodes();
        self.file_pages.retain(|_, (page, _)| page.strong_count() != 0);
        self.leases.retain(|_, lease| lease.strong_count() != 0);
        let Self { nodes, store: Some(store), used, .. } = self else {
            return;
        };
        for (id, node) in nodes.iter_mut().enumerate() {
            let Contents::File(data) = &node.contents else {
                continue;
            };
            let stored = match data {
                super::Data::Memory(bytes) => store.saved(id, bytes),
                super::Data::Stored(stored) => stored.at_rest(),
                super::Data::Spool(_) | super::Data::Hosted(_) => None,
            };
            if let Some(stored) = stored {
                *used -= data.resident();
                node.contents = Contents::File(super::Data::Stored(Arc::new(stored)));
            }
        }
    }
    /// Flush all prior guest writes. On failure the old committed snapshot is
    /// retained (or the new complete snapshot if directory flush failed), and a
    /// retry is safe. A clean or in-memory filesystem requires no host I/O.
    pub fn checkpoint(&mut self) -> std::result::Result<(), Error> {
        self.checkpoint_mounts()?;
        if !self.dirty {
            return Ok(());
        }
        self.seal_spools()?;
        if let Some(store) = &self.store {
            store.commit(self).map_err(|e| Error::Io(format!("Runtime filesystem checkpoint failed: {e}")))?;
        }
        self.dirty = false;
        Ok(())
    }
    fn encode(&self, output: impl Write, store: Option<&Store>) -> io::Result<HashSet<[u8; 32]>> {
        // Buffer in front of the hash too: most fields are a few bytes.
        let mut out = BufWriter::with_capacity(1 << 16, HashedWriter { inner: output, hash: Sha256::new() });
        let mut objects = HashSet::new();
        let names = || self.names.iter().filter(|(path, id)| !path.starts_with('\0') && !self.generated.contains_key(id));
        // Saved nodes are numbered in id order, without the unreachable ones.
        let mut ids = vec![None; self.nodes.len()];
        names().for_each(|(_, &id)| ids[id] = Some(0u32));
        let mut count = 0u32;
        for new in ids.iter_mut().flatten() {
            *new = count;
            count += 1;
        }
        out.write_all(if store.is_some() { OBJECT_MAGIC } else { MAGIC })?;
        out.write_all(&count.to_le_bytes())?;
        out.write_all(&(names().count() as u32).to_le_bytes())?;
        for (id, node) in self.nodes.iter().enumerate().filter(|(id, _)| ids[*id].is_some()) {
            let special = if let Contents::Special(rdev) = node.contents { rdev.to_le_bytes() } else { [0; 4] };
            // Inline (store-less) snapshots need the bytes; object snapshots only the hash.
            let (kind, len, bytes): (u8, usize, &[u8]) = match &node.contents {
                Contents::File(data) if store.is_some() => (1, data.len(), &[]),
                Contents::File(data) => (1, data.len(), data.bytes().map_err(|_| invalid("unreadable file object"))?),
                Contents::Dir => (2, 0, &[]),
                Contents::Null => (3, 0, &[]),
                Contents::Special(_) => (5, 4, &special),
                Contents::Symlink(target) => (4, target.len(), target.as_bytes()),
            };
            out.write_all(&[kind])?;
            for n in [node.mode, node.uid, node.gid] {
                out.write_all(&n.to_le_bytes())?;
            }
            for n in [node.mtime[0], node.mtime[1], node.atime[0], node.atime[1], node.ctime[0], node.ctime[1], len as u64] {
                out.write_all(&n.to_le_bytes())?;
            }
            if let (Some(store), Contents::File(data)) = (store, &node.contents) {
                let hash = match data {
                    super::Data::Memory(bytes) => store.object(id, bytes)?,
                    super::Data::Stored(stored) => stored.hash,
                    super::Data::Spool(_) => return Err(invalid("unsealed large file")),
                    super::Data::Hosted(_) => return Err(invalid("mounted file among saved entries")),
                };
                objects.insert(hash);
                out.write_all(&hash)?;
            } else {
                out.write_all(bytes)?;
            }
        }
        for (path, &id) in names() {
            out.write_all(&(path.len() as u32).to_le_bytes())?;
            out.write_all(path.as_bytes())?;
            out.write_all(&ids[id].unwrap_or_default().to_le_bytes())?;
        }
        let mut out = out.into_inner().map_err(io::IntoInnerError::into_error)?;
        out.inner.write_all(&out.hash.finalize())?;
        out.inner.flush()?;
        Ok(objects)
    }
    fn decode(input: impl Read, budget: usize, directory: Option<&Path>) -> io::Result<Self> {
        let mut input = HashedReader { inner: input, hash: Sha256::new() };
        let magic = input.array::<8>()?;
        let objects = &magic == OBJECT_MAGIC;
        if &magic != MAGIC && !objects {
            return Err(invalid("unknown version"));
        }
        if objects && directory.is_none() {
            return Err(invalid("missing object directory"));
        }
        if objects && !std::fs::symlink_metadata(directory.unwrap().join("objects"))?.is_dir() {
            return Err(invalid("objects must be a directory"));
        }
        let count = u32::from_le_bytes(input.array()?) as usize;
        let names = u32::from_le_bytes(input.array()?) as usize;
        if count == 0 || count > names || names > MAX_ENTRIES {
            return Err(invalid("entry count"));
        }
        let mut fs = Self {
            names: BTreeMap::new(),
            nodes: Vec::new(),
            cookies: BTreeMap::new(),
            next_cookie: 3,
            used: 0,
            budget,
            dirty: !objects, // Upgrade v1 only after all original data validates.
            store: None,
            file_pages: BTreeMap::new(),
            mounts: mounts::Mounts::default(),
            leases: BTreeMap::new(),
            index: RefCell::new(None),
            generated: BTreeMap::new(),
        };
        for _ in 0..count {
            let kind = input.array::<1>()?[0];
            let mode = u32::from_le_bytes(input.array()?);
            let uid = u32::from_le_bytes(input.array()?);
            let gid = u32::from_le_bytes(input.array()?);
            let mtime = [u64::from_le_bytes(input.array()?), u64::from_le_bytes(input.array()?)];
            let atime = [u64::from_le_bytes(input.array()?), u64::from_le_bytes(input.array()?)];
            let ctime = [u64::from_le_bytes(input.array()?), u64::from_le_bytes(input.array()?)];
            let len = u64::from_le_bytes(input.array()?);
            if [mtime, atime, ctime].iter().any(|t| t[1] >= 1_000_000_000) || mode & !0o177777 != 0 {
                return Err(invalid("metadata"));
            }
            let expected = match kind {
                1 => 0o100000,
                2 => 0o40000,
                3 => 0o20000,
                4 => 0o120000,
                5 if matches!(mode & 0o170000, 0o10000 | 0o20000 | 0o60000 | 0o140000) => mode & 0o170000,
                _ => return Err(invalid("node type")),
            };
            if mode & 0o170000 != expected {
                return Err(invalid("node mode"));
            }
            let contents = match kind {
                1 if objects => {
                    // Objects stay on disk and load on demand; contents are verified when
                    // a whole object is first read, so opening a store costs no file data.
                    let hash = input.array::<32>()?;
                    let path = directory.unwrap().join("objects").join(object_name(&hash));
                    regular(&path)?;
                    if std::fs::metadata(&path)?.len() != len {
                        return Err(invalid("object length"));
                    }
                    let len = usize::try_from(len).map_err(|_| invalid("object length"))?;
                    Contents::File(super::Data::Stored(Arc::new(super::Stored::new(path, hash, len))))
                }
                1 => {
                    if len > budget.saturating_sub(fs.used) as u64 {
                        return Err(invalid("byte budget"));
                    }
                    let bytes = input.bytes(len as usize)?;
                    fs.used += bytes.len();
                    Contents::File(bytes.into())
                }
                2 | 3 if len == 0 => {
                    if kind == 2 {
                        Contents::Dir
                    } else {
                        Contents::Null
                    }
                }
                4 if (1..=4096).contains(&len) => {
                    let target = String::from_utf8(input.bytes(len as usize)?).map_err(|_| invalid("symlink encoding"))?;
                    if target.contains('\0') {
                        return Err(invalid("symlink NUL"));
                    }
                    Contents::Symlink(target)
                }
                5 if len == 4 => Contents::Special(u32::from_le_bytes(input.array()?)),
                _ => return Err(invalid("node length")),
            };
            fs.nodes.push(Node { contents, mode, uid, gid, mtime, atime, ctime });
        }
        let mut referenced = BTreeSet::new();
        for _ in 0..names {
            let len = u32::from_le_bytes(input.array()?) as usize;
            if !(1..=4096).contains(&len) {
                return Err(invalid("path length"));
            }
            let path = String::from_utf8(input.bytes(len)?).map_err(|_| invalid("path encoding"))?;
            if !valid_path(&path) {
                return Err(invalid("noncanonical path"));
            }
            let id = u32::from_le_bytes(input.array()?) as usize;
            if id >= count || fs.names.insert(path.clone(), id).is_some() {
                return Err(invalid("node reference"));
            }
            if !referenced.insert(id) && matches!(fs.nodes[id].contents, Contents::Dir) {
                return Err(invalid("directory hardlink"));
            }
            fs.cookies.insert(path, fs.next_cookie);
            fs.next_cookie += 1;
        }
        if referenced.len() != count {
            return Err(invalid("unreachable node"));
        }
        let Some(&root) = fs.names.get("/") else {
            return Err(invalid("missing root"));
        };
        if !matches!(fs.nodes[root].contents, Contents::Dir) {
            return Err(invalid("root type"));
        }
        for path in fs.names.keys().filter(|path| path.as_str() != "/") {
            let parent = path.rsplit_once('/').unwrap().0;
            let parent = if parent.is_empty() { "/" } else { parent };
            if !fs.names.get(parent).is_some_and(|&id| matches!(fs.nodes[id].contents, Contents::Dir)) {
                return Err(invalid("parent directory"));
            }
        }
        let actual = input.hash.finalize();
        let mut expected = [0; 32];
        input.inner.read_exact(&mut expected)?;
        if actual[..] != expected {
            return Err(invalid("checksum"));
        }
        let mut trailing = [0];
        if input.inner.read(&mut trailing)? != 0 {
            return Err(invalid("trailing data"));
        }
        Ok(fs)
    }
}
pub(super) fn valid_path(path: &str) -> bool {
    path == "/"
        || path.starts_with('/')
            && !path.contains('\0')
            && path[1..].split('/').all(|p| !p.is_empty() && p != "." && p != ".." && p.len() <= 255)
}
/// The objects in a store's directory; other files there are not objects.
fn list_objects(directory: &Path) -> io::Result<HashSet<[u8; 32]>> {
    let mut objects = HashSet::new();
    for entry in std::fs::read_dir(directory)? {
        if let Some(hash) = entry?.file_name().to_str().and_then(object_hash) {
            objects.insert(hash);
        }
    }
    Ok(objects)
}
/// The hash a name from `object_name` stands for.
fn object_hash(name: &str) -> Option<[u8; 32]> {
    let mut hash = [0; 32];
    for (byte, digits) in hash.iter_mut().zip(name.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
    }
    (object_name(&hash) == name).then_some(hash)
}
impl Store {
    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }
    pub(super) fn objects_directory(&self) -> PathBuf {
        self.directory.join("objects")
    }
    /// Write an in-memory file as an object and return a reference that reads it back
    /// from disk, so its memory can be released before the next save.
    pub(super) fn spill(&self, id: usize, bytes: &Arc<Vec<u8>>) -> io::Result<super::Stored> {
        let objects = self.directory.join("objects");
        let hash = self.object(id, bytes)?;
        Ok(super::Stored::new(objects.join(object_name(&hash)), hash, bytes.len()))
    }
    fn object(&self, id: usize, bytes: &Arc<Vec<u8>>) -> io::Result<[u8; 32]> {
        if let Some((weak, hash)) = self.hashes.borrow().get(&id)
            && weak.upgrade().is_some_and(|previous| Arc::ptr_eq(&previous, bytes))
        {
            return Ok(*hash);
        }
        let hash: [u8; 32] = Sha256::digest(bytes.as_slice()).into();
        let directory = self.directory.join("objects");
        let destination = directory.join(object_name(&hash));
        let reusable = match std::fs::symlink_metadata(&destination) {
            Ok(_) => {
                regular(&destination)?;
                super::data::holds(&destination, bytes.len(), &hash)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        if !reusable {
            let (temporary, mut file) = temporary(&directory)?;
            file.write_all(bytes)?;
            super::data::flush_to_device(&file)?;
            std::fs::rename(&temporary.0, &destination)?;
        }
        self.remember(hash);
        self.hashes.borrow_mut().insert(id, (Arc::downgrade(bytes), hash));
        Ok(hash)
    }
    /// The object a save already wrote for these exact in-memory bytes of inode `id`, if one did.
    fn saved(&self, id: usize, bytes: &Arc<Vec<u8>>) -> Option<super::Stored> {
        let (weak, hash) = self.hashes.borrow().get(&id).cloned()?;
        std::ptr::eq(weak.as_ptr(), Arc::as_ptr(bytes))
            .then(|| super::Stored::new(self.directory.join("objects").join(object_name(&hash)), hash, bytes.len()))
    }
    pub(super) fn checked(&self, hash: &[u8; 32]) -> bool {
        self.checked.borrow().contains(hash)
    }
    pub(super) fn note_checked(&self, hash: [u8; 32]) {
        self.checked.borrow_mut().insert(hash);
    }
    /// Note an object that a later save removes if nothing refers to it by then.
    pub(super) fn remember(&self, hash: [u8; 32]) {
        if let Some(present) = self.present.borrow_mut().as_mut() {
            present.insert(hash);
        }
    }
    fn commit(&self, fs: &Rootfs) -> io::Result<()> {
        let objects = self.directory.join("objects");
        match std::fs::create_dir(&objects) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if !std::fs::symlink_metadata(&objects)?.is_dir() {
                    return Err(invalid("objects must be a directory"));
                }
            }
            Err(e) => return Err(e),
        }
        let (temporary, file) = temporary(&self.directory)?;
        let mut referenced = fs.encode(&file, Some(self))?;
        // Unlinked files that are still open keep their objects until a later save.
        for node in &fs.nodes {
            if let Contents::File(super::Data::Stored(stored)) = &node.contents {
                referenced.insert(stored.hash);
            }
        }
        // Two flushes of the device's own cache order the save. Objects and their names
        // have been handed to the device; the first flush makes them durable together
        // with the new index, before the rename publishes it. The second makes the
        // rename durable.
        super::data::flush_to_device(&File::open(&objects)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary.0, self.directory.join("rootfs.bin"))?;
        self.index.set(index_stamp(&self.directory));
        File::open(&self.directory)?.sync_all()?;
        // Only the committed index determines reachability. Failure here leaves
        // harmless extra blobs; it must not turn a durable save into a failure.
        let present = self.present.take().or_else(|| list_objects(&objects).ok());
        *self.present.borrow_mut() = present.map(|mut present| {
            for hash in present.difference(&referenced) {
                let _ = std::fs::remove_file(objects.join(object_name(hash)));
            }
            present.clone_from(&referenced);
            present
        });
        let reachable: BTreeSet<_> = fs.names.values().copied().collect();
        self.hashes.borrow_mut().retain(|id, _| reachable.contains(id));
        Ok(())
    }
}
fn object_name(hash: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut name = String::with_capacity(64);
    for byte in hash {
        let _ = write!(&mut name, "{byte:02x}");
    }
    name
}
fn temporary(directory: &Path) -> io::Result<(Temporary, File)> {
    let (path, file) = loop {
        let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(".snapshot-{}-{id}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    Ok((Temporary(path), file))
}
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
struct HashedWriter<W> {
    inner: W,
    hash: Sha256,
}
impl<W: Write> Write for HashedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(bytes)?;
        self.hash.update(&bytes[..count]);
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
struct HashedReader<R> {
    inner: R,
    hash: Sha256,
}
impl<R: Read> HashedReader<R> {
    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut bytes = [0; N];
        self.inner.read_exact(&mut bytes)?;
        self.hash.update(bytes);
        Ok(bytes)
    }
    fn bytes(&mut self, len: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; len];
        self.inner.read_exact(&mut bytes)?;
        self.hash.update(&bytes);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("senko-store-test-{}-{id}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn snapshot_preserves_links_metadata_and_omits_unlinked_nodes() {
        let mut fs = Rootfs::fixture();
        let id = fs.lookup("/", "/etc/value", true).unwrap();
        fs.hardlink("/", "/etc/value", "/", "/tmp/hard", false).unwrap();
        fs.nodes[id].uid = 123;
        fs.nodes[id].gid = 456;
        fs.nodes[id].mode = 0o100751;
        fs.nodes[id].mtime = [1234, 5678];
        fs.unlink("/", "/tmp/loop", false).unwrap();
        let mut bytes = Vec::new();
        fs.encode(&mut bytes, None).unwrap();
        let mut loaded = Rootfs::decode(bytes.as_slice(), 4096, None).unwrap();
        assert_eq!(loaded.nodes.len() + 1, fs.nodes.len());
        let a = loaded.lookup("/", "/etc/value", true).unwrap();
        assert_eq!(loaded.lookup("/", "/tmp/hard", true), Ok(a));
        assert_eq!(loaded.lookup("/", "/tmp/absolute", true), Ok(a));
        assert_eq!(loaded.nodes[a].uid, 123);
        assert_eq!(loaded.nodes[a].gid, 456);
        assert_eq!(loaded.nodes[a].mode, 0o100751);
        assert_eq!(loaded.nodes[a].mtime, [1234, 5678]);
        loaded.write(a, 0, b"changed").unwrap();
        assert_eq!(loaded.file(loaded.lookup("/", "/tmp/hard", true).unwrap()).unwrap(), b"changed");
    }
    #[test]
    fn truncated_corrupted_over_budget_and_noncanonical_snapshots_fail_closed() {
        let mut bytes = Vec::new();
        Rootfs::fixture().encode(&mut bytes, None).unwrap();
        for end in 0..bytes.len() {
            assert!(Rootfs::decode(&bytes[..end], 4096, None).is_err(), "prefix {end}");
        }
        for at in 0..bytes.len() {
            let mut corrupt = bytes.clone();
            corrupt[at] ^= 0x80;
            assert!(Rootfs::decode(corrupt.as_slice(), 4096, None).is_err(), "byte {at}");
        }
        assert!(Rootfs::decode(bytes.as_slice(), 2, None).is_err());
        bytes.push(0);
        assert!(Rootfs::decode(bytes.as_slice(), 4096, None).is_err());
        for path in ["relative", "/tmp/../bad", "/tmp//bad", "/tmp/", "/tmp/absolute/bad", "/missing/bad"] {
            let mut fs = Rootfs::fixture();
            fs.names.insert(path.into(), fs.names["/etc/value"]);
            let mut bytes = Vec::new();
            fs.encode(&mut bytes, None).unwrap();
            assert!(Rootfs::decode(bytes.as_slice(), 4096, None).is_err(), "path {path}");
        }
    }
    #[test]
    fn generated_files_are_read_only_and_never_saved() {
        let temp = Directory::new();
        let (source, store) = (temp.0.join("source"), temp.0.join("store"));
        std::fs::create_dir_all(source.join("proc")).unwrap();
        std::fs::write(source.join("proc/kept"), b"guest's own").unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        fs.add_generated(&["/proc/one", "/proc/kept", "/missing/two"]);
        assert!(!fs.dirty);
        let id = fs.lookup("/", "/proc/one", true).unwrap();
        fs.set_generated(id, "first".into());
        fs.set_generated(id, "second".into());
        assert_eq!((fs.file(id).unwrap(), fs.used, fs.dirty), (&b"second"[..], 6, false));
        assert_eq!(fs.open("/", "/proc/one", 1, 0), Err(-13));
        assert_eq!(fs.truncate(id, 0), Err(-13));
        let kept = fs.lookup("/", "/proc/kept", true).unwrap();
        assert_eq!((fs.generated(id), fs.generated(kept)), (Some("/proc/one"), None));
        assert_eq!(fs.lookup("/", "/missing/two", true), Err(-2));
        let (total, free) = fs.space(id).unwrap();
        assert!(total >= free && free > 0);
        fs.mkdir("/", "/proc/directory", 0o755).unwrap();
        fs.checkpoint().unwrap();
        drop(fs);
        let mut fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert!(fs.lookup("/", "/proc/one", true).is_err() && fs.lookup("/", "/proc/directory", true).is_ok());
        // A removed one is an ordinary name again, and its inode is not generated once reused.
        fs.add_generated(&["/proc/one"]);
        fs.unlink("/", "/proc/one", false).unwrap();
        fs.reclaim_unreferenced_nodes();
        let (id, _) = fs.open("/", "/proc/one", 0x41, 0o644).unwrap();
        assert_eq!(fs.write(id, 0, b"mine"), Ok(4));
        assert_eq!(fs.generated(id), None);
    }
    #[test]
    fn a_resting_filesystem_keeps_its_names_and_lets_go_of_file_contents() {
        let temp = Directory::new();
        let (source, store) = (temp.0.join("source"), temp.0.join("store"));
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("old"), b"imported").unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        let old = fs.lookup("/", "/old", true).unwrap();
        assert_eq!(fs.file(old).unwrap(), b"imported"); // Loads the object.
        let (saved, _) = fs.open("/", "/saved", 0x42, 0o644).unwrap();
        fs.write(saved, 0, b"saved").unwrap();
        fs.checkpoint().unwrap();
        let (unsaved, _) = fs.open("/", "/unsaved", 0x42, 0o644).unwrap();
        fs.write(unsaved, 0, b"unsaved").unwrap();
        let (gone, _) = fs.open("/", "/gone", 0x42, 0o644).unwrap();
        fs.write(gone, 0, b"gone").unwrap();
        fs.unlink("/", "/gone", false).unwrap();
        assert_eq!(fs.used, 16);
        fs.rest();
        // Saved files are read from their objects again; only the unsaved one stays in memory.
        assert_eq!(fs.used, 7);
        let resting = |id: usize| matches!(&fs.nodes[id].contents, Contents::File(Data::Stored(stored)) if stored.at_rest().is_none());
        assert!(resting(old) && resting(saved) && !resting(unsaved));
        assert_eq!(
            (fs.file(old).unwrap(), fs.file(saved).unwrap(), fs.file(unsaved).unwrap()),
            (&b"imported"[..], &b"saved"[..], &b"unsaved"[..])
        );
        fs.checkpoint().unwrap();
        fs.rest();
        assert_eq!(fs.used, 0);
        drop(fs);
        let fs = Rootfs::persistent_with(&store, 4096, || panic!("must reopen")).unwrap();
        for (path, contents) in [("/old", &b"imported"[..]), ("/saved", b"saved"), ("/unsaved", b"unsaved")] {
            assert_eq!(fs.file(fs.lookup("/", path, true).unwrap()).unwrap(), contents);
        }
        assert_eq!(fs.lookup("/", "/gone", true), Err(ENOENT));
    }
    #[cfg(unix)]
    #[test]
    fn a_program_is_read_whole_once_while_its_store_is_open() {
        use std::os::unix::fs::PermissionsExt;
        let temp = Directory::new();
        let (source, store) = (temp.0.join("source"), temp.0.join("store"));
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("tool"), b"#!/bin/true\n").unwrap();
        std::fs::set_permissions(source.join("tool"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        let program = |fs: &Rootfs| fs.executable("/", "/tool").unwrap();
        // The first run reads the object whole, which checks it against its hash.
        let first = program(&fs);
        assert!(first.as_slice().is_some());
        let (key, _) = first.cache_key().unwrap();
        drop(first);
        fs.rest();
        // Later runs read what they touch, and a page kept for the first is the next one's too.
        let next = program(&fs);
        assert!(next.as_slice().is_none() && key.matches(&next));
        let mut start = [0; 4];
        assert_eq!((next.read_at(0, &mut start), &start), (Ok(4), b"#!/b"));
        drop((next, fs));
        // Another open of the store checks again, and refuses a program that no longer matches.
        let objects: Vec<_> = std::fs::read_dir(store.join("objects")).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert_eq!(objects.len(), 1);
        std::fs::write(&objects[0], b"#!/bin/fals\n").unwrap();
        let fs = Rootfs::persistent_with(&store, 4096, || panic!("must reopen")).unwrap();
        assert_eq!(fs.executable("/", "/tool").err(), Some(-5));
    }
    #[test]
    fn a_store_whose_directory_was_replaced_is_no_longer_intact() {
        let temp = Directory::new();
        let (source, store) = (temp.0.join("source"), temp.0.join("store"));
        std::fs::create_dir(&source).unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert!(fs.store_intact() && Rootfs::fixture().store_intact());
        fs.mkdir("/", "/made", 0o755).unwrap();
        fs.checkpoint().unwrap();
        assert!(fs.store_intact()); // Its own saves replace the index too.
        let index = store.join("rootfs.bin");
        let bytes = std::fs::read(&index).unwrap();
        std::fs::remove_file(&index).unwrap();
        assert!(!fs.store_intact());
        std::fs::write(&index, bytes).unwrap(); // The same bytes, in a file the store never wrote.
        assert!(!fs.store_intact());
        drop(fs);
        std::fs::remove_dir_all(&store).unwrap();
        let fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert!(fs.store_intact());
        std::fs::remove_dir_all(&store).unwrap();
        assert!(!fs.store_intact());
    }
    #[test]
    fn restart_lock_failure_retry_and_corruption_do_not_erase_data() {
        let temp = Directory::new();
        let source = temp.0.join("source");
        let store = temp.0.join("store");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("value"), b"original").unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert!(Rootfs::persistent(&source, &store, 4096).is_err());
        let id = fs.lookup("/", "/value", true).unwrap();
        fs.write(id, 0, b"committed").unwrap();
        fs.checkpoint().unwrap();
        let committed = std::fs::read(store.join("rootfs.bin")).unwrap();
        fs.write(id, 0, b"retry me!").unwrap();
        // Force rename failure after writing the temporary file.
        std::fs::rename(store.join("rootfs.bin"), store.join("backup.bin")).unwrap();
        std::fs::create_dir(store.join("rootfs.bin")).unwrap();
        assert!(fs.checkpoint().is_err());
        assert!(fs.dirty);
        assert_eq!(std::fs::read(store.join("backup.bin")).unwrap(), committed);
        std::fs::remove_dir(store.join("rootfs.bin")).unwrap();
        std::fs::rename(store.join("backup.bin"), store.join("rootfs.bin")).unwrap();
        fs.checkpoint().unwrap();
        drop(fs);
        std::fs::remove_dir_all(&source).unwrap(); // Existing store does not depend on import source.
        let fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert_eq!(fs.file(fs.lookup("/", "/value", true).unwrap()).unwrap(), b"retry me!");
        drop(fs);
        std::fs::write(store.join("rootfs.bin"), b"damaged").unwrap();
        assert!(Rootfs::persistent(&source, &store, 4096).is_err());
        assert_eq!(std::fs::read(store.join("rootfs.bin")).unwrap(), b"damaged");
    }
    #[cfg(unix)]
    #[test]
    fn a_damaged_leftover_object_is_replaced() {
        let temp = Directory::new();
        let (source, store) = (temp.0.join("source"), temp.0.join("store"));
        std::fs::create_dir(&source).unwrap();
        let objects = store.join("objects");
        let large = vec![7u8; super::super::data::SPOOL_MIN + 1];
        let name = |bytes: &[u8]| objects.join(object_name(&Sha256::digest(bytes).into()));
        let mut fs = Rootfs::persistent(&source, &store, 64 << 20).unwrap();
        // What a power failure can leave: the right names and lengths, the wrong bytes.
        std::fs::write(name(b"small"), b"wrong").unwrap();
        std::fs::write(name(&large), vec![0; large.len()]).unwrap();
        let (small, _) = fs.open("/", "/small", 0x41, 0o644).unwrap();
        fs.write(small, 0, b"small").unwrap();
        let (big, _) = fs.open("/", "/large", 0x41, 0o644).unwrap();
        fs.write(big, 0, &large).unwrap();
        fs.checkpoint().unwrap();
        drop(fs);
        let fs = Rootfs::persistent(&source, &store, 64 << 20).unwrap();
        assert_eq!(fs.file(fs.lookup("/", "/small", true).unwrap()).unwrap(), b"small");
        assert!(fs.file(fs.lookup("/", "/large", true).unwrap()).unwrap() == large);
    }
    #[test]
    fn saves_keep_exactly_the_objects_in_use() {
        let temp = Directory::new();
        let (source, store) = (temp.0.join("source"), temp.0.join("store"));
        std::fs::create_dir(&source).unwrap();
        let objects = store.join("objects");
        let on_disk = || list_objects(&objects).unwrap();
        let mut random = 1u64;
        let mut next = |limit: u64| {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (random >> 33) % limit
        };
        let mut expected: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for _ in 0..6 {
            // An object from a run that ended before its save: the next run's first save finds it.
            std::fs::create_dir_all(&objects).unwrap();
            std::fs::write(objects.join(object_name(&[next(256) as u8; 32])), b"stray").unwrap();
            let mut fs = Rootfs::persistent(&source, &store, 4 << 20).unwrap();
            for _ in 0..25 {
                for _ in 0..next(6) {
                    let path = format!("/f{}", next(12));
                    if next(3) == 0 {
                        assert_eq!(fs.unlink("/", &path, false).is_ok(), expected.remove(&path).is_some());
                    } else {
                        let bytes = vec![next(9) as u8; 1 + next(4) as usize];
                        let (id, _) = fs.open("/", &path, 0x241, 0o644).unwrap();
                        fs.write(id, 0, &bytes).unwrap();
                        expected.insert(path, bytes);
                    }
                }
                fs.reclaim_unreferenced_nodes();
                fs.dirty = true;
                fs.checkpoint().unwrap();
                let wanted: HashSet<[u8; 32]> = expected.values().map(|bytes| Sha256::digest(bytes).into()).collect();
                assert_eq!(on_disk(), wanted);
            }
        }
        let fs = Rootfs::persistent(&source, &store, 4 << 20).unwrap();
        for (path, bytes) in expected {
            assert_eq!(fs.file(fs.lookup("/", &path, true).unwrap()).unwrap(), bytes);
        }
    }
    #[test]
    fn incremental_saves_reuse_blobs_and_collect_only_after_commit() {
        use std::os::unix::fs::MetadataExt;
        let temp = Directory::new();
        let source = temp.0.join("source");
        let store = temp.0.join("store");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("a"), b"first").unwrap();
        std::fs::write(source.join("b"), b"first").unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        let objects = store.join("objects");
        let original = objects.join(object_name(&Sha256::digest(b"first").into()));
        let inode = std::fs::metadata(&original).unwrap().ino();
        assert_eq!(std::fs::read_dir(&objects).unwrap().count(), 1);
        assert!(std::fs::metadata(store.join("rootfs.bin")).unwrap().len() < 512);
        fs.mkdir("/", "/empty", 0o755).unwrap();
        fs.checkpoint().unwrap();
        assert_eq!(std::fs::metadata(&original).unwrap().ino(), inode);
        let a = fs.lookup("/", "/a", true).unwrap();
        let b = fs.lookup("/", "/b", true).unwrap();
        fs.write(a, 0, b"other").unwrap();
        fs.write(b, 0, b"other").unwrap();
        std::fs::rename(store.join("rootfs.bin"), store.join("backup.bin")).unwrap();
        std::fs::create_dir(store.join("rootfs.bin")).unwrap();
        assert!(fs.checkpoint().is_err());
        assert!(original.exists());
        let old = Rootfs::decode(File::open(store.join("backup.bin")).unwrap(), 4096, Some(&store)).unwrap();
        assert_eq!(old.file(old.lookup("/", "/a", true).unwrap()).unwrap(), b"first");
        std::fs::remove_dir(store.join("rootfs.bin")).unwrap();
        fs.checkpoint().unwrap();
        assert!(!original.exists());
        assert_eq!(std::fs::read_dir(&objects).unwrap().count(), 1);
        drop(fs);
        let fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert_eq!(fs.file(fs.lookup("/", "/a", true).unwrap()).unwrap(), b"other");
        assert_eq!(fs.file(fs.lookup("/", "/b", true).unwrap()).unwrap(), b"other");
    }
    #[cfg(unix)]
    #[test]
    fn legacy_snapshots_upgrade_and_invalid_objects_fail_closed() {
        let temp = Directory::new();
        let store = temp.0.join("store");
        let source = temp.0.join("no-source-needed");
        std::fs::create_dir(&store).unwrap();
        let old = Rootfs::fixture();
        old.encode(File::create(store.join("rootfs.bin")).unwrap(), None).unwrap();
        let fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert_eq!(&std::fs::read(store.join("rootfs.bin")).unwrap()[..8], OBJECT_MAGIC);
        let id = fs.lookup("/", "/etc/value", true).unwrap();
        let data = fs.file(id).unwrap().to_vec();
        let object = store.join("objects").join(object_name(&Sha256::digest(&data).into()));
        drop(fs);
        std::fs::write(&object, vec![0; data.len()]).unwrap();
        // Contents are verified when read: the store opens, the damaged file reads as EIO.
        let fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert_eq!(fs.file(fs.lookup("/", "/etc/value", true).unwrap()), Err(-5));
        drop(fs);
        std::fs::write(&object, &data).unwrap();
        let fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        drop(fs);
        std::fs::remove_file(&object).unwrap();
        assert!(Rootfs::persistent(&source, &store, 4096).is_err());
        let outside = temp.0.join("outside");
        std::fs::write(&outside, &data).unwrap();
        std::os::unix::fs::symlink(&outside, &object).unwrap();
        assert!(Rootfs::persistent(&source, &store, 4096).is_err());
        std::fs::remove_file(&object).unwrap();
        std::fs::write(&object, &data).unwrap();
        std::fs::rename(store.join("objects"), temp.0.join("moved-objects")).unwrap();
        std::os::unix::fs::symlink(temp.0.join("moved-objects"), store.join("objects")).unwrap();
        assert!(Rootfs::persistent(&source, &store, 4096).is_err());
    }
    #[test]
    fn imports_larger_than_memory_stay_on_disk_and_read_by_range() {
        let temp = Directory::new();
        let source = temp.0.join("source");
        let store = temp.0.join("store");
        std::fs::create_dir(&source).unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(source.join("big"), &big).unwrap();
        std::fs::write(source.join("small"), b"hi").unwrap();
        // The budget is far below the import: contents stream into objects instead.
        let fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert_eq!(fs.used, 0);
        let id = fs.lookup("/", "/big", true).unwrap();
        assert_eq!(fs.file_len(id), Ok(big.len()));
        let mut chunk = [0; 10];
        assert_eq!(fs.read_at(id, 150_000, &mut chunk), Ok(10));
        assert_eq!(chunk[..], big[150_000..150_010]);
        assert_eq!(fs.read_at(id, big.len() - 3, &mut chunk), Ok(3));
        assert_eq!(fs.file(id).unwrap(), &big[..]);
        drop(fs);
        let fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        assert_eq!(fs.used, 0);
        assert_eq!(fs.file(fs.lookup("/", "/small", true).unwrap()).unwrap(), b"hi");
    }
    #[test]
    fn writes_past_the_budget_spill_older_files_and_survive_restart() {
        let temp = Directory::new();
        let source = temp.0.join("source");
        let store = temp.0.join("store");
        std::fs::create_dir(&source).unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 20_000).unwrap();
        let contents: Vec<Vec<u8>> = (0..5u8).map(|n| vec![n + 1; 8_000]).collect();
        for (n, bytes) in contents.iter().enumerate() {
            let (id, _) = fs.open("/", &format!("/file{n}"), 0x42, 0o644).unwrap();
            assert_eq!(fs.write(id, 0, bytes), Ok(bytes.len()));
            assert!(fs.used <= 20_000, "used {} after file{n}", fs.used);
        }
        // A spilled file reloads for an in-place write and keeps its other bytes.
        let first = fs.lookup("/", "/file0", true).unwrap();
        assert!(matches!(fs.nodes[first].contents, Contents::File(super::super::Data::Stored(_))));
        fs.write(first, 1, b"x").unwrap();
        fs.checkpoint().unwrap();
        drop(fs);
        let fs = Rootfs::persistent(&source, &store, 20_000).unwrap();
        for (n, bytes) in contents.iter().enumerate() {
            let mut expected = bytes.clone();
            if n == 0 {
                expected[1] = b'x';
            }
            assert_eq!(fs.file(fs.lookup("/", &format!("/file{n}"), true).unwrap()).unwrap(), &expected[..]);
        }
        // Without a store there is nowhere to spill: ENOSPC as before.
        let mut memory = Rootfs::fixture();
        let (id, _) = memory.open("/", "/tmp/big", 0x42, 0o644).unwrap();
        assert_eq!(memory.write(id, 0, &[0; 8192]), Err(-28));
    }
    #[test]
    fn files_larger_than_memory_write_through_a_spool_and_seal_on_save() {
        let temp = Directory::new();
        let source = temp.0.join("source");
        let store = temp.0.join("store");
        std::fs::create_dir(&source).unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 64 << 10).unwrap();
        let (id, _) = fs.open("/", "/huge", 0x42, 0o644).unwrap();
        let chunk: Vec<u8> = (0..1u32 << 20).map(|i| (i % 253) as u8).collect();
        for n in 0..10 {
            assert_eq!(fs.write(id, n << 20, &chunk), Ok(chunk.len()));
        }
        assert!(matches!(fs.nodes[id].contents, Contents::File(super::super::Data::Spool(_))));
        assert_eq!(fs.used, 0);
        assert_eq!(fs.file_len(id), Ok(10 << 20));
        let mut probe = [0; 3];
        assert_eq!(fs.read_at(id, (9 << 20) + 5, &mut probe), Ok(3));
        assert_eq!(probe[..], chunk[5..8]);
        fs.truncate(id, (9 << 20) + 6).unwrap();
        fs.checkpoint().unwrap();
        assert!(matches!(fs.nodes[id].contents, Contents::File(super::super::Data::Stored(_))));
        let spools = std::fs::read_dir(store.join("objects")).unwrap().flatten();
        assert_eq!(spools.filter(|e| e.file_name().to_string_lossy().starts_with(".spool-")).count(), 0);
        // Writing again re-spools from the object without loading it into memory.
        fs.write(id, 0, b"head").unwrap();
        assert_eq!(fs.used, 0);
        fs.checkpoint().unwrap();
        drop(fs);
        let fs = Rootfs::persistent(&source, &store, 64 << 10).unwrap();
        let id = fs.lookup("/", "/huge", true).unwrap();
        let bytes = fs.file(id).unwrap();
        assert_eq!(bytes.len(), (9 << 20) + 6);
        assert_eq!(&bytes[..4], b"head");
        assert_eq!(bytes[4..1 << 20], chunk[4..]);
        assert_eq!(bytes[9 << 20..], chunk[..6]);
    }
    #[cfg(unix)]
    #[test]
    fn unlinked_open_stored_files_stay_readable_and_truncate_keeps_a_prefix() {
        let temp = Directory::new();
        let source = temp.0.join("source");
        let store = temp.0.join("store");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("gone"), vec![7; 50_000]).unwrap();
        std::fs::write(source.join("cut"), (0..50_000u32).map(|i| i as u8).collect::<Vec<_>>()).unwrap();
        let mut fs = Rootfs::persistent(&source, &store, 4096).unwrap();
        let gone = fs.lookup("/", "/gone", true).unwrap();
        fs.unlink("/", "/gone", false).unwrap();
        fs.checkpoint().unwrap();
        let mut chunk = [0; 4];
        assert_eq!(fs.read_at(gone, 49_996, &mut chunk), Ok(4));
        assert_eq!(chunk, [7; 4]);
        let cut = fs.lookup("/", "/cut", true).unwrap();
        fs.truncate(cut, 300).unwrap();
        assert_eq!(fs.used, 300);
        assert_eq!(fs.file(cut).unwrap(), &(0..300u32).map(|i| i as u8).collect::<Vec<_>>()[..]);
    }
    #[cfg(unix)]
    #[test]
    fn imports_host_hardlinks_once_and_never_exports_guest_symlinks() {
        let temp = Directory::new();
        let source = temp.0.join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("a"), b"value").unwrap();
        std::fs::hard_link(source.join("a"), source.join("b")).unwrap();
        std::os::unix::fs::symlink("/outside/host", source.join("link")).unwrap();
        let store = temp.0.join("store");
        let mut fs = Rootfs::persistent(&source, &store, 5).unwrap();
        let id = fs.lookup("/", "/a", true).unwrap();
        assert_eq!(fs.lookup("/", "/b", true), Ok(id));
        assert_eq!(fs.nlink(id), 2);
        fs.write(id, 0, b"guest").unwrap();
        fs.checkpoint().unwrap();
        assert_eq!(std::fs::read(source.join("a")).unwrap(), b"value");
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), 3);
        drop(fs);
        let fs = Rootfs::persistent(&source, &store, 5).unwrap();
        assert!(matches!(&fs.nodes[fs.lookup("/", "/link", false).unwrap()].contents, Contents::Symlink(s) if s == "/outside/host"));
    }
}
