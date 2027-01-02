//! A regular file's bytes: in memory, a content-addressed store object that is
//! read from disk on demand, or a file in a mounted host folder, which is read and
//! written in place. Only in-memory bytes count toward the rootfs budget, so a
//! store or a mounted folder can hold far more than the guest's working set.
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, Weak},
};

/// Identity of an immutable `Data` backing so page caches stay ABA-free without retaining files.
#[derive(Clone)]
pub(crate) enum DataKey {
    Memory(Weak<Vec<u8>>),
    /// A store object is its content, so its hash names the same bytes whichever reference reads
    /// them. A resting store lets its references go and makes new ones; pages kept under the
    /// hash are still the pages of the next session's programs.
    Stored([u8; 32]),
    Hosted(Weak<Hosted>),
}
impl DataKey {
    #[inline]
    pub(crate) fn matches(&self, data: &Data) -> bool {
        // Holding `Weak` keeps the `ArcInner` allocation live at its address, so pointer equality is ABA-free.
        match (self, data) {
            (Self::Memory(w), Data::Memory(a)) => std::ptr::eq(w.as_ptr(), Arc::as_ptr(a)),
            (Self::Stored(hash), Data::Stored(a)) => *hash == a.hash,
            (Self::Hosted(w), Data::Hosted(a)) => std::ptr::eq(w.as_ptr(), Arc::as_ptr(a)),
            _ => false,
        }
    }
}

#[derive(Clone)]
pub(crate) enum Data {
    Memory(Arc<Vec<u8>>),
    Stored(Arc<Stored>),
    /// A large file being written: a private, mutable file in the store's spool
    /// directory, sealed into an object at the next save or before it executes.
    Spool(Arc<Spool>),
    /// A file in a mounted host folder. The folder holds the bytes.
    Hosted(Arc<Hosted>),
}

/// Files at least this large are written through a spool file instead of memory.
pub(crate) const SPOOL_MIN: usize = 8 << 20;
/// ELF segments at least this large are paged in as they are touched. Their files are read by range
/// so a large program never loads whole, which also means they are not hashed at exec.
pub(crate) const DEMAND_PAGE_MIN: usize = 16 << 20;

/// An immutable store object. Range reads go to the file; a full read (for exec or
/// before a write) loads it once and verifies its hash. Range reads are not hashed.
pub(crate) struct Stored {
    path: PathBuf,
    pub(crate) hash: [u8; 32],
    len: usize,
    handle: OnceLock<Option<File>>,
    loaded: OnceLock<Option<Arc<Vec<u8>>>>,
}

/// A file in a mounted host folder, as long as it was when the folder was last looked at.
/// A file's entry in the filesystem is only that: `Rootfs` reads and writes the file through
/// the mount, which checks on each use that the name still leads to the same host file. A
/// reference made to be read on its own (to execute or map the file) holds the open file.
pub(crate) struct Hosted {
    len: usize,
    file: Option<File>,
    loaded: OnceLock<Arc<Vec<u8>>>,
}

