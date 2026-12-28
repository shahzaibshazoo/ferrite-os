//! `cp` and `mv`.

use alloc::collections::BTreeMap;
use alloc::vec;

use fe_ulib::abi::fs::FileType;
use fe_ulib::fs::{self, File, Metadata, OpenOptions, Permissions};
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_ulib::{Errno, Result, path, process, term};
use fe_util::args::{Command, Matches};

use crate::util::input::{BLOCK, fill};
use crate::util::{
    base_name, confirm, join, list_dir, may_access, options, put, quote, same_file, usage, warn,
};

/// What to do with a destination that exists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Overwrite {
    Yes,
    Ask,
    Never,
}

/// Whether a symbolic link is copied or what it points to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Follow {
    Always,
    Never,
    CommandLine,
}

struct Copier {
    name: &'static str,
    recursive: bool,
    preserve: bool,
    force: bool,
    overwrite: Overwrite,
    update: bool,
    verbose: bool,
    follow: Follow,
    keep_links: bool,
    failed: bool,
    /// Files with several names that have been copied already.
    links: BTreeMap<(u32, u64), String>,
    /// Directories made by this run, so that a tree is never copied into
    /// itself again and again.
    made: Vec<(u32, u64)>,
}

/// Copy owner, mode and times of `from` to `to`.
fn preserve(name: &str, to: &str, from: &Metadata) -> bool {
    // Only root may give a file away, so a refusal is expected and silent.
    let owned = fs::chown(to, Some(from.uid()), Some(from.gid())).is_ok();
    let mut mode = from.mode();
    if !owned {
        // Set-id bits must not pass to the copy's new owner.
        mode &= !0o6000;
    }
    let mut ok = true;
    if let Err(e) = fs::set_permissions(to, Permissions::from_mode(mode))
        && e != Errno::EOPNOTSUPP
    {
        warn!(name, "preserving permissions for {}: {e}", quote(to));
        ok = false;
    }
    let times = fs::set_times(
        to,
        Some(SystemTime::from_unix_nanos(from.stat().atime)),
        Some(SystemTime::from_unix_nanos(from.stat().mtime)),
    );
    if let Err(e) = times {
        warn!(name, "preserving times for {}: {e}", quote(to));
        ok = false;
    }
    ok
}

/// Move the bytes of an open file into another.
fn pour(from: &mut File, to: &mut File) -> core::result::Result<(), (bool, Errno)> {
    let mut buf = vec![0; BLOCK];
    loop {
        let n = fill(from, &mut buf).map_err(|e| (true, e))?;
        if n == 0 {
            return Ok(());
        }
        to.write_all(&buf[..n]).map_err(|e| (false, e))?;
    }
}

/// The absolute path a new file would get: its directory resolved, its name
/// kept.
fn resolved_new(p: &str) -> Result<String> {
    match fs::canonicalize(p) {
        Ok(full) => Ok(full),
        Err(Errno::ENOENT) => {
            let up = fs::canonicalize(crate::util::dir_name(p))?;
            Ok(join(&up, base_name(p).ok_or(Errno::ENOENT)?))
        }
        Err(e) => Err(e),
    }
}

/// Whether `inner` is `outer` or lies below it.
pub(crate) fn lies_within(inner: &str, outer: &str) -> bool {
    match (resolved_new(inner), resolved_new(outer)) {
        (Ok(a), Ok(b)) => {
            a == b || b == "/" || a.strip_prefix(&b).is_some_and(|r| r.starts_with('/'))
        }
        _ => false,
    }
}

impl Copier {
    fn fail(&mut self, message: core::fmt::Arguments<'_>) {
        crate::util::warn_args(self.name, message);
        self.failed = true;
    }

    /// Whether an existing destination may be replaced.
    fn may_replace(&mut self, from: &Metadata, to: &str, there: &Metadata) -> bool {
        if self.overwrite == Overwrite::Never {
            return false;
        }
        if self.update && there.stat().mtime >= from.stat().mtime {
            return false;
        }
        if self.overwrite == Overwrite::Ask {
            return confirm(self.name, format_args!("overwrite {}?", quote(to)));
        }
        true
    }

    fn say(&self, from: &str, to: &str) {
        if self.verbose {
            put(format!("{} -> {}\n", quote(from), quote(to)).as_bytes());
        }
    }

