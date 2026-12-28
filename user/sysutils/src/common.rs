//! What the commands share: messages, safe text for terminals, account names,
//! local time and columns.

use fe_ulib::fs;
use fe_ulib::io::Write;
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_ulib::{env, io, term};
use fe_util::args::{Command, Matches};
use fe_util::config::Config;
use fe_util::text::width::str_width;
use fe_util::tz::TimeZone;

/// Parse the arguments. On `--help` or wrong usage the message has been printed
/// and the error is the exit code.
pub fn parse(command: &Command, args: &[String]) -> Result<Matches, i32> {
    command.parse(args).map_err(|e| {
        if e.exit_code() == 0 {
            println!("{e}");
        } else {
            eprintln!("{e}");
        }
        e.exit_code()
    })
}

/// Print `name: subject: reason` to standard error and return 1.
pub fn fail(name: &str, subject: &str, reason: impl core::fmt::Display) -> i32 {
    eprintln!("{name}: {}: {reason}", sanitize(subject));
    1
}

/// Print a complaint about the arguments and return 2.
pub fn usage(name: &str, message: impl core::fmt::Display) -> i32 {
    eprintln!("{name}: {message}");
    eprintln!("Try '{name} --help' for more information.");
    2
}

/// True for characters that must not reach a terminal from outside: controls
/// and the marks that reorder text.
pub fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// One line of text from outside, safe to print: every control character,
/// including tabs and line breaks, becomes `?`.
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| if unsafe_char(c) { '?' } else { c })
        .collect()
}

/// Bytes from outside, safe to print as one line.
pub fn sanitize_bytes(bytes: &[u8]) -> String {
    sanitize(&String::from_utf8_lossy(bytes))
}

/// Makes a stream of bytes safe for a terminal. Line breaks and tabs pass,
/// carriage returns are dropped, other control characters become `?` and bytes
/// that are not UTF-8 become the replacement character. A character split
/// between two pieces is kept until it is complete.
#[derive(Default)]
pub struct TerminalFilter {
    pending: Vec<u8>,
}

impl TerminalFilter {
    fn emit(text: &str, out: &mut String) {
        for c in text.chars() {
            match c {
                '\n' | '\t' => out.push(c),
                '\r' => {}
                c if unsafe_char(c) => out.push('?'),
                c => out.push(c),
            }
        }
    }

    /// The printable form of the next piece.
    pub fn push(&mut self, data: &[u8]) -> String {
        self.pending.extend_from_slice(data);
        let mut out = String::new();
        let mut at = 0;
        while at < self.pending.len() {
            match core::str::from_utf8(&self.pending[at..]) {
                Ok(text) => {
                    Self::emit(text, &mut out);
                    at = self.pending.len();
                }
                Err(e) => {
                    let good = e.valid_up_to();
                    if let Ok(text) = core::str::from_utf8(&self.pending[at..at + good]) {
                        Self::emit(text, &mut out);
                    }
                    at += good;
                    match e.error_len() {
                        Some(bad) => {
                            out.push('\u{fffd}');
                            at += bad;
                        }
                        // The rest of the character has not arrived yet.
                        None => break,
                    }
                }
            }
        }
        self.pending.drain(..at);
        out
    }

    /// What is left at the end of the stream.
    pub fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        self.pending.clear();
        "\u{fffd}".into()
    }
}

/// Write data from outside to standard output, filtered when that is a
/// terminal and unchanged otherwise.
pub struct Stdout {
    filter: Option<TerminalFilter>,
}

impl Stdout {
    /// Decide once whether filtering is needed.
    pub fn new() -> Stdout {
        let filter = io::stdout().is_terminal().then(TerminalFilter::default);
        Stdout { filter }
    }

    /// Write one piece and push it out.
    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let mut out = io::stdout();
        match &mut self.filter {
            Some(filter) => out.write_all(filter.push(data).as_bytes())?,
            None => out.write_all(data)?,
        }
        out.flush()
    }

    /// Flush what the filter still holds.
    pub fn finish(&mut self) -> io::Result<()> {
        let mut out = io::stdout();
        if let Some(filter) = &mut self.filter {
            out.write_all(filter.finish().as_bytes())?;
        }
        out.flush()
    }
}

/// The width of the terminal on standard output, if it is one.
pub fn terminal_width() -> Option<usize> {
    term::size(&io::stdout())
        .ok()
        .map(|s| usize::from(s.cols))
        .filter(|&w| w > 0)
}

/// Names of users and groups.
#[derive(Default)]
pub struct Accounts {
    users: Vec<(u32, String)>,
    groups: Vec<(u32, String)>,
}

/// `name:password:number` lines, as in `/etc/passwd` and `/etc/group`.
fn id_lines(text: &str) -> Vec<(u32, String)> {
    text.lines()
        .take(10_000)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let id = fields.nth(1)?.parse().ok()?;
            (!name.is_empty()).then(|| (id, sanitize(name)))
        })
        .collect()
}

impl Accounts {
    /// Read the accounts of this machine. Missing files give numbers only.
    pub fn load() -> Accounts {
        let read = |path| fs::read_to_string(path).unwrap_or_default();
        Accounts::from_text(&read("/etc/passwd"), &read("/etc/group"))
    }

