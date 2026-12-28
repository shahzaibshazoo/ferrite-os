//! Stub implementations for `less`.

use alloc::string::String;

use crate::util::warn;

/// The `less` command (stub).
pub fn less(_args: &[String]) -> i32 {
    warn!("less", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(less(&[]), 1);
    }
}