    fn copy(&mut self, from: &str, to: &str, command_line: bool) {
        let follow = match self.follow {
            Follow::Always => true,
            Follow::Never => false,
            Follow::CommandLine => command_line,
        };
        let meta = if follow {
            fs::metadata(from)
        } else {
            fs::symlink_metadata(from)
        };
        let meta = match meta {
            Ok(m) => m,
            Err(e) => return self.fail(format_args!("cannot stat {}: {e}", quote(from))),
        };
        if meta.is_dir() {
            return self.copy_dir(from, to, &meta, command_line);
        }
        let there = fs::symlink_metadata(to).ok();
        if let Some(there) = &there {
            // A link that is replaced is judged by itself, a file that is
            // written through a link by what the link points to.
            let target = if meta.is_symlink() {
                Some(*there)
            } else {
                fs::metadata(to).ok()
            };
            if target.is_some_and(|t| same_file(&meta, &t)) {
                return self.fail(format_args!(
                    "{} and {} are the same file",
                    quote(from),
                    quote(to)
                ));
            }
            if target.is_some_and(|t| t.is_dir()) {
                return self.fail(format_args!(
                    "cannot overwrite directory {} with non-directory",
                    quote(to)
                ));
            }
            if !self.may_replace(&meta, to, target.as_ref().unwrap_or(there)) {
                return;
            }
        }
        if self.keep_links && meta.nlink() > 1 {
            let key = (meta.dev(), meta.ino());
            if let Some(first) = self.links.get(&key) {
                let first = first.clone();
                if there.is_some()
                    && let Err(e) = fs::remove_file(to)
                {
                    return self.fail(format_args!("cannot remove {}: {e}", quote(to)));
                }
                match fs::hard_link(&first, to) {
                    Ok(()) => self.say(from, to),
                    Err(e) => self.fail(format_args!("cannot create link {}: {e}", quote(to))),
                }
                return;
            }
            self.links.insert(key, to.into());
        }
        let kind = meta.file_type().kind();
        if kind == FileType::Symlink {
            return self.copy_link(from, to, there.is_some());
        }
        if kind != FileType::File && self.recursive {
            return self.fail(format_args!("cannot copy special file {}", quote(from)));
        }
        self.copy_file(from, to, &meta, there.as_ref());
    }

    fn copy_link(&mut self, from: &str, to: &str, exists: bool) {
        let target = match fs::read_link(from) {
            Ok(t) => t,
            Err(e) => return self.fail(format_args!("cannot read link {}: {e}", quote(from))),
        };
        if exists && let Err(e) = fs::remove_file(to) {
            return self.fail(format_args!("cannot remove {}: {e}", quote(to)));
        }
        match fs::symlink(&target, to) {
            Ok(()) => self.say(from, to),
            Err(e) => self.fail(format_args!(
                "cannot create symbolic link {}: {e}",
                quote(to)
            )),
        }
    }

    fn copy_file(&mut self, from: &str, to: &str, meta: &Metadata, there: Option<&Metadata>) {
        let mut source = match File::open(from) {
            Ok(f) => f,
            Err(e) => {
                return self.fail(format_args!(
                    "cannot open {} for reading: {e}",
                    quote(from)
                ));
            }
        };
        if there.is_some_and(Metadata::is_symlink) && fs::metadata(to).is_err() {
            return self.fail(format_args!(
                "not writing through dangling symlink {}",
                quote(to)
            ));
        }
        let mut how = OpenOptions::new();
        how.write(true)
            .create(true)
            .truncate(true)
            .mode(meta.mode() & 0o777);
        let target = match how.open(to) {
            Err(_) if self.force && there.is_some() => {
                let _ = fs::remove_file(to);
                how.open(to)
            }
            other => other,
        };
        let mut target = match target {
            Ok(f) => f,
            Err(e) => {
                return self.fail(format_args!(
                    "cannot create regular file {}: {e}",
                    quote(to)
                ));
            }
        };
        if let Err((reading, e)) = pour(&mut source, &mut target) {
            let which = if reading { from } else { to };
            let verb = if reading { "reading" } else { "writing" };
            return self.fail(format_args!("error {verb} {}: {e}", quote(which)));
        }
        drop(target);
        if self.preserve && !preserve(self.name, to, meta) {
            self.failed = true;
        }
        self.say(from, to);
    }

