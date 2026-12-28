//! `dmesg`: the messages of the kernel.

use fe_ulib::io::Write;
use fe_ulib::prelude::*;
use fe_ulib::{io, signal, sys, thread};
use fe_util::args::Command;
use fe_util::tz::TimeZone;

use crate::common;

/// How often `-w` looks for new messages.
const FOLLOW_EVERY: Duration = Duration::from_millis(250);

/// How serious a message is, from the word after the time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

fn level_named(name: &str) -> Option<Level> {
    Some(match name {
        "error" | "err" => Level::Error,
        "warn" | "warning" => Level::Warn,
        "info" => Level::Info,
        "debug" => Level::Debug,
        _ => return None,
    })
}

/// Split `[    1.234567] rest` into the seconds in nanoseconds and the rest.
fn split_time(line: &str) -> Option<(u64, &str)> {
    let inside = line.strip_prefix('[')?;
    let (time, rest) = inside.split_once(']')?;
    let (secs, micros) = time.trim().split_once('.')?;
    let secs: u64 = secs.parse().ok()?;
    if micros.len() != 6 {
        return None;
    }
    let micros: u64 = micros.parse().ok()?;
    let ns = secs
        .checked_mul(1_000_000_000)?
        .checked_add(micros * 1000)?;
    Some((ns, rest.strip_prefix(' ').unwrap_or(rest)))
}

fn level_of(line: &str) -> Level {
    let rest = split_time(line).map_or(line, |(_, rest)| rest);
    [
        ("error:", Level::Error),
        ("warn:", Level::Warn),
        ("debug:", Level::Debug),
    ]
    .iter()
    .find(|(word, _)| rest.starts_with(word))
    .map_or(Level::Info, |&(_, level)| level)
}

struct Options {
    levels: Vec<Level>,
    colour: bool,
    /// The moment the system started, when times are to be shown as dates.
    boot_ns: Option<i64>,
    zone: TimeZone,
}

/// One message as it is printed, `None` if its level is not wanted.
fn format_line(line: &str, o: &Options) -> Option<String> {
    let level = level_of(line);
    if !o.levels.is_empty() && !o.levels.contains(&level) {
        return None;
    }
    // Messages can carry names from devices: nothing in them may act on the
    // terminal.
    let clean = common::sanitize(&line.replace('\t', " "));
    let (time, text) = match split_time(&clean) {
        Some((ns, rest)) => {
            let time = match o.boot_ns {
                Some(boot) => {
                    let at = boot.saturating_add(i64::try_from(ns).unwrap_or(i64::MAX));
                    format!("[{}]", common::local_time(&o.zone, at, "%F %T"))
                }
                None => {
                    let end = clean.find(']').map_or(0, |i| i + 1);
                    clean[..end].to_string()
                }
            };
            (time, rest.to_string())
        }
        None => (String::new(), clean.clone()),
    };
    let space = if time.is_empty() { "" } else { " " };
    if !o.colour {
        return Some(format!("{time}{space}{text}"));
    }
    let colour = match level {
        Level::Error => "\x1b[1;31m",
        Level::Warn => "\x1b[33m",
        Level::Debug => "\x1b[2m",
        Level::Info => "",
    };
    let end = if colour.is_empty() { "" } else { "\x1b[0m" };
    Some(format!("\x1b[32m{time}\x1b[0m{space}{colour}{text}{end}"))
}

/// The lines of `log` that come after the line `last`. If that line has left
/// the buffer, everything is new.
fn new_lines<'a>(log: &'a str, last: Option<&str>) -> Vec<&'a str> {
    // A line that is not finished yet is left for the next look.
    let complete = log.rfind('\n').map_or("", |end| &log[..=end]);
    let mut lines: Vec<&str> = complete.lines().collect();
    if let Some(last) = last
        && let Some(at) = lines.iter().rposition(|&l| l == last)
    {
        lines.drain(..=at);
    }
    lines
}

fn print(lines: &[&str], o: &Options) -> io::Result<()> {
    let mut out = io::stdout();
    for line in lines {
        if let Some(text) = format_line(line, o) {
            out.write_all(text.as_bytes())?;
            out.write_all(b"\n")?;
        }
    }
    out.flush()
}

