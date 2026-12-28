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

- Owned files: `user/sh/src/builtins/mod.rs` and any submodules added under `user/sh/src/builtins/`
- Public interface: `BUILTINS`, `SPECIAL_BUILTINS`, `DECLARATION_BUILTINS`, `names() -> &'static [&'static str]`, `is_builtin(&str) -> bool`, `is_special(&str) -> bool`, `is_declaration(&str) -> bool`, `options_for(&str) -> &'static [&'static str]`, `dispatch(&mut Shell, &str, &[String]) -> Option<Exec<i32>>`, `dispatch_declaration(&mut Shell, &str, &[Arg]) -> Option<Exec<i32>>`

### Track 7: interactive editing and history

- Status: implemented and verified with unit and pseudo-terminal (`Pty`) tests
- Owned files: `user/sh/src/interactive/mod.rs`, `user/sh/src/interactive/history.rs`, `user/sh/src/interactive/editor.rs`, `user/sh/src/interactive/complete.rs`, `user/sh/src/interactive/highlight.rs`, `user/sh/src/interactive/prompt.rs`, `user/sh/src/interactive/startup.rs`, `user/sh/src/interactive/tests.rs`
- `interactive`: `load_startup_files(&mut Shell) -> Exec<()>`, `run_repl(&mut Shell) -> i32`, `format_prompt(&mut Shell, &str) -> Result<String, String>`
- `interactive::history`: `DEFAULT_MAX_ENTRIES`, `History` (`new`, `max_entries`, `set_max_entries`, `entries`, `len`, `is_empty`, `get`, `push`, `push_with_control`, `clear`, `load`, `save`, `search_prefix`, `search_substr`, `suggest`)
- Implemented features: bounded history with `HISTCONTROL` (`ignorespace`, `ignoredups`, `ignoreboth`, `erasedups`) and atomic `0600` multiline-escaped persistence to `~/.sh_history` or `$HISTFILE`, UTF-8 grapheme line editing with Emacs bindings and kill ring, `parse::is_incomplete` multiline continuation with `PS2`, Up/Down prefix search, `Ctrl-R` incremental reverse search, dim inline history autosuggestions, Tab completion with selectable grid menu (commands, paths with quoting/escaping, variables, builtin options via `builtins::options_for`, hostnames), restrained ANSI syntax highlighting, bracketed paste (`200~`/`201~`), RAII raw mode restore, `SIGWINCH` resize redraw, `PS1`/`PS2` prompt escapes with `\[...\]` width brackets and `$?` status badge, `/etc/profile`/`~/.profile`/`~/.shrc`/`$ENV` startup loading, and non-TTY REPL fallback
- Integration notes for Tracks 5 and 6: `run_repl` calls `shell.init_job_control()`, `shell.notify_jobs()`, `shell.run_pending_traps()` (when traps are registered, honoring `Flow::Exit` and `Flow::Interrupt`), and `shell.run_program(&program)`. Non-`SIGWINCH` signals taken while polling at the prompt return `ReadOutcome::Signal(sig)` so `run_repl` leaves raw mode before dispatching installed traps (including `INT` traps). `load_startup_files` calls `shell.run_source(&source, Some(path))`. `history::History::save` refuses symbolic links and writes via a `0600` temp file renamed directly without following links, while `History::load` skips invalid UTF-8 lines. `complete` queries `builtins::options_for(cmd)` first and falls back to a built-in table while the stub returns `&[]`. `complete` and `highlight` skip `PATH` lookup when `PATH` is empty and `highlight` scans `PATH` once
