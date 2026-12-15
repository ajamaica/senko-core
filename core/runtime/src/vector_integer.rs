//! Advanced SIMD integer operations not decoded by `Cpu::step`'s own arms. Earlier arms
//! keep precedence, so these groups only see the encodings those arms leave behind.

fn mask(bits: u32) -> u64 {
    if bits == 64 { u64::MAX } else { (1 << bits) - 1 }
}
fn lane(value: u128, index: u32, bits: u32) -> u64 {
    (value >> (index * bits)) as u64 & mask(bits)
}
/// An element as a mathematical integer.
fn int(value: u64, bits: u32, unsigned: bool) -> i128 {
    if unsigned { i128::from(value) } else { i128::from((value << (64 - bits)) as i64 >> (64 - bits)) }
}
/// SatQ: clamp to the element range, setting FPSR.QC when it changes the value.
fn saturate(value: i128, bits: u32, unsigned: bool, status: &mut u32) -> u64 {
    let (min, max) = if unsigned { (0, (1i128 << bits) - 1) } else { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) };
    if value < min || value > max {
        *status |= 1 << 27;
    }
    value.clamp(min, max) as u64 & mask(bits)
}

#[derive(Clone, Copy)]
struct Shape {
    bits: u32,
    lanes: u32,
}
impl Shape {
    /// Lanes chosen by size (bits 23:22) and Q (bit 30); a scalar form has one lane.
    fn new(ins: u32, scalar: bool) -> Option<Self> {
        let bits = 8 << ((ins >> 22) & 3);
        let full = ins & (1 << 30) != 0;
        if !scalar && bits == 64 && !full {
            return None; // .1D is reserved.
        }
        Some(Self {
            bits,
            lanes: if scalar {
                1
            } else if full {
                128 / bits
            } else {
                64 / bits
            },
        })
    }
    fn map(self, mut f: impl FnMut(u32) -> u64) -> u128 {
        (0..self.lanes).fold(0, |out, i| out | (u128::from(f(i) & mask(self.bits)) << (i * self.bits)))
    }
}

/// The register-shift family: shift by the signed low byte of each `b` lane, optionally
/// rounding and saturating. Right shifts beyond 65 places give the same result as 65.
fn shift(a: i128, amount: i8, bits: u32, unsigned: bool, round: bool, saturating: bool, status: &mut u32) -> u64 {
    let amount = i32::from(amount);
    let value = if amount >= 0 {
        if a == 0 {
            0
        } else if amount >= 64 {
            // Every bit leaves the element: zero, or the saturated extreme.
            if saturating {
                return saturate(if a < 0 { i128::MIN } else { i128::MAX }, bits, unsigned, status);
            }
            0
        } else {
            a << amount
        }
    } else {
        let places = (-amount).min(65) as u32;
        let rounding = if round { 1i128 << (places - 1) } else { 0 };
        (a + rounding) >> places
    };
    if saturating { saturate(value, bits, unsigned, status) } else { value as u64 & mask(bits) }
}

