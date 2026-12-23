//! Fast handlers for AdvSIMD and cryptographic instructions that only touch vector registers, and
//! for LD1/ST1 of whole registers. These are the forms ciphers, hashes and their message loading
//! spend their time in; every other form stays with `Cpu::execute`.
use super::*;
use crate::crypto::{join, op as crypto, words};

const LOW: u128 = u64::MAX as u128;

/// Apply an expression to each 32-bit or 64-bit lane, written out so nothing is left to inline.
macro_rules! lanes32 {
    (|$lane:ident = $value:ident| $result:expr) => {{
        let [a, b, c, d] = words($value);
        join([
            {
                let $lane = a;
                $result
            },
            {
                let $lane = b;
                $result
            },
            {
                let $lane = c;
                $result
            },
            {
                let $lane = d;
                $result
            },
        ])
    }};
    (|$lane:ident = $value:ident, $other:ident = $second:ident| $result:expr) => {{
        let ([a, b, c, d], [e, f, g, h]) = (words($value), words($second));
        join([
            {
                let ($lane, $other) = (a, e);
                $result
            },
            {
                let ($lane, $other) = (b, f);
                $result
            },
            {
                let ($lane, $other) = (c, g);
                $result
            },
            {
                let ($lane, $other) = (d, h);
                $result
            },
        ])
    }};
}
macro_rules! lanes64 {
    (|$lane:ident = $value:ident| $result:expr) => {{
        let [a, b] = doubles($value);
        pair([
            {
                let $lane = a;
                $result
            },
            {
                let $lane = b;
                $result
            },
        ])
    }};
    (|$lane:ident = $value:ident, $other:ident = $second:ident| $result:expr) => {{
        let ([a, b], [c, d]) = (doubles($value), doubles($second));
        pair([
            {
                let ($lane, $other) = (a, c);
                $result
            },
            {
                let ($lane, $other) = (b, d);
                $result
            },
        ])
    }};
}
macro_rules! handlers {
    ($($name:ident = |$op:ident, $d:ident, $n:ident, $m:ident| $value:expr;)*) => {$(
        #[inline(never)]
        fn $name(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let Some(($op, rest)) = ops.split_first() else {
                ref_exit!(cpu, ops, base, left, meta);
            };
            let rd = p_rd($op.packed) & 31;
            let ($d, $n, $m) = (cpu.vectors[rd], cpu.vectors[p_rn($op.packed) & 31], cpu.vectors[p_rm($op.packed) & 31]);
            let _ = ($d, $m);
            cpu.vectors[rd] = $value;
            next_slice!(cpu, space, code, rest, base, left, meta)
        }
    )*};
}
/// The low half only, unless `p_a` says the instruction writes all 128 bits.
#[inline(always)]
fn sized(op: &Op, value: u128) -> u128 {
    if p_a(op.packed) != 0 { value } else { value & LOW }
}
#[inline(always)]
fn doubles(value: u128) -> [u64; 2] {
    [value as u64, (value >> 64) as u64]
}
#[inline(always)]
fn pair([low, high]: [u64; 2]) -> u128 {
    u128::from(low) | u128::from(high) << 64
}
/// The top bit of every lane of 8, 16, 32 and 64 bits.
const TOPS: [u128; 4] = [
    0x8080_8080_8080_8080_8080_8080_8080_8080,
    0x8000_8000_8000_8000_8000_8000_8000_8000,
    0x8000_0000_8000_0000_8000_0000_8000_0000,
    0x8000_0000_0000_0000_8000_0000_0000_0000,
];
/// Products of two 32-bit lanes of `n` (the upper two when `p_a`) and lane `imm` of `m`.
#[inline(always)]
fn products(op: &Op, n: u128, m: u128) -> [u64; 2] {
    let n = if p_a(op.packed) != 0 { (n >> 64) as u64 } else { n as u64 };
    let factor = u64::from((m >> ((op.imm & 3) * 32)) as u32);
    [u64::from(n as u32) * factor, (n >> 32) * factor]
}
#[inline(always)]
fn lookup(table: u128, indexes: u128) -> u128 {
    let (table, indexes) = (table.to_le_bytes(), indexes.to_le_bytes());
    let mut result = [0; 16];
    let mut i = 0;
    while i < 16 {
        let index = indexes[i];
        result[i] = if index < 16 { table[usize::from(index)] } else { 0 };
        i += 1;
    }
    u128::from_le_bytes(result)
}