    fn copy_dir(&mut self, from: &str, to: &str, meta: &Metadata, command_line: bool) {
        if !self.recursive {
            return self.fail(format_args!(
                "-r not specified; omitting directory {}",
                quote(from)
            ));
        }
        if self.made.contains(&(meta.dev(), meta.ino())) {
            return;
        }
        if command_line && lies_within(to, from) {
            return self.fail(format_args!(
                "cannot copy a directory, {}, into itself, {}",
                quote(from),
                quote(to)
            ));
        }
        let created = match fs::metadata(to) {
            Ok(m) if m.is_dir() => {
                if same_file(&m, meta) {
                    return self.fail(format_args!(
                        "{} and {} are the same file",
                        quote(from),
                        quote(to)
                    ));
                }
                false
            }
            Ok(_) => {
                return self.fail(format_args!(
                    "cannot overwrite non-directory {} with directory",
                    quote(to)
                ));
            }
            Err(_) => {
                if let Err(e) = fs::create_dir(to) {
                    return self.fail(format_args!("cannot create directory {}: {e}", quote(to)));
                }
                // Writable while it is filled, the wanted mode comes after.
                let _ = fs::set_permissions(to, Permissions::from_mode(0o700));
                self.say(from, to);
                true
            }
        };
        if let Ok(m) = fs::metadata(to) {
            self.made.push((m.dev(), m.ino()));
        }
        let mut broken = false;
        match list_dir(self.name, from, &mut broken) {
            Ok(names) => {
                for name in names {
                    self.copy(&join(from, &name), &join(to, &name), false);
                }
            }
            Err(e) => self.fail(format_args!("cannot access {}: {e}", quote(from))),
        }
        self.failed |= broken;
        if self.preserve {
            if !preserve(self.name, to, meta) {
                self.failed = true;
            }
        } else if created
            && let Err(e) = fs::set_permissions(to, Permissions::from_mode(meta.mode() & 0o777))
            && e != Errno::EOPNOTSUPP
        {
            self.fail(format_args!("cannot set mode of {}: {e}", quote(to)));
        }
    }
}

/// Split the operands into sources and the destination of each.
fn pairs(
    name: &str,
    matches: &Matches,
) -> core::result::Result<Vec<(String, String)>, i32> {
    let mut operands: Vec<String> = matches.positionals().to_vec();
    let target = matches.value("target-directory").map(String::from);
    let no_target = matches.flag("no-target-directory");
    let directory = match target {
        Some(d) => Some(d),
        None => {
            if operands.len() < 2 {
                return Err(usage(name, "missing destination file operand"));
            }
            let last = operands.pop().unwrap_or_default();
            if !no_target && fs::metadata(&last).is_ok_and(|m| m.is_dir()) {
                Some(last)
            } else {
                if operands.len() > 1 {
                    if no_target {
                        return Err(usage(name, "extra operand"));
                    }
                    warn!(name, "target {} is not a directory", quote(&last));
                    return Err(1);
                }
                return Ok(vec![(operands.pop().unwrap_or_default(), last)]);
            }
        }
    };
    let directory = directory.unwrap_or_default();
    if !fs::metadata(&directory).is_ok_and(|m| m.is_dir()) {
        warn!(name, "target {} is not a directory", quote(&directory));
        return Err(1);
    }
    if operands.is_empty() {
        return Err(usage(name, "missing file operand"));
    }
    Ok(operands
        .into_iter()
        .map(|source| {
            let to = match base_name(&source) {
                // `cp -r a/. b` copies the contents of `a` into `b`.
                Some("." | "..") | None => directory.clone(),
                Some(n) => join(&directory, n),
            };
            (source, to)
        })
        .collect())
}

/// Which of `-f`, `-i` and `-n` was given last.
fn overwrite(matches: &Matches) -> Overwrite {
    match matches.last_of(&["force", "interactive", "no-clobber"]) {
        Some("interactive") => Overwrite::Ask,
        Some("no-clobber") => Overwrite::Never,
        _ => Overwrite::Yes,
    }
}

