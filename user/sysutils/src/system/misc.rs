//! `screenshot`, `logger` and `last`.

use fe_ulib::io::{BufRead, Read, Write};
use fe_ulib::prelude::*;
use fe_ulib::process;
use fe_ulib::{Errno, env, fs, io, path};
use fe_util::args::Command;

use crate::common::{self, Accounts, Table};

pub fn screenshot(args: &[String]) -> i32 {
    let command = Command::new("screenshot")
        .about("Save a picture of the screen. The desktop's uictl program takes it.")
        .option('d', "delay", "SECONDS", "Wait before taking it")
        .positional("FILE", "Where to save, in Pictures by default", 0, 1);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let delay = match m.parsed::<u64>("delay") {
        Ok(d) => d.unwrap_or(0).min(3600),
        Err(e) => return common::usage("screenshot", e),
    };
    let file = match m.positional(0) {
        Some(f) => f.to_string(),
        None => {
            let Some(home) = env::home_dir() else {
                return common::usage("screenshot", "HOME is not set, name a file");
            };
            let dir = path::join(&home, "Pictures");
            if let Err(e) = fs::create_dir_all(&dir) {
                return common::fail("screenshot", &dir, e);
            }
            let stamp = common::local_time(&common::timezone(), common::now_ns(), "%Y%m%d-%H%M%S");
            path::join(&dir, &format!("screenshot-{stamp}.png"))
        }
    };
    fe_ulib::thread::sleep(Duration::from_secs(delay));
    match process::Command::new("uictl")
        .arg("screenshot")
        .arg(&file)
        .status()
    {
        Ok(status) if status.success() => {
            println!("Saved {}", common::sanitize(&file));
            0
        }
        Ok(status) => common::fail("screenshot", "uictl", status),
        Err(Errno::ENOENT) => common::fail("screenshot", "uictl", "not installed"),
        Err(e) => common::fail("screenshot", "uictl", e),
    }
}

/// The system log that `logger` adds to.
const LOG: &str = "/var/log/messages";
/// The longest message kept.
const MESSAGE_MAX: usize = 1024;

/// One line of the log. Nothing in the message can start another line.
fn log_line(time: &str, tag: &str, message: &str) -> String {
    let mut message = common::sanitize(message);
    if message.len() > MESSAGE_MAX {
        let mut end = MESSAGE_MAX;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    format!("{time} {}: {message}\n", common::sanitize(tag))
}

pub fn logger(args: &[String]) -> i32 {
    let command = Command::new("logger")
        .about("Add a message to the system log. Without one, every line of standard input.")
        .option(
            't',
            "tag",
            "NAME",
            "Who is speaking, the user name by default",
        )
        .option(
            'f',
            "file",
            "FILE",
            "Another log file than /var/log/messages",
        )
        .flag('k', "kernel", "Write to the kernel log instead (root only)")
        .flag('s', "stderr", "Also print to standard error")
        .trailing()
        .positional("MESSAGE", "Words of the message", 0, usize::MAX);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let tag = match m.value("tag") {
        Some(t) => t.to_string(),
        None => env::var("USER").unwrap_or_else(|_| Accounts::load().user(process::getuid())),
    };
    let kernel = m.flag("kernel");
    let target = if kernel {
        "/dev/kmsg"
    } else {
        m.value("file").unwrap_or(LOG)
    };
    let mut out = match fs::OpenOptions::new()
        .append(true)
        .create(!kernel)
        .mode(0o640)
        .open(target)
    {
        Ok(f) => f,
        Err(e) => return common::fail("logger", target, e),
    };
    let zone = common::timezone();
    let mut write = |message: &str| {
        let line = if kernel {
            // The kernel adds the time itself.
            log_line("", &tag, message).trim_start().to_string()
        } else {
            let time = common::local_time(&zone, common::now_ns(), "%F %T %z");
            log_line(&time, &tag, message)
        };
        if m.flag("stderr") {
            eprint!("{line}");
        }
        // One write per line, so that writers do not mix.
        out.write_all(line.as_bytes())
    };
    let result = if m.positionals().is_empty() {
        let mut input = io::BufReader::new(io::stdin());
        let mut result = Ok(());
        let mut line = Vec::new();
        loop {
            line.clear();
            // Bounded: a longer line becomes several messages.
            match (&mut input)
                .take(MESSAGE_MAX as u64)
                .read_until(b'\n', &mut line)
            {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => return common::fail("logger", "standard input", e),
            }
            while line.last().is_some_and(|&b| b == b'\n' || b == b'\r') {
                line.pop();
            }
            if !line.is_empty() {
                result = result.and(write(&String::from_utf8_lossy(&line)));
            }
        }
        result
    } else {
        write(&m.positionals().join(" "))
    };
    match result {
        Ok(()) => 0,
        Err(e) => common::fail("logger", target, e),
    }
}

/// Where the account system notes the last login of each user.
const LAST_DIR: &str = "/var/log/lastlog";
const AUTH_LOG: &str = "/var/log/auth.log";

/// The `seconds from` line of a lastlog file.
fn parse_record(text: &str) -> Option<(i64, String)> {
    let (time, from) = text.lines().next()?.split_once(' ')?;
    Some((time.parse().ok()?, common::sanitize(from)))
}

/// The last login of each user, newest first.
fn logins(dir: &str) -> fe_ulib::Result<Vec<(String, i64, String)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let mut text = Vec::new();
        // A record is short, anything longer is not one.
        if let Ok(file) = fs::File::open(&entry.path()) {
            file.take(512).read_to_end(&mut text)?;
        }
        if let Some((time, from)) = parse_record(&String::from_utf8_lossy(&text)) {
            out.push((common::sanitize(&entry.file_name()), time, from));
        }
    }
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(out)
}