handlers! {
    v_aese = |op, d, n, m| crypto::aese(d, n, m);
    v_aesd = |op, d, n, m| crypto::aesd(d, n, m);
    v_aesmc = |op, d, n, m| crypto::aesmc(d, n, m);
    v_aesimc = |op, d, n, m| crypto::aesimc(d, n, m);
    v_sha1h = |op, d, n, m| crypto::sha1h(d, n, m);
    v_sha1c = |op, d, n, m| crypto::sha1c(d, n, m);
    v_sha1p = |op, d, n, m| crypto::sha1p(d, n, m);
    v_sha1m = |op, d, n, m| crypto::sha1m(d, n, m);
    v_sha1su0 = |op, d, n, m| crypto::sha1su0(d, n, m);
    v_sha1su1 = |op, d, n, m| crypto::sha1su1(d, n, m);
    v_sha256h = |op, d, n, m| crypto::sha256h(d, n, m);
    v_sha256h2 = |op, d, n, m| crypto::sha256h2(d, n, m);
    v_sha256su0 = |op, d, n, m| crypto::sha256su0(d, n, m);
    v_sha256su1 = |op, d, n, m| crypto::sha256su1(d, n, m);
    v_pmull = |op, d, n, m| crypto::pmull(d, n, m);
    v_pmull2 = |op, d, n, m| crypto::pmull2(d, n, m);
    v_add = |op, d, n, m| {
        let top = TOPS[op.imm as usize & 3];
        sized(op, (n & !top).wrapping_add(m & !top) ^ ((n ^ m) & top))
    };
    v_sub = |op, d, n, m| {
        let top = TOPS[op.imm as usize & 3];
        sized(op, (n | top).wrapping_sub(m & !top) ^ ((n ^ !m) & top))
    };
    v_add32 = |op, d, n, m| sized(op, lanes32!(|n = n, m = m| n.wrapping_add(m)));
    v_ushr32 = |op, d, n, m| sized(op, lanes32!(|n = n| (u64::from(n) >> (op.imm & 63)) as u32));
    v_ushr64 = |op, d, n, m| lanes64!(|n = n| if op.imm < 64 { n >> op.imm } else { 0 });
    v_shl32 = |op, d, n, m| sized(op, lanes32!(|n = n| n << (op.imm & 31)));
    v_shl64 = |op, d, n, m| sized(op, lanes64!(|n = n| n << (op.imm & 63)));
    v_sli32 = |op, d, n, m| {
        let shift = op.imm & 31;
        sized(op, lanes32!(|n = n, d = d| n << shift | d & !(u32::MAX << shift)))
    };
    v_sli64 = |op, d, n, m| {
        let shift = op.imm & 63;
        lanes64!(|n = n, d = d| n << shift | d & !(u64::MAX << shift))
    };
    v_shrn = |op, d, n, m| {
        let [low, high] = doubles(n);
        let shift = op.imm & 63;
        u128::from((low >> shift) & 0xffff_ffff | (high >> shift) << 32)
    };
    v_umull = |op, d, n, m| pair(products(op, n, m));
    v_umlal = |op, d, n, m| {
        let ([d0, d1], [p0, p1]) = (doubles(d), products(op, n, m));
        pair([d0.wrapping_add(p0), d1.wrapping_add(p1)])
    };
    v_ext = |op, d, n, m| n >> (op.imm & 127) | m << (128 - (op.imm & 127));
    v_tbl = |op, d, n, m| lookup(n, m);
    v_rev32_halves = |op, d, n, m| lanes32!(|n = n| n.rotate_left(16));
    v_rev32_bytes = |op, d, n, m| lanes32!(|n = n| n.swap_bytes());
    v_rev64_bytes = |op, d, n, m| lanes64!(|n = n| n.swap_bytes());
    v_dup_d = |op, d, n, m| (n >> (op.imm & 64)) & LOW;
    v_ins_low = |op, d, n, m| d & !LOW | (n >> (op.imm & 64)) & LOW;
    v_ins_high = |op, d, n, m| d & LOW | (n >> (op.imm & 64)) << 64;
}