pub fn main(args: &[String]) -> i32 {
    let command = Command::new("dmesg")
        .about("Print the messages of the kernel.")
        .flag('w', "follow", "Wait for new messages and print them too")
        .flag(
            'W',
            "follow-new",
            "Print only messages that arrive from now on",
        )
        .option(
            'l',
            "level",
            "LIST",
            "Only these levels: error, warn, info, debug",
        )
        .flag(
            'T',
            "ctime",
            "Show dates instead of seconds since the start",
        )
        .optional_value('L', "color", "WHEN", "Colours: auto, always or never");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let mut levels = Vec::new();
    for value in m.values("level") {
        for name in value.split(',') {
            let Some(level) = level_named(name) else {
                return common::usage(
                    "dmesg",
                    format!("unknown level '{}'", common::sanitize(name)),
                );
            };
            levels.push(level);
        }
    }
    let colour = match m.value("color") {
        Some("always") => true,
        Some("never") => false,
        Some("auto") | None => io::stdout().is_terminal(),
        Some(_) => return common::usage("dmesg", "--color takes auto, always or never"),
    };
    let boot_ns = if m.flag("ctime") {
        sys::info()
            .ok()
            .map(|i| common::now_ns().saturating_sub(i.uptime_ns as i64))
    } else {
        None
    };
    let options = Options {
        levels,
        colour,
        boot_ns,
        zone: common::timezone(),
    };
    let follow_new = m.flag("follow-new");
    let follow = m.flag("follow") || follow_new;
    let read = || sys::kernel_log().map_err(|e| common::fail("dmesg", "cannot read the log", e));

    let log = match read() {
        Ok(log) => log,
        Err(code) => return code,
    };
    let mut lines = new_lines(&log, None);
    let mut last = lines.last().map(ToString::to_string);
    if follow_new {
        lines.clear();
    }
    if let Err(e) = print(&lines, &options) {
        return common::fail("dmesg", "standard output", e);
    }
    if !follow {
        return 0;
    }
    let _ = signal::notify(signal::SIGINT);
    loop {
        thread::sleep(FOLLOW_EVERY);
        if signal::take().is_some() {
            return 0;
        }
        let log = match read() {
            Ok(log) => log,
            Err(code) => return code,
        };
        let lines = new_lines(&log, last.as_deref());
        if let Some(line) = lines.last() {
            last = Some(line.to_string());
        }
        if let Err(e) = print(&lines, &options) {
            return common::fail("dmesg", "standard output", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(levels: &[Level]) -> Options {
        Options {
            levels: levels.to_vec(),
            colour: false,
            boot_ns: None,
            zone: TimeZone::utc(),
        }
    }

    #[test]
    fn levels_come_from_the_word_after_the_time() {
        assert_eq!(level_of("[    1.000000] error: x"), Level::Error);
        assert_eq!(level_of("[    1.000000] warn: x"), Level::Warn);
        assert_eq!(level_of("[    1.000000] debug: x"), Level::Debug);
        assert_eq!(level_of("[    1.000000] usb: error: inside"), Level::Info);
        assert_eq!(split_time("[   12.000345] a").unwrap().0, 12_000_345_000);
        for bad in ["a", "[x] a", "[1.5] a", "[99999999999999999999.000000] a"] {
            assert!(split_time(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn lines_are_filtered_coloured_and_cleaned() {
        let line = "[    1.000000] warn: usb: name \x1b[2J";
        assert_eq!(
            format_line(line, &plain(&[])).unwrap(),
            "[    1.000000] warn: usb: name ?[2J"
        );
        assert_eq!(format_line(line, &plain(&[Level::Error])), None);
        let mut o = plain(&[]);
        o.colour = true;
        assert!(format_line(line, &o).unwrap().contains("\x1b[33mwarn:"));
        o.colour = false;
        o.boot_ns = Some(0);
        assert_eq!(
            format_line("[   61.000000] a", &o).unwrap(),
            "[1970-01-01 00:01:01] a"
        );
    }

    #[test]
    fn following_prints_each_line_once() {
        let first = "[0] a\n[1] b\n[2] half";
        let lines = new_lines(first, None);
        assert_eq!(lines, ["[0] a", "[1] b"]);
        let second = "[1] b\n[2] half done\n[3] c\n";
        assert_eq!(new_lines(second, Some("[1] b")), ["[2] half done", "[3] c"]);
        assert!(new_lines(second, Some("[3] c")).is_empty());
        // The buffer wrapped past what was seen.
        assert_eq!(new_lines("[9] z\n", Some("[3] c")), ["[9] z"]);
    }
}
