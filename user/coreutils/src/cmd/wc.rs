//! Stub implementations for `wc`.

use alloc::string::String;

use crate::util::warn;

/// The `wc` command (stub).
pub fn wc(_args: &[String]) -> i32 {
    warn!("wc", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(wc(&[]), 1);
    }
}
