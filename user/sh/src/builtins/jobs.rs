//! Job control and signaling builtins: `jobs`, `fg`, `bg`, `wait`, and `kill`.

use fe_ulib::prelude::*;
use fe_ulib::signal;

use crate::jobs::{Job, JobState};
use crate::shell::{Exec, Shell};

use super::{all_signals, parse_i64, parse_signal_spec, signal_name_for, write_line};

fn format_job_state(state: JobState) -> String {
    match state {
        JobState::Running => "Running".into(),
        JobState::Stopped(sig) => {
            if let Some(name) = signal_name_for(sig) {
                format!("Stopped(SIG{name})")
            } else {
                format!("Stopped({sig})")
            }
        }
        JobState::Done(0) => "Done".into(),
        JobState::Done(code) => format!("Done({code})"),
    }
}

fn format_job_line(shell: &Shell, job: &Job, long: bool, pids_only: bool) -> String {
    if pids_only {
        return job.pgid.to_string();
    }
    let mark = if shell.jobs.current() == Some(job.id) {
        '+'
    } else if shell.jobs.previous() == Some(job.id) {
        '-'
    } else {
        ' '
    };
    let state = format_job_state(job.state);
    if long {
        format!(
            "[{}]{mark} {:>5} {state:<24} {}",
            job.id, job.pgid, job.command
        )
    } else {
        format!("[{}]{mark}  {state:<24} {}", job.id, job.command)
    }
}

/// `jobs [-l | -p] [-r] [-s] [jobspec ...]`
pub fn jobs(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let mut long = false;
    let mut pids_only = false;
    let mut running_only = false;
    let mut stopped_only = false;
    let mut idx = 0;

    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        for ch in arg[1..].chars() {
            match ch {
                'l' => {
                    long = true;
                    pids_only = false;
                }
                'p' => {
                    pids_only = true;
                    long = false;
                }
                'r' => running_only = true,
                's' => stopped_only = true,
                _ => {
                    shell.error(&format!("jobs: -{ch}: invalid option"));
                    return Ok(2);
                }
            }
        }
        idx += 1;
    }

    // Best-effort poll of finished children; ignore errors while Track 5 is a stub.
    let _ = shell.jobs.reap();

    let specs = &args[idx..];
    let mut selected: Vec<Job> = Vec::new();
    let mut status = 0;

    if specs.is_empty() {
        selected.extend(shell.jobs.list().iter().cloned());
    } else {
        for spec in specs {
            match shell.jobs.resolve(spec) {
                Ok(id) => {
                    if let Some(job) = shell.jobs.list().iter().find(|j| j.id == id) {
                        selected.push(job.clone());
                    }
                }
                Err(msg) => {
                    shell.error(&format!("jobs: {spec}: {msg}"));
                    status = 1;
                }
            }
        }
    }

    for job in &selected {
        let keep = match (running_only, stopped_only) {
            (true, false) => matches!(job.state, JobState::Running),
            (false, true) => matches!(job.state, JobState::Stopped(_)),
            _ => true,
        };
        if !keep {
            continue;
        }
        let line = format_job_line(shell, job, long, pids_only);
        if write_line(shell, "jobs", &line).is_err() {
            return Ok(1);
        }
    }

    Ok(status)
}

/// `fg [jobspec]`
pub fn fg(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let rest = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    if rest.len() > 1 {
        shell.error("fg: too many arguments");
        return Ok(2);
    }
    shell.foreground_job(rest.first().map(String::as_str))
}

/// `bg [jobspec ...]`
pub fn bg(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let rest = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    if rest.is_empty() {
        return shell.background_job(None);
    }
    let mut status = 0;
    for spec in rest {
        let code = shell.background_job(Some(spec))?;
        if code != 0 {
            status = code;
        }
    }
    Ok(status)
}

/// `wait [id ...]`
pub fn wait(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    let rest = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    shell.wait_jobs(rest)
}

