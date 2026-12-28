//! Stub implementations for `sort`, `uniq`.

use alloc::string::String;

use crate::util::warn;

/// The `sort` command (stub).
pub fn sort(_args: &[String]) -> i32 {
    warn!("sort", "not implemented");
    1
}

/// The `uniq` command (stub).
pub fn uniq(_args: &[String]) -> i32 {
    warn!("uniq", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(sort(&[]), 1);
        assert_eq!(uniq(&[]), 1);
    }
}
