//! `kill`, `killall`, `pgrep`, `pkill` and `pidof`.

use fe_ulib::prelude::*;
use fe_ulib::{Errno, abi, process};
use fe_util::args::{Command, Matches};
use fe_util::regex::{Flags, Regex};

use super::{Proc, list, own_pid};
use crate::common::{self, Accounts};

/// The signals that have names, in number order.
fn named_signals() -> impl Iterator<Item = (i32, &'static str)> {
    (1..abi::process::NSIG)
        .map(|n| (n, abi::process::signal_name(n)))
        .filter(|&(_, name)| name != "UNKNOWN")
}

/// A signal given as a number or as a name, with or without `SIG`. 0 is
/// accepted: it only asks whether the process is there.
pub fn parse_signal(text: &str) -> Option<i32> {
    if let Ok(n) = text.parse::<i32>() {
        return (0..abi::process::NSIG).contains(&n).then_some(n);
    }
    let upper = text.to_ascii_uppercase();
    let name = upper.strip_prefix("SIG").unwrap_or(&upper);
    named_signals().find(|&(_, n)| n == name).map(|(n, _)| n)
}

/// What `kill` was asked to do.
#[derive(Debug, PartialEq, Eq)]
enum KillRequest {
    Help,
    /// `-l`, with the arguments after it.
    List(Vec<String>),
    Send {
        signal: i32,
        targets: Vec<i32>,
    },
}

/// `kill` reads its arguments its own way: `-9` is a signal and, after the
/// signal, `-9` is a process group.
fn parse_kill(args: &[String]) -> Result<KillRequest, String> {
    let mut signal = None;
    let mut targets = Vec::new();
    let mut at = 0;
    let mut options = true;
    while at < args.len() {
        let arg = args[at].as_str();
        at += 1;
        if options && arg.starts_with('-') && arg.len() > 1 {
            match arg {
                "--help" => return Ok(KillRequest::Help),
                "--" => options = false,
                "-l" | "-L" | "--list" => return Ok(KillRequest::List(args[at..].to_vec())),
                "-s" | "-n" | "--signal" if signal.is_none() => {
                    let name = args.get(at).ok_or("a signal is missing")?;
                    at += 1;
                    signal = Some(bad_signal(name)?);
                }
                _ if signal.is_none() && targets.is_empty() => {
                    signal = Some(bad_signal(&arg[1..])?);
                }
                _ => targets.push(target(arg)?),
            }
        } else {
            targets.push(target(arg)?);
        }
    }
    if targets.is_empty() {
        return Err("no process number given".into());
    }
    Ok(KillRequest::Send {
        signal: signal.unwrap_or(abi::process::SIGTERM),
        targets,
    })
}

fn bad_signal(name: &str) -> Result<i32, String> {
    parse_signal(name).ok_or_else(|| format!("unknown signal '{}'", common::sanitize(name)))
}

fn target(text: &str) -> Result<i32, String> {
    text.parse::<i32>()
        .map_err(|_| format!("'{}' is not a process number", common::sanitize(text)))
}

fn list_signals(args: &[String]) -> i32 {
    if args.is_empty() {
        let names: Vec<&str> = named_signals().map(|(_, n)| n).collect();
        for group in names.chunks(8) {
            println!("{}", group.join(" "));
        }
        return 0;
    }
    let mut code = 0;
    for arg in args {
        // A shell reports a process ended by a signal as 128 plus its number.
        let answer = match arg.parse::<i32>() {
            Ok(n) => {
                let n = if n > 128 { n - 128 } else { n };
                named_signals()
                    .find(|&(s, _)| s == n)
                    .map(|(_, name)| name.to_string())
            }
            Err(_) => parse_signal(arg).map(|n| n.to_string()),
        };
        match answer {
            Some(text) => println!("{text}"),
            None => code = common::fail("kill", arg, "unknown signal"),
        }
    }
    code
}

