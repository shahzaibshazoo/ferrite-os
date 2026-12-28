//! Stub implementations for `find`.

use alloc::string::String;

use crate::util::warn;

/// The `find` command (stub).
pub fn find(_args: &[String]) -> i32 {
    warn!("find", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(find(&[]), 1);
    }
}
