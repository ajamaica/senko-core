//! The fast path of the interpreter: instructions are decoded by basic block into compact
//! 16-byte `Op` entries holding direct handler function pointers, fused where safe into
//! multi-instruction superinstructions, and executed via sibling tail-call threading.
//!
//! Only data is cached: guest instructions are still interpreted, never translated into host code.
//! `Cpu::execute` stays the reference. An instruction this file does not specialize becomes
//! `Kind::Slow` and runs through it, so the two can only differ on the kinds decoded here, and
//! the tests below compare them on those.

use super::{Cpu, SINK, SP, ZR, bitmasks, classify, extend, signed};
use crate::{
    Access, Error,
    memory::{AddressSpace, Memory},
};
use std::rc::Rc;

const WORDS: usize = 1024;
const ITLB_SIZE: usize = 256;
const MAX_PAGES: usize = 512;

const FLAG_READY: u8 = 0;
const FLAG_SUB64: u8 = 1;
const FLAG_SUB32: u8 = 2;
const FLAG_ADD64: u8 = 3;
const FLAG_ADD32: u8 = 4;
const FLAG_LOGIC64: u8 = 5;
const FLAG_LOGIC32: u8 = 6;

/// Defines `Kind`, and `k` as a short path to its variants.
macro_rules! kinds {
    ($(#[$first_meta:meta])* $first:ident, $($(#[$meta:meta])* $name:ident,)*) => {
        /// What a single decoded instruction does.
        #[repr(u8)]
        #[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Debug)]
        enum Kind {
            #[default]
            $(#[$first_meta])*
            $first,
            $($(#[$meta])* $name,)*
        }
        impl Kind {
            #[cfg(test)]
            const ALL: &[Kind] = &[Kind::$first, $(Kind::$name,)*];
        }
        mod k {
            pub(super) use super::Kind::*;
        }
    };
}
kinds! {
    Undecoded,
    /// Anything not specialized.
    Slow,
    Nop,
    Svc,
    AddImm64,
    AddImm32,
    AddsImm64,
    AddsImm32,
    SubsImm64,
    SubsImm32,
    Add64,
    Add32,
    Adds64,
    Adds32,
    Sub64,
    Sub32,
    Subs64,
    Subs32,
    AddExt64,
    SubExt64,
    And64,
    And32,
    Orr64,
    Orr32,
    Eor64,
    Eor32,
    Ands64,
    Ands32,
    /// Add, subtract or logical with an LSR, ASR or ROR operand: `a` selects the operation.
    Shifted64,
    Shifted32,
    Mov64,
    Mov32,
    AndImm64,
    AndImm32,
    OrrImm64,
    OrrImm32,
    EorImm64,
    EorImm32,
    AndsImm64,
    AndsImm32,
    MovImm,
    MovK64,
    MovK32,
    Ubfm64,
    Ubfm32,
    Sbfm64,
    Sbfm32,
    Extr64,
    Extr32,
    Csel64,
    Csel32,
    Ccmp64,
    Ccmp32,
    Ccmn64,
    Ccmn32,
    Madd64,
    Madd32,
    Msub64,
    Msub32,
    Smaddl,
    Umaddl,
    Lslv64,
    Lslv32,
    Lsrv64,
    Lsrv32,
    Asrv64,
    Asrv32,
    Rorv64,
    Rorv32,
    Adr,
    Adrp,
    MrsTp,
    MsrTp,
    B,
    Bl,
    Bcond,
    Cbz64,
    Cbz32,
    Cbnz64,
    Cbnz32,
    Tbz,
    Tbnz,
    Br,
    Blr,
    Ldr8,
    Ldr16,
    Ldr32,
    Ldr64,
    Ldrs8x,
    Ldrs16x,
    Ldrs32x,
    Ldrs8w,
    Ldrs16w,
    Str8,
    Str16,
    Str32,
    Str64,
    Ldr8R,
    Ldr16R,
    Ldr32R,
    Ldr64R,
    Ldrs8xR,
    Ldrs16xR,
    Ldrs32xR,
    Ldrs8wR,
    Ldrs16wR,
    Str8R,
    Str16R,
    Str32R,
    Str64R,
    LdrV32,
    LdrV64,
    LdrV128,
    StrV32,
    StrV64,
    StrV128,
    Ldp64,
    Ldp32,
    Stp64,
    Stp32,
    Udiv64,
    Udiv32,
    Sdiv64,
    Sdiv32,
    Clz64,
    Clz32,
    Rbit64,
    Rbit32,
    RevW,
    Rev32,
    Rev64,
    Umulh,
    Smulh,
    Bfm64,
    Bfm32,
    Extended64,
    Extended32,
    LdrLit64,
    LdrLit32,
    LdrV32R,
    LdrV64R,
    LdrV128R,
    StrV32R,
    StrV64R,
    StrV128R,
    LdpV64,
    LdpV128,
    StpV64,
    StpV128,
    Ldar64,
    Ldar32,
    Ldxr64,
    Ldxr32,
    Stlr64,
    Stlr32,
    Stxr64,
    Stxr32,
    // Hot FP / SIMD / system instructions from real Alpine workloads.
    Adc64,
    Adc32,
    FmovGpToVec,
    FmovVecToGp,
    FmovScalar,
    VecLogic,
    MrsFpcr,
    MrsFpsr,
    MrsDczid,
    VecMovi,
    VecDupGp,
    /// A vector instruction `vector::lower` has a handler for: `imm` is the word.
    Vector,
}

#[derive(Clone, Copy, Default)]
struct Fields {
    kind: Kind,
    rd: u8,
    rn: u8,
    rm: u8,
    a: u8,
    b: u8,
    c: u8,
    class: u8,
    imm: u64,
}

/// Bit `nzcv` of `CONDITIONS[cond]` is 1 iff condition code `cond` holds for `nzcv`.
const CONDITIONS: [u16; 16] =
    [0xf0f0, 0x0f0f, 0xcccc, 0x3333, 0xff00, 0x00ff, 0xaaaa, 0x5555, 0x0c0c, 0xf3f3, 0xaa55, 0x55aa, 0x0a05, 0xf5fa, 0xffff, 0xffff];

/// Why a tail-call run stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Exit {
    Left = 0,
    Svc = 1,
    Reference = 2,
}

/// All 8 arguments fit in AArch64 `x0..x7` (zero stack spills, sibling tail calls emit `br`).
/// Returning a single scalar `u64` (remaining budget, with exit reason in `cpu.run_exit`)
/// avoids LLVM aggregate-return `extractvalue`/`phi`/`insertvalue` merging that breaks TCO.
type Handler = fn(&mut Cpu, &mut AddressSpace, &CodeTable, &[Op], u64, u64, usize) -> u64;

/// Compact 16-byte decoded operation (4 ops per 64-byte cache line, zero `Cell`s).
#[derive(Clone, Copy)]
#[repr(C)]
struct Op {
    handler: Handler,
    packed: u32,
    imm: u32,
}
impl Op {
    const UNDECODED: Self = Self { handler: op_undecoded, packed: 0, imm: 0 };
    const SLOW: Self = Self { handler: op_slow, packed: 0, imm: 0 };
}

#[inline(always)]
const fn pack(rd: u8, rn: u8, rm: u8, a: u8, b: u8, c: u8) -> u32 {
    (rd as u32 & 63)
        | ((rn as u32 & 63) << 6)
        | ((rm as u32 & 63) << 12)
        | ((a as u32 & 63) << 18)
        | ((b as u32 & 63) << 24)
        | ((c as u32 & 3) << 30)
}

#[inline(always)]
const fn p_rd(p: u32) -> usize {
    (p & 63) as usize
}
#[inline(always)]
const fn p_rn(p: u32) -> usize {
    ((p >> 6) & 63) as usize
}
#[inline(always)]
const fn p_rm(p: u32) -> usize {
    ((p >> 12) & 63) as usize
}
#[inline(always)]
const fn p_a(p: u32) -> u8 {
    ((p >> 18) & 63) as u8
}
#[inline(always)]
const fn p_b(p: u32) -> u8 {
    ((p >> 24) & 63) as u8
}
#[inline(always)]
const fn p_c(p: u32) -> u8 {
    (p >> 30) as u8
}

#[inline(always)]
const fn pack_wb(addr_off: u64, wb_off: u64) -> u32 {
    ((addr_off as u16) as u32) | (((wb_off as u16) as u32) << 16)
}

#[derive(Clone, Copy)]
struct ItlbEntry {
    key: u64,
    slot: u32,
}
const ITLB_EMPTY: ItlbEntry = ItlbEntry { key: u64::MAX, slot: 0 };

#[derive(Clone)]
#[repr(C)]
struct DecodedPage {
    ops: [Op; WORDS],
    key: u64,
    bytes: Rc<[u8; 4096]>,
    classes: Box<[u8; WORDS]>,
    consts: Vec<u64>,
    decoded: [u64; WORDS / 64],
}
impl DecodedPage {
    fn new(key: u64, bytes: Rc<[u8; 4096]>) -> Self {
        Self { ops: [Op::UNDECODED; WORDS], key, bytes, classes: Box::new([0; WORDS]), consts: Vec::new(), decoded: [0; WORDS / 64] }
    }
    #[inline(always)]
    fn is_decoded(&self, idx: usize) -> bool {
        (self.decoded[idx >> 6] >> (idx & 63)) & 1 != 0
    }
    #[inline(always)]
    fn mark_decoded(&mut self, idx: usize) {
        self.decoded[idx >> 6] |= 1u64 << (idx & 63);
    }
    #[inline(always)]
    fn word(&self, idx: usize) -> u32 {
        let at = idx * 4;
        u32::from_le_bytes([self.bytes[at], self.bytes[at + 1], self.bytes[at + 2], self.bytes[at + 3]])
    }
}

const DECODE_CACHE_SIZE: usize = 512;
thread_local! {
    /// Cross-`execve` cache of self-contained decoded pages, keyed by `(bytes Rc ptr, virtual page key)`.
    /// Holding `Rc<DecodedPage>` keeps `bytes` alive until eviction, so `Rc::ptr_eq` is ABA-free.
    static DECODE_CACHE: std::cell::RefCell<Box<[Option<Rc<DecodedPage>>; DECODE_CACHE_SIZE]>> =
        std::cell::RefCell::new(Box::new(std::array::from_fn(|_| None)));
}

#[inline(always)]
fn decode_cache_idx(bytes: &Rc<[u8; 4096]>, key: u64) -> usize {
    let ptr = Rc::as_ptr(bytes) as usize;
    ((ptr >> 4).wrapping_mul(0x9e3779b97f4a7c15usize) ^ ((key >> 12) as usize)) & (DECODE_CACHE_SIZE - 1)
}

struct ConstPool<'a> {
    existing: &'a [u64],
    added: Vec<u64>,
}
impl<'a> ConstPool<'a> {
    fn new(existing: &'a [u64]) -> Self {
        Self { existing, added: Vec::new() }
    }
    fn push(&mut self, val: u64) -> u32 {
        if let Some(pos) = self.added.iter().rev().take(16).position(|&v| v == val) {
            return (self.existing.len() + self.added.len() - 1 - pos) as u32;
        }
        if let Some(pos) = self.existing.iter().rev().take(16).position(|&v| v == val) {
            return (self.existing.len() - 1 - pos) as u32;
        }
        let idx = (self.existing.len() + self.added.len()) as u32;
        self.added.push(val);
        idx
    }
}

#[derive(Clone)]
#[repr(C)]
struct CodeTable {
    itlb: [ItlbEntry; ITLB_SIZE],
    pages: Vec<Rc<DecodedPage>>,
    slots: std::collections::HashMap<u64, usize>,
    generation: u64,
    next_evict: usize,
}
impl Default for CodeTable {
    fn default() -> Self {
        Self { itlb: [ITLB_EMPTY; ITLB_SIZE], pages: Vec::new(), slots: Default::default(), generation: 0, next_evict: 0 }
    }
}

#[derive(Clone, Default)]
pub(super) struct CodeCache {
    table: Option<Box<CodeTable>>,
}

impl CodeTable {
    fn clear_itlb(&mut self) {
        self.itlb.fill(ITLB_EMPTY);
    }
    #[inline(always)]
    fn page_const(&self, meta: usize, idx: u32) -> Option<u64> {
        self.pages.get(meta >> 16)?.consts.get(idx as usize).copied()
    }
    fn find_or_load(&mut self, memory: &Memory, key: u64, generation: u64) -> Option<usize> {
        if self.generation != generation {
            self.clear_itlb();
            self.generation = generation;
        }
        let itlb_idx = ((key >> 12) as usize) & (ITLB_SIZE - 1);
        let entry = self.itlb[itlb_idx];
        if entry.key == key {
            return Some(entry.slot as usize);
        }
        let bytes = memory.code_page(key)?;
        if let Some(&slot) = self.slots.get(&key) {
            if !Rc::ptr_eq(&self.pages[slot].bytes, &bytes) {
                let cidx = decode_cache_idx(&bytes, key);
                let page = DECODE_CACHE
                    .with(|c| c.borrow()[cidx].as_ref().filter(|p| p.key == key && Rc::ptr_eq(&p.bytes, &bytes)).cloned())
                    .unwrap_or_else(|| Rc::new(DecodedPage::new(key, bytes)));
                self.pages[slot] = page;
            }
            self.itlb[itlb_idx] = ItlbEntry { key, slot: slot as u32 };
            return Some(slot);
        }
        let cidx = decode_cache_idx(&bytes, key);
        let page = DECODE_CACHE
            .with(|c| c.borrow()[cidx].as_ref().filter(|p| p.key == key && Rc::ptr_eq(&p.bytes, &bytes)).cloned())
            .unwrap_or_else(|| Rc::new(DecodedPage::new(key, bytes)));
        let slot = if self.pages.len() < MAX_PAGES {
            let slot = self.pages.len();
            self.pages.push(page);
            slot
        } else {
            let slot = self.next_evict % MAX_PAGES;
            self.next_evict = self.next_evict.wrapping_add(1);
            let old_key = self.pages[slot].key;
            self.slots.remove(&old_key);
            let old_itlb = ((old_key >> 12) as usize) & (ITLB_SIZE - 1);
            if self.itlb[old_itlb].key == old_key {
                self.itlb[old_itlb] = ITLB_EMPTY;
            }
            self.pages[slot] = page;
            slot
        };
        self.slots.insert(key, slot);
        self.itlb[itlb_idx] = ItlbEntry { key, slot: slot as u32 };
        Some(slot)
    }
    fn decode_block(&mut self, slot: usize, start_idx: usize, base: u64) {
        let mut raw_fields = [Fields::default(); 64];
        let mut single_ops = [Op::UNDECODED; 64];
        let mut count = 0usize;
        let added_consts = {
            let page = &self.pages[slot];
            let mut i = start_idx;
            while i < WORDS && count < 64 && !page.is_decoded(i) {
                let word = page.word(i);
                let f = decode(word);
                raw_fields[count] = f;
                count += 1;
                i += 1;
                if matches!(f.kind, k::B | k::Bl | k::Br | k::Blr | k::Svc | k::Slow) {
                    break;
                }
            }
            if count == 0 {
                return;
            }
            let mut pool = ConstPool::new(&page.consts);
            for k in 0..count {
                single_ops[k] = Self::lower_single(&mut pool, &raw_fields[k], start_idx + k, base);
            }
            // Try micro-loop fusion first on each undecoded instruction, then 4-, 3-, and 2-op fusion.
            // Trailing ops keep their original single-op entries so jumps into the middle remain exact.
            let mut fused_ops = single_ops;
            let mut k = 0;
            while k < count {
                if let Some(loop_op) = Self::try_fuse_loop(page, &mut pool, start_idx + k) {
                    fused_ops[k] = loop_op;
                    k += 1;
                } else if k + 4 <= count
                    && let Some(fused) = Self::try_fuse4(&mut pool, &raw_fields[k..k + 4], &single_ops[k..k + 4], start_idx + k, base)
                {
                    fused_ops[k] = fused;
                    k += 4;
                } else if k + 3 <= count
                    && let Some(fused) = Self::try_fuse3(&mut pool, &raw_fields[k..k + 3], &single_ops[k..k + 3], start_idx + k, base)
                {
                    fused_ops[k] = fused;
                    k += 3;
                } else if k + 2 <= count
                    && let Some(fused) = Self::try_fuse2(
                        &mut pool,
                        &raw_fields[k],
                        &raw_fields[k + 1],
                        &single_ops[k],
                        &single_ops[k + 1],
                        start_idx + k,
                        base,
                    )
                {
                    fused_ops[k] = fused;
                    k += 2;
                } else {
                    k += 1;
                }
            }
            single_ops = fused_ops;
            pool.added
        };
        let cidx = decode_cache_idx(&self.pages[slot].bytes, base);
        DECODE_CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            // Release the cache's own reference before extending this page. Only
            // another live code table should force a copy of the decoded ops.
            cache[cidx] = None;
            let page = Rc::make_mut(&mut self.pages[slot]);
            page.consts.extend(added_consts);
            for k in 0..count {
                let idx = start_idx + k;
                page.ops[idx] = single_ops[k];
                page.classes[idx] = raw_fields[k].class;
                page.mark_decoded(idx);
            }
            cache[cidx] = Some(self.pages[slot].clone());
        });
    }
}

/// Packs two 32-bit signed offsets into one `u64` for `Fields::imm`.
fn offsets(address: u64, writeback: u64) -> u64 {
    u64::from(address as u32) | writeback << 32
}

/// Decode one instruction word to `Fields` (also exercised directly by tests).
fn decode(ins: u32) -> Fields {
    let class = classify(ins);
    decode_class(ins, class).unwrap_or_else(|| {
        let kind = if vector::lower(ins).is_some() { k::Vector } else { k::Slow };
        Fields { kind, class, imm: u64::from(ins), ..Fields::default() }
    })
}

fn decode_class(ins: u32, class: u8) -> Option<Fields> {
    use Kind::*;
    let d = Fields { class, ..Fields::default() };
    let rd = ins & 31;
    let rn = (ins >> 5) & 31;
    let rm = (ins >> 16) & 31;
    let wide = ins >> 31 != 0;
    let bits = if wide { 64 } else { 32 };
    let read = |r: u32| r as u8;
    let write = |r: u32| if r == 31 { SINK as u8 } else { r as u8 };
    let stack = |r: u32| if r == 31 { SP as u8 } else { r as u8 };
    let width = |x: Kind, w: Kind| if wide { x } else { w };
    let branch19 = signed(u64::from((ins >> 5) & 0x7ffff), 19);
    Some(match class {
        0 => return load_store(ins),
        1 => return pair(ins),
        2 => {
            if (ins >> 22) & 3 > 1 {
                return None;
            }
            let imm = u64::from((ins >> 10) & 0xfff) << if ins & (1 << 22) != 0 { 12 } else { 0 };
            let sub = ins & (1 << 30) != 0;
            let flags = ins & (1 << 29) != 0;
            let (kind, imm) = match (sub, flags) {
                (false, false) => (width(AddImm64, AddImm32), imm),
                (true, false) => (width(AddImm64, AddImm32), imm.wrapping_neg()),
                (false, true) => (width(AddsImm64, AddsImm32), imm),
                (true, true) => (width(SubsImm64, SubsImm32), imm),
            };
            Fields { kind, rd: if flags { write(rd) } else { stack(rd) }, rn: stack(rn), imm, ..d }
        }
        3 => Fields { kind: Bcond, a: (ins & 15) as u8, imm: branch19, ..d },
        4 => Fields { kind: if wide { Bl } else { B }, imm: signed(u64::from(ins & 0x03ffffff), 26), ..d },
        5 => {
            let kind = if ins & (1 << 24) != 0 { width(Cbnz64, Cbnz32) } else { width(Cbz64, Cbz32) };
            Fields { kind, rn: read(rd), imm: branch19, ..d }
        }
        6 => {
            let shift = (ins >> 22) & 3;
            let amount = (ins >> 10) & 63;
            if shift == 3 || (!wide && amount >= 32) {
                return None;
            }
            let select = ((ins >> 29) & 3) as usize;
            let kind = if shift == 0 {
                [[Add32, Adds32, Sub32, Subs32], [Add64, Adds64, Sub64, Subs64]][usize::from(wide)][select]
            } else {
                width(Shifted64, Shifted32)
            };
            Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), a: select as u8, b: shift as u8, c: amount as u8, ..d }
        }
        7 => {
            let shift = (ins >> 22) & 3;
            let amount = (ins >> 10) & 63;
            if !wide && amount >= 32 {
                return None;
            }
            let select = ((ins >> 29) & 3) as usize;
            let invert = if ins & (1 << 21) != 0 { u64::MAX } else { 0 };
            if shift == 0 && amount == 0 && invert == 0 && select == 1 && rn == 31 {
                return Some(Fields { kind: width(Mov64, Mov32), rd: write(rd), rm: read(rm), ..d });
            }
            let kind = if shift == 0 {
                [[And32, Orr32, Eor32, Ands32], [And64, Orr64, Eor64, Ands64]][usize::from(wide)][select]
            } else {
                width(Shifted64, Shifted32)
            };
            Fields {
                kind,
                rd: write(rd),
                rn: read(rn),
                rm: read(rm),
                a: 4 + select as u8,
                b: shift as u8,
                c: amount as u8,
                imm: invert,
                ..d
            }
        }
        8 => Fields { kind: width(Mov64, Mov32), rd: write(rd), rm: read(rm), ..d },
        9 => Fields { kind: if ins & (1 << 21) != 0 { Blr } else { Br }, rn: read(rn), ..d },
        10 => {
            let page = ins & (1 << 31) != 0;
            let imm = signed(u64::from(((ins >> 5) & 0x7ffff) << 2 | ((ins >> 29) & 3)), 21);
            Fields { kind: if page { Adrp } else { Adr }, rd: write(rd), imm: if page { imm << 12 } else { imm }, ..d }
        }
        11 => {
            let bit = ((ins >> 31) << 5) | ((ins >> 19) & 31);
            let imm = signed(u64::from((ins >> 5) & 0x3fff), 14);
            Fields { kind: if ins & (1 << 24) != 0 { Tbnz } else { Tbz }, rn: read(rd), a: bit as u8, imm, ..d }
        }
        12 => {
            let shift = ((ins >> 21) & 3) * 16;
            if !wide && shift >= 32 {
                return None;
            }
            let imm = u64::from((ins >> 5) & 0xffff) << shift;
            match (ins >> 29) & 3 {
                0 => Fields { kind: MovImm, rd: write(rd), imm: if wide { !imm } else { (!imm) & 0xffff_ffff }, ..d },
                2 => Fields { kind: MovImm, rd: write(rd), imm, ..d },
                3 => Fields {
                    kind: width(MovK64, MovK32),
                    rd: write(rd),
                    rn: read(rd),
                    a: shift as u8,
                    imm: u64::from((ins >> 5) & 0xffff),
                    ..d
                },
                _ => return None,
            }
        }
        13 => {
            let r = (ins >> 16) & 63;
            let s = (ins >> 10) & 63;
            if ((ins >> 22) & 1) != u32::from(wide) || (!wide && (s >= 32 || r >= 32)) {
                return None;
            }
            let (element, top) = bitmasks(ins, false)?;
            if (ins >> 29) & 3 == 1 {
                let replaced = element & top;
                let imm = if wide { replaced } else { replaced & 0xffff_ffff };
                return Some(Fields { kind: width(Bfm64, Bfm32), rd: write(rd), rn: read(rn), rm: read(rd), a: r as u8, imm, ..d });
            }
            let kind = match (ins >> 29) & 3 {
                0 => width(Sbfm64, Sbfm32),
                2 => width(Ubfm64, Ubfm32),
                _ => return None,
            };
            let up = bits - 1 - s;
            let (down, back) = if s >= r { (up + r, 0) } else { (up, bits - r) };
            Fields { kind, rd: write(rd), rn: read(rn), a: up as u8, b: down as u8, c: back as u8, ..d }
        }
        14 => {
            let (wmask, _) = bitmasks(ins, true)?;
            let select = ((ins >> 29) & 3) as usize;
            let kind = [[AndImm32, OrrImm32, EorImm32, AndsImm32], [AndImm64, OrrImm64, EorImm64, AndsImm64]][usize::from(wide)][select];
            let rd = if select == 3 { write(rd) } else { stack(rd) };
            Fields { kind, rd, rn: read(rn), imm: if wide { wmask } else { wmask & 0xffff_ffff }, ..d }
        }
        15 => {
            let sub = u8::from(ins & (1 << 30) != 0);
            let flags = u8::from(ins & (1 << 29) != 0);
            Fields { kind: width(Adc64, Adc32), rd: write(rd), rn: read(rn), rm: read(rm), a: sub, b: flags, ..d }
        }
        16 => {
            if ins & (1 << 29) != 0 || ins & (1 << 11) != 0 {
                return None;
            }
            let imm = if ins & (1 << 30) != 0 { u64::MAX } else { 0 };
            let kind = width(Csel64, Csel32);
            Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), a: ((ins >> 12) & 15) as u8, b: ((ins >> 10) & 1) as u8, imm, ..d }
        }
        17 => {
            if ins & (1 << 29) == 0 || ins & (1 << 10) != 0 || ins & (1 << 4) != 0 {
                return None;
            }
            let kind = if ins & (1 << 30) != 0 { width(Ccmp64, Ccmp32) } else { width(Ccmn64, Ccmn32) };
            let (rm, imm) = if ins & (1 << 11) != 0 { (ZR as u8, u64::from(rm)) } else { (read(rm), 0) };
            Fields { kind, rn: read(rn), rm, a: ((ins >> 12) & 15) as u8, b: (ins & 15) as u8, imm, ..d }
        }
        18 => {
            let shift = (ins >> 10) & 7;
            if shift > 4 || (ins >> 22) & 3 != 0 {
                return None;
            }
            let select = ((ins >> 29) & 3) as u8;
            let (a, b) = (((ins >> 13) & 7) as u8, shift as u8);
            if wide && select & 1 == 0 {
                let kind = if select != 0 { SubExt64 } else { AddExt64 };
                Fields { kind, rd: stack(rd), rn: stack(rn), rm: read(rm), a, b, ..d }
            } else {
                let rd = if select & 1 != 0 { write(rd) } else { stack(rd) };
                Fields { kind: width(Extended64, Extended32), rd, rn: stack(rn), rm: read(rm), a, b, c: select, ..d }
            }
        }
        19 => {
            let shift = (ins >> 10) & 63;
            if shift >= bits || ins & (1 << 21) != 0 || (ins >> 22) & 1 != u32::from(wide) {
                return None;
            }
            if shift == 0 {
                Fields { kind: width(Mov64, Mov32), rd: write(rd), rm: read(rm), ..d }
            } else {
                Fields {
                    kind: width(Extr64, Extr32),
                    rd: write(rd),
                    rn: read(rn),
                    rm: read(rm),
                    a: shift as u8,
                    b: (bits - shift) as u8,
                    ..d
                }
            }
        }
        20 => {
            if (ins >> 29) & 3 != 0 {
                return None;
            }
            let kind = match ((ins >> 21) & 7, wide, ins & (1 << 15) != 0) {
                (0, true, false) => Madd64,
                (0, true, true) => Msub64,
                (0, false, false) => Madd32,
                (0, false, true) => Msub32,
                (1, true, false) => Smaddl,
                (5, true, false) => Umaddl,
                (2, true, false) => Smulh,
                (6, true, false) => Umulh,
                _ => return None,
            };
            Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), a: ((ins >> 10) & 31) as u8, ..d }
        }
        21 => {
            let kind = if ins & (1 << 10) != 0 { width(Sdiv64, Sdiv32) } else { width(Udiv64, Udiv32) };
            Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), ..d }
        }
        22 => {
            let kind = match (ins >> 10) & 3 {
                0 => width(Lslv64, Lslv32),
                1 => width(Lsrv64, Lsrv32),
                2 => width(Asrv64, Asrv32),
                _ => width(Rorv64, Rorv32),
            };
            Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), ..d }
        }
        23 => {
            let kind = match ((ins >> 10) & 7, wide) {
                (0, _) => width(Rbit64, Rbit32),
                (2, false) => RevW,
                (2, true) => Rev32,
                (3, true) => Rev64,
                _ => return None,
            };
            Fields { kind, rd: write(rd), rn: read(rn), ..d }
        }
        24 => Fields { kind: width(Clz64, Clz32), rd: write(rd), rn: read(rn), ..d },
        25 => {
            let load = ins & (1 << 22) != 0;
            let ordered = ins & (1 << 23) != 0;
            if ins & (1 << 21) != 0 || ordered && ins & (1 << 15) == 0 {
                return None;
            }
            let kind = match (ins >> 30, load, ordered) {
                (3, true, true) => Ldar64,
                (2, true, true) => Ldar32,
                (3, true, false) => Ldxr64,
                (2, true, false) => Ldxr32,
                (3, false, true) => Stlr64,
                (2, false, true) => Stlr32,
                (3, false, false) => Stxr64,
                (2, false, false) => Stxr32,
                _ => return None,
            };
            Fields { kind, rd: if load { write(rd) } else { read(rd) }, rn: stack(rn), rm: write(rm), ..d }
        }
        26 => {
            let kind = match (ins & (1 << 26) != 0, ins >> 30) {
                (false, 0) => LdrLit32,
                (false, 1) => LdrLit64,
                _ => return None,
            };
            Fields { kind, rd: write(rd), imm: branch19, ..d }
        }
        27 => Fields { kind: Svc, ..d },
        28 | 29 => Fields { kind: Nop, ..d },
        30 => {
            let high = u8::from(ins & 0x00e00000 == 0x00a00000);
            let to_vector = ins & (1 << 16) != 0;
            if to_vector {
                Fields { kind: FmovGpToVec, rd: rd as u8, rn: read(rn), a: u8::from(wide), b: high, ..d }
            } else {
                Fields { kind: FmovVecToGp, rd: write(rd), rn: rn as u8, a: u8::from(wide), b: high, ..d }
            }
        }
        31 => {
            let op = (((ins >> 22) & 3) | ((ins >> 27) & 4)) as u8;
            let q = u8::from(ins & (1 << 30) != 0);
            Fields { kind: VecLogic, rd: rd as u8, rn: rn as u8, rm: rm as u8, a: op, b: q, ..d }
        }
        76 => Fields { kind: FmovScalar, rd: rd as u8, rn: rn as u8, a: u8::from(ins & (1 << 22) != 0), ..d },
        79 => Fields { kind: MrsFpcr, rd: write(rd), ..d },
        80 => Fields { kind: MrsFpsr, rd: write(rd), ..d },
        83 => Fields { kind: MrsDczid, rd: write(rd), ..d },
        84 => {
            let imm8 = u64::from(((ins >> 16) & 7) << 5 | ((ins >> 5) & 31));
            let cmode = (ins >> 12) & 15;
            let invert = ins & (1 << 29) != 0;
            let (ebits, mut value) = match cmode {
                0..=7 => (32u32, imm8 << ((cmode / 2) * 8)),
                8..=11 => (16, imm8 << (((cmode - 8) / 2) * 8)),
                12 | 13 => {
                    let shift = (cmode - 11) * 8;
                    (32, (imm8 << shift) | ((1u64 << shift) - 1))
                }
                14 if !invert => (8, imm8),
                14 => {
                    let mut expanded = 0u64;
                    for bit in 0..8 {
                        if imm8 & (1 << bit) != 0 {
                            expanded |= 0xffu64 << (bit * 8);
                        }
                    }
                    (64, expanded)
                }
                _ => return None,
            };
            if invert && cmode != 14 {
                value = (!value) & if ebits == 64 { u64::MAX } else { (1u64 << ebits) - 1 };
            }
            let mut lane64 = 0u64;
            for shift in (0..64).step_by(ebits as usize) {
                lane64 |= value << shift;
            }
            let q = u8::from(ins & (1 << 30) != 0);
            let mode = if cmode < 12 && cmode & 1 != 0 { if invert { 2 } else { 1 } } else { 0 };
            Fields { kind: VecMovi, rd: rd as u8, a: q, b: mode, imm: lane64, ..d }
        }
        86 => {
            let imm = (ins >> 16) & 31;
            let size = imm.trailing_zeros();
            if size > 3 {
                return None;
            }
            let q = u8::from(ins & (1 << 30) != 0);
            Fields { kind: VecDupGp, rd: rd as u8, rn: read(rn), a: size as u8, b: q, ..d }
        }
        88 => Fields { kind: MrsTp, rd: write(rd), ..d },
        89 => Fields { kind: MsrTp, rn: read(rd), ..d },
        _ => return None,
    })
}

