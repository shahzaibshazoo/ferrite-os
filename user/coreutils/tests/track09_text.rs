//! Track 9 integration, differential, edge-case and PTY tests for text coreutils:
//! cat, head, nl, rev, tac, wc, tr, tail, sort, uniq, cmp, diff, grep, sed, less.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use fe_ulib::io::{Read as URead, Write as UWrite};
use fe_ulib::poll::{AsFd, wait_readable};
use fe_ulib::process::{Command as UCommand, Stdio as UStdio};
use fe_ulib::term::Pty;

static TMP_ID: AtomicUsize = AtomicUsize::new(0);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_coreutils")
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ferrite-coreutils-t09-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&p, bytes).expect("write fixture");
        p
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_ferrite(cmd: &str, args: &[&str], stdin_data: Option<&[u8]>, cwd: Option<&Path>) -> Output {
    let mut c = Command::new(bin());
    c.arg(cmd).args(args);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    c.env("LC_ALL", "C.UTF-8");
    if stdin_data.is_some() {
        c.stdin(Stdio::piped());
    } else {
        c.stdin(Stdio::null());
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().expect("spawn ferrite coreutils");
    if let Some(data) = stdin_data {
        let mut sin = child.stdin.take().expect("stdin pipe");
        sin.write_all(data).expect("write stdin");
    }
    child.wait_with_output().expect("wait ferrite coreutils")
}

fn find_gnu(cmd: &str) -> Option<PathBuf> {
    for dir in ["/usr/bin", "/bin"] {
        let p = Path::new(dir).join(cmd);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn run_gnu(
    cmd: &str,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    cwd: Option<&Path>,
) -> Option<Output> {
    let exe = find_gnu(cmd)?;
    let mut c = Command::new(exe);
    c.args(args);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    c.env("LC_ALL", "C.UTF-8");
    if stdin_data.is_some() {
        c.stdin(Stdio::piped());
    } else {
        c.stdin(Stdio::null());
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().ok()?;
    if let Some(data) = stdin_data {
        let mut sin = child.stdin.take().expect("gnu stdin pipe");
        sin.write_all(data).expect("write gnu stdin");
    }
    child.wait_with_output().ok()
}

fn assert_matches_gnu(cmd: &str, args: &[&str], stdin_data: Option<&[u8]>, cwd: Option<&Path>) {
    let ours = run_ferrite(cmd, args, stdin_data, cwd);
    let Some(gnu) = run_gnu(cmd, args, stdin_data, cwd) else {
        return;
    };
    assert_eq!(
        ours.status.code(),
        gnu.status.code(),
        "exit code mismatch for `{cmd} {}`\nours stderr: {}\ngnu  stderr: {}",
        args.join(" "),
        String::from_utf8_lossy(&ours.stderr),
        String::from_utf8_lossy(&gnu.stderr)
    );
    assert_eq!(
        ours.stdout,
        gnu.stdout,
        "stdout mismatch for `{cmd} {}`\nours: {:?}\ngnu : {:?}",
        args.join(" "),
        String::from_utf8_lossy(&ours.stdout),
        String::from_utf8_lossy(&gnu.stdout)
    );
}

fn spawn_on_pty(pty: &Pty, args: &[&str]) -> fe_ulib::process::Child {
    let mut cmd = UCommand::new(bin());
    cmd.args(args);
    cmd.stdin(UStdio::Fd(pty.slave.as_raw_fd()))
        .stdout(UStdio::Fd(pty.slave.as_raw_fd()))
        .stderr(UStdio::Fd(pty.slave.as_raw_fd()))
        .controlling_terminal(0);
    cmd.spawn().expect("spawn on pty")
}

fn read_pty_until(pty: &Pty, needle: &str, timeout: Duration, acc: &mut Vec<u8>) -> bool {
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    loop {
        if String::from_utf8_lossy(acc).contains(needle) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let rem = deadline - now;
        match wait_readable(&pty.master, Some(rem.min(Duration::from_millis(100)))) {
            Ok(true) => match (&pty.master).read(&mut buf) {
                Ok(0) => return String::from_utf8_lossy(acc).contains(needle),
                Ok(n) => acc.extend_from_slice(&buf[..n]),
                Err(_) => return String::from_utf8_lossy(acc).contains(needle),
            },
            Ok(false) => {}
            Err(_) => return String::from_utf8_lossy(acc).contains(needle),
        }
    }
}

fn drain_pty(pty: &Pty, timeout: Duration, acc: &mut Vec<u8>) {
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        match wait_readable(&pty.master, Some(Duration::from_millis(30))) {
            Ok(true) => match (&pty.master).read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => acc.extend_from_slice(&buf[..n]),
            },
            _ => break,
        }
    }
}

#[test]
fn help_exit_codes_and_style_rules_all_15_commands() {
    let cmds = [
        "cat", "head", "nl", "rev", "tac", "wc", "tr", "tail", "sort", "uniq", "cmp", "diff",
        "grep", "sed", "less",
    ];
    for cmd in cmds {
        let out = run_ferrite(cmd, &["--help"], None, None);
        assert_eq!(out.status.code(), Some(0), "{cmd} --help failed");
        let text = String::from_utf8(out.stdout).expect("utf8 help");
        assert!(
            text.contains("Usage:"),
            "{cmd} --help missing Usage: {text}"
        );
        assert!(!text.contains(';'), "{cmd} --help has semicolon: {text}");
        assert!(
            !text.contains('\u{2014}'),
            "{cmd} --help has em dash: {text}"
        );

        // Unknown long flag returns exit 2.
        let bad = run_ferrite(cmd, &["--definitely-not-a-flag"], None, None);
        assert_eq!(
            bad.status.code(),
            Some(2),
            "{cmd} bad flag should exit 2, got {:?}",
            bad.status.code()
        );
        let err = String::from_utf8_lossy(&bad.stderr);
        assert!(!err.is_empty(), "{cmd} bad flag produced empty stderr");
    }
}

#[test]
fn cat_differential_and_edge_cases() {
    let tmp = TempDir::new("cat");
    let f1 = tmp.write("a.txt", b"alpha\n\n\nbeta\tgamma\nno_nl");
    let f2 = tmp.write("b.txt", b"\nsecond\n");
    let empty = tmp.write("empty.txt", b"");
    let binf = tmp.write(
        "bin.dat",
        &[0x00, 0x01, b'A', 0x7f, 0x80, 0xfe, 0xff, b'\n'],
    );
    let space = tmp.write("has space.txt", b"spaced line\n");
    let dash = tmp.write("-leading.txt", b"dashed\n");

    let f1s = f1.to_str().unwrap();
    let f2s = f2.to_str().unwrap();
    let es = empty.to_str().unwrap();
    let bs = binf.to_str().unwrap();
    let sps = space.to_str().unwrap();

    for args in [
        vec![f1s],
        vec![f1s, f2s],
        vec![es],
        vec![bs],
        vec![sps],
        vec!["-n", f1s],
        vec!["-b", f1s],
        vec!["-s", f1s],
        vec!["-n", "-s", f1s],
        vec!["-b", "-s", f1s],
        vec!["-E", f1s],
        vec!["-T", f1s],
        vec!["-v", bs],
        vec!["-A", bs],
        vec!["-e", bs],
        vec!["-t", bs],
        vec!["-u", f1s],
        vec!["-n", f1s, f2s],
    ] {
        assert_matches_gnu("cat", &args, None, None);
    }

    // Stdin `-` interleaved with files.
    assert_matches_gnu("cat", &[f2s, "-", f2s], Some(b"from_stdin\n"), None);

    // File name starting with `-` after `--`.
    assert_matches_gnu("cat", &["--", "-leading.txt"], None, Some(&tmp.path));
    let _ = dash;

    // Missing file continues to next file and returns 1.
    let out = run_ferrite("cat", &["missing.txt", f2s], None, Some(&tmp.path));
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"\nsecond\n");
    assert!(!out.stderr.is_empty());
}

#[test]
fn head_differential_and_edge_cases() {
    let tmp = TempDir::new("head");
    let mut lines = String::new();
    for i in 1..=25 {
        lines.push_str(&format!("line {i:02}\n"));
    }
    let f1 = tmp.write("f1.txt", lines.as_bytes());
    let f2 = tmp.write("f2.txt", b"one\ntwo\nthree");
    let empty = tmp.write("empty.txt", b"");
    let binf = tmp.write("bin.dat", b"a\0b\0c\0d\0");

    let f1s = f1.to_str().unwrap();
    let f2s = f2.to_str().unwrap();
    let es = empty.to_str().unwrap();
    let bs = binf.to_str().unwrap();

    for args in [
        vec![f1s],
        vec!["-n", "5", f1s],
        vec!["-n", "0", f1s],
        vec!["-n", "-20", f1s],
        vec!["-n", "-30", f1s],
        vec!["-c", "12", f1s],
        vec!["-c", "0", f1s],
        vec!["-c", "-10", f1s],
        vec!["-n", "2", f1s, f2s],
        vec!["-q", "-n", "2", f1s, f2s],
        vec!["-v", "-n", "2", f2s],
        vec!["-n", "5", es],
        vec!["-z", "-n", "2", bs],
        vec!["-c", "4", bs],
    ] {
        assert_matches_gnu("head", &args, None, None);
    }

    assert_matches_gnu("head", &["-n", "3"], Some(b"a\nb\nc\nd\ne\n"), None);
    assert_matches_gnu("head", &["-n", "-2"], Some(b"a\nb\nc\nd\n"), None);
}

#[test]
fn nl_differential_and_edge_cases() {
    let tmp = TempDir::new("nl");
    let f1 = tmp.write("f1.txt", b"first\n\nsecond\nalpha\n\nthird");
    let empty = tmp.write("empty.txt", b"");
    let f1s = f1.to_str().unwrap();
    let es = empty.to_str().unwrap();

    for args in [
        vec![f1s],
        vec!["-b", "a", f1s],
        vec!["-b", "t", f1s],
        vec!["-b", "n", f1s],
        vec!["-b", "p^a", f1s],
        vec!["-n", "ln", f1s],
        vec!["-n", "rn", f1s],
        vec!["-n", "rz", f1s],
        vec!["-w", "3", "-s", ": ", f1s],
        vec!["-v", "10", "-i", "5", "-b", "a", f1s],
        vec![es],
    ] {
        assert_matches_gnu("nl", &args, None, None);
    }
    assert_matches_gnu("nl", &["-b", "a"], Some(b"x\n\ny\n"), None);
}

#[test]
fn rev_and_tac_differential_and_edge_cases() {
    let tmp = TempDir::new("revtac");
    let f1 = tmp.write(
        "utf8.txt",
        "hello\ncaf\u{00e9}\n\u{4e2d}\u{6587}\nno_nl".as_bytes(),
    );
    let f2 = tmp.write("sep.txt", b"one::two::three::");
    let empty = tmp.write("empty.txt", b"");

    let f1s = f1.to_str().unwrap();
    let f2s = f2.to_str().unwrap();
    let es = empty.to_str().unwrap();

    for args in [vec![f1s], vec![es], vec![f1s, f1s]] {
        assert_matches_gnu("rev", &args, None, None);
    }
    assert_matches_gnu("rev", &[], Some("abc\n123\n".as_bytes()), None);

    for args in [
        vec![f1s],
        vec![es],
        vec!["-s", "::", f2s],
        vec!["-b", "-s", "::", f2s],
        vec!["-b", f1s],
    ] {
        assert_matches_gnu("tac", &args, None, None);
    }
    assert_matches_gnu("tac", &[], Some(b"first\nsecond\nthird\n"), None);
}

#[test]
fn wc_differential_and_edge_cases() {
    let tmp = TempDir::new("wc");
    let f1 = tmp.write("a.txt", b"hello world\nsecond\tline\nthird");
    let f2 = tmp.write("b.txt", "caf\u{00e9} \u{4e2d}\u{6587}\n".as_bytes());
    let empty = tmp.write("empty.txt", b"");

    let f1s = f1.to_str().unwrap();
    let f2s = f2.to_str().unwrap();
    let es = empty.to_str().unwrap();

    for args in [
        vec![f1s],
        vec!["-l", f1s],
        vec!["-w", f1s],
        vec!["-c", f1s],
        vec!["-m", f2s],
        vec!["-L", f1s],
        vec!["-l", "-w", "-c", f1s, f2s],
        vec![es],
        vec![f1s, es, f2s],
    ] {
        assert_matches_gnu("wc", &args, None, None);
    }
    assert_matches_gnu("wc", &["-l", "-w", "-c"], Some(b"one two\nthree\n"), None);
    assert_matches_gnu("wc", &["-c"], Some(b""), None);

    // UTF-8 char count and display width check (independent of host C locale).
    let out = run_ferrite("wc", &["-m", "-L", f2s], None, None);
    assert_eq!(out.status.code(), Some(0));
    let s = String::from_utf8(out.stdout).unwrap();
    let nums: Vec<usize> = s
        .split_whitespace()
        .take(2)
        .map(|t| t.parse().unwrap())
        .collect();
    assert_eq!(
        nums,
        vec![8, 9],
        "expected 8 chars and display width 9: {s}"
    );
}

#[test]
fn tr_differential_and_edge_cases() {
    let cases: &[(&[&str], &[u8])] = &[
        (&["a-z", "A-Z"], b"Hello, World! 123\n"),
        (&["-d", "0-9"], b"a1b2c3d4\n"),
        (&["-s", " "], b"too    many   spaces\n"),
        (&["-s", "a-z", "A-Z"], b"aaabbbccc\n"),
        (&["-ds", "0-9", " "], b"a11   b22  c\n"),
        (&["-c", "a-z\n", "_"], b"abc123def!@#\n"),
        (&["-cd", "0-9\n"], b"phone: 555-1234\n"),
        (&["-t", "a-z", "ABC"], b"abcdef\n"),
        (&["[:lower:]", "[:upper:]"], b"ferrite os\n"),
        (&["-d", "[:space:]"], b"a b\tc\nd\n"),
        (&["a-d", "[x*2]yz"], b"abcd\n"),
        (&["a-z", "[_*]"], b"hello\n"),
        (&["\\000", "X"], b"a\0b\0c\n"),
        (&["a-z", "A-Z"], b""),
    ];
    for (args, input) in cases {
        assert_matches_gnu("tr", args, Some(input), None);
    }
}

#[test]
fn tail_differential_and_live_follow() {
    let tmp = TempDir::new("tail");
    let mut lines = String::new();
    for i in 1..=25 {
        lines.push_str(&format!("row {i:02}\n"));
    }
    let f1 = tmp.write("f1.txt", lines.as_bytes());
    let f2 = tmp.write("f2.txt", b"a\nb\nc");
    let empty = tmp.write("empty.txt", b"");
    let binf = tmp.write("bin.dat", b"x\0y\0z\0");

    let f1s = f1.to_str().unwrap();
    let f2s = f2.to_str().unwrap();
    let es = empty.to_str().unwrap();
    let bs = binf.to_str().unwrap();

    for args in [
        vec![f1s],
        vec!["-n", "5", f1s],
        vec!["-n", "+22", f1s],
        vec!["-n", "0", f1s],
        vec!["-c", "15", f1s],
        vec!["-c", "+150", f1s],
        vec!["-c", "0", f1s],
        vec!["-n", "2", f1s, f2s],
        vec!["-q", "-n", "2", f1s, f2s],
        vec!["-v", "-n", "2", f2s],
        vec!["-n", "5", es],
        vec!["-z", "-n", "2", bs],
    ] {
        assert_matches_gnu("tail", &args, None, None);
    }

    assert_matches_gnu("tail", &["-n", "3"], Some(b"1\n2\n3\n4\n5\n"), None);
    assert_matches_gnu("tail", &["-n", "+3"], Some(b"1\n2\n3\n4\n5\n"), None);

    // Live `-f` follow test with PID exit or explicit termination after verifying appended bytes.
    let log = tmp.write("live.log", b"boot\n");
    let mut child = Command::new(bin())
        .args(["tail", "-f", "-s", "0.05", "-n", "1", log.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tail -f");
    thread::sleep(Duration::from_millis(120));
    {
        let mut f = fs::OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(b"appended-event\n").unwrap();
        f.flush().unwrap();
    }
    thread::sleep(Duration::from_millis(200));
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("boot\n") && text.contains("appended-event\n"),
        "tail -f missed appended content: {text:?}"
    );
}

#[test]
fn sort_and_uniq_differential_and_edge_cases() {
    let tmp = TempDir::new("sortuniq");
    let basic = tmp.write("basic.txt", b"banana\napple\nCherry\napple\ndate\n");
    let nums = tmp.write("nums.txt", b"10\n2\n-5\n0\n2.5\n100\n-0.5\n");
    let human = tmp.write("human.txt", b"10M\n500K\n2G\n100\n1K\n");
    let months = tmp.write("months.txt", b"Dec\nJan\nMar\nFeb\nunknown\nOct\n");
    let csv = tmp.write("csv.txt", b"b,20\na,100\nc,3\nd,20\n");
    let ver = tmp.write("ver.txt", b"v1.10\nv1.2\nv1.1\nv2.0\n");
    let sorted1 = tmp.write("s1.txt", b"a\nc\ne\n");
    let sorted2 = tmp.write("s2.txt", b"b\nd\nf\n");
    let empty = tmp.write("empty.txt", b"");
    let nonl = tmp.write("nonl.txt", b"z\na\nm");

    let bs = basic.to_str().unwrap();
    let ns = nums.to_str().unwrap();
    let hs = human.to_str().unwrap();
    let ms = months.to_str().unwrap();
    let cs = csv.to_str().unwrap();
    let vs = ver.to_str().unwrap();
    let s1s = sorted1.to_str().unwrap();
    let s2s = sorted2.to_str().unwrap();
    let es = empty.to_str().unwrap();
    let nls = nonl.to_str().unwrap();

    for args in [
        vec![bs],
        vec!["-r", bs],
        vec!["-u", bs],
        vec!["-f", bs],
        vec!["-n", ns],
        vec!["-n", "-r", ns],
        vec!["-g", ns],
        vec!["-h", hs],
        vec!["-M", ms],
        vec!["-V", vs],
        vec!["-t", ",", "-k", "2,2n", "-k", "1,1", cs],
        vec!["-t", ",", "-k", "2,2n", "-s", cs],
        vec!["-m", s1s, s2s],
        vec!["-c", s1s],
        vec!["-C", bs],
        vec![es],
        vec![nls],
    ] {
        assert_matches_gnu("sort", &args, None, None);
    }

    // In-place `-o` writing back to same file.
    let inplace = tmp.write("inplace.txt", b"3\n1\n2\n");
    let ip = inplace.to_str().unwrap();
    let out = run_ferrite("sort", &["-o", ip, ip], None, None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read(&inplace).unwrap(), b"1\n2\n3\n");

    // uniq differential tests.
    let ufile = tmp.write(
        "uniq.txt",
        b"alpha\nalpha\nALPHA\nbeta\ngamma\ngamma\ngamma\ndelta\n",
    );
    let ufield = tmp.write("ufield.txt", b"1 foo\n2 foo\n3 bar\n4 bar\n5 baz\n");
    let us = ufile.to_str().unwrap();
    let ufs = ufield.to_str().unwrap();

    for args in [
        vec![us],
        vec!["-c", us],
        vec!["-d", us],
        vec!["-D", us],
        vec!["-u", us],
        vec!["-i", us],
        vec!["-i", "-c", us],
        vec!["-f", "1", ufs],
        vec!["-s", "2", ufs],
        vec!["-w", "3", us],
        vec![es],
    ] {
        assert_matches_gnu("uniq", &args, None, None);
    }

    // uniq with output file argument.
    let uout = tmp.path("uniq_out.txt");
    let out = run_ferrite("uniq", &[us, uout.to_str().unwrap()], None, None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        fs::read(&uout).unwrap(),
        b"alpha\nALPHA\nbeta\ngamma\ndelta\n"
    );
}

#[test]
fn cmp_and_diff_differential_and_edge_cases() {
    let tmp = TempDir::new("cmpdiff");
    let a = tmp.write("a.txt", b"line1\nline2\nline3\nline4\n");
    let b = tmp.write("b.txt", b"line1\nlineX\nline3\nline4\n");
    let a_copy = tmp.write("a_copy.txt", b"line1\nline2\nline3\nline4\n");
    let short = tmp.write("short.txt", b"line1\n");
    let bin1 = tmp.write("bin1.dat", &[0, 1, 2, 3, 4]);
    let bin2 = tmp.write("bin2.dat", &[0, 1, 9, 3, 4]);
    let case1 = tmp.write("case1.txt", b"Hello World\n  spaced  line\n\nend\n");
    let case2 = tmp.write("case2.txt", b"hello world\n spaced line\nend\n");
    let nonl1 = tmp.write("nonl1.txt", b"same\nlast1");
    let nonl2 = tmp.write("nonl2.txt", b"same\nlast2");

    let as_ = a.to_str().unwrap();
    let bs = b.to_str().unwrap();
    let acs = a_copy.to_str().unwrap();
    let shs = short.to_str().unwrap();
    let b1s = bin1.to_str().unwrap();
    let b2s = bin2.to_str().unwrap();
    let c1s = case1.to_str().unwrap();
    let c2s = case2.to_str().unwrap();
    let n1s = nonl1.to_str().unwrap();
    let n2s = nonl2.to_str().unwrap();

    // cmp differential tests.
    for args in [
        vec![as_, acs],
        vec![as_, bs],
        vec!["-s", as_, bs],
        vec!["-s", as_, acs],
        vec!["-l", b1s, b2s],
        vec!["-n", "2", b1s, b2s],
        vec!["-i", "3", b1s, b2s],
    ] {
        assert_matches_gnu("cmp", &args, None, None);
    }
    // cmp on EOF (shorter file) returns exit 1.
    let eof_cmp = run_ferrite("cmp", &[shs, as_], None, None);
    assert_eq!(eof_cmp.status.code(), Some(1));
    // cmp on missing file returns exit 2.
    let miss_cmp = run_ferrite("cmp", &["nope.txt", as_], None, Some(&tmp.path));
    assert_eq!(miss_cmp.status.code(), Some(2));

    // diff normal, unified, brief, ignore flags, binary, recursive.
    for args in [
        vec![as_, acs],
        vec![as_, bs],
        vec!["-q", as_, bs],
        vec!["-q", as_, acs],
        vec!["-i", "-w", "-B", c1s, c2s],
        vec![n1s, n2s],
    ] {
        assert_matches_gnu("diff", &args, None, None);
    }

    // Unified diff: compare body lines after the 2 timestamp header lines (`---`/`+++`).
    let ours_u = run_ferrite("diff", &["-u", as_, bs], None, None);
    assert_eq!(ours_u.status.code(), Some(1));
    if let Some(gnu_u) = run_gnu("diff", &["-u", as_, bs], None, None) {
        assert_eq!(gnu_u.status.code(), Some(1));
        let o_lines: Vec<&str> = std::str::from_utf8(&ours_u.stdout)
            .unwrap()
            .lines()
            .skip(2)
            .collect();
        let g_lines: Vec<&str> = std::str::from_utf8(&gnu_u.stdout)
            .unwrap()
            .lines()
            .skip(2)
            .collect();
        assert_eq!(o_lines, g_lines, "diff -u hunk body mismatch");
    }

    // Binary diff exits 1 and reports binary files differ.
    let bin_diff = run_ferrite("diff", &[b1s, b2s], None, None);
    assert_eq!(bin_diff.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bin_diff.stdout).contains("Binary files"),
        "expected Binary files notice: {}",
        String::from_utf8_lossy(&bin_diff.stdout)
    );

    // Recursive directory diff.
    let d1 = tmp.path("dir1");
    let d2 = tmp.path("dir2");
    tmp.write("dir1/same.txt", b"ok\n");
    tmp.write("dir2/same.txt", b"ok\n");
    tmp.write("dir1/changed.txt", b"old\n");
    tmp.write("dir2/changed.txt", b"new\n");
    tmp.write("dir1/only1.txt", b"left\n");
    let rdiff = run_ferrite(
        "diff",
        &["-r", "-q", d1.to_str().unwrap(), d2.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(rdiff.status.code(), Some(1));
    let rs = String::from_utf8_lossy(&rdiff.stdout);
    assert!(
        rs.contains("changed.txt") && rs.contains("only1.txt"),
        "{rs}"
    );
}

#[test]
fn grep_differential_and_edge_cases() {
    let tmp = TempDir::new("grep");
    let f1 = tmp.write(
        "hay.txt",
        b"alpha one\nbeta two\nALPHA three\nfoo foobar barfoo\ngamma 123\ndelta\n",
    );
    let f2 = tmp.write("other.txt", b"second alpha\nno match here\n");
    let pfile = tmp.write("pats.txt", b"alpha\ndelta\n");
    let empty = tmp.write("empty.txt", b"");
    let tree_a = tmp.write("tree/sub/keep.rs", b"needle_here\n");
    let _tree_b = tmp.write("tree/sub/skip.log", b"needle_here\n");
    let _tree_c = tmp.write("tree/ignored_dir/skip.rs", b"needle_here\n");
    let _ = tree_a;

    let f1s = f1.to_str().unwrap();
    let f2s = f2.to_str().unwrap();
    let pfs = pfile.to_str().unwrap();
    let es = empty.to_str().unwrap();

    for args in [
        vec!["alpha", f1s],
        vec!["-i", "alpha", f1s],
        vec!["-v", "alpha", f1s],
        vec!["-n", "alpha", f1s],
        vec!["-c", "-i", "alpha", f1s],
        vec!["-l", "alpha", f1s, f2s],
        vec!["-L", "gamma", f1s, f2s],
        vec!["-q", "gamma", f1s],
        vec!["-q", "notpresent", f1s],
        vec!["-o", "-E", "[0-9]+|foo", f1s],
        vec!["-w", "foo", f1s],
        vec!["-x", "delta", f1s],
        vec!["-F", "gamma 123", f1s],
        vec!["-E", "alpha|delta", f1s],
        vec!["-e", "beta", "-e", "delta", f1s],
        vec!["-f", pfs, f1s],
        vec!["-m", "1", "-i", "alpha", f1s],
        vec!["-h", "alpha", f1s, f2s],
        vec!["-H", "alpha", f1s],
        vec!["-A", "1", "beta", f1s],
        vec!["-B", "1", "delta", f1s],
        vec!["-C", "1", "foo", f1s],
        vec!["anything", es],
    ] {
        assert_matches_gnu("grep", &args, None, None);
    }

    // Stdin `-` and missing file exit 2.
    assert_matches_gnu("grep", &["-n", "two"], Some(b"one\ntwo\nthree\n"), None);
    let err = run_ferrite("grep", &["pat", "nonexistent.txt"], None, Some(&tmp.path));
    assert_eq!(err.status.code(), Some(2));

    // Recursive search with --include / --exclude / --exclude-dir.
    let tree = tmp.path("tree");
    let rec = run_ferrite(
        "grep",
        &[
            "-r",
            "--include=*.rs",
            "--exclude-dir=ignored_dir",
            "needle_here",
            tree.to_str().unwrap(),
        ],
        None,
        None,
    );
    assert_eq!(rec.status.code(), Some(0));
    let rs = String::from_utf8_lossy(&rec.stdout);
    assert!(rs.contains("keep.rs"), "{rs}");
    assert!(!rs.contains("skip.log"), "{rs}");
    assert!(!rs.contains("ignored_dir"), "{rs}");

    // Colour output check.
    let col = run_ferrite("grep", &["--color=always", "gamma", f1s], None, None);
    assert_eq!(col.status.code(), Some(0));
    let cs = String::from_utf8_lossy(&col.stdout);
    assert!(cs.contains("\x1b[") && cs.contains("gamma"), "{cs:?}");
}

#[test]
fn sed_differential_and_edge_cases() {
    let tmp = TempDir::new("sed");
    let f1 = tmp.write(
        "in.txt",
        b"one foo foo\ntwo bar\nthree foo\nfour baz\nfive\n",
    );
    let ins = tmp.write("insert.txt", b"INSERTED\n");
    let script = tmp.write("prog.sed", b"s/foo/FOO/g\n2d\n");
    let empty = tmp.write("empty.txt", b"");

    let f1s = f1.to_str().unwrap();
    let ins_s = ins.to_str().unwrap();
    let scs = script.to_str().unwrap();
    let es = empty.to_str().unwrap();

    let r_cmd = format!("2r {ins_s}");
    for args in [
        vec!["s/foo/FOO/", f1s],
        vec!["s/foo/FOO/g", f1s],
        vec!["s/foo/FOO/2", f1s],
        vec!["-n", "s/foo/FOO/p", f1s],
        vec!["s|foo|BAR|g", f1s],
        vec!["s/\\(foo\\)/[\\1]/g", f1s],
        vec!["-E", "s/(foo)/[&:\\1]/g", f1s],
        vec!["2,4d", f1s],
        vec!["2,4!d", f1s],
        vec!["-n", "/two/,/four/p", f1s],
        vec!["y/aeiou/AEIOU/", f1s],
        vec!["=", f1s],
        vec!["3q", f1s],
        vec!["-e", "s/foo/X/g", "-e", "s/bar/Y/", f1s],
        vec!["-f", scs, f1s],
        vec!["2a\\AFTER", f1s],
        vec!["2i\\BEFORE", f1s],
        vec!["2,3c\\REPLACED", f1s],
        vec!["1h;2H;3g", f1s],
        vec!["1!G;h;$!d", f1s],
        vec!["-n", "p", es],
        vec![&r_cmd, f1s],
    ] {
        assert_matches_gnu("sed", &args, None, None);
    }

    // In-place editing with and without backup suffix.
    let ip = tmp.write("edit.txt", b"hello world\nhello ferrite\n");
    let ips = ip.to_str().unwrap();
    let out = run_ferrite("sed", &["-i.bak", "s/hello/hi/", ips], None, None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read(&ip).unwrap(), b"hi world\nhi ferrite\n");
    assert_eq!(
        fs::read(tmp.path("edit.txt.bak")).unwrap(),
        b"hello world\nhello ferrite\n"
    );

    // Branching loop `b` / `t`.
    assert_matches_gnu("sed", &[":a;s/aa/a/;ta"], Some(b"aaaaab\n"), None);

    // Write file command `w`.
    let wout = tmp.path("written.txt");
    let wcmd = format!("/foo/w {}", wout.to_str().unwrap());
    let out = run_ferrite("sed", &["-n", &wcmd, f1s], None, None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read(&wout).unwrap(), b"one foo foo\nthree foo\n");
}

#[test]
fn less_non_tty_pty_navigation_search_follow_and_large_file() {
    let tmp = TempDir::new("less");
    let sample = tmp.write("sample.txt", b"line 1\nline 2\nline 3\n");

    // 1. Non-TTY passthrough (stdout is piped).
    let out = run_ferrite("less", &[sample.to_str().unwrap()], None, None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"line 1\nline 2\nline 3\n");

    let out_stdin = run_ferrite("less", &[], Some(b"piped data\n"), None);
    assert_eq!(out_stdin.status.code(), Some(0));
    assert_eq!(out_stdin.stdout, b"piped data\n");

    // 2. Interactive PTY: ANSI passthrough, line numbers (-N), search highlighting, G/g, quit.
    let mut rich = Vec::new();
    for i in 1..=60 {
        if i == 35 {
            rich.extend_from_slice(b"\x1b[32mgreen needle_target here\x1b[0m\n");
        } else {
            rich.extend_from_slice(format!("entry {i:03} plain text\n").as_bytes());
        }
    }
    let rich_path = tmp.write("rich.txt", &rich);
    let pty = Pty::open().expect("open pty");
    let _ = fe_ulib::term::set_size(
        &pty.master,
        fe_ulib::term::WinSize {
            rows: 20,
            cols: 80,
            xpixel: 0,
            ypixel: 0,
        },
    );
    let mut child = spawn_on_pty(&pty, &["less", "-N", "-X", rich_path.to_str().unwrap()]);
    let mut screen = Vec::new();
    assert!(
        read_pty_until(&pty, "entry 001", Duration::from_secs(5), &mut screen),
        "less initial screen missing line 1: {}",
        String::from_utf8_lossy(&screen)
    );
    assert!(
        String::from_utf8_lossy(&screen).contains("     1 "),
        "less -N missing line number gutter"
    );

    // Search forward for needle_target and verify highlight and ANSI colour passthrough.
    screen.clear();
    (&pty.master).write_all(b"/needle_target\r").unwrap();
    assert!(
        read_pty_until(&pty, "green ", Duration::from_secs(5), &mut screen),
        "less search did not jump to match: {}",
        String::from_utf8_lossy(&screen)
    );
    let match_view = String::from_utf8_lossy(&screen);
    assert!(
        match_view.contains("\x1b[32m") && match_view.contains("\x1b[7m"),
        "expected ANSI colour passthrough and reverse highlight: {match_view:?}"
    );

    // Jump to end (G) and verify last line appears, then quit (q).
    screen.clear();
    (&pty.master).write_all(b"G").unwrap();
    assert!(
        read_pty_until(&pty, "entry 060", Duration::from_secs(5), &mut screen),
        "less G did not reach end: {}",
        String::from_utf8_lossy(&screen)
    );
    (&pty.master).write_all(b"q").unwrap();
    let status = child.wait().expect("wait less");
    assert!(status.success(), "less exit status: {status:?}");
    drain_pty(&pty, Duration::from_millis(100), &mut screen);

    // 3. Interactive PTY follow mode (+F): detect appended line, Ctrl-C then q.
    let flog = tmp.write("follow.log", b"initial line\n");
    let pty_f = Pty::open().expect("open pty follow");
    let _ = fe_ulib::term::set_size(
        &pty_f.master,
        fe_ulib::term::WinSize {
            rows: 15,
            cols: 80,
            xpixel: 0,
            ypixel: 0,
        },
    );
    let mut child_f = spawn_on_pty(&pty_f, &["less", "+F", "-X", flog.to_str().unwrap()]);
    let mut fscreen = Vec::new();
    assert!(
        read_pty_until(&pty_f, "initial line", Duration::from_secs(5), &mut fscreen),
        "less +F initial screen missing: {}",
        String::from_utf8_lossy(&fscreen)
    );
    {
        let mut f = fs::OpenOptions::new().append(true).open(&flog).unwrap();
        f.write_all(b"live_follow_marker\n").unwrap();
        f.flush().unwrap();
    }
    assert!(
        read_pty_until(
            &pty_f,
            "live_follow_marker",
            Duration::from_secs(5),
            &mut fscreen
        ),
        "less +F did not display appended line: {}",
        String::from_utf8_lossy(&fscreen)
    );
    (&pty_f.master).write_all(b"\x03").unwrap();
    thread::sleep(Duration::from_millis(100));
    (&pty_f.master).write_all(b"q").unwrap();
    let status_f = child_f.wait().expect("wait less +F");
    assert!(status_f.success(), "less +F exit status: {status_f:?}");

    // 4. Large multi-megabyte file seeking with bounded cache: G reaches EOF line promptly.
    let big_path = tmp.path("big.txt");
    {
        let mut f = fs::File::create(&big_path).unwrap();
        let mut buf = Vec::with_capacity(64 * 1024);
        for i in 1..=100_000u32 {
            use std::fmt::Write as _;
            let mut line = String::new();
            let _ = writeln!(line, "bigline-{i:06}-padding-0123456789abcdef");
            buf.extend_from_slice(line.as_bytes());
            if buf.len() >= 64 * 1024 {
                f.write_all(&buf).unwrap();
                buf.clear();
            }
        }
        if !buf.is_empty() {
            f.write_all(&buf).unwrap();
        }
    }
    let big_size = fs::metadata(&big_path).unwrap().len();
    assert!(
        big_size > 3_500_000,
        "expected >3.5 MB fixture, got {big_size}"
    );

    let pty_b = Pty::open().expect("open pty big");
    let _ = fe_ulib::term::set_size(
        &pty_b.master,
        fe_ulib::term::WinSize {
            rows: 20,
            cols: 80,
            xpixel: 0,
            ypixel: 0,
        },
    );
    let mut child_b = spawn_on_pty(&pty_b, &["less", "-X", big_path.to_str().unwrap()]);
    let mut bscreen = Vec::new();
    assert!(
        read_pty_until(
            &pty_b,
            "bigline-000001",
            Duration::from_secs(5),
            &mut bscreen
        ),
        "less big file did not render first line"
    );
    bscreen.clear();
    (&pty_b.master).write_all(b"G").unwrap();
    assert!(
        read_pty_until(
            &pty_b,
            "bigline-100000",
            Duration::from_secs(5),
            &mut bscreen
        ),
        "less G on large file did not reach final line: {}",
        String::from_utf8_lossy(&bscreen)
    );
    (&pty_b.master).write_all(b"q").unwrap();
    let status_b = child_b.wait().expect("wait less big");
    assert!(status_b.success());

    // 5. `-F` (--quit-if-one-screen) exits automatically on a short file.
    let pty_q = Pty::open().expect("open pty -F");
    let _ = fe_ulib::term::set_size(
        &pty_q.master,
        fe_ulib::term::WinSize {
            rows: 20,
            cols: 80,
            xpixel: 0,
            ypixel: 0,
        },
    );
    let mut child_q = spawn_on_pty(&pty_q, &["less", "-F", "-X", sample.to_str().unwrap()]);
    let mut qscreen = Vec::new();
    assert!(
        read_pty_until(&pty_q, "line 3", Duration::from_secs(5), &mut qscreen),
        "less -F did not output short file: {}",
        String::from_utf8_lossy(&qscreen)
    );
    let status_q = child_q.wait().expect("wait less -F");
    assert!(status_q.success());
}

#[test]
fn broken_pipe_stops_quietly() {
    use std::io::Read as _;
    let tmp = TempDir::new("sigpipe");
    let big = tmp.write("big.txt", &b"0123456789abcdef\n".repeat(65_536));
    let bs = big.to_str().unwrap();

    for (cmd, args) in [
        ("cat", vec![bs]),
        ("grep", vec!["0123", bs]),
        ("sed", vec!["s/0123/ABCD/", bs]),
    ] {
        let mut child = Command::new(bin())
            .arg(cmd)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pipe test");
        let mut out = child.stdout.take().expect("stdout");
        let mut buf = [0u8; 64];
        out.read_exact(&mut buf).expect("read first 64 bytes");
        drop(out);
        let status = child.wait().expect("wait broken pipe");
        let mut err = Vec::new();
        if let Some(mut se) = child.stderr.take() {
            let _ = se.read_to_end(&mut err);
        }
        let err_s = String::from_utf8_lossy(&err);
        assert!(
            !err_s.contains("panicked"),
            "{cmd} panicked on broken pipe: status={status:?} stderr={err_s}"
        );
    }
}

#[test]
fn unusual_filenames_spaces_newlines_and_dashes() {
    let tmp = TempDir::new("weirdnames");
    let nl_name = "line1\nline2.txt";
    let sp_name = "file with spaces.txt";
    let dash_name = "-n";
    let _p_nl = tmp.write(nl_name, b"alpha\nbeta\n");
    let _p_sp = tmp.write(sp_name, b"beta\nalpha\n");
    let _p_dash = tmp.write(dash_name, b"gamma\n");

    assert_matches_gnu(
        "cat",
        &["--", nl_name, sp_name, dash_name],
        None,
        Some(&tmp.path),
    );
    assert_matches_gnu(
        "head",
        &["-n", "1", "--", nl_name, dash_name],
        None,
        Some(&tmp.path),
    );
    assert_matches_gnu(
        "tail",
        &["-n", "1", "--", nl_name, dash_name],
        None,
        Some(&tmp.path),
    );
    assert_matches_gnu(
        "wc",
        &["-l", "--", sp_name, dash_name],
        None,
        Some(&tmp.path),
    );
    assert_matches_gnu("sort", &["--", sp_name], None, Some(&tmp.path));
    assert_matches_gnu(
        "grep",
        &["alpha", "--", nl_name, sp_name],
        None,
        Some(&tmp.path),
    );
    assert_matches_gnu("diff", &["--", nl_name, sp_name], None, Some(&tmp.path));
}

#[test]
fn grep_binary_context_and_zero_length_edge_cases() {
    let tmp = TempDir::new("grep_edge");
    let ctx = tmp.write(
        "ctx.txt",
        b"l1\nMATCH1\nl3\nMATCH2\nl5\nl6\nl7\nMATCH3\nl9\n",
    );
    let binf = tmp.write("bin.dat", b"prefix\0needle\0suffix\n");
    let nonl = tmp.write("nonl.txt", b"first\nneedle_end");

    let cs = ctx.to_str().unwrap();
    let bs = binf.to_str().unwrap();
    let ns = nonl.to_str().unwrap();

    // Context merging (MATCH1 and MATCH2 overlap) plus `--` separator before MATCH3.
    assert_matches_gnu("grep", &["-C", "1", "MATCH", cs], None, None);
    // Zero-length regex patterns must not infinite-loop.
    assert_matches_gnu("grep", &["-o", "-E", "^|a*", ns], None, None);
    assert_matches_gnu("grep", &["needle", ns], None, None);
    // Binary handling: -I skips binary (exit 1), -a treats as text (exit 0).
    assert_matches_gnu("grep", &["-I", "needle", bs], None, None);
    assert_matches_gnu("grep", &["-a", "needle", bs], None, None);
    // Default binary mode exits 0 and prints a binary-file notice without raw NUL payload.
    let bdef = run_ferrite("grep", &["needle", bs], None, None);
    assert_eq!(bdef.status.code(), Some(0));
    assert!(
        bdef.stdout.is_empty(),
        "expected empty stdout on binary match"
    );
    let berr = String::from_utf8_lossy(&bdef.stderr);
    assert!(berr.contains("binary file matches"), "{berr}");
}

#[test]
fn sed_advanced_edge_cases() {
    let tmp = TempDir::new("sed_edge");
    let f1 = tmp.write("a.txt", b"a/b/c\nfoo\nbar\nbaz\nqux");
    let f1s = f1.to_str().unwrap();

    for args in [
        vec!["s/a\\/b/X/", f1s],
        vec!["/foo/s//REPLACED/", f1s],
        vec!["s/z*/-/g", f1s],
        vec!["N;s/\\n/+/", f1s],
        vec!["2,4{s/a/A/;s/b/B/;}", f1s],
        vec!["-n", "N;P;D", f1s],
    ] {
        assert_matches_gnu("sed", &args, None, None);
    }

    // Custom exit code `q 42`.
    let qout = run_ferrite("sed", &["2q 42", f1s], None, None);
    assert_eq!(qout.status.code(), Some(42));
    assert_eq!(qout.stdout, b"a/b/c\nfoo\n");

    // In-place `-i` without backup suffix.
    let ip = tmp.write("nobak.txt", b"old line\n");
    let out = run_ferrite(
        "sed",
        &["-i", "s/old/new/", ip.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read(&ip).unwrap(), b"new line\n");
}

#[test]
fn tail_follow_truncation_and_rotation() {
    let tmp = TempDir::new("tail_rot");
    let log = tmp.write("app.log", b"line-before-truncate-0000000000\n");
    let mut child = Command::new(bin())
        .args(["tail", "-F", "-s", "0.05", "-n", "1", log.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tail -F");

    thread::sleep(Duration::from_millis(120));
    // Truncate file to shorter content.
    fs::write(&log, b"after-trunc\n").unwrap();
    thread::sleep(Duration::from_millis(200));
    // Rotate file via unlink + recreate.
    fs::remove_file(&log).unwrap();
    fs::write(&log, b"after-rotate\n").unwrap();
    thread::sleep(Duration::from_millis(250));

    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("after-trunc\n") && text.contains("after-rotate\n"),
        "tail -F missed truncation or rotation: stdout={text:?} stderr={:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn less_backward_search_line_jump_chop_and_multifile() {
    let tmp = TempDir::new("less_adv");
    let mut f1_data = String::new();
    for i in 1..=80 {
        f1_data.push_str(&format!(
            "row-{i:03}-abcdefghijklmnopqrstuvwxyz0123456789\n"
        ));
    }
    let f1 = tmp.write("first.txt", f1_data.as_bytes());
    let f2 = tmp.write("second.txt", b"second_file_marker\n");

    let pty = Pty::open().expect("open pty");
    let _ = fe_ulib::term::set_size(
        &pty.master,
        fe_ulib::term::WinSize {
            rows: 15,
            cols: 30,
            xpixel: 0,
            ypixel: 0,
        },
    );
    let mut child = spawn_on_pty(
        &pty,
        &[
            "less",
            "-S",
            "-X",
            f1.to_str().unwrap(),
            f2.to_str().unwrap(),
        ],
    );
    let mut buf = Vec::new();
    assert!(read_pty_until(
        &pty,
        "row-001",
        Duration::from_secs(5),
        &mut buf
    ));

    // Jump to line 50 via `50g`.
    buf.clear();
    (&pty.master).write_all(b"50g").unwrap();
    assert!(
        read_pty_until(&pty, "row-050", Duration::from_secs(5), &mut buf),
        "less 50g failed: {}",
        String::from_utf8_lossy(&buf)
    );

    // Backward search `?row-020`.
    buf.clear();
    (&pty.master).write_all(b"?row-020\r").unwrap();
    assert!(
        read_pty_until(&pty, "row-021", Duration::from_secs(5), &mut buf),
        "less backward search failed: {}",
        String::from_utf8_lossy(&buf)
    );

    // Switch to next file with `:n`.
    buf.clear();
    (&pty.master).write_all(b":n").unwrap();
    assert!(
        read_pty_until(&pty, "second_file_marker", Duration::from_secs(5), &mut buf),
        "less :n failed: {}",
        String::from_utf8_lossy(&buf)
    );

    (&pty.master).write_all(b"q").unwrap();
    let status = child.wait().expect("wait less adv");
    assert!(status.success());
}

#[test]
fn review_batch1_tr_truncate_and_huge_repeat() {
    // Finding #8: tr -t abc "" exits 0 and outputs input unchanged.
    let out = run_ferrite("tr", &["-t", "abc", ""], Some(b"abcxyz\n"), None);
    assert!(
        out.status.success(),
        "tr -t abc empty failed: status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"abcxyz\n");

    // Finding #8: huge repeat counts [c*n] must not OOM or panic.
    let out = run_ferrite(
        "tr",
        &["[a*18446744073709551615]b", "[x*18446744073709551615]y"],
        Some(b"abz\n"),
        None,
    );
    assert!(
        out.status.success(),
        "tr huge repeat failed: status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"xyz\n");

    let out = run_ferrite("tr", &["ab", "[x*600000000]"], Some(b"abc\n"), None);
    assert!(out.status.success());
    assert_eq!(out.stdout, b"xxc\n");
}

#[test]
fn review_batch1_nl_streaming_width_and_sections() {
    // Finding #15: nl -w 500000000 on empty input must not allocate 500MB / OOM.
    let out = run_ferrite("nl", &["-w", "500000000"], Some(b""), None);
    assert!(
        out.status.success(),
        "nl -w 500000000 failed: status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"");

    // Finding #15: default header/footer styles are n (body t), and -p still recognizes
    // section delimiters without resetting line numbers.
    let input = b"body1\n\\:\\:\\:\nhead1\n\\:\\:\nbody2\n\\:\nfoot1\n\\:\\:\nbody3\n";
    let out = run_ferrite("nl", &[], Some(input), None);
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        b"     1\tbody1\n\n       head1\n\n     1\tbody2\n\n       foot1\n\n     1\tbody3\n"
    );

    let out_p = run_ferrite("nl", &["-p"], Some(input), None);
    assert!(out_p.status.success());
    assert_eq!(
        out_p.stdout,
        b"     1\tbody1\n\n       head1\n\n     2\tbody2\n\n       foot1\n\n     3\tbody3\n"
    );
}

#[test]
fn review_batch1_proc_virtual_files_and_wc_control_width() {
    // Finding #16: virtual zero-size regular files like /proc/cmdline.
    let proc_path = Path::new("/proc/cmdline");
    if let Ok(actual) = fs::read(proc_path)
        && !actual.is_empty()
    {
        let out_wc = run_ferrite("wc", &["-c", "/proc/cmdline"], None, None);
        assert!(out_wc.status.success());
        let expected_wc = format!("{} /proc/cmdline\n", actual.len());
        assert_eq!(String::from_utf8_lossy(&out_wc.stdout), expected_wc);

        let want = actual.len().min(10);
        let out_tail = run_ferrite(
            "tail",
            &["-c", &want.to_string(), "/proc/cmdline"],
            None,
            None,
        );
        assert!(out_tail.status.success());
        assert_eq!(out_tail.stdout, &actual[actual.len() - want..]);

        if actual.len() > 2 {
            let out_head = run_ferrite("head", &["-c", "-2", "/proc/cmdline"], None, None);
            assert!(out_head.status.success());
            assert_eq!(out_head.stdout, &actual[..actual.len() - 2]);
        }

        let out_tac = run_ferrite("tac", &["/proc/cmdline"], None, None);
        assert!(out_tac.status.success());
        assert_eq!(out_tac.stdout.len(), actual.len());
    }

    // Finding #20a: wc -L resets line width on \x0b and \x0c.
    let out_vt = run_ferrite("wc", &["-L"], Some(b"abcd\x0bxy\n"), None);
    assert!(out_vt.status.success());
    assert_eq!(String::from_utf8_lossy(&out_vt.stdout).trim(), "4");

    let out_ff = run_ferrite("wc", &["-L"], Some(b"abcd\x0cxy\n"), None);
    assert!(out_ff.status.success());
    assert_eq!(String::from_utf8_lossy(&out_ff.stdout).trim(), "4");

    let out_vt2 = run_ferrite("wc", &["-L"], Some(b"ab\x0bxyz12\n"), None);
    assert!(out_vt2.status.success());
    assert_eq!(String::from_utf8_lossy(&out_vt2.stdout).trim(), "5");
}

#[test]
fn review_batch1_tail_missing_file_no_duplicate_header() {
    // Finding #17: tail -f missing.txt f1 f2 must not duplicate header for f2 on append.
    let tmp = TempDir::new("tail_hdr");
    let missing = tmp.path("missing.txt");
    let f1 = tmp.write("f1.txt", b"one\n");
    let f2 = tmp.write("f2.txt", b"two\n");

    let mut child = Command::new(bin())
        .args([
            "tail",
            "-f",
            "-s",
            "0.05",
            missing.to_str().unwrap(),
            f1.to_str().unwrap(),
            f2.to_str().unwrap(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tail -f");

    thread::sleep(Duration::from_millis(180));
    {
        let mut handle = fs::OpenOptions::new().append(true).open(&f2).unwrap();
        handle.write_all(b"two-more\n").unwrap();
    }
    thread::sleep(Duration::from_millis(220));
    let _ = child.kill();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let hdr2 = format!("==> {} <==", f2.to_str().unwrap());
    let count = text.matches(&hdr2).count();
    assert_eq!(
        count, 1,
        "duplicate header for f2 in tail -f: count={count} stdout={text:?}"
    );
    assert!(
        text.contains("two-more\n"),
        "tail -f missed appended line: stdout={text:?}"
    );
}

#[test]
fn review_batch1_tac_long_line_and_multibyte_boundary() {
    // Finding #19: tac on long line (2 MiB) and multi-byte separator crossing 64 KiB block boundary.
    let tmp = TempDir::new("tac_long");
    let mut big = vec![b'A'; 2 * 1024 * 1024];
    big.extend_from_slice(b"\nsecond\n");
    let p_big = tmp.write("big.txt", &big);
    let start = Instant::now();
    let out = run_ferrite("tac", &[p_big.to_str().unwrap()], None, None);
    assert!(out.status.success());
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "tac took too long on 2 MiB line: {:?}",
        start.elapsed()
    );
    assert_eq!(out.stdout.len(), big.len());
    assert!(out.stdout.starts_with(b"second\n"));
    assert_eq!(
        &out.stdout[7..big.len() - 1],
        &vec![b'A'; 2 * 1024 * 1024][..]
    );
    assert_eq!(out.stdout[big.len() - 1], b'\n');

    // Multi-byte separator split right across 64 KiB boundary.
    let mut split_data = vec![b'x'; 65535];
    split_data.extend_from_slice(b"SEP");
    split_data.extend_from_slice(&vec![b'y'; 65535]);
    split_data.extend_from_slice(b"SEPtail");
    let p_split = tmp.write("split.txt", &split_data);
    let out_after = run_ferrite("tac", &["-s", "SEP", p_split.to_str().unwrap()], None, None);
    assert!(out_after.status.success());
    let mut exp_after = Vec::new();
    exp_after.extend_from_slice(b"tail");
    exp_after.extend_from_slice(&vec![b'y'; 65535]);
    exp_after.extend_from_slice(b"SEP");
    exp_after.extend_from_slice(&vec![b'x'; 65535]);
    exp_after.extend_from_slice(b"SEP");
    assert_eq!(out_after.stdout, exp_after);

    let out_before = run_ferrite(
        "tac",
        &["-b", "-s", "SEP", p_split.to_str().unwrap()],
        None,
        None,
    );
    assert!(out_before.status.success());
    let mut exp_before = Vec::new();
    exp_before.extend_from_slice(b"SEPtail");
    exp_before.extend_from_slice(b"SEP");
    exp_before.extend_from_slice(&vec![b'y'; 65535]);
    exp_before.extend_from_slice(&vec![b'x'; 65535]);
    assert_eq!(out_before.stdout, exp_before);
}

#[test]
fn review_batch2_grep_word_alternation_and_binary_probe() {
    // Finding #11: -Ew 'a|ab' on 'ab\n' must match 'ab', including with -o.
    assert_matches_gnu("grep", &["-Ew", "a|ab"], Some(b"ab\n"), None);
    assert_matches_gnu("grep", &["-Ewo", "a|ab"], Some(b"ab a ab\n"), None);
    assert_matches_gnu("grep", &["-Gw", r"a\|ab"], Some(b"ab\n"), None);
    assert_matches_gnu("grep", &["-Ew", "a-"], Some(b"a- b\na-b\n"), None);
    assert_matches_gnu("grep", &["-Ewo", "a"], Some(b"a-a\n"), None);

    // Finding #11: -I must probe initial block before printing any lines so a mid-file NUL
    // never causes lines to be printed before exiting 1.
    let tmp = TempDir::new("grep_bin_probe");
    let f = tmp.write(
        "midnul.bin",
        b"hello line 1\nhello line 2\nmid\0nul\nhello line 3\n",
    );
    let out = run_ferrite("grep", &["-I", "hello", f.to_str().unwrap()], None, None);
    assert_eq!(
        out.status.code(),
        Some(1),
        "grep -I should exit 1 on binary file"
    );
    assert!(
        out.stdout.is_empty(),
        "grep -I must not print lines before mid-file NUL, got: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn review_batch2_grep_recursive_dag_symlinks_and_streaming_quiet() {
    // Finding #12: under -R, non-cyclic DAG symlinks (link1 -> real, link2 -> real) must BOTH be visited,
    // while cyclic symlinks (loop -> root) must terminate cleanly.
    let tmp = TempDir::new("grep_dag");
    let real = tmp.path("real");
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("hit.txt"), b"needle_value\n").unwrap();

    let scan = tmp.path("scan");
    fs::create_dir_all(&scan).unwrap();
    std::os::unix::fs::symlink(&real, scan.join("link1")).unwrap();
    std::os::unix::fs::symlink(&real, scan.join("link2")).unwrap();
    std::os::unix::fs::symlink(&scan, scan.join("cycle")).unwrap();

    let out = run_ferrite(
        "grep",
        &["-R", "needle_value", scan.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("link1/hit.txt:needle_value"),
        "missing link1 match: {text:?}"
    );
    assert!(
        text.contains("link2/hit.txt:needle_value"),
        "missing link2 match: {text:?}"
    );

    // Finding #12: -q with -r exits immediately once a match is found.
    let out_q = run_ferrite(
        "grep",
        &["-Rq", "needle_value", scan.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_q.status.code(), Some(0));
    assert!(out_q.stdout.is_empty());
}

#[test]
fn review_batch2_sort_float_merge_version_and_uniq_du() {
    // Finding #18: parse_general_float scans ASCII prefix byte-by-byte so "42\xff" parses as 42.
    let out = run_ferrite("sort", &["-g"], Some(b"100\n42\xff\n5\n"), None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"5\n42\xff\n100\n");

    // Finding #18: sort -m -o streams through temp file (even when overwriting one of its inputs)
    // and handles EPIPE cleanly.
    let tmp = TempDir::new("sort_merge_o");
    let f1 = tmp.write("m1.txt", b"a\nc\ne\n");
    let f2 = tmp.write("m2.txt", b"b\nd\nf\n");
    let out_m = run_ferrite(
        "sort",
        &[
            "-m",
            "-o",
            f1.to_str().unwrap(),
            f1.to_str().unwrap(),
            f2.to_str().unwrap(),
        ],
        None,
        None,
    );
    assert_eq!(out_m.status.code(), Some(0));
    assert_eq!(fs::read(&f1).unwrap(), b"a\nb\nc\nd\ne\nf\n");

    // Finding #20c: sort -V orders letters before '-' (GNU filevercmp).
    assert_matches_gnu("sort", &["-V"], Some(b"a-1\naa\na1\na~1\na.1\n"), None);
    assert_matches_gnu(
        "sort",
        &["-V"],
        Some(b"v1.0-alpha\nv1.0\nv1.0a\nv1.0~rc1\nv1.0.1\n"),
        None,
    );

    // Finding #20b: uniq -D -u conflict handling matches GNU uniq.
    assert_matches_gnu("uniq", &["-D", "-u"], Some(b"a\na\na\nb\nc\nc\nd\n"), None);
    assert_matches_gnu(
        "uniq",
        &["--all-repeated=separate", "-u"],
        Some(b"a\na\nb\nc\nc\nd\n"),
        None,
    );
}

#[test]
fn review_batch3_sed_zero_range_blocks_inplace_and_encoding() {
    // Finding #4: 0,/re/ activates ONLY once starting from line 1 and never re-triggers.
    assert_matches_gnu("sed", &["0,/b/d"], Some(b"a\nb\nc\nd\n"), None);
    assert_matches_gnu("sed", &["0,/a/d"], Some(b"a\nb\nc\n"), None);
    assert_matches_gnu("sed", &["0,/b/s/./X/"], Some(b"a\nb\nc\nd\n"), None);

    // Finding #5: unlabeled b/t/T inside { ... } unwinds ALL enclosing blocks to end of cycle,
    // and branching to a :label inside { ... } works across blocks.
    assert_matches_gnu("sed", &["{b};s/a/X/"], Some(b"a\n"), None);
    assert_matches_gnu(
        "sed",
        &["{ { s/a/b/; t }; s/b/Z/ }; s/b/W/"],
        Some(b"a\n"),
        None,
    );
    assert_matches_gnu("sed", &["{ T }; s/a/X/"], Some(b"a\n"), None);
    assert_matches_gnu("sed", &["b L; { :L; s/a/X/; }"], Some(b"a\n"), None);
    assert_matches_gnu("sed", &["{ :L; s/aa/a/; t L; }"], Some(b"aaaa\n"), None);

    // Finding #6: sed -i propagates exit code from `1q 42`, does not clobber predictable symlinks,
    // and creates temp files securely.
    let tmp = TempDir::new("sed_inplace_fix");
    let f = tmp.write("target.txt", b"first\nsecond\n");
    let out = run_ferrite("sed", &["-i", "1q 42", f.to_str().unwrap()], None, None);
    assert_eq!(out.status.code(), Some(42), "sed -i 1q 42 must exit 42");
    assert_eq!(fs::read(&f).unwrap(), b"first\n");

    // Finding #13: y/// preserves invalid non-UTF-8 bytes verbatim; custom delimiter `(` in BRE.
    let out_y = run_ferrite("sed", &["y/a/b/"], Some(b"a\xffc\n"), None);
    assert_eq!(out_y.status.code(), Some(0));
    assert_eq!(out_y.stdout, b"b\xffc\n");

    assert_matches_gnu("sed", &[r"s(\(a(X("], Some(b"(a\n"), None);
    assert_matches_gnu("sed", &[r"s+a\+b+X+"], Some(b"a+b\n"), None);
    let out_ere_delim = run_ferrite("sed", &["-E", r"s(\(a(X("], Some(b"(a\n"), None);
    assert_eq!(out_ere_delim.status.code(), Some(0));
    assert_eq!(out_ere_delim.stdout, b"X\n");
    let f_bak = tmp.write("bak_target.txt", b"hello\n");
    let out_bak = run_ferrite(
        "sed",
        &["-i.orig", "s/hello/world/", f_bak.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_bak.status.code(), Some(0));
    assert_eq!(fs::read(&f_bak).unwrap(), b"world\n");
    assert_eq!(
        fs::read(tmp.path("bak_target.txt.orig")).unwrap(),
        b"hello\n"
    );
}

#[test]
fn review_batch3_diff_blank_lines_newlines_cycles_and_context() {
    let tmp = TempDir::new("diff_fixes");

    // Finding #7: diff -B -u must emit valid unified hunks (never malformed Equal chunks).
    let a1 = tmp.write("a1.txt", b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n");
    let b1 = tmp.write("b1.txt", b"1\n\n2\n3\n4\n5\n6\n7\n8\n9\nX\n10\n");
    let out_far = run_ferrite(
        "diff",
        &["-B", "-u", a1.to_str().unwrap(), b1.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_far.status.code(), Some(1));
    let txt_far = String::from_utf8_lossy(&out_far.stdout);
    assert!(
        txt_far.contains("@@ -7,4 +8,5 @@"),
        "bad hunk header: {txt_far}"
    );
    assert!(txt_far.contains("+X\n"), "missing +X: {txt_far}");

    let a2 = tmp.write("a2.txt", b"1\n2\n3\n4\n");
    let b2 = tmp.write("b2.txt", b"1\n\nX\n3\n4\n");
    let out_adj = run_ferrite(
        "diff",
        &["-B", "-u", a2.to_str().unwrap(), b2.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_adj.status.code(), Some(1));
    let txt_adj = String::from_utf8_lossy(&out_adj.stdout);
    assert!(
        txt_adj.contains("@@ -1,4 +1,5 @@"),
        "bad adjacent hunk: {txt_adj}"
    );
    assert!(
        txt_adj.contains("-2\n+\n+X\n"),
        "malformed adjacent diff: {txt_adj}"
    );

    let a3 = tmp.write("a3.txt", b"1\n2\n");
    let b3 = tmp.write("b3.txt", b"1\n\n\n2\n");
    let out_blank = run_ferrite(
        "diff",
        &["-B", "-u", a3.to_str().unwrap(), b3.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_blank.status.code(), Some(0));
    assert!(out_blank.stdout.is_empty());

    // Finding #9: trailing-newline mismatch on last Equal line even when earlier lines differed.
    let nl1 = tmp.write("nl1.txt", b"one\ntwo\nthree\n");
    let nl2 = tmp.write("nl2.txt", b"ONE\ntwo\nthree");
    let out_nl = run_ferrite(
        "diff",
        &["-u", nl1.to_str().unwrap(), nl2.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_nl.status.code(), Some(1));
    let txt_nl = String::from_utf8_lossy(&out_nl.stdout);
    assert!(
        txt_nl.contains("\\ No newline at end of file"),
        "missing trailing-newline diff: {txt_nl}"
    );
    assert!(
        txt_nl.contains("-three\n+three\n"),
        "last line not marked changed: {txt_nl}"
    );

    // Finding #9: diff - - short-circuits to 0.
    let out_dd = run_ferrite("diff", &["-", "-"], Some(b"hello\n"), None);
    assert_eq!(out_dd.status.code(), Some(0));
    assert!(out_dd.stdout.is_empty());

    // Finding #20d: diff -c emits `\ No newline at end of file`.
    let cn1 = tmp.write("cn1.txt", b"a\nb");
    let cn2 = tmp.write("cn2.txt", b"a\nB");
    let out_c = run_ferrite(
        "diff",
        &["-c", cn1.to_str().unwrap(), cn2.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_c.status.code(), Some(1));
    let txt_c = String::from_utf8_lossy(&out_c.stdout);
    assert_eq!(
        txt_c.matches("\\ No newline at end of file").count(),
        2,
        "diff -c missing no-newline markers: {txt_c}"
    );

    // Finding #10: diff -r stops symlink cycles cleanly and -rN recurses into one-sided directories.
    let d1 = tmp.path("d1");
    let d2 = tmp.path("d2");
    fs::create_dir_all(d1.join("onlydir")).unwrap();
    fs::create_dir_all(&d2).unwrap();
    fs::write(d1.join("onlydir/sub.txt"), b"hello_only\n").unwrap();
    std::os::unix::fs::symlink(&d1, d1.join("loop")).unwrap();
    std::os::unix::fs::symlink(&d2, d2.join("loop")).unwrap();

    let out_rn = run_ferrite(
        "diff",
        &["-rNu", d1.to_str().unwrap(), d2.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_rn.status.code(), Some(2));
    let err_rn = String::from_utf8_lossy(&out_rn.stderr);
    assert!(
        err_rn.contains("recursive directory loop"),
        "missing cycle warning: {err_rn}"
    );
    let txt_rn = String::from_utf8_lossy(&out_rn.stdout);
    assert!(
        txt_rn.contains("-hello_only\n"),
        "diff -rN did not recurse one-sided directory: {txt_rn}"
    );

    // Without cycles, -rNu on one-sided directory returns 1.
    let d3 = tmp.path("d3");
    let d4 = tmp.path("d4");
    fs::create_dir_all(&d3).unwrap();
    fs::create_dir_all(d4.join("added_dir")).unwrap();
    fs::write(d4.join("added_dir/new.txt"), b"added_line\n").unwrap();
    let out_clean = run_ferrite(
        "diff",
        &["-rNu", d3.to_str().unwrap(), d4.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(out_clean.status.code(), Some(1));
    let txt_clean = String::from_utf8_lossy(&out_clean.stdout);
    assert!(
        txt_clean.contains("+added_line\n"),
        "diff -rN right one-sided dir missing: {txt_clean}"
    );
}

#[test]
fn review_batch4_less_utf8_follow_streaming_and_nav() {
    let tmp = TempDir::new("less_review_b4");

    // Finding #1: multibyte filename on narrow terminal must not panic when truncating status bar,
    // and alternate screen escape sequences (\x1b[?1049h .. \x1b[?1049l) must be emitted cleanly.
    let jp_path = tmp.write("日本語ファイル.txt", b"hello_jp_body\nsecond_line\n");
    {
        let pty = Pty::open().expect("open pty narrow");
        let jp_str = jp_path.to_str().unwrap();
        let jp_prefix_cols = jp_str.find('日').unwrap_or(5) + 1;
        let _ = fe_ulib::term::set_size(
            &pty.master,
            fe_ulib::term::WinSize {
                rows: 8,
                cols: u16::try_from(jp_prefix_cols).unwrap_or(10),
                xpixel: 0,
                ypixel: 0,
            },
        );
        let mut child = spawn_on_pty(&pty, &["less", jp_str]);
        let mut screen = Vec::new();
        let ok = read_pty_until(&pty, "hello_jp", Duration::from_secs(4), &mut screen);
        if !ok {
            let _ = child.kill();
        }
        assert!(
            ok,
            "narrow multibyte filename less failed/panicked: {}",
            String::from_utf8_lossy(&screen)
        );
        (&pty.master).write_all(b"q").unwrap();
        let status = child.wait().expect("wait narrow less");
        drain_pty(&pty, Duration::from_millis(150), &mut screen);
        assert!(status.success(), "narrow multibyte less status: {status:?}");
        let full = String::from_utf8_lossy(&screen);
        assert!(full.contains("\x1b[?1049h"), "missing alt-screen enter");
        assert!(full.contains("\x1b[?1049l"), "missing alt-screen exit");
    }

    // Finding #2: follow mode (+F) must clear entire LRU cache on truncation AND inode rotation.
    {
        let mut big = Vec::new();
        // > 64 KiB so chunk 0 (offset 0) and chunk 1 (offset 65536) are distinct chunks.
        for i in 1..=2500u32 {
            big.extend_from_slice(
                format!("old_chunk_line_{i:05}_padding_text_012345\n").as_bytes(),
            );
        }
        big.extend_from_slice(b"initial_big_tail_marker\n");
        let flog = tmp.write("rotate_follow.log", &big);

        let pty = Pty::open().expect("open pty follow b4");
        let _ = fe_ulib::term::set_size(
            &pty.master,
            fe_ulib::term::WinSize {
                rows: 12,
                cols: 80,
                xpixel: 0,
                ypixel: 0,
            },
        );
        // Open at chunk 0 first so chunk 0 is populated in the LRU cache, then enter follow mode (`F`).
        let mut child = spawn_on_pty(&pty, &["less", "-X", flog.to_str().unwrap()]);
        let mut screen = Vec::new();
        assert!(
            read_pty_until(
                &pty,
                "old_chunk_line_00001",
                Duration::from_secs(5),
                &mut screen
            ),
            "initial chunk 0 missing: {}",
            String::from_utf8_lossy(&screen)
        );
        screen.clear();
        (&pty.master).write_all(b"F").unwrap();
        assert!(
            read_pty_until(
                &pty,
                "initial_big_tail_marker",
                Duration::from_secs(5),
                &mut screen
            ),
            "initial follow tail missing: {}",
            String::from_utf8_lossy(&screen)
        );

        // Truncate in place to a short file (< 64 KiB) with completely different chunk-0 bytes.
        screen.clear();
        fs::write(&flog, b"after_truncate_fresh_chunk0\n").unwrap();
        let ok_trunc = read_pty_until(
            &pty,
            "after_truncate_fresh_chunk0",
            Duration::from_secs(4),
            &mut screen,
        );
        if !ok_trunc {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "less +F showed stale chunk after truncation: {}",
                String::from_utf8_lossy(&screen)
            );
        }

        // Rotate inode: rename old file away and create new file at same path.
        screen.clear();
        let rotated = tmp.path("rotate_follow.log.1");
        fs::rename(&flog, &rotated).unwrap();
        fs::write(&flog, b"after_inode_rotation_marker\n").unwrap();
        let ok_rot = read_pty_until(
            &pty,
            "after_inode_rotation_marker",
            Duration::from_secs(4),
            &mut screen,
        );
        (&pty.master).write_all(b"\x03").unwrap();
        thread::sleep(Duration::from_millis(80));
        (&pty.master).write_all(b"q").unwrap();
        if !ok_rot {
            let _ = child.kill();
        }
        let status = child.wait().expect("wait follow rotate");
        assert!(
            ok_rot,
            "less +F did not pick up rotated inode: {}",
            String::from_utf8_lossy(&screen)
        );
        assert!(status.success(), "less +F rotate exit status: {status:?}");
    }

    // Finding #3: non-seekable piped stdin must render first screen incrementally WITHOUT EOF.
    {
        let pty = Pty::open().expect("open pty pipe");
        let _ = fe_ulib::term::set_size(
            &pty.master,
            fe_ulib::term::WinSize {
                rows: 10,
                cols: 60,
                xpixel: 0,
                ypixel: 0,
            },
        );
        let mut cmd = UCommand::new(bin());
        cmd.args(["less", "-X"]);
        cmd.stdin(UStdio::Piped)
            .stdout(UStdio::Fd(pty.slave.as_raw_fd()))
            .stderr(UStdio::Fd(pty.slave.as_raw_fd()))
            .controlling_terminal(1);
        let mut child = cmd.spawn().expect("spawn less piped stdin");
        let mut pipe_in = child.stdin.take().expect("take child stdin");
        for i in 1..=40u32 {
            let line = format!("stream_line_{i:03}\n");
            pipe_in.write_all(line.as_bytes()).unwrap();
        }
        // Intentionally keep `pipe_in` open (no EOF, simulating `yes | coreutils less`).
        let mut screen = Vec::new();
        let ok = read_pty_until(&pty, "stream_line_001", Duration::from_secs(3), &mut screen);
        if !ok {
            let _ = child.kill();
            drop(pipe_in);
            let _ = child.wait();
            panic!(
                "less blocked on open piped stdin instead of rendering first frame: {}",
                String::from_utf8_lossy(&screen)
            );
        }
        (&pty.master).write_all(b"q").unwrap();
        drop(pipe_in);
        let status = child.wait().expect("wait piped less");
        assert!(status.success(), "piped less exit status: {status:?}");
    }

    // Finding #14: numeric multi-page scroll (`2 `), UTF-8 search (`/café`), and multi-file error exit 1.
    {
        let mut data = String::new();
        for i in 1..=40u32 {
            if i == 25 {
                data.push_str("pg_25_match_café_target\n");
            } else {
                data.push_str(&format!("pg_{i:02}_ordinary_line\n"));
            }
        }
        let nav_file = tmp.write("nav.txt", data.as_bytes());
        let missing = tmp.path("does_not_exist_b4.txt");

        let pty = Pty::open().expect("open pty nav");
        let _ = fe_ulib::term::set_size(
            &pty.master,
            fe_ulib::term::WinSize {
                rows: 6,
                cols: 60,
                xpixel: 0,
                ypixel: 0,
            },
        );
        let mut child = spawn_on_pty(
            &pty,
            &[
                "less",
                "-X",
                missing.to_str().unwrap(),
                nav_file.to_str().unwrap(),
            ],
        );
        let mut screen = Vec::new();
        assert!(
            read_pty_until(&pty, "pg_01_ordinary", Duration::from_secs(4), &mut screen),
            "initial nav screen missing: {}",
            String::from_utf8_lossy(&screen)
        );

        // `2 ` on a 6-row screen (5 body rows) must jump 2 pages from line 1 to line 11.
        screen.clear();
        (&pty.master).write_all(b"2 ").unwrap();
        let ok_2p = read_pty_until(&pty, "pg_11_ordinary", Duration::from_secs(4), &mut screen);
        if !ok_2p {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "less `2 ` did not advance 2 pages to pg_11: {}",
                String::from_utf8_lossy(&screen)
            );
        }

        // UTF-8 search `/café\r` must jump to line 25.
        screen.clear();
        (&pty.master).write_all("/café\r".as_bytes()).unwrap();
        let ok_utf8 = read_pty_until(&pty, "pg_25_match_", Duration::from_secs(4), &mut screen);
        (&pty.master).write_all(b"q").unwrap();
        if !ok_utf8 {
            let _ = child.kill();
        }
        let status = child.wait().expect("wait nav less");
        assert!(
            ok_utf8,
            "less `/café` UTF-8 search failed: {}",
            String::from_utf8_lossy(&screen)
        );
        assert_eq!(
            status.code(),
            Some(1),
            "less must return 1 when one of multiple files failed to open"
        );
    }
}
