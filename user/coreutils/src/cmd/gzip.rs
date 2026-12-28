//! Stub implementations for `gunzip`, `gzip`, `zcat`.

use alloc::string::String;

use crate::util::warn;

/// The `gunzip` command (stub).
pub fn gunzip(_args: &[String]) -> i32 {
    warn!("gunzip", "not implemented");
    1
}

/// The `gzip` command (stub).
pub fn gzip(_args: &[String]) -> i32 {
    warn!("gzip", "not implemented");
    1
}

/// The `zcat` command (stub).
pub fn zcat(_args: &[String]) -> i32 {
    warn!("zcat", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(gunzip(&[]), 1);
        assert_eq!(gzip(&[]), 1);
        assert_eq!(zcat(&[]), 1);
    }
}