fn load_store(ins: u32) -> Option<Fields> {
    use Kind::*;
    let d = Fields::default();
    let rt = ins & 31;
    let rn = (ins >> 5) & 31;
    let rm = (ins >> 16) & 31;
    let vector = ins & (1 << 26) != 0;
    let opc = (ins >> 22) & 3;
    let size = 1usize << ((ins >> 30) + if vector && opc & 2 != 0 { 4 } else { 0 });
    if size > 16 || !vector && opc == 3 && size >= 4 {
        return None;
    }
    let base = if rn == 31 { SP as u8 } else { rn as u8 };
    let prefetch = !vector && opc == 2 && size == 8;
    let load = if vector { opc & 1 != 0 } else { opc != 0 };
    let rd = if !vector && load && rt == 31 { SINK as u8 } else { rt as u8 };
    if ins & (1 << 24) == 0 && ins & (1 << 21) != 0 {
        let option = (ins >> 13) & 7;
        if option & 2 == 0 || ins & 0xc00 != 0x800 {
            return None;
        }
        if prefetch {
            return Some(Fields { kind: Nop, ..d });
        }
        let shift = if ins & (1 << 12) != 0 { size.trailing_zeros() } else { 0 };
        if vector {
            let kind = match (size, load) {
                (4, false) => StrV32R,
                (4, true) => LdrV32R,
                (8, false) => StrV64R,
                (8, true) => LdrV64R,
                (16, false) => StrV128R,
                (16, true) => LdrV128R,
                _ => return None,
            };
            return Some(Fields { kind, rd, rn: base, rm: rm as u8, a: option as u8, b: shift as u8, ..d });
        }
        let kind = match (opc, size) {
            (0, 1) => Str8R,
            (0, 2) => Str16R,
            (0, 4) => Str32R,
            (0, 8) => Str64R,
            (1, 1) => Ldr8R,
            (1, 2) => Ldr16R,
            (1, 4) => Ldr32R,
            (1, 8) => Ldr64R,
            (2, 1) => Ldrs8xR,
            (2, 2) => Ldrs16xR,
            (2, 4) => Ldrs32xR,
            (3, 1) => Ldrs8wR,
            (3, 2) => Ldrs16wR,
            _ => return None,
        };
        return Some(Fields { kind, rd, rn: base, rm: rm as u8, a: option as u8, b: shift as u8, ..d });
    }
    let (address, writeback, updated) = if ins & (1 << 24) != 0 {
        (u64::from((ins >> 10) & 0xfff) * size as u64, 0, SINK as u8)
    } else {
        let offset = signed(u64::from((ins >> 12) & 511), 9);
        match (ins >> 10) & 3 {
            0 => (offset, 0, SINK as u8),
            2 if !vector => (offset, 0, SINK as u8),
            1 => (0, offset, base),
            3 => (offset, offset, base),
            _ => return None,
        }
    };
    if prefetch {
        return if updated == SINK as u8 { Some(Fields { kind: Nop, ..d }) } else { None };
    }
    let kind = if vector {
        match (size, load) {
            (4, false) => StrV32,
            (4, true) => LdrV32,
            (8, false) => StrV64,
            (8, true) => LdrV64,
            (16, false) => StrV128,
            (16, true) => LdrV128,
            _ => return None,
        }
    } else {
        match (opc, size) {
            (0, 1) => Str8,
            (0, 2) => Str16,
            (0, 4) => Str32,
            (0, 8) => Str64,
            (1, 1) => Ldr8,
            (1, 2) => Ldr16,
            (1, 4) => Ldr32,
            (1, 8) => Ldr64,
            (2, 1) => Ldrs8x,
            (2, 2) => Ldrs16x,
            (2, 4) => Ldrs32x,
            (3, 1) => Ldrs8w,
            (3, 2) => Ldrs16w,
            _ => return None,
        }
    };
    Some(Fields { kind, rd, rn: base, rm: updated, imm: offsets(address, writeback), ..d })
}

fn pair(ins: u32) -> Option<Fields> {
    use Kind::*;
    let vector = ins & (1 << 26) != 0;
    let load = ins & (1 << 22) != 0;
    let (kind, size): (_, u64) = match (vector, ins >> 30, load) {
        (false, 0, true) => (Ldp32, 4),
        (false, 0, false) => (Stp32, 4),
        (false, 2, true) => (Ldp64, 8),
        (false, 2, false) => (Stp64, 8),
        (true, 1, true) => (LdpV64, 8),
        (true, 1, false) => (StpV64, 8),
        (true, 2, true) => (LdpV128, 16),
        (true, 2, false) => (StpV128, 16),
        _ => return None,
    };
    let rt = ins & 31;
    let rt2 = (ins >> 10) & 31;
    let rn = (ins >> 5) & 31;
    let base = if rn == 31 { SP as u8 } else { rn as u8 };
    let offset = signed(u64::from((ins >> 15) & 127), 7).wrapping_mul(size);
    let register = |r: u32| if !vector && load && r == 31 { SINK as u8 } else { r as u8 };
    let (address, writeback, updated) = match (ins >> 23) & 3 {
        1 => (0, offset, base),
        3 => (offset, offset, base),
        _ => (offset, 0, SINK as u8),
    };
    Some(Fields {
        kind,
        rd: register(rt),
        rn: base,
        rm: register(rt2),
        a: updated,
        imm: offsets(address, writeback),
        class: 1,
        ..Fields::default()
    })
}

#[inline(always)]
fn index(value: u64, option: u8) -> u64 {
    if option & 1 != 0 {
        value
    } else if option & 4 != 0 {
        value as i32 as u64
    } else {
        u64::from(value as u32)
    }
}

#[inline(always)]
fn holds_lazy(cpu: &mut Cpu, cond: u8) -> bool {
    cpu.materialize_flags();
    CONDITIONS[usize::from(cond & 15)] >> (cpu.nzcv & 15) & 1 != 0
}

// ================================================================================================
// Tail-call dispatch macros
// ================================================================================================

macro_rules! cur_idx {
    ($ops:expr, $meta:expr) => {
        ($meta & 0xffff) - $ops.len()
    };
}

macro_rules! next_slice {
    ($cpu:expr, $space:expr, $code:expr, $rest:expr, $base:expr, $left:expr, $meta:expr) => {{
        let rest: &[Op] = $rest;
        if let Some(next) = rest.first() {
            return (next.handler)($cpu, $space, $code, rest, $base, $left, $meta);
        }
        let limit = $meta & 0xffff;
        $cpu.pc = $base.wrapping_add((limit as u64) << 2);
        $cpu.run_exit = Exit::Left as u8;
        return $left;
    }};
}

macro_rules! ref_exit {
    ($cpu:expr, $ops:expr, $base:expr, $left:expr, $meta:expr) => {{
        let rem_in_slice = $ops.len();
        let idx = ($meta & 0xffff) - rem_in_slice;
        $cpu.pc = $base.wrapping_add((idx as u64) << 2);
        $cpu.run_exit = Exit::Reference as u8;
        return $left + rem_in_slice as u64;
    }};
}

/// Jump to an in-page instruction index `target` (`0..1024`), with `$rest` being the unexecuted
/// suffix of the current slice (so `rem = left + rest.len()`).
macro_rules! jump_local {
    ($cpu:expr, $space:expr, $code:expr, $rest:expr, $target:expr, $base:expr, $left:expr, $meta:expr) => {{
        let target = ($target) & (WORDS - 1);
        let rest: &[Op] = $rest;
        let cur_after = ($meta & 0xffff) - rest.len();
        if target >= cur_after {
            let skip = target - cur_after;
            if let Some(target_slice) = rest.get(skip..)
                && let Some(next) = target_slice.first()
            {
                return (next.handler)($cpu, $space, $code, target_slice, $base, $left + skip as u64, $meta);
            }
        }
        let rem = $left + rest.len() as u64;
        if rem != 0 {
            let cur_slot = $meta >> 16;
            if let Some(page) = $code.pages.get(cur_slot) {
                let max_run = WORDS - target;
                let run = if rem < max_run as u64 { rem as usize } else { max_run };
                let new_limit = target + run;
                let new_left = rem - run as u64;
                let new_slice = &page.ops[target..new_limit];
                let new_meta = (cur_slot << 16) | new_limit;
                return (page.ops[target].handler)($cpu, $space, $code, new_slice, $base, new_left, new_meta);
            }
        }
        $cpu.pc = $base.wrapping_add((target as u64) << 2);
        $cpu.run_exit = Exit::Left as u8;
        return rem;
    }};
}

/// Jump to an arbitrary 64-bit `target_pc` (same page OR cross-page via `code.itlb`!).
macro_rules! jump_pc {
    ($cpu:expr, $space:expr, $code:expr, $rest:expr, $target_pc:expr, $base:expr, $left:expr, $meta:expr) => {{
        let target_pc = $target_pc;
        let rem = $left + $rest.len() as u64;
        if rem != 0 && target_pc & 3 == 0 {
            let off = target_pc.wrapping_sub($base);
            if off < 4096 {
                let cur_slot = $meta >> 16;
                if let Some(page) = $code.pages.get(cur_slot) {
                    let target = (off >> 2) as usize;
                    let max_run = WORDS - target;
                    let run = if rem < max_run as u64 { rem as usize } else { max_run };
                    let new_limit = target + run;
                    let new_left = rem - run as u64;
                    let new_slice = &page.ops[target..new_limit];
                    let new_meta = (cur_slot << 16) | new_limit;
                    return (page.ops[target].handler)($cpu, $space, $code, new_slice, $base, new_left, new_meta);
                }
            } else {
                let target_key = target_pc & !4095;
                let entry = $code.itlb[((target_key >> 12) as usize) & (ITLB_SIZE - 1)];
                if entry.key == target_key {
                    let slot = entry.slot as usize;
                    if let Some(page) = $code.pages.get(slot) {
                        let target = ((target_pc & 4095) >> 2) as usize;
                        let max_run = WORDS - target;
                        let run = if rem < max_run as u64 { rem as usize } else { max_run };
                        let new_limit = target + run;
                        let new_left = rem - run as u64;
                        let new_slice = &page.ops[target..new_limit];
                        let new_meta = (slot << 16) | new_limit;
                        return (page.ops[target].handler)($cpu, $space, $code, new_slice, target_key, new_left, new_meta);
                    }
                }
            }
        }
        $cpu.pc = target_pc;
        $cpu.run_exit = Exit::Left as u8;
        return rem;
    }};
}

/// Jump from a micro-loop handler to an in-page index `target` (`0..1024`) with exact remaining budget `rem`.
macro_rules! loop_goto {
    ($cpu:expr, $space:expr, $code:expr, $target:expr, $rem:expr, $base:expr, $meta:expr) => {{
        let target = ($target) & (WORDS - 1);
        let rem: u64 = $rem;
        if rem != 0 {
            let cur_slot = $meta >> 16;
            if let Some(page) = $code.pages.get(cur_slot) {
                let max_run = WORDS - target;
                let run = if rem < max_run as u64 { rem as usize } else { max_run };
                let new_limit = target + run;
                let new_left = rem - run as u64;
                let new_slice = &page.ops[target..new_limit];
                let new_meta = (cur_slot << 16) | new_limit;
                return (page.ops[target].handler)($cpu, $space, $code, new_slice, $base, new_left, new_meta);
            }
        }
        $cpu.pc = $base.wrapping_add((target as u64) << 2);
        $cpu.run_exit = Exit::Left as u8;
        return rem;
    }};
}

/// Jump from a micro-loop handler to an arbitrary 64-bit `target_pc` with exact remaining budget `rem`.
macro_rules! loop_jump_pc {
    ($cpu:expr, $space:expr, $code:expr, $target_pc:expr, $rem:expr, $base:expr, $meta:expr) => {{
        let target_pc: u64 = $target_pc;
        let rem: u64 = $rem;
        if rem != 0 && target_pc & 3 == 0 {
            let off = target_pc.wrapping_sub($base);
            if off < 4096 {
                let cur_slot = $meta >> 16;
                if let Some(page) = $code.pages.get(cur_slot) {
                    let target = (off >> 2) as usize;
                    let max_run = WORDS - target;
                    let run = if rem < max_run as u64 { rem as usize } else { max_run };
                    let new_limit = target + run;
                    let new_left = rem - run as u64;
                    let new_slice = &page.ops[target..new_limit];
                    let new_meta = (cur_slot << 16) | new_limit;
                    return (page.ops[target].handler)($cpu, $space, $code, new_slice, $base, new_left, new_meta);
                }
            } else {
                let target_key = target_pc & !4095;
                let entry = $code.itlb[((target_key >> 12) as usize) & (ITLB_SIZE - 1)];
                if entry.key == target_key {
                    let slot = entry.slot as usize;
                    if let Some(page) = $code.pages.get(slot) {
                        let target = ((target_pc & 4095) >> 2) as usize;
                        let max_run = WORDS - target;
                        let run = if rem < max_run as u64 { rem as usize } else { max_run };
                        let new_limit = target + run;
                        let new_left = rem - run as u64;
                        let new_slice = &page.ops[target..new_limit];
                        let new_meta = (slot << 16) | new_limit;
                        return (page.ops[target].handler)($cpu, $space, $code, new_slice, target_key, new_left, new_meta);
                    }
                }
            }
        }
        $cpu.pc = target_pc;
        $cpu.run_exit = Exit::Left as u8;
        return rem;
    }};
}

// The macros above are in scope from here on.
#[path = "vector.rs"]
mod vector;

// ================================================================================================
// Single-instruction tail-call handlers
// ================================================================================================

#[inline(never)]
fn op_undecoded(cpu: &mut Cpu, _space: &mut AddressSpace, _code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    ref_exit!(cpu, ops, base, left, meta)
}

#[inline(never)]
fn op_slow(cpu: &mut Cpu, _space: &mut AddressSpace, _code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    ref_exit!(cpu, ops, base, left, meta)
}

