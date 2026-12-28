//! Comprehensive unit tests for all shell builtins.

use alloc::collections::BTreeMap;
use fe_ulib::io::Write;
use fe_ulib::poll::AsFd;
use fe_ulib::prelude::*;
use fe_ulib::sync::Mutex;
use fe_ulib::{env, fs, io, path, rand, signal};

use super::*;
use crate::ast::{Arg, Assign, AssignValue, Command, Function, Simple, Word};
use crate::os;
use crate::parse;
use crate::shell::{Flow, Opt, Shell};
use crate::vars::Value;

/// Serializes tests that redirect fd 0/1 or mutate the process working directory.
static PROCESS_LOCK: Mutex<()> = Mutex::new(());

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|&x| String::from(x)).collect()
}

fn new_shell() -> Shell {
    Shell::new("sh".into())
}

/// Capture bytes written by builtins while running `f`.
fn capture_stdout<R>(f: impl FnOnce(&mut Shell) -> R, shell: &mut Shell) -> (R, Vec<u8>) {
    let _guard = PROCESS_LOCK.lock().unwrap();
    *TEST_STDOUT.lock().unwrap() = Some(Vec::new());
    let result = f(shell);
    let buf = TEST_STDOUT.lock().unwrap().take().unwrap_or_default();
    (result, buf)
}

fn capture_stdout_str<R>(f: impl FnOnce(&mut Shell) -> R, shell: &mut Shell) -> (R, String) {
    let (res, bytes) = capture_stdout(f, shell);
    (res, String::from_utf8_lossy(&bytes).into_owned())
}

/// Feed `input` into fd 0 while running `f`.
fn with_stdin<R>(input: &[u8], shell: &mut Shell, f: impl FnOnce(&mut Shell) -> R) -> R {
    let _guard = PROCESS_LOCK.lock().unwrap();
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(input).unwrap();
    drop(writer);

    let saved_stdin = shell.fds.save(0).unwrap();
    os::dup2(reader.as_raw_fd(), 0).unwrap();
    drop(reader);

    let result = f(shell);

    os::dup2(saved_stdin, 0).unwrap();
    shell.fds.release(saved_stdin);
    result
}