#[inline(never)]
fn v_ld1(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let (address, count) = (cpu.x[p_rn(op.packed)], usize::from(p_a(op.packed)).min(4));
    let mut loaded = [0u128; 4];
    for (i, value) in loaded[..count].iter_mut().enumerate() {
        // Nothing has changed yet, so a miss leaves the whole instruction to the reference path.
        let Some(bytes) = space.load(address.wrapping_add(i as u64 * 16)) else { ref_exit!(cpu, ops, base, left, meta) };
        *value = u128::from_le_bytes(bytes);
    }
    for (i, value) in loaded[..count].iter().enumerate() {
        cpu.vectors[(p_rd(op.packed) + i) & 31] = *value;
    }
    if p_b(op.packed) != 0 {
        cpu.x[p_rn(op.packed)] = address.wrapping_add(cpu.x[p_rm(op.packed)]).wrapping_add(u64::from(op.imm));
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}
#[inline(never)]
fn v_st1(cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
    let Some((op, rest)) = ops.split_first() else {
        ref_exit!(cpu, ops, base, left, meta);
    };
    let (address, count) = (cpu.x[p_rn(op.packed)], usize::from(p_a(op.packed)).min(4));
    // Within one page either every register can be stored or none can.
    if (address & 4095) as usize + count * 16 > 4096 {
        ref_exit!(cpu, ops, base, left, meta);
    }
    for i in 0..count {
        if !space.store(address.wrapping_add(i as u64 * 16), cpu.vectors[(p_rd(op.packed) + i) & 31].to_le_bytes()) {
            ref_exit!(cpu, ops, base, left, meta);
        }
    }
    if p_b(op.packed) != 0 {
        cpu.x[p_rn(op.packed)] = address.wrapping_add(cpu.x[p_rm(op.packed)]).wrapping_add(u64::from(op.imm));
    }
    next_slice!(cpu, space, code, rest, base, left, meta)
}

/// `first` then `second`, two instructions that programs issue back to back: a cipher round's AESE
/// and AESMC (or AESD and AESIMC), and the two halves of four SHA-256 rounds.
macro_rules! paired {
    ($($name:ident = |$cpu:ident, $a:ident, $b:ident| $body:block)*) => {$(
        #[inline(never)]
        fn $name($cpu: &mut Cpu, space: &mut AddressSpace, code: &CodeTable, ops: &[Op], base: u64, left: u64, meta: usize) -> u64 {
            let [first, second, rest @ ..] = ops else {
                ref_exit!($cpu, ops, base, left, meta);
            };
            let ($a, $b) = (first.packed, second.packed);
            $body
            next_slice!($cpu, space, code, rest, base, left, meta)
        }
    )*};
}
paired! {
    v_aes_round = |cpu, a, b| {
        let state = crypto::aese(cpu.vectors[p_rd(a) & 31], cpu.vectors[p_rn(a) & 31], 0);
        cpu.vectors[p_rd(a) & 31] = state;
        cpu.vectors[p_rd(b) & 31] = crypto::aesmc(0, state, 0);
    }
    v_aes_inverse_round = |cpu, a, b| {
        let state = crypto::aesd(cpu.vectors[p_rd(a) & 31], cpu.vectors[p_rn(a) & 31], 0);
        cpu.vectors[p_rd(a) & 31] = state;
        cpu.vectors[p_rd(b) & 31] = crypto::aesimc(0, state, 0);
    }
    v_sha256_rounds = |cpu, a, b| {
        let (abcd, efgh, w) = (cpu.vectors[p_rd(a) & 31], cpu.vectors[p_rn(a) & 31], cpu.vectors[p_rm(a) & 31]);
        let (next_abcd, next_efgh) = crate::crypto::sha256(abcd, efgh, w);
        cpu.vectors[p_rd(a) & 31] = next_abcd;
        // The second half works from a copy of the old a..d; anything else is computed on its own.
        let (d, n, m) = (cpu.vectors[p_rd(b) & 31], cpu.vectors[p_rn(b) & 31], cpu.vectors[p_rm(b) & 31]);
        cpu.vectors[p_rd(b) & 31] = if (n, d, m) == (abcd, efgh, w) { next_efgh } else { crypto::sha256h2(d, n, m) };
    }
}
/// One op for the pair `a`, `b`, whose first instruction `lower` turned into `first`.
pub(super) fn fuse(a: u32, b: u32, first: &Op) -> Option<Op> {
    let handler: Handler = match (a & 0xffff_fc00, b & 0xffff_fc00) {
        (0x4e28_4800, 0x4e28_6800) if (b >> 5) & 31 == a & 31 => v_aes_round,
        (0x4e28_5800, 0x4e28_7800) if (b >> 5) & 31 == a & 31 => v_aes_inverse_round,
        _ if a & 0xffe0_fc00 == 0x5e00_4000 && b & 0xffe0_fc00 == 0x5e00_5000 => v_sha256_rounds,
        _ => return None,
    };
    Some(Op { handler, ..*first })
}

/// The fast form of the vector instruction `ins`, or `None` to leave it to `Cpu::execute`.
pub(super) fn lower(ins: u32) -> Option<Op> {
    let (rd, rn, rm) = ((ins & 31) as u8, ((ins >> 5) & 31) as u8, ((ins >> 16) & 31) as u8);
    let full = (ins >> 30) as u8 & 1;
    let op = |handler: Handler, imm: u32| Some(Op { handler, packed: pack(rd, rn, rm, full, 0, 0), imm });
    // Shift by immediate: `immh:immb` holds the lane size and the shift together.
    let encoded = (ins >> 16) & 127;
    match ins & 0xffff_fc00 {
        0x4e28_4800 => return op(v_aese, 0),
        0x4e28_5800 => return op(v_aesd, 0),
        0x4e28_6800 => return op(v_aesmc, 0),
        0x4e28_7800 => return op(v_aesimc, 0),
        0x5e28_0800 => return op(v_sha1h, 0),
        0x5e28_1800 => return op(v_sha1su1, 0),
        0x5e28_2800 => return op(v_sha256su0, 0),
        0x6e60_0800 => return op(v_rev32_halves, 0),
        0x6e20_0800 => return op(v_rev32_bytes, 0),
        0x4e20_0800 => return op(v_rev64_bytes, 0),
        0x0ea1_2800 => return op(v_shrn, 0), // XTN: a narrowing shift by zero
        0x5e08_0400 => return op(v_dup_d, 0),
        0x5e18_0400 => return op(v_dup_d, 64),
        0x6e08_0400 => return op(v_ins_low, 0),
        0x6e08_4400 => return op(v_ins_low, 64),
        0x6e18_0400 => return op(v_ins_high, 0),
        0x6e18_4400 => return op(v_ins_high, 64),
        _ => {}
    }
    match ins & 0xffe0_fc00 {
        0x5e00_0000 => return op(v_sha1c, 0),
        0x5e00_1000 => return op(v_sha1p, 0),
        0x5e00_2000 => return op(v_sha1m, 0),
        0x5e00_3000 => return op(v_sha1su0, 0),
        0x5e00_4000 => return op(v_sha256h, 0),
        0x5e00_5000 => return op(v_sha256h2, 0),
        0x5e00_6000 => return op(v_sha256su1, 0),
        0x0ee0_e000 => return op(v_pmull, 0),
        0x4ee0_e000 => return op(v_pmull2, 0),
        0x4e00_0000 => return op(v_tbl, 0),
        0x2f20_0400 | 0x6f20_0400 => return op(v_ushr32, 64 - encoded),
        0x0f20_5400 | 0x4f20_5400 => return op(v_shl32, encoded - 32),
        0x2f20_5400 | 0x6f20_5400 => return op(v_sli32, encoded - 32),
        0x0f20_8400 => return op(v_shrn, 64 - encoded),
        _ => {}
    }
    match ins & 0xffc0_fc00 {
        0x6f40_0400 => return op(v_ushr64, 128 - encoded),
        // The scalar form clears the upper half.
        0x5f40_5400 => return Some(Op { handler: v_shl64, packed: pack(rd, rn, rm, 0, 0, 0), imm: encoded - 64 }),
        0x4f40_5400 => return op(v_shl64, encoded - 64),
        0x6f40_5400 => return op(v_sli64, encoded - 64),
        _ => {}
    }
    let size = (ins >> 22) & 3;
    match ins & 0xbf20_fc00 {
        0x0e20_8400 if size == 2 => return op(v_add32, 0),
        0x0e20_8400 if size != 3 || full != 0 => return op(v_add, size),
        0x2e20_8400 if size != 3 || full != 0 => return op(v_sub, size),
        _ => {}
    }
    match ins & 0xbfc0_f400 {
        0x2f80_2000 => return op(v_umlal, ((ins >> 11) & 1) << 1 | (ins >> 21) & 1),
        0x2f80_a000 => return op(v_umull, ((ins >> 11) & 1) << 1 | (ins >> 21) & 1),
        _ => {}
    }
    if ins & 0xffe0_8400 == 0x6e00_0000 {
        let bits = ((ins >> 11) & 15) * 8;
        return if bits == 0 { None } else { op(v_ext, bits) };
    }
    if ins & 0xff20_0000 == 0x4c00_0000 {
        let count = match (ins >> 12) & 15 {
            7 => 1,
            10 => 2,
            6 => 3,
            2 => 4,
            _ => return None,
        };
        let post = ins & (1 << 23) != 0;
        if !post && rm != 0 {
            return None;
        }
        // Post-index by a register, or by the bytes transferred when that field is 31.
        let (index, bytes) = if post && rm == 31 { (ZR as u8, u32::from(count) * 16) } else { (rm, 0) };
        let handler: Handler = if ins & (1 << 22) != 0 { v_ld1 } else { v_st1 };
        let rn = if rn == 31 { SP as u8 } else { rn };
        return Some(Op { handler, packed: pack(rd, rn, index, count, u8::from(post), 0), imm: bytes });
    }
    None
}