/// Integer three-same: `0 Q U 01110 size 1 Rm opcode 1 Rn Rd`, and scalar `01 U 11110 ...`.
fn three_same(ins: u32, scalar: bool, d: u128, n: u128, m: u128, status: &mut u32) -> Option<u128> {
    let unsigned = ins & (1 << 29) != 0;
    let opcode = (ins >> 11) & 31;
    let s = Shape::new(ins, scalar)?;
    let bits = s.bits;
    let scalar_form = match opcode {
        0x06 | 0x07 | 0x11 | 0x08 | 0x0a => bits == 64,
        0x09 | 0x0b => true,
        0x16 => matches!(bits, 16 | 32),
        _ => false,
    };
    if scalar && !scalar_form {
        return None;
    }
    match opcode {
        0x16 if !matches!(bits, 16 | 32) => return None,
        0x13 if unsigned && bits != 8 => return None,
        0x12 | 0x13 if bits == 64 => return None,
        0x00..=0x02 | 0x04 | 0x0c..=0x0f if bits == 64 => return None,
        0x00..=0x02 | 0x04 | 0x06..=0x0f | 0x11..=0x13 | 0x16 => {}
        _ => return None,
    }
    Some(s.map(|i| {
        let (x, y, acc) = (lane(n, i, bits), lane(m, i, bits), lane(d, i, bits));
        let (a, b) = (int(x, bits, unsigned), int(y, bits, unsigned));
        match opcode {
            0x00 => ((a + b) >> 1) as u64,
            0x02 => ((a + b + 1) >> 1) as u64,
            0x04 => ((a - b) >> 1) as u64,
            // CMGT/CMHI, CMGE/CMHS, CMTST/CMEQ: all ones when true.
            0x06 => 0u64.wrapping_sub(u64::from(a > b)),
            0x07 => 0u64.wrapping_sub(u64::from(a >= b)),
            0x11 if unsigned => 0u64.wrapping_sub(u64::from(x == y)),
            0x11 => 0u64.wrapping_sub(u64::from(x & y != 0)),
            0x08..=0x0b => {
                let saturating = opcode & 1 != 0;
                shift(a, y as u8 as i8, bits, unsigned, opcode & 2 != 0, saturating, status)
            }
            0x0c => a.max(b) as u64,
            0x0d => a.min(b) as u64,
            0x0e => (a - b).unsigned_abs() as u64,
            0x0f => acc.wrapping_add((a - b).unsigned_abs() as u64),
            0x12 => {
                let product = x.wrapping_mul(y);
                if unsigned { acc.wrapping_sub(product) } else { acc.wrapping_add(product) }
            }
            0x13 if unsigned => {
                // PMUL: carry-less product of bytes, truncated to the low byte.
                (0..8).filter(|bit| y & (1 << bit) != 0).fold(0, |product, bit| product ^ (x << bit))
            }
            0x13 => x.wrapping_mul(y),
            _ => {
                // SQDMULH / SQRDMULH: the high half of the doubled product.
                let a = int(x, bits, false);
                let b = int(y, bits, false);
                let rounding = if unsigned { 1i128 << (bits - 1) } else { 0 };
                saturate((2 * a * b + rounding) >> bits, bits, false, status)
            }
        }
    }))
}

/// Placement of a narrow result: the low half of Vd (upper cleared), or for the "2" forms the high
/// half with the low half kept.
fn place_narrow(d: u128, value: u128, upper: bool) -> u128 {
    if upper { (d & u128::from(u64::MAX)) | (value << 64) } else { value }
}

/// Three-different: `0 Q U 01110 size 1 Rm opcode 00 Rn Rd`; scalar `01 U 11110 ...` for the
/// saturating doubling forms. Long and wide forms read the low or (Q, the "2" forms) high half.
fn three_different(ins: u32, scalar: bool, d: u128, n: u128, m: u128, status: &mut u32) -> Option<u128> {
    let unsigned = ins & (1 << 29) != 0;
    let opcode = (ins >> 12) & 15;
    let size = (ins >> 22) & 3;
    let doubling = matches!(opcode, 9 | 11 | 13);
    if size == 3 || opcode == 15 || doubling && (unsigned || !matches!(size, 1 | 2)) || scalar && !doubling {
        return None;
    }
    // PMULL of 64-bit lanes belongs to the cryptographic extension, which is not advertised.
    if opcode == 14 && (unsigned || size != 0) {
        return None;
    }
    let e = 8 << size;
    let w = 2 * e;
    let upper = !scalar && ins & (1 << 30) != 0;
    let half = |value: u128| if upper { value >> 64 } else { value };
    let lanes = if scalar { 1 } else { 64 / e };
    if matches!(opcode, 4 | 6) {
        // ADDHN/RADDHN/SUBHN/RSUBHN: the high half of each wide sum or difference.
        let rounding = if unsigned { 1u128 << (e - 1) } else { 0 };
        let mut out = 0u128;
        for i in 0..lanes {
            let (a, b) = (u128::from(lane(n, i, w)), u128::from(lane(m, i, w)));
            let value = if opcode == 4 { a + b } else { a.wrapping_sub(b) }.wrapping_add(rounding) & u128::from(mask(w));
            out |= ((value >> e) & u128::from(mask(e))) << (i * e);
        }
        return Some(place_narrow(d, out, ins & (1 << 30) != 0));
    }
    let s = Shape { bits: w, lanes };
    Some(s.map(|i| {
        let a = int(lane(half(n), i, e), e, unsigned);
        let b = int(lane(half(m), i, e), e, unsigned);
        let wide_n = int(lane(n, i, w), w, unsigned);
        let acc = int(lane(d, i, w), w, !doubling && unsigned);
        let value = match opcode {
            0 => a + b,
            1 => wide_n + b,
            2 => a - b,
            3 => wide_n - b,
            5 => acc + (a - b).abs(),
            7 => (a - b).abs(),
            8 => acc + a * b,
            10 => acc - a * b,
            12 => a * b,
            14 => {
                let (x, y) = (lane(half(n), i, e), lane(half(m), i, e));
                return (0..8).filter(|bit| y & (1 << bit) != 0).fold(0, |product, bit| product ^ (x << bit));
            }
            _ => {
                let product = int(saturate(2 * a * b, w, false, status), w, false);
                return match opcode {
                    9 => saturate(acc + product, w, false, status),
                    11 => saturate(acc - product, w, false, status),
                    _ => product as u64,
                };
            }
        };
        value as u64
    }))
}

