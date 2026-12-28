//! These run real programs of the laptop through the same interface that
//! Ferrite programs use.

use super::*;
use crate::time::{Duration, Instant};
use alloc::string::ToString;

fn sh(script: &str) -> Command {
    let mut c = Command::new("sh");
    c.args(["-c", script]);
    c
}

fn text(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap()
}

#[test]
fn output_captures_both_streams_and_the_code() {
    let out = sh("echo out; echo err >&2; exit 3").output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(!out.status.success());
    assert_eq!(out.status.to_string(), "exit status: 3");
    assert_eq!((text(&out.stdout), text(&out.stderr)), ("out\n", "err\n"));
}

#[test]
fn large_output_on_both_streams_does_not_deadlock() {
    let out = sh("head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!((out.stdout.len(), out.stderr.len()), (300_000, 300_000));
}

#[test]
fn input_goes_through_a_pipe() {
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"round trip")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(text(&out.stdout), "round trip");
}

#[test]
fn a_pipeline_of_two_children() {
    let mut first = sh("printf 'b\\na\\n'")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = Command::new("sort")
        .stdin(first.stdout.take().unwrap())
        .output()
        .unwrap();
    assert!(first.wait().unwrap().success());
    assert_eq!(text(&out.stdout), "a\nb\n");
}

#[test]
fn environment_and_directory_are_passed_on() {
    crate::env::set_var("ULIB_PARENT", "inherited");
    let out = sh("echo $ULIB_PARENT $ULIB_CHILD; pwd")
        .env("ULIB_CHILD", "set")
        .current_dir("/")
        .output()
        .unwrap();
    assert_eq!(text(&out.stdout), "inherited set\n/\n");
    let out = Command::new("/usr/bin/env")
        .env_clear()
        .env("ONLY", "this")
        .output()
        .unwrap();
    assert_eq!(text(&out.stdout), "ONLY=this\n");
    let out = sh("echo [$ULIB_PARENT]")
        .env_remove("ULIB_PARENT")
        .output()
        .unwrap();
    assert_eq!(text(&out.stdout), "[]\n");
    assert_eq!(sh("").env("A=B", "x").status().err(), Some(Errno::EINVAL));
}

#[test]
fn extra_descriptors_arrive_under_their_numbers_and_others_do_not() {
    let (mut read_a, write_a) = io::pipe().unwrap();
    let (mut read_b, write_b) = io::pipe().unwrap();
    let (_read_c, write_c) = io::pipe().unwrap();
    // The numbers cross: what the parent calls b becomes a's number.
    let (a, b, c) = (
        write_a.as_raw_fd(),
        write_b.as_raw_fd(),
        write_c.as_raw_fd(),
    );
    let script = alloc::format!(
        "echo one >/proc/self/fd/{b}; echo two >/proc/self/fd/{a}; \
         test -e /proc/self/fd/{c} && echo leaked; true"
    );
    let out = sh(&script)
        .fd(b, &write_a)
        .fd(a, &write_b)
        .output()
        .unwrap();
    assert_eq!(text(&out.stdout), "", "{}", text(&out.stderr));
    drop((write_a, write_b));
    let mut got = String::new();
    read_a.read_to_string(&mut got).unwrap();
    assert_eq!(got, "one\n");
    got.clear();
    read_b.read_to_string(&mut got).unwrap();
    assert_eq!(got, "two\n");
}

#[test]
fn path_lookup_and_start_errors() {
    assert_eq!(
        find_program("sh", Some("/nowhere:/bin")),
        Ok("/bin/sh".into())
    );
    assert_eq!(
        find_program("no-such-program", Some("/bin")),
        Err(Errno::ENOENT)
    );
    assert_eq!(find_program("passwd", Some("/etc")), Err(Errno::EACCES));
    assert_eq!(find_program("./x", None), Ok("./x".into()));
    assert_eq!(find_program("", None), Err(Errno::ENOENT));
    // Failures after the lookup come back from the child itself.
    assert_eq!(
        Command::new("/no/such/file").spawn().err(),
        Some(Errno::ENOENT)
    );
    assert_eq!(
        Command::new("/etc/passwd").spawn().err(),
        Some(Errno::EACCES)
    );
    assert_eq!(
        sh("").current_dir("/no/dir").status().err(),
        Some(Errno::ENOENT)
    );
    if getuid() != 0 {
        assert_eq!(sh("").uid(0).status().err(), Some(Errno::EPERM));
    }
}

#[test]
fn kill_and_try_wait() {
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    assert_eq!(child.try_wait(), Ok(None));
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(SIGKILL));
    assert_eq!(status.shell_code(), 137);
    assert_eq!(status.code(), None);
    assert_eq!(child.try_wait(), Ok(Some(status)));
    child.kill().unwrap();
}

#[test]
fn stopped_children_are_reported_when_asked_for() {
    let mut child = Command::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    assert_eq!(getpgid(pid), Ok(pid));
    kill(pid, crate::signal::SIGSTOP).unwrap();
    let (got, status) = waitpid(pid, WUNTRACED).unwrap().unwrap();
    assert_eq!(got, child.id());
    assert_eq!(status.stopped_signal(), Some(crate::signal::SIGSTOP));
    kill(pid, crate::signal::SIGCONT).unwrap();
    assert!(waitpid(pid, WUNTRACED).unwrap().unwrap().1.continued());
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_new_session_gets_its_controlling_terminal() {
    let pty = crate::term::Pty::open().unwrap();
    let mut child = sh("echo through-the-terminal >/dev/tty")
        .stdin(Stdio::Fd(pty.slave.as_raw_fd()))
        .stdout(Stdio::Fd(pty.slave.as_raw_fd()))
        .stderr(Stdio::Fd(pty.slave.as_raw_fd()))
        .controlling_terminal(0)
        .spawn()
        .unwrap();
    let mut master = &pty.master;
    let mut got = Vec::new();
    let start = Instant::now();
    while !got.windows(20).any(|w| w == b"through-the-terminal") {
        assert!(start.elapsed() < Duration::from_secs(10), "{got:?}");
        if crate::poll::wait_readable(&master, Some(Duration::from_millis(100))).unwrap() {
            let mut buf = [0; 256];
            let n = master.read(&mut buf).unwrap();
            got.extend_from_slice(&buf[..n]);
        }
    }
    assert!(child.wait().unwrap().success());
}
