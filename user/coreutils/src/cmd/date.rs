//! `date` and `cal`: display/set system date and print calendars.

use core::fmt::Write as _;

use fe_ulib::fs;
use fe_ulib::io::stdout;
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_util::args::Command;
use fe_util::datetime::{
    self, Date, DateTime, NANOS_PER_SECOND, SECONDS_PER_DAY, Time, Weekday, days_in_month,
    month_name,
};
use fe_util::tz::TimeZone;

use crate::util::{local, now_nanos, options, put, quote, time_zone, usage, warn};

/// Parse a date string into nanoseconds since the Unix epoch.
///
/// Accepts `@EPOCH[.FRAC]`, `now`, `today`, `yesterday`, `tomorrow`,
/// ISO/RFC/English date-time formats from `fe_util::datetime::parse`,
/// time-only strings (`14:30`, `2:05 pm`), compact `YYYYMMDD`, and relative
/// offsets such as `+2 days`, `-3 hours`, `2 weeks ago`, `next monday`, or
/// `2026-01-15 + 3 days`.
pub fn parse_date(text: &str, zone: &TimeZone, now: i64) -> Option<i64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Epoch timestamp `@SECONDS[.FRACTION]` (always UTC).
    if let Some(rest) = trimmed.strip_prefix('@') {
        return parse_epoch(rest);
    }

    // 2. Simple keywords.
    if trimmed.eq_ignore_ascii_case("now") || trimmed.eq_ignore_ascii_case("today") {
        return Some(now);
    }
    if trimmed.eq_ignore_ascii_case("yesterday") {
        return shift_days(now, zone, -1);
    }
    if trimmed.eq_ignore_ascii_case("tomorrow") {
        return shift_days(now, zone, 1);
    }

    // 3. Direct standard date/datetime string.
    if let Ok(parsed) = datetime::parse(trimmed) {
        return parsed_to_nanos(parsed, zone);
    }

    // 4. Compact 8-digit YYYYMMDD.
    if trimmed.len() == 8 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let y: i32 = trimmed[0..4].parse().ok()?;
        let m: u8 = trimmed[4..6].parse().ok()?;
        let d: u8 = trimmed[6..8].parse().ok()?;
        let dt = DateTime::new(y, m, d, 0, 0, 0)?;
        return zone
            .local_to_utc(dt)
            .resolve()
            .checked_mul(NANOS_PER_SECOND);
    }

    // 5. Time-only string on today's date in `zone`.
    if let Some(time) = datetime::parse_time(trimmed) {
        let today = zone.to_local_nanos(now).datetime.date;
        let dt = DateTime { date: today, time };
        let secs = zone.local_to_utc(dt).resolve();
        return secs
            .checked_mul(NANOS_PER_SECOND)?
            .checked_add(i64::from(time.nanosecond()));
    }

    // 6. Relative expressions (`2 days ago`, `+3 hours`, `next friday`, etc.)
    //    or `<base-date> <relative-adjustment>`.
    parse_relative(trimmed, zone, now)
}

fn parse_epoch(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, body) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let (sec_str, frac_str) = match body.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (body, None),
    };
    if sec_str.is_empty() || !sec_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs_abs: i64 = sec_str.parse().ok()?;
    let mut nanos: i64 = 0;
    if let Some(frac) = frac_str {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut scale = 100_000_000i64;
        for b in frac.bytes().take(9) {
            nanos += i64::from(b - b'0') * scale;
            scale /= 10;
        }
    }
    let total = if neg {
        (-secs_abs)
            .checked_mul(NANOS_PER_SECOND)?
            .checked_sub(nanos)?
    } else {
        secs_abs.checked_mul(NANOS_PER_SECOND)?.checked_add(nanos)?
    };
    Some(total)
}

fn parsed_to_nanos(parsed: datetime::Parsed, zone: &TimeZone) -> Option<i64> {
    let secs = match parsed.offset {
        Some(off) => parsed.datetime.to_unix_secs() - i64::from(off),
        None => zone.local_to_utc(parsed.datetime).resolve(),
    };
    secs.checked_mul(NANOS_PER_SECOND)?
        .checked_add(i64::from(parsed.datetime.time.nanosecond()))
}

