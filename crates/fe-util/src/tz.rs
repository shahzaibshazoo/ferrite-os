//! Time zones by their IANA names.
//!
//! The built in table holds the rule that each zone follows today, in the form
//! of a POSIX `TZ` string such as `CET-1CEST,M3.5.0,M10.5.0/3`. The same rule
//! is applied to every year, so times long ago may be off where a country has
//! changed its rules since. Changes made during 2026 are listed separately, so
//! that 2026 onwards is exact as far as the database release knows.

use alloc::string::String;
use core::fmt;

use crate::datetime::{self, Date, DateTime, NANOS_PER_SECOND, SECONDS_PER_DAY, Weekday};
use crate::tz_table::ZONES;

/// The short name of an offset, such as `PKT`, `CEST` or `+0545`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Abbreviation {
    bytes: [u8; 8],
    len: u8,
}

impl Abbreviation {
    const UTC: Abbreviation = Abbreviation {
        bytes: *b"UTC\0\0\0\0\0",
        len: 3,
    };

    fn new(s: &str) -> Option<Abbreviation> {
        let mut bytes = [0; 8];
        bytes.get_mut(..s.len())?.copy_from_slice(s.as_bytes());
        Some(Abbreviation {
            bytes,
            len: s.len() as u8,
        })
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        // Only ASCII is ever stored.
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }
}

impl fmt::Display for Abbreviation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Abbreviation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// The day of the year on which a change happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleDay {
    /// The `week`th `weekday` of `month`, where week 5 means the last one.
    MonthWeekDay {
        /// 1 to 12.
        month: u8,
        /// 1 to 5.
        week: u8,
        /// The weekday.
        weekday: Weekday,
    },
    /// Day 1 to 365, never counting 29 February.
    Julian(u16),
    /// Day 0 to 365, counting 29 February.
    ZeroBased(u16),
}

/// When daylight saving time starts or ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The day.
    pub day: RuleDay,
    /// Seconds after local midnight of that day, by the clock in force before
    /// the change. May be negative or longer than a day.
    pub time: i32,
}

impl Rule {
    /// Seconds since 1970 of midnight plus `time`, not yet corrected for the offset.
    fn local_seconds(&self, year: i32) -> Option<i64> {
        let date = match self.day {
            RuleDay::MonthWeekDay {
                month,
                week,
                weekday,
            } => Date::nth_weekday(year, month, week, weekday)?,
            RuleDay::Julian(n) => {
                let skip = u16::from(datetime::is_leap_year(year) && n >= 60);
                Date::from_day_of_year(year, n.checked_add(skip)?)?
            }
            RuleDay::ZeroBased(n) => Date::new(year, 1, 1)?.add_days(n.into())?,
        };
        Some(date.to_days() * SECONDS_PER_DAY + i64::from(self.time))
    }
}

/// Daylight saving time of a zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dst {
    /// Name while it is in force.
    pub abbreviation: Abbreviation,
    /// Seconds east of UTC while it is in force.
    pub offset: i32,
    /// When it starts.
    pub start: Rule,
    /// When it ends.
    pub end: Rule,
}

/// The rule a zone follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// Name of standard time.
    pub abbreviation: Abbreviation,
    /// Standard time in seconds east of UTC.
    pub offset: i32,
    /// Daylight saving time, when the zone has it.
    pub dst: Option<Dst>,
}

impl Rules {
    const UTC: Rules = Rules {
        abbreviation: Abbreviation::UTC,
        offset: 0,
        dst: None,
    };

    fn standard(&self) -> Offset {
        Offset {
            seconds: self.offset,
            is_dst: false,
            abbreviation: self.abbreviation,
        }
    }

