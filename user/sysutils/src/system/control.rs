//! `service`, `reboot`, `poweroff` and `halt`. All of them talk to init through
//! its local socket named `init`.
//!
//! The protocol is text. A command is one line, such as `restart sshd`. The
//! answer is any number of lines of data followed by `ok`, or a line
//! `error REASON`.

use fe_ulib::Errno;
use fe_ulib::io::{Read, Write};
use fe_ulib::net::LocalStream;
use fe_ulib::poll;
use fe_ulib::prelude::*;
use fe_ulib::sys::{self, Power};
use fe_ulib::time::Instant;
use fe_util::args::Command;

use crate::common::{self, Table};

/// The name of init's socket.
const SOCKET: &str = "init";
/// Stopping a service can take a while.
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long to wait after `ok` for more lines, when the connection stays open.
const SETTLE: Duration = Duration::from_millis(100);
/// The longest answer accepted.
const ANSWER_MAX: usize = 1 << 20;

/// Why init did not do what was asked.
#[derive(PartialEq, Eq, Debug)]
pub enum InitError {
    /// Init could not be reached.
    Unreachable(Errno),
    /// Init said no.
    Refused(String),
    /// The answer made no sense.
    Protocol(&'static str),
}

impl core::fmt::Display for InitError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            InitError::Unreachable(e) => write!(f, "init does not answer: {e}"),
            InitError::Refused(reason) => f.write_str(reason),
            InitError::Protocol(what) => write!(f, "bad answer from init: {what}"),
        }
    }
}

/// Is `answer` complete, judging by its last full line? `Some` with the outcome
/// if it is.
fn outcome(answer: &[u8]) -> Option<Result<(), String>> {
    let body = answer.strip_suffix(b"\n")?;
    let start = body.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let last = &body[start..];
    if last == b"ok" {
        Some(Ok(()))
    } else if last == b"error" {
        Some(Err("the request failed".into()))
    } else {
        let reason = last.strip_prefix(b"error ")?;
        Some(Err(common::sanitize_bytes(reason)))
    }
}

/// The data lines of a complete answer, without the final `ok`.
fn data_lines(answer: &[u8]) -> Vec<String> {
    let mut lines: Vec<String> = answer
        .split(|&b| b == b'\n')
        .map(common::sanitize_bytes)
        .collect();
    // The last piece is empty, the one before it is "ok".
    lines.truncate(lines.len().saturating_sub(2));
    lines
}

/// Send one command and collect the answer.
pub fn request(socket: &str, command: &str, timeout: Duration) -> Result<Vec<String>, InitError> {
    let mut stream = LocalStream::connect(socket).map_err(InitError::Unreachable)?;
    stream
        .set_write_timeout(Some(timeout))
        .and_then(|()| stream.write_all(format!("{command}\n").as_bytes()))
        .map_err(InitError::Unreachable)?;
    let deadline = Instant::now() + timeout;
    let mut answer = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let finished = outcome(&answer);
        let wait = match finished {
            Some(_) => SETTLE,
            None => deadline.saturating_duration_since(Instant::now()),
        };
        let ready = match poll::wait_readable(&stream, Some(wait)) {
            Ok(r) => r,
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(InitError::Unreachable(e)),
        };
        if !ready {
            if finished.is_some() {
                break;
            }
            return Err(InitError::Unreachable(Errno::ETIMEDOUT));
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => answer.extend_from_slice(&chunk[..n.min(chunk.len())]),
            Err(Errno::EINTR | Errno::EAGAIN) => {}
            Err(Errno::ECONNRESET) if finished.is_some() => break,
            Err(e) => return Err(InitError::Unreachable(e)),
        }
        if answer.len() > ANSWER_MAX {
            return Err(InitError::Protocol("too long"));
        }
    }
    match outcome(&answer) {
        Some(Ok(())) => Ok(data_lines(&answer)),
        Some(Err(reason)) => Err(InitError::Refused(reason)),
        None => Err(InitError::Protocol("it ended early")),
    }
}

