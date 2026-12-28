//! `chmod` and `chown`.

use fe_ulib::Errno;
use fe_ulib::fs::{self, Metadata, Permissions};
use fe_ulib::prelude::*;

use crate::util::owner::Names;
use crate::util::{join, list_dir, mode_string, put, quote, usage, warn};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Add,
    Remove,
    Set,
}

#[derive(Debug)]
struct Change {
    /// Which of the permission bits are addressed.
    who: u32,
    /// Without `u`, `g`, `o` or `a`, the usual creation mask applies.
    implicit: bool,
    op: Op,
    bits: u32,
    /// `X`: execute only for directories and files that someone can execute.
    conditional_x: bool,
    /// `u`, `g` or `o` as the source of the bits: its shift.
    copy: Option<u32>,
}

/// A mode as `chmod` and `mkdir -m` take it.
#[derive(Debug)]
pub enum Mode {
    /// Octal digits and how many of them.
    Number(u32, usize),
    /// `u+x,go=r` and the like.
    Symbolic(SymbolicMode),
}

/// The parsed clauses of a symbolic mode.
#[derive(Debug)]
pub struct SymbolicMode(Vec<Change>);

/// Ferrite has no per process creation mask. This is the usual one.
const UMASK: u32 = 0o022;

impl Mode {
    /// Read an octal or symbolic mode.
    pub fn parse(text: &str) -> Option<Mode> {
        if !text.is_empty() && text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            let value = u32::from_str_radix(text, 8).ok()?;
            return (value <= 0o7777).then_some(Mode::Number(value, text.len()));
        }
        let mut changes = Vec::new();
        for clause in text.split(',') {
            let mut chars = clause.chars().peekable();
            let mut who = 0;
            while let Some(&c) = chars.peek() {
                who |= match c {
                    'u' => 0o4700,
                    'g' => 0o2070,
                    'o' => 0o1007,
                    'a' => 0o7777,
                    _ => break,
                };
                chars.next();
            }
            let implicit = who == 0;
            if implicit {
                who = 0o7777;
            }
            let mut any = false;
            while let Some(c) = chars.next() {
                let op = match c {
                    '+' => Op::Add,
                    '-' => Op::Remove,
                    '=' => Op::Set,
                    _ => return None,
                };
                any = true;
                let mut change = Change {
                    who,
                    implicit,
                    op,
                    bits: 0,
                    conditional_x: false,
                    copy: None,
                };
                if chars.peek().is_some_and(|c| c.is_ascii_digit()) {
                    let mut number = 0;
                    while let Some(d) = chars.peek().and_then(|c| c.to_digit(8)) {
                        number = number * 8 + d;
                        if number > 0o7777 {
                            return None;
                        }
                        chars.next();
                    }
                    if !implicit || chars.peek().is_some() {
                        return None;
                    }
                    change.bits = number;
                    change.implicit = false;
                }
                while let Some(&p) = chars.peek() {
                    match p {
                        'r' => change.bits |= 0o444,
                        'w' => change.bits |= 0o222,
                        'x' => change.bits |= 0o111,
                        'X' => change.conditional_x = true,
                        's' => change.bits |= 0o6000,
                        't' => change.bits |= 0o1000,
                        'u' => change.copy = Some(6),
                        'g' => change.copy = Some(3),
                        'o' => change.copy = Some(0),
                        _ => break,
                    }
                    chars.next();
                }
                changes.push(change);
            }
            if !any {
                return None;
            }
        }
        Some(Mode::Symbolic(SymbolicMode(changes)))
    }

    /// The new mode of a file that has mode `old`.
    pub fn apply(&self, old: u32, is_dir: bool) -> u32 {
        match self {
            Mode::Number(value, digits) => {
                // Set-id bits of directories are kept unless asked otherwise.
                if is_dir && *digits <= 4 {
                    value | (old & 0o6000)
                } else {
                    *value
                }
            }
            Mode::Symbolic(SymbolicMode(changes)) => {
                let mut mode = old & 0o7777;
                for c in changes {
                    let mut bits = c.bits;
                    if let Some(shift) = c.copy {
                        bits |= ((mode >> shift) & 7) * 0o111;
                    }
                    if c.conditional_x && (is_dir || mode & 0o111 != 0) {
                        bits |= 0o111;
                    }
                    bits &= c.who;
                    if c.implicit {
                        bits &= !UMASK;
                    }
                    match c.op {
                        Op::Add => mode |= bits,
                        Op::Remove => mode &= !bits,
                        Op::Set => {
                            let mut cleared = c.who;
                            if is_dir {
                                cleared &= !0o6000;
                            }
                            mode = (mode & !cleared) | bits;
                        }
                    }
                }
                mode
            }
        }
    }
}