fn shift_days(base_nanos: i64, zone: &TimeZone, days: i64) -> Option<i64> {
    let z = zone.to_local_nanos(base_nanos);
    let new_dt = z.datetime.add_days(days)?;
    let secs = zone.local_to_utc(new_dt).resolve();
    secs.checked_mul(NANOS_PER_SECOND)?
        .checked_add(i64::from(new_dt.time.nanosecond()))
}

fn parse_weekday_word(w: &str) -> Option<Weekday> {
    Weekday::ALL
        .iter()
        .copied()
        .find(|d| w.eq_ignore_ascii_case(d.name()) || w.eq_ignore_ascii_case(d.short_name()))
}

fn parse_relative(text: &str, zone: &TimeZone, now: i64) -> Option<i64> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    // Check if a leading 1..=3 tokens form a base date (e.g. `2026-01-15 + 3 days`).
    let mut base_nanos = now;
    let mut start = 0;
    for split in (1..tokens.len().min(4)).rev() {
        let candidate = tokens[..split].join(" ");
        if let Ok(parsed) = datetime::parse(&candidate) {
            base_nanos = parsed_to_nanos(parsed, zone)?;
            start = split;
            break;
        }
    }

    let rest = &tokens[start..];
    if rest.is_empty() {
        return Some(base_nanos);
    }

    // Handle `next/last/this <weekday>`.
    if rest.len() == 2
        && let Some(target_wd) = parse_weekday_word(rest[1])
    {
        let dir = if rest[0].eq_ignore_ascii_case("next") {
            1
        } else if rest[0].eq_ignore_ascii_case("last") {
            -1
        } else if rest[0].eq_ignore_ascii_case("this") {
            0
        } else {
            return None;
        };
        let z = zone.to_local_nanos(base_nanos);
        let cur = z.datetime.date.weekday().number_from_monday() as i64;
        let tgt = target_wd.number_from_monday() as i64;
        let delta = match dir {
            1 => {
                let d = (tgt - cur).rem_euclid(7);
                if d == 0 { 7 } else { d }
            }
            -1 => {
                let d = (cur - tgt).rem_euclid(7);
                -if d == 0 { 7 } else { d }
            }
            _ => (tgt - cur).rem_euclid(7),
        };
        let target_date = z.datetime.date.add_days(delta)?;
        let dt = DateTime {
            date: target_date,
            time: Time::MIDNIGHT,
        };
        return zone
            .local_to_utc(dt)
            .resolve()
            .checked_mul(NANOS_PER_SECOND);
    }

    // Parse sequence of `[+|-] [N] UNIT [ago]` adjustments.
    let mut i = 0;
    let mut cur_nanos = base_nanos;
    let mut matched_any = false;
    while i < rest.len() {
        let mut sign = 1i64;
        let mut num: Option<i64> = None;

        if rest[i] == "+" {
            i += 1;
        } else if rest[i] == "-" {
            sign = -1;
            i += 1;
        } else if rest[i].eq_ignore_ascii_case("next") {
            num = Some(1);
            i += 1;
        } else if rest[i].eq_ignore_ascii_case("last") {
            num = Some(-1);
            i += 1;
        } else if rest[i].eq_ignore_ascii_case("yesterday") {
            cur_nanos = shift_days(cur_nanos, zone, -1)?;
            matched_any = true;
            i += 1;
            continue;
        } else if rest[i].eq_ignore_ascii_case("tomorrow") {
            cur_nanos = shift_days(cur_nanos, zone, 1)?;
            matched_any = true;
            i += 1;
            continue;
        }

        if i >= rest.len() {
            return None;
        }
        if num.is_none() {
            if let Ok(v) = rest[i].parse::<i64>() {
                num = Some(v);
                i += 1;
            } else {
                num = Some(1);
            }
        }
        if i >= rest.len() {
            return None;
        }
        let unit = rest[i];
        i += 1;
        let mut amount = sign.checked_mul(num?)?;
        if rest.get(i).is_some_and(|w| w.eq_ignore_ascii_case("ago")) {
            amount = amount.checked_neg()?;
            i += 1;
        }

        cur_nanos = apply_unit(cur_nanos, zone, amount, unit)?;
        matched_any = true;
    }

    matched_any.then_some(cur_nanos)
}

