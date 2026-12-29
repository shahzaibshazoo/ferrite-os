//! Exact base-10 decimal arithmetic for ordinary calculator numbers so that
//! `0.1 + 0.2 == 0.3` without binary floating-point drift.
//!
//! Uses a normalized `i128` signed significand and `i32` base-10 exponent
//! (`value = mantissa * 10^(-scale)`), maintaining up to 34 significant decimal
//! digits with round-half-even on non-terminating divisions.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;

use crate::math;

/// Maximum significant decimal digits retained inside an exact `Decimal`.
pub const MAX_SIG_DIGITS: u32 = 34;
/// Maximum fractional digits produced by a non-terminating division.
pub const MAX_DIV_SCALE: i32 = 28;
/// Largest mantissa magnitude before rescaling (`10^34 - 1` fits in `i128`,
/// which holds up to `1.70e38`).
const MAX_MANTISSA: i128 = 9_999_999_999_999_999_999_999_999_999_999_999;

/// Exact base-10 decimal number: `mantissa * 10^(-scale)`.
///
/// Invariant: if `mantissa == 0`, then `scale == 0`. Trailing decimal zeros in
/// `mantissa` when `scale > 0` are stripped so equal values have a canonical
/// representation.
#[derive(Clone, Copy, Debug, Eq)]
pub struct Decimal {
    mantissa: i128,
    scale: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecimalError {
    InvalidNumber,
    DivisionByZero,
    Overflow,
}

impl Decimal {
    pub const ZERO: Decimal = Decimal {
        mantissa: 0,
        scale: 0,
    };
    pub const ONE: Decimal = Decimal {
        mantissa: 1,
        scale: 0,
    };
    pub const TEN: Decimal = Decimal {
        mantissa: 10,
        scale: 0,
    };

    /// Constructs a canonical `Decimal` from `mantissa * 10^(-scale)`.
    pub fn from_parts(mantissa: i128, scale: i32) -> Decimal {
        let mut d = Decimal { mantissa, scale };
        d.normalize();
        d
    }

    pub const fn from_i64(v: i64) -> Decimal {
        Decimal {
            mantissa: v as i128,
            scale: 0,
        }
    }

    pub fn from_i128(v: i128) -> Result<Decimal, DecimalError> {
        let mut d = Decimal {
            mantissa: v,
            scale: 0,
        };
        d.fit_precision()?;
        d.normalize();
        Ok(d)
    }

    pub const fn is_zero(&self) -> bool {
        self.mantissa == 0
    }

    pub const fn is_negative(&self) -> bool {
        self.mantissa < 0
    }

    pub const fn is_integer(&self) -> bool {
        self.scale <= 0
    }

    pub const fn mantissa(&self) -> i128 {
        self.mantissa
    }

    pub const fn scale(&self) -> i32 {
        self.scale
    }

    pub fn abs(self) -> Decimal {
        Decimal {
            mantissa: self.mantissa.saturating_abs(),
            scale: self.scale,
        }
    }

    pub fn checked_neg(self) -> Result<Decimal, DecimalError> {
        let m = self.mantissa.checked_neg().ok_or(DecimalError::Overflow)?;
        Ok(Decimal {
            mantissa: m,
            scale: self.scale,
        })
    }

