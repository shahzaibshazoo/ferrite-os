//! Civil dates and times in the proleptic Gregorian calendar.
//!
//! Instants are counted from 1970-01-01 00:00:00 UTC without leap seconds, as
//! the kernel clock does. Years from -9999 to 9999 are accepted everywhere.
//! Nanosecond counts in an `i64` only reach from 1677 to 2262.

use alloc::format;
use alloc::string::String;
use core::fmt::{self, Write};

/// Nanoseconds in one second.
pub const NANOS_PER_SECOND: i64 = 1_000_000_000;
/// Seconds in one civil day.
pub const SECONDS_PER_DAY: i64 = 86_400;
/// Smallest year a [`Date`] can hold.
pub const MIN_YEAR: i32 = -9999;
/// Largest year a [`Date`] can hold.
pub const MAX_YEAR: i32 = 9999;

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Day of the week.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Weekday {
    /// Monday.
    Monday,
    /// Tuesday.
    Tuesday,
    /// Wednesday.
    Wednesday,
    /// Thursday.
    Thursday,
    /// Friday.
    Friday,
    /// Saturday.
    Saturday,
    /// Sunday.
    Sunday,
}

impl Weekday {
    /// All days, Monday first.
    pub const ALL: [Weekday; 7] = [
        Weekday::Monday,
        Weekday::Tuesday,
        Weekday::Wednesday,
        Weekday::Thursday,
        Weekday::Friday,
        Weekday::Saturday,
        Weekday::Sunday,
    ];

    /// 1 for Monday up to 7 for Sunday, as in ISO 8601.
    pub fn number_from_monday(self) -> u8 {
        self as u8 + 1
    }

    /// 0 for Sunday up to 6 for Saturday, as in C and POSIX.
    pub fn number_from_sunday(self) -> u8 {
        (self as u8 + 1) % 7
    }

    /// English name, "Monday".
    pub fn name(self) -> &'static str {
        [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ][self as usize]
    }

    /// Three letter name, "Mon".
    pub fn short_name(self) -> &'static str {
        &self.name()[..3]
    }
}

/// English name of a month from 1 to 12, or an empty string.
pub fn month_name(month: u8) -> &'static str {
    MONTH_NAMES
        .get(usize::from(month).wrapping_sub(1))
        .copied()
        .unwrap_or("")
}

/// Whether the year has a 29th of February.
pub fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Number of days in a month, 0 when the month is not 1 to 12.
pub fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// 365 or 366.
pub fn days_in_year(year: i32) -> u16 {
    if is_leap_year(year) { 366 } else { 365 }
}

/// Days since 1970-01-01. The year starts in March here, which puts the leap
/// day at the end and makes month lengths regular.
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// A week in the ISO 8601 week calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsoWeek {
    /// The week based year, which differs from the calendar year around New Year.
    pub year: i32,
    /// 1 to 53.
    pub week: u8,
}

/// A calendar date. Values are always valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: i32,
    month: u8,
    day: u8,
}

impl Date {
    /// 1970-01-01.
    pub const EPOCH: Date = Date {
        year: 1970,
        month: 1,
        day: 1,
    };

    /// `None` when the date does not exist.
    pub fn new(year: i32, month: u8, day: u8) -> Option<Date> {
        if !(MIN_YEAR..=MAX_YEAR).contains(&year) || day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Date { year, month, day })
    }

    /// Year.
    pub fn year(self) -> i32 {
        self.year
    }
    /// Month, 1 to 12.
    pub fn month(self) -> u8 {
        self.month
    }
    /// Day of the month, 1 to 31.
    pub fn day(self) -> u8 {
        self.day
    }

    /// The date a number of days after 1970-01-01.
    pub fn from_days(days: i64) -> Option<Date> {
        // Far beyond the supported years, and small enough not to overflow below.
        if !(-5_000_000..=5_000_000).contains(&days) {
            return None;
        }
        let (year, month, day) = civil_from_days(days);
        Date::new(i32::try_from(year).ok()?, month, day)
    }

    /// Days since 1970-01-01, negative before it.
    pub fn to_days(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    /// Day of the week.
    pub fn weekday(self) -> Weekday {
        // 1970-01-01 was a Thursday.
        Weekday::ALL[(self.to_days() + 3).rem_euclid(7) as usize]
    }

    /// 1 for the 1st of January up to 365 or 366.
    pub fn day_of_year(self) -> u16 {
        (self.to_days() - days_from_civil(self.year, 1, 1) + 1) as u16
    }

    /// The date with the given day of the year, counted from 1.
    pub fn from_day_of_year(year: i32, day: u16) -> Option<Date> {
        if day == 0 || day > days_in_year(year) {
            return None;
        }
        Date::new(year, 1, 1)?.add_days(i64::from(day) - 1)
    }

    /// ISO 8601 week. Weeks start on Monday and week 1 holds the first Thursday.
    pub fn iso_week(self) -> IsoWeek {
        // The week belongs to the year that holds its Thursday.
        let thursday = self.to_days() - i64::from(self.weekday().number_from_monday()) + 4;
        let (year, _, _) = civil_from_days(thursday);
        let year = year as i32;
        let week = (thursday - days_from_civil(year, 1, 1)) / 7 + 1;
        IsoWeek {
            year,
            week: week as u8,
        }
    }

    /// Moves by whole days. `None` outside the supported years.
    pub fn add_days(self, days: i64) -> Option<Date> {
        Date::from_days(self.to_days().checked_add(days)?)
    }

    /// Moves by whole months. A day that the new month does not have becomes
    /// its last day, so 31 January plus one month is the end of February.
    pub fn add_months(self, months: i64) -> Option<Date> {
        let total = i64::from(self.year) * 12 + i64::from(self.month) - 1;
        let total = total.checked_add(months)?;
        let year = i32::try_from(total.div_euclid(12)).ok()?;
        let month = total.rem_euclid(12) as u8 + 1;
        Date::new(year, month, self.day.min(days_in_month(year, month)))
    }

    /// Moves by whole years, with 29 February becoming 28 February when needed.
    pub fn add_years(self, years: i64) -> Option<Date> {
        self.add_months(years.checked_mul(12)?)
    }

    /// Days from `self` to `other`, negative when `other` is earlier.
    pub fn days_until(self, other: Date) -> i64 {
        other.to_days() - self.to_days()
    }

    /// The `n`th given weekday of a month. `n` counts from 1, and 5 means the
    /// last one, which may be the fourth.
    pub fn nth_weekday(year: i32, month: u8, n: u8, weekday: Weekday) -> Option<Date> {
        let first = Date::new(year, month, 1)?;
        if !(1..=5).contains(&n) {
            return None;
        }
        let shift = (weekday as i32 - first.weekday() as i32).rem_euclid(7) as u8;
        let mut day = 1 + shift + (n - 1) * 7;
        if day > days_in_month(year, month) {
            day -= 7;
        }
        Date::new(year, month, day)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_year(f, self.year)?;
        write!(f, "-{:02}-{:02}", self.month, self.day)
    }
}