    fn offset_at(&self, utc: i64) -> Offset {
        let Some(dst) = self.dst else {
            return self.standard();
        };
        let local = utc.saturating_add(self.offset.into());
        let Some(now) = DateTime::from_unix_secs(local) else {
            return self.standard();
        };
        // The last change at or before `utc` decides. Its year may be a
        // neighbour because of the offset and of times beyond 24 hours. Where
        // a start and an end fall together, daylight saving goes on.
        let mut last: Option<(i64, bool)> = None;
        for year in now.date.year() - 1..=now.date.year() + 1 {
            let start = dst
                .start
                .local_seconds(year)
                .map(|t| (t - i64::from(self.offset), true));
            let end = dst
                .end
                .local_seconds(year)
                .map(|t| (t - i64::from(dst.offset), false));
            for change in [start, end].into_iter().flatten() {
                if change.0 <= utc && last.is_none_or(|l| change > l) {
                    last = Some(change);
                }
            }
        }
        match last {
            Some((_, true)) => Offset {
                seconds: dst.offset,
                is_dst: true,
                abbreviation: dst.abbreviation,
            },
            _ => self.standard(),
        }
    }
}

/// Cursor over a POSIX TZ string.
struct Posix<'a>(&'a str);

impl<'a> Posix<'a> {
    fn eat(&mut self, c: char) -> bool {
        match self.0.strip_prefix(c) {
            Some(rest) => {
                self.0 = rest;
                true
            }
            None => false,
        }
    }

    fn take_while(&mut self, pred: impl Fn(char) -> bool) -> &'a str {
        let end = self.0.find(|c| !pred(c)).unwrap_or(self.0.len());
        let (head, tail) = self.0.split_at(end);
        self.0 = tail;
        head
    }

    fn number(&mut self, max: u32) -> Option<u32> {
        let text = self.take_while(|c| c.is_ascii_digit());
        if text.len() > 3 {
            return None;
        }
        text.parse().ok().filter(|&n| n <= max)
    }

    fn abbreviation(&mut self) -> Option<Abbreviation> {
        let name = if self.eat('<') {
            let name = self.take_while(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-');
            if !self.eat('>') {
                return None;
            }
            name
        } else {
            self.take_while(|c| c.is_ascii_alphabetic())
        };
        if name.len() < 3 {
            return None;
        }
        Abbreviation::new(name)
    }

    /// `[+-]hh[:mm[:ss]]` in seconds.
    fn duration(&mut self, max_hours: u32) -> Option<i32> {
        let sign = if self.eat('-') {
            -1
        } else {
            self.eat('+');
            1
        };
        let mut seconds = self.number(max_hours)? * 3600;
        if self.eat(':') {
            seconds += self.number(59)? * 60;
            if self.eat(':') {
                seconds += self.number(59)?;
            }
        }
        Some(sign * seconds as i32)
    }

    fn rule(&mut self) -> Option<Rule> {
        let day = if self.eat('M') {
            let month = self.number(12)? as u8;
            if !self.eat('.') {
                return None;
            }
            let week = self.number(5)? as u8;
            if !self.eat('.') {
                return None;
            }
            let day = self.number(6)?;
            if month == 0 || week == 0 {
                return None;
            }
            RuleDay::MonthWeekDay {
                month,
                week,
                // POSIX counts from Sunday.
                weekday: Weekday::ALL[((day + 6) % 7) as usize],
            }
        } else if self.eat('J') {
            let n = self.number(365)? as u16;
            if n == 0 {
                return None;
            }
            RuleDay::Julian(n)
        } else {
            RuleDay::ZeroBased(self.number(365)? as u16)
        };
        let time = if self.eat('/') {
            self.duration(167)?
        } else {
            2 * 3600
        };
        Some(Rule { day, time })
    }
}

fn parse_posix(text: &str) -> Option<Rules> {
    let mut p = Posix(text);
    let abbreviation = p.abbreviation()?;
    // POSIX counts west of Greenwich as positive, this crate the other way.
    let offset = -p.duration(24)?;
    let mut rules = Rules {
        abbreviation,
        offset,
        dst: None,
    };
    if p.0.is_empty() {
        return Some(rules);
    }
    let abbreviation = p.abbreviation()?;
    let dst_offset = if p.0.is_empty() || p.0.starts_with(',') {
        offset + 3600
    } else {
        -p.duration(24)?
    };
    let (start, end) = if p.eat(',') {
        let start = p.rule()?;
        if !p.eat(',') {
            return None;
        }
        (start, p.rule()?)
    } else {
        // Without rules the ones of the United States apply, as everywhere else.
        (Posix("M3.2.0").rule()?, Posix("M11.1.0").rule()?)
    };
    if !p.0.is_empty() {
        return None;
    }
    rules.dst = Some(Dst {
        abbreviation,
        offset: dst_offset,
        start,
        end,
    });
    Some(rules)
}

