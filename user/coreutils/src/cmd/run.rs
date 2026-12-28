//! `env`, `printenv`, `time`, `timeout`, `nohup`, `watch`: run commands in modified contexts.

use alloc::collections::BTreeMap;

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

    // Normalize standalone leading `-` to `-i`, as POSIX `env -` specifies.
    let mut expanded: Vec<String> = Vec::with_capacity(args.len());
    let mut i = 0;
    let mut before_cmd = true;
    while i < args.len() {
        let a = &args[i];
        if before_cmd && a == "-" {
            expanded.push(String::from("-i"));
        } else {
            if before_cmd && (a == "--" || !a.starts_with('-')) {
                before_cmd = false;
            }
            expanded.push(a.clone());
        }
        i += 1;
    }

    let matches = match options(&command, &expanded) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let mut clear_env = matches.flag("ignore-environment");
    let mut null_term = matches.flag("null");
    let mut unsets: Vec<String> = matches.values("unset").to_vec();
    let mut chdir: Option<String> = matches.value("chdir").map(String::from);
    let mut extra_pos: Vec<String> = Vec::new();

    for split_s in matches.values("split-string") {
        match shell::split(split_s) {
            Ok(parts) => {
                let mut si = 0;
                while si < parts.len() {
                    match parts[si].as_str() {
                        "-i" | "--ignore-environment" => clear_env = true,
                        "-0" | "--null" => null_term = true,
                        "-u" | "--unset" => {
                            si += 1;
                            if let Some(v) = parts.get(si) {
                                unsets.push(v.clone());
                            } else {
                                return usage("env", "option '-u' needs a value");
                            }
                        }
                        "-C" | "--chdir" => {
                            si += 1;
                            if let Some(v) = parts.get(si) {
                                chdir = Some(v.clone());
                            } else {
                                return usage("env", "option '-C' needs a value");
                            }
                        }
                        _ => {
                            extra_pos.extend(parts[si..].iter().cloned());
                            break;
                        }
                    }
                    si += 1;
                }
            }
            Err(e) => return usage("env", format_args!("invalid -S string: {e}")),
        }
    }
    extra_pos.extend(matches.positionals().iter().cloned());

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
            return usage("env", "must specify command with --chdir");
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
        return usage("env", "cannot specify --null (-0) with command");
    }

    let mut proc = ProcCommand::new(&cmd_args[0]);
    proc.args(&cmd_args[1..]);
    proc.env_clear();
    proc.envs(env_map.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    if let Some(dir) = &chdir {
        proc.current_dir(dir);
    }
    match proc.status() {
        Ok(status) => status.shell_code(),
        Err(e) => {
            warn!("env", "{}: {e}", quote(&cmd_args[0]));
            spawn_error_code(e)
        }
    }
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
    let secs = elapsed.as_secs_f64();

    let report = if matches.flag("portability") {
        format!("real {secs:.2}\nuser 0.00\nsys 0.00\n")
    } else {
        let mins = elapsed.as_secs() / 60;
        let rem = secs - (mins * 60) as f64;
        format!("\nreal\t{mins}m{rem:.3}s\nuser\t0m0.000s\nsys\t0m0.000s\n")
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
    if !foreground {
        let _ = process::kill(-pid, sig);
    }
    let _ = process::kill(pid, sig);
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
        return usage("nohup", "missing operand");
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
    let interval = Duration::from_secs_f64(interval_secs);
    let no_title = matches.flag("no-title");
    let diffs = matches.flag("differences");
    let errexit = matches.flag("errexit");
    let chgexit = matches.flag("chgexit");
    let direct_exec = matches.flag("exec");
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
                (
                    out.status.success(),
                    out.status.shell_code(),
                    String::from_utf8_lossy(&combined).into_owned(),
                )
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
            render_diff(&mut frame, prev, &body, avail_rows);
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

fn render_diff(out: &mut String, prev: &str, curr: &str, max_rows: usize) {
    let prev_lines: Vec<&str> = prev.lines().collect();
    for (row, line) in curr.lines().take(max_rows).enumerate() {
        if row > 0 {
            out.push('\n');
        }
        let old = prev_lines.get(row).copied().unwrap_or("");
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
        assert_eq!(parse_duration("2m"), Some(Duration::from_secs(120)));
        assert_eq!(parse_duration("-1"), None);
        assert_eq!(parse_signal("TERM"), Some(signal::SIGTERM));
        assert_eq!(parse_signal("SIGKILL"), Some(signal::SIGKILL));
        assert_eq!(parse_signal("9"), Some(9));
        assert_eq!(parse_signal("NOPE"), None);
    }

    #[test]
    fn help_flags_return_zero() {
        for f in [env, nohup, printenv, time, timeout, watch] {
            assert_eq!(f(&[String::from("--help")]), 0);
        }
    }
}