fn write_year(w: &mut dyn Write, year: i32) -> fmt::Result {
    if year < 0 {
        write!(w, "-{:04}", -year)
    } else {
        write!(w, "{year:04}")
    }
}

/// A time of day. Values are always valid and there is no leap second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time {
    hour: u8,
    minute: u8,
    second: u8,
    nanosecond: u32,
}

impl Time {
    /// 00:00:00.
    pub const MIDNIGHT: Time = Time {
        hour: 0,
        minute: 0,
        second: 0,
        nanosecond: 0,
    };

    /// `None` when a field is out of range.
    pub fn new(hour: u8, minute: u8, second: u8) -> Option<Time> {
        (hour < 24 && minute < 60 && second < 60).then_some(Time {
            hour,
            minute,
            second,
            nanosecond: 0,
        })
    }

    /// Replaces the part below one second.
    pub fn with_nanosecond(self, nanosecond: u32) -> Option<Time> {
        (nanosecond < 1_000_000_000).then_some(Time { nanosecond, ..self })
    }

    /// The time a number of seconds after midnight, below 86400.
    pub fn from_seconds_of_day(seconds: u32) -> Option<Time> {
        if seconds >= 86_400 {
            return None;
        }
        Time::new(
            (seconds / 3600) as u8,
            (seconds / 60 % 60) as u8,
            (seconds % 60) as u8,
        )
    }

    /// Seconds since midnight.
    pub fn seconds_of_day(self) -> u32 {
        u32::from(self.hour) * 3600 + u32::from(self.minute) * 60 + u32::from(self.second)
    }

    /// Hour, 0 to 23.
    pub fn hour(self) -> u8 {
        self.hour
    }
    /// Minute, 0 to 59.
    pub fn minute(self) -> u8 {
        self.minute
    }
    /// Second, 0 to 59.
    pub fn second(self) -> u8 {
        self.second
    }
    /// Part below one second in nanoseconds.
    pub fn nanosecond(self) -> u32 {
        self.nanosecond
    }
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
    }
}

/// A date with a time of day, not tied to a time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTime {
    /// The day.
    pub date: Date,
    /// The time on that day.
    pub time: Time,
}

impl DateTime {
    /// 1970-01-01 00:00:00.
    pub const EPOCH: DateTime = DateTime {
        date: Date::EPOCH,
        time: Time::MIDNIGHT,
    };

    /// `None` when the date or time does not exist.
    pub fn new(
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Option<DateTime> {
        Some(DateTime {
            date: Date::new(year, month, day)?,
            time: Time::new(hour, minute, second)?,
        })
    }

    /// UTC civil time of an instant in seconds.
    pub fn from_unix_secs(secs: i64) -> Option<DateTime> {
        Some(DateTime {
            date: Date::from_days(secs.div_euclid(SECONDS_PER_DAY))?,
            time: Time::from_seconds_of_day(secs.rem_euclid(SECONDS_PER_DAY) as u32)?,
        })
    }

    /// UTC civil time of an instant in nanoseconds. Every `i64` is in range.
    pub fn from_unix_nanos(nanos: i64) -> DateTime {
        let secs = nanos.div_euclid(NANOS_PER_SECOND);
        let mut time = DateTime::from_unix_secs(secs).unwrap_or(DateTime::EPOCH);
        time.time.nanosecond = nanos.rem_euclid(NANOS_PER_SECOND) as u32;
        time
    }

    /// Seconds since 1970, reading `self` as UTC. The part below a second is dropped.
    pub fn to_unix_secs(self) -> i64 {
        self.date.to_days() * SECONDS_PER_DAY + i64::from(self.time.seconds_of_day())
    }

    /// Nanoseconds since 1970, `None` outside the years 1677 to 2262.
    pub fn to_unix_nanos(self) -> Option<i64> {
        let nanos = i128::from(self.to_unix_secs()) * i128::from(NANOS_PER_SECOND)
            + i128::from(self.time.nanosecond);
        i64::try_from(nanos).ok()
    }

    /// Moves by a number of seconds.
    pub fn add_seconds(self, seconds: i64) -> Option<DateTime> {
        let mut out = DateTime::from_unix_secs(self.to_unix_secs().checked_add(seconds)?)?;
        out.time.nanosecond = self.time.nanosecond;
        Some(out)
    }

    /// Moves by whole days and keeps the time.
    pub fn add_days(self, days: i64) -> Option<DateTime> {
        Some(DateTime {
            date: self.date.add_days(days)?,
            time: self.time,
        })
    }

    /// Moves by whole months, see [`Date::add_months`].
    pub fn add_months(self, months: i64) -> Option<DateTime> {
        Some(DateTime {
            date: self.date.add_months(months)?,
            time: self.time,
        })
    }

    /// Formats a UTC time with a `strftime` like pattern, see [`format_into`].
    pub fn format(self, pattern: &str) -> String {
        let mut out = String::new();
        // Writing into a String cannot fail.
        let _ = format_into(&mut out, self, 0, "UTC", pattern);
        out
    }
}

impl fmt::Display for DateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.date, self.time)
    }
}