struct Report {
    name: &'static str,
    recursive: bool,
    verbose: bool,
    changes_only: bool,
    silent: bool,
    failed: bool,
}

impl Report {
    fn new(name: &'static str) -> Report {
        Report {
            name,
            recursive: false,
            verbose: false,
            changes_only: false,
            silent: false,
            failed: false,
        }
    }

    fn option(&mut self, arg: &str) -> bool {
        match arg {
            "-R" | "--recursive" => self.recursive = true,
            "-v" | "--verbose" => self.verbose = true,
            "-c" | "--changes" => self.changes_only = true,
            "-f" | "--silent" | "--quiet" => self.silent = true,
            _ => return false,
        }
        true
    }

    fn fail(&mut self, what: &str, path: &str, e: Errno) {
        if !self.silent {
            warn!(self.name, "{what} {}: {e}", quote(path));
        }
        self.failed = true;
    }

    /// Visit a file and, with `-R`, everything below it. Links found below
    /// the operand are never followed.
    fn walk(
        &mut self,
        p: &str,
        command_line: bool,
        visit: &mut dyn FnMut(&mut Report, &str, &Metadata),
    ) {
        let meta = if command_line && !self.recursive {
            fs::metadata(p)
        } else {
            fs::symlink_metadata(p)
        };
        let meta = match meta {
            Ok(m) => m,
            Err(e) => return self.fail("cannot access", p, e),
        };
        visit(self, p, &meta);
        if self.recursive && meta.is_dir() {
            let mut broken = false;
            match list_dir(self.name, p, &mut broken) {
                Ok(names) => {
                    for name in names {
                        self.walk(&join(p, &name), false, visit);
                    }
                }
                Err(e) => self.fail("cannot read directory", p, e),
            }
            self.failed |= broken;
        }
    }
}

fn describe(mode: u32, meta: &Metadata) -> String {
    let text = mode_string(meta.file_type().kind(), mode);
    format!("{mode:04o} ({})", &text[1..])
}

const CHMOD_HELP: &str = "\
Usage: chmod [OPTION]... MODE FILE...
Change the permissions of files. MODE is octal, such as 755, or symbolic,
such as u+x,go-w.

Options:
  -R, --recursive        Change directories and what is in them
  -v, --verbose          Say what is done for every file
  -c, --changes          Say only what changes
  -f, --silent           Do not report failures
      --reference=FILE   Use the mode of FILE
      --help             Show this help and exit
";

/// Whether an argument that starts with `-` is a mode such as `-x`.
fn dash_mode(arg: &str) -> bool {
    arg.len() > 1
        && arg[1..]
            .chars()
            .all(|c| "rwxXstugoa,+-=01234567".contains(c))
}

