//! `nice` and `renice`.

use fe_ulib::prelude::*;
use fe_ulib::process::{self, Command};
use fe_ulib::{Errno, signal};

use super::{list, own_pid};
use crate::common::{self, Accounts};

/// The system takes values from -10 to 10.
pub const NICE_MIN: i32 = -10;
/// See [`NICE_MIN`].
pub const NICE_MAX: i32 = 10;

/// What `nice` was asked to do.
#[derive(Debug, PartialEq, Eq)]
enum Request<'a> {
    Help,
    /// Print the current value.
    Show,
    Run {
        adjust: i32,
        command: &'a [String],
    },
}

fn parse_nice(args: &[String]) -> Result<Request<'_>, String> {
    let mut adjust = None;
    let mut at = 0;
    while let Some(arg) = args.get(at).map(String::as_str) {
        let number = |text: &str| {
            text.parse::<i32>()
                .map_err(|_| format!("'{}' is not a number", common::sanitize(text)))
        };
        if arg == "--help" {
            return Ok(Request::Help);
        } else if arg == "--" {
            at += 1;
            break;
        } else if arg == "-n" || arg == "--adjustment" {
            at += 1;
            adjust = Some(number(args.get(at).ok_or("-n needs a number")?)?);
        } else if let Some(text) = arg.strip_prefix("--adjustment=") {
            adjust = Some(number(text)?);
        } else if let Some(text) = arg.strip_prefix("-n") {
            adjust = Some(number(text)?);
        } else if arg.len() > 1 && arg.starts_with('-') {
            // The old form -5 means plus five, --5 minus five.
            adjust = Some(number(&arg[1..])?);
        } else {
            break;
        }
        at += 1;
    }
    let command = &args[at..];
    if command.is_empty() {
        return match adjust {
            None => Ok(Request::Show),
            Some(_) => Err("a command is needed with an adjustment".into()),
        };
    }
    Ok(Request::Run {
        adjust: adjust.unwrap_or(10),
        command,
    })
}

/// The value of one process.
fn current(pid: i32) -> fe_ulib::Result<i32> {
    list()?
        .iter()
        .find(|p| p.pid == pid)
        .map(|p| p.nice)
        .ok_or(Errno::ESRCH)
}

pub fn nice(args: &[String]) -> i32 {
    let (adjust, command) = match parse_nice(args) {
        Ok(Request::Help) => {
            println!("Usage: nice [-n ADJUSTMENT] [COMMAND [ARGUMENT]...]");
            println!("Run a command with a changed priority, 10 lower by default. Values go");
            println!("from -10 (first) to 10 (last), lowering them needs root. Without a");
            println!("command, print the current value.");
            return 0;
        }
        Ok(Request::Show) => {
            return match current(own_pid()) {
                Ok(n) => {
                    println!("{n}");
                    0
                }
                Err(e) => common::fail("nice", "cannot read the priority", e),
            };
        }
        Ok(Request::Run { adjust, command }) => (adjust, command),
        Err(message) => return common::usage("nice", message),
    };
    let base = current(own_pid()).unwrap_or(0);
    let wanted = base.saturating_add(adjust).clamp(NICE_MIN, NICE_MAX);
    // The child inherits the value.
    if let Err(e) = process::set_priority(0, wanted) {
        eprintln!("nice: cannot set the priority: {e}");
    }
    run(&command[0], &command[1..])
}

/// Run a program, wait for it and report its end as a shell would.
fn run(program: &str, args: &[String]) -> i32 {
    // Keys such as Ctrl-C are for the child. Notify, unlike ignore, is not
    // inherited by it.
    let _ = signal::notify(signal::SIGINT);
    let _ = signal::notify(signal::SIGQUIT);
    let mut child = match Command::new(program).args(args).spawn() {
        Ok(c) => c,
        Err(e) => {
            common::fail("nice", program, e);
            return if e == Errno::ENOENT { 127 } else { 126 };
        }
    };
    loop {
        match child.wait() {
            Ok(status) => return status.shell_code(),
            Err(Errno::EINTR) => {
                signal::take();
            }
            Err(e) => return common::fail("nice", program, e),
        }
    }
}