    /// Parses a decimal string such as `"0.1"`, `"-42.50"`, `"1.5e-3"`, or `"1_000.25"`.
    pub fn parse(input: &str) -> Result<Decimal, DecimalError> {
        let s = input.trim();
        if s.is_empty() {
            return Err(DecimalError::InvalidNumber);
        }
        let bytes = s.as_bytes();
        let mut idx = 0usize;
        let mut negative = false;
        if bytes[idx] == b'-' {
            negative = true;
            idx += 1;
        } else if bytes[idx] == b'+' {
            idx += 1;
        }
        if idx >= bytes.len() {
            return Err(DecimalError::InvalidNumber);
        }

        // Split optional exponent.
        let rest = &s[idx..];
        let (mant_str, exp_part) = match rest.find(['e', 'E']) {
            Some(pos) => (&rest[..pos], Some(&rest[pos + 1..])),
            None => (rest, None),
        };

        let mut digits: Vec<u8> = Vec::with_capacity(mant_str.len());
        let mut seen_dot = false;
        let mut frac_digits: i32 = 0;
        let mut saw_digit = false;

        for b in mant_str.bytes() {
            match b {
                b'0'..=b'9' => {
                    saw_digit = true;
                    digits.push(b - b'0');
                    if seen_dot {
                        frac_digits = frac_digits.checked_add(1).ok_or(DecimalError::Overflow)?;
                    }
                }
                b'.' => {
                    if seen_dot {
                        return Err(DecimalError::InvalidNumber);
                    }
                    seen_dot = true;
                }
                b'_' => {}
                _ => return Err(DecimalError::InvalidNumber),
            }
        }
        if !saw_digit {
            return Err(DecimalError::InvalidNumber);
        }

        let exp_val: i32 = if let Some(es) = exp_part {
            if es.is_empty() {
                return Err(DecimalError::InvalidNumber);
            }
            es.parse::<i32>().map_err(|_| DecimalError::Overflow)?
        } else {
            0
        };

        // Strip leading zeros.
        let first_nz = digits.iter().position(|&d| d != 0);
        let Some(start) = first_nz else {
            return Ok(Decimal::ZERO);
        };
        let sig = &digits[start..];

        let mut scale = frac_digits
            .checked_sub(exp_val)
            .ok_or(DecimalError::Overflow)?;

        // Truncate/round if more than MAX_SIG_DIGITS significant digits were provided.
        let max_len = MAX_SIG_DIGITS as usize;
        let mut mant: u128 = 0;
        if sig.len() <= max_len {
            for &d in sig {
                mant = mant * 10 + d as u128;
            }
        } else {
            for &d in &sig[..max_len] {
                mant = mant * 10 + d as u128;
            }
            let drop = (sig.len() - max_len) as i32;
            scale = scale.checked_sub(drop).ok_or(DecimalError::Overflow)?;
            let round_digit = sig[max_len];
            let has_tail = sig[max_len + 1..].iter().any(|&d| d != 0);
            if round_digit > 5 || (round_digit == 5 && (has_tail || (mant & 1) == 1)) {
                mant += 1;
            }
        }

        let signed = if negative {
            -(mant as i128)
        } else {
            mant as i128
        };
        let mut d = Decimal {
            mantissa: signed,
            scale,
        };
        d.fit_precision()?;
        d.normalize();
        Ok(d)
    }

    /// Converts an `f64` result (such as from a transcendental function) into a
    /// clean `Decimal` rounded to 14 significant digits while preserving valid
    /// tiny magnitudes (e.g., `exp(-40)`, `sqrt(1e-30)`, `sin(1e-15)`).
    pub fn from_f64_clean(v: f64) -> Result<Decimal, DecimalError> {
        if !v.is_finite() {
            return Err(DecimalError::Overflow);
        }
        if v == 0.0 {
            return Ok(Decimal::ZERO);
        }
        // Format in scientific notation with 13 fractional digits (14 significant digits),
        // shifting extreme exponents first so `pow(10, exp10)` never underflows or overflows.
        let neg = v < 0.0;
        let mut av = math::fabs(v);
        let mut exp_shift = 0i32;
        if av < 1e-280 {
            av *= 1e100;
            exp_shift = -100;
        } else if av > 1e280 {
            av *= 1e-100;
            exp_shift = 100;
        }
        let exp10_work = math::floor(math::log10(av)) as i32;
        let scaled = if exp10_work < 0 {
            av * math::pow(10.0, (-exp10_work) as f64)
        } else {
            av / math::pow(10.0, exp10_work as f64)
        };
        let exp10 = exp10_work + exp_shift;
        // Multiply by 10^13 and round to integer.
        let rounded = math::round(scaled * 1e13) as u128;
        if rounded == 0 {
            return Ok(Decimal::ZERO);
        }
        let scale = 13i32.checked_sub(exp10).ok_or(DecimalError::Overflow)?;
        let mut d = Decimal {
            mantissa: if neg {
                -(rounded as i128)
            } else {
                rounded as i128
            },
            scale,
        };
        d.normalize();
        Ok(d)
    }

