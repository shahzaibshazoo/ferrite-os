//! `rm`, `mkdir`, `rmdir`, `touch` and `ln`.

use fe_ulib::fs::{self, Metadata, OpenOptions, Permissions};
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_ulib::{Errno, process, term};
use fe_util::args::Command;
use fe_util::datetime::{self, Date, DateTime, Time};

use crate::util::{
    base_name, confirm, join, kind_name, list_dir, may_access, now_nanos, options, put, quote,
    same_file, time_zone, usage, warn,
};

struct Remover {
    force: bool,
    recursive: bool,
    empty_dirs: bool,
    ask: bool,
    ask_protected: bool,
    verbose: bool,
    failed: bool,
}

impl Remover {
    fn fail(&mut self, p: &str, e: Errno) {
        warn!("rm", "cannot remove {}: {e}", quote(p));
        self.failed = true;
    }

    fn gone(&self, p: &str, dir: bool) {
        if self.verbose {
            let what = if dir {
                "removed directory "
            } else {
                "removed "
            };
            put(format!("{what}{}\n", quote(p)).as_bytes());
        }
    }

    /// Whether the user agrees to remove this.
    fn agreed(&self, p: &str, meta: &Metadata) -> bool {
        let protected = self.ask_protected && !meta.is_symlink() && !may_access(meta, 2);
        if !self.ask && !protected {
            return true;
        }
        let state = if protected { "write-protected " } else { "" };
        confirm(
            "rm",
            format_args!("remove {state}{} {}?", kind_name(meta), quote(p)),
        )
    }

    /// True if the file is gone afterwards.
    fn remove(&mut self, p: &str) -> bool {
        let meta = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(Errno::ENOENT) if self.force => return true,
            Err(e) => {
                self.fail(p, e);
                return false;
            }
        };
        if !meta.is_dir() {
            if !self.agreed(p, &meta) {
                return false;
            }
            return match fs::remove_file(p) {
                Ok(()) => {
                    self.gone(p, false);
                    true
                }
                Err(Errno::ENOENT) if self.force => true,
                Err(e) => {
                    self.fail(p, e);
                    false
                }
            };
        }
        if !self.recursive && !self.empty_dirs {
            self.fail(p, Errno::EISDIR);
            return false;
        }
        let mut emptied = true;
        if self.recursive {
            let mut broken = false;
            let names = match list_dir("rm", p, &mut broken) {
                Ok(n) => n,
                Err(e) => {
                    // An empty directory can go even if it cannot be read.
                    if fs::remove_dir(p).is_ok() {
                        self.gone(p, true);
                        return true;
                    }
                    self.fail(p, e);
                    return false;
                }
            };
            self.failed |= broken;
            emptied = !broken;
            if self.ask
                && !names.is_empty()
                && !confirm("rm", format_args!("descend into directory {}?", quote(p)))
            {
                return false;
            }
            for name in names {
                emptied &= self.remove(&join(p, &name));
            }
        }
        // What is left was refused or failed, and that has been said.
        if !emptied || !self.agreed(p, &meta) {
            return false;
        }
        match fs::remove_dir(p) {
            Ok(()) => {
                self.gone(p, true);
                true
            }
            Err(e) => {
                self.fail(p, e);
                false
            }
        }
    }

    fn operand(&mut self, p: &str) {
        let last = p.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        if self.recursive && matches!(last, "." | "..") {
            warn!(
                "rm",
                "refusing to remove '.' or '..' directory: skipping {}",
                quote(p)
            );
            self.failed = true;
            return;
        }
        // `link/` names what the link points to. Emptying that through the
        // link is never what was meant.
        let trimmed = p.trim_end_matches('/');
        if trimmed != p
            && !trimmed.is_empty()
            && fs::symlink_metadata(trimmed).is_ok_and(|m| m.is_symlink())
        {
            return self.fail(p, Errno::ENOTDIR);
        }
        if let (Ok(meta), Ok(root)) = (fs::symlink_metadata(p), fs::metadata("/"))
            && same_file(&meta, &root)
        {
            warn!(
                "rm",
                "it is dangerous to operate recursively on {}",
                quote(p)
            );
            self.failed = true;
            return;
        }
        self.remove(p);
    }
}

