//! Stub implementations for `stty`, `tty`.

use alloc::string::String;

use crate::util::warn;

/// The `stty` command (stub).
pub fn stty(_args: &[String]) -> i32 {
    warn!("stty", "not implemented");
    1
}

/// The `tty` command (stub).
pub fn tty(_args: &[String]) -> i32 {
    warn!("tty", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(stty(&[]), 1);
        assert_eq!(tty(&[]), 1);
    }
}