/// Writes `time`, which is local time `offset` seconds east of UTC, using a
/// pattern.
///
/// Supported conversions: `%Y %C %y %m %d %e %H %k %I %l %M %S %N %f %L %p %P
/// %a %A %b %h %B %j %u %w %U %W %V %G %g %s %z %:z %Z %F %T %R %r %D %x %X %c
/// %n %t %%`. Between `%` and the letter may stand a flag (`-` no padding,
/// `_` spaces, `0` zeros, `^` capitals) and a width of at most 64. For `%N`
/// the width is the number of digits, so `%3N` gives milliseconds. Anything
/// else is copied unchanged.
pub fn format_into(
    out: &mut dyn Write,
    time: DateTime,
    offset: i32,
    abbreviation: &str,
    pattern: &str,
) -> fmt::Result {
    let mut chars = pattern.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c != '%' {
            out.write_char(c)?;
            continue;
        }
        let mut pad = None;
        let mut upper = false;
        while let Some(&(_, f)) = chars.peek() {
            match f {
                '-' => pad = Some(None),
                '_' => pad = Some(Some(' ')),
                '0' => pad = Some(Some('0')),
                '^' => upper = true,
                _ => break,
            }
            chars.next();
        }
        let mut width = None;
        while let Some(&(_, d)) = chars.peek() {
            let Some(d) = d.to_digit(10) else { break };
            width = Some((width.unwrap_or(0) * 10 + d as usize).min(64));
            chars.next();
        }
        let mut colon = false;
        if let Some(&(_, ':')) = chars.peek() {
            colon = true;
            chars.next();
        }
        let Some((end, spec)) = chars.next() else {
            out.write_str(&pattern[start..])?;
            break;
        };
        let spec_of = Spec {
            pad,
            width,
            upper,
            colon,
        };
        if !spec_of.write(out, time, offset, abbreviation, spec)? {
            out.write_str(&pattern[start..end + spec.len_utf8()])?;
        }
    }
    Ok(())
}

struct Spec {
    /// `None` keeps the default padding, `Some(None)` switches it off.
    pad: Option<Option<char>>,
    width: Option<usize>,
    upper: bool,
    colon: bool,
}

impl Spec {
    fn number(&self, out: &mut dyn Write, value: i64, width: usize, pad: char) -> fmt::Result {
        let pad = self.pad.unwrap_or(Some(pad));
        let mut digits = format!("{}", value.unsigned_abs());
        let negative = value < 0;
        if let Some(fill) = pad {
            let width = self.width.unwrap_or(width);
            let len = digits.len() + usize::from(negative);
            let missing = width.saturating_sub(len);
            if fill == '0' {
                if negative {
                    out.write_char('-')?;
                }
                for _ in 0..missing {
                    out.write_char('0')?;
                }
                return out.write_str(&digits);
            }
            for _ in 0..missing {
                out.write_char(fill)?;
            }
        }
        if negative {
            digits.insert(0, '-');
        }
        out.write_str(&digits)
    }

    fn text(&self, out: &mut dyn Write, value: &str) -> fmt::Result {
        if let Some(width) = self.width {
            let fill = self.pad.unwrap_or(Some(' '));
            if let Some(fill) = fill {
                for _ in value.chars().count()..width {
                    out.write_char(fill)?;
                }
            }
        }
        if self.upper {
            for c in value.chars().flat_map(char::to_uppercase) {
                out.write_char(c)?;
            }
            Ok(())
        } else {
            out.write_str(value)
        }
    }

