//! Sizes and durations for people.

use alloc::format;
use alloc::string::String;
use core::time::Duration;

const UNITS: [char; 6] = ['K', 'M', 'G', 'T', 'P', 'E'];

/// The unit for a size, and the size in tenths of it.
fn scale(bytes: u64, round_up: bool) -> (usize, u128) {
    let mut unit = 0;
    loop {
        let size = 1u128 << (10 * (unit + 1));
        let tenths = u128::from(bytes) * 10;
        let mut scaled = if round_up {
            tenths.div_ceil(size)
        } else {
            (tenths + size / 2) / size
        };
        // Two digits are enough from ten upwards.
        if scaled >= 100 {
            scaled = if round_up {
                scaled.div_ceil(10) * 10
            } else {
                (u128::from(bytes) + size / 2) / size * 10
            };
        }
        if scaled < 10_240 || unit + 1 == UNITS.len() {
            return (unit, scaled);
        }
        unit += 1;
    }
}

fn number(tenths: u128) -> String {
    if tenths < 100 {
        format!("{}.{}", tenths / 10, tenths % 10)
    } else {
        format!("{}", tenths / 10)
    }
}

/// A size in powers of 1024: `512 B`, `1.5 KiB`, `27 MiB`.
pub fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let (unit, tenths) = scale(bytes, false);
    format!("{} {}iB", number(tenths), UNITS[unit])
}

/// The short form of `ls -h` and `du -h`, rounded up: `512`, `1.5K`, `27M`.
pub fn human_size_short(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes}");
    }
    let (unit, tenths) = scale(bytes, true);
    format!("{}{}", number(tenths), UNITS[unit])
}

/// A decimal number without sign as `whole` and billionths.
fn decimal(s: &str) -> Option<(u64, u32)> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    let all_digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
    if (whole.is_empty() && frac.is_empty()) || !all_digits(whole) || !all_digits(frac) {
        return None;
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let mut billionths = 0;
    let mut scale = 100_000_000;
    for d in frac.bytes().take(9) {
        billionths += u32::from(d - b'0') * scale;
        scale /= 10;
    }
    Some((whole, billionths))
}

/// Reads a size such as `100`, `4K`, `1.5M`, `2GiB` or `10MB`. A letter alone
/// or with `iB` counts in 1024, with `B` in 1000.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let end = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    let (whole, billionths) = decimal(number)?;
    let unit = unit.trim_start();
    let factor: u128 = if unit.is_empty() || unit.eq_ignore_ascii_case("b") {
        1
    } else {
        let mut chars = unit.chars();
        let letter = chars.next()?.to_ascii_uppercase();
        let power = UNITS.iter().position(|&u| u == letter)? as u32 + 1;
        let tail = chars.as_str();
        if tail.is_empty() || tail.eq_ignore_ascii_case("ib") {
            1024u128.pow(power)
        } else if tail.eq_ignore_ascii_case("b") {
            1000u128.pow(power)
        } else {
            return None;
        }
    };
    let total = u128::from(whole)
        .checked_mul(factor)?
        .checked_add(u128::from(billionths) * factor / 1_000_000_000)?;
    u64::try_from(total).ok()
}

/// How long something took, with at most two units: `850 us`, `45 ms`,
/// `3.2 s`, `2 min 5 s`, `1 h 23 min`, `3 d 4 h`.
pub fn human_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let pair = |a: u64, au: &str, b: u64, bu: &str| {
        if b == 0 {
            format!("{a} {au}")
        } else {
            format!("{a} {au} {b} {bu}")
        }
    };
    if secs == 0 {
        let micros = d.subsec_micros();
        if d.subsec_nanos() == 0 {
            String::from("0 s")
        } else if micros < 1000 {
            format!("{micros} us")
        } else {
            format!("{} ms", micros / 1000)
        }
    } else if secs < 10 {
        let tenths = d.subsec_millis() / 100;
        if tenths == 0 {
            format!("{secs} s")
        } else {
            format!("{secs}.{tenths} s")
        }
    } else if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        pair(secs / 60, "min", secs % 60, "s")
    } else if secs < 86_400 {
        pair(secs / 3600, "h", secs / 60 % 60, "min")
    } else {
        pair(secs / 86_400, "d", secs / 3600 % 24, "h")
    }
}