pub fn kill(args: &[String]) -> i32 {
    match parse_kill(args) {
        Ok(KillRequest::Help) => {
            println!("Usage: kill [-s SIGNAL | -SIGNAL] PID...");
            println!("  or:  kill -l [NUMBER or NAME]...");
            println!("Send a signal, TERM unless another one is named. A negative PID names");
            println!("a process group.");
            0
        }
        Ok(KillRequest::List(rest)) => list_signals(&rest),
        Ok(KillRequest::Send { signal, targets }) => {
            let mut code = 0;
            for pid in targets {
                if let Err(e) = process::kill(pid, signal) {
                    code = common::fail("kill", &pid.to_string(), e);
                }
            }
            code
        }
        Err(message) => common::usage("kill", message),
    }
}

/// Take a leading `-SIGNAL` argument, as `pkill -9 name` and `killall -HUP name`
/// have it.
fn leading_signal(args: &[String]) -> (Option<i32>, Vec<String>) {
    let mut rest = args.to_vec();
    let found = rest.first().and_then(|a| {
        let body = a.strip_prefix('-')?;
        // Lower case letters are options: -i must not become a signal.
        let looks_like = body.starts_with(|c: char| c.is_ascii_digit())
            || (body.len() > 1 && !body.chars().any(|c| c.is_ascii_lowercase()));
        looks_like.then(|| parse_signal(body)).flatten()
    });
    if found.is_some() {
        rest.remove(0);
    }
    (found, rest)
}

/// Names are cut off by the system, so a longer wanted name is cut the same way.
fn same_name(process: &str, wanted: &str, limit: usize) -> bool {
    if process == wanted {
        return true;
    }
    wanted.len() > limit
        && process.len() >= limit
        && wanted.as_bytes().starts_with(process.as_bytes())
}

/// The longest process name the system keeps.
const NAME_LIMIT: usize = if cfg!(target_os = "none") { 31 } else { 15 };

