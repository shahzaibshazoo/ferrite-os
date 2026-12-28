//! What several commands share: messages, input, options and formatting.

pub mod fnmatch;
pub mod input;
pub mod owner;
pub mod pattern;

use core::fmt;

use fe_ulib::abi::fs::FileType;
use fe_ulib::fs::{self, Metadata};
use fe_ulib::io::{self, stdout};
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_ulib::{Errno, env, path};
use fe_util::args::{Command, Matches};
use fe_util::config::Config;
use fe_util::text::size::human_size_short;
use fe_util::tz::{TimeZone, Zoned};

/// The machine wide settings, read for the time zone.
const CONFIG: &str = "/etc/ferrite.conf";

/// Print `name: ...` to standard error, after what is already on standard
/// output so that the two stay in order.
pub fn warn_args(name: &str, what: fmt::Arguments<'_>) {
    // A failure to flush is reported by the runtime when the program ends.
    let _ = stdout().flush();
    eprintln!("{name}: {what}");
}

/// `warn!("cp", "{path}: {e}")`.
macro_rules! warn_impl {
    ($name:expr, $($arg:tt)*) => {
        $crate::util::warn_args($name, ::core::format_args!($($arg)*))
    };
}
pub(crate) use warn_impl as warn;

/// Write bytes to standard output. A closed pipe ends the program quietly
/// inside the call, other failures are reported when the program ends.
pub fn put(bytes: &[u8]) {
    let _ = stdout().write_all(bytes);
}

/// Write bytes and push them out at once.
pub fn put_now(bytes: &[u8]) -> Result<(), Errno> {
    let mut out = stdout();
    out.write_all(bytes)?;
    out.flush()
}

/// Read the options of a command. `Err` holds the exit code after the help
/// text or a usage message has been printed.
pub fn options(command: &Command, args: &[String]) -> Result<Matches, i32> {
    command.parse(args).map_err(|e| {
        if e.exit_code() == 0 {
            println!("{e}");
        } else {
            eprintln!("{e}");
        }
        e.exit_code()
    })
}

/// Report a usage error that the command found itself and give exit code 2.
pub fn usage(name: &str, what: impl fmt::Display) -> i32 {
    warn!(name, "{what}\nTry '{name} --help' for more information.");
    2
}

/// Print the help of a command that reads its arguments by hand. True if
/// `--help` was the only argument.
pub fn help_only(args: &[String], text: &str) -> bool {
    if args.len() == 1 && args[0] == "--help" {
        put(text.as_bytes());
        true
    } else {
        false
    }
}

/// A name as it appears in messages and in `-v` output: in single quotes, or
/// escaped when it holds characters that would confuse the reader.
pub fn quote(name: &str) -> String {
    if name.chars().any(char::is_control) {
        let mut out = String::from("$'");
        for c in name.chars() {
            match c {
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                '\'' => out.push_str("\\'"),
                '\\' => out.push_str("\\\\"),
                c if c.is_control() => out.push_str(&format!("\\{:03o}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('\'');
        out
    } else if !name.contains('\'') {
        format!("'{name}'")
    } else if !name.contains(['"', '$', '`', '\\']) {
        format!("\"{name}\"")
    } else {
        format!("'{}'", name.replace('\'', "'\\''"))
    }
}

/// Ask a question on standard error and read the answer. Only an answer that
/// starts with `y` or `Y` counts.
pub fn confirm(name: &str, question: fmt::Arguments<'_>) -> bool {
    let _ = stdout().flush();
    eprint!("{name}: {question} ");
    let mut answer = String::new();
    // No answer, and an answer that cannot be read, both mean no.
    let _ = io::stdin().read_line(&mut answer);
    matches!(answer.chars().next(), Some('y' | 'Y'))
}

/// A number with an optional size suffix as `head`, `dd` and `truncate` take
/// it: `K`, `M`, `G`, `T` count in 1024, `KB`, `MB` in 1000, `b` is 512.
pub fn size_arg(text: &str) -> Option<u64> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, unit) = text.split_at(end);
    let number: u64 = if digits.is_empty() {
        if unit.is_empty() {
            return None;
        }
        1
    } else {
        digits.parse().ok()?
    };
    let factor: u64 = match unit {
        "" | "c" => 1,
        "w" => 2,
        "b" => 512,
        "k" | "K" | "KiB" => 1 << 10,
        "kB" | "KB" => 1000,
        "m" | "M" | "MiB" => 1 << 20,
        "MB" => 1_000_000,
        "g" | "G" | "GiB" => 1 << 30,
        "GB" => 1_000_000_000,
        "T" | "TiB" => 1 << 40,
        "TB" => 1_000_000_000_000,
        _ => return None,
    };
    number.checked_mul(factor)
}

/// A size for people, as `ls -h` and `du -h` print it.
pub fn human(bytes: u64) -> String {
    human_size_short(bytes)
}

/// The mode as `ls -l` shows it, for example `drwxr-xr-x`.
pub fn mode_string(kind: FileType, mode: u32) -> String {
    let mut out = String::with_capacity(10);
    out.push(kind.letter());
    for (shift, special, letter) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = mode >> shift;
        out.push(if bits & 4 != 0 { 'r' } else { '-' });
        out.push(if bits & 2 != 0 { 'w' } else { '-' });
        out.push(match (bits & 1 != 0, mode & special != 0) {
            (true, false) => 'x',
            (false, false) => '-',
            (true, true) => letter,
            (false, true) => letter.to_ascii_uppercase(),
        });
    }
    out
}

/// The words `stat` and messages use for a kind of file.
pub fn kind_name(meta: &Metadata) -> &'static str {
    match meta.file_type().kind() {
        FileType::File if meta.len() == 0 => "regular empty file",
        FileType::File => "regular file",
        FileType::Dir => "directory",
        FileType::CharDev => "character special file",
        FileType::BlockDev => "block special file",
        FileType::Pipe => "fifo",
        FileType::Socket => "socket",
        FileType::Symlink => "symbolic link",
    }
}