/// Create a unique temporary directory removed on drop.
struct TempDir {
    path: String,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let base = env::temp_dir();
        let dir = format!("{base}/ferrite-sh-test-{tag}-{:016x}", rand::u64());
        fs::create_dir_all(&dir).unwrap();
        Self { path: dir }
    }

    fn join(&self, name: &str) -> String {
        path::join(&self.path, name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Guard restoring the process working directory on drop.
struct CwdGuard {
    saved: String,
}

impl CwdGuard {
    fn new() -> Self {
        Self {
            saved: env::current_dir().unwrap(),
        }
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = env::set_current_dir(&self.saved);
    }
}

#[test]
fn registry_invariants_and_options() {
    // BUILTINS, SPECIAL_BUILTINS, DECLARATION_BUILTINS must be sorted for binary_search.
    assert!(BUILTINS.windows(2).all(|w| w[0] < w[1]));
    assert!(SPECIAL_BUILTINS.windows(2).all(|w| w[0] < w[1]));
    assert!(DECLARATION_BUILTINS.windows(2).all(|w| w[0] < w[1]));

    assert_eq!(names(), BUILTINS);
    for &b in BUILTINS {
        assert!(is_builtin(b), "{b} should be recognized as a builtin");
    }
    for &b in SPECIAL_BUILTINS {
        assert!(is_builtin(b));
        assert!(is_special(b));
    }
    for &b in DECLARATION_BUILTINS {
        assert!(is_builtin(b));
        assert!(is_declaration(b));
    }
    assert!(!is_builtin("not_a_builtin"));
    assert!(!is_special("echo"));
    assert!(!is_declaration("echo"));
    assert!(dispatch(&mut new_shell(), "not_a_builtin", &[]).is_none());
    assert!(dispatch_declaration(&mut new_shell(), "echo", &[]).is_none());

    assert!(options_for("cd").contains(&"-L"));
    assert!(options_for("cd").contains(&"-P"));
    assert!(options_for("echo").contains(&"-n"));
    assert!(options_for("read").contains(&"-r"));
    assert!(options_for("set").contains(&"-o"));
    assert!(options_for("unknown").is_empty());
}

#[test]
fn true_false_and_colon() {
    let mut sh = new_shell();
    assert_eq!(dispatch(&mut sh, "true", &[]).unwrap(), Ok(0));
    assert_eq!(
        dispatch(&mut sh, ":", &s(&["ignored", "args"])).unwrap(),
        Ok(0)
    );
    assert_eq!(dispatch(&mut sh, "false", &[]).unwrap(), Ok(1));
}

#[test]
fn echo_flags_escapes_and_dashdash() {
    let mut sh = new_shell();

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "echo", &s(&["hello", "world"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "hello world\n");

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "echo", &s(&["-n", "no", "nl"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "no nl");

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "echo", &s(&["-e", r"a\tb\nc\x21"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "a\tb\nc!\n");

    // `\c` suppresses everything after it including the trailing newline.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "echo", &s(&["-e", r"hi\cignored", "later"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "hi");

    // `-E` overrides earlier `-e`.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "echo", &s(&["-e", "-E", r"a\nb"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "a\\nb\n");

    // `--` and unknown flags are printed literally and stop option parsing.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "echo", &s(&["--", "-n", "hi"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "-- -n hi\n");

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "echo", &s(&["-nz", "hi"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "-nz hi\n");
}

#[test]
fn printf_specifiers_width_precision_repeat_and_v() {
    let mut sh = new_shell();

    // Basic conversions, width, precision, flags, escapes, percent.
    let (res, out) = capture_stdout_str(
        |sh| {
            dispatch(
                sh,
                "printf",
                &s(&[
                    "%s|%05d|%+d|%#x|%#X|%o|%u|%.3s|%-4s|%%|%c\\n",
                    "hi",
                    "42",
                    "7",
                    "255",
                    "255",
                    "8",
                    "-1",
                    "abcdef",
                    "xy",
                    "Zebra",
                ]),
            )
            .unwrap()
        },
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(
        out,
        "hi|00042|+7|0xff|0XFF|10|18446744073709551615|abc|xy  |%|Z\n"
    );

    // Character constant `'A`, hex `0x10`, octal `010`.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%d,%i,%d", "'A", "0x10", "010"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "65,16,8");

    // `%b` with `\c` stops all output immediately.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%b-after", r"a\nb\cstop"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "a\nb");

    // `%q` quoting.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%q|%q|%q", "", "plain", "a b'c"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "''|plain|'a b'\\''c'");

    // Dynamic width and precision with `*`.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%*.*s", "6", "3", "hello"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "   hel");

    // Format repetition for extra arguments.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["[%s]", "a", "b", "c"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "[a][b][c]");

    // `-v var` writes directly into variable without printing to stdout.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["-v", "OUT", "%s=%02d", "x", "5"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert!(out.is_empty());
    assert_eq!(sh.vars.value("OUT"), Some("x=05"));

    // Invalid number reports error (exit 1) while still formatting 0.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%d", "notanumber"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(1));
    assert_eq!(out, "0");

    // Missing format string returns usage error 2.
    assert_eq!(dispatch(&mut sh, "printf", &[]).unwrap(), Ok(2));
}

#[test]
fn read_ifs_raw_delim_nchars_array_and_reply() {
    let mut sh = new_shell();

    // Default REPLY preserves leading/trailing whitespace.
    let res = with_stdin(b"  hello world  \n", &mut sh, |sh| {
        dispatch(sh, "read", &s(&["-r"])).unwrap()
    });
    assert_eq!(res, Ok(0));
    assert_eq!(sh.vars.value("REPLY"), Some("  hello world  "));

    // Standard IFS whitespace splitting with remainder in last variable.
    let res = with_stdin(b"  one   two   three   four  \n", &mut sh, |sh| {
        dispatch(sh, "read", &s(&["-r", "a", "b", "c"])).unwrap()
    });
    assert_eq!(res, Ok(0));
    assert_eq!(sh.vars.value("a"), Some("one"));
    assert_eq!(sh.vars.value("b"), Some("two"));
    assert_eq!(sh.vars.value("c"), Some("three   four"));

    // Non-whitespace IFS (`:`), including empty middle field.
    sh.set_var("IFS", ":".into()).unwrap();
    let res = with_stdin(b"alpha::gamma\n", &mut sh, |sh| {
        dispatch(sh, "read", &s(&["-r", "x", "y", "z"])).unwrap()
    });
    assert_eq!(res, Ok(0));
    assert_eq!(sh.vars.value("x"), Some("alpha"));
    assert_eq!(sh.vars.value("y"), Some(""));
    assert_eq!(sh.vars.value("z"), Some("gamma"));

    // Backslash escaping without `-r`, plus line continuation.
    sh.set_var("IFS", " \t\n".into()).unwrap();
    let res = with_stdin(b"hello\\ world next\\\nline\n", &mut sh, |sh| {
        dispatch(sh, "read", &s(&["first", "second"])).unwrap()
    });
    assert_eq!(res, Ok(0));
    assert_eq!(sh.vars.value("first"), Some("hello world"));
    assert_eq!(sh.vars.value("second"), Some("nextline"));

    // `-d` custom delimiter and `-a` array assignment.
    let res = with_stdin(b"red green blue;ignored", &mut sh, |sh| {
        dispatch(sh, "read", &s(&["-r", "-d", ";", "-a", "colors"])).unwrap()
    });
    assert_eq!(res, Ok(0));
    assert_eq!(sh.vars.element("colors", 0), Some("red"));
    assert_eq!(sh.vars.element("colors", 1), Some("green"));
    assert_eq!(sh.vars.element("colors", 2), Some("blue"));

    // `-n` limits byte count without consuming past limit, and `-u` reads from custom fd.
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(b"abcdef\n").unwrap();
    drop(writer);
    let fd_str = reader.as_raw_fd().to_string();
    let res = dispatch(
        &mut sh,
        "read",
        &s(&["-r", "-n", "3", "-u", &fd_str, "part1"]),
    )
    .unwrap();
    assert_eq!(res, Ok(0));
    assert_eq!(sh.vars.value("part1"), Some("abc"));
    let res = dispatch(&mut sh, "read", &s(&["-r", "-u", &fd_str, "part2"])).unwrap();
    assert_eq!(res, Ok(0));
    assert_eq!(sh.vars.value("part2"), Some("def"));
    drop(reader);

    // EOF returns exit code 1 while still assigning read text.
    let res = with_stdin(b"partial", &mut sh, |sh| {
        dispatch(sh, "read", &s(&["-r", "p"])).unwrap()
    });
    assert_eq!(res, Ok(1));
    assert_eq!(sh.vars.value("p"), Some("partial"));
}

#[test]
fn cd_and_pwd_logical_physical_dash_and_cdpath() {
    let _guard = PROCESS_LOCK.lock().unwrap();
    let _cwd = CwdGuard::new();
    let tmp = TempDir::new("cd");
    let real_dir = tmp.join("real");
    let sub_dir = path::join(&real_dir, "sub");
    let link_dir = tmp.join("link");
    let cdpath_root = tmp.join("cdbase");
    let cdpath_target = path::join(&cdpath_root, "proj");

    fs::create_dir_all(&sub_dir).unwrap();
    fs::create_dir_all(&cdpath_target).unwrap();
    fs::symlink(&real_dir, &link_dir).unwrap();

    let mut sh = new_shell();
    sh.set_var("HOME", tmp.path.clone()).unwrap();

    // `cd` with no arguments goes to HOME.
    assert_eq!(dispatch(&mut sh, "cd", &[]).unwrap(), Ok(0));
    let home_real = fs::canonicalize(&tmp.path).unwrap();
    assert_eq!(env::current_dir().unwrap(), home_real);

    // Logical `cd` through symlink keeps symlink in PWD.
    assert_eq!(dispatch(&mut sh, "cd", &s(&["link"])).unwrap(), Ok(0));
    let expected_logical = path::join(&home_real, "link");
    assert_eq!(sh.vars.value("PWD"), Some(expected_logical.as_str()));
    assert_eq!(sh.vars.value("OLDPWD"), Some(home_real.as_str()));

    // `pwd -L` prints logical path, `pwd -P` prints physical path.
    *TEST_STDOUT.lock().unwrap() = Some(Vec::new());
    assert_eq!(dispatch(&mut sh, "pwd", &s(&["-L"])).unwrap(), Ok(0));
    assert_eq!(dispatch(&mut sh, "pwd", &s(&["-P"])).unwrap(), Ok(0));
    let out = TEST_STDOUT.lock().unwrap().take().unwrap_or_default();
    let lines: Vec<&str> = core::str::from_utf8(&out).unwrap().lines().collect();
    let real_canonical = fs::canonicalize(&real_dir).unwrap();
    assert_eq!(
        lines,
        vec![expected_logical.as_str(), real_canonical.as_str()]
    );

    // `cd -` switches back to OLDPWD and prints the directory.
    *TEST_STDOUT.lock().unwrap() = Some(Vec::new());
    assert_eq!(dispatch(&mut sh, "cd", &s(&["-"])).unwrap(), Ok(0));
    let out = TEST_STDOUT.lock().unwrap().take().unwrap_or_default();
    assert_eq!(
        core::str::from_utf8(&out).unwrap().trim(),
        home_real.as_str()
    );
    assert_eq!(sh.vars.value("PWD"), Some(home_real.as_str()));

    // `cd -P` resolves symlink physically.
    assert_eq!(dispatch(&mut sh, "cd", &s(&["-P", "link"])).unwrap(), Ok(0));
    assert_eq!(sh.vars.value("PWD"), Some(real_canonical.as_str()));

    // `CDPATH` finds relative directory under `cdbase` and prints the resolved path.
    sh.set_var("CDPATH", cdpath_root.clone()).unwrap();
    *TEST_STDOUT.lock().unwrap() = Some(Vec::new());
    assert_eq!(dispatch(&mut sh, "cd", &s(&["proj"])).unwrap(), Ok(0));
    let out = TEST_STDOUT.lock().unwrap().take().unwrap_or_default();
    assert!(core::str::from_utf8(&out).unwrap().contains("proj"));
    assert_eq!(
        env::current_dir().unwrap(),
        fs::canonicalize(&cdpath_target).unwrap()
    );

    // Nonexistent directory returns exit code 1.
    assert_eq!(
        dispatch(&mut sh, "cd", &s(&["/nonexistent-ferrite-dir-xyz"])).unwrap(),
        Ok(1)
    );
}

#[test]
fn test_and_bracket_expressions() {
    let tmp = TempDir::new("testcmd");
    let empty_file = tmp.join("empty.txt");
    let non_empty = tmp.join("data.txt");
    let link_path = tmp.join("sym.txt");
    let hard_path = tmp.join("hard.txt");
    let sub_dir = tmp.join("dir");

    fs::write(&empty_file, b"").unwrap();
    fs::write(&non_empty, b"hello").unwrap();
    fs::symlink(&non_empty, &link_path).unwrap();
    fs::hard_link(&non_empty, &hard_path).unwrap();
    fs::create_dir(&sub_dir).unwrap();

    let mut sh = new_shell();
    sh.set_var("MYVAR", "1".into()).unwrap();
    sh.opts.set(Opt::Errexit, true);

    // 0 and 1 argument forms.
    assert_eq!(dispatch(&mut sh, "test", &[]).unwrap(), Ok(1));
    assert_eq!(dispatch(&mut sh, "test", &s(&[""])).unwrap(), Ok(1));
    assert_eq!(dispatch(&mut sh, "test", &s(&["nonempty"])).unwrap(), Ok(0));

    // `[` requires closing `]`.
    assert_eq!(dispatch(&mut sh, "[", &s(&["-n", "abc"])).unwrap(), Ok(2));
    assert_eq!(
        dispatch(&mut sh, "[", &s(&["-n", "abc", "]"])).unwrap(),
        Ok(0)
    );
    assert_eq!(dispatch(&mut sh, "[", &s(&["]"])).unwrap(), Ok(1));

    // File tests.
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-e", &empty_file])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-f", &empty_file])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-s", &empty_file])).unwrap(),
        Ok(1)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-s", &non_empty])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-d", &sub_dir])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-L", &link_path])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-h", &link_path])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-L", &non_empty])).unwrap(),
        Ok(1)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-r", &non_empty])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-w", &non_empty])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-O", &non_empty])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-G", &non_empty])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&[&non_empty, "-ef", &hard_path])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&[&non_empty, "-ef", &empty_file])).unwrap(),
        Ok(1)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-o", "errexit"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-o", "nounset"])).unwrap(),
        Ok(1)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-v", "MYVAR"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-v", "NO_SUCH"])).unwrap(),
        Ok(1)
    );

    // String comparisons and POSIX 3-arg precedence (`! = !`).
    assert_eq!(dispatch(&mut sh, "test", &s(&["-z", ""])).unwrap(), Ok(0));
    assert_eq!(dispatch(&mut sh, "test", &s(&["-z", "a"])).unwrap(), Ok(1));
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["foo", "=", "foo"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["foo", "==", "foo"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["foo", "!=", "bar"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["abc", "<", "abd"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["abd", ">", "abc"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["!", "=", "!"])).unwrap(),
        Ok(0)
    );

    // Integer comparisons and invalid integer error (exit 2).
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["10", "-eq", "10"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["10", "-ne", "20"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["-5", "-lt", "0"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["5", "-le", "5"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["9", "-gt", "2"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["9", "-ge", "9"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["abc", "-eq", "1"])).unwrap(),
        Ok(2)
    );

    // Boolean operators, negation, and parentheses (`-a` binds tighter than `-o`).
    assert_eq!(
        dispatch(&mut sh, "test", &s(&["!", "1", "-eq", "2"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(
            &mut sh,
            "[",
            &s(&[
                "(", "1", "-eq", "2", "-o", "2", "-eq", "2", ")", "-a", "3", "-gt", "1", "]"
            ]),
        )
        .unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(
            &mut sh,
            "test",
            &s(&[
                "1", "-eq", "1", "-o", "1", "-eq", "2", "-a", "2", "-eq", "3"
            ]),
        )
        .unwrap(),
        Ok(0)
    );
}

#[test]
fn declaration_builtins_export_readonly_local_declare_and_unset() {
    let mut sh = new_shell();

    // `export` via dispatch_declaration with scalar and append AST assignments.
    let assign_a = Arg::Assign(Assign {
        name: "EXP_A".into(),
        index: None,
        append: false,
        value: AssignValue::Scalar(Word::literal("hello")),
    });
    assert_eq!(
        dispatch_declaration(&mut sh, "export", &[assign_a]).unwrap(),
        Ok(0)
    );
    assert_eq!(sh.vars.value("EXP_A"), Some("hello"));
    assert!(sh.vars.get("EXP_A").unwrap().exported);

    // `export -n` removes export attribute without removing value.
    assert_eq!(
        dispatch(&mut sh, "export", &s(&["-n", "EXP_A"])).unwrap(),
        Ok(0)
    );
    assert!(!sh.vars.get("EXP_A").unwrap().exported);
    assert_eq!(sh.vars.value("EXP_A"), Some("hello"));

    // `export -p` prints exported variables.
    assert_eq!(
        dispatch(&mut sh, "export", &s(&["EXP_B=world"])).unwrap(),
        Ok(0)
    );
    let (res, out) = capture_stdout_str(|sh| dispatch(sh, "export", &s(&["-p"])).unwrap(), &mut sh);
    assert_eq!(res, Ok(0));
    assert!(out.contains("export EXP_B='world'"));

    // `readonly` prevents overwrite and `unset`.
    assert_eq!(
        dispatch(&mut sh, "readonly", &s(&["RO_VAR=fixed"])).unwrap(),
        Ok(0)
    );
    assert!(sh.vars.get("RO_VAR").unwrap().readonly);
    assert!(
        dispatch(&mut sh, "readonly", &s(&["RO_VAR=changed"]))
            .unwrap()
            .is_err()
    );
    assert_eq!(dispatch(&mut sh, "unset", &s(&["RO_VAR"])).unwrap(), Ok(1));
    assert_eq!(sh.vars.value("RO_VAR"), Some("fixed"));

    // `local` fails outside a function, succeeds inside a function scope, restores on pop.
    assert_eq!(dispatch(&mut sh, "local", &s(&["x=1"])).unwrap(), Ok(1));
    sh.set_var("scoped", "outer".into()).unwrap();
    sh.vars.push_scope();
    sh.function_depth += 1;
    assert_eq!(
        dispatch(&mut sh, "local", &s(&["scoped=inner", "only_inner=42"])).unwrap(),
        Ok(0)
    );
    assert_eq!(sh.vars.value("scoped"), Some("inner"));
    assert_eq!(sh.vars.value("only_inner"), Some("42"));
    sh.function_depth -= 1;
    sh.vars.pop_scope();
    assert_eq!(sh.vars.value("scoped"), Some("outer"));
    assert!(sh.vars.get("only_inner").is_none());

    // `declare` array assignment via `dispatch_declaration`.
    let arr_arg = Arg::Assign(Assign {
        name: "ARR".into(),
        index: None,
        append: false,
        value: AssignValue::Array(vec![
            (None, Word::literal("zero")),
            (Some(Word::literal("3")), Word::literal("three")),
        ]),
    });
    assert_eq!(
        dispatch_declaration(
            &mut sh,
            "declare",
            &[Arg::Word(Word::literal("-a")), arr_arg]
        )
        .unwrap(),
        Ok(0)
    );
    assert_eq!(sh.vars.element("ARR", 0), Some("zero"));
    assert_eq!(sh.vars.element("ARR", 3), Some("three"));

    // `declare -p ARR` prints array representation.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "declare", &s(&["-p", "ARR"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "declare -a ARR=([0]='zero' [3]='three')\n");

    // `unset` removes array element and function.
    assert_eq!(dispatch(&mut sh, "unset", &s(&["ARR[3]"])).unwrap(), Ok(0));
    assert_eq!(sh.vars.element("ARR", 3), None);
    assert_eq!(sh.vars.element("ARR", 0), Some("zero"));

    sh.functions.insert(
        "myfn".into(),
        Rc::new(Function {
            name: "myfn".into(),
            body: Command::Simple(Simple::default()),
            source: "myfn() { :; }".into(),
        }),
    );
    assert_eq!(
        dispatch(&mut sh, "unset", &s(&["-f", "myfn"])).unwrap(),
        Ok(0)
    );
    assert!(!sh.functions.contains_key("myfn"));
}

#[test]
fn set_shopt_shift_getopts_and_let() {
    let mut sh = new_shell();

    // `set` short flags, `-o`/`+o`, and `--` positional parameters.
    assert_eq!(
        dispatch(
            &mut sh,
            "set",
            &s(&["-eu", "-o", "pipefail", "--", "a", "b", "c"])
        )
        .unwrap(),
        Ok(0)
    );
    assert!(sh.option(Opt::Errexit));
    assert!(sh.option(Opt::Nounset));
    assert!(sh.option(Opt::Pipefail));
    assert_eq!(sh.params, s(&["a", "b", "c"]));

    assert_eq!(
        dispatch(&mut sh, "set", &s(&["+e", "+o", "pipefail"])).unwrap(),
        Ok(0)
    );
    assert!(!sh.option(Opt::Errexit));
    assert!(!sh.option(Opt::Pipefail));
    // Positional params untouched when only flags changed.
    assert_eq!(sh.params, s(&["a", "b", "c"]));

    // `set +o` prints reusable commands.
    let (res, out) = capture_stdout_str(|sh| dispatch(sh, "set", &s(&["+o"])).unwrap(), &mut sh);
    assert_eq!(res, Ok(0));
    assert!(out.contains("set -o nounset"));
    assert!(out.contains("set +o errexit"));

    // `shift`
    assert_eq!(dispatch(&mut sh, "shift", &[]).unwrap(), Ok(0));
    assert_eq!(sh.params, s(&["b", "c"]));
    assert_eq!(dispatch(&mut sh, "shift", &s(&["2"])).unwrap(), Ok(0));
    assert!(sh.params.is_empty());
    assert_eq!(dispatch(&mut sh, "shift", &s(&["1"])).unwrap(), Ok(1));

    // `shopt`
    assert_eq!(
        dispatch(&mut sh, "shopt", &s(&["-q", "nullglob"])).unwrap(),
        Ok(1)
    );
    assert_eq!(
        dispatch(&mut sh, "shopt", &s(&["-s", "nullglob", "dotglob"])).unwrap(),
        Ok(0)
    );
    assert!(sh.option(Opt::Nullglob));
    assert!(sh.option(Opt::Dotglob));
    assert_eq!(
        dispatch(&mut sh, "shopt", &s(&["-q", "nullglob"])).unwrap(),
        Ok(0)
    );
    assert_eq!(
        dispatch(&mut sh, "shopt", &s(&["-u", "nullglob"])).unwrap(),
        Ok(0)
    );
    assert!(!sh.option(Opt::Nullglob));

    // `getopts`
    let g_args = s(&[":ab:c", "OPT", "-abval", "-c", "-z", "rest"]);
    assert_eq!(dispatch(&mut sh, "getopts", &g_args).unwrap(), Ok(0));
    assert_eq!(sh.vars.value("OPT"), Some("a"));
    assert_eq!(dispatch(&mut sh, "getopts", &g_args).unwrap(), Ok(0));
    assert_eq!(sh.vars.value("OPT"), Some("b"));
    assert_eq!(sh.vars.value("OPTARG"), Some("val"));
    assert_eq!(dispatch(&mut sh, "getopts", &g_args).unwrap(), Ok(0));
    assert_eq!(sh.vars.value("OPT"), Some("c"));
    assert_eq!(dispatch(&mut sh, "getopts", &g_args).unwrap(), Ok(0));
    assert_eq!(sh.vars.value("OPT"), Some("?"));
    assert_eq!(sh.vars.value("OPTARG"), Some("z"));
    assert_eq!(dispatch(&mut sh, "getopts", &g_args).unwrap(), Ok(1));

    // `let`
    assert_eq!(dispatch(&mut sh, "let", &s(&["x = 2 + 3"])).unwrap(), Ok(0));
    assert_eq!(sh.vars.value("x"), Some("5"));
    assert_eq!(dispatch(&mut sh, "let", &s(&["x - 5"])).unwrap(), Ok(1));
}

#[test]
fn alias_unalias_type_command_and_which() {
    let tmp = TempDir::new("lookup");
    let fake_bin = tmp.join("mytool");
    fs::write(&fake_bin, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let mut sh = new_shell();
    sh.set_var("PATH", tmp.path.clone()).unwrap();

    // `alias` and `unalias`
    assert_eq!(
        dispatch(&mut sh, "alias", &s(&["ll=ls -la", "g=grep"])).unwrap(),
        Ok(0)
    );
    let (res, out) = capture_stdout_str(|sh| dispatch(sh, "alias", &[]).unwrap(), &mut sh);
    assert_eq!(res, Ok(0));
    assert_eq!(out, "alias g='grep'\nalias ll='ls -la'\n");

    // `type` checks alias, keyword, function, builtin, PATH.
    sh.functions.insert(
        "hello".into(),
        Rc::new(Function {
            name: "hello".into(),
            body: Command::Simple(Simple::default()),
            source: "hello() { echo hi; }".into(),
        }),
    );
    let (res, out) = capture_stdout_str(
        |sh| {
            dispatch(
                sh,
                "type",
                &s(&["-t", "ll", "if", "hello", "echo", "mytool"]),
            )
            .unwrap()
        },
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "alias\nkeyword\nfunction\nbuiltin\nfile\n");

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "type", &s(&["-P", "mytool"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, format!("{fake_bin}\n"));

    // `command -v` and `command` bypassing functions to hit builtin.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "command", &s(&["-v", "echo", "mytool"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, format!("echo\n{fake_bin}\n"));

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "command", &s(&["echo", "bypassed"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "bypassed\n");

    // `which`
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "which", &s(&["mytool"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, format!("{fake_bin}\n"));
    assert_eq!(
        dispatch(&mut sh, "which", &s(&["nonexistent_tool_xyz"])).unwrap(),
        Ok(1)
    );

    // `unalias`
    assert_eq!(dispatch(&mut sh, "unalias", &s(&["ll"])).unwrap(), Ok(0));
    assert!(!sh.aliases.contains_key("ll"));
    assert_eq!(dispatch(&mut sh, "unalias", &s(&["-a"])).unwrap(), Ok(0));
    assert!(sh.aliases.is_empty());
}

#[test]
fn control_flow_and_trap_and_jobs_and_kill() {
    let mut sh = new_shell();
    sh.status = 7;

    assert_eq!(dispatch(&mut sh, "exit", &[]).unwrap(), Err(Flow::Exit(7)));
    assert_eq!(
        dispatch(&mut sh, "exit", &s(&["258"])).unwrap(),
        Err(Flow::Exit(2))
    );
    assert_eq!(
        dispatch(&mut sh, "exit", &s(&["bad"])).unwrap(),
        Err(Flow::Exit(2))
    );
    assert_eq!(dispatch(&mut sh, "exit", &s(&["1", "2"])).unwrap(), Ok(1));

    assert_eq!(
        dispatch(&mut sh, "return", &[]).unwrap(),
        Err(Flow::Return(7))
    );
    assert_eq!(
        dispatch(&mut sh, "return", &s(&["42"])).unwrap(),
        Err(Flow::Return(42))
    );

    // Outside any loop, `break` and `continue` warn and return 0 without aborting.
    assert_eq!(sh.loop_depth, 0);
    assert_eq!(dispatch(&mut sh, "break", &[]).unwrap(), Ok(0));
    assert_eq!(dispatch(&mut sh, "break", &s(&["3"])).unwrap(), Ok(0));
    assert_eq!(dispatch(&mut sh, "break", &s(&["0"])).unwrap(), Ok(1));
    assert_eq!(dispatch(&mut sh, "continue", &[]).unwrap(), Ok(0));
    assert_eq!(dispatch(&mut sh, "continue", &s(&["2"])).unwrap(), Ok(0));

    // Inside nested loops, `break` and `continue` emit `Flow` clamped to `loop_depth`.
    sh.loop_depth = 3;
    assert_eq!(
        dispatch(&mut sh, "break", &[]).unwrap(),
        Err(Flow::Break(1))
    );
    assert_eq!(
        dispatch(&mut sh, "break", &s(&["3"])).unwrap(),
        Err(Flow::Break(3))
    );
    assert_eq!(
        dispatch(&mut sh, "break", &s(&["99"])).unwrap(),
        Err(Flow::Break(3))
    );
    assert_eq!(dispatch(&mut sh, "break", &s(&["0"])).unwrap(), Ok(1));

    assert_eq!(
        dispatch(&mut sh, "continue", &[]).unwrap(),
        Err(Flow::Continue(1))
    );
    assert_eq!(
        dispatch(&mut sh, "continue", &s(&["2"])).unwrap(),
        Err(Flow::Continue(2))
    );
    assert_eq!(
        dispatch(&mut sh, "continue", &s(&["99"])).unwrap(),
        Err(Flow::Continue(3))
    );
    sh.loop_depth = 0;

    // `eval` with empty args succeeds without invoking `run_source`.
    assert_eq!(dispatch(&mut sh, "eval", &[]).unwrap(), Ok(0));
    assert_eq!(dispatch(&mut sh, "eval", &s(&["   "])).unwrap(), Ok(0));

    // `source` / `.` missing argument returns usage code 2; missing file returns 1.
    assert_eq!(dispatch(&mut sh, "source", &[]).unwrap(), Ok(2));
    assert_eq!(
        dispatch(&mut sh, ".", &s(&["/no/such/file.sh"])).unwrap(),
        Ok(1)
    );

    // `trap -l` lists signals, `trap` with no args succeeds on empty trap table.
    let (res, out) = capture_stdout_str(|sh| dispatch(sh, "trap", &s(&["-l"])).unwrap(), &mut sh);
    assert_eq!(res, Ok(0));
    assert!(out.contains("2) SIGINT"));
    assert!(out.contains("15) SIGTERM"));
    assert_eq!(dispatch(&mut sh, "trap", &[]).unwrap(), Ok(0));
    assert_eq!(
        dispatch(&mut sh, "trap", &s(&["echo hi", "NOTASIG"])).unwrap(),
        Ok(1)
    );

    // `jobs` succeeds with empty job table.
    assert_eq!(dispatch(&mut sh, "jobs", &[]).unwrap(), Ok(0));

    // `kill -l` translates signal numbers, exit codes (>128), and signal names.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "kill", &s(&["-l", "15", "130", "HUP", "SIGKILL"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(
        out,
        format!("TERM\nINT\n{}\n{}\n", signal::SIGHUP, signal::SIGKILL)
    );
    assert_eq!(
        dispatch(&mut sh, "kill", &s(&["-9", "notapid"])).unwrap(),
        Ok(1)
    );
    assert_eq!(dispatch(&mut sh, "kill", &[]).unwrap(), Ok(2));
}

#[test]
fn umask_times_history_and_help() {
    let mut sh = new_shell();

    // Verify umask mode parsing and symbolic formatting helpers directly.
    assert_eq!(misc::parse_octal_umask("0022"), Some(0o022));
    assert_eq!(misc::parse_octal_umask("0777"), Some(0o777));
    assert_eq!(misc::parse_octal_umask("0888"), None);
    assert_eq!(misc::format_symbolic_umask(0o022), "u=rwx,g=rx,o=rx");
    assert_eq!(misc::apply_symbolic_umask(0o022, "g+w,o="), Some(0o007));

    // `umask` returns usage error on invalid flag, and clear OS-unsupported error otherwise.
    assert_eq!(dispatch(&mut sh, "umask", &s(&["-Z"])).unwrap(), Ok(2));
    assert_eq!(dispatch(&mut sh, "umask", &s(&["999"])).unwrap(), Ok(1));
    assert_eq!(dispatch(&mut sh, "umask", &s(&["-S"])).unwrap(), Ok(1));

    // `times` emits two POSIX duration lines.
    let (res, out) = capture_stdout_str(|sh| dispatch(sh, "times", &[]).unwrap(), &mut sh);
    assert_eq!(res, Ok(0));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains('m') && lines[0].contains('s'));
    assert_eq!(lines[1], "0m0.000s 0m0.000s");

    // `history` empty list and `-c` succeed; out-of-range `-d` returns 1.
    assert_eq!(dispatch(&mut sh, "history", &[]).unwrap(), Ok(0));
    assert_eq!(dispatch(&mut sh, "history", &s(&["-c"])).unwrap(), Ok(0));
    assert_eq!(
        dispatch(&mut sh, "history", &s(&["-d", "1"])).unwrap(),
        Ok(1)
    );

    // `help` lists all builtins and explains specific topics.
    let (res, out) = capture_stdout_str(|sh| dispatch(sh, "help", &[]).unwrap(), &mut sh);
    assert_eq!(res, Ok(0));
    for &b in BUILTINS {
        assert!(out.contains(b), "help overview missing builtin `{b}'");
    }
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "help", &s(&["cd", "printf"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert!(out.contains("cd: cd [-L | -P] [dir]"));
    assert!(out.contains("printf: printf [-v var] format [arguments ...]"));
    assert_eq!(
        dispatch(&mut sh, "help", &s(&["no_such_builtin"])).unwrap(),
        Ok(1)
    );
}

#[test]
fn parsed_declaration_roundtrip_via_parser() {
    // Verify parsing `declare -a arr=(a b c)` produces `Arg::Assign` that
    // `dispatch_declaration` consumes end-to-end.
    let program = parse::parse("declare -a arr=(one two [5]=five)").unwrap();
    let Command::Simple(simple) = program.as_single().unwrap() else {
        panic!("expected simple command");
    };
    let mut sh = new_shell();
    assert_eq!(
        dispatch_declaration(&mut sh, "declare", &simple.args[1..]).unwrap(),
        Ok(0)
    );
    assert_eq!(
        sh.vars.get("arr").unwrap().value,
        Value::Array(BTreeMap::from([
            (0, "one".into()),
            (1, "two".into()),
            (5, "five".into()),
        ]))
    );
}

#[test]
fn source_saves_and_restores_params_around_stub_exec() {
    // Works both standalone (Track 5 `run_source` stub returns `Err(Flow::Abort(1))`)
    // and merged with Track 5 (where `run_source` executes the script and returns `Ok(0)`).
    let tmp = TempDir::new("source");
    let script_path = tmp.join("sub.sh");
    fs::write(&script_path, b"sourced_arg=$1\n").unwrap();

    let mut sh = new_shell();
    sh.params = s(&["orig1", "orig2"]);
    sh.script = Some("main.sh".into());
    sh.line = 12;

    let res = dispatch(&mut sh, "source", &s(&[&script_path, "arg1"])).unwrap();
    assert!(
        matches!(res, Ok(0) | Err(Flow::Abort(1))),
        "unexpected source result: {res:?}"
    );
    if res == Ok(0) {
        assert_eq!(sh.vars.value("sourced_arg"), Some("arg1"));
    }
    assert_eq!(sh.params, s(&["orig1", "orig2"]));
    assert_eq!(sh.script.as_deref(), Some("main.sh"));
    assert_eq!(sh.line, 12);
    assert_eq!(sh.source_depth, 0);
}

#[test]
fn edge_cases_cd_printf_read_test_vars_lookup_and_source() {
    // 1. `cd -L` refuses `nonexistent/..` instead of silently collapsing.
    {
        let _guard = PROCESS_LOCK.lock().unwrap();
        let _cwd = CwdGuard::new();
        let tmp = TempDir::new("cd-dotdot");
        let mut sh = new_shell();
        assert_eq!(dispatch(&mut sh, "cd", &s(&[&tmp.path])).unwrap(), Ok(0));
        assert_eq!(
            dispatch(&mut sh, "cd", &s(&["missing_sub/.."])).unwrap(),
            Ok(1)
        );
    }

    // 2. `printf`: negative zero-pad, `%#o` with 0, `-v arr[2]`, `--` with `-x` format, float.
    {
        let mut sh = new_shell();
        let (res, out) = capture_stdout_str(
            |sh| {
                dispatch(
                    sh,
                    "printf",
                    &s(&["%05d|%#o|%#.0o|%.2f", "-42", "0", "0", "3.5"]),
                )
                .unwrap()
            },
            &mut sh,
        );
        assert_eq!(res, Ok(0));
        assert_eq!(out, "-0042|0|0|3.50");

        let (res, out) = capture_stdout_str(
            |sh| dispatch(sh, "printf", &s(&["--", "-x"])).unwrap(),
            &mut sh,
        );
        assert_eq!(res, Ok(0));
        assert_eq!(out, "-x");

        assert_eq!(
            dispatch(&mut sh, "printf", &s(&["-v", "arr[2]", "%s", "slot2"])).unwrap(),
            Ok(0)
        );
        assert_eq!(sh.vars.element("arr", 2), Some("slot2"));
        assert_eq!(
            dispatch(&mut sh, "test", &s(&["-v", "arr[2]"])).unwrap(),
            Ok(0)
        );
        assert_eq!(
            dispatch(&mut sh, "test", &s(&["-v", "arr[9]"])).unwrap(),
            Ok(1)
        );
    }

    // 3. `read`: NUL delimiter (`-d ''`), `-N` across newlines, empty IFS preserves spaces.
    {
        let mut sh = new_shell();
        sh.set_var("IFS", String::new()).unwrap();
        let res = with_stdin(b"  keep spaces  \0second\0", &mut sh, |sh| {
            dispatch(sh, "read", &s(&["-r", "-d", "", "item"])).unwrap()
        });
        assert_eq!(res, Ok(0));
        assert_eq!(sh.vars.value("item"), Some("  keep spaces  "));

        let res = with_stdin(b"ab\ncd\n", &mut sh, |sh| {
            dispatch(sh, "read", &s(&["-r", "-N", "4", "chunk"])).unwrap()
        });
        assert_eq!(res, Ok(0));
        assert_eq!(sh.vars.value("chunk"), Some("ab\nc"));
    }

    // 4. `test`: `-nt`, `-ot`, `-x`, and single-arg `[ -e ]`.
    {
        let tmp = TempDir::new("test-times");
        let older = tmp.join("older.txt");
        let newer = tmp.join("newer.txt");
        let exec_file = tmp.join("run.sh");
        fs::write(&older, b"1").unwrap();
        fs::write(&newer, b"2").unwrap();
        fs::write(&exec_file, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&older, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&exec_file, fs::Permissions::from_mode(0o755)).unwrap();

        let t1 = fe_ulib::time::SystemTime::from_unix_nanos(1_700_000_000_000_000_000);
        let t2 = fe_ulib::time::SystemTime::from_unix_nanos(1_700_000_100_000_000_000);
        fs::set_times(&older, Some(t1), Some(t1)).unwrap();
        fs::set_times(&newer, Some(t2), Some(t2)).unwrap();

        let mut sh = new_shell();
        assert_eq!(
            dispatch(&mut sh, "test", &s(&[&newer, "-nt", &older])).unwrap(),
            Ok(0)
        );
        assert_eq!(
            dispatch(&mut sh, "test", &s(&[&older, "-nt", &newer])).unwrap(),
            Ok(1)
        );
        assert_eq!(
            dispatch(&mut sh, "test", &s(&[&older, "-ot", &newer])).unwrap(),
            Ok(0)
        );
        assert_eq!(
            dispatch(&mut sh, "test", &s(&["-x", &exec_file])).unwrap(),
            Ok(0)
        );
        assert_eq!(
            dispatch(&mut sh, "test", &s(&["-x", &older])).unwrap(),
            Ok(1)
        );
        assert_eq!(dispatch(&mut sh, "[", &s(&["-e", "]"])).unwrap(), Ok(0));
    }

    // 5. `declare -a arr+=(...)`, `set --`, `set -`, `unset -v` vs bare `unset` on functions,
    //    `unset arr[@]`, and `export` on an existing readonly variable.
    {
        let mut sh = new_shell();
        let p1 = parse::parse("declare -a arr=(a b)").unwrap();
        let Command::Simple(s1) = p1.as_single().unwrap() else {
            panic!("expected simple");
        };
        assert_eq!(
            dispatch_declaration(&mut sh, "declare", &s1.args[1..]).unwrap(),
            Ok(0)
        );

        let p2 = parse::parse("declare -a arr+=(c d)").unwrap();
        let Command::Simple(s2) = p2.as_single().unwrap() else {
            panic!("expected simple");
        };
        assert_eq!(
            dispatch_declaration(&mut sh, "declare", &s2.args[1..]).unwrap(),
            Ok(0)
        );
        assert_eq!(
            sh.vars.get("arr").unwrap().elements(),
            s(&["a", "b", "c", "d"])
        );

        assert_eq!(dispatch(&mut sh, "unset", &s(&["arr[@]"])).unwrap(), Ok(0));
        assert!(sh.vars.get("arr").is_none());

        assert_eq!(
            dispatch(&mut sh, "readonly", &s(&["CONST=99"])).unwrap(),
            Ok(0)
        );
        assert_eq!(dispatch(&mut sh, "export", &s(&["CONST"])).unwrap(), Ok(0));
        assert!(sh.vars.get("CONST").unwrap().exported);

        sh.params = s(&["p1", "p2"]);
        sh.opts.set(Opt::Xtrace, true);
        sh.opts.set(Opt::Verbose, true);
        assert_eq!(dispatch(&mut sh, "set", &s(&["-"])).unwrap(), Ok(0));
        assert!(!sh.option(Opt::Xtrace));
        assert!(!sh.option(Opt::Verbose));
        assert_eq!(sh.params, s(&["p1", "p2"]));
        assert_eq!(dispatch(&mut sh, "set", &s(&["--"])).unwrap(), Ok(0));
        assert!(sh.params.is_empty());

        sh.functions.insert(
            "fn_only".into(),
            Rc::new(Function {
                name: "fn_only".into(),
                body: Command::Simple(Simple::default()),
                source: "fn_only() { :; }".into(),
            }),
        );
        // `unset -v` does not remove a function.
        assert_eq!(
            dispatch(&mut sh, "unset", &s(&["-v", "fn_only"])).unwrap(),
            Ok(0)
        );
        assert!(sh.functions.contains_key("fn_only"));
        // Plain `unset` removes a function when no variable of that name exists.
        assert_eq!(dispatch(&mut sh, "unset", &s(&["fn_only"])).unwrap(), Ok(0));
        assert!(!sh.functions.contains_key("fn_only"));
    }

    // 6. `type -a` and `which -a` with multiple PATH hits and overlapping alias/function/builtin.
    {
        let tmp = TempDir::new("multi-path");
        let dir1 = tmp.join("bin1");
        let dir2 = tmp.join("bin2");
        fs::create_dir_all(&dir1).unwrap();
        fs::create_dir_all(&dir2).unwrap();
        let bin1 = path::join(&dir1, "echo");
        let bin2 = path::join(&dir2, "echo");
        fs::write(&bin1, b"#!/bin/sh\n").unwrap();
        fs::write(&bin2, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&bin1, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&bin2, fs::Permissions::from_mode(0o755)).unwrap();

        let mut sh = new_shell();
        sh.set_var("PATH", format!("{dir1}:{dir2}")).unwrap();
        sh.aliases.insert("echo".into(), "echo -n".into());

        let (res, out) = capture_stdout_str(
            |sh| dispatch(sh, "type", &s(&["-a", "echo"])).unwrap(),
            &mut sh,
        );
        assert_eq!(res, Ok(0));
        assert!(out.contains("echo is aliased to `echo -n'"));
        assert!(out.contains("echo is a shell builtin"));
        assert!(out.contains(&format!("echo is {bin1}")));
        assert!(out.contains(&format!("echo is {bin2}")));

        let (res, out) = capture_stdout_str(
            |sh| dispatch(sh, "which", &s(&["-a", "echo"])).unwrap(),
            &mut sh,
        );
        assert_eq!(res, Ok(0));
        assert_eq!(out, format!("{bin1}\n{bin2}\n"));
    }

    // 7. `source` finds a script via `PATH` when no `/` is given.
    {
        let tmp = TempDir::new("src-path");
        let helper = tmp.join("helper.sh");
        fs::write(&helper, b"from_path=yes\n").unwrap();

        let mut sh = new_shell();
        sh.set_var("PATH", tmp.path.clone()).unwrap();
        // Either hits Track 5 `run_source` stub (`Err(Flow::Abort(1))`) or executes
        // (`Ok(0)`). Either proves PATH lookup located the file (missing returns `Ok(1)`).
        let res = dispatch(&mut sh, "source", &s(&["helper.sh"])).unwrap();
        assert!(
            matches!(res, Ok(0) | Err(Flow::Abort(1))),
            "unexpected source result: {res:?}"
        );
        if res == Ok(0) {
            assert_eq!(sh.vars.value("from_path"), Some("yes"));
        }
        assert_eq!(sh.source_depth, 0);
    }
}

#[test]
fn printf_integer_overflow_clamping_and_unsigned_range() {
    let mut sh = new_shell();

    // Exact i64 boundaries succeed with status 0.
    let (res, out) = capture_stdout_str(
        |sh| {
            dispatch(
                sh,
                "printf",
                &s(&["%d|%d", "9223372036854775807", "-9223372036854775808"]),
            )
            .unwrap()
        },
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "9223372036854775807|-9223372036854775808");

    // Signed positive overflow (`i64::MAX + 1` and huge integer) clamps to `i64::MAX` with status 1.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%d", "9223372036854775808"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(1));
    assert_eq!(out, "9223372036854775807");

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%d", "99999999999999999999999999"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(1));
    assert_eq!(out, "9223372036854775807");

    // Signed negative overflow clamps to `i64::MIN` with status 1.
    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%d", "-9223372036854775809"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(1));
    assert_eq!(out, "-9223372036854775808");

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%d", "-99999999999999999999999999"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(1));
    assert_eq!(out, "-9223372036854775808");

    // Unsigned handles full `u64::MAX` with status 0 and clamps above `u64::MAX` with status 1.
    let (res, out) = capture_stdout_str(
        |sh| {
            dispatch(
                sh,
                "printf",
                &s(&["%u|%x", "18446744073709551615", "0xffffffffffffffff"]),
            )
            .unwrap()
        },
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "18446744073709551615|ffffffffffffffff");

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%u", "18446744073709551616"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(1));
    assert_eq!(out, "18446744073709551615");

    let (res, out) = capture_stdout_str(
        |sh| dispatch(sh, "printf", &s(&["%u", "99999999999999999999999999"])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(1));
    assert_eq!(out, "18446744073709551615");
}

#[test]
fn printf_g_formatting_and_empty_char_nul() {
    let mut sh = new_shell();

    // Standard `%g` significant-digit and scientific-notation thresholds.
    let (res, out) = capture_stdout_str(
        |sh| {
            dispatch(
                sh,
                "printf",
                &s(&["%.3g %.3g %.3g", "12345", "0.0001234", "12.345"]),
            )
            .unwrap()
        },
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "1.23e+04 0.000123 12.3");

    // Zero, `#` alternate form, `%G` uppercase exponent, and exponent boundary cases.
    let (res, out) = capture_stdout_str(
        |sh| {
            dispatch(
                sh,
                "printf",
                &s(&[
                    "%.3g|%#.3g|%#.4g|%.3G|%.3g|%.3g|%#.3g",
                    "0.0",
                    "0.0",
                    "12.3",
                    "12345",
                    "0.00001234",
                    "999.9",
                    "100",
                ]),
            )
            .unwrap()
        },
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(out, "0|0.00|12.30|1.23E+04|1.23e-05|1e+03|100.");

    // `%c` on empty string emits a single NUL byte (`0x00`), respecting width padding.
    let (res, bytes) = capture_stdout(
        |sh| dispatch(sh, "printf", &s(&["%c", ""])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(bytes, vec![0u8]);

    let (res, bytes) = capture_stdout(
        |sh| dispatch(sh, "printf", &s(&["%3c|%-3c", "", ""])).unwrap(),
        &mut sh,
    );
    assert_eq!(res, Ok(0));
    assert_eq!(bytes, vec![b' ', b' ', 0u8, b'|', 0u8, b' ', b' ']);
}

#[test]
fn cd_readonly_pwd_and_oldpwd_returns_one_without_aborting() {
    let _guard = PROCESS_LOCK.lock().unwrap();
    let _cwd = CwdGuard::new();
    let tmp = TempDir::new("cd-ro");

    // Readonly `PWD`: `cd` returns `Ok(1)` instead of `Err(Flow::Abort(_))`.
    let mut sh = new_shell();
    assert_eq!(dispatch(&mut sh, "readonly", &s(&["PWD"])).unwrap(), Ok(0));
    let orig_pwd = sh.vars.value("PWD").unwrap().to_string();
    assert_eq!(dispatch(&mut sh, "cd", &s(&[&tmp.path])).unwrap(), Ok(1));
    assert_eq!(sh.vars.value("PWD"), Some(orig_pwd.as_str()));

    // Readonly `OLDPWD`: `cd` returns `Ok(1)` without aborting and still updates `PWD`.
    let mut sh2 = new_shell();
    assert_eq!(
        dispatch(&mut sh2, "readonly", &s(&["OLDPWD=locked"])).unwrap(),
        Ok(0)
    );
    assert_eq!(dispatch(&mut sh2, "cd", &s(&[&tmp.path])).unwrap(), Ok(1));
    assert_eq!(sh2.vars.value("OLDPWD"), Some("locked"));
    assert_eq!(sh2.vars.value("PWD"), Some(tmp.path.as_str()));
}

#[test]
fn special_builtin_errors_return_status_one_without_aborting() {
    let mut sh = new_shell();

    // Invalid identifier in `export` returns `Ok(1)` rather than aborting.
    assert_eq!(
        dispatch(&mut sh, "export", &s(&["1BAD=value"])).unwrap(),
        Ok(1)
    );
    assert_eq!(dispatch(&mut sh, "export", &s(&["1BAD"])).unwrap(), Ok(1));

    // `unset` on a readonly variable returns `Ok(1)` rather than aborting.
    assert_eq!(
        dispatch(&mut sh, "readonly", &s(&["KEEP_RO=1"])).unwrap(),
        Ok(0)
    );
    assert_eq!(dispatch(&mut sh, "unset", &s(&["KEEP_RO"])).unwrap(), Ok(1));
    assert_eq!(sh.vars.value("KEEP_RO"), Some("1"));

    // `shift` past `$#` returns `Ok(1)` rather than aborting.
    sh.params = s(&["only"]);
    assert_eq!(dispatch(&mut sh, "shift", &s(&["2"])).unwrap(), Ok(1));
    assert_eq!(sh.params, s(&["only"]));
}

#[test]
fn exec_strips_leading_dashdash() {
    assert_eq!(
        control::exec_args(&s(&["--", "/bin/echo", "ok"])),
        s(&["/bin/echo", "ok"])
    );
    assert_eq!(control::exec_args(&s(&["--"])), Vec::<String>::new());
    assert_eq!(
        control::exec_args(&s(&["--", "--", "arg"])),
        s(&["--", "arg"])
    );
    assert_eq!(
        control::exec_args(&s(&["/bin/echo", "ok"])),
        s(&["/bin/echo", "ok"])
    );

    // End-to-end dispatch: passes standalone (`Err(Flow::Abort(1))` stub) and when
    // merged with Track 5 (`Ok(0)` for empty `exec --`, `Err(Flow::Exit(0))` for script).
    let mut sh = new_shell();
    let res_empty = dispatch(&mut sh, "exec", &s(&["--"])).unwrap();
    assert!(
        matches!(res_empty, Ok(0) | Err(Flow::Abort(1))),
        "unexpected exec -- result: {res_empty:?}"
    );

    let tmp = TempDir::new("exec-dd");
    let script = tmp.join("ok.sh");
    fs::write(&script, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let res_cmd = dispatch(&mut sh, "exec", &s(&["--", &script])).unwrap();
    assert!(
        matches!(res_cmd, Err(Flow::Exit(0)) | Err(Flow::Abort(1))),
        "unexpected exec -- script result: {res_cmd:?}"
    );
}
