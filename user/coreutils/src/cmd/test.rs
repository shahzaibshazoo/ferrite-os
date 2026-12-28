//! Stub implementations for `[`, `test`.

use alloc::string::String;

use crate::util::warn;

/// The `[` command (stub).
pub fn bracket(_args: &[String]) -> i32 {
    warn!("[", "not implemented");
    1
}

/// The `test` command (stub).
pub fn test(_args: &[String]) -> i32 {
    warn!("test", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(bracket(&[]), 1);
        assert_eq!(test(&[]), 1);
    }
}