/// Integer by-element: `0 Q U 01111 size L M Rm opcode H 0 Rn Rd` and the scalar saturating forms.
/// Halfword elements index with H:L:M from V0-V15; words with H:L from any register.
fn element(ins: u32, scalar: bool, d: u128, n: u128, v: &[u128; 32], status: &mut u32) -> Option<u128> {
    let unsigned = ins & (1 << 29) != 0;
    let size = (ins >> 22) & 3;
    let opcode = (ins >> 12) & 15;
    if !matches!(size, 1 | 2) {
        return None;
    }
    let (l, m_bit, h) = ((ins >> 21) & 1, (ins >> 20) & 1, (ins >> 11) & 1);
    let (index, rm) = if size == 1 { ((h << 2) | (l << 1) | m_bit, (ins >> 16) & 15) } else { ((h << 1) | l, (ins >> 16) & 31) };
    let e = 8 << size;
    let b_raw = lane(v[rm as usize], index, e);
    let long = matches!(opcode, 2 | 3 | 6 | 7 | 10 | 11);
    let doubling = matches!(opcode, 3 | 7 | 11);
    match (unsigned, opcode) {
        (true, 0 | 4) | (false, 8) if !scalar => {}
        (_, 2 | 6 | 10) if !scalar => {}
        (false, 3 | 7 | 11 | 12 | 13) => {}
        _ => return None,
    }
    if !long {
        let s = Shape::new(ins, scalar)?;
        return Some(s.map(|i| {
            let (x, acc) = (lane(n, i, e), lane(d, i, e));
            match opcode {
                0 => acc.wrapping_add(x.wrapping_mul(b_raw)),
                4 => acc.wrapping_sub(x.wrapping_mul(b_raw)),
                8 => x.wrapping_mul(b_raw),
                _ => {
                    let rounding = if opcode == 13 { 1i128 << (e - 1) } else { 0 };
                    saturate((2 * int(x, e, false) * int(b_raw, e, false) + rounding) >> e, e, false, status)
                }
            }
        }));
    }
    let w = 2 * e;
    let upper = !scalar && ins & (1 << 30) != 0;
    let source = if upper { n >> 64 } else { n };
    let s = Shape { bits: w, lanes: if scalar { 1 } else { 64 / e } };
    Some(s.map(|i| {
        let a = int(lane(source, i, e), e, unsigned && !doubling);
        let b = int(b_raw, e, unsigned && !doubling);
        let acc = int(lane(d, i, w), w, unsigned && !doubling);
        if doubling {
            let product = int(saturate(2 * a * b, w, false, status), w, false);
            return match opcode {
                3 => saturate(acc + product, w, false, status),
                7 => saturate(acc - product, w, false, status),
                _ => product as u64,
            };
        }
        (match opcode {
            2 => acc + a * b,
            6 => acc - a * b,
            _ => a * b,
        }) as u64
    }))
}

