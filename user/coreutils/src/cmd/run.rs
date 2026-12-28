//! Stub implementations for `env`, `nohup`, `printenv`, `time`, `timeout`, `watch`.

use alloc::string::String;

use crate::util::warn;

/// The `env` command (stub).
pub fn env(_args: &[String]) -> i32 {
    warn!("env", "not implemented");
    1
}

/// The `nohup` command (stub).
pub fn nohup(_args: &[String]) -> i32 {
    warn!("nohup", "not implemented");
    1
}

/// The `printenv` command (stub).
pub fn printenv(_args: &[String]) -> i32 {
    warn!("printenv", "not implemented");
    1
}

/// The `time` command (stub).
pub fn time(_args: &[String]) -> i32 {
    warn!("time", "not implemented");
    1
}

/// The `timeout` command (stub).
pub fn timeout(_args: &[String]) -> i32 {
    warn!("timeout", "not implemented");
    1
}

/// The `watch` command (stub).
pub fn watch(_args: &[String]) -> i32 {
    warn!("watch", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(env(&[]), 1);
        assert_eq!(nohup(&[]), 1);
        assert_eq!(printenv(&[]), 1);
        assert_eq!(time(&[]), 1);
        assert_eq!(timeout(&[]), 1);
        assert_eq!(watch(&[]), 1);
    }
}
