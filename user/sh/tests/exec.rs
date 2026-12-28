use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use sh::{Flow, JobState, Opt, Shell, TRAP_EXIT, TrapAction};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
// Synchronize tests that mutate process-global state (waitpid(-1), signals,
// or open file descriptors in-process) against concurrent subprocess tests.
static PROCESS_STATE: RwLock<()> = RwLock::new(());

fn process_read_lock() -> RwLockReadGuard<'static, ()> {
    PROCESS_STATE.read().unwrap_or_else(|e| e.into_inner())
}

fn process_write_lock() -> RwLockWriteGuard<'static, ()> {
    PROCESS_STATE.write().unwrap_or_else(|e| e.into_inner())
}

fn sh_bin() -> &'static str {
    env!("CARGO_BIN_EXE_sh")
}

fn make_temp_dir(label: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("ferrite-sh-t05-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_shell(bin: &str, args: &[&str], cwd: &std::path::Path) -> (i32, String, String) {
    let out = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap_or_else(|e| panic!("failed to run {bin}: {e}"));
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn compare_with_dash(name: &str, flags: &[&str], script: &str, extra_args: &[&str]) {
    let dir_fe = make_temp_dir(&format!("fe-{name}"));
    let dir_ref = make_temp_dir(&format!("dash-{name}"));

    let mut args: Vec<&str> = flags.to_vec();
    args.push(script);
    args.extend_from_slice(extra_args);

    let (fe_rc, fe_out, fe_err) = run_shell(sh_bin(), &args, &dir_fe);
    let (ref_rc, ref_out, ref_err) = run_shell("dash", &args, &dir_ref);

    let _ = fs::remove_dir_all(&dir_fe);
    let _ = fs::remove_dir_all(&dir_ref);

    assert_eq!(
        (fe_rc, &fe_out),
        (ref_rc, &ref_out),
        "mismatch vs dash on case `{name}`\nscript: {script}\nfe stderr: {fe_err}\ndash stderr: {ref_err}"
    );
}

fn compare_with_bash(name: &str, posix: bool, flags: &[&str], script: &str, extra_args: &[&str]) {
    let dir_fe = make_temp_dir(&format!("fe-b-{name}"));
    let dir_ref = make_temp_dir(&format!("bash-{name}"));

    let mut fe_args: Vec<&str> = flags.to_vec();
    fe_args.push(script);
    fe_args.extend_from_slice(extra_args);

    let mut bash_args: Vec<&str> = Vec::new();
    if posix {
        bash_args.push("--posix");
    }
    bash_args.extend_from_slice(flags);
    bash_args.push(script);
    bash_args.extend_from_slice(extra_args);

    let (fe_rc, fe_out, fe_err) = run_shell(sh_bin(), &fe_args, &dir_fe);
    let (ref_rc, ref_out, ref_err) = run_shell("bash", &bash_args, &dir_ref);

    let _ = fs::remove_dir_all(&dir_fe);
    let _ = fs::remove_dir_all(&dir_ref);

    assert_eq!(
        (fe_rc, &fe_out),
        (ref_rc, &ref_out),
        "mismatch vs bash on case `{name}`\nscript: {script}\nfe stderr: {fe_err}\nbash stderr: {ref_err}"
    );
}

#[test]
fn review_finding_1_bundled_short_options() {
    let _guard = process_read_lock();
    compare_with_dash(
        "ce_errexit",
        &["-ce"],
        "/bin/echo hi; /bin/false; /bin/echo never",
        &[],
    );
    compare_with_dash(
        "ec_errexit",
        &["-ec"],
        "/bin/echo hi; /bin/false; /bin/echo never",
        &[],
    );
    compare_with_dash(
        "c_then_e",
        &["-c", "-e"],
        "/bin/echo hi; /bin/false; /bin/echo never",
        &[],
    );
    compare_with_dash(
        "co_errexit",
        &["-co", "errexit"],
        "/bin/echo ok; /bin/false; /bin/echo never",
        &[],
    );
    compare_with_dash(
        "ce_with_argv",
        &["-ce"],
        "/bin/echo $0 $1 $2",
        &["mysh", "alpha", "beta"],
    );
    compare_with_bash(
        "euo_pipefail",
        true,
        &["-euo", "pipefail", "-c"],
        "/bin/false | /bin/true; /bin/echo never",
        &[],
    );
    compare_with_bash(
        "enable_then_disable_e",
        true,
        &["-e", "+e", "-c"],
        "/bin/false; /bin/echo still_here",
        &[],
    );
}

#[test]
fn review_finding_2_stdin_streams_incrementally_before_eof() {
    let _guard = process_read_lock();
    let mut child = Command::new(sh_bin())
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sh -s");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    // 1. Single command executes before stdin closes.
    stdin.write_all(b"/bin/echo first_line\n").unwrap();
    stdin.flush().unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap_or(0);
        let _ = tx.send((n, line, reader));
    });

    let mut reader = match rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok((n, line, r)) => {
            assert!(n > 0, "expected output before EOF");
            assert_eq!(line, "first_line\n");
            handle.join().unwrap();
            r
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("sh -s blocked reading stdin until EOF instead of executing incrementally");
        }
    };

    // 2. Multiline compound command executes as soon as `fi\n` arrives.
    stdin
        .write_all(b"if /bin/true; then\n/bin/echo second_line\nfi\n")
        .unwrap();
    stdin.flush().unwrap();
    let mut line2 = String::new();
    reader.read_line(&mut line2).unwrap();
    assert_eq!(line2, "second_line\n");

    // 3. Here-document executes as soon as closing delimiter arrives.
    stdin
        .write_all(b"/bin/cat <<EOF\nheredoc_line\nEOF\n")
        .unwrap();
    stdin.flush().unwrap();
    let mut line3 = String::new();
    reader.read_line(&mut line3).unwrap();
    assert_eq!(line3, "heredoc_line\n");

    // 4. Backslash line continuation executes on the completed line.
    stdin.write_all(b"/bin/echo cont_\\\njoined\n").unwrap();
    stdin.flush().unwrap();
    let mut line4 = String::new();
    reader.read_line(&mut line4).unwrap();
    assert_eq!(line4, "cont_joined\n");

    // 5. Command executed from stdin reads the exact next line on fd 0 without
    // the shell having over-read it into a userspace buffer.
    stdin
        .write_all(b"/usr/bin/head -n 1\npayload_on_stdin\n")
        .unwrap();
    stdin.flush().unwrap();
    let mut line5 = String::new();
    reader.read_line(&mut line5).unwrap();
    assert_eq!(line5, "payload_on_stdin\n");

    drop(stdin);
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
}

