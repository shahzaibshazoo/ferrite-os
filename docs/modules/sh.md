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
