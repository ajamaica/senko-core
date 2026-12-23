use crate::{Access, Error, memory::Memory};

mod decoded;

/// Register slot that always reads zero (XZR/WZR). Nothing writes it.
pub(crate) const ZR: usize = 31;
/// Register slot of the stack pointer.
pub(crate) const SP: usize = 32;
/// Register slot that takes writes to the zero register in pre-decoded code. Nothing reads it.
pub(crate) const SINK: usize = 33;

#[derive(Clone)]
#[repr(C)]
pub(crate) struct Cpu {
    /// x0..x30 in slots 0..=30, then `ZR`, `SP` and `SINK`. An instruction's register number 31
    /// means the zero register or the stack pointer depending on the instruction, so pre-decoded
    /// code names a slot instead. Sized to a power of two so a masked index needs no bounds check.
    /// Kept first under `#[repr(C)]` so every handler indexes `[x0, reg, lsl #3]` with zero offset.
    pub x: [u64; 64],
    pub pc: u64,
    flag_a: u64,
    flag_b: u64,
    pub thread_pointer: u64,
    /// The condition flags as in an instruction's nzcv field: N is 8, Z 4, C 2 and V 1. One
    /// byte, so that the loop in `decoded` reads and writes them in one access.
    nzcv: u8,
    /// Deferred flag producer: 0 = materialized in `nzcv`, 1 = Sub64, 2 = Sub32, 3 = Add64,
    /// 4 = Add32, 5 = Logic64, 6 = Logic32.
    flag_kind: u8,
    /// Exit reason written only when a tail-call handler exits back to `Cpu::run`.
    run_exit: u8,
    pub fpcr: u32,
    pub fpsr: u32,
    pub vectors: [u128; 32],
    reservation: Option<(u64, usize, u64)>,
    code: decoded::CodeCache,
}
impl Default for Cpu {
    fn default() -> Self {
        Self {
            x: [0; 64],
            pc: 0,
            flag_a: 0,
            flag_b: 0,
            thread_pointer: 0,
            nzcv: 0,
            flag_kind: 0,
            run_exit: 0,
            fpcr: 0,
            fpsr: 0,
            vectors: [0; 32],
            reservation: None,
            code: decoded::CodeCache::default(),
        }
    }
}

fn signed(value: u64, bits: u32) -> u64 {
    ((value << (64 - bits)) as i64 >> (64 - bits)) as u64
}

fn mask(bits: u32) -> u64 {
    if bits == 64 { u64::MAX } else { (1u64 << bits) - 1 }
}
fn ror(value: u64, shift: u32, bits: u32) -> u64 {
    let shift = shift % bits;
    if shift == 0 { value & mask(bits) } else { ((value >> shift) | (value << (bits - shift))) & mask(bits) }
}
fn bitmasks(ins: u32, immediate: bool) -> Option<(u64, u64)> {
    let n = (ins >> 22) & 1;
    let s = (ins >> 10) & 63;
    let r = (ins >> 16) & 63;
    let encoding = (n << 6) | (!s & 63);
    let len = 31u32.saturating_sub(encoding.leading_zeros());
    if encoding == 0 || len < 1 || (ins >> 31 == 0 && n != 0) {
        return None;
    }
    let bits = 1 << len;
    let levels = bits - 1;
    let s = s & levels;
    let r = r & levels;
    if immediate && s == levels {
        return None;
    }
    let element = ror(mask(s + 1), r, bits);
    let top = mask(((s.wrapping_sub(r)) & levels) + 1);
    // Replicate each `bits`-wide element across 64 bits: a multiply by 0x..0101 in that width.
    let ones = u64::MAX / mask(bits);
    Some((element.wrapping_mul(ones), top.wrapping_mul(ones)))
}
fn extend(value: u64, option: u32) -> u64 {
    let bits = 8 << (option & 3);
    if option & 4 != 0 { signed(value, bits) } else { value & mask(bits) }
}
/// Which `Cpu::step` arm decodes `ins`: the conditions in their original order, so the first
/// match wins exactly as in the if/else chain. Depends only on the instruction word.
pub(crate) fn classify(ins: u32) -> u8 {
    if ins & 0x3b000000 == 0x39000000 || ins & 0x3b000000 == 0x38000000 {
        return 0;
    }
    if ins & 0x3a000000 == 0x28000000 {
        return 1;
    }
    if ins & 0x1f000000 == 0x11000000 {
        return 2;
    }
    if ins & 0xff000010 == 0x54000000 {
        return 3;
    }
    if ins & 0x7c000000 == 0x14000000 {
        return 4;
    }
    if ins & 0x7e000000 == 0x34000000 {
        return 5;
    }
    if ins & 0x1f200000 == 0x0b000000 {
        return 6;
    }
    if ins & 0x1f000000 == 0x0a000000 {
        return 7;
    }
    if ins & 0x7fe0ffe0 == 0x2a0003e0 {
        return 8;
    }
    if matches!(ins & 0xfffffc1f, 0xd61f0000 | 0xd63f0000 | 0xd65f0000) {
        return 9;
    }
    if ins & 0x1f000000 == 0x10000000 {
        return 10;
    }
    if ins & 0x7e000000 == 0x36000000 {
        return 11;
    }
    if ins & 0x1f800000 == 0x12800000 {
        return 12;
    }
    if ins & 0x1f800000 == 0x13000000 {
        return 13;
    }
    if ins & 0x1f800000 == 0x12000000 {
        return 14;
    }
    if ins & 0x1fe0fc00 == 0x1a000000 {
        return 15;
    }
    if ins & 0x1fe00000 == 0x1a800000 {
        return 16;
    }
    if ins & 0x1fe00000 == 0x1a400000 {
        return 17;
    }
    if ins & 0x1f200000 == 0x0b200000 {
        return 18;
    }
    if ins & 0x1f800000 == 0x13800000 {
        return 19;
    }
    if ins & 0x7f000000 == 0x1b000000 {
        return 20;
    }
    if ins & 0x7fe0fc00 == 0x1ac00800 || ins & 0x7fe0fc00 == 0x1ac00c00 {
        return 21;
    }
    if ins & 0x7fe0f000 == 0x1ac02000 {
        return 22;
    }
    if ins & 0x7ffff000 == 0x5ac00000 {
        return 23;
    }
    if ins & 0x7ffffc00 == 0x5ac01000 {
        return 24;
    }
    // Exclusives and acquire/release: o2:L:o1 other than the LSE compare-and-swap forms (o2 = o1 = 1).
    // The should-be-one Rs/Rt2 fields are ignored, as hardware does.
    if ins & 0x3f000000 == 0x08000000 && ins & 0x00a00000 != 0x00a00000 {
        return 25;
    }
    if ins & 0x3b000000 == 0x18000000 {
        return 26;
    }
    if ins == 0xd4000001 {
        return 27;
    }
    if ins & 0xfffff01f == 0xd503201f {
        return 28;
    }
    if matches!(ins & 0xfffff0ff, 0xd50330bf | 0xd503309f) || ins == 0xd5033fdf {
        return 29;
    }
    if matches!(ins & 0xfffffc00, 0x1e260000 | 0x1e270000 | 0x9e660000 | 0x9e670000 | 0x9eae0000 | 0x9eaf0000) {
        return 30;
    }
    if ins & 0x9f20fc00 == 0x0e201c00 {
        return 31;
    }
    if matches!(ins & 0x9f20fc00, 0x0e20a400 | 0x0e20ac00 | 0x0e20bc00) {
        return 32;
    }
    if ins & 0xbfe08400 == 0x2e000000 {
        return 33;
    }
    if matches!(ins & 0x9f20fc00, 0x0e200000 | 0x0e201000 | 0x0e202000 | 0x0e203000) {
        return 34;
    }
    if matches!(ins & 0xbf3ffc00, 0x0e200800 | 0x2e200800 | 0x0e201800) {
        return 35;
    }
    if matches!(ins & 0x9f3ffc00, 0x0e30a800 | 0x0e31a800) {
        return 36;
    }
    if ins & 0xbf3ffc00 == 0x0e31b800 {
        return 37;
    }
    if matches!(ins & 0xbf3ffc00, 0x0e209800 | 0x0e208800 | 0x2e208800 | 0x2e209800 | 0x0e20a800)
        || matches!(ins & 0xfffffc00, 0x5ee09800 | 0x5ee08800 | 0x7ee08800 | 0x7ee09800 | 0x5ee0a800)
    {
        return 38;
    }
    if ins & 0x9f3ffc00 == 0x0e20b800 {
        return 39;
    }
    if ins & 0xbfbffc00 == 0x2e205800 {
        return 40;
    }
    if ins & 0xbffffc00 == 0x0e205800 {
        return 41;
    }
    if matches!(ins & 0xffbffc00, 0x1e214000 | 0x1e20c000) {
        return 42;
    }
    if ins & 0xdfe0fc00 == 0x5ee08400 {
        return 43;
    }
    if ins & 0xffe0fc00 == 0x5e000400 {
        return 44;
    }
    if ins & 0xbfe0fc00 == 0x0e000400 {
        return 45;
    }
    if ins & 0xbf200000 == 0x0c000000 {
        return 46;
    }
    if ins & 0xbf60f000 == 0x0d40c000 {
        return 47;
    }
    if ins & 0xbfe08c00 == 0x0e000000 {
        return 48;
    }
    if ins & 0xfffffc00 == 0x5ef1b800 {
        return 49;
    }
    if ins & 0xdfbffc00 == 0x5ea1b800 {
        return 50;
    }
    if ins & 0x9f80fc00 == 0x0f00a400 && ins & 0x00780000 != 0 {
        return 51;
    }
    if ins & 0xbf80fc00 == 0x0f008400 && ins & 0x00780000 != 0 {
        return 52;
    }
    if ins & 0xffa00c00 == 0x1e200c00 {
        return 53;
    }
    if matches!(ins & 0xbf80fc00, 0x2f005400 | 0x2f004400 | 0x3f005400 | 0x3f004400) && ins & 0x00780000 != 0 {
        return 54;
    }
    if matches!(ins & 0x9f80fc00, 0x0f005400 | 0x0f000400 | 0x0f001400) && ins & 0x00780000 != 0 {
        return 55;
    }
    if matches!(ins & 0xdf80fc00, 0x5f000400) && (ins >> 16) & 127 >= 64 {
        return 56;
    }
    if ins & 0xff80fc00 == 0x5f005400 && (ins >> 16) & 127 >= 64 {
        return 57;
    }
    if matches!(ins & 0x9f20fc00, 0x0e200c00 | 0x0e202c00 | 0x1e200c00 | 0x1e202c00) {
        return 58;
    }
    if matches!(ins & 0x9f20fc00, 0x0e208400 | 0x0e208c00 | 0x0e203400 | 0x0e203c00) {
        return 59;
    }
    if ins & 0x9f20fc00 == 0x0e204400 {
        return 60;
    }
    if ins & 0xdfbffc00 == 0x5e21d800 || ins & 0x7f3efc00 == 0x1e220000 {
        return 61;
    }
    if ins & 0xbf3ffc00 == 0x0e212800 {
        return 62;
    }
    if ins & 0x7f26fc00 == 0x1e200000 || ins & 0x7f3efc00 == 0x1e240000 {
        return 63;
    }
    if ins & 0xffbc7c00 == 0x1e244000 {
        return 64;
    }
    if matches!(ins & 0xfffffc00, 0x1e22c000 | 0x1e624000) {
        return 65;
    }
    if ins & 0xbf208c00 == 0x0e000800 {
        return 66;
    }
    if ins & 0xdf80fc00 == 0x5f00e400 {
        return 67;
    }
    if matches!(ins & 0xffa0fc00, 0x1e204800 | 0x1e205800 | 0x1e206800 | 0x1e207800) {
        return 68;
    }
    if ins & 0xffbffc00 == 0x1e21c000 {
        return 69;
    }
    if ins & 0xff800000 == 0x1f000000 {
        return 70;
    }
    if matches!(ins & 0xffa0fc00, 0x1e201800 | 0x1e202800 | 0x1e203800) {
        return 71;
    }
    if ins & 0xffa0fc00 == 0x1e200800 {
        return 72;
    }
    if ins & 0x7f3e0000 == 0x1e020000 && ins & (1 << 21) == 0 {
        return 73;
    }
    if ins & 0xffa01fe0 == 0x1e201000 {
        return 74;
    }
    if ins & 0xffa0fc07 == 0x1e202000 || ins & 0xffa00c00 == 0x1e200400 {
        return 75;
    }
    if matches!(ins & 0xfffffc00, 0x1e204000 | 0x1e604000) {
        return 76;
    }
    if ins & 0xffffffe0 == 0xd53b4200 {
        return 77;
    }
    if ins & 0xffffffe0 == 0xd51b4200 {
        return 78;
    }
    if ins & 0xffffffe0 == 0xd53b4400 {
        return 79;
    }
    if ins & 0xffffffe0 == 0xd53b4420 {
        return 80;
    }
    if ins & 0xffffffe0 == 0xd51b4400 {
        return 81;
    }
    if ins & 0xffffffe0 == 0xd51b4420 {
        return 82;
    }
    if ins & 0xffffffe0 == 0xd53b00e0 {
        return 83;
    }
    if ins & 0x9ff80c00 == 0x0f000400 {
        return 84;
    }
    if ins & 0xffe08400 == 0x6e000400 || ins & 0xffe0fc00 == 0x4e001c00 {
        return 85;
    }
    if ins & 0xbfe0fc00 == 0x0e000c00 {
        return 86;
    }
    if ins & 0xbfe0fc00 == 0x0e003c00 {
        return 87;
    }
    if ins & 0xffffffe0 == 0xd53bd040 {
        return 88;
    }
    if ins & 0xffffffe0 == 0xd51bd040 {
        return 89;
    }
    if ins & 0xbfbffc00 == 0x0ea0f800 || ins & 0xbfbffc00 == 0x2ea0f800 {
        return 90;
    }
    if ins & 0xffa0fc00 == 0x7ea0d400 {
        return 91;
    }
    if crate::vector_float::decodes(ins) {
        return 92;
    }
    if crate::vector_integer::decodes(ins) {
        return 93;
    }
    if ins & 0x7fe0e000 == 0x1ac04000 && ((ins >> 10) & 3 == 3) == (ins >> 31 != 0) {
        return 102;
    }
    if ins & 0xffffffe0 == 0xd53b0020 {
        return 94;
    }
    if matches!(ins & 0xffffffe0, 0xd50b7520 | 0xd50b7a20 | 0xd50b7b20 | 0xd50b7c20 | 0xd50b7d20 | 0xd50b7e20) {
        return 95;
    }
    if ins & 0xfffff0ff == 0xd503305f {
        return 96;
    }
    if ins & 0xbf9f0000 == 0x0d000000 || ins & 0xbf800000 == 0x0d800000 {
        return 97;
    }
    if ins & 0xffa0fc00 == 0x1e208800 {
        return 98;
    }
    if ins & 0x7fbe0000 == 0x1e180000 {
        return 99;
    }
    if ins & 0xbfe0fc00 == 0x0e002c00 {
        return 100;
    }
    if crate::crypto::decodes(ins) {
        return 103;
    }
    101
}

