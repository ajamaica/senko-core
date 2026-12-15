//! Advanced SIMD floating point: vector, by-element, pairwise, across-lane and fixed-point
//! forms, plus the scalar AdvSIMD encodings of the same operations. Lanes use the
//! integer-only helpers in `float`; like the scalar paths, only FPCR.RMode is supported.
use crate::float::{DOUBLE, Format, HALF, SINGLE};
use std::cmp::Ordering;

fn mask(bits: u32) -> u64 {
    if bits == 64 { u64::MAX } else { (1 << bits) - 1 }
}
fn lane(value: u128, index: u32, bits: u32) -> u64 {
    (value >> (index * bits)) as u64 & mask(bits)
}
fn signed(value: u64, bits: u32) -> i128 {
    i128::from((value << (64 - bits)) as i64 >> (64 - bits))
}

#[derive(Clone, Copy)]
enum Binary {
    Add,
    Sub,
    Mul,
    MulX,
    Div,
    Abd,
    Max,
    Min,
    MaxNum,
    MinNum,
    MulAdd,
    MulSub,
    Eq,
    Ge,
    Gt,
    AbsGe,
    AbsGt,
    RecipStep,
    RsqrtStep,
}
impl Binary {
    /// One lane: `a op b`, with `acc` as the addend of the fused forms.
    fn apply(self, f: Format, a: u64, b: u64, acc: u64, control: u32, status: &mut u32) -> u64 {
        let sign = 1 << (f.bits() - 1);
        let truth =
            |ordering: Option<Ordering>, accept: fn(Ordering) -> bool| if ordering.is_some_and(accept) { mask(f.bits()) } else { 0 };
        match self {
            Self::Add => f.add(a, b, control, status),
            Self::Sub => f.subtract(a, b, control, status),
            Self::Mul => f.multiply(a, b, control, status),
            Self::MulX => f.multiply_extended(a, b, control, status),
            Self::Div => f.divide(a, b, control, status),
            Self::Abd => f.subtract(a, b, control, status) & !sign,
            Self::Max => f.minmax(a, b, false, false, control, status),
            Self::Min => f.minmax(a, b, true, false, control, status),
            Self::MaxNum => f.minmax(a, b, false, true, control, status),
            Self::MinNum => f.minmax(a, b, true, true, control, status),
            Self::MulAdd => f.mul_add(a, b, acc, control, status),
            Self::MulSub => f.mul_add(a ^ sign, b, acc, control, status),
            Self::Eq => truth(f.compare(a, b, false, control, status), Ordering::is_eq),
            Self::Ge => truth(f.compare(a, b, true, control, status), Ordering::is_ge),
            Self::Gt => truth(f.compare(a, b, true, control, status), Ordering::is_gt),
            Self::AbsGe => truth(f.compare(a & !sign, b & !sign, true, control, status), Ordering::is_ge),
            Self::AbsGt => truth(f.compare(a & !sign, b & !sign, true, control, status), Ordering::is_gt),
            Self::RecipStep => f.reciprocal_step(a, b, false, control, status),
            Self::RsqrtStep => f.reciprocal_step(a, b, true, control, status),
        }
    }
}

#[derive(Clone, Copy)]
enum Unary {
    /// FRINT* with a rounding mode as `Format::integral` numbers it, or FPCR's; and whether inexact is raised.
    Integral(Option<u32>, bool),
    ToInteger(u32),
    FromInteger,
    /// A comparison against +0.0, with zero as the first operand when set.
    Zero(Binary, bool),
    Sqrt,
    Recip,
    RecipSqrt,
    RecipExponent,
}