/// Shift by immediate: `0 Q U 011110 immh immb opcode 1 Rn Rd`, and scalar `01 U 111110 ...`.
/// The element size is the highest set bit of immh; FP fixed-point conversions live in `vector_float`.
fn shift_immediate(ins: u32, scalar: bool, d: u128, n: u128, status: &mut u32) -> Option<u128> {
    let unsigned = ins & (1 << 29) != 0;
    let full = ins & (1 << 30) != 0;
    let immh = (ins >> 19) & 15;
    let imm = (ins >> 16) & 127;
    let opcode = (ins >> 11) & 31;
    let e = 8u32 << (31 - immh.leading_zeros());
    let right = 2 * e - imm;
    let left = imm - e;
    let narrowing = matches!(opcode, 0x10..=0x13);
    if narrowing || opcode == 0x14 {
        // The narrow element is e; the wide one 2e, so immh=1xxx is reserved.
        if e == 64 || scalar && opcode == 0x14 {
            return None;
        }
        let w = 2 * e;
        if opcode == 0x14 {
            // SSHLL/USHLL (SXTL/UXTL when the shift is zero).
            let source = if full { n >> 64 } else { n };
            let s = Shape { bits: w, lanes: 64 / e };
            return Some(s.map(|i| (int(lane(source, i, e), e, unsigned) << left) as u64));
        }
        let round = opcode & 1 != 0;
        let (signed_source, saturating, unsigned_result) = match (unsigned, opcode & 2 != 0) {
            (false, false) => (false, false, false), // SHRN/RSHRN: plain truncation.
            (true, false) => (true, true, true),     // SQSHRUN/SQRSHRUN
            (false, true) => (true, true, false),    // SQSHRN/SQRSHRN
            (true, true) => (false, true, true),     // UQSHRN/UQRSHRN
        };
        if scalar && !saturating {
            return None;
        }
        let lanes = if scalar { 1 } else { 64 / e };
        let mut out = 0u128;
        for i in 0..lanes {
            let a = int(lane(n, i, w), w, !signed_source);
            let value = (a + if round { 1i128 << (right - 1) } else { 0 }) >> right;
            let narrow = if saturating { saturate(value, e, unsigned_result, status) } else { value as u64 & mask(e) };
            out |= u128::from(narrow) << (i * e);
        }
        return Some(if scalar { out } else { place_narrow(d, out, full) });
    }
    let scalar_form = match opcode {
        0x00 | 0x02 | 0x04 | 0x06 | 0x08 | 0x0a => e == 64,
        0x0c | 0x0e => true,
        _ => false,
    };
    if scalar && !scalar_form || opcode == 0x08 && !unsigned || opcode == 0x0c && !unsigned {
        return None;
    }
    let s = Shape {
        bits: e,
        lanes: if scalar {
            1
        } else if full {
            128 / e
        } else {
            64 / e
        },
    };
    if !scalar && e == 64 && !full {
        return None;
    }
    let all = mask(e);
    let value = |i: u32, status: &mut u32| -> Option<u64> {
        let x = lane(n, i, e);
        let acc = lane(d, i, e);
        let a = int(x, e, unsigned);
        Some(match opcode {
            0x00 | 0x02 | 0x04 | 0x06 => {
                let rounding = if opcode & 4 != 0 { 1i128 << (right - 1) } else { 0 };
                let shifted = ((a + rounding) >> right) as u64 & all;
                if opcode & 2 != 0 { acc.wrapping_add(shifted) & all } else { shifted }
            }
            0x08 => {
                // SRI keeps the top `right` bits of each destination lane.
                let keep = if right == 64 { 0 } else { all >> right };
                (acc & !keep) | (x.checked_shr(right).unwrap_or(0) & keep)
            }
            0x0a if unsigned => {
                let insert = (all << left) & all;
                (acc & !insert) | ((x << left) & insert)
            }
            0x0a => (x << left) & all,
            0x0c => saturate(int(x, e, false) << left, e, true, status),
            0x0e => saturate(a << left, e, unsigned, status),
            _ => return None,
        })
    };
    let mut out = 0u128;
    for i in 0..s.lanes {
        out |= u128::from(value(i, status)?) << (i * e);
    }
    Some(out)
}

/// SADDLP/UADDLP and SADALP/UADALP: adjacent lane pairs summed into double-width lanes,
/// optionally accumulating. `0 Q U 01110 size 10000 0a010 10 Rn Rd`.
fn pairwise_long(ins: u32, d: u128, n: u128) -> Option<u128> {
    let size = (ins >> 22) & 3;
    if size == 3 {
        return None;
    }
    let unsigned = ins & (1 << 29) != 0;
    let accumulate = ins & (1 << 14) != 0;
    let e = 8 << size;
    let s = Shape { bits: 2 * e, lanes: if ins & (1 << 30) != 0 { 64 / e } else { 32 / e } };
    Some(s.map(|i| {
        let sum = int(lane(n, 2 * i, e), e, unsigned) + int(lane(n, 2 * i + 1, e), e, unsigned);
        let acc = if accumulate { i128::from(lane(d, i, 2 * e)) } else { 0 };
        (sum + acc) as u64
    }))
}