impl Cpu {
    pub fn new(pc: u64, sp: u64) -> Self {
        let mut cpu = Self { pc, ..Self::default() };
        cpu.x[SP] = sp;
        cpu
    }
    pub fn sp(&self) -> u64 {
        self.x[SP]
    }
    pub fn set_sp(&mut self, value: u64) {
        self.x[SP] = value;
    }
    #[inline(always)]
    fn compute_nzcv(kind: u8, a: u64, b: u64, cached: u8) -> u8 {
        match kind {
            0 => cached,
            1 => {
                let value = a.wrapping_sub(b);
                u8::from((value as i64) < 0) << 3
                    | u8::from(value == 0) << 2
                    | u8::from(a >= b) << 1
                    | u8::from((a as i64).overflowing_sub(b as i64).1)
            }
            2 => {
                let (a, b) = (a as u32, b as u32);
                let value = a.wrapping_sub(b);
                u8::from((value as i32) < 0) << 3
                    | u8::from(value == 0) << 2
                    | u8::from(a >= b) << 1
                    | u8::from((a as i32).overflowing_sub(b as i32).1)
            }
            3 => {
                let (value, carry) = a.overflowing_add(b);
                u8::from((value as i64) < 0) << 3
                    | u8::from(value == 0) << 2
                    | u8::from(carry) << 1
                    | u8::from((a as i64).overflowing_add(b as i64).1)
            }
            4 => {
                let (a, b) = (a as u32, b as u32);
                let (value, carry) = a.overflowing_add(b);
                u8::from((value as i32) < 0) << 3
                    | u8::from(value == 0) << 2
                    | u8::from(carry) << 1
                    | u8::from((a as i32).overflowing_add(b as i32).1)
            }
            5 => u8::from((a as i64) < 0) << 3 | u8::from(a == 0) << 2,
            _ => {
                let v = a as u32;
                u8::from((v as i32) < 0) << 3 | u8::from(v == 0) << 2
            }
        }
    }
    #[inline(always)]
    fn materialize_flags(&mut self) {
        if self.flag_kind != 0 {
            self.nzcv = Self::compute_nzcv(self.flag_kind, self.flag_a, self.flag_b, self.nzcv);
            self.flag_kind = 0;
        }
    }
    pub fn pstate(&self) -> u64 {
        u64::from(Self::compute_nzcv(self.flag_kind, self.flag_a, self.flag_b, self.nzcv)) << 28
    }
    pub fn set_pstate(&mut self, value: u64) {
        self.nzcv = (value >> 28) as u8 & 15;
        self.flag_kind = 0;
        self.reservation = None;
    }
    fn reg(&self, index: usize) -> u64 {
        // Slot 31 is `ZR`.
        self.x[index & 31]
    }
    fn base(&self, index: usize) -> u64 {
        self.x[if index == 31 { SP } else { index & 31 }]
    }
    fn put(&mut self, index: usize, value: u64, wide: bool) {
        if index != 31 {
            self.x[index] = if wide { value } else { value & 0xffff_ffff };
        }
    }
    fn condition(&self, condition: u32) -> bool {
        let (n, z, c, v) = (self.nzcv & 8 != 0, self.nzcv & 4 != 0, self.nzcv & 2 != 0, self.nzcv & 1 != 0);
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
        if condition & 1 != 0 && condition != 15 { !result } else { result }
    }
    fn arithmetic(&mut self, a: u64, b: u64, wide: bool, subtract: bool, flags: bool) -> u64 {
        let mask = if wide { u64::MAX } else { u32::MAX as u64 };
        let sign = if wide { 1 << 63 } else { 1 << 31 };
        let (a, b) = (a & mask, b & mask);
        let value = if subtract { a.wrapping_sub(b) } else { a.wrapping_add(b) } & mask;
        if flags {
            let carry = if subtract { a >= b } else { (a as u128 + b as u128) > mask as u128 };
            let overflow = if subtract { (a ^ b) & (a ^ value) & sign != 0 } else { !(a ^ b) & (a ^ value) & sign != 0 };
            self.set_flags(value & sign != 0, value == 0, carry, overflow);
        }
        value
    }