/// The time zone of the user: `TZ`, then the machine settings, then UTC.
pub fn time_zone() -> TimeZone {
    let name = env::var("TZ")
        .ok()
        .map(|v| String::from(v.strip_prefix(':').unwrap_or(&v)))
        .filter(|v| !v.is_empty())
        .or_else(|| {
            let text = fs::read_to_string(CONFIG).ok()?;
            Config::parse(&text).get("timezone").map(String::from)
        });
    name.and_then(|n| TimeZone::find(&n).or_else(|| TimeZone::from_posix(&n)))
        .unwrap_or_default()
}

/// A time in nanoseconds since 1970 as local time.
pub fn local(zone: &TimeZone, nanos: i64) -> Zoned {
    zone.to_local_nanos(nanos)
}

/// Now in nanoseconds since 1970.
pub fn now_nanos() -> i64 {
    SystemTime::now().unix_nanos()
}

/// Two descriptions of the same file.
pub fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// The last name of a path for building a destination, also for paths such as
/// `dir/` and `a/..`. `None` for the root and the empty path.
pub fn base_name(p: &str) -> Option<&str> {
    let trimmed = p.trim_end_matches('/');
    let name = trimmed.rsplit('/').next()?;
    (!name.is_empty()).then_some(name)
}

/// The directory of a path, `.` for a plain name.
pub fn dir_name(p: &str) -> &str {
    if p.is_empty() {
        return ".";
    }
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/";
    }
    match trimmed.rfind('/') {
        None => ".",
        Some(at) => {
            let up = trimmed[..at].trim_end_matches('/');
            if up.is_empty() { "/" } else { up }
        }
    }
}

/// The names in a directory, in the order of the file system. Entries that
/// cannot be read are reported under `name` and set `failed`.
pub fn list_dir(name: &str, dir: &str, failed: &mut bool) -> Result<Vec<String>, Errno> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        match entry {
            Ok(e) => out.push(e.file_name()),
            Err(e) => {
                warn!(name, "cannot read an entry of {}: {e}", quote(dir));
                *failed = true;
                // A directory that keeps failing must not loop for ever.
                if e != Errno::EINVAL {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// `dir/name`, keeping the way the user wrote `dir`.
pub fn join(dir: &str, name: &str) -> String {
    path::join(dir, name)
}

/// Whether the caller may use the file in the given way: 4 read, 2 write,
/// 1 execute. The kernel has the last word, this only predicts it.
pub fn may_access(meta: &Metadata, want: u32) -> bool {
    let uid = fe_ulib::process::getuid();
    if uid == 0 {
        return want & 1 == 0 || meta.is_dir() || meta.mode() & 0o111 != 0;
    }
    let shift = if meta.uid() == uid {
        6
    } else if meta.gid() == fe_ulib::process::getgid() {
        3
    } else {
        0
    };
    (meta.mode() >> shift) & want == want
}