pub fn killall(args: &[String]) -> i32 {
    let (dashed, args) = leading_signal(args);
    let command = Command::new("killall")
        .about("Send a signal to every process running a program.")
        .option(
            's',
            "signal",
            "SIGNAL",
            "The signal to send, TERM by default",
        )
        .option('u', "user", "USER", "Only processes of this user")
        .flag('I', "ignore-case", "Do not mind upper and lower case")
        .flag('q', "quiet", "Do not complain when nothing matches")
        .flag('v', "verbose", "Say which processes got the signal")
        .flag('l', "list", "List the signal names")
        .positional("NAME", "Program name", 0, usize::MAX);
    let m = match common::parse(&command, &args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if m.flag("list") {
        return list_signals(&[]);
    }
    let signal = match m.value("signal").map(bad_signal).transpose() {
        Ok(s) => s.or(dashed).unwrap_or(abi::process::SIGTERM),
        Err(message) => return common::usage("killall", message),
    };
    if m.positionals().is_empty() {
        return common::usage("killall", "no program name given");
    }
    let accounts = Accounts::load();
    let uid = match m.value("user") {
        Some(u) => match accounts.uid(u) {
            Some(uid) => Some(uid),
            None => return common::fail("killall", u, "no such user"),
        },
        None => None,
    };
    let procs = match list() {
        Ok(p) => p,
        Err(e) => return common::fail("killall", "cannot list processes", e),
    };
    let fold = |s: &str| {
        if m.flag("ignore-case") {
            s.to_lowercase()
        } else {
            s.to_string()
        }
    };
    let mut code = 0;
    for name in m.positionals() {
        let wanted = fold(name);
        let mut sent = 0;
        let matching = procs.iter().filter(|p| {
            p.pid != own_pid()
                && !p.is_kernel()
                && uid.is_none_or(|u| p.uid == u)
                && same_name(&fold(&p.name), &wanted, NAME_LIMIT)
        });
        for p in matching {
            match process::kill(p.pid, signal) {
                Ok(()) => {
                    sent += 1;
                    if m.flag("verbose") {
                        println!("Sent signal {signal} to {} ({})", p.name, p.pid);
                    }
                }
                // It ended between the listing and now.
                Err(Errno::ESRCH) => {}
                Err(e) => code = common::fail("killall", &p.pid.to_string(), e),
            }
        }
        if sent == 0 {
            if !m.flag("quiet") {
                common::fail("killall", name, "no process found");
            }
            code = 1;
        }
    }
    code
}

/// What `pgrep` and `pkill` select by.
#[derive(Default)]
struct Selection {
    pattern: Option<Regex>,
    exact: bool,
    invert: bool,
    users: Vec<u32>,
    parents: Vec<i32>,
    groups: Vec<i32>,
    sessions: Vec<i32>,
    newest: bool,
    oldest: bool,
}

impl Selection {
    fn matches(&self, p: &Proc) -> bool {
        let name = match &self.pattern {
            None => true,
            Some(re) if self.exact => re
                .find(&p.name)
                .is_some_and(|m| m.start() == 0 && m.end() == p.name.len()),
            Some(re) => re.is_match(&p.name),
        };
        let all = name
            && (self.users.is_empty() || self.users.contains(&p.uid))
            && (self.parents.is_empty() || self.parents.contains(&p.ppid))
            && (self.groups.is_empty() || self.groups.contains(&p.pgid))
            && (self.sessions.is_empty() || self.sessions.contains(&p.sid));
        all != self.invert
    }

    /// The processes that match, never including `own`.
    fn apply<'a>(&self, procs: &'a [Proc], own: i32) -> Vec<&'a Proc> {
        let mut found: Vec<&Proc> = procs
            .iter()
            .filter(|p| p.pid != own && self.matches(p))
            .collect();
        let age = |p: &&Proc| (p.start_ns, p.pid);
        if self.newest {
            found = found.into_iter().max_by_key(age).into_iter().collect();
        } else if self.oldest {
            found = found.into_iter().min_by_key(age).into_iter().collect();
        }
        found
    }
}

fn id_list(m: &Matches, option: &str) -> Result<Vec<i32>, String> {
    let mut out = Vec::new();
    for value in m.values(option) {
        for part in value.split(',').filter(|s| !s.is_empty()) {
            out.push(target(part)?);
        }
    }
    Ok(out)
}

fn grep_command(name: &'static str, about: &'static str) -> Command {
    Command::new(name)
        .about(about)
        .flag('x', "exact", "The whole name must match")
        .flag('i', "ignore-case", "Do not mind upper and lower case")
        .flag('v', "inverse", "Take the processes that do not match")
        .flag('n', "newest", "Only the one started last")
        .flag('o', "oldest", "Only the one started first")
        .option('u', "euid", "LIST", "Only processes of these users")
        .option('P', "parent", "LIST", "Only children of these processes")
        .option('g', "pgroup", "LIST", "Only these process groups")
        .option('s', "session", "LIST", "Only these sessions")
        .flag('c', "count", "Print how many matched")
        .positional("PATTERN", "Regular expression for the program name", 0, 1)
}

fn selection(name: &str, m: &Matches) -> Result<Selection, i32> {
    let usage = |message: String| common::usage(name, message);
    let pattern = match m.positional(0) {
        Some(text) => {
            let flags = Flags {
                case_insensitive: m.flag("ignore-case"),
                ..Flags::default()
            };
            Some(Regex::with_flags(text, flags).map_err(|e| usage(e.to_string()))?)
        }
        None => None,
    };
    let accounts = Accounts::load();
    let mut users = Vec::new();
    for value in m.values("euid") {
        for part in value.split(',').filter(|s| !s.is_empty()) {
            let uid = accounts.uid(part);
            users.push(uid.ok_or_else(|| common::fail(name, part, "no such user"))?);
        }
    }
    let s = Selection {
        pattern,
        exact: m.flag("exact"),
        invert: m.flag("inverse"),
        users,
        parents: id_list(m, "parent").map_err(usage)?,
        groups: id_list(m, "pgroup").map_err(usage)?,
        sessions: id_list(m, "session").map_err(usage)?,
        newest: m.flag("newest"),
        oldest: m.flag("oldest"),
    };
    let criteria = s.pattern.is_some()
        || !s.users.is_empty()
        || !s.parents.is_empty()
        || !s.groups.is_empty()
        || !s.sessions.is_empty();
    if !criteria {
        return Err(usage("nothing to match against".into()));
    }
    if s.newest && s.oldest {
        return Err(usage("-n and -o cannot be used together".into()));
    }
    Ok(s)
}

