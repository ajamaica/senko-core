//! The fast path of the interpreter: each instruction word is decoded once into an `Op` (what
//! to do and with which operands) and a page of them runs in one loop. Only data is cached:
//! guest instructions are still interpreted, never translated into host code.
//!
//! `Cpu::execute` stays the reference. An instruction this file does not specialize becomes
//! `Kind::Slow` and runs through it, so the two can only differ on the kinds decoded here, and
//! the tests below compare them on those.

use super::{Cpu, SINK, SP, ZR, bitmasks, classify, extend, signed};
use crate::{
    Access, Error,
    memory::{AddressSpace, Memory},
};
use std::{cell::Cell, rc::Rc};

/// The cache holds `SETS * WAYS` pages: a page lives in the set its address selects, most
/// recently used first, so a few hot pages whose addresses collide do not evict each other.
const SETS: usize = 128;
const WAYS: usize = 4;
const WORDS: usize = 1024;

/// Defines `Kind`, and `k` as a short path to its variants for the loop's match.
macro_rules! kinds {
    ($(#[$first_meta:meta])* $first:ident, $($(#[$meta:meta])* $name:ident,)*) => {
        /// What an `Op` does. A width suffix is the register width; `R` marks a register-offset access.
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
    Adr,
    Adrp,
    MrsTp,
    MsrTp,
    B,
    Bl,
    /// B.cond for the condition in `a`. One kind for all of them: a kind for each makes the
    /// compiler work out every condition before every instruction.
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
    /// Byte order of a W register, of each half of an X register, and of an X register.
    RevW,
    Rev32,
    Rev64,
    Umulh,
    Smulh,
    Bfm64,
    Bfm32,
    /// Add or subtract an extended register in the forms `AddExt64` and `SubExt64` leave out.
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
    /// Load-acquire, load-exclusive, store-release and store-exclusive.
    Ldar64,
    Ldar32,
    Ldxr64,
    Ldxr32,
    Stlr64,
    Stlr32,
    Stxr64,
    Stxr32,
}

/// One decoded instruction, before packing. `rd`, `rn` and `rm` are register slots (`Cpu::x`
/// indexes), already resolved to the zero register, the stack pointer or the write sink where the
/// instruction's register number 31 means one of those; `a`, `b` and `c` are small per-kind
/// operands. Branch offsets are relative and counted in instructions, so a decoded instruction
/// does not depend on its address.
#[derive(Clone, Copy, Default)]
struct Fields {
    kind: Kind,
    rd: u8,
    rn: u8,
    rm: u8,
    a: u8,
    b: u8,
    c: u8,
    /// The `classify` result of the word, for the reference path.
    class: u8,
    imm: u64,
}

/// A decoded instruction in a page: `Fields`, each in its own cell so that the loop reads an
/// operand only in the kinds that use it (a copy of the whole would load all of them first).
struct Op {
    kind: Cell<Kind>,
    rd: Cell<u8>,
    rn: Cell<u8>,
    rm: Cell<u8>,
    a: Cell<u8>,
    b: Cell<u8>,
    c: Cell<u8>,
    class: Cell<u8>,
    imm: Cell<u64>,
}
macro_rules! operands {
    ($($name:ident: $ty:ty),*) => {
        $(#[inline(always)]
        fn $name(&self) -> $ty {
            self.$name.get()
        })*
    };
}
impl Op {
    #[allow(clippy::declare_interior_mutable_const)]
    const UNDECODED: Self = Self {
        kind: Cell::new(Kind::Undecoded),
        rd: Cell::new(0),
        rn: Cell::new(0),
        rm: Cell::new(0),
        a: Cell::new(0),
        b: Cell::new(0),
        c: Cell::new(0),
        class: Cell::new(0),
        imm: Cell::new(0),
    };
    fn set(&self, fields: Fields) {
        self.rd.set(fields.rd);
        self.rn.set(fields.rn);
        self.rm.set(fields.rm);
        self.a.set(fields.a);
        self.b.set(fields.b);
        self.c.set(fields.c);
        self.class.set(fields.class);
        self.imm.set(fields.imm);
        self.kind.set(fields.kind);
    }
    operands!(kind: Kind, rd: u8, rn: u8, rm: u8, a: u8, b: u8, c: u8, class: u8, imm: u64);
}

/// Why `Cpu::run_page` returned.
enum Exit {
    /// The budget ended or control left the page; `pc` is the next instruction.
    Left,
    /// At SVC #0; `pc` is past it.
    Svc,
    /// `pc` is an instruction for `Cpu::execute`.
    Reference,
}

/// For each condition code, the NZCV values (as a bit index) under which it holds.
const CONDITIONS: [u16; 16] = {
    let mut table = [0u16; 16];
    let mut condition = 0;
    while condition < 16 {
        let mut nzcv = 0;
        while nzcv < 16 {
            let (n, z, c, v) = (nzcv & 8 != 0, nzcv & 4 != 0, nzcv & 2 != 0, nzcv & 1 != 0);
            let result = match condition >> 1 {
                0 => z,
                1 => c,
                2 => n,
                3 => v,
                4 => c && !z,
                5 => n == v,
                6 => !z && n == v,
                _ => true,
            };
            if result != (condition & 1 != 0 && condition != 15) {
                table[condition] |= 1 << nzcv;
            }
            nzcv += 1;
        }
        condition += 1;
    }
    table
};

/// A code page's bytes and the `Op` of each of its words, filled in as they first run.
struct Page {
    bytes: Rc<[u8; 4096]>,
    ops: [Op; WORDS],
}

#[derive(Clone)]
struct Entry {
    key: u64,
    generation: u64,
    page: Rc<Page>,
}

/// One per thread. An entry is current while its generation matches the address space's
/// (`Memory::code_generation`), which changes on any remap, mprotect or write to executable
/// memory. A stale entry is checked again rather than thrown away: if the address still holds the
/// very same page (`Rc::ptr_eq`, and a page others hold is never written in place) its decoded
/// words are still right. That is also why a forked or cloned CPU copies the cache: the child's
/// pages are the parent's until one of them writes.
///
/// A stale entry keeps its page alive until its place is reused, so a thread holds at most
/// `SETS * WAYS` pages and their decoded words beyond its address space.
#[derive(Clone, Default)]
pub(super) struct CodeCache {
    entries: Vec<Option<Entry>>,
}

/// Low half: the offset added to the base for the address. High half: what a writeback adds.
fn offsets(address: u64, writeback: u64) -> u64 {
    u64::from(address as u32) | u64::from(writeback as u32) << 32
}

fn decode(ins: u32) -> Fields {
    let class = classify(ins);
    Fields { class, ..fast(ins, class).unwrap_or(Fields { kind: Kind::Slow, ..Fields::default() }) }
}

/// The specialized form of `ins`, or None for `Kind::Slow`. Every encoding `Cpu::execute` rejects
/// or treats specially must return None here, so that it is the one to reject it.
fn fast(ins: u32, class: u8) -> Option<Fields> {
    use Kind::*;
    let d = Fields::default();
    let rd = ins & 31;
    let rn = (ins >> 5) & 31;
    let rm = (ins >> 16) & 31;
    let wide = ins >> 31 != 0;
    let bits = if wide { 64 } else { 32 };
    let width = |wide_kind: Kind, narrow_kind: Kind| if wide { wide_kind } else { narrow_kind };
    // Register 31 as a source is the zero register (slot 31) unless the instruction means SP.
    let read = |r: u32| r as u8;
    let stack = |r: u32| if r == 31 { SP as u8 } else { r as u8 };
    let write = |r: u32| if r == 31 { SINK as u8 } else { r as u8 };
    let branch19 = signed(u64::from((ins >> 5) & 0x7ffff), 19);
    Some(match class {
        0 => return load_store(ins),
        1 => return pair(ins),
        2 => {
            if ins & (1 << 23) != 0 {
                return None;
            }
            let imm = u64::from((ins >> 10) & 0xfff) << (if ins & (1 << 22) != 0 { 12 } else { 0 });
            let subtract = ins & (1 << 30) != 0;
            if ins & (1 << 29) == 0 {
                let imm = if subtract { imm.wrapping_neg() } else { imm };
                Fields { kind: width(AddImm64, AddImm32), rd: stack(rd), rn: stack(rn), imm, ..d }
            } else {
                let kind = if subtract { width(SubsImm64, SubsImm32) } else { width(AddsImm64, AddsImm32) };
                Fields { kind, rd: write(rd), rn: stack(rn), imm, ..d }
            }
        }
        3 => {
            let condition = (ins & 15) as u8;
            // AL and NV always branch.
            Fields { kind: if condition >= 14 { B } else { Bcond }, a: condition, imm: branch19, ..d }
        }
        4 => Fields { kind: if wide { Bl } else { B }, imm: signed(u64::from(ins & 0x03ff_ffff), 26), ..d },
        5 => {
            let kind = if ins & (1 << 24) != 0 { width(Cbnz64, Cbnz32) } else { width(Cbz64, Cbz32) };
            Fields { kind, rn: read(rd), imm: branch19, ..d }
        }
        6 => {
            let amount = (ins >> 10) & 63;
            let shift = (ins >> 22) & 3;
            if !wide && amount >= 32 || shift == 3 {
                return None;
            }
            // Bit 30 subtracts and bit 29 sets flags.
            let select = ((ins >> 29) & 3) as usize;
            if shift == 0 {
                let kind = [[Add32, Adds32, Sub32, Subs32], [Add64, Adds64, Sub64, Subs64]][usize::from(wide)][select];
                Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), c: amount as u8, ..d }
            } else {
                let kind = width(Shifted64, Shifted32);
                Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), a: select as u8, b: shift as u8, c: amount as u8, ..d }
            }
        }
        7 => {
            let amount = (ins >> 10) & 63;
            if amount >= bits {
                return None;
            }
            let shift = (ins >> 22) & 3;
            let invert = ins & (1 << 21) != 0;
            let select = ((ins >> 29) & 3) as usize;
            let imm = if invert { u64::MAX } else { 0 };
            if select == 1 && rn == 31 && !invert && shift == 0 && amount == 0 {
                Fields { kind: width(Mov64, Mov32), rd: write(rd), rm: read(rm), ..d }
            } else if shift == 0 {
                let kind = [[And32, Orr32, Eor32, Ands32], [And64, Orr64, Eor64, Ands64]][usize::from(wide)][select];
                Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), c: amount as u8, imm, ..d }
            } else {
                let kind = width(Shifted64, Shifted32);
                Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), a: 4 + select as u8, b: shift as u8, c: amount as u8, imm, ..d }
            }
        }
        9 => Fields { kind: if ins & 0xffff_fc1f == 0xd63f_0000 { Blr } else { Br }, rn: read(rn), ..d },
        10 => {
            let relative = signed(u64::from(((ins >> 5) & 0x7ffff) << 2 | ((ins >> 29) & 3)), 21);
            Fields { kind: if wide { Adrp } else { Adr }, rd: write(rd), imm: if wide { relative << 12 } else { relative }, ..d }
        }
        11 => {
            let bit = ((ins >> 19) & 31) | ((ins >> 26) & 32);
            let kind = if ins & (1 << 24) != 0 { Tbnz } else { Tbz };
            Fields { kind, rn: read(rd), a: bit as u8, imm: signed(u64::from((ins >> 5) & 0x3fff), 14), ..d }
        }
        12 => {
            let shift = ((ins >> 21) & 3) * 16;
            if !wide && shift >= 32 {
                return None;
            }
            let immediate = u64::from((ins >> 5) & 0xffff) << shift;
            let narrow = |value: u64| if wide { value } else { value & 0xffff_ffff };
            match (ins >> 29) & 3 {
                0 => Fields { kind: MovImm, rd: write(rd), imm: narrow(!immediate), ..d },
                2 => Fields { kind: MovImm, rd: write(rd), imm: immediate, ..d },
                3 => Fields { kind: width(MovK64, MovK32), rd: write(rd), rn: read(rd), a: shift as u8, imm: immediate, ..d },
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
                // BFM replaces these bits of the destination with the source rotated right by r.
                let replaced = element & top;
                let imm = if wide { replaced } else { replaced & 0xffff_ffff };
                return Some(Fields { kind: width(Bfm64, Bfm32), rd: write(rd), rn: read(rn), rm: read(rd), a: r as u8, imm, ..d });
            }
            let kind = match (ins >> 29) & 3 {
                0 => width(Sbfm64, Sbfm32),
                2 => width(Ubfm64, Ubfm32),
                _ => return None,
            };
            // The field is source bits s..=0 rotated right by r. Shift it to the top of the register,
            // back down (filling with zeros or the sign) to where it lands, and for s < r up again.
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
            // The second operand is a register or the five bits where its number would be.
            let (rm, imm) = if ins & (1 << 11) != 0 { (ZR as u8, u64::from(rm)) } else { (read(rm), 0) };
            Fields { kind, rn: read(rn), rm, a: ((ins >> 12) & 15) as u8, b: (ins & 15) as u8, imm, ..d }
        }
        18 => {
            let shift = (ins >> 10) & 7;
            if shift > 4 || (ins >> 22) & 3 != 0 {
                return None;
            }
            // Bit 30 subtracts and bit 29 sets flags.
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
        22 => {
            let kind = match (ins >> 10) & 3 {
                0 => width(Lslv64, Lslv32),
                1 => width(Lsrv64, Lsrv32),
                2 => width(Asrv64, Asrv32),
                _ => return None,
            };
            Fields { kind, rd: write(rd), rn: read(rn), rm: read(rm), ..d }
        }
        21 => {
            let kind = if ins & (1 << 10) != 0 { width(Sdiv64, Sdiv32) } else { width(Udiv64, Udiv32) };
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
            // `rm` takes a store-exclusive's status.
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
        88 => Fields { kind: MrsTp, rd: write(rd), ..d },
        89 => Fields { kind: MsrTp, rn: read(rd), ..d },
        _ => return None,
    })
}