    pub fn to_f64(self) -> f64 {
        if self.mantissa == 0 {
            return 0.0;
        }
        let m = self.mantissa as f64;
        if self.scale == 0 {
            m
        } else if self.scale > 0 {
            m / math::pow(10.0, self.scale as f64)
        } else {
            m * math::pow(10.0, (-self.scale) as f64)
        }
    }

    pub fn to_i64_exact(self) -> Option<i64> {
        if self.mantissa == 0 {
            return Some(0);
        }
        if self.scale > 0 {
            return None;
        }
        let mut v = self.mantissa;
        for _ in 0..(-self.scale) {
            v = v.checked_mul(10)?;
        }
        i64::try_from(v).ok()
    }

    pub fn checked_add(self, rhs: Decimal) -> Result<Decimal, DecimalError> {
        if self.is_zero() {
            return Ok(rhs);
        }
        if rhs.is_zero() {
            return Ok(self);
        }
        let (a, b, target_scale) = align_scales(self, rhs)?;
        let sum = a.checked_add(b).ok_or(DecimalError::Overflow)?;
        let mut d = Decimal {
            mantissa: sum,
            scale: target_scale,
        };
        d.fit_precision()?;
        d.normalize();
        Ok(d)
    }

    pub fn checked_sub(self, rhs: Decimal) -> Result<Decimal, DecimalError> {
        self.checked_add(rhs.checked_neg()?)
    }

    pub fn checked_mul(self, rhs: Decimal) -> Result<Decimal, DecimalError> {
        if self.is_zero() || rhs.is_zero() {
            return Ok(Decimal::ZERO);
        }
        let neg = (self.mantissa < 0) ^ (rhs.mantissa < 0);
        let a = self.mantissa.unsigned_abs();
        let b = rhs.mantissa.unsigned_abs();
        let mut scale = self
            .scale
            .checked_add(rhs.scale)
            .ok_or(DecimalError::Overflow)?;

        let prod = if let Some(p) = a.checked_mul(b) {
            p
        } else {
            // 256-bit product scaled down to fit MAX_SIG_DIGITS.
            let (hi, lo) = mul_u128_wide(a, b);
            let (q, dropped) = shrink_u256_to_u128(hi, lo);
            scale = scale.checked_sub(dropped).ok_or(DecimalError::Overflow)?;
            q
        };

        let mut d = Decimal {
            mantissa: if neg { -(prod as i128) } else { prod as i128 },
            scale,
        };
        d.fit_precision()?;
        d.normalize();
        Ok(d)
    }

    pub fn checked_div(self, rhs: Decimal) -> Result<Decimal, DecimalError> {
        if rhs.is_zero() {
            return Err(DecimalError::DivisionByZero);
        }
        if self.is_zero() {
            return Ok(Decimal::ZERO);
        }
        let neg = (self.mantissa < 0) ^ (rhs.mantissa < 0);
        let mut rem = self.mantissa.unsigned_abs();
        let div = rhs.mantissa.unsigned_abs();
        let mut scale = self
            .scale
            .checked_sub(rhs.scale)
            .ok_or(DecimalError::Overflow)?;

        // Long division in base 10 up to MAX_SIG_DIGITS significant digits (or exact termination).
        let mut quot: u128 = rem / div;
        rem %= div;

        let mut sig_digits = if quot == 0 { 0 } else { digit_count(quot) };
        let max_extra = MAX_DIV_SCALE.max(MAX_SIG_DIGITS as i32);
        let mut extra = 0i32;
        let mut leading_zeros = 0i32;
        const MAX_LEADING_ZEROS: i32 = 128;

        while rem != 0
            && sig_digits < MAX_SIG_DIGITS
            && extra < max_extra
            && leading_zeros < MAX_LEADING_ZEROS
        {
            if quot > (MAX_MANTISSA as u128) / 10 {
                break;
            }
            let (r10, q_digit) = div_rem_mul10(rem, div);
            quot = quot * 10 + q_digit;
            rem = r10;
            scale = scale.checked_add(1).ok_or(DecimalError::Overflow)?;
            if quot != 0 {
                extra += 1;
                sig_digits = digit_count(quot);
            } else {
                leading_zeros += 1;
            }
        }

        // Round half to even if a non-zero remainder persists.
        if rem != 0 {
            let cmp = cmp_double(rem, div);
            if cmp == Ordering::Greater || (cmp == Ordering::Equal && (quot & 1) == 1) {
                quot += 1;
            }
        }

        let mut d = Decimal {
            mantissa: if neg { -(quot as i128) } else { quot as i128 },
            scale,
        };
        d.fit_precision()?;
        d.normalize();
        Ok(d)
    }

