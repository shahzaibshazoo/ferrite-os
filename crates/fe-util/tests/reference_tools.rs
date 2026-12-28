//! Checks helpers against the tools of this machine: Python for the calendar,
//! checksums and encodings, GNU `diff` and `patch`, `bash` for path patterns,
//! `sh` for quoting and `numfmt` for sizes.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use fe_util::datetime::{self, Date, DateTime};
use fe_util::glob::{Glob, GlobOptions};
use fe_util::text::{crc, diff, encode, shell, size};

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Runs a program with `input` and returns what it prints.
fn run(program: &str, args: &[&str], input: &[u8], directory: Option<&Path>) -> String {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    let mut child = command
        .spawn()
        .unwrap_or_else(|e| panic!("{program} is needed for this test: {e}"));
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    // A program that does not read its input must not block us.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    // diff reports differences with status 1.
    assert!(
        out.status
            .code()
            .is_some_and(|c| c == 0 || (program == "diff" && c == 1)),
        "{program} failed: {}",
        out.status
    );
    String::from_utf8(out.stdout).unwrap()
}

/// An empty directory below the target directory.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("util-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn calendar_matches_python() {
    const ORACLE: &str = r#"
import sys, datetime as dt, calendar, email.utils
E = dt.datetime(1970, 1, 1)
for line in sys.stdin.read().split():
    secs, months = map(int, line.split(","))
    t = E + dt.timedelta(seconds=secs)
    text = t.strftime("%Y-%m-%d %H:%M:%S|%a %A %b %B|%j %U %W %V %G %g %u %w|%y %C %I %l %k %e %p")
    y, m = divmod(t.year * 12 + t.month - 1 + months, 12)
    if 1 <= y <= 9999:
        moved = "%04d-%02d-%02d" % (y, m + 1, min(t.day, calendar.monthrange(y, m + 1)[1]))
    else:
        moved = "-"
    http = email.utils.format_datetime(t.replace(tzinfo=dt.timezone.utc), usegmt=True)
    print(text + "|" + http + "|" + moved)
"#;
    let mut r = Random(0x9E37_79B9_7F4A_7C15);
    let first = DateTime::new(1000, 1, 1, 0, 0, 0).unwrap().to_unix_secs();
    let last = DateTime::new(9999, 12, 31, 23, 59, 59)
        .unwrap()
        .to_unix_secs();
    let mut cases: Vec<(i64, i64)> = Vec::new();
    // Random instants, plus every day around the turns of many years.
    for _ in 0..20_000 {
        let t = first + r.below((last - first) as u64 + 1) as i64;
        cases.push((t, r.below(601) as i64 - 300));
    }
    for year in 1896..2412 {
        for day in -5..5 {
            let date = Date::new(year, 1, 1).unwrap().add_days(day).unwrap();
            cases.push((date.to_days() * 86_400 + 45_296, 2));
        }
    }
    let mut input = String::new();
    for (t, months) in &cases {
        writeln!(input, "{t},{months}").unwrap();
    }
    let expected = run("python3", &["-I", "-c", ORACLE], input.as_bytes(), None);
    let mut lines = expected.lines();
    for (t, months) in &cases {
        let time = DateTime::from_unix_secs(*t).unwrap();
        let got = format!(
            "{}|{}|{}",
            time.format(
                "%Y-%m-%d %H:%M:%S|%a %A %b %B|%j %U %W %V %G %g %u %w|%y %C %I %l %k %e %p"
            ),
            datetime::http_date(*t).unwrap(),
            time.date
                .add_months(*months)
                .filter(|d| d.year() >= 1)
                .map_or_else(|| "-".to_string(), |d| d.to_string()),
        );
        assert_eq!(Some(got.as_str()), lines.next(), "{t} {months}");
        // And back again.
        let http = datetime::http_date(*t).unwrap();
        assert_eq!(datetime::parse_http_date(&http), Some(*t), "{http}");
        let plain = time.to_string();
        assert_eq!(datetime::parse(&plain).unwrap().datetime, time, "{plain}");
    }
}

