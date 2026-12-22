use crate::{Access, Error};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

pub(crate) const READ: u32 = 4;
pub(crate) const WRITE: u32 = 2;
pub(crate) const EXEC: u32 = 1;
pub(crate) const ADDRESS_END: u64 = 1 << 48;
pub(crate) const PAGE: u64 = 4096;
pub(crate) struct FilePage {
    pub inode: Rc<crate::fs::InodeLease>,
    pub bytes: Rc<RefCell<[u8; 4096]>>,
    pub valid: Rc<Cell<bool>>,
}
struct Page {
    /// When `Some(u)`, the page's uniquely-owned bytes live in `AddressSpace::unique[u]`.
    /// When `None`, the page's bytes live in `AddressSpace::shared_bytes[slot]` (CoW / RO / exec / zero).
    unique_slot: Option<u32>,
    /// True when `AddressSpace::shared_bytes[slot]` holds an up-to-date `Rc<[u8; 4096]>`.
    /// Read-only pages keep `shared_valid = true` even after promoting a fast-load copy into `unique`
    /// so `code_page` and `fork` reuse the same `Rc` without copying or evicting `rtlb`.
    shared_valid: bool,
    shared: Option<Rc<RefCell<[u8; 4096]>>>,
    flags: u32,
    file_valid: Option<Rc<Cell<bool>>>,
    file_inode: Option<Rc<crate::fs::InodeLease>>,
    inherit: bool,
    /// For a private file page, the file and offset MADV_DONTNEED refills it from.
    origin: Option<Origin>,
    /// For a page loaded from a demand-paged file, where MADV_DONTNEED returns it to.
    lazy: Option<FileBacking>,
    /// When a demand-paged page that still equals its file was loaded (`AddressSpace::loads`); None
    /// once it may have been written. Such a page can be dropped and read from the file again.
    clean: Option<u64>,
}
/// Where a private file page came from. The lease keeps the inode's identity alive.
#[derive(Clone)]
struct Origin {
    _inode: Rc<crate::fs::InodeLease>,
    id: usize,
    offset: usize,
}
/// A discarded private file page to be read again from the file's current contents.
pub(crate) struct Refill {
    pub address: u64,
    pub id: usize,
    pub offset: usize,
}
impl Page {
    fn new(flags: u32, inherit: bool) -> Self {
        Self {
            unique_slot: None,
            shared_valid: true,
            shared: None,
            flags,
            file_valid: None,
            file_inode: None,
            inherit,
            origin: None,
            lazy: None,
            clean: None,
        }
    }
    fn clone_shared(&self) -> Self {
        Self {
            unique_slot: None,
            shared_valid: true,
            shared: self.shared.clone(),
            flags: self.flags,
            file_valid: self.file_valid.clone(),
            file_inode: self.file_inode.clone(),
            inherit: self.inherit,
            origin: self.origin.clone(),
            lazy: self.lazy.clone(),
            clean: self.clean,
        }
    }
}
thread_local! {
    static ZERO_PAGE: Rc<[u8; 4096]> = Rc::new([0; 4096]);
}
/// Untouched pages share one zero page; the first write copies it (`Rc::make_mut`).
fn zero_page() -> Rc<[u8; 4096]> {
    ZERO_PAGE.with(Rc::clone)
}

/// Mapped pages that have never needed their own contents: zero-filled anonymous memory with one
/// permission and inheritance, costing nothing however large. A page leaves its reserve when it is
/// written or must hold contents, and only such resident pages count against the budget.
///
/// A reserve with a file holds demand-paged contents instead: its pages read from the file when
/// first touched, and only then count against the budget.
#[derive(Clone)]
struct Reserve {
    end: u64,
    flags: u32,
    inherit: bool,
    file: Option<FileBacking>,
}
/// An immutable file behind a range of guest addresses.
#[derive(Clone)]
struct FileBacking {
    data: Rc<crate::fs::Data>,
    /// The address file offset 0 would have, so splitting a reserve keeps its offsets.
    start: u64,
}
const FILE_PAGE_CACHE_SIZE: usize = 512;
struct CachedFilePage {
    key: crate::fs::DataKey,
    offset: usize,
    bytes: Rc<[u8; 4096]>,
}
thread_local! {
    static FILE_PAGE_CACHE: RefCell<Box<[Option<CachedFilePage>; FILE_PAGE_CACHE_SIZE]>> =
        RefCell::new(Box::new(std::array::from_fn(|_| None)));
}

impl FileBacking {
    /// One page of the file; bytes past its end read as zero, as on Linux.
    /// Immutable file pages are cached per thread so repeated `execve` shares the same `Rc<[u8; 4096]>`.
    fn page(&self, key: u64, access: Access) -> Result<Rc<[u8; 4096]>, Error> {
        let offset = usize::try_from(key.wrapping_sub(self.start)).map_err(|_| Error::MemoryFault { address: key, access })?;
        if let Some((data_key, ptr_tag)) = self.data.cache_key() {
            let idx = ((ptr_tag >> 4).wrapping_mul(0x9e3779b97f4a7c15usize) ^ (offset >> 12)) & (FILE_PAGE_CACHE_SIZE - 1);
            if let Some(hit) = FILE_PAGE_CACHE.with(|cache| {
                let c = cache.borrow();
                c[idx].as_ref().filter(|e| e.offset == offset && e.key.matches(&self.data)).map(|e| e.bytes.clone())
            }) {
                return Ok(hit);
            }
            let mut bytes = [0; PAGE as usize];
            self.data.read_at(offset, &mut bytes).map_err(|_| Error::MemoryFault { address: key, access })?;
            let rc = Rc::new(bytes);
            FILE_PAGE_CACHE.with(|cache| {
                cache.borrow_mut()[idx] = Some(CachedFilePage { key: data_key, offset, bytes: rc.clone() });
            });
            return Ok(rc);
        }
        let mut bytes = [0; PAGE as usize];
        self.data.read_at(offset, &mut bytes).map_err(|_| Error::MemoryFault { address: key, access })?;
        Ok(Rc::new(bytes))
    }
}

const TLB_SIZE: usize = 1024;
const SLOT_TLB_SIZE: usize = 256;
/// Sentinel that never equals `(address >> 12)` (since guest addresses are < 2^48, `address >> 12 < 2^36`).
const TLB_EMPTY: u64 = u64::MAX;
const SLOT_TLB_EMPTY: (u64, u32) = (4, 0);
const TLB_SLOT_MASK: u64 = (1 << 24) - 1;