    /// Remainder `a - floor(a / b) * b` (matches Python `%` for positive divisors,
    /// and standard truncated/floored modulo).
    pub fn checked_rem(self, rhs: Decimal) -> Result<Decimal, DecimalError> {
        if rhs.is_zero() {
            return Err(DecimalError::DivisionByZero);
        }
        let q = self.checked_div(rhs)?.floor();
        self.checked_sub(q.checked_mul(rhs)?)
    }

    pub fn floor(self) -> Decimal {
        if self.scale <= 0 || self.is_zero() {
            return self;
        }
        if self.scale > 38 {
            return if self.is_negative() {
                Decimal::from_i64(-1)
            } else {
                Decimal::ZERO
            };
        }
        let p = pow10_u128(self.scale as u32);
        let abs_m = self.mantissa.unsigned_abs();
        let q = abs_m / p;
        let r = abs_m % p;
        if self.is_negative() {
            let res = if r != 0 { q + 1 } else { q };
            Decimal::from_parts(-(res as i128), 0)
        } else {
            Decimal::from_parts(q as i128, 0)
        }
    }

    pub fn ceil(self) -> Decimal {
        if self.scale <= 0 || self.is_zero() {
            return self;
        }
        if self.scale > 38 {
            return if self.is_negative() {
                Decimal::ZERO
            } else {
                Decimal::ONE
            };
        }
        let p = pow10_u128(self.scale as u32);
        let abs_m = self.mantissa.unsigned_abs();
        let q = abs_m / p;
        let r = abs_m % p;
        if self.is_negative() {
            Decimal::from_parts(-(q as i128), 0)
        } else {
            let res = if r != 0 { q + 1 } else { q };
            Decimal::from_parts(res as i128, 0)
        }
    }

    pub fn round(self) -> Decimal {
        if self.scale <= 0 || self.is_zero() {
            return self;
        }
        let half = Decimal::from_parts(5, 1);
        if self.is_negative() {
            self.checked_sub(half).map(|d| d.ceil()).unwrap_or(self)
        } else {
            self.checked_add(half).map(|d| d.floor()).unwrap_or(self)
        }
    }

    /// Integer exponentiation via binary exponentiation.
    pub fn pow_i32(self, exp: i32) -> Result<Decimal, DecimalError> {
        if exp == 0 {
            return Ok(Decimal::ONE);
        }
        if exp < 0 {
            let pos = self.pow_i32(exp.checked_neg().ok_or(DecimalError::Overflow)?)?;
            return Decimal::ONE.checked_div(pos);
        }
        let mut base = self;
        let mut acc = Decimal::ONE;
        let mut e = exp as u32;
        while e > 0 {
            if e & 1 == 1 {
                acc = acc.checked_mul(base)?;
            }
            e >>= 1;
            if e > 0 {
                base = base.checked_mul(base)?;
            }
        }
        Ok(acc)
    }

    fn fit_precision(&mut self) -> Result<(), DecimalError> {
        let neg = self.mantissa < 0;
        let mut m = self.mantissa.unsigned_abs();
        while m > MAX_MANTISSA as u128 {
            let rem = m % 10;
            m /= 10;
            if rem > 5 || (rem == 5 && (m & 1) == 1) {
                m += 1;
            }
            self.scale = self.scale.checked_sub(1).ok_or(DecimalError::Overflow)?;
        }
        self.mantissa = if neg { -(m as i128) } else { m as i128 };
        Ok(())
    }

