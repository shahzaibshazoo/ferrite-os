//! Stub implementations for `tail`.

use alloc::string::String;

use crate::util::warn;

/// The `tail` command (stub).
pub fn tail(_args: &[String]) -> i32 {
    warn!("tail", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(tail(&[]), 1);
    }
}
