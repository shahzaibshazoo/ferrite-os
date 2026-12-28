//! Commands about names: `basename`, `dirname`, `pwd`, `readlink`,
//! `realpath`, `mktemp` and `which`.

use alloc::collections::VecDeque;

use fe_ulib::fs::{self, OpenOptions, Permissions};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, Result, env, path, rand};
use fe_util::args::Command;

use crate::util::{dir_name, join, may_access, options, put, quote, same_file, usage, warn};

/// How much of a path has to exist.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Every part.
    All,
    /// Every part but the last.
    Parents,
    /// Nothing.
    Nothing,
}

/// The absolute path without links, `.` and `..`, allowing missing parts.
pub fn resolve(p: &str, need: Need, follow: bool) -> Result<String> {
    if p.is_empty() {
        return Err(Errno::ENOENT);
    }
    let full = if path::is_absolute(p) {
        String::from(p)
    } else {
        join(&env::current_dir()?, p)
    };
    let wants_dir = p.ends_with('/');
    let mut todo: VecDeque<String> = full.split('/').map(String::from).collect();
    let mut done = String::from("/");
    let mut links = 0;
    while let Some(name) = todo.pop_front() {
        match name.as_str() {
            "" | "." => continue,
            ".." => {
                done = String::from(dir_name(&done));
                continue;
            }
            _ => {}
        }
        let next = join(&done, &name);
        let last = todo.iter().all(|part| part.is_empty() || part == ".");
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.is_symlink() && follow => {
                links += 1;
                if links > 40 {
                    return Err(Errno::ELOOP);
                }
                let target = fs::read_link(&next)?;
                if path::is_absolute(&target) {
                    done = "/".into();
                }
                for part in target.split('/').rev() {
                    todo.push_front(part.into());
                }
            }
            Ok(meta) => {
                if need != Need::Nothing
                    && (!last || wants_dir)
                    && !meta.is_dir()
                    && !meta.is_symlink()
                {
                    return Err(Errno::ENOTDIR);
                }
                done = next;
            }
            Err(Errno::ENOENT | Errno::ENOTDIR) if need == Need::Nothing => done = next,
            Err(Errno::ENOENT) if need == Need::Parents && last => done = next,
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

/// The `readlink` command.
pub fn readlink(args: &[String]) -> i32 {
    let command = Command::new("readlink")
        .about("Print where a symbolic link points, or the full name of a path.")
        .flag(
            'f',
            "canonicalize",
            "Resolve everything, the last part may be missing",
        )
        .flag(
            'e',
            "canonicalize-existing",
            "Resolve everything, all parts must exist",
        )
        .flag(
            'm',
            "canonicalize-missing",
            "Resolve everything, any part may be missing",
        )
        .flag('n', "no-newline", "Do not end the output with a newline")
        .flag('v', "verbose", "Report errors")
        .flag('z', "zero", "End each line with a NUL byte")
        .positional("FILE", "Paths to read", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let need = match matches.last_of(&[
        "canonicalize",
        "canonicalize-existing",
        "canonicalize-missing",
    ]) {
        Some("canonicalize") => Some(Need::Parents),
        Some("canonicalize-existing") => Some(Need::All),
        Some(_) => Some(Need::Nothing),
        None => None,
    };
    let files = matches.positionals();
    let mut end = if matches.flag("zero") { "\0" } else { "\n" };
    if matches.flag("no-newline") {
        if files.len() > 1 {
            warn!("readlink", "ignoring --no-newline with multiple arguments");
        } else {
            end = "";
        }
    }
    let mut failed = false;
    for file in files {
        let found = match need {
            Some(need) => resolve(file, need, true),
            None => fs::read_link(file),
        };
        match found {
            Ok(target) => put(format!("{target}{end}").as_bytes()),
            Err(e) => {
                if matches.flag("verbose") {
                    warn!("readlink", "{file}: {e}");
                }
                failed = true;
            }
        }
    }
    i32::from(failed)
}

/// `to` seen from the directory `from`, both resolved.
fn relative(to: &str, from: &str) -> String {
    let a: Vec<&str> = path::components(to).collect();
    let b: Vec<&str> = path::components(from).collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut parts: Vec<&str> = b[common..].iter().map(|_| "..").collect();
    parts.extend(&a[common..]);
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

/// The `realpath` command.
pub fn realpath(args: &[String]) -> i32 {
    let command = Command::new("realpath")
        .about("Print the full name of a path without links, '.' and '..'.")
        .flag('e', "canonicalize-existing", "All parts must exist")
        .flag('m', "canonicalize-missing", "Any part may be missing")
        .flag('s', "strip", "Do not follow symbolic links")
        .flag('q', "quiet", "Do not report errors")
        .flag('z', "zero", "End each line with a NUL byte")
        .option(None, "relative-to", "DIR", "Print the path relative to DIR")
        .positional("FILE", "Paths to resolve", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let need = match matches.last_of(&["canonicalize-existing", "canonicalize-missing"]) {
        Some("canonicalize-existing") => Need::All,
        Some(_) => Need::Nothing,
        None => Need::Parents,
    };
    let follow = !matches.flag("strip");
    let base = match matches.value("relative-to") {
        None => None,
        Some(dir) => match resolve(dir, need, follow) {
            Ok(d) => Some(d),
            Err(e) => {
                warn!("realpath", "{dir}: {e}");
                return 1;
            }
        },
    };
    let end = if matches.flag("zero") { "\0" } else { "\n" };
    let mut failed = false;
    for file in matches.positionals() {
        match resolve(file, need, follow) {
            Ok(full) => {
                let shown = match &base {
                    Some(base) => relative(&full, base),
                    None => full,
                };
                put(format!("{shown}{end}").as_bytes());
            }
            Err(e) => {
                if !matches.flag("quiet") {
                    warn!("realpath", "{file}: {e}");
                }
                failed = true;
            }
        }
    }
    i32::from(failed)
}

/// The last name of a path as `basename` prints it.
fn last_name<'a>(p: &'a str, suffix: &str) -> &'a str {
    if p.is_empty() {
        return "";
    }
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/";
    }
    let name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    match name.strip_suffix(suffix) {
        Some(rest) if !rest.is_empty() => rest,
        _ => name,
    }
}

/// The `basename` command.
pub fn basename(args: &[String]) -> i32 {
    let command = Command::new("basename")
        .about("Print a path without its directories.")
        .usage("NAME [SUFFIX]")
        .flag('a', "multiple", "Every operand is a name")
        .flag('z', "zero", "End each line with a NUL byte")
        .option('s', "suffix", "SUFFIX", "Remove this ending, implies -a")
        .positional("NAME", "Paths", 1, usize::MAX)
        .trailing();
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let names = matches.positionals();
    let end = if matches.flag("zero") { "\0" } else { "\n" };
    let suffix = matches.value("suffix");
    if suffix.is_some() || matches.flag("multiple") {
        for name in names {
            let out = last_name(name, suffix.unwrap_or(""));
            put(format!("{out}{end}").as_bytes());
        }
    } else {
        if names.len() > 2 {
            return usage(
                "basename",
                format_args!("extra operand {}", quote(&names[2])),
            );
        }
        let out = last_name(&names[0], names.get(1).map_or("", String::as_str));
        put(format!("{out}{end}").as_bytes());
    }
    0
}

/// The `dirname` command.
pub fn dirname(args: &[String]) -> i32 {
    let command = Command::new("dirname")
        .about("Print the directory part of a path.")
        .flag('z', "zero", "End each line with a NUL byte")
        .positional("NAME", "Paths", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let end = if matches.flag("zero") { "\0" } else { "\n" };
    for name in matches.positionals() {
        put(format!("{}{end}", dir_name(name)).as_bytes());
    }
    0
}

/// The `pwd` command.
pub fn pwd(args: &[String]) -> i32 {
    let command = Command::new("pwd")
        .about("Print the current directory.")
        .flag(
            'L',
            "logical",
            "Use PWD from the environment, links and all",
        )
        .flag('P', "physical", "Resolve all links (default)");
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let here = match env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            warn!("pwd", "cannot find the current directory: {e}");
            return 1;
        }
    };
    let logical = matches.last_of(&["logical", "physical"]) == Some("logical");
    // PWD is only used if it is a clean path to the same directory.
    let shown = env::var("PWD")
        .ok()
        .filter(|p| logical && path::is_absolute(p))
        .filter(|p| p.split('/').all(|c| c != "." && c != ".."))
        .filter(|p| match (fs::metadata(p), fs::metadata(".")) {
            (Ok(a), Ok(b)) => same_file(&a, &b),
            _ => false,
        })
        .unwrap_or(here);
    put(format!("{shown}\n").as_bytes());
    0
}

const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

fn random_letters(count: usize) -> String {
    (0..count)
        .map(|_| {
            // The small bias of the remainder does not matter for names.
            let n = (rand::u64() % LETTERS.len() as u64) as usize;
            char::from(LETTERS[n])
        })
        .collect()
}

/// The `mktemp` command.
pub fn mktemp(args: &[String]) -> i32 {
    let command = Command::new("mktemp")
        .about("Create a new file or directory with a random name and print the name.")
        .usage("[OPTION]... [TEMPLATE]")
        .flag('d', "directory", "Create a directory")
        .flag('u', "dry-run", "Only print a name, create nothing")
        .flag('q', "quiet", "Do not report failures")
        .flag('t', "", "Put a plain TEMPLATE into TMPDIR")
        .optional_value('p', "tmpdir", "DIR", "Put the file into DIR")
        .option(None, "suffix", "SUFFIX", "Append SUFFIX to the name")
        .positional("TEMPLATE", "A name with at least three X", 0, 1);
    // `-p` takes its directory as the next argument, the long form does not.
    let mut args: Vec<String> = args.to_vec();
    if let Some(at) = args.iter().position(|a| a == "-p")
        && at + 1 < args.len()
    {
        let dir = args.remove(at + 1);
        args[at] = format!("-p{dir}");
    }
    let matches = match options(&command, &args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let quiet = matches.flag("quiet");
    let given = matches.positional(0);
    let mut template = String::from(given.unwrap_or("tmp.XXXXXXXXXX"));
    let dir = match matches.value("tmpdir") {
        Some(d) => Some(String::from(d)),
        None => {
            (given.is_none() || matches.flag("t") || matches.flag("tmpdir")).then(env::temp_dir)
        }
    };
    let mut suffix = String::from(matches.value("suffix").unwrap_or(""));
    // Letters after the last X belong to the suffix.
    if let Some(at) = template.rfind('X') {
        let tail = template.split_off(at + 1);
        suffix = tail + &suffix;
    }
    let count = template.len() - template.trim_end_matches('X').len();
    if count < 3 {
        if !quiet {
            warn!("mktemp", "too few X's in template {}", quote(&template));
        }
        return 1;
    }
    if suffix.contains('/') {
        warn!("mktemp", "invalid suffix {}", quote(&suffix));
        return 1;
    }
    template.truncate(template.len() - count);
    let template = match dir {
        Some(dir) => join(&dir, &template),
        None => template,
    };
    for _ in 0..100 {
        let name = format!("{template}{}{suffix}", random_letters(count));
        let made = if matches.flag("dry-run") {
            match fs::symlink_metadata(&name) {
                Err(Errno::ENOENT) => Ok(()),
                Ok(_) => Err(Errno::EEXIST),
                Err(e) => Err(e),
            }
        } else if matches.flag("directory") {
            fs::create_dir(&name)
                .and_then(|()| fs::set_permissions(&name, Permissions::from_mode(0o700)))
        } else {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&name)
                .map(drop)
        };
        match made {
            Ok(()) => {
                put(format!("{name}\n").as_bytes());
                return 0;
            }
            Err(Errno::EEXIST) => {}
            Err(e) => {
                if !quiet {
                    warn!("mktemp", "failed to create {}: {e}", quote(&name));
                }
                return 1;
            }
        }
    }
    warn!("mktemp", "could not find a free name");
    1
}

/// The `which` command.
pub fn which(args: &[String]) -> i32 {
    let command = Command::new("which")
        .about("Print the file that would run for a command name.")
        .flag('a', "all", "Print every match, not only the first")
        .positional("NAME", "Command names", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let dirs = env::var("PATH").unwrap_or_else(|_| String::from("/bin"));
    let mut failed = false;
    for name in matches.positionals() {
        let candidates: Vec<String> = if name.contains('/') {
            alloc::vec![name.clone()]
        } else {
            dirs.split(':')
                .map(|d| join(if d.is_empty() { "." } else { d }, name))
                .collect()
        };
        let mut found = false;
        for candidate in candidates {
            if fs::metadata(&candidate).is_ok_and(|m| m.is_file() && may_access(&m, 1)) {
                put(format!("{candidate}\n").as_bytes());
                found = true;
                if !matches.flag("all") {
                    break;
                }
            }
        }
        failed |= !found;
    }
    i32::from(failed)
}