/// `reboot`, `poweroff` and `halt`.
fn power(name: &'static str, about: &'static str, what: Power, args: &[String]) -> i32 {
    let command = Command::new(name).about(about).flag(
        'f',
        "force",
        "Tell the kernel directly, without stopping services",
    );
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    if m.flag("force") {
        return match sys::power(what) {
            Ok(()) => 0,
            Err(e) => common::fail(name, "cannot stop the system", e),
        };
    }
    match request(SOCKET, name, TIMEOUT) {
        Ok(_) => 0,
        Err(e @ InitError::Unreachable(_)) => {
            eprintln!("{name}: {e}");
            eprintln!("{name}: use -f to go to the kernel directly");
            1
        }
        Err(e) => common::fail(name, "init", e),
    }
}

pub fn reboot(args: &[String]) -> i32 {
    power(
        "reboot",
        "Stop the services and start the machine again.",
        Power::Reboot,
        args,
    )
}

pub fn poweroff(args: &[String]) -> i32 {
    power(
        "poweroff",
        "Stop the services and switch the machine off.",
        Power::Off,
        args,
    )
}

pub fn halt(args: &[String]) -> i32 {
    power(
        "halt",
        "Stop the services and the processors, power stays on.",
        Power::Halt,
        args,
    )
}

const ACTIONS: &[&str] = &[
    "list", "status", "start", "stop", "restart", "enable", "disable", "log",
];

/// Service names go into a line of the protocol, so they are kept simple.
fn valid_service(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'@'))
}

/// The action and the service from `ACTION NAME` or `NAME ACTION`.
fn service_request(words: &[String]) -> Result<(&str, Option<&str>), String> {
    let (action, name) = match words {
        [] => ("list", None),
        [one] => (one.as_str(), None),
        [first, second] => {
            if !ACTIONS.contains(&first.as_str()) && ACTIONS.contains(&second.as_str()) {
                (second.as_str(), Some(first.as_str()))
            } else {
                (first.as_str(), Some(second.as_str()))
            }
        }
        _ => return Err("too many arguments".into()),
    };
    if !ACTIONS.contains(&action) {
        return Err(format!("unknown action '{}'", common::sanitize(action)));
    }
    match (action, name) {
        ("list", Some(_)) => Err("list takes no service name".into()),
        ("list", None) => Ok((action, None)),
        (_, None) => Err(format!("{action} needs a service name")),
        (_, Some(n)) if !valid_service(n) => {
            Err(format!("'{}' is not a service name", common::sanitize(n)))
        }
        _ => Ok((action, name)),
    }
}

/// The lines `name state pid restarts uptime` as a table. Uptime is in seconds.
fn service_table(lines: &[String]) -> Vec<String> {
    let mut table = Table::new(&[false, false, true, true, true]);
    table.row(["NAME", "STATE", "PID", "RESTARTS", "UPTIME"]);
    for line in lines {
        let words: Vec<&str> = line.split_whitespace().collect();
        if let [name, state, pid, restarts, uptime] = words[..] {
            let pid = if pid == "0" { "-" } else { pid };
            let uptime = match uptime.parse::<u64>() {
                Ok(0) => "-".to_string(),
                Ok(s) => crate::system::basic::uptime_text(s),
                Err(_) => uptime.to_string(),
            };
            table.row([name, state, pid, restarts, &uptime]);
        } else if !words.is_empty() {
            table.row([line.as_str(), "", "", "", ""]);
        }
    }
    table.lines()
}