fn apply_unit(base_nanos: i64, zone: &TimeZone, amount: i64, unit: &str) -> Option<i64> {
    let lower = unit.to_ascii_lowercase();
    let u = lower.strip_suffix('s').unwrap_or(&lower);
    let z = zone.to_local_nanos(base_nanos);
    if u.eq_ignore_ascii_case("year") {
        let new_dt = DateTime {
            date: z.datetime.date.add_years(amount)?,
            time: z.datetime.time,
        };
        let secs = zone.local_to_utc(new_dt).resolve();
        return secs
            .checked_mul(NANOS_PER_SECOND)?
            .checked_add(i64::from(new_dt.time.nanosecond()));
    }
    if u.eq_ignore_ascii_case("month") {
        let new_dt = z.datetime.add_months(amount)?;
        let secs = zone.local_to_utc(new_dt).resolve();
        return secs
            .checked_mul(NANOS_PER_SECOND)?
            .checked_add(i64::from(new_dt.time.nanosecond()));
    }
    if u.eq_ignore_ascii_case("fortnight") {
        return shift_days(base_nanos, zone, amount.checked_mul(14)?);
    }
    if u.eq_ignore_ascii_case("week") {
        return shift_days(base_nanos, zone, amount.checked_mul(7)?);
    }
    if u.eq_ignore_ascii_case("day") {
        return shift_days(base_nanos, zone, amount);
    }
    let delta_secs = if u.eq_ignore_ascii_case("hour") {
        amount.checked_mul(3600)?
    } else if u.eq_ignore_ascii_case("minute") || u.eq_ignore_ascii_case("min") {
        amount.checked_mul(60)?
    } else if u.eq_ignore_ascii_case("second") || u.eq_ignore_ascii_case("sec") {
        amount
    } else {
        return None;
    };
    base_nanos.checked_add(delta_secs.checked_mul(NANOS_PER_SECOND)?)
}

/// The `date` command.
pub fn date(args: &[String]) -> i32 {
    let command = Command::new("date")
        .about("Display the current time in the given FORMAT, or set the system date.")
        .option(
            'd',
            "date",
            "STRING",
            "Display time described by STRING, not 'now'",
        )
        .optional_value(
            'I',
            "iso-8601",
            "FMT",
            "Output date/time in ISO 8601 format (date, hours, minutes, seconds, ns)",
        )
        .option(
            'r',
            "reference",
            "FILE",
            "Display the last modification time of FILE",
        )
        .flag('R', "rfc-email", "Output date and time in RFC 5322 format")
        .option(
            None,
            "rfc-3339",
            "FMT",
            "Output date/time in RFC 3339 format (date, seconds, ns)",
        )
        .option('s', "set", "STRING", "Set time described by STRING")
        .flag('u', "utc", "Print or set Coordinated Universal Time (UTC)")
        .flag(None, "universal", "Same as --utc")
        .positional("FORMAT", "Optional +FORMAT string", 0, 1);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let zone = if matches.flag("utc") || matches.flag("universal") {
        TimeZone::utc()
    } else {
        time_zone()
    };
    let now = now_nanos();

    let mut mode_count = 0;
    if matches.value("date").is_some() {
        mode_count += 1;
    }
    if matches.value("reference").is_some() {
        mode_count += 1;
    }
    if matches.value("set").is_some() {
        mode_count += 1;
    }
    if mode_count > 1 {
        return usage(
            "date",
            "the options to specify dates for printing or setting are mutually exclusive",
        );
    }

    // Validate all output format flags and operands before mutating the system clock.
    let mut fmt_count = 0usize;
    if matches.flag("iso-8601") {
        fmt_count += 1;
    }
    if matches.flag("rfc-email") {
        fmt_count += 1;
    }
    if matches.value("rfc-3339").is_some() {
        fmt_count += 1;
    }
    let pos_fmt = if let Some(pos) = matches.positional(0) {
        if let Some(fmt) = pos.strip_prefix('+') {
            fmt_count += 1;
            Some(fmt)
        } else {
            return usage("date", format_args!("invalid operand {}", quote(pos)));
        }
    } else {
        None
    };
    if fmt_count > 1 {
        return usage("date", "multiple output formats specified");
    }

    let format_str = if let Some(fmt) = pos_fmt {
        fmt
    } else if matches.flag("rfc-email") {
        "%a, %d %b %Y %H:%M:%S %z"
    } else if let Some(spec) = matches.value("rfc-3339") {
        match spec {
            "date" => "%Y-%m-%d",
            "seconds" => "%Y-%m-%d %H:%M:%S%:z",
            "ns" => "%Y-%m-%d %H:%M:%S.%N%:z",
            other => {
                return usage(
                    "date",
                    format_args!("invalid argument {} for '--rfc-3339'", quote(other)),
                );
            }
        }
    } else if matches.flag("iso-8601") {
        match matches.value("iso-8601").unwrap_or("date") {
            "date" => "%Y-%m-%d",
            "hours" => "%Y-%m-%dT%H%:z",
            "minutes" => "%Y-%m-%dT%H:%M%:z",
            "seconds" => "%Y-%m-%dT%H:%M:%S%:z",
            "ns" => "%Y-%m-%dT%H:%M:%S,%N%:z",
            other => {
                return usage(
                    "date",
                    format_args!("invalid argument {} for '--iso-8601'", quote(other)),
                );
            }
        }
    } else {
        "%a %b %e %H:%M:%S %Z %Y"
    };

    let target_nanos = if let Some(spec) = matches.value("set") {
        let Some(t) = parse_date(spec, &zone, now) else {
            warn!("date", "invalid date {}", quote(spec));
            return 1;
        };
        if let Err(e) = SystemTime::set(SystemTime::from_unix_nanos(t)) {
            warn!("date", "cannot set date: {e}");
            return 1;
        }
        t
    } else if let Some(spec) = matches.value("date") {
        match parse_date(spec, &zone, now) {
            Some(t) => t,
            None => {
                warn!("date", "invalid date {}", quote(spec));
                return 1;
            }
        }
    } else if let Some(file) = matches.value("reference") {
        match fs::metadata(file) {
            Ok(m) => m.stat().mtime,
            Err(e) => {
                warn!("date", "{file}: {e}");
                return 1;
            }
        }
    } else {
        now
    };

    let zoned = local(&zone, target_nanos);
    let formatted = format_date_extended(&zoned, format_str);
    put(format!("{formatted}\n").as_bytes());
    0
}