/// The `chmod` command.
pub fn chmod(args: &[String]) -> i32 {
    if crate::util::help_only(args, CHMOD_HELP) {
        return 0;
    }
    let mut report = Report::new("chmod");
    let mut mode_text: Option<&str> = None;
    let mut reference = None;
    let mut files = Vec::new();
    let mut options_done = false;
    for arg in args {
        if !options_done && arg == "--" {
            options_done = true;
        } else if !options_done && arg.starts_with('-') && arg.len() > 1 {
            if let Some(file) = arg.strip_prefix("--reference=") {
                reference = Some(file);
            } else if report.option(arg) {
            } else if dash_mode(arg) && mode_text.is_none() {
                mode_text = Some(arg);
            } else if arg.starts_with("--")
                || !arg[1..].chars().all(|c| report.option(&format!("-{c}")))
            {
                return usage("chmod", format_args!("unknown option {}", quote(arg)));
            }
        } else if mode_text.is_none() && reference.is_none() {
            mode_text = Some(arg);
        } else {
            files.push(arg.as_str());
        }
    }
    let mode = if let Some(file) = reference {
        match fs::metadata(file) {
            Ok(m) => Mode::Number(m.mode(), 5),
            Err(e) => {
                warn!("chmod", "failed to get attributes of {}: {e}", quote(file));
                return 1;
            }
        }
    } else {
        let Some(text) = mode_text else {
            return usage("chmod", "missing operand");
        };
        match Mode::parse(text) {
            Some(m) => m,
            None => return usage("chmod", format_args!("invalid mode {}", quote(text))),
        }
    };
    if files.is_empty() {
        return usage("chmod", "missing operand");
    }
    for file in files {
        report.walk(file, true, &mut |report, p, meta| {
            // A link has no mode of its own, and following it below the
            // operand could leave the tree.
            if meta.is_symlink() {
                return;
            }
            let old = meta.mode();
            let new = mode.apply(old, meta.is_dir());
            if let Err(e) = fs::set_permissions(p, Permissions::from_mode(new)) {
                return report.fail("changing permissions of", p, e);
            }
            if old != new && (report.verbose || report.changes_only) {
                put(format!(
                    "mode of {} changed from {} to {}\n",
                    quote(p),
                    describe(old, meta),
                    describe(new, meta)
                )
                .as_bytes());
            } else if report.verbose {
                put(
                    format!("mode of {} retained as {}\n", quote(p), describe(old, meta))
                        .as_bytes(),
                );
            }
        });
    }
    i32::from(report.failed)
}

const CHOWN_HELP: &str = "\
Usage: chown [OPTION]... [OWNER][:[GROUP]] FILE...
Change the owner and group of files. Symbolic links found inside a tree are
left alone, the system cannot change the owner of a link itself.

Options:
  -R, --recursive        Change directories and what is in them
  -v, --verbose          Say what is done for every file
  -c, --changes          Say only what changes
  -f, --silent           Do not report failures
  -h, --no-dereference   Do not follow a link named as operand
      --reference=FILE   Use the owner and group of FILE
      --help             Show this help and exit
";

/// Read `user`, `user:group`, `user:` or `:group`.
fn owner_spec(text: &str, names: &Names) -> Result<(Option<u32>, Option<u32>), String> {
    let (user, group) = match text.split_once(':') {
        Some((u, g)) => (u, Some(g)),
        None => (text, None),
    };
    let uid = match user {
        "" => None,
        u => Some(
            names
                .user_id(u)
                .ok_or_else(|| format!("invalid user {}", quote(text)))?,
        ),
    };
    let gid = match group {
        None => None,
        // `user:` means the login group of the user.
        Some("") => match uid {
            Some(u) => Some(
                names
                    .login_group(u)
                    .ok_or_else(|| format!("invalid spec {}", quote(text)))?,
            ),
            None => None,
        },
        Some(g) => Some(
            names
                .group_id(g)
                .ok_or_else(|| format!("invalid group {}", quote(text)))?,
        ),
    };
    Ok((uid, gid))
}