/// Offset in force at one instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offset {
    /// Seconds east of UTC.
    pub seconds: i32,
    /// Whether this is daylight saving time.
    pub is_dst: bool,
    /// Its short name.
    pub abbreviation: Abbreviation,
}

/// What a local clock reading means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalResult {
    /// The clock showed this time once.
    Unique(i64),
    /// The clock was turned back and showed this time twice.
    Ambiguous {
        /// The first time.
        earlier: i64,
        /// The second time.
        later: i64,
    },
    /// The clock was turned forward and never showed this time.
    Gap {
        /// The reading taken with the offset after the change, which gives an
        /// instant before the change.
        before: i64,
        /// The reading taken with the offset before the change, which gives an
        /// instant after the change.
        after: i64,
    },
}

impl LocalResult {
    /// One instant, by the usual convention: the first of two, and after a gap
    /// the clock moved on by the length of the gap, so 02:30 becomes 03:30.
    pub fn resolve(self) -> i64 {
        match self {
            LocalResult::Unique(t) => t,
            LocalResult::Ambiguous { earlier, .. } => earlier,
            LocalResult::Gap { after, .. } => after,
        }
    }
}

/// An instant seen as local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zoned {
    /// Local civil date and time.
    pub datetime: DateTime,
    /// Seconds east of UTC.
    pub offset: i32,
    /// Whether this is daylight saving time.
    pub is_dst: bool,
    /// Short name of the offset.
    pub abbreviation: Abbreviation,
}

impl Zoned {
    /// The instant in seconds since 1970.
    pub fn unix_secs(&self) -> i64 {
        self.datetime.to_unix_secs() - i64::from(self.offset)
    }

    /// Formats with a `strftime` like pattern, see [`datetime::format_into`].
    pub fn format(&self, pattern: &str) -> String {
        let mut out = String::new();
        // Writing into a String cannot fail.
        let _ = datetime::format_into(
            &mut out,
            self.datetime,
            self.offset,
            self.abbreviation.as_str(),
            pattern,
        );
        out
    }
}

impl fmt::Display for Zoned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.datetime, self.abbreviation)
    }
}

/// Older rules of zones that changed them during 2026: each rule holds until
/// the given instant, then the next one, then the rule in the main table.
type History = &'static [(i64, &'static str)];

const MOROCCO: History = &[
    (1_771_120_800, "<+01>-1"),
    (1_774_144_800, "<+00>0"),
    (1_789_866_000, "<+01>-1"),
];

const HISTORY: &[(&str, History)] = &[
    ("Africa/Casablanca", MOROCCO),
    ("Africa/El_Aaiun", MOROCCO),
    (
        "America/Edmonton",
        &[(1_793_520_000, "MST7MDT,M3.2.0,M11.1.0")],
    ),
    (
        "America/Havana",
        &[(1_772_946_000, "CST5"), (1_825_563_600, "CDT4")],
    ),
    (
        "America/Inuvik",
        &[(1_793_520_000, "MST7MDT,M3.2.0,M11.1.0")],
    ),
    (
        "America/Vancouver",
        &[(1_793_523_600, "PST8PDT,M3.2.0,M11.1.0")],
    ),
    (
        "America/Winnipeg",
        &[(1_793_516_400, "CST6CDT,M3.2.0,M11.1.0")],
    ),
];

/// Older names that are still in wide use.
const ALIASES: &[(&str, &str)] = &[
    ("Africa/Asmera", "Africa/Asmara"),
    ("America/Buenos_Aires", "America/Argentina/Buenos_Aires"),
    ("America/Godthab", "America/Nuuk"),
    ("America/Yellowknife", "America/Edmonton"),
    ("Asia/Calcutta", "Asia/Kolkata"),
    ("Asia/Chongqing", "Asia/Shanghai"),
    ("Asia/Dacca", "Asia/Dhaka"),
    ("Asia/Katmandu", "Asia/Kathmandu"),
    ("Asia/Rangoon", "Asia/Yangon"),
    ("Asia/Saigon", "Asia/Ho_Chi_Minh"),
    ("Asia/Thimbu", "Asia/Thimphu"),
    ("Asia/Ulan_Bator", "Asia/Ulaanbaatar"),
    ("Atlantic/Faeroe", "Atlantic/Faroe"),
    ("Europe/Belfast", "Europe/London"),
    ("Europe/Kiev", "Europe/Kyiv"),
    ("US/Alaska", "America/Anchorage"),
    ("US/Arizona", "America/Phoenix"),
    ("US/Central", "America/Chicago"),
    ("US/Eastern", "America/New_York"),
    ("US/Hawaii", "Pacific/Honolulu"),
    ("US/Mountain", "America/Denver"),
    ("US/Pacific", "America/Los_Angeles"),
];