/// The `cp` command.
pub fn cp(args: &[String]) -> i32 {
    let command = Command::new("cp")
        .about("Copy files and directories.")
        .usage("[OPTION]... SOURCE... DEST")
        .flag('r', "recursive", "Copy directories and what is in them")
        .flag('R', "", "The same as -r")
        .flag('a', "archive", "Copy everything as it is, the same as -dpr")
        .flag('p', "preserve", "Keep mode, owner and times")
        .flag('d', "", "Copy links as links and keep files with several names")
        .flag('P', "no-dereference", "Never follow symbolic links")
        .flag('L', "dereference", "Always follow symbolic links")
        .flag('H', "", "Follow links named on the command line")
        .flag('f', "force", "Remove a destination that cannot be opened")
        .flag('i', "interactive", "Ask before replacing a file")
        .flag('n', "no-clobber", "Never replace a file")
        .flag('u', "update", "Replace only older files")
        .flag('v', "verbose", "Say what is copied")
        .flag('T', "no-target-directory", "Treat DEST as a file name")
        .option('t', "target-directory", "DIR", "Copy every source into DIR")
        .positional("FILE", "Sources and destination", 0, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let archive = matches.flag("archive");
    let recursive = archive || matches.flag("recursive") || matches.flag("R");
    let follow = match matches.last_of(&["dereference", "no-dereference", "d", "H", "archive"]) {
        Some("dereference") => Follow::Always,
        Some("H") => Follow::CommandLine,
        Some(_) => Follow::Never,
        None if recursive => Follow::Never,
        None => Follow::Always,
    };
    let mut copier = Copier {
        name: "cp",
        recursive,
        preserve: archive || matches.flag("preserve"),
        force: matches.flag("force"),
        overwrite: overwrite(&matches),
        update: matches.flag("update"),
        verbose: matches.flag("verbose"),
        follow,
        keep_links: archive || matches.flag("d"),
        failed: false,
        links: BTreeMap::new(),
        made: Vec::new(),
    };
    let pairs = match pairs("cp", &matches) {
        Ok(p) => p,
        Err(code) => return code,
    };
    for (from, to) in pairs {
        copier.copy(&from, &to, true);
    }
    i32::from(copier.failed)
}

/// Move one file, copying it when the destination is on another file system.
fn move_one(mover: &mut Copier, from: &str, to: &str, ask_protected: bool) {
    let meta = match fs::symlink_metadata(from) {
        Ok(m) => m,
        Err(e) => return mover.fail(format_args!("cannot stat {}: {e}", quote(from))),
    };
    if let Ok(there) = fs::symlink_metadata(to) {
        if same_file(&meta, &there) {
            return mover.fail(format_args!(
                "{} and {} are the same file",
                quote(from),
                quote(to)
            ));
        }
        if meta.is_dir() && !there.is_dir() {
            return mover.fail(format_args!(
                "cannot overwrite non-directory {} with directory",
                quote(to)
            ));
        }
        if !meta.is_dir() && there.is_dir() {
            return mover.fail(format_args!(
                "cannot overwrite directory {} with non-directory",
                quote(to)
            ));
        }
        if !mover.may_replace(&meta, to, &there) {
            return;
        }
        if ask_protected
            && !there.is_symlink()
            && !may_access(&there, 2)
            && !confirm(
                mover.name,
                format_args!(
                    "replace {}, overriding mode {:04o}?",
                    quote(to),
                    there.mode()
                ),
            )
        {
            return;
        }
    }
    if meta.is_dir() && lies_within(to, from) {
        return mover.fail(format_args!(
            "cannot move {} to a subdirectory of itself, {}",
            quote(from),
            quote(to)
        ));
    }
    match fs::rename(from, to) {
        Ok(()) => {
            if mover.verbose {
                put(format!("renamed {} -> {}\n", quote(from), quote(to)).as_bytes());
            }
        }
        Err(Errno::EXDEV) => {
            // A destination is replaced as a whole, never merged into.
            if let Ok(there) = fs::symlink_metadata(to) {
                let gone = if there.is_dir() {
                    fs::remove_dir(to)
                } else {
                    fs::remove_file(to)
                };
                if let Err(e) = gone {
                    return mover.fail(format_args!("cannot remove {}: {e}", quote(to)));
                }
            }
            let before = mover.failed;
            mover.failed = false;
            mover.links.clear();
            mover.copy(from, to, false);
            if !mover.failed {
                // Everything arrived, so the source can go.
                if let Err(e) = fs::remove_dir_all(from) {
                    mover.fail(format_args!("cannot remove {}: {e}", quote(from)));
                }
            }
            mover.failed |= before;
        }
        Err(e) => mover.fail(format_args!(
            "cannot move {} to {}: {e}",
            quote(from),
            quote(to)
        )),
    }
}

/// The `mv` command.
pub fn mv(args: &[String]) -> i32 {
    let command = Command::new("mv")
        .about("Move or rename files.")
        .usage("[OPTION]... SOURCE... DEST")
        .flag('f', "force", "Replace without asking")
        .flag('i', "interactive", "Ask before replacing a file")
        .flag('n', "no-clobber", "Never replace a file")
        .flag('u', "update", "Replace only older files")
        .flag('v', "verbose", "Say what is moved")
        .flag('T', "no-target-directory", "Treat DEST as a file name")
        .option('t', "target-directory", "DIR", "Move every source into DIR")
        .positional("FILE", "Sources and destination", 0, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let mut mover = Copier {
        name: "mv",
        recursive: true,
        preserve: true,
        force: false,
        overwrite: overwrite(&matches),
        update: matches.flag("update"),
        verbose: matches.flag("verbose"),
        follow: Follow::Never,
        keep_links: true,
        failed: false,
        links: BTreeMap::new(),
        made: Vec::new(),
    };
    let pairs = match pairs("mv", &matches) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let ask_protected = !matches.flag("force")
        && mover.overwrite == Overwrite::Yes
        && term::is_terminal(&0)
        && process::getuid() != 0;
    for (from, to) in pairs {
        if path::file_name(&from).is_none() {
            mover.fail(format_args!(
                "cannot move {}: device or resource busy",
                quote(&from)
            ));
            continue;
        }
        move_one(&mut mover, &from, &to, ask_protected);
    }
    i32::from(mover.failed)
}