    fn normalize(&mut self) {
        if self.mantissa == 0 {
            self.scale = 0;
            return;
        }
        while self.scale > 0 && self.mantissa % 10 == 0 {
            self.mantissa /= 10;
            self.scale -= 1;
        }
        if self.scale < 0 {
            // Pull modest negative scales back into mantissa if exact and compact.
            while self.scale < 0 {
                if let Some(m) = self.mantissa.checked_mul(10)
                    && m.unsigned_abs() <= MAX_MANTISSA as u128
                {
                    self.mantissa = m;
                    self.scale += 1;
                } else {
                    break;
                }
            }
        }
    }

    /// Formats cleanly for display, switching to scientific notation only for
    /// very large (`>= 10^15`) or very small (`< 10^-9`) magnitudes.
    pub fn format_display(&self) -> String {
        if self.mantissa == 0 {
            return String::from("0");
        }
        let neg = self.mantissa < 0;
        let digits = format!("{}", self.mantissa.unsigned_abs());
        let len = digits.len() as i32;
        let exp10 = len - 1 - self.scale;

        if !(-9..15).contains(&exp10) {
            let mut trimmed = digits.trim_end_matches('0');
            if trimmed.is_empty() {
                trimmed = "0";
            }
            let sign = if neg { "-" } else { "" };
            if trimmed.len() == 1 {
                return format!("{sign}{trimmed}e{exp10}");
            }
            return format!("{sign}{}.{}e{exp10}", &trimmed[..1], &trimmed[1..]);
        }

        let mut out = String::new();
        if neg {
            out.push('-');
        }
        if self.scale <= 0 {
            out.push_str(&digits);
            for _ in 0..(-self.scale) {
                out.push('0');
            }
        } else {
            let sc = self.scale as usize;
            if digits.len() <= sc {
                out.push_str("0.");
                for _ in 0..(sc - digits.len()) {
                    out.push('0');
                }
                out.push_str(&digits);
            } else {
                let split = digits.len() - sc;
                out.push_str(&digits[..split]);
                out.push('.');
                out.push_str(&digits[split..]);
            }
            while out.ends_with('0') {
                out.pop();
            }
            if out.ends_with('.') {
                out.pop();
            }
        }
        out
    }
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.mantissa == 0 && other.mantissa == 0 {
            return Ordering::Equal;
        }
        if self.mantissa < 0 && other.mantissa >= 0 {
            return Ordering::Less;
        }
        if self.mantissa >= 0 && other.mantissa < 0 {
            return Ordering::Greater;
        }
        if let Ok((a, b, _)) = align_scales(*self, *other) {
            return a.cmp(&b);
        }
        // Different orders of magnitude far apart: compare scientific exponents.
        let ea = digit_count(self.mantissa.unsigned_abs()) as i32 - self.scale;
        let eb = digit_count(other.mantissa.unsigned_abs()) as i32 - other.scale;
        if self.mantissa > 0 {
            ea.cmp(&eb)
        } else {
            eb.cmp(&ea)
        }
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_display())
    }
}

fn align_scales(a: Decimal, b: Decimal) -> Result<(i128, i128, i32), DecimalError> {
    if a.mantissa == 0 {
        return Ok((0, b.mantissa, b.scale));
    }
    if b.mantissa == 0 {
        return Ok((a.mantissa, 0, a.scale));
    }
    if a.scale == b.scale {
        return Ok((a.mantissa, b.mantissa, a.scale));
    }
    let (hi_s, lo_s) = if a.scale > b.scale {
        (a.scale, b.scale)
    } else {
        (b.scale, a.scale)
    };
    // Use i64 difference so extreme opposite-sign exponents never overflow i32,
    // and short-circuit immediately when the smaller-magnitude operand shifts to 0.
    let diff = (hi_s as i64) - (lo_s as i64);
    if diff > 76 {
        return if a.scale > b.scale {
            Ok((0, b.mantissa, b.scale))
        } else {
            Ok((a.mantissa, 0, a.scale))
        };
    }
    // Try scaling the smaller-scale operand up first.
    if diff <= 36 {
        let factor = pow10_u128(diff as u32) as i128;
        if a.scale > b.scale {
            if let Some(bm) = b.mantissa.checked_mul(factor) {
                return Ok((a.mantissa, bm, hi_s));
            }
        } else if let Some(am) = a.mantissa.checked_mul(factor) {
            return Ok((am, b.mantissa, hi_s));
        }
    }
    // Otherwise shrink the larger-scale operand down until scales match or it vanishes.
    let mut am = a.mantissa;
    let mut bm = b.mantissa;
    let mut asc = a.scale;
    let mut bsc = b.scale;
    while asc > bsc {
        if am == 0 {
            return Ok((0, bm, bsc));
        }
        if let Some(scaled_b) = bm.checked_mul(10) {
            bm = scaled_b;
            bsc += 1;
        } else {
            am /= 10;
            asc -= 1;
        }
    }
    while bsc > asc {
        if bm == 0 {
            return Ok((am, 0, asc));
        }
        if let Some(scaled_a) = am.checked_mul(10) {
            am = scaled_a;
            asc += 1;
        } else {
            bm /= 10;
            bsc -= 1;
        }
    }
    Ok((am, bm, asc))
}