pub fn service(args: &[String]) -> i32 {
    let command = Command::new("service")
        .about("Look at and control the services that init runs.")
        .usage("[list | status NAME | start NAME | stop NAME | restart NAME | enable NAME | disable NAME | log NAME]")
        .positional("WORD", "An action and a service name", 0, 2);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let (action, name) = match service_request(m.positionals()) {
        Ok(found) => found,
        Err(message) => return common::usage("service", message),
    };
    let line = match name {
        Some(n) => format!("{action} {n}"),
        None => action.to_string(),
    };
    match request(SOCKET, &line, TIMEOUT) {
        Ok(lines) => {
            let shown = if action == "list" {
                service_table(&lines)
            } else {
                lines
            };
            for line in shown {
                println!("{line}");
            }
            0
        }
        Err(e) => common::fail("service", name.unwrap_or(action), e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::net::LocalListener;
    use fe_ulib::thread;

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    /// A stand in for init: answer one request with `pieces`, keeping the
    /// connection open for `linger`.
    fn serve(
        name: &str,
        pieces: &'static [&'static str],
        linger: Duration,
    ) -> thread::JoinHandle<String> {
        let listener = LocalListener::bind(name).unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut got = [0; 256];
            let n = stream.read(&mut got).unwrap();
            for piece in pieces {
                stream.write_all(piece.as_bytes()).unwrap();
                thread::sleep(Duration::from_millis(20));
            }
            thread::sleep(linger);
            String::from_utf8_lossy(&got[..n]).into_owned()
        })
    }

    fn unique(what: &str) -> String {
        format!("sysutils-test-{what}-{}", fe_ulib::process::id())
    }

    #[test]
    fn answers_end_at_ok_even_when_init_keeps_the_line_open() {
        let name = unique("ok");
        let server = serve(
            &name,
            &["sshd running 12 0 3", "600\nok\nx y 0 0 0\n", "ok\n"],
            Duration::from_millis(600),
        );
        let start = Instant::now();
        let lines = request(&name, "list", Duration::from_secs(5)).unwrap();
        // A data line that says "ok" does not cut the answer short.
        assert_eq!(lines, ["sshd running 12 0 3600", "ok", "x y 0 0 0"]);
        assert!(start.elapsed() < Duration::from_millis(550));
        assert_eq!(server.join().unwrap(), "list\n");
    }

    #[test]
    fn refusals_and_broken_answers() {
        let name = unique("no");
        let server = serve(&name, &["error no such service\x1b[2J\n"], Duration::ZERO);
        assert_eq!(
            request(&name, "start x", Duration::from_secs(5)),
            Err(InitError::Refused("no such service?[2J".into()))
        );
        server.join().unwrap();

        let name = unique("cut");
        let server = serve(&name, &["half a li"], Duration::ZERO);
        assert_eq!(
            request(&name, "list", Duration::from_secs(5)),
            Err(InitError::Protocol("it ended early"))
        );
        server.join().unwrap();

        let name = unique("slow");
        let server = serve(&name, &["data\n"], Duration::from_millis(500));
        assert_eq!(
            request(&name, "list", Duration::from_millis(200)),
            Err(InitError::Unreachable(Errno::ETIMEDOUT))
        );
        server.join().unwrap();

        assert!(matches!(
            request(&unique("nobody"), "list", Duration::from_secs(1)),
            Err(InitError::Unreachable(Errno::ECONNREFUSED))
        ));
    }

    #[test]
    fn service_arguments_in_either_order() {
        let words = owned(&["sshd", "restart"]);
        assert_eq!(service_request(&words), Ok(("restart", Some("sshd"))));
        assert_eq!(service_request(&[]), Ok(("list", None)));
        for bad in [
            &["restart"][..],
            &["dance", "sshd"],
            &["list", "sshd"],
            &["stop", "a b"],
            &["stop", "x\nhalt"],
        ] {
            assert!(service_request(&owned(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_service_list_is_a_table() {
        let lines = owned(&["netd running 3 1 3660", "httpd stopped 0 0 0", "odd"]);
        let table = service_table(&lines);
        assert_eq!(
            table[1].split_whitespace().collect::<Vec<_>>(),
            ["netd", "running", "3", "1", "1:01"]
        );
        assert_eq!(
            table[2].split_whitespace().collect::<Vec<_>>(),
            ["httpd", "stopped", "-", "0", "-"]
        );
        assert_eq!(table[3], "odd");
    }
}
