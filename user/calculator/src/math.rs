//! Pure `no_std` IEEE-754 double-precision elementary math functions so
//! scientific calculator operations compile identically on host and bare-metal
//! `aarch64-unknown-none`.

pub const PI: f64 = core::f64::consts::PI;
pub const TAU: f64 = core::f64::consts::TAU;
pub const FRAC_PI_2: f64 = core::f64::consts::FRAC_PI_2;
pub const FRAC_PI_4: f64 = core::f64::consts::FRAC_PI_4;
pub const LN_2: f64 = core::f64::consts::LN_2;
pub const LN_10: f64 = core::f64::consts::LN_10;
pub const E: f64 = core::f64::consts::E;

#[inline]
pub fn fabs(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & 0x7fff_ffff_ffff_ffff)
}

#[inline]
pub fn floor(x: f64) -> f64 {
    if !x.is_finite() || fabs(x) >= 4_503_599_627_370_496.0 {
        return x;
    }
    let i = x as i64;
    let f = i as f64;
    if x < f { f - 1.0 } else { f }
}

#[inline]
pub fn ceil(x: f64) -> f64 {
    -floor(-x)
}

#[inline]
pub fn round(x: f64) -> f64 {
    if !x.is_finite() || fabs(x) >= 4_503_599_627_370_496.0 {
        return x;
    }
    if x >= 0.0 {
        floor(x + 0.5)
    } else {
        ceil(x - 0.5)
    }
}

/// Square root via exponent halving + Newton-Raphson iterations.
pub fn sqrt(x: f64) -> f64 {
    if x < 0.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 || x.is_infinite() {
        return x;
    }
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let (m, e) = if exp == -1023 {
        // Subnormal: normalize by scaling by 2^54.
        let s = x * (1u64 << 54) as f64;
        let sb = s.to_bits();
        let se = ((sb >> 52) & 0x7ff) as i32 - 1023 - 54;
        let sm = f64::from_bits((sb & 0x000f_ffff_ffff_ffff) | (1023u64 << 52));
        (sm, se)
    } else {
        let sm = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | (1023u64 << 52));
        (sm, exp)
    };
    let (m_adj, e_half) = if e & 1 != 0 {
        (m * 2.0, (e - 1) / 2)
    } else {
        (m, e / 2)
    };
    // Initial guess in [1, 2]
    let mut y = 0.5 * (1.0 + m_adj * 0.5);
    for _ in 0..8 {
        y = 0.5 * (y + m_adj / y);
    }
    ldexp(y, e_half)
}

/// Cube root via Newton-Raphson.
pub fn cbrt(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = fabs(x);
    let (m, e) = frexp(ax);
    let rem = e.rem_euclid(3);
    let q = (e - rem) / 3;
    let m_adj = m * match rem {
        0 => 1.0,
        1 => 2.0,
        _ => 4.0,
    };
    let mut y = 1.0;
    for _ in 0..10 {
        y = (2.0 * y + m_adj / (y * y)) / 3.0;
    }
    sign * ldexp(y, q)
}

fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let bits = x.to_bits();
    let sign = bits & (1u64 << 63);
    let exp = ((bits >> 52) & 0x7ff) as i32;
    if exp == 0 {
        let scaled = x * (1u64 << 54) as f64;
        let (m, e) = frexp(scaled);
        return (m, e - 54);
    }
    let mant = (bits & 0x000f_ffff_ffff_ffff) | (1022u64 << 52) | sign;
    (f64::from_bits(mant), exp - 1022)
}

fn ldexp(mut x: f64, mut exp: i32) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    while exp > 1023 {
        x *= f64::from_bits(0x7fe0_0000_0000_0000);
        exp -= 1023;
        if x.is_infinite() {
            return x;
        }
    }
    while exp < -1022 {
        x *= f64::from_bits(0x0010_0000_0000_0000);
        exp += 1022;
        if x == 0.0 {
            return x;
        }
    }
    let scale = f64::from_bits(((exp + 1023) as u64) << 52);
    x * scale
}

/// Exponential function `e^x` using range reduction `x = k * ln(2) + r`.
pub fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x > 709.782_712_893_384 {
        return f64::INFINITY;
    }
    if x < -745.133_219_101_941_2 {
        return 0.0;
    }
    // Split LN_2 into high and low parts for accurate range reduction.
    const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
    const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
    let kf = round(x / LN_2);
    let k = kf as i32;
    let r = (x - kf * LN2_HI) - kf * LN2_LO;
    // Taylor polynomial of degree 15 on |r| <= ln(2)/2 ~ 0.347.
    let mut sum = 1.0;
    let mut term = 1.0;
    for n in 1..=16 {
        term *= r / (n as f64);
        sum += term;
    }
    ldexp(sum, k)
}

/// Natural logarithm using range reduction to `[sqrt(0.5), sqrt(2)]` and `atanh` series.
pub fn ln(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    let (mut m, mut e) = frexp(x);
    if m < core::f64::consts::FRAC_1_SQRT_2 {
        m *= 2.0;
        e -= 1;
    }
    // ln(m) = 2 * (t + t^3/3 + t^5/5 + ...), where t = (m - 1) / (m + 1), |t| <= 0.1716.
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let mut term = t;
    let mut sum = t;
    for k in 1..=14 {
        term *= t2;
        sum += term / ((2 * k + 1) as f64);
    }
    const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
    const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
    (e as f64) * LN2_HI + (2.0 * sum + (e as f64) * LN2_LO)
}

