//! Stub implementations for `clear`, `false`, `reset`, `seq`, `sleep`, `tee`, `true`, `yes`.

use alloc::string::String;

use crate::util::warn;

/// The `clear` command (stub).
pub fn clear(_args: &[String]) -> i32 {
    warn!("clear", "not implemented");
    1
}

/// The `false` command (stub).
pub fn false_(_args: &[String]) -> i32 {
    warn!("false", "not implemented");
    1
}

/// The `reset` command (stub).
pub fn reset(_args: &[String]) -> i32 {
    warn!("reset", "not implemented");
    1
}

/// The `seq` command (stub).
pub fn seq(_args: &[String]) -> i32 {
    warn!("seq", "not implemented");
    1
}

/// The `sleep` command (stub).
pub fn sleep(_args: &[String]) -> i32 {
    warn!("sleep", "not implemented");
    1
}

/// The `tee` command (stub).
pub fn tee(_args: &[String]) -> i32 {
    warn!("tee", "not implemented");
    1
}

/// The `true` command (stub).
pub fn true_(_args: &[String]) -> i32 {
    warn!("true", "not implemented");
    1
}

/// The `yes` command (stub).
pub fn yes(_args: &[String]) -> i32 {
    warn!("yes", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(clear(&[]), 1);
        assert_eq!(false_(&[]), 1);
        assert_eq!(reset(&[]), 1);
        assert_eq!(seq(&[]), 1);
        assert_eq!(sleep(&[]), 1);
        assert_eq!(tee(&[]), 1);
        assert_eq!(true_(&[]), 1);
        assert_eq!(yes(&[]), 1);
    }
}
