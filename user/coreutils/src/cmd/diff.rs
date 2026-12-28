//! Stub implementations for `cmp`, `diff`.

use alloc::string::String;

use crate::util::warn;

/// The `cmp` command (stub).
pub fn cmp(_args: &[String]) -> i32 {
    warn!("cmp", "not implemented");
    1
}

/// The `diff` command (stub).
pub fn diff(_args: &[String]) -> i32 {
    warn!("diff", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(cmp(&[]), 1);
        assert_eq!(diff(&[]), 1);
    }
}