pub fn last(args: &[String]) -> i32 {
    let command = Command::new("last")
        .about("Show when each user last logged in.")
        .option('n', "limit", "COUNT", "Show at most this many lines")
        .flag(
            'l',
            "log",
            "Print the log of logins and account changes (root only)",
        )
        .positional("USER", "Only this user", 0, 1);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let limit = match m.parsed::<usize>("limit") {
        Ok(n) => n.unwrap_or(usize::MAX),
        Err(e) => return common::usage("last", e),
    };
    let user = m.positional(0);
    if m.flag("log") {
        let text = match fs::read(AUTH_LOG) {
            Ok(t) => t,
            Err(Errno::ENOENT) => return 0,
            Err(e) => return common::fail("last", AUTH_LOG, e),
        };
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| user.is_none_or(|u| l.contains(u)))
            .collect();
        for line in &lines[lines.len().saturating_sub(limit)..] {
            println!("{}", common::sanitize(line));
        }
        return 0;
    }
    let found = match logins(LAST_DIR) {
        Ok(f) => f,
        Err(Errno::ENOENT) => Vec::new(),
        Err(e) => return common::fail("last", LAST_DIR, e),
    };
    let zone = common::timezone();
    let mut table = Table::new(&[false, false, false]);
    for (name, time, from) in found
        .iter()
        .filter(|(name, ..)| user.is_none_or(|u| u == name))
        .take(limit)
    {
        let when = common::local_time(
            &zone,
            time.saturating_mul(1_000_000_000),
            "%a %b %e %H:%M %Y",
        );
        table.row([name.as_str(), from.as_str(), when.as_str()]);
    }
    table.print();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_always_one_line() {
        let line = log_line("T", "me\n", "a\nb\x1b[2J");
        assert_eq!(line, "T me?: a?b?[2J\n");
        assert_eq!(
            log_line("T", "me", &"é".repeat(2000)).len(),
            7 + MESSAGE_MAX
        );
    }

    #[test]
    fn login_records() {
        assert_eq!(parse_record("12 tty1\n"), Some((12, "tty1".into())));
        assert_eq!(parse_record("x tty1\n"), None);
        assert_eq!(parse_record(""), None);
        let dir = format!("{}/sysutils-last-{}", env::temp_dir(), process::id());
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path::join(&dir, "ann"), "100 10.0.0.2\n").unwrap();
        fs::write(&path::join(&dir, "bob"), "200 tty1\n").unwrap();
        fs::write(&path::join(&dir, "junk"), "nothing").unwrap();
        let found = logins(&dir).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let names: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(names, ["bob", "ann"]);
    }
}