#[test]
fn review_finding_3_exit_trap_exit_codes() {
    let _guard = process_write_lock();
    // 1. Normal return from EXIT trap preserves pre-trap exit code even if last
    // command inside trap fails.
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.status = 13;
    shell
        .set_trap(
            TRAP_EXIT,
            Some(TrapAction::Run("trap_ran=$?; /bin/false".into())),
        )
        .unwrap();
    let code = shell.run_exit_trap();
    assert_eq!(code, 13);
    assert_eq!(shell.status, 13);
    assert_eq!(shell.vars.value("trap_ran"), Some("13"));

    // 2. Explicit exit flow inside EXIT trap overrides the pre-trap exit code.
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.opts.set(Opt::Errexit, true);
    shell.status = 7;
    shell
        .set_trap(
            TRAP_EXIT,
            Some(TrapAction::Run("/bin/sh -c 'exit 42'".into())),
        )
        .unwrap();
    let code = shell.run_exit_trap();
    assert_eq!(code, 42);
    assert_eq!(shell.status, 42);

    // 3. Pending signal trap runs action and restores pre-trap `$?`.
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.status = 9;
    shell
        .set_trap(
            fe_ulib::signal::SIGUSR1,
            Some(TrapAction::Run("got_usr1=yes; /bin/false".into())),
        )
        .unwrap();
    fe_ulib::process::kill(fe_ulib::process::id() as i32, fe_ulib::signal::SIGUSR1).unwrap();
    let start = std::time::Instant::now();
    while shell.vars.value("got_usr1").is_none() && start.elapsed().as_secs() < 2 {
        shell.run_pending_traps().unwrap();
        if shell.vars.value("got_usr1").is_none() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    assert_eq!(shell.vars.value("got_usr1"), Some("yes"));
    assert_eq!(shell.status, 9);
    shell.set_trap(fe_ulib::signal::SIGUSR1, None).unwrap();
}

#[test]
fn differential_table_posix_against_dash() {
    let _guard = process_read_lock();
    let cases: &[(&str, &[&str], &str, &[&str])] = &[
        // Quoting & basic commands
        ("single_quotes", &["-c"], "/bin/echo 'hello $USER * ?'", &[]),
        (
            "double_quotes",
            &["-c"],
            r#"x=world; /bin/echo "hello $x \"quoted\" \\""#,
            &[],
        ),
        ("adjacent_quotes", &["-c"], "a=1; /bin/echo 'x'\"$a\"y", &[]),
        ("backslash_escape", &["-c"], r"/bin/echo a\ b \$x \*", &[]),
        // Variables & parameter expansions
        (
            "params_and_counts",
            &["-c"],
            "/bin/echo \"$0\" \"$#\" \"$1\" \"$2\" \"$*\"",
            &["prog", "one", "two three"],
        ),
        (
            "param_default_assign_alt",
            &["-c"],
            "unset_a=; /bin/echo ${missing:-def} ${unset_a-empty} ${unset_a:-colon} ${x:=setval} $x ${x:+alt}",
            &[],
        ),
        (
            "param_length_and_trim",
            &["-c"],
            "p=/usr/local/bin/sh; /bin/echo ${#p} ${p#*/} ${p##*/} ${p%/*} ${p%%/*}",
            &[],
        ),
        (
            "ifs_splitting",
            &["-c"],
            "IFS=:; x='a:b::c'; for w in $x; do /bin/echo \"[$w]\"; done",
            &[],
        ),
        // Arithmetic expansion
        (
            "arith_ops",
            &["-c"],
            "a=3; b=4; /bin/echo $((a + b * 2)) $(( (a + b) * 2 )) $((10 / 3)) $((10 % 3))",
            &[],
        ),
        (
            "arith_bitwise_and_ternary",
            &["-c"],
            "/bin/echo $((5 & 3)) $((5 | 2)) $((5 ^ 3)) $((1 << 4)) $((16 >> 2)) $((2 < 3 ? 11 : 22))",
            &[],
        ),
        // Command substitution
        (
            "cmd_subst_dollar",
            &["-c"],
            "x=$(/usr/bin/printf 'hello\\n\\n\\n'); /bin/echo \"[$x]\"",
            &[],
        ),
        (
            "cmd_subst_backquote",
            &["-c"],
            "x=`/bin/echo nested`; /bin/echo $x",
            &[],
        ),
        (
            "cmd_subst_nested",
            &["-c"],
            "/bin/echo $(/bin/echo $(/bin/echo deep))",
            &[],
        ),
        (
            "cmd_subst_status_only_assign",
            &["-c"],
            "x=$(/bin/false); /bin/echo $?",
            &[],
        ),
        // Redirections & heredocs
        (
            "redir_write_append_read",
            &["-c"],
            "/bin/echo one >f; /bin/echo two >>f; /bin/cat <f",
            &[],
        ),
        (
            "redir_stderr_to_stdout",
            &["-c"],
            "/bin/sh -c 'echo out; echo err >&2' >both 2>&1; /bin/cat both",
            &[],
        ),
        (
            "redir_order_matters",
            &["-c"],
            "/bin/sh -c 'echo out; echo err >&2' 2>&1 >only_out | /bin/cat; /bin/echo ---; /bin/cat only_out",
            &[],
        ),
        (
            "redir_custom_fd",
            &["-c"],
            "{ /bin/echo via3 >&3; } 3>fd3; /bin/cat fd3",
            &[],
        ),
        (
            "redir_readwrite",
            &["-c"],
            "/bin/echo abc >rw; /bin/cat <>rw",
            &[],
        ),
        (
            "heredoc_expanding",
            &["-c"],
            "v=42; /bin/cat <<EOF\nvalue=$v\nsum=$((1+2))\nEOF\n",
            &[],
        ),
        (
            "heredoc_quoted_literal",
            &["-c"],
            "v=42; /bin/cat <<'EOF'\nvalue=$v\nsum=$((1+2))\nEOF\n",
            &[],
        ),
        (
            "heredoc_strip_tabs",
            &["-c"],
            "/bin/cat <<-EOF\n\t\tindented\n\t  spaces\n\tEOF\n",
            &[],
        ),
        // Pipelines & lists
        (
            "pipeline_multi_stage",
            &["-c"],
            "/usr/bin/printf 'c\\na\\nb\\n' | /usr/bin/sort | /usr/bin/tr a-z A-Z",
            &[],
        ),
        (
            "pipeline_compound_stage",
            &["-c"],
            "{ /bin/echo one; /bin/echo two; /bin/echo three; } | /usr/bin/wc -l | /usr/bin/tr -d ' '",
            &[],
        ),
        (
            "pipeline_negate",
            &["-c"],
            "! /bin/true; /bin/echo $?; ! /bin/false; /bin/echo $?",
            &[],
        ),
        (
            "and_or_lists",
            &["-c"],
            "/bin/true && /bin/echo yes || /bin/echo no; /bin/false && /bin/echo no || /bin/echo fallback",
            &[],
        ),
        // Compound commands
        (
            "subshell_isolation",
            &["-c"],
            "x=outer; f() { /bin/echo \"fn:$1:$x\"; }; (x=inner; f sub; /bin/echo $x); /bin/echo $x",
            &[],
        ),
        (
            "subshell_preserves_dollar_dollar",
            &["-c"],
            "p=$$; s=$(/bin/echo $$); if /usr/bin/test \"$p\" = \"$s\"; then /bin/echo same; fi",
            &[],
        ),
        (
            "if_elif_else",
            &["-c"],
            "if /bin/false; then /bin/echo a; elif /bin/true; then /bin/echo b; else /bin/echo c; fi",
            &[],
        ),
        (
            "if_false_no_else_status_zero",
            &["-c"],
            "/bin/false; if /bin/false; then /bin/echo no; fi; /bin/echo $?",
            &[],
        ),
        (
            "while_loop",
            &["-c"],
            "i=0; while /usr/bin/test $i -lt 4; do /bin/echo $i; i=$((i+1)); done",
            &[],
        ),
        (
            "until_loop",
            &["-c"],
            "i=3; until /usr/bin/test $i -eq 0; do /bin/echo $i; i=$((i-1)); done",
            &[],
        ),
        (
            "for_in_words",
            &["-c"],
            "for item in alpha beta gamma; do /bin/echo $item; done",
            &[],
        ),
        (
            "for_positional",
            &["-c"],
            "for item; do /bin/echo $item; done",
            &["sh", "p1", "p2", "p3"],
        ),
        (
            "case_patterns",
            &["-c"],
            "for x in foo bar baz qux; do case $x in f*) /bin/echo F;; b?r|baz) /bin/echo B;; *) /bin/echo O;; esac; done",
            &[],
        ),
        // Functions
        (
            "function_params_and_restore",
            &["-c"],
            "g() { /bin/echo \"$#:$1:$2\"; }; g x y; /bin/echo \"outer:$#:$1\"",
            &["sh", "orig1", "orig2"],
        ),
        (
            "function_recursion",
            &["-c"],
            "cnt() { if /usr/bin/test $1 -gt 0; then /bin/echo $1; cnt $(($1 - 1)); fi; }; cnt 3",
            &[],
        ),
        (
            "prefix_env_external",
            &["-c"],
            "A=orig; A=temp /usr/bin/env | /usr/bin/grep '^A='; /bin/echo after=$A",
            &[],
        ),
        // Options: -e, -u, -n, exit codes 126/127
        (
            "errexit_suppressed_in_if_and_andor",
            &["-e", "-c"],
            "if /bin/false; then /bin/echo no; fi; /bin/false || /bin/echo recovered; ! /bin/true; /bin/echo end",
            &[],
        ),
        (
            "errexit_aborts_on_last_andor",
            &["-e", "-c"],
            "/bin/true && /bin/false; /bin/echo never",
            &[],
        ),
        (
            "nounset_fails",
            &["-u", "-c"],
            "/bin/echo $THIS_VAR_IS_NOT_SET; /bin/echo never",
            &[],
        ),
        (
            "noexec_does_not_run",
            &["-n", "-c"],
            "/bin/echo should_not_print; /bin/false",
            &[],
        ),
        (
            "not_found_127",
            &["-c"],
            "/no/such/binary/at/all 2>/dev/null; /bin/echo $?",
            &[],
        ),
        (
            "directory_is_126",
            &["-c"],
            "/tmp 2>/dev/null; /bin/echo $?",
            &[],
        ),
    ];

    for &(name, flags, script, extra) in cases {
        compare_with_dash(name, flags, script, extra);
    }
}

#[test]
fn differential_table_bash_extensions() {
    let _guard = process_read_lock();
    let cases: &[(&str, &[&str], &str, &[&str])] = &[
        (
            "brace_expansion",
            &["-c"],
            "/bin/echo {a,b}{1,2} {1..4}",
            &[],
        ),
        (
            "arrays_and_subscripts",
            &["-c"],
            "arr=(zero one two); arr[5]=five; arr+=(six); /bin/echo \"${arr[0]}\" \"${arr[5]}\" \"${arr[-1]}\" \"${#arr[@]}\"",
            &[],
        ),
        (
            "param_replace_substring_case",
            &["-c"],
            "s=banana; /bin/echo ${s/a/X} ${s//a/X} ${s:1:3} ${s^} ${s^^}",
            &[],
        ),
        (
            "here_string",
            &["-c"],
            "v=world; /bin/cat <<<\"hello $v\"",
            &[],
        ),
        (
            "both_redirect_and_append",
            &["-c"],
            "/bin/sh -c 'echo o1; echo e1 >&2' &>b; /bin/sh -c 'echo o2; echo e2 >&2' &>>b; /bin/cat b",
            &[],
        ),
        (
            "arith_command",
            &["-c"],
            "x=0; (( x += 5 )); /bin/echo $x $?; (( x == 0 )); /bin/echo $?",
            &[],
        ),
        (
            "for_arith_loop",
            &["-c"],
            "sum=0; for ((i=1; i<=5; i++)); do (( sum += i )); done; /bin/echo $sum",
            &[],
        ),
        (
            "cond_patterns_and_logic",
            &["-c"],
            "s=foobar; if [[ $s == foo* && $s != *baz ]]; then /bin/echo match; fi; if [[ ! ( 3 -gt 5 ) ]]; then /bin/echo ok; fi",
            &[],
        ),
        (
            "cond_regex_and_rematch",
            &["-c"],
            "s='item-2026-12'; if [[ $s =~ ^([a-z]+)-([0-9]+)-([0-9]+)$ ]]; then /bin/echo \"${BASH_REMATCH[0]}|${BASH_REMATCH[1]}|${BASH_REMATCH[2]}|${BASH_REMATCH[3]}\"; fi",
            &[],
        ),
        (
            "cond_var_and_file_tests",
            &["-c"],
            "setv=1; /bin/echo x >f; if [[ -v setv && ! -v unsetv && -f f && -s f && -d . ]]; then /bin/echo all_ok; fi",
            &[],
        ),
        (
            "case_fallthrough_and_continue",
            &["-c"],
            "case ab in a*) /bin/echo first ;& x*) /bin/echo fall ;;& *b) /bin/echo cont ;; esac",
            &[],
        ),
        (
            "pipefail_rightmost_nonzero",
            &["-o", "pipefail", "-c"],
            "/bin/sh -c 'exit 3' | /bin/sh -c 'exit 7' | /bin/true; /bin/echo $?",
            &[],
        ),
        (
            "pipefail_all_zero",
            &["-o", "pipefail", "-c"],
            "/bin/true | /bin/true | /bin/true; /bin/echo $?",
            &[],
        ),
        (
            "ansi_c_quoting",
            &["-c"],
            "/usr/bin/printf '%s' $'a\\tb\\nc'",
            &[],
        ),
    ];

    for &(name, flags, script, extra) in cases {
        compare_with_bash(name, false, flags, script, extra);
    }
    compare_with_bash(
        "redir_noclobber_and_clobber",
        true,
        &["-C", "-c"],
        "/bin/echo first >nc; /bin/echo second >nc 2>/dev/null; /bin/echo rc=$?; /bin/echo third >|nc; /bin/cat nc; /bin/echo ok >/dev/null",
        &[],
    );
}

#[test]
fn non_executable_file_returns_126_and_script_file_execution() {
    let _guard = process_read_lock();
    let dir = make_temp_dir("exec_perms");
    let noexec = dir.join("not_exec");
    fs::write(&noexec, "#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(&noexec, fs::Permissions::from_mode(0o644)).unwrap();

    let script = format!("{} 2>/dev/null; /bin/echo $?", noexec.display());
    let (rc, out, _) = run_shell(sh_bin(), &["-c", &script], &dir);
    assert_eq!(rc, 0);
    assert_eq!(out, "126\n");

    // Script file execution with positional arguments.
    let script_file = dir.join("runme.sh");
    fs::write(&script_file, "/bin/echo \"$0:$1:$2\"\n").unwrap();
    let script_path = script_file.to_string_lossy().into_owned();
    let (rc, out, _) = run_shell(sh_bin(), &[&script_path, "arg1", "arg2"], &dir);
    assert_eq!(rc, 0);
    assert_eq!(out, format!("{script_path}:arg1:arg2\n"));

    // Missing script file exits 127.
    let missing = dir.join("missing.sh");
    let (rc, _, _) = run_shell(sh_bin(), &[&missing.to_string_lossy()], &dir);
    assert_eq!(rc, 127);

    // Xtrace (-x) writes trace lines to stderr.
    let (rc, out, err) = run_shell(sh_bin(), &["-x", "-c", "/bin/echo traced"], &dir);
    assert_eq!(rc, 0);
    assert_eq!(out, "traced\n");
    assert!(err.contains("+ /bin/echo traced"), "stderr was: {err}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn large_pipeline_and_large_command_substitution_do_not_deadlock() {
    let _guard = process_read_lock();
    let dir = make_temp_dir("large_pipe");
    // Stream 256 KiB through a 3-stage pipeline.
    let (rc, out, err) = run_shell(
        sh_bin(),
        &[
            "-c",
            "/usr/bin/head -c 262144 /dev/zero | /bin/cat | /usr/bin/wc -c | /usr/bin/tr -d ' '",
        ],
        &dir,
    );
    assert_eq!(rc, 0, "stderr: {err}");
    assert_eq!(out, "262144\n");

    // Capture > 64 KiB in command substitution without deadlock.
    let (rc, out, err) = run_shell(
        sh_bin(),
        &[
            "-c",
            "x=$(/usr/bin/head -c 70000 /dev/zero | /usr/bin/tr '\\0' 'a'); /bin/echo ${#x}",
        ],
        &dir,
    );
    assert_eq!(rc, 0, "stderr: {err}");
    assert_eq!(out, "70000\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn background_jobs_wait_signal_and_notify() {
    let _guard = process_write_lock();
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();

    // Launch a short background subshell that exits 19 and wait for it by pid.
    let rc = shell.run_source("(/bin/sh -c 'exit 19') &", None).unwrap();
    assert_eq!(rc, 0);
    let pid = shell.last_background.expect("last_background set");
    assert!(!shell.jobs.is_empty());
    let wait_rc = shell.wait_jobs(&[pid.to_string()]).unwrap();
    assert_eq!(wait_rc, 19);
    assert!(shell.jobs.is_empty());

    // Launch a long background sleep, terminate it via `%1`, and wait.
    shell.run_source("/bin/sleep 30 &", None).unwrap();
    assert_eq!(shell.jobs.resolve("%1"), Ok(1));
    assert_eq!(shell.jobs.resolve("%+"), Ok(1));
    let kill_rc = shell
        .send_signal(fe_ulib::signal::SIGTERM, &["%1".into()])
        .unwrap();
    assert_eq!(kill_rc, 0);
    let wait_rc = shell.wait_jobs(&["%1".into()]).unwrap();
    assert_eq!(wait_rc, 128 + fe_ulib::signal::SIGTERM);
    assert!(shell.jobs.is_empty());

    // notify_jobs reaps completed jobs cleanly.
    shell.run_source("/bin/true &", None).unwrap();
    let bg_pid = shell.last_background.unwrap();
    // Wait briefly for the child to finish so notify_jobs observes Done.
    let start = std::time::Instant::now();
    while !shell.jobs.is_empty() && start.elapsed().as_secs() < 3 {
        shell.notify_jobs().unwrap();
        if !shell.jobs.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    assert!(
        shell.jobs.is_empty() || matches!(shell.jobs.list()[0].state, JobState::Done(_)),
        "expected background pid {bg_pid} to be reaped"
    );
}

#[test]
fn call_external_bypasses_functions_and_exec_replace_clears_exit_trap() {
    let _guard = process_write_lock();
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();

    // Define a function shadowing `/bin/true` (unlikely name) or `true`-like external `env`.
    shell.run_source("true_fn() { /bin/false; }", None).unwrap();
    let code = shell.call_external("/bin/true", &[]).unwrap();
    assert_eq!(code, 0);

    // exec_replace clears EXIT trap and returns Flow::Exit(child_status).
    shell
        .set_trap(TRAP_EXIT, Some(TrapAction::Run("should_not_run=1".into())))
        .unwrap();
    let res = shell.exec_replace(&["/bin/sh".into(), "-c".into(), "exit 23".into()]);
    assert_eq!(res, Err(Flow::Exit(23)));
    assert_eq!(shell.traps.get(TRAP_EXIT), None);
}

#[test]
fn parser_fuzz_random_inputs_never_panic_or_hang() {
    const ALPHABET: &[u8] = b"ab01 \t\n;'\"`$(){}[]<>|&!#*?~=:+-/\\";
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let aliases = std::collections::BTreeMap::new();
    for case in 0..1200 {
        let len = (next_u64() as usize) % 96;
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            let idx = (next_u64() as usize) % ALPHABET.len();
            s.push(ALPHABET[idx] as char);
        }
        // Inject occasional keywords and heredoc tokens to hit deeper parser paths.
        if case % 5 == 0 {
            s.insert_str(0, "if [[ ");
        } else if case % 7 == 0 {
            s.insert_str(0, "for (( ");
        } else if case % 11 == 0 {
            s.insert_str(0, "case x in ");
        } else if case % 13 == 0 {
            s.insert_str(0, "cat <<EOF\n");
        }
        let _ = sh::parse::parse(&s);
        let _ = sh::parse::is_incomplete(&s, &aliases);
    }
}

#[test]
fn review2_finding_1_empty_and_comment_exit_status() {
    let _guard = process_write_lock();
    // Empty and comment-only run_source / run_file reset stale non-zero status to 0.
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    assert_eq!(shell.run_source("/bin/false", None), Ok(1));
    assert_eq!(shell.status, 1);
    assert_eq!(shell.run_source("# comment only", None), Ok(0));
    assert_eq!(shell.status, 0);

    assert_eq!(shell.run_source("/bin/false", None), Ok(1));
    assert_eq!(shell.run_source("", None), Ok(0));
    assert_eq!(shell.status, 0);

    let dir = make_temp_dir("empty_source");
    let empty_file = dir.join("empty.sh");
    fs::write(&empty_file, "# nothing here\n").unwrap();
    assert_eq!(shell.run_source("/bin/false", None), Ok(1));
    assert_eq!(shell.run_file(&empty_file.to_string_lossy()), Ok(0));
    assert_eq!(shell.status, 0);
    let _ = fs::remove_dir_all(&dir);

    // Empty matching case arm exits 0 instead of preserving stale status.
    compare_with_dash(
        "case_empty_arm_after_false",
        &["-c"],
        "/bin/false; case a in a) ;; esac; /bin/echo $?",
        &[],
    );
    compare_with_dash(
        "case_empty_arm_exit_code",
        &["-c"],
        "/bin/false; case a in a) ;; esac",
        &[],
    );
    // Trailing comment after a real failing command still preserves failure status.
    compare_with_dash(
        "false_then_trailing_comment",
        &["-c"],
        "/bin/false\n# trailing comment\n",
        &[],
    );
}

#[test]
fn review2_finding_2_exec_prefix_assignments_exported() {
    let _guard = process_write_lock();
    // Prefix assignments on `exec` with a command operand must be exported to the child.
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    // On Track 5 alone, the `exec` builtin stub returns Abort after prefix assignments run;
    // verify `FOO` was marked exported for `exec /usr/bin/env`, while `BAR` on a
    // redirections-only `exec` stays set permanently without being forcibly exported.
    let _ = shell.run_source("FOO=bar exec /usr/bin/env", None);
    assert_eq!(shell.vars.value("FOO"), Some("bar"));
    assert!(
        shell.vars.get("FOO").is_some_and(|v| v.exported),
        "prefix assignment on `exec <cmd>` must be exported"
    );

    let mut shell2 = Shell::new("sh".into());
    shell2.self_path = sh_bin().into();
    let _ = shell2.run_source("BAR=baz exec", None);
    assert_eq!(shell2.vars.value("BAR"), Some("baz"));
    assert!(
        shell2.vars.get("BAR").is_some_and(|v| !v.exported),
        "redirections-only `exec` should keep prefix assignment unexported"
    );

    // Verify `exec_replace` passes the exported prefix variable to the child process.
    let dir = make_temp_dir("exec_prefix_env");
    let out_file = dir.join("env.txt");
    let cmd = format!("/usr/bin/env > {}", out_file.display());
    let res = shell.exec_replace(&["/bin/sh".into(), "-c".into(), cmd]);
    assert_eq!(res, Err(Flow::Exit(0)));
    let env_text = fs::read_to_string(&out_file).unwrap();
    assert!(
        env_text.lines().any(|l| l == "FOO=bar"),
        "expected FOO=bar in exec child env, got: {env_text}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review2_finding_3_private_fds_do_not_leak_to_user_redirs() {
    let _guard = process_read_lock();
    let dir = make_temp_dir("private_fd");

    // `>&60` must fail with bad file descriptor rather than duplicating the saved stdout slot.
    let (rc, out, err) = run_shell(sh_bin(), &["-c", "/bin/echo test >&60"], &dir);
    assert_ne!(rc, 0, "expected failure for >&60, got rc=0 out={out:?}");
    assert!(out.is_empty(), "expected empty stdout, got {out:?}");
    assert!(
        err.contains("bad file descriptor"),
        "expected bad file descriptor error, got stderr={err:?}"
    );

    // Nested redirection where an outer command already holds private slot 60 must also fail.
    let (rc, out, err) = run_shell(
        sh_bin(),
        &["-c", "{ /bin/echo test >&60; } >/dev/null"],
        &dir,
    );
    assert_ne!(
        rc, 0,
        "expected failure for nested >&60, got rc=0 out={out:?}"
    );
    assert!(out.is_empty());
    assert!(
        err.contains("bad file descriptor"),
        "expected bad file descriptor error, got stderr={err:?}"
    );

    // `<&60` must likewise fail.
    let (rc, _, err) = run_shell(sh_bin(), &["-c", "/bin/cat <&60"], &dir);
    assert_ne!(rc, 0);
    assert!(
        err.contains("bad file descriptor"),
        "expected bad file descriptor error, got stderr={err:?}"
    );

    // Explicit user-opened fd 60 still works, and does not leak after its block restores.
    let (rc, out, err) = run_shell(
        sh_bin(),
        &[
            "-c",
            "{ { /bin/echo ok >&60; } 60>explicit60; /bin/echo leak >&60 2>/dev/null; /bin/echo rc=$?; } >/dev/null; /bin/cat explicit60",
        ],
        &dir,
    );
    assert_eq!(rc, 0, "stderr={err:?}");
    assert_eq!(out, "ok\n");
    let (rc2, out2, _) = run_shell(
        sh_bin(),
        &[
            "-c",
            "{ { /bin/echo ok >&60; } 60>explicit60_b; /bin/echo leak >&60 2>/dev/null; } >/dev/null",
        ],
        &dir,
    );
    assert_ne!(rc2, 0, "expected leak >&60 after restore to fail");
    assert!(out2.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review2_finding_5_bare_exit_in_trap_preserves_pre_trap_status() {
    let _guard = process_write_lock();
    // Bare `exit` after a failing command inside an EXIT trap preserves pre-trap status (7).
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.status = 7;
    shell
        .set_trap(
            TRAP_EXIT,
            Some(TrapAction::Run("/bin/false; exit; after_exit=1".into())),
        )
        .unwrap();
    let code = shell.run_exit_trap();
    assert_eq!(code, 7);
    assert_eq!(shell.status, 7);
    assert!(shell.vars.value("after_exit").is_none());

    // `exit --` with no operand inside an EXIT trap also preserves pre-trap status (7).
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.status = 7;
    shell
        .set_trap(
            TRAP_EXIT,
            Some(TrapAction::Run("/bin/false; exit --".into())),
        )
        .unwrap();
    assert_eq!(shell.run_exit_trap(), 7);
    assert_eq!(shell.status, 7);

    // Bare `exit` inside a function invoked by an EXIT trap preserves pre-trap status (7).
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell
        .run_source("cleanup() { /bin/false; exit; }", None)
        .unwrap();
    shell.status = 7;
    shell
        .set_trap(TRAP_EXIT, Some(TrapAction::Run("cleanup".into())))
        .unwrap();
    assert_eq!(shell.run_exit_trap(), 7);
    assert_eq!(shell.status, 7);

    // `false` without `exit` inside an EXIT trap still preserves pre-trap status (7).
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.status = 7;
    shell
        .set_trap(TRAP_EXIT, Some(TrapAction::Run("/bin/false".into())))
        .unwrap();
    assert_eq!(shell.run_exit_trap(), 7);
    assert_eq!(shell.status, 7);

    // Explicit `exit 42` is not intercepted as bare `exit` (still dispatches to builtin `exit`),
    // and explicit `Flow::Exit(42)` from `set -e` still overrides pre-trap status 7.
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.status = 7;
    shell
        .set_trap(
            TRAP_EXIT,
            Some(TrapAction::Run("/bin/false; exit 42".into())),
        )
        .unwrap();
    // On Track 5 alone the `exit` builtin stub returns Abort(1), proving `exit 42`
    // did NOT get hijacked to return 7.
    assert_ne!(shell.run_exit_trap(), 7);

    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.opts.set(Opt::Errexit, true);
    shell.status = 7;
    shell
        .set_trap(
            TRAP_EXIT,
            Some(TrapAction::Run("/bin/sh -c 'exit 42'".into())),
        )
        .unwrap();
    assert_eq!(shell.run_exit_trap(), 42);

    // Bare `exit` inside a signal trap (SIGUSR1) also exits with pre-trap status (9).
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();
    shell.status = 9;
    shell
        .set_trap(
            fe_ulib::signal::SIGUSR1,
            Some(TrapAction::Run("/bin/false; exit".into())),
        )
        .unwrap();
    fe_ulib::process::kill(fe_ulib::process::id() as i32, fe_ulib::signal::SIGUSR1).unwrap();
    let start = std::time::Instant::now();
    let mut trap_flow = None;
    while trap_flow.is_none() && start.elapsed().as_secs() < 2 {
        match shell.run_pending_traps() {
            Ok(()) => std::thread::sleep(std::time::Duration::from_millis(5)),
            Err(flow) => trap_flow = Some(flow),
        }
    }
    assert_eq!(trap_flow, Some(Flow::Exit(9)));
    shell.set_trap(fe_ulib::signal::SIGUSR1, None).unwrap();
}

#[test]
fn review2_finding_6_wait_and_notify_evict_pid_statuses() {
    let _guard = process_write_lock();
    let mut shell = Shell::new("sh".into());
    shell.self_path = sh_bin().into();

    // First wait on a finished background job returns its exit code (19);
    // second wait on the same pid must return 127 because its status was evicted.
    assert_eq!(shell.run_source("(/bin/sh -c 'exit 19') &", None), Ok(0));
    let pid = shell.last_background.expect("last_background set");
    assert_eq!(shell.wait_jobs(&[pid.to_string()]), Ok(19));
    assert_eq!(
        shell.wait_jobs(&[pid.to_string()]),
        Ok(127),
        "second wait on already-reaped pid must return 127 instead of stale status"
    );

    // After notify_jobs removes a completed job, waiting on its pid returns 127.
    assert_eq!(shell.run_source("(/bin/sh -c 'exit 23') &", None), Ok(0));
    let pid2 = shell.last_background.expect("last_background set");
    let start = std::time::Instant::now();
    while !shell.jobs.is_empty() && start.elapsed().as_secs() < 3 {
        shell.notify_jobs().unwrap();
        if !shell.jobs.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    assert!(shell.jobs.is_empty());
    assert_eq!(
        shell.wait_jobs(&[pid2.to_string()]),
        Ok(127),
        "wait after notify_jobs removed finished job must return 127"
    );
}

#[test]
fn review2_finding_7_xtrace_fast_pipeline_and_declaration_args() {
    let _guard = process_read_lock();
    let dir = make_temp_dir("xtrace_fix");

    // Fast-path pipeline stages must still emit xtrace lines when `-x` is enabled.
    let (rc, out, err) = run_shell(sh_bin(), &["-xc", "/bin/echo a | /bin/cat"], &dir);
    assert_eq!(rc, 0, "stderr={err:?}");
    assert_eq!(out, "a\n");
    assert!(
        err.contains("+ /bin/echo a"),
        "expected xtrace for first pipeline stage, got stderr={err:?}"
    );
    assert!(
        err.contains("+ /bin/cat"),
        "expected xtrace for second pipeline stage, got stderr={err:?}"
    );

    // Declaration builtin arguments must appear expanded in xtrace output.
    let (_, _, err) = run_shell(sh_bin(), &["-xc", "export FOO=bar"], &dir);
    assert!(
        err.contains("+ export FOO=bar"),
        "expected full declaration xtrace `+ export FOO=bar`, got stderr={err:?}"
    );

    let (_, _, err) = run_shell(sh_bin(), &["-xc", "x='a b'; export FOO=$x"], &dir);
    assert!(
        err.contains("+ export FOO='a b'"),
        "expected expanded declaration xtrace `+ export FOO='a b'`, got stderr={err:?}"
    );

    let (_, _, err) = run_shell(sh_bin(), &["-xc", "declare -a arr=(one 'two three')"], &dir);
    assert!(
        err.contains("+ declare -a arr=(one 'two three')"),
        "expected array declaration xtrace, got stderr={err:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review2_finding_8_partial_pipeline_spawn_failure_cleans_up_children() {
    let _guard = process_write_lock();
    let mut shell = Shell::new("sh".into());
    // Stage 0 (`/bin/sleep 297`) uses the fast external path and succeeds;
    // Stage 1 (`{ /bin/true; }`) requires a subshell and fails to spawn.
    shell.self_path = "/no/such/ferrite/sh/binary".into();
    let res = shell.run_source("/bin/sleep 297 | { /bin/true; }", None);
    assert!(res.is_err(), "expected mid-pipeline spawn failure");

    // Verify no live or zombie `/bin/sleep 297` child of this process was leaked.
    let my_pid = std::process::id().to_string();
    let mut leaked = Vec::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(pid_str) = fname.to_str() else {
                continue;
            };
            if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            let Some(after_comm) = stat.rsplit_once(") ").map(|(_, rest)| rest) else {
                continue;
            };
            let fields: Vec<&str> = after_comm.split_whitespace().collect();
            if fields.get(1) != Some(&my_pid.as_str()) {
                continue;
            }
            let cmdline = fs::read(entry.path().join("cmdline")).unwrap_or_default();
            let cmd_text = String::from_utf8_lossy(&cmdline);
            if cmd_text.contains("297")
                && let Ok(pid) = pid_str.parse::<i32>()
            {
                leaked.push(pid);
                let _ = fe_ulib::process::kill(pid, fe_ulib::signal::SIGKILL);
                let _ = fe_ulib::process::waitpid(pid, 0);
            }
        }
    }
    assert!(
        leaked.is_empty(),
        "mid-pipeline spawn failure leaked earlier child stages: {leaked:?}"
    );
}