/// Class 0: one register loaded or stored, with an immediate or register offset.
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
    // A loaded zero register is discarded; a stored one is zero. Vector registers are all real.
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
    // (offset for the address, offset written back, register written back).
    let (address, writeback, updated) = if ins & (1 << 24) != 0 {
        (u64::from((ins >> 10) & 0xfff) * size as u64, 0, SINK as u8)
    } else {
        let offset = signed(u64::from((ins >> 12) & 511), 9);
        match (ins >> 10) & 3 {
            // Unscaled, and the unprivileged forms that are plain accesses at EL0.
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

/// Class 1: a pair of W, X, D or Q registers.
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
    Some(Fields { kind, rd: register(rt), rn: base, rm: register(rt2), a: updated, imm: offsets(address, writeback), ..Fields::default() })
}

/// A register offset: 64 bits as they are, or 32 bits zero- or sign-extended.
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

impl Page {
    fn new(bytes: Rc<[u8; 4096]>) -> Rc<Self> {
        Rc::new(Self { bytes, ops: [const { Op::UNDECODED }; WORDS] })
    }
}

impl CodeCache {
    /// The decoded page at `key` when it is not the first of its set or is stale; None when the
    /// page cannot be cached (it is not a private, resident, executable page).
    #[cold]
    #[inline(never)]
    fn find(&mut self, memory: &Memory, key: u64, generation: u64) -> Option<Rc<Page>> {
        let set = (key >> 12) as usize % SETS * WAYS;
        let ways = &mut self.entries[set..set + WAYS];
        if let Some(at) = ways.iter().position(|entry| entry.as_ref().is_some_and(|entry| entry.key == key)) {
            ways[..=at].rotate_right(1);
            let entry = ways[0].as_mut().expect("found above");
            if entry.generation != generation {
                let bytes = memory.code_page(key)?;
                if !Rc::ptr_eq(&entry.page.bytes, &bytes) {
                    entry.page = Page::new(bytes);
                }
                entry.generation = generation;
            }
            return Some(Rc::clone(&entry.page));
        }
        let page = Page::new(memory.code_page(key)?);
        // The least recently used entry of the set makes room.
        ways.rotate_right(1);
        ways[0] = Some(Entry { key, generation, page: Rc::clone(&page) });
        Some(page)
    }
}

impl Cpu {
    #[inline(always)]
    fn adds64(&mut self, a: u64, b: u64) -> u64 {
        let (value, carry) = a.overflowing_add(b);
        self.set_flags((value as i64) < 0, value == 0, carry, (a as i64).overflowing_add(b as i64).1);
        value
    }
    #[inline(always)]
    fn subs64(&mut self, a: u64, b: u64) -> u64 {
        let value = a.wrapping_sub(b);
        self.set_flags((value as i64) < 0, value == 0, a >= b, (a as i64).overflowing_sub(b as i64).1);
        value
    }
    #[inline(always)]
    fn adds32(&mut self, a: u32, b: u32) -> u64 {
        let (value, carry) = a.overflowing_add(b);
        self.set_flags((value as i32) < 0, value == 0, carry, (a as i32).overflowing_add(b as i32).1);
        u64::from(value)
    }
    #[inline(always)]
    fn subs32(&mut self, a: u32, b: u32) -> u64 {
        let value = a.wrapping_sub(b);
        self.set_flags((value as i32) < 0, value == 0, a >= b, (a as i32).overflowing_sub(b as i32).1);
        u64::from(value)
    }
    #[inline(always)]
    fn logic64(&mut self, value: u64) -> u64 {
        self.set_flags((value as i64) < 0, value == 0, false, false);
        value
    }
    #[inline(always)]
    fn logic32(&mut self, value: u32) -> u64 {
        self.set_flags((value as i32) < 0, value == 0, false, false);
        u64::from(value)
    }
    /// Whether condition code `condition` holds, without branching on it.
    #[inline(always)]
    fn holds(&self, condition: u8) -> bool {
        CONDITIONS[usize::from(condition & 15)] >> (self.nzcv & 15) & 1 != 0
    }

    /// Interpret up to `budget` instructions starting at `self.pc`, stopping early at SVC #0
    /// (true) or an error. Returns how many were counted, the stopping one included, exactly as
    /// that many `step` calls would count them.
    #[inline(never)]
    pub fn run(&mut self, memory: &mut Memory, budget: u64) -> (u64, Result<bool, Error>) {
        if self.code.entries.is_empty() {
            self.code.entries.resize_with(SETS * WAYS, || None);
        }
        let mut left = budget;
        loop {
            if left == 0 {
                return (budget, Ok(false));
            }
            let pc = self.pc;
            if pc & 3 != 0 {
                return (budget - left + 1, Err(Error::MemoryFault { address: pc, access: Access::Execute }));
            }
            let key = pc & !4095;
            let generation = memory.code_generation();
            let first = &self.code.entries[(key >> 12) as usize % SETS * WAYS];
            let page = match first {
                Some(entry) if entry.key == key && entry.generation == generation => Rc::clone(&entry.page),
                _ => match self.code.find(memory, key, generation) {
                    Some(page) => page,
                    // No cache for this page: one instruction at a time.
                    None => {
                        left -= 1;
                        match self.step(memory) {
                            Ok(false) => continue,
                            result => return (budget - left, result),
                        }
                    }
                },
            };
            // Stay with this page until control leaves it or its code may have changed.
            loop {
                let (remaining, exit) = self.run_page(&page, key, &mut memory.space(), left);
                left = remaining;
                match exit {
                    Exit::Left => break,
                    Exit::Svc => return (budget - left, Ok(true)),
                    Exit::Reference => {}
                }
                let pc = self.pc;
                let idx = ((pc & 4095) >> 2) as usize;
                let word = u32::from_le_bytes(*<&[u8; 4]>::try_from(&page.bytes[idx * 4..idx * 4 + 4]).unwrap());
                let op = &page.ops[idx];
                if op.kind() == k::Undecoded {
                    op.set(decode(word));
                    if op.kind() != k::Slow {
                        continue;
                    }
                }
                // No fast form, or a fast one that needs the full memory path (which then arms the
                // page for `AddressSpace::load` and `store`, or reports the fault).
                #[cfg(test)]
                if op.kind() != k::Slow {
                    tests::FALLBACKS.with(|count| count.set(count.get() + 1));
                }
                left -= 1;
                match self.execute(memory, pc, word, op.class()) {
                    Ok(false) => {}
                    result => return (budget - left, result),
                }
                if left == 0 || self.pc & !4095 != key || memory.code_generation() != generation {
                    break;
                }
            }
        }
    }

    /// The loop itself: instructions of one decoded page, with no calls. It stops when the budget
    /// ends or control leaves the page (`Left`), at SVC #0, or at an instruction it cannot finish
    /// here (`Reference`): one not decoded yet, one with no fast form, or a memory access outside
    /// the armed pages. `self.pc` is then that instruction, which has not been counted.
    ///
    /// Stores here reach only writable pages that are not executable, so the page being run
    /// cannot change under the loop.
    #[inline(never)]
    fn run_page(&mut self, page: &Page, base: u64, space: &mut AddressSpace, mut left: u64) -> (u64, Exit) {
        let mut idx = ((self.pc & 4095) >> 2) as usize;
        macro_rules! r {
            ($slot:expr) => {
                self.x[($slot & 63) as usize]
            };
        }
        macro_rules! v {
            ($slot:expr) => {
                self.vectors[($slot & 31) as usize]
            };
        }
        // Leave the page with `self.pc` at instruction `$idx` of it.
        macro_rules! exit {
            ($idx:expr, $exit:expr) => {{
                self.pc = base.wrapping_add(($idx as u64) << 2);
                return (left, $exit);
            }};
        }
        macro_rules! reference {
            () => {{
                self.pc = base.wrapping_add((idx as u64) << 2);
                return (left + 1, Exit::Reference);
            }};
        }
        // A taken branch `$offset` instructions away: stay in the loop while it lands in this page.
        macro_rules! jump {
            ($offset:expr) => {{
                let target = (idx as u64).wrapping_add($offset);
                if target < WORDS as u64 {
                    idx = target as usize;
                    continue;
                }
                self.pc = base.wrapping_add(target << 2);
                return (left, Exit::Left);
            }};
        }
        macro_rules! branch_if {
            ($op:expr, $taken:expr) => {
                if $taken {
                    jump!($op.imm())
                }
            };
        }
        macro_rules! offset_address {
            ($op:expr) => {{
                let base = r!($op.rn());
                (base, base.wrapping_add($op.imm() as u32 as i32 as u64))
            }};
        }
        macro_rules! written_back {
            ($op:expr, $base:expr) => {
                $base.wrapping_add(($op.imm() >> 32) as u32 as i32 as u64)
            };
        }
        // `$ty` is the unsigned type of the access; `$convert` makes the register value of it.
        macro_rules! load {
            ($op:expr, $ty:ty, $convert:expr) => {{
                let (base, address) = offset_address!($op);
                let Some(bytes) = space.load(address) else { reference!() };
                r!($op.rd()) = $convert(<$ty>::from_le_bytes(bytes));
                r!($op.rm()) = written_back!($op, base);
            }};
        }
        macro_rules! store {
            ($op:expr, $ty:ty) => {{
                let (base, address) = offset_address!($op);
                if !space.store(address, (r!($op.rd()) as $ty).to_le_bytes()) {
                    reference!()
                }
                r!($op.rm()) = written_back!($op, base);
            }};
        }
        macro_rules! indexed_address {
            ($op:expr) => {
                r!($op.rn()).wrapping_add(index(r!($op.rm()), $op.a()) << ($op.b() & 7))
            };
        }
        macro_rules! load_indexed {
            ($op:expr, $ty:ty, $convert:expr) => {{
                let Some(bytes) = space.load(indexed_address!($op)) else { reference!() };
                r!($op.rd()) = $convert(<$ty>::from_le_bytes(bytes));
            }};
        }
        macro_rules! store_indexed {
            ($op:expr, $ty:ty) => {{
                if !space.store(indexed_address!($op), (r!($op.rd()) as $ty).to_le_bytes()) {
                    reference!()
                }
            }};
        }
        macro_rules! load_vector {
            ($op:expr, $ty:ty) => {{
                let (base, address) = offset_address!($op);
                let Some(bytes) = space.load(address) else { reference!() };
                v!($op.rd()) = u128::from(<$ty>::from_le_bytes(bytes));
                r!($op.rm()) = written_back!($op, base);
            }};
        }
        macro_rules! store_vector {
            ($op:expr, $ty:ty) => {{
                let (base, address) = offset_address!($op);
                if !space.store(address, (v!($op.rd()) as $ty).to_le_bytes()) {
                    reference!()
                }
                r!($op.rm()) = written_back!($op, base);
            }};
        }
        loop {
            // Past the last word of the page, or out of budget.
            let Some(op) = page.ops.get(idx) else { exit!(idx, Exit::Left) };
            if left == 0 {
                exit!(idx, Exit::Left);
            }
            left -= 1;
            match op.kind() {
                k::Nop => {}
                k::Svc => exit!(idx + 1, Exit::Svc),
                k::AddImm64 => r!(op.rd()) = r!(op.rn()).wrapping_add(op.imm()),
                k::AddImm32 => r!(op.rd()) = u64::from((r!(op.rn()) as u32).wrapping_add(op.imm() as u32)),
                k::AddsImm64 => r!(op.rd()) = self.adds64(r!(op.rn()), op.imm()),
                k::AddsImm32 => r!(op.rd()) = self.adds32(r!(op.rn()) as u32, op.imm() as u32),
                k::SubsImm64 => r!(op.rd()) = self.subs64(r!(op.rn()), op.imm()),
                k::SubsImm32 => r!(op.rd()) = self.subs32(r!(op.rn()) as u32, op.imm() as u32),
                k::Add64 => r!(op.rd()) = r!(op.rn()).wrapping_add(r!(op.rm()) << (op.c() & 63)),
                k::Add32 => r!(op.rd()) = u64::from((r!(op.rn()) as u32).wrapping_add((r!(op.rm()) as u32) << (op.c() & 31))),
                k::Adds64 => r!(op.rd()) = self.adds64(r!(op.rn()), r!(op.rm()) << (op.c() & 63)),
                k::Adds32 => r!(op.rd()) = self.adds32(r!(op.rn()) as u32, (r!(op.rm()) as u32) << (op.c() & 31)),
                k::Sub64 => r!(op.rd()) = r!(op.rn()).wrapping_sub(r!(op.rm()) << (op.c() & 63)),
                k::Sub32 => r!(op.rd()) = u64::from((r!(op.rn()) as u32).wrapping_sub((r!(op.rm()) as u32) << (op.c() & 31))),
                k::Subs64 => r!(op.rd()) = self.subs64(r!(op.rn()), r!(op.rm()) << (op.c() & 63)),
                k::Subs32 => r!(op.rd()) = self.subs32(r!(op.rn()) as u32, (r!(op.rm()) as u32) << (op.c() & 31)),
                k::AddExt64 => r!(op.rd()) = r!(op.rn()).wrapping_add(extend(r!(op.rm()), u32::from(op.a())) << (op.b() & 7)),
                k::SubExt64 => r!(op.rd()) = r!(op.rn()).wrapping_sub(extend(r!(op.rm()), u32::from(op.a())) << (op.b() & 7)),
                k::And64 => r!(op.rd()) = r!(op.rn()) & ((r!(op.rm()) << (op.c() & 63)) ^ op.imm()),
                k::And32 => r!(op.rd()) = u64::from(r!(op.rn()) as u32 & (((r!(op.rm()) as u32) << (op.c() & 31)) ^ op.imm() as u32)),
                k::Orr64 => r!(op.rd()) = r!(op.rn()) | ((r!(op.rm()) << (op.c() & 63)) ^ op.imm()),
                k::Orr32 => r!(op.rd()) = u64::from(r!(op.rn()) as u32 | (((r!(op.rm()) as u32) << (op.c() & 31)) ^ op.imm() as u32)),
                k::Eor64 => r!(op.rd()) = r!(op.rn()) ^ ((r!(op.rm()) << (op.c() & 63)) ^ op.imm()),
                k::Eor32 => r!(op.rd()) = u64::from(r!(op.rn()) as u32 ^ (((r!(op.rm()) as u32) << (op.c() & 31)) ^ op.imm() as u32)),
                k::Ands64 => r!(op.rd()) = self.logic64(r!(op.rn()) & ((r!(op.rm()) << (op.c() & 63)) ^ op.imm())),
                k::Ands32 => r!(op.rd()) = self.logic32(r!(op.rn()) as u32 & (((r!(op.rm()) as u32) << (op.c() & 31)) ^ op.imm() as u32)),
                k::Shifted64 => {
                    let amount = u32::from(op.c() & 63);
                    let b = r!(op.rm());
                    let b = match op.b() {
                        1 => b >> amount,
                        2 => (b as i64 >> amount) as u64,
                        _ => b.rotate_right(amount),
                    } ^ op.imm();
                    let a = r!(op.rn());
                    r!(op.rd()) = match op.a() {
                        0 => a.wrapping_add(b),
                        1 => self.adds64(a, b),
                        2 => a.wrapping_sub(b),
                        3 => self.subs64(a, b),
                        4 => a & b,
                        5 => a | b,
                        6 => a ^ b,
                        _ => self.logic64(a & b),
                    };
                }
                k::Shifted32 => {
                    let amount = u32::from(op.c() & 31);
                    let b = r!(op.rm()) as u32;
                    let b = match op.b() {
                        1 => b >> amount,
                        2 => (b as i32 >> amount) as u32,
                        _ => b.rotate_right(amount),
                    } ^ op.imm() as u32;
                    let a = r!(op.rn()) as u32;
                    r!(op.rd()) = match op.a() {
                        0 => u64::from(a.wrapping_add(b)),
                        1 => self.adds32(a, b),
                        2 => u64::from(a.wrapping_sub(b)),
                        3 => self.subs32(a, b),
                        4 => u64::from(a & b),
                        5 => u64::from(a | b),
                        6 => u64::from(a ^ b),
                        _ => self.logic32(a & b),
                    };
                }
                k::Mov64 => r!(op.rd()) = r!(op.rm()),
                k::Mov32 => r!(op.rd()) = u64::from(r!(op.rm()) as u32),
                k::AndImm64 => r!(op.rd()) = r!(op.rn()) & op.imm(),
                k::AndImm32 => r!(op.rd()) = u64::from(r!(op.rn()) as u32 & op.imm() as u32),
                k::OrrImm64 => r!(op.rd()) = r!(op.rn()) | op.imm(),
                k::OrrImm32 => r!(op.rd()) = u64::from(r!(op.rn()) as u32 | op.imm() as u32),
                k::EorImm64 => r!(op.rd()) = r!(op.rn()) ^ op.imm(),
                k::EorImm32 => r!(op.rd()) = u64::from(r!(op.rn()) as u32 ^ op.imm() as u32),
                k::AndsImm64 => r!(op.rd()) = self.logic64(r!(op.rn()) & op.imm()),
                k::AndsImm32 => r!(op.rd()) = self.logic32(r!(op.rn()) as u32 & op.imm() as u32),
                k::MovImm => r!(op.rd()) = op.imm(),
                k::MovK64 => r!(op.rd()) = (r!(op.rn()) & !(0xffff << (op.a() & 63))) | op.imm(),
                k::MovK32 => r!(op.rd()) = u64::from((r!(op.rn()) as u32 & !(0xffff << (op.a() & 31))) | op.imm() as u32),
                k::Ubfm64 => r!(op.rd()) = ((r!(op.rn()) << (op.a() & 63)) >> (op.b() & 63)) << (op.c() & 63),
                k::Ubfm32 => r!(op.rd()) = u64::from((((r!(op.rn()) as u32) << (op.a() & 31)) >> (op.b() & 31)) << (op.c() & 31)),
                k::Sbfm64 => r!(op.rd()) = ((((r!(op.rn()) << (op.a() & 63)) as i64) >> (op.b() & 63)) as u64) << (op.c() & 63),
                k::Sbfm32 => {
                    r!(op.rd()) = u64::from((((((r!(op.rn()) as u32) << (op.a() & 31)) as i32) >> (op.b() & 31)) as u32) << (op.c() & 31))
                }
                k::Extr64 => r!(op.rd()) = (r!(op.rm()) >> (op.a() & 63)) | (r!(op.rn()) << (op.b() & 63)),
                k::Extr32 => r!(op.rd()) = u64::from(((r!(op.rm()) as u32) >> (op.a() & 31)) | ((r!(op.rn()) as u32) << (op.b() & 31))),
                k::Csel64 => {
                    r!(op.rd()) = if self.holds(op.a()) { r!(op.rn()) } else { (r!(op.rm()) ^ op.imm()).wrapping_add(u64::from(op.b())) };
                }
                k::Csel32 => {
                    let value = if self.holds(op.a()) { r!(op.rn()) } else { (r!(op.rm()) ^ op.imm()).wrapping_add(u64::from(op.b())) };
                    r!(op.rd()) = u64::from(value as u32);
                }
                k::Ccmp64 => {
                    if self.holds(op.a()) {
                        self.subs64(r!(op.rn()), r!(op.rm()).wrapping_add(op.imm()));
                    } else {
                        self.nzcv = op.b();
                    }
                }
                k::Ccmp32 => {
                    if self.holds(op.a()) {
                        self.subs32(r!(op.rn()) as u32, r!(op.rm()).wrapping_add(op.imm()) as u32);
                    } else {
                        self.nzcv = op.b();
                    }
                }
                k::Ccmn64 => {
                    if self.holds(op.a()) {
                        self.adds64(r!(op.rn()), r!(op.rm()).wrapping_add(op.imm()));
                    } else {
                        self.nzcv = op.b();
                    }
                }
                k::Ccmn32 => {
                    if self.holds(op.a()) {
                        self.adds32(r!(op.rn()) as u32, r!(op.rm()).wrapping_add(op.imm()) as u32);
                    } else {
                        self.nzcv = op.b();
                    }
                }
                k::Madd64 => r!(op.rd()) = r!(op.a()).wrapping_add(r!(op.rn()).wrapping_mul(r!(op.rm()))),
                k::Madd32 => {
                    r!(op.rd()) = u64::from((r!(op.a()) as u32).wrapping_add((r!(op.rn()) as u32).wrapping_mul(r!(op.rm()) as u32)))
                }
                k::Msub64 => r!(op.rd()) = r!(op.a()).wrapping_sub(r!(op.rn()).wrapping_mul(r!(op.rm()))),
                k::Msub32 => {
                    r!(op.rd()) = u64::from((r!(op.a()) as u32).wrapping_sub((r!(op.rn()) as u32).wrapping_mul(r!(op.rm()) as u32)))
                }
                k::Smaddl => {
                    r!(op.rd()) = r!(op.a()).wrapping_add((r!(op.rn()) as i32 as i64).wrapping_mul(r!(op.rm()) as i32 as i64) as u64);
                }
                k::Umaddl => r!(op.rd()) = r!(op.a()).wrapping_add(u64::from(r!(op.rn()) as u32) * u64::from(r!(op.rm()) as u32)),
                k::Lslv64 => r!(op.rd()) = r!(op.rn()) << (r!(op.rm()) & 63),
                k::Lslv32 => r!(op.rd()) = u64::from((r!(op.rn()) as u32) << (r!(op.rm()) & 31)),
                k::Lsrv64 => r!(op.rd()) = r!(op.rn()) >> (r!(op.rm()) & 63),
                k::Lsrv32 => r!(op.rd()) = u64::from((r!(op.rn()) as u32) >> (r!(op.rm()) & 31)),
                k::Asrv64 => r!(op.rd()) = ((r!(op.rn()) as i64) >> (r!(op.rm()) & 63)) as u64,
                k::Asrv32 => r!(op.rd()) = u64::from(((r!(op.rn()) as i32) >> (r!(op.rm()) & 31)) as u32),
                k::Adr => r!(op.rd()) = base.wrapping_add((idx as u64) << 2).wrapping_add(op.imm()),
                k::Adrp => r!(op.rd()) = base.wrapping_add(op.imm()),
                k::MrsTp => r!(op.rd()) = self.thread_pointer,
                k::MsrTp => self.thread_pointer = r!(op.rn()),
                k::B => jump!(op.imm()),
                k::Bl => {
                    self.x[30] = base.wrapping_add((idx as u64 + 1) << 2);
                    jump!(op.imm())
                }
                k::Bcond => branch_if!(op, self.holds(op.a())),
                k::Cbz64 => branch_if!(op, r!(op.rn()) == 0),
                k::Cbz32 => branch_if!(op, r!(op.rn()) as u32 == 0),
                k::Cbnz64 => branch_if!(op, r!(op.rn()) != 0),
                k::Cbnz32 => branch_if!(op, r!(op.rn()) as u32 != 0),
                k::Tbz => branch_if!(op, (r!(op.rn()) >> (op.a() & 63)) & 1 == 0),
                k::Tbnz => branch_if!(op, (r!(op.rn()) >> (op.a() & 63)) & 1 != 0),
                k::Br | k::Blr => {
                    let target = r!(op.rn());
                    if op.kind() == k::Blr {
                        self.x[30] = base.wrapping_add((idx as u64 + 1) << 2);
                    }
                    let offset = target.wrapping_sub(base);
                    if offset < 4096 && offset & 3 == 0 {
                        idx = (offset >> 2) as usize;
                        continue;
                    }
                    self.pc = target;
                    return (left, Exit::Left);
                }
                k::Ldr8 => load!(op, u8, u64::from),
                k::Ldr16 => load!(op, u16, u64::from),
                k::Ldr32 => load!(op, u32, u64::from),
                k::Ldr64 => load!(op, u64, u64::from),
                k::Ldrs8x => load!(op, u8, |value| value as i8 as u64),
                k::Ldrs16x => load!(op, u16, |value| value as i16 as u64),
                k::Ldrs32x => load!(op, u32, |value| value as i32 as u64),
                k::Ldrs8w => load!(op, u8, |value| u64::from(value as i8 as u32)),
                k::Ldrs16w => load!(op, u16, |value| u64::from(value as i16 as u32)),
                k::Str8 => store!(op, u8),
                k::Str16 => store!(op, u16),
                k::Str32 => store!(op, u32),
                k::Str64 => store!(op, u64),
                k::Ldr8R => load_indexed!(op, u8, u64::from),
                k::Ldr16R => load_indexed!(op, u16, u64::from),
                k::Ldr32R => load_indexed!(op, u32, u64::from),
                k::Ldr64R => load_indexed!(op, u64, u64::from),
                k::Ldrs8xR => load_indexed!(op, u8, |value| value as i8 as u64),
                k::Ldrs16xR => load_indexed!(op, u16, |value| value as i16 as u64),
                k::Ldrs32xR => load_indexed!(op, u32, |value| value as i32 as u64),
                k::Ldrs8wR => load_indexed!(op, u8, |value| u64::from(value as i8 as u32)),
                k::Ldrs16wR => load_indexed!(op, u16, |value| u64::from(value as i16 as u32)),
                k::Str8R => store_indexed!(op, u8),
                k::Str16R => store_indexed!(op, u16),
                k::Str32R => store_indexed!(op, u32),
                k::Str64R => store_indexed!(op, u64),
                k::LdrV32 => load_vector!(op, u32),
                k::LdrV64 => load_vector!(op, u64),
                k::LdrV128 => load_vector!(op, u128),
                k::StrV32 => store_vector!(op, u32),
                k::StrV64 => store_vector!(op, u64),
                k::StrV128 => store_vector!(op, u128),
                // A pair is one access here; one that crosses pages takes the reference path.
                k::Ldp64 => {
                    let (base, address) = offset_address!(op);
                    let Some(bytes) = space.load(address) else { reference!() };
                    let pair = u128::from_le_bytes(bytes);
                    r!(op.rd()) = pair as u64;
                    r!(op.rm()) = (pair >> 64) as u64;
                    r!(op.a()) = written_back!(op, base);
                }
                k::Ldp32 => {
                    let (base, address) = offset_address!(op);
                    let Some(bytes) = space.load(address) else { reference!() };
                    let pair = u64::from_le_bytes(bytes);
                    r!(op.rd()) = u64::from(pair as u32);
                    r!(op.rm()) = pair >> 32;
                    r!(op.a()) = written_back!(op, base);
                }
                k::Stp64 => {
                    let (base, address) = offset_address!(op);
                    let pair = u128::from(r!(op.rd())) | u128::from(r!(op.rm())) << 64;
                    if !space.store(address, pair.to_le_bytes()) {
                        reference!()
                    }
                    r!(op.a()) = written_back!(op, base);
                }
                k::Stp32 => {
                    let (base, address) = offset_address!(op);
                    let pair = u64::from(r!(op.rd()) as u32) | r!(op.rm()) << 32;
                    if !space.store(address, pair.to_le_bytes()) {
                        reference!()
                    }
                    r!(op.a()) = written_back!(op, base);
                }
                k::Udiv64 => {
                    // Division by zero gives zero.
                    r!(op.rd()) = r!(op.rn()).checked_div(r!(op.rm())).unwrap_or(0);
                }
                k::Udiv32 => {
                    r!(op.rd()) = u64::from((r!(op.rn()) as u32).checked_div(r!(op.rm()) as u32).unwrap_or(0));
                }
                k::Sdiv64 => {
                    let divisor = r!(op.rm()) as i64;
                    r!(op.rd()) = if divisor == 0 { 0 } else { (r!(op.rn()) as i64).wrapping_div(divisor) as u64 };
                }
                k::Sdiv32 => {
                    let divisor = r!(op.rm()) as i32;
                    r!(op.rd()) = if divisor == 0 { 0 } else { u64::from((r!(op.rn()) as i32).wrapping_div(divisor) as u32) };
                }
                k::Clz64 => r!(op.rd()) = u64::from(r!(op.rn()).leading_zeros()),
                k::Clz32 => r!(op.rd()) = u64::from((r!(op.rn()) as u32).leading_zeros()),
                k::Rbit64 => r!(op.rd()) = r!(op.rn()).reverse_bits(),
                k::Rbit32 => r!(op.rd()) = u64::from((r!(op.rn()) as u32).reverse_bits()),
                k::RevW => r!(op.rd()) = u64::from((r!(op.rn()) as u32).swap_bytes()),
                k::Rev32 => r!(op.rd()) = r!(op.rn()).swap_bytes().rotate_right(32),
                k::Rev64 => r!(op.rd()) = r!(op.rn()).swap_bytes(),
                k::Umulh => r!(op.rd()) = ((u128::from(r!(op.rn())) * u128::from(r!(op.rm()))) >> 64) as u64,
                k::Smulh => r!(op.rd()) = ((i128::from(r!(op.rn()) as i64) * i128::from(r!(op.rm()) as i64)) >> 64) as u64,
                k::Bfm64 => r!(op.rd()) = (r!(op.rm()) & !op.imm()) | (r!(op.rn()).rotate_right(u32::from(op.a())) & op.imm()),
                k::Bfm32 => {
                    let replaced = op.imm() as u32;
                    r!(op.rd()) =
                        u64::from((r!(op.rm()) as u32 & !replaced) | ((r!(op.rn()) as u32).rotate_right(u32::from(op.a())) & replaced));
                }
                k::Extended64 => {
                    let b = extend(r!(op.rm()), u32::from(op.a())) << (op.b() & 7);
                    let a = r!(op.rn());
                    r!(op.rd()) = match op.c() {
                        0 => a.wrapping_add(b),
                        1 => self.adds64(a, b),
                        2 => a.wrapping_sub(b),
                        _ => self.subs64(a, b),
                    };
                }
                k::Extended32 => {
                    let b = (extend(r!(op.rm()), u32::from(op.a())) << (op.b() & 7)) as u32;
                    let a = r!(op.rn()) as u32;
                    r!(op.rd()) = match op.c() {
                        0 => u64::from(a.wrapping_add(b)),
                        1 => self.adds32(a, b),
                        2 => u64::from(a.wrapping_sub(b)),
                        _ => self.subs32(a, b),
                    };
                }
                k::LdrLit64 => {
                    let address = base.wrapping_add((idx as u64).wrapping_add(op.imm()) << 2);
                    let Some(bytes) = space.load(address) else { reference!() };
                    r!(op.rd()) = u64::from_le_bytes(bytes);
                }
                k::LdrLit32 => {
                    let address = base.wrapping_add((idx as u64).wrapping_add(op.imm()) << 2);
                    let Some(bytes) = space.load(address) else { reference!() };
                    r!(op.rd()) = u64::from(u32::from_le_bytes(bytes));
                }
                k::LdrV32R => {
                    let Some(bytes) = space.load(indexed_address!(op)) else { reference!() };
                    v!(op.rd()) = u128::from(u32::from_le_bytes(bytes));
                }
                k::LdrV64R => {
                    let Some(bytes) = space.load(indexed_address!(op)) else { reference!() };
                    v!(op.rd()) = u128::from(u64::from_le_bytes(bytes));
                }
                k::LdrV128R => {
                    let Some(bytes) = space.load(indexed_address!(op)) else { reference!() };
                    v!(op.rd()) = u128::from_le_bytes(bytes);
                }
                k::StrV32R => {
                    if !space.store(indexed_address!(op), (v!(op.rd()) as u32).to_le_bytes()) {
                        reference!()
                    }
                }
                k::StrV64R => {
                    if !space.store(indexed_address!(op), (v!(op.rd()) as u64).to_le_bytes()) {
                        reference!()
                    }
                }
                k::StrV128R => {
                    if !space.store(indexed_address!(op), v!(op.rd()).to_le_bytes()) {
                        reference!()
                    }
                }
                k::LdpV64 => {
                    let (base, address) = offset_address!(op);
                    let Some(bytes) = space.load(address) else { reference!() };
                    let pair = u128::from_le_bytes(bytes);
                    v!(op.rd()) = u128::from(pair as u64);
                    v!(op.rm()) = pair >> 64;
                    r!(op.a()) = written_back!(op, base);
                }
                k::StpV64 => {
                    let (base, address) = offset_address!(op);
                    let pair = u128::from(v!(op.rd()) as u64) | v!(op.rm()) << 64;
                    if !space.store(address, pair.to_le_bytes()) {
                        reference!()
                    }
                    r!(op.a()) = written_back!(op, base);
                }
                // Two accesses: taken here only inside one page, where the second cannot fail after the first.
                k::LdpV128 => {
                    let (base, address) = offset_address!(op);
                    if address & 4095 > 4096 - 32 {
                        reference!()
                    }
                    let (Some(low), Some(high)) = (space.load(address), space.load(address.wrapping_add(16))) else { reference!() };
                    v!(op.rd()) = u128::from_le_bytes(low);
                    v!(op.rm()) = u128::from_le_bytes(high);
                    r!(op.a()) = written_back!(op, base);
                }
                k::StpV128 => {
                    let (base, address) = offset_address!(op);
                    if address & 4095 > 4096 - 32 || !space.store(address, v!(op.rd()).to_le_bytes()) {
                        reference!()
                    }
                    if !space.store(address.wrapping_add(16), v!(op.rm()).to_le_bytes()) {
                        reference!()
                    }
                    r!(op.a()) = written_back!(op, base);
                }
                k::Ldar64 | k::Ldxr64 => {
                    let address = r!(op.rn());
                    if address & 7 != 0 {
                        reference!()
                    }
                    let Some(bytes) = space.load(address) else { reference!() };
                    r!(op.rd()) = u64::from_le_bytes(bytes);
                    if op.kind() == k::Ldxr64 {
                        self.reservation = Some((address, 8, space.epoch()));
                    }
                }
                k::Ldar32 | k::Ldxr32 => {
                    let address = r!(op.rn());
                    if address & 3 != 0 {
                        reference!()
                    }
                    let Some(bytes) = space.load(address) else { reference!() };
                    r!(op.rd()) = u64::from(u32::from_le_bytes(bytes));
                    if op.kind() == k::Ldxr32 {
                        self.reservation = Some((address, 4, space.epoch()));
                    }
                }
                k::Stlr64 => {
                    let address = r!(op.rn());
                    if address & 7 != 0 || !space.store(address, r!(op.rd()).to_le_bytes()) {
                        reference!()
                    }
                }
                k::Stlr32 => {
                    let address = r!(op.rn());
                    if address & 3 != 0 || !space.store(address, (r!(op.rd()) as u32).to_le_bytes()) {
                        reference!()
                    }
                }
                // The reservation is given up only once the store is known to happen here.
                k::Stxr64 => {
                    let address = r!(op.rn());
                    let held = self.reservation == Some((address, 8, space.epoch()));
                    if held && (address & 7 != 0 || !space.store(address, r!(op.rd()).to_le_bytes())) {
                        reference!()
                    }
                    self.reservation = None;
                    r!(op.rm()) = u64::from(!held);
                }
                k::Stxr32 => {
                    let address = r!(op.rn());
                    let held = self.reservation == Some((address, 4, space.epoch()));
                    if held && (address & 3 != 0 || !space.store(address, (r!(op.rd()) as u32).to_le_bytes())) {
                        reference!()
                    }
                    self.reservation = None;
                    r!(op.rm()) = u64::from(!held);
                }
                k::Undecoded | k::Slow => reference!(),
            }
            idx += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                // Anywhere in the data pages, the gap after them and the read-only page.
                0 | 1 => DATA + (value >> 8) % (5 * 4096),
                2 => DATA + (((value >> 8) % (5 * 4096)) & !7),
                // Around a page boundary, for accesses that cross it.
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

    /// `ins` at `pc` through `step` and through `run`, from the same registers and memory.
    fn compare(random: &mut Random, base: &Memory, cpu: &Cpu, ins: u32) {
        let mut cpu = cpu.clone();
        let (mut expected_memory, mut memory) = (base.fork(), base.fork());
        for memory in [&mut expected_memory, &mut memory] {
            memory.protect(cpu.pc & !4095, 4096, 7).unwrap();
            memory.write(cpu.pc, 4, u64::from(ins)).unwrap();
            memory.protect(cpu.pc & !4095, 4096, 5).unwrap();
        }
        // An access through `Memory` arms a page for the fast path, and a write gives this copy its
        // own pages: without both, every load and store here would only take the reference path.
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
            // Encodings with many fixed bits, which random words rarely or never hit: (fixed bits, their mask).
            const RARE: [(u32, u32); 27] = [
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
            ];
            if compared % 4 == 0 {
                let (fixed, mask) = RARE[(compared / 4) % RARE.len()];
                ins = ins & !mask | fixed;
                // EXTR and BFM need N equal to sf.
                if fixed == 0x13800000 || fixed == 0x33000000 {
                    ins = ins & !(1 << 22) | (ins >> 31) << 22;
                }
            }
            // Random words rarely have small immediates or short branches; clear some fields.
            let shape = random.next();
            if shape & 3 == 0 {
                ins &= !(0x3ffc00 & (shape >> 8) as u32);
            }
            if shape & 12 == 0 {
                ins &= !(0x00ff_f000 & (shape >> 32) as u32);
            }
            let kind = decode(ins).kind;
            // The reference path is compared with itself only now and then.
            if kind == k::Slow && shape & 0xf0 != 0 {
                continue;
            }
            *seen.entry(kind).or_insert(0u32) += 1;
            compared += 1;
            // At the start, the middle and the last word of the page.
            let pc = CODE + [0, 0x7fc, 0xffc, ((shape >> 40) % 1024) * 4][(shape >> 16) as usize & 3];
            let before = FALLBACKS.with(Cell::get);
            compare(&mut random, &base, &Cpu::new(pc, 0), ins);
            if (k::Ldr8..=k::Stp32).contains(&kind) || kind >= k::LdrLit64 {
                accesses += 1;
                fallbacks += FALLBACKS.with(Cell::get) - before;
            }
        }
        // Loads and stores ran on the fast path (when in range) and on the reference path (when not).
        assert!(fallbacks > accesses / 10 && fallbacks < accesses * 9 / 10, "{fallbacks} of {accesses} accesses took the reference path");
        // Every specialized kind was exercised, not only the common ones.
        for kind in Kind::ALL.iter().filter(|kind| **kind >= k::Nop) {
            assert!(seen.get(kind).copied().unwrap_or(0) >= 20, "{kind:?} ran {:?} times", seen.get(kind));
        }
    }

    #[test]
    fn every_bitfield_move_matches_the_reference_interpreter() {
        let mut random = Random(0x2545f4914f6cdd1d);
        let base = memory(&mut random);
        for wide in [false, true] {
            let bits = if wide { 64 } else { 32 };
            for (r, s, signed) in (0..bits).flat_map(|r| (0..bits).flat_map(move |s| [(r, s, false), (r, s, true)])) {
                // SBFM/UBFM x1, x2, #r, #s, and the 32-bit forms.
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
        // movz x1, #7; svc #0 on the following page.
        memory.map(CODE + 4096, 4096, 5, &[0xd28000e1u32.to_le_bytes(), 0xd4000001u32.to_le_bytes()].concat()).unwrap();
        let mut reference_memory = memory.fork();
        let mut reference = Cpu::new(CODE, 0);
        let mut steps = 0;
        while !{
            steps += 1;
            reference.step(&mut reference_memory).unwrap()
        } {}
        assert_eq!((steps, reference.x[0]), (17, 5));
        // In one run, and in every split of it into two budgets.
        for first in 0..=17 {
            let mut cpu = Cpu::new(CODE, 0);
            let (count, result) = cpu.run(&mut memory, first);
            assert_eq!((count, result), (first, Ok(first == 17)), "first {first}");
            if first < 17 {
                assert_eq!(cpu.run(&mut memory, 100), (17 - first, Ok(true)), "first {first}");
            }
            assert_eq!(state(&cpu), state(&reference), "first {first}");
            // Past the system call: a branch out of the page, one instruction and another call.
            assert_eq!(cpu.run(&mut memory, 100), (3, Ok(true)));
            assert_eq!((cpu.x[1], cpu.pc), (7, CODE + 4096 + 8));
        }
        // A misaligned or unmapped target is counted and reported at the target.
        let mut cpu = Cpu::new(CODE + 2, 0);
        assert_eq!(cpu.run(&mut memory, 9), (1, Err(Error::MemoryFault { address: CODE + 2, access: Access::Execute })));
        let mut cpu = Cpu::new(CODE + 3 * 4096, 0);
        assert_eq!(cpu.run(&mut memory, 9), (1, Err(Error::MemoryFault { address: CODE + 3 * 4096, access: Access::Execute })));
        assert_eq!(cpu.run(&mut memory, 0), (0, Ok(false)));
    }

    #[test]
    fn exclusive_stores_succeed_once_per_reservation() {
        // ldxr x1, [x0]; add x1, x1, #1; stxr w2, x1, [x0]; stxr w3, x1, [x0]; svc #0
        let program = [0xc85f7c01u32, 0x91000421, 0xc8027c01, 0xc8037c01, 0xd4000001];
        let mut memory = Memory::new(8 * 4096);
        memory.map(CODE, 4096, 5, &program.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        memory.map(DATA, 4096, 6, &41u64.to_le_bytes()).unwrap();
        let mut reference_memory = memory.fork();
        let mut reference = Cpu::new(CODE, 0);
        reference.x[0] = DATA;
        while !reference.step(&mut reference_memory).unwrap() {}
        assert_eq!((reference.x[2], reference.x[3], reference_memory.read(DATA, 8, Access::Read)), (0, 1, Ok(42)));
        // Twice: the first pass decodes and arms the page through the reference path, the second is all fast.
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
        // A write to executable memory: the cached word and its decoding are stale.
        memory.write(0x1000, 4, MOVZ_X0_2).unwrap();
        assert_eq!(run(&mut cpu, &mut memory), Ok(2));
        // Unmapped and mapped again with other contents at the same address.
        memory.unmap(0x1000, 4096).unwrap();
        memory.map(0x1000, 4096, 7, &MOVZ_X0_1.to_le_bytes()).unwrap();
        assert_eq!(run(&mut cpu, &mut memory), Ok(1));
        // No longer executable: fetching faults although the page was cached.
        memory.protect(0x1000, 4096, 6).unwrap();
        assert_eq!(run(&mut cpu, &mut memory), Err(Error::MemoryFault { address: 0x1000, access: Access::Execute }));
        // A fork's CPU starts from the parent's cache and still sees the child's own pages.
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
        // str w1, [x2]; movz x0, #1; svc #0 — the store replaces the movz with movz x0, #2.
        let program = [0xb9000041u32, 0xd2800020, 0xd4000001];
        memory.map(CODE, 4096, 7, &program.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        let mut cpu = Cpu::new(CODE, 0);
        // Decode the page first, so the stale decoding exists.
        cpu.pc = CODE + 4;
        assert_eq!(cpu.run(&mut memory, 2), (2, Ok(true)));
        assert_eq!(cpu.x[0], 1);
        (cpu.pc, cpu.x[1], cpu.x[2]) = (CODE, 0xd2800040, CODE + 4);
        assert_eq!(cpu.run(&mut memory, 10), (3, Ok(true)));
        assert_eq!(cpu.x[0], 2);
    }
}
