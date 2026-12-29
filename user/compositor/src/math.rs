//! Small `no_std` floating-point helpers without external math dependencies.

/// Floors a finite value to the largest integer less than or equal to `v`.
pub fn floor_f32(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let truncated = v as i64 as f32;
    if v < truncated {
        truncated - 1.0
    } else {
        truncated
    }
}

/// Ceils a finite value to the smallest integer greater than or equal to `v`.
pub fn ceil_f32(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let truncated = v as i64 as f32;
    if v > truncated {
        truncated + 1.0
    } else {
        truncated
    }
}

/// Rounds a finite value to the nearest integer, halves upwards.
pub fn round_i32(v: f32) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    let floored = floor_f32(v + 0.5);
    floored.clamp(i32::MIN as f32, i32::MAX as f32) as i32
}

/// Square root for non-negative finite `f32` values using Newton-Raphson.
pub fn sqrt_f32(x: f32) -> f32 {
    if !x.is_finite() || x <= 0.0 {
        return 0.0;
    }
    // Fast initial estimate using IEEE-754 exponent halving.
    let bits = x.to_bits();
    let approx = f32::from_bits((bits >> 1) + (0x3F80_0000 >> 1));
    let mut y = approx;
    for _ in 0..4 {
        y = 0.5 * (y + x / y);
    }
    y
}
