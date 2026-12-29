//! Timezone resolution, world clock formatting, search, and day-difference math.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use fe_ulib::{env, fs};
use fe_util::config::Config;
use fe_util::tz::{TimeZone, Zoned};

/// Detects the system local timezone from `TZ`, `/etc/ferrite.conf`, or `/etc/timezone`,
/// defaulting to UTC.
pub fn detect_local_timezone() -> TimeZone {
    if let Ok(tz) = env::var("TZ") {
        let name = tz.trim().trim_start_matches(':');
        if let Some(found) = TimeZone::find(name) {
            return found;
        }
        if let Some(found) = TimeZone::from_posix(name) {
            return found;
        }
    }
    if let Ok(text) = fs::read_to_string("/etc/ferrite.conf")
        && let Some(tz_name) = Config::parse(&text).get("timezone")
        && let Some(found) = TimeZone::find(tz_name.trim())
    {
        return found;
    }
    if let Ok(text) = fs::read_to_string("/etc/timezone")
        && let Some(found) = TimeZone::find(text.trim())
    {
        return found;
    }
    TimeZone::utc()
}

/// Splits an IANA timezone name like `"America/New_York"` into `("New York", "America")`.
pub fn format_zone_city(zone_name: &str) -> (String, String) {
    if let Some(pos) = zone_name.rfind('/') {
        let region = zone_name[..pos].replace('_', " ");
        let city = zone_name[pos + 1..].replace('_', " ");
        (city, region)
    } else {
        (zone_name.replace('_', " "), String::from("Universal"))
    }
}

/// Formats a UTC offset in seconds as `UTC+09:00`, `UTC-05:00`, or `UTC+05:30`.
pub fn format_utc_offset(offset_secs: i32) -> String {
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs = offset_secs.unsigned_abs();
    let hours = abs / 3600;
    let mins = (abs % 3600) / 60;
    format!("UTC{sign}{hours:02}:{mins:02}")
}

/// Formats the relative hour/minute difference from local time, e.g. `+9h`, `-5h`, `+5h 30m`, or `Same time`.
pub fn format_offset_delta(delta_secs: i32) -> String {
    if delta_secs == 0 {
        return String::from("Same time");
    }
    let sign = if delta_secs < 0 { '-' } else { '+' };
    let abs = delta_secs.unsigned_abs();
    let hours = abs / 3600;
    let mins = (abs % 3600) / 60;
    if mins == 0 {
        format!("{sign}{hours}h")
    } else if hours == 0 {
        format!("{sign}{mins}m")
    } else {
        format!("{sign}{hours}h {mins}m")
    }
}

/// Computes the calendar day difference label relative to the local date.
pub fn format_day_difference(local_days: i64, remote_days: i64) -> String {
    match remote_days - local_days {
        0 => String::from("Today"),
        1 => String::from("Tomorrow"),
        -1 => String::from("Yesterday"),
        d if d > 1 => format!("+{d} days"),
        d => format!("{d} days"),
    }
}

/// Formats a `Zoned` time in 24h or 12h display form.
pub fn format_time_parts(zoned: &Zoned, use_24h: bool) -> (String, String, &'static str) {
    let h24 = zoned.datetime.time.hour();
    let m = zoned.datetime.time.minute();
    let s = zoned.datetime.time.second();
    if use_24h {
        (format!("{h24:02}:{m:02}"), format!("{s:02}"), "")
    } else {
        let (h12, period) = match h24 {
            0 => (12, "AM"),
            1..=11 => (h24, "AM"),
            12 => (12, "PM"),
            _ => (h24 - 12, "PM"),
        };
        (format!("{h12:02}:{m:02}"), format!("{s:02}"), period)
    }
}

/// Snapshot of one world clock entry at a given UTC instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldClockRow {
    pub zone_name: String,
    pub city: String,
    pub region: String,
    pub time_hm: String,
    pub seconds: String,
    pub period: &'static str,
    pub abbreviation: String,
    pub utc_offset: String,
    pub offset_delta: String,
    pub day_diff: String,
    pub day_delta: i64,
    pub is_dst: bool,
}

impl WorldClockRow {
    pub fn evaluate(
        zone_name: &str,
        utc_secs: i64,
        local_zoned: &Zoned,
        use_24h: bool,
    ) -> Option<WorldClockRow> {
        let tz = TimeZone::find(zone_name)?;
        let zoned = tz.to_local(utc_secs);
        let (city, region) = format_zone_city(tz.name());
        let (time_hm, seconds, period) = format_time_parts(&zoned, use_24h);
        let local_days = local_zoned.datetime.date.to_days();
        let remote_days = zoned.datetime.date.to_days();
        let day_delta = remote_days - local_days;
        let offset_delta = format_offset_delta(zoned.offset - local_zoned.offset);

        Some(WorldClockRow {
            zone_name: tz.name().to_string(),
            city,
            region,
            time_hm,
            seconds,
            period,
            abbreviation: zoned.abbreviation.as_str().to_string(),
            utc_offset: format_utc_offset(zoned.offset),
            offset_delta,
            day_diff: format_day_difference(local_days, remote_days),
            day_delta,
            is_dst: zoned.is_dst,
        })
    }
}

/// Searches built-in IANA timezones matching `query` (city, region, full name, or UTC offset),
/// returning up to `limit` matches sorted by relevance.
pub fn search_timezones(query: &str, utc_secs: i64, limit: usize) -> Vec<&'static str> {
    let q = query.trim().to_ascii_lowercase();
    let mut scored: Vec<(u8, &'static str)> = Vec::new();

    for name in fe_util::tz::names() {
        if q.is_empty() {
            scored.push((2, name));
            continue;
        }
        let lower_full = name.to_ascii_lowercase();
        let lower_spaced = lower_full.replace('_', " ");
        let city = name
            .rfind('/')
            .map(|i| &name[i + 1..])
            .unwrap_or(name)
            .to_ascii_lowercase()
            .replace('_', " ");

        let rank = if city == q || lower_full == q || lower_spaced == q {
            Some(0)
        } else if city.starts_with(&q) {
            Some(1)
        } else if lower_spaced.contains(&q) || lower_full.contains(&q) {
            Some(2)
        } else if let Some(tz) = TimeZone::find(name) {
            let off = format_utc_offset(tz.utc_offset(utc_secs)).to_ascii_lowercase();
            let abbr = tz
                .to_local(utc_secs)
                .abbreviation
                .as_str()
                .to_ascii_lowercase();
            if off.contains(&q) || abbr == q {
                Some(3)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(r) = rank {
            scored.push((r, name));
        }
    }

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored.into_iter().take(limit).map(|(_, n)| n).collect()
}