/// Extends `Zoned::format` with `%q` (quarter 1..4) and `%::z` (`+HH:MM:SS`).
fn format_date_extended(zoned: &fe_util::tz::Zoned, pattern: &str) -> String {
    if !pattern.contains("%q") && !pattern.contains("%::z") {
        return zoned.format(pattern);
    }
    let quarter = (zoned.datetime.date.month() - 1) / 3 + 1;
    let sign = if zoned.offset < 0 { '-' } else { '+' };
    let abs = zoned.offset.unsigned_abs();
    let full_z = format!(
        "{sign}{:02}:{:02}:{:02}",
        abs / 3600,
        abs / 60 % 60,
        abs % 60
    );
    let mut expanded = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(at) = rest.find('%') {
        expanded.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("%%") {
            expanded.push_str("%%");
            rest = after;
        } else if let Some(after) = rest.strip_prefix("%q") {
            let _ = write!(expanded, "{quarter}");
            rest = after;
        } else if let Some(after) = rest.strip_prefix("%::z") {
            expanded.push_str(&full_z);
            rest = after;
        } else {
            expanded.push('%');
            rest = &rest[1..];
        }
    }
    expanded.push_str(rest);
    zoned.format(&expanded)
}

fn parse_month_arg(s: &str) -> Option<u8> {
    if let Ok(m) = s.parse::<u8>() {
        return (1..=12).contains(&m).then_some(m);
    }
    if s.len() < 3 {
        return None;
    }
    (1u8..=12).find(|&m| {
        let name = month_name(m);
        s.eq_ignore_ascii_case(name) || s.eq_ignore_ascii_case(&name[..3])
    })
}

fn parse_year_arg(s: &str) -> Option<i32> {
    let y: i32 = s.parse().ok()?;
    (1..=9999).contains(&y).then_some(y)
}

#[derive(Clone, Copy)]
struct CalOpts {
    monday_first: bool,
    julian: bool,
    weeks: bool,
    highlight: Option<Date>,
}

fn center(text: &str, width: usize) -> String {
    let len = text.len();
    if len >= width {
        return String::from(text);
    }
    let left = (width - len) / 2;
    let right = width - len - left;
    format!("{}{text}{}", " ".repeat(left), " ".repeat(right))
}