    /// Returns false for an unknown conversion.
    fn write(
        &self,
        out: &mut dyn Write,
        t: DateTime,
        offset: i32,
        abbreviation: &str,
        spec: char,
    ) -> Result<bool, fmt::Error> {
        let date = t.date;
        let time = t.time;
        let year = i64::from(date.year);
        let hour12 = (i64::from(time.hour) + 11) % 12 + 1;
        let yday = i64::from(date.day_of_year());
        let composite = |out: &mut dyn Write, pattern: &str| {
            let mut s = String::new();
            format_into(&mut s, t, offset, abbreviation, pattern)?;
            self.text(out, &s)
        };
        match spec {
            'Y' => self.number(out, year, 4, '0')?,
            'C' => self.number(out, year.div_euclid(100), 2, '0')?,
            'y' => self.number(out, year.rem_euclid(100), 2, '0')?,
            'm' => self.number(out, date.month.into(), 2, '0')?,
            'd' => self.number(out, date.day.into(), 2, '0')?,
            'e' => self.number(out, date.day.into(), 2, ' ')?,
            'H' => self.number(out, time.hour.into(), 2, '0')?,
            'k' => self.number(out, time.hour.into(), 2, ' ')?,
            'I' => self.number(out, hour12, 2, '0')?,
            'l' => self.number(out, hour12, 2, ' ')?,
            'M' => self.number(out, time.minute.into(), 2, '0')?,
            'S' => self.number(out, time.second.into(), 2, '0')?,
            // A width is the number of digits of the fraction, as in GNU date.
            'N' => match self.width {
                Some(width @ 1..) => {
                    let digits = format!("{:09}", time.nanosecond);
                    out.write_str(&digits[..width.min(9)])?;
                    for _ in 9..width {
                        out.write_char('0')?;
                    }
                }
                _ => self.number(out, time.nanosecond.into(), 9, '0')?,
            },
            'f' => self.number(out, (time.nanosecond / 1000).into(), 6, '0')?,
            'L' => self.number(out, (time.nanosecond / 1_000_000).into(), 3, '0')?,
            'p' => self.text(out, if time.hour < 12 { "AM" } else { "PM" })?,
            'P' => self.text(out, if time.hour < 12 { "am" } else { "pm" })?,
            'a' => self.text(out, date.weekday().short_name())?,
            'A' => self.text(out, date.weekday().name())?,
            'b' | 'h' => self.text(out, &month_name(date.month)[..3])?,
            'B' => self.text(out, month_name(date.month))?,
            'j' => self.number(out, yday, 3, '0')?,
            'u' => self.number(out, date.weekday().number_from_monday().into(), 1, '0')?,
            'w' => self.number(out, date.weekday().number_from_sunday().into(), 1, '0')?,
            'U' => {
                let week = (yday + 6 - i64::from(date.weekday().number_from_sunday())) / 7;
                self.number(out, week, 2, '0')?
            }
            'W' => {
                let week = (yday + 6 - (date.weekday() as i64)) / 7;
                self.number(out, week, 2, '0')?
            }
            'V' => self.number(out, date.iso_week().week.into(), 2, '0')?,
            'G' => self.number(out, date.iso_week().year.into(), 4, '0')?,
            'g' => self.number(out, i64::from(date.iso_week().year).rem_euclid(100), 2, '0')?,
            's' => self.number(out, t.to_unix_secs() - i64::from(offset), 1, '0')?,
            'z' => {
                let sign = if offset < 0 { '-' } else { '+' };
                let abs = offset.unsigned_abs();
                let sep = if self.colon { ":" } else { "" };
                let s = format!("{sign}{:02}{sep}{:02}", abs / 3600, abs / 60 % 60);
                self.text(out, &s)?
            }
            'Z' => self.text(out, abbreviation)?,
            'F' => composite(out, "%Y-%m-%d")?,
            'T' | 'X' => composite(out, "%H:%M:%S")?,
            'R' => composite(out, "%H:%M")?,
            'r' => composite(out, "%I:%M:%S %p")?,
            'D' | 'x' => composite(out, "%m/%d/%y")?,
            'c' => composite(out, "%a %b %e %H:%M:%S %Y")?,
            'n' => out.write_char('\n')?,
            't' => out.write_char('\t')?,
            '%' => out.write_char('%')?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// The text could not be read as a date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseError;

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid date")
    }
}

impl core::error::Error for ParseError {}

/// Result of [`parse`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed {
    /// Civil date and time as written. Midnight when no time was given.
    pub datetime: DateTime,
    /// Seconds east of UTC when the text named an offset.
    pub offset: Option<i32>,
    /// Whether the text had a time of day.
    pub has_time: bool,
}

impl Parsed {
    /// Seconds since 1970, using `default_offset` when the text named none.
    /// For a zone with daylight saving use [`crate::tz::TimeZone::local_to_utc`].
    pub fn to_unix_secs(&self, default_offset: i32) -> i64 {
        self.datetime.to_unix_secs() - i64::from(self.offset.unwrap_or(default_offset))
    }
}

/// Reads the common written forms of a date.
///
/// * `2026-12-28`, `2026/12/28`
/// * `2026-12-28 14:05`, `2026-12-28 14:05:00`, `2026-12-28T14:05:00.5+05:00`
/// * HTTP: `Sun, 06 Nov 1994 08:49:37 GMT`, `Sunday, 06-Nov-94 08:49:37 GMT`,
///   `Sun Nov  6 08:49:37 1994`
/// * mail headers and plain English: `Mon, 28 Dec 2026 14:05:00 +0500`,
///   `28 December 2026`, `Dec 28, 2026 2:05 pm`
pub fn parse(text: &str) -> Result<Parsed, ParseError> {
    let text = text.trim();
    if text.len() > 64 || !text.is_ascii() {
        return Err(ParseError);
    }
    parse_numeric(text)
        .or_else(|| parse_words(text))
        .ok_or(ParseError)
}

/// Splits off a run of ASCII digits between `min` and `max` long.
fn digits<'a>(s: &mut &'a str, min: usize, max: usize) -> Option<&'a str> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    if n < min || n > max {
        return None;
    }
    let (head, tail) = s.split_at(n);
    *s = tail;
    Some(head)
}

fn number(s: &mut &str, min: usize, max: usize) -> Option<u32> {
    digits(s, min, max)?.parse().ok()
}

fn eat(s: &mut &str, c: char) -> bool {
    match s.strip_prefix(c) {
        Some(rest) => {
            *s = rest;
            true
        }
        None => false,
    }
}

