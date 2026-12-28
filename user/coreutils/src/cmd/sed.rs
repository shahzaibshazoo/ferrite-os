//! Stub implementations for `sed`.

use alloc::string::String;

use crate::util::warn;

/// The `sed` command (stub).
pub fn sed(_args: &[String]) -> i32 {
    warn!("sed", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(sed(&[]), 1);
    }
}