impl Data {
    pub(crate) fn empty() -> Self {
        Self::Memory(Arc::new(Vec::new()))
    }
    /// The entry of a mounted file `len` bytes long.
    pub(crate) fn hosted(len: usize) -> Self {
        Self::Hosted(Arc::new(Hosted { len, file: None, loaded: OnceLock::new() }))
    }
    /// A mounted file to read on its own, through the host file the mount opened for it.
    pub(crate) fn hosted_open(file: File, len: usize) -> Self {
        Self::Hosted(Arc::new(Hosted { len, file: Some(file), loaded: OnceLock::new() }))
    }
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Memory(bytes) => bytes.len(),
            Self::Stored(stored) => stored.len,
            Self::Spool(spool) => spool.len(),
            Self::Hosted(hosted) => hosted.len,
        }
    }
    /// Bytes counted toward the rootfs memory budget.
    pub(crate) fn resident(&self) -> usize {
        match self {
            Self::Memory(bytes) => bytes.len(),
            Self::Stored(_) | Self::Spool(_) | Self::Hosted(_) => 0,
        }
    }
    /// The whole file. Loads (and verifies) a stored object on first use; EIO when
    /// the object is missing or corrupt. Loads an open mounted file on first use.
    pub(crate) fn bytes(&self) -> Result<&[u8], i64> {
        match self {
            Self::Memory(bytes) => Ok(bytes),
            Self::Stored(stored) => stored.bytes().map(|bytes| bytes.as_slice()),
            // Sealed before anything needs a whole spooled file (exec, inline snapshots).
            Self::Spool(_) => Err(-5),
            // An entry is read through its mount (`Rootfs::file`), never on its own.
            Self::Hosted(hosted) => hosted.bytes(|buf| read_file_at(hosted.file.as_ref().ok_or(-5i64)?, 0, buf)),
        }
    }
    /// Cache identity and a tag to spread it by, for data that stays as it is (`Memory`, `Stored`, a
    /// mounted file opened to be read on its own); `None` for spools.
    #[inline]
    pub(crate) fn cache_key(&self) -> Option<(DataKey, usize)> {
        match self {
            Self::Memory(bytes) => Some((DataKey::Memory(Arc::downgrade(bytes)), Arc::as_ptr(bytes) as usize)),
            Self::Stored(stored) => {
                let mut tag = [0; size_of::<usize>()];
                tag.copy_from_slice(&stored.hash[..size_of::<usize>()]);
                Some((DataKey::Stored(stored.hash), usize::from_le_bytes(tag)))
            }
            Self::Hosted(hosted) => Some((DataKey::Hosted(Arc::downgrade(hosted)), Arc::as_ptr(hosted) as usize)),
            Self::Spool(_) => None,
        }
    }
    /// Borrow resident bytes directly when already in memory, avoiding a temporary buffer copy.
    pub(crate) fn as_slice(&self) -> Option<&[u8]> {
        match self {
            Self::Memory(bytes) => Some(bytes.as_slice()),
            Self::Stored(stored) => stored.loaded.get().and_then(|v| v.as_deref()).map(Vec::as_slice),
            Self::Hosted(hosted) => hosted.loaded.get().map(|bytes| bytes.as_slice()),
            Self::Spool(_) => None,
        }
    }
    /// Copy up to `buf.len()` bytes from `offset`; returns 0 at or past the end. A mounted file
    /// the host has shortened since gives what is left of it.
    pub(crate) fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let count = buf.len().min(self.len().saturating_sub(offset));
        if count == 0 {
            return Ok(0);
        }
        match self {
            Self::Memory(bytes) => buf[..count].copy_from_slice(&bytes[offset..offset + count]),
            Self::Stored(stored) => stored.read_exact_at(offset, &mut buf[..count])?,
            Self::Spool(spool) => spool.read_exact_at(offset, &mut buf[..count])?,
            Self::Hosted(hosted) => {
                if let Some(bytes) = hosted.loaded.get() {
                    let count = count.min(bytes.len().saturating_sub(offset));
                    buf[..count].copy_from_slice(&bytes[offset..offset + count]);
                    return Ok(count);
                }
                // An entry is read through its mount (`Rootfs::read_at`), never on its own.
                return read_file_at(hosted.file.as_ref().ok_or(-5i64)?, offset, &mut buf[..count]);
            }
        }
        Ok(count)
    }
}

/// Fill `buf` from `offset` of `file`, stopping early only at the end of the file.
pub(crate) fn read_file_at(file: &File, offset: usize, buf: &mut [u8]) -> Result<usize, i64> {
    use std::os::unix::fs::FileExt;
    let mut filled = 0;
    while filled < buf.len() {
        match file.read_at(&mut buf[filled..], (offset + filled) as u64) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(-5),
        }
    }
    Ok(filled)
}

impl Hosted {
    /// The whole file. `read` fills a buffer from the start of the file the first time; the
    /// bytes are then kept for as long as this reference lives. A failed read is not kept.
    pub(crate) fn bytes(&self, read: impl FnOnce(&mut [u8]) -> Result<usize, i64>) -> Result<&[u8], i64> {
        if self.loaded.get().is_none() {
            let mut bytes = vec![0; self.len];
            let count = read(&mut bytes)?;
            bytes.truncate(count);
            let _ = self.loaded.set(Arc::new(bytes));
        }
        self.loaded.get().map(|bytes| bytes.as_slice()).ok_or(-5)
    }
}

impl From<Vec<u8>> for Data {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Memory(Arc::new(bytes))
    }
}

