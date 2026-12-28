//! Random numbers from the kernel, good enough for keys.

use crate::{Result, back};

/// Fill `buf` with random bytes.
pub fn try_fill(buf: &mut [u8]) -> Result<()> {
    back::getrandom(buf)
}

/// Fill `buf` with random bytes.
///
/// # Panics
/// If the kernel cannot deliver them. That cannot happen on a working system,
/// and going on with predictable bytes would be worse.
pub fn fill(buf: &mut [u8]) {
    if let Err(e) = try_fill(buf) {
        panic!("no random numbers: {e}");
    }
}

/// A random number.
pub fn u64() -> u64 {
    let mut bytes = [0; 8];
    fill(&mut bytes);
    core::primitive::u64::from_ne_bytes(bytes)
}

/// A random number.
pub fn u32() -> u32 {
    u64() as u32
}

/// A random number below `bound`, every one equally likely. 0 if `bound` is 0.
pub fn below(bound: u64) -> u64 {
    if bound == 0 {
        return 0;
    }
    // Numbers in the incomplete last round would favour small results.
    let limit = core::primitive::u64::MAX - core::primitive::u64::MAX % bound;
    loop {
        let n = u64();
        if n < limit {
            return n % bound;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bytes_vary_and_bounds_hold() {
        let mut a = [0u8; 1000];
        super::fill(&mut a);
        assert!(a.iter().filter(|&&b| b == 0).count() < 50);
        assert_ne!(super::u64(), super::u64());
        let mut seen = [false; 5];
        for _ in 0..500 {
            seen[super::below(5) as usize] = true;
        }
        assert_eq!(seen, [true; 5]);
        assert_eq!((super::below(0), super::below(1)), (0, 0));
    }
}