#[derive(Clone, Copy)]
struct Shape {
    format: Format,
    bits: u32,
    lanes: u32,
}
impl Shape {
    /// Lanes chosen by sz (bit 22) and Q (bit 30); a scalar form has one lane.
    fn new(ins: u32, scalar: bool) -> Option<Self> {
        let double = ins & (1 << 22) != 0;
        let full = ins & (1 << 30) != 0;
        if !scalar && double && !full {
            return None; // .1D is reserved.
        }
        let (format, bits) = if double { (DOUBLE, 64) } else { (SINGLE, 32) };
        Some(Self {
            format,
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
    /// The register value with lane `i` set to `f(i)`; unused upper lanes are cleared.
    fn map(self, mut f: impl FnMut(u32) -> u64) -> u128 {
        (0..self.lanes).fold(0, |out, i| out | (u128::from(f(i) & mask(self.bits)) << (i * self.bits)))
    }
}

enum Group {
    Same,
    Element,
    Misc,
    Pairwise,
    Across,
    Fixed,
}
/// Vector forms have bits 31 and 28 clear; scalar forms set bits 30 and 28.
fn group(ins: u32) -> Option<Group> {
    let either = |vector_mask: u32, vector: u32| ins & vector_mask == vector || ins & (vector_mask | 0x40000000) == vector | 0x50000000;
    if either(0x9f20c400, 0x0e20c400) {
        Some(Group::Same)
    } else if either(0x9f800400, 0x0f800000) {
        Some(Group::Element)
    } else if either(0x9f3e0c00, 0x0e200800) {
        Some(Group::Misc)
    } else if ins & 0xdf3e0c00 == 0x5e300800 {
        Some(Group::Pairwise)
    } else if ins & 0x9f3e0c00 == 0x0e300800 {
        Some(Group::Across)
    } else if (either(0x9f80fc00, 0x0f00e400) || either(0x9f80fc00, 0x0f00fc00)) && ins & 0x00780000 != 0 {
        Some(Group::Fixed)
    } else {
        None
    }
}

/// Whether `ins` is one of the encodings `execute` performs. Decoding is exact (integer encodings
/// sharing these groups are left to `vector_integer`): the instruction is tried on a zeroed
/// register file with default FPCR, which is a pure function of the word.
pub(crate) fn decodes(ins: u32) -> bool {
    group(ins).is_some() && execute(ins, &mut [0u128; 32], 0, &mut 0)
}

/// Executes `ins`; `false` leaves it unsupported without changing any state.
pub(crate) fn execute(ins: u32, v: &mut [u128; 32], control: u32, status: &mut u32) -> bool {
    if control & !0x03c00000 != 0 {
        return false;
    }
    let rd = (ins & 31) as usize;
    let rn = ((ins >> 5) & 31) as usize;
    let rm = ((ins >> 16) & 31) as usize;
    let scalar = ins & (1 << 28) != 0;
    let mut flags = *status;
    let result = match group(ins) {
        Some(Group::Same) => same(ins, scalar, v[rd], v[rn], v[rm], control, &mut flags),
        Some(Group::Element) => element(ins, scalar, v[rd], v[rn], v[rm], control, &mut flags),
        Some(Group::Misc) => misc(ins, scalar, v[rd], v[rn], control, &mut flags),
        Some(Group::Pairwise) => pairwise(ins, v[rn], control, &mut flags),
        Some(Group::Across) => across(ins, v[rn], control, &mut flags),
        Some(Group::Fixed) => fixed(ins, scalar, v[rn], control, &mut flags),
        None => None,
    };
    let Some(value) = result else {
        return false;
    };
    v[rd] = value;
    *status = flags;
    true
}

fn same(ins: u32, scalar: bool, d: u128, n: u128, m: u128, control: u32, status: &mut u32) -> Option<u128> {
    use Binary::*;
    let (op, pairwise) = match ((ins >> 29) & 1, (ins >> 23) & 1, (ins >> 11) & 31) {
        (0, 0, 0x18) => (MaxNum, false),
        (0, 1, 0x18) => (MinNum, false),
        (0, 0, 0x19) => (MulAdd, false),
        (0, 1, 0x19) => (MulSub, false),
        (0, 0, 0x1a) => (Add, false),
        (0, 1, 0x1a) => (Sub, false),
        (0, 0, 0x1b) => (MulX, false),
        (0, 0, 0x1c) => (Eq, false),
        (0, 0, 0x1e) => (Max, false),
        (0, 1, 0x1e) => (Min, false),
        (0, 0, 0x1f) => (RecipStep, false),
        (0, 1, 0x1f) => (RsqrtStep, false),
        (1, 0, 0x18) => (MaxNum, true),
        (1, 1, 0x18) => (MinNum, true),
        (1, 0, 0x1a) => (Add, true),
        (1, 1, 0x1a) => (Abd, false),
        (1, 0, 0x1b) => (Mul, false),
        (1, 0, 0x1c) => (Ge, false),
        (1, 1, 0x1c) => (Gt, false),
        (1, 0, 0x1d) => (AbsGe, false),
        (1, 1, 0x1d) => (AbsGt, false),
        (1, 0, 0x1e) => (Max, true),
        (1, 1, 0x1e) => (Min, true),
        (1, 0, 0x1f) => (Div, false),
        _ => return None,
    };
    if scalar && (pairwise || !matches!(op, MulX | Eq | RecipStep | RsqrtStep | Ge | Gt | AbsGe | AbsGt | Abd)) {
        return None;
    }
    let s = Shape::new(ins, scalar)?;
    Some(if pairwise {
        // Adjacent lanes of the concatenation Vm:Vn, low lanes from Vn.
        let source = |i: u32| if i < s.lanes { lane(n, i, s.bits) } else { lane(m, i - s.lanes, s.bits) };
        s.map(|i| op.apply(s.format, source(2 * i), source(2 * i + 1), 0, control, status))
    } else {
        s.map(|i| op.apply(s.format, lane(n, i, s.bits), lane(m, i, s.bits), lane(d, i, s.bits), control, status))
    })
}

fn element(ins: u32, scalar: bool, d: u128, n: u128, m: u128, control: u32, status: &mut u32) -> Option<u128> {
    let op = match ((ins >> 29) & 1, (ins >> 12) & 15) {
        (0, 1) => Binary::MulAdd,
        (0, 5) => Binary::MulSub,
        (0, 9) => Binary::Mul,
        (1, 9) => Binary::MulX,
        _ => return None,
    };
    let s = Shape::new(ins, scalar)?;
    let (l, h) = ((ins >> 21) & 1, (ins >> 11) & 1);
    let index = if s.bits == 64 {
        if l != 0 {
            return None;
        }
        h
    } else {
        (h << 1) | l
    };
    let b = lane(m, index, s.bits);
    Some(s.map(|i| op.apply(s.format, lane(n, i, s.bits), b, lane(d, i, s.bits), control, status)))
}

fn misc(ins: u32, scalar: bool, d: u128, n: u128, control: u32, status: &mut u32) -> Option<u128> {
    let (u, a, opcode) = ((ins >> 29) & 1, (ins >> 23) & 1, (ins >> 12) & 31);
    if !scalar && u == 0 && a == 0 && matches!(opcode, 0x16 | 0x17) {
        return Some(convert_width(ins, opcode == 0x17, d, n, control, status));
    }
    let op = match (u, a, opcode) {
        (0, 0, 0x18) if !scalar => Unary::Integral(Some(0), false),
        (0, 0, 0x19) if !scalar => Unary::Integral(Some(2), false),
        (0, 1, 0x18) if !scalar => Unary::Integral(Some(1), false),
        (0, 1, 0x19) if !scalar => Unary::Integral(Some(3), false),
        (1, 0, 0x18) if !scalar => Unary::Integral(Some(4), false),
        (1, 0, 0x19) if !scalar => Unary::Integral(None, true),
        (1, 1, 0x19) if !scalar => Unary::Integral(None, false),
        (_, 0, 0x1a) => Unary::ToInteger(0),
        (_, 0, 0x1b) => Unary::ToInteger(2),
        (_, 0, 0x1c) => Unary::ToInteger(4),
        (_, 1, 0x1a) => Unary::ToInteger(1),
        (_, 1, 0x1b) => Unary::ToInteger(3),
        (_, 0, 0x1d) => Unary::FromInteger,
        (0, 1, 0x0c) => Unary::Zero(Binary::Gt, false),
        (0, 1, 0x0d) => Unary::Zero(Binary::Eq, false),
        (0, 1, 0x0e) => Unary::Zero(Binary::Gt, true),
        (1, 1, 0x0c) => Unary::Zero(Binary::Ge, false),
        (1, 1, 0x0d) => Unary::Zero(Binary::Ge, true),
        (1, 1, 0x1f) if !scalar => Unary::Sqrt,
        (0, 1, 0x1d) => Unary::Recip,
        (1, 1, 0x1d) => Unary::RecipSqrt,
        (0, 1, 0x1f) if scalar => Unary::RecipExponent,
        _ => return None,
    };
    let s = Shape::new(ins, scalar)?;
    let f = s.format;
    Some(s.map(|i| {
        let x = lane(n, i, s.bits);
        match op {
            Unary::Integral(mode, exact) => f.integral(x, mode.unwrap_or((control >> 22) & 3), exact, control, status),
            Unary::ToInteger(mode) => f.integer(x, s.bits, u != 0, mode, control, status),
            Unary::FromInteger => {
                let value = if u != 0 { i128::from(x) } else { signed(x, s.bits) };
                f.round(value < 0, value.unsigned_abs(), 0, control, status)
            }
            Unary::Zero(op, true) => op.apply(f, 0, x, 0, control, status),
            Unary::Zero(op, false) => op.apply(f, x, 0, 0, control, status),
            Unary::Sqrt => f.sqrt(x, control, status),
            Unary::Recip => f.reciprocal_estimate(x, control, status),
            Unary::RecipSqrt => f.reciprocal_sqrt_estimate(x, control, status),
            Unary::RecipExponent => f.reciprocal_exponent(x, control, status),
        }
    }))
}

/// FCVTL{2} widens one half of Vn; FCVTN{2} narrows into one half of Vd, keeping the other for FCVTN2.
fn convert_width(ins: u32, widen: bool, d: u128, n: u128, control: u32, status: &mut u32) -> u128 {
    let (narrow, wide) = if ins & (1 << 22) != 0 { (SINGLE, DOUBLE) } else { (HALF, SINGLE) };
    let upper = ins & (1 << 30) != 0;
    let count = 128 / wide.bits();
    let mut out = 0u128;
    for i in 0..count {
        if widen {
            let x = lane(n, i + if upper { count } else { 0 }, narrow.bits());
            out |= u128::from(narrow.convert(x, wide, control, status)) << (i * wide.bits());
        } else {
            let x = lane(n, i, wide.bits());
            out |= u128::from(wide.convert(x, narrow, control, status) & mask(narrow.bits())) << (i * narrow.bits());
        }
    }
    match (widen, upper) {
        (false, true) => (d & u128::from(u64::MAX)) | (out << 64),
        _ => out,
    }
}

fn pairwise(ins: u32, n: u128, control: u32, status: &mut u32) -> Option<u128> {
    if ins & (1 << 29) == 0 {
        return None; // Half precision.
    }
    let op = match ((ins >> 23) & 1, (ins >> 12) & 31) {
        (0, 0x0c) => Binary::MaxNum,
        (1, 0x0c) => Binary::MinNum,
        (0, 0x0d) => Binary::Add,
        (0, 0x0f) => Binary::Max,
        (1, 0x0f) => Binary::Min,
        _ => return None,
    };
    let (f, bits) = if ins & (1 << 22) != 0 { (DOUBLE, 64) } else { (SINGLE, 32) };
    Some(u128::from(op.apply(f, lane(n, 0, bits), lane(n, 1, bits), 0, control, status)))
}

/// FMAXV and friends: only the .4S form exists for single precision. The reduction pairs
/// halves recursively, which decides which NaN or zero survives.
fn across(ins: u32, n: u128, control: u32, status: &mut u32) -> Option<u128> {
    if ins & (1 << 29) == 0 || ins & (1 << 30) == 0 || ins & (1 << 22) != 0 {
        return None;
    }
    let op = match ((ins >> 23) & 1, (ins >> 12) & 31) {
        (0, 0x0c) => Binary::MaxNum,
        (1, 0x0c) => Binary::MinNum,
        (0, 0x0f) => Binary::Max,
        (1, 0x0f) => Binary::Min,
        _ => return None,
    };
    let x = |i| lane(n, i, 32);
    let low = op.apply(SINGLE, x(0), x(1), 0, control, status);
    let high = op.apply(SINGLE, x(2), x(3), 0, control, status);
    Some(u128::from(op.apply(SINGLE, low, high, 0, control, status)))
}

/// SCVTF/UCVTF and FCVTZS/FCVTZU with fraction bits, from immh:immb.
fn fixed(ins: u32, scalar: bool, n: u128, control: u32, status: &mut u32) -> Option<u128> {
    let imm = (ins >> 16) & 127;
    let (format, bits) = match imm {
        64.. => (DOUBLE, 64),
        32.. => (SINGLE, 32),
        _ => return None, // Half precision.
    };
    let full = ins & (1 << 30) != 0;
    if !scalar && bits == 64 && !full {
        return None;
    }
    let s = Shape {
        format,
        bits,
        lanes: if scalar {
            1
        } else if full {
            128 / bits
        } else {
            64 / bits
        },
    };
    let fraction_bits = (2 * bits - imm) as i32;
    let unsigned = ins & (1 << 29) != 0;
    let to_integer = ins & (1 << 11) != 0;
    Some(s.map(|i| {
        let x = lane(n, i, bits);
        if to_integer {
            // Scaling by a power of two is exact short of overflow, which saturates either way.
            let mut ignored = 0;
            let scaled = format.multiply(x, format.power_of_two(fraction_bits), control, &mut ignored);
            format.integer(scaled, bits, unsigned, 3, control, status)
        } else {
            let value = if unsigned { i128::from(x) } else { signed(x, bits) };
            format.round(value < 0, value.unsigned_abs(), -fraction_bits, control, status)
        }
    }))
}