/// `+05:00`, `-0330`, `+05`, `Z`, `UTC`, `GMT`.
fn parse_offset(s: &str) -> Option<i32> {
    if ["z", "utc", "ut", "gmt"]
        .iter()
        .any(|n| s.eq_ignore_ascii_case(n))
    {
        return Some(0);
    }
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let mut rest = &s[1..];
    let body = digits(&mut rest, 1, 4)?;
    let (hours, minutes) = if body.len() > 2 {
        let (h, m) = body.split_at(body.len() - 2);
        if !rest.is_empty() {
            return None;
        }
        (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?)
    } else {
        let minutes = if eat(&mut rest, ':') {
            number(&mut rest, 2, 2)? as i32
        } else {
            0
        };
        (body.parse::<i32>().ok()?, minutes)
    };
    if !rest.is_empty() || hours > 23 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60))
}

/// `HH:MM[:SS[.fraction]]` at the start of `s`.
fn parse_clock(s: &mut &str) -> Option<Time> {
    let hour = number(s, 1, 2)? as u8;
    if !eat(s, ':') {
        return None;
    }
    let minute = number(s, 2, 2)? as u8;
    let mut second = 0;
    let mut nanos = 0;
    if eat(s, ':') {
        second = number(s, 2, 2)? as u8;
        if eat(s, '.') || eat(s, ',') {
            let frac = digits(s, 1, 20)?;
            let mut scale = 100_000_000;
            for d in frac.bytes().take(9) {
                nanos += u32::from(d - b'0') * scale;
                scale /= 10;
            }
        }
    }
    Time::new(hour, minute, second)?.with_nanosecond(nanos)
}

/// Turns a 12 hour clock time into a 24 hour one.
fn apply_meridiem(time: Time, word: &str) -> Option<Time> {
    let pm = if word.eq_ignore_ascii_case("pm") {
        true
    } else if word.eq_ignore_ascii_case("am") {
        false
    } else {
        return None;
    };
    if !(1..=12).contains(&time.hour) {
        return None;
    }
    let hour = time.hour % 12 + if pm { 12 } else { 0 };
    Some(Time { hour, ..time })
}

/// Reads a time of day: `14:05`, `14:05:09`, `2:05 pm`.
pub fn parse_time(text: &str) -> Option<Time> {
    let mut s = text.trim();
    let time = parse_clock(&mut s)?;
    let s = s.trim_start();
    if s.is_empty() {
        Some(time)
    } else {
        apply_meridiem(time, s)
    }
}

fn parse_numeric(text: &str) -> Option<Parsed> {
    let mut s = text;
    let negative = eat(&mut s, '-');
    let mut year = number(&mut s, 4, 4)? as i32;
    if negative {
        year = -year;
    }
    let sep = if eat(&mut s, '-') {
        '-'
    } else if eat(&mut s, '/') {
        '/'
    } else {
        return None;
    };
    let month = number(&mut s, 1, 2)? as u8;
    if !eat(&mut s, sep) {
        return None;
    }
    let day = number(&mut s, 1, 2)? as u8;
    let date = Date::new(year, month, day)?;
    let mut parsed = Parsed {
        datetime: DateTime {
            date,
            time: Time::MIDNIGHT,
        },
        offset: None,
        has_time: false,
    };
    if s.is_empty() {
        return Some(parsed);
    }
    if !(eat(&mut s, 'T') || eat(&mut s, 't') || eat(&mut s, ' ')) {
        return None;
    }
    s = s.trim_start();
    let mut time = parse_clock(&mut s)?;
    let mut rest = s.trim_start();
    if let Some(word) = rest.get(..2)
        && let Some(t) = apply_meridiem(time, word)
    {
        time = t;
        rest = rest[2..].trim_start();
    }
    if !rest.is_empty() {
        parsed.offset = Some(parse_offset(rest)?);
    }
    parsed.datetime.time = time;
    parsed.has_time = true;
    Some(parsed)
}

fn month_from_word(word: &str) -> Option<u8> {
    if word.len() < 3 {
        return None;
    }
    MONTH_NAMES
        .iter()
        .position(|name| {
            word.eq_ignore_ascii_case(name)
                || word.eq_ignore_ascii_case(&name[..3])
                || (word.eq_ignore_ascii_case("sept") && *name == "September")
        })
        .map(|i| i as u8 + 1)
}

fn is_weekday_word(word: &str) -> bool {
    Weekday::ALL
        .iter()
        .any(|d| word.eq_ignore_ascii_case(d.name()) || word.eq_ignore_ascii_case(d.short_name()))
}

/// Two digit years from old HTTP dates.
fn full_year(digits: &str) -> Option<i32> {
    let n: i32 = digits.parse().ok()?;
    match digits.len() {
        2 if n < 70 => Some(2000 + n),
        2 => Some(1900 + n),
        4 => Some(n),
        _ => None,
    }
}