pub fn pgrep(args: &[String]) -> i32 {
    let command = grep_command("pgrep", "Print the numbers of processes that match.")
        .flag('l', "list-name", "Print the name after the number")
        .option('d', "delimiter", "TEXT", "What goes between the numbers");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let s = match selection("pgrep", &m) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let procs = match list() {
        Ok(p) => p,
        Err(e) => return common::fail("pgrep", "cannot list processes", e),
    };
    let found = s.apply(&procs, own_pid());
    if m.flag("count") {
        println!("{}", found.len());
    } else if !found.is_empty() {
        let items: Vec<String> = found
            .iter()
            .map(|p| {
                if m.flag("list-name") {
                    format!("{} {}", p.pid, p.name)
                } else {
                    p.pid.to_string()
                }
            })
            .collect();
        println!("{}", items.join(m.value("delimiter").unwrap_or("\n")));
    }
    i32::from(found.is_empty())
}

pub fn pkill(args: &[String]) -> i32 {
    let (dashed, args) = leading_signal(args);
    let command = grep_command("pkill", "Send a signal to processes that match.")
        .option(
            None,
            "signal",
            "SIGNAL",
            "The signal, also given as -SIGNAL first",
        )
        .flag('e', "echo", "Say which processes got the signal");
    let m = match common::parse(&command, &args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let signal = match m.value("signal").map(bad_signal).transpose() {
        Ok(s) => s.or(dashed).unwrap_or(abi::process::SIGTERM),
        Err(message) => return common::usage("pkill", message),
    };
    let s = match selection("pkill", &m) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let procs = match list() {
        Ok(p) => p,
        Err(e) => return common::fail("pkill", "cannot list processes", e),
    };
    let mut sent = 0;
    let mut code = 0;
    for p in s.apply(&procs, own_pid()) {
        if p.is_kernel() {
            continue;
        }
        match process::kill(p.pid, signal) {
            Ok(()) => {
                sent += 1;
                if m.flag("echo") {
                    println!("Sent signal {signal} to {} ({})", p.name, p.pid);
                }
            }
            Err(Errno::ESRCH) => {}
            Err(e) => code = common::fail("pkill", &p.pid.to_string(), e),
        }
    }
    if m.flag("count") {
        println!("{sent}");
    }
    if sent == 0 { 1 } else { code }
}

pub fn pidof(args: &[String]) -> i32 {
    let command = Command::new("pidof")
        .about("Print the process numbers of programs, newest first.")
        .flag('s', "single-shot", "Print one number only")
        .flag('q', "quiet", "Print nothing, only set the exit code")
        .option('o', "omit-pid", "LIST", "Leave these numbers out")
        .positional("NAME", "Program name", 1, usize::MAX);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let omit = match id_list(&m, "omit-pid") {
        Ok(o) => o,
        Err(message) => return common::usage("pidof", message),
    };
    let mut procs = match list() {
        Ok(p) => p,
        Err(e) => return common::fail("pidof", "cannot list processes", e),
    };
    procs.sort_by_key(|p| core::cmp::Reverse((p.start_ns, p.pid)));
    let mut found: Vec<String> = procs
        .iter()
        .filter(|p| !omit.contains(&p.pid))
        .filter(|p| {
            m.positionals()
                .iter()
                .any(|n| same_name(&p.name, n, NAME_LIMIT))
        })
        .map(|p| p.pid.to_string())
        .collect();
    if m.flag("single-shot") {
        found.truncate(1);
    }
    if !found.is_empty() && !m.flag("quiet") {
        println!("{}", found.join(" "));
    }
    i32::from(found.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn signals_by_name_and_number() {
        for (text, want) in [("9", 9), ("KILL", 9), ("SIGTERM", 15), ("hup", 1), ("0", 0)] {
            assert_eq!(parse_signal(text), Some(want), "{text}");
        }
        for text in ["", "SIG", "99", "-1", "NOPE", "32"] {
            assert_eq!(parse_signal(text), None, "{text}");
        }
        assert_eq!(named_signals().count(), 21);
    }

    #[test]
    fn kill_tells_signals_from_process_groups() {
        let send = |signal, targets: &[i32]| {
            Ok(KillRequest::Send {
                signal,
                targets: targets.to_vec(),
            })
        };
        assert_eq!(parse_kill(&owned(&["42"])), send(15, &[42]));
        assert_eq!(parse_kill(&owned(&["-9", "42", "43"])), send(9, &[42, 43]));
        assert_eq!(parse_kill(&owned(&["-HUP", "-42"])), send(1, &[-42]));
        assert_eq!(parse_kill(&owned(&["-s", "INT", "-42"])), send(2, &[-42]));
        assert_eq!(parse_kill(&owned(&["--", "-42"])), send(15, &[-42]));
        assert_eq!(parse_kill(&owned(&["-9", "-9"])), send(9, &[-9]));
        assert!(parse_kill(&owned(&["-9"])).is_err());
        assert!(parse_kill(&owned(&[])).is_err());
        assert!(parse_kill(&owned(&["abc"])).is_err());
        assert!(parse_kill(&owned(&["-BOGUS", "1"])).is_err());
    }

    #[test]
    fn a_first_argument_in_capitals_is_a_signal() {
        assert_eq!(leading_signal(&owned(&["-9", "x"])).0, Some(9));
        assert_eq!(leading_signal(&owned(&["-HUP", "x"])).0, Some(1));
        for option in ["-i", "-u", "-x", "-I"] {
            assert_eq!(leading_signal(&owned(&[option, "x"])).0, None, "{option}");
        }
    }

    #[test]
    fn selections_combine() {
        let p = |pid, name: &str, uid, start_ns| Proc {
            pid,
            name: name.into(),
            uid,
            start_ns,
            ..Proc::default()
        };
        let procs = [p(2, "sshd", 0, 5), p(3, "sh", 7, 9), p(4, "bash", 7, 1)];
        let pids =
            |s: &Selection| -> Vec<i32> { s.apply(&procs, 99).iter().map(|p| p.pid).collect() };
        let mut s = Selection {
            pattern: Some(Regex::new("sh").unwrap()),
            ..Selection::default()
        };
        assert_eq!(pids(&s), [2, 3, 4]);
        s.exact = true;
        assert_eq!(pids(&s), [3]);
        s.exact = false;
        s.users = vec![7];
        assert_eq!(pids(&s), [3, 4]);
        s.newest = true;
        assert_eq!(pids(&s), [3]);
        s.newest = false;
        s.oldest = true;
        assert_eq!(pids(&s), [4]);
        s.oldest = false;
        s.invert = true;
        assert_eq!(pids(&s), [2]);
        assert!(s.apply(&procs, 2).is_empty(), "never itself");
    }

    #[test]
    fn cut_off_names_still_match() {
        assert!(same_name("abcdefghijklmno", "abcdefghijklmnopq", 15));
        assert!(!same_name("abc", "abcdef", 15));
        assert!(!same_name("abcdefghijklmno", "abcdefghijklmnX", 15));
    }
}
