//! Stub implementations for `dd`, `split`, `sync`, `truncate`.

use alloc::string::String;

use crate::util::warn;

/// The `dd` command (stub).
pub fn dd(_args: &[String]) -> i32 {
    warn!("dd", "not implemented");
    1
}

/// The `split` command (stub).
pub fn split(_args: &[String]) -> i32 {
    warn!("split", "not implemented");
    1
}

/// The `sync` command (stub).
pub fn sync(_args: &[String]) -> i32 {
    warn!("sync", "not implemented");
    1
}

/// The `truncate` command (stub).
pub fn truncate(_args: &[String]) -> i32 {
    warn!("truncate", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(dd(&[]), 1);
        assert_eq!(split(&[]), 1);
        assert_eq!(sync(&[]), 1);
        assert_eq!(truncate(&[]), 1);
    }
}
