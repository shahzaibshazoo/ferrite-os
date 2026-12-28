//! Stub implementations for `cal`, `date`.

use alloc::string::String;
use fe_util::tz::TimeZone;

use crate::util::warn;

/// Parse a date string into nanoseconds since the Unix epoch.
///
/// Not implemented yet. Always returns `None`.
pub fn parse_date(_text: &str, _zone: &TimeZone, _now: i64) -> Option<i64> {
    None
}

/// The `cal` command (stub).
pub fn cal(_args: &[String]) -> i32 {
    warn!("cal", "not implemented");
    1
}

/// The `date` command (stub).
pub fn date(_args: &[String]) -> i32 {
    warn!("date", "not implemented");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_error() {
        assert_eq!(cal(&[]), 1);
        assert_eq!(date(&[]), 1);
        assert_eq!(parse_date("2026-01-01", &TimeZone::default(), 0), None);
    }
}
