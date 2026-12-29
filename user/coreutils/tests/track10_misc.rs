//! Host integration and GNU differential test suite for Track 10 coreutils.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const COREUTILS_BIN: &str = env!("CARGO_BIN_EXE_coreutils");

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("ferrite_t10_{tag}_{pid}_{id}_{nanos}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&p, data).expect("write temp file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_cu(cmd: &str, args: &[&str], stdin_data: Option<&[u8]>, cwd: Option<&Path>) -> Output {
    run_cu_env(cmd, args, stdin_data, cwd, &[])
}

fn run_cu_env(
    cmd: &str,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    cwd: Option<&Path>,
    envs: &[(&str, &str)],
) -> Output {
    let mut c = Command::new(COREUTILS_BIN);
    c.arg(cmd).args(args);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    for (k, v) in envs {
        c.env(k, v);
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_data.is_some() {
        c.stdin(Stdio::piped());
    } else {
        c.stdin(Stdio::null());
    }
    let mut child = c.spawn().expect("spawn coreutils");
    let writer = stdin_data.and_then(|data| {
        let owned = data.to_vec();
        child.stdin.take().map(|mut sin| {
            std::thread::spawn(move || {
                let _ = sin.write_all(&owned);
            })
        })
    });
    let out = child.wait_with_output().expect("wait coreutils");
    if let Some(h) = writer {
        let _ = h.join();
    }
    out
}

fn find_gnu(name: &str) -> Option<PathBuf> {
    let candidates = [
        format!("/usr/bin/{name}"),
        format!("/bin/{name}"),
        format!("/usr/local/bin/{name}"),
    ];
    for p in candidates {
        let path = PathBuf::from(&p);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn run_gnu(
    name: &str,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    cwd: Option<&Path>,
    envs: &[(&str, &str)],
) -> Option<Output> {
    let bin = find_gnu(name)?;
    let mut c = Command::new(bin);
    c.args(args);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    c.env("LC_ALL", "C");
    for (k, v) in envs {
        c.env(k, v);
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_data.is_some() {
        c.stdin(Stdio::piped());
    } else {
        c.stdin(Stdio::null());
    }
    let mut child = c.spawn().ok()?;
    let writer = stdin_data.and_then(|data| {
        let owned = data.to_vec();
        child.stdin.take().map(|mut sin| {
            std::thread::spawn(move || {
                let _ = sin.write_all(&owned);
            })
        })
    });
    let out = child.wait_with_output().ok();
    if let Some(h) = writer {
        let _ = h.join();
    }
    out
}

fn diff_gnu(
    cmd: &str,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    cwd: Option<&Path>,
    envs: &[(&str, &str)],
) {
    let cu = run_cu_env(cmd, args, stdin_data, cwd, envs);
    let Some(gnu) = run_gnu(cmd, args, stdin_data, cwd, envs) else {
        return;
    };
    assert_eq!(
        cu.status.code(),
        gnu.status.code(),
        "{cmd} {args:?}: status mismatch (cu={:?}, gnu={:?})\ncu stderr: {}\ngnu stderr: {}",
        cu.status.code(),
        gnu.status.code(),
        String::from_utf8_lossy(&cu.stderr),
        String::from_utf8_lossy(&gnu.stderr),
    );
    assert_eq!(
        cu.stdout,
        gnu.stdout,
        "{cmd} {args:?}: stdout mismatch\ncu : {:?}\ngnu: {:?}",
        String::from_utf8_lossy(&cu.stdout),
        String::from_utf8_lossy(&gnu.stdout),
    );
}

fn python3_available() -> bool {
    Command::new("python3")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_in_pty(cmd: &str, args: &[&str], cwd: Option<&Path>) -> Option<(i32, Vec<u8>)> {
    if !python3_available() {
        return None;
    }
    let py = r#"
import os, pty, select, subprocess, sys

master, slave = pty.openpty()
cmd = sys.argv[1:]
proc = subprocess.Popen(
    cmd,
    stdin=slave,
    stdout=slave,
    stderr=slave,
    close_fds=True,
)
os.close(slave)
chunks = []
while True:
    r, _, _ = select.select([master], [], [], 0.2)
    if r:
        try:
            data = os.read(master, 4096)
        except OSError:
            break
        if not data:
            break
        chunks.append(data)
    elif proc.poll() is not None:
        # Drain anything buffered
        while True:
            r2, _, _ = select.select([master], [], [], 0.05)
            if not r2:
                break
            try:
                data = os.read(master, 4096)
            except OSError:
                break
            if not data:
                break
            chunks.append(data)
        break
os.close(master)
rc = proc.wait()
sys.stdout.buffer.write(b"".join(chunks))
sys.exit(rc)
"#;
    let mut c = Command::new("python3");
    c.arg("-c").arg(py).arg(COREUTILS_BIN).arg(cmd).args(args);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = c.output().ok()?;
    Some((out.status.code().unwrap_or(-1), out.stdout))
}

#[test]
fn all_32_commands_support_help() {
    let cmds = [
        "date",
        "cal",
        "od",
        "hexdump",
        "strings",
        "base64",
        "echo",
        "printf",
        "expr",
        "clear",
        "reset",
        "true",
        "false",
        "seq",
        "yes",
        "sleep",
        "tee",
        "env",
        "printenv",
        "time",
        "timeout",
        "nohup",
        "watch",
        "md5sum",
        "sha1sum",
        "sha256sum",
        "sha512sum",
        "test",
        "[",
        "tty",
        "stty",
        "xargs",
    ];
    for cmd in cmds {
        let out = run_cu(cmd, &["--help"], None, None);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{cmd} --help failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("Usage:"),
            "{cmd} --help missing Usage: {text:?}"
        );
    }
}

#[test]
fn echo_and_printf_differential() {
    // echo cases
    let echo_cases: &[&[&str]] = &[
        &[],
        &["hello", "world"],
        &["-n", "no", "newline"],
        &["-e", r"a\tb\nc\\d\x41\0102"],
        &["-e", r"before\cafter", "ignored"],
        &["-E", r"a\nb\tc"],
        &["-ne", r"x\ty"],
        &["-en", r"x\x21"],
        &["-z", "literal"],
        &["-n", "-e", r"ok\r\n"],
    ];
    for args in echo_cases {
        diff_gnu("echo", args, None, None, &[]);
    }

    // printf cases
    let printf_cases: &[&[&str]] = &[
        &["hello %s %d\n", "world", "42"],
        &["%05d %+d % d\n", "7", "7", "7"],
        &["%#x %#X %#o %u\n", "255", "255", "64", "42"],
        &["%-6s|%6.3s|\n", "hi", "abcdef"],
        &["%*.*f\n", "10", "3", "3.14159"],
        &["%e %E %g %G\n", "12345.678", "0.00012", "123.4500", "1e9"],
        &["%c %d %d\n", "Z", "'A", "0x10"],
        &["%b", r"one\ntwo\cthree"],
        &["[%s]\n", "a", "b", "c"],
        &["%d %s\n"],
        &["100%% done\n"],
        &["%q\n", "hello world"],
    ];
    for args in printf_cases {
        diff_gnu("printf", args, None, None, &[]);
    }

    // Invalid numeric warns, prints 0, continues, and exits 1
    let bad = run_cu("printf", &["%d %d\n", "bogus", "9"], None, None);
    assert_eq!(bad.status.code(), Some(1));
    assert_eq!(bad.stdout, b"0 9\n");
    assert!(!bad.stderr.is_empty());
}

#[test]
fn misc_true_false_clear_reset_sleep_yes_seq_tee() {
    // true / false
    assert_eq!(run_cu("true", &[], None, None).status.code(), Some(0));
    assert_eq!(
        run_cu("true", &["extra", "--anything"], None, None)
            .status
            .code(),
        Some(0)
    );
    assert_eq!(run_cu("false", &[], None, None).status.code(), Some(1));
    assert_eq!(
        run_cu("false", &["extra", "--anything"], None, None)
            .status
            .code(),
        Some(1)
    );

    // clear / reset
    let cl = run_cu("clear", &[], None, None);
    assert_eq!(cl.status.code(), Some(0));
    assert!(cl.stdout.windows(4).any(|w| w == b"\x1b[2J"));
    assert!(cl.stdout.windows(4).any(|w| w == b"\x1b[3J"));

    let clx = run_cu("clear", &["-x"], None, None);
    assert_eq!(clx.status.code(), Some(0));
    assert!(clx.stdout.windows(4).any(|w| w == b"\x1b[2J"));
    assert!(!clx.stdout.windows(4).any(|w| w == b"\x1b[3J"));

    let rst = run_cu("reset", &[], None, None);
    assert_eq!(rst.status.code(), Some(0));
    assert!(rst.stdout.windows(2).any(|w| w == b"\x1bc"));

    // sleep
    assert_eq!(run_cu("sleep", &["0"], None, None).status.code(), Some(0));
    assert_eq!(
        run_cu("sleep", &["0.01s", "0.01"], None, None)
            .status
            .code(),
        Some(0)
    );
    assert_ne!(
        run_cu("sleep", &["nope"], None, None).status.code(),
        Some(0)
    );

    // seq differential
    let seq_cases: &[&[&str]] = &[
        &["5"],
        &["2", "6"],
        &["1", "2", "10"],
        &["5", "-1", "1"],
        &["5", "1"],
        &["-w", "1", "10"],
        &["-w", "0.5", "0.5", "2.0"],
        &["0", "0.1", "0.5"],
        &["-s", ", ", "1", "4"],
        &["-f", "item-%03.0f", "1", "3"],
        &["-f", "%.2f", "0", "0.25", "1"],
    ];
    for args in seq_cases {
        diff_gnu("seq", args, None, None, &[]);
    }

    // seq large streaming (>300 KiB)
    let big_seq = run_cu("seq", &["1", "60000"], None, None);
    assert_eq!(big_seq.status.code(), Some(0));
    assert!(big_seq.stdout.len() > 300_000);
    assert!(big_seq.stdout.ends_with(b"60000\n"));

    // yes & seq broken pipe (EPIPE): close stdout early and ensure clean quiet exit
    for (cmd, args) in [("yes", &["hi"][..]), ("seq", &["1", "5000000"][..])] {
        let mut child = Command::new(COREUTILS_BIN)
            .arg(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pipe producer");
        let mut out = child.stdout.take().unwrap();
        let mut buf = [0u8; 64];
        out.read_exact(&mut buf).expect("read initial bytes");
        if cmd == "yes" {
            assert!(buf.starts_with(b"hi\nhi\nhi\n"));
        } else {
            assert!(buf.starts_with(b"1\n2\n3\n"));
        }
        drop(out);
        let status = child.wait().expect("wait after EPIPE");
        let mut err = Vec::new();
        child.stderr.take().unwrap().read_to_end(&mut err).unwrap();
        assert!(
            err.is_empty(),
            "{cmd} printed stderr on EPIPE: {}",
            String::from_utf8_lossy(&err)
        );
        // Should either exit 0 (handled EPIPE cleanly) or SIGPIPE
        assert!(
            matches!(status.code(), Some(0) | Some(141) | None),
            "{cmd} unexpected status on EPIPE: {status:?}"
        );
    }

    // tee: multiple files, append, spaces/leading-dash filenames, missing parent continues
    let dir = TempDir::new("tee");
    let f1 = dir.path().join("with space.txt");
    let f2 = dir.path().join("-dash.txt");
    let bad_path = dir.path().join("no_such_dir/out.txt");
    let payload: Vec<u8> = (0..300_000).map(|i| b'a' + (i % 26) as u8).collect();

    let out = run_cu(
        "tee",
        &[
            "--",
            f1.to_str().unwrap(),
            bad_path.to_str().unwrap(),
            f2.to_str().unwrap(),
        ],
        Some(&payload),
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, payload);
    assert_eq!(fs::read(&f1).unwrap(), payload);
    assert_eq!(fs::read(&f2).unwrap(), payload);

    let out2 = run_cu(
        "tee",
        &["-a", "--", f1.to_str().unwrap()],
        Some(b"APPEND"),
        None,
    );
    assert_eq!(out2.status.code(), Some(0));
    assert_eq!(fs::read(&f1).unwrap().len(), payload.len() + 6);
    assert!(fs::read(&f1).unwrap().ends_with(b"APPEND"));
}

#[test]
fn checksums_and_check_mode_differential() {
    let dir = TempDir::new("sum");
    let f_empty = dir.write("empty.bin", b"");
    let f_space = dir.write("hello world.txt", b"hello world\n");
    let f_dash = dir.write("-leading.bin", b"\x00\x01\x02\xffbinary");
    let f_nl = dir.write("line1\nline2.txt", b"newline in name");
    let big: Vec<u8> = (0..300_000usize)
        .map(|i| ((i * 31 + 7) & 0xff) as u8)
        .collect();
    let f_big = dir.write("large.bin", &big);

    for alg in ["md5sum", "sha1sum", "sha256sum", "sha512sum"] {
        // Stdin differential
        diff_gnu(alg, &[], Some(b"The quick brown fox"), None, &[]);
        // Multiple files including space, newline, leading-dash, and large >300 KiB
        diff_gnu(
            alg,
            &[
                "--",
                f_empty.file_name().unwrap().to_str().unwrap(),
                f_space.file_name().unwrap().to_str().unwrap(),
                f_dash.file_name().unwrap().to_str().unwrap(),
                f_nl.file_name().unwrap().to_str().unwrap(),
                f_big.file_name().unwrap().to_str().unwrap(),
            ],
            None,
            Some(dir.path()),
            &[],
        );
        // --tag (BSD style) and -z (NUL terminated)
        diff_gnu(
            alg,
            &["--tag", "hello world.txt"],
            None,
            Some(dir.path()),
            &[],
        );
        diff_gnu(
            alg,
            &["-z", "empty.bin", "hello world.txt"],
            None,
            Some(dir.path()),
            &[],
        );

        // Generate checksums and verify with -c (both standard and --tag)
        let generated = run_cu(
            alg,
            &[
                "--",
                "empty.bin",
                "hello world.txt",
                "-leading.bin",
                "line1\nline2.txt",
                "large.bin",
            ],
            None,
            Some(dir.path()),
        );
        assert_eq!(generated.status.code(), Some(0));
        let manifest = dir.write(&format!("{alg}.sums"), &generated.stdout);
        let chk = run_cu(
            alg,
            &["-c", manifest.file_name().unwrap().to_str().unwrap()],
            None,
            Some(dir.path()),
        );
        assert_eq!(chk.status.code(), Some(0));
        let chk_out = String::from_utf8_lossy(&chk.stdout);
        assert!(chk_out.contains("hello world.txt: OK"));
        assert!(chk_out.contains("large.bin: OK"));

        // BSD tag check
        let tag_gen = run_cu(alg, &["--tag", "hello world.txt"], None, Some(dir.path()));
        let chk_tag = run_cu(alg, &["-c"], Some(&tag_gen.stdout), Some(dir.path()));
        assert_eq!(chk_tag.status.code(), Some(0));

        // Continue after missing file
        let cont = run_cu(alg, &["missing.file", "empty.bin"], None, Some(dir.path()));
        assert_eq!(cont.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&cont.stdout).contains("empty.bin"));
    }

    // Check failure modes: tampered file, missing file, --ignore-missing, --status, --strict
    let good = run_cu("sha256sum", &["hello world.txt"], None, Some(dir.path()));
    let mut bad_manifest = String::from_utf8(good.stdout).unwrap();
    bad_manifest
        .push_str("0000000000000000000000000000000000000000000000000000000000000000  empty.bin\n");
    bad_manifest
        .push_str("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  absent.bin\n");
    let chk_fail = run_cu(
        "sha256sum",
        &["-c"],
        Some(bad_manifest.as_bytes()),
        Some(dir.path()),
    );
    assert_eq!(chk_fail.status.code(), Some(1));
    let out_s = String::from_utf8_lossy(&chk_fail.stdout);
    assert!(out_s.contains("hello world.txt: OK"));
    assert!(out_s.contains("empty.bin: FAILED"));
    assert!(out_s.contains("absent.bin: FAILED open or read"));

    let status_fail = run_cu(
        "sha256sum",
        &["-c", "--status"],
        Some(bad_manifest.as_bytes()),
        Some(dir.path()),
    );
    assert_eq!(status_fail.status.code(), Some(1));
    assert!(status_fail.stdout.is_empty());

    let only_missing = format!(
        "{}e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  absent.bin\n",
        String::from_utf8(run_cu("sha256sum", &["hello world.txt"], None, Some(dir.path())).stdout)
            .unwrap()
    );
    let ign = run_cu(
        "sha256sum",
        &["-c", "--ignore-missing", "--quiet"],
        Some(only_missing.as_bytes()),
        Some(dir.path()),
    );
    assert_eq!(ign.status.code(), Some(0));
    assert!(ign.stdout.is_empty());

    let malformed = b"not a valid checksum line\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  empty.bin\n";
    let strict = run_cu(
        "sha256sum",
        &["-c", "--strict", "-w"],
        Some(malformed),
        Some(dir.path()),
    );
    assert_eq!(strict.status.code(), Some(1));
}

#[test]
fn test_and_bracket_differential() {
    let dir = TempDir::new("testcmd");
    let f_empty = dir.write("empty", b"");
    let f_nonempty = dir.write("nonempty", b"abc");
    let sub = dir.path().join("subdir");
    fs::create_dir(&sub).unwrap();
    let link = dir.path().join("sym");
    std::os::unix::fs::symlink(&f_nonempty, &link).unwrap();

    let fe = f_empty.to_str().unwrap();
    let fn_ = f_nonempty.to_str().unwrap();
    let sd = sub.to_str().unwrap();
    let sl = link.to_str().unwrap();
    let missing = dir.path().join("nope");
    let ms = missing.to_str().unwrap();

    let cases: &[&[&str]] = &[
        &[],
        &[""],
        &["nonempty"],
        &["-f"],
        &["!"],
        &["!", ""],
        &["!", "x"],
        &["-z", ""],
        &["-z", "a"],
        &["-n", "a"],
        &["-n", ""],
        &["abc", "=", "abc"],
        &["abc", "==", "abc"],
        &["abc", "!=", "def"],
        &["-5", "-lt", "3"],
        &["42", "-eq", "42"],
        &["42", "-ne", "41"],
        &["42", "-ge", "42"],
        &["42", "-gt", "42"],
        &["-10", "-le", "-10"],
        &["-e", fn_],
        &["-e", ms],
        &["-f", fn_],
        &["-f", sd],
        &["-d", sd],
        &["-d", fn_],
        &["-L", sl],
        &["-h", sl],
        &["-L", fn_],
        &["-s", fn_],
        &["-s", fe],
        &["-r", fn_],
        &["-w", fn_],
        &[fn_, "-ef", sl],
        &[fn_, "-ef", fe],
        &["1", "-eq", "1", "-a", "2", "-eq", "2"],
        &["1", "-eq", "2", "-a", "2", "-eq", "2"],
        &["1", "-eq", "2", "-o", "2", "-eq", "2"],
        &["!", "(", "1", "-eq", "2", "-o", "3", "-eq", "4", ")"],
        &["(", "a", "=", "a", ")", "-a", "(", "b", "!=", "c", ")"],
    ];

    for args in cases {
        diff_gnu("test", args, None, None, &[]);
        let mut b_args: Vec<&str> = args.to_vec();
        b_args.push("]");
        diff_gnu("[", &b_args, None, None, &[]);
    }

    // Shell-compatible lexical ordering operators (< and >)
    assert_eq!(
        run_cu("test", &["abc", "<", "abd"], None, None)
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_cu("test", &["abd", "<", "abc"], None, None)
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run_cu("[", &["abd", ">", "abc", "]"], None, None)
            .status
            .code(),
        Some(0)
    );

    // Syntax error exit code 2
    assert_eq!(
        run_cu("[", &["a", "=", "a"], None, None).status.code(),
        Some(2)
    );
    assert_eq!(
        run_cu("test", &["abc", "-eq", "1"], None, None)
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn expr_differential() {
    let cases: &[&[&str]] = &[
        &["1", "+", "2"],
        &["10", "-", "3", "*", "2"],
        &["(", "10", "-", "3", ")", "*", "2"],
        &["20", "/", "6"],
        &["20", "%", "6"],
        &["-7", "+", "2"],
        &["0", "|", "fallback"],
        &["first", "|", "second"],
        &["first", "&", "second"],
        &["0", "&", "second"],
        &["5", "<", "10"],
        &["10", "<", "5"],
        &["abc", "<", "abd"],
        &["5", "=", "5"],
        &["5", "!=", "5"],
        &["length", "hello"],
        &["substr", "abcdef", "2", "3"],
        &["substr", "abcdef", "0", "3"],
        &["index", "abcdef", "xd"],
        &["index", "abcdef", "xyz"],
        &["foobar", ":", "foo"],
        &["foobar", ":", r"foo\(.*\)"],
        &["match", "abc123def", r"[a-z]*\([0-9]*\)"],
        &["+", "length"],
        &["0"],
        &[""],
    ];
    for args in cases {
        diff_gnu("expr", args, None, None, &[]);
    }
    // Division by zero and syntax errors -> exit 2
    assert_eq!(
        run_cu("expr", &["1", "/", "0"], None, None).status.code(),
        Some(2)
    );
    assert_eq!(
        run_cu("expr", &["(", "1", "+", "2"], None, None)
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn dump_base64_od_hexdump_strings_differential() {
    let dir = TempDir::new("dump");
    let sample =
        b"\x00\x01\x02Hello, Ferrite!\x00\x00\x00\x00\xff\xfeABCD1234\n\tsecond_string!\x00";
    let _ = dir.write("sample.bin", sample);
    let repeated = [0x41u8; 64];
    let _ = dir.write("repeat.bin", &repeated);

    // Large streaming binary >300 KiB
    let mut large = Vec::with_capacity(300_000);
    for i in 0..300_000usize {
        if i == 150_000 {
            large.extend_from_slice(b"\x00STREAMING_MARKER_TOKEN\x00");
        }
        large.push(((i * 17 + 3) & 0xff) as u8);
    }
    let f_large = dir.write("large.bin", &large);

    // base64 differential & streaming round-trip
    for args in [
        &[][..],
        &["-w", "0"][..],
        &["-w", "16"][..],
        &["-w", "76"][..],
    ] {
        diff_gnu("base64", args, Some(sample), None, &[]);
    }
    let enc = run_cu("base64", &[f_large.to_str().unwrap()], None, None);
    assert_eq!(enc.status.code(), Some(0));
    let dec = run_cu("base64", &["-d"], Some(&enc.stdout), None);
    assert_eq!(dec.status.code(), Some(0));
    assert_eq!(dec.stdout, large);

    let ign = run_cu("base64", &["-d", "-i"], Some(b"SGVs!@#bG8=\n"), None);
    assert_eq!(ign.status.code(), Some(0));
    assert_eq!(ign.stdout, b"Hello");

    let bad_b64 = run_cu("base64", &["-d"], Some(b"!!!invalid!!!"), None);
    assert_eq!(bad_b64.status.code(), Some(1));

    // od differential
    let od_cases: &[&[&str]] = &[
        &["sample.bin"],
        &["-A", "x", "-t", "x1", "sample.bin"],
        &["-A", "d", "-t", "c", "sample.bin"],
        &["-A", "n", "-t", "x1", "sample.bin"],
        &["-t", "a", "-N", "20", "sample.bin"],
        &["-t", "u2", "-j", "2", "-N", "16", "sample.bin"],
        &["-t", "x1", "repeat.bin"],
        &["-v", "-t", "x1", "repeat.bin"],
        &["-w8", "-t", "x1", "sample.bin"],
    ];
    for args in od_cases {
        diff_gnu("od", args, None, Some(dir.path()), &[]);
    }

    // hexdump -C exact verification (+ optional differential if installed)
    let hd = run_cu("hexdump", &["-C", "sample.bin"], None, Some(dir.path()));
    assert_eq!(hd.status.code(), Some(0));
    let hd_s = String::from_utf8_lossy(&hd.stdout);
    assert!(hd_s.starts_with(
        "00000000  00 01 02 48 65 6c 6c 6f  2c 20 46 65 72 72 69 74  |...Hello, Ferrit|\n"
    ));
    let hd_rep = run_cu("hexdump", &["-C", "repeat.bin"], None, Some(dir.path()));
    assert_eq!(hd_rep.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&hd_rep.stdout).contains("\n*\n"));
    let hd_v = run_cu(
        "hexdump",
        &["-C", "-v", "repeat.bin"],
        None,
        Some(dir.path()),
    );
    assert!(!String::from_utf8_lossy(&hd_v.stdout).contains("\n*\n"));
    diff_gnu(
        "hexdump",
        &["-C", "sample.bin"],
        None,
        Some(dir.path()),
        &[],
    );
    diff_gnu(
        "hexdump",
        &["-C", "repeat.bin"],
        None,
        Some(dir.path()),
        &[],
    );

    // strings differential + UTF-16 + streaming
    for args in [
        &["sample.bin"][..],
        &["-n", "6", "sample.bin"][..],
        &["-t", "x", "sample.bin"][..],
        &["-t", "d", "sample.bin"][..],
        &["-f", "sample.bin"][..],
    ] {
        diff_gnu("strings", args, None, Some(dir.path()), &[]);
    }
    let st_large = run_cu(
        "strings",
        &["-n", "12", f_large.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(st_large.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&st_large.stdout).contains("STREAMING_MARKER_TOKEN"));

    // UTF-16LE extraction
    let utf16le: Vec<u8> = "FerriteOS"
        .bytes()
        .flat_map(|b| [b, 0])
        .chain([0, 0])
        .collect();
    let st_u16 = run_cu("strings", &["-e", "l", "-n", "5"], Some(&utf16le), None);
    assert_eq!(st_u16.status.code(), Some(0));
    assert_eq!(st_u16.stdout, b"FerriteOS\n");

    // Continue after missing file
    let st_err = run_cu(
        "strings",
        &["missing.bin", "sample.bin"],
        None,
        Some(dir.path()),
    );
    assert_eq!(st_err.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&st_err.stdout).contains("Hello, Ferrite!"));
}

#[test]
fn date_and_cal_differential() {
    let utc = &[("TZ", "UTC")];
    let date_cases: &[&[&str]] = &[
        &["-u", "-d", "@0", "+%Y-%m-%d %H:%M:%S %a %b %u %w %j %Z %z"],
        &["-u", "-d", "@1700000000", "+%F %T %R %A %B %I %p %V %G"],
        &["-u", "-d", "2024-02-29 23:59:59", "+%Y-%m-%d %H:%M:%S %j"],
        &["-u", "-d", "@1700000000", "-I"],
        &["-u", "-d", "@1700000000", "-Iseconds"],
        &["-u", "-d", "@1700000000", "-R"],
        &["-u", "-d", "@1700000000", "--rfc-3339=seconds"],
        &["-u", "-d", "@1700000000", "--rfc-3339=date"],
    ];
    for args in date_cases {
        diff_gnu("date", args, None, None, utc);
    }

    // TZ offset handling (EST5 => UTC-5)
    let est = run_cu_env(
        "date",
        &["-d", "@0", "+%Y-%m-%d %H:%M:%S %Z %z"],
        None,
        None,
        &[("TZ", "EST5")],
    );
    assert_eq!(est.status.code(), Some(0));
    assert_eq!(est.stdout, b"1969-12-31 19:00:00 EST -0500\n");

    // Reference file (-r)
    let dir = TempDir::new("date_ref");
    let f = dir.write("ref.txt", b"hi");
    diff_gnu(
        "date",
        &["-u", "-r", f.to_str().unwrap(), "+%s"],
        None,
        None,
        utc,
    );

    // cal: leap year Feb 2024, Monday-first, Julian, week numbers, 3-month, full year
    let cal_feb = run_cu("cal", &["2", "2024"], None, None);
    assert_eq!(cal_feb.status.code(), Some(0));
    let feb_s = String::from_utf8_lossy(&cal_feb.stdout);
    assert!(feb_s.contains("February 2024"));
    assert!(feb_s.contains("29"));

    let cal_mon = run_cu("cal", &["-m", "1", "2025"], None, None);
    assert_eq!(cal_mon.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&cal_mon.stdout).contains("Mo Tu We Th Fr Sa Su"));

    let cal_j = run_cu("cal", &["-j", "2", "2024"], None, None);
    assert_eq!(cal_j.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&cal_j.stdout).contains("60"));

    let cal_w = run_cu("cal", &["-w", "1", "2025"], None, None);
    assert_eq!(cal_w.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&cal_w.stdout).contains("January 2025"));

    let cal_3 = run_cu("cal", &["-3", "1", "2025"], None, None);
    assert_eq!(cal_3.status.code(), Some(0));
    let s3 = String::from_utf8_lossy(&cal_3.stdout);
    assert!(
        s3.contains("December 2024") && s3.contains("January 2025") && s3.contains("February 2025")
    );

    let cal_y = run_cu("cal", &["-y", "2025"], None, None);
    assert_eq!(cal_y.status.code(), Some(0));
    let sy = String::from_utf8_lossy(&cal_y.stdout);
    assert!(sy.contains("2025") && sy.contains("January") && sy.contains("December"));

    assert_eq!(
        run_cu("cal", &["13", "2025"], None, None).status.code(),
        Some(2)
    );
}

#[test]
fn run_env_printenv_time_timeout_nohup_watch() {
    let dir = TempDir::new("run");

    // env & printenv
    let pe = run_cu_env(
        "printenv",
        &["FERRITE_TEST_VAR"],
        None,
        None,
        &[("FERRITE_TEST_VAR", "val123")],
    );
    assert_eq!(pe.status.code(), Some(0));
    assert_eq!(pe.stdout, b"val123\n");

    let pe_z = run_cu_env(
        "printenv",
        &["-0", "FERRITE_TEST_VAR"],
        None,
        None,
        &[("FERRITE_TEST_VAR", "val123")],
    );
    assert_eq!(pe_z.status.code(), Some(0));
    assert_eq!(pe_z.stdout, b"val123\0");

    let pe_miss = run_cu("printenv", &["DEFINITELY_NOT_SET_XYZ_999"], None, None);
    assert_eq!(pe_miss.status.code(), Some(1));

    let env_i = run_cu_env(
        "env",
        &["-i", "FOO=bar", "BAZ=qux"],
        None,
        None,
        &[("LEAK_CHECK", "should_not_appear")],
    );
    assert_eq!(env_i.status.code(), Some(0));
    let env_lines: BTreeSet<_> = String::from_utf8_lossy(&env_i.stdout)
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        env_lines,
        BTreeSet::from(["FOO=bar".into(), "BAZ=qux".into()])
    );

    let env_u = run_cu_env(
        "env",
        &["-u", "DROPME", COREUTILS_BIN, "printenv", "DROPME"],
        None,
        None,
        &[("DROPME", "1")],
    );
    assert_eq!(env_u.status.code(), Some(1));

    let env_c = run_cu(
        "env",
        &["-C", dir.path().to_str().unwrap(), COREUTILS_BIN, "pwd"],
        None,
        None,
    );
    assert_eq!(env_c.status.code(), Some(0));
    assert_eq!(
        Path::new(String::from_utf8_lossy(&env_c.stdout).trim())
            .canonicalize()
            .unwrap(),
        dir.path().canonicalize().unwrap()
    );

    let env_s = run_cu("env", &["-i", "-S", "ALPHA=1 BETA=2"], None, None);
    assert_eq!(env_s.status.code(), Some(0));
    let s_lines: BTreeSet<_> = String::from_utf8_lossy(&env_s.stdout)
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(s_lines, BTreeSet::from(["ALPHA=1".into(), "BETA=2".into()]));

    assert_eq!(
        run_cu("env", &["/no/such/binary_ferrite_t10"], None, None)
            .status
            .code(),
        Some(127)
    );

    // time
    let t_out = run_cu("time", &["-p", COREUTILS_BIN, "true"], None, None);
    assert_eq!(t_out.status.code(), Some(0));
    let t_err = String::from_utf8_lossy(&t_out.stderr);
    assert!(t_err.contains("real ") && t_err.contains("user ") && t_err.contains("sys "));

    let t_file = dir.path().join("timing.txt");
    let t_f = run_cu(
        "time",
        &["-p", "-o", t_file.to_str().unwrap(), COREUTILS_BIN, "false"],
        None,
        None,
    );
    assert_eq!(t_f.status.code(), Some(1));
    assert!(fs::read_to_string(&t_file).unwrap().contains("real "));

    // timeout: fast success, timeout -> 124, --preserve-status -> 143/137, -s KILL
    let to_ok = run_cu("timeout", &["5", COREUTILS_BIN, "echo", "fast"], None, None);
    assert_eq!(to_ok.status.code(), Some(0));
    assert_eq!(to_ok.stdout, b"fast\n");

    let to_hit = run_cu("timeout", &["0.1", COREUTILS_BIN, "sleep", "5"], None, None);
    assert_eq!(to_hit.status.code(), Some(124));

    let to_pres = run_cu(
        "timeout",
        &[
            "--preserve-status",
            "-s",
            "KILL",
            "0.1",
            COREUTILS_BIN,
            "sleep",
            "5",
        ],
        None,
        None,
    );
    assert_eq!(to_pres.status.code(), Some(137));

    // nohup with piped stdout keeps stdout; in PTY redirects to nohup.out
    let nh_pipe = run_cu(
        "nohup",
        &[COREUTILS_BIN, "echo", "piped"],
        None,
        Some(dir.path()),
    );
    assert_eq!(nh_pipe.status.code(), Some(0));
    assert_eq!(nh_pipe.stdout, b"piped\n");

    if let Some((rc, _pty_out)) = run_in_pty(
        "nohup",
        &[COREUTILS_BIN, "echo", "from_pty"],
        Some(dir.path()),
    ) {
        assert_eq!(rc, 0);
        let nohup_out =
            fs::read_to_string(dir.path().join("nohup.out")).expect("nohup.out created");
        assert!(nohup_out.contains("from_pty"));
    }

    // watch: -e exits on command failure; -g exits when output changes
    let w_err = run_cu(
        "watch",
        &["-n", "0.05", "-t", "-e", "-x", COREUTILS_BIN, "false"],
        None,
        None,
    );
    assert_eq!(w_err.status.code(), Some(1));

    let tick_file = dir.path().join("tick.txt");
    let script = format!(
        "if [ -f '{p}' ]; then echo two; else echo one > '{p}'; echo one; fi",
        p = tick_file.display()
    );
    let w_chg = run_cu("watch", &["-n", "0.05", "-g", &script], None, None);
    assert_eq!(w_chg.status.code(), Some(0));
    let w_s = String::from_utf8_lossy(&w_chg.stdout);
    assert!(w_s.contains("one") && w_s.contains("two"));
}

#[test]
fn tty_stty_and_test_t_with_and_without_pty() {
    // Non-TTY stdin
    let t_pipe = run_cu("tty", &[], None, None);
    assert_eq!(t_pipe.status.code(), Some(1));
    assert_eq!(t_pipe.stdout, b"not a tty\n");

    let ts_pipe = run_cu("tty", &["-s"], None, None);
    assert_eq!(ts_pipe.status.code(), Some(1));
    assert!(ts_pipe.stdout.is_empty());

    let st_pipe = run_cu("stty", &["-a"], None, None);
    assert_eq!(st_pipe.status.code(), Some(1));

    let test_t_pipe = run_cu("test", &["-t", "0"], None, None);
    assert_eq!(test_t_pipe.status.code(), Some(1));

    // Real PTY tests
    if let Some((rc, out)) = run_in_pty("tty", &[], None) {
        assert_eq!(rc, 0);
        let s = String::from_utf8_lossy(&out);
        assert!(s.trim().starts_with("/dev/"), "unexpected tty path: {s:?}");
    }
    if let Some((rc, out)) = run_in_pty("tty", &["-s"], None) {
        assert_eq!(rc, 0);
        assert!(out.is_empty());
    }
    if let Some((rc, _)) = run_in_pty("test", &["-t", "0"], None) {
        assert_eq!(rc, 0);
    }
    if let Some((rc, out)) = run_in_pty("stty", &["-a"], None) {
        assert_eq!(rc, 0);
        let s = String::from_utf8_lossy(&out);
        assert!(s.contains("rows") && s.contains("columns") && s.contains("echo"));
    }
    if let Some((rc, out)) = run_in_pty("stty", &["size"], None) {
        assert_eq!(rc, 0);
        let s = String::from_utf8_lossy(&out);
        let parts: Vec<&str> = s.split_whitespace().collect();
        assert_eq!(parts.len(), 2);
        assert!(parts[0].parse::<u32>().is_ok() && parts[1].parse::<u32>().is_ok());
    }
    // Mutate and restore via stty -g on a persistent PTY slave
    if python3_available() {
        let py = r#"
import os, pty, subprocess, sys
cu = sys.argv[1]
m, s = pty.openpty()
def run(*args):
    return subprocess.run([cu, "stty", *args], stdin=s, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

saved = run("-g")
assert saved.returncode == 0, saved.stderr
saved_str = saved.stdout.strip()
assert saved_str.count(":") >= 4, saved_str

r1 = run("-echo", "rows", "40", "cols", "100")
assert r1.returncode == 0, r1.stderr

a1 = run("-a")
assert "-echo" in a1.stdout, a1.stdout
sz = run("size")
assert sz.stdout.strip() == "40 100", sz.stdout

r2 = run(saved_str)
assert r2.returncode == 0, r2.stderr
a2 = run("-a")
assert " echo" in a2.stdout or "\necho" in a2.stdout, a2.stdout

r3 = run("sane")
assert r3.returncode == 0, r3.stderr
os.close(s)
os.close(m)
"#;
        let out = Command::new("python3")
            .arg("-c")
            .arg(py)
            .arg(COREUTILS_BIN)
            .output()
            .expect("run stty PTY script");
        assert!(
            out.status.success(),
            "stty PTY round-trip failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn xargs_modes_parallel_and_differential() {
    // Differential basic whitespace, quotes, -n, -L, -0, -d, -I, -r, -E
    let xargs_cases: &[(&[&str], &[u8])] = &[
        (&[], b"one two\nthree   four\n"),
        (&["-n", "2"], b"a b c d e\n"),
        (&["-L", "1"], b"a b\nc d e\n\nf\n"),
        (&["-0", "-n", "2"], b"with space\0-dash\0line1\nline2\0"),
        (&["-d", ",", "-n", "2"], b"alpha,beta,gamma,delta"),
        (
            &["-I", "{}", "echo", "item=[{}]", "again={}"],
            b"foo\nbar baz\n",
        ),
        (&["-r", "echo", "ran"], b"   \n\t\n"),
        (&["-E", "STOP"], b"a b STOP c d\n"),
        (&[], b"'hello world' \"foo bar\" baz\\ qux\n"),
    ];
    for (args, input) in xargs_cases {
        diff_gnu("xargs", args, Some(input), None, &[]);
    }

    // -P parallel execution (verify all 20 items produced, order-independent)
    let input: String = (1..=20).map(|i| format!("item{i}\n")).collect();
    let par = run_cu(
        "xargs",
        &["-n", "1", "-P", "4", COREUTILS_BIN, "echo"],
        Some(input.as_bytes()),
        None,
    );
    assert_eq!(par.status.code(), Some(0));
    let got: BTreeSet<String> = String::from_utf8_lossy(&par.stdout)
        .lines()
        .map(String::from)
        .collect();
    let expected: BTreeSet<String> = (1..=20).map(|i| format!("item{i}")).collect();
    assert_eq!(got, expected);

    // -t verbose prints command to stderr
    let verb = run_cu(
        "xargs",
        &["-t", COREUTILS_BIN, "echo"],
        Some(b"hello\n"),
        None,
    );
    assert_eq!(verb.status.code(), Some(0));
    assert_eq!(verb.stdout, b"hello\n");
    assert!(String::from_utf8_lossy(&verb.stderr).contains("hello"));

    // Exit codes: child returns 1 -> 123; missing command -> 127
    let fail = run_cu(
        "xargs",
        &["-n", "1", COREUTILS_BIN, "false"],
        Some(b"a b\n"),
        None,
    );
    assert_eq!(fail.status.code(), Some(123));

    let missing = run_cu(
        "xargs",
        &["/no/such/xargs_target_ferrite"],
        Some(b"a\n"),
        None,
    );
    assert_eq!(missing.status.code(), Some(127));

    // Large streaming input (2,000 items batched by 50)
    let big_in: String = (0..2000).map(|i| format!("tok{i}\n")).collect();
    let big_out = run_cu(
        "xargs",
        &["-n", "50", COREUTILS_BIN, "echo"],
        Some(big_in.as_bytes()),
        None,
    );
    assert_eq!(big_out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&big_out.stdout).lines().count(), 40);
}

#[test]
fn edge_cases_od_hexdump_expr_timeout_xargs_stty_tz() {
    let dir = TempDir::new("edges");
    let data = b"\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0fXYZ";
    let _ = dir.write("edge.bin", data);

    // od multi-format & shorthand flags differential against GNU od
    let od_extra: &[&[&str]] = &[
        &["-t", "x1", "-t", "c", "edge.bin"],
        &["-t", "x2", "-t", "c", "edge.bin"],
        &["-b", "edge.bin"],
        &["-x", "edge.bin"],
        &["-d", "edge.bin"],
        &["-i", "-N", "16", "edge.bin"],
        &["-o", "edge.bin"],
        &["-j", "4", "-N", "8", "-t", "x2", "edge.bin"],
    ];
    for args in od_extra {
        diff_gnu("od", args, None, Some(dir.path()), &[]);
    }

    // hexdump alternate modes & partial trailing line
    for flag in ["-b", "-c", "-d", "-o", "-x", "-C"] {
        let out = run_cu(
            "hexdump",
            &[flag, "-s", "2", "-n", "11", "edge.bin"],
            None,
            Some(dir.path()),
        );
        assert_eq!(out.status.code(), Some(0), "hexdump {flag} failed");
        assert!(!out.stdout.is_empty());
    }

    // expr regex non-match with and without capture groups (differential)
    let expr_extra: &[&[&str]] = &[
        &["abc", ":", "xyz"],
        &["abc", ":", r"x\(.*\)"],
        &["abc", ":", r"a\(.*\)c"],
        &["123", ":", r"\([0-9]*\)"],
        &["-10", "/", "3"],
        &["-10", "%", "3"],
    ];
    for args in expr_extra {
        diff_gnu("expr", args, None, None, &[]);
    }

    // date POSIX TZ sign inversion (IST-5:30 => UTC+05:30)
    let ist = run_cu_env(
        "date",
        &["-d", "@0", "+%Y-%m-%d %H:%M:%S %Z %z"],
        None,
        None,
        &[("TZ", "IST-5:30")],
    );
    assert_eq!(ist.status.code(), Some(0));
    assert_eq!(ist.stdout, b"1970-01-01 05:30:00 IST +0530\n");

    // timeout -k escalation when child traps SIGTERM, plus -v verbose diagnostic and invalid duration (125)
    let esc = run_cu(
        "timeout",
        &[
            "-v",
            "-k",
            "0.1",
            "0.1",
            "/bin/sh",
            "-c",
            "trap '' TERM; sleep 5",
        ],
        None,
        None,
    );
    assert!(
        matches!(esc.status.code(), Some(124) | Some(137)),
        "timeout -k unexpected status: {:?}",
        esc.status.code()
    );
    assert!(
        !esc.stderr.is_empty(),
        "timeout -v should emit diagnostic to stderr"
    );
    assert_eq!(
        run_cu("timeout", &["bad_dur", COREUTILS_BIN, "true"], None, None)
            .status
            .code(),
        Some(125)
    );

    // xargs exit 255 stops immediately with exit 124; -s limits command line length
    let x255 = run_cu(
        "xargs",
        &["-n", "1", "/bin/sh", "-c", "echo $1; exit 255", "_"],
        Some(b"first second third\n"),
        None,
    );
    assert_eq!(x255.status.code(), Some(124));
    assert_eq!(x255.stdout, b"first\n");

    let xs_limit = (COREUTILS_BIN.len() + 24).to_string();
    let xs = run_cu(
        "xargs",
        &["-s", &xs_limit, COREUTILS_BIN, "echo"],
        Some(b"aaaaaaaaaa bbbbbbbbbb cccccccccc\n"),
        None,
    );
    assert_eq!(xs.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&xs.stdout).lines().count() >= 2);

    // stty -F, raw, cooked, intr on a real PTY
    if python3_available() {
        let py = r#"
import os, pty, subprocess, sys
cu = sys.argv[1]
m, s = pty.openpty()
sname = os.ttyname(s)
def run(*args):
    return subprocess.run([cu, "stty", "-F", sname, *args], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

r_raw = run("raw")
assert r_raw.returncode == 0, r_raw.stderr
a_raw = run("-a")
assert "-icanon" in a_raw.stdout and "-onlcr" in a_raw.stdout and "-echo" in a_raw.stdout, a_raw.stdout

r_cook = run("cooked", "intr", "^G")
assert r_cook.returncode == 0, r_cook.stderr
a_cook = run("-a")
assert "intr = ^G" in a_cook.stdout, a_cook.stdout

r_sane = run("sane")
assert r_sane.returncode == 0, r_sane.stderr
os.close(s)
os.close(m)
"#;
        let out = Command::new("python3")
            .arg("-c")
            .arg(py)
            .arg(COREUTILS_BIN)
            .output()
            .expect("run stty -F PTY script");
        assert!(
            out.status.success(),
            "stty -F PTY test failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // watch inside a real PTY with -n 0.05 -e
    if let Some((rc, pty_out)) = run_in_pty(
        "watch",
        &["-n", "0.05", "-e", "-x", COREUTILS_BIN, "false"],
        None,
    ) {
        assert_eq!(rc, 1);
        assert!(String::from_utf8_lossy(&pty_out).contains("Every 0.1s:") || !pty_out.is_empty());
    }
}

#[test]
fn review_findings_high_regression() {
    let dir = TempDir::new("high");

    // 1. base64 -d sentinel collision ('9' == 61 == b'=') + padding validation + concatenated streams
    for b in 0u8..=255u8 {
        for sample in [
            vec![b],
            vec![b, b.wrapping_add(1)],
            vec![b, b.wrapping_add(1), b.wrapping_add(2)],
        ] {
            let enc = run_cu("base64", &[], Some(&sample), None);
            assert_eq!(enc.status.code(), Some(0));
            let dec = run_cu("base64", &["-d"], Some(&enc.stdout), None);
            assert_eq!(
                dec.status.code(),
                Some(0),
                "failed decoding byte {b} len {}",
                sample.len()
            );
            assert_eq!(
                dec.stdout,
                sample,
                "round-trip mismatch for byte {b} len {}",
                sample.len()
            );
        }
    }
    for encoded in [b"9A==".as_slice(), b"A9A=".as_slice(), b"AA9=".as_slice()] {
        diff_gnu("base64", &["-d"], Some(encoded), None, &[]);
    }
    // Reject invalid embedded padding even under -di
    assert_eq!(
        run_cu("base64", &["-d"], Some(b"QU=A"), None).status.code(),
        Some(1)
    );
    assert_eq!(
        run_cu("base64", &["-di"], Some(b"QU=A"), None)
            .status
            .code(),
        Some(1)
    );
    // Allow concatenated padded streams
    let concat = run_cu("base64", &["-d"], Some(b"QU==QU=="), None);
    assert_eq!(concat.status.code(), Some(0));
    assert_eq!(concat.stdout, b"AA");

    // 2. *sum -c UTF-8 char-boundary panic when multi-byte UTF-8 straddles hlen
    for (cmd, hlen) in [
        ("md5sum", 32usize),
        ("sha1sum", 40usize),
        ("sha256sum", 64usize),
        ("sha512sum", 128usize),
    ] {
        let mut line = "a".repeat(hlen - 1);
        line.push('é'); // 2-byte UTF-8 straddling byte index hlen
        line.push_str("  foo.txt\n");
        let out = run_cu(cmd, &["-c"], Some(line.as_bytes()), Some(dir.path()));
        assert_eq!(
            out.status.code(),
            Some(1),
            "{cmd} -c should cleanly fail (rc=1), not panic: {:?}",
            out.status
        );
    }

    // 3. strings -n huge min_len must not OOM abort
    let str_huge = run_cu(
        "strings",
        &["-n", "999999999999"],
        Some(b"hello world\n"),
        None,
    );
    assert_eq!(str_huge.status.code(), Some(0));
    assert!(str_huge.stdout.is_empty());

    // 4. seq i128 overflow panics and seq 1 inf 10 printing NaN
    let s_max = run_cu(
        "seq",
        &[
            "170141183460469231731687303715884105727",
            "1",
            "170141183460469231731687303715884105727",
        ],
        None,
        None,
    );
    assert_eq!(s_max.status.code(), Some(0));
    assert_eq!(s_max.stdout, b"170141183460469231731687303715884105727\n");

    let s_min = run_cu(
        "seq",
        &[
            "-170141183460469231731687303715884105728",
            "-1",
            "-170141183460469231731687303715884105728",
        ],
        None,
        None,
    );
    assert_eq!(s_min.status.code(), Some(0));
    assert_eq!(s_min.stdout, b"-170141183460469231731687303715884105728\n");

    let s_wide = run_cu(
        "seq",
        &[
            "-100000000000000000000000000000000000000",
            "100000000000000000000000000000000000000",
            "100000000000000000000000000000000000000",
        ],
        None,
        None,
    );
    assert_eq!(s_wide.status.code(), Some(0));
    assert_eq!(
        s_wide.stdout,
        b"-100000000000000000000000000000000000000\n0\n100000000000000000000000000000000000000\n"
    );

    let s_inf = run_cu("seq", &["1", "inf", "10"], None, None);
    assert_eq!(s_inf.status.code(), Some(0));
    assert_eq!(s_inf.stdout, b"1\n");

    // 5. watch -n 1e30 must return usage error, not panic
    let w_big = run_cu("watch", &["-n", "1e30", "true"], None, None);
    assert_eq!(w_big.status.code(), Some(2));

    // 6. tee -p and --output-error must drain stdin into files when stdout hits EPIPE
    let payload = vec![b'X'; 256 * 1024];
    for (tag, extra_args, expect_rc, expect_full, expect_stderr_empty) in [
        ("p", vec!["-p"], 0, true, true),
        (
            "warn_nopipe",
            vec!["--output-error=warn-nopipe"],
            0,
            true,
            true,
        ),
        ("warn", vec!["--output-error=warn"], 1, true, false),
        ("exit", vec!["--output-error=exit"], 1, false, false),
        ("default", vec![], 1, true, false),
    ] {
        let out_file = dir.path().join(format!("tee_{tag}.dat"));
        let mut child = Command::new(COREUTILS_BIN)
            .arg("tee")
            .args(&extra_args)
            .arg(&out_file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tee");
        // Immediately close stdout reader to force EPIPE on tee's stdout writes.
        drop(child.stdout.take());
        let mut sin = child.stdin.take().unwrap();
        let data = payload.clone();
        let writer = std::thread::spawn(move || {
            let _ = sin.write_all(&data);
        });
        let output = child.wait_with_output().expect("wait tee");
        let _ = writer.join();
        assert_eq!(
            output.status.code(),
            Some(expect_rc),
            "tee {tag} unexpected exit status: {:?}, stderr={:?}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        if expect_stderr_empty {
            assert!(
                output.stderr.is_empty(),
                "tee {tag} expected empty stderr, got {:?}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let got = fs::read(&out_file).unwrap_or_default();
        if expect_full {
            assert_eq!(got.len(), payload.len(), "tee {tag} truncated output file");
        }
    }

    // 7. xargs -s MAX-CHARS enforcement + streaming whitespace tokenization
    let x_over = run_cu(
        "xargs",
        &["-s", "10", "echo"],
        Some(b"aaaaaaaaaaaaaaaaaaaa\n"),
        None,
    );
    assert_eq!(x_over.status.code(), Some(1));

    let x_over_i = run_cu(
        "xargs",
        &["-s", "12", "-I", "{}", "echo", "prefix-{}"],
        Some(b"aaaaaaaaaaaaaaaaaaaa\n"),
        None,
    );
    assert_eq!(x_over_i.status.code(), Some(1));

    let x_over_0 = run_cu(
        "xargs",
        &["-0", "-s", "10", "echo"],
        Some(b"aaaaaaaaaaaaaaaaaaaa\0"),
        None,
    );
    assert_eq!(x_over_0.status.code(), Some(1));

    // Streaming whitespace: first token must be executed and output BEFORE stdin EOF!
    let mut x_stream = Command::new(COREUTILS_BIN)
        .args(["xargs", "-n", "1", COREUTILS_BIN, "echo"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn streaming xargs");
    let mut x_in = x_stream.stdin.take().unwrap();
    let mut x_out = x_stream.stdout.take().unwrap();
    x_in.write_all(b"streamed_token\n").unwrap();
    x_in.flush().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let n = x_out.read(&mut buf).unwrap_or(0);
        let _ = tx.send(buf[..n].to_vec());
    });
    let first_chunk = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("xargs whitespace mode must stream before stdin EOF");
    assert_eq!(first_chunk, b"streamed_token\n");
    drop(x_in);
    let _ = reader.join();
    assert_eq!(x_stream.wait().unwrap().code(), Some(0));

    // 8. expr substr huge pos wrap + has_capture_group with POSIX classes & leading ']'
    let sub_wrap = run_cu(
        "expr",
        &["substr", "abcdef", "18446744073709551617", "3"],
        None,
        None,
    );
    assert_eq!(sub_wrap.status.code(), Some(1));
    assert_eq!(sub_wrap.stdout, b"\n");

    let br_alpha = run_cu("expr", &["a", ":", "[[:alpha:](]"], None, None);
    assert_eq!(br_alpha.status.code(), Some(0));
    assert_eq!(br_alpha.stdout, b"1\n");

    let br_paren = run_cu("expr", &["+", "(", ":", "[[:alpha:](]"], None, None);
    assert_eq!(br_paren.status.code(), Some(0));
    assert_eq!(br_paren.stdout, b"1\n");

    let br_lead = run_cu("expr", &["+", "(", ":", "[]a(]"], None, None);
    assert_eq!(br_lead.status.code(), Some(0));
    assert_eq!(br_lead.stdout, b"1\n");

    let br_neg_lead = run_cu("expr", &["z", ":", "[^]a(]"], None, None);
    assert_eq!(br_neg_lead.status.code(), Some(0));
    assert_eq!(br_neg_lead.stdout, b"1\n");

    let br_cap = run_cu("expr", &["a(", ":", r"[[:alpha:]]\((\)"], None, None);
    assert_eq!(br_cap.status.code(), Some(0));
    assert_eq!(br_cap.stdout, b"(\n");
}

#[test]
fn review_findings_medium_and_low_regression() {
    let dir = TempDir::new("medlow");

    // 9. env -S options, env -C -, and exit 125 on usage/chdir errors
    let env_s_unset = run_cu_env(
        "env",
        &["-S", "--unset=DROPME", COREUTILS_BIN, "printenv", "DROPME"],
        None,
        None,
        &[("DROPME", "1")],
    );
    assert_eq!(env_s_unset.status.code(), Some(1));

    let env_s_chdir = run_cu(
        "env",
        &[
            "-S",
            &format!("--chdir={}", dir.path().display()),
            COREUTILS_BIN,
            "pwd",
        ],
        None,
        None,
    );
    assert_eq!(env_s_chdir.status.code(), Some(0));
    assert_eq!(
        Path::new(String::from_utf8_lossy(&env_s_chdir.stdout).trim())
            .canonicalize()
            .unwrap(),
        dir.path().canonicalize().unwrap()
    );

    let env_s_comb = run_cu("env", &["-S", "-i0 FOO=1"], None, None);
    assert_eq!(env_s_comb.status.code(), Some(0));
    assert_eq!(env_s_comb.stdout, b"FOO=1\0");

    let dash_dir = dir.path().join("-");
    fs::create_dir(&dash_dir).unwrap();
    let env_c_dash = run_cu(
        "env",
        &["-C", "-", COREUTILS_BIN, "pwd"],
        None,
        Some(dir.path()),
    );
    assert_eq!(env_c_dash.status.code(), Some(0));
    assert_eq!(
        Path::new(String::from_utf8_lossy(&env_c_dash.stdout).trim())
            .canonicalize()
            .unwrap(),
        dash_dir.canonicalize().unwrap()
    );

    assert_eq!(
        run_cu(
            "env",
            &["-C", "/no/such/dir_ferrite_t10", COREUTILS_BIN, "pwd"],
            None,
            None
        )
        .status
        .code(),
        Some(125)
    );
    assert_eq!(
        run_cu("env", &["--unknown-flag"], None, None).status.code(),
        Some(125)
    );
    assert_eq!(
        run_cu("env", &["-0", COREUTILS_BIN, "true"], None, None)
            .status
            .code(),
        Some(125)
    );
    assert_eq!(
        run_cu("env", &["-C", dir.path().to_str().unwrap()], None, None)
            .status
            .code(),
        Some(125)
    );

    // 10. timeout -k 0 disabled + no double-signaling
    let to_k0 = run_cu(
        "timeout",
        &[
            "-k",
            "0",
            "0.1",
            "/bin/sh",
            "-c",
            "trap 'echo caught_term; sleep 0.15; exit 0' TERM; sleep 5 & wait",
        ],
        None,
        None,
    );
    assert_eq!(to_k0.status.code(), Some(124));
    assert_eq!(to_k0.stdout, b"caught_term\n");

    let to_once = run_cu(
        "timeout",
        &[
            "-s",
            "USR1",
            "0.1",
            "/bin/sh",
            "-c",
            "n=0; trap 'n=$((n+1)); echo hit_$n' USR1; sleep 0.35 & wait; echo total_$n",
        ],
        None,
        None,
    );
    let to_once_out = String::from_utf8_lossy(&to_once.stdout);
    assert!(
        to_once_out.contains("hit_1") && !to_once_out.contains("hit_2"),
        "expected single signal delivery, got: {to_once_out:?}"
    );

    // 11. nohup returns 125 on missing operand
    assert_eq!(run_cu("nohup", &[], None, None).status.code(), Some(125));
    assert_eq!(
        run_cu("nohup", &["--"], None, None).status.code(),
        Some(125)
    );

    // 12. strings -s -5 does not rewrite -5 as -n 5
    let sfile = dir.write("s.bin", b"hello\0world\0");
    let st_sep = run_cu(
        "strings",
        &["-s", "-5", sfile.to_str().unwrap()],
        None,
        None,
    );
    assert_eq!(st_sep.status.code(), Some(0));
    assert_eq!(st_sep.stdout, b"hello-5world-5");

    // 13. od -j / hexdump -s past EOF returns error; /proc zero-len not fast-skipped
    let small = dir.write("small.bin", b"abcde");
    assert_eq!(
        run_cu("od", &["-j", "100", small.to_str().unwrap()], None, None)
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run_cu(
            "hexdump",
            &["-s", "100", small.to_str().unwrap()],
            None,
            None
        )
        .status
        .code(),
        Some(1)
    );
    if Path::new("/proc/version").exists() {
        let od_proc = run_cu(
            "od",
            &["-j", "2", "-N", "4", "-t", "c", "/proc/version"],
            None,
            None,
        );
        assert_eq!(od_proc.status.code(), Some(0));
        assert!(!od_proc.stdout.is_empty());
        let hd_proc = run_cu(
            "hexdump",
            &["-s", "2", "-n", "4", "-C", "/proc/version"],
            None,
            None,
        );
        assert_eq!(hd_proc.status.code(), Some(0));
        assert!(!hd_proc.stdout.is_empty());
    }

    // 14. xargs -E disabled in -0/-d, and -L honored per record in -0/-d
    let x0_e = run_cu(
        "xargs",
        &["-0", "-E", "STOP", "echo"],
        Some(b"a\0STOP\0b\0"),
        None,
    );
    assert_eq!(x0_e.status.code(), Some(0));
    assert_eq!(x0_e.stdout, b"a STOP b\n");

    let xd_e = run_cu(
        "xargs",
        &["-d", ",", "-E", "STOP", "echo"],
        Some(b"a,STOP,b"),
        None,
    );
    assert_eq!(xd_e.status.code(), Some(0));
    assert_eq!(xd_e.stdout, b"a STOP b\n");

    let x0_l = run_cu(
        "xargs",
        &["-0", "-L", "2", "echo"],
        Some(b"a\0b\0c\0"),
        None,
    );
    assert_eq!(x0_l.status.code(), Some(0));
    assert_eq!(x0_l.stdout, b"a b\nc\n");

    let xd_l = run_cu(
        "xargs",
        &["-d", ",", "-L", "2", "echo"],
        Some(b"a,b,c"),
        None,
    );
    assert_eq!(xd_l.status.code(), Some(0));
    assert_eq!(xd_l.stdout, b"a b\nc\n");

    // 15. date uppercase plural unit + validate flags/formats before SystemTime::set
    let d_up = run_cu(
        "date",
        &["-u", "-d", "2024-01-10 + 2 DAYS", "+%Y-%m-%d"],
        None,
        None,
    );
    assert_eq!(d_up.status.code(), Some(0));
    assert_eq!(d_up.stdout, b"2024-01-12\n");

    let d_bad_op = run_cu("date", &["-s", "2024-01-01", "not_a_format"], None, None);
    assert_eq!(d_bad_op.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&d_bad_op.stderr).contains("cannot set date"));

    let d_bad_rfc = run_cu(
        "date",
        &["-s", "2024-01-01", "--rfc-3339=bogus"],
        None,
        None,
    );
    assert_eq!(d_bad_rfc.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&d_bad_rfc.stderr).contains("cannot set date"));

    // 16. test '(' '!' ')' -a 1 = 1 and test -t overflow
    assert_eq!(
        run_cu("test", &["(", "!", ")", "-a", "1", "=", "1"], None, None)
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_cu("test", &["(", "(", ")", "-a", "1", "=", "1"], None, None)
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_cu("test", &["(", ")", "-a", "1", "=", "1"], None, None)
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run_cu("test", &["-t", "99999999999999999999"], None, None)
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run_cu("test", &["-t", "-99999999999999999999"], None, None)
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run_cu("test", &["-t", "notanint"], None, None)
            .status
            .code(),
        Some(2)
    );

    // 17. expr short-circuit | and & and stray ')'
    let e_or = run_cu("expr", &["1", "|", "(", "1", "/", "0", ")"], None, None);
    assert_eq!(e_or.status.code(), Some(0));
    assert_eq!(e_or.stdout, b"1\n");

    let e_and = run_cu("expr", &["0", "&", "(", "1", "/", "0", ")"], None, None);
    assert_eq!(e_and.status.code(), Some(1));
    assert_eq!(e_and.stdout, b"0\n");

    assert_eq!(
        run_cu("expr", &["1", "|", "(", "1", "+", ")"], None, None)
            .status
            .code(),
        Some(2)
    );
    assert_eq!(run_cu("expr", &[")"], None, None).status.code(), Some(2));
    assert_eq!(
        run_cu("expr", &["(", ")"], None, None).status.code(),
        Some(2)
    );
    let e_esc = run_cu("expr", &["+", ")"], None, None);
    assert_eq!(e_esc.status.code(), Some(0));
    assert_eq!(e_esc.stdout, b")\n");

    // 18. time -q and watch -c
    let t_loud = run_cu("time", &[COREUTILS_BIN, "false"], None, None);
    assert_eq!(t_loud.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&t_loud.stderr).contains("Command exited with non-zero status 1"),
        "time without -q should report non-zero exit status: {:?}",
        String::from_utf8_lossy(&t_loud.stderr)
    );
    let t_quiet = run_cu("time", &["-q", COREUTILS_BIN, "false"], None, None);
    assert_eq!(t_quiet.status.code(), Some(1));
    assert!(
        !String::from_utf8_lossy(&t_quiet.stderr).contains("Command exited with non-zero status"),
        "time -q should suppress non-zero exit status line: {:?}",
        String::from_utf8_lossy(&t_quiet.stderr)
    );

    let w_nocolor = run_cu(
        "watch",
        &[
            "-n",
            "0.05",
            "-t",
            "-e",
            "-x",
            "/bin/sh",
            "-c",
            "printf '\\033[31mred\\033[0m\\n'; exit 1",
        ],
        None,
        None,
    );
    assert_eq!(w_nocolor.status.code(), Some(1));
    let w_nc_s = String::from_utf8_lossy(&w_nocolor.stdout);
    assert!(
        w_nc_s.contains("red") && !w_nc_s.contains("\x1b[31m"),
        "expected stripped ANSI: {w_nc_s:?}"
    );

    let w_color = run_cu(
        "watch",
        &[
            "-n",
            "0.05",
            "-t",
            "-c",
            "-e",
            "-x",
            "/bin/sh",
            "-c",
            "printf '\\033[31mred\\033[0m\\n'; exit 1",
        ],
        None,
        None,
    );
    assert_eq!(w_color.status.code(), Some(1));
    let w_c_s = String::from_utf8_lossy(&w_color.stdout);
    assert!(
        w_c_s.contains("\x1b[31mred\x1b[0m"),
        "expected preserved ANSI with -c: {w_c_s:?}"
    );

    // 19. stty intr 8 (literal '8') and stty rows X cols Y size
    if python3_available() {
        let py = r#"
import os, pty, subprocess, sys
cu = sys.argv[1]
m, s = pty.openpty()
def run(*args):
    return subprocess.run([cu, "stty", *args], stdin=s, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

sz = run("rows", "33", "cols", "88", "size")
assert sz.returncode == 0, sz.stderr
assert sz.stdout.strip() == "33 88", repr(sz.stdout)

r_intr = run("intr", "8")
assert r_intr.returncode == 0, r_intr.stderr
a = run("-a")
assert "intr = 8" in a.stdout, repr(a.stdout)
os.close(s)
os.close(m)
"#;
        let out = Command::new("python3")
            .arg("-c")
            .arg(py)
            .arg(COREUTILS_BIN)
            .output()
            .expect("run stty regression PTY script");
        assert!(
            out.status.success(),
            "stty regression PTY test failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 20. printf parse_float trailing bytes & absurd width error
    let pf_trail = run_cu("printf", &["%f", "3.14   "], None, None);
    assert_eq!(pf_trail.status.code(), Some(1));
    assert_eq!(pf_trail.stdout, b"3.140000");

    let pf_absurd = run_cu("printf", &["%999999999999s", "x"], None, None);
    assert_eq!(pf_absurd.status.code(), Some(1));

    let pf_absurd_star = run_cu("printf", &["%*s", "999999999999", "x"], None, None);
    assert_eq!(pf_absurd_star.status.code(), Some(1));

    // 21. *sum -c escape '\' and '\n' in check-mode output filenames
    let bslash_name = "back\\slash.txt";
    dir.write(bslash_name, b"hello\n");
    let sum_out = run_cu("sha256sum", &[bslash_name], None, Some(dir.path()));
    assert_eq!(sum_out.status.code(), Some(0));
    let chk = run_cu(
        "sha256sum",
        &["-c"],
        Some(&sum_out.stdout),
        Some(dir.path()),
    );
    assert_eq!(chk.status.code(), Some(0));
    assert_eq!(chk.stdout, b"\\back\\\\slash.txt: OK\n");

    let nl_name = "line\nbreak.txt";
    dir.write(nl_name, b"world\n");
    let gen_nl = run_cu("sha256sum", &[nl_name], None, Some(dir.path()));
    assert_eq!(gen_nl.status.code(), Some(0));
    let chk_nl = run_cu("sha256sum", &["-c"], Some(&gen_nl.stdout), Some(dir.path()));
    assert_eq!(chk_nl.status.code(), Some(0));
    assert_eq!(chk_nl.stdout, b"\\line\\nbreak.txt: OK\n");

    // 22. seq -f '%010f' space-pads inf/NaN
    let s_pad = run_cu("seq", &["-f", "%010f", "inf", "1", "inf"], None, None);
    assert_eq!(s_pad.status.code(), Some(0));
    assert_eq!(s_pad.stdout, b"       inf\n");

    let s_pad_u = run_cu("seq", &["-f", "%010F", "inf", "1", "inf"], None, None);
    assert_eq!(s_pad_u.status.code(), Some(0));
    assert_eq!(s_pad_u.stdout, b"       INF\n");
}

#[test]
fn watch_handles_esc_before_multibyte_utf8() {
    let dir = TempDir::new("watch_utf8_esc");

    // Without -c (exercises strip_ansi on "\x1bé").
    let w_plain = run_cu(
        "watch",
        &["-n", "0.05", "-t", "-e", r"printf '\033\303\251\n'; exit 1"],
        None,
        None,
    );
    assert_eq!(
        w_plain.status.code(),
        Some(1),
        "watch without -c panicked or returned wrong status: stderr={}",
        String::from_utf8_lossy(&w_plain.stderr)
    );
    let plain_out = String::from_utf8_lossy(&w_plain.stdout);
    assert!(
        plain_out.contains('é'),
        "expected 'é' in watch stdout, got: {plain_out:?}"
    );

    // With -c -d (exercises render_diff(..., true) and split_ansi_cells on "\x1bé").
    let tick_file = dir.path().join("utf8_tick.txt");
    let script = format!(
        r"if [ -f '{p}' ]; then printf '\033\303\251b\n'; else echo 1 > '{p}'; printf '\033\303\251a\n'; fi",
        p = tick_file.display()
    );
    let w_color = run_cu(
        "watch",
        &["-n", "0.05", "-t", "-c", "-d", "-g", &script],
        None,
        None,
    );
    assert_eq!(
        w_color.status.code(),
        Some(0),
        "watch with -c -d panicked or failed: stderr={}",
        String::from_utf8_lossy(&w_color.stderr)
    );
    let color_out = String::from_utf8_lossy(&w_color.stdout);
    assert!(
        color_out.contains('é') && color_out.contains("\x1b[7mb\x1b[27m"),
        "expected 'é' and highlighted 'b' in watch -c -d output, got: {color_out:?}"
    );
}