impl PartialEq for Data {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Stored(a), Self::Stored(b)) => a.hash == b.hash,
            (Self::Spool(a), Self::Spool(b)) => Arc::ptr_eq(a, b),
            (Self::Spool(_), _) | (_, Self::Spool(_)) => false,
            // The bytes are the host's and can change under either: only the same entry is equal.
            (Self::Hosted(a), Self::Hosted(b)) => Arc::ptr_eq(a, b),
            (Self::Hosted(_), _) | (_, Self::Hosted(_)) => false,
            _ => self.len() == other.len() && matches!((self.bytes(), other.bytes()), (Ok(a), Ok(b)) if a == b),
        }
    }
}
impl Eq for Data {}

impl Stored {
    /// Refer to an existing object whose length was already checked.
    pub(crate) fn new(path: PathBuf, hash: [u8; 32], len: usize) -> Self {
        Self { path, hash, len, handle: OnceLock::new(), loaded: OnceLock::new() }
    }
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    /// The same object without this reference's open handle and loaded bytes, when it holds either.
    pub(crate) fn at_rest(&self) -> Option<Self> {
        (self.handle.get().is_some() || self.loaded.get().is_some()).then(|| Self::new(self.path.clone(), self.hash, self.len))
    }
    fn bytes(&self) -> Result<&Arc<Vec<u8>>, i64> {
        self.loaded
            .get_or_init(|| {
                let mut bytes = Vec::new();
                File::open(&self.path).ok()?.take(self.len as u64 + 1).read_to_end(&mut bytes).ok()?;
                (bytes.len() == self.len && Sha256::digest(&bytes)[..] == self.hash).then(|| Arc::new(bytes))
            })
            .as_ref()
            .ok_or(-5)
    }
    fn read_exact_at(&self, offset: usize, buf: &mut [u8]) -> Result<(), i64> {
        if let Some(Some(bytes)) = self.loaded.get() {
            buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
            return Ok(());
        }
        // Keep one handle per object: it stays readable even if a later save
        // collects the object's name while an unlinked guest file is still open.
        let file = self.handle.get_or_init(|| File::open(&self.path).ok()).as_ref().ok_or(-5i64)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            file.read_exact_at(buf, offset as u64).map_err(|_| -5)
        }
        #[cfg(not(unix))]
        {
            let _ = file;
            let bytes = self.bytes()?;
            buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
            Ok(())
        }
    }
}

pub(crate) struct Spool {
    path: PathBuf,
    file: File,
    len: std::sync::atomic::AtomicUsize,
}

