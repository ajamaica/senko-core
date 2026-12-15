use crate::{Access, Error};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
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
#[derive(Clone)]
struct Page {
    bytes: Rc<[u8; 4096]>,
    shared: Option<Rc<RefCell<[u8; 4096]>>>,
    flags: u32,
    file_valid: Option<Rc<Cell<bool>>>,
    file_inode: Option<Rc<crate::fs::InodeLease>>,
    inherit: bool,
    /// For a private file page, the file and offset MADV_DONTNEED refills it from.
    origin: Option<Origin>,
    /// For a page loaded from a demand-paged file, where MADV_DONTNEED returns it to.
    lazy: Option<FileBacking>,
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
        Self { bytes: zero_page(), shared: None, flags, file_valid: None, file_inode: None, inherit, origin: None, lazy: None }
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
impl FileBacking {
    /// One page of the file; bytes past its end read as zero, as on Linux.
    fn page(&self, key: u64, access: Access) -> Result<Rc<[u8; 4096]>, Error> {
        let mut bytes = [0; PAGE as usize];
        let offset = usize::try_from(key.wrapping_sub(self.start)).map_err(|_| Error::MemoryFault { address: key, access })?;
        self.data.read_at(offset, &mut bytes).map_err(|_| Error::MemoryFault { address: key, access })?;
        Ok(Rc::new(bytes))
    }
}

const TLB_SIZE: usize = 1024;
/// Not a page address (not a multiple of the page size), with or without the bits below.
const TLB_EMPTY: (u64, u32) = (4, 0);
/// Low bits of a translation cache entry's page address: the page is plain private memory (not
/// shared, not synchronized with a file) that may be read, or written and not executed, so
/// `load` and `store` can use it without looking at the page's other fields.
const TLB_READ: u64 = 1;
const TLB_WRITE: u64 = 2;

/// Software page table. Fork shares immutable pages until a guest write.
/// Pages live in `slots`; `index` maps page addresses to slots and a small
/// direct-mapped translation cache skips the index on most accesses. The cache is
/// cleared whenever a page is mapped or unmapped (slot numbers can be reused).
///
/// An entry's `TLB_READ` and `TLB_WRITE` bits are set by `arm` after an access through `Memory`
/// succeeded, and cleared whenever the page is handed out for change (`page_mut`,
/// `pages_in_mut`, `insert_page`, `remove_page`), so they never outlive what they describe.
#[derive(Clone)]
pub(crate) struct AddressSpace {
    index: BTreeMap<u64, u32>,
    slots: Vec<Page>,
    free: Vec<u32>,
    tlb: Box<[Cell<(u64, u32)>; TLB_SIZE]>,
    /// Keyed by start address; never overlaps `index` or another reserve.
    reserved: BTreeMap<u64, Reserve>,
    /// A zero page per permission, standing in for reserved pages on reads.
    templates: Rc<[Page; 8]>,
    budget: usize,
    pub epoch: Rc<Cell<u64>>,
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
            index: BTreeMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            tlb: Box::new(std::array::from_fn(|_| Cell::new(TLB_EMPTY))),
            reserved: BTreeMap::new(),
            templates: Rc::new(std::array::from_fn(|flags| Page::new(flags as u32, true))),
            budget,
            epoch: Rc::new(Cell::new(0)),
            code_generation: Rc::new(Cell::new(next_code_generation())),
        }
    }
    #[inline]
    fn slot(&self, key: u64) -> Option<usize> {
        let entry = &self.tlb[((key >> 12) as usize) % TLB_SIZE];
        let (cached, slot) = entry.get();
        if cached & !(TLB_READ | TLB_WRITE) == key {
            return Some(slot as usize);
        }
        let slot = *self.index.get(&key)?;
        entry.set((key, slot));
        Some(slot as usize)
    }
    /// Lets `load` and `store` use the page at `key`, as far as its state allows.
    fn arm(&self, key: u64) {
        let entry = &self.tlb[((key >> 12) as usize) % TLB_SIZE];
        let (cached, slot) = entry.get();
        if cached & !(TLB_READ | TLB_WRITE) != key {
            return;
        }
        let page = &self.slots[slot as usize];
        let mut bits = 0;
        if page.shared.is_none() && page.file_valid.is_none() {
            if page.flags & READ != 0 {
                bits |= TLB_READ;
            }
            if page.flags & (WRITE | EXEC) == WRITE {
                bits |= TLB_WRITE;
            }
        }
        entry.set((key | bits, slot));
    }
    /// The page at `key` is about to change: `load` and `store` must not use it until `arm` looks again.
    fn disarm(&self, key: u64) {
        let entry = &self.tlb[((key >> 12) as usize) % TLB_SIZE];
        let (cached, slot) = entry.get();
        if cached & !(TLB_READ | TLB_WRITE) == key {
            entry.set((key, slot));
        }
    }
    /// Changes with every write to this space or to memory it shares (`Memory::epoch`).
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.get()
    }
    /// `N` bytes at `address` when they lie in one armed readable page; None sends the caller to
    /// the full path (`Memory::read`), which also reports faults.
    #[inline(always)]
    pub(crate) fn load<const N: usize>(&self, address: u64) -> Option<[u8; N]> {
        let (cached, slot) = self.tlb[((address >> 12) as usize) % TLB_SIZE].get();
        if cached | TLB_WRITE != address & !(PAGE - 1) | TLB_READ | TLB_WRITE {
            return None;
        }
        let offset = (address % PAGE) as usize;
        self.slots.get(slot as usize)?.bytes.get(offset..offset + N)?.try_into().ok()
    }
    /// Stores `bytes` at `address` when they lie in one armed writable page that nothing else
    /// holds; false sends the caller to the full path (`Memory::write`) without having written.
    #[inline(always)]
    pub(crate) fn store<const N: usize>(&mut self, address: u64, bytes: [u8; N]) -> bool {
        let (cached, slot) = self.tlb[((address >> 12) as usize) % TLB_SIZE].get();
        if cached | TLB_READ != address & !(PAGE - 1) | TLB_READ | TLB_WRITE {
            return false;
        }
        let offset = (address % PAGE) as usize;
        let Some(page) = self.slots.get_mut(slot as usize) else {
            return false;
        };
        // A page shared with a fork or held by an instruction cache is copied by the full path.
        let Some(place) = Rc::get_mut(&mut page.bytes).and_then(|data| data.get_mut(offset..offset + N)) else {
            return false;
        };
        let place: &mut [u8; N] = place.try_into().expect("a slice of N bytes");
        *place = bytes;
        self.epoch.set(self.epoch.get().wrapping_add(1));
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
    /// Gives a reserved page its own (zero) contents, charging it to the budget.
    fn materialize(&mut self, key: u64) -> Result<(), Error> {
        if self.index.contains_key(&key) {
            return Ok(());
        }
        let Some((_, reserve)) = self.reserve_at(key) else {
            return Ok(());
        };
        if self.allocated() + PAGE as usize > self.budget {
            return Err(Error::Limit("memory budget"));
        }
        let mut page = Page::new(reserve.flags, reserve.inherit);
        if let Some(file) = &reserve.file {
            page.bytes = file.page(key, Access::Read)?;
            page.lazy = Some(file.clone());
        }
        self.cut_reserves(key, key + PAGE);
        self.insert_page(key, page);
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
        let pieces: Vec<(u64, u64)> = self
            .reserved
            .range(..end)
            .rev()
            .take_while(|(_, reserve)| reserve.end > start)
            .map(|(at, reserve)| ((*at).max(start), reserve.end.min(end)))
            .collect();
        let count: u64 = pieces.iter().map(|(from, to)| (to - from) / PAGE).sum();
        if self.allocated() + (count * PAGE) as usize > self.budget {
            return Err(Error::Limit("memory budget"));
        }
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
        for entry in self.tlb.iter() {
            entry.set(TLB_EMPTY);
        }
    }
    fn insert_page(&mut self, key: u64, page: Page) {
        self.disarm(key);
        if let Some(&slot) = self.index.get(&key) {
            self.slots[slot as usize] = page;
            return;
        }
        let slot = match self.free.pop() {
            Some(slot) => {
                self.slots[slot as usize] = page;
                slot
            }
            None => {
                self.slots.push(page);
                (self.slots.len() - 1) as u32
            }
        };
        self.index.insert(key, slot);
    }
    fn remove_page(&mut self, key: u64) {
        self.disarm(key);
        if let Some(slot) = self.index.remove(&key) {
            // Drop the page's data now; the slot is reused by a later mapping.
            self.slots[slot as usize] = Page::new(0, false);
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
        if size > self.budget.saturating_sub(self.allocated()) as u64 {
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
        if charge && flags & WRITE != 0 && (end - start) as usize > self.budget.saturating_sub(self.allocated() - replaced) {
            return Err(Error::Limit("memory budget"));
        }
        self.epoch.set(self.epoch.get().wrapping_add(1));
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
        self.epoch.set(self.epoch.get().wrapping_add(1));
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
        self.epoch.set(self.epoch.get().wrapping_add(1));
        let (start, end) = Self::range(address, size)?;
        if (end - start) / PAGE != self.mapped(start, end) {
            return Err(Error::MemoryFault { address, access: Access::Write });
        }
        if flags & WRITE != 0 && self.pages_in(start, end).any(|(_, page)| page.file_valid.is_some()) {
            return Err(Error::UnsupportedElf("writable shared file mappings"));
        }
        self.code_changed();
        for page in self.pages_in_mut(start, end) {
            page.flags = flags;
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
            if let Some(page) = self.page(address & !(PAGE - 1))
                && page.flags & flag != 0
                && page.shared.is_none()
                && page.file_valid.is_none()
            {
                return Ok(load(&page.bytes[..], offset, size));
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
            let page = self
                .page(address & !(PAGE - 1))
                .filter(|page| page.flags & flag != 0 && page.file_valid.as_ref().is_none_or(|valid| valid.get()))
                .ok_or(Error::MemoryFault { address, access })?;
            if let Some(shared) = &page.shared {
                return Ok(load(&shared.borrow()[..], offset, size));
            }
            return Ok(load(&page.bytes[..], offset, size));
        }
        self.check(address, size, access)?;
        let mut value = 0;
        for offset in 0..size {
            let at = address + offset as u64;
            let page = self.page(at & !(PAGE - 1)).expect("validated mapping");
            let byte =
                if let Some(shared) = &page.shared { shared.borrow()[(at % PAGE) as usize] } else { page.bytes[(at % PAGE) as usize] };
            value |= u64::from(byte) << (offset * 8);
        }
        Ok(value)
    }
    /// The common case inline: 1, 2, 4 or 8 bytes in one private, non-executable page.
    #[inline(always)]
    pub fn write(&mut self, address: u64, size: usize, value: u64) -> Result<(), Error> {
        let offset = (address % PAGE) as usize;
        if matches!(size, 1 | 2 | 4 | 8)
            && offset + size <= PAGE as usize
            && let Some(page) = self.page_mut(address & !(PAGE - 1))
            && page.flags & (WRITE | EXEC) == WRITE
            && page.shared.is_none()
            && page.file_valid.is_none()
        {
            store(&mut Rc::make_mut(&mut page.bytes)[..], offset, size, value);
            self.epoch.set(self.epoch.get().wrapping_add(1));
            return Ok(());
        }
        self.write_slow(address, size, value)
    }
    #[cold]
    #[inline(never)]
    fn write_slow(&mut self, address: u64, size: usize, value: u64) -> Result<(), Error> {
        let offset = (address % PAGE) as usize;
        if matches!(size, 1 | 2 | 4 | 8) && offset + size <= PAGE as usize {
            // One page: a single lookup, permission check and fixed-size store.
            if self.page(address & !(PAGE - 1)).is_some_and(|page| page.flags & WRITE != 0) {
                self.materialize(address & !(PAGE - 1))?;
            }
            let page = self
                .page_mut(address & !(PAGE - 1))
                .filter(|page| page.flags & WRITE != 0 && page.file_valid.as_ref().is_none_or(|valid| valid.get()))
                .ok_or(Error::MemoryFault { address, access: Access::Write })?;
            let executable = page.flags & EXEC != 0;
            match &page.shared {
                Some(shared) => store(&mut shared.borrow_mut()[..], offset, size, value),
                None => store(&mut Rc::make_mut(&mut page.bytes)[..], offset, size, value),
            }
            self.epoch.set(self.epoch.get().wrapping_add(1));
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
    fn initialize(&mut self, mut address: u64, mut bytes: &[u8]) -> Result<(), Error> {
        if let Some(end) = address.checked_add(bytes.len() as u64).filter(|_| !bytes.is_empty()) {
            self.materialize_range(address & !(PAGE - 1), end.next_multiple_of(PAGE))?;
        }
        self.epoch.set(self.epoch.get().wrapping_add(1));
        while !bytes.is_empty() {
            let offset = (address % PAGE) as usize;
            let len = bytes.len().min(PAGE as usize - offset);
            let page = self.page_mut(address & !(PAGE - 1)).expect("validated mapping");
            let executable = page.flags & EXEC != 0;
            if let Some(shared) = &page.shared {
                shared.borrow_mut()[offset..offset + len].copy_from_slice(&bytes[..len]);
            } else {
                Rc::make_mut(&mut page.bytes)[offset..offset + len].copy_from_slice(&bytes[..len]);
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
            let page = self.page(address & !(PAGE - 1)).expect("validated mapping");
            if let Some(shared) = &page.shared {
                out.extend_from_slice(&shared.borrow()[offset..offset + len]);
            } else {
                out.extend_from_slice(&page.bytes[offset..offset + len]);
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
    pub fn cstring(&self, address: u64, limit: u64) -> Result<String, Error> {
        let mut bytes = Vec::new();
        for offset in 0..limit {
            let byte = self.read(address.checked_add(offset).ok_or(Error::Limit("string address"))?, 1, Access::Read)? as u8;
            if byte == 0 {
                return String::from_utf8(bytes).map_err(|_| Error::UnsupportedElf("non-UTF8 guest path"));
            }
            bytes.push(byte);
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
        let space = self.0.borrow();
        let page = space.page(key)?;
        (page.flags & EXEC != 0 && page.shared.is_none() && page.file_valid.is_none()).then(|| page.bytes.clone())
    }
    pub fn fork(&self) -> Self {
        let parent = self.0.borrow();
        let mut space = AddressSpace::new(parent.budget);
        space.epoch = parent.epoch.clone();
        space.reserved =
            parent.reserved.iter().filter(|(_, reserve)| reserve.inherit).map(|(at, reserve)| (*at, reserve.clone())).collect();
        for (key, slot) in &parent.index {
            let page = &parent.slots[*slot as usize];
            if page.inherit {
                space.insert_page(*key, page.clone());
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
        if let Some(page) = space.page_mut(address) {
            let executable = page.flags & EXEC != 0;
            page.bytes = Rc::new(*bytes);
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
        space.epoch.set(space.epoch.get().wrapping_add(1));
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
        for page in space.pages_in_mut(address, address + size) {
            page.shared = Some(Rc::new(RefCell::new(*page.bytes)));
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
        self.0.borrow().epoch.get()
    }
    pub fn allocated(&self) -> usize {
        self.0.borrow().allocated()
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
    pub fn map_file(&mut self, address: u64, size: u64, flags: u32, data: Rc<crate::fs::Data>, offset: u64) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        space.map_pages(address, size, flags, false, false)?;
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
        loop {
            match access(&mut space) {
                Err(Error::MemoryFault { address, .. }) if space.fault_in(address)? => {}
                result => return result,
            }
        }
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
        let space = self.0.borrow();
        if let Ok(value) = space.read(address, size, access) {
            space.arm(address & !(PAGE - 1));
            return Ok(value);
        }
        drop(space);
        self.paged(|space| space.read(address, size, access))
    }
    #[inline(always)]
    pub fn write(&mut self, address: u64, size: usize, value: u64) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        if space.write(address, size, value).is_ok() {
            space.arm(address & !(PAGE - 1));
            return Ok(());
        }
        drop(space);
        self.paged(|space| space.write(address, size, value))
    }
    pub fn write_bytes(&mut self, address: u64, bytes: &[u8]) -> Result<(), Error> {
        self.paged(|space| space.write_bytes(address, bytes))
    }
    #[inline]
    pub fn read_vector(&self, address: u64, size: usize) -> Result<u128, Error> {
        let space = self.0.borrow();
        if let Ok(value) = space.read_vector(address, size) {
            space.arm(address & !(PAGE - 1));
            return Ok(value);
        }
        drop(space);
        self.paged(|space| space.read_vector(address, size))
    }
    #[inline]
    pub fn write_vector(&mut self, address: u64, size: usize, value: u128) -> Result<(), Error> {
        let mut space = self.0.borrow_mut();
        if space.write_vector(address, size, value).is_ok() {
            space.arm(address & !(PAGE - 1));
            return Ok(());
        }
        drop(space);
        self.paged(|space| space.write_vector(address, size, value))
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
        m.map_file(0x10000, 3 * PAGE, READ | WRITE | EXEC, data, PAGE).unwrap();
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
        m.map_file(0x10000, 2 * PAGE, READ | WRITE, data, 0).unwrap();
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
