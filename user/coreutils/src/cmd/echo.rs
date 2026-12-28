//! Stub implementations for `echo`, `printf`.

use alloc::string::String;

use crate::util::warn;

/// The `echo` command (stub).
pub fn echo(_args: &[String]) -> i32 {
    warn!("echo", "not implemented");
    1
}

/// The `printf` command (stub).
pub fn printf(_args: &[String]) -> i32 {
    warn!("printf", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(echo(&[]), 1);
        assert_eq!(printf(&[]), 1);
    }
}
