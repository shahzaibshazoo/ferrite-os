//! Stub implementations for `md5sum`, `sha1sum`, `sha256sum`, `sha512sum`.

use alloc::string::String;

use crate::util::warn;

/// The `md5sum` command (stub).
pub fn md5sum(_args: &[String]) -> i32 {
    warn!("md5sum", "not implemented");
    1
}

/// The `sha1sum` command (stub).
pub fn sha1sum(_args: &[String]) -> i32 {
    warn!("sha1sum", "not implemented");
    1
}

/// The `sha256sum` command (stub).
pub fn sha256sum(_args: &[String]) -> i32 {
    warn!("sha256sum", "not implemented");
    1
}

/// The `sha512sum` command (stub).
pub fn sha512sum(_args: &[String]) -> i32 {
    warn!("sha512sum", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(md5sum(&[]), 1);
        assert_eq!(sha1sum(&[]), 1);
        assert_eq!(sha256sum(&[]), 1);
        assert_eq!(sha512sum(&[]), 1);
    }
}