/// SUQADD (signed lanes plus unsigned, saturating signed) and USQADD (the reverse), vector or scalar.
fn accumulate_opposite(ins: u32, scalar: bool, d: u128, n: u128, status: &mut u32) -> Option<u128> {
    let s = Shape::new(ins, scalar)?;
    let unsigned = ins & (1 << 29) != 0;
    Some(s.map(|i| {
        let sum = int(lane(d, i, s.bits), s.bits, unsigned) + int(lane(n, i, s.bits), s.bits, !unsigned);
        saturate(sum, s.bits, unsigned, status)
    }))
}

/// SADDLV/UADDLV: every lane summed into one double-width result (no .2S/.2D forms).
fn add_long_across(ins: u32, n: u128) -> Option<u128> {
    let size = (ins >> 22) & 3;
    let full = ins & (1 << 30) != 0;
    if size == 3 || size == 2 && !full {
        return None;
    }
    let e = 8 << size;
    let lanes = if full { 128 / e } else { 64 / e };
    let unsigned = ins & (1 << 29) != 0;
    let sum: i128 = (0..lanes).map(|i| int(lane(n, i, e), e, unsigned)).sum();
    Some(u128::from(sum as u64 & mask(2 * e)))
}

/// Two-register misc: `0 Q U 01110 size 10000 opcode 10 Rn Rd`, for the forms not decoded elsewhere:
/// CLS/CLZ, SQABS/SQNEG, SQXTUN, SQXTN/UQXTN and SHLL.
fn two_misc(ins: u32, d: u128, n: u128, status: &mut u32) -> Option<u128> {
    let unsigned = ins & (1 << 29) != 0;
    let upper = ins & (1 << 30) != 0;
    let bits = 8u32 << ((ins >> 22) & 3);
    let opcode = ins & 0x1f3ffc00;
    match opcode {
        0x0e204800 if bits < 64 => Some(Shape::new(ins, false)?.map(|i| {
            let a = lane(n, i, bits);
            if unsigned {
                u64::from((a << (64 - bits)).leading_zeros().min(bits))
            } else {
                let sign = (a >> (bits - 1)) & 1;
                (0..bits - 1).rev().take_while(|at| (a >> at) & 1 == sign).count() as u64
            }
        })),
        0x0e207800 => Some(Shape::new(ins, false)?.map(|i| {
            let a = int(lane(n, i, bits), bits, false);
            saturate(if unsigned { -a } else { a.abs() }, bits, false, status)
        })),
        // XTN shares SQXTUN's opcode with U clear, and an earlier arm decodes it.
        0x0e212800 if !unsigned => None,
        0x0e212800 | 0x0e214800 if bits < 64 => {
            let source_unsigned = unsigned && opcode == 0x0e214800;
            let value = (0..64 / bits).fold(0u128, |out, i| {
                let a = int(lane(n, i, bits * 2), bits * 2, source_unsigned);
                out | (u128::from(saturate(a, bits, unsigned, status)) << (i * bits))
            });
            Some(place_narrow(d, value, upper))
        }
        0x0e213800 if unsigned && bits < 64 => {
            let half = if upper { n >> 64 } else { n };
            Some((0..64 / bits).fold(0, |out, i| out | (u128::from(lane(half, i, bits)) << (bits + i * bits * 2))))
        }
        _ => None,
    }
}

/// Whether `ins` is one of the encodings `execute` performs. Decoding is exact: the instruction
/// is tried on a zeroed register file, which is a pure function of the word.
pub(crate) fn decodes(ins: u32) -> bool {
    let mut scratch = [0u128; 32];
    execute(ins, &mut scratch, &mut 0)
}