const UTC_NAMES: &[&str] = &[
    "UTC",
    "Etc/UTC",
    "GMT",
    "Etc/GMT",
    "Etc/UCT",
    "UCT",
    "Etc/Universal",
    "Universal",
    "Etc/Zulu",
    "Zulu",
    "Etc/GMT0",
    "GMT0",
    "Etc/Greenwich",
    "Greenwich",
];

/// A time zone.
#[derive(Clone, Copy, Debug)]
pub struct TimeZone {
    name: &'static str,
    rules: Rules,
    history: History,
}

impl Default for TimeZone {
    fn default() -> Self {
        TimeZone::utc()
    }
}

/// Every zone name in the table, in alphabetical order, without `UTC` and
/// without the older aliases.
pub fn names() -> impl Iterator<Item = &'static str> {
    ZONES.iter().map(|&(name, _)| name)
}

fn table_index(name: &str) -> Option<usize> {
    ZONES
        .binary_search_by_key(&name, |&(n, _)| n)
        .ok()
        .or_else(|| ZONES.iter().position(|(n, _)| n.eq_ignore_ascii_case(name)))
}

/// Zones east of Greenwich by their hours, with the POSIX sign in the name.
const EAST: [&str; 14] = [
    "Etc/GMT-1",
    "Etc/GMT-2",
    "Etc/GMT-3",
    "Etc/GMT-4",
    "Etc/GMT-5",
    "Etc/GMT-6",
    "Etc/GMT-7",
    "Etc/GMT-8",
    "Etc/GMT-9",
    "Etc/GMT-10",
    "Etc/GMT-11",
    "Etc/GMT-12",
    "Etc/GMT-13",
    "Etc/GMT-14",
];
/// Zones west of Greenwich.
const WEST: [&str; 12] = [
    "Etc/GMT+1",
    "Etc/GMT+2",
    "Etc/GMT+3",
    "Etc/GMT+4",
    "Etc/GMT+5",
    "Etc/GMT+6",
    "Etc/GMT+7",
    "Etc/GMT+8",
    "Etc/GMT+9",
    "Etc/GMT+10",
    "Etc/GMT+11",
    "Etc/GMT+12",
];

/// `Etc/GMT+5` is five hours behind UTC: these names use the POSIX sign.
fn fixed_zone(name: &str) -> Option<TimeZone> {
    let (head, rest) = name.split_at_checked("Etc/GMT".len())?;
    if !head.eq_ignore_ascii_case("Etc/GMT") {
        return None;
    }
    let (sign, digits) = match rest.split_at_checked(1)? {
        ("+", d) => (-1, d),
        ("-", d) => (1, d),
        _ => return None,
    };
    if digits.is_empty() || digits.len() > 2 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: usize = digits.parse().ok()?;
    let names: &[&str] = if sign > 0 { &EAST } else { &WEST };
    let (name, abbreviation) = if hours == 0 {
        ("Etc/GMT", Abbreviation::new("GMT")?)
    } else {
        let shown = [
            if sign > 0 { b'+' } else { b'-' },
            b'0' + (hours / 10) as u8,
            b'0' + (hours % 10) as u8,
        ];
        (
            *names.get(hours - 1)?,
            Abbreviation::new(core::str::from_utf8(&shown).ok()?)?,
        )
    };
    Some(TimeZone {
        name,
        rules: Rules {
            abbreviation,
            offset: sign * hours as i32 * 3600,
            dst: None,
        },
        history: &[],
    })
}