/// Who `renice` changes.
#[derive(Clone, Copy)]
enum Kind {
    Process,
    Group,
    User,
}

pub fn renice(args: &[String]) -> i32 {
    const HELP: &str = "Usage: renice [-n] PRIORITY [-p PID...] [-g PGID...] [-u USER...]\n\
        Set the priority of running processes, from -10 (first) to 10 (last).\n\
        Lowering a value needs root.";
    if args.first().is_some_and(|a| a == "--help") {
        println!("{HELP}");
        return 0;
    }
    let mut rest = args;
    if rest.first().is_some_and(|a| a == "-n" || a == "--priority") {
        rest = &rest[1..];
    }
    let Some(value) = rest.first().and_then(|v| v.parse::<i32>().ok()) else {
        return common::usage("renice", "a priority is needed");
    };
    if !(NICE_MIN..=NICE_MAX).contains(&value) {
        return common::usage("renice", "the priority goes from -10 to 10");
    }
    let accounts = Accounts::load();
    let procs = match list() {
        Ok(p) => p,
        Err(e) => return common::fail("renice", "cannot list processes", e),
    };
    let mut kind = Kind::Process;
    let mut targets = 0;
    let mut code = 0;
    for arg in &rest[1..] {
        match arg.as_str() {
            "-p" | "--pid" => kind = Kind::Process,
            "-g" | "--pgrp" => kind = Kind::Group,
            "-u" | "--user" => kind = Kind::User,
            text => {
                targets += 1;
                let id = match kind {
                    Kind::User => accounts.uid(text).map(i64::from),
                    _ => text.parse::<i64>().ok().filter(|&n| n > 0),
                };
                let Some(id) = id else {
                    code = common::fail("renice", text, "no such process or user");
                    continue;
                };
                let chosen: Vec<_> = procs
                    .iter()
                    .filter(|p| match kind {
                        Kind::Process => i64::from(p.pid) == id,
                        Kind::Group => i64::from(p.pgid) == id,
                        Kind::User => i64::from(p.uid) == id && !p.is_kernel(),
                    })
                    .collect();
                if chosen.is_empty() {
                    code = common::fail("renice", text, Errno::ESRCH);
                }
                for p in chosen {
                    match process::set_priority(p.pid, value) {
                        Ok(()) => println!(
                            "{} (process ID) old priority {}, new priority {value}",
                            p.pid, p.nice
                        ),
                        Err(e) => code = common::fail("renice", &p.pid.to_string(), e),
                    }
                }
            }
        }
    }
    if targets == 0 {
        return common::usage("renice", "no process, group or user given");
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn nice_reads_every_spelling() {
        let adjust = |args: &[&str]| match parse_nice(&owned(args)) {
            Ok(Request::Run { adjust, command }) => Some((adjust, command.to_vec())),
            _ => None,
        };
        let want = |n: i32| Some((n, owned(&["ls", "-l"])));
        assert_eq!(adjust(&["ls", "-l"]), want(10));
        assert_eq!(adjust(&["-n", "5", "ls", "-l"]), want(5));
        assert_eq!(adjust(&["-n-5", "ls", "-l"]), want(-5));
        assert_eq!(adjust(&["--adjustment=3", "ls", "-l"]), want(3));
        assert_eq!(adjust(&["-4", "ls", "-l"]), want(4));
        assert_eq!(adjust(&["--", "ls", "-l"]), want(10));
        assert_eq!(parse_nice(&owned(&[])), Ok(Request::Show));
        assert!(parse_nice(&owned(&["-n"])).is_err());
        assert!(parse_nice(&owned(&["-n", "x", "ls"])).is_err());
        assert!(parse_nice(&owned(&["-n", "1"])).is_err());
    }
}