/// `kill [-s sigspec | -n signum | -sigspec] pid | jobspec ...`
/// `kill -l [exit_status | sigspec ...]`
pub fn kill(shell: &mut Shell, args: &[String]) -> Exec<i32> {
    if args.is_empty() {
        shell.error("kill: usage: kill [-s sigspec | -n signum | -sigspec] pid | jobspec ... or kill -l [sigspec]");
        return Ok(2);
    }

    let first = &args[0];
    if first == "-l" || first == "-L" {
        let rest = &args[1..];
        if rest.is_empty() {
            let mut line = String::new();
            for (i, &(num, name)) in all_signals().iter().enumerate() {
                if i > 0 {
                    line.push(' ');
                }
                line.push_str(&format!("{num}) SIG{name}"));
            }
            if write_line(shell, "kill", &line).is_err() {
                return Ok(1);
            }
            return Ok(0);
        }
        let mut status = 0;
        for spec in rest {
            if let Some(num) = parse_i64(spec) {
                let sig = if num > 128 { num - 128 } else { num };
                let sig_i32 = i32::try_from(sig).unwrap_or(-1);
                if sig_i32 > 0
                    && let Some(name) = signal_name_for(sig_i32)
                {
                    if write_line(shell, "kill", name).is_err() {
                        return Ok(1);
                    }
                } else {
                    shell.error(&format!("kill: {spec}: invalid signal specification"));
                    status = 1;
                }
            } else if let Some(sig) = parse_signal_spec(spec, false) {
                if write_line(shell, "kill", &sig.to_string()).is_err() {
                    return Ok(1);
                }
            } else {
                shell.error(&format!("kill: {spec}: invalid signal specification"));
                status = 1;
            }
        }
        return Ok(status);
    }

    let mut sig = signal::SIGTERM;
    let mut idx = 0;

    if idx < args.len() {
        let arg = &args[idx];
        if arg == "--" {
            idx += 1;
        } else if arg == "-s" || arg == "-n" {
            let flag = arg.as_str();
            idx += 1;
            let Some(spec) = args.get(idx) else {
                shell.error(&format!("kill: {flag}: option requires an argument"));
                return Ok(2);
            };
            let parsed = if flag == "-n" {
                parse_i64(spec)
                    .filter(|&v| v >= 0 && v < signal::NSIG as i64)
                    .map(|v| v as i32)
                    .filter(|&v| v == 0 || signal_name_for(v).is_some())
            } else {
                parse_signal_spec(spec, true)
            };
            let Some(s) = parsed else {
                shell.error(&format!("kill: {spec}: invalid signal specification"));
                return Ok(2);
            };
            sig = s;
            idx += 1;
            if args.get(idx).map(String::as_str) == Some("--") {
                idx += 1;
            }
        } else if let Some(spec) = arg.strip_prefix("-s").filter(|s| !s.is_empty()) {
            let Some(s) = parse_signal_spec(spec, true) else {
                shell.error(&format!("kill: {spec}: invalid signal specification"));
                return Ok(2);
            };
            sig = s;
            idx += 1;
            if args.get(idx).map(String::as_str) == Some("--") {
                idx += 1;
            }
        } else if let Some(spec) = arg.strip_prefix("-n").filter(|s| !s.is_empty()) {
            let Some(s) = parse_i64(spec)
                .filter(|&v| v >= 0 && v < signal::NSIG as i64)
                .map(|v| v as i32)
                .filter(|&v| v == 0 || signal_name_for(v).is_some())
            else {
                shell.error(&format!("kill: {spec}: invalid signal specification"));
                return Ok(2);
            };
            sig = s;
            idx += 1;
            if args.get(idx).map(String::as_str) == Some("--") {
                idx += 1;
            }
        } else if let Some(spec) = arg.strip_prefix('-').filter(|s| !s.is_empty()) {
            // `-SIGNAL` or `-SIGNUM` form (e.g., `-9`, `-KILL`, `-0`).
            if let Some(s) = parse_signal_spec(spec, true) {
                sig = s;
                idx += 1;
                if args.get(idx).map(String::as_str) == Some("--") {
                    idx += 1;
                }
            } else {
                shell.error(&format!("kill: {spec}: invalid signal specification"));
                return Ok(2);
            }
        }
    }

    let targets = &args[idx..];
    if targets.is_empty() {
        shell.error("kill: usage: kill [-s sigspec | -n signum | -sigspec] pid | jobspec ...");
        return Ok(2);
    }

    for target in targets {
        if !target.starts_with('%') && parse_i64(target).is_none() {
            shell.error(&format!(
                "kill: {target}: arguments must be process or job IDs"
            ));
            return Ok(1);
        }
    }

    shell.send_signal(sig, targets)
}
