//! Stub implementations for `column`, `cut`, `fmt`, `fold`, `paste`.

use alloc::string::String;

use crate::util::warn;

/// The `column` command (stub).
pub fn column(_args: &[String]) -> i32 {
    warn!("column", "not implemented");
    1
}

/// The `cut` command (stub).
pub fn cut(_args: &[String]) -> i32 {
    warn!("cut", "not implemented");
    1
}

/// The `fmt` command (stub).
pub fn fmt(_args: &[String]) -> i32 {
    warn!("fmt", "not implemented");
    1
}

/// The `fold` command (stub).
pub fn fold(_args: &[String]) -> i32 {
    warn!("fold", "not implemented");
    1
}

/// The `paste` command (stub).
pub fn paste(_args: &[String]) -> i32 {
    warn!("paste", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(column(&[]), 1);
        assert_eq!(cut(&[]), 1);
        assert_eq!(fmt(&[]), 1);
        assert_eq!(fold(&[]), 1);
        assert_eq!(paste(&[]), 1);
    }
}
