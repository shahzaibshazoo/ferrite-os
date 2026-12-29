//! FAT time stamps: local time with a resolution of 2 seconds from 1980 to 2107.

const NANOS: i64 = 1_000_000_000;
const DAY: i64 = 86_400;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub date: u16,
    pub time: u16,
    /// Units of 10 ms, 0 to 199. Only stored for the creation time.
    pub tenth: u8,
}

/// Days since 1970 of a date in the Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

impl Stamp {
    /// From nanoseconds since 1970 in UTC. Times outside the range of FAT are
    /// moved to its ends.
    pub fn from_nanos(nanos: i64, offset_minutes: i32) -> Stamp {
        let first = days_from_civil(1980, 1, 1) * DAY;
        let last = days_from_civil(2108, 1, 1) * DAY - 2;
        let seconds = (nanos.div_euclid(NANOS) + i64::from(offset_minutes) * 60).clamp(first, last);
        let (year, month, day) = civil_from_days(seconds.div_euclid(DAY));
        let rest = seconds.rem_euclid(DAY);
        let (h, m, s) = (rest / 3600, rest / 60 % 60, rest % 60);
        Stamp {
            date: (((year - 1980) << 9) | (month << 5) | day) as u16,
            time: ((h << 11) | (m << 5) | (s / 2)) as u16,
            tenth: ((s % 2) * 100 + nanos.rem_euclid(NANOS) / 10_000_000) as u8,
        }
    }

    /// Nanoseconds since 1970 in UTC at the 2 second resolution of the stored
    /// time. 0 when no date is stored.
    pub fn to_nanos(self, offset_minutes: i32) -> i64 {
        if self.date == 0 {
            return 0;
        }
        let year = 1980 + i64::from(self.date >> 9);
        let month = i64::from(self.date >> 5 & 15).clamp(1, 12);
        let day = i64::from(self.date & 31).max(1);
        let h = i64::from(self.time >> 11).min(23);
        let m = i64::from(self.time >> 5 & 63).min(59);
        let s = i64::from(self.time & 31).min(29) * 2;
        let seconds = days_from_civil(year, month, day) * DAY + h * 3600 + m * 60 + s;
        seconds
            .saturating_sub(i64::from(offset_minutes).saturating_mul(60))
            .saturating_mul(NANOS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_dates() {
        // 2026-12-28 13:45:31 UTC
        let t = 1_798_465_531 * NANOS + 250_000_000;
        let s = Stamp::from_nanos(t, 0);
        assert_eq!(s.date, (46 << 9) | (12 << 5) | 28);
        assert_eq!(s.time, (13 << 11) | (45 << 5) | 15);
        assert_eq!(s.tenth, 125);
        assert_eq!(s.to_nanos(0), 1_798_465_530 * NANOS);
        let east = Stamp::from_nanos(t, 120);
        assert_eq!(east.time >> 11, 15);
        assert_eq!(east.to_nanos(120), s.to_nanos(0));
    }

    #[test]
    fn range_ends_are_clamped() {
        assert_eq!(Stamp::from_nanos(0, 0).date, (1 << 5) | 1);
        let far = Stamp::from_nanos(i64::MAX, 0);
        assert_eq!(far.date, (127 << 9) | (12 << 5) | 31);
        assert_eq!(Stamp::default().to_nanos(0), 0);
    }

    #[test]
    fn every_day_survives_the_round_trip() {
        for day in days_from_civil(1980, 1, 1)..days_from_civil(2108, 1, 1) {
            let t = day * DAY * NANOS;
            assert_eq!(Stamp::from_nanos(t, 0).to_nanos(0), t);
        }
    }

    #[test]
    fn extreme_offset_saturates_without_panic() {
        let s = Stamp {
            date: 0x0021,
            time: 0,
            tenth: 0,
        };
        let _ = s.to_nanos(i32::MIN);
        let _ = s.to_nanos(i32::MAX);
    }
}