    /// Build from the text of the two files.
    pub fn from_text(passwd: &str, group: &str) -> Accounts {
        Accounts {
            users: id_lines(passwd),
            groups: id_lines(group),
        }
    }

    fn name_of(list: &[(u32, String)], id: u32) -> String {
        list.iter()
            .find(|(i, _)| *i == id)
            .map_or_else(|| id.to_string(), |(_, n)| n.clone())
    }

    fn id_of(list: &[(u32, String)], wanted: &str) -> Option<u32> {
        list.iter()
            .find(|(_, n)| n == wanted)
            .map(|(i, _)| *i)
            .or_else(|| wanted.parse().ok())
    }

    /// The user's name, or the number.
    pub fn user(&self, uid: u32) -> String {
        Self::name_of(&self.users, uid)
    }

    /// The group's name, or the number.
    pub fn group(&self, gid: u32) -> String {
        Self::name_of(&self.groups, gid)
    }

    /// The number of a user given by name or number.
    pub fn uid(&self, user: &str) -> Option<u32> {
        Self::id_of(&self.users, user)
    }

    /// The number of a group given by name or number.
    #[allow(dead_code)]
    pub fn gid(&self, group: &str) -> Option<u32> {
        Self::id_of(&self.groups, group)
    }
}

/// The time zone from `TZ`, else from `/etc/ferrite.conf`, else UTC.
pub fn timezone() -> TimeZone {
    env::var("TZ")
        .ok()
        .and_then(|name| TimeZone::find(name.trim_start_matches(':')))
        .or_else(|| {
            let text = fs::read_to_string("/etc/ferrite.conf").ok()?;
            TimeZone::find(Config::parse(&text).get("timezone")?)
        })
        .unwrap_or_default()
}

/// Nanoseconds since 1970.
pub fn now_ns() -> i64 {
    SystemTime::now().unix_nanos()
}

/// A moment in local time, written with a `strftime` pattern.
pub fn local_time(zone: &TimeZone, unix_ns: i64, pattern: &str) -> String {
    zone.to_local_nanos(unix_ns).format(pattern)
}

/// A table with columns as wide as their widest cell.
pub struct Table {
    right: Vec<bool>,
    rows: Vec<Vec<String>>,
}

impl Table {
    /// One entry per column, `true` for right aligned.
    pub fn new(right: &[bool]) -> Table {
        Table {
            right: right.to_vec(),
            rows: Vec::new(),
        }
    }

    /// Add a row. Cells must already be safe to print.
    pub fn row<S: Into<String>>(&mut self, cells: impl IntoIterator<Item = S>) {
        self.rows.push(cells.into_iter().map(Into::into).collect());
    }

    /// Every row as a line, columns separated by two spaces.
    pub fn lines(&self) -> Vec<String> {
        let mut widths = vec![0; self.right.len()];
        for row in &self.rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(str_width(cell));
            }
        }
        self.rows
            .iter()
            .map(|row| {
                let mut line = String::new();
                for (i, cell) in row.iter().take(widths.len()).enumerate() {
                    if i > 0 {
                        line.push_str("  ");
                    }
                    let fill = widths[i] - str_width(cell);
                    if self.right[i] {
                        line.extend(core::iter::repeat_n(' ', fill));
                        line.push_str(cell);
                    } else {
                        line.push_str(cell);
                        line.extend(core::iter::repeat_n(' ', fill));
                    }
                }
                line.trim_end().to_string()
            })
            .collect()
    }

    /// Print all rows.
    pub fn print(&self) {
        for line in self.lines() {
            println!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences_do_not_survive() {
        assert_eq!(
            sanitize("a\x1b[2Jb\r\n\u{9b}31m\u{202e}z"),
            "a?[2Jb???31m?z"
        );
        let mut f = TerminalFilter::default();
        assert_eq!(f.push(b"ok\r\n\ttab\x1b]0;x\x07"), "ok\n\ttab?]0;x?");
        // A character split between two reads is put together again.
        let euro = "\u{20ac}".as_bytes();
        assert_eq!(f.push(&euro[..1]), "");
        assert_eq!(f.push(&euro[1..]), "\u{20ac}");
        // A C1 control written as UTF-8 is a control too.
        assert_eq!(f.push("\u{9b}".as_bytes()), "?");
        assert_eq!(f.push(&[0xff, b'a', 0xc3]), "\u{fffd}a");
        assert_eq!(f.finish(), "\u{fffd}");
    }

    #[test]
    fn accounts_give_names_and_numbers() {
        let a = Accounts::from_text(
            "root:x:0:0:root:/root:/bin/sh\nbad line\nzed:x:1000:1000::/home/zed:/bin/sh\n",
            "video:x:44:zed\n",
        );
        assert_eq!(a.user(1000), "zed");
        assert_eq!(a.user(5), "5");
        assert_eq!(a.uid("zed"), Some(1000));
        assert_eq!(a.uid("123"), Some(123));
        assert_eq!(a.uid("nobody-here"), None);
        assert_eq!(a.gid("video"), Some(44));
        assert_eq!(a.group(44), "video");
    }

    #[test]
    fn tables_line_up() {
        let mut t = Table::new(&[true, false, false]);
        t.row(["PID", "NAME", "X"]);
        t.row(["7", "a long name", ""]);
        assert_eq!(t.lines(), ["PID  NAME         X", "  7  a long name"]);
    }
}