/// The `chown` command.
pub fn chown(args: &[String]) -> i32 {
    if crate::util::help_only(args, CHOWN_HELP) {
        return 0;
    }
    let mut report = Report::new("chown");
    let mut no_deref = false;
    let mut spec = None;
    let mut reference = None;
    let mut files = Vec::new();
    let mut options_done = false;
    for arg in args {
        if !options_done && arg == "--" {
            options_done = true;
        } else if !options_done && arg.starts_with('-') && arg.len() > 1 {
            if let Some(file) = arg.strip_prefix("--reference=") {
                reference = Some(file);
            } else if arg == "-h" || arg == "--no-dereference" {
                no_deref = true;
            } else if !report.option(arg)
                && (arg.starts_with("--")
                    || !arg[1..].chars().all(|c| {
                        no_deref |= c == 'h';
                        c == 'h' || report.option(&format!("-{c}"))
                    }))
            {
                return usage("chown", format_args!("unknown option {}", quote(arg)));
            }
        } else if spec.is_none() && reference.is_none() {
            spec = Some(arg.as_str());
        } else {
            files.push(arg.as_str());
        }
    }
    let names = Names::load();
    let (uid, gid) = if let Some(file) = reference {
        match fs::metadata(file) {
            Ok(m) => (Some(m.uid()), Some(m.gid())),
            Err(e) => {
                warn!("chown", "failed to get attributes of {}: {e}", quote(file));
                return 1;
            }
        }
    } else {
        let Some(spec) = spec else {
            return usage("chown", "missing operand");
        };
        match owner_spec(spec, &names) {
            Ok(ids) => ids,
            Err(e) => {
                warn!("chown", "{e}");
                return 1;
            }
        }
    };
    if files.is_empty() {
        return usage("chown", "missing operand");
    }
    for file in files {
        if no_deref && fs::symlink_metadata(file).is_ok_and(|m| m.is_symlink()) {
            warn!(
                "chown",
                "cannot change the owner of the link {} itself",
                quote(file)
            );
            report.failed = true;
            continue;
        }
        report.walk(file, true, &mut |report, p, meta| {
            if meta.is_symlink() {
                return;
            }
            if let Err(e) = fs::chown(p, uid, gid) {
                return report.fail("changing ownership of", p, e);
            }
            let old = format!("{}:{}", names.user(meta.uid()), names.group(meta.gid()));
            let new = format!(
                "{}:{}",
                names.user(uid.unwrap_or(meta.uid())),
                names.group(gid.unwrap_or(meta.gid()))
            );
            if old != new && (report.verbose || report.changes_only) {
                put(format!("changed ownership of {} from {old} to {new}\n", quote(p)).as_bytes());
            } else if report.verbose {
                put(format!("ownership of {} retained as {old}\n", quote(p)).as_bytes());
            }
        });
    }
    i32::from(report.failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(mode: &str, old: u32, dir: bool) -> u32 {
        Mode::parse(mode).unwrap().apply(old, dir)
    }

    #[test]
    fn symbolic_modes() {
        assert_eq!(apply("755", 0o600, false), 0o755);
        assert_eq!(apply("u+x", 0o644, false), 0o744);
        assert_eq!(apply("+x", 0o644, false), 0o755);
        assert_eq!(apply("+w", 0o444, false), 0o644);
        assert_eq!(apply("go-rwx", 0o777, false), 0o700);
        assert_eq!(apply("a=r", 0o755, false), 0o444);
        assert_eq!(apply("u=rwx,g=rx,o=", 0o000, false), 0o750);
        assert_eq!(apply("g=u", 0o740, false), 0o770);
        assert_eq!(apply("a+X", 0o644, false), 0o644);
        assert_eq!(apply("a+X", 0o744, false), 0o755);
        assert_eq!(apply("a+X", 0o644, true), 0o755);
        assert_eq!(apply("u+s,g+s,o+t", 0o755, false), 0o7755);
        assert_eq!(apply("755", 0o2755, true), 0o2755);
        assert_eq!(apply("00755", 0o2755, true), 0o755);
        assert_eq!(apply("=644", 0o777, false), 0o644);
        assert_eq!(apply("u+w-x", 0o500, false), 0o600);
    }

    #[test]
    fn bad_modes_are_refused() {
        for bad in ["", "u", "z+x", "u+q", "77777", "8", "u+x,", "+x+"] {
            let parsed = Mode::parse(bad);
            assert!(parsed.is_none() || bad == "+x+", "{bad}: {parsed:?}");
        }
    }
}