/// Every form that spells the month as a word.
fn parse_words(text: &str) -> Option<Parsed> {
    let mut day = None;
    let mut month = None;
    let mut year = None;
    let mut time: Option<Time> = None;
    let mut offset = None;
    let mut words = text
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|w| !w.is_empty())
        .peekable();
    if words.peek().is_some_and(|w| is_weekday_word(w)) {
        words.next();
    }
    for word in words {
        if month.is_none() && month_from_word(word).is_some() {
            month = month_from_word(word);
        } else if word.contains('-')
            && word.len() > 6
            && word.starts_with(|c: char| c.is_ascii_digit())
        {
            // RFC 850 writes 06-Nov-94.
            let mut parts = word.split('-');
            let (d, m, y) = (parts.next()?, parts.next()?, parts.next()?);
            if parts.next().is_some() || day.is_some() || month.is_some() || year.is_some() {
                return None;
            }
            day = Some(d.parse::<u8>().ok()?);
            month = Some(month_from_word(m)?);
            year = Some(full_year(y)?);
        } else if word.contains(':') && !word.starts_with(['+', '-']) {
            if time.is_some() {
                return None;
            }
            let mut s = word;
            let t = parse_clock(&mut s)?;
            time = Some(if s.is_empty() {
                t
            } else {
                apply_meridiem(t, s)?
            });
        } else if word.eq_ignore_ascii_case("am") || word.eq_ignore_ascii_case("pm") {
            time = Some(apply_meridiem(time?, word)?);
        } else if word.bytes().all(|b| b.is_ascii_digit()) {
            if day.is_none() && word.len() <= 2 {
                day = Some(word.parse::<u8>().ok()?);
            } else if year.is_none() && word.len() == 4 {
                year = Some(word.parse::<i32>().ok()?);
            } else {
                return None;
            }
        } else if offset.is_none() && time.is_some() {
            offset = Some(parse_offset(word)?);
        } else {
            return None;
        }
    }
    let date = Date::new(year?, month?, day?)?;
    Some(Parsed {
        datetime: DateTime {
            date,
            time: time.unwrap_or(Time::MIDNIGHT),
        },
        offset,
        has_time: time.is_some(),
    })
}

/// Seconds since 1970 of an HTTP date, in any of the three forms HTTP allows.
/// A date without a zone is taken as UTC, which is what HTTP means by it.
pub fn parse_http_date(text: &str) -> Option<i64> {
    let parsed = parse(text).ok()?;
    parsed.has_time.then(|| parsed.to_unix_secs(0))
}

/// The preferred HTTP form, `Sun, 06 Nov 1994 08:49:37 GMT`.
pub fn http_date(secs: i64) -> Option<String> {
    Some(DateTime::from_unix_secs(secs)?.format("%a, %d %b %Y %H:%M:%S GMT"))
}

