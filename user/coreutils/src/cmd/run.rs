//! `env`, `printenv`, `time`, `timeout`, `nohup`, `watch`: run commands in modified contexts.

use alloc::collections::{BTreeMap, VecDeque};

use fe_ulib::fs::OpenOptions;
use fe_ulib::io::{stderr, stdin, stdout};
use fe_ulib::prelude::*;
use fe_ulib::process::{self, Command as ProcCommand, Stdio};
use fe_ulib::time::Instant;
use fe_ulib::{Errno, env as uenv, path, signal, term, thread};
use fe_util::args::Command;
use fe_util::text::shell;

use crate::util::{
    help_only, local, now_nanos, options, put, put_now, quote, time_zone, usage, warn,
};

const NOHUP_HELP: &str = "\
Usage: nohup COMMAND [ARG]...
Run COMMAND, ignoring hangup signals.

Options:
      --help  Show this help and exit
";

/// Exit code for a spawn error: 127 when not found, 126 otherwise.
fn spawn_error_code(err: Errno) -> i32 {
    if err == Errno::ENOENT { 127 } else { 126 }
}

/// The `printenv` command.
pub fn printenv(args: &[String]) -> i32 {
    let command = Command::new("printenv")
        .about("Print the values of the specified environment VARIABLE(s), or all of them.")
        .flag('0', "null", "End each output line with NUL, not newline")
        .positional("VARIABLE", "Environment variable names", 0, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let delim = if matches.flag("null") { b'\0' } else { b'\n' };
    let vars = matches.positionals();
    let mut out = Vec::new();
    if vars.is_empty() {
        for (k, v) in uenv::vars() {
            out.extend_from_slice(k.as_bytes());
            out.push(b'=');
            out.extend_from_slice(v.as_bytes());
            out.push(delim);
        }
        put(&out);
        return 0;
    }

    let mut missing = false;
    for name in vars {
        match uenv::var(name) {
            Ok(val) => {
                out.extend_from_slice(val.as_bytes());
                out.push(delim);
            }
            Err(_) => missing = true,
        }
    }
    if !out.is_empty() {
        put(&out);
    }
    i32::from(missing)
}

fn env_usage(what: impl core::fmt::Display) -> i32 {
    let _ = usage("env", what);
    125
}

/// Expand `-S`/`--split-string` inline and normalize standalone `-` (in option
/// position only, never as an option argument like `-C -`) to `-i`.
fn expand_env_args(args: &[String]) -> Result<Vec<String>, i32> {
    let mut queue: VecDeque<String> = args.iter().cloned().collect();
    let mut out: Vec<String> = Vec::with_capacity(args.len());
    let mut split_count = 0usize;

    while let Some(a) = queue.pop_front() {
        if a == "--" {
            out.push(a);
            out.extend(queue);
            break;
        }
        if a == "-" {
            out.push(String::from("-i"));
            continue;
        }
        if !a.starts_with('-') {
            out.push(a);
            out.extend(queue);
            break;
        }
        if a == "--split-string" {
            let Some(val) = queue.pop_front() else {
                return Err(env_usage("option '--split-string' needs a value"));
            };
            split_count += 1;
            if split_count > 64 {
                return Err(env_usage("too many nested -S expansions"));
            }
            let parts = shell::split(&val)
                .map_err(|e| env_usage(format_args!("invalid -S string: {e}")))?;
            for p in parts.into_iter().rev() {
                queue.push_front(p);
            }
            continue;
        }
        if let Some(val) = a.strip_prefix("--split-string=") {
            split_count += 1;
            if split_count > 64 {
                return Err(env_usage("too many nested -S expansions"));
            }
            let parts =
                shell::split(val).map_err(|e| env_usage(format_args!("invalid -S string: {e}")))?;
            for p in parts.into_iter().rev() {
                queue.push_front(p);
            }
            continue;
        }
        if a == "--unset" || a == "--chdir" {
            out.push(a);
            if let Some(val) = queue.pop_front() {
                out.push(val);
            }
            continue;
        }
        if a.starts_with("--") {
            out.push(a);
            continue;
        }

        // Short option cluster (e.g. `-i0`, `-uHOME`, `-C -`, `-iS...`).
        let bytes = a.as_bytes();
        let mut idx = 1usize;
        while idx < bytes.len() {
            match bytes[idx] {
                b'i' => {
                    out.push(String::from("-i"));
                    idx += 1;
                }
                b'0' => {
                    out.push(String::from("-0"));
                    idx += 1;
                }
                b'u' | b'C' => {
                    let flag = if bytes[idx] == b'u' { "-u" } else { "-C" };
                    out.push(String::from(flag));
                    let rest = &a[idx + 1..];
                    if !rest.is_empty() {
                        out.push(String::from(rest));
                    } else if let Some(val) = queue.pop_front() {
                        out.push(val);
                    }
                    break;
                }
                b'S' => {
                    let rest = &a[idx + 1..];
                    let val = if !rest.is_empty() {
                        String::from(rest)
                    } else if let Some(v) = queue.pop_front() {
                        v
                    } else {
                        return Err(env_usage("option '-S' needs a value"));
                    };
                    split_count += 1;
                    if split_count > 64 {
                        return Err(env_usage("too many nested -S expansions"));
                    }
                    let parts = shell::split(&val)
                        .map_err(|e| env_usage(format_args!("invalid -S string: {e}")))?;
                    for p in parts.into_iter().rev() {
                        queue.push_front(p);
                    }
                    break;
                }
                _ => {
                    out.push(format!("-{}", &a[idx..]));
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// The `env` command.
pub fn env(args: &[String]) -> i32 {
    let command = Command::new("env")
        .about("Set each NAME to VALUE in the environment and run COMMAND.")
        .trailing()
        .flag('i', "ignore-environment", "Start with an empty environment")
        .flag('0', "null", "End each output line with NUL, not newline")
        .option('u', "unset", "NAME", "Remove variable from the environment")
        .option('C', "chdir", "DIR", "Change working directory to DIR")
        .option(
            'S',
            "split-string",
            "S",
            "Process and split S into separate arguments",
        )
        .positional("ARG", "[NAME=VALUE]... [COMMAND [ARG]...]", 0, usize::MAX);

    let expanded = match expand_env_args(args) {
        Ok(v) => v,
        Err(code) => return code,
    };

    let matches = match options(&command, &expanded) {
        Ok(m) => m,
        Err(0) => return 0,
        Err(_) => return 125,
    };

    let clear_env = matches.flag("ignore-environment");
    let null_term = matches.flag("null");
    let unsets: Vec<String> = matches.values("unset").to_vec();
    let chdir: Option<String> = matches.value("chdir").map(String::from);
    let extra_pos = matches.positionals();

    let mut env_map: BTreeMap<String, String> = if clear_env {
        BTreeMap::new()
    } else {
        uenv::vars().collect()
    };
    for name in &unsets {
        env_map.remove(name);
    }

    let mut cmd_start = 0;
    while cmd_start < extra_pos.len() {
        let arg = &extra_pos[cmd_start];
        if let Some((k, v)) = arg.split_once('=')
            && !k.is_empty()
        {
            env_map.insert(String::from(k), String::from(v));
            cmd_start += 1;
        } else {
            break;
        }
    }

    let cmd_args = &extra_pos[cmd_start..];
    if cmd_args.is_empty() {
        if chdir.is_some() {
            return env_usage("must specify command with --chdir");
        }
        let delim = if null_term { b'\0' } else { b'\n' };
        let mut out = Vec::new();
        for (k, v) in &env_map {
            out.extend_from_slice(k.as_bytes());
            out.push(b'=');
            out.extend_from_slice(v.as_bytes());
            out.push(delim);
        }
        put(&out);
        return 0;
    }

    if null_term {
        return env_usage("cannot specify --null (-0) with command");
    }

    if let Some(dir) = &chdir
        && let Err(e) = uenv::set_current_dir(dir)
    {
        warn!("env", "cannot change directory to {}: {e}", quote(dir));
        return 125;
    }

    let mut proc = ProcCommand::new(&cmd_args[0]);
    proc.args(&cmd_args[1..]);
    proc.env_clear();
    proc.envs(env_map.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    match proc.status() {
        Ok(status) => status.shell_code(),
        Err(e) => {
            warn!("env", "{}: {e}", quote(&cmd_args[0]));
            spawn_error_code(e)
        }
    }
}

fn format_time_default(elapsed: Duration) -> String {
    let total_ms = (elapsed.as_nanos() + 500_000) / 1_000_000;
    let mins = total_ms / 60_000;
    let rem_ms = total_ms % 60_000;
    let rem_s = rem_ms / 1_000;
    let ms = rem_ms % 1_000;
    format!("\nreal\t{mins}m{rem_s}.{ms:03}s\nuser\t0m0.000s\nsys\t0m0.000s\n")
}

/// The `time` command.
pub fn time(args: &[String]) -> i32 {
    let command = Command::new("time")
        .about("Run COMMAND and summarize elapsed wall-clock time.")
        .trailing()
        .flag('p', "portability", "Use the portable POSIX output format")
        .option(
            'o',
            "output",
            "FILE",
            "Write timing report to FILE instead of stderr",
        )
        .flag('a', "append", "Append to the output file (with -o)")
        .flag('q', "quiet", "Do not report non-zero exit status")
        .positional("COMMAND", "Command and arguments to time", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let cmd_args = matches.positionals();
    let start = Instant::now();
    let status = match ProcCommand::new(&cmd_args[0]).args(&cmd_args[1..]).status() {
        Ok(s) => s,
        Err(e) => {
            warn!("time", "{}: {e}", quote(&cmd_args[0]));
            return spawn_error_code(e);
        }
    };
    let elapsed = start.elapsed();
    let quiet = matches.flag("quiet");
    let mut report = String::new();
    if !quiet && !status.success() {
        if let Some(sig) = status.signal() {
            report.push_str(&format!("Command terminated by signal {sig}\n"));
        } else if let Some(code) = status.code() {
            report.push_str(&format!("Command exited with non-zero status {code}\n"));
        }
    }

    if matches.flag("portability") {
        let secs = elapsed.as_secs_f64();
        report.push_str(&format!("real {secs:.2}\nuser 0.00\nsys 0.00\n"));
    } else {
        report.push_str(&format_time_default(elapsed));
    };

    if let Some(out_path) = matches.value("output") {
        let append = matches.flag("append");
        match OpenOptions::new()
            .write(true)
            .create(true)
            .append(append)
            .truncate(!append)
            .open(out_path)
        {
            Ok(mut f) => {
                if let Err(e) = f.write_all(report.as_bytes()) {
                    warn!("time", "{out_path}: {e}");
                }
            }
            Err(e) => warn!("time", "{out_path}: {e}"),
        }
    } else {
        let _ = stdout().flush();
        eprint!("{report}");
    }

    status.shell_code()
}

fn parse_duration(text: &str) -> Option<Duration> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    let (num_s, mult) = match s.as_bytes().last() {
        Some(b's') => (&s[..s.len() - 1], 1.0_f64),
        Some(b'm') => (&s[..s.len() - 1], 60.0_f64),
        Some(b'h') => (&s[..s.len() - 1], 3600.0_f64),
        Some(b'd') => (&s[..s.len() - 1], 86400.0_f64),
        _ => (s, 1.0_f64),
    };
    let val: f64 = num_s.parse().ok()?;
    if !val.is_finite() || val.is_sign_negative() {
        return None;
    }
    let secs = val * mult;
    if !secs.is_finite() || secs >= u64::MAX as f64 {
        return None;
    }
    let whole = secs as u64;
    let nanos = ((secs - whole as f64) * 1_000_000_000.0) as u32;
    Some(Duration::new(whole, nanos.min(999_999_999)))
}

fn parse_signal(spec: &str) -> Option<i32> {
    if let Ok(n) = spec.parse::<i32>() {
        return (1..signal::NSIG).contains(&n).then_some(n);
    }
    let upper = spec.to_ascii_uppercase();
    let short = upper.strip_prefix("SIG").unwrap_or(&upper);
    Some(match short {
        "HUP" => signal::SIGHUP,
        "INT" => signal::SIGINT,
        "QUIT" => signal::SIGQUIT,
        "ILL" => signal::SIGILL,
        "ABRT" => signal::SIGABRT,
        "BUS" => signal::SIGBUS,
        "FPE" => signal::SIGFPE,
        "KILL" => signal::SIGKILL,
        "USR1" => signal::SIGUSR1,
        "SEGV" => signal::SIGSEGV,
        "USR2" => signal::SIGUSR2,
        "PIPE" => signal::SIGPIPE,
        "ALRM" => signal::SIGALRM,
        "TERM" => signal::SIGTERM,
        "CHLD" => signal::SIGCHLD,
        "CONT" => signal::SIGCONT,
        "STOP" => signal::SIGSTOP,
        "TSTP" => signal::SIGTSTP,
        "TTIN" => signal::SIGTTIN,
        "TTOU" => signal::SIGTTOU,
        "WINCH" => signal::SIGWINCH,
        _ => return None,
    })
}

fn send_signal(pid: i32, sig: i32, foreground: bool) {
    if foreground {
        let _ = process::kill(pid, sig);
    } else {
        if process::kill(-pid, sig).is_err() {
            let _ = process::kill(pid, sig);
        }
        if sig != signal::SIGKILL
            && sig != signal::SIGCONT
            && process::kill(-pid, signal::SIGCONT).is_err()
        {
            let _ = process::kill(pid, signal::SIGCONT);
        }
    }
}

/// Wait for `child` up to `limit`, returning `Some(status)` if it exited in time.
fn wait_until(child: &mut process::Child, limit: Duration) -> Option<process::ExitStatus> {
    let start = Instant::now();
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        let elapsed = start.elapsed();
        if elapsed >= limit {
            return None;
        }
        let step = (limit - elapsed).min(Duration::from_millis(10));
        let _ = thread::sleep_interruptible(step);
        while signal::take().is_some() {}
    }
}

/// The `timeout` command.
pub fn timeout(args: &[String]) -> i32 {
    let command = Command::new("timeout")
        .about("Start COMMAND, and kill it if still running after DURATION.")
        .trailing()
        .flag(
            None,
            "preserve-status",
            "Exit with the same status as COMMAND, even when the command times out",
        )
        .flag(
            None,
            "foreground",
            "Do not create a separate background process group",
        )
        .option(
            'k',
            "kill-after",
            "DURATION",
            "Also send a KILL signal if COMMAND is still running after DURATION",
        )
        .option(
            's',
            "signal",
            "SIGNAL",
            "Specify the signal to be sent on timeout (default TERM)",
        )
        .flag(
            'v',
            "verbose",
            "Diagnose to stderr any signal sent upon timeout",
        )
        .positional("DURATION", "Timeout duration (e.g. 5, 0.5, 2m)", 1, 1)
        .positional("COMMAND", "Command and arguments", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(0) => return 0,
        Err(_) => return 125,
    };

    let dur_str = &matches.named("DURATION")[0];
    let Some(dur) = parse_duration(dur_str) else {
        let _ = usage(
            "timeout",
            format_args!("invalid time interval {}", quote(dur_str)),
        );
        return 125;
    };
    let kill_after = match matches.value("kill-after") {
        Some(k) => match parse_duration(k) {
            Some(d) if d.is_zero() => None,
            Some(d) => Some(d),
            None => {
                let _ = usage(
                    "timeout",
                    format_args!("invalid time interval {}", quote(k)),
                );
                return 125;
            }
        },
        None => None,
    };
    let sig = match matches.value("signal") {
        Some(s) => match parse_signal(s) {
            Some(n) => n,
            None => {
                let _ = usage("timeout", format_args!("invalid signal {}", quote(s)));
                return 125;
            }
        },
        None => signal::SIGTERM,
    };
    let preserve = matches.flag("preserve-status");
    let foreground = matches.flag("foreground");
    let verbose = matches.flag("verbose");

    let cmd_args = matches.named("COMMAND");
    let _ = signal::notify(signal::SIGCHLD);

    let mut proc = ProcCommand::new(&cmd_args[0]);
    proc.args(&cmd_args[1..]);
    if !foreground {
        proc.process_group(0);
    }
    let mut child = match proc.spawn() {
        Ok(c) => c,
        Err(e) => {
            warn!(
                "timeout",
                "failed to run command {}: {e}",
                quote(&cmd_args[0])
            );
            return spawn_error_code(e);
        }
    };
    let pid = child.id() as i32;

    if dur.is_zero() {
        return match child.wait() {
            Ok(s) => s.shell_code(),
            Err(e) => {
                warn!("timeout", "wait failed: {e}");
                125
            }
        };
    }

    if let Some(status) = wait_until(&mut child, dur) {
        return status.shell_code();
    }

    if verbose {
        warn!(
            "timeout",
            "sending signal {} to command {}",
            signal::signal_name(sig),
            quote(&cmd_args[0])
        );
    }
    send_signal(pid, sig, foreground);
    let mut sent_kill = sig == signal::SIGKILL;

    let final_status = if let Some(ka) = kill_after {
        if let Some(s) = wait_until(&mut child, ka) {
            s
        } else {
            if verbose {
                warn!(
                    "timeout",
                    "sending signal KILL to command {}",
                    quote(&cmd_args[0])
                );
            }
            send_signal(pid, signal::SIGKILL, foreground);
            sent_kill = true;
            match child.wait() {
                Ok(s) => s,
                Err(_) => return 137,
            }
        }
    } else {
        match child.wait() {
            Ok(s) => s,
            Err(_) => return 124,
        }
    };

    if preserve {
        final_status.shell_code()
    } else if sent_kill {
        128 + signal::SIGKILL
    } else {
        124
    }
}

/// The `nohup` command.
pub fn nohup(args: &[String]) -> i32 {
    if help_only(args, NOHUP_HELP) {
        return 0;
    }
    let args = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };
    if args.is_empty() {
        let _ = usage("nohup", "missing operand");
        return 125;
    }

    let _ = signal::ignore(signal::SIGHUP);

    let mut proc = ProcCommand::new(&args[0]);
    proc.args(&args[1..]);

    let stdin_tty = stdin().is_terminal();
    let stdout_tty = stdout().is_terminal();
    let stderr_tty = stderr().is_terminal();

    if stdin_tty {
        warn!("nohup", "ignoring input");
        proc.stdin(Stdio::Null);
    }

    let mut out_file_holder: Option<fe_ulib::fs::File> = None;
    if stdout_tty {
        let mut opened = OpenOptions::new()
            .write(true)
            .create(true)
            .append(true)
            .mode(0o600)
            .open("nohup.out")
            .map(|f| (f, String::from("nohup.out")));
        if opened.is_err()
            && let Some(home) = uenv::home_dir()
        {
            let fallback = path::join(&home, "nohup.out");
            opened = OpenOptions::new()
                .write(true)
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&fallback)
                .map(|f| (f, fallback));
        }
        match opened {
            Ok((f, dest)) => {
                let _ = stdin_tty;
                warn!("nohup", "appending output to {}", quote(&dest));
                if stderr_tty && let Ok(dup) = f.try_clone() {
                    proc.stderr(Stdio::from(dup));
                }
                out_file_holder = Some(f);
            }
            Err(e) => {
                warn!("nohup", "failed to open 'nohup.out': {e}");
                return 125;
            }
        }
    } else if stderr_tty {
        warn!("nohup", "redirecting stderr to stdout");
        proc.stderr(Stdio::Fd(1));
    }

    if let Some(f) = out_file_holder {
        proc.stdout(Stdio::from(f));
    }

    match proc.status() {
        Ok(s) => s.shell_code(),
        Err(e) => {
            warn!("nohup", "failed to run command {}: {e}", quote(&args[0]));
            spawn_error_code(e)
        }
    }
}

/// The `watch` command.
pub fn watch(args: &[String]) -> i32 {
    let command = Command::new("watch")
        .about("Execute a program periodically, showing output fullscreen.")
        .trailing()
        .option(
            'n',
            "interval",
            "SECONDS",
            "Seconds to wait between updates (default 2)",
        )
        .flag('t', "no-title", "Turn off header")
        .flag('d', "differences", "Highlight differences between updates")
        .flag('e', "errexit", "Exit if command has a non-zero exit")
        .flag('g', "chgexit", "Exit when output from command changes")
        .flag('x', "exec", "Pass command directly instead of to sh -c")
        .flag('c', "color", "Pass through ANSI color sequences")
        .flag('p', "precise", "Attempt run command in precise intervals")
        .flag('b', "beep", "Beep if command has a non-zero exit")
        .positional("COMMAND", "Command to run repeatedly", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let interval_secs: f64 = match matches.value("interval") {
        Some(v) => match v.parse::<f64>() {
            Ok(s) if s.is_finite() && s >= 0.0 => s.max(0.01),
            _ => return usage("watch", format_args!("invalid interval {}", quote(v))),
        },
        None => 2.0,
    };
    let interval = match Duration::try_from_secs_f64(interval_secs) {
        Ok(d) => d,
        Err(_) => {
            return usage(
                "watch",
                format_args!(
                    "interval out of range {}",
                    quote(matches.value("interval").unwrap_or(""))
                ),
            );
        }
    };
    let no_title = matches.flag("no-title");
    let diffs = matches.flag("differences");
    let errexit = matches.flag("errexit");
    let chgexit = matches.flag("chgexit");
    let direct_exec = matches.flag("exec");
    let color = matches.flag("color");
    let precise = matches.flag("precise");
    let beep = matches.flag("beep");

    let cmd_args = matches.positionals();
    let cmd_display = cmd_args.join(" ");
    let zone = time_zone();

    let _ = signal::notify(signal::SIGINT);
    let _ = signal::notify(signal::SIGTERM);

    let mut prev_output: Option<String> = None;

    loop {
        let iter_start = Instant::now();
        let output = if direct_exec {
            ProcCommand::new(&cmd_args[0]).args(&cmd_args[1..]).output()
        } else {
            ProcCommand::new("sh").arg("-c").arg(&cmd_display).output()
        };

        let (status_ok, status_code, body) = match output {
            Ok(out) => {
                let mut combined = out.stdout;
                combined.extend_from_slice(&out.stderr);
                let raw = String::from_utf8_lossy(&combined).into_owned();
                let body = if color { raw } else { strip_ansi(&raw) };
                (out.status.success(), out.status.shell_code(), body)
            }
            Err(e) => (false, spawn_error_code(e), format!("watch: {e}\n")),
        };

        let (rows, cols) = term::size(&stdout())
            .map(|w| (usize::from(w.rows).max(4), usize::from(w.cols).max(20)))
            .unwrap_or((24, 80));

        let mut frame = String::with_capacity(body.len() + 128);
        frame.push_str("\x1b[H\x1b[2J");
        let mut avail_rows = rows;
        if !no_title {
            let left = format!("Every {interval_secs:.1}s: {cmd_display}");
            let right = local(&zone, now_nanos()).format("%a %b %e %H:%M:%S %Y");
            if left.len() + right.len() < cols {
                frame.push_str(&left);
                for _ in 0..(cols - left.len() - right.len()) {
                    frame.push(' ');
                }
                frame.push_str(&right);
            } else {
                let max_left = cols.saturating_sub(right.len() + 1);
                let cut: String = left.chars().take(max_left).collect();
                frame.push_str(&cut);
                frame.push(' ');
                frame.push_str(&right);
            }
            frame.push_str("\n\n");
            avail_rows = avail_rows.saturating_sub(2);
        }

        if diffs && let Some(prev) = &prev_output {
            render_diff(&mut frame, prev, &body, avail_rows, color);
        } else {
            for (li, line) in body.lines().take(avail_rows).enumerate() {
                if li > 0 {
                    frame.push('\n');
                }
                frame.push_str(line);
            }
            if !body.is_empty() {
                frame.push('\n');
            }
        }

        if beep && !status_ok {
            frame.push('\x07');
        }
        let _ = put_now(frame.as_bytes());

        if errexit && !status_ok {
            return status_code;
        }
        if chgexit
            && let Some(prev) = &prev_output
            && *prev != body
        {
            return 0;
        }
        prev_output = Some(body);

        let wait_dur = if precise {
            interval.saturating_sub(iter_start.elapsed())
        } else {
            interval
        };
        let wait_start = Instant::now();
        while wait_start.elapsed() < wait_dur {
            while let Some(sig) = signal::take() {
                if sig == signal::SIGINT || sig == signal::SIGTERM {
                    return 0;
                }
            }
            let rem = wait_dur.saturating_sub(wait_start.elapsed());
            let _ = thread::sleep_interruptible(rem.min(Duration::from_millis(50)));
        }
        while let Some(sig) = signal::take() {
            if sig == signal::SIGINT || sig == signal::SIGTERM {
                return 0;
            }
        }
    }
}

/// Return the byte length of an ANSI escape sequence starting at `s[0] == 0x1b`.
///
/// Always returns a valid UTF-8 character boundary of `s`.
fn ansi_escape_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&0x1b) {
        return 0;
    }
    if bytes.len() < 2 {
        return 1;
    }
    match bytes[1] {
        b'[' => {
            // CSI: ESC [ <param/intermediate 0x20..=0x3F>* <final 0x40..=0x7E>
            let mut i = 2;
            while i < bytes.len() {
                if (0x40..=0x7E).contains(&bytes[i]) {
                    return i + 1;
                }
                i += 1;
            }
            bytes.len()
        }
        b']' => {
            // OSC: ESC ] ... (BEL | ST)
            let mut i = 2;
            while i < bytes.len() {
                if bytes[i] == 0x07 {
                    return i + 1;
                }
                if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                    return i + 2;
                }
                i += 1;
            }
            bytes.len()
        }
        b if b.is_ascii() => 2,
        _ => 1,
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if rest.as_bytes()[0] == 0x1b {
            i += ansi_escape_len(rest);
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn split_ansi_cells(line: &str) -> (Vec<(&str, char)>, &str) {
    let mut cells = Vec::new();
    let mut i = 0;
    let mut esc_start = 0;
    while i < line.len() {
        let rest = &line[i..];
        if rest.as_bytes()[0] == 0x1b {
            i += ansi_escape_len(rest);
        } else if let Some(ch) = rest.chars().next() {
            cells.push((&line[esc_start..i], ch));
            i += ch.len_utf8();
            esc_start = i;
        } else {
            break;
        }
    }
    (cells, &line[esc_start..])
}

fn render_diff(out: &mut String, prev: &str, curr: &str, max_rows: usize, color: bool) {
    let prev_lines: Vec<&str> = prev.lines().collect();
    for (row, line) in curr.lines().take(max_rows).enumerate() {
        if row > 0 {
            out.push('\n');
        }
        let old = prev_lines.get(row).copied().unwrap_or("");
        if !color {
            let mut old_chars = old.chars();
            let mut highlighted = false;
            for c in line.chars() {
                let changed = old_chars.next() != Some(c);
                if changed && !highlighted {
                    out.push_str("\x1b[7m");
                    highlighted = true;
                } else if !changed && highlighted {
                    out.push_str("\x1b[0m");
                    highlighted = false;
                }
                out.push(c);
            }
            if highlighted {
                out.push_str("\x1b[0m");
            }
        } else {
            let (old_cells, _) = split_ansi_cells(old);
            let (new_cells, trailing) = split_ansi_cells(line);
            let mut highlighted = false;
            for (ci, &(prefix, c)) in new_cells.iter().enumerate() {
                if !prefix.is_empty() {
                    if highlighted {
                        out.push_str("\x1b[27m");
                        highlighted = false;
                    }
                    out.push_str(prefix);
                }
                let changed = old_cells.get(ci).map(|&(_, oc)| oc) != Some(c);
                if changed && !highlighted {
                    out.push_str("\x1b[7m");
                    highlighted = true;
                } else if !changed && highlighted {
                    out.push_str("\x1b[27m");
                    highlighted = false;
                }
                out.push(c);
            }
            if highlighted {
                out.push_str("\x1b[27m");
            }
            out.push_str(trailing);
        }
    }
    if !curr.is_empty() {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_parsers() {
        assert_eq!(parse_duration("0.5"), Some(Duration::from_millis(500)));
        assert_eq!(
            format_time_default(Duration::from_nanos(59_999_900_000)),
            "\nreal\t1m0.000s\nuser\t0m0.000s\nsys\t0m0.000s\n"
        );
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
        let mut diff_out = String::new();
        render_diff(
            &mut diff_out,
            "\x1b[31mabc\x1b[0m",
            "\x1b[31maXc\x1b[0m",
            10,
            true,
        );
        assert!(diff_out.contains("\x1b[31m") && diff_out.contains("\x1b[7mX\x1b[27m"));
        assert_eq!(parse_duration("2m"), Some(Duration::from_secs(120)));
        assert_eq!(parse_duration("-1"), None);
        assert_eq!(parse_signal("TERM"), Some(signal::SIGTERM));
        assert_eq!(parse_signal("SIGKILL"), Some(signal::SIGKILL));
        assert_eq!(parse_signal("9"), Some(9));
        assert_eq!(parse_signal("NOPE"), None);
    }

    #[test]
    fn ansi_escape_len_preserves_multibyte_utf8_boundaries() {
        let cases = [
            "\x1b",
            "\x1bé",
            "\x1b🦀",
            "\x1bM",
            "\x1b[31m",
            "\x1b[é",
            "\x1b[31é",
            "\x1b[31ém",
            "\x1b]0;café\x07ok",
            "\x1b]0;café\x1b\\ok",
            "\x1b]0;café",
        ];
        for s in cases {
            let n = ansi_escape_len(s);
            assert!(n >= 1 && n <= s.len(), "bad escape len {n} for {s:?}");
            assert!(
                s.is_char_boundary(n),
                "ansi_escape_len({s:?}) = {n} splits UTF-8 char boundary"
            );
            let _ = strip_ansi(s);
            let _ = split_ansi_cells(s);
        }

        assert_eq!(ansi_escape_len("\x1bé"), 1);
        assert_eq!(strip_ansi("\x1bé"), "é");
        assert_eq!(strip_ansi("a\x1bé\x1b🦀z"), "aé🦀z");
        assert_eq!(split_ansi_cells("\x1bé"), (vec![("\x1b", 'é')], ""));

        let mut diff_out = String::new();
        render_diff(&mut diff_out, "\x1béa", "\x1béb", 10, true);
        assert!(diff_out.contains("é"), "diff output lost 'é': {diff_out:?}");
        assert!(
            diff_out.contains("\x1b[7mb\x1b[27m"),
            "diff output missing highlight for 'b': {diff_out:?}"
        );
    }

    #[test]
    fn help_flags_return_zero() {
        for f in [env, nohup, printenv, time, timeout, watch] {
            assert_eq!(f(&[String::from("--help")]), 0);
        }
    }
}