/// Render one month into 8 fixed-width lines (title, weekday header, 6 week rows).
fn render_month(year: i32, month: u8, include_year: bool, opts: CalOpts) -> Vec<String> {
    let day_w = if opts.julian { 3 } else { 2 };
    let week_prefix_w = if opts.weeks { 3 } else { 0 };
    let grid_w = 7 * day_w + 6;
    let total_w = week_prefix_w + grid_w;

    let title_text = if include_year {
        format!("{} {year}", month_name(month))
    } else {
        String::from(month_name(month))
    };

    let mut lines = Vec::with_capacity(8);
    lines.push(center(&title_text, total_w));

    let wd_names: [&str; 7] = if opts.monday_first {
        ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
    } else {
        ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]
    };
    let mut header = String::with_capacity(total_w);
    if opts.weeks {
        header.push_str("   ");
    }
    for (i, wd) in wd_names.iter().enumerate() {
        if i > 0 {
            header.push(' ');
        }
        if opts.julian {
            let _ = write!(header, "{wd:>3}");
        } else {
            header.push_str(wd);
        }
    }
    lines.push(header);

    let first = Date::new(year, month, 1).unwrap_or(Date::EPOCH);
    let offset = if opts.monday_first {
        usize::from(first.weekday().number_from_monday() - 1)
    } else {
        usize::from(first.weekday().number_from_sunday())
    };
    let dim = days_in_month(year, month);
    let mut day = 1u8;

    for week_row in 0..6 {
        let mut row = String::with_capacity(total_w + 16);
        let row_first_day = if week_row == 0 { 1 } else { day };
        if opts.weeks {
            if row_first_day <= dim {
                let d = Date::new(year, month, row_first_day).unwrap_or(Date::EPOCH);
                let _ = write!(row, "{:2} ", d.iso_week().week);
            } else {
                row.push_str("   ");
            }
        }
        for col in 0..7 {
            if col > 0 {
                row.push(' ');
            }
            if (week_row == 0 && col < offset) || day > dim {
                for _ in 0..day_w {
                    row.push(' ');
                }
            } else {
                let cur = Date::new(year, month, day).unwrap_or(Date::EPOCH);
                let num = if opts.julian {
                    cur.day_of_year()
                } else {
                    u16::from(day)
                };
                let cell = if opts.julian {
                    format!("{num:3}")
                } else {
                    format!("{num:2}")
                };
                if opts.highlight == Some(cur) {
                    row.push_str("\x1b[7m");
                    row.push_str(&cell);
                    row.push_str("\x1b[0m");
                } else {
                    row.push_str(&cell);
                }
                day += 1;
            }
        }
        lines.push(row);
    }
    lines
}