/// Describes when `then` was, seen from `now`, both in nanoseconds since 1970:
/// "just now", "3 minutes ago", "in 2 days".
pub fn relative(then: i64, now: i64) -> String {
    let diff = (i128::from(now) - i128::from(then)) / i128::from(NANOS_PER_SECOND);
    // The difference of two i64 nanosecond counts always fits in i64 seconds.
    let secs = diff.unsigned_abs() as u64;
    if secs < 10 {
        return String::from("just now");
    }
    let days = secs / 86_400;
    let (count, unit) = if secs < 60 {
        (secs, "second")
    } else if secs < 3600 {
        (secs / 60, "minute")
    } else if secs < 86_400 {
        (secs / 3600, "hour")
    } else if days < 7 {
        (days, "day")
    } else if days < 30 {
        (days / 7, "week")
    } else if days < 365 {
        ((days / 30).min(11), "month")
    } else {
        (days / 365, "year")
    };
    let s = if count == 1 { "" } else { "s" };
    if diff >= 0 {
        format!("{count} {unit}{s} ago")
    } else {
        format!("in {count} {unit}{s}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn date(y: i32, m: u8, d: u8) -> Date {
        Date::new(y, m, d).unwrap()
    }

    #[test]
    fn leap_years_and_century_boundaries() {
        for (y, leap) in [
            (1600, true),
            (1700, false),
            (1900, false),
            (1996, true),
            (2000, true),
            (2023, false),
            (2024, true),
            (2100, false),
            (2400, true),
            (0, true),
            (-4, true),
            (-100, false),
        ] {
            assert_eq!(is_leap_year(y), leap, "{y}");
            assert_eq!(Date::new(y, 2, 29).is_some(), leap, "{y}");
            assert_eq!(days_in_year(y), if leap { 366 } else { 365 });
        }
        for y in [1699, 1899, 1999, 2099, 2399] {
            let new_year = date(y, 12, 31).add_days(1).unwrap();
            assert_eq!(new_year, date(y + 1, 1, 1));
        }
        assert_eq!(date(1900, 2, 28).add_days(1), Some(date(1900, 3, 1)));
        assert_eq!(date(2000, 2, 28).add_days(1), Some(date(2000, 2, 29)));
        assert_eq!(date(2100, 3, 1).add_days(-1), Some(date(2100, 2, 28)));
    }

    #[test]
    fn every_day_in_the_range_is_consistent() {
        // Walking day by day catches any error in either direction of the conversion.
        let first = date(MIN_YEAR, 1, 1).to_days();
        let last = date(MAX_YEAR, 12, 31).to_days();
        let mut expected = date(MIN_YEAR, 1, 1);
        let mut weekday = expected.weekday() as i64;
        for days in first..=last {
            let d = Date::from_days(days).unwrap();
            assert_eq!(d, expected);
            assert_eq!(d.to_days(), days);
            assert_eq!(d.weekday() as i64, weekday);
            weekday = (weekday + 1) % 7;
            let (mut y, mut m, mut day) = (d.year, d.month, d.day + 1);
            if day > days_in_month(y, m) {
                day = 1;
                m += 1;
                if m > 12 {
                    m = 1;
                    y += 1;
                }
            }
            match Date::new(y, m, day) {
                Some(next) => expected = next,
                None => assert_eq!(days, last),
            }
        }
        assert_eq!(Date::from_days(first - 1), None);
        assert_eq!(Date::from_days(last + 1), None);
        assert_eq!(Date::from_days(i64::MAX), None);
        assert_eq!(Date::from_days(i64::MIN), None);
    }

    #[test]
    fn known_weekdays_and_ordinals() {
        assert_eq!(date(1970, 1, 1).weekday(), Weekday::Thursday);
        assert_eq!(date(2000, 1, 1).weekday(), Weekday::Saturday);
        assert_eq!(date(2026, 12, 28).weekday(), Weekday::Monday);
        assert_eq!(date(2026, 12, 31).day_of_year(), 365);
        assert_eq!(date(2024, 12, 31).day_of_year(), 366);
        assert_eq!(date(2024, 3, 1).day_of_year(), 61);
        assert_eq!(Date::from_day_of_year(2024, 61), Some(date(2024, 3, 1)));
        assert_eq!(Date::from_day_of_year(2023, 366), None);
        assert_eq!(Date::from_day_of_year(2023, 0), None);
    }

    #[test]
    fn iso_weeks_around_new_year() {
        for (d, y, w) in [
            (date(2005, 1, 1), 2004, 53),
            (date(2005, 1, 2), 2004, 53),
            (date(2005, 12, 31), 2005, 52),
            (date(2007, 1, 1), 2007, 1),
            (date(2007, 12, 31), 2008, 1),
            (date(2008, 12, 29), 2009, 1),
            (date(2009, 12, 31), 2009, 53),
            (date(2010, 1, 3), 2009, 53),
            (date(2026, 12, 31), 2026, 53),
            (date(2027, 1, 3), 2026, 53),
        ] {
            assert_eq!(d.iso_week(), IsoWeek { year: y, week: w }, "{d}");
        }
    }

    #[test]
    fn adding_months_clamps_to_the_month_end() {
        assert_eq!(date(2026, 1, 31).add_months(1), Some(date(2026, 2, 28)));
        assert_eq!(date(2024, 1, 31).add_months(1), Some(date(2024, 2, 29)));
        assert_eq!(date(2026, 3, 31).add_months(-1), Some(date(2026, 2, 28)));
        assert_eq!(date(2026, 11, 30).add_months(3), Some(date(2027, 2, 28)));
        assert_eq!(date(2026, 1, 15).add_months(-1), Some(date(2025, 12, 15)));
        assert_eq!(date(2026, 1, 15).add_months(-25), Some(date(2023, 12, 15)));
        assert_eq!(date(2024, 2, 29).add_years(1), Some(date(2025, 2, 28)));
        assert_eq!(date(2024, 2, 29).add_years(4), Some(date(2028, 2, 29)));
        assert_eq!(date(2024, 2, 29).add_months(i64::MAX), None);
        assert_eq!(date(2024, 2, 29).add_years(i64::MAX), None);
        assert_eq!(date(9999, 12, 1).add_months(1), None);
    }

    #[test]
    fn nth_weekday_of_a_month() {
        let n = |y, m, n, d| Date::nth_weekday(y, m, n, d).unwrap();
        assert_eq!(n(2026, 3, 2, Weekday::Sunday), date(2026, 3, 8));
        assert_eq!(n(2026, 3, 5, Weekday::Sunday), date(2026, 3, 29));
        assert_eq!(n(2026, 2, 5, Weekday::Saturday), date(2026, 2, 28));
        assert_eq!(n(2026, 2, 1, Weekday::Sunday), date(2026, 2, 1));
        assert_eq!(Date::nth_weekday(2026, 2, 6, Weekday::Sunday), None);
    }

    #[test]
    fn unix_conversions() {
        assert_eq!(DateTime::from_unix_secs(0), Some(DateTime::EPOCH));
        assert_eq!(
            DateTime::from_unix_secs(-1).unwrap().to_string(),
            "1969-12-31 23:59:59"
        );
        assert_eq!(
            DateTime::from_unix_secs(951_782_400).unwrap().to_string(),
            "2000-02-29 00:00:00"
        );
        assert_eq!(
            DateTime::from_unix_secs(4_107_542_400).unwrap().to_string(),
            "2100-03-01 00:00:00"
        );
        let n = DateTime::from_unix_nanos(-1);
        assert_eq!(n.format("%F %T.%N"), "1969-12-31 23:59:59.999999999");
        assert_eq!(n.to_unix_nanos(), Some(-1));
        for n in [i64::MIN, i64::MAX, 0, 1_798_000_000_123_456_789] {
            assert_eq!(DateTime::from_unix_nanos(n).to_unix_nanos(), Some(n));
        }
        assert_eq!(
            DateTime::new(2300, 1, 1, 0, 0, 0).unwrap().to_unix_nanos(),
            None
        );
        assert_eq!(DateTime::from_unix_secs(i64::MAX), None);
        assert_eq!(DateTime::EPOCH.add_seconds(i64::MAX), None);
    }

    #[test]
    fn formatting() {
        let t = DateTime::new(2026, 3, 5, 9, 7, 2).unwrap();
        assert_eq!(t.format("%Y-%m-%d %H:%M:%S"), "2026-03-05 09:07:02");
        assert_eq!(t.format("%a %A %b %B %h"), "Thu Thursday Mar March Mar");
        assert_eq!(t.format("%e|%-d|%_m|%-H|%k|%l"), " 5|5| 3|9| 9| 9");
        assert_eq!(t.format("%I %p %P"), "09 AM am");
        assert_eq!(
            t.format("%^a %10A|%-10A|%010Y"),
            "THU   Thursday|Thursday|0000002026"
        );
        assert_eq!(
            t.format("%j %u %w %U %W %V %G %g %C %y"),
            "064 4 4 09 09 10 2026 26 20 26"
        );
        assert_eq!(t.format("%z %:z %Z"), "+0000 +00:00 UTC");
        assert_eq!(t.format("%c"), "Thu Mar  5 09:07:02 2026");
        assert_eq!(t.format("%D %R %r"), "03/05/26 09:07 09:07:02 AM");
        assert_eq!(t.format("100%% %q %-q % é%é%"), "100% %q %-q % é%é%");
        assert_eq!(t.format("%999999999999d").len(), 64);
        let fraction = DateTime::from_unix_nanos(1_023_456_789);
        assert_eq!(
            fraction.format("%3N %6N %9N %12N %N"),
            "023 023456 023456789 023456789000 023456789"
        );
        let noon = DateTime::new(2026, 3, 5, 12, 0, 0).unwrap();
        assert_eq!(noon.format("%I %p"), "12 PM");
        let midnight = DateTime::new(2026, 3, 5, 0, 0, 0).unwrap();
        assert_eq!(midnight.format("%I %p"), "12 AM");
        let mut s = String::new();
        format_into(&mut s, t, -(3 * 3600 + 1800), "NST", "%z %:z %Z %s").unwrap();
        assert_eq!(s, format!("-0330 -03:30 NST {}", t.to_unix_secs() + 12_600));
    }

    #[test]
    fn parsing_numeric_forms() {
        let p = parse("2026-12-28").unwrap();
        assert_eq!(p.datetime.to_string(), "2026-12-28 00:00:00");
        assert!(!p.has_time);
        assert_eq!(p.offset, None);
        for s in [
            "2026-12-28 14:05:00",
            "2026-12-28 14:05",
            "2026/12/28 14:05",
            "  2026-12-28T14:05:00  ",
            "2026-12-28 2:05 pm",
        ] {
            let p = parse(s).unwrap();
            assert_eq!(p.datetime.to_string(), "2026-12-28 14:05:00", "{s}");
            assert_eq!(p.offset, None);
        }
        let p = parse("2026-12-28T14:05:09.25Z").unwrap();
        assert_eq!(p.datetime.time.nanosecond(), 250_000_000);
        assert_eq!(p.offset, Some(0));
        assert_eq!(
            parse("2026-12-28 14:05+05:45").unwrap().offset,
            Some(20_700)
        );
        assert_eq!(
            parse("2026-12-28 14:05 -0330").unwrap().offset,
            Some(-12_600)
        );
        assert_eq!(parse("2026-12-28 14:05 +05").unwrap().offset, Some(18_000));
        assert_eq!(parse("2026-12-28 14:05 UTC").unwrap().offset, Some(0));
    }

    #[test]
    fn parsing_http_and_mail_forms() {
        for s in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
            "6 November 1994 08:49:37",
            "Nov 6, 1994 8:49:37 am",
            "Sun, 06 Nov 1994 13:49:37 +0500",
        ] {
            assert_eq!(parse_http_date(s), Some(784_111_777), "{s}");
        }
        assert_eq!(
            http_date(784_111_777).unwrap(),
            "Sun, 06 Nov 1994 08:49:37 GMT"
        );
        assert_eq!(
            parse("28 December 2026").unwrap().datetime.date,
            date(2026, 12, 28)
        );
        assert_eq!(parse_http_date("28 December 2026"), None);
    }

    #[test]
    fn parsing_rejects_nonsense() {
        for s in [
            "",
            "tomorrow",
            "2026",
            "2026-13-01",
            "2026-02-29",
            "2026-12-28 24:00",
            "2026-12-28 10:60",
            "2026-12-28 10",
            "2026-12-28x",
            "2026-12-28 10:00 +25:00",
            "2026-12-28 10:00 +05:00 extra",
            "2026-12/28",
            "26-12-28",
            "Sun, 31 Feb 2026 00:00:00 GMT",
            "Nov 1994",
            "6 Nov Nov 1994",
            "Sun, 06 Nov 1994 08:49:37 PST8",
            "13:00 pm 6 Nov 1994",
            "-",
            "+",
            "::::",
            "06-Nov 1994",
            "١٩٩٤-01-01",
        ] {
            assert_eq!(parse(s), Err(ParseError), "{s}");
        }
        assert_eq!(parse(&"1".repeat(10_000)), Err(ParseError));
    }

    #[test]
    fn time_of_day() {
        assert_eq!(parse_time("14:05"), Time::new(14, 5, 0));
        assert_eq!(parse_time("12:00 am"), Time::new(0, 0, 0));
        assert_eq!(parse_time("12:30pm"), Time::new(12, 30, 0));
        assert_eq!(parse_time("24:00"), None);
        assert_eq!(parse_time("14:05 pm"), None);
        assert_eq!(parse_time("noon"), None);
    }

    #[test]
    fn relative_text() {
        let s = NANOS_PER_SECOND;
        let now = 1_798_000_000 * s;
        for (ago, text) in [
            (0, "just now"),
            (9, "just now"),
            (10, "10 seconds ago"),
            (60, "1 minute ago"),
            (180, "3 minutes ago"),
            (3599, "59 minutes ago"),
            (3600, "1 hour ago"),
            (86_399, "23 hours ago"),
            (86_400, "1 day ago"),
            (7 * 86_400, "1 week ago"),
            (29 * 86_400, "4 weeks ago"),
            (30 * 86_400, "1 month ago"),
            (364 * 86_400, "11 months ago"),
            (365 * 86_400, "1 year ago"),
            (800 * 86_400, "2 years ago"),
        ] {
            assert_eq!(relative(now - ago * s, now), text);
        }
        assert_eq!(relative(now + 300 * s, now), "in 5 minutes");
        assert_eq!(relative(i64::MIN, i64::MAX), "584 years ago");
    }
}
