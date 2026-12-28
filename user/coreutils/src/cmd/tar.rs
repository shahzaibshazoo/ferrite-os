//! Stub implementations for `tar`.

use alloc::string::String;

use crate::util::warn;

/// The `tar` command (stub).
pub fn tar(_args: &[String]) -> i32 {
    warn!("tar", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(tar(&[]), 1);
    }
}