fn render_month_row(months: &[(i32, u8)], include_year: bool, opts: CalOpts, out: &mut String) {
    let blocks: Vec<Vec<String>> = months
        .iter()
        .map(|&(y, m)| render_month(y, m, include_year, opts))
        .collect();
    for line_idx in 0..8 {
        let mut line = String::new();
        for (bi, block) in blocks.iter().enumerate() {
            if bi > 0 {
                line.push_str("  ");
            }
            line.push_str(&block[line_idx]);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
}

/// The `cal` command.
pub fn cal(args: &[String]) -> i32 {
    let command = Command::new("cal")
        .about("Display a calendar.")
        .flag('1', "one", "Show only a single month (default)")
        .flag('3', "three", "Show previous, current, and next months")
        .flag('y', "year", "Show the whole year")
        .flag('m', "monday", "Show Monday as first day of week")
        .flag('s', "sunday", "Show Sunday as first day of week (default)")
        .flag('j', "julian", "Show Julian days (day of year)")
        .flag('w', "week", "Show ISO week numbers")
        .flag('h', "", "Turn off highlighting of today")
        .positional("DATE", "[YEAR] or [MONTH YEAR]", 0, 2);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let zone = time_zone();
    let today = local(&zone, now_nanos()).datetime.date;
    let monday_first = matches.last_of(&["monday", "sunday"]) == Some("monday");
    let julian = matches.flag("julian");
    let weeks = matches.flag("week");
    let highlight = if !matches.flag("h") && stdout().is_terminal() {
        Some(today)
    } else {
        None
    };
    let opts = CalOpts {
        monday_first,
        julian,
        weeks,
        highlight,
    };

    let pos = matches.positionals();
    let (year, month, whole_year) = match pos.len() {
        0 => (today.year(), today.month(), matches.flag("year")),
        1 => match parse_year_arg(&pos[0]) {
            Some(y) => (y, 1, true),
            None => return usage("cal", format_args!("invalid year {}", quote(&pos[0]))),
        },
        2 => {
            let Some(m) = parse_month_arg(&pos[0]) else {
                return usage("cal", format_args!("invalid month {}", quote(&pos[0])));
            };
            let Some(y) = parse_year_arg(&pos[1]) else {
                return usage("cal", format_args!("invalid year {}", quote(&pos[1])));
            };
            (y, m, matches.flag("year"))
        }
        _ => return usage("cal", "too many arguments"),
    };

    let mut out = String::new();
    let cols = if julian { 2 } else { 3 };
    let block_w = (if weeks { 3 } else { 0 }) + (if julian { 27 } else { 20 });

    if whole_year {
        let row_w = cols * block_w + (cols - 1) * 2;
        out.push_str(center(&year.to_string(), row_w).trim_end());
        out.push_str("\n\n");
        let all: Vec<(i32, u8)> = (1..=12).map(|m| (year, m)).collect();
        for (ri, chunk) in all.chunks(cols).enumerate() {
            if ri > 0 {
                out.push('\n');
            }
            render_month_row(chunk, false, opts, &mut out);
        }
    } else if matches.flag("three") {
        let prev = if month == 1 {
            (year - 1, 12)
        } else {
            (year, month - 1)
        };
        let next = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        if prev.0 < 1 || next.0 > 9999 {
            return usage("cal", "year out of range");
        }
        render_month_row(&[prev, (year, month), next], true, opts, &mut out);
    } else {
        render_month_row(&[(year, month)], true, opts, &mut out);
    }

    // Keep SECONDS_PER_DAY import cleanly used in tests/calculations.
    let _ = SECONDS_PER_DAY;
    put(out.as_bytes());
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_date_supports_common_forms() {
        let utc = TimeZone::utc();
        let base = 1_767_225_600 * NANOS_PER_SECOND; // 2026-01-01 00:00:00 UTC

        assert_eq!(parse_date("@0", &utc, base), Some(0));
        assert_eq!(
            parse_date("@1700000000.25", &utc, base),
            Some(1_700_000_000 * NANOS_PER_SECOND + 250_000_000)
        );
        assert_eq!(parse_date("2026-01-01", &utc, base), Some(base));
        assert_eq!(parse_date("20260101", &utc, base), Some(base));
        assert_eq!(
            parse_date("2026-01-01 01:02:03", &utc, base),
            Some(base + 3723 * NANOS_PER_SECOND)
        );
        assert_eq!(
            parse_date("tomorrow", &utc, base),
            Some(base + SECONDS_PER_DAY * NANOS_PER_SECOND)
        );
        assert_eq!(
            parse_date("yesterday", &utc, base),
            Some(base - SECONDS_PER_DAY * NANOS_PER_SECOND)
        );
        assert_eq!(
            parse_date("2 days ago", &utc, base),
            Some(base - 2 * SECONDS_PER_DAY * NANOS_PER_SECOND)
        );
        assert_eq!(
            parse_date("2026-01-01 + 3 days", &utc, base),
            Some(base + 3 * SECONDS_PER_DAY * NANOS_PER_SECOND)
        );
        assert_eq!(parse_date("not-a-date", &utc, base), None);
    }

    #[test]
    fn cal_renders_known_month() {
        let opts = CalOpts {
            monday_first: false,
            julian: false,
            weeks: false,
            highlight: None,
        };
        let lines = render_month(2026, 1, true, opts);
        assert_eq!(lines[0].trim(), "January 2026");
        assert_eq!(lines[1], "Su Mo Tu We Th Fr Sa");
        // 2026-01-01 is a Thursday (index 4).
        assert_eq!(lines[2].trim_end(), "             1  2  3");
        assert_eq!(lines[3].trim_end(), " 4  5  6  7  8  9 10");
        assert_eq!(lines[6].trim_end(), "25 26 27 28 29 30 31");
    }

    #[test]
    fn help_flags_return_zero() {
        assert_eq!(date(&[String::from("--help")]), 0);
        assert_eq!(cal(&[String::from("--help")]), 0);
    }
}
