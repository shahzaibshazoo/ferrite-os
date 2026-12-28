//! Stub implementations for `ls`.

use alloc::string::String;

use crate::util::warn;

/// The `ls` command (stub).
pub fn ls(_args: &[String]) -> i32 {
    warn!("ls", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(ls(&[]), 1);
    }
}