impl TimeZone {
    /// Coordinated Universal Time.
    pub const fn utc() -> TimeZone {
        TimeZone {
            name: "UTC",
            rules: Rules::UTC,
            history: &[],
        }
    }

    /// Looks a zone up by name, such as `Asia/Karachi`, `UTC` or `Etc/GMT+5`.
    /// Upper and lower case do not matter.
    pub fn find(name: &str) -> Option<TimeZone> {
        if UTC_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return Some(TimeZone::utc());
        }
        if let Some(zone) = fixed_zone(name) {
            return Some(zone);
        }
        let name = ALIASES
            .iter()
            .find(|(old, _)| old.eq_ignore_ascii_case(name))
            .map_or(name, |&(_, new)| new);
        let (name, posix) = ZONES[table_index(name)?];
        let history = HISTORY
            .iter()
            .find(|(n, _)| *n == name)
            .map_or(&[][..], |&(_, h)| h);
        Some(TimeZone {
            name,
            rules: parse_posix(posix)?,
            history,
        })
    }

    /// Makes a zone from a POSIX `TZ` string such as `PKT-5` or
    /// `EST5EDT,M3.2.0,M11.1.0`. Note that POSIX offsets grow to the west.
    pub fn from_posix(text: &str) -> Option<TimeZone> {
        Some(TimeZone {
            name: "",
            rules: parse_posix(text)?,
            history: &[],
        })
    }

    /// The name in the table, empty for a zone made from a rule.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The rule the zone follows from now on.
    pub fn rules(&self) -> &Rules {
        &self.rules
    }

    /// The offset in force at an instant given in seconds since 1970.
    pub fn offset_at(&self, utc: i64) -> Offset {
        for &(until, posix) in self.history {
            if utc < until {
                // The strings are constants that the tests read back.
                let rules = parse_posix(posix).unwrap_or(self.rules);
                return rules.offset_at(utc);
            }
        }
        self.rules.offset_at(utc)
    }

    /// Seconds east of UTC at an instant.
    pub fn utc_offset(&self, utc: i64) -> i32 {
        self.offset_at(utc).seconds
    }

    /// Local time at an instant in seconds since 1970. Instants outside the
    /// years a date can hold are shown as 1970-01-01.
    pub fn to_local(&self, utc: i64) -> Zoned {
        let offset = self.offset_at(utc);
        let datetime = utc
            .checked_add(offset.seconds.into())
            .and_then(DateTime::from_unix_secs)
            .unwrap_or(DateTime::EPOCH);
        Zoned {
            datetime,
            offset: offset.seconds,
            is_dst: offset.is_dst,
            abbreviation: offset.abbreviation,
        }
    }

    /// Like [`TimeZone::to_local`] for a clock value in nanoseconds.
    pub fn to_local_nanos(&self, utc_nanos: i64) -> Zoned {
        let mut zoned = self.to_local(utc_nanos.div_euclid(NANOS_PER_SECOND));
        let nanos = utc_nanos.rem_euclid(NANOS_PER_SECOND) as u32;
        if let Some(time) = zoned.datetime.time.with_nanosecond(nanos) {
            zoned.datetime.time = time;
        }
        zoned
    }

    /// Which instants a local clock reading stands for.
    pub fn local_to_utc(&self, local: DateTime) -> LocalResult {
        let local = local.to_unix_secs();
        // The offsets a day before and a day after cover any change in between.
        let before = i64::from(self.utc_offset(local - SECONDS_PER_DAY));
        let after = i64::from(self.utc_offset(local + SECONDS_PER_DAY));
        let first = local - before;
        let second = local - after;
        let first_ok = i64::from(self.utc_offset(first)) == before;
        let second_ok = i64::from(self.utc_offset(second)) == after;
        match (first_ok, second_ok) {
            (true, true) if first != second => LocalResult::Ambiguous {
                earlier: first.min(second),
                later: first.max(second),
            },
            (true, _) => LocalResult::Unique(first),
            (false, true) => LocalResult::Unique(second),
            (false, false) => LocalResult::Gap {
                before: second,
                after: first,
            },
        }
    }
}

/// Seconds east of UTC in a named zone, `None` for an unknown name.
pub fn utc_offset(zone: &str, utc: i64) -> Option<i32> {
    Some(TimeZone::find(zone)?.utc_offset(utc))
}