#[inline(never)]
fn op_nop(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((_, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_svc(cpu: &mut Cpu, _space: &mut AddressSpace, _code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let idx = cur_idx!(ops, meta);
    cpu.pc = base.wrapping_add(((idx + 1) as u64) << 2);
    cpu.run_exit = Exit::Svc as u8;
    left + (ops.len() - 1) as u64
}

#[inline(never)]
fn op_add_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32).wrapping_add(op.imm));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adds_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)];
    let b = u64::from(op.imm);
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_ADD64;
    cpu.x[p_rd(op.packed)] = a.wrapping_add(b);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adds_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)] as u32;
    let b = op.imm;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_ADD32;
    cpu.x[p_rd(op.packed)] = u64::from(a.wrapping_add(b));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_subs_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)];
    let b = u64::from(op.imm);
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_SUB64;
    cpu.x[p_rd(op.packed)] = a.wrapping_sub(b);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_subs_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)] as u32;
    let b = op.imm;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_SUB32;
    cpu.x[p_rd(op.packed)] = u64::from(a.wrapping_sub(b));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].wrapping_add(cpu.x[p_rm(op.packed)]);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32).wrapping_add(cpu.x[p_rm(op.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_sub64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].wrapping_sub(cpu.x[p_rm(op.packed)]);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_sub32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32).wrapping_sub(cpu.x[p_rm(op.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adds64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)];
    let b = cpu.x[p_rm(op.packed)];
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_ADD64;
    cpu.x[p_rd(op.packed)] = a.wrapping_add(b);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adds32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)] as u32;
    let b = cpu.x[p_rm(op.packed)] as u32;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_ADD32;
    cpu.x[p_rd(op.packed)] = u64::from(a.wrapping_add(b));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_subs64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)];
    let b = cpu.x[p_rm(op.packed)];
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_SUB64;
    cpu.x[p_rd(op.packed)] = a.wrapping_sub(b);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_subs32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)] as u32;
    let b = cpu.x[p_rm(op.packed)] as u32;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_SUB32;
    cpu.x[p_rd(op.packed)] = u64::from(a.wrapping_sub(b));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_and64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)] & cpu.x[p_rm(op.packed)];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_and32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32) & (cpu.x[p_rm(op.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_orr64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)] | cpu.x[p_rm(op.packed)];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_orr32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32) | (cpu.x[p_rm(op.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_eor64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)] ^ cpu.x[p_rm(op.packed)];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_eor32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32) ^ (cpu.x[p_rm(op.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ands64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v = cpu.x[p_rn(op.packed)] & cpu.x[p_rm(op.packed)];
    cpu.flag_a = v;
    cpu.flag_kind = FLAG_LOGIC64;
    cpu.x[p_rd(op.packed)] = v;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ands32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v = (cpu.x[p_rn(op.packed)] as u32) & (cpu.x[p_rm(op.packed)] as u32);
    cpu.flag_a = u64::from(v);
    cpu.flag_kind = FLAG_LOGIC32;
    cpu.x[p_rd(op.packed)] = u64::from(v);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

macro_rules! def_shifted32 {
    ($name:ident, $shift:expr, $combine:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let amount = u32::from(p_b(op.packed) & 31);
            let b = $shift(cpu.x[p_rm(op.packed)] as u32, amount);
            let a = cpu.x[p_rn(op.packed)] as u32;
            cpu.x[p_rd(op.packed)] = u64::from($combine(a, b));
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_shifted32!(op_add_lsl32, |v: u32, s: u32| v << s, |a: u32, b: u32| a.wrapping_add(b));
def_shifted32!(op_add_lsr32, |v: u32, s: u32| v >> s, |a: u32, b: u32| a.wrapping_add(b));
def_shifted32!(op_add_asr32, |v: u32, s: u32| ((v as i32) >> s) as u32, |a: u32, b: u32| a.wrapping_add(b));
def_shifted32!(op_sub_lsl32, |v: u32, s: u32| v << s, |a: u32, b: u32| a.wrapping_sub(b));
def_shifted32!(op_sub_lsr32, |v: u32, s: u32| v >> s, |a: u32, b: u32| a.wrapping_sub(b));
def_shifted32!(op_and_lsl32, |v: u32, s: u32| v << s, |a: u32, b: u32| a & b);
def_shifted32!(op_and_lsr32, |v: u32, s: u32| v >> s, |a: u32, b: u32| a & b);
def_shifted32!(op_and_ror32, |v: u32, s: u32| v.rotate_right(s), |a: u32, b: u32| a & b);
def_shifted32!(op_orr_lsl32, |v: u32, s: u32| v << s, |a: u32, b: u32| a | b);
def_shifted32!(op_orr_lsr32, |v: u32, s: u32| v >> s, |a: u32, b: u32| a | b);
def_shifted32!(op_orr_ror32, |v: u32, s: u32| v.rotate_right(s), |a: u32, b: u32| a | b);
def_shifted32!(op_eor_lsl32, |v: u32, s: u32| v << s, |a: u32, b: u32| a ^ b);
def_shifted32!(op_eor_lsr32, |v: u32, s: u32| v >> s, |a: u32, b: u32| a ^ b);
def_shifted32!(op_eor_ror32, |v: u32, s: u32| v.rotate_right(s), |a: u32, b: u32| a ^ b);
def_shifted32!(op_bic_lsl32, |v: u32, s: u32| v << s, |a: u32, b: u32| a & !b);
def_shifted32!(op_bic_lsr32, |v: u32, s: u32| v >> s, |a: u32, b: u32| a & !b);
def_shifted32!(op_orn_lsl32, |v: u32, s: u32| v << s, |a: u32, b: u32| a | !b);
def_shifted32!(op_eon_ror32, |v: u32, s: u32| v.rotate_right(s), |a: u32, b: u32| a ^ !b);

macro_rules! def_shifted64 {
    ($name:ident, $shift:expr, $combine:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let amount = u32::from(p_b(op.packed));
            let b = $shift(cpu.x[p_rm(op.packed)], amount);
            let a = cpu.x[p_rn(op.packed)];
            cpu.x[p_rd(op.packed)] = $combine(a, b);
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_shifted64!(op_add_lsl64, |v: u64, s: u32| v << s, |a: u64, b: u64| a.wrapping_add(b));
def_shifted64!(op_add_lsr64, |v: u64, s: u32| v >> s, |a: u64, b: u64| a.wrapping_add(b));
def_shifted64!(op_add_asr64, |v: u64, s: u32| ((v as i64) >> s) as u64, |a: u64, b: u64| a.wrapping_add(b));
def_shifted64!(op_sub_lsl64, |v: u64, s: u32| v << s, |a: u64, b: u64| a.wrapping_sub(b));
def_shifted64!(op_sub_lsr64, |v: u64, s: u32| v >> s, |a: u64, b: u64| a.wrapping_sub(b));
def_shifted64!(op_and_lsl64, |v: u64, s: u32| v << s, |a: u64, b: u64| a & b);
def_shifted64!(op_and_lsr64, |v: u64, s: u32| v >> s, |a: u64, b: u64| a & b);
def_shifted64!(op_orr_lsl64, |v: u64, s: u32| v << s, |a: u64, b: u64| a | b);
def_shifted64!(op_orr_lsr64, |v: u64, s: u32| v >> s, |a: u64, b: u64| a | b);
def_shifted64!(op_eor_lsl64, |v: u64, s: u32| v << s, |a: u64, b: u64| a ^ b);
def_shifted64!(op_eor_lsr64, |v: u64, s: u32| v >> s, |a: u64, b: u64| a ^ b);
def_shifted64!(op_eor_ror64, |v: u64, s: u32| v.rotate_right(s), |a: u64, b: u64| a ^ b);
def_shifted64!(op_bic_lsl64, |v: u64, s: u32| v << s, |a: u64, b: u64| a & !b);
def_shifted64!(op_orn_lsl64, |v: u64, s: u32| v << s, |a: u64, b: u64| a | !b);

#[inline(never)]
fn op_ror_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rm(op.packed)].rotate_right(u32::from(p_a(op.packed)));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ror_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rm(op.packed)] as u32).rotate_right(u32::from(p_a(op.packed) & 31)));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_shifted64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let amount = u32::from(p_b(op.packed));
    let b = cpu.x[p_rm(op.packed)];
    let b = match p_c(op.packed) {
        0 => b << amount,
        1 => b >> amount,
        2 => (b as i64 >> amount) as u64,
        _ => b.rotate_right(amount),
    } ^ (op.imm as i32 as i64 as u64);
    let a = cpu.x[p_rn(op.packed)];
    cpu.x[p_rd(op.packed)] = match p_a(op.packed) {
        0 => a.wrapping_add(b),
        1 => {
            cpu.flag_a = a;
            cpu.flag_b = b;
            cpu.flag_kind = FLAG_ADD64;
            a.wrapping_add(b)
        }
        2 => a.wrapping_sub(b),
        3 => {
            cpu.flag_a = a;
            cpu.flag_b = b;
            cpu.flag_kind = FLAG_SUB64;
            a.wrapping_sub(b)
        }
        4 => a & b,
        5 => a | b,
        6 => a ^ b,
        _ => {
            let v = a & b;
            cpu.flag_a = v;
            cpu.flag_kind = FLAG_LOGIC64;
            v
        }
    };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_shifted32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let amount = u32::from(p_b(op.packed) & 31);
    let b = cpu.x[p_rm(op.packed)] as u32;
    let b = match p_c(op.packed) {
        0 => b << amount,
        1 => b >> amount,
        2 => (b as i32 >> amount) as u32,
        _ => b.rotate_right(amount),
    } ^ op.imm;
    let a = cpu.x[p_rn(op.packed)] as u32;
    cpu.x[p_rd(op.packed)] = match p_a(op.packed) {
        0 => u64::from(a.wrapping_add(b)),
        1 => {
            cpu.flag_a = u64::from(a);
            cpu.flag_b = u64::from(b);
            cpu.flag_kind = FLAG_ADD32;
            u64::from(a.wrapping_add(b))
        }
        2 => u64::from(a.wrapping_sub(b)),
        3 => {
            cpu.flag_a = u64::from(a);
            cpu.flag_b = u64::from(b);
            cpu.flag_kind = FLAG_SUB32;
            u64::from(a.wrapping_sub(b))
        }
        4 => u64::from(a & b),
        5 => u64::from(a | b),
        6 => u64::from(a ^ b),
        _ => {
            let v = a & b;
            cpu.flag_a = u64::from(v);
            cpu.flag_kind = FLAG_LOGIC32;
            u64::from(v)
        }
    };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add_ext64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] =
        cpu.x[p_rn(op.packed)].wrapping_add(extend(cpu.x[p_rm(op.packed)], u32::from(p_a(op.packed))) << (p_b(op.packed) & 7));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_sub_ext64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] =
        cpu.x[p_rn(op.packed)].wrapping_sub(extend(cpu.x[p_rm(op.packed)], u32::from(p_a(op.packed))) << (p_b(op.packed) & 7));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_extended64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = extend(cpu.x[p_rm(op.packed)], u32::from(p_a(op.packed))) << (p_b(op.packed) & 7);
    let a = cpu.x[p_rn(op.packed)];
    cpu.x[p_rd(op.packed)] = match p_c(op.packed) {
        0 => a.wrapping_add(b),
        1 => {
            cpu.flag_a = a;
            cpu.flag_b = b;
            cpu.flag_kind = FLAG_ADD64;
            a.wrapping_add(b)
        }
        2 => a.wrapping_sub(b),
        _ => {
            cpu.flag_a = a;
            cpu.flag_b = b;
            cpu.flag_kind = FLAG_SUB64;
            a.wrapping_sub(b)
        }
    };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_extended32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = (extend(cpu.x[p_rm(op.packed)], u32::from(p_a(op.packed))) << (p_b(op.packed) & 7)) as u32;
    let a = cpu.x[p_rn(op.packed)] as u32;
    cpu.x[p_rd(op.packed)] = match p_c(op.packed) {
        0 => u64::from(a.wrapping_add(b)),
        1 => {
            cpu.flag_a = u64::from(a);
            cpu.flag_b = u64::from(b);
            cpu.flag_kind = FLAG_ADD32;
            u64::from(a.wrapping_add(b))
        }
        2 => u64::from(a.wrapping_sub(b)),
        _ => {
            cpu.flag_a = u64::from(a);
            cpu.flag_b = u64::from(b);
            cpu.flag_kind = FLAG_SUB32;
            u64::from(a.wrapping_sub(b))
        }
    };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rm(op.packed)];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(cpu.x[p_rm(op.packed)] as u32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(op.imm);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov_const64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if let Some(v) = code.page_const(meta, op.imm) {
        cpu.x[p_rd(op.packed)] = v;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_movk64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let shift = p_a(op.packed) & 63;
    cpu.x[p_rd(op.packed)] = (cpu.x[p_rn(op.packed)] & !(0xffffu64 << shift)) | (u64::from(op.imm) << shift);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_movk32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let shift = p_a(op.packed) & 31;
    cpu.x[p_rd(op.packed)] = u64::from(((cpu.x[p_rn(op.packed)] as u32) & !(0xffffu32 << shift)) | (op.imm << shift));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_and_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if let Some(mask) = code.page_const(meta, op.imm) {
        cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)] & mask;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_and_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32) & op.imm);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_orr_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if let Some(mask) = code.page_const(meta, op.imm) {
        cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)] | mask;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_orr_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32) | op.imm);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_eor_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if let Some(mask) = code.page_const(meta, op.imm) {
        cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)] ^ mask;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_eor_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32) ^ op.imm);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ands_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if let Some(mask) = code.page_const(meta, op.imm) {
        let v = cpu.x[p_rn(op.packed)] & mask;
        cpu.flag_a = v;
        cpu.flag_kind = FLAG_LOGIC64;
        cpu.x[p_rd(op.packed)] = v;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ands_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v = (cpu.x[p_rn(op.packed)] as u32) & op.imm;
    cpu.flag_a = u64::from(v);
    cpu.flag_kind = FLAG_LOGIC32;
    cpu.x[p_rd(op.packed)] = u64::from(v);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ubfm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let up = p_a(op.packed);
    let down = p_b(op.packed);
    let back = op.imm & 63;
    cpu.x[p_rd(op.packed)] = ((cpu.x[p_rn(op.packed)] << up) >> down) << back;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ubfm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let up = p_a(op.packed) & 31;
    let down = p_b(op.packed) & 31;
    let back = op.imm & 31;
    cpu.x[p_rd(op.packed)] = u64::from((((cpu.x[p_rn(op.packed)] as u32) << up) >> down) << back);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_sbfm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let up = p_a(op.packed);
    let down = p_b(op.packed);
    let back = op.imm & 63;
    cpu.x[p_rd(op.packed)] = ((((cpu.x[p_rn(op.packed)] << up) as i64) >> down) as u64) << back;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_sbfm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let up = p_a(op.packed) & 31;
    let down = p_b(op.packed) & 31;
    let back = op.imm & 31;
    cpu.x[p_rd(op.packed)] = u64::from((((((cpu.x[p_rn(op.packed)] as u32) << up) as i32) >> down) as u32) << back);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_bfm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if let Some(mask) = code.page_const(meta, op.imm) {
        cpu.x[p_rd(op.packed)] = (cpu.x[p_rm(op.packed)] & !mask) | (cpu.x[p_rn(op.packed)].rotate_right(u32::from(p_a(op.packed))) & mask);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_bfm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let mask = op.imm;
    cpu.x[p_rd(op.packed)] = u64::from(
        ((cpu.x[p_rm(op.packed)] as u32) & !mask) | ((cpu.x[p_rn(op.packed)] as u32).rotate_right(u32::from(p_a(op.packed))) & mask),
    );
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_extr64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = (cpu.x[p_rm(op.packed)] >> p_a(op.packed)) | (cpu.x[p_rn(op.packed)] << p_b(op.packed));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_extr32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = p_a(op.packed) & 31;
    let b = p_b(op.packed) & 31;
    cpu.x[p_rd(op.packed)] = u64::from(((cpu.x[p_rm(op.packed)] as u32) >> a) | ((cpu.x[p_rn(op.packed)] as u32) << b));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_csel64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v = if holds_lazy(cpu, p_a(op.packed)) {
        cpu.x[p_rn(op.packed)]
    } else {
        (cpu.x[p_rm(op.packed)] ^ (op.imm as i32 as i64 as u64)).wrapping_add(u64::from(p_b(op.packed)))
    };
    cpu.x[p_rd(op.packed)] = v;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_csel32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v = if holds_lazy(cpu, p_a(op.packed)) {
        cpu.x[p_rn(op.packed)]
    } else {
        (cpu.x[p_rm(op.packed)] ^ (op.imm as i32 as i64 as u64)).wrapping_add(u64::from(p_b(op.packed)))
    };
    cpu.x[p_rd(op.packed)] = u64::from(v as u32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ccmp64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if holds_lazy(cpu, p_a(op.packed)) {
        cpu.flag_a = cpu.x[p_rn(op.packed)];
        cpu.flag_b = cpu.x[p_rm(op.packed)].wrapping_add(u64::from(op.imm));
        cpu.flag_kind = FLAG_SUB64;
    } else {
        cpu.nzcv = p_b(op.packed);
        cpu.flag_kind = FLAG_READY;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ccmp32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if holds_lazy(cpu, p_a(op.packed)) {
        cpu.flag_a = u64::from(cpu.x[p_rn(op.packed)] as u32);
        cpu.flag_b = u64::from((cpu.x[p_rm(op.packed)] as u32).wrapping_add(op.imm));
        cpu.flag_kind = FLAG_SUB32;
    } else {
        cpu.nzcv = p_b(op.packed);
        cpu.flag_kind = FLAG_READY;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ccmn64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if holds_lazy(cpu, p_a(op.packed)) {
        cpu.flag_a = cpu.x[p_rn(op.packed)];
        cpu.flag_b = cpu.x[p_rm(op.packed)].wrapping_add(u64::from(op.imm));
        cpu.flag_kind = FLAG_ADD64;
    } else {
        cpu.nzcv = p_b(op.packed);
        cpu.flag_kind = FLAG_READY;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ccmn32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if holds_lazy(cpu, p_a(op.packed)) {
        cpu.flag_a = u64::from(cpu.x[p_rn(op.packed)] as u32);
        cpu.flag_b = u64::from((cpu.x[p_rm(op.packed)] as u32).wrapping_add(op.imm));
        cpu.flag_kind = FLAG_ADD32;
    } else {
        cpu.nzcv = p_b(op.packed);
        cpu.flag_kind = FLAG_READY;
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_madd64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_a(op.packed) as usize].wrapping_add(cpu.x[p_rn(op.packed)].wrapping_mul(cpu.x[p_rm(op.packed)]));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_madd32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(
        (cpu.x[p_a(op.packed) as usize] as u32).wrapping_add((cpu.x[p_rn(op.packed)] as u32).wrapping_mul(cpu.x[p_rm(op.packed)] as u32)),
    );
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_msub64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_a(op.packed) as usize].wrapping_sub(cpu.x[p_rn(op.packed)].wrapping_mul(cpu.x[p_rm(op.packed)]));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_msub32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(
        (cpu.x[p_a(op.packed) as usize] as u32).wrapping_sub((cpu.x[p_rn(op.packed)] as u32).wrapping_mul(cpu.x[p_rm(op.packed)] as u32)),
    );
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_smaddl(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_a(op.packed) as usize]
        .wrapping_add((cpu.x[p_rn(op.packed)] as i32 as i64).wrapping_mul(cpu.x[p_rm(op.packed)] as i32 as i64) as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_umaddl(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] =
        cpu.x[p_a(op.packed) as usize].wrapping_add(u64::from(cpu.x[p_rn(op.packed)] as u32) * u64::from(cpu.x[p_rm(op.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_umulh(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = ((u128::from(cpu.x[p_rn(op.packed)]) * u128::from(cpu.x[p_rm(op.packed)])) >> 64) as u64;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_smulh(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = ((i128::from(cpu.x[p_rn(op.packed)] as i64) * i128::from(cpu.x[p_rm(op.packed)] as i64)) >> 64) as u64;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_lslv64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)] << (cpu.x[p_rm(op.packed)] & 63);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_lslv32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32) << (cpu.x[p_rm(op.packed)] & 31));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_lsrv64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)] >> (cpu.x[p_rm(op.packed)] & 63);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_lsrv32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32) >> (cpu.x[p_rm(op.packed)] & 31));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_asrv64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = ((cpu.x[p_rn(op.packed)] as i64) >> (cpu.x[p_rm(op.packed)] & 63)) as u64;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_asrv32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(((cpu.x[p_rn(op.packed)] as i32) >> (cpu.x[p_rm(op.packed)] & 31)) as u32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_rorv64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].rotate_right((cpu.x[p_rm(op.packed)] & 63) as u32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_rorv32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32).rotate_right((cpu.x[p_rm(op.packed)] & 31) as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_udiv64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].checked_div(cpu.x[p_rm(op.packed)]).unwrap_or(0);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_udiv32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32).checked_div(cpu.x[p_rm(op.packed)] as u32).unwrap_or(0));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_sdiv64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let d = cpu.x[p_rm(op.packed)] as i64;
    cpu.x[p_rd(op.packed)] = if d == 0 { 0 } else { (cpu.x[p_rn(op.packed)] as i64).wrapping_div(d) as u64 };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_sdiv32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let d = cpu.x[p_rm(op.packed)] as i32;
    cpu.x[p_rd(op.packed)] = if d == 0 { 0 } else { u64::from((cpu.x[p_rn(op.packed)] as i32).wrapping_div(d) as u32) };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_clz64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(cpu.x[p_rn(op.packed)].leading_zeros());
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_clz32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32).leading_zeros());
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_rbit64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].reverse_bits();
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_rbit32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32).reverse_bits());
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_rev_w(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from((cpu.x[p_rn(op.packed)] as u32).swap_bytes());
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_rev32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].swap_bytes().rotate_right(32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_rev64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].swap_bytes();
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adr(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    cpu.x[p_rd(op.packed)] = base.wrapping_add((idx as u64) << 2).wrapping_add(op.imm as i32 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adrp(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = base.wrapping_add(((op.imm as i32 as i64) << 12) as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mrs_tp(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.thread_pointer;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_msr_tp(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.thread_pointer = cpu.x[p_rn(op.packed)];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ---- Branches (in-page direct + cross-page I-TLB) ----

#[inline(never)]
fn op_b_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    jump_local!(cpu, space, code, rest, op.imm as usize, base, left, meta)
}

#[inline(never)]
fn op_b_far(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_bl(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    cpu.x[30] = base.wrapping_add(((idx + 1) as u64) << 2);
    let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_bcond_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if holds_lazy(cpu, p_a(op.packed)) {
        jump_local!(cpu, space, code, rest, op.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_bcond_far(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    if holds_lazy(cpu, p_a(op.packed)) {
        let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
        jump_pc!(cpu, space, code, rest, target, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_cbz64_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if cpu.x[p_rn(op.packed)] == 0 {
        jump_local!(cpu, space, code, rest, op.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_cbz64_far(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    if cpu.x[p_rn(op.packed)] == 0 {
        let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
        jump_pc!(cpu, space, code, rest, target, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_cbz32_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if cpu.x[p_rn(op.packed)] as u32 == 0 {
        jump_local!(cpu, space, code, rest, op.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_cbz32_far(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    if cpu.x[p_rn(op.packed)] as u32 == 0 {
        let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
        jump_pc!(cpu, space, code, rest, target, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_cbnz64_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if cpu.x[p_rn(op.packed)] != 0 {
        jump_local!(cpu, space, code, rest, op.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_cbnz64_far(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    if cpu.x[p_rn(op.packed)] != 0 {
        let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
        jump_pc!(cpu, space, code, rest, target, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_cbnz32_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if cpu.x[p_rn(op.packed)] as u32 != 0 {
        jump_local!(cpu, space, code, rest, op.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_cbnz32_far(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    if cpu.x[p_rn(op.packed)] as u32 != 0 {
        let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
        jump_pc!(cpu, space, code, rest, target, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_tbz_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if (cpu.x[p_rn(op.packed)] >> p_a(op.packed)) & 1 == 0 {
        jump_local!(cpu, space, code, rest, op.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_tbz_far(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    if (cpu.x[p_rn(op.packed)] >> p_a(op.packed)) & 1 == 0 {
        let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
        jump_pc!(cpu, space, code, rest, target, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_tbnz_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if (cpu.x[p_rn(op.packed)] >> p_a(op.packed)) & 1 != 0 {
        jump_local!(cpu, space, code, rest, op.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_tbnz_far(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    if (cpu.x[p_rn(op.packed)] >> p_a(op.packed)) & 1 != 0 {
        let target = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
        jump_pc!(cpu, space, code, rest, target, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let target = cpu.x[p_rn(op.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_blr(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    let target = cpu.x[p_rn(op.packed)];
    cpu.x[30] = base.wrapping_add(((idx + 1) as u64) << 2);
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

// ---- Loads & Stores (split non-writeback vs writeback — zero dead SINK writes!) ----

macro_rules! def_load_imm {
    ($name:ident, $wb_name:ident, $ty:ty, $conv:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
            let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
            cpu.x[p_rd(op.packed)] = $conv(<$ty>::from_le_bytes(bytes));
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
        #[inline(never)]
        fn $wb_name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let b = cpu.x[p_rn(op.packed)];
            let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
            let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
            cpu.x[p_rd(op.packed)] = $conv(<$ty>::from_le_bytes(bytes));
            cpu.x[p_rm(op.packed)] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_load_imm!(op_ldr8, op_ldr8_wb, u8, u64::from);
def_load_imm!(op_ldr16, op_ldr16_wb, u16, u64::from);
def_load_imm!(op_ldr32, op_ldr32_wb, u32, u64::from);
def_load_imm!(op_ldr64, op_ldr64_wb, u64, u64::from);
def_load_imm!(op_ldrs8x, op_ldrs8x_wb, u8, |v: u8| v as i8 as u64);
def_load_imm!(op_ldrs16x, op_ldrs16x_wb, u16, |v: u16| v as i16 as u64);
def_load_imm!(op_ldrs32x, op_ldrs32x_wb, u32, |v: u32| v as i32 as u64);
def_load_imm!(op_ldrs8w, op_ldrs8w_wb, u8, |v: u8| u64::from(v as i8 as u32));
def_load_imm!(op_ldrs16w, op_ldrs16w_wb, u16, |v: u16| u64::from(v as i16 as u32));

macro_rules! def_store_imm {
    ($name:ident, $wb_name:ident, $ty:ty) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
            if !space.store(addr, (cpu.x[p_rd(op.packed)] as $ty).to_le_bytes()) {
                ref_exit!(cpu, ops, base, left, meta);
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
        #[inline(never)]
        fn $wb_name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let b = cpu.x[p_rn(op.packed)];
            let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
            if !space.store(addr, (cpu.x[p_rd(op.packed)] as $ty).to_le_bytes()) {
                ref_exit!(cpu, ops, base, left, meta);
            }
            cpu.x[p_rm(op.packed)] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_store_imm!(op_str8, op_str8_wb, u8);
def_store_imm!(op_str16, op_str16_wb, u16);
def_store_imm!(op_str32, op_str32_wb, u32);
def_store_imm!(op_str64, op_str64_wb, u64);

macro_rules! def_load_reg {
    ($name:ident, $ty:ty, $conv:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[p_rn(op.packed)].wrapping_add(index(cpu.x[p_rm(op.packed)], p_a(op.packed)) << (p_b(op.packed) & 7));
            let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
            cpu.x[p_rd(op.packed)] = $conv(<$ty>::from_le_bytes(bytes));
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_load_reg!(op_ldr8_r, u8, u64::from);
def_load_reg!(op_ldr16_r, u16, u64::from);
def_load_reg!(op_ldr32_r, u32, u64::from);
def_load_reg!(op_ldr64_r, u64, u64::from);
def_load_reg!(op_ldrs8x_r, u8, |v: u8| v as i8 as u64);
def_load_reg!(op_ldrs16x_r, u16, |v: u16| v as i16 as u64);
def_load_reg!(op_ldrs32x_r, u32, |v: u32| v as i32 as u64);
def_load_reg!(op_ldrs8w_r, u8, |v: u8| u64::from(v as i8 as u32));
def_load_reg!(op_ldrs16w_r, u16, |v: u16| u64::from(v as i16 as u32));

macro_rules! def_store_reg {
    ($name:ident, $ty:ty) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[p_rn(op.packed)].wrapping_add(index(cpu.x[p_rm(op.packed)], p_a(op.packed)) << (p_b(op.packed) & 7));
            if !space.store(addr, (cpu.x[p_rd(op.packed)] as $ty).to_le_bytes()) {
                ref_exit!(cpu, ops, base, left, meta);
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_store_reg!(op_str8_r, u8);
def_store_reg!(op_str16_r, u16);
def_store_reg!(op_str32_r, u32);
def_store_reg!(op_str64_r, u64);

#[inline(never)]
fn op_ldr_lit64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    let addr = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    cpu.x[p_rd(op.packed)] = u64::from_le_bytes(bytes);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr_lit32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    let addr = base.wrapping_add(((idx as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    cpu.x[p_rd(op.packed)] = u64::from(u32::from_le_bytes(bytes));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ---- Pairs (split non-wb vs wb) ----

#[inline(never)]
fn op_ldp64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    let pair = u128::from_le_bytes(bytes);
    cpu.x[p_rd(op.packed)] = pair as u64;
    cpu.x[p_rm(op.packed)] = (pair >> 64) as u64;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldp64_wb(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    let pair = u128::from_le_bytes(bytes);
    cpu.x[p_rd(op.packed)] = pair as u64;
    cpu.x[p_rm(op.packed)] = (pair >> 64) as u64;
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldp32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    let pair = u64::from_le_bytes(bytes);
    cpu.x[p_rd(op.packed)] = u64::from(pair as u32);
    cpu.x[p_rm(op.packed)] = pair >> 32;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldp32_wb(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    let pair = u64::from_le_bytes(bytes);
    cpu.x[p_rd(op.packed)] = u64::from(pair as u32);
    cpu.x[p_rm(op.packed)] = pair >> 32;
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stp64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
    let pair = u128::from(cpu.x[p_rd(op.packed)]) | u128::from(cpu.x[p_rm(op.packed)]) << 64;
    if !space.store(addr, pair.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stp64_wb(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    let pair = u128::from(cpu.x[p_rd(op.packed)]) | u128::from(cpu.x[p_rm(op.packed)]) << 64;
    if !space.store(addr, pair.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stp32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
    let pair = u64::from(cpu.x[p_rd(op.packed)] as u32) | (cpu.x[p_rm(op.packed)] << 32);
    if !space.store(addr, pair.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stp32_wb(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    let pair = u64::from(cpu.x[p_rd(op.packed)] as u32) | (cpu.x[p_rm(op.packed)] << 32);
    if !space.store(addr, pair.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ---- Vector loads/stores/pairs ----

macro_rules! def_vload {
    ($name:ident, $wb:ident, $reg:ident, $ty:ty) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
            let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
            cpu.vectors[p_rd(op.packed) & 31] = u128::from(<$ty>::from_le_bytes(bytes));
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
        #[inline(never)]
        fn $wb(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let b = cpu.x[p_rn(op.packed)];
            let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
            let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
            cpu.vectors[p_rd(op.packed) & 31] = u128::from(<$ty>::from_le_bytes(bytes));
            cpu.x[p_rm(op.packed)] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
        #[inline(never)]
        fn $reg(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[p_rn(op.packed)].wrapping_add(index(cpu.x[p_rm(op.packed)], p_a(op.packed)) << (p_b(op.packed) & 7));
            let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
            cpu.vectors[p_rd(op.packed) & 31] = u128::from(<$ty>::from_le_bytes(bytes));
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_vload!(op_ldrv32, op_ldrv32_wb, op_ldrv32_r, u32);
def_vload!(op_ldrv64, op_ldrv64_wb, op_ldrv64_r, u64);
def_vload!(op_ldrv128, op_ldrv128_wb, op_ldrv128_r, u128);

macro_rules! def_vstore {
    ($name:ident, $wb:ident, $reg:ident, $ty:ty) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
            if !space.store(addr, (cpu.vectors[p_rd(op.packed) & 31] as $ty).to_le_bytes()) {
                ref_exit!(cpu, ops, base, left, meta);
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
        #[inline(never)]
        fn $wb(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let b = cpu.x[p_rn(op.packed)];
            let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
            if !space.store(addr, (cpu.vectors[p_rd(op.packed) & 31] as $ty).to_le_bytes()) {
                ref_exit!(cpu, ops, base, left, meta);
            }
            cpu.x[p_rm(op.packed)] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
        #[inline(never)]
        fn $reg(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some((op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[p_rn(op.packed)].wrapping_add(index(cpu.x[p_rm(op.packed)], p_a(op.packed)) << (p_b(op.packed) & 7));
            if !space.store(addr, (cpu.vectors[p_rd(op.packed) & 31] as $ty).to_le_bytes()) {
                ref_exit!(cpu, ops, base, left, meta);
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_vstore!(op_strv32, op_strv32_wb, op_strv32_r, u32);
def_vstore!(op_strv64, op_strv64_wb, op_strv64_r, u64);
def_vstore!(op_strv128, op_strv128_wb, op_strv128_r, u128);

#[inline(never)]
fn op_ldpv64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    let pair = u128::from_le_bytes(bytes);
    cpu.vectors[p_rd(op.packed) & 31] = u128::from(pair as u64);
    cpu.vectors[p_rm(op.packed) & 31] = pair >> 64;
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stpv64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    let pair = u128::from(cpu.vectors[p_rd(op.packed) & 31] as u64) | (cpu.vectors[p_rm(op.packed) & 31] << 64);
    if !space.store(addr, pair.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldpv128(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    if addr & 4095 > 4096 - 32 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let (Some(lo), Some(hi)) = (space.load(addr), space.load(addr.wrapping_add(16))) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.vectors[p_rd(op.packed) & 31] = u128::from_le_bytes(lo);
    cpu.vectors[p_rm(op.packed) & 31] = u128::from_le_bytes(hi);
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stpv128(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    if addr & 4095 > 4096 - 32 || !space.store(addr, cpu.vectors[p_rd(op.packed) & 31].to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    if !space.store(addr.wrapping_add(16), cpu.vectors[p_rm(op.packed) & 31].to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ---- Atomics / Exclusives ----

#[inline(never)]
fn op_ldar64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)];
    if addr & 7 != 0 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    cpu.x[p_rd(op.packed)] = u64::from_le_bytes(bytes);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldxr64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)];
    if addr & 7 != 0 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    cpu.x[p_rd(op.packed)] = u64::from_le_bytes(bytes);
    cpu.reservation = Some((addr, 8, space.arm_reservation()));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldar32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)];
    if addr & 3 != 0 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    cpu.x[p_rd(op.packed)] = u64::from(u32::from_le_bytes(bytes));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldxr32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)];
    if addr & 3 != 0 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(bytes) = space.load(addr) else { ref_exit!(cpu, ops, base, left, meta) };
    cpu.x[p_rd(op.packed)] = u64::from(u32::from_le_bytes(bytes));
    cpu.reservation = Some((addr, 4, space.arm_reservation()));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stlr64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)];
    if addr & 7 != 0 || !space.store(addr, cpu.x[p_rd(op.packed)].to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stlr32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)];
    if addr & 3 != 0 || !space.store(addr, (cpu.x[p_rd(op.packed)] as u32).to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stxr64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)];
    let held = cpu.reservation == Some((addr, 8, space.epoch()));
    if held && (addr & 7 != 0 || !space.store(addr, cpu.x[p_rd(op.packed)].to_le_bytes())) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.reservation = None;
    cpu.x[p_rm(op.packed)] = u64::from(!held);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stxr32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)];
    let held = cpu.reservation == Some((addr, 4, space.epoch()));
    if held && (addr & 3 != 0 || !space.store(addr, (cpu.x[p_rd(op.packed)] as u32).to_le_bytes())) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.reservation = None;
    cpu.x[p_rm(op.packed)] = u64::from(!held);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ---- Hot newly-specialized FP / SIMD / Carry / Sys handlers ----

#[inline(never)]
fn op_adc64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.materialize_flags();
    let a = cpu.x[p_rn(op.packed)];
    let b = if p_a(op.packed) != 0 { !cpu.x[p_rm(op.packed)] } else { cpu.x[p_rm(op.packed)] };
    let sum = u128::from(a) + u128::from(b) + u128::from((cpu.nzcv >> 1) & 1);
    let value = sum as u64;
    if p_b(op.packed) != 0 {
        let overflow = ((!(a ^ b) & (a ^ value)) >> 63) & 1 != 0;
        cpu.set_flags((value as i64) < 0, value == 0, sum > u128::from(u64::MAX), overflow);
    }
    cpu.x[p_rd(op.packed)] = value;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adc32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.materialize_flags();
    let a = u64::from(cpu.x[p_rn(op.packed)] as u32);
    let b = u64::from(if p_a(op.packed) != 0 { !(cpu.x[p_rm(op.packed)] as u32) } else { cpu.x[p_rm(op.packed)] as u32 });
    let sum = a + b + u64::from((cpu.nzcv >> 1) & 1);
    let value = sum as u32;
    if p_b(op.packed) != 0 {
        let overflow = ((!(a as u32 ^ b as u32) & (a as u32 ^ value)) >> 31) & 1 != 0;
        cpu.set_flags((value as i32) < 0, value == 0, sum > u64::from(u32::MAX), overflow);
    }
    cpu.x[p_rd(op.packed)] = u64::from(value);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_fmov_gp_to_vec(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rd = p_rd(op.packed) & 31;
    let raw = cpu.x[p_rn(op.packed)];
    let value = u128::from(if p_a(op.packed) != 0 { raw } else { u64::from(raw as u32) });
    cpu.vectors[rd] = if p_b(op.packed) != 0 { (cpu.vectors[rd] & u128::from(u64::MAX)) | (value << 64) } else { value };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_fmov_vec_to_gp(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let raw = (cpu.vectors[p_rn(op.packed) & 31] >> if p_b(op.packed) != 0 { 64 } else { 0 }) as u64;
    cpu.x[p_rd(op.packed)] = if p_a(op.packed) != 0 { raw } else { u64::from(raw as u32) };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_fmov_scalar(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v = cpu.vectors[p_rn(op.packed) & 31];
    cpu.vectors[p_rd(op.packed) & 31] = if p_a(op.packed) != 0 { u128::from(v as u64) } else { u128::from(v as u32) };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_vec_logic(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rd = p_rd(op.packed) & 31;
    let a = cpu.vectors[p_rn(op.packed) & 31];
    let b = cpu.vectors[p_rm(op.packed) & 31];
    let d = cpu.vectors[rd];
    let value = match p_a(op.packed) {
        0 => a & b,
        1 => a & !b,
        2 => a | b,
        3 => a | !b,
        4 => a ^ b,
        5 => (a & d) | (b & !d),
        6 => (a & b) | (d & !b),
        _ => (a & !b) | (d & b),
    };
    cpu.vectors[rd] = if p_b(op.packed) != 0 { value } else { value & u128::from(u64::MAX) };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mrs_fpcr(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(cpu.fpcr);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mrs_fpsr(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(cpu.fpsr);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mrs_dczid(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = 0x10;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_vec_movi(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if let Some(lane64) = code.page_const(meta, op.imm) {
        let rd = p_rd(op.packed) & 31;
        let vec = if p_a(op.packed) != 0 { u128::from(lane64) | (u128::from(lane64) << 64) } else { u128::from(lane64) };
        let res = match p_b(op.packed) {
            1 => cpu.vectors[rd] | vec,
            2 => cpu.vectors[rd] & vec,
            _ => vec,
        };
        cpu.vectors[rd] = if p_a(op.packed) != 0 { res } else { res & u128::from(u64::MAX) };
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_vec_dup_gp(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let raw = cpu.x[p_rn(op.packed)];
    let lane64 = match p_a(op.packed) {
        0 => u64::from_ne_bytes([raw as u8; 8]),
        1 => {
            let v = u64::from(raw as u16);
            v | (v << 16) | (v << 32) | (v << 48)
        }
        2 => {
            let v = u64::from(raw as u32);
            v | (v << 32)
        }
        _ => raw,
    };
    cpu.vectors[p_rd(op.packed) & 31] =
        if p_b(op.packed) != 0 { u128::from(lane64) | (u128::from(lane64) << 64) } else { u128::from(lane64) };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ================================================================================================
// Superinstructions (2-instruction macro-op fusion)
// Every fused handler checks `if idx + 1 >= limit { ref_exit!(...) }` so exact single-step /
// budget splits stay 100% architecturally identical.
// ================================================================================================

/// Evaluate `a - b` condition directly in Rust (unsigned 32-bit, zero NZCV bit-packing!).
#[inline(always)]
fn cond_sub32(cond: u8, a: u32, b: u32) -> bool {
    match cond & 15 {
        0 => a == b,
        1 => a != b,
        2 => a >= b,
        3 => a < b,
        4 => (a.wrapping_sub(b) as i32) < 0,
        5 => (a.wrapping_sub(b) as i32) >= 0,
        6 => (a as i32).overflowing_sub(b as i32).1,
        7 => !(a as i32).overflowing_sub(b as i32).1,
        8 => a > b,
        9 => a <= b,
        10 => (a as i32) >= (b as i32),
        11 => (a as i32) < (b as i32),
        12 => (a as i32) > (b as i32),
        13 => (a as i32) <= (b as i32),
        _ => true,
    }
}

/// Evaluate `a - b` condition directly in Rust (unsigned 64-bit, zero NZCV bit-packing!).
#[inline(always)]
fn cond_sub64(cond: u8, a: u64, b: u64) -> bool {
    match cond & 15 {
        0 => a == b,
        1 => a != b,
        2 => a >= b,
        3 => a < b,
        4 => (a.wrapping_sub(b) as i64) < 0,
        5 => (a.wrapping_sub(b) as i64) >= 0,
        6 => (a as i64).overflowing_sub(b as i64).1,
        7 => !(a as i64).overflowing_sub(b as i64).1,
        8 => a > b,
        9 => a <= b,
        10 => (a as i64) >= (b as i64),
        11 => (a as i64) < (b as i64),
        12 => (a as i64) > (b as i64),
        13 => (a as i64) <= (b as i64),
        _ => true,
    }
}

// Packing for in-page fused CMP (rd == SINK) + B.cond:
//   bits 0..6: rn, bits 6..12: rm (or cond), bits 12..22: target (0..1024), bits 22..26: cond
#[inline(always)]
const fn pack_cmp_br(rn: u8, rm: u8, target: usize, cond: u8) -> u32 {
    (rn as u32 & 63) | ((rm as u32 & 63) << 6) | (((target as u32) & 1023) << 12) | (((cond as u32) & 15) << 22)
}
#[inline(always)]
const fn cmp_br_rn(p: u32) -> usize {
    (p & 63) as usize
}
#[inline(always)]
const fn cmp_br_rm(p: u32) -> usize {
    ((p >> 6) & 63) as usize
}
#[inline(always)]
const fn cmp_br_target(p: u32) -> usize {
    ((p >> 12) & 1023) as usize
}
#[inline(always)]
const fn cmp_br_cond(p: u32) -> u8 {
    ((p >> 22) & 15) as u8
}

macro_rules! def_cmp_imm32_br {
    ($name:ident, $cmp:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let [op, _, rest @ ..] = ops else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let a = cpu.x[cmp_br_rn(op.packed)] as u32;
            let b = op.imm;
            cpu.flag_a = u64::from(a);
            cpu.flag_b = u64::from(b);
            cpu.flag_kind = FLAG_SUB32;
            if $cmp(a, b) {
                jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_cmp_imm32_br!(op_cmp_imm32_beq, |a: u32, b: u32| a == b);
def_cmp_imm32_br!(op_cmp_imm32_bne, |a: u32, b: u32| a != b);
def_cmp_imm32_br!(op_cmp_imm32_blo, |a: u32, b: u32| a < b);
def_cmp_imm32_br!(op_cmp_imm32_bhs, |a: u32, b: u32| a >= b);
def_cmp_imm32_br!(op_cmp_imm32_bls, |a: u32, b: u32| a <= b);
def_cmp_imm32_br!(op_cmp_imm32_bhi, |a: u32, b: u32| a > b);
def_cmp_imm32_br!(op_cmp_imm32_blt, |a: u32, b: u32| (a as i32) < (b as i32));
def_cmp_imm32_br!(op_cmp_imm32_bge, |a: u32, b: u32| (a as i32) >= (b as i32));
def_cmp_imm32_br!(op_cmp_imm32_ble, |a: u32, b: u32| (a as i32) <= (b as i32));
def_cmp_imm32_br!(op_cmp_imm32_bgt, |a: u32, b: u32| (a as i32) > (b as i32));

macro_rules! def_cmp_imm64_br {
    ($name:ident, $cmp:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let [op, _, rest @ ..] = ops else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let a = cpu.x[cmp_br_rn(op.packed)];
            let b = u64::from(op.imm);
            cpu.flag_a = a;
            cpu.flag_b = b;
            cpu.flag_kind = FLAG_SUB64;
            if $cmp(a, b) {
                jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_cmp_imm64_br!(op_cmp_imm64_beq, |a: u64, b: u64| a == b);
def_cmp_imm64_br!(op_cmp_imm64_bne, |a: u64, b: u64| a != b);
def_cmp_imm64_br!(op_cmp_imm64_blo, |a: u64, b: u64| a < b);
def_cmp_imm64_br!(op_cmp_imm64_bhs, |a: u64, b: u64| a >= b);
def_cmp_imm64_br!(op_cmp_imm64_bls, |a: u64, b: u64| a <= b);
def_cmp_imm64_br!(op_cmp_imm64_bhi, |a: u64, b: u64| a > b);
def_cmp_imm64_br!(op_cmp_imm64_blt, |a: u64, b: u64| (a as i64) < (b as i64));
def_cmp_imm64_br!(op_cmp_imm64_bge, |a: u64, b: u64| (a as i64) >= (b as i64));

macro_rules! def_cmp_reg32_br {
    ($name:ident, $cmp:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let [op, _, rest @ ..] = ops else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let a = cpu.x[cmp_br_rn(op.packed)] as u32;
            let b = cpu.x[cmp_br_rm(op.packed)] as u32;
            cpu.flag_a = u64::from(a);
            cpu.flag_b = u64::from(b);
            cpu.flag_kind = FLAG_SUB32;
            if $cmp(a, b) {
                jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_cmp_reg32_br!(op_cmp_reg32_beq, |a: u32, b: u32| a == b);
def_cmp_reg32_br!(op_cmp_reg32_bne, |a: u32, b: u32| a != b);
def_cmp_reg32_br!(op_cmp_reg32_blo, |a: u32, b: u32| a < b);
def_cmp_reg32_br!(op_cmp_reg32_bhs, |a: u32, b: u32| a >= b);
def_cmp_reg32_br!(op_cmp_reg32_blt, |a: u32, b: u32| (a as i32) < (b as i32));
def_cmp_reg32_br!(op_cmp_reg32_bge, |a: u32, b: u32| (a as i32) >= (b as i32));
def_cmp_reg32_br!(op_cmp_reg32_ble, |a: u32, b: u32| (a as i32) <= (b as i32));
def_cmp_reg32_br!(op_cmp_reg32_bgt, |a: u32, b: u32| (a as i32) > (b as i32));

macro_rules! def_cmp_reg64_br {
    ($name:ident, $cmp:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let [op, _, rest @ ..] = ops else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let a = cpu.x[cmp_br_rn(op.packed)];
            let b = cpu.x[cmp_br_rm(op.packed)];
            cpu.flag_a = a;
            cpu.flag_b = b;
            cpu.flag_kind = FLAG_SUB64;
            if $cmp(a, b) {
                jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_cmp_reg64_br!(op_cmp_reg64_beq, |a: u64, b: u64| a == b);
def_cmp_reg64_br!(op_cmp_reg64_bne, |a: u64, b: u64| a != b);
def_cmp_reg64_br!(op_cmp_reg64_blo, |a: u64, b: u64| a < b);
def_cmp_reg64_br!(op_cmp_reg64_bhs, |a: u64, b: u64| a >= b);
def_cmp_reg64_br!(op_cmp_reg64_bls, |a: u64, b: u64| a <= b);
def_cmp_reg64_br!(op_cmp_reg64_bhi, |a: u64, b: u64| a > b);
def_cmp_reg64_br!(op_cmp_reg64_blt, |a: u64, b: u64| (a as i64) < (b as i64));
def_cmp_reg64_br!(op_cmp_reg64_bge, |a: u64, b: u64| (a as i64) >= (b as i64));

/// Generic fused `SUBS rd, rn, #imm` + `B.cond target` (writes `rd` too! e.g. loop countdown `subs x0, x0, #1; b.ne`).
#[inline(never)]
fn op_subs_imm32_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[cmp_br_rn(op.packed)] as u32;
    let b = op.imm;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_SUB32;
    cpu.x[cmp_br_rm(op.packed)] = u64::from(a.wrapping_sub(b));
    if cond_sub32(cmp_br_cond(op.packed), a, b) {
        jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_subs_imm64_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[cmp_br_rn(op.packed)];
    let b = u64::from(op.imm);
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_SUB64;
    cpu.x[cmp_br_rm(op.packed)] = a.wrapping_sub(b);
    if cond_sub64(cmp_br_cond(op.packed), a, b) {
        jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adds_imm32_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[cmp_br_rn(op.packed)] as u32;
    let b = op.imm;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_ADD32;
    cpu.x[cmp_br_rm(op.packed)] = u64::from(a.wrapping_add(b));
    if holds_lazy(cpu, cmp_br_cond(op.packed)) {
        jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_adds_imm64_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[cmp_br_rn(op.packed)];
    let b = u64::from(op.imm);
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_ADD64;
    cpu.x[cmp_br_rm(op.packed)] = a.wrapping_add(b);
    if holds_lazy(cpu, cmp_br_cond(op.packed)) {
        jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_tst_imm32_beq(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v = (cpu.x[cmp_br_rn(op.packed)] as u32) & op.imm;
    cpu.flag_a = u64::from(v);
    cpu.flag_kind = FLAG_LOGIC32;
    if v == 0 {
        jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_tst_imm32_bne(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v = (cpu.x[cmp_br_rn(op.packed)] as u32) & op.imm;
    cpu.flag_a = u64::from(v);
    cpu.flag_kind = FLAG_LOGIC32;
    if v != 0 {
        jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `ADRP rd, page; ADD rd, rd, #imm` -> `base + rel_i32` (zero const-table lookup!).
#[inline(never)]
fn op_adrp_add(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = base.wrapping_add(op.imm as i32 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `ADRP r_adrp, page; LDR rd, [r_adrp, #off]` -> `base + rel_i32` (zero const-table lookup!).
#[inline(never)]
fn op_adrp_ldr64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = base.wrapping_add(op.imm as i32 as i64 as u64);
    let Some(bytes) = space.load(addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let r_adrp = p_rn(op.packed);
    if r_adrp != SINK {
        cpu.x[r_adrp] = addr & !4095;
    }
    cpu.x[p_rd(op.packed)] = u64::from_le_bytes(bytes);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `LDR{8,32,64} rd, [rn, #off]` + `CBZ/CBNZ rd, target` (in-page).
macro_rules! def_ldr_cbz {
    ($name:ident, $ty:ty, $is_nz:expr) => {
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let [op, _, rest @ ..] = ops else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let addr = cpu.x[cmp_br_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
            let Some(bytes) = space.load(addr) else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let v = <$ty>::from_le_bytes(bytes);
            cpu.x[cmp_br_rm(op.packed)] = u64::from(v);
            if (v != 0) == $is_nz {
                jump_local!(cpu, space, code, rest, cmp_br_target(op.packed), base, left, meta)
            }
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    };
}
def_ldr_cbz!(op_ldr8_cbz, u8, false);
def_ldr_cbz!(op_ldr8_cbnz, u8, true);
def_ldr_cbz!(op_ldr32_cbz, u32, false);
def_ldr_cbz!(op_ldr32_cbnz, u32, true);
def_ldr_cbz!(op_ldr64_cbz, u64, false);
def_ldr_cbz!(op_ldr64_cbnz, u64, true);

/// Fused `LDP64 rt, rt2, [rn, #off]` (with or without writeback) + `BR br_reg` (function epilogue!).
#[inline(never)]
fn op_ldp64_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(op.packed)];
    let addr = b.wrapping_add(op.imm as i16 as i64 as u64);
    let Some(bytes) = space.load(addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let pair = u128::from_le_bytes(bytes);
    cpu.x[p_rd(op.packed)] = pair as u64;
    cpu.x[p_rm(op.packed)] = (pair >> 64) as u64;
    cpu.x[p_a(op.packed) as usize] = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    let target = cpu.x[p_b(op.packed) as usize];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

/// Fused `ADD rd, rn, #imm` + `BR br_reg` (`add sp, sp, #N; ret`).
#[inline(never)]
fn op_add_imm64_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i32 as i64 as u64);
    let target = cpu.x[p_rm(op.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

/// Fused `MOV32 rd1, rm1; MOV32 rd2, rm2` (5.5% of all pairs in SHA-256!).
#[inline(never)]
fn op_mov32_mov32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(cpu.x[p_rn(op.packed)] as u32);
    cpu.x[p_rm(op.packed)] = u64::from(cpu.x[p_a(op.packed) as usize] as u32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `MOV64 rd1, rm1; MOV64 rd2, rm2`.
#[inline(never)]
fn op_mov64_mov64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)];
    cpu.x[p_rm(op.packed)] = cpu.x[p_a(op.packed) as usize];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `LDR64 rd1, [rn1, #off1]; ADD_IMM64 rd2, rn2, #imm2` (both offsets fit in `i16`).
#[inline(never)]
fn op_ldr64_add_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i16 as i64 as u64);
    let Some(bytes) = space.load(addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from_le_bytes(bytes);
    cpu.x[p_rm(op.packed)] = cpu.x[p_a(op.packed) as usize].wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `ADD_IMM64 rd1, rn1, #imm1; STR64 rt2, [rn2, #off2]` (atomic: computes in locals, commits rd1 after store succeeds!).
#[inline(never)]
fn op_add_imm64_str64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rd1 = p_rd(op.packed);
    let new_val = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i16 as i64 as u64);
    let rt2 = p_rm(op.packed);
    let rn2 = p_a(op.packed) as usize;
    let store_base = if rn2 == rd1 { new_val } else { cpu.x[rn2] };
    let store_val = if rt2 == rd1 { new_val } else { cpu.x[rt2] };
    let addr = store_base.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    if !space.store(addr, store_val.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[rd1] = new_val;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `LDR32 rd1, [rn1, #off1]; ADD_IMM32 rd2, rn2, #imm2`.
#[inline(never)]
fn op_ldr32_add_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr = cpu.x[p_rn(op.packed)].wrapping_add(op.imm as i16 as i64 as u64);
    let Some(bytes) = space.load(addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(op.packed)] = u64::from(u32::from_le_bytes(bytes));
    cpu.x[p_rm(op.packed)] = u64::from((cpu.x[p_a(op.packed) as usize] as u32).wrapping_add((op.imm >> 16) as i16 as i32 as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `ADD_IMM32 rd1, rn1, #imm1; STR32 rt2, [rn2, #off2]` (atomic!).
#[inline(never)]
fn op_add_imm32_str32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rd1 = p_rd(op.packed);
    let new_val = u64::from((cpu.x[p_rn(op.packed)] as u32).wrapping_add(op.imm as i16 as i32 as u32));
    let rt2 = p_rm(op.packed);
    let rn2 = p_a(op.packed) as usize;
    let store_base = if rn2 == rd1 { new_val } else { cpu.x[rn2] };
    let store_val = if rt2 == rd1 { new_val as u32 } else { cpu.x[rt2] as u32 };
    let addr = store_base.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    if !space.store(addr, store_val.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[rd1] = new_val;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `LDP64 rt1, rt2, [base, #off1]; LDP64 rt3, rt4, [base, #off2]` (same base, no writeback, non-clobbering base).
#[inline(never)]
fn op_ldp64_ldp64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_b(op.packed) as usize];
    let addr1 = b.wrapping_add(op.imm as i16 as i64 as u64);
    let addr2 = b.wrapping_add((op.imm >> 16) as i16 as i64 as u64);
    let (Some(b1), Some(b2)) = (space.load(addr1), space.load(addr2)) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let p1 = u128::from_le_bytes(b1);
    let p2 = u128::from_le_bytes(b2);
    cpu.x[p_rd(op.packed)] = p1 as u64;
    cpu.x[p_rn(op.packed)] = (p1 >> 64) as u64;
    cpu.x[p_rm(op.packed)] = p2 as u64;
    cpu.x[p_a(op.packed) as usize] = (p2 >> 64) as u64;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `ADD32 rd1, rn1, rm1; ADD32 rd2, rn2, rm2` (when `rd1 == rn2`, e.g. 3-way add chain in SHA-256!).
#[inline(never)]
fn op_add32_add32_chain(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let v1 = (cpu.x[p_rn(op.packed)] as u32).wrapping_add(cpu.x[p_rm(op.packed)] as u32);
    cpu.x[p_rd(op.packed)] = u64::from(v1);
    let v2 = v1.wrapping_add(cpu.x[p_b(op.packed) as usize] as u32);
    cpu.x[p_a(op.packed) as usize] = u64::from(v2);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// Fused `MOV64 rd, rm; BL target` (argument setup + call!).
#[inline(never)]
fn op_mov64_bl(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    cpu.x[p_rd(op.packed)] = cpu.x[p_rn(op.packed)];
    cpu.x[30] = base.wrapping_add(((idx + 2) as u64) << 2);
    let target = base.wrapping_add((((idx + 1) as i64).wrapping_add(op.imm as i32 as i64) as u64) << 2);
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

/// Fused `CMP_IMM32 rn, #imm; CSEL32 rd, rn_c, rm_c, cond` (when `rd_subs == SINK`, `inv == 0`, `inc == 0` — hot in gzip!).
#[inline(never)]
fn op_cmp_imm32_csel32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(op.packed)] as u32;
    let b = (op.imm & 0xffff) << (p_c(op.packed) * 12);
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_SUB32;
    let cond = ((op.imm >> 16) & 15) as u8;
    let v = if cond_sub32(cond, a, b) { cpu.x[p_rm(op.packed)] } else { cpu.x[p_a(op.packed) as usize] };
    cpu.x[p_rd(op.packed)] = u64::from(v as u32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ================================================================================================
// Adjacent-slot 2-, 3-, and 4-instruction superinstructions
// Each reads full operands directly from `ops[0..N]` while leaving `ops[1..N]` untouched so
// branches into the middle remain exact and partial faults exit cleanly at `&ops[k..]`.
// ================================================================================================

/// 4-op AArch64 ELF PLT stub: `ADRP x16, page; LDR x17, [x16, #off]; ADD x16, x16, #off; BR x17`.
#[inline(never)]
fn op_plt_stub(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [op0, _, _, _, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let got_addr = base.wrapping_add(op0.imm as i32 as i64 as u64);
    let Some(bytes) = space.load::<8>(got_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let target = u64::from_le_bytes(bytes);
    cpu.x[p_rd(op0.packed)] = got_addr;
    cpu.x[p_rn(op0.packed)] = target;
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_mov32_x4(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, o3, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(cpu.x[p_rm(o0.packed)] as u32);
    cpu.x[p_rd(o1.packed)] = u64::from(cpu.x[p_rm(o1.packed)] as u32);
    cpu.x[p_rd(o2.packed)] = u64::from(cpu.x[p_rm(o2.packed)] as u32);
    cpu.x[p_rd(o3.packed)] = u64::from(cpu.x[p_rm(o3.packed)] as u32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov32_x3(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(cpu.x[p_rm(o0.packed)] as u32);
    cpu.x[p_rd(o1.packed)] = u64::from(cpu.x[p_rm(o1.packed)] as u32);
    cpu.x[p_rd(o2.packed)] = u64::from(cpu.x[p_rm(o2.packed)] as u32);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov64_x3(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = cpu.x[p_rm(o0.packed)];
    cpu.x[p_rd(o1.packed)] = cpu.x[p_rm(o1.packed)];
    cpu.x[p_rd(o2.packed)] = cpu.x[p_rm(o2.packed)];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov_imm32_x3(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(o0.imm);
    cpu.x[p_rd(o1.packed)] = u64::from(o1.imm);
    cpu.x[p_rd(o2.packed)] = u64::from(o2.imm);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov_imm32_x2(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(o0.imm);
    cpu.x[p_rd(o1.packed)] = u64::from(o1.imm);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ubfm64_x3(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = ((cpu.x[p_rn(o0.packed)] << p_a(o0.packed)) >> p_b(o0.packed)) << (o0.imm & 63);
    cpu.x[p_rd(o1.packed)] = ((cpu.x[p_rn(o1.packed)] << p_a(o1.packed)) >> p_b(o1.packed)) << (o1.imm & 63);
    cpu.x[p_rd(o2.packed)] = ((cpu.x[p_rn(o2.packed)] << p_a(o2.packed)) >> p_b(o2.packed)) << (o2.imm & 63);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ubfm64_x2(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = ((cpu.x[p_rn(o0.packed)] << p_a(o0.packed)) >> p_b(o0.packed)) << (o0.imm & 63);
    cpu.x[p_rd(o1.packed)] = ((cpu.x[p_rn(o1.packed)] << p_a(o1.packed)) >> p_b(o1.packed)) << (o1.imm & 63);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// SHA-256 Sigma0/Sigma1: `ROR wT, wX, #s1; EOR wT, wN1, wM1, ROR #s2; EOR wD, wN2, wM2, ROR #s3`.
#[inline(never)]
fn op_ror_eor_ror_eor_ror32(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rm(o0.packed)] as u32).rotate_right(u32::from(p_a(o0.packed) & 31)));
    let b1 = (cpu.x[p_rm(o1.packed)] as u32).rotate_right(u32::from(p_b(o1.packed) & 31));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) ^ b1);
    let b2 = (cpu.x[p_rm(o2.packed)] as u32).rotate_right(u32::from(p_b(o2.packed) & 31));
    cpu.x[p_rd(o2.packed)] = u64::from((cpu.x[p_rn(o2.packed)] as u32) ^ b2);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// SHA-256 sigma0/sigma1: `ROR wT, wX, #s1; EOR wT, wN1, wM1, ROR #s2; EOR wD, wN2, wM2, LSR #s3`.
#[inline(never)]
fn op_ror_eor_ror_eor_lsr32(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rm(o0.packed)] as u32).rotate_right(u32::from(p_a(o0.packed) & 31)));
    let b1 = (cpu.x[p_rm(o1.packed)] as u32).rotate_right(u32::from(p_b(o1.packed) & 31));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) ^ b1);
    let b2 = (cpu.x[p_rm(o2.packed)] as u32) >> u32::from(p_b(o2.packed) & 31);
    cpu.x[p_rd(o2.packed)] = u64::from((cpu.x[p_rn(o2.packed)] as u32) ^ b2);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ror_imm32_eor_ror32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rm(o0.packed)] as u32).rotate_right(u32::from(p_a(o0.packed) & 31)));
    let b1 = (cpu.x[p_rm(o1.packed)] as u32).rotate_right(u32::from(p_b(o1.packed) & 31));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) ^ b1);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add32_and32_eor32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32).wrapping_add(cpu.x[p_rm(o0.packed)] as u32));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) & (cpu.x[p_rm(o1.packed)] as u32));
    cpu.x[p_rd(o2.packed)] = u64::from((cpu.x[p_rn(o2.packed)] as u32) ^ (cpu.x[p_rm(o2.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add32_x3(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32).wrapping_add(cpu.x[p_rm(o0.packed)] as u32));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32).wrapping_add(cpu.x[p_rm(o1.packed)] as u32));
    cpu.x[p_rd(o2.packed)] = u64::from((cpu.x[p_rn(o2.packed)] as u32).wrapping_add(cpu.x[p_rm(o2.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_and32_eor32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32) & (cpu.x[p_rm(o0.packed)] as u32));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) ^ (cpu.x[p_rm(o1.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov64_mov64_bl(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    cpu.x[p_rd(o0.packed)] = cpu.x[p_rm(o0.packed)];
    cpu.x[p_rd(o1.packed)] = cpu.x[p_rm(o1.packed)];
    cpu.x[30] = base.wrapping_add(((idx + 3) as u64) << 2);
    let target = base.wrapping_add((((idx + 2) as i64).wrapping_add(o2.imm as i32 as i64) as u64) << 2);
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_adrp_add_bl(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let idx = cur_idx!(ops, meta);
    cpu.x[p_rd(o0.packed)] = base.wrapping_add(((o0.imm as i32 as i64) << 12) as u64);
    cpu.x[p_rd(o1.packed)] = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    cpu.x[30] = base.wrapping_add(((idx + 3) as u64) << 2);
    let target = base.wrapping_add((((idx + 2) as i64).wrapping_add(o2.imm as i32 as i64) as u64) << 2);
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_ldp64_x3(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<16>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let p0 = u128::from_le_bytes(b0);
    cpu.x[p_rd(o0.packed)] = p0 as u64;
    cpu.x[p_rm(o0.packed)] = (p0 >> 64) as u64;
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    let Some(b1) = space.load::<16>(addr1) else {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    };
    let p1 = u128::from_le_bytes(b1);
    cpu.x[p_rd(o1.packed)] = p1 as u64;
    cpu.x[p_rm(o1.packed)] = (p1 >> 64) as u64;
    let addr2 = cpu.x[p_rn(o2.packed)].wrapping_add(o2.imm as i32 as i64 as u64);
    let Some(b2) = space.load::<16>(addr2) else {
        ref_exit!(cpu, &ops[2..], base, left, meta);
    };
    let p2 = u128::from_le_bytes(b2);
    cpu.x[p_rd(o2.packed)] = p2 as u64;
    cpu.x[p_rm(o2.packed)] = (p2 >> 64) as u64;
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldp64_x3_wb_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, o3, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<16>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let p0 = u128::from_le_bytes(b0);
    cpu.x[p_rd(o0.packed)] = p0 as u64;
    cpu.x[p_rm(o0.packed)] = (p0 >> 64) as u64;
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    let Some(b1) = space.load::<16>(addr1) else {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    };
    let p1 = u128::from_le_bytes(b1);
    cpu.x[p_rd(o1.packed)] = p1 as u64;
    cpu.x[p_rm(o1.packed)] = (p1 >> 64) as u64;
    let base2 = cpu.x[p_rn(o2.packed)];
    let addr2 = base2.wrapping_add(o2.imm as i16 as i64 as u64);
    let Some(b2) = space.load::<16>(addr2) else {
        ref_exit!(cpu, &ops[2..], base, left, meta);
    };
    let p2 = u128::from_le_bytes(b2);
    cpu.x[p_rd(o2.packed)] = p2 as u64;
    cpu.x[p_rm(o2.packed)] = (p2 >> 64) as u64;
    cpu.x[p_a(o2.packed) as usize] = base2.wrapping_add((o2.imm >> 16) as i16 as i64 as u64);
    let target = cpu.x[p_rn(o3.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_ldp64_ldp64_wb_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<16>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let p0 = u128::from_le_bytes(b0);
    cpu.x[p_rd(o0.packed)] = p0 as u64;
    cpu.x[p_rm(o0.packed)] = (p0 >> 64) as u64;
    let base1 = cpu.x[p_rn(o1.packed)];
    let addr1 = base1.wrapping_add(o1.imm as i16 as i64 as u64);
    let Some(b1) = space.load::<16>(addr1) else {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    };
    let p1 = u128::from_le_bytes(b1);
    cpu.x[p_rd(o1.packed)] = p1 as u64;
    cpu.x[p_rm(o1.packed)] = (p1 >> 64) as u64;
    cpu.x[p_a(o1.packed) as usize] = base1.wrapping_add((o1.imm >> 16) as i16 as i64 as u64);
    let target = cpu.x[p_rn(o2.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_ldp64_ldp64_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<16>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let p0 = u128::from_le_bytes(b0);
    cpu.x[p_rd(o0.packed)] = p0 as u64;
    cpu.x[p_rm(o0.packed)] = (p0 >> 64) as u64;
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    let Some(b1) = space.load::<16>(addr1) else {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    };
    let p1 = u128::from_le_bytes(b1);
    cpu.x[p_rd(o1.packed)] = p1 as u64;
    cpu.x[p_rm(o1.packed)] = (p1 >> 64) as u64;
    let target = cpu.x[p_rn(o2.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_stp64_wb_mov64_stp64(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let base0 = cpu.x[p_rn(o0.packed)];
    let addr0 = base0.wrapping_add(o0.imm as i16 as i64 as u64);
    let v0 = u128::from(cpu.x[p_rd(o0.packed)]) | (u128::from(cpu.x[p_rm(o0.packed)]) << 64);
    if !space.store(addr0, v0.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[p_a(o0.packed) as usize] = base0.wrapping_add((o0.imm >> 16) as i16 as i64 as u64);
    cpu.x[p_rd(o1.packed)] = cpu.x[p_rm(o1.packed)];
    let addr2 = cpu.x[p_rn(o2.packed)].wrapping_add(o2.imm as i32 as i64 as u64);
    let v2 = u128::from(cpu.x[p_rd(o2.packed)]) | (u128::from(cpu.x[p_rm(o2.packed)]) << 64);
    if !space.store(addr2, v2.to_le_bytes()) {
        ref_exit!(cpu, &ops[2..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stp64_wb_stp64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let base0 = cpu.x[p_rn(o0.packed)];
    let addr0 = base0.wrapping_add(o0.imm as i16 as i64 as u64);
    let v0 = u128::from(cpu.x[p_rd(o0.packed)]) | (u128::from(cpu.x[p_rm(o0.packed)]) << 64);
    if !space.store(addr0, v0.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[p_a(o0.packed) as usize] = base0.wrapping_add((o0.imm >> 16) as i16 as i64 as u64);
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    let v1 = u128::from(cpu.x[p_rd(o1.packed)]) | (u128::from(cpu.x[p_rm(o1.packed)]) << 64);
    if !space.store(addr1, v1.to_le_bytes()) {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stp64_stp64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let v0 = u128::from(cpu.x[p_rd(o0.packed)]) | (u128::from(cpu.x[p_rm(o0.packed)]) << 64);
    if !space.store(addr0, v0.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    let v1 = u128::from(cpu.x[p_rd(o1.packed)]) | (u128::from(cpu.x[p_rm(o1.packed)]) << 64);
    if !space.store(addr1, v1.to_le_bytes()) {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stp64_wb_mov64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let base0 = cpu.x[p_rn(o0.packed)];
    let addr0 = base0.wrapping_add(o0.imm as i16 as i64 as u64);
    let v0 = u128::from(cpu.x[p_rd(o0.packed)]) | (u128::from(cpu.x[p_rm(o0.packed)]) << 64);
    if !space.store(addr0, v0.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[p_a(o0.packed) as usize] = base0.wrapping_add((o0.imm >> 16) as i16 as i64 as u64);
    cpu.x[p_rd(o1.packed)] = cpu.x[p_rm(o1.packed)];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_stp64_mov64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let v0 = u128::from(cpu.x[p_rd(o0.packed)]) | (u128::from(cpu.x[p_rm(o0.packed)]) << 64);
    if !space.store(addr0, v0.to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    cpu.x[p_rd(o1.packed)] = cpu.x[p_rm(o1.packed)];
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr64_ldr64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<8>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from_le_bytes(b0);
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    let Some(b1) = space.load::<8>(addr1) else {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    };
    cpu.x[p_rd(o1.packed)] = u64::from_le_bytes(b1);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr32_ldr32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<4>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(u32::from_le_bytes(b0));
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    let Some(b1) = space.load::<4>(addr1) else {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    };
    cpu.x[p_rd(o1.packed)] = u64::from(u32::from_le_bytes(b1));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr8r_ldr8r(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(index(cpu.x[p_rm(o0.packed)], p_a(o0.packed)) << p_b(o0.packed));
    let Some(b0) = space.load::<1>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(b0[0]);
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(index(cpu.x[p_rm(o1.packed)], p_a(o1.packed)) << p_b(o1.packed));
    let Some(b1) = space.load::<1>(addr1) else {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    };
    cpu.x[p_rd(o1.packed)] = u64::from(b1[0]);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr64_str64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<8>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from_le_bytes(b0);
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    if !space.store(addr1, cpu.x[p_rd(o1.packed)].to_le_bytes()) {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_str64_str64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    if !space.store(addr0, cpu.x[p_rd(o0.packed)].to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    if !space.store(addr1, cpu.x[p_rd(o1.packed)].to_le_bytes()) {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_str32_str32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    if !space.store(addr0, (cpu.x[p_rd(o0.packed)] as u32).to_le_bytes()) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    if !space.store(addr1, (cpu.x[p_rd(o1.packed)] as u32).to_le_bytes()) {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr8_add_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<1>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(b0[0]);
    cpu.x[p_rd(o1.packed)] = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr8_wb_cbnz(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(o0.packed)];
    let addr = b.wrapping_add(o0.imm as i16 as i64 as u64);
    let Some(bytes) = space.load::<1>(addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(bytes[0]);
    cpu.x[p_rm(o0.packed)] = b.wrapping_add((o0.imm >> 16) as i16 as i64 as u64);
    if (cpu.x[p_rn(o1.packed)] as u32) != 0 {
        jump_local!(cpu, space, code, rest, o1.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr8_wb_cbz(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b = cpu.x[p_rn(o0.packed)];
    let addr = b.wrapping_add(o0.imm as i16 as i64 as u64);
    let Some(bytes) = space.load::<1>(addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(bytes[0]);
    cpu.x[p_rm(o0.packed)] = b.wrapping_add((o0.imm >> 16) as i16 as i64 as u64);
    if (cpu.x[p_rn(o1.packed)] as u32) == 0 {
        jump_local!(cpu, space, code, rest, o1.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_subs_reg32_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(o0.packed)] as u32;
    let b = cpu.x[p_rm(o0.packed)] as u32;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_SUB32;
    cpu.x[p_rd(o0.packed)] = u64::from(a.wrapping_sub(b));
    if cond_sub32(p_a(o1.packed), a, b) {
        jump_local!(cpu, space, code, rest, o1.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_subs_reg64_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a = cpu.x[p_rn(o0.packed)];
    let b = cpu.x[p_rm(o0.packed)];
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_SUB64;
    cpu.x[p_rd(o0.packed)] = a.wrapping_sub(b);
    if cond_sub64(p_a(o1.packed), a, b) {
        jump_local!(cpu, space, code, rest, o1.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov_imm32_str32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(o0.imm);
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    if !space.store(addr1, (cpu.x[p_rd(o1.packed)] as u32).to_le_bytes()) {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov_imm32_str64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(o0.imm);
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    if !space.store(addr1, cpu.x[p_rd(o1.packed)].to_le_bytes()) {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_fmov_vec_to_gp_x2(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let r0 = (cpu.vectors[p_rn(o0.packed) & 31] >> if p_b(o0.packed) != 0 { 64 } else { 0 }) as u64;
    cpu.x[p_rd(o0.packed)] = if p_a(o0.packed) != 0 { r0 } else { u64::from(r0 as u32) };
    let r1 = (cpu.vectors[p_rn(o1.packed) & 31] >> if p_b(o1.packed) != 0 { 64 } else { 0 }) as u64;
    cpu.x[p_rd(o1.packed)] = if p_a(o1.packed) != 0 { r1 } else { u64::from(r1 as u32) };
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ccmp32_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let take = if holds_lazy(cpu, p_a(o0.packed)) {
        let a = cpu.x[p_rn(o0.packed)] as u32;
        let b = (cpu.x[p_rm(o0.packed)] as u32).wrapping_add(o0.imm);
        cpu.flag_a = u64::from(a);
        cpu.flag_b = u64::from(b);
        cpu.flag_kind = FLAG_SUB32;
        cond_sub32(p_a(o1.packed), a, b)
    } else {
        let nzcv = p_b(o0.packed);
        cpu.nzcv = nzcv;
        cpu.flag_kind = FLAG_READY;
        CONDITIONS[usize::from(p_a(o1.packed) & 15)] >> (nzcv & 15) & 1 != 0
    };
    if take {
        jump_local!(cpu, space, code, rest, o1.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_subs_imm32_ccmp32_bcond(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let a0 = cpu.x[p_rn(o0.packed)] as u32;
    let b0 = o0.imm;
    cpu.x[p_rd(o0.packed)] = u64::from(a0.wrapping_sub(b0));
    let take = if cond_sub32(p_a(o1.packed), a0, b0) {
        let a1 = cpu.x[p_rn(o1.packed)] as u32;
        let b1 = (cpu.x[p_rm(o1.packed)] as u32).wrapping_add(o1.imm);
        cpu.flag_a = u64::from(a1);
        cpu.flag_b = u64::from(b1);
        cpu.flag_kind = FLAG_SUB32;
        cond_sub32(p_a(o2.packed), a1, b1)
    } else {
        let nzcv = p_b(o1.packed);
        cpu.nzcv = nzcv;
        cpu.flag_kind = FLAG_READY;
        CONDITIONS[usize::from(p_a(o2.packed) & 15)] >> (nzcv & 15) & 1 != 0
    };
    if take {
        jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add_imm32_cmp_imm32_bcond(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32).wrapping_add(o0.imm));
    let a = cpu.x[p_rn(o1.packed)] as u32;
    let b = o1.imm;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_SUB32;
    cpu.x[p_rd(o1.packed)] = u64::from(a.wrapping_sub(b));
    if cond_sub32(p_a(o2.packed), a, b) {
        jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add_imm64_cmp_imm64_bcond(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let a = cpu.x[p_rn(o1.packed)];
    let b = u64::from(o1.imm);
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_SUB64;
    cpu.x[p_rd(o1.packed)] = a.wrapping_sub(b);
    if cond_sub64(p_a(o2.packed), a, b) {
        jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr8_cmp_imm32_bcond(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(bytes) = space.load::<1>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(bytes[0]);
    let a = cpu.x[p_rn(o1.packed)] as u32;
    let b = o1.imm;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_SUB32;
    cpu.x[p_rd(o1.packed)] = u64::from(a.wrapping_sub(b));
    if cond_sub32(p_a(o2.packed), a, b) {
        jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr32_cmp_imm32_bcond(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(bytes) = space.load::<4>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(u32::from_le_bytes(bytes));
    let a = cpu.x[p_rn(o1.packed)] as u32;
    let b = o1.imm;
    cpu.flag_a = u64::from(a);
    cpu.flag_b = u64::from(b);
    cpu.flag_kind = FLAG_SUB32;
    cpu.x[p_rd(o1.packed)] = u64::from(a.wrapping_sub(b));
    if cond_sub32(p_a(o2.packed), a, b) {
        jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov64_subs64_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = cpu.x[p_rm(o0.packed)];
    let a = cpu.x[p_rn(o1.packed)];
    let b = cpu.x[p_rm(o1.packed)];
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_SUB64;
    cpu.x[p_rd(o1.packed)] = a.wrapping_sub(b);
    if cond_sub64(p_a(o2.packed), a, b) {
        jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldp64_subs64_bcond(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<16>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let p0 = u128::from_le_bytes(b0);
    cpu.x[p_rd(o0.packed)] = p0 as u64;
    cpu.x[p_rm(o0.packed)] = (p0 >> 64) as u64;
    let a = cpu.x[p_rn(o1.packed)];
    let b = cpu.x[p_rm(o1.packed)];
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_SUB64;
    cpu.x[p_rd(o1.packed)] = a.wrapping_sub(b);
    if cond_sub64(p_a(o2.packed), a, b) {
        jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ================================================================================================
// Hoisted-TLB exact self-looping micro-loop handlers
// Every handler matches a general opcode/dataflow shape (any registers/immediates/addresses),
// hoists AddressSpace page lookups out of the inner Rust loop, and preserves exact register,
// flag, memory, fault, and 1-instruction budget semantics.
// ================================================================================================

/// 2-insn byte-scan loop: `LDRB rd, [rn], #1; CBNZ rd, -4`.
#[inline(never)]
fn op_loop_strlen(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    if rem < 2 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let rd = p_rd(op.packed);
    let rn = p_rn(op.packed);
    let ptr = cpu.x[rn];
    let Some(page) = space.read_page(ptr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let off = (ptr & 4095) as usize;
    let max_iters = (4096 - off).min((rem >> 1) as usize);
    let slice = &page[off..off + max_iters];
    let cur = cur_idx!(ops, meta);
    for (i, &byte) in slice.iter().enumerate() {
        if byte == 0 {
            let iters = (i + 1) as u64;
            cpu.x[rd] = 0;
            cpu.x[rn] = ptr.wrapping_add(iters);
            loop_goto!(cpu, space, code, cur + 2, rem - iters * 2, base, meta);
        }
    }
    let iters = max_iters as u64;
    cpu.x[rd] = u64::from(slice[max_iters - 1]);
    cpu.x[rn] = ptr.wrapping_add(iters);
    loop_goto!(cpu, space, code, cur, rem - iters * 2, base, meta)
}

/// 9-insn table-driven byte CRC32 loop:
/// `CMP p, end; B.NE +3; RET; LDRB tmp, [p], #1; EOR tmp, crc, tmp; UBFIZ tmp, tmp, #2, #8; LDR tmp, [tbl, tmp]; EOR crc, tmp, crc, LSR #8; B +0`.
#[inline(never)]
fn op_loop_crc32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    let r_crc = p_rd(op.packed);
    let r_p = p_rn(op.packed);
    let r_end = p_rm(op.packed);
    let r_tbl = p_a(op.packed) as usize;
    let r_tmp = p_b(op.packed) as usize;
    let r_ret = (op.imm & 63) as usize;
    let p_val = cpu.x[r_p];
    let end_val = cpu.x[r_end];
    if p_val == end_val {
        if rem < 3 {
            ref_exit!(cpu, ops, base, left, meta);
        }
        cpu.flag_a = p_val;
        cpu.flag_b = end_val;
        cpu.flag_kind = FLAG_SUB64;
        let target = cpu.x[r_ret];
        loop_jump_pc!(cpu, space, code, target, rem - 3, base, meta);
    }
    if rem < 8 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let tbl_val = cpu.x[r_tbl];
    let tbl_off = (tbl_val & 4095) as usize;
    if tbl_off > 4096 - 1024 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(tbl_page) = space.read_page(tbl_val) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(src_page) = space.read_page(p_val) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let src_off = (p_val & 4095) as usize;
    let dist = end_val.wrapping_sub(p_val);
    let mut max_iters = (4096 - src_off).min((rem >> 3) as usize);
    if dist < max_iters as u64 {
        max_iters = dist as usize;
    }
    let mut crc = cpu.x[r_crc] as u32;
    let mut last_tmp = 0u32;
    let tbl_slice = &tbl_page[tbl_off..tbl_off + 1024];
    for &byte in &src_page[src_off..src_off + max_iters] {
        let ti = (((crc ^ u32::from(byte)) & 0xff) as usize) * 4;
        let tv = u32::from_le_bytes([tbl_slice[ti], tbl_slice[ti + 1], tbl_slice[ti + 2], tbl_slice[ti + 3]]);
        crc = tv ^ (crc >> 8);
        last_tmp = tv;
    }
    let iters = max_iters as u64;
    let new_p = p_val.wrapping_add(iters);
    let new_rem = rem - iters * 8;
    cpu.x[r_p] = new_p;
    cpu.x[r_crc] = u64::from(crc);
    cpu.x[r_tmp] = u64::from(last_tmp);
    if new_p == end_val && new_rem >= 3 {
        cpu.flag_a = end_val;
        cpu.flag_b = end_val;
        cpu.flag_kind = FLAG_SUB64;
        let target = cpu.x[r_ret];
        loop_jump_pc!(cpu, space, code, target, new_rem - 3, base, meta);
    }
    cpu.flag_a = new_p.wrapping_sub(1);
    cpu.flag_b = end_val;
    cpu.flag_kind = FLAG_SUB64;
    let cur = cur_idx!(ops, meta);
    loop_goto!(cpu, space, code, cur, new_rem, base, meta)
}

/// 6-insn word byte-swap copy loop:
/// `LDR wTmp, [src, idx]; REV wTmp, wTmp; STR wTmp, [dst, idx]; ADD idx, idx, #4; CMP idx, #lim; B.NE -5`.
#[inline(never)]
fn op_loop_rev32_copy(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    if rem < 6 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let r_tmp = p_rd(op.packed);
    let r_src = p_rn(op.packed);
    let r_dst = p_rm(op.packed);
    let r_idx = p_a(op.packed) as usize;
    let lim = u64::from(op.imm);
    let mut idx_val = cpu.x[r_idx];
    let src_addr = cpu.x[r_src].wrapping_add(idx_val);
    let dst_addr = cpu.x[r_dst].wrapping_add(idx_val);
    let Some(src_slot) = space.rtlb_slot(src_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(dst_slot) = space.wtlb_slot(dst_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let src_off0 = (src_addr & 4095) as usize;
    let dst_off0 = (dst_addr & 4095) as usize;
    let page_iters = ((4096 - src_off0) >> 2).min((4096 - dst_off0) >> 2);
    let mut max_iters = page_iters.min((rem / 6) as usize);
    if max_iters == 0 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    // Check if idx_val will hit `lim` on an exact multiple of 4.
    let diff = lim.wrapping_sub(idx_val);
    if diff != 0 && diff & 3 == 0 {
        let to_lim = diff >> 2;
        if to_lim < max_iters as u64 {
            max_iters = to_lim as usize;
        }
    }
    let mut last_val = 0u32;
    let mut iters = 0usize;
    let mut exited = false;
    {
        let pages = space.unique_mut();
        if src_slot != dst_slot {
            let (src_page, dst_page): (&[u8; 4096], &mut [u8; 4096]) = if src_slot < dst_slot {
                let (lo, hi) = pages.split_at_mut(dst_slot);
                (&lo[src_slot], &mut hi[0])
            } else {
                let (lo, hi) = pages.split_at_mut(src_slot);
                (&hi[0], &mut lo[dst_slot])
            };
            while iters < max_iters {
                let so = src_off0 + iters * 4;
                let doff = dst_off0 + iters * 4;
                let v = u32::from_le_bytes([src_page[so], src_page[so + 1], src_page[so + 2], src_page[so + 3]]).swap_bytes();
                dst_page[doff..doff + 4].copy_from_slice(&v.to_le_bytes());
                last_val = v;
                idx_val = idx_val.wrapping_add(4);
                iters += 1;
                if idx_val == lim {
                    exited = true;
                    break;
                }
            }
        } else {
            let page = &mut pages[dst_slot];
            while iters < max_iters {
                let so = src_off0 + iters * 4;
                let doff = dst_off0 + iters * 4;
                let v = u32::from_le_bytes([page[so], page[so + 1], page[so + 2], page[so + 3]]).swap_bytes();
                page[doff..doff + 4].copy_from_slice(&v.to_le_bytes());
                last_val = v;
                idx_val = idx_val.wrapping_add(4);
                iters += 1;
                if idx_val == lim {
                    exited = true;
                    break;
                }
            }
        }
    }
    space.note_write();
    cpu.x[r_tmp] = u64::from(last_val);
    cpu.x[r_idx] = idx_val;
    cpu.flag_a = idx_val;
    cpu.flag_b = lim;
    cpu.flag_kind = FLAG_SUB64;
    let cur = cur_idx!(ops, meta);
    let new_rem = rem - (iters as u64) * 6;
    if exited {
        loop_goto!(cpu, space, code, cur + 6, new_rem, base, meta);
    }
    loop_goto!(cpu, space, code, cur, new_rem, base, meta)
}

/// 17-insn SHA-256 message-schedule expansion loop (`W[i] = s1(W[i-2]) + W[i-7] + s0(W[i-15]) + W[i-16]`).
#[inline(never)]
fn op_loop_sha256_expand(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    if rem < 17 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(desc) = code.page_const(meta, op.imm) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let r_a = (desc & 63) as usize;
    let r_ptr = ((desc >> 6) & 63) as usize;
    let r_t1 = ((desc >> 12) & 63) as usize;
    let r_cnt = ((desc >> 18) & 63) as usize;
    let r_t2 = ((desc >> 24) & 63) as usize;
    let r_b = ((desc >> 30) & 63) as usize;
    let lim = (desc >> 36) as u32;
    let ptr0 = cpu.x[r_ptr];
    let Some(r_slot) = space.rtlb_slot(ptr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(w_slot) = space.wtlb_slot(ptr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if r_slot != w_slot {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let off0 = (ptr0 & 4095) as usize;
    if off0 + 0x44 > 4096 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let page_iters = ((4096 - off0 - 0x40) >> 2).min((rem / 17) as usize);
    if page_iters == 0 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let mut cnt = cpu.x[r_cnt] as u32;
    let mut w_a = 0u32;
    let mut w_b = 0u32;
    let mut w_t1 = 0u32;
    let mut w_t2 = 0u32;
    let mut iters = 0usize;
    let mut exited = false;
    {
        let page = &mut space.unique_mut()[w_slot];
        while iters < page_iters {
            let o = off0 + iters * 4;
            let x14 = u32::from_le_bytes([page[o + 0x38], page[o + 0x39], page[o + 0x3a], page[o + 0x3b]]);
            cnt = cnt.wrapping_add(1);
            let s1 = x14.rotate_right(19) ^ x14.rotate_right(17) ^ (x14 >> 10);
            w_b = u32::from_le_bytes([page[o], page[o + 1], page[o + 2], page[o + 3]]);
            let x1 = u32::from_le_bytes([page[o + 4], page[o + 5], page[o + 6], page[o + 7]]);
            w_t2 = x1.rotate_right(18) ^ x1.rotate_right(7);
            let s0 = w_t2 ^ (x1 >> 3);
            let x9 = u32::from_le_bytes([page[o + 0x24], page[o + 0x25], page[o + 0x26], page[o + 0x27]]);
            w_t1 = x9.wrapping_add(w_b);
            w_a = s1.wrapping_add(s0).wrapping_add(w_t1);
            page[o + 0x40..o + 0x44].copy_from_slice(&w_a.to_le_bytes());
            iters += 1;
            if cnt == lim {
                exited = true;
                break;
            }
        }
    }
    space.note_write();
    cpu.x[r_a] = u64::from(w_a);
    cpu.x[r_b] = u64::from(w_b);
    cpu.x[r_t1] = u64::from(w_t1);
    cpu.x[r_t2] = u64::from(w_t2);
    cpu.x[r_cnt] = u64::from(cnt);
    cpu.x[r_ptr] = ptr0.wrapping_add((iters as u64) * 4);
    cpu.flag_a = u64::from(cnt);
    cpu.flag_b = u64::from(lim);
    cpu.flag_kind = FLAG_SUB32;
    let cur = cur_idx!(ops, meta);
    let new_rem = rem - (iters as u64) * 17;
    if exited {
        loop_goto!(cpu, space, code, cur + 17, new_rem, base, meta);
    }
    loop_goto!(cpu, space, code, cur, new_rem, base, meta)
}

/// 9-insn `strcspn` bitset build loop:
/// `LDRB ch, [p]; ADD p, p, #1; UBFX word, ch, #6, #2; LSL bit, one, ch; CBZ ch, exit; LDR tmp, [set, word, LSL #3]; ORR bit, bit, tmp; STR bit, [set, word, LSL #3]; B +0`.
#[inline(never)]
fn op_loop_strcspn_mask(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    if rem < 9 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(desc) = code.page_const(meta, op.imm) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let r_ch = (desc & 63) as usize;
    let r_p = ((desc >> 6) & 63) as usize;
    let r_word = ((desc >> 12) & 63) as usize;
    let r_bit = ((desc >> 18) & 63) as usize;
    let r_one = ((desc >> 24) & 63) as usize;
    let r_tmp = ((desc >> 30) & 63) as usize;
    let r_set = ((desc >> 36) & 63) as usize;
    let exit_target = ((desc >> 42) & 1023) as usize;
    let p0 = cpu.x[r_p];
    let set_addr = cpu.x[r_set];
    let set_off = (set_addr & 4095) as usize;
    if set_off > 4096 - 32 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(src_slot) = space.rtlb_slot(p0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(set_rslot) = space.rtlb_slot(set_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(set_slot) = space.wtlb_slot(set_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if set_rslot != set_slot || src_slot == set_slot {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let src_off0 = (p0 & 4095) as usize;
    let max_iters = (4096 - src_off0).min((rem / 9) as usize);
    if max_iters == 0 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let one_val = cpu.x[r_one];
    let mut last_ch = 0u8;
    let mut last_word = 0u64;
    let mut last_bit = 0u64;
    let mut last_tmp = cpu.x[r_tmp];
    let mut wrote = false;
    let mut iters = 0usize;
    let mut hit_zero = false;
    {
        let pages = space.unique_mut();
        let (src_page, set_page): (&[u8; 4096], &mut [u8; 4096]) = if src_slot < set_slot {
            let (lo, hi) = pages.split_at_mut(set_slot);
            (&lo[src_slot], &mut hi[0])
        } else {
            let (lo, hi) = pages.split_at_mut(src_slot);
            (&hi[0], &mut lo[set_slot])
        };
        while iters < max_iters {
            let ch = src_page[src_off0 + iters];
            let word = u64::from(ch >> 6);
            let bit = one_val << (ch & 63);
            iters += 1;
            if ch == 0 {
                last_ch = 0;
                last_word = word;
                last_bit = bit;
                hit_zero = true;
                break;
            }
            let bo = set_off + (word as usize) * 8;
            let cur_w = u64::from_le_bytes([
                set_page[bo],
                set_page[bo + 1],
                set_page[bo + 2],
                set_page[bo + 3],
                set_page[bo + 4],
                set_page[bo + 5],
                set_page[bo + 6],
                set_page[bo + 7],
            ]);
            let new_w = bit | cur_w;
            set_page[bo..bo + 8].copy_from_slice(&new_w.to_le_bytes());
            last_ch = ch;
            last_word = word;
            last_bit = new_w;
            last_tmp = cur_w;
            wrote = true;
        }
    }
    if wrote {
        space.note_write();
    }
    cpu.x[r_ch] = u64::from(last_ch);
    cpu.x[r_p] = p0.wrapping_add(iters as u64);
    cpu.x[r_word] = last_word;
    cpu.x[r_bit] = last_bit;
    cpu.x[r_tmp] = last_tmp;
    if hit_zero {
        let consumed = ((iters - 1) as u64) * 9 + 5;
        loop_goto!(cpu, space, code, exit_target, rem - consumed, base, meta);
    }
    let cur = cur_idx!(ops, meta);
    loop_goto!(cpu, space, code, cur, rem - (iters as u64) * 9, base, meta)
}

/// 7-insn `strcspn` bitset scan loop:
/// `ADD p, p, #1; LDRB ch, [p]; UBFX w, ch, #6, #2; CBZ ch, exit; LDR w, [set, w, LSL #3]; LSR ch, w, ch; TBZ ch, #0, -6`.
#[inline(never)]
fn op_loop_strcspn_scan(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    if rem < 7 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let r_p = p_rd(op.packed);
    let r_ch = p_rn(op.packed);
    let r_w = p_rm(op.packed);
    let r_set = p_a(op.packed) as usize;
    let exit_target = (op.imm & 1023) as usize;
    let p_start = cpu.x[r_p].wrapping_add(1);
    let set_addr = cpu.x[r_set];
    let set_off = (set_addr & 4095) as usize;
    if set_off > 4096 - 32 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(src_page) = space.read_page(p_start) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(set_page) = space.read_page(set_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let src_off0 = (p_start & 4095) as usize;
    let max_iters = (4096 - src_off0).min((rem / 7) as usize);
    let r64 = |off: usize| -> u64 {
        u64::from_le_bytes([
            set_page[off],
            set_page[off + 1],
            set_page[off + 2],
            set_page[off + 3],
            set_page[off + 4],
            set_page[off + 5],
            set_page[off + 6],
            set_page[off + 7],
        ])
    };
    let w0 = r64(set_off);
    let w1 = r64(set_off + 8);
    let w2 = r64(set_off + 16);
    let w3 = r64(set_off + 24);
    let cur = cur_idx!(ops, meta);
    let slice = &src_page[src_off0..src_off0 + max_iters];
    let mut last_ch = 0u64;
    let mut last_w = 0u64;
    for (i, &ch) in slice.iter().enumerate() {
        let iters = (i + 1) as u64;
        if ch == 0 {
            cpu.x[r_p] = p_start.wrapping_add(i as u64);
            cpu.x[r_ch] = 0;
            cpu.x[r_w] = 0;
            let consumed = (i as u64) * 7 + 4;
            loop_goto!(cpu, space, code, exit_target, rem - consumed, base, meta);
        }
        let w = match ch >> 6 {
            0 => w0,
            1 => w1,
            2 => w2,
            _ => w3,
        };
        let shifted = w >> (ch & 63);
        last_w = w;
        last_ch = shifted;
        if shifted & 1 != 0 {
            cpu.x[r_p] = p_start.wrapping_add(i as u64);
            cpu.x[r_ch] = shifted;
            cpu.x[r_w] = w;
            loop_goto!(cpu, space, code, cur + 7, rem - iters * 7, base, meta);
        }
    }
    let iters = max_iters as u64;
    cpu.x[r_p] = p_start.wrapping_add(iters - 1);
    cpu.x[r_ch] = last_ch;
    cpu.x[r_w] = last_w;
    loop_goto!(cpu, space, code, cur, rem - iters * 7, base, meta)
}

/// 6-insn indexed `strcmp` loop:
/// `LDRB a, [s1, i]; LDRB b, [s2, i]; ADD i, i, #1; CMP a, b; B.NE exit_ne; CBNZ a, -5`.
#[inline(never)]
fn op_loop_strcmp_idx(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    if rem < 6 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let r_a = p_rd(op.packed);
    let r_b = p_rn(op.packed);
    let r_s1 = p_rm(op.packed);
    let r_s2 = p_a(op.packed) as usize;
    let r_i = p_b(op.packed) as usize;
    let exit_ne = (op.imm & 1023) as usize;
    let i0 = cpu.x[r_i];
    let a1 = cpu.x[r_s1].wrapping_add(i0);
    let a2 = cpu.x[r_s2].wrapping_add(i0);
    let Some(p1) = space.read_page(a1) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(p2) = space.read_page(a2) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let o1 = (a1 & 4095) as usize;
    let o2 = (a2 & 4095) as usize;
    let max_iters = (4096 - o1).min(4096 - o2).min((rem / 6) as usize);
    let cur = cur_idx!(ops, meta);
    let mut last_a = 0u8;
    let mut last_b = 0u8;
    for k in 0..max_iters {
        let a = p1[o1 + k];
        let b = p2[o2 + k];
        last_a = a;
        last_b = b;
        if a != b {
            let iters = (k + 1) as u64;
            cpu.x[r_a] = u64::from(a);
            cpu.x[r_b] = u64::from(b);
            cpu.x[r_i] = i0.wrapping_add(iters);
            cpu.flag_a = u64::from(a);
            cpu.flag_b = u64::from(b);
            cpu.flag_kind = FLAG_SUB32;
            let consumed = (k as u64) * 6 + 5;
            loop_goto!(cpu, space, code, exit_ne, rem - consumed, base, meta);
        }
        if a == 0 {
            let iters = (k + 1) as u64;
            cpu.x[r_a] = 0;
            cpu.x[r_b] = 0;
            cpu.x[r_i] = i0.wrapping_add(iters);
            cpu.flag_a = 0;
            cpu.flag_b = 0;
            cpu.flag_kind = FLAG_SUB32;
            loop_goto!(cpu, space, code, cur + 6, rem - iters * 6, base, meta);
        }
    }
    let iters = max_iters as u64;
    cpu.x[r_a] = u64::from(last_a);
    cpu.x[r_b] = u64::from(last_b);
    cpu.x[r_i] = i0.wrapping_add(iters);
    cpu.flag_a = u64::from(last_a);
    cpu.flag_b = u64::from(last_b);
    cpu.flag_kind = FLAG_SUB32;
    loop_goto!(cpu, space, code, cur, rem - iters * 6, base, meta)
}

/// 6-insn BusyBox `index_in_strings` compare loop:
/// `ADD i, i, #1; CBZ a, exit_z; LDRB b, [s1, i]; LDRB a, [s2, i]; CMP a, b; B.EQ -5`.
#[inline(never)]
fn op_loop_strcmp_eq(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    let r_a = p_rd(op.packed);
    let r_b = p_rn(op.packed);
    let r_s1 = p_rm(op.packed);
    let r_s2 = p_a(op.packed) as usize;
    let r_i = p_b(op.packed) as usize;
    let exit_z = (op.imm & 1023) as usize;
    let mut i_val = cpu.x[r_i];
    if (cpu.x[r_a] as u32) == 0 {
        if rem < 2 {
            ref_exit!(cpu, ops, base, left, meta);
        }
        cpu.x[r_i] = i_val.wrapping_add(1);
        loop_goto!(cpu, space, code, exit_z, rem - 2, base, meta);
    }
    if rem < 6 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let i_start = i_val.wrapping_add(1);
    let a1 = cpu.x[r_s1].wrapping_add(i_start);
    let a2 = cpu.x[r_s2].wrapping_add(i_start);
    let Some(p1) = space.read_page(a1) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(p2) = space.read_page(a2) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let o1 = (a1 & 4095) as usize;
    let o2 = (a2 & 4095) as usize;
    let max_iters = (4096 - o1).min(4096 - o2).min((rem / 6) as usize);
    let cur = cur_idx!(ops, meta);
    let mut last_a = 0u8;
    let mut last_b = 0u8;
    for k in 0..max_iters {
        let b = p1[o1 + k];
        let a = p2[o2 + k];
        last_a = a;
        last_b = b;
        i_val = i_start.wrapping_add(k as u64);
        if a != b {
            let iters = (k + 1) as u64;
            cpu.x[r_a] = u64::from(a);
            cpu.x[r_b] = u64::from(b);
            cpu.x[r_i] = i_val;
            cpu.flag_a = u64::from(a);
            cpu.flag_b = u64::from(b);
            cpu.flag_kind = FLAG_SUB32;
            loop_goto!(cpu, space, code, cur + 6, rem - iters * 6, base, meta);
        }
        if a == 0 {
            // Next iteration will do `ADD i, i, #1; CBZ a, exit_z` (2 insns) if budget allows!
            let iters = (k + 1) as u64;
            let rem_after = rem - iters * 6;
            cpu.x[r_a] = 0;
            cpu.x[r_b] = 0;
            cpu.flag_a = 0;
            cpu.flag_b = 0;
            cpu.flag_kind = FLAG_SUB32;
            if rem_after >= 2 {
                cpu.x[r_i] = i_val.wrapping_add(1);
                loop_goto!(cpu, space, code, exit_z, rem_after - 2, base, meta);
            }
            cpu.x[r_i] = i_val;
            loop_goto!(cpu, space, code, cur, rem_after, base, meta);
        }
    }
    let iters = max_iters as u64;
    cpu.x[r_a] = u64::from(last_a);
    cpu.x[r_b] = u64::from(last_b);
    cpu.x[r_i] = i_val;
    cpu.flag_a = u64::from(last_a);
    cpu.flag_b = u64::from(last_b);
    cpu.flag_kind = FLAG_SUB32;
    loop_goto!(cpu, space, code, cur, rem - iters * 6, base, meta)
}

/// 5-insn djb2 / GNU string hash loop:
/// `ADD t, ch, h; LDRB ch, [p]; ADD h, t, t, LSL #5; ADD p, p, #1; CBNZ ch, -4`.
#[inline(never)]
fn op_loop_strhash(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    if rem < 5 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let r_t = p_rd(op.packed);
    let r_ch = p_rn(op.packed);
    let r_h = p_rm(op.packed);
    let r_p = p_a(op.packed) as usize;
    let shift = p_b(op.packed) & 31;
    let p0 = cpu.x[r_p];
    let Some(page) = space.read_page(p0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let off0 = (p0 & 4095) as usize;
    let max_iters = (4096 - off0).min((rem / 5) as usize);
    let mut ch = cpu.x[r_ch] as u32;
    let mut h = cpu.x[r_h] as u32;
    let mut t = 0u32;
    let cur = cur_idx!(ops, meta);
    let slice = &page[off0..off0 + max_iters];
    for (i, &byte) in slice.iter().enumerate() {
        t = ch.wrapping_add(h);
        ch = u32::from(byte);
        h = t.wrapping_add(t << shift);
        if ch == 0 {
            let iters = (i + 1) as u64;
            cpu.x[r_t] = u64::from(t);
            cpu.x[r_ch] = 0;
            cpu.x[r_h] = u64::from(h);
            cpu.x[r_p] = p0.wrapping_add(iters);
            loop_goto!(cpu, space, code, cur + 5, rem - iters * 5, base, meta);
        }
    }
    let iters = max_iters as u64;
    cpu.x[r_t] = u64::from(t);
    cpu.x[r_ch] = u64::from(ch);
    cpu.x[r_h] = u64::from(h);
    cpu.x[r_p] = p0.wrapping_add(iters);
    loop_goto!(cpu, space, code, cur, rem - iters * 5, base, meta)
}

/// 14-insn buffered literal-copy loop (e.g. gzip output-buffer loop):
/// copies `dst[outcnt++] = src[i++]` in bulk while `i != end` and `outcnt + 1 < lim`,
/// hoisting `src`, `dst`, and `state` page lookups out of the loop.
#[inline(never)]
fn op_loop_gzip_lit(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, _)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let rem = left + ops.len() as u64;
    if rem < 14 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(desc) = code.page_const(meta, op.imm) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let r_end = p_rd(op.packed);
    let r_i = p_rn(op.packed);
    let r_st = p_rm(op.packed);
    let r_src = p_a(op.packed) as usize;
    let r_idx = p_b(op.packed) as usize;
    let r_dst = (desc & 63) as usize;
    let r_inc = ((desc >> 6) & 63) as usize;
    let r_chk = ((desc >> 12) & 63) as usize;
    let off_idx = (((desc >> 18) & 0xfff) as i64) << 52 >> 52;
    let off_dst = (((desc >> 30) & 0xfff) as i64) << 52 >> 52;
    let lim = ((desc >> 42) & 0xffff) as u32;
    let i0 = cpu.x[r_i];
    let end_val = cpu.x[r_end];
    if i0 == end_val {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let st_base = cpu.x[r_st];
    let st_idx_addr = st_base.wrapping_add(off_idx as u64);
    let st_dst_addr = st_base.wrapping_add(off_dst as u64);
    let st_idx_off = (st_idx_addr & 4095) as usize;
    if st_idx_off > 4092 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(st_slot) = space.wtlb_slot(st_idx_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if space.rtlb_slot(st_idx_addr) != Some(st_slot) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let Some(outcnt_bytes) = space.load::<4>(st_idx_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(dst_bytes) = space.load::<8>(st_dst_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let outcnt0 = u32::from_le_bytes(outcnt_bytes);
    let dst_ptr = u64::from_le_bytes(dst_bytes);
    if outcnt0.wrapping_add(1) >= lim {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let src_addr = cpu.x[r_src].wrapping_add(i0);
    let dst_addr = dst_ptr.wrapping_add(u64::from(outcnt0));
    let Some(src_slot) = space.rtlb_slot(src_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let Some(dst_slot) = space.wtlb_slot(dst_addr) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    if src_slot == dst_slot || src_slot == st_slot || dst_slot == st_slot {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let src_off = (src_addr & 4095) as usize;
    let dst_off = (dst_addr & 4095) as usize;
    let dist = end_val.wrapping_sub(i0);
    let until_flush = (lim - 1 - outcnt0) as usize;
    let mut n = (4096 - src_off).min(4096 - dst_off).min(until_flush).min((rem / 14) as usize);
    if dist < n as u64 {
        n = dist as usize;
    }
    if n == 0 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let last_byte: u8;
    let new_outcnt = outcnt0.wrapping_add(n as u32);
    {
        let pages = space.unique_mut();
        let (src_page, dst_page): (&[u8; 4096], &mut [u8; 4096]) = if src_slot < dst_slot {
            let (lo, hi) = pages.split_at_mut(dst_slot);
            (&lo[src_slot], &mut hi[0])
        } else {
            let (lo, hi) = pages.split_at_mut(src_slot);
            (&hi[0], &mut lo[dst_slot])
        };
        let src_slice = &src_page[src_off..src_off + n];
        dst_page[dst_off..dst_off + n].copy_from_slice(src_slice);
        last_byte = src_slice[n - 1];
        pages[st_slot][st_idx_off..st_idx_off + 4].copy_from_slice(&new_outcnt.to_le_bytes());
    }
    space.note_write();
    cpu.x[r_idx] = u64::from(new_outcnt.wrapping_sub(1));
    cpu.x[r_dst] = dst_ptr;
    cpu.x[r_inc] = u64::from(last_byte);
    cpu.x[r_chk] = u64::from(new_outcnt);
    cpu.x[r_i] = i0.wrapping_add(n as u64);
    cpu.flag_a = u64::from(new_outcnt);
    cpu.flag_b = u64::from(lim);
    cpu.flag_kind = FLAG_SUB32;
    let cur = cur_idx!(ops, meta);
    loop_goto!(cpu, space, code, cur, rem - (n as u64) * 14, base, meta)
}

// ---- Additional Sprint B general 2-op & 3-op superinstructions (SHA-256 round & gzip ct_tally) ----

#[inline(never)]
fn op_ldr16_add_imm32_str16(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<2>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(u16::from_le_bytes(b0));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32).wrapping_add(o1.imm));
    let addr2 = cpu.x[p_rn(o2.packed)].wrapping_add(o2.imm as i32 as i64 as u64);
    if !space.store(addr2, (cpu.x[p_rd(o2.packed)] as u16).to_le_bytes()) {
        ref_exit!(cpu, &ops[2..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr32_add_imm32_str32(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<4>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(u32::from_le_bytes(b0));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32).wrapping_add(o1.imm));
    let addr2 = cpu.x[p_rn(o2.packed)].wrapping_add(o2.imm as i32 as i64 as u64);
    if !space.store(addr2, (cpu.x[p_rd(o2.packed)] as u32).to_le_bytes()) {
        ref_exit!(cpu, &ops[2..], base, left, meta);
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov32_x2_b_local(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(cpu.x[p_rm(o0.packed)] as u32);
    cpu.x[p_rd(o1.packed)] = u64::from(cpu.x[p_rm(o1.packed)] as u32);
    jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
}

#[inline(never)]
fn op_mov32_subs_imm64_bcond(
    cpu: &mut Cpu,
    space: &mut AddressSpace,
    code: &CodeTable,
    ops: &[Op],
    base: u64,
    left: u64,
    meta: usize,
) -> u64 {
    let [o0, o1, o2, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(cpu.x[p_rm(o0.packed)] as u32);
    let a = cpu.x[p_rn(o1.packed)];
    let b = u64::from(o1.imm);
    cpu.flag_a = a;
    cpu.flag_b = b;
    cpu.flag_kind = FLAG_SUB64;
    cpu.x[p_rd(o1.packed)] = a.wrapping_sub(b);
    if cond_sub64(p_a(o2.packed), a, b) {
        jump_local!(cpu, space, code, rest, o2.imm as usize, base, left, meta)
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_and32_eor_ror32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32) & (cpu.x[p_rm(o0.packed)] as u32));
    let b1 = (cpu.x[p_rm(o1.packed)] as u32).rotate_right(u32::from(p_b(o1.packed) & 31));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) ^ b1);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_eor_ror32_and32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b0 = (cpu.x[p_rm(o0.packed)] as u32).rotate_right(u32::from(p_b(o0.packed) & 31));
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32) ^ b0);
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) & (cpu.x[p_rm(o1.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_eor32_eor_ror32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32) ^ (cpu.x[p_rm(o0.packed)] as u32));
    let b1 = (cpu.x[p_rm(o1.packed)] as u32).rotate_right(u32::from(p_b(o1.packed) & 31));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) ^ b1);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_bic32_eor32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let b0 = (cpu.x[p_rm(o0.packed)] as u32) << u32::from(p_b(o0.packed) & 31);
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32) & !b0);
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) ^ (cpu.x[p_rm(o1.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add32_and32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32).wrapping_add(cpu.x[p_rm(o0.packed)] as u32));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) & (cpu.x[p_rm(o1.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add32_eor32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32).wrapping_add(cpu.x[p_rm(o0.packed)] as u32));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32) ^ (cpu.x[p_rm(o1.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add32_ror_imm32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32).wrapping_add(cpu.x[p_rm(o0.packed)] as u32));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rm(o1.packed)] as u32).rotate_right(u32::from(p_a(o1.packed) & 31)));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_mov32_add32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(cpu.x[p_rm(o0.packed)] as u32);
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32).wrapping_add(cpu.x[p_rm(o1.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ubfm64_add32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = ((cpu.x[p_rn(o0.packed)] << p_a(o0.packed)) >> p_b(o0.packed)) << (o0.imm & 63);
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32).wrapping_add(cpu.x[p_rm(o1.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_ldr32r_add_imm64(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(index(cpu.x[p_rm(o0.packed)], p_a(o0.packed)) << p_b(o0.packed));
    let Some(b0) = space.load::<4>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(u32::from_le_bytes(b0));
    cpu.x[p_rd(o1.packed)] = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_add_imm64_ldr8(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let addr1 = cpu.x[p_rn(o1.packed)].wrapping_add(o1.imm as i32 as i64 as u64);
    let Some(b1) = space.load::<1>(addr1) else {
        ref_exit!(cpu, &ops[1..], base, left, meta);
    };
    cpu.x[p_rd(o1.packed)] = u64::from(b1[0]);
    next_slice!(cpu, space, code, rest, base, left, meta)
}

#[inline(never)]
fn op_str8_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    if !space.store(addr0, [cpu.x[p_rd(o0.packed)] as u8]) {
        ref_exit!(cpu, ops, base, left, meta);
    }
    let target = cpu.x[p_rn(o1.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_ldr8_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<1>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(b0[0]);
    let target = cpu.x[p_rn(o1.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_ldr32_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<4>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(u32::from_le_bytes(b0));
    let target = cpu.x[p_rn(o1.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_ldr64_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let addr0 = cpu.x[p_rn(o0.packed)].wrapping_add(o0.imm as i32 as i64 as u64);
    let Some(b0) = space.load::<8>(addr0) else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from_le_bytes(b0);
    let target = cpu.x[p_rn(o1.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_mov64_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = cpu.x[p_rm(o0.packed)];
    let target = cpu.x[p_rn(o1.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_mov32_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(cpu.x[p_rm(o0.packed)] as u32);
    let target = cpu.x[p_rn(o1.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_mov_imm32_br(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from(o0.imm);
    let target = cpu.x[p_rn(o1.packed)];
    jump_pc!(cpu, space, code, rest, target, base, left, meta)
}

#[inline(never)]
fn op_add32_add32(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let [o0, o1, rest @ ..] = ops else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    cpu.x[p_rd(o0.packed)] = u64::from((cpu.x[p_rn(o0.packed)] as u32).wrapping_add(cpu.x[p_rm(o0.packed)] as u32));
    cpu.x[p_rd(o1.packed)] = u64::from((cpu.x[p_rn(o1.packed)] as u32).wrapping_add(cpu.x[p_rm(o1.packed)] as u32));
    next_slice!(cpu, space, code, rest, base, left, meta)
}

// ================================================================================================
// Lowering `Fields` -> `Op` + Peephole Fusion
// ================================================================================================

fn in_page_target(idx: usize, rel_words: u64) -> Option<usize> {
    let target = (idx as i64).checked_add(rel_words as i64)?;
    (0..WORDS as i64).contains(&target).then_some(target as usize)
}

fn fits_i16(v: u64) -> bool {
    let s = v as i64;
    (i16::MIN as i64..=i16::MAX as i64).contains(&s)
}

impl CodeTable {
    fn lower_single(pool: &mut ConstPool<'_>, f: &Fields, idx: usize, _base: u64) -> Op {
        let p = pack(f.rd, f.rn, f.rm, f.a, f.b, f.c);
        match f.kind {
            k::Undecoded => Op::UNDECODED,
            k::Slow => Op::SLOW,
            k::Vector => vector::lower(f.imm as u32).unwrap_or(Op::SLOW),
            k::Nop => Op { handler: op_nop, packed: 0, imm: 0 },
            k::Svc => Op { handler: op_svc, packed: 0, imm: 0 },
            k::AddImm64 => Op { handler: op_add_imm64, packed: p, imm: f.imm as u32 },
            k::AddImm32 => Op { handler: op_add_imm32, packed: p, imm: f.imm as u32 },
            k::AddsImm64 => Op { handler: op_adds_imm64, packed: p, imm: f.imm as u32 },
            k::AddsImm32 => Op { handler: op_adds_imm32, packed: p, imm: f.imm as u32 },
            k::SubsImm64 => Op { handler: op_subs_imm64, packed: p, imm: f.imm as u32 },
            k::SubsImm32 => Op { handler: op_subs_imm32, packed: p, imm: f.imm as u32 },
            k::Add64 => {
                if f.c == 0 {
                    Op { handler: op_add64, packed: p, imm: 0 }
                } else {
                    Op { handler: op_add_lsl64, packed: pack(f.rd, f.rn, f.rm, 0, f.c, 0), imm: 0 }
                }
            }
            k::Add32 => {
                if f.c == 0 {
                    Op { handler: op_add32, packed: p, imm: 0 }
                } else {
                    Op { handler: op_add_lsl32, packed: pack(f.rd, f.rn, f.rm, 0, f.c, 0), imm: 0 }
                }
            }
            k::Adds64 => {
                if f.c == 0 {
                    Op { handler: op_adds64, packed: p, imm: 0 }
                } else {
                    Op { handler: op_shifted64, packed: pack(f.rd, f.rn, f.rm, 1, f.c, 0), imm: 0 }
                }
            }
            k::Adds32 => {
                if f.c == 0 {
                    Op { handler: op_adds32, packed: p, imm: 0 }
                } else {
                    Op { handler: op_shifted32, packed: pack(f.rd, f.rn, f.rm, 1, f.c, 0), imm: 0 }
                }
            }
            k::Sub64 => {
                if f.c == 0 {
                    Op { handler: op_sub64, packed: p, imm: 0 }
                } else {
                    Op { handler: op_sub_lsl64, packed: pack(f.rd, f.rn, f.rm, 2, f.c, 0), imm: 0 }
                }
            }
            k::Sub32 => {
                if f.c == 0 {
                    Op { handler: op_sub32, packed: p, imm: 0 }
                } else {
                    Op { handler: op_sub_lsl32, packed: pack(f.rd, f.rn, f.rm, 2, f.c, 0), imm: 0 }
                }
            }
            k::Subs64 => {
                if f.c == 0 {
                    Op { handler: op_subs64, packed: p, imm: 0 }
                } else {
                    Op { handler: op_shifted64, packed: pack(f.rd, f.rn, f.rm, 3, f.c, 0), imm: 0 }
                }
            }
            k::Subs32 => {
                if f.c == 0 {
                    Op { handler: op_subs32, packed: p, imm: 0 }
                } else {
                    Op { handler: op_shifted32, packed: pack(f.rd, f.rn, f.rm, 3, f.c, 0), imm: 0 }
                }
            }
            k::AddExt64 => Op { handler: op_add_ext64, packed: p, imm: 0 },
            k::SubExt64 => Op { handler: op_sub_ext64, packed: p, imm: 0 },
            k::And64 => {
                if f.c == 0 && f.imm == 0 {
                    Op { handler: op_and64, packed: p, imm: 0 }
                } else if f.imm != 0 {
                    Op { handler: op_bic_lsl64, packed: pack(f.rd, f.rn, f.rm, 4, f.c, 0), imm: f.imm as u32 }
                } else {
                    Op { handler: op_and_lsl64, packed: pack(f.rd, f.rn, f.rm, 4, f.c, 0), imm: 0 }
                }
            }
            k::And32 => {
                if f.c == 0 && f.imm == 0 {
                    Op { handler: op_and32, packed: p, imm: 0 }
                } else if f.imm != 0 {
                    Op { handler: op_bic_lsl32, packed: pack(f.rd, f.rn, f.rm, 4, f.c, 0), imm: f.imm as u32 }
                } else {
                    Op { handler: op_and_lsl32, packed: pack(f.rd, f.rn, f.rm, 4, f.c, 0), imm: 0 }
                }
            }
            k::Orr64 => {
                if f.c == 0 && f.imm == 0 {
                    Op { handler: op_orr64, packed: p, imm: 0 }
                } else if f.imm != 0 {
                    Op { handler: op_orn_lsl64, packed: pack(f.rd, f.rn, f.rm, 5, f.c, 0), imm: f.imm as u32 }
                } else {
                    Op { handler: op_orr_lsl64, packed: pack(f.rd, f.rn, f.rm, 5, f.c, 0), imm: 0 }
                }
            }
            k::Orr32 => {
                if f.c == 0 && f.imm == 0 {
                    Op { handler: op_orr32, packed: p, imm: 0 }
                } else if f.imm != 0 {
                    Op { handler: op_orn_lsl32, packed: pack(f.rd, f.rn, f.rm, 5, f.c, 0), imm: f.imm as u32 }
                } else {
                    Op { handler: op_orr_lsl32, packed: pack(f.rd, f.rn, f.rm, 5, f.c, 0), imm: 0 }
                }
            }
            k::Eor64 => {
                if f.c == 0 && f.imm == 0 {
                    Op { handler: op_eor64, packed: p, imm: 0 }
                } else if f.imm == 0 {
                    Op { handler: op_eor_lsl64, packed: pack(f.rd, f.rn, f.rm, 6, f.c, 0), imm: 0 }
                } else {
                    Op { handler: op_shifted64, packed: pack(f.rd, f.rn, f.rm, 6, f.c, 0), imm: f.imm as u32 }
                }
            }
            k::Eor32 => {
                if f.c == 0 && f.imm == 0 {
                    Op { handler: op_eor32, packed: p, imm: 0 }
                } else if f.imm == 0 {
                    Op { handler: op_eor_lsl32, packed: pack(f.rd, f.rn, f.rm, 6, f.c, 0), imm: 0 }
                } else {
                    Op { handler: op_shifted32, packed: pack(f.rd, f.rn, f.rm, 6, f.c, 0), imm: f.imm as u32 }
                }
            }
            k::Ands64 => {
                if f.c == 0 && f.imm == 0 {
                    Op { handler: op_ands64, packed: p, imm: 0 }
                } else {
                    Op { handler: op_shifted64, packed: pack(f.rd, f.rn, f.rm, 7, f.c, 0), imm: f.imm as u32 }
                }
            }
            k::Ands32 => {
                if f.c == 0 && f.imm == 0 {
                    Op { handler: op_ands32, packed: p, imm: 0 }
                } else {
                    Op { handler: op_shifted32, packed: pack(f.rd, f.rn, f.rm, 7, f.c, 0), imm: f.imm as u32 }
                }
            }
            k::Shifted64 => {
                let packed = pack(f.rd, f.rn, f.rm, f.a, f.c, f.b);
                let handler: Handler = match (f.a, f.b, f.imm != 0) {
                    (0, 0, false) => op_add_lsl64,
                    (0, 1, false) => op_add_lsr64,
                    (0, 2, false) => op_add_asr64,
                    (2, 0, false) => op_sub_lsl64,
                    (2, 1, false) => op_sub_lsr64,
                    (4, 0, false) => op_and_lsl64,
                    (4, 1, false) => op_and_lsr64,
                    (4, 0, true) => op_bic_lsl64,
                    (5, 0, false) => op_orr_lsl64,
                    (5, 1, false) => op_orr_lsr64,
                    (5, 0, true) => op_orn_lsl64,
                    (6, 0, false) => op_eor_lsl64,
                    (6, 1, false) => op_eor_lsr64,
                    (6, 3, false) => op_eor_ror64,
                    _ => op_shifted64,
                };
                Op { handler, packed, imm: f.imm as u32 }
            }
            k::Shifted32 => {
                let packed = pack(f.rd, f.rn, f.rm, f.a, f.c, f.b);
                let handler: Handler = match (f.a, f.b, f.imm != 0) {
                    (0, 0, false) => op_add_lsl32,
                    (0, 1, false) => op_add_lsr32,
                    (0, 2, false) => op_add_asr32,
                    (2, 0, false) => op_sub_lsl32,
                    (2, 1, false) => op_sub_lsr32,
                    (4, 0, false) => op_and_lsl32,
                    (4, 1, false) => op_and_lsr32,
                    (4, 3, false) => op_and_ror32,
                    (4, 0, true) => op_bic_lsl32,
                    (4, 1, true) => op_bic_lsr32,
                    (5, 0, false) => op_orr_lsl32,
                    (5, 1, false) => op_orr_lsr32,
                    (5, 3, false) => op_orr_ror32,
                    (5, 0, true) => op_orn_lsl32,
                    (6, 0, false) => op_eor_lsl32,
                    (6, 1, false) => op_eor_lsr32,
                    (6, 3, false) => op_eor_ror32,
                    (6, 3, true) => op_eon_ror32,
                    _ => op_shifted32,
                };
                Op { handler, packed, imm: f.imm as u32 }
            }
            k::Mov64 => Op { handler: op_mov64, packed: p, imm: 0 },
            k::Mov32 => Op { handler: op_mov32, packed: p, imm: 0 },
            k::AndImm64 => {
                let c = pool.push(f.imm);
                Op { handler: op_and_imm64, packed: p, imm: c }
            }
            k::AndImm32 => Op { handler: op_and_imm32, packed: p, imm: f.imm as u32 },
            k::OrrImm64 => {
                let c = pool.push(f.imm);
                Op { handler: op_orr_imm64, packed: p, imm: c }
            }
            k::OrrImm32 => Op { handler: op_orr_imm32, packed: p, imm: f.imm as u32 },
            k::EorImm64 => {
                let c = pool.push(f.imm);
                Op { handler: op_eor_imm64, packed: p, imm: c }
            }
            k::EorImm32 => Op { handler: op_eor_imm32, packed: p, imm: f.imm as u32 },
            k::AndsImm64 => {
                let c = pool.push(f.imm);
                Op { handler: op_ands_imm64, packed: p, imm: c }
            }
            k::AndsImm32 => Op { handler: op_ands_imm32, packed: p, imm: f.imm as u32 },
            k::MovImm => {
                if f.imm <= u64::from(u32::MAX) {
                    Op { handler: op_mov_imm32, packed: p, imm: f.imm as u32 }
                } else {
                    let c = pool.push(f.imm);
                    Op { handler: op_mov_const64, packed: p, imm: c }
                }
            }
            k::MovK64 => Op { handler: op_movk64, packed: p, imm: f.imm as u32 },
            k::MovK32 => Op { handler: op_movk32, packed: p, imm: f.imm as u32 },
            k::Ubfm64 => Op { handler: op_ubfm64, packed: pack(f.rd, f.rn, 0, f.a, f.b, 0), imm: u32::from(f.c) },
            k::Ubfm32 => Op { handler: op_ubfm32, packed: pack(f.rd, f.rn, 0, f.a, f.b, 0), imm: u32::from(f.c) },
            k::Sbfm64 => Op { handler: op_sbfm64, packed: pack(f.rd, f.rn, 0, f.a, f.b, 0), imm: u32::from(f.c) },
            k::Sbfm32 => Op { handler: op_sbfm32, packed: pack(f.rd, f.rn, 0, f.a, f.b, 0), imm: u32::from(f.c) },
            k::Bfm64 => {
                let c = pool.push(f.imm);
                Op { handler: op_bfm64, packed: p, imm: c }
            }
            k::Bfm32 => Op { handler: op_bfm32, packed: p, imm: f.imm as u32 },
            k::Extr64 => {
                if f.rn == f.rm {
                    Op { handler: op_ror_imm64, packed: p, imm: 0 }
                } else {
                    Op { handler: op_extr64, packed: p, imm: 0 }
                }
            }
            k::Extr32 => {
                if f.rn == f.rm {
                    Op { handler: op_ror_imm32, packed: p, imm: 0 }
                } else {
                    Op { handler: op_extr32, packed: p, imm: 0 }
                }
            }
            k::Csel64 => Op { handler: op_csel64, packed: p, imm: f.imm as u32 },
            k::Csel32 => Op { handler: op_csel32, packed: p, imm: f.imm as u32 },
            k::Ccmp64 => Op { handler: op_ccmp64, packed: p, imm: f.imm as u32 },
            k::Ccmp32 => Op { handler: op_ccmp32, packed: p, imm: f.imm as u32 },
            k::Ccmn64 => Op { handler: op_ccmn64, packed: p, imm: f.imm as u32 },
            k::Ccmn32 => Op { handler: op_ccmn32, packed: p, imm: f.imm as u32 },
            k::Madd64 => Op { handler: op_madd64, packed: p, imm: 0 },
            k::Madd32 => Op { handler: op_madd32, packed: p, imm: 0 },
            k::Msub64 => Op { handler: op_msub64, packed: p, imm: 0 },
            k::Msub32 => Op { handler: op_msub32, packed: p, imm: 0 },
            k::Smaddl => Op { handler: op_smaddl, packed: p, imm: 0 },
            k::Umaddl => Op { handler: op_umaddl, packed: p, imm: 0 },
            k::Umulh => Op { handler: op_umulh, packed: p, imm: 0 },
            k::Smulh => Op { handler: op_smulh, packed: p, imm: 0 },
            k::Lslv64 => Op { handler: op_lslv64, packed: p, imm: 0 },
            k::Lslv32 => Op { handler: op_lslv32, packed: p, imm: 0 },
            k::Lsrv64 => Op { handler: op_lsrv64, packed: p, imm: 0 },
            k::Lsrv32 => Op { handler: op_lsrv32, packed: p, imm: 0 },
            k::Asrv64 => Op { handler: op_asrv64, packed: p, imm: 0 },
            k::Asrv32 => Op { handler: op_asrv32, packed: p, imm: 0 },
            k::Rorv64 => Op { handler: op_rorv64, packed: p, imm: 0 },
            k::Rorv32 => Op { handler: op_rorv32, packed: p, imm: 0 },
            k::Udiv64 => Op { handler: op_udiv64, packed: p, imm: 0 },
            k::Udiv32 => Op { handler: op_udiv32, packed: p, imm: 0 },
            k::Sdiv64 => Op { handler: op_sdiv64, packed: p, imm: 0 },
            k::Sdiv32 => Op { handler: op_sdiv32, packed: p, imm: 0 },
            k::Clz64 => Op { handler: op_clz64, packed: p, imm: 0 },
            k::Clz32 => Op { handler: op_clz32, packed: p, imm: 0 },
            k::Rbit64 => Op { handler: op_rbit64, packed: p, imm: 0 },
            k::Rbit32 => Op { handler: op_rbit32, packed: p, imm: 0 },
            k::RevW => Op { handler: op_rev_w, packed: p, imm: 0 },
            k::Rev32 => Op { handler: op_rev32, packed: p, imm: 0 },
            k::Rev64 => Op { handler: op_rev64, packed: p, imm: 0 },
            k::Extended64 => Op { handler: op_extended64, packed: p, imm: 0 },
            k::Extended32 => Op { handler: op_extended32, packed: p, imm: 0 },
            k::Adr => Op { handler: op_adr, packed: p, imm: f.imm as u32 },
            k::Adrp => Op { handler: op_adrp, packed: p, imm: ((f.imm as i64) >> 12) as i32 as u32 },
            k::MrsTp => Op { handler: op_mrs_tp, packed: p, imm: 0 },
            k::MsrTp => Op { handler: op_msr_tp, packed: p, imm: 0 },
            k::B => match in_page_target(idx, f.imm) {
                Some(t) => Op { handler: op_b_local, packed: 0, imm: t as u32 },
                None => Op { handler: op_b_far, packed: 0, imm: f.imm as u32 },
            },
            k::Bl => Op { handler: op_bl, packed: 0, imm: f.imm as u32 },
            k::Bcond => match in_page_target(idx, f.imm) {
                Some(t) => Op { handler: op_bcond_local, packed: p, imm: t as u32 },
                None => Op { handler: op_bcond_far, packed: p, imm: f.imm as u32 },
            },
            k::Cbz64 => match in_page_target(idx, f.imm) {
                Some(t) => Op { handler: op_cbz64_local, packed: p, imm: t as u32 },
                None => Op { handler: op_cbz64_far, packed: p, imm: f.imm as u32 },
            },
            k::Cbz32 => match in_page_target(idx, f.imm) {
                Some(t) => Op { handler: op_cbz32_local, packed: p, imm: t as u32 },
                None => Op { handler: op_cbz32_far, packed: p, imm: f.imm as u32 },
            },
            k::Cbnz64 => match in_page_target(idx, f.imm) {
                Some(t) => Op { handler: op_cbnz64_local, packed: p, imm: t as u32 },
                None => Op { handler: op_cbnz64_far, packed: p, imm: f.imm as u32 },
            },
            k::Cbnz32 => match in_page_target(idx, f.imm) {
                Some(t) => Op { handler: op_cbnz32_local, packed: p, imm: t as u32 },
                None => Op { handler: op_cbnz32_far, packed: p, imm: f.imm as u32 },
            },
            k::Tbz => match in_page_target(idx, f.imm) {
                Some(t) => Op { handler: op_tbz_local, packed: p, imm: t as u32 },
                None => Op { handler: op_tbz_far, packed: p, imm: f.imm as u32 },
            },
            k::Tbnz => match in_page_target(idx, f.imm) {
                Some(t) => Op { handler: op_tbnz_local, packed: p, imm: t as u32 },
                None => Op { handler: op_tbnz_far, packed: p, imm: f.imm as u32 },
            },
            k::Br => Op { handler: op_br, packed: p, imm: 0 },
            k::Blr => Op { handler: op_blr, packed: p, imm: 0 },
            k::Ldr8
            | k::Ldr16
            | k::Ldr32
            | k::Ldr64
            | k::Ldrs8x
            | k::Ldrs16x
            | k::Ldrs32x
            | k::Ldrs8w
            | k::Ldrs16w
            | k::Str8
            | k::Str16
            | k::Str32
            | k::Str64
            | k::LdrV32
            | k::LdrV64
            | k::LdrV128
            | k::StrV32
            | k::StrV64
            | k::StrV128 => {
                let addr_off = f.imm as u32 as i32 as i64 as u64;
                let wb_off = (f.imm >> 32) as u32 as i32 as i64 as u64;
                let has_wb = f.rm != SINK as u8;
                let (h_plain, h_wb): (Handler, Handler) = match f.kind {
                    k::Ldr8 => (op_ldr8, op_ldr8_wb),
                    k::Ldr16 => (op_ldr16, op_ldr16_wb),
                    k::Ldr32 => (op_ldr32, op_ldr32_wb),
                    k::Ldr64 => (op_ldr64, op_ldr64_wb),
                    k::Ldrs8x => (op_ldrs8x, op_ldrs8x_wb),
                    k::Ldrs16x => (op_ldrs16x, op_ldrs16x_wb),
                    k::Ldrs32x => (op_ldrs32x, op_ldrs32x_wb),
                    k::Ldrs8w => (op_ldrs8w, op_ldrs8w_wb),
                    k::Ldrs16w => (op_ldrs16w, op_ldrs16w_wb),
                    k::Str8 => (op_str8, op_str8_wb),
                    k::Str16 => (op_str16, op_str16_wb),
                    k::Str32 => (op_str32, op_str32_wb),
                    k::Str64 => (op_str64, op_str64_wb),
                    k::LdrV32 => (op_ldrv32, op_ldrv32_wb),
                    k::LdrV64 => (op_ldrv64, op_ldrv64_wb),
                    k::LdrV128 => (op_ldrv128, op_ldrv128_wb),
                    k::StrV32 => (op_strv32, op_strv32_wb),
                    k::StrV64 => (op_strv64, op_strv64_wb),
                    _ => (op_strv128, op_strv128_wb),
                };
                if has_wb {
                    Op { handler: h_wb, packed: p, imm: pack_wb(addr_off, wb_off) }
                } else {
                    Op { handler: h_plain, packed: p, imm: addr_off as u32 }
                }
            }
            k::Ldr8R => Op { handler: op_ldr8_r, packed: p, imm: 0 },
            k::Ldr16R => Op { handler: op_ldr16_r, packed: p, imm: 0 },
            k::Ldr32R => Op { handler: op_ldr32_r, packed: p, imm: 0 },
            k::Ldr64R => Op { handler: op_ldr64_r, packed: p, imm: 0 },
            k::Ldrs8xR => Op { handler: op_ldrs8x_r, packed: p, imm: 0 },
            k::Ldrs16xR => Op { handler: op_ldrs16x_r, packed: p, imm: 0 },
            k::Ldrs32xR => Op { handler: op_ldrs32x_r, packed: p, imm: 0 },
            k::Ldrs8wR => Op { handler: op_ldrs8w_r, packed: p, imm: 0 },
            k::Ldrs16wR => Op { handler: op_ldrs16w_r, packed: p, imm: 0 },
            k::Str8R => Op { handler: op_str8_r, packed: p, imm: 0 },
            k::Str16R => Op { handler: op_str16_r, packed: p, imm: 0 },
            k::Str32R => Op { handler: op_str32_r, packed: p, imm: 0 },
            k::Str64R => Op { handler: op_str64_r, packed: p, imm: 0 },
            k::LdrV32R => Op { handler: op_ldrv32_r, packed: p, imm: 0 },
            k::LdrV64R => Op { handler: op_ldrv64_r, packed: p, imm: 0 },
            k::LdrV128R => Op { handler: op_ldrv128_r, packed: p, imm: 0 },
            k::StrV32R => Op { handler: op_strv32_r, packed: p, imm: 0 },
            k::StrV64R => Op { handler: op_strv64_r, packed: p, imm: 0 },
            k::StrV128R => Op { handler: op_strv128_r, packed: p, imm: 0 },
            k::LdrLit64 => Op { handler: op_ldr_lit64, packed: p, imm: f.imm as u32 },
            k::LdrLit32 => Op { handler: op_ldr_lit32, packed: p, imm: f.imm as u32 },
            k::Ldp64 | k::Ldp32 | k::Stp64 | k::Stp32 => {
                let addr_off = f.imm as u32 as i32 as i64 as u64;
                let wb_off = (f.imm >> 32) as u32 as i32 as i64 as u64;
                let has_wb = f.a != SINK as u8;
                let (h_plain, h_wb): (Handler, Handler) = match f.kind {
                    k::Ldp64 => (op_ldp64, op_ldp64_wb),
                    k::Ldp32 => (op_ldp32, op_ldp32_wb),
                    k::Stp64 => (op_stp64, op_stp64_wb),
                    _ => (op_stp32, op_stp32_wb),
                };
                if has_wb {
                    Op { handler: h_wb, packed: p, imm: pack_wb(addr_off, wb_off) }
                } else {
                    Op { handler: h_plain, packed: p, imm: addr_off as u32 }
                }
            }
            k::LdpV64 | k::LdpV128 | k::StpV64 | k::StpV128 => {
                let addr_off = f.imm as u32 as i32 as i64 as u64;
                let wb_off = (f.imm >> 32) as u32 as i32 as i64 as u64;
                let handler: Handler = match f.kind {
                    k::LdpV64 => op_ldpv64,
                    k::LdpV128 => op_ldpv128,
                    k::StpV64 => op_stpv64,
                    _ => op_stpv128,
                };
                Op { handler, packed: p, imm: pack_wb(addr_off, wb_off) }
            }
            k::Ldar64 => Op { handler: op_ldar64, packed: p, imm: 0 },
            k::Ldar32 => Op { handler: op_ldar32, packed: p, imm: 0 },
            k::Ldxr64 => Op { handler: op_ldxr64, packed: p, imm: 0 },
            k::Ldxr32 => Op { handler: op_ldxr32, packed: p, imm: 0 },
            k::Stlr64 => Op { handler: op_stlr64, packed: p, imm: 0 },
            k::Stlr32 => Op { handler: op_stlr32, packed: p, imm: 0 },
            k::Stxr64 => Op { handler: op_stxr64, packed: p, imm: 0 },
            k::Stxr32 => Op { handler: op_stxr32, packed: p, imm: 0 },
            k::Adc64 => Op { handler: op_adc64, packed: p, imm: 0 },
            k::Adc32 => Op { handler: op_adc32, packed: p, imm: 0 },
            k::FmovGpToVec => Op { handler: op_fmov_gp_to_vec, packed: p, imm: 0 },
            k::FmovVecToGp => Op { handler: op_fmov_vec_to_gp, packed: p, imm: 0 },
            k::FmovScalar => Op { handler: op_fmov_scalar, packed: p, imm: 0 },
            k::VecLogic => Op { handler: op_vec_logic, packed: p, imm: 0 },
            k::MrsFpcr => Op { handler: op_mrs_fpcr, packed: p, imm: 0 },
            k::MrsFpsr => Op { handler: op_mrs_fpsr, packed: p, imm: 0 },
            k::MrsDczid => Op { handler: op_mrs_dczid, packed: p, imm: 0 },
            k::VecMovi => {
                let c = pool.push(f.imm);
                Op { handler: op_vec_movi, packed: p, imm: c }
            }
            k::VecDupGp => Op { handler: op_vec_dup_gp, packed: p, imm: 0 },
        }
    }

    fn try_fuse_loop(page: &DecodedPage, pool: &mut ConstPool<'_>, idx: usize) -> Option<Op> {
        let decode_at = |off: usize| -> Fields { decode(page.word(idx + off)) };
        let f0 = decode_at(0);
        // 1. 2-insn strlen: LDRB rd, [rn], #1; CBNZ rd, -1
        if f0.kind == k::Ldr8
            && idx + 2 < WORDS
            && f0.rm == f0.rn
            && f0.rd != f0.rn
            && f0.rd != SINK as u8
            && f0.rn != SINK as u8
            && (f0.imm as u32) == 0
            && (f0.imm >> 32) == 1
        {
            let f1 = decode_at(1);
            if matches!(f1.kind, k::Cbnz32 | k::Cbnz64) && f1.rn == f0.rd && in_page_target(idx + 1, f1.imm) == Some(idx) {
                return Some(Op { handler: op_loop_strlen, packed: pack(f0.rd, f0.rn, 0, 0, 0, 0), imm: 0 });
            }
        }
        // 2. 9-insn table-driven byte CRC32 loop
        if f0.kind == k::Subs64 && f0.c == 0 && f0.rd == SINK as u8 && idx + 9 < WORDS {
            let f1 = decode_at(1);
            let f2 = decode_at(2);
            let f3 = decode_at(3);
            let f4 = decode_at(4);
            let f5 = decode_at(5);
            let f6 = decode_at(6);
            let f7 = decode_at(7);
            let f8 = decode_at(8);
            let p = f0.rn;
            let end = f0.rm;
            let tmp = f3.rd;
            let tbl = f6.rn;
            let crc = f7.rd;
            if f1.kind == k::Bcond
                && f1.a == 1
                && in_page_target(idx + 1, f1.imm) == Some(idx + 3)
                && f2.kind == k::Br
                && f3.kind == k::Ldr8
                && f3.rn == p
                && f3.rm == p
                && (f3.imm as u32) == 0
                && (f3.imm >> 32) == 1
                && f4.kind == k::Eor32
                && f4.c == 0
                && f4.imm == 0
                && f4.rd == tmp
                && ((f4.rn == crc && f4.rm == tmp) || (f4.rn == tmp && f4.rm == crc))
                && f5.kind == k::Ubfm64
                && f5.rd == tmp
                && f5.rn == tmp
                && f5.a == 56
                && f5.b == 56
                && f5.c == 2
                && f6.kind == k::Ldr32R
                && f6.rd == tmp
                && f6.rm == tmp
                && f6.a == 3
                && f6.b == 0
                && f7.kind == k::Shifted32
                && f7.rn == tmp
                && f7.rm == crc
                && f7.a == 6
                && f7.b == 1
                && f7.c == 8
                && f7.imm == 0
                && f8.kind == k::B
                && in_page_target(idx + 8, f8.imm) == Some(idx)
                && tmp != p
                && tmp != end
                && tmp != tbl
                && tmp != crc
                && tmp != SINK as u8
                && crc != p
                && crc != end
                && crc != tbl
                && crc != SINK as u8
                && p != end
                && p != SINK as u8
            {
                return Some(Op { handler: op_loop_crc32, packed: pack(crc, p, end, tbl, tmp, 0), imm: u32::from(f2.rn) });
            }
        }
        // 3. 6-insn rev32 word copy loop
        if f0.kind == k::Ldr32R && f0.a == 3 && f0.b == 0 && idx + 6 < WORDS {
            let f1 = decode_at(1);
            let f2 = decode_at(2);
            let f3 = decode_at(3);
            let f4 = decode_at(4);
            let f5 = decode_at(5);
            let tmp = f0.rd;
            let src = f0.rn;
            let r_idx = f0.rm;
            let dst = if f2.rn == r_idx { f2.rm } else { f2.rn };
            if f1.kind == k::RevW
                && f1.rd == tmp
                && f1.rn == tmp
                && f2.kind == k::Str32R
                && f2.rd == tmp
                && f2.a == 3
                && f2.b == 0
                && (f2.rn == r_idx || f2.rm == r_idx)
                && f3.kind == k::AddImm64
                && f3.rd == r_idx
                && f3.rn == r_idx
                && f3.imm == 4
                && f4.kind == k::SubsImm64
                && f4.rd == SINK as u8
                && f4.rn == r_idx
                && f4.imm <= u64::from(u32::MAX)
                && f5.kind == k::Bcond
                && f5.a == 1
                && in_page_target(idx + 5, f5.imm) == Some(idx)
                && tmp != SINK as u8
                && tmp != src
                && tmp != dst
                && tmp != r_idx
                && r_idx != src
                && r_idx != dst
                && r_idx != SINK as u8
            {
                return Some(Op { handler: op_loop_rev32_copy, packed: pack(tmp, src, dst, r_idx, 0, 0), imm: f4.imm as u32 });
            }
        }
        // 4. 17-insn SHA-256 W[16..64] expansion loop
        if f0.kind == k::Ldr32 && f0.rm == SINK as u8 && (f0.imm as u32) == 0x38 && idx + 17 < WORDS {
            let f1 = decode_at(1);
            let f2 = decode_at(2);
            let f3 = decode_at(3);
            let f4 = decode_at(4);
            let f5 = decode_at(5);
            let f6 = decode_at(6);
            let f7 = decode_at(7);
            let f8 = decode_at(8);
            let f9 = decode_at(9);
            let f10 = decode_at(10);
            let f11 = decode_at(11);
            let f12 = decode_at(12);
            let f13 = decode_at(13);
            let f14 = decode_at(14);
            let f15 = decode_at(15);
            let f16 = decode_at(16);
            let r_a = f0.rd;
            let r_ptr = f0.rn;
            let r_cnt = f1.rd;
            let r_t1 = f2.rd;
            let r_b = f5.rd;
            let r_t2 = f7.rd;
            let distinct = r_a != r_ptr
                && r_a != r_t1
                && r_a != r_cnt
                && r_a != r_t2
                && r_a != r_b
                && r_ptr != r_t1
                && r_ptr != r_cnt
                && r_ptr != r_t2
                && r_ptr != r_b
                && r_t1 != r_cnt
                && r_t1 != r_t2
                && r_t1 != r_b
                && r_cnt != r_t2
                && r_cnt != r_b
                && r_t2 != r_b
                && r_a != SINK as u8
                && r_ptr != SINK as u8
                && r_t1 != SINK as u8
                && r_cnt != SINK as u8
                && r_t2 != SINK as u8
                && r_b != SINK as u8;
            if distinct
                && f1.kind == k::AddImm32
                && f1.rn == r_cnt
                && f1.imm == 1
                && f2.kind == k::Extr32
                && f2.rn == r_a
                && f2.rm == r_a
                && f2.a == 19
                && f3.kind == k::Shifted32
                && f3.rd == r_t1
                && f3.rn == r_t1
                && f3.rm == r_a
                && f3.a == 6
                && f3.b == 3
                && f3.c == 17
                && f3.imm == 0
                && f4.kind == k::Shifted32
                && f4.rd == r_a
                && f4.rn == r_t1
                && f4.rm == r_a
                && f4.a == 6
                && f4.b == 1
                && f4.c == 10
                && f4.imm == 0
                && f5.kind == k::Ldp32
                && f5.a == SINK as u8
                && f5.rn == r_ptr
                && f5.rm == r_t1
                && (f5.imm as u32) == 0
                && f6.kind == k::AddImm64
                && f6.rd == r_ptr
                && f6.rn == r_ptr
                && f6.imm == 4
                && f7.kind == k::Extr32
                && f7.rn == r_t1
                && f7.rm == r_t1
                && f7.a == 18
                && f8.kind == k::Shifted32
                && f8.rd == r_t2
                && f8.rn == r_t2
                && f8.rm == r_t1
                && f8.a == 6
                && f8.b == 3
                && f8.c == 7
                && f8.imm == 0
                && f9.kind == k::Shifted32
                && f9.rd == r_t1
                && f9.rn == r_t2
                && f9.rm == r_t1
                && f9.a == 6
                && f9.b == 1
                && f9.c == 3
                && f9.imm == 0
                && f10.kind == k::Add32
                && f10.c == 0
                && f10.rd == r_a
                && ((f10.rn == r_a && f10.rm == r_t1) || (f10.rn == r_t1 && f10.rm == r_a))
                && f11.kind == k::Ldr32
                && f11.rm == SINK as u8
                && f11.rd == r_t1
                && f11.rn == r_ptr
                && (f11.imm as u32) == 0x20
                && f12.kind == k::Add32
                && f12.c == 0
                && f12.rd == r_t1
                && ((f12.rn == r_t1 && f12.rm == r_b) || (f12.rn == r_b && f12.rm == r_t1))
                && f13.kind == k::Add32
                && f13.c == 0
                && f13.rd == r_a
                && ((f13.rn == r_a && f13.rm == r_t1) || (f13.rn == r_t1 && f13.rm == r_a))
                && f14.kind == k::Str32
                && f14.rm == SINK as u8
                && f14.rd == r_a
                && f14.rn == r_ptr
                && (f14.imm as u32) == 0x3c
                && f15.kind == k::SubsImm32
                && f15.rd == SINK as u8
                && f15.rn == r_cnt
                && f15.imm < (1 << 20)
                && f16.kind == k::Bcond
                && f16.a == 1
                && in_page_target(idx + 16, f16.imm) == Some(idx)
            {
                let desc = u64::from(r_a)
                    | (u64::from(r_ptr) << 6)
                    | (u64::from(r_t1) << 12)
                    | (u64::from(r_cnt) << 18)
                    | (u64::from(r_t2) << 24)
                    | (u64::from(r_b) << 30)
                    | ((f15.imm & 0xfffff) << 36);
                let c_idx = pool.push(desc);
                return Some(Op { handler: op_loop_sha256_expand, packed: 0, imm: c_idx });
            }
        }
        // 5. 9-insn strcspn bitset build loop
        if f0.kind == k::Ldr8 && f0.rm == SINK as u8 && (f0.imm as u32) == 0 && idx + 9 < WORDS {
            let f1 = decode_at(1);
            let f2 = decode_at(2);
            let f3 = decode_at(3);
            let f4 = decode_at(4);
            let f5 = decode_at(5);
            let f6 = decode_at(6);
            let f7 = decode_at(7);
            let f8 = decode_at(8);
            let r_ch = f0.rd;
            let r_p = f0.rn;
            let r_word = f2.rd;
            let r_bit = f3.rd;
            let r_one = f3.rn;
            let r_tmp = f5.rd;
            let r_set = f5.rn;
            if let Some(exit_target) = (f4.kind == k::Cbz32 && f4.rn == r_ch).then(|| in_page_target(idx + 4, f4.imm)).flatten() {
                let regs = [r_ch, r_p, r_word, r_bit, r_one, r_tmp, r_set];
                let all_distinct =
                    regs.iter().all(|&r| r != SINK as u8) && (0..regs.len()).all(|i| ((i + 1)..regs.len()).all(|j| regs[i] != regs[j]));
                if all_distinct
                    && f1.kind == k::AddImm64
                    && f1.rd == r_p
                    && f1.rn == r_p
                    && f1.imm == 1
                    && f2.kind == k::Ubfm64
                    && f2.rn == r_ch
                    && f2.a == 56
                    && f2.b == 62
                    && f2.c == 0
                    && f3.kind == k::Lslv64
                    && f3.rm == r_ch
                    && f5.kind == k::Ldr64R
                    && f5.rm == r_word
                    && f5.a == 3
                    && f5.b == 3
                    && f6.kind == k::Orr64
                    && f6.c == 0
                    && f6.imm == 0
                    && f6.rd == r_bit
                    && ((f6.rn == r_bit && f6.rm == r_tmp) || (f6.rn == r_tmp && f6.rm == r_bit))
                    && f7.kind == k::Str64R
                    && f7.rd == r_bit
                    && f7.rn == r_set
                    && f7.rm == r_word
                    && f7.a == 3
                    && f7.b == 3
                    && f8.kind == k::B
                    && in_page_target(idx + 8, f8.imm) == Some(idx)
                {
                    let desc = u64::from(r_ch)
                        | (u64::from(r_p) << 6)
                        | (u64::from(r_word) << 12)
                        | (u64::from(r_bit) << 18)
                        | (u64::from(r_one) << 24)
                        | (u64::from(r_tmp) << 30)
                        | (u64::from(r_set) << 36)
                        | ((exit_target as u64) << 42);
                    let c_idx = pool.push(desc);
                    return Some(Op { handler: op_loop_strcspn_mask, packed: 0, imm: c_idx });
                }
            }
        }
        // 6. 7-insn strcspn bitset scan loop
        if f0.kind == k::AddImm64 && f0.rd == f0.rn && f0.imm == 1 && idx + 7 < WORDS {
            let f1 = decode_at(1);
            let f2 = decode_at(2);
            let f3 = decode_at(3);
            let f4 = decode_at(4);
            let f5 = decode_at(5);
            let f6 = decode_at(6);
            let r_p = f0.rd;
            let r_ch = f1.rd;
            let r_w = f2.rd;
            let r_set = f4.rn;
            if let Some(exit_target) = (f3.kind == k::Cbz32 && f3.rn == r_ch).then(|| in_page_target(idx + 3, f3.imm)).flatten()
                && r_p != r_ch
                && r_p != r_w
                && r_p != r_set
                && r_ch != r_w
                && r_ch != r_set
                && r_w != r_set
                && r_p != SINK as u8
                && r_ch != SINK as u8
                && r_w != SINK as u8
                && r_set != SINK as u8
                && f1.kind == k::Ldr8
                && f1.rm == SINK as u8
                && f1.rn == r_p
                && (f1.imm as u32) == 0
                && f2.kind == k::Ubfm64
                && f2.rn == r_ch
                && f2.a == 56
                && f2.b == 62
                && f2.c == 0
                && f4.kind == k::Ldr64R
                && f4.rd == r_w
                && f4.rm == r_w
                && f4.a == 3
                && f4.b == 3
                && f5.kind == k::Lsrv64
                && f5.rd == r_ch
                && f5.rn == r_w
                && f5.rm == r_ch
                && f6.kind == k::Tbz
                && f6.rn == r_ch
                && f6.a == 0
                && in_page_target(idx + 6, f6.imm) == Some(idx)
            {
                return Some(Op { handler: op_loop_strcspn_scan, packed: pack(r_p, r_ch, r_w, r_set, 0, 0), imm: exit_target as u32 });
            }
            // 7. 6-insn BusyBox strcmp_eq loop (`ADD i, i, #1; CBZ a, exit; LDRB b, [s1, i]; LDRB a, [s2, i]; CMP a, b; B.EQ -5`)
            if let Some(exit_z) = (f1.kind == k::Cbz32).then(|| in_page_target(idx + 1, f1.imm)).flatten() {
                let r_i = f0.rd;
                let r_a = f1.rn;
                let r_b = f2.rd;
                let r_s1 = f2.rn;
                let r_s2 = f3.rn;
                if f2.kind == k::Ldr8R
                    && f2.rm == r_i
                    && f2.a == 3
                    && f2.b == 0
                    && f3.kind == k::Ldr8R
                    && f3.rd == r_a
                    && f3.rm == r_i
                    && f3.a == 3
                    && f3.b == 0
                    && f4.kind == k::Subs32
                    && f4.c == 0
                    && f4.rd == SINK as u8
                    && f4.rn == r_a
                    && f4.rm == r_b
                    && f5.kind == k::Bcond
                    && f5.a == 0
                    && in_page_target(idx + 5, f5.imm) == Some(idx)
                    && r_a != r_b
                    && r_a != r_i
                    && r_a != r_s1
                    && r_a != r_s2
                    && r_b != r_i
                    && r_b != r_s1
                    && r_b != r_s2
                    && r_i != r_s1
                    && r_i != r_s2
                    && r_a != SINK as u8
                    && r_b != SINK as u8
                    && r_i != SINK as u8
                {
                    return Some(Op { handler: op_loop_strcmp_eq, packed: pack(r_a, r_b, r_s1, r_s2, r_i, 0), imm: exit_z as u32 });
                }
            }
        }
        // 8. 6-insn musl strcmp_idx loop (`LDRB a, [s1, i]; LDRB b, [s2, i]; ADD i, i, #1; CMP a, b; B.NE exit; CBNZ a, -5`)
        if f0.kind == k::Ldr8R && f0.a == 3 && f0.b == 0 && idx + 6 < WORDS {
            let f1 = decode_at(1);
            let f2 = decode_at(2);
            let f3 = decode_at(3);
            let f4 = decode_at(4);
            let f5 = decode_at(5);
            let r_a = f0.rd;
            let r_s1 = f0.rn;
            let r_i = f0.rm;
            let r_b = f1.rd;
            let r_s2 = f1.rn;
            if let Some(exit_ne) = (f4.kind == k::Bcond && f4.a == 1).then(|| in_page_target(idx + 4, f4.imm)).flatten()
                && f1.kind == k::Ldr8R
                && f1.rm == r_i
                && f1.a == 3
                && f1.b == 0
                && f2.kind == k::AddImm64
                && f2.rd == r_i
                && f2.rn == r_i
                && f2.imm == 1
                && f3.kind == k::Subs32
                && f3.c == 0
                && f3.rd == SINK as u8
                && f3.rn == r_a
                && f3.rm == r_b
                && f5.kind == k::Cbnz32
                && (f5.rn == r_a || f5.rn == r_b)
                && in_page_target(idx + 5, f5.imm) == Some(idx)
                && r_a != r_b
                && r_a != r_i
                && r_a != r_s1
                && r_a != r_s2
                && r_b != r_i
                && r_b != r_s1
                && r_b != r_s2
                && r_i != r_s1
                && r_i != r_s2
                && r_a != SINK as u8
                && r_b != SINK as u8
                && r_i != SINK as u8
            {
                return Some(Op { handler: op_loop_strcmp_idx, packed: pack(r_a, r_b, r_s1, r_s2, r_i, 0), imm: exit_ne as u32 });
            }
        }
        // 9. 5-insn djb2 / gnu_hash string hash loop
        if f0.kind == k::Add32 && f0.c == 0 && idx + 5 < WORDS {
            let f1 = decode_at(1);
            let f2 = decode_at(2);
            let f3 = decode_at(3);
            let f4 = decode_at(4);
            let r_t = f0.rd;
            let r_ch = f1.rd;
            let r_p = f1.rn;
            let r_h = f2.rd;
            if f1.kind == k::Ldr8
                && f1.rm == SINK as u8
                && (f1.imm as u32) == 0
                && ((f0.rn == r_ch && f0.rm == r_h) || (f0.rn == r_h && f0.rm == r_ch))
                && f2.kind == k::Add32
                && f2.rn == r_t
                && f2.rm == r_t
                && f2.c > 0
                && f2.c < 32
                && f3.kind == k::AddImm64
                && f3.rd == r_p
                && f3.rn == r_p
                && f3.imm == 1
                && f4.kind == k::Cbnz32
                && f4.rn == r_ch
                && in_page_target(idx + 4, f4.imm) == Some(idx)
                && r_t != r_ch
                && r_t != r_h
                && r_t != r_p
                && r_ch != r_h
                && r_ch != r_p
                && r_h != r_p
                && r_t != SINK as u8
                && r_ch != SINK as u8
                && r_h != SINK as u8
                && r_p != SINK as u8
            {
                return Some(Op { handler: op_loop_strhash, packed: pack(r_t, r_ch, r_h, r_p, f2.c, 0), imm: 0 });
            }
        }
        // 10. 14-insn buffered literal-copy loop (gzip output buffer)
        if f0.kind == k::Subs64 && f0.c == 0 && f0.rd == SINK as u8 && idx + 14 < WORDS {
            let f1 = decode_at(1);
            if f1.kind == k::Bcond
                && f1.a == 1
                && let Some(body_idx) = in_page_target(idx + 1, f1.imm)
                && body_idx > idx + 1
                && body_idx + 12 < WORDS
            {
                let bo = body_idx - idx;
                let b0 = decode_at(bo);
                let b1 = decode_at(bo + 1);
                let b2 = decode_at(bo + 2);
                let b3 = decode_at(bo + 3);
                let b4 = decode_at(bo + 4);
                let b5 = decode_at(bo + 5);
                let b6 = decode_at(bo + 6);
                let b7 = decode_at(bo + 7);
                let b8 = decode_at(bo + 8);
                let b10 = decode_at(bo + 10);
                let b11 = decode_at(bo + 11);
                let r_end = f0.rn;
                let r_i = f0.rm;
                let r_idx = b0.rd;
                let r_st = b0.rn;
                let r_dst = b1.rd;
                let r_inc = b2.rd;
                let r_src = b4.rn;
                let r_chk = b6.rd;
                let off_idx = b0.imm as u32 as i32;
                let off_dst = b1.imm as u32 as i32;
                let regs = [r_end, r_i, r_st, r_src, r_idx, r_dst, r_inc, r_chk];
                let all_distinct =
                    regs.iter().all(|&r| r != SINK as u8) && (0..regs.len()).all(|i| ((i + 1)..regs.len()).all(|j| regs[i] != regs[j]));
                if all_distinct
                    && (-2048..2048).contains(&off_idx)
                    && (-2048..2048).contains(&off_dst)
                    && b0.kind == k::Ldr32
                    && b0.rm == SINK as u8
                    && b1.kind == k::Ldr64
                    && b1.rm == SINK as u8
                    && b1.rn == r_st
                    && b2.kind == k::AddImm32
                    && b2.rn == r_idx
                    && b2.imm == 1
                    && b3.kind == k::Str32
                    && b3.rm == SINK as u8
                    && b3.rd == r_inc
                    && b3.rn == r_st
                    && (b3.imm as u32 as i32) == off_idx
                    && b4.kind == k::Ldr8R
                    && b4.rd == r_inc
                    && b4.rm == r_i
                    && b4.a == 3
                    && b4.b == 0
                    && b5.kind == k::Str8R
                    && b5.rd == r_inc
                    && b5.rn == r_dst
                    && b5.rm == r_idx
                    && b5.a == 2
                    && b5.b == 0
                    && b6.kind == k::Ldr32
                    && b6.rm == SINK as u8
                    && b6.rn == r_st
                    && (b6.imm as u32 as i32) == off_idx
                    && b7.kind == k::SubsImm32
                    && b7.rd == SINK as u8
                    && b7.rn == r_chk
                    && b7.imm >= 2
                    && b7.imm <= 0xffff
                    && b8.kind == k::Bcond
                    && b8.a == 1
                    && in_page_target(body_idx + 8, b8.imm) == Some(body_idx + 10)
                    && b10.kind == k::AddImm64
                    && b10.rd == r_i
                    && b10.rn == r_i
                    && b10.imm == 1
                    && b11.kind == k::B
                    && in_page_target(body_idx + 11, b11.imm) == Some(idx)
                {
                    let desc = u64::from(r_dst)
                        | (u64::from(r_inc) << 6)
                        | (u64::from(r_chk) << 12)
                        | (((off_idx as u64) & 0xfff) << 18)
                        | (((off_dst as u64) & 0xfff) << 30)
                        | ((b7.imm & 0xffff) << 42);
                    let c_idx = pool.push(desc);
                    return Some(Op { handler: op_loop_gzip_lit, packed: pack(r_end, r_i, r_st, r_src, r_idx, 0), imm: c_idx });
                }
            }
        }
        None
    }

    fn try_fuse4(_pool: &mut ConstPool<'_>, f: &[Fields], s: &[Op], _idx: usize, _base: u64) -> Option<Op> {
        let [a, b, c, d] = [f[0], f[1], f[2], f[3]];
        // 1. AArch64 ELF PLT stub: ADRP x16, page; LDR x17, [x16, #off]; ADD x16, x16, #off; BR x17
        if a.kind == k::Adrp
            && b.kind == k::Ldr64
            && b.rm == SINK as u8
            && b.rn == a.rd
            && b.rd != a.rd
            && a.rd != SINK as u8
            && c.kind == k::AddImm64
            && c.rd == a.rd
            && c.rn == a.rd
            && d.kind == k::Br
            && d.rn == b.rd
        {
            let load_rel = a.imm.wrapping_add(b.imm as u32 as i32 as i64 as u64) as i64;
            let add_rel = a.imm.wrapping_add(c.imm as u32 as i32 as i64 as u64) as i64;
            if load_rel == add_rel && (i32::MIN as i64..=i32::MAX as i64).contains(&load_rel) {
                return Some(Op { handler: op_plt_stub, packed: pack(a.rd, b.rd, 0, 0, 0, 0), imm: load_rel as i32 as u32 });
            }
        }
        // 2. 4x MOV32 (SHA-256 working-variable shift)
        if a.kind == k::Mov32 && b.kind == k::Mov32 && c.kind == k::Mov32 && d.kind == k::Mov32 {
            return Some(Op { handler: op_mov32_x4, ..s[0] });
        }
        // 3. Function epilogue: LDP64 + LDP64 + LDP64(wb) + BR
        if a.kind == k::Ldp64
            && a.a == SINK as u8
            && b.kind == k::Ldp64
            && b.a == SINK as u8
            && c.kind == k::Ldp64
            && c.a != SINK as u8
            && d.kind == k::Br
        {
            return Some(Op { handler: op_ldp64_x3_wb_br, ..s[0] });
        }
        None
    }

    fn try_fuse3(_pool: &mut ConstPool<'_>, f: &[Fields], s: &[Op], idx: usize, _base: u64) -> Option<Op> {
        let [a, b, c] = [f[0], f[1], f[2]];
        // 1. SHA-256 Sigma0/Sigma1 & sigma0/sigma1: ROR32 + EOR_ROR32 + EOR_{ROR,LSR}32
        if a.kind == k::Extr32
            && a.rn == a.rm
            && b.kind == k::Shifted32
            && b.a == 6
            && b.b == 3
            && b.imm == 0
            && c.kind == k::Shifted32
            && c.a == 6
            && c.imm == 0
        {
            if c.b == 3 {
                return Some(Op { handler: op_ror_eor_ror_eor_ror32, ..s[0] });
            }
            if c.b == 1 {
                return Some(Op { handler: op_ror_eor_ror_eor_lsr32, ..s[0] });
            }
        }
        // 2. ADD32 + AND32 + EOR32 (SHA-256 Ch/Maj)
        if a.kind == k::Add32 && a.c == 0 && b.kind == k::And32 && b.c == 0 && b.imm == 0 && c.kind == k::Eor32 && c.c == 0 && c.imm == 0 {
            return Some(Op { handler: op_add32_and32_eor32, ..s[0] });
        }
        // 3. 3x ADD32
        if a.kind == k::Add32 && a.c == 0 && b.kind == k::Add32 && b.c == 0 && c.kind == k::Add32 && c.c == 0 {
            return Some(Op { handler: op_add32_x3, ..s[0] });
        }
        // 4. 3x MOV32 / MOV64 / MOV_IMM32 / UBFM64
        if a.kind == k::Mov32 && b.kind == k::Mov32 && c.kind == k::Mov32 {
            return Some(Op { handler: op_mov32_x3, ..s[0] });
        }
        if a.kind == k::Mov64 && b.kind == k::Mov64 && c.kind == k::Mov64 {
            return Some(Op { handler: op_mov64_x3, ..s[0] });
        }
        if a.kind == k::Mov64 && b.kind == k::Mov64 && c.kind == k::Bl {
            return Some(Op { handler: op_mov64_mov64_bl, ..s[0] });
        }
        if a.kind == k::Adrp && b.kind == k::AddImm64 && c.kind == k::Bl {
            return Some(Op { handler: op_adrp_add_bl, ..s[0] });
        }
        if a.kind == k::MovImm
            && a.imm <= u64::from(u32::MAX)
            && b.kind == k::MovImm
            && b.imm <= u64::from(u32::MAX)
            && c.kind == k::MovImm
            && c.imm <= u64::from(u32::MAX)
        {
            return Some(Op { handler: op_mov_imm32_x3, ..s[0] });
        }
        if a.kind == k::Ubfm64 && b.kind == k::Ubfm64 && c.kind == k::Ubfm64 {
            return Some(Op { handler: op_ubfm64_x3, ..s[0] });
        }
        // 5. Function epilogues & prologues: LDP64 x3, LDP64 + LDP64 + BR, STP64(wb) + MOV64 + STP64
        if a.kind == k::Ldp64 && a.a == SINK as u8 && b.kind == k::Ldp64 && b.a == SINK as u8 && c.kind == k::Ldp64 && c.a == SINK as u8 {
            return Some(Op { handler: op_ldp64_x3, ..s[0] });
        }
        if a.kind == k::Ldp64 && a.a == SINK as u8 && b.kind == k::Ldp64 && c.kind == k::Br {
            let handler = if b.a != SINK as u8 { op_ldp64_ldp64_wb_br } else { op_ldp64_ldp64_br };
            return Some(Op { handler, ..s[0] });
        }
        if a.kind == k::Stp64 && a.a != SINK as u8 && b.kind == k::Mov64 && c.kind == k::Stp64 && c.a == SINK as u8 {
            return Some(Op { handler: op_stp64_wb_mov64_stp64, ..s[0] });
        }
        // 6. 3-op compare + in-page B.cond patterns
        if c.kind == k::Bcond && in_page_target(idx + 2, c.imm).is_some() {
            if a.kind == k::SubsImm32 && b.kind == k::Ccmp32 {
                return Some(Op { handler: op_subs_imm32_ccmp32_bcond, ..s[0] });
            }
            if a.kind == k::AddImm32 && b.kind == k::SubsImm32 {
                return Some(Op { handler: op_add_imm32_cmp_imm32_bcond, ..s[0] });
            }
            if a.kind == k::AddImm64 && b.kind == k::SubsImm64 {
                return Some(Op { handler: op_add_imm64_cmp_imm64_bcond, ..s[0] });
            }
            if a.kind == k::Ldr8 && a.rm == SINK as u8 && b.kind == k::SubsImm32 {
                return Some(Op { handler: op_ldr8_cmp_imm32_bcond, ..s[0] });
            }
            if a.kind == k::Ldr32 && a.rm == SINK as u8 && b.kind == k::SubsImm32 {
                return Some(Op { handler: op_ldr32_cmp_imm32_bcond, ..s[0] });
            }
            if a.kind == k::Mov64 && b.kind == k::Subs64 && b.c == 0 {
                return Some(Op { handler: op_mov64_subs64_bcond, ..s[0] });
            }
            if a.kind == k::Ldp64 && a.a == SINK as u8 && b.kind == k::Subs64 && b.c == 0 {
                return Some(Op { handler: op_ldp64_subs64_bcond, ..s[0] });
            }
            if a.kind == k::Mov32 && b.kind == k::SubsImm64 {
                return Some(Op { handler: op_mov32_subs_imm64_bcond, ..s[0] });
            }
        }
        // 7. Read-modify-write counters & SHA-256 tail
        if a.kind == k::Ldr16 && a.rm == SINK as u8 && b.kind == k::AddImm32 && c.kind == k::Str16 && c.rm == SINK as u8 {
            return Some(Op { handler: op_ldr16_add_imm32_str16, ..s[0] });
        }
        if a.kind == k::Ldr32 && a.rm == SINK as u8 && b.kind == k::AddImm32 && c.kind == k::Str32 && c.rm == SINK as u8 {
            return Some(Op { handler: op_ldr32_add_imm32_str32, ..s[0] });
        }
        if a.kind == k::Mov32 && b.kind == k::Mov32 && c.kind == k::B && in_page_target(idx + 2, c.imm).is_some() {
            return Some(Op { handler: op_mov32_x2_b_local, ..s[0] });
        }
        None
    }

    fn try_fuse2(_pool: &mut ConstPool<'_>, a: &Fields, b: &Fields, sa: &Op, _sb: &Op, idx: usize, _base: u64) -> Option<Op> {
        if a.kind == k::Vector && b.kind == k::Vector {
            return vector::fuse(a.imm as u32, b.imm as u32, sa);
        }
        // 1. CMP / SUBS / ADDS / TST + B.cond (in-page)
        if b.kind == k::Bcond
            && let Some(target) = in_page_target(idx + 1, b.imm)
        {
            let cond = b.a;
            match a.kind {
                k::SubsImm32 => {
                    if a.rd == SINK as u8 {
                        let handler: Option<Handler> = match cond {
                            0 => Some(op_cmp_imm32_beq),
                            1 => Some(op_cmp_imm32_bne),
                            2 => Some(op_cmp_imm32_bhs),
                            3 => Some(op_cmp_imm32_blo),
                            8 => Some(op_cmp_imm32_bhi),
                            9 => Some(op_cmp_imm32_bls),
                            10 => Some(op_cmp_imm32_bge),
                            11 => Some(op_cmp_imm32_blt),
                            12 => Some(op_cmp_imm32_bgt),
                            13 => Some(op_cmp_imm32_ble),
                            _ => None,
                        };
                        if let Some(handler) = handler {
                            return Some(Op { handler, packed: pack_cmp_br(a.rn, 0, target, cond), imm: a.imm as u32 });
                        }
                    }
                    return Some(Op { handler: op_subs_imm32_bcond, packed: pack_cmp_br(a.rn, a.rd, target, cond), imm: a.imm as u32 });
                }
                k::SubsImm64 => {
                    if a.rd == SINK as u8 {
                        let handler: Option<Handler> = match cond {
                            0 => Some(op_cmp_imm64_beq),
                            1 => Some(op_cmp_imm64_bne),
                            2 => Some(op_cmp_imm64_bhs),
                            3 => Some(op_cmp_imm64_blo),
                            8 => Some(op_cmp_imm64_bhi),
                            9 => Some(op_cmp_imm64_bls),
                            10 => Some(op_cmp_imm64_bge),
                            11 => Some(op_cmp_imm64_blt),
                            _ => None,
                        };
                        if let Some(handler) = handler {
                            return Some(Op { handler, packed: pack_cmp_br(a.rn, 0, target, cond), imm: a.imm as u32 });
                        }
                    }
                    return Some(Op { handler: op_subs_imm64_bcond, packed: pack_cmp_br(a.rn, a.rd, target, cond), imm: a.imm as u32 });
                }
                k::Subs32 if a.c == 0 => {
                    if a.rd == SINK as u8 {
                        let handler: Option<Handler> = match cond {
                            0 => Some(op_cmp_reg32_beq),
                            1 => Some(op_cmp_reg32_bne),
                            2 => Some(op_cmp_reg32_bhs),
                            3 => Some(op_cmp_reg32_blo),
                            10 => Some(op_cmp_reg32_bge),
                            11 => Some(op_cmp_reg32_blt),
                            12 => Some(op_cmp_reg32_bgt),
                            13 => Some(op_cmp_reg32_ble),
                            _ => None,
                        };
                        if let Some(handler) = handler {
                            return Some(Op { handler, packed: pack_cmp_br(a.rn, a.rm, target, cond), imm: 0 });
                        }
                    }
                    return Some(Op { handler: op_subs_reg32_bcond, ..*sa });
                }
                k::Subs64 if a.c == 0 => {
                    if a.rd == SINK as u8 {
                        let handler: Option<Handler> = match cond {
                            0 => Some(op_cmp_reg64_beq),
                            1 => Some(op_cmp_reg64_bne),
                            2 => Some(op_cmp_reg64_bhs),
                            3 => Some(op_cmp_reg64_blo),
                            8 => Some(op_cmp_reg64_bhi),
                            9 => Some(op_cmp_reg64_bls),
                            10 => Some(op_cmp_reg64_bge),
                            11 => Some(op_cmp_reg64_blt),
                            _ => None,
                        };
                        if let Some(handler) = handler {
                            return Some(Op { handler, packed: pack_cmp_br(a.rn, a.rm, target, cond), imm: 0 });
                        }
                    }
                    return Some(Op { handler: op_subs_reg64_bcond, ..*sa });
                }
                k::Ccmp32 => {
                    return Some(Op { handler: op_ccmp32_bcond, ..*sa });
                }
                k::AddsImm32 => {
                    return Some(Op { handler: op_adds_imm32_bcond, packed: pack_cmp_br(a.rn, a.rd, target, cond), imm: a.imm as u32 });
                }
                k::AddsImm64 => {
                    return Some(Op { handler: op_adds_imm64_bcond, packed: pack_cmp_br(a.rn, a.rd, target, cond), imm: a.imm as u32 });
                }
                k::AndsImm32 if a.rd == SINK as u8 && matches!(cond, 0 | 1) => {
                    let handler = if cond == 0 { op_tst_imm32_beq } else { op_tst_imm32_bne };
                    return Some(Op { handler, packed: pack_cmp_br(a.rn, 0, target, cond), imm: a.imm as u32 });
                }
                _ => {}
            }
        }
        // 2. ADRP + ADD_IMM64 (same rd) -> direct `base + rel_i32` (zero const-table lookup!)
        if a.kind == k::Adrp && b.kind == k::AddImm64 && a.rd == b.rn && a.rd == b.rd && a.rd != SINK as u8 {
            let rel = a.imm.wrapping_add(b.imm as u32 as i32 as i64 as u64) as i64;
            if (i32::MIN as i64..=i32::MAX as i64).contains(&rel) {
                return Some(Op { handler: op_adrp_add, packed: pack(b.rd, 0, 0, 0, 0, 0), imm: rel as i32 as u32 });
            }
        }
        // 3. ADRP + LDR64 (non-writeback, rn == rd_adrp, offset in page 0..4096)
        if a.kind == k::Adrp && b.kind == k::Ldr64 && b.rm == SINK as u8 && a.rd == b.rn && a.rd != SINK as u8 {
            let off = b.imm as u32 as i32 as i64 as u64;
            if off < 4096 {
                let rel = a.imm.wrapping_add(off) as i64;
                if (i32::MIN as i64..=i32::MAX as i64).contains(&rel) {
                    let save_adrp = if b.rd == a.rd { SINK as u8 } else { a.rd };
                    return Some(Op { handler: op_adrp_ldr64, packed: pack(b.rd, save_adrp, 0, 0, 0, 0), imm: rel as i32 as u32 });
                }
            }
        }
        // 4. LDR{8,32,64} (non-wb) + CBZ/CBNZ (in-page, same register!)
        if matches!(b.kind, k::Cbz32 | k::Cbnz32 | k::Cbz64 | k::Cbnz64)
            && let Some(target) = in_page_target(idx + 1, b.imm)
            && a.rm == SINK as u8
            && a.rd != SINK as u8
            && a.rd == b.rn
        {
            let off = a.imm as u32;
            let nz = matches!(b.kind, k::Cbnz32 | k::Cbnz64);
            let handler: Option<Handler> = match (a.kind, b.kind) {
                (k::Ldr8, _) => Some(if nz { op_ldr8_cbnz } else { op_ldr8_cbz }),
                (k::Ldr32, _) => Some(if nz { op_ldr32_cbnz } else { op_ldr32_cbz }),
                (k::Ldr64, k::Cbz64 | k::Cbnz64) => Some(if nz { op_ldr64_cbnz } else { op_ldr64_cbz }),
                _ => None,
            };
            if let Some(handler) = handler {
                return Some(Op { handler, packed: pack_cmp_br(a.rn, a.rd, target, 0), imm: off });
            }
        }
        // 5. LDP64 + BR (function epilogue!)
        if a.kind == k::Ldp64 && b.kind == k::Br {
            let addr_off = a.imm as u32 as i32 as i64 as u64;
            let wb_off = (a.imm >> 32) as u32 as i32 as i64 as u64;
            return Some(Op { handler: op_ldp64_br, packed: pack(a.rd, a.rn, a.rm, a.a, b.rn, 0), imm: pack_wb(addr_off, wb_off) });
        }
        // 6. Leaf-function epilogues: `<op> + BR`
        if b.kind == k::Br {
            if a.kind == k::AddImm64 && a.rd != b.rn {
                return Some(Op { handler: op_add_imm64_br, packed: pack(a.rd, a.rn, b.rn, 0, 0, 0), imm: a.imm as u32 });
            }
            if a.kind == k::Str8 && a.rm == SINK as u8 {
                return Some(Op { handler: op_str8_br, ..*sa });
            }
            if a.kind == k::Ldr8 && a.rm == SINK as u8 {
                return Some(Op { handler: op_ldr8_br, ..*sa });
            }
            if a.kind == k::Ldr32 && a.rm == SINK as u8 {
                return Some(Op { handler: op_ldr32_br, ..*sa });
            }
            if a.kind == k::Ldr64 && a.rm == SINK as u8 {
                return Some(Op { handler: op_ldr64_br, ..*sa });
            }
            if a.kind == k::Mov64 {
                return Some(Op { handler: op_mov64_br, ..*sa });
            }
            if a.kind == k::Mov32 {
                return Some(Op { handler: op_mov32_br, ..*sa });
            }
            if a.kind == k::MovImm && a.imm <= u64::from(u32::MAX) {
                return Some(Op { handler: op_mov_imm32_br, ..*sa });
            }
        }
        // 7. MOV32 + MOV32 & MOV64 + MOV64
        if a.kind == k::Mov32 && b.kind == k::Mov32 {
            return Some(Op { handler: op_mov32_mov32, packed: pack(a.rd, a.rm, b.rd, b.rm, 0, 0), imm: 0 });
        }
        if a.kind == k::Mov64 && b.kind == k::Mov64 {
            return Some(Op { handler: op_mov64_mov64, packed: pack(a.rd, a.rm, b.rd, b.rm, 0, 0), imm: 0 });
        }
        // 8. LDR64 + ADD_IMM64 & ADD_IMM64 + STR64 (small offsets)
        if a.kind == k::Ldr64 && b.kind == k::AddImm64 && a.rm == SINK as u8 {
            let off1 = a.imm as u32 as i32 as i64 as u64;
            let off2 = b.imm as u32 as i32 as i64 as u64;
            if fits_i16(off1) && fits_i16(off2) {
                return Some(Op { handler: op_ldr64_add_imm64, packed: pack(a.rd, a.rn, b.rd, b.rn, 0, 0), imm: pack_wb(off1, off2) });
            }
        }
        if a.kind == k::AddImm64 && b.kind == k::Str64 && b.rm == SINK as u8 {
            let off1 = a.imm as u32 as i32 as i64 as u64;
            let off2 = b.imm as u32 as i32 as i64 as u64;
            if fits_i16(off1) && fits_i16(off2) {
                return Some(Op { handler: op_add_imm64_str64, packed: pack(a.rd, a.rn, b.rd, b.rn, 0, 0), imm: pack_wb(off1, off2) });
            }
        }
        if a.kind == k::Ldr32 && b.kind == k::AddImm32 && a.rm == SINK as u8 {
            let off1 = a.imm as u32 as i32 as i64 as u64;
            let off2 = b.imm as u32 as i32 as i64 as u64;
            if fits_i16(off1) && fits_i16(off2) {
                return Some(Op { handler: op_ldr32_add_imm32, packed: pack(a.rd, a.rn, b.rd, b.rn, 0, 0), imm: pack_wb(off1, off2) });
            }
        }
        if a.kind == k::AddImm32 && b.kind == k::Str32 && b.rm == SINK as u8 {
            let off1 = a.imm as u32 as i32 as i64 as u64;
            let off2 = b.imm as u32 as i32 as i64 as u64;
            if fits_i16(off1) && fits_i16(off2) {
                return Some(Op { handler: op_add_imm32_str32, packed: pack(a.rd, a.rn, b.rd, b.rn, 0, 0), imm: pack_wb(off1, off2) });
            }
        }
        // 9. LDP64 + LDP64 (non-wb, same base, first doesn't clobber base)
        if a.kind == k::Ldp64
            && b.kind == k::Ldp64
            && a.a == SINK as u8
            && b.a == SINK as u8
            && a.rn == b.rn
            && a.rd != a.rn
            && a.rm != a.rn
        {
            let off1 = a.imm as u32 as i32 as i64 as u64;
            let off2 = b.imm as u32 as i32 as i64 as u64;
            if fits_i16(off1) && fits_i16(off2) {
                return Some(Op { handler: op_ldp64_ldp64, packed: pack(a.rd, a.rm, b.rd, b.rm, a.rn, 0), imm: pack_wb(off1, off2) });
            }
        }
        // 10. ADD32 + ADD32 chain (SHA-256)
        if a.kind == k::Add32 && b.kind == k::Add32 && a.c == 0 && b.c == 0 && a.rd != SINK as u8 {
            if b.rn == a.rd && b.rm != a.rd {
                return Some(Op { handler: op_add32_add32_chain, packed: pack(a.rd, a.rn, a.rm, b.rd, b.rm, 0), imm: 0 });
            }
            if b.rm == a.rd && b.rn != a.rd {
                return Some(Op { handler: op_add32_add32_chain, packed: pack(a.rd, a.rn, a.rm, b.rd, b.rn, 0), imm: 0 });
            }
        }
        // 11. MOV64 + BL (arg setup + call)
        if a.kind == k::Mov64 && b.kind == k::Bl && a.rd != 30 {
            return Some(Op { handler: op_mov64_bl, packed: pack(a.rd, a.rm, 0, 0, 0, 0), imm: b.imm as u32 });
        }
        // 12. CMP_IMM32 + CSEL32 (plain CSEL without invert/inc — hot in gzip!)
        if a.kind == k::SubsImm32 && a.rd == SINK as u8 && b.kind == k::Csel32 && b.imm == 0 && b.b == 0 {
            let (raw_imm, shift) = if a.imm <= 0xfff { (a.imm as u32, 0u8) } else { ((a.imm >> 12) as u32, 1u8) };
            return Some(Op {
                handler: op_cmp_imm32_csel32,
                packed: pack(b.rd, a.rn, b.rn, b.rm, 0, shift),
                imm: raw_imm | (u32::from(b.a) << 16),
            });
        }
        // 13. Adjacent-slot 2-op superinstructions (zero packing limits, full operand fidelity)
        if a.kind == k::Ldr64 && a.rm == SINK as u8 && b.kind == k::Ldr64 && b.rm == SINK as u8 {
            return Some(Op { handler: op_ldr64_ldr64, ..*sa });
        }
        if a.kind == k::Ldr32 && a.rm == SINK as u8 && b.kind == k::Ldr32 && b.rm == SINK as u8 {
            return Some(Op { handler: op_ldr32_ldr32, ..*sa });
        }
        if a.kind == k::Ldr8R && b.kind == k::Ldr8R {
            return Some(Op { handler: op_ldr8r_ldr8r, ..*sa });
        }
        if a.kind == k::Ldr64 && a.rm == SINK as u8 && b.kind == k::Str64 && b.rm == SINK as u8 {
            return Some(Op { handler: op_ldr64_str64, ..*sa });
        }
        if a.kind == k::Str64 && a.rm == SINK as u8 && b.kind == k::Str64 && b.rm == SINK as u8 {
            return Some(Op { handler: op_str64_str64, ..*sa });
        }
        if a.kind == k::Str32 && a.rm == SINK as u8 && b.kind == k::Str32 && b.rm == SINK as u8 {
            return Some(Op { handler: op_str32_str32, ..*sa });
        }
        if a.kind == k::Stp64 && b.kind == k::Stp64 && b.a == SINK as u8 {
            let handler = if a.a != SINK as u8 { op_stp64_wb_stp64 } else { op_stp64_stp64 };
            return Some(Op { handler, ..*sa });
        }
        if a.kind == k::Stp64 && b.kind == k::Mov64 {
            let handler = if a.a != SINK as u8 { op_stp64_wb_mov64 } else { op_stp64_mov64 };
            return Some(Op { handler, ..*sa });
        }
        if a.kind == k::Ldr8 && a.rm == SINK as u8 && b.kind == k::AddImm64 {
            return Some(Op { handler: op_ldr8_add_imm64, ..*sa });
        }
        if a.kind == k::Ldr8 && a.rm != SINK as u8 && matches!(b.kind, k::Cbnz32 | k::Cbz32) && in_page_target(idx + 1, b.imm).is_some() {
            let handler = if b.kind == k::Cbnz32 { op_ldr8_wb_cbnz } else { op_ldr8_wb_cbz };
            return Some(Op { handler, ..*sa });
        }
        if a.kind == k::And32 && a.c == 0 && a.imm == 0 && b.kind == k::Eor32 && b.c == 0 && b.imm == 0 {
            return Some(Op { handler: op_and32_eor32, ..*sa });
        }
        if a.kind == k::Extr32 && a.rn == a.rm && b.kind == k::Shifted32 && b.a == 6 && b.b == 3 && b.imm == 0 {
            return Some(Op { handler: op_ror_imm32_eor_ror32, ..*sa });
        }
        if a.kind == k::MovImm && a.imm <= u64::from(u32::MAX) {
            if b.kind == k::MovImm && b.imm <= u64::from(u32::MAX) {
                return Some(Op { handler: op_mov_imm32_x2, ..*sa });
            }
            if b.kind == k::Str32 && b.rm == SINK as u8 {
                return Some(Op { handler: op_mov_imm32_str32, ..*sa });
            }
            if b.kind == k::Str64 && b.rm == SINK as u8 {
                return Some(Op { handler: op_mov_imm32_str64, ..*sa });
            }
        }
        if a.kind == k::Ubfm64 && b.kind == k::Ubfm64 {
            return Some(Op { handler: op_ubfm64_x2, ..*sa });
        }
        if a.kind == k::FmovVecToGp && b.kind == k::FmovVecToGp {
            return Some(Op { handler: op_fmov_vec_to_gp_x2, ..*sa });
        }
        // 14. SHA-256 & gzip general ALU/memory pairs
        if a.kind == k::And32 && a.c == 0 && a.imm == 0 && b.kind == k::Shifted32 && b.a == 6 && b.b == 3 && b.imm == 0 {
            return Some(Op { handler: op_and32_eor_ror32, ..*sa });
        }
        if a.kind == k::Shifted32 && a.a == 6 && a.b == 3 && a.imm == 0 && b.kind == k::And32 && b.c == 0 && b.imm == 0 {
            return Some(Op { handler: op_eor_ror32_and32, ..*sa });
        }
        if a.kind == k::Eor32 && a.c == 0 && a.imm == 0 && b.kind == k::Shifted32 && b.a == 6 && b.b == 3 && b.imm == 0 {
            return Some(Op { handler: op_eor32_eor_ror32, ..*sa });
        }
        if a.kind == k::And32 && a.imm != 0 && b.kind == k::Eor32 && b.c == 0 && b.imm == 0 {
            return Some(Op { handler: op_bic32_eor32, ..*sa });
        }
        if a.kind == k::Add32 && a.c == 0 && b.kind == k::And32 && b.c == 0 && b.imm == 0 {
            return Some(Op { handler: op_add32_and32, ..*sa });
        }
        if a.kind == k::Add32 && a.c == 0 && b.kind == k::Eor32 && b.c == 0 && b.imm == 0 {
            return Some(Op { handler: op_add32_eor32, ..*sa });
        }
        if a.kind == k::Add32 && a.c == 0 && b.kind == k::Extr32 && b.rn == b.rm {
            return Some(Op { handler: op_add32_ror_imm32, ..*sa });
        }
        if a.kind == k::Add32 && a.c == 0 && b.kind == k::Add32 && b.c == 0 {
            return Some(Op { handler: op_add32_add32, ..*sa });
        }
        if a.kind == k::Mov32 && b.kind == k::Add32 && b.c == 0 {
            return Some(Op { handler: op_mov32_add32, ..*sa });
        }
        if a.kind == k::Ubfm64 && b.kind == k::Add32 && b.c == 0 {
            return Some(Op { handler: op_ubfm64_add32, ..*sa });
        }
        if a.kind == k::Ldr32R && b.kind == k::AddImm64 {
            return Some(Op { handler: op_ldr32r_add_imm64, ..*sa });
        }
        if a.kind == k::AddImm64 && b.kind == k::Ldr8 && b.rm == SINK as u8 {
            return Some(Op { handler: op_add_imm64_ldr8, ..*sa });
        }
        None
    }
}

// ================================================================================================
// Top-level `Cpu::run`
// ================================================================================================

impl Cpu {
    /// Interpret up to `budget` instructions starting at `self.pc`, stopping early at SVC #0
    /// (true) or an error. Returns how many were counted, the stopping one included, exactly as
    /// that many `step` calls would count them.
    #[inline(never)]
    pub fn run(&mut self, memory: &mut Memory, budget: u64) -> (u64, Result<bool, Error>) {
        if budget == 0 {
            return (0, Ok(false));
        }
        // Detach `CodeTable` so `self` and `table` can be passed independently into tail-call handlers.
        let mut table = self.code.table.take().unwrap_or_else(|| Box::new(CodeTable::default()));
        let mut left = budget;
        let result = loop {
            if left == 0 {
                break (budget, Ok(false));
            }
            let pc = self.pc;
            if pc & 3 != 0 {
                break (budget - left + 1, Err(Error::MemoryFault { address: pc, access: Access::Execute }));
            }
            let key = pc & !4095;
            let generation = memory.code_generation();
            let Some(slot) = table.find_or_load(memory, key, generation) else {
                left -= 1;
                match self.step(memory) {
                    Ok(false) => continue,
                    result => break (budget - left, result),
                }
            };
            let mut idx = ((pc & 4095) >> 2) as usize;
            if !table.pages[slot].is_decoded(idx) {
                table.decode_block(slot, idx, key);
            }
            loop {
                // Unoptimized debug builds do not perform sibling tail-call elimination, so cap each
                // threaded call chain to 64 instructions to keep host stack depth tiny in dev/test runs.
                let call_budget = if cfg!(debug_assertions) { left.min(64) } else { left };
                let remaining = {
                    let mut space = memory.space();
                    let ops = &table.pages[slot].ops;
                    let max_run = WORDS - idx;
                    let run = if call_budget < max_run as u64 { call_budget as usize } else { max_run };
                    let limit = idx + run;
                    let left_at_limit = call_budget - run as u64;
                    let meta = (slot << 16) | limit;
                    (ops[idx].handler)(self, &mut space, &table, &ops[idx..limit], key, left_at_limit, meta)
                };
                left -= call_budget - remaining;
                if self.run_exit == Exit::Left as u8 {
                    break;
                }
                if self.run_exit == Exit::Svc as u8 {
                    self.materialize_flags();
                    self.code.table = Some(table);
                    return (budget - left, Ok(true));
                }
                let pc = self.pc;
                let cur_key = pc & !4095;
                let cur_slot = if cur_key == key {
                    slot
                } else {
                    match table.find_or_load(memory, cur_key, generation) {
                        Some(s) => s,
                        None => break,
                    }
                };
                let cur_idx = ((pc & 4095) >> 2) as usize;
                if !table.pages[cur_slot].is_decoded(cur_idx) {
                    table.decode_block(cur_slot, cur_idx, cur_key);
                    if table.pages[cur_slot].ops[cur_idx].handler as usize != op_slow as *const () as usize {
                        if cur_slot == slot {
                            idx = cur_idx;
                            continue;
                        }
                        break;
                    }
                }
                let word = table.pages[cur_slot].word(cur_idx);
                let class = table.pages[cur_slot].classes[cur_idx];
                #[cfg(test)]
                if table.pages[cur_slot].ops[cur_idx].handler as usize != op_slow as *const () as usize {
                    tests::FALLBACKS.with(|count| count.set(count.get() + 1));
                }
                left -= 1;
                match self.execute(memory, pc, word, class) {
                    Ok(false) => {}
                    result => {
                        self.materialize_flags();
                        self.code.table = Some(table);
                        return (budget - left, result);
                    }
                }
                if left == 0 || self.pc & !4095 != key || memory.code_generation() != generation {
                    break;
                }
                idx = ((self.pc & 4095) >> 2) as usize;
                if !table.pages[slot].is_decoded(idx) {
                    table.decode_block(slot, idx, key);
                }
            }
        };
        self.materialize_flags();
        self.code.table = Some(table);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Random(u64);
    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }
    const CODE: u64 = 0x10000;
    const DATA: u64 = 0x20000;
    thread_local! {
        /// Instructions with a fast form that `run` nevertheless gave to the reference path.
        pub(super) static FALLBACKS: Cell<u64> = const { Cell::new(0) };
    }

    /// Code at `CODE`, three writable pages at `DATA`, a gap, then a read-only page.
    fn memory(random: &mut Random) -> Memory {
        let mut memory = Memory::new(64 * 4096);
        memory.map(CODE, 4096, 5, &[]).unwrap();
        let mut bytes = vec![0u8; 3 * 4096];
        for chunk in bytes.chunks_mut(8) {
            chunk.copy_from_slice(&random.next().to_le_bytes());
        }
        memory.map(DATA, 3 * 4096, 6, &bytes).unwrap();
        memory.map(DATA + 4 * 4096, 4096, 4, &bytes[..4096]).unwrap();
        memory
    }
    fn registers(random: &mut Random, cpu: &mut Cpu) {
        for slot in (0..31).chain([SP]) {
            let value = random.next();
            cpu.x[slot] = match value % 8 {
                0 | 1 => DATA + (value >> 8) % (5 * 4096),
                2 => DATA + (((value >> 8) % (5 * 4096)) & !7),
                3 => DATA + 4096 * (1 + (value >> 8) % 4) - (value >> 16) % 24,
                4 => (value >> 8) % 64,
                5 => CODE + (((value >> 8) % 4096) & !3),
                _ => value,
            };
        }
        for vector in &mut cpu.vectors {
            *vector = u128::from(random.next()) << 64 | u128::from(random.next());
        }
        cpu.set_pstate(random.next() << 28);
        cpu.thread_pointer = random.next();
    }
    fn state(cpu: &Cpu) -> (Vec<u64>, u64, u64, [u128; 32], u64, u32) {
        (cpu.x[..31].iter().copied().chain([cpu.x[SP]]).collect(), cpu.pc, cpu.pstate(), cpu.vectors, cpu.thread_pointer, cpu.fpsr)
    }

    fn compare(random: &mut Random, base: &Memory, cpu: &Cpu, ins: u32) {
        let mut cpu = cpu.clone();
        let (mut expected_memory, mut memory) = (base.fork(), base.fork());
        for memory in [&mut expected_memory, &mut memory] {
            memory.protect(cpu.pc & !4095, 4096, 7).unwrap();
            memory.write(cpu.pc, 4, u64::from(ins)).unwrap();
            memory.protect(cpu.pc & !4095, 4096, 5).unwrap();
        }
        for page in (0..3).map(|page| DATA + page * 4096) {
            let byte = memory.read(page, 1, Access::Read).unwrap();
            memory.write(page, 1, byte).unwrap();
        }
        memory.read(DATA + 4 * 4096, 1, Access::Read).unwrap();
        registers(random, &mut cpu);
        assert_eq!(cpu.x[ZR], 0);
        let mut expected = cpu.clone();
        let expected_result = expected.step(&mut expected_memory);
        let (count, result) = cpu.run(&mut memory, 1);
        let kind = decode(ins).kind;
        assert_eq!(count, 1, "{ins:#010x} {kind:?}");
        assert_eq!(result, expected_result, "{ins:#010x} {kind:?}");
        assert_eq!(state(&cpu), state(&expected), "{ins:#010x} {kind:?}");
        assert_eq!(cpu.x[ZR], 0, "{ins:#010x} {kind:?}");
        assert_eq!(memory.bytes(DATA, 3 * 4096), expected_memory.bytes(DATA, 3 * 4096), "{ins:#010x} {kind:?}");
    }

    #[test]
    fn decoded_instructions_match_the_reference_interpreter() {
        let mut random = Random(0x9e3779b97f4a7c15);
        let base = memory(&mut random);
        let mut seen = std::collections::BTreeMap::new();
        let mut compared = 0;
        let (mut accesses, mut fallbacks) = (0, 0);
        while compared < 400_000 {
            let mut ins = random.next() as u32;
            const RARE: [(u32, u32); 37] = [
                (0xd4000001, !0),         // svc #0
                (0xd503201f, !0),         // nop
                (0xd53bd040, !31),        // mrs tpidr_el0
                (0xd51bd040, !31),        // msr tpidr_el0
                (0xd61f0000, 0xfffffc1f), // br
                (0xd63f0000, 0xfffffc1f), // blr
                (0xd65f0000, 0xfffffc1f), // ret
                (0x2a0003e0, 0x7fe0ffe0), // mov
                (0x1b000000, 0x7fe00000), // madd, msub
                (0x9b200000, 0xffe08000), // smaddl
                (0x9ba00000, 0xffe08000), // umaddl
                (0x1ac02000, 0x7fe0f000), // lslv, lsrv, asrv, rorv
                (0x13800000, 0x7fa00000), // extr
                (0x1a800000, 0x3fe00800), // csel and its variants
                (0x3a400000, 0x3fe00410), // ccmn, ccmp
                (0x0b200000, 0x1f200000), // add, sub (extended register)
                (0x0a000000, 0x1f000000), // logical (shifted register)
                (0x1ac00800, 0x7fe0f800), // udiv, sdiv
                (0x5ac00000, 0x7fffe000), // rbit, rev16, rev32, rev, clz, cls
                (0x9bc00000, 0xffe08000), // umulh
                (0x9b400000, 0xffe08000), // smulh
                (0x33000000, 0x7f800000), // bfm
                (0x08000000, 0x3f200000), // exclusive and ordered loads and stores
                (0x88000000, 0xbf200000), // the same, of 32 and 64 bits
                (0x3c200800, 0x3f200c00), // vector load and store (register offset)
                (0x2c000000, 0x3e000000), // vector pairs
                (0x18000000, 0xbf000000), // ldr (literal)
                (0x1a000000, 0x1fe0fc00), // adc/sbc
                (0x1e260000, 0xfffffc00), // fmov w, s
                (0x1e270000, 0xfffffc00), // fmov s, w
                (0x9e660000, 0xfffffc00), // fmov x, d
                (0x9e670000, 0xfffffc00), // fmov d, x
                (0x1e204000, 0xffbffc00), // fmov scalar
                (0x0e201c00, 0x9f20fc00), // vector logic
                (0xd53b4400, 0xffffffe0), // mrs fpcr
                (0xd53b4420, 0xffffffe0), // mrs fpsr
                (0xd53b00e0, 0xffffffe0), // mrs dczid_el0
            ];
            if compared % 4 == 0 {
                let (fixed, mask) = RARE[(compared / 4) % RARE.len()];
                ins = ins & !mask | fixed;
                if fixed == 0x13800000 || fixed == 0x33000000 {
                    ins = ins & !(1 << 22) | (ins >> 31) << 22;
                }
            }
            let shape = random.next();
            if shape & 3 == 0 {
                ins &= !(0x3ffc00 & (shape >> 8) as u32);
            }
            if shape & 12 == 0 {
                ins &= !(0x00ff_f000 & (shape >> 32) as u32);
            }
            let kind = decode(ins).kind;
            if kind == k::Slow && shape & 0xf0 != 0 {
                continue;
            }
            *seen.entry(kind).or_insert(0u32) += 1;
            compared += 1;
            let pc = CODE + [0, 0x7fc, 0xffc, ((shape >> 40) % 1024) * 4][(shape >> 16) as usize & 3];
            let before = FALLBACKS.with(Cell::get);
            compare(&mut random, &base, &Cpu::new(pc, 0), ins);
            if (k::Ldr8..=k::Stp32).contains(&kind) || (k::LdrLit64..=k::Stxr32).contains(&kind) {
                accesses += 1;
                fallbacks += FALLBACKS.with(Cell::get) - before;
            }
        }
        assert!(fallbacks > accesses / 10 && fallbacks < accesses * 9 / 10, "{fallbacks} of {accesses} accesses took the reference path");
        for kind in Kind::ALL.iter().filter(|kind| **kind >= k::Nop && !matches!(**kind, k::VecMovi | k::VecDupGp)) {
            assert!(seen.get(kind).copied().unwrap_or(0) >= 20, "{kind:?} ran {:?} times", seen.get(kind));
        }
    }

    #[test]
    fn vector_handlers_match_the_reference_interpreter() {
        // Fixed bits and the ones to vary, for each form `vector::lower` takes.
        const FORMS: [(u32, u32); 45] = [
            (0x4e284800, 0x3ff),                        // aese
            (0x4e285800, 0x3ff),                        // aesd
            (0x4e286800, 0x3ff),                        // aesmc
            (0x4e287800, 0x3ff),                        // aesimc
            (0x5e280800, 0x3ff),                        // sha1h
            (0x5e281800, 0x3ff),                        // sha1su1
            (0x5e282800, 0x3ff),                        // sha256su0
            (0x5e000000, 0x1f03ff),                     // sha1c
            (0x5e001000, 0x1f03ff),                     // sha1p
            (0x5e002000, 0x1f03ff),                     // sha1m
            (0x5e003000, 0x1f03ff),                     // sha1su0
            (0x5e004000, 0x1f03ff),                     // sha256h
            (0x5e005000, 0x1f03ff),                     // sha256h2
            (0x5e006000, 0x1f03ff),                     // sha256su1
            (0x0ee0e000, 0x1f03ff | 1 << 30),           // pmull, pmull2
            (0x0e208400, 0x5f03ff | 1 << 30 | 1 << 29), // add, sub of 8 and 16 bits
            (0x0ea08400, 0x1f03ff | 1 << 30 | 1 << 29), // add, sub of 32 bits
            (0x4ee08400, 0x1f03ff | 1 << 29),           // add, sub of 64 bits
            (0x2f200400, 0x1f03ff | 1 << 30),           // ushr of 32 bits
            (0x6f400400, 0x3f03ff),                     // ushr of 64 bits
            (0x0f205400, 0x1f03ff | 1 << 30 | 1 << 29), // shl, sli of 32 bits
            (0x4f405400, 0x3f03ff | 1 << 29),           // shl, sli of 64 bits
            (0x5f405400, 0x3f03ff),                     // shl (scalar)
            (0x0f208400, 0x1f03ff),                     // shrn to 32 bits
            (0x0ea12800, 0x3ff),                        // xtn to 32 bits
            (0x2f802000, 0x3f0bff | 1 << 30),           // umlal by element
            (0x2f80a000, 0x3f0bff | 1 << 30),           // umull by element
            (0x6e000800, 0x1f73ff),                     // ext
            (0x4e000000, 0x1f03ff),                     // tbl
            (0x6e600800, 0x3ff),                        // rev32 of halfwords
            (0x6e200800, 0x3ff),                        // rev32 of bytes
            (0x4e200800, 0x3ff),                        // rev64 of bytes
            (0x5e080400, 0x1003ff),                     // dup (scalar)
            (0x6e080400, 0x1043ff),                     // ins of 64 bits
            (0x4c407000, 0xfff),                        // ld1, one register
            (0x4c40a000, 0xfff),                        // two
            (0x4c406000, 0xfff),                        // three
            (0x4c402000, 0xfff),                        // four
            (0x4cc07000, 0x1f0fff),                     // post-indexed
            (0x4cdf2000, 0xfff),                        // post-indexed by the size
            (0x4c007000, 0xfff),                        // st1, one register
            (0x4c002000, 0xfff),                        // four
            (0x4c806000, 0x1f0fff),                     // post-indexed
            (0x4c9fa000, 0xfff),                        // post-indexed by the size
            (0x4c9f2000, 0xfff),
        ];
        let mut random = Random(0x6a09e667f3bcc908);
        let base = memory(&mut random);
        for (fixed, vary) in FORMS {
            let before = FALLBACKS.with(Cell::get);
            for _ in 0..600 {
                let ins = fixed | random.next() as u32 & vary;
                assert_eq!(decode(ins).kind, k::Vector, "{ins:#010x}");
                compare(&mut random, &base, &Cpu::new(CODE, 0), ins);
            }
            let fallbacks = FALLBACKS.with(Cell::get) - before;
            // Loads and stores may miss; everything else runs in place.
            assert!(if fixed >> 24 == 0x4c { fallbacks < 580 } else { fallbacks == 0 }, "{fixed:#010x} fell back {fallbacks} times");
        }
    }

    #[test]
    fn fused_vector_pairs_match_single_steps() {
        let mut random = Random(0xbb67ae8584caa73b);
        // aese+aesmc, aesd+aesimc, sha256h+sha256h2.
        for (first, second, vary) in
            [(0x4e284800u32, 0x4e286800u32, 0x3ff), (0x4e285800, 0x4e287800, 0x3ff), (0x5e004000, 0x5e005000, 0x1f03ff)]
        {
            for round in 0..2_000 {
                let mut words = [first | random.next() as u32 & vary, second | random.next() as u32 & vary, 0xd4000001];
                if vary == 0x3ff {
                    words[1] = words[1] & !0x3e0 | (words[0] & 31) << 5;
                } else if round % 2 == 0 {
                    // As compilers and OpenSSL write it: the old a..d copied, the same schedule words.
                    words[1] = second | words[0] & 0x1f0000 | 9 << 5 | (words[0] >> 5) & 31;
                }
                let mut memory = Memory::new(8 * 4096);
                memory.map(CODE, 4096, 5, &words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>()).unwrap();
                let mut cpu = Cpu::new(CODE, 0);
                registers(&mut random, &mut cpu);
                cpu.pc = CODE;
                cpu.vectors[9] = cpu.vectors[(words[0] & 31) as usize];
                let mut reference = cpu.clone();
                let mut reference_memory = memory.fork();
                // A budget of one stops between the two; more runs the pair as one.
                let start = cpu.clone();
                for budget in [3, 1] {
                    cpu = start.clone();
                    assert_eq!(cpu.run(&mut memory, budget), (budget, Ok(budget == 3)), "{words:08x?}");
                    if budget == 1 {
                        assert_eq!(cpu.run(&mut memory, 2), (2, Ok(true)), "{words:08x?}");
                    }
                    if budget == 3 {
                        while !reference.step(&mut reference_memory).unwrap() {}
                    }
                    assert_eq!(state(&cpu), state(&reference), "{words:08x?}");
                }
            }
        }
    }

    #[test]
    fn every_bitfield_move_matches_the_reference_interpreter() {
        let mut random = Random(0x2545f4914f6cdd1d);
        let base = memory(&mut random);
        for wide in [false, true] {
            let bits = if wide { 64 } else { 32 };
            for (r, s, signed) in (0..bits).flat_map(|r| (0..bits).flat_map(move |s| [(r, s, false), (r, s, true)])) {
                let ins =
                    u32::from(wide) << 31 | u32::from(!signed) << 30 | 0x1300_0000 | u32::from(wide) << 22 | r << 16 | s << 10 | 2 << 5 | 1;
                assert!(matches!(decode(ins).kind, k::Ubfm64 | k::Ubfm32 | k::Sbfm64 | k::Sbfm32), "{ins:#010x}");
                for _ in 0..4 {
                    compare(&mut random, &base, &Cpu::new(CODE, 0), ins);
                }
            }
        }
    }

    #[test]
    fn a_run_counts_and_stops_like_single_steps() {
        let mut memory = Memory::new(8 * 4096);
        // x0 = 0; loop: x0 += 1; cmp x0, #5; b.ne loop; svc #0; then a branch to the next page.
        let program = [0xd2800000u32, 0x91000400, 0xf100141f, 0x54ffffc1, 0xd4000001, 0x14000000 + 1024 - 5];
        let bytes: Vec<u8> = program.iter().flat_map(|word| word.to_le_bytes()).collect();
        memory.map(CODE, 4096, 5, &bytes).unwrap();
        memory.map(CODE + 4096, 4096, 5, &[0xd28000e1u32.to_le_bytes(), 0xd4000001u32.to_le_bytes()].concat()).unwrap();
        let mut reference_memory = memory.fork();
        let mut reference = Cpu::new(CODE, 0);
        let mut steps = 0;
        while !{
            steps += 1;
            reference.step(&mut reference_memory).unwrap()
        } {}
        assert_eq!((steps, reference.x[0]), (17, 5));
        for first in 0..=17 {
            let mut cpu = Cpu::new(CODE, 0);
            let (count, result) = cpu.run(&mut memory, first);
            assert_eq!((count, result), (first, Ok(first == 17)), "first {first}");
            if first < 17 {
                assert_eq!(cpu.run(&mut memory, 100), (17 - first, Ok(true)), "first {first}");
            }
            assert_eq!(state(&cpu), state(&reference), "first {first}");
            assert_eq!(cpu.run(&mut memory, 100), (3, Ok(true)));
            assert_eq!((cpu.x[1], cpu.pc), (7, CODE + 4096 + 8));
        }
        let mut cpu = Cpu::new(CODE + 2, 0);
        assert_eq!(cpu.run(&mut memory, 9), (1, Err(Error::MemoryFault { address: CODE + 2, access: Access::Execute })));
        let mut cpu = Cpu::new(CODE + 3 * 4096, 0);
        assert_eq!(cpu.run(&mut memory, 9), (1, Err(Error::MemoryFault { address: CODE + 3 * 4096, access: Access::Execute })));
        assert_eq!(cpu.run(&mut memory, 0), (0, Ok(false)));
    }

    #[test]
    fn exclusive_stores_succeed_once_per_reservation() {
        let program = [0xc85f7c01u32, 0x91000421, 0xc8027c01, 0xc8037c01, 0xd4000001];
        let mut memory = Memory::new(8 * 4096);
        memory.map(CODE, 4096, 5, &program.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        memory.map(DATA, 4096, 6, &41u64.to_le_bytes()).unwrap();
        let mut reference_memory = memory.fork();
        let mut reference = Cpu::new(CODE, 0);
        reference.x[0] = DATA;
        while !reference.step(&mut reference_memory).unwrap() {}
        assert_eq!((reference.x[2], reference.x[3], reference_memory.read(DATA, 8, Access::Read)), (0, 1, Ok(42)));
        for pass in 0..2 {
            let before = FALLBACKS.with(Cell::get);
            memory.write(DATA, 8, 41).unwrap();
            let mut cpu = Cpu::new(CODE, 0);
            cpu.x[0] = DATA;
            assert_eq!(cpu.run(&mut memory, 100), (5, Ok(true)));
            assert_eq!(state(&cpu), state(&reference));
            assert_eq!(memory.read(DATA, 8, Access::Read), Ok(42));
            assert_eq!(FALLBACKS.with(Cell::get) - before, 0, "pass {pass}");
        }
    }

    #[test]
    fn decoding_extends_an_unshared_page_in_place_but_isolates_a_fork() {
        let mut memory = Memory::new(4096);
        memory.map(CODE, 4096, 5, &0xd503201fu32.to_le_bytes()).unwrap();
        let mut table = CodeTable::default();
        let slot = table.find_or_load(&memory, CODE, memory.code_generation()).unwrap();
        table.decode_block(slot, 0, CODE);
        let first = Rc::as_ptr(&table.pages[slot]);
        table.decode_block(slot, 128, CODE);
        assert_eq!(first, Rc::as_ptr(&table.pages[slot]));
        let child = table.clone();
        table.decode_block(slot, 256, CODE);
        assert!(table.pages[slot].is_decoded(256));
        assert!(!child.pages[slot].is_decoded(256));
        assert!(child.pages[slot].is_decoded(128));
    }

    #[test]
    fn evicted_code_pages_are_removed_from_the_slot_index() {
        let len = (MAX_PAGES + 1) * 4096;
        let mut memory = Memory::new(len);
        memory.map(CODE, len as u64, 5, &vec![0; len]).unwrap();
        let mut table = CodeTable::default();
        for i in 0..=MAX_PAGES {
            let key = CODE + i as u64 * 4096;
            table.find_or_load(&memory, key, memory.code_generation()).unwrap();
        }
        assert_eq!(table.slots.len(), MAX_PAGES);
        assert!(!table.slots.contains_key(&CODE));
        let slot = table.find_or_load(&memory, CODE, memory.code_generation()).unwrap();
        assert_eq!(table.pages[slot].key, CODE);
        assert_eq!(table.slots[&CODE], slot);
    }

    #[test]
    fn the_code_cache_sees_rewritten_remapped_and_protected_code() {
        const MOVZ_X0_1: u64 = 0xd2800020;
        const MOVZ_X0_2: u64 = 0xd2800040;
        let mut memory = Memory::new(4 * 4096);
        memory.map(0x1000, 4096, 7, &[]).unwrap();
        memory.write(0x1000, 4, MOVZ_X0_1).unwrap();
        let mut cpu = Cpu::new(0x1000, 0x1800);
        let run = |cpu: &mut Cpu, memory: &mut Memory| {
            cpu.pc = 0x1000;
            cpu.run(memory, 1).1.map(|_| cpu.x[0])
        };
        assert_eq!(run(&mut cpu, &mut memory), Ok(1));
        memory.write(0x1000, 4, MOVZ_X0_2).unwrap();
        assert_eq!(run(&mut cpu, &mut memory), Ok(2));
        memory.unmap(0x1000, 4096).unwrap();
        memory.map(0x1000, 4096, 7, &MOVZ_X0_1.to_le_bytes()).unwrap();
        assert_eq!(run(&mut cpu, &mut memory), Ok(1));
        memory.protect(0x1000, 4096, 6).unwrap();
        assert_eq!(run(&mut cpu, &mut memory), Err(Error::MemoryFault { address: 0x1000, access: Access::Execute }));
        memory.protect(0x1000, 4096, 7).unwrap();
        assert_eq!(run(&mut cpu, &mut memory), Ok(1));
        let mut child = memory.fork();
        let mut forked = cpu.clone();
        assert_eq!(run(&mut forked, &mut child), Ok(1));
        child.write(0x1000, 4, MOVZ_X0_2).unwrap();
        assert_eq!(run(&mut forked, &mut child), Ok(2));
        assert_eq!(run(&mut cpu, &mut memory), Ok(1), "the parent's code is unchanged");
    }

    #[test]
    fn a_store_into_the_running_page_takes_effect_at_once() {
        let mut memory = Memory::new(4 * 4096);
        let program = [0xb9000041u32, 0xd2800020, 0xd4000001];
        memory.map(CODE, 4096, 7, &program.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        let mut cpu = Cpu::new(CODE, 0);
        cpu.pc = CODE + 4;
        assert_eq!(cpu.run(&mut memory, 2), (2, Ok(true)));
        assert_eq!(cpu.x[0], 1);
        (cpu.pc, cpu.x[1], cpu.x[2]) = (CODE, 0xd2800040, CODE + 4);
        assert_eq!(cpu.run(&mut memory, 10), (3, Ok(true)));
        assert_eq!(cpu.x[0], 2);
    }

    #[test]
    fn micro_loops_and_superinstructions_match_single_steps() {
        let verify = |label: &str, words: &[u32], init: &dyn Fn(&mut Cpu, &mut Memory), budgets: &[u64]| {
            let code_bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            for &budget in budgets {
                let mut m_fast = Memory::new(32 * 4096);
                let mut m_ref = Memory::new(32 * 4096);
                m_fast.map(CODE, 4096, 5, &code_bytes).unwrap();
                m_ref.map(CODE, 4096, 5, &code_bytes).unwrap();
                m_fast.map(DATA, 4 * 4096, 6, &[]).unwrap();
                m_ref.map(DATA, 4 * 4096, 6, &[]).unwrap();
                let mut c_fast = Cpu::new(CODE, DATA + 0x2000);
                let mut c_ref = Cpu::new(CODE, DATA + 0x2000);
                init(&mut c_fast, &mut m_fast);
                init(&mut c_ref, &mut m_ref);
                // Warm up data pages so hoisted-TLB micro-loops execute on the fast path.
                let (fast_n, fast_res) = c_fast.run(&mut m_fast, budget);
                let mut ref_n = 0u64;
                let mut ref_res = Ok(false);
                while ref_n < budget {
                    ref_n += 1;
                    match c_ref.step(&mut m_ref) {
                        Ok(false) => {}
                        other => {
                            ref_res = other;
                            break;
                        }
                    }
                }
                c_fast.materialize_flags();
                c_ref.materialize_flags();
                assert_eq!((fast_n, fast_res), (ref_n, ref_res), "{label} budget={budget}: result mismatch");
                assert_eq!(c_fast.pc, c_ref.pc, "{label} budget={budget}: pc mismatch");
                assert_eq!(c_fast.nzcv, c_ref.nzcv, "{label} budget={budget}: nzcv mismatch");
                assert_eq!(&c_fast.x[..33], &c_ref.x[..33], "{label} budget={budget}: regs mismatch");
                for off in (0..4 * 4096).step_by(8) {
                    assert_eq!(
                        m_fast.read(DATA + off, 8, Access::Read),
                        m_ref.read(DATA + off, 8, Access::Read),
                        "{label} budget={budget}: mem mismatch at {off:#x}"
                    );
                }
            }
        };

        // 1. strlen micro-loop (including page-crossing string)
        let strlen_prog = [0x38401443u32, 0x35ffffe3, 0xd4000001];
        verify(
            "strlen",
            &strlen_prog,
            &|cpu, mem| {
                mem.write_bytes(DATA + 4090, b"hello_cross_page\0").unwrap();
                cpu.x[2] = DATA + 4090;
                // Arm pages via one read so hoisted-TLB path fires immediately.
                let _ = mem.read(DATA + 4090, 1, Access::Read);
                let _ = mem.read(DATA + 4096, 1, Access::Read);
            },
            &[0, 1, 2, 3, 4, 5, 11, 12, 13, 20, 33, 34, 35, 50],
        );

        // 2. CRC32 micro-loop
        let crc_prog =
            [0xeb02003fu32, 0x54000041, 0xd65f03c0, 0x38401424, 0x4a040004, 0xd37e1c84, 0xb8646864, 0x4a402080, 0x17fffff8, 0xd4000001];
        verify(
            "crc32",
            &crc_prog,
            &|cpu, mem| {
                for i in 0u32..256 {
                    mem.write(DATA + u64::from(i) * 4, 4, u64::from(i.wrapping_mul(0x9e3779b1))).unwrap();
                }
                mem.write_bytes(DATA + 4090, b"0123456789abcdef").unwrap();
                let _ = mem.read(DATA, 4, Access::Read);
                let _ = mem.read(DATA + 4090, 1, Access::Read);
                let _ = mem.read(DATA + 4096, 1, Access::Read);
                cpu.x[0] = 0xffffffff;
                cpu.x[1] = DATA + 4090;
                cpu.x[2] = DATA + 4090 + 16;
                cpu.x[3] = DATA;
                cpu.x[30] = CODE + 36;
            },
            &[0, 1, 2, 3, 7, 8, 9, 15, 16, 47, 48, 49, 127, 128, 130, 131, 132, 200],
        );

        // 3. SHA-256 W[16..64] expansion micro-loop
        let sha_exp = [
            0xb9403841u32,
            0x11000484,
            0x13814c23,
            0x4ac14463,
            0x4a412861,
            0x29400c46,
            0x91001042,
            0x13834865,
            0x4ac31ca5,
            0x4a430ca3,
            0x0b030021,
            0xb9402043,
            0x0b060063,
            0x0b030021,
            0xb9003c41,
            0x7101009f,
            0x54fffe01,
            0xd4000001,
        ];
        verify(
            "sha256_expand",
            &sha_exp,
            &|cpu, mem| {
                for i in 0u64..16 {
                    mem.write(DATA + 0x100 + i * 4, 4, (i + 1) * 0x1111_2222).unwrap();
                }
                let _ = mem.read(DATA + 0x100, 4, Access::Read);
                cpu.x[2] = DATA + 0x100;
                cpu.x[4] = 16;
            },
            &[0, 1, 16, 17, 18, 33, 34, 35, 100, 815, 816, 817, 900],
        );

        // 4. rev32 word copy micro-loop (distinct pages AND same page)
        let rev_prog = [0xb8616802u32, 0x5ac00842, 0xb8306822, 0x91001021, 0xf101003f, 0x54ffff61, 0xd4000001];
        verify(
            "rev32_copy",
            &rev_prog,
            &|cpu, mem| {
                for i in 0u64..16 {
                    mem.write(DATA + i * 4, 4, 0x01020304 + i).unwrap();
                }
                let _ = mem.read(DATA, 4, Access::Read);
                let _ = mem.write(DATA + 0x1000, 4, 0);
                cpu.x[0] = DATA;
                cpu.x[1] = 0;
                cpu.x[16] = DATA + 0x1000;
            },
            &[0, 1, 5, 6, 7, 12, 95, 96, 97, 120],
        );

        // 5. strcspn mask + scan micro-loops
        let cspn_mask =
            [0x39400261u32, 0x91000673, 0xd3461c23, 0x9ac12082, 0x340000a1, 0xf8637a80, 0xaa000042, 0xf8237a82, 0x17fffff8, 0xd4000001];
        verify(
            "strcspn_mask",
            &cspn_mask,
            &|cpu, mem| {
                mem.write_bytes(DATA + 0x10, b"abcXYZ\0").unwrap();
                let _ = mem.read(DATA + 0x10, 1, Access::Read);
                let _ = mem.write(DATA + 0x1000, 8, 0);
                let _ = mem.read(DATA + 0x1000, 8, Access::Read);
                cpu.x[4] = 1;
                cpu.x[19] = DATA + 0x10;
                cpu.x[20] = DATA + 0x1000;
            },
            &[0, 1, 4, 5, 8, 9, 10, 58, 59, 60, 80],
        );

        // 6. 4-op PLT stub
        let plt_prog = [0x90000090u32, 0xf9400211, 0x91000210, 0xd61f0220, 0xd4000001];
        verify(
            "plt_stub",
            &plt_prog,
            &|cpu, mem| {
                // CODE = 0x10000, DATA = 0x20000 -> +0x10000 (16 pages -> adrp immlo=0, immhi=4 => 0x90000090!)
                mem.write(DATA, 8, CODE + 16).unwrap();
                let _ = mem.read(DATA, 8, Access::Read);
                cpu.x[16] = 0;
                cpu.x[17] = 0;
            },
            &[0, 1, 2, 3, 4, 5, 10],
        );
    }
}
