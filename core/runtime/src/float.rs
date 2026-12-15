//! Small integer-only IEEE-754 helpers. No host floating-point state is used.
#[derive(Clone, Copy)]
pub(crate) struct Format {
    pub fraction: u32,
    pub exponent: u32,
}
pub(crate) const HALF: Format = Format { fraction: 10, exponent: 5 };
pub(crate) const SINGLE: Format = Format { fraction: 23, exponent: 8 };
pub(crate) const DOUBLE: Format = Format { fraction: 52, exponent: 11 };
impl Format {
    pub fn bits(self) -> u32 {
        1 + self.exponent + self.fraction
    }
    /// `1.ab * 2^power` from the three significand bits `0b1ab`.
    fn constant(self, sig: u64, power: i32) -> u64 {
        (((self.bias() + power) as u64) << self.fraction) | ((sig << (self.fraction - 2)) & self.frac())
    }
    fn bias(self) -> i32 {
        (1 << (self.exponent - 1)) - 1
    }
    fn sign(self) -> u64 {
        1 << (self.exponent + self.fraction)
    }
    fn frac(self) -> u64 {
        (1 << self.fraction) - 1
    }
    fn inf(self) -> u64 {
        ((1 << self.exponent) - 1) << self.fraction
    }
    fn nan(self) -> u64 {
        self.inf() | (1 << (self.fraction - 1))
    }
    fn is_nan(self, v: u64) -> bool {
        v & self.inf() == self.inf() && v & self.frac() != 0
    }
    fn signaling(self, v: u64) -> bool {
        self.is_nan(v) && v & (1 << (self.fraction - 1)) == 0
    }
    fn unpack(self, v: u64) -> (u128, i32) {
        let e = ((v & self.inf()) >> self.fraction) as i32;
        (u128::from((v & self.frac()) | if e == 0 { 0 } else { 1 << self.fraction }), e.max(1) - self.bias() - self.fraction as i32)
    }
    fn input(self, mut v: u64, control: u32, status: &mut u32) -> u64 {
        v &= self.sign() | self.inf() | self.frac();
        if control & (1 << 24) != 0 && v & self.inf() == 0 && v & self.frac() != 0 {
            v &= self.sign();
            *status |= 128;
        }
        v
    }
    pub fn round(self, negative: bool, sig: u128, exp: i32, control: u32, status: &mut u32) -> u64 {
        let sign = if negative { self.sign() } else { 0 };
        if sig == 0 {
            return sign;
        }
        let power = 127 - sig.leading_zeros() as i32 + exp;
        let emin = 1 - self.bias();
        let emax = self.bias();
        let target = (power - self.fraction as i32).max(emin - self.fraction as i32);
        let shift = target - exp;
        let (mut rounded, inexact, greater, tie) = if shift <= 0 {
            (sig << (-shift), false, false, false)
        } else if shift >= 128 {
            (0, true, shift == 128 && sig > (1 << 127), shift == 128 && sig == (1 << 127))
        } else {
            let lost = sig & ((1u128 << shift) - 1);
            let half = 1u128 << (shift - 1);
            (sig >> shift, lost != 0, lost > half, lost == half)
        };
        let mode = (control >> 22) & 3;
        let increment = inexact
            && match mode {
                0 => greater || (tie && rounded & 1 != 0),
                1 => !negative,
                2 => negative,
                _ => false,
            };
        rounded += u128::from(increment);
        let final_power = if rounded == 0 { emin - 1 } else { 127 - rounded.leading_zeros() as i32 + target };
        if final_power > emax {
            *status |= 4 | 16;
            let infinity = mode == 0 || (mode == 1 && !negative) || (mode == 2 && negative);
            return sign | if infinity { self.inf() } else { self.inf() - 1 };
        }
        // Arm's default floating-point behavior detects tininess before rounding.
        if power < emin && control & (1 << 24) != 0 {
            *status |= 8;
            return sign;
        }
        if inexact {
            *status |= 16;
            if power < emin {
                *status |= 8;
            }
        }
        if rounded == 0 {
            return sign;
        }
        if final_power < emin {
            return sign | rounded as u64;
        }
        let excess = (127 - rounded.leading_zeros()) as i32 - self.fraction as i32;
        let significand = if excess > 0 { rounded >> excess } else { rounded << (-excess) };
        sign | (((final_power + self.bias()) as u64) << self.fraction) | (significand as u64 & self.frac())
    }
    fn propagate(self, values: &[u64], control: u32, status: &mut u32) -> Option<u64> {
        let signaling = values.iter().copied().find(|v| self.signaling(*v));
        if signaling.is_some() {
            *status |= 1;
        }
        signaling
            .or_else(|| values.iter().copied().find(|v| self.is_nan(*v)))
            .map(|v| if control & (1 << 25) != 0 { self.nan() } else { v | (1 << (self.fraction - 1)) })
    }
    fn sum(self, a: (bool, u128, i32), b: (bool, u128, i32), control: u32, status: &mut u32) -> u64 {
        let normalize = |(negative, sig, exp): (bool, u128, i32)| {
            if sig == 0 {
                (negative, 0, i32::MIN / 2)
            } else {
                let shift = sig.leading_zeros() - 7;
                (negative, sig << shift, exp - shift as i32)
            }
        };
        if a.1 == 0 && b.1 == 0 {
            return if (a.0 && b.0) || (a.0 != b.0 && (control >> 22) & 3 == 2) { self.sign() } else { 0 };
        }
        let (na, sa, ea) = normalize(a);
        let (nb, sb, eb) = normalize(b);
        let exp = ea.max(eb);
        let align = |s: u128, e: i32| {
            let shift = (exp - e) as u32;
            if shift == 0 {
                s
            } else if shift >= 128 {
                u128::from(s != 0)
            } else {
                (s >> shift) | u128::from(s & ((1u128 << shift) - 1) != 0)
            }
        };
        let sa = align(sa, ea);
        let sb = align(sb, eb);
        let value = (if na { -(sa as i128) } else { sa as i128 }) + (if nb { -(sb as i128) } else { sb as i128 });
        self.round(value < 0 || value == 0 && (control >> 22) & 3 == 2, value.unsigned_abs(), exp, control, status)
    }
    pub fn minmax(self, a: u64, b: u64, minimum: bool, numeric: bool, control: u32, status: &mut u32) -> u64 {
        let a = self.input(a, control, status);
        let b = self.input(b, control, status);
        if numeric && !self.signaling(a) && !self.signaling(b) {
            if self.is_nan(a) && !self.is_nan(b) {
                return b;
            }
            if self.is_nan(b) && !self.is_nan(a) {
                return a;
            }
        }
        if let Some(nan) = self.propagate(&[a, b], control, status) {
            return nan;
        }
        if a & !self.sign() == 0 && b & !self.sign() == 0 {
            return if minimum { a | b } else { a & b };
        }
        let less = if a & self.sign() != b & self.sign() {
            a & self.sign() != 0
        } else if a & self.sign() != 0 {
            a > b
        } else {
            a < b
        };
        if less == minimum { a } else { b }
    }
    pub fn sqrt(self, value: u64, control: u32, status: &mut u32) -> u64 {
        let value = self.input(value, control, status);
        if let Some(nan) = self.propagate(&[value], control, status) {
            return nan;
        }
        if value & !self.sign() == 0 {
            return value;
        }
        if value & self.sign() != 0 {
            *status |= 1;
            return self.nan();
        }
        if value == self.inf() {
            return value;
        }
        let (mut sig, mut exp) = self.unpack(value);
        if exp & 1 != 0 {
            sig <<= 1;
            exp -= 1;
        }
        let shift = sig.leading_zeros() & !1;
        let radicand = sig << shift;
        let root = radicand.isqrt();
        self.round(false, root | u128::from(root * root != radicand), exp / 2 - shift as i32 / 2, control, status)
    }
    pub fn integer(self, value: u64, bits: u32, unsigned: bool, mode: u32, control: u32, status: &mut u32) -> u64 {
        let value = self.input(value, control, status);
        if self.is_nan(value) {
            *status |= 1;
            return 0;
        }
        let mut flags = 0;
        let rounded = self.integral(value, mode, true, control, &mut flags);
        let negative = rounded & self.sign() != 0;
        let (sig, exp) = self.unpack(rounded);
        let magnitude = if exp >= 0 {
            sig.checked_shl(exp as u32).filter(|v| (*v >> exp) == sig)
        } else {
            Some(sig.checked_shr((-exp) as u32).unwrap_or(0))
        };
        let max = if unsigned {
            (1u128 << bits) - 1
        } else if negative {
            1u128 << (bits - 1)
        } else {
            (1u128 << (bits - 1)) - 1
        };
        if rounded & !self.sign() == self.inf() || magnitude.is_none_or(|v| v > max || unsigned && negative && v != 0) {
            *status |= 1;
            return if negative { if unsigned { 0 } else { (1u64 << (bits - 1)).wrapping_neg() } } else { max as u64 };
        }
        *status |= flags;
        let v = magnitude.unwrap() as u64;
        if negative { v.wrapping_neg() } else { v }
    }
    pub fn integral(self, value: u64, mode: u32, exact: bool, control: u32, status: &mut u32) -> u64 {
        let value = self.input(value, control, status);
        if let Some(nan) = self.propagate(&[value], control, status) {
            return nan;
        }
        if value & !self.sign() == self.inf() {
            return value;
        }
        let (sig, exp) = self.unpack(value);
        if exp >= 0 || sig == 0 {
            return value;
        }
        let shift = (-exp) as u32;
        let rounded = sig.checked_shr(shift).unwrap_or(0);
        let lost = if shift >= 128 { sig } else { sig & ((1u128 << shift) - 1) };
        let half = 1u128.checked_shl(shift - 1).unwrap_or(u128::MAX);
        let negative = value & self.sign() != 0;
        let increment = lost != 0
            && match mode {
                0 => lost > half || lost == half && rounded & 1 != 0,
                1 => !negative,
                2 => negative,
                3 => false,
                _ => lost >= half,
            };
        if exact && lost != 0 {
            *status |= 16;
        }
        self.round(negative, rounded + u128::from(increment), 0, control, status)
    }
    pub fn convert(self, value: u64, to: Self, control: u32, status: &mut u32) -> u64 {
        let value = self.input(value, control, status);
        let sign = if value & self.sign() != 0 { to.sign() } else { 0 };
        if self.is_nan(value) {
            if self.signaling(value) {
                *status |= 1;
            }
            if control & (1 << 25) != 0 {
                return to.nan();
            }
            let payload = if self.fraction > to.fraction {
                (value & self.frac()) >> (self.fraction - to.fraction)
            } else {
                (value & self.frac()) << (to.fraction - self.fraction)
            };
            return sign | to.nan() | payload;
        }
        if value & !self.sign() == self.inf() {
            return sign | to.inf();
        }
        let (s, e) = self.unpack(value);
        to.round(sign != 0, s, e, control, status)
    }
    pub fn subtract(self, a: u64, b: u64, control: u32, status: &mut u32) -> u64 {
        let a = self.input(a, control, status);
        let b = self.input(b, control, status);
        if let Some(nan) = self.propagate(&[a, b], control, status) {
            return nan;
        }
        self.add(a, b ^ self.sign(), control, status)
    }
    pub fn add(self, a: u64, b: u64, control: u32, status: &mut u32) -> u64 {
        let a = self.input(a, control, status);
        let b = self.input(b, control, status);
        if let Some(nan) = self.propagate(&[a, b], control, status) {
            return nan;
        }
        let ai = a & !self.sign() == self.inf();
        let bi = b & !self.sign() == self.inf();
        if ai && bi && (a ^ b) & self.sign() != 0 {
            *status |= 1;
            return self.nan();
        }
        if ai {
            return a;
        }
        if bi {
            return b;
        }
        let (sa, ea) = self.unpack(a);
        let (sb, eb) = self.unpack(b);
        self.sum((a & self.sign() != 0, sa, ea), (b & self.sign() != 0, sb, eb), control, status)
    }
    pub fn divide(self, a: u64, b: u64, control: u32, status: &mut u32) -> u64 {
        let a = self.input(a, control, status);
        let b = self.input(b, control, status);
        if let Some(nan) = self.propagate(&[a, b], control, status) {
            return nan;
        }
        let av = a & !self.sign();
        let bv = b & !self.sign();
        let sign = (a ^ b) & self.sign();
        if av == self.inf() && bv == self.inf() || av == 0 && bv == 0 {
            *status |= 1;
            return self.nan();
        }
        if av == self.inf() {
            return sign | self.inf();
        }
        if bv == self.inf() {
            return sign;
        }
        if bv == 0 {
            *status |= 2;
            return sign | self.inf();
        }
        let (sa, ea) = self.unpack(a);
        let (sb, eb) = self.unpack(b);
        // Normalize the numerator so even subnormal operands retain guard bits.
        if sa == 0 {
            return sign;
        }
        let shift = sa.leading_zeros() - 1;
        let numerator = sa << shift;
        let quotient = (numerator / sb) | u128::from(numerator % sb != 0);
        self.round(sign != 0, quotient, ea - eb - shift as i32, control, status)
    }
    pub fn mul_add(self, a: u64, b: u64, c: u64, control: u32, status: &mut u32) -> u64 {
        let a = self.input(a, control, status);
        let b = self.input(b, control, status);
        let c = self.input(c, control, status);
        let av = a & !self.sign();
        let bv = b & !self.sign();
        if let Some(nan) = self.propagate(&[c, a, b], control, status) {
            if !self.signaling(c) && (av == 0 && bv == self.inf() || bv == 0 && av == self.inf()) {
                *status |= 1;
                return self.nan();
            }
            return nan;
        }
        if av == 0 && bv == self.inf() || bv == 0 && av == self.inf() {
            *status |= 1;
            return self.nan();
        }
        let sign = (a ^ b) & self.sign();
        if av == self.inf() || bv == self.inf() {
            return self.add(sign | self.inf(), c, control, status);
        }
        if c & !self.sign() == self.inf() {
            return c;
        }
        let (sa, ea) = self.unpack(a);
        let (sb, eb) = self.unpack(b);
        let (sc, ec) = self.unpack(c);
        self.sum((sign != 0, sa * sb, ea + eb), (c & self.sign() != 0, sc, ec), control, status)
    }
    pub fn multiply(self, a: u64, b: u64, control: u32, status: &mut u32) -> u64 {
        let a = self.input(a, control, status);
        let b = self.input(b, control, status);
        if self.is_nan(a) || self.is_nan(b) {
            if self.signaling(a) || self.signaling(b) {
                *status |= 1;
            }
            if control & (1 << 25) != 0 {
                return self.nan();
            }
            let value = if self.signaling(a) {
                a
            } else if self.signaling(b) {
                b
            } else if self.is_nan(a) {
                a
            } else {
                b
            };
            return value | (1 << (self.fraction - 1));
        }
        let negative = (a ^ b) & self.sign() != 0;
        let sign = if negative { self.sign() } else { 0 };
        if a & !self.sign() == self.inf() || b & !self.sign() == self.inf() {
            if a & !self.sign() == 0 || b & !self.sign() == 0 {
                *status |= 1;
                return self.nan();
            }
            return sign | self.inf();
        }
        let (sa, ea) = self.unpack(a);
        let (sb, eb) = self.unpack(b);
        self.round(negative, sa * sb, ea + eb, control, status)
    }
    pub fn power_of_two(self, power: i32) -> u64 {
        self.constant(0b100, power)
    }
    /// FPCompare; `None` when unordered. Signaling comparisons raise Invalid for any NaN.
    pub fn compare(self, a: u64, b: u64, signaling: bool, control: u32, status: &mut u32) -> Option<std::cmp::Ordering> {
        let a = self.input(a, control, status);
        let b = self.input(b, control, status);
        if self.is_nan(a) || self.is_nan(b) {
            if signaling || self.signaling(a) || self.signaling(b) {
                *status |= 1;
            }
            return None;
        }
        let key = |v: u64| if v & self.sign() != 0 { -i128::from(v & !self.sign()) } else { i128::from(v) };
        Some(key(a).cmp(&key(b)))
    }
    /// FMULX: a multiply, except that infinity times zero is two with the product's sign.
    pub fn multiply_extended(self, a: u64, b: u64, control: u32, status: &mut u32) -> u64 {
        let a = self.input(a, control, status);
        let b = self.input(b, control, status);
        let (av, bv) = (a & !self.sign(), b & !self.sign());
        if av == self.inf() && bv == 0 || av == 0 && bv == self.inf() {
            return ((a ^ b) & self.sign()) | self.constant(0b100, 1);
        }
        self.multiply(a, b, control, status)
    }
    /// FRECPS (2 - a*b) and FRSQRTS ((3 - a*b) / 2), each fused and rounded once.
    pub fn reciprocal_step(self, a: u64, b: u64, square_root: bool, control: u32, status: &mut u32) -> u64 {
        let a = self.input(a, control, status) ^ self.sign();
        let b = self.input(b, control, status);
        if let Some(nan) = self.propagate(&[a, b], control, status) {
            return nan;
        }
        let (av, bv) = (a & !self.sign(), b & !self.sign());
        if av == self.inf() && bv == 0 || av == 0 && bv == self.inf() {
            return if square_root { self.constant(0b110, 0) } else { self.constant(0b100, 1) };
        }
        let sign = (a ^ b) & self.sign();
        if av == self.inf() || bv == self.inf() {
            return sign | self.inf();
        }
        let (sa, ea) = self.unpack(a);
        let (sb, eb) = self.unpack(b);
        let (sc, ec) = if square_root { (3, -1) } else { (1, 1) };
        self.sum((sign != 0, sa * sb, ea + eb - i32::from(square_root)), (false, sc, ec), control, status)
    }
    /// The significand bits left-aligned in 52 bits and the biased exponent, as the estimate
    /// pseudocode uses for every precision.
    fn estimate_operand(self, magnitude: u64) -> (i64, u64) {
        ((magnitude >> self.fraction) as i64, (magnitude & self.frac()) << (52 - self.fraction))
    }
    fn estimate_result(self, sign: u64, exp: i64, fraction: u64) -> u64 {
        sign | ((exp as u64) << self.fraction) | (fraction >> (52 - self.fraction))
    }
    /// FRECPE: the architected 8-bit reciprocal estimate.
    pub fn reciprocal_estimate(self, value: u64, control: u32, status: &mut u32) -> u64 {
        const FRACTION: u64 = (1 << 52) - 1;
        let value = self.input(value, control, status);
        if let Some(nan) = self.propagate(&[value], control, status) {
            return nan;
        }
        let sign = value & self.sign();
        let magnitude = value & !self.sign();
        if magnitude == self.inf() {
            return sign;
        }
        if magnitude == 0 {
            *status |= 2;
            return sign | self.inf();
        }
        let (mut exp, mut fraction) = self.estimate_operand(magnitude);
        if exp == 0 && fraction >> 50 == 0 {
            // Below 2^-(bias + 1) the reciprocal overflows.
            *status |= 4 | 16;
            let mode = (control >> 22) & 3;
            let infinity = mode == 0 || mode == 1 && sign == 0 || mode == 2 && sign != 0;
            return sign | if infinity { self.inf() } else { self.inf() - 1 };
        }
        if exp == 0 {
            if fraction >> 51 == 0 {
                exp = -1;
                fraction = (fraction << 2) & FRACTION;
            } else {
                fraction = (fraction << 1) & FRACTION;
            }
        }
        let scaled = 256 | (fraction >> 44);
        let estimate = ((1 << 19) / (scaled * 2 + 1)).div_ceil(2);
        let mut exp = 2 * i64::from(self.bias()) - 1 - exp;
        let mut fraction = (estimate & 0xff) << 44;
        if exp == 0 {
            fraction = (1 << 51) | (fraction >> 1);
        } else if exp == -1 {
            fraction = (1 << 50) | (fraction >> 2);
            exp = 0;
        }
        self.estimate_result(sign, exp, fraction)
    }
    /// FRSQRTE: the architected 8-bit reciprocal square root estimate.
    pub fn reciprocal_sqrt_estimate(self, value: u64, control: u32, status: &mut u32) -> u64 {
        const FRACTION: u64 = (1 << 52) - 1;
        let value = self.input(value, control, status);
        if let Some(nan) = self.propagate(&[value], control, status) {
            return nan;
        }
        let sign = value & self.sign();
        let magnitude = value & !self.sign();
        if magnitude == 0 {
            *status |= 2;
            return sign | self.inf();
        }
        if sign != 0 {
            *status |= 1;
            return self.nan();
        }
        if magnitude == self.inf() {
            return 0;
        }
        let (mut exp, mut fraction) = self.estimate_operand(magnitude);
        if exp == 0 {
            while fraction >> 51 == 0 {
                fraction <<= 1;
                exp -= 1;
            }
            fraction = (fraction << 1) & FRACTION;
        }
        let scaled = if exp & 1 == 0 { 256 | (fraction >> 44) } else { 128 | (fraction >> 45) };
        // Units of 1/512 below 0.5, otherwise 1/256 with the bottom bit discarded; rounded to nearest.
        let a = if scaled < 256 { scaled * 2 + 1 } else { ((scaled & !1) + 1) * 2 };
        let mut b = 512u64;
        while a * (b + 1) * (b + 1) < 1 << 28 {
            b += 1;
        }
        let estimate = b.div_ceil(2);
        let exp = (3 * i64::from(self.bias()) - 1 - exp).div_euclid(2);
        self.estimate_result(0, exp, (estimate & 0xff) << 44)
    }
    /// FRECPX: the reciprocal's exponent alone.
    pub fn reciprocal_exponent(self, value: u64, control: u32, status: &mut u32) -> u64 {
        let value = self.input(value, control, status);
        if let Some(nan) = self.propagate(&[value], control, status) {
            return nan;
        }
        let exp = value & self.inf();
        (value & self.sign()) | if exp == 0 { self.inf() - (1 << self.fraction) } else { !exp & self.inf() }
    }
}