/// The instant of a local reading in a named zone, resolved as in
/// [`LocalResult::resolve`]. `None` for an unknown name.
pub fn local_to_utc(zone: &str, local: DateTime) -> Option<i64> {
    Some(TimeZone::find(zone)?.local_to_utc(local).resolve())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn zone(name: &str) -> TimeZone {
        TimeZone::find(name).unwrap()
    }

    fn at(y: i32, mo: u8, d: u8, h: u8, mi: u8) -> DateTime {
        DateTime::new(y, mo, d, h, mi, 0).unwrap()
    }

    fn utc(y: i32, mo: u8, d: u8, h: u8, mi: u8) -> i64 {
        at(y, mo, d, h, mi).to_unix_secs()
    }

    #[test]
    fn table_is_sorted_and_every_rule_parses() {
        assert!(ZONES.len() >= 90);
        for pair in ZONES.windows(2) {
            assert!(pair[0].0 < pair[1].0, "{} {}", pair[0].0, pair[1].0);
        }
        for &(name, posix) in ZONES {
            assert!(parse_posix(posix).is_some(), "{name} {posix}");
        }
        for &(name, history) in HISTORY {
            assert!(table_index(name).is_some(), "{name}");
            for &(_, posix) in history {
                assert!(parse_posix(posix).is_some(), "{name} {posix}");
            }
        }
        for &(old, new) in ALIASES {
            assert!(table_index(new).is_some(), "{new}");
            assert_eq!(zone(old).name(), new);
        }
    }

    #[test]
    fn lookup() {
        assert_eq!(zone("asia/karachi").name(), "Asia/Karachi");
        assert_eq!(zone("utc").name(), "UTC");
        assert_eq!(zone("Etc/GMT+5").utc_offset(0), -18_000);
        assert_eq!(zone("Etc/GMT-14").utc_offset(0), 50_400);
        assert_eq!(zone("Etc/GMT-5").offset_at(0).abbreviation.as_str(), "+05");
        // The name of a zone found by name can be saved and looked up again.
        assert_eq!(zone("etc/gmt+05").name(), "Etc/GMT+5");
        assert_eq!(zone("Etc/GMT-14").name(), "Etc/GMT-14");
        assert_eq!(zone("Etc/GMT+0").name(), "Etc/GMT");
        assert_eq!(zone("Etc/GMT").name(), "UTC");
        assert_eq!(zone("Etc/GMT0").utc_offset(0), 0);
        for hours in 1..=14 {
            let name = alloc::format!("Etc/GMT-{hours}");
            assert_eq!(zone(&name).name(), name);
        }
        for bad in [
            "",
            "Mars/Base",
            "Etc/GMT+13",
            "Etc/GMT+",
            "Etc/GMT++1",
            "Etc/GMTé",
        ] {
            assert!(TimeZone::find(bad).is_none(), "{bad}");
        }
        assert_eq!(utc_offset("Asia/Kolkata", 0), Some(19_800));
        assert_eq!(utc_offset("Asia/Kathmandu", 0), Some(20_700));
        assert_eq!(utc_offset("Nowhere", 0), None);
    }

    #[test]
    fn posix_strings() {
        for bad in [
            "",
            "PK-5",
            "PKT",
            "PKT-25",
            "PKT-5x",
            "PKT-5PKST,M3.1.0",
            "PKT-5PKST,M13.1.0,M10.1.0",
            "PKT-5PKST,M3.0.0,M10.1.0",
            "PKT-5PKST,M3.1.7,M10.1.0",
            "PKT-5PKST,J0,J300",
            "PKT-5PKST,366,100",
            "PKT-5PKST,M3.1.0,M10.1.0,",
            "<PKT-5",
            "LONGNAMEHERE5",
            "PKT-99999999999",
        ] {
            assert!(TimeZone::from_posix(bad).is_none(), "{bad}");
        }
        // Without rules the ones of the United States apply.
        let z = TimeZone::from_posix("EST5EDT").unwrap();
        assert_eq!(z.utc_offset(utc(2026, 7, 1, 0, 0)), -4 * 3600);
        // Day numbers, with and without the leap day.
        let z = TimeZone::from_posix("AAA0BBB,J60/0,J61/0").unwrap();
        assert!(z.offset_at(utc(2024, 3, 1, 12, 0)).is_dst);
        assert!(!z.offset_at(utc(2024, 2, 29, 12, 0)).is_dst);
        let z = TimeZone::from_posix("AAA0BBB,59/0,60/0").unwrap();
        assert!(z.offset_at(utc(2024, 2, 29, 12, 0)).is_dst);
        // Daylight saving all year round.
        let z = TimeZone::from_posix("EST5EDT,0/0,J365/25").unwrap();
        for t in [
            utc(2025, 12, 31, 12, 0),
            utc(2026, 1, 1, 5, 0),
            utc(2026, 6, 1, 0, 0),
        ] {
            assert_eq!(z.utc_offset(t), -4 * 3600);
        }
    }

    #[test]
    fn spring_forward_and_fall_back() {
        let z = zone("Europe/Berlin");
        let change = utc(2026, 3, 29, 1, 0);
        assert_eq!(z.utc_offset(change - 1), 3600);
        assert_eq!(z.utc_offset(change), 7200);
        let gap = z.local_to_utc(at(2026, 3, 29, 2, 30));
        assert_eq!(
            gap,
            LocalResult::Gap {
                before: utc(2026, 3, 29, 0, 30),
                after: utc(2026, 3, 29, 1, 30)
            }
        );
        assert_eq!(
            z.to_local(gap.resolve()).to_string(),
            "2026-03-29 03:30:00 CEST"
        );
        let twice = z.local_to_utc(at(2026, 10, 25, 2, 30));
        assert_eq!(
            twice,
            LocalResult::Ambiguous {
                earlier: utc(2026, 10, 25, 0, 30),
                later: utc(2026, 10, 25, 1, 30)
            }
        );
        assert_eq!(twice.resolve(), utc(2026, 10, 25, 0, 30));
        // The edges of both changes.
        for (local, expected) in [
            (at(2026, 3, 29, 1, 59), utc(2026, 3, 29, 0, 59)),
            (at(2026, 3, 29, 3, 0), utc(2026, 3, 29, 1, 0)),
            (at(2026, 10, 25, 1, 59), utc(2026, 10, 24, 23, 59)),
            (at(2026, 10, 25, 3, 0), utc(2026, 10, 25, 2, 0)),
        ] {
            assert_eq!(
                z.local_to_utc(local),
                LocalResult::Unique(expected),
                "{local}"
            );
        }
    }

    #[test]
    fn southern_hemisphere() {
        let z = zone("Australia/Sydney");
        assert!(z.offset_at(utc(2026, 1, 15, 0, 0)).is_dst);
        assert!(!z.offset_at(utc(2026, 7, 15, 0, 0)).is_dst);
        assert_eq!(z.utc_offset(utc(2026, 12, 31, 23, 0)), 11 * 3600);
        let z = zone("Pacific/Auckland");
        assert_eq!(z.utc_offset(utc(2027, 1, 1, 0, 0)), 13 * 3600);
    }

    #[test]
    fn formatting_in_a_zone() {
        let t = utc(2026, 12, 28, 9, 5);
        assert_eq!(
            zone("Asia/Karachi").to_local(t).format("%F %R %Z %z"),
            "2026-12-28 14:05 PKT +0500"
        );
        assert_eq!(zone("Asia/Karachi").to_local(t).unix_secs(), t);
        assert_eq!(zone("Asia/Karachi").to_local(t).format("%s"), t.to_string());
        let z = TimeZone::utc().to_local_nanos(-1);
        assert_eq!(z.format("%F %T.%N %Z"), "1969-12-31 23:59:59.999999999 UTC");
    }

    #[test]
    fn extreme_instants_do_not_panic() {
        for name in [
            "UTC",
            "Europe/London",
            "Australia/Sydney",
            "America/Vancouver",
        ] {
            let z = zone(name);
            for t in [i64::MIN, i64::MAX, -377_705_116_800, 253_402_300_799] {
                z.to_local(t);
                z.offset_at(t);
            }
            z.local_to_utc(at(-9999, 1, 1, 0, 0));
            z.local_to_utc(at(9999, 12, 31, 23, 59));
        }
    }
}