fn pow10_u128(n: u32) -> u128 {
    let mut p = 1u128;
    for _ in 0..n {
        p *= 10;
    }
    p
}

fn digit_count(mut v: u128) -> u32 {
    if v == 0 {
        return 1;
    }
    let mut n = 0u32;
    while v > 0 {
        v /= 10;
        n += 1;
    }
    n
}

fn mul_u128_wide(a: u128, b: u128) -> (u128, u128) {
    let a_lo = a as u64 as u128;
    let a_hi = a >> 64;
    let b_lo = b as u64 as u128;
    let b_hi = b >> 64;

    let ll = a_lo * b_lo;
    let lh = a_lo * b_hi;
    let hl = a_hi * b_lo;
    let hh = a_hi * b_hi;

    let mid1 = (ll >> 64) + (lh & 0xffff_ffff_ffff_ffff) + (hl & 0xffff_ffff_ffff_ffff);
    let lo = (ll & 0xffff_ffff_ffff_ffff) | (mid1 << 64);
    let hi = hh + (lh >> 64) + (hl >> 64) + (mid1 >> 64);
    (hi, lo)
}

fn div_u256_by_10(hi: u128, lo: u128) -> (u128, u128, u128) {
    // Long division in 64-bit limbs.
    let limbs = [(hi >> 64) as u64, hi as u64, (lo >> 64) as u64, lo as u64];
    let mut out = [0u64; 4];
    let mut rem: u128 = 0;
    for i in 0..4 {
        let cur = (rem << 64) | limbs[i] as u128;
        out[i] = (cur / 10) as u64;
        rem = cur % 10;
    }
    let q_hi = ((out[0] as u128) << 64) | out[1] as u128;
    let q_lo = ((out[2] as u128) << 64) | out[3] as u128;
    (q_hi, q_lo, rem)
}

fn shrink_u256_to_u128(mut hi: u128, mut lo: u128) -> (u128, i32) {
    let mut dropped = 0i32;
    let mut last_rem = 0u128;
    let mut sticky = false;
    while hi != 0 || lo > MAX_MANTISSA as u128 {
        if last_rem != 0 {
            sticky = true;
        }
        let (nh, nl, r) = div_u256_by_10(hi, lo);
        hi = nh;
        lo = nl;
        last_rem = r;
        dropped += 1;
    }
    if last_rem > 5 || (last_rem == 5 && (sticky || (lo & 1) == 1)) {
        lo += 1;
    }
    (lo, dropped)
}

fn div_rem_mul10(rem: u128, div: u128) -> (u128, u128) {
    if let Some(r10) = rem.checked_mul(10) {
        return (r10 % div, r10 / div);
    }
    // Compute (rem * 10) / div without overflowing u128 by repeated addition mod div.
    let mut acc = 0u128;
    let mut q = 0u128;
    for _ in 0..10 {
        let diff = div - rem;
        if acc >= diff {
            acc -= diff;
            q += 1;
        } else {
            acc += rem;
        }
    }
    (acc, q)
}

fn cmp_double(rem: u128, div: u128) -> Ordering {
    let half = div / 2;
    if rem > half {
        Ordering::Greater
    } else if rem < half {
        Ordering::Less
    } else if div & 1 == 0 {
        Ordering::Equal
    } else {
        Ordering::Less
    }
}
