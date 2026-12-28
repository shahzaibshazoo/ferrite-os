//! Stub implementations for `base64`, `hexdump`, `od`, `strings`.

use alloc::string::String;

use crate::util::warn;

/// The `base64` command (stub).
pub fn base64(_args: &[String]) -> i32 {
    warn!("base64", "not implemented");
    1
}

/// The `hexdump` command (stub).
pub fn hexdump(_args: &[String]) -> i32 {
    warn!("hexdump", "not implemented");
    1
}

/// The `od` command (stub).
pub fn od(_args: &[String]) -> i32 {
    warn!("od", "not implemented");
    1
}

/// The `strings` command (stub).
pub fn strings(_args: &[String]) -> i32 {
    warn!("strings", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(base64(&[]), 1);
        assert_eq!(hexdump(&[]), 1);
        assert_eq!(od(&[]), 1);
        assert_eq!(strings(&[]), 1);
    }
}
