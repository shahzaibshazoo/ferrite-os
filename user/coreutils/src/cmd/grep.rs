//! Stub implementations for `grep`.

use alloc::string::String;

use crate::util::warn;

/// The `grep` command (stub).
pub fn grep(_args: &[String]) -> i32 {
    warn!("grep", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(grep(&[]), 1);
    }
}