    #[inline(always)]
    fn set_flags(&mut self, n: bool, z: bool, c: bool, v: bool) {
        self.nzcv = u8::from(n) << 3 | u8::from(z) << 2 | u8::from(c) << 1 | u8::from(v);
        self.flag_kind = 0;
    }
    fn logical_flags(&mut self, value: u64, wide: bool) {
        let bits = if wide { 64 } else { 32 };
        self.set_flags(value & (1 << (bits - 1)) != 0, value & mask(bits) == 0, false, false);
    }
    fn put_base(&mut self, index: usize, value: u64) {
        self.x[if index == 31 { SP } else { index & 31 }] = value;
    }
    #[inline]
    fn transfer(&mut self, memory: &mut Memory, address: u64, rt: usize, size: usize, opc: u32, vector: bool) -> Result<(), Error> {
        if vector {
            if opc & 1 == 0 {
                memory.write_vector(address, size, self.vectors[rt])?;
            } else {
                self.vectors[rt] = memory.read_vector(address, size)?;
            }
        } else {
            match opc {
                0 => memory.write(address, size, self.reg(rt))?,
                1 => {
                    let v = memory.read(address, size, Access::Read)?;
                    self.put(rt, v, size == 8);
                }
                2 if size == 8 => {}
                2 | 3 => {
                    let v = memory.read(address, size, Access::Read)?;
                    self.put(rt, signed(v, (size * 8) as u32), opc == 2);
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    }
    /// Interpret the one instruction at `pc` without the pre-decoded cache: the reference for
    /// `run`, and how code on pages that cannot be cached (shared or file-synchronized) executes.
    /// Returns true for SVC #0. Instruction bytes are read as data, never executed by the host.
    pub fn step(&mut self, memory: &mut Memory) -> Result<bool, Error> {
        let pc = self.pc;
        if pc & 3 != 0 {
            return Err(Error::MemoryFault { address: pc, access: Access::Execute });
        }
        let ins = memory.read(pc, 4, Access::Execute)? as u32;
        self.execute(memory, pc, ins, classify(ins))
    }
    /// Interpret `ins`, the word at `pc`, whose `classify` result is `class`. On success `self.pc`
    /// is the next instruction; on an error it is left alone.
    #[inline(never)]
    fn execute(&mut self, memory: &mut Memory, pc: u64, ins: u32, class: u8) -> Result<bool, Error> {
        self.materialize_flags();
        let unsupported = || Error::UnsupportedInstruction { pc, instruction: ins };
        let rd = (ins & 31) as usize;
        let rn = ((ins >> 5) & 31) as usize;
        let rm = ((ins >> 16) & 31) as usize;
        let wide = ins >> 31 != 0;
        let mut next = pc.wrapping_add(4);

        // `classify` tests the hot integer, branch and load/store encodings first. When this order
        // was introduced it was checked over all 2^32 words: each reaches the same arm as in the
        // previous encoding-table order. Keep overlapping patterns in place (logical shifted-register
        // before the MOV alias) when moving conditions; arm numbers follow the condition order.
        match class {
            0 => {
                let vector = ins & (1 << 26) != 0;
                let opc = (ins >> 22) & 3;
                let size = 1usize << ((ins >> 30) + if vector && opc & 2 != 0 { 4 } else { 0 });
                // Sign-extending loads exist only below 32 bits (plus LDRSW, and PRFM for 64).
                if size > 16 || !vector && opc == 3 && size >= 4 {
                    return Err(unsupported());
                }
                let base = self.base(rn);
                let mut update = None;
                let address = if ins & (1 << 24) != 0 {
                    base.wrapping_add(u64::from((ins >> 10) & 0xfff) * size as u64)
                } else if ins & (1 << 21) != 0 {
                    let option = (ins >> 13) & 7;
                    if option & 2 == 0 || ins & 0xc00 != 0x800 {
                        return Err(unsupported());
                    }
                    let shift = if ins & (1 << 12) != 0 { size.trailing_zeros() } else { 0 };
                    base.wrapping_add(extend(self.reg(rm), option) << shift)
                } else {
                    let offset = signed(u64::from((ins >> 12) & 511), 9);
                    let mode = (ins >> 10) & 3;
                    // LDTR/STTR and friends (mode 2) are unprivileged accesses, the same as plain ones at EL0.
                    if mode == 2 && vector {
                        return Err(unsupported());
                    }
                    if mode == 1 || mode == 3 {
                        update = Some(base.wrapping_add(offset));
                    }
                    if mode == 1 { base } else { base.wrapping_add(offset) }
                };
                self.transfer(memory, address, rd, size, opc, vector)?;
                if let Some(value) = update {
                    self.put_base(rn, value);
                }
            }
            1 => {
                let vector = ins & (1 << 26) != 0;
                let opc = ins >> 30;
                let size = if vector {
                    4usize << opc
                } else {
                    match opc {
                        0 => 4,
                        // LDPSW; the store form is MTE's STGP, and there is no no-allocate form.
                        1 if ins & (1 << 22) != 0 && (ins >> 23) & 3 != 0 => 4,
                        2 => 8,
                        _ => return Err(unsupported()),
                    }
                };
                if size > 16 {
                    return Err(unsupported());
                }
                let mode = (ins >> 23) & 3;
                let offset = signed(u64::from((ins >> 15) & 127), 7).wrapping_mul(size as u64);
                let base = self.base(rn);
                let address = if mode == 1 { base } else { base.wrapping_add(offset) };
                let load = ins & (1 << 22) != 0;
                let rt2 = ((ins >> 10) & 31) as usize;
                let transfer = if !load {
                    0
                } else if !vector && opc == 1 {
                    2
                } else {
                    1
                };
                // Both halves in one page share its permissions, so the first access faults exactly when the
                // pair would; only a pair that crosses pages is checked as a whole first.
                if address % 4096 + size as u64 * 2 > 4096 {
                    memory.check(address, size * 2, if load { Access::Read } else { Access::Write })?;
                }
                self.transfer(memory, address, rd, size, transfer, vector)?;
                self.transfer(memory, address + size as u64, rt2, size, transfer, vector)?;
                if mode == 1 || mode == 3 {
                    self.put_base(rn, base.wrapping_add(offset));
                }
            }
            2 => {
                // ADD/SUB immediate
                // Bit 23 is reserved; bit 22 selects the immediate's 12-bit shift.
                if ins & (1 << 23) != 0 {
                    return Err(unsupported());
                }
                let imm = u64::from((ins >> 10) & 0xfff) << (if ins & (1 << 22) != 0 { 12 } else { 0 });
                let flags = ins & (1 << 29) != 0;
                let value = self.arithmetic(self.base(rn), imm, wide, ins & (1 << 30) != 0, flags);
                if rd == 31 && !flags {
                    self.x[SP] = value;
                } else {
                    self.put(rd, value, wide);
                }
            }
            3 => {
                // B.cond
                if self.condition(ins & 15) {
                    next = pc.wrapping_add(signed(u64::from((ins >> 5) & 0x7ffff) << 2, 21));
                }
            }
            4 => {
                // B / BL
                if wide {
                    self.x[30] = next;
                }
                next = pc.wrapping_add(signed(u64::from(ins & 0x03ffffff) << 2, 28));
            }
            5 => {
                // CBZ / CBNZ
                let value = if wide { self.reg(rd) } else { self.reg(rd) & 0xffff_ffff };
                if (value != 0) == (ins & (1 << 24) != 0) {
                    next = pc.wrapping_add(signed(u64::from((ins >> 5) & 0x7ffff) << 2, 21));
                }
            }
            6 => {
                // ADD/SUB shifted register
                let amount = (ins >> 10) & 63;
                if !wide && amount >= 32 {
                    return Err(unsupported());
                }
                let b = if wide { self.reg(rm) } else { self.reg(rm) & 0xffff_ffff };
                let b = match (ins >> 22) & 3 {
                    0 => b << amount,
                    1 => b >> amount,
                    2 => {
                        if wide {
                            ((b as i64) >> amount) as u64
                        } else {
                            ((b as i32) >> amount) as u32 as u64
                        }
                    }
                    _ => return Err(unsupported()),
                };
                let value = self.arithmetic(self.reg(rn), b, wide, ins & (1 << 30) != 0, ins & (1 << 29) != 0);
                self.put(rd, value, wide);
            }
            7 => {
                let amount = (ins >> 10) & 63;
                let bits = if wide { 64 } else { 32 };
                if amount >= bits {
                    return Err(unsupported());
                }
                let b = self.reg(rm) & mask(bits);
                let b = match (ins >> 22) & 3 {
                    0 => b << amount,
                    1 => b >> amount,
                    2 => (signed(b, bits) as i64 >> amount) as u64,
                    _ => ror(b, amount, bits),
                };
                let b = if ins & (1 << 21) != 0 { !b } else { b };
                let a = self.reg(rn);
                let op = (ins >> 29) & 3;
                let value = match op {
                    0 | 3 => a & b,
                    1 => a | b,
                    _ => a ^ b,
                };
                if op == 3 {
                    self.logical_flags(value, wide);
                }
                self.put(rd, value, wide);
            }
            8 => {
                // MOV register (ORR with ZR)
                self.put(rd, self.reg(rm), wide);
            }
            9 => {
                // BR / BLR / RET
                next = self.reg(rn);
                if ins & 0xfffffc1f == 0xd63f0000 {
                    self.x[30] = pc.wrapping_add(4);
                }
            }
            10 => {
                // ADR / ADRP
                let imm = u64::from(((ins >> 5) & 0x7ffff) << 2 | ((ins >> 29) & 3));
                let relative = signed(imm, 21);
                let value = if wide { (pc & !4095).wrapping_add(relative << 12) } else { pc.wrapping_add(relative) };
                self.put(rd, value, true);
            }
            11 => {
                let bit = ((ins >> 19) & 31) | ((ins >> 26) & 32);
                if ((self.reg(rd) >> bit) & 1 != 0) == (ins & (1 << 24) != 0) {
                    next = pc.wrapping_add(signed(u64::from((ins >> 5) & 0x3fff) << 2, 16));
                }
            }
            12 => {
                // MOVN / MOVZ / MOVK
                let shift = ((ins >> 21) & 3) * 16;
                if !wide && shift >= 32 {
                    return Err(unsupported());
                }
                let immediate = u64::from((ins >> 5) & 0xffff) << shift;
                let value = match (ins >> 29) & 3 {
                    0 => !immediate,
                    2 => immediate,
                    3 => (self.reg(rd) & !(0xffff_u64 << shift)) | immediate,
                    _ => return Err(unsupported()),
                };
                self.put(rd, value, wide);
            }
            13 => {
                // SBFM / BFM / UBFM including shifts and sign/zero extension.
                if ((ins >> 22) & 1) != u32::from(wide) || (!wide && ((ins >> 10) & 63 >= 32 || (ins >> 16) & 63 >= 32)) {
                    return Err(unsupported());
                }
                let (w, t) = bitmasks(ins, false).ok_or_else(unsupported)?;
                // A W source is its low 32 bits: the rotate must not bring in the X register's upper half.
                let src = self.reg(rn) & mask(if wide { 64 } else { 32 });
                let r = (ins >> 16) & 63;
                let ss = (ins >> 10) & 63;
                let old = self.reg(rd);
                let bot = ror(src, r, if wide { 64 } else { 32 }) & w;
                let value = match (ins >> 29) & 3 {
                    0 => {
                        let top = if (src >> ss) & 1 != 0 { u64::MAX } else { 0 };
                        (top & !t) | (bot & t)
                    }
                    1 => (old & !t) | (((old & !w) | bot) & t),
                    2 => bot & t,
                    _ => return Err(unsupported()),
                };
                self.put(rd, value, wide);
            }
            14 => {
                let (wmask, _) = bitmasks(ins, true).ok_or_else(unsupported)?;
                let a = self.reg(rn);
                let op = (ins >> 29) & 3;
                let value = match op {
                    0 | 3 => a & wmask,
                    1 => a | wmask,
                    _ => a ^ wmask,
                };
                if op == 3 {
                    self.logical_flags(value, wide);
                }
                if rd == 31 && op != 3 {
                    self.x[SP] = value & mask(if wide { 64 } else { 32 });
                } else {
                    self.put(rd, value, wide);
                }
            }
            15 => {
                let bits = if wide { 64 } else { 32 };
                let a = self.reg(rn) & mask(bits);
                let b = (if ins & (1 << 30) != 0 { !self.reg(rm) } else { self.reg(rm) }) & mask(bits);
                let sum = u128::from(a) + u128::from(b) + u128::from(self.nzcv >> 1 & 1);
                let value = sum as u64 & mask(bits);
                if ins & (1 << 29) != 0 {
                    let overflow = (!(a ^ b) & (a ^ value)) >> (bits - 1) & 1 != 0;
                    self.set_flags(value >> (bits - 1) != 0, value == 0, sum > u128::from(mask(bits)), overflow);
                }
                self.put(rd, value, wide);
            }
            16 => {
                // Conditional select and its increment/invert/negate variants; S and op2<1> are unallocated.
                if ins & (1 << 29) != 0 || ins & (1 << 11) != 0 {
                    return Err(unsupported());
                }
                let value = if self.condition((ins >> 12) & 15) {
                    self.reg(rn)
                } else {
                    let b = if ins & (1 << 30) != 0 { !self.reg(rm) } else { self.reg(rm) };
                    b.wrapping_add(u64::from(ins & (1 << 10) != 0))
                };
                self.put(rd, value, wide);
            }
            17 => {
                // CCMN/CCMP: S must be set, o2 and o3 clear.
                if ins & (1 << 29) == 0 || ins & (1 << 10) != 0 || ins & (1 << 4) != 0 {
                    return Err(unsupported());
                }
                if self.condition((ins >> 12) & 15) {
                    let b = if ins & (1 << 11) != 0 { rm as u64 } else { self.reg(rm) };
                    self.arithmetic(self.reg(rn), b, wide, ins & (1 << 30) != 0, true);
                } else {
                    self.nzcv = (ins & 15) as u8;
                }
            }
            18 => {
                let shift = (ins >> 10) & 7;
                // opt (bits 23:22) is zero for ADD/SUB (extended register).
                if shift > 4 || (ins >> 22) & 3 != 0 {
                    return Err(unsupported());
                }
                let b = extend(self.reg(rm), (ins >> 13) & 7) << shift;
                let flags = ins & (1 << 29) != 0;
                let value = self.arithmetic(self.base(rn), b, wide, ins & (1 << 30) != 0, flags);
                if rd == 31 && !flags {
                    self.x[SP] = value;
                } else {
                    self.put(rd, value, wide);
                }
            }
            19 => {
                let shift = (ins >> 10) & 63;
                let bits = if wide { 64 } else { 32 };
                // EXTR: o0 clear and N equal to sf.
                if shift >= bits || ins & (1 << 21) != 0 || (ins >> 22) & 1 != u32::from(wide) {
                    return Err(unsupported());
                }
                let value = if shift == 0 { self.reg(rm) } else { (self.reg(rm) & mask(bits)) >> shift | self.reg(rn) << (bits - shift) };
                self.put(rd, value, wide);
            }
            20 => {
                let op = (ins >> 21) & 7;
                // op54 is zero, and SMULH/UMULH have o0 clear.
                if (ins >> 29) & 3 != 0 || matches!(op, 2 | 6) && ins & (1 << 15) != 0 {
                    return Err(unsupported());
                }
                let a = self.reg(rn);
                let b = self.reg(rm);
                let ra = ((ins >> 10) & 31) as usize;
                let product = match op {
                    0 => a.wrapping_mul(b),
                    1 if wide => (a as i32 as i64).wrapping_mul(b as i32 as i64) as u64,
                    5 if wide => u64::from(a as u32) * u64::from(b as u32),
                    2 if wide => (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64,
                    6 if wide => ((u128::from(a) * u128::from(b)) >> 64) as u64,
                    _ => return Err(unsupported()),
                };
                let value = if op == 2 || op == 6 {
                    product
                } else if ins & (1 << 15) != 0 {
                    self.reg(ra).wrapping_sub(product)
                } else {
                    self.reg(ra).wrapping_add(product)
                };
                self.put(rd, value, wide);
            }
            21 => {
                let bits = if wide { 64 } else { 32 };
                let a = self.reg(rn) & mask(bits);
                let b = self.reg(rm) & mask(bits);
                let value = if b == 0 {
                    0
                } else if ins & (1 << 10) != 0 {
                    (signed(a, bits) as i64).wrapping_div(signed(b, bits) as i64) as u64
                } else {
                    a / b
                };
                self.put(rd, value, wide);
            }
            22 => {
                let bits = if wide { 64 } else { 32 };
                let shift = (self.reg(rm) % u64::from(bits)) as u32;
                let a = self.reg(rn) & mask(bits);
                let value = match (ins >> 10) & 3 {
                    0 => a << shift,
                    1 => a >> shift,
                    2 => (signed(a, bits) as i64 >> shift) as u64,
                    _ => ror(a, shift, bits),
                };
                self.put(rd, value, wide);
            }
            23 => {
                let bits = if wide { 64 } else { 32 };
                let a = self.reg(rn) & mask(bits);
                let value = match (ins >> 10) & 7 {
                    0 => a.reverse_bits() >> (64 - bits),
                    1 => ((a & 0x00ff00ff00ff00ff) << 8) | ((a & 0xff00ff00ff00ff00) >> 8),
                    2 => u64::from((a as u32).swap_bytes()) | (u64::from(((a >> 32) as u32).swap_bytes()) << 32),
                    3 if wide => a.swap_bytes(),
                    _ => return Err(unsupported()),
                };
                self.put(rd, value, wide);
            }
            24 => {
                let bits = if wide { 64 } else { 32 };
                let a = self.reg(rn) & mask(bits);
                self.put(rd, u64::from(a.leading_zeros() - (64 - bits)), wide);
            }
            25 => {
                // Exclusive (single or pair) and acquire/release accesses. Pairs are 32- or 64-bit halves.
                let pair = ins & (1 << 21) != 0;
                if pair && ins >> 31 == 0 {
                    return Err(unsupported());
                }
                let size = if pair { 4usize << ((ins >> 30) & 1) } else { 1usize << (ins >> 30) };
                let total = if pair { 2 * size } else { size };
                let address = self.base(rn);
                let load = ins & (1 << 22) != 0;
                let ordered = ins & (1 << 23) != 0;
                // LDLAR/STLLR (o2 set, o0 clear) belong to the unadvertised LORegions extension.
                if ordered && ins & (1 << 15) == 0 {
                    return Err(unsupported());
                }
                let rt2 = ((ins >> 10) & 31) as usize;
                let aligned = || if address.is_multiple_of(total as u64) { Ok(()) } else { Err(Error::Misaligned { address }) };
                if load {
                    aligned()?;
                    let first = memory.read(address, size, Access::Read)?;
                    let second = if pair { memory.read(address + size as u64, size, Access::Read)? } else { 0 };
                    self.put(rd, first, size == 8);
                    if pair {
                        self.put(rt2, second, size == 8);
                    }
                    if !ordered {
                        self.reservation = Some((address, total, memory.arm_reservation()));
                    }
                } else if ordered {
                    aligned()?;
                    memory.write(address, size, self.reg(rd))?;
                } else {
                    // A store-exclusive without the matching reservation fails without accessing memory.
                    let success = self.reservation.take() == Some((address, total, memory.epoch()));
                    if success {
                        aligned()?;
                        if pair {
                            memory.check(address, total, Access::Write)?;
                            memory.write(address + size as u64, size, self.reg(rt2))?;
                        }
                        memory.write(address, size, self.reg(rd))?;
                    }
                    self.put(rm, u64::from(!success), false);
                }
            }
            26 => {
                // LDR (literal): W, X, LDRSW and PRFM, or S, D and Q registers.
                let vector = ins & (1 << 26) != 0;
                let address = pc.wrapping_add(signed(u64::from((ins >> 5) & 0x7ffff) << 2, 21));
                match (vector, ins >> 30) {
                    // PRFM is a hint and never faults.
                    (false, 3) => {}
                    (false, opc) => {
                        let size = if opc == 0 { 4 } else { 8 - 4 * (opc >> 1) as usize };
                        self.transfer(memory, address, rd, size, if opc == 2 { 2 } else { 1 }, false)?;
                    }
                    (true, 3) => return Err(unsupported()),
                    (true, opc) => self.transfer(memory, address, rd, 4 << opc, 1, true)?,
                }
            }
            27 => {
                // SVC #0
                self.pc = next;
                return Ok(true);
            }
            28 => {
                // The whole HINT space: NOP, PAC/BTI and the like. Unknown hints must act as NOP, and
                // these optional features are not advertised in HWCAP.
            }
            29 => {
                // Barriers: guest memory accesses are ordered by the interpreter.
            }
            88 => {
                self.put(rd, self.thread_pointer, true);
            }
            89 => {
                self.thread_pointer = self.reg(rd);
            }
            _ => return self.step_cold(memory, pc, ins, class),
        }
        self.pc = next;
        Ok(false)
    }

    /// The SIMD, floating-point and other rarely executed arms of `step`, kept out of it so the hot
    /// path has a small frame. `class` is `classify(ins)` and is never one of `step`'s own arms.
    #[inline(never)]
    fn step_cold(&mut self, memory: &mut Memory, pc: u64, ins: u32, class: u8) -> Result<bool, Error> {
        let unsupported = || Error::UnsupportedInstruction { pc, instruction: ins };
        let rd = (ins & 31) as usize;
        let rn = ((ins >> 5) & 31) as usize;
        let rm = ((ins >> 16) & 31) as usize;
        let wide = ins >> 31 != 0;
        // None of these arms branch.
        let next = pc.wrapping_add(4);
        match class {
            30 => {
                let high = ins & 0x00e00000 == 0x00a00000;
                let to_vector = ins & (1 << 16) != 0;
                if to_vector {
                    let value = u128::from(self.reg(rn) & mask(if wide { 64 } else { 32 }));
                    self.vectors[rd] = if high { (self.vectors[rd] & u128::from(u64::MAX)) | (value << 64) } else { value };
                } else {
                    self.put(rd, (self.vectors[rn] >> if high { 64 } else { 0 }) as u64, wide);
                }
            }
            31 => {
                let a = self.vectors[rn];
                let b = self.vectors[rm];
                let d = self.vectors[rd];
                let op = ((ins >> 22) & 3) | ((ins >> 27) & 4);
                let value = match op {
                    0 => a & b,
                    1 => a & !b,
                    2 => a | b,
                    3 => a | !b,
                    4 => a ^ b,
                    5 => (d & a) | (!d & b),
                    6 => (d & !b) | (a & b),
                    _ => (d & b) | (a & !b),
                };
                self.vectors[rd] = if ins & (1 << 30) != 0 { value } else { value & u128::from(u64::MAX) };
            }
            32 => {
                let bits = 8 << ((ins >> 22) & 3);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                let lanes = total / bits;
                let op = ins & 0xfc00;
                if lanes < 2 || bits == 64 && op != 0xbc00 || op == 0xbc00 && ins & (1 << 29) != 0 {
                    return Err(unsupported());
                }
                let mut result = 0u128;
                for i in 0..lanes {
                    let src = if i < lanes / 2 { rn } else { rm };
                    let at = (i % (lanes / 2)) * bits * 2;
                    let a = (self.vectors[src] >> at) as u64 & mask(bits);
                    let b = (self.vectors[src] >> (at + bits)) as u64 & mask(bits);
                    let greater = if ins & (1 << 29) != 0 { a > b } else { (signed(a, bits) as i64) > (signed(b, bits) as i64) };
                    let value = if op == 0xbc00 {
                        a.wrapping_add(b)
                    } else if greater == (op == 0xa400) {
                        a
                    } else {
                        b
                    };
                    result |= u128::from(value & mask(bits)) << (i * bits);
                }
                self.vectors[rd] = result;
            }
            33 => {
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                let shift = ((ins >> 11) & 15) * 8;
                if shift >= total {
                    return Err(unsupported());
                }
                let full = if total == 128 { u128::MAX } else { u128::from(u64::MAX) };
                let a = self.vectors[rn] & full;
                let b = self.vectors[rm] & full;
                self.vectors[rd] = if shift == 0 { a } else { ((a >> shift) | (b << (total - shift))) & full };
            }
            34 => {
                let bits = 8 << ((ins >> 22) & 3);
                if bits == 64 {
                    return Err(unsupported());
                }
                let high = if ins & (1 << 30) != 0 { 64 } else { 0 };
                let unsigned = ins & (1 << 29) != 0;
                let wide_op = ins & (1 << 12) != 0;
                let mut result = 0u128;
                for i in 0..64 / bits {
                    let mut a = (self.vectors[rn] >> if wide_op { i * bits * 2 } else { high + i * bits }) as u64;
                    let mut b = (self.vectors[rm] >> (high + i * bits)) as u64;
                    a = if wide_op {
                        a & mask(bits * 2)
                    } else if unsigned {
                        a & mask(bits)
                    } else {
                        signed(a, bits)
                    };
                    b = if unsigned { b & mask(bits) } else { signed(b, bits) };
                    let lane = if ins & (1 << 13) != 0 { a.wrapping_sub(b) } else { a.wrapping_add(b) };
                    result |= u128::from(lane & mask(bits * 2)) << (i * bits * 2);
                }
                self.vectors[rd] = result;
            }
            35 => {
                let bits = 8 << ((ins >> 22) & 3);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                let group = if ins & (1 << 12) != 0 {
                    16
                } else if ins & (1 << 29) != 0 {
                    32
                } else {
                    64
                };
                if bits >= group {
                    return Err(unsupported());
                }
                let mut result = 0u128;
                for offset in (0..total).step_by(bits as usize) {
                    let src = (offset / group) * group + group - bits - (offset % group);
                    result |= ((self.vectors[rn] >> src) & u128::from(mask(bits))) << offset;
                }
                self.vectors[rd] = result;
            }
            36 => {
                let bits = 8 << ((ins >> 22) & 3);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                if bits == 64 || bits == 32 && total == 64 {
                    return Err(unsupported());
                }
                let unsigned = ins & (1 << 29) != 0;
                let minimum = ins & (1 << 16) != 0;
                let mut result = self.vectors[rn] as u64 & mask(bits);
                for offset in (bits..total).step_by(bits as usize) {
                    let value = (self.vectors[rn] >> offset) as u64 & mask(bits);
                    let less = if unsigned { value < result } else { (signed(value, bits) as i64) < (signed(result, bits) as i64) };
                    if less == minimum {
                        result = value;
                    }
                }
                self.vectors[rd] = u128::from(result);
            }
            37 => {
                let bits = 8 << ((ins >> 22) & 3);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                if bits == 64 || bits == 32 && total == 64 {
                    return Err(unsupported());
                }
                let mut sum = 0u64;
                for offset in (0..total).step_by(bits as usize) {
                    sum = sum.wrapping_add((self.vectors[rn] >> offset) as u64 & mask(bits));
                }
                self.vectors[rd] = u128::from(sum & mask(bits));
            }
            38 => {
                let bits = 8 << ((ins >> 22) & 3);
                // The scalar forms compare one 64-bit element.
                let scalar = ins & (1 << 28) != 0;
                let total = if ins & (1 << 30) != 0 && !scalar { 128 } else { 64 };
                if bits == 64 && total == 64 && !scalar {
                    return Err(unsupported());
                }
                let mut result = 0u128;
                for offset in (0..total).step_by(bits as usize) {
                    let value = signed((self.vectors[rn] >> offset) as u64, bits) as i64;
                    let yes = match ins & 0x2000fc00 {
                        0x9800 => value == 0,
                        0x8800 => value > 0,
                        0x20008800 => value >= 0,
                        0x20009800 => value <= 0,
                        _ => value < 0,
                    };
                    if yes {
                        result |= u128::from(mask(bits)) << offset;
                    }
                }
                self.vectors[rd] = result;
            }
            39 => {
                let bits = 8 << ((ins >> 22) & 3);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                if bits == 64 && total == 64 {
                    return Err(unsupported());
                }
                let mut result = 0u128;
                for offset in (0..total).step_by(bits as usize) {
                    let value = signed((self.vectors[rn] >> offset) as u64, bits) as i64;
                    let value = if ins & (1 << 29) != 0 { value.wrapping_neg() as u64 } else { value.unsigned_abs() };
                    result |= u128::from(value & mask(bits)) << offset;
                }
                self.vectors[rd] = result;
            }
            40 => {
                // NOT, or RBIT: each byte's bits reversed.
                let value = if ins & (1 << 22) != 0 {
                    u128::from_le_bytes(self.vectors[rn].to_le_bytes().map(u8::reverse_bits))
                } else {
                    !self.vectors[rn]
                };
                self.vectors[rd] = value & if ins & (1 << 30) != 0 { u128::MAX } else { u128::from(u64::MAX) };
            }
            41 => {
                let lanes = if ins & (1 << 30) != 0 { 16 } else { 8 };
                let mut result = 0u128;
                for lane in 0..lanes {
                    result |= u128::from(((self.vectors[rn] >> (lane * 8)) as u8).count_ones()) << (lane * 8);
                }
                self.vectors[rd] = result;
            }
            42 => {
                let bits = if ins & (1 << 22) != 0 { 64 } else { 32 };
                let sign = 1u128 << (bits - 1);
                let value = self.vectors[rn] & u128::from(mask(bits));
                self.vectors[rd] = if ins & (1 << 16) != 0 { value ^ sign } else { value & !sign };
            }
            43 => {
                let a = self.vectors[rn] as u64;
                let b = self.vectors[rm] as u64;
                self.vectors[rd] = u128::from(if ins & (1 << 29) != 0 { a.wrapping_sub(b) } else { a.wrapping_add(b) });
            }
            44 => {
                let imm = (ins >> 16) & 31;
                let size = imm.trailing_zeros();
                if size > 3 {
                    return Err(unsupported());
                }
                let bits = 8 << size;
                self.vectors[rd] = (self.vectors[rn] >> ((imm >> (size + 1)) * bits)) & u128::from(mask(bits));
            }
            45 => {
                let imm = (ins >> 16) & 31;
                let size = imm.trailing_zeros();
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                if size > 3 || size == 3 && total == 64 {
                    return Err(unsupported());
                }
                let bits = 8 << size;
                let value = (self.vectors[rn] >> ((imm >> (size + 1)) * bits)) & u128::from(mask(bits));
                let mut result = 0;
                for offset in (0..total).step_by(bits as usize) {
                    result |= value << offset;
                }
                self.vectors[rd] = result;
            }
            46 => {
                let (repeat, structures) = match (ins >> 12) & 15 {
                    7 => (1, 1),
                    10 => (2, 1),
                    6 => (3, 1),
                    2 => (4, 1),
                    8 => (1, 2),
                    4 => (1, 3),
                    0 => (1, 4),
                    _ => return Err(unsupported()),
                };
                let width = if ins & (1 << 30) != 0 { 16 } else { 8 };
                let size = 1usize << ((ins >> 10) & 3);
                if size == 8 && width == 8 && structures > 1 {
                    return Err(unsupported());
                }
                let load = ins & (1 << 22) != 0;
                let post = ins & (1 << 23) != 0;
                if !post && rm != 0 {
                    return Err(unsupported());
                }
                let address = self.base(rn);
                let count = repeat * structures * width;
                memory.check(address, count, if load { Access::Read } else { Access::Write })?;
                let mut values = self.vectors;
                if load {
                    for i in 0..repeat * structures {
                        values[(rd + i) % 32] = 0;
                    }
                }
                for rep in 0..repeat {
                    for lane in 0..width / size {
                        for r in 0..structures {
                            let offset = (rep * (width / size) * structures + lane * structures + r) * size;
                            let reg = (rd + rep * structures + r) % 32;
                            if load {
                                values[reg] |= u128::from(memory.read(address + offset as u64, size, Access::Read)?) << (lane * size * 8);
                            } else {
                                memory.write(address + offset as u64, size, (values[reg] >> (lane * size * 8)) as u64)?;
                            }
                        }
                    }
                }
                if load {
                    self.vectors = values;
                }
                if post {
                    self.put_base(rn, address.wrapping_add(if rm == 31 { count as u64 } else { self.reg(rm) }));
                }
            }
            47 => {
                // Without post-indexing the Rm field is zero.
                if ins & (1 << 23) == 0 && rm != 0 {
                    return Err(unsupported());
                }
                let size = 1usize << ((ins >> 10) & 3);
                let address = self.base(rn);
                let value = u128::from(memory.read(address, size, Access::Read)?);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                let mut result = 0;
                for offset in (0..total).step_by(size * 8) {
                    result |= value << offset;
                }
                self.vectors[rd] = result;
                if ins & (1 << 23) != 0 {
                    self.put_base(rn, address.wrapping_add(if rm == 31 { size as u64 } else { self.reg(rm) }));
                }
            }
            48 => {
                let length = ((ins >> 13) & 3) + 1;
                let lanes = if ins & (1 << 30) != 0 { 16 } else { 8 };
                let mut result = 0u128;
                for lane in 0..lanes {
                    let index = ((self.vectors[rm] >> (lane * 8)) & 255) as usize;
                    let byte = if index < (length * 16) as usize {
                        (self.vectors[(rn + index / 16) % 32] >> ((index % 16) * 8)) & 255
                    } else if ins & (1 << 12) != 0 {
                        (self.vectors[rd] >> (lane * 8)) & 255
                    } else {
                        0
                    };
                    result |= byte << (lane * 8);
                }
                self.vectors[rd] = result;
            }
            49 => {
                let value = self.vectors[rn];
                self.vectors[rd] = u128::from((value as u64).wrapping_add((value >> 64) as u64));
            }
            50 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let double = ins & (1 << 22) != 0;
                let format = if double { crate::float::DOUBLE } else { crate::float::SINGLE };
                let bits = if double { 64 } else { 32 };
                self.vectors[rd] = u128::from(
                    format.integer(self.vectors[rn] as u64, bits, ins & (1 << 29) != 0, 3, self.fpcr, &mut self.fpsr) & mask(bits),
                );
            }
            51 => {
                let imm = (ins >> 16) & 127;
                let bits = 1 << (31 - imm.leading_zeros());
                if bits > 32 {
                    return Err(unsupported());
                }
                let source_shift = if ins & (1 << 30) != 0 { 64 } else { 0 };
                let mut result = 0u128;
                for i in 0..64 / bits {
                    let lane = (self.vectors[rn] >> (source_shift + i * bits)) as u64;
                    let lane = if ins & (1 << 29) != 0 { lane & mask(bits) } else { signed(lane, bits) };
                    result |= u128::from((lane << (imm - bits)) & mask(bits * 2)) << (i * bits * 2);
                }
                self.vectors[rd] = result;
            }
            52 => {
                let imm = (ins >> 16) & 127;
                if !(8..64).contains(&imm) {
                    return Err(unsupported());
                }
                let bits = 1 << (31 - imm.leading_zeros());
                let shift = bits * 2 - imm;
                let mut result = 0u128;
                for i in 0..64 / bits {
                    result |= ((self.vectors[rn] >> (i * bits * 2 + shift)) & u128::from(mask(bits))) << (i * bits);
                }
                self.vectors[rd] = if ins & (1 << 30) != 0 { (self.vectors[rd] & u128::from(u64::MAX)) | (result << 64) } else { result };
            }
            53 => {
                let source = if self.condition((ins >> 12) & 15) { rn } else { rm };
                self.vectors[rd] = self.vectors[source] & u128::from(mask(if ins & (1 << 22) != 0 { 64 } else { 32 }));
            }
            54 => {
                let imm = (ins >> 16) & 127;
                let scalar = ins & (1 << 28) != 0;
                if imm < 8 || scalar && (imm < 64 || ins & (1 << 30) == 0) {
                    return Err(unsupported());
                }
                let bits = 1 << (31 - imm.leading_zeros());
                let total = if scalar {
                    64
                } else if ins & (1 << 30) != 0 {
                    128
                } else {
                    64
                };
                if !scalar && bits == 64 && total == 64 {
                    return Err(unsupported());
                }
                let left = ins & 0xfc00 == 0x5400;
                let shift = if left { imm - bits } else { bits * 2 - imm };
                let preserve = if left { mask(shift) } else { !mask(bits - shift) & mask(bits) };
                let mut result = 0;
                for offset in (0..total).step_by(bits as usize) {
                    let source = (self.vectors[rn] >> offset) as u64 & mask(bits);
                    let old = (self.vectors[rd] >> offset) as u64;
                    let shifted = if left { source << shift } else { source.checked_shr(shift).unwrap_or(0) };
                    result |= u128::from((shifted | (old & preserve)) & mask(bits)) << offset;
                }
                self.vectors[rd] = result;
            }
            55 => {
                let imm = (ins >> 16) & 127;
                if imm < 8 {
                    return Err(unsupported());
                }
                let bits = 1 << (31 - imm.leading_zeros());
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                if bits == 64 && total == 64 {
                    return Err(unsupported());
                }
                let left = ins & 0xfc00 == 0x5400;
                let shift = if left { imm - bits } else { bits * 2 - imm };
                let unsigned = ins & (1 << 29) != 0;
                if left && unsigned {
                    return Err(unsupported());
                }
                let mut result = 0u128;
                for offset in (0..total).step_by(bits as usize) {
                    let value = (self.vectors[rn] >> offset) as u64 & mask(bits);
                    let mut lane = if left {
                        value << shift
                    } else if unsigned {
                        value.checked_shr(shift).unwrap_or(0)
                    } else {
                        ((signed(value, bits) as i64) >> shift.min(bits - 1)) as u64
                    };
                    if ins & 0xfc00 == 0x1400 {
                        lane = lane.wrapping_add((self.vectors[rd] >> offset) as u64);
                    }
                    result |= u128::from(lane & mask(bits)) << offset;
                }
                self.vectors[rd] = result;
            }
            56 => {
                let shift = 128 - ((ins >> 16) & 127);
                let value = self.vectors[rn] as u64;
                let unsigned = ins & (1 << 29) != 0;
                self.vectors[rd] =
                    u128::from(if unsigned { value.checked_shr(shift).unwrap_or(0) } else { ((value as i64) >> shift.min(63)) as u64 });
            }
            57 => {
                self.vectors[rd] = u128::from((self.vectors[rn] as u64) << (((ins >> 16) & 127) - 64));
            }
            58 => {
                // SQADD/UQADD/SQSUB/UQSUB: widen before arithmetic, then saturate.
                // FPSR.QC is cumulative and changes only when a lane saturates.
                let bits = 8 << ((ins >> 22) & 3);
                let scalar = ins & (1 << 28) != 0;
                let total = if scalar {
                    bits
                } else if ins & (1 << 30) != 0 {
                    128
                } else {
                    64
                };
                if (scalar && ins & (1 << 30) == 0) || (!scalar && bits == 64 && total == 64) {
                    return Err(unsupported());
                }
                let unsigned = ins & (1 << 29) != 0;
                let subtract = ins & (1 << 13) != 0;
                let (min, max) = if unsigned { (0, mask(bits) as i128) } else { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) };
                let mut result = 0;
                for offset in (0..total).step_by(bits as usize) {
                    let a = (self.vectors[rn] >> offset) as u64 & mask(bits);
                    let b = (self.vectors[rm] >> offset) as u64 & mask(bits);
                    let (a, b) =
                        if unsigned { (a as i128, b as i128) } else { (signed(a, bits) as i64 as i128, signed(b, bits) as i64 as i128) };
                    let exact = if subtract { a - b } else { a + b };
                    let value = exact.clamp(min, max);
                    if value != exact {
                        self.fpsr |= 1 << 27;
                    }
                    result |= u128::from(value as u64 & mask(bits)) << offset;
                }
                self.vectors[rd] = result;
            }
            59 => {
                let bits = 8 << ((ins >> 22) & 3);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                if bits == 64 && total == 64 {
                    return Err(unsupported());
                }
                let unsigned = ins & (1 << 29) != 0;
                let op = ins & 0xfc00;
                let mut result = 0u128;
                for offset in (0..total).step_by(bits as usize) {
                    let a = (self.vectors[rn] >> offset) as u64 & mask(bits);
                    let b = (self.vectors[rm] >> offset) as u64 & mask(bits);
                    let lane = match op {
                        0x8400 => {
                            if unsigned {
                                a.wrapping_sub(b)
                            } else {
                                a.wrapping_add(b)
                            }
                        }
                        0x8c00 => {
                            if if unsigned { a == b } else { a & b != 0 } {
                                mask(bits)
                            } else {
                                0
                            }
                        }
                        _ => {
                            let (a, b) = if unsigned {
                                (a as i128, b as i128)
                            } else {
                                (signed(a, bits) as i64 as i128, signed(b, bits) as i64 as i128)
                            };
                            if if op == 0x3400 { a > b } else { a >= b } { mask(bits) } else { 0 }
                        }
                    };
                    result |= u128::from(lane & mask(bits)) << offset;
                }
                self.vectors[rd] = result;
            }
            60 => {
                let bits = 8 << ((ins >> 22) & 3);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                if bits == 64 && total == 64 {
                    return Err(unsupported());
                }
                let unsigned = ins & (1 << 29) != 0;
                let mut result = 0u128;
                for offset in (0..total).step_by(bits as usize) {
                    let value = (self.vectors[rn] >> offset) as u64 & mask(bits);
                    let shift = ((self.vectors[rm] >> offset) as u8) as i8;
                    let lane = if shift >= 0 {
                        if u32::from(shift as u8) >= bits { 0 } else { value << shift }
                    } else if unsigned {
                        if u32::from(shift.unsigned_abs()) >= bits { 0 } else { value >> shift.unsigned_abs() }
                    } else {
                        ((signed(value, bits) as i64) >> u32::from(shift.unsigned_abs()).min(bits - 1)) as u64
                    };
                    result |= u128::from(lane & mask(bits)) << offset;
                }
                self.vectors[rd] = result;
            }
            61 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let vector = ins & (1 << 30) != 0;
                let double = ins & (1 << 22) != 0;
                let bits = if if vector { double } else { wide } { 64 } else { 32 };
                let unsigned = ins & if vector { 1 << 29 } else { 1 << 16 } != 0;
                let raw = if vector { self.vectors[rn] as u64 } else { self.reg(rn) } & mask(bits);
                let value = if unsigned { raw as i128 } else { signed(raw, bits) as i64 as i128 };
                let format = if double { crate::float::DOUBLE } else { crate::float::SINGLE };
                self.vectors[rd] = u128::from(format.round(value < 0, value.unsigned_abs(), 0, self.fpcr, &mut self.fpsr));
            }
            62 => {
                let bits = 8 << ((ins >> 22) & 3);
                if bits == 64 {
                    return Err(unsupported());
                }
                let mut value = 0u128;
                for i in 0..(64 / bits) {
                    value |= ((self.vectors[rn] >> (i * bits * 2)) & u128::from(mask(bits))) << (i * bits);
                }
                self.vectors[rd] = if ins & (1 << 30) != 0 { (self.vectors[rd] & u128::from(u64::MAX)) | (value << 64) } else { value };
            }
            63 => {
                if self.fpcr & !0x03c00000 != 0 || ins & (1 << 23) != 0 {
                    return Err(unsupported());
                }
                let format = if ins & (1 << 22) != 0 { crate::float::DOUBLE } else { crate::float::SINGLE };
                let value = format.integer(
                    self.vectors[rn] as u64,
                    if wide { 64 } else { 32 },
                    ins & (1 << 16) != 0,
                    if ins & (1 << 18) != 0 { 4 } else { (ins >> 19) & 3 },
                    self.fpcr,
                    &mut self.fpsr,
                );
                self.put(rd, value, wide);
            }
            64 => {
                // FRINT{N,P,M,Z,A,X,I}, scalar single/double.
                if ins & 0x7c00 != 0x4000 || self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let op = (ins >> 15) & 7;
                if op == 5 {
                    return Err(unsupported());
                }
                let mode = if op >= 6 { (self.fpcr >> 22) & 3 } else { op };
                let format = if ins & (1 << 22) != 0 { crate::float::DOUBLE } else { crate::float::SINGLE };
                self.vectors[rd] = u128::from(format.integral(self.vectors[rn] as u64, mode, op == 6, self.fpcr, &mut self.fpsr));
            }
            65 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let (from, to) = if ins & (1 << 22) != 0 {
                    (crate::float::DOUBLE, crate::float::SINGLE)
                } else {
                    (crate::float::SINGLE, crate::float::DOUBLE)
                };
                self.vectors[rd] = u128::from(from.convert(self.vectors[rn] as u64, to, self.fpcr, &mut self.fpsr));
            }
            66 => {
                let bits = 8 << ((ins >> 22) & 3);
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                let lanes = total / bits;
                let op = (ins >> 12) & 7;
                if lanes < 2 || !matches!(op, 1..=3 | 5..=7) {
                    return Err(unsupported());
                }
                let part = (op >> 2) & 1;
                let mut result = 0u128;
                for i in 0..lanes {
                    let (source, index) = match op & 3 {
                        1 => (if i < lanes / 2 { rn } else { rm }, (i % (lanes / 2)) * 2 + part),
                        2 => (if i % 2 == 0 { rn } else { rm }, (i / 2) * 2 + part),
                        _ => (if i % 2 == 0 { rn } else { rm }, i / 2 + part * (lanes / 2)),
                    };
                    result |= ((self.vectors[source] >> (index * bits)) & u128::from(mask(bits))) << (i * bits);
                }
                self.vectors[rd] = result;
            }
            67 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let imm = (ins >> 16) & 127;
                if imm < 32 {
                    return Err(unsupported());
                }
                let bits = if imm >= 64 { 64 } else { 32 };
                let raw = self.vectors[rn] as u64 & mask(bits);
                let value = if ins & (1 << 29) != 0 { raw as i128 } else { signed(raw, bits) as i64 as i128 };
                let format = if bits == 64 { crate::float::DOUBLE } else { crate::float::SINGLE };
                self.vectors[rd] =
                    u128::from(format.round(value < 0, value.unsigned_abs(), -((2 * bits - imm) as i32), self.fpcr, &mut self.fpsr));
            }
            68 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let format = if ins & (1 << 22) != 0 { crate::float::DOUBLE } else { crate::float::SINGLE };
                self.vectors[rd] = u128::from(format.minmax(
                    self.vectors[rn] as u64,
                    self.vectors[rm] as u64,
                    ins & (1 << 12) != 0,
                    ins & (1 << 13) != 0,
                    self.fpcr,
                    &mut self.fpsr,
                ));
            }
            69 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let format = if ins & (1 << 22) != 0 { crate::float::DOUBLE } else { crate::float::SINGLE };
                self.vectors[rd] = u128::from(format.sqrt(self.vectors[rn] as u64, self.fpcr, &mut self.fpsr));
            }
            70 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let double = ins & (1 << 22) != 0;
                let format = if double { crate::float::DOUBLE } else { crate::float::SINGLE };
                let ra = ((ins >> 10) & 31) as usize;
                let sign = if double { 1 << 63 } else { 1 << 31 };
                let negate = ins & (1 << 21) != 0;
                let subtract = ins & (1 << 15) != 0;
                self.vectors[rd] = u128::from(format.mul_add(
                    self.vectors[rn] as u64 ^ if negate ^ subtract { sign } else { 0 },
                    self.vectors[rm] as u64,
                    self.vectors[ra] as u64 ^ if negate { sign } else { 0 },
                    self.fpcr,
                    &mut self.fpsr,
                ));
            }
            71 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let double = ins & (1 << 22) != 0;
                let format = if double { crate::float::DOUBLE } else { crate::float::SINGLE };
                let a = self.vectors[rn] as u64;
                let b = self.vectors[rm] as u64;
                let value = if ins & 0x3000 == 0x1000 {
                    format.divide(a, b, self.fpcr, &mut self.fpsr)
                } else {
                    if ins & 0x1000 != 0 {
                        format.subtract(a, b, self.fpcr, &mut self.fpsr)
                    } else {
                        format.add(a, b, self.fpcr, &mut self.fpsr)
                    }
                };
                self.vectors[rd] = u128::from(value);
            }
            72 => {
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let format = if ins & (1 << 22) != 0 { crate::float::DOUBLE } else { crate::float::SINGLE };
                self.vectors[rd] = u128::from(format.multiply(self.vectors[rn] as u64, self.vectors[rm] as u64, self.fpcr, &mut self.fpsr));
            }
            73 => {
                if self.fpcr & !0x03c00000 != 0 || ins & (1 << 23) != 0 {
                    return Err(unsupported());
                }
                let scale = 64 - ((ins >> 10) & 63);
                if !wide && scale > 32 {
                    return Err(unsupported());
                }
                let unsigned = ins & (1 << 16) != 0;
                let raw = self.reg(rn) & mask(if wide { 64 } else { 32 });
                let value = if unsigned { raw as i128 } else { signed(raw, if wide { 64 } else { 32 }) as i64 as i128 };
                let format = if ins & (1 << 22) != 0 { crate::float::DOUBLE } else { crate::float::SINGLE };
                self.vectors[rd] = u128::from(format.round(value < 0, value.unsigned_abs(), -(scale as i32), self.fpcr, &mut self.fpsr));
            }
            74 => {
                let double = ins & (1 << 22) != 0;
                let (e, f) = if double { (11, 52) } else { (8, 23) };
                let imm = u64::from((ins >> 13) & 255);
                let b = (imm >> 6) & 1;
                let exp = ((b ^ 1) << (e - 1)) | ((mask(e - 3) * b) << 2) | ((imm >> 4) & 3);
                self.vectors[rd] = u128::from(((imm >> 7) << (e + f)) | (exp << f) | ((imm & 15) << (f - 4)));
            }
            75 => {
                let conditional = ins & 0x400 != 0;
                if conditional && !self.condition((ins >> 12) & 15) {
                    self.set_pstate(u64::from(ins & 15) << 28);
                } else {
                    if self.fpcr & !0x03c00000 != 0 {
                        return Err(unsupported());
                    }
                    let double = ins & (1 << 22) != 0;
                    let bits = if double { 64 } else { 32 };
                    let sign = 1u64 << (bits - 1);
                    let fraction = if double { 52 } else { 23 };
                    let exponent = mask(bits - 1) & !mask(fraction);
                    let mut a = self.vectors[rn] as u64 & mask(bits);
                    let mut b = if !conditional && ins & 8 != 0 { 0 } else { self.vectors[rm] as u64 & mask(bits) };
                    if self.fpcr & (1 << 24) != 0 {
                        for value in [&mut a, &mut b] {
                            if *value & exponent == 0 && *value & mask(fraction) != 0 {
                                *value &= sign;
                                self.fpsr |= 1 << 7;
                            }
                        }
                    }
                    let nan = |v: u64| v & exponent == exponent && v & mask(fraction) != 0;
                    let snan = |v: u64| nan(v) && v & (1 << (fraction - 1)) == 0;
                    if snan(a) || snan(b) || (ins & 16 != 0 && (nan(a) || nan(b))) {
                        if self.fpcr & (1 << 8) != 0 {
                            return Err(unsupported());
                        }
                        self.fpsr |= 1;
                    }
                    let flags = if nan(a) || nan(b) {
                        3
                    } else if a == b || a & !sign == 0 && b & !sign == 0 {
                        6
                    } else if if a & sign != b & sign {
                        a & sign != 0
                    } else if a & sign != 0 {
                        a > b
                    } else {
                        a < b
                    } {
                        8
                    } else {
                        2
                    };
                    self.set_pstate(flags << 28);
                }
            }
            76 => {
                self.vectors[rd] = self.vectors[rn] & u128::from(mask(if ins & (1 << 22) != 0 { 64 } else { 32 }));
            }
            77 => {
                self.put(rd, self.pstate(), true);
            }
            78 => {
                self.set_pstate(self.reg(rd));
            }
            79 => {
                self.put(rd, u64::from(self.fpcr), true);
            }
            80 => {
                self.put(rd, u64::from(self.fpsr), true);
            }
            81 => {
                self.fpcr = self.reg(rd) as u32;
            }
            82 => {
                self.fpsr = self.reg(rd) as u32;
            }
            83 => {
                self.put(rd, 0x10, true); // DCZID_EL0: DC ZVA prohibited; libc uses stores.
            }
            84 => {
                let imm = u64::from(((ins >> 16) & 7) << 5 | ((ins >> 5) & 31));
                let cmode = (ins >> 12) & 15;
                let invert = ins & (1 << 29) != 0;
                let (bits, mut value) = match cmode {
                    0..=7 => (32, imm << ((cmode / 2) * 8)),
                    8..=11 => (16, imm << (((cmode - 8) / 2) * 8)),
                    12 | 13 => {
                        let shift = (cmode - 11) * 8;
                        (32, (imm << shift) | mask(shift))
                    }
                    14 if !invert => (8, imm),
                    14 => {
                        let mut v = 0;
                        for bit in 0..8 {
                            if imm & (1 << bit) != 0 {
                                v |= 255u64 << (bit * 8);
                            }
                        }
                        (64, v)
                    }
                    15 => {
                        if invert && ins & (1 << 30) == 0 {
                            return Err(unsupported());
                        }
                        let (e, f) = if invert { (11, 52) } else { (8, 23) };
                        let b = (imm >> 6) & 1;
                        let exp = ((b ^ 1) << (e - 1)) | ((mask(e - 3) * b) << 2) | ((imm >> 4) & 3);
                        (if invert { 64 } else { 32 }, ((imm >> 7) << (e + f)) | (exp << f) | ((imm & 15) << (f - 4)))
                    }
                    _ => unreachable!(),
                };
                if invert && cmode < 14 {
                    value = !value & mask(bits);
                }
                let mut vector = 0;
                for shift in (0..if ins & (1 << 30) != 0 { 128 } else { 64 }).step_by(bits as usize) {
                    vector |= u128::from(value) << shift;
                }
                self.vectors[rd] = if cmode < 12 && cmode & 1 != 0 {
                    if invert { self.vectors[rd] & vector } else { self.vectors[rd] | vector }
                } else {
                    vector
                };
                if ins & (1 << 30) == 0 {
                    self.vectors[rd] &= u128::from(u64::MAX);
                }
            }
            85 => {
                let imm = (ins >> 16) & 31;
                let size = imm.trailing_zeros();
                if size > 3 {
                    return Err(unsupported());
                }
                let bits = 8 << size;
                let dst = imm >> (size + 1);
                let value =
                    if ins & (1 << 29) != 0 { (self.vectors[rn] >> ((((ins >> 11) & 15) >> size) * bits)) as u64 } else { self.reg(rn) }
                        & mask(bits);
                let lane_mask = u128::from(mask(bits)) << (dst * bits);
                self.vectors[rd] = (self.vectors[rd] & !lane_mask) | (u128::from(value) << (dst * bits));
            }
            86 => {
                let imm = (ins >> 16) & 31;
                let size = imm.trailing_zeros();
                if size > 3 {
                    return Err(unsupported());
                }
                let bits = 8 << size;
                let value = u128::from(self.reg(rn) & mask(bits));
                let total = if ins & (1 << 30) != 0 { 128 } else { 64 };
                let mut vector = 0;
                for shift in (0..total).step_by(bits as usize) {
                    vector |= value << shift;
                }
                self.vectors[rd] = vector;
            }
            87 => {
                let imm = (ins >> 16) & 31;
                let size = imm.trailing_zeros();
                if size > 3 {
                    return Err(unsupported());
                }
                let bits = 8 << size;
                let index = imm >> (size + 1);
                self.put(rd, (self.vectors[rn] >> (index * bits)) as u64 & mask(bits), ins & (1 << 30) != 0);
            }
            90 => {
                // FABS / FNEG (vector), single or double lanes: clear or flip each lane's sign bit. A 64-bit
                // vector (Q = 0) clears the upper half; .1D is reserved.
                let double = ins & (1 << 22) != 0;
                let full = ins & (1 << 30) != 0;
                if double && !full {
                    return Err(unsupported());
                }
                let signs: u128 = if double { (1 << 63) | (1 << 127) } else { 0x8000_0000_8000_0000_8000_0000_8000_0000 };
                let lanes = if full { u128::MAX } else { u128::from(u64::MAX) };
                let value = self.vectors[rn] & lanes;
                self.vectors[rd] = if ins & (1 << 29) != 0 { value ^ (signs & lanes) } else { value & !signs };
            }
            91 => {
                // FABD (scalar): |a - b|, rounded once by the subtraction. The sign is cleared even on a
                // NaN result, as FPAbs does. Python's _datetime rounding uses the double form.
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let double = ins & (1 << 22) != 0;
                let format = if double { crate::float::DOUBLE } else { crate::float::SINGLE };
                let difference = format.subtract(self.vectors[rn] as u64, self.vectors[rm] as u64, self.fpcr, &mut self.fpsr);
                self.vectors[rd] = u128::from(difference & !if double { 1 << 63 } else { 1 << 31 });
            }
            92 => {
                if !crate::vector_float::execute(ins, &mut self.vectors, self.fpcr, &mut self.fpsr) {
                    return Err(unsupported());
                }
            }
            93 => {
                if !crate::vector_integer::execute(ins, &mut self.vectors, &mut self.fpsr) {
                    return Err(unsupported());
                }
            }
            103 => {
                if !crate::crypto::execute(ins, &mut self.vectors) {
                    return Err(unsupported());
                }
            }
            102 => {
                // CRC32{B,H,W,X} and the CRC32C forms.
                let poly: u32 = if ins & (1 << 12) != 0 { 0x82f6_3b78 } else { 0xedb8_8320 };
                let value = self.reg(rm);
                let mut crc = self.reg(rn) as u32;
                for i in 0..(1u32 << ((ins >> 10) & 3)) {
                    crc ^= (value >> (i * 8)) as u32 & 0xff;
                    for _ in 0..8 {
                        crc = (crc >> 1) ^ (poly & (crc & 1).wrapping_neg());
                    }
                }
                self.put(rd, u64::from(crc), false);
            }
            94 => {
                // CTR_EL0: 64-byte lines, and IDC/DIC because interpretation keeps instruction fetch coherent
                // with data writes (see `CodeCache`); guest JITs may skip cache maintenance.
                self.put(rd, 0xb444_8004, true);
            }
            95 => {
                // DC CVAU/CVAC/CVAP/CVADP/CIVAC and IC IVAU: nothing to clean or invalidate, as for CTR_EL0.
            }
            96 => {
                // CLREX
                self.reservation = None;
            }
            98 => {
                // FNMUL: the rounded product, negated (a NaN result's sign included, as FPNeg does).
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let double = ins & (1 << 22) != 0;
                let format = if double { crate::float::DOUBLE } else { crate::float::SINGLE };
                let product = format.multiply(self.vectors[rn] as u64, self.vectors[rm] as u64, self.fpcr, &mut self.fpsr);
                self.vectors[rd] = u128::from(product ^ if double { 1 << 63 } else { 1 << 31 });
            }
            99 => {
                // FCVTZS/FCVTZU (scalar, fixed-point): scale by 2^fbits exactly, then truncate and saturate.
                if self.fpcr & !0x03c00000 != 0 {
                    return Err(unsupported());
                }
                let fraction_bits = 64 - ((ins >> 10) & 63);
                if !wide && fraction_bits > 32 {
                    return Err(unsupported());
                }
                let format = if ins & (1 << 22) != 0 { crate::float::DOUBLE } else { crate::float::SINGLE };
                let mut ignored = 0;
                let scaled = format.multiply(self.vectors[rn] as u64, format.power_of_two(fraction_bits as i32), self.fpcr, &mut ignored);
                let bits = if wide { 64 } else { 32 };
                let value = format.integer(scaled, bits, ins & (1 << 16) != 0, 3, self.fpcr, &mut self.fpsr);
                self.put(rd, value, wide);
            }
            100 => {
                // SMOV: a sign-extended B or H lane to W or X, or an S lane to X.
                let imm = (ins >> 16) & 31;
                let size = imm.trailing_zeros();
                let to_x = ins & (1 << 30) != 0;
                if size > 2 || size == 2 && !to_x {
                    return Err(unsupported());
                }
                let bits = 8 << size;
                let index = imm >> (size + 1);
                let value = signed((self.vectors[rn] >> (index * bits)) as u64 & mask(bits), bits);
                self.put(rd, value, to_x);
            }
            97 => {
                // LD1-LD4 / ST1-ST4 (single structure) and LD1R-LD4R, optionally post-indexed.
                let load = ins & (1 << 22) != 0;
                let opcode = (ins >> 13) & 7;
                let s = (ins >> 12) & 1;
                let size = (ins >> 10) & 3;
                let full = ins & (1 << 30) != 0;
                let elements = ((((opcode & 1) << 1) | ((ins >> 21) & 1)) + 1) as usize;
                let (scale, index) = match opcode >> 1 {
                    0 => (0, (u32::from(full) << 3) | (s << 2) | size),
                    1 if size & 1 == 0 => (1, (u32::from(full) << 2) | (s << 1) | (size >> 1)),
                    2 if size == 0 => (2, (u32::from(full) << 1) | s),
                    2 if size == 1 && s == 0 => (3, u32::from(full)),
                    3 if load && s == 0 => (size, 0),
                    _ => return Err(unsupported()),
                };
                let bytes = 1usize << scale;
                let bits = 8 * bytes as u32;
                let base = self.base(rn);
                if load {
                    // All elements are read before any register changes, so a fault leaves them intact.
                    let mut values = [0u64; 4];
                    for (i, value) in values.iter_mut().enumerate().take(elements) {
                        *value = memory.read(base.wrapping_add((i * bytes) as u64), bytes, Access::Read)?;
                    }
                    for (i, value) in values.iter().enumerate().take(elements) {
                        let t = (rd + i) % 32;
                        self.vectors[t] = if opcode >> 1 == 3 {
                            let total = if full { 128 } else { 64 };
                            (0..total).step_by(bits as usize).fold(0, |v, at| v | (u128::from(*value) << at))
                        } else {
                            let lane = u128::from(mask(bits)) << (index * bits);
                            (self.vectors[t] & !lane) | (u128::from(*value) << (index * bits))
                        };
                    }
                } else {
                    let end = base.wrapping_add((elements * bytes) as u64);
                    if end < base || (end - 1) / 4096 != base / 4096 {
                        memory.check(base, elements * bytes, Access::Write)?;
                    }
                    for i in 0..elements {
                        let value = (self.vectors[(rd + i) % 32] >> (index * bits)) as u64 & mask(bits);
                        memory.write(base.wrapping_add((i * bytes) as u64), bytes, value)?;
                    }
                }
                if ins & (1 << 23) != 0 {
                    let offset = if rm == 31 { (elements * bytes) as u64 } else { self.reg(rm) };
                    self.put_base(rn, base.wrapping_add(offset));
                }
            }
            _ => {
                return Err(unsupported());
            }
        }
        self.pc = next;
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vector_rbit_and_scalar_compares_with_zero() {
        let mut memory = Memory::new(4096);
        let mut run = |ins: u32, input: u128| {
            let mut cpu = Cpu::new(0x1000, 0x1800);
            cpu.vectors[1] = input;
            cpu.vectors[0] = u128::MAX;
            cpu.execute(&mut memory, 0x1000, ins, classify(ins)).unwrap();
            cpu.vectors[0]
        };
        let bytes = u128::from_le_bytes([1, 2, 0x80, 0xf0, 0, 0xff, 0x55, 3, 1, 2, 0x80, 0xf0, 0, 0xff, 0x55, 4]);
        let reversed = u128::from_le_bytes([0x80, 0x40, 1, 0x0f, 0, 0xff, 0xaa, 0xc0, 0x80, 0x40, 1, 0x0f, 0, 0xff, 0xaa, 0x20]);
        // rbit v0.16b, v1.16b / rbit v0.8b, v1.8b
        assert_eq!(run(0x6e605820, bytes), reversed);
        assert_eq!(run(0x2e605820, bytes), reversed & u128::from(u64::MAX));
        // mvn v0.16b, v1.16b still inverts.
        assert_eq!(run(0x6e205820, bytes), !bytes);
        let all = u128::from(u64::MAX);
        let negative = (7u128 << 64) | u128::from(-5i64 as u64);
        let positive = (7u128 << 64) | 5;
        let zero = 7u128 << 64;
        // cmgt, cmge, cmeq, cmle, cmlt d0, d1, #0: the upper half of the result is cleared.
        for (ins, expected) in [
            (0x5ee08820u32, [0, 0, all]),
            (0x7ee08820, [0, all, all]),
            (0x5ee09820, [0, all, 0]),
            (0x7ee09820, [all, all, 0]),
            (0x5ee0a820, [all, 0, 0]),
        ] {
            assert_eq!([run(ins, negative), run(ins, zero), run(ins, positive)], expected, "{ins:#x}");
        }
    }
    #[test]
    fn arbitrary_instruction_words_do_not_panic() {
        let mut memory = Memory::new(4096);
        memory.map(0x1000, 4096, 7, &[]).unwrap();
        let mut state = 0x123456789abcdefu64;
        for _ in 0..20000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            memory.write(0x1000, 4, state as u32 as u64).unwrap();
            let mut cpu = Cpu::new(0x1000, 0x1800);
            cpu.x[..31].fill(state);
            let _ = cpu.step(&mut memory);
        }
    }
    #[test]
    fn exclusive_pairs_reservations_alignment_and_unprivileged_accesses() {
        let mut memory = Memory::new(2 * 4096);
        memory.map(0x1000, 4096, 7, &[]).unwrap();
        memory.map(0x2000, 4096, 6, &[]).unwrap();
        // Code is written once: any guest write between LDXP and STXP clears the reservation.
        let program = [0xc87f0440u32, 0xc8231444, 0x885f7c40, 0xc85ffc40, 0xc8dffc40, 0xf8408846, 0xf8018846];
        for (i, word) in program.iter().enumerate() {
            memory.write(0x1000 + 4 * i as u64, 4, u64::from(*word)).unwrap();
        }
        let exec = |cpu: &mut Cpu, memory: &mut Memory, ins: u32| {
            cpu.pc = 0x1000 + 4 * program.iter().position(|word| *word == ins).unwrap() as u64;
            cpu.step(memory)
        };
        let mut cpu = Cpu::new(0x1000, 0x1800);
        memory.write(0x2000, 8, 11).unwrap();
        memory.write(0x2008, 8, 22).unwrap();
        cpu.x[2] = 0x2000;
        (cpu.x[4], cpu.x[5]) = (33, 44);
        exec(&mut cpu, &mut memory, 0xc87f0440).unwrap(); // ldxp x0, x1, [x2]
        assert_eq!((cpu.x[0], cpu.x[1]), (11, 22));
        exec(&mut cpu, &mut memory, 0xc8231444).unwrap(); // stxp w3, x4, x5, [x2]
        assert_eq!(cpu.x[3], 0);
        assert_eq!((memory.read(0x2000, 8, Access::Read), memory.read(0x2008, 8, Access::Read)), (Ok(33), Ok(44)));
        // The reservation was consumed: a second store fails and leaves memory alone.
        (cpu.x[4], cpu.x[5]) = (0, 0);
        exec(&mut cpu, &mut memory, 0xc8231444).unwrap();
        assert_eq!(cpu.x[3], 1);
        assert_eq!(memory.read(0x2000, 8, Access::Read), Ok(33));
        // Exclusive and acquire accesses must be aligned; a failing store-exclusive does not access memory.
        cpu.x[2] = 0x2004;
        exec(&mut cpu, &mut memory, 0x885f7c40).unwrap(); // ldxr w0, [x2]
        assert_eq!(exec(&mut cpu, &mut memory, 0xc85ffc40), Err(Error::Misaligned { address: 0x2004 })); // ldaxr x0
        assert_eq!(exec(&mut cpu, &mut memory, 0xc8dffc40), Err(Error::Misaligned { address: 0x2004 })); // ldar x0
        cpu.x[2] = 0x9000;
        exec(&mut cpu, &mut memory, 0xc8231444).unwrap();
        assert_eq!(cpu.x[3], 1);
        // LDTR/STTR behave as plain unscaled accesses at EL0.
        cpu.x[2] = 0x2000;
        exec(&mut cpu, &mut memory, 0xf8408846).unwrap(); // ldtr x6, [x2, #8]
        assert_eq!(cpu.x[6], 44);
        exec(&mut cpu, &mut memory, 0xf8018846).unwrap(); // sttr x6, [x2, #24]
        assert_eq!(memory.read(0x2018, 8, Access::Read), Ok(44));
    }
    #[test]
    fn hints_are_nops_and_crc32_matches_the_check_values() {
        let mut memory = Memory::new(4096);
        memory.map(0x1000, 4096, 7, &[]).unwrap();
        let run = |memory: &mut Memory, ins: u64, crc: u32, value: u64| {
            memory.write(0x1000, 4, ins).unwrap();
            let mut cpu = Cpu::new(0x1000, 0x1800);
            cpu.x[0] = u64::from(crc);
            cpu.x[1] = value;
            cpu.step(memory).map(|_| cpu.x[0] as u32)
        };
        // xpaclri, which the base architecture defines as a NOP.
        assert_eq!(run(&mut memory, 0xd50320ff, 7, 0), Ok(7));
        let bytes =
            |memory: &mut Memory, ins: u64| !b"123456789".iter().fold(!0u32, |crc, byte| run(memory, ins, crc, u64::from(*byte)).unwrap());
        assert_eq!(bytes(&mut memory, 0x1ac14000), 0xcbf43926); // crc32b w0, w0, w1
        assert_eq!(bytes(&mut memory, 0x1ac15000), 0xe3069283); // crc32cb w0, w0, w1
        // crc32x w0, w0, x1
        assert_eq!(!run(&mut memory, 0x9ac14c00, !0, u64::from_le_bytes(*b"12345678")).unwrap(), 0x9ae0daaf);
        // crc32w with a 64-bit register size is unallocated.
        let unallocated = run(&mut memory, 0x9ac14800, 0, 0);
        assert!(matches!(unallocated, Err(Error::UnsupportedInstruction { .. })), "{unallocated:?}");
    }
    #[test]
    fn vector_fabs_and_fneg_change_only_sign_bits() {
        let mut memory = Memory::new(4096);
        memory.map(0x1000, 4096, 7, &[]).unwrap();
        let run = |memory: &mut Memory, ins: u64, value: u128| {
            memory.write(0x1000, 4, ins).unwrap();
            let mut cpu = Cpu::new(0x1000, 0x1800);
            cpu.vectors[29] = value;
            cpu.vectors[3] = u128::MAX;
            cpu.step(memory).map(|_| cpu.vectors[3])
        };
        // -0.0 and 2.5 as doubles; -1.5, 2.0, -0.0 and NaN as singles.
        let doubles = (0x4004_0000_0000_0000u128 << 64) | 0x8000_0000_0000_0000;
        let singles = 0x7fc0_0000_8000_0000_4000_0000_bfc0_0000u128;
        // fneg v3.2d, v29.2d (the word Python's float printing stopped on) and fabs v3.2d, v29.2d.
        assert_eq!(run(&mut memory, 0x6ee0fba3, doubles), Ok(doubles ^ ((1 << 63) | (1 << 127))));
        assert_eq!(run(&mut memory, 0x4ee0fba3, doubles), Ok(doubles & !((1 << 63) | (1 << 127))));
        // fneg v3.4s / fabs v3.4s; then the 64-bit forms .2s, which clear the upper half.
        let signs = 0x8000_0000_8000_0000_8000_0000_8000_0000u128;
        assert_eq!(run(&mut memory, 0x6ea0fba3, singles), Ok(singles ^ signs));
        assert_eq!(run(&mut memory, 0x4ea0fba3, singles), Ok(singles & !signs));
        assert_eq!(run(&mut memory, 0x2ea0fba3, singles), Ok((singles ^ signs) & u128::from(u64::MAX)));
        assert_eq!(run(&mut memory, 0x0ea0fba3, singles), Ok(singles & !signs & u128::from(u64::MAX)));
        // .1d is reserved.
        assert!(matches!(run(&mut memory, 0x2ee0fba3, doubles), Err(Error::UnsupportedInstruction { .. })));
    }
    #[test]
    fn scalar_fabd_rounds_the_difference_and_clears_its_sign() {
        let mut memory = Memory::new(4096);
        memory.map(0x1000, 4096, 7, &[]).unwrap();
        let run = |memory: &mut Memory, ins: u64, a: u128, b: u128| {
            memory.write(0x1000, 4, ins).unwrap();
            let mut cpu = Cpu::new(0x1000, 0x1800);
            (cpu.vectors[14], cpu.vectors[15], cpu.vectors[1]) = (a, b, u128::MAX);
            cpu.step(memory).map(|_| (cpu.vectors[1], cpu.fpsr))
        };
        let double = |v: f64| u128::from(v.to_bits());
        let single = |v: f32| u128::from(v.to_bits());
        // fabd d1, d14, d15 (the word Python's _datetime stopped on); upper bits of the result are zero.
        assert_eq!(run(&mut memory, 0x7eefd5c1, double(1.25), double(3.5)), Ok((double(2.25), 0)));
        assert_eq!(run(&mut memory, 0x7eefd5c1, double(3.5), double(1.25)), Ok((double(2.25), 0)));
        assert_eq!(run(&mut memory, 0x7eefd5c1, double(1.0), double(1.0)), Ok((double(0.0), 0)));
        // 1 - 2^-60 rounds to 1 and raises inexact.
        assert_eq!(run(&mut memory, 0x7eefd5c1, double(1.0), double(2f64.powi(-60))), Ok((double(1.0), 0x10)));
        // A NaN result is quieted and its sign cleared.
        assert_eq!(run(&mut memory, 0x7eefd5c1, double(f64::INFINITY), double(f64::INFINITY)).map(|r| r.0), Ok(0x7ff8_0000_0000_0000));
        assert_eq!(run(&mut memory, 0x7eefd5c1, double(-f64::NAN), double(1.0)).map(|r| r.0 >> 63), Ok(0));
        // fabd s1, s14, s15.
        assert_eq!(run(&mut memory, 0x7eafd5c1, single(-2.0), single(0.5)), Ok((single(2.5), 0)));
    }
    #[test]
    fn arithmetic_flags_cover_signed_overflow_and_unsigned_carry() {
        let mut cpu = Cpu::default();
        assert_eq!(cpu.arithmetic(u32::MAX as u64, 1, false, false, true), 0);
        assert_eq!(cpu.nzcv, 0b0110);
        assert_eq!(cpu.arithmetic(i32::MAX as u64, 1, false, false, true), 0x80000000);
        assert_eq!(cpu.nzcv & 0b1011, 0b1001);
        assert_eq!(cpu.arithmetic(0, 1, true, true, true), u64::MAX);
        assert_eq!(cpu.nzcv & 0b1011, 0b1000);
        assert_eq!(cpu.arithmetic(1 << 63, 1, true, true, true), i64::MAX as u64);
        assert_eq!(cpu.nzcv & 0b1011, 0b0011);
    }
}
