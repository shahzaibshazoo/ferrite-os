# sh, the command shell

* State on 29 December 2026: **started, not finished**
* Paths: `user/sh`
* Builds on: [ulib](ulib.md), [util](util.md)

## Task

The shell for interactive use over SSH, on the console and in the terminal window, and for scripts. Grammar and behaviour follow POSIX sh, plus the comfortable parts of bash.
- Language: simple commands, pipelines, lists with && || ; &, groups, subshells (run by starting /bin/sh again with the needed state, because the kernel has spawn and no fork. Design this carefully so that variables, functions and options are carried over), redirections with all operators including here documents and here strings, 2>&1, &>, functions, if, for, while, until, case, [[ ]] with patterns and regular expressions, (( )) and arithmetic expansion, local, return, break, continue, set -e -u -x -o pipefail, trap for EXIT, INT, TERM. Expansions in the right order: braces, tilde, parameters with all POSIX forms plus substring, replacement and case change, command substitution with $( ) and backquotes, arithmetic, word splitting with IFS, globbing. Arrays (indexed). Quoting exactly right.
- Builtins: cd (with - and CDPATH), pwd, echo, printf, read, export, unset, readonly, set, shift, test and [, alias, unalias, type, command, which, eval, source and ., exec, exit, wait, jobs, fg, bg, kill, umask if possible, times, true, false, :, history, help, ulimit is not needed.
- Job control with process groups, Ctrl-C, Ctrl-Z, fg, bg, messages for finished jobs, terminal given back correctly after each foreground job.
- Interactive editing: UTF-8, multi line input, history in ~/.sh_history with Ctrl-R search and prefix search with the arrow keys, completion for commands, files, variables, options of builtins and host specific words with a menu when several match, syntax colours while typing, suggestions from history in a dim colour, Emacs key bindings, bracketed paste, correct behaviour after the window is resized. Prompt from PS1 with escapes, the default shows user, host, directory and failure code in restrained colours. Startup files /etc/profile, ~/.profile, ~/.shrc.
- Good error messages with file and line. Exit codes as POSIX defines them. Handles commands with thousands of arguments and pipelines with large data.
Tests on the laptop: a large table of scripts compared with the output and exit code of bash --posix or dash, a pseudo terminal test for editing, completion, Ctrl-C and job control, random input to the parser never panics or hangs.

## Interface split for parallel tracks

The shell crate compiles cleanly with a shared core and three non-overlapping implementation tracks. Unimplemented stub functions return explicit errors instead of pretending to succeed.

### Shared core (interface track)

- Paths: `user/sh/src/main.rs`, `ast.rs`, `parse.rs`, `parse/tests.rs`, `expand.rs`, `arith.rs`, `pattern.rs`, `escape.rs`, `vars.rs`, `wire.rs`, `os.rs`, `shell.rs`
- Re-exported types in `sh`: `Shell`, `Exec<T = i32>`, `Flow`, `Opt`, `Options`, `SET_OPTIONS`, `SHOPT_OPTIONS`, `Jobs`, `Job`, `JobState`, `Traps`, `TrapAction`, `TRAP_EXIT`, `History`
- Entry point: `sh::run(args: Vec<String>) -> i32`, which checks `exec::maybe_run_subshell(&args)` first, parses CLI flags and `--help`, dispatches `-c` and script files to Track 5, dispatches interactive sessions to Track 7, and runs `shell.run_exit_trap()` before returning

### Track 5: execution, job control, and traps

- Owned files: `user/sh/src/lib.rs`, `user/sh/src/exec.rs`, `user/sh/src/jobs.rs`, `user/sh/src/trap.rs` (each track tests stubs in its own files)
- `exec`: `maybe_run_subshell(&[String]) -> Option<i32>`, plus `Shell` methods `run_program(&Program) -> Exec<i32>`, `run_source(&str, Option<&str>) -> Exec<i32>`, `run_file(&str) -> Exec<i32>`, `command_substitution(&Program) -> Exec<String>`, `find_in_path(&str) -> Option<String>`, `exec_replace(&[String]) -> Exec<i32>`, `call_external(&str, &[String]) -> Exec<i32>`
- `jobs`: `JobState`, `Job`, `Jobs` (`is_empty`, `list`, `has_stopped`, `current`, `previous`, `resolve`, `reap`), plus `Shell` methods `init_job_control`, `foreground_job`, `background_job`, `wait_jobs`, `send_signal`, `notify_jobs`
- `trap`: `TRAP_EXIT`, `TrapAction`, `Traps` (`is_empty`, `get`, `iter`, `signal_name`, `parse_signal`, `set`, `clear`), plus `Shell` methods `set_trap`, `run_pending_traps`, `run_exit_trap`

### Track 6: builtins

- Owned files: `user/sh/src/builtins/mod.rs` and submodules `nav.rs`, `io.rs`, `vars.rs`, `test_cmd.rs`, `lookup.rs`, `control.rs`, `jobs.rs`, `misc.rs`, and `tests.rs`
- Public interface: `BUILTINS`, `SPECIAL_BUILTINS`, `DECLARATION_BUILTINS`, `names() -> &'static [&'static str]`, `is_builtin(&str) -> bool`, `is_special(&str) -> bool`, `is_declaration(&str) -> bool`, `options_for(&str) -> &'static [&'static str]`, `dispatch(&mut Shell, &str, &[String]) -> Option<Exec<i32>>`, `dispatch_declaration(&mut Shell, &str, &[Arg]) -> Option<Exec<i32>>`
- Implemented: all 44 builtins in `BUILTINS` (`cd`, `pwd`, `echo`, `printf`, `read`, `export`, `readonly`, `local`, `declare`, `typeset`, `unset`, `set`, `shopt`, `shift`, `getopts`, `let`, `test`, `[`, `true`, `false`, `:`, `alias`, `unalias`, `type`, `command`, `which`, `eval`, `source`, `.`, `exec`, `exit`, `return`, `break`, `continue`, `trap`, `jobs`, `fg`, `bg`, `wait`, `kill`, `umask`, `times`, `history`, `help`) plus option lists in `options_for` for Track 7 completion
- Integration notes:
  - `eval` and `source`/`.` delegate execution to `Shell::run_source`, `exec` delegates to `Shell::exec_replace`, `command` delegates non-builtin execution to `Shell::call_external`, `fg`/`bg`/`wait`/`kill` delegate to `Shell::{foreground_job, background_job, wait_jobs, send_signal}`, `jobs` reads `shell.jobs` (calling `reap` best-effort), `trap` delegates to `Shell::set_trap` and checks `Traps::parse_signal` with a built-in signal table fallback, and `history` delegates `-r`/`-w`/`-c`/`-d` to `shell.history`
  - `type`, `command -v/-V`, `which`, and `source`/`.` check `Shell::find_in_path` when looking up a single `PATH` match and fall back to scanning `PATH` directly so multi-match `-a` and standalone unit tests work before Track 5 lands
  - `umask` validates options (`-S`, `-p`) and octal/symbolic mode syntax, then returns exit status 1 with a clear error because `fe-abi` and `fe-ulib` do not yet expose a `umask` system call
  - `times` prints `fe_ulib::time::process_cpu_time()` for shell CPU time and `0m0.000s` for split system and child fields because the ABI exposes total process CPU time only
  - Special builtin error policy: `shift` out-of-range counts, invalid identifiers passed to `export`/`readonly`/`declare`/`local`/`unset`, and `unset` on readonly variables follow bash-compatible non-aborting semantics by reporting an error and returning status 1 rather than aborting non-interactive scripts. `break` and `continue` outside any loop warn and return status 0, and `cd` returns status 1 without aborting when `PWD` or `OLDPWD` is readonly.

### Track 7: interactive editing and history

- Owned files: `user/sh/src/interactive/mod.rs`, `user/sh/src/interactive/history.rs`, and any submodules added under `user/sh/src/interactive/`
- `interactive`: `load_startup_files(&mut Shell) -> Exec<()>`, `run_repl(&mut Shell) -> i32`, `format_prompt(&mut Shell, &str) -> Result<String, String>`
- `interactive::history`: `DEFAULT_MAX_ENTRIES`, `History` (`new`, `max_entries`, `entries`, `len`, `is_empty`, `get`, `push`, `clear`, `load`, `save`, `search_prefix`, `search_substr`)