#[test]
fn checksums_and_encodings_match_python() {
    const ORACLE: &str = r#"
import sys, zlib, base64, urllib.parse
for line in sys.stdin.read().split("\n")[:-1]:
    d = bytes.fromhex(line)
    print(zlib.crc32(d), base64.b64encode(d).decode(), base64.urlsafe_b64encode(d).decode().rstrip("="),
          urllib.parse.quote_from_bytes(d, safe=""), urllib.parse.quote_plus(d, safe="*"), sep="|")
"#;
    let mut r = Random(77);
    let cases: Vec<Vec<u8>> = (0..600)
        .map(|i| (0..i % 90).map(|_| r.below(256) as u8).collect())
        .collect();
    let input: String = cases.iter().map(|c| encode::hex_encode(c) + "\n").collect();
    let expected = run("python3", &["-I", "-c", ORACLE], input.as_bytes(), None);
    let mut lines = expected.lines();
    for case in &cases {
        let got = format!(
            "{}|{}|{}|{}|{}",
            crc::crc32(case),
            encode::base64_encode(case),
            encode::base64url_encode(case),
            encode::percent_encode(case),
            encode::form_encode(case),
        );
        assert_eq!(Some(got.as_str()), lines.next(), "{case:?}");
    }
}

/// Lines added and removed in a unified diff.
fn edit_count(diff: &str) -> usize {
    diff.lines()
        .filter(|l| {
            (l.starts_with('+') && !l.starts_with("+++ "))
                || (l.starts_with('-') && !l.starts_with("--- "))
        })
        .count()
}