/// A running time: `0:05`, `12:34`, `1:02:03`.
pub fn clock_duration(secs: u64) -> String {
    if secs < 3600 {
        format!("{}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    }
}

/// Reads a duration such as `5`, `1.5s`, `200ms`, `2m`, `1h30m` or `7d`. A
/// number without a unit means seconds.
pub fn parse_duration(text: &str) -> Option<Duration> {
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total = Duration::ZERO;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        let (number, tail) = rest.split_at(end);
        let unit_end = tail
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(tail.len());
        let (unit, tail) = tail.split_at(unit_end);
        let (whole, billionths) = decimal(number)?;
        // Nanoseconds in one unit.
        let size: u128 = match unit {
            "ns" => 1,
            "us" => 1_000,
            "ms" => 1_000_000,
            "" | "s" => 1_000_000_000,
            "m" | "min" => 60 * 1_000_000_000,
            "h" => 3600 * 1_000_000_000,
            "d" => 86_400 * 1_000_000_000,
            "w" => 7 * 86_400 * 1_000_000_000,
            _ => return None,
        };
        let nanos = u128::from(whole)
            .checked_mul(size)?
            .checked_add(u128::from(billionths) * size / 1_000_000_000)?;
        let secs = u64::try_from(nanos / 1_000_000_000).ok()?;
        total = total.checked_add(Duration::new(secs, (nanos % 1_000_000_000) as u32))?;
        rest = tail.trim_start();
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        for (n, long, short) in [
            (0, "0 B", "0"),
            (1023, "1023 B", "1023"),
            (1024, "1.0 KiB", "1.0K"),
            (1025, "1.0 KiB", "1.1K"),
            (1536, "1.5 KiB", "1.5K"),
            (10_188, "9.9 KiB", "10K"),
            (10_240, "10 KiB", "10K"),
            (10_241, "10 KiB", "11K"),
            (1_048_575, "1.0 MiB", "1.0M"),
            (27 << 20, "27 MiB", "27M"),
            (1 << 30, "1.0 GiB", "1.0G"),
            (1 << 40, "1.0 TiB", "1.0T"),
            (u64::MAX, "16 EiB", "16E"),
        ] {
            assert_eq!(human_size(n), long, "{n}");
            assert_eq!(human_size_short(n), short, "{n}");
        }
    }

    #[test]
    fn reading_sizes() {
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size(" 4K "), Some(4096));
        assert_eq!(parse_size("4k"), Some(4096));
        assert_eq!(parse_size("1.5M"), Some(1_572_864));
        assert_eq!(parse_size("2 GiB"), Some(2 << 30));
        assert_eq!(parse_size("10MB"), Some(10_000_000));
        assert_eq!(parse_size("7B"), Some(7));
        assert_eq!(parse_size(".5K"), Some(512));
        assert_eq!(parse_size("18446744073709551615"), Some(u64::MAX));
        for bad in [
            "",
            "K",
            "-1",
            "1X",
            "1KBB",
            "1..2",
            "16E",
            "99999999999999999999",
        ] {
            assert_eq!(parse_size(bad), None, "{bad}");
        }
    }

    #[test]
    fn durations() {
        for (d, text) in [
            (Duration::ZERO, "0 s"),
            (Duration::from_nanos(500), "0 us"),
            (Duration::from_micros(850), "850 us"),
            (Duration::from_millis(45), "45 ms"),
            (Duration::from_millis(3250), "3.2 s"),
            (Duration::from_secs(9), "9 s"),
            (Duration::from_secs(59), "59 s"),
            (Duration::from_secs(120), "2 min"),
            (Duration::from_secs(125), "2 min 5 s"),
            (Duration::from_secs(4980), "1 h 23 min"),
            (Duration::from_secs(273_600), "3 d 4 h"),
        ] {
            assert_eq!(human_duration(d), text);
        }
        assert_eq!(clock_duration(5), "0:05");
        assert_eq!(clock_duration(754), "12:34");
        assert_eq!(clock_duration(3723), "1:02:03");
    }

    #[test]
    fn reading_durations() {
        let s = Duration::from_secs;
        assert_eq!(parse_duration("5"), Some(s(5)));
        assert_eq!(parse_duration("1.5s"), Some(Duration::from_millis(1500)));
        assert_eq!(parse_duration("200ms"), Some(Duration::from_millis(200)));
        assert_eq!(parse_duration("2m"), Some(s(120)));
        assert_eq!(parse_duration("1h30m"), Some(s(5400)));
        assert_eq!(parse_duration("1h 30min"), Some(s(5400)));
        assert_eq!(parse_duration("7d"), Some(s(604_800)));
        assert_eq!(parse_duration("1w"), Some(s(604_800)));
        assert_eq!(parse_duration("0.000000001"), Some(Duration::from_nanos(1)));
        for bad in [
            "",
            "s",
            "1y",
            "-1",
            "1h-30m",
            "1.2.3",
            "99999999999999999999",
        ] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
        assert_eq!(parse_duration("999999999999999999w"), None);
    }
}
