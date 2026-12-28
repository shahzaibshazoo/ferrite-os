//! Stub implementations for `file`.

use alloc::string::String;

use crate::util::warn;

/// The `file` command (stub).
pub fn file(_args: &[String]) -> i32 {
    warn!("file", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(file(&[]), 1);
    }
}