#[test]
fn unified_diffs_are_minimal_and_apply_with_patch() {
    let dir = scratch("diff");
    let mut r = Random(31337);
    let words = ["alpha", "beta", "gamma", "delta", "", "  x = 1", "}", "{"];
    for round in 0..150 {
        let mut old: Vec<String> = (0..r.below(60))
            .map(|_| words[r.below(words.len() as u64) as usize].to_string())
            .collect();
        let mut new = old.clone();
        for _ in 0..1 + r.below(6) {
            let at = r.below(new.len() as u64 + 1) as usize;
            match r.below(3) {
                0 => new.insert(at, format!("new {}", r.below(4))),
                1 if at < new.len() => {
                    new.remove(at);
                }
                _ if at < new.len() => new[at] = words[r.below(3) as usize].to_string(),
                _ => new.push("tail".to_string()),
            }
        }
        if r.below(10) == 0 {
            old.clear();
        }
        if r.below(10) == 0 {
            new.clear();
        }
        let join = |lines: &[String], newline: bool| {
            let mut text = lines.join("\n");
            if newline && !lines.is_empty() {
                text.push('\n');
            }
            text
        };
        let old = join(&old, r.below(4) != 0);
        let new = join(&new, r.below(4) != 0);
        let context = r.below(4) as usize;
        let ours = diff::unified(&old, &new, "old", "new", context);
        fs::write(dir.join("old"), &old).unwrap();
        fs::write(dir.join("new"), &new).unwrap();
        let theirs = run(
            "diff",
            &["-d", &format!("-U{context}"), "old", "new"],
            b"",
            Some(&dir),
        );
        assert_eq!(ours.is_empty(), old == new, "round {round}");
        if ours.is_empty() {
            continue;
        }
        assert_eq!(
            edit_count(&ours),
            edit_count(&theirs),
            "round {round}\n{ours}\n{theirs}"
        );
        run(
            "patch",
            &["--quiet", "--fuzz=0", "-o", "patched", "old"],
            ours.as_bytes(),
            Some(&dir),
        );
        let patched = fs::read_to_string(dir.join("patched")).unwrap();
        assert_eq!(patched, new, "round {round}\n{ours}");
        fs::remove_file(dir.join("patched")).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn path_patterns_match_bash() {
    let dir = scratch("glob");
    let files = [
        "a.rs",
        "b.c",
        ".hidden",
        "ab",
        "x1",
        "x2",
        "xa",
        "[odd]",
        "src/main.rs",
        "src/lib.rs",
        "src/.secret.rs",
        "src/sub/deep.rs",
        "src/sub/more/deeper.c",
        ".git/config",
        "doc/readme",
    ];
    for file in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    let patterns = [
        "*",
        "*.rs",
        "?.?",
        "??",
        "x[0-9]",
        "x[!0-9]",
        "x[[:alpha:]]",
        ".*",
        "*/*.rs",
        "src/*",
        "src/.*.rs",
        "**",
        "**/*.rs",
        "src/**",
        "src/**/*.c",
        "**/deep*",
        "{a,b}.*",
        "src/{main,lib}.rs",
        "x{1..2}",
        "\\[odd\\]",
        "[[]odd]",
        "*/config",
        "**/config",
        ".git/*",
        "d?c/readme",
    ];
    for pattern in patterns {
        // Only files are listed. Bash also gives `.` and `..` for `.*`.
        let script = format!(
            "shopt -s globstar nullglob; for f in {pattern}; do if [ -f \"$f\" ]; then printf '%s\\n' \"$f\"; fi; done"
        );
        let out = run("bash", &["--norc", "-c", &script], b"", Some(&dir));
        let mut expected: Vec<&str> = out.lines().collect();
        expected.sort_unstable();
        expected.dedup();
        let glob = Glob::new(pattern).unwrap();
        let mut got: Vec<&str> = files.iter().copied().filter(|f| glob.matches(f)).collect();
        got.sort_unstable();
        assert_eq!(got, expected, "{pattern}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn name_patterns_match_python_fnmatch() {
    const ORACLE: &str = r#"
import sys, fnmatch
for line in sys.stdin.read().split("\n")[:-1]:
    p, t = line.split("\t")
    print(int(fnmatch.fnmatchcase(t, p)))
"#;
    let mut r = Random(4242);
    let atoms = [
        "a", "b", "/", ".", "*", "?", "[ab]", "[!a]", "[a-c]", "]", "-",
    ];
    let letters = ["a", "b", "c", "/", ".", "]", "-"];
    let cases: Vec<(String, String)> = (0..20_000)
        .map(|_| {
            let pattern = (0..r.below(8))
                .map(|_| atoms[r.below(atoms.len() as u64) as usize])
                .collect();
            let text = (0..r.below(8))
                .map(|_| letters[r.below(letters.len() as u64) as usize])
                .collect();
            (pattern, text)
        })
        .collect();
    let input: String = cases.iter().map(|(p, t)| format!("{p}\t{t}\n")).collect();
    let expected = run("python3", &["-I", "-c", ORACLE], input.as_bytes(), None);
    let options = GlobOptions {
        path: false,
        case_insensitive: false,
        match_hidden: true,
    };
    let mut lines = expected.lines();
    for (pattern, text) in &cases {
        let got = Glob::with_options(pattern, options).unwrap().matches(text);
        assert_eq!(
            lines.next(),
            Some(if got { "1" } else { "0" }),
            "{pattern} {text}"
        );
    }
}

#[test]
fn quoted_words_survive_a_real_shell() {
    let mut r = Random(99);
    let pieces = [
        "a", " ", "'", "\"", "\\", "$", "`", "!", "*", "~", "#", "&", ";", "|", "<", ">", "(", ")",
        "{", "}", "=", "\n", "\t", "é", "-", "%", "^", "?", "[",
    ];
    let words: Vec<String> = (0..400)
        .map(|_| {
            (0..r.below(10))
                .map(|_| pieces[r.below(pieces.len() as u64) as usize])
                .collect()
        })
        .collect();
    let script = format!("printf '%s\\0' {}", shell::join(&words));
    let out = run("sh", &["-s"], script.as_bytes(), None);
    let mut got: Vec<&str> = out.split('\0').collect();
    assert_eq!(got.pop(), Some(""));
    assert_eq!(got, words);
    // Our own splitting agrees with the shell.
    assert_eq!(shell::split(&shell::join(&words)).unwrap(), words);
}

#[test]
fn short_sizes_round_like_gnu() {
    let mut r = Random(5);
    let mut sizes: Vec<u64> = (0..2000).map(|_| r.next() >> r.below(64)).collect();
    for shift in [10, 20, 30, 40] {
        for delta in [-1025i64, -1, 0, 1, 52, 103] {
            sizes.push(((1u64 << shift) as i64 + delta).max(0) as u64);
            sizes.push((10 * (1u64 << shift)).wrapping_add_signed(delta));
            sizes.push((1000 * (1u64 << shift)).wrapping_add_signed(delta));
        }
    }
    let input: String = sizes.iter().map(|s| format!("{s}\n")).collect();
    let expected = run("numfmt", &["--to=iec"], input.as_bytes(), None);
    let mut lines = expected.lines();
    for s in &sizes {
        assert_eq!(
            lines.next(),
            Some(size::human_size_short(*s).as_str()),
            "{s}"
        );
    }
}