/// The `rm` command.
pub fn rm(args: &[String]) -> i32 {
    let command = Command::new("rm")
        .about("Remove files and directories. The root directory is always refused.")
        .flag('f', "force", "Ignore missing files and never ask")
        .flag('i', "interactive", "Ask before every removal")
        .flag('I', "", "Ask once before removing many files or a tree")
        .flag('r', "recursive", "Remove directories and what is in them")
        .flag('R', "", "The same as -r")
        .flag('d', "dir", "Remove empty directories")
        .flag('v', "verbose", "Say what is removed")
        .positional("FILE", "What to remove", 0, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let last = matches.last_of(&["force", "interactive", "I"]);
    let force = matches.flag("force");
    let operands = matches.positionals();
    if operands.is_empty() {
        return if force {
            0
        } else {
            usage("rm", "missing operand")
        };
    }
    let mut remover = Remover {
        force,
        recursive: matches.flag("recursive") || matches.flag("R"),
        empty_dirs: matches.flag("dir"),
        ask: last == Some("interactive"),
        ask_protected: last != Some("force") && term::is_terminal(&0) && process::getuid() != 0,
        verbose: matches.flag("verbose"),
        failed: false,
    };
    if last == Some("I")
        && (operands.len() > 3 || remover.recursive)
        && !confirm(
            "rm",
            format_args!(
                "remove {} argument{}{}?",
                operands.len(),
                if operands.len() == 1 { "" } else { "s" },
                if remover.recursive {
                    " recursively"
                } else {
                    ""
                }
            ),
        )
    {
        return 0;
    }
    for p in operands {
        remover.operand(p);
    }
    i32::from(remover.failed)
}

/// The `mkdir` command.
pub fn mkdir(args: &[String]) -> i32 {
    let command = Command::new("mkdir")
        .about("Create directories.")
        .flag(
            'p',
            "parents",
            "Create missing parents and accept what exists",
        )
        .flag('v', "verbose", "Say what is created")
        .option('m', "mode", "MODE", "Permissions of the new directory")
        .positional("DIR", "Directories to create", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let mode = match matches.value("mode") {
        None => None,
        Some(text) => match crate::cmd::perm::Mode::parse(text) {
            Some(mode) => Some(mode.apply(0o777, true)),
            None => return usage("mkdir", format_args!("invalid mode {}", quote(text))),
        },
    };
    let parents = matches.flag("parents");
    let verbose = matches.flag("verbose");
    let mut failed = false;
    for dir in matches.positionals() {
        // The ancestors of the operand, the operand itself coming last.
        let mut steps: Vec<&str> = Vec::new();
        if parents {
            let trimmed = dir.trim_end_matches('/');
            for (at, _) in trimmed.match_indices('/') {
                if at > 0 && !trimmed[..at].ends_with('/') {
                    steps.push(&trimmed[..at]);
                }
            }
        }
        steps.push(dir);
        let last = steps.len() - 1;
        for (i, step) in steps.iter().enumerate() {
            match fs::create_dir(step) {
                Ok(()) => {
                    if verbose {
                        put(format!("mkdir: created directory {}\n", quote(step)).as_bytes());
                    }
                    if i == last
                        && let Some(mode) = mode
                        && let Err(e) = fs::set_permissions(step, Permissions::from_mode(mode))
                    {
                        warn!("mkdir", "cannot set mode of {}: {e}", quote(step));
                        failed = true;
                    }
                }
                Err(e) => {
                    // With -p an existing directory is what was asked for.
                    if parents && fs::metadata(step).is_ok_and(|m| m.is_dir()) {
                        continue;
                    }
                    warn!("mkdir", "cannot create directory {}: {e}", quote(step));
                    failed = true;
                    break;
                }
            }
        }
    }
    i32::from(failed)
}

/// The `rmdir` command.
pub fn rmdir(args: &[String]) -> i32 {
    let command = Command::new("rmdir")
        .about("Remove empty directories.")
        .flag(
            'p',
            "parents",
            "Remove the parents too, as far as they are empty",
        )
        .flag('v', "verbose", "Say what is removed")
        .flag(
            None,
            "ignore-fail-on-non-empty",
            "Do not complain about directories that are not empty",
        )
        .positional("DIR", "Directories to remove", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let quiet = matches.flag("ignore-fail-on-non-empty");
    let mut failed = false;
    for dir in matches.positionals() {
        let mut at = dir.as_str();
        loop {
            if matches.flag("verbose") {
                put(format!("rmdir: removing directory, {}\n", quote(at)).as_bytes());
            }
            if let Err(e) = fs::remove_dir(at) {
                if !(quiet && e == Errno::ENOTEMPTY) {
                    warn!("rmdir", "failed to remove {}: {e}", quote(at));
                    failed = true;
                }
                break;
            }
            if !matches.flag("parents") {
                break;
            }
            match at.trim_end_matches('/').rfind('/') {
                Some(slash) if slash > 0 => at = at[..slash].trim_end_matches('/'),
                _ => break,
            }
        }
    }
    i32::from(failed)
}

/// `[[CC]YY]MMDDhhmm[.ss]` of `touch -t`.
fn stamp(text: &str, this_year: i32) -> Option<DateTime> {
    let (main, seconds) = match text.split_once('.') {
        Some((main, s)) if s.len() == 2 => (main, s.parse().ok()?),
        Some(_) => return None,
        None => (text, 0),
    };
    if !main.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let pair = |at: usize| -> Option<u8> { main.get(at..at + 2)?.parse().ok() };
    let (year, rest) = match main.len() {
        8 => (this_year, 0),
        10 => {
            let y = i32::from(pair(0)?);
            (if y < 69 { 2000 + y } else { 1900 + y }, 2)
        }
        12 => (main.get(..4)?.parse().ok()?, 4),
        _ => return None,
    };
    let date = Date::new(year, pair(rest)?, pair(rest + 2)?)?;
    let time = Time::new(pair(rest + 4)?, pair(rest + 6)?, seconds)?;
    Some(DateTime { date, time })
}

/// The `touch` command.
pub fn touch(args: &[String]) -> i32 {
    let command = Command::new("touch")
        .about("Set the times of files to now, creating those that do not exist.")
        .flag('a', "", "Change only the time of last access")
        .flag('m', "", "Change only the time of last modification")
        .flag('c', "no-create", "Do not create files")
        .option('d', "date", "STRING", "Use this date instead of now")
        .option('r', "reference", "FILE", "Use the times of FILE")
        .option('t', "", "STAMP", "Use [[CC]YY]MMDDhhmm[.ss]")
        .positional("FILE", "Files to touch", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let zone = time_zone();
    let now = now_nanos();
    let (mut atime, mut mtime) = (now, now);
    if let Some(file) = matches.value("reference") {
        match fs::metadata(file) {
            Ok(m) => (atime, mtime) = (m.stat().atime, m.stat().mtime),
            Err(e) => {
                warn!("touch", "failed to get attributes of {}: {e}", quote(file));
                return 1;
            }
        }
    }
    if let Some(text) = matches.value("date") {
        match crate::cmd::date::parse_date(text, &zone, now) {
            Some(t) => (atime, mtime) = (t, t),
            None => return usage("touch", format_args!("invalid date {}", quote(text))),
        }
    }
    if let Some(text) = matches.value("t") {
        let year = zone.to_local_nanos(now).datetime.date.year();
        let parsed = stamp(text, year).and_then(|d: datetime::DateTime| {
            let secs = zone.local_to_utc(d).resolve();
            secs.checked_mul(datetime::NANOS_PER_SECOND)
        });
        match parsed {
            Some(t) => (atime, mtime) = (t, t),
            None => return usage("touch", format_args!("invalid date format {}", quote(text))),
        }
    }
    let only_access = matches.flag("a") && !matches.flag("m");
    let only_change = matches.flag("m") && !matches.flag("a");
    let mut failed = false;
    for file in matches.positionals() {
        if !fs::exists(file) {
            if matches.flag("no-create") {
                continue;
            }
            let made = OpenOptions::new().write(true).create(true).open(file);
            if let Err(e) = made {
                warn!("touch", "cannot touch {}: {e}", quote(file));
                failed = true;
                continue;
            }
        }
        let set = fs::set_times(
            file,
            (!only_change).then(|| SystemTime::from_unix_nanos(atime)),
            (!only_access).then(|| SystemTime::from_unix_nanos(mtime)),
        );
        if let Err(e) = set {
            warn!("touch", "setting times of {}: {e}", quote(file));
            failed = true;
        }
    }
    i32::from(failed)
}

/// The `ln` command.
pub fn ln(args: &[String]) -> i32 {
    let command = Command::new("ln")
        .about("Make links to files.")
        .usage("[OPTION]... TARGET... [LINK_NAME]")
        .flag('s', "symbolic", "Make symbolic links instead of hard links")
        .flag('f', "force", "Replace existing files")
        .flag(
            'n',
            "no-dereference",
            "Treat a link to a directory as a file",
        )
        .flag('v', "verbose", "Say what is linked")
        .flag('T', "no-target-directory", "Treat LINK_NAME as a file name")
        .option('t', "target-directory", "DIR", "Make the links in DIR")
        .positional("TARGET", "What the links point to", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let symbolic = matches.flag("symbolic");
    let mut targets = matches.positionals().to_vec();
    let no_target = matches.flag("no-target-directory");
    let is_dir = |p: &str| {
        let meta = if matches.flag("no-dereference") {
            fs::symlink_metadata(p)
        } else {
            fs::metadata(p)
        };
        meta.is_ok_and(|m| m.is_dir())
    };
    let mut links: Vec<(String, String)> = Vec::new();
    let into = match matches.value("target-directory") {
        Some(dir) => Some(String::from(dir)),
        None if targets.len() == 1 => Some(String::from(".")),
        None => {
            let last = targets.pop().unwrap_or_default();
            if !no_target && is_dir(&last) {
                Some(last)
            } else if targets.len() == 1 {
                links.push((targets.remove(0), last));
                None
            } else {
                warn!("ln", "target {} is not a directory", quote(&last));
                return 1;
            }
        }
    };
    if let Some(dir) = into {
        for target in targets {
            let Some(name) = base_name(&target) else {
                warn!("ln", "cannot link to {}", quote(&target));
                return 1;
            };
            let link = if dir == "." {
                String::from(name)
            } else {
                join(&dir, name)
            };
            links.push((target, link));
        }
    }
    let mut failed = false;
    for (target, link) in links {
        if !symbolic {
            match fs::symlink_metadata(&target) {
                Ok(m) if m.is_dir() => {
                    warn!(
                        "ln",
                        "{}: hard link not allowed for directory",
                        quote(&target)
                    );
                    failed = true;
                    continue;
                }
                Ok(_) => {}
                Err(e) => {
                    warn!("ln", "failed to access {}: {e}", quote(&target));
                    failed = true;
                    continue;
                }
            }
        }
        if matches.flag("force")
            && let Ok(there) = fs::symlink_metadata(&link)
        {
            // Removing the only name of the target would lose it.
            if fs::symlink_metadata(&target).is_ok_and(|t| same_file(&t, &there))
                && (!symbolic || !there.is_symlink())
                && (there.nlink() == 1 || base_name(&target) == base_name(&link))
            {
                warn!(
                    "ln",
                    "{} and {} are the same file",
                    quote(&target),
                    quote(&link)
                );
                failed = true;
                continue;
            }
            if !there.is_dir()
                && let Err(e) = fs::remove_file(&link)
            {
                warn!("ln", "cannot remove {}: {e}", quote(&link));
                failed = true;
                continue;
            }
        }
        let made = if symbolic {
            fs::symlink(&target, &link)
        } else {
            fs::hard_link(&target, &link)
        };
        match made {
            Ok(()) => {
                if matches.flag("verbose") {
                    let arrow = if symbolic { "->" } else { "=>" };
                    put(format!("{} {arrow} {}\n", quote(&link), quote(&target)).as_bytes());
                }
            }
            Err(e) => {
                let kind = if symbolic {
                    "symbolic link"
                } else {
                    "hard link"
                };
                warn!("ln", "failed to create {kind} {}: {e}", quote(&link));
                failed = true;
            }
        }
    }
    i32::from(failed)
}