/// Software page table. Fork shares immutable pages until a guest write.
///
/// Hot private pages live in a flat contiguous `unique: Vec<[u8; 4096]>` arena so guest loads and
/// stores avoid `Page` struct access, `Rc` indirection, and `TLB_SHARED` branching. Inline 8 KiB
/// read (`rtlb`) and write (`wtlb`) direct-mapped caches live at offsets `0` and `0x2000` under
/// `#[repr(C)]`, packing `((key >> 12) << 24) | unique_slot` into one `u64` per entry.
#[repr(C)]
pub(crate) struct AddressSpace {
    /// Hot 8 KiB read TLB (offset 0): `((key >> 12) << 24) | unique_slot`.
    rtlb: [Cell<u64>; TLB_SIZE],
    /// Hot 8 KiB write TLB (offset 0x2000, unique writable non-exec only): `((key >> 12) << 24) | unique_slot`.
    wtlb: [Cell<u64>; TLB_SIZE],
    /// Contiguous flat arena for hot private pages (right after TLBs).
    unique: Vec<[u8; 4096]>,
    local_epoch: u64,
    has_reservation: bool,
    index: BTreeMap<u64, u32>,
    slots: Vec<Page>,
    /// Bytes for non-unique / shared / executable pages, parallel with `slots`.
    shared_bytes: Vec<Rc<[u8; 4096]>>,
    free: Vec<u32>,
    unique_free: Vec<u32>,
    /// Cold lookup cache for `Memory::read`/`write`/`check`: `(key, slot)`.
    slot_tlb: Box<[Cell<(u64, u32)>; SLOT_TLB_SIZE]>,
    /// Keyed by start address; never overlaps `index` or another reserve.
    reserved: BTreeMap<u64, Reserve>,
    /// Counts demand-paged pages loaded, to order and identify them.
    loads: u64,
    /// Loaded pages that may still be clean, oldest first, as (address, load). An entry whose page is
    /// gone, was loaded again or is no longer clean is stale and skipped.
    clean: VecDeque<(u64, u64)>,
    /// Pages loaded from this count on stay: the access that is loading them still needs them.
    keep: u64,
    /// A zero page per permission, standing in for reserved pages on reads.
    templates: Rc<[Page; 8]>,
    budget: usize,
    shared_epoch: Rc<Cell<u64>>,
    /// Changes whenever executable bytes or a page's mapping, permissions or sharing may have changed, so a
    /// cached code page (`Memory::code_page`) is current while it matches. Values are unique across spaces.
    code_generation: Rc<Cell<u64>>,
}
static CODE_GENERATION: AtomicU64 = AtomicU64::new(1);
fn next_code_generation() -> u64 {
    CODE_GENERATION.fetch_add(1, Ordering::Relaxed)
}
impl AddressSpace {
    pub fn new(budget: usize) -> Self {
        Self {
            rtlb: std::array::from_fn(|_| Cell::new(TLB_EMPTY)),
            wtlb: std::array::from_fn(|_| Cell::new(TLB_EMPTY)),
            unique: Vec::new(),
            local_epoch: 0,
            has_reservation: false,
            index: BTreeMap::new(),
            slots: Vec::new(),
            shared_bytes: Vec::new(),
            free: Vec::new(),
            unique_free: Vec::new(),
            slot_tlb: Box::new(std::array::from_fn(|_| Cell::new(SLOT_TLB_EMPTY))),
            reserved: BTreeMap::new(),
            loads: 0,
            clean: VecDeque::new(),
            keep: u64::MAX,
            templates: Rc::new(std::array::from_fn(|flags| Page::new(flags as u32, true))),
            budget,
            shared_epoch: Rc::new(Cell::new(0)),
            code_generation: Rc::new(Cell::new(next_code_generation())),
        }
    }
    #[inline]
    fn slot(&self, key: u64) -> Option<usize> {
        let entry = &self.slot_tlb[((key >> 12) as usize) & (SLOT_TLB_SIZE - 1)];
        let (cached, slot) = entry.get();
        if cached == key {
            return Some(slot as usize);
        }
        let slot = *self.index.get(&key)?;
        entry.set((key, slot));
        Some(slot as usize)
    }
    #[inline(always)]
    fn slot_bytes(&self, slot: usize) -> &[u8; 4096] {
        if let Some(u) = self.slots[slot].unique_slot { &self.unique[u as usize] } else { &self.shared_bytes[slot] }
    }
    fn alloc_unique(&mut self, bytes: [u8; 4096]) -> u32 {
        match self.unique_free.pop() {
            Some(u) => {
                self.unique[u as usize] = bytes;
                u
            }
            None => {
                let u = self.unique.len() as u32;
                self.unique.push(bytes);
                u
            }
        }
    }
    fn ensure_unique(&mut self, slot: usize) -> &mut [u8; 4096] {
        if let Some(u) = self.slots[slot].unique_slot {
            if self.slots[slot].shared_valid {
                self.shared_bytes[slot] = zero_page();
                self.slots[slot].shared_valid = false;
            }
            return &mut self.unique[u as usize];
        }
        let bytes = *self.shared_bytes[slot];
        let u = self.alloc_unique(bytes);
        self.shared_bytes[slot] = zero_page();
        self.slots[slot].shared_valid = false;
        self.slots[slot].unique_slot = Some(u);
        &mut self.unique[u as usize]
    }
    /// Promotes a readable private page into `unique` for zero-branch `rtlb` loads.
    /// Read-only pages keep `shared_bytes[slot]` valid so `code_page` and `fork` reuse it.
    fn ensure_read_unique(&mut self, slot: usize) -> u32 {
        if let Some(u) = self.slots[slot].unique_slot {
            return u;
        }
        let bytes = *self.shared_bytes[slot];
        let u = self.alloc_unique(bytes);
        self.slots[slot].unique_slot = Some(u);
        if self.slots[slot].flags & WRITE != 0 {
            self.shared_bytes[slot] = zero_page();
            self.slots[slot].shared_valid = false;
        }
        u
    }
    fn ensure_shared(&mut self, key: u64, slot: usize, evict_writable: bool) -> Rc<[u8; 4096]> {
        let writable = self.slots[slot].flags & WRITE != 0;
        if self.slots[slot].shared_valid {
            if evict_writable
                && writable
                && let Some(u) = self.slots[slot].unique_slot.take()
            {
                self.unique_free.push(u);
                self.disarm(key);
            }
            return self.shared_bytes[slot].clone();
        }
        let u = self.slots[slot].unique_slot.expect("non-shared page has unique slot");
        let rc = Rc::new(self.unique[u as usize]);
        self.shared_bytes[slot] = rc.clone();
        self.slots[slot].shared_valid = true;
        if evict_writable || writable {
            self.slots[slot].unique_slot = None;
            self.unique_free.push(u);
            self.disarm(key);
        }
        rc
    }
    /// Lets `load` and `store` use the page at `key`, as far as its state allows.
    fn arm(&mut self, key: u64) {
        let Some(slot) = self.slot(key) else {
            return;
        };
        let (flags, private) = {
            let page = &self.slots[slot];
            (page.flags, page.shared.is_none() && page.file_valid.is_none())
        };
        if !private {
            return;
        }
        let tlb_idx = ((key >> 12) as usize) & (TLB_SIZE - 1);
        let tag = (key >> 12) << 24;
        if flags & READ != 0 {
            let u = self.ensure_read_unique(slot);
            self.rtlb[tlb_idx].set(tag | u64::from(u));
            if flags & (WRITE | EXEC) == WRITE {
                self.wtlb[tlb_idx].set(tag | u64::from(u));
            }
        } else if flags & (WRITE | EXEC) == WRITE
            && let Some(u) = self.slots[slot].unique_slot
        {
            self.wtlb[tlb_idx].set(tag | u64::from(u));
        }
    }
    /// The page at `key` is about to change: `load` and `store` must not use it until `arm` looks again.
    fn disarm(&self, key: u64) {
        let tlb_idx = ((key >> 12) as usize) & (TLB_SIZE - 1);
        self.rtlb[tlb_idx].set(TLB_EMPTY);
        self.wtlb[tlb_idx].set(TLB_EMPTY);
    }
    fn flush_fast_tlb(&self) {
        for entry in self.rtlb.iter() {
            entry.set(TLB_EMPTY);
        }
        for entry in self.wtlb.iter() {
            entry.set(TLB_EMPTY);
        }
    }
    #[inline(always)]
    fn bump_local_epoch(&mut self) {
        self.local_epoch = self.local_epoch.wrapping_add(1);
        self.has_reservation = false;
    }
    #[inline(always)]
    fn bump_shared_epoch(&mut self) {
        self.shared_epoch.set(self.shared_epoch.get().wrapping_add(1));
        self.has_reservation = false;
    }
    /// Changes with every write to this space or to memory it shares (`Memory::epoch`).
    #[inline(always)]
    pub(crate) fn epoch(&self) -> u64 {
        self.local_epoch.wrapping_add(self.shared_epoch.get())
    }
    /// Marks that an exclusive monitor is active in this space and returns the current epoch.
    #[inline(always)]
    pub(crate) fn arm_reservation(&mut self) -> u64 {
        self.has_reservation = true;
        self.epoch()
    }
    /// `N` bytes at `address` when they lie in one armed readable page; None sends the caller to
    /// the full path (`Memory::read`), which also reports faults.
    #[inline(always)]
    pub(crate) fn load<const N: usize>(&self, address: u64) -> Option<[u8; N]> {
        let entry = self.rtlb[((address >> 12) as usize) & (TLB_SIZE - 1)].get();
        if (entry >> 24) != (address >> 12) {
            return None;
        }
        let offset = (address & (PAGE - 1)) as usize;
        let slot = (entry & TLB_SLOT_MASK) as usize;
        let page = self.unique.get(slot)?;
        // Keep the transfer fixed-width so the interpreter can inline a single host load.
        page[offset..].first_chunk::<N>().copied()
    }
    /// Returns the armed unique page containing `address` for hoisted-TLB micro-loops.
    #[inline(always)]
    pub(crate) fn read_page(&self, address: u64) -> Option<&[u8; 4096]> {
        let entry = self.rtlb[((address >> 12) as usize) & (TLB_SIZE - 1)].get();
        if (entry >> 24) != (address >> 12) {
            return None;
        }
        self.unique.get((entry & TLB_SLOT_MASK) as usize)
    }
    /// Returns the `unique` arena slot for an armed readable page containing `address`.
    #[inline(always)]
    pub(crate) fn rtlb_slot(&self, address: u64) -> Option<usize> {
        let entry = self.rtlb[((address >> 12) as usize) & (TLB_SIZE - 1)].get();
        if (entry >> 24) != (address >> 12) {
            return None;
        }
        let slot = (entry & TLB_SLOT_MASK) as usize;
        (slot < self.unique.len()).then_some(slot)
    }
    /// Returns the `unique` arena slot for an armed writable (non-exec) page containing `address`.
    #[inline(always)]
    pub(crate) fn wtlb_slot(&self, address: u64) -> Option<usize> {
        let entry = self.wtlb[((address >> 12) as usize) & (TLB_SIZE - 1)].get();
        if (entry >> 24) != (address >> 12) {
            return None;
        }
        let slot = (entry & TLB_SLOT_MASK) as usize;
        (slot < self.unique.len()).then_some(slot)
    }
    /// Records a write to `unique` for exclusive-monitor invalidation.
    #[inline(always)]
    pub(crate) fn note_write(&mut self) {
        if self.has_reservation {
            self.local_epoch = self.local_epoch.wrapping_add(1);
            self.has_reservation = false;
        }
    }
    /// Direct access to the `unique` page arena for hoisted-TLB micro-loops (slots already validated).
    #[inline(always)]
    pub(crate) fn unique_mut(&mut self) -> &mut [[u8; 4096]] {
        &mut self.unique
    }
    /// Stores `bytes` at `address` when they lie in one armed unique writable page; false sends
    /// the caller to the full path (`Memory::write`) without having written.
    #[inline(always)]
    pub(crate) fn store<const N: usize>(&mut self, address: u64, bytes: [u8; N]) -> bool {
        let entry = self.wtlb[((address >> 12) as usize) & (TLB_SIZE - 1)].get();
        if (entry >> 24) != (address >> 12) {
            return false;
        }
        let offset = (address & (PAGE - 1)) as usize;
        let u_slot = (entry & TLB_SLOT_MASK) as usize;
        let Some(dst) = self.unique.get_mut(u_slot).and_then(|page| page[offset..].first_chunk_mut::<N>()) else {
            return false;
        };
        *dst = bytes;
        if self.has_reservation {
            self.local_epoch = self.local_epoch.wrapping_add(1);
            self.has_reservation = false;
        }
        true
    }
    #[inline]
    fn page(&self, key: u64) -> Option<&Page> {
        match self.slot(key) {
            Some(slot) => Some(&self.slots[slot]),
            // A demand-paged page has no contents yet: `Memory` loads it on the resulting fault.
            None => self
                .reserve_at(key)
                .filter(|(_, reserve)| reserve.file.is_none())
                .map(|(_, reserve)| &self.templates[reserve.flags as usize & 7]),
        }
    }
    fn reserve_at(&self, key: u64) -> Option<(u64, &Reserve)> {
        self.reserved.range(..=key).next_back().filter(|(_, reserve)| reserve.end > key).map(|(start, reserve)| (*start, reserve))
    }
    /// Removes reserve coverage of [start, end), returning the removed pieces.
    fn cut_reserves(&mut self, start: u64, end: u64) -> Vec<(u64, Reserve)> {
        let overlapping: Vec<(u64, Reserve)> = self
            .reserved
            .range(..end)
            .rev()
            .take_while(|(_, reserve)| reserve.end > start)
            .map(|(at, reserve)| (*at, reserve.clone()))
            .collect();
        let mut removed = Vec::new();
        for (at, reserve) in overlapping {
            self.reserved.remove(&at);
            if at < start {
                self.reserved.insert(at, Reserve { end: start, ..reserve.clone() });
            }
            if reserve.end > end {
                self.reserved.insert(end, reserve.clone());
            }
            removed.push((at.max(start), Reserve { end: reserve.end.min(end), ..reserve }));
        }
        removed
    }
    /// Pages mapped in [start, end), resident or reserved.
    fn mapped(&self, start: u64, end: u64) -> u64 {
        let reserved: u64 = self
            .reserved
            .range(..end)
            .rev()
            .take_while(|(_, reserve)| reserve.end > start)
            .map(|(at, reserve)| (reserve.end.min(end) - (*at).max(start)) / PAGE)
            .sum();
        self.index.range(start..end).count() as u64 + reserved
    }
    fn is_clean(&self, key: u64, load: u64) -> bool {
        self.index.get(&key).is_some_and(|&slot| {
            let page = &self.slots[slot as usize];
            page.clean == Some(load) && page.shared.is_none()
        })
    }
    /// Whether `bytes` more fit the budget, counting the clean file pages that could make room.
    fn fits(&self, bytes: usize) -> bool {
        let wanted = self.allocated().saturating_add(bytes);
        if wanted <= self.budget {
            return true;
        }
        let pages = (wanted - self.budget).div_ceil(PAGE as usize);
        self.clean.iter().filter(|(key, load)| *load < self.keep && self.is_clean(*key, *load)).take(pages).count() == pages
    }
    /// Returns up to `bytes` of clean demand-paged pages to their reserves, oldest first, as Linux
    /// drops page cache under pressure. Returns the bytes released.
    fn reclaim(&mut self, bytes: usize) -> usize {
        let mut released = 0;
        while released < bytes {
            let Some(&(key, load)) = self.clean.front().filter(|(_, load)| *load < self.keep) else {
                break;
            };
            self.clean.pop_front();
            if !self.is_clean(key, load) {
                continue;
            }
            let page = &self.slots[self.index[&key] as usize];
            let reserve = Reserve { end: key + PAGE, flags: page.flags, inherit: page.inherit, file: page.lazy.clone() };
            // The page reads the same when it returns, so cached code and reservations stay valid.
            self.remove_page(key);
            self.slot_tlb[((key >> 12) as usize) & (SLOT_TLB_SIZE - 1)].set(SLOT_TLB_EMPTY);
            self.reserved.insert(key, reserve);
            released += PAGE as usize;
        }
        released
    }
    /// Makes `bytes` fit the budget, reclaiming clean file pages if it must.
    fn make_room(&mut self, bytes: usize) -> Result<(), Error> {
        let excess = self.allocated().saturating_add(bytes).saturating_sub(self.budget);
        if excess > self.reclaim(excess) {
            return Err(Error::Limit("memory budget"));
        }
        Ok(())
    }
    /// Gives a reserved page its own (zero) contents, charging it to the budget.
    fn materialize(&mut self, key: u64) -> Result<(), Error> {
        if self.index.contains_key(&key) {
            return Ok(());
        }
        if self.reserve_at(key).is_none() {
            return Ok(());
        }
        self.make_room(PAGE as usize)?;
        let Some((_, reserve)) = self.reserve_at(key) else {
            return Ok(());
        };
        let mut page = Page::new(reserve.flags, reserve.inherit);
        let bytes = if let Some(file) = &reserve.file {
            page.lazy = Some(file.clone());
            page.clean = (reserve.flags & WRITE == 0).then_some(self.loads);
            file.page(key, Access::Read)?
        } else {
            zero_page()
        };
        if let Some(load) = page.clean {
            self.clean.push_back((key, load));
        }
        if page.lazy.is_some() {
            self.loads += 1;
        }
        self.cut_reserves(key, key + PAGE);
        self.insert_page(key, page, bytes);
        Ok(())
    }
    /// Loads the demand-paged page holding `address`; false when there is none to load.
    fn fault_in(&mut self, address: u64) -> Result<bool, Error> {
        let key = address & !(PAGE - 1);
        if self.index.contains_key(&key) || self.reserve_at(key).is_none_or(|(_, reserve)| reserve.file.is_none()) {
            return Ok(false);
        }
        self.materialize(key)?;
        Ok(true)
    }
    fn materialize_range(&mut self, start: u64, end: u64) -> Result<(), Error> {
        let pieces = loop {
            let pieces: Vec<(u64, u64)> = self
                .reserved
                .range(..end)
                .rev()
                .take_while(|(_, reserve)| reserve.end > start)
                .map(|(at, reserve)| ((*at).max(start), reserve.end.min(end)))
                .collect();
            let bytes: u64 = pieces.iter().map(|(from, to)| to - from).sum();
            if self.allocated() + bytes as usize <= self.budget {
                break pieces;
            }
            // Making room can drop pages of this very range: look again at what is missing.
            self.make_room(bytes as usize)?;
        };
        for (from, to) in pieces {
            for key in (from..to).step_by(PAGE as usize) {
                self.materialize(key)?;
            }
        }
        Ok(())
    }
    #[inline]
    fn page_mut(&mut self, key: u64) -> Option<&mut Page> {
        let slot = self.slot(key)?;
        self.disarm(key);
        Some(&mut self.slots[slot])
    }
    fn code_changed(&self) {
        self.code_generation.set(next_code_generation());
    }
    fn flush_tlb(&self) {
        self.flush_fast_tlb();
        for entry in self.slot_tlb.iter() {
            entry.set(SLOT_TLB_EMPTY);
        }
    }
    fn insert_page(&mut self, key: u64, page: Page, bytes: Rc<[u8; 4096]>) {
        self.disarm(key);
        if let Some(&slot) = self.index.get(&key) {
            if let Some(u) = self.slots[slot as usize].unique_slot.take() {
                self.unique_free.push(u);
            }
            self.slots[slot as usize] = page;
            self.shared_bytes[slot as usize] = bytes;
            return;
        }
        let slot = match self.free.pop() {
            Some(slot) => {
                self.slots[slot as usize] = page;
                self.shared_bytes[slot as usize] = bytes;
                slot
            }
            None => {
                self.slots.push(page);
                self.shared_bytes.push(bytes);
                (self.slots.len() - 1) as u32
            }
        };
        self.index.insert(key, slot);
    }
    fn remove_page(&mut self, key: u64) {
        self.disarm(key);
        if let Some(slot) = self.index.remove(&key) {
            if let Some(u) = self.slots[slot as usize].unique_slot.take() {
                self.unique_free.push(u);
            }
            // Drop the page's data now; the slot is reused by a later mapping.
            self.slots[slot as usize] = Page::new(0, false);
            self.shared_bytes[slot as usize] = zero_page();
            self.free.push(slot);
        }
    }
    fn pages_in(&self, start: u64, end: u64) -> impl Iterator<Item = (u64, &Page)> {
        self.index.range(start..end).map(|(key, slot)| (*key, &self.slots[*slot as usize]))
    }
    fn pages_in_mut(&mut self, start: u64, end: u64) -> impl Iterator<Item = &mut Page> {
        self.flush_tlb();
        let slots: Vec<u32> = self.index.range(start..end).map(|(_, slot)| *slot).collect();
        let pages = &mut self.slots;
        // Distinct keys have distinct slots, so each page is yielded once.
        let mut wanted = vec![false; pages.len()];
        for slot in &slots {
            wanted[*slot as usize] = true;
        }
        pages.iter_mut().enumerate().filter(move |(slot, _)| wanted[*slot]).map(|(_, page)| page)
    }
    pub fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
    }
    pub fn allocated(&self) -> usize {
        self.index.len() * PAGE as usize
    }
    fn range(address: u64, size: u64) -> Result<(u64, u64), Error> {
        let end = address
            .checked_add(size)
            .filter(|n| *n <= ADDRESS_END)
            .and_then(|n| n.checked_add(PAGE - 1))
            .ok_or(Error::InvalidElf("memory range overflow"))?
            & !(PAGE - 1);
        Ok((address & !(PAGE - 1), end))
    }
    pub fn map(&mut self, address: u64, size: u64, flags: u32, initial: &[u8]) -> Result<(), Error> {
        if initial.len() as u64 > size {
            return Err(Error::InvalidElf("segment file size exceeds memory size"));
        }
        // Loaded images must fit the budget outright, whatever their permissions.
        if !usize::try_from(size).is_ok_and(|size| self.fits(size)) {
            return Err(Error::Limit("memory budget"));
        }
        self.map_pages(address, size, flags, false, true)?;
        self.initialize(address, initial)
    }
    /// Maps zero-filled pages as a reserve. Like Linux's heuristic overcommit, a charged writable
    /// mapping larger than the remaining budget is refused; anything else, including MAP_NORESERVE
    /// (`charge` false), is charged only when touched.
    pub fn map_pages(&mut self, address: u64, size: u64, flags: u32, replace: bool, charge: bool) -> Result<(), Error> {
        if size == 0 {
            return Ok(());
        }
        let (start, end) = Self::range(address, size)?;
        if !replace && self.mapped(start, end) != 0 {
            return Err(Error::InvalidElf("overlapping memory regions"));
        }
        let replaced = self.index.range(start..end).count() * PAGE as usize;
        if charge && flags & WRITE != 0 && !self.fits(((end - start) as usize).saturating_sub(replaced)) {
            return Err(Error::Limit("memory budget"));
        }
        self.bump_local_epoch();
        self.code_changed();
        let keys: Vec<_> = self.index.range(start..end).map(|(key, _)| *key).collect();
        for key in keys {
            self.remove_page(key);
        }
        self.flush_tlb();
        self.cut_reserves(start, end);
        self.reserved.insert(start, Reserve { end, flags, inherit: true, file: None });
        Ok(())
    }
    pub fn unmap(&mut self, address: u64, size: u64) -> Result<(), Error> {
        if size == 0 {
            return Ok(());
        }
        self.bump_local_epoch();
        self.code_changed();
        let (start, end) = Self::range(address, size)?;
        // Iterate only existing pages: a huge unmapped range must not cause a huge loop.
        let keys: Vec<_> = self.index.range(start..end).map(|(key, _)| *key).collect();
        for key in keys {
            self.remove_page(key);
        }
        self.cut_reserves(start, end);
        // Freed slots can be reused by later mappings: drop every cached translation.
        self.flush_tlb();
        Ok(())
    }
    pub fn protect(&mut self, address: u64, size: u64, flags: u32) -> Result<(), Error> {
        if size == 0 {
            return Ok(());
        }
        self.bump_local_epoch();
        let (start, end) = Self::range(address, size)?;
        if (end - start) / PAGE != self.mapped(start, end) {
            return Err(Error::MemoryFault { address, access: Access::Write });
        }
        if flags & WRITE != 0 && self.pages_in(start, end).any(|(_, page)| page.file_valid.is_some()) {
            return Err(Error::UnsupportedElf("writable shared file mappings"));
        }
        self.code_changed();
        let slots: Vec<usize> = self.index.range(start..end).map(|(_, &slot)| slot as usize).collect();
        self.flush_tlb();
        for slot in slots {
            let page = &mut self.slots[slot];
            page.flags = flags;
            if flags & WRITE != 0 {
                page.clean = None;
            }
            if flags & WRITE != 0 && page.unique_slot.is_some() && page.shared_valid {
                page.shared_valid = false;
                self.shared_bytes[slot] = zero_page();
            }
        }
        for (at, reserve) in self.cut_reserves(start, end) {
            self.reserved.insert(at, Reserve { flags, ..reserve });
        }
        Ok(())
    }
    pub fn vacant(&self, address: u64, size: u64) -> bool {
        Self::range(address, size).is_ok_and(|(start, end)| self.mapped(start, end) == 0)
    }
    pub fn check(&self, address: u64, size: usize, access: Access) -> Result<(), Error> {
        if size == 0 {
            return Ok(());
        }
        let end = address.checked_add(size as u64).filter(|end| *end <= ADDRESS_END).ok_or(Error::MemoryFault { address, access })?;
        let flag = match access {
            Access::Read => READ,
            Access::Write => WRITE,
            Access::Execute => EXEC,
        };
        let mut at = address;
        while at < end {
            let key = at & !(PAGE - 1);
            if self.page(key).is_none_or(|p| p.flags & flag == 0 || p.file_valid.as_ref().is_some_and(|valid| !valid.get())) {
                return Err(Error::MemoryFault { address: at, access });
            }
            at = (key + PAGE).min(end);
        }
        Ok(())
    }
    /// The common case inline: 1, 2, 4 or 8 bytes in one private page. Everything else, including
    /// faults, goes through `read_slow`.
    #[inline(always)]
    pub fn read(&self, address: u64, size: usize, access: Access) -> Result<u64, Error> {
        let offset = (address % PAGE) as usize;
        if matches!(size, 1 | 2 | 4 | 8) && offset + size <= PAGE as usize {
            let flag = match access {
                Access::Read => READ,
                Access::Write => WRITE,
                Access::Execute => EXEC,
            };
            if let Some(slot) = self.slot(address & !(PAGE - 1)) {
                let page = &self.slots[slot];
                if page.flags & flag != 0 && page.shared.is_none() && page.file_valid.is_none() {
                    return Ok(load(&self.slot_bytes(slot)[..], offset, size));
                }
            }
        }
        self.read_slow(address, size, access)
    }
    #[cold]
    #[inline(never)]
    fn read_slow(&self, address: u64, size: usize, access: Access) -> Result<u64, Error> {
        if size > 8 {
            return Err(Error::InvalidElf("word read width"));
        }
        if size == 0 {
            return Ok(0);
        }
        let offset = (address % PAGE) as usize;
        if offset + size <= PAGE as usize {
            let flag = match access {
                Access::Read => READ,
                Access::Write => WRITE,
                Access::Execute => EXEC,
            };
            let key = address & !(PAGE - 1);
            if let Some(slot) = self.slot(key) {
                let page = &self.slots[slot];
                if page.flags & flag == 0 || page.file_valid.as_ref().is_some_and(|valid| !valid.get()) {
                    return Err(Error::MemoryFault { address, access });
                }
                if let Some(shared) = &page.shared {
                    return Ok(load(&shared.borrow()[..], offset, size));
                }
                return Ok(load(&self.slot_bytes(slot)[..], offset, size));
            }
            let Some((_, reserve)) = self.reserve_at(key).filter(|(_, r)| r.file.is_none() && r.flags & flag != 0) else {
                return Err(Error::MemoryFault { address, access });
            };
            let _ = reserve;
            return Ok(0);
        }
        self.check(address, size, access)?;
        let mut value = 0;
        for offset in 0..size {
            let at = address + offset as u64;
            let key = at & !(PAGE - 1);
            let byte = if let Some(slot) = self.slot(key) {
                let page = &self.slots[slot];
                if let Some(shared) = &page.shared {
                    shared.borrow()[(at % PAGE) as usize]
                } else {
                    self.slot_bytes(slot)[(at % PAGE) as usize]
                }
            } else {
                0
            };
            value |= u64::from(byte) << (offset * 8);
        }
        Ok(value)
    }
    /// The common case inline: 1, 2, 4 or 8 bytes in one private, non-executable page.
    #[inline(always)]
    pub fn write(&mut self, address: u64, size: usize, value: u64) -> Result<(), Error> {
        let offset = (address % PAGE) as usize;
        let key = address & !(PAGE - 1);
        if matches!(size, 1 | 2 | 4 | 8)
            && offset + size <= PAGE as usize
            && let Some(slot) = self.slot(key)
        {
            let page = &self.slots[slot];
            if page.flags & (WRITE | EXEC) == WRITE && page.shared.is_none() && page.file_valid.is_none() {
                let buf = self.ensure_unique(slot);
                store(&mut buf[..], offset, size, value);
                self.bump_local_epoch();
                return Ok(());
            }
        }
        self.write_slow(address, size, value)
    }
    #[cold]
    #[inline(never)]
    fn write_slow(&mut self, address: u64, size: usize, value: u64) -> Result<(), Error> {
        let offset = (address % PAGE) as usize;
        if matches!(size, 1 | 2 | 4 | 8) && offset + size <= PAGE as usize {
            let key = address & !(PAGE - 1);
            // One page: a single lookup, permission check and fixed-size store.
            if self.page(key).is_some_and(|page| page.flags & WRITE != 0) {
                self.materialize(key)?;
            }
            let Some(slot) = self.slot(key) else {
                return Err(Error::MemoryFault { address, access: Access::Write });
            };
            let page = &self.slots[slot];
            if page.flags & WRITE == 0 || page.file_valid.as_ref().is_some_and(|valid| !valid.get()) {
                return Err(Error::MemoryFault { address, access: Access::Write });
            }
            self.disarm(key);
            let executable = page.flags & EXEC != 0;
            if let Some(shared) = page.shared.clone() {
                store(&mut shared.borrow_mut()[..], offset, size, value);
                self.bump_shared_epoch();
            } else {
                let buf = self.ensure_unique(slot);
                store(&mut buf[..], offset, size, value);
                self.bump_local_epoch();
            }
            if executable {
                self.code_changed();
            }
            return Ok(());
        }
        self.write_bytes(address, &value.to_le_bytes()[..size])
    }
    /// A SIMD register load of 1, 2, 4, 8 or 16 bytes without allocating.
    pub fn read_vector(&self, address: u64, size: usize) -> Result<u128, Error> {
        if size <= 8 {
            return self.read(address, size, Access::Read).map(u128::from);
        }
        // Reads have no side effects, so failing on the second half leaves nothing behind.
        let low = self.read(address, 8, Access::Read)?;
        let high = self.read(address.wrapping_add(8), 8, Access::Read)?;
        Ok(u128::from(low) | u128::from(high) << 64)
    }
    /// A SIMD register store of 1, 2, 4, 8 or 16 bytes: all of it or, on a fault, none.
    pub fn write_vector(&mut self, address: u64, size: usize, value: u128) -> Result<(), Error> {
        if size <= 8 {
            return self.write(address, size, value as u64);
        }
        // Within one page both halves share its permissions; across pages check both first.
        if address % PAGE + 16 > PAGE {
            self.check(address, 16, Access::Write)?;
        }
        self.write(address, 8, value as u64)?;
        self.write(address.wrapping_add(8), 8, (value >> 64) as u64)
    }
    pub fn write_bytes(&mut self, address: u64, bytes: &[u8]) -> Result<(), Error> {
        self.check(address, bytes.len(), Access::Write)?;
        self.initialize(address, bytes)
    }
    /// Zeroes `len` bytes in guest memory without allocating a host zero buffer.
    pub fn zero_bytes(&mut self, mut address: u64, mut len: usize) -> Result<(), Error> {
        self.check(address, len, Access::Write)?;
        if len == 0 {
            return Ok(());
        }
        if let Some(end) = address.checked_add(len as u64) {
            self.materialize_range(address & !(PAGE - 1), end.next_multiple_of(PAGE))?;
        }
        self.bump_local_epoch();
        while len != 0 {
            let offset = (address % PAGE) as usize;
            let chunk = len.min(PAGE as usize - offset);
            let key = address & !(PAGE - 1);
            let slot = self.slot(key).expect("validated mapping");
            self.disarm(key);
            let executable = self.slots[slot].flags & EXEC != 0;
            if let Some(shared) = self.slots[slot].shared.clone() {
                shared.borrow_mut()[offset..offset + chunk].fill(0);
                self.bump_shared_epoch();
            } else {
                self.ensure_unique(slot)[offset..offset + chunk].fill(0);
            }
            if executable {
                self.code_changed();
            }
            len -= chunk;
            address += chunk as u64;
        }
        Ok(())
    }
    fn initialize(&mut self, mut address: u64, mut bytes: &[u8]) -> Result<(), Error> {
        if let Some(end) = address.checked_add(bytes.len() as u64).filter(|_| !bytes.is_empty()) {
            self.materialize_range(address & !(PAGE - 1), end.next_multiple_of(PAGE))?;
        }
        self.bump_local_epoch();
        while !bytes.is_empty() {
            let offset = (address % PAGE) as usize;
            let len = bytes.len().min(PAGE as usize - offset);
            let key = address & !(PAGE - 1);
            let slot = self.slot(key).expect("validated mapping");
            self.disarm(key);
            let executable = self.slots[slot].flags & EXEC != 0;
            if let Some(shared) = self.slots[slot].shared.clone() {
                shared.borrow_mut()[offset..offset + len].copy_from_slice(&bytes[..len]);
                self.bump_shared_epoch();
            } else {
                self.ensure_unique(slot)[offset..offset + len].copy_from_slice(&bytes[..len]);
            }
            if executable {
                self.code_changed();
            }
            bytes = &bytes[len..];
            address += len as u64;
        }
        Ok(())
    }
    pub fn append(&self, mut address: u64, size: usize, out: &mut Vec<u8>) -> Result<(), Error> {
        self.check(address, size, Access::Read)?;
        let mut remaining = size;
        while remaining != 0 {
            let offset = (address % PAGE) as usize;
            let len = remaining.min(PAGE as usize - offset);
            let key = address & !(PAGE - 1);
            if let Some(slot) = self.slot(key) {
                let page = &self.slots[slot];
                if let Some(shared) = &page.shared {
                    out.extend_from_slice(&shared.borrow()[offset..offset + len]);
                } else {
                    out.extend_from_slice(&self.slot_bytes(slot)[offset..offset + len]);
                }
            } else {
                out.resize(out.len() + len, 0);
            }
            address += len as u64;
            remaining -= len;
        }
        Ok(())
    }
    pub fn bytes(&self, address: u64, len: usize) -> Result<Vec<u8>, Error> {
        self.check(address, len, Access::Read)?;
        if len > self.budget {
            return Err(Error::Limit("memory read budget"));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(len).map_err(|_| Error::Limit("host allocation"))?;
        self.append(address, len, &mut out)?;
        Ok(out)
    }
    pub fn append_deque(&self, mut address: u64, size: usize, out: &mut std::collections::VecDeque<u8>) -> Result<(), Error> {
        self.check(address, size, Access::Read)?;
        let mut remaining = size;
        while remaining != 0 {
            let offset = (address % PAGE) as usize;
            let len = remaining.min(PAGE as usize - offset);
            let key = address & !(PAGE - 1);
            if let Some(slot) = self.slot(key) {
                let page = &self.slots[slot];
                if let Some(shared) = &page.shared {
                    out.extend(&shared.borrow()[offset..offset + len]);
                } else {
                    out.extend(&self.slot_bytes(slot)[offset..offset + len]);
                }
            } else {
                out.extend(std::iter::repeat_n(0u8, len));
            }
            address += len as u64;
            remaining -= len;
        }
        Ok(())
    }
    pub fn cstring(&self, mut address: u64, limit: u64) -> Result<String, Error> {
        let mut bytes = Vec::new();
        let mut remaining = limit as usize;
        while remaining != 0 {
            if address >= ADDRESS_END {
                return Err(Error::MemoryFault { address, access: Access::Read });
            }
            let offset = (address % PAGE) as usize;
            let chunk = remaining.min(PAGE as usize - offset);
            let key = address & !(PAGE - 1);
            let found = if let Some(slot) = self.slot(key) {
                let page = &self.slots[slot];
                if page.flags & READ == 0 || page.file_valid.as_ref().is_some_and(|v| !v.get()) {
                    return Err(Error::MemoryFault { address, access: Access::Read });
                }
                if let Some(shared) = &page.shared {
                    let borrow = shared.borrow();
                    let slice = &borrow[offset..offset + chunk];
                    if let Some(pos) = slice.iter().position(|&b| b == 0) {
                        bytes.extend_from_slice(&slice[..pos]);
                        true
                    } else {
                        bytes.extend_from_slice(slice);
                        false
                    }
                } else {
                    let slice = &self.slot_bytes(slot)[offset..offset + chunk];
                    if let Some(pos) = slice.iter().position(|&b| b == 0) {
                        bytes.extend_from_slice(&slice[..pos]);
                        true
                    } else {
                        bytes.extend_from_slice(slice);
                        false
                    }
                }
            } else {
                if self.reserve_at(key).is_none_or(|(_, r)| r.file.is_some() || r.flags & READ == 0) {
                    return Err(Error::MemoryFault { address, access: Access::Read });
                }
                true
            };
            if found {
                return String::from_utf8(bytes).map_err(|_| Error::UnsupportedElf("non-UTF8 guest path"));
            }
            remaining -= chunk;
            address = address.checked_add(chunk as u64).ok_or(Error::Limit("string address"))?;
        }
        Err(Error::Limit("guest string"))
    }
}
/// Little-endian load of 1, 2, 4 or 8 bytes (or fewer, via the generic path) at `offset`.
#[inline(always)]
fn load(bytes: &[u8], offset: usize, size: usize) -> u64 {
    match size {
        1 => u64::from(bytes[offset]),
        2 => u64::from(u16::from_le_bytes(*<&[u8; 2]>::try_from(&bytes[offset..offset + 2]).unwrap())),
        4 => u64::from(u32::from_le_bytes(*<&[u8; 4]>::try_from(&bytes[offset..offset + 4]).unwrap())),
        8 => u64::from_le_bytes(*<&[u8; 8]>::try_from(&bytes[offset..offset + 8]).unwrap()),
        _ => {
            let mut word = [0; 8];
            word[..size].copy_from_slice(&bytes[offset..offset + size]);
            u64::from_le_bytes(word)
        }
    }
}
#[inline(always)]
fn store(bytes: &mut [u8], offset: usize, size: usize, value: u64) {
    match size {
        1 => bytes[offset] = value as u8,
        // Fixed-size array stores, not copy_from_slice: size-optimized builds leave that a memcpy call.
        2 => *<&mut [u8; 2]>::try_from(&mut bytes[offset..offset + 2]).unwrap() = (value as u16).to_le_bytes(),
        4 => *<&mut [u8; 4]>::try_from(&mut bytes[offset..offset + 4]).unwrap() = (value as u32).to_le_bytes(),
        _ => *<&mut [u8; 8]>::try_from(&mut bytes[offset..offset + 8]).unwrap() = value.to_le_bytes(),
    }
}
/// Threads share an address space; fork explicitly creates copy-on-write pages.
#[derive(Clone)]
pub(crate) struct Memory(Rc<RefCell<AddressSpace>>, Rc<Cell<u64>>);
impl Memory {
    fn from_space(space: AddressSpace) -> Self {
        let code_generation = space.code_generation.clone();
        Self(Rc::new(RefCell::new(space)), code_generation)
    }
    pub fn new(budget: usize) -> Self {
        Self::from_space(AddressSpace::new(budget))
    }
    /// See `AddressSpace::code_generation`; read without borrowing the space.
    #[inline]
    pub fn code_generation(&self) -> u64 {
        self.1.get()
    }
    /// The address space itself, for a stretch of `AddressSpace::load` and `store` calls. Nothing
    /// else can use this `Memory` (or one sharing its space) while it is held.
    pub fn space(&self) -> std::cell::RefMut<'_, AddressSpace> {
        self.0.borrow_mut()
    }
    /// The bytes of an executable private page, for the instruction cache; None for anything else
    /// (unmapped, not executable, shared or file-backed), which instruction fetch then reads normally.
    pub fn code_page(&self, key: u64) -> Option<Rc<[u8; 4096]>> {
        let mut space = self.0.borrow_mut();
        let slot = match space.slot(key) {
            Some(slot) => slot,
            None => {
                if space.reserve_at(key).is_some_and(|(_, r)| r.file.is_some() && r.flags & EXEC != 0) {
                    space.materialize(key).ok()?;
                    space.slot(key)?
                } else {
                    return None;
                }
            }
        };
        let page = &space.slots[slot];
        if page.flags & EXEC != 0 && page.shared.is_none() && page.file_valid.is_none() {
            Some(space.ensure_shared(key, slot, false))
        } else {
            None
        }
    }
    pub fn fork(&self) -> Self {
        let mut parent = self.0.borrow_mut();
        let mut space = AddressSpace::new(parent.budget);
        space.shared_epoch = parent.shared_epoch.clone();
        space.reserved =
            parent.reserved.iter().filter(|(_, reserve)| reserve.inherit).map(|(at, reserve)| (*at, reserve.clone())).collect();
        space.loads = parent.loads;
        space.clean = parent.clean.clone();
        let keys: Vec<(u64, usize)> = parent.index.iter().map(|(&key, &slot)| (key, slot as usize)).collect();
        for (key, slot) in keys {
            if parent.slots[slot].inherit {
                let bytes = parent.ensure_shared(key, slot, true);
                let page = parent.slots[slot].clone_shared();
                space.insert_page(key, page, bytes);
            }
        }
        Self::from_space(space)
    }
    pub fn fork_allocated(&self) -> usize {
        let space = self.0.borrow();
        space.index.values().filter(|slot| space.slots[**slot as usize].inherit).count() * PAGE as usize
    }
    pub fn advise_inheritance(&mut self, address: u64, size: u64, inherit: Option<bool>) -> Result<(), Error> {
        if size == 0 {
            return Ok(());
        }
        let (start, end) = AddressSpace::range(address, size)?;
        let mut space = self.0.borrow_mut();
        if (end - start) / PAGE != space.mapped(start, end) {
            return Err(Error::MemoryFault { address, access: Access::Read });
        }
        if let Some(inherit) = inherit {
            for page in space.pages_in_mut(start, end) {
                page.inherit = inherit;
            }
            for (at, reserve) in space.cut_reserves(start, end) {
                space.reserved.insert(at, Reserve { inherit, ..reserve });
            }
        }
        Ok(())
    }
    /// Records the file and offset of private file pages, for `discard`.
    pub fn set_origin(&mut self, address: u64, size: u64, id: usize, offset: usize, inode: Rc<crate::fs::InodeLease>) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        space.materialize_range(address, address + size)?;
        for key in (address..address + size).step_by(PAGE as usize) {
            let page = space.page_mut(key).expect("materialized above");
            page.origin = Some(Origin { _inode: inode.clone(), id, offset: offset + (key - address) as usize });
        }
        Ok(())
    }
    /// Writes a refilled private file page, whatever its permissions (as a page fault would fill it).
    pub fn refill(&mut self, address: u64, bytes: &[u8; 4096]) {
        let mut space = self.0.borrow_mut();
        if let Some(slot) = space.slot(address) {
            space.disarm(address);
            if let Some(u) = space.slots[slot].unique_slot.take() {
                space.unique_free.push(u);
            }
            let executable = space.slots[slot].flags & EXEC != 0;
            space.slots[slot].shared_valid = true;
            space.shared_bytes[slot] = Rc::new(*bytes);
            if executable {
                space.code_changed();
            }
        }
    }
    /// MADV_DONTNEED, or MADV_FREE with `anonymous_only`: private anonymous pages read back as zero,
    /// shared pages keep their contents as Linux refills them from the shared object, and private file
    /// pages are returned for the caller to refill from the file's current contents. MADV_FREE applies
    /// only to private anonymous memory, as on Linux.
    pub fn discard(&mut self, address: u64, size: u64, anonymous_only: bool) -> Result<Vec<Refill>, Error> {
        if size == 0 {
            return Ok(Vec::new());
        }
        let (start, end) = AddressSpace::range(address, size)?;
        let mut space = self.0.borrow_mut();
        if (end - start) / PAGE != space.mapped(start, end) {
            return Err(Error::MemoryFault { address, access: Access::Write });
        }
        let file_reserve =
            space.reserved.range(..end).rev().take_while(|(_, reserve)| reserve.end > start).any(|(_, reserve)| reserve.file.is_some());
        if anonymous_only
            && (file_reserve
                || space.pages_in(start, end).any(|(_, page)| page.shared.is_some() || page.origin.is_some() || page.lazy.is_some()))
        {
            return Err(Error::UnsupportedElf("MADV_FREE outside private anonymous memory"));
        }
        space.bump_local_epoch();
        space.code_changed();
        // Private anonymous and demand-paged pages return to a reserve, releasing their budget;
        // other file pages revert.
        let released: Vec<(u64, u32, bool, Option<FileBacking>)> = space
            .pages_in(start, end)
            .filter(|(_, page)| page.shared.is_none() && page.origin.is_none())
            .map(|(key, page)| (key, page.flags, page.inherit, page.lazy.clone()))
            .collect();
        for (key, flags, inherit, file) in released {
            space.remove_page(key);
            space.reserved.insert(key, Reserve { end: key + PAGE, flags, inherit, file });
        }
        space.flush_tlb();
        let refills = space
            .pages_in(start, end)
            .filter_map(|(key, page)| page.origin.as_ref().map(|origin| Refill { address: key, id: origin.id, offset: origin.offset }))
            .collect();
        Ok(refills)
    }
    pub fn share_pages(&mut self, address: u64, size: u64) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        space.materialize_range(address, address + size)?;
        space.code_changed();
        space.flush_tlb();
        let slots: Vec<usize> = space.index.range(address..address + size).map(|(_, slot)| *slot as usize).collect();
        for slot in slots {
            let bytes = *space.slot_bytes(slot);
            space.slots[slot].shared = Some(Rc::new(RefCell::new(bytes)));
        }
        Ok(())
    }
    pub fn attach_file_pages(&mut self, address: u64, pages: Vec<FilePage>) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        space.materialize_range(address, address + pages.len() as u64 * PAGE)?;
        space.code_changed();
        for (index, file) in pages.into_iter().enumerate() {
            let page = space.page_mut(address + index as u64 * PAGE).expect("mapped file range");
            page.shared = Some(file.bytes);
            page.file_valid = Some(file.valid);
            page.file_inode = Some(file.inode);
        }
        Ok(())
    }
    pub fn same_space(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    pub fn epoch(&self) -> u64 {
        self.0.borrow().epoch()
    }
    pub fn arm_reservation(&self) -> u64 {
        self.0.borrow_mut().arm_reservation()
    }
    pub fn allocated(&self) -> usize {
        self.0.borrow().allocated()
    }
    /// See `AddressSpace::reclaim`.
    pub fn reclaim(&self, bytes: usize) -> usize {
        self.0.borrow_mut().reclaim(bytes)
    }
    pub fn set_budget(&mut self, budget: usize) {
        self.0.borrow_mut().set_budget(budget);
    }
    pub fn map(&mut self, address: u64, size: u64, flags: u32, initial: &[u8]) -> Result<(), Error> {
        self.0.borrow_mut().map(address, size, flags, initial)
    }
    pub fn map_pages(&mut self, address: u64, size: u64, flags: u32, replace: bool, charge: bool) -> Result<(), Error> {
        self.0.borrow_mut().map_pages(address, size, flags, replace, charge)
    }
    /// Maps whole pages of `data`, from `offset`, to be loaded as they are touched. They are private,
    /// and the file must not change: a store object or in-memory snapshot, never a spool.
    /// `replace` maps over whatever is there, as MAP_FIXED does.
    pub fn map_file(
        &mut self,
        address: u64,
        size: u64,
        flags: u32,
        data: Rc<crate::fs::Data>,
        offset: u64,
        replace: bool,
    ) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        space.map_pages(address, size, flags, replace, false)?;
        let (start, end) = AddressSpace::range(address, size)?;
        let file = FileBacking { data, start: start.wrapping_sub(offset) };
        space.cut_reserves(start, end);
        space.reserved.insert(start, Reserve { end, flags, inherit: true, file: Some(file) });
        Ok(())
    }
    /// Runs a memory access, loading demand-paged pages it faults on and starting it again. Accesses
    /// check or complete before they change anything, so a fault leaves nothing to undo.
    #[cold]
    #[inline(never)]
    fn paged<T>(&self, mut access: impl FnMut(&mut AddressSpace) -> Result<T, Error>) -> Result<T, Error> {
        let mut space = self.0.borrow_mut();
        // Every page this access loads stays until it is done, or two could keep evicting each other.
        space.keep = space.loads;
        let result = loop {
            match access(&mut space) {
                Err(Error::MemoryFault { address, access }) => match space.fault_in(address) {
                    Ok(true) => {}
                    Ok(false) => break Err(Error::MemoryFault { address, access }),
                    Err(error) => break Err(error),
                },
                result => break result,
            }
        };
        space.keep = u64::MAX;
        result
    }
    pub fn unmap(&mut self, address: u64, size: u64) -> Result<(), Error> {
        self.0.borrow_mut().unmap(address, size)
    }
    pub fn protect(&mut self, address: u64, size: u64, flags: u32) -> Result<(), Error> {
        self.0.borrow_mut().protect(address, size, flags)
    }
    pub fn vacant(&self, address: u64, size: u64) -> bool {
        self.0.borrow().vacant(address, size)
    }
    #[inline]
    pub fn check(&self, address: u64, size: usize, access: Access) -> Result<(), Error> {
        if self.0.borrow().check(address, size, access).is_ok() {
            return Ok(());
        }
        self.paged(|space| space.check(address, size, access))
    }
    #[inline(always)]
    pub fn read(&self, address: u64, size: usize, access: Access) -> Result<u64, Error> {
        let mut space = self.0.borrow_mut();
        if let Ok(value) = space.read(address, size, access) {
            space.arm(address & !(PAGE - 1));
            return Ok(value);
        }
        drop(space);
        self.paged(|space| {
            let value = space.read(address, size, access)?;
            space.arm(address & !(PAGE - 1));
            Ok(value)
        })
    }
    #[inline(always)]
    pub fn write(&mut self, address: u64, size: usize, value: u64) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        if space.write(address, size, value).is_ok() {
            space.arm(address & !(PAGE - 1));
            return Ok(());
        }
        drop(space);
        self.paged(|space| {
            space.write(address, size, value)?;
            space.arm(address & !(PAGE - 1));
            Ok(())
        })
    }
    pub fn write_bytes(&mut self, address: u64, bytes: &[u8]) -> Result<(), Error> {
        self.paged(|space| space.write_bytes(address, bytes))
    }
    pub fn zero_bytes(&mut self, address: u64, len: usize) -> Result<(), Error> {
        self.paged(|space| space.zero_bytes(address, len))
    }
    pub fn append_deque(&self, address: u64, size: usize, out: &mut std::collections::VecDeque<u8>) -> Result<(), Error> {
        let start = out.len();
        self.paged(|space| {
            out.truncate(start);
            space.append_deque(address, size, out)
        })
    }
    #[inline]
    pub fn read_vector(&self, address: u64, size: usize) -> Result<u128, Error> {
        let mut space = self.0.borrow_mut();
        if let Ok(value) = space.read_vector(address, size) {
            space.arm(address & !(PAGE - 1));
            return Ok(value);
        }
        drop(space);
        self.paged(|space| {
            let value = space.read_vector(address, size)?;
            space.arm(address & !(PAGE - 1));
            Ok(value)
        })
    }
    #[inline]
    pub fn write_vector(&mut self, address: u64, size: usize, value: u128) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        if space.write_vector(address, size, value).is_ok() {
            space.arm(address & !(PAGE - 1));
            return Ok(());
        }
        drop(space);
        self.paged(|space| {
            space.write_vector(address, size, value)?;
            space.arm(address & !(PAGE - 1));
            Ok(())
        })
    }
    pub fn append(&self, address: u64, size: usize, out: &mut Vec<u8>) -> Result<(), Error> {
        let start = out.len();
        self.paged(|space| {
            out.truncate(start);
            space.append(address, size, out)
        })
    }
    pub fn bytes(&self, address: u64, len: usize) -> Result<Vec<u8>, Error> {
        self.paged(|space| space.bytes(address, len))
    }
    /// A NUL-terminated guest string of at most `limit` bytes.
    pub fn cstring(&self, address: u64, limit: u64) -> Result<String, Error> {
        self.paged(|space| space.cstring(address, limit))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fast_transfers_stop_at_the_page_boundary() {
        let mut m = Memory::new(PAGE as usize);
        m.map(0x1000, PAGE, READ | WRITE, &[]).unwrap();
        m.write(0x1ff8, 8, 0).unwrap();
        let mut space = m.space();
        assert!(space.store(0x1ff8, [7; 8]));
        assert_eq!(space.load::<8>(0x1ff9), None);
        assert!(!space.store(0x1ff9, [9; 8]));
        assert_eq!(space.load::<8>(0x1ff8), Some([7; 8]));
    }
    #[test]
    fn pages_permissions_and_fork_are_independent() {
        let mut m = Memory::new(3 * PAGE as usize);
        m.map(0x1000, PAGE, READ | WRITE, &[]).unwrap();
        m.map(0x2000, PAGE, READ, &[3]).unwrap();
        m.write(0x1fff, 1, 2).unwrap();
        assert_eq!(m.read(0x1fff, 2, Access::Read), Ok(0x0302));
        assert!(m.write(0x1fff, 2, 0).is_err());
        assert_eq!(m.read(0x1fff, 2, Access::Read), Ok(0x0302));
        let mut child = m.fork();
        child.write(0x1000, 1, 7).unwrap();
        assert_eq!(m.read(0x1000, 1, Access::Read), Ok(0));
        assert!(m.read(0x1000, 4, Access::Execute).is_err());
        assert!(m.check(u64::MAX, 2, Access::Read).is_err());
        assert!(m.map(0x1001, 2, READ, &[]).is_err());
        // Two writable pages exceed the one page left; a reservation would not.
        assert!(m.map(0x3000, 2 * PAGE, READ | WRITE, &[]).is_err());
        m.protect(0x2000, PAGE, READ | WRITE).unwrap();
        m.write(0x2000, 1, 9).unwrap();
        m.unmap(0x2000, PAGE).unwrap();
        assert!(m.read(0x2000, 1, Access::Read).is_err());
    }
    #[test]
    fn demand_paged_files_load_on_touch_and_return_to_the_file_when_discarded() {
        let mut bytes = vec![0u8; 3 * PAGE as usize + 100];
        bytes[PAGE as usize] = 7;
        bytes[2 * PAGE as usize] = 8;
        bytes[3 * PAGE as usize + 99] = 9;
        let data = Rc::new(crate::fs::Data::from(bytes));
        let mut m = Memory::new(2 * PAGE as usize);
        // Skip the first file page: larger than the budget, and nothing is charged yet.
        m.map_file(0x10000, 3 * PAGE, READ | WRITE | EXEC, data, PAGE, false).unwrap();
        assert_eq!(m.allocated(), 0);
        assert_eq!(m.read(0x10000, 1, Access::Read), Ok(7));
        assert_eq!(m.allocated(), PAGE as usize);
        // Instruction fetch and syscall reads load pages too, and the partial last page ends in zeros.
        assert_eq!(m.read(0x11000, 1, Access::Execute), Ok(8));
        assert_eq!(m.allocated(), 2 * PAGE as usize);
        m.write(0x10000, 1, 1).unwrap();
        // Discarding returns pages to the file, written or not, and releases their budget.
        assert_eq!(m.discard(0x10000, 2 * PAGE, false).unwrap().len(), 0);
        assert_eq!(m.allocated(), 0);
        assert_eq!(m.read(0x10000, 1, Access::Read), Ok(7));
        assert_eq!(m.bytes(0x12000 + 99, 2).unwrap(), [9, 0]);
        // Over budget like any other page, and absent pages still fault.
        assert_eq!(m.read(0x11000, 1, Access::Read), Err(Error::Limit("memory budget")));
        assert!(m.read(0x13000, 1, Access::Read).is_err());
        assert!(m.discard(0x10000, PAGE, true).is_err());
    }
    #[test]
    fn demand_paged_files_copy_on_write_across_fork_and_honor_protection() {
        let data = Rc::new(crate::fs::Data::from(vec![5u8; 2 * PAGE as usize]));
        let mut m = Memory::new(8 * PAGE as usize);
        m.map_file(0x10000, 2 * PAGE, READ | WRITE, data, 0, false).unwrap();
        assert_eq!(m.read(0x10000, 1, Access::Read), Ok(5));
        let mut child = m.fork();
        child.write(0x10000, 1, 6).unwrap();
        child.write(0x11000, 1, 6).unwrap();
        assert_eq!(m.read(0x10000, 1, Access::Read), Ok(5));
        assert_eq!(m.read(0x11000, 1, Access::Read), Ok(5));
        // Unloaded pages keep their permissions, and partial protection splits offsets correctly.
        m.protect(0x11000, PAGE, 0).unwrap();
        assert!(m.read(0x11000, 1, Access::Read).is_err());
        m.protect(0x11000, PAGE, READ).unwrap();
        assert!(m.write(0x11000, 1, 1).is_err());
        assert_eq!(m.read(0x11000, 1, Access::Read), Ok(5));
    }
    fn numbered_file(pages: u64) -> Rc<crate::fs::Data> {
        let bytes: Vec<u8> = (0..pages * PAGE).map(|i| (i / PAGE) as u8 + 1).collect();
        Rc::new(crate::fs::Data::from(bytes))
    }
    #[test]
    fn unmodified_file_pages_make_room_when_the_budget_is_full() {
        let mut m = Memory::new(3 * PAGE as usize);
        m.map_file(0x10000, 8 * PAGE, READ | EXEC, numbered_file(8), 0, false).unwrap();
        m.map_pages(0x80000, 2 * PAGE, READ | WRITE, false, false).unwrap();
        // Twice, so a page that made room is read from the file again.
        for _ in 0..2 {
            for page in 0..8 {
                assert_eq!(m.read(0x10000 + page * PAGE, 8, Access::Read), Ok(0x0101_0101_0101_0101 * (page + 1)));
                assert!(m.allocated() <= 3 * PAGE as usize);
            }
        }
        // Written memory takes the room too, and is never dropped.
        m.write(0x80000, 8, 42).unwrap();
        m.write(0x80000 + PAGE, 8, 43).unwrap();
        for page in 0..8 {
            assert!(m.code_page(0x10000 + page * PAGE).is_some_and(|bytes| bytes[0] == page as u8 + 1));
        }
        assert_eq!(m.read(0x80000, 8, Access::Read), Ok(42));
        assert_eq!(m.read(0x80000 + PAGE, 8, Access::Read), Ok(43));
        assert!(m.write(0x10000, 1, 1).is_err());
    }
    #[test]
    fn file_pages_that_may_have_changed_are_never_dropped() {
        let mut m = Memory::new(2 * PAGE as usize);
        m.map_file(0x10000, 4 * PAGE, READ | WRITE, numbered_file(4), 0, false).unwrap();
        m.write(0x10000, 1, 99).unwrap();
        // Read-only again, as a linker leaves relocated data.
        m.protect(0x10000, PAGE, READ).unwrap();
        m.protect(0x10000 + PAGE, 3 * PAGE, READ).unwrap();
        for page in 1..4 {
            assert_eq!(m.read(0x10000 + page * PAGE, 1, Access::Read), Ok(page + 1));
        }
        assert_eq!(m.read(0x10000, 1, Access::Read), Ok(99));
        // Made writable after loading: from then on it stays.
        m.protect(0x10000 + 3 * PAGE, PAGE, READ | WRITE).unwrap();
        m.write(0x10000 + 3 * PAGE, 1, 77).unwrap();
        m.protect(0x10000 + 3 * PAGE, PAGE, READ).unwrap();
        assert_eq!(m.read(0x10000 + PAGE, 1, Access::Read), Err(Error::Limit("memory budget")));
        assert_eq!(m.read(0x10000 + 3 * PAGE, 1, Access::Read), Ok(77));
    }
    #[test]
    fn an_access_larger_than_the_budget_ends_instead_of_reloading_its_pages_forever() {
        let mut m = Memory::new(2 * PAGE as usize);
        m.map_file(0x10000, 4 * PAGE, READ, numbered_file(4), 0, false).unwrap();
        assert_eq!(m.read(0x10000 + PAGE - 4, 8, Access::Read), Ok(0x0202_0202_0101_0101));
        assert_eq!(m.read(0x10000 + 3 * PAGE - 4, 8, Access::Read), Ok(0x0404_0404_0303_0303));
        let mut out = Vec::new();
        assert_eq!(m.append(0x10000, 3 * PAGE as usize, &mut out), Err(Error::Limit("memory budget")));
    }
    #[test]
    fn unmodified_file_pages_count_as_free_for_new_mappings_and_after_fork() {
        let mut m = Memory::new(4 * PAGE as usize);
        m.map_file(0x10000, 4 * PAGE, READ, numbered_file(4), 0, false).unwrap();
        for page in 0..4 {
            m.read(0x10000 + page * PAGE, 1, Access::Read).unwrap();
        }
        let mut child = m.fork();
        for m in [&mut m, &mut child] {
            m.map(0x80000, 3 * PAGE, READ | WRITE, &[5; 3 * PAGE as usize]).unwrap();
            assert_eq!(m.read(0x80000 + 2 * PAGE, 1, Access::Read), Ok(5));
            assert_eq!(m.read(0x10000 + 2 * PAGE, 1, Access::Read), Ok(3));
            assert!(m.map_pages(0x90000, 2 * PAGE, READ | WRITE, false, true).is_err());
        }
    }
    #[test]
    fn reservations_cost_nothing_until_pages_are_written() {
        const BASE: u64 = 0x10_0000_0000;
        let mut m = Memory::new(2 * PAGE as usize);
        m.map_pages(BASE, 64 << 30, 0, false, true).unwrap();
        assert_eq!(m.allocated(), 0);
        assert!(!m.vacant(BASE + (32 << 30), PAGE));
        assert!(m.read(BASE, 8, Access::Read).is_err());
        m.protect(BASE + PAGE, 3 * PAGE, READ | WRITE).unwrap();
        assert_eq!(m.read(BASE + PAGE, 8, Access::Read), Ok(0));
        m.write(BASE + PAGE, 8, 5).unwrap();
        m.write(BASE + 2 * PAGE, 8, 6).unwrap();
        assert_eq!(m.allocated(), 2 * PAGE as usize);
        assert_eq!(m.write(BASE + 3 * PAGE, 8, 7), Err(Error::Limit("memory budget")));
        let child = m.fork();
        m.discard(BASE + PAGE, PAGE, false).unwrap();
        assert_eq!(m.allocated(), PAGE as usize);
        assert_eq!(m.read(BASE + PAGE, 8, Access::Read), Ok(0));
        assert_eq!(child.read(BASE + PAGE, 8, Access::Read), Ok(5));
        m.write(BASE + 3 * PAGE, 8, 7).unwrap();
        m.unmap(BASE + 3 * PAGE, PAGE).unwrap();
        assert!(m.vacant(BASE + 3 * PAGE, PAGE));
        assert!(m.read(BASE + 4 * PAGE, 1, Access::Read).is_err());
        assert_eq!(m.read(BASE + 2 * PAGE, 8, Access::Read), Ok(6));
        assert!(m.protect(BASE + 2 * PAGE, 2 * PAGE, READ).is_err());
        m.unmap(BASE, 64 << 30).unwrap();
        assert!(m.vacant(BASE, 64 << 30));
        assert_eq!(m.allocated(), 0);
    }
}