/// Executes `ins`; `false` leaves it unsupported without changing any state.
pub(crate) fn execute(ins: u32, v: &mut [u128; 32], status: &mut u32) -> bool {
    let rd = (ins & 31) as usize;
    let rn = ((ins >> 5) & 31) as usize;
    let rm = ((ins >> 16) & 31) as usize;
    let scalar = ins & (1 << 28) != 0;
    let mut flags = *status;
    let vector_or_scalar =
        |vector_mask: u32, vector: u32| ins & vector_mask == vector || ins & (vector_mask | 0x40000000) == vector | 0x50000000;
    let result = if vector_or_scalar(0x9f200400, 0x0e200400) {
        three_same(ins, scalar, v[rd], v[rn], v[rm], &mut flags)
    } else if vector_or_scalar(0x9f200c00, 0x0e200000) {
        three_different(ins, scalar, v[rd], v[rn], v[rm], &mut flags)
    } else if vector_or_scalar(0x9f000400, 0x0f000000) {
        element(ins, scalar, v[rd], v[rn], v, &mut flags)
    } else if vector_or_scalar(0x9f800400, 0x0f000400) && ins & 0x00780000 != 0 {
        shift_immediate(ins, scalar, v[rd], v[rn], &mut flags)
    } else if ins & 0x9f3fbc00 == 0x0e202800 {
        pairwise_long(ins, v[rd], v[rn])
    } else if vector_or_scalar(0x9f3ffc00, 0x0e203800) {
        accumulate_opposite(ins, scalar, v[rd], v[rn], &mut flags)
    } else if ins & 0x9f3ffc00 == 0x0e303800 {
        add_long_across(ins, v[rn])
    } else if matches!(ins & 0x9f3ffc00, 0x0e204800 | 0x0e207800 | 0x0e212800 | 0x0e213800 | 0x0e214800) {
        two_misc(ins, v[rd], v[rn], &mut flags)
    } else {
        None
    };
    let Some(value) = result else {
        return false;
    };
    v[rd] = value;
    *status = flags;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(ins: u32, d: u128, n: u128) -> (u128, u32) {
        let mut v = [0u128; 32];
        v[0] = d;
        v[1] = n;
        let mut status = 0;
        assert!(execute(ins, &mut v, &mut status), "{ins:#x}");
        (v[0], status)
    }

    #[test]
    fn count_leading_bits() {
        // clz v0.16b, v1.16b and cls v0.8b, v1.8b
        assert_eq!(run(0x6e204820, 0, 0x00ff_4001).0, 0x0808_0808_0808_0808_0808_0808_0800_0107);
        assert_eq!(run(0x0e204820, 0, 0x01_40_00_ff).0, 0x0707_0707_0600_0707);
    }

    #[test]
    fn saturating_absolute_and_negate_set_qc() {
        // sqabs v0.16b, v1.16b and sqneg v0.16b, v1.16b
        assert_eq!(run(0x4e207820, 0, 0x80_ff_01), (0x7f_01_01, 1 << 27));
        assert_eq!(run(0x6e207820, 0, 0x80_ff_01), (0x7f_01_ff, 1 << 27));
        assert_eq!(run(0x4e207820, 0, 0x7f_01), (0x7f_01, 0));
    }

    #[test]
    fn saturating_narrow_clamps_each_lane_and_keeps_the_lower_half() {
        let n = 0xff00_0100_ffff_007f_u128;
        // sqxtun v0.8b, v1.8b: signed in, unsigned out.
        assert_eq!(run(0x2e212820, u128::MAX, n), (0x00ff_007f, 1 << 27));
        // uqxtn v0.8b, v1.8b
        assert_eq!(run(0x2e214820, 0, n), (0xffff_ff7f, 1 << 27));
        // sqxtn v0.8b, v1.8b and sqxtn2 v0.16b, v1.8h
        assert_eq!(run(0x0e214820, 0, n), (0x807f_ff7f, 1 << 27));
        assert_eq!(run(0x4e214820, 5, n), ((0x807f_ff7f << 64) | 5, 1 << 27));
    }

    #[test]
    fn shift_left_long_by_the_element_size() {
        let n = (0x11u128 << 64) | 0xff;
        // shll v0.8h, v1.8b and shll2 v0.8h, v1.16b
        assert_eq!(run(0x2e213820, 0, n).0, 0xff00);
        assert_eq!(run(0x6e213820, 0, n).0, 0x1100);
    }
}