impl Spool {
    /// A new spool file in `directory` holding `initial` (an in-memory file's bytes) or a
    /// copy of the stored object `source`.
    pub(crate) fn create(directory: &Path, initial: &[u8], source: Option<&Path>) -> io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = directory.join(format!(".spool-{}-{id}", std::process::id()));
        let len = match source {
            Some(source) => std::fs::copy(source, &path)? as usize,
            None => {
                std::fs::write(&path, initial)?;
                initial.len()
            }
        };
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path)?;
        Ok(Self { path, file, len: len.into() })
    }
    pub(crate) fn len(&self) -> usize {
        self.len.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub(crate) fn write_at(&self, offset: usize, bytes: &[u8]) -> Result<(), i64> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.write_all_at(bytes, offset as u64).map_err(|_| -5i64)?;
        }
        #[cfg(not(unix))]
        {
            use std::io::{Seek, SeekFrom};
            let mut file = &self.file;
            file.seek(SeekFrom::Start(offset as u64)).and_then(|_| file.write_all(bytes)).map_err(|_| -5i64)?;
        }
        self.len.fetch_max(offset + bytes.len(), std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub(crate) fn set_len(&self, len: usize) -> Result<(), i64> {
        self.file.set_len(len as u64).map_err(|_| -5i64)?;
        self.len.store(len, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    fn read_exact_at(&self, offset: usize, buf: &mut [u8]) -> Result<(), i64> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.read_exact_at(buf, offset as u64).map_err(|_| -5)
        }
        #[cfg(not(unix))]
        {
            use std::io::{Seek, SeekFrom};
            let mut file = &self.file;
            file.seek(SeekFrom::Start(offset as u64)).and_then(|_| file.read_exact(buf)).map_err(|_| -5)
        }
    }
    /// Turn the spool into the object it now holds. The spool file is flushed, hashed
    /// and renamed into `objects`; an identical existing object is reused.
    pub(crate) fn seal(&self, objects: &Path) -> io::Result<Stored> {
        flush_to_device(&self.file)?;
        let len = self.len();
        let mut digest = Sha256::new();
        let mut input = File::open(&self.path)?.take(len as u64);
        let mut chunk = vec![0; 1 << 16];
        loop {
            let count = input.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            digest.update(&chunk[..count]);
        }
        let hash: [u8; 32] = digest.finalize().into();
        let destination = objects.join(object_name(&hash));
        publish(&self.path, &destination, len, &hash)?;
        Ok(Stored::new(destination, hash, len))
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        // A sealed spool was renamed away; an abandoned one (unlinked, replaced) goes.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Hand a file's data to the storage device. On Apple systems this leaves it in the
/// device's own cache, where it can be lost or reordered by a power failure until some
/// later `sync_all` on the same volume empties that cache; a save ends with one before it
/// refers to the file. `sync_all` on every file would empty the whole cache each time.
pub(super) fn flush_to_device(file: &File) -> io::Result<()> {
    Ok(rustix::fs::fsync(file)?)
}

/// Whether an object has the contents its name promises. A save cut short by a power
/// failure can leave one that does not, which no index refers to.
pub(super) fn holds(object: &Path, len: usize, hash: &[u8; 32]) -> io::Result<bool> {
    let mut file = File::open(object)?;
    if file.metadata()?.len() != len as u64 {
        return Ok(false);
    }
    let mut digest = Sha256::new();
    let mut chunk = vec![0; 1 << 16];
    loop {
        match file.read(&mut chunk)? {
            0 => return Ok(digest.finalize()[..] == *hash),
            count => digest.update(&chunk[..count]),
        }
    }
}

/// Give a finished temporary file its object name. An intact object is kept, not replaced:
/// the committed index may refer to it, and it is durable while the new copy is not yet.
fn publish(temporary: &Path, object: &Path, len: usize, hash: &[u8; 32]) -> io::Result<()> {
    if std::fs::symlink_metadata(object).is_ok_and(|m| m.is_file()) && holds(object, len, hash)? {
        return std::fs::remove_file(temporary);
    }
    std::fs::rename(temporary, object)
}

/// Lowercase hex name of an object.
pub(crate) fn object_name(hash: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut name = String::with_capacity(64);
    for byte in hash {
        let _ = write!(&mut name, "{byte:02x}");
    }
    name
}

/// Stream `source` into `objects/<sha256>` without holding it in memory, and return a
/// reference to the object. A matching object already present is reused. The copy is handed to the device before it gets its name, and
/// the save that refers to it makes both durable first.
pub(crate) fn store_file(objects: &Path, source: &Path, expected: u64) -> io::Result<Stored> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = objects.join(format!(".import-{}-{id}.tmp", std::process::id()));
    let result = (|| {
        let mut input = File::open(source)?.take(expected + 1);
        let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        let mut digest = Sha256::new();
        let mut chunk = vec![0; 1 << 16];
        let mut total = 0u64;
        loop {
            let count = input.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            digest.update(&chunk[..count]);
            output.write_all(&chunk[..count])?;
            total += count as u64;
        }
        if total != expected {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid runtime filesystem: source changed while importing"));
        }
        flush_to_device(&output)?;
        let hash: [u8; 32] = digest.finalize().into();
        let destination = objects.join(object_name(&hash));
        publish(&temporary, &destination, expected as usize, &hash)?;
        Ok(Stored::new(destination, hash, expected as usize))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

thread_local! {
    static IMPORT_OBJECTS: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// While alive, imports on this thread stream file contents into `objects` instead of
/// memory. Set by a persistent store around its first-creation importer.
pub(crate) struct ImportIntoObjects(());
impl ImportIntoObjects {
    pub(crate) fn begin(objects: PathBuf) -> Self {
        IMPORT_OBJECTS.with(|slot| *slot.borrow_mut() = Some(objects));
        Self(())
    }
}
impl Drop for ImportIntoObjects {
    fn drop(&mut self) {
        IMPORT_OBJECTS.with(|slot| *slot.borrow_mut() = None);
    }
}
pub(crate) fn import_objects() -> Option<PathBuf> {
    IMPORT_OBJECTS.with(|slot| slot.borrow().clone())
}
