//! Stub implementations for `tree`.

use alloc::string::String;

use crate::util::warn;

/// The `tree` command (stub).
pub fn tree(_args: &[String]) -> i32 {
    warn!("tree", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(tree(&[]), 1);
    }
}