pub fn log10(x: f64) -> f64 {
    ln(x) / LN_10
}

pub fn log2(x: f64) -> f64 {
    ln(x) / LN_2
}

/// Floating power `base^exponent`.
pub fn pow(base: f64, exponent: f64) -> f64 {
    if exponent == 0.0 {
        return 1.0;
    }
    if base.is_nan() || exponent.is_nan() {
        return f64::NAN;
    }
    if base == 1.0 {
        return 1.0;
    }
    if base == 0.0 {
        return if exponent > 0.0 { 0.0 } else { f64::INFINITY };
    }
    // Check if exponent is an exact integer.
    let is_int = fabs(exponent) < 9_007_199_254_740_992.0 && floor(exponent) == exponent;
    if base < 0.0 {
        if !is_int {
            return f64::NAN;
        }
        let n = exponent as i64;
        let mag = exp(exponent * ln(-base));
        return if n & 1 != 0 { -mag } else { mag };
    }
    exp(exponent * ln(base))
}

/// Reduces angle `x` modulo `pi/2` using split high/low constants.
fn reduce_trig(x: f64) -> (i64, f64) {
    const PIO2_HI: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
    const PIO2_LO: f64 = f64::from_bits(0x3c91_a626_3314_5c07);
    let qf = round(x / FRAC_PI_2);
    let q = qf as i64;
    let r = (x - qf * PIO2_HI) - qf * PIO2_LO;
    (q, r)
}

fn sin_kernel(r: f64) -> f64 {
    let r2 = r * r;
    let mut term = r;
    let mut sum = r;
    for k in 1..=9 {
        term = -term * r2 / (((2 * k) * (2 * k + 1)) as f64);
        sum += term;
    }
    sum
}

fn cos_kernel(r: f64) -> f64 {
    let r2 = r * r;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..=9 {
        term = -term * r2 / (((2 * k - 1) * (2 * k)) as f64);
        sum += term;
    }
    sum
}

pub fn sin(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (q, r) = reduce_trig(x);
    match q.rem_euclid(4) {
        0 => sin_kernel(r),
        1 => cos_kernel(r),
        2 => -sin_kernel(r),
        _ => -cos_kernel(r),
    }
}

pub fn cos(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let (q, r) = reduce_trig(x);
    match q.rem_euclid(4) {
        0 => cos_kernel(r),
        1 => -sin_kernel(r),
        2 => -cos_kernel(r),
        _ => sin_kernel(r),
    }
}

pub fn tan(x: f64) -> f64 {
    let c = cos(x);
    if fabs(c) < 1e-15 {
        return f64::NAN;
    }
    sin(x) / c
}

/// Arctangent using argument reduction to `[0, tan(pi/12)]` (~0.268).
pub fn atan(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x.is_infinite() {
        return if x > 0.0 { FRAC_PI_2 } else { -FRAC_PI_2 };
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let mut ax = fabs(x);
    let mut offset = 0.0;
    let mut invert = false;
    if ax > 1.0 {
        ax = 1.0 / ax;
        invert = true;
    }
    // Further reduce from [0.268, 1.0] using atan(t) = pi/6 + atan((t*sqrt(3)-1)/(t+sqrt(3)))
    const SQRT3: f64 = 1.732_050_807_568_877_2;
    const TAN_PI_12: f64 = 0.267_949_192_431_122_7;
    const PI_6: f64 = core::f64::consts::FRAC_PI_6;
    if ax > TAN_PI_12 {
        ax = (ax * SQRT3 - 1.0) / (ax + SQRT3);
        offset = PI_6;
    }
    let x2 = ax * ax;
    let mut term = ax;
    let mut sum = ax;
    for k in 1..=14 {
        term = -term * x2;
        sum += term / ((2 * k + 1) as f64);
    }
    let mut res = sum + offset;
    if invert {
        res = FRAC_PI_2 - res;
    }
    sign * res
}

pub fn asin(x: f64) -> f64 {
    if !x.is_finite() || fabs(x) > 1.0 {
        return f64::NAN;
    }
    if x == 1.0 {
        return FRAC_PI_2;
    }
    if x == -1.0 {
        return -FRAC_PI_2;
    }
    atan(x / sqrt(1.0 - x * x))
}

pub fn acos(x: f64) -> f64 {
    if !x.is_finite() || fabs(x) > 1.0 {
        return f64::NAN;
    }
    FRAC_PI_2 - asin(x)
}

pub fn sinh(x: f64) -> f64 {
    if fabs(x) < 1e-4 {
        let x2 = x * x;
        return x * (1.0 + x2 / 6.0 + x2 * x2 / 120.0);
    }
    0.5 * (exp(x) - exp(-x))
}

pub fn cosh(x: f64) -> f64 {
    0.5 * (exp(x) + exp(-x))
}

pub fn tanh(x: f64) -> f64 {
    if x > 20.0 {
        return 1.0;
    }
    if x < -20.0 {
        return -1.0;
    }
    let e2 = exp(2.0 * x);
    (e2 - 1.0) / (e2 + 1.0)
}
