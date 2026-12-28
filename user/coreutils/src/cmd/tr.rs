//! Stub implementations for `tr`.

use alloc::string::String;

use crate::util::warn;

/// The `tr` command (stub).
pub fn tr(_args: &[String]) -> i32 {
    warn!("tr", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(tr(&[]), 1);
    }
}
