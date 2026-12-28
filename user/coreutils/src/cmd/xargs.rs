//! Stub implementations for `xargs`.

use alloc::string::String;

use crate::util::warn;

/// The `xargs` command (stub).
pub fn xargs(_args: &[String]) -> i32 {
    warn!("xargs", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(xargs(&[]), 1);
    }
}
