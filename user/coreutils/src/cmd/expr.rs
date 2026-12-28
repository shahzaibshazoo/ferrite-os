//! Stub implementations for `expr`.

use alloc::string::String;

use crate::util::warn;

/// The `expr` command (stub).
pub fn expr(_args: &[String]) -> i32 {
    warn!("expr", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(expr(&[]), 1);
    }
}
