//! Stub implementations for `cat`, `head`, `nl`, `rev`, `tac`.

use alloc::string::String;

use crate::util::warn;

/// The `cat` command (stub).
pub fn cat(_args: &[String]) -> i32 {
    warn!("cat", "not implemented");
    1
}

/// The `head` command (stub).
pub fn head(_args: &[String]) -> i32 {
    warn!("head", "not implemented");
    1
}

/// The `nl` command (stub).
pub fn nl(_args: &[String]) -> i32 {
    warn!("nl", "not implemented");
    1
}

/// The `rev` command (stub).
pub fn rev(_args: &[String]) -> i32 {
    warn!("rev", "not implemented");
    1
}

/// The `tac` command (stub).
pub fn tac(_args: &[String]) -> i32 {
    warn!("tac", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(cat(&[]), 1);
        assert_eq!(head(&[]), 1);
        assert_eq!(nl(&[]), 1);
        assert_eq!(rev(&[]), 1);
        assert_eq!(tac(&[]), 1);
    }
}
