# edit, a text editor for the terminal

* State on 29 December 2026: **implemented and tested on host, builds for aarch64-unknown-none**
* Paths: `user/edit`
* Builds on: [ulib](ulib.md), [util](util.md)

## Task

A comfortable full screen editor for SSH sessions, easy like nano but better: anyone can use it without a manual.
- Opens files of any size up to 100 MB, keeps line endings and missing final newline, detects binary files, several files in tabs, reads from standard input with "-", line and column with file:12:5.
- Keys: Ctrl-S save, Ctrl-Q quit with question for unsaved work, Ctrl-Z and Ctrl-Y undo and redo with sensible grouping, Ctrl-X, C, V clipboard (also through OSC 52), Ctrl-F find with live highlight, Ctrl-R replace with regular expressions and preview, Ctrl-G go to line, Ctrl-A select all, Shift with movement selects, Ctrl with arrows by word, Alt with up and down moves lines, Ctrl-D duplicates a line, Ctrl-/ toggles comments, Tab and Shift-Tab indent, automatic indentation, matching bracket highlight, soft wrap toggle, line numbers, mouse support for cursor, selection and scrolling, bracketed paste, F1 shows all keys, Ctrl-P command palette.
- Syntax colours for Rust, shell, C, Python, JSON, TOML, configuration files, Markdown, HTML, CSS, JavaScript and assembly with a small fast tokenizer that works line by line. Put the tokenizer into its own library module src/syntax.rs with a clean interface, the graphical editor has its own copy later.
- Safe saving: atomic, keeps mode and owner, warns when the file changed on disk, recovery file after a crash, asks for sudo when it may not write.
- Draws only what changed, uses synchronised output, works at 20 x 6 up to very large terminals, resizes correctly, always restores the terminal, also after a panic or a signal.
Tests: edit buffer against a simple model with random operations, undo and redo, search, tokenizer cases, and full sessions through a pseudo terminal on the laptop with a small screen parser in the test (crates/fe-term is ideal when it is ready) that checks what is visible.

## Implementation notes

The crate is structured as a `#![no_std]` library (`#![forbid(unsafe_code)]`) with a thin `#![no_std]` binary entry point (`user/edit/src/main.rs`) using `fe_ulib::entry!(main)`.

Modules:
- `src/buffer.rs`: B-tree rope (`Rope`) with 2048 B target leaves and O(log N) byte and line indexing, supporting files up to 100 MiB. `TextBuffer` stores normalized LF internally, preserves CRLF/LF and missing trailing newlines on save via streaming chunk output (`write_chunks_for_save`), detects binary inputs, and provides grouped undo and redo.
- `src/syntax.rs`: Standalone line-by-line syntax tokenizer depending only on `core` and `alloc`. Exposes `Language`, `TokenKind`, `Token`, `LineState`, and `tokenize_line(language, line, state) -> (Vec<Token>, LineState)`. Covers Rust, Shell, C, Python, JSON, TOML, Config/INI, Markdown, HTML, CSS, JavaScript, and Assembly, plus `Plain`.
- `src/search.rs`: Literal and `fe_util::regex` search with case sensitivity toggle, wrap-around navigation, live visible-range highlighting, and capture-group replacement preview.
- `src/input.rs`: Incremental byte-stream parser for UTF-8, control keys (including `0x1F` for Ctrl-/), xterm modified arrows, CSI u, modifyOtherKeys, SGR and X10 mouse events, bracketed paste, and OSC 52 replies.
- `src/screen.rs`: Double-buffered differential renderer wrapping changed cell writes in synchronized output (`\x1b[?2026h` and `\x1b[?2026l`), using Ferrite Core Dark 24-bit colors, wide-character cell tracking, and OSC 52 encoding.
- `src/storage.rs`: Atomic same-directory temp-file save preserving masked permissions (`& 0o777`), ownership, and symlinks (while rejecting non-regular files and applying umask to new files), external disk modification detection (`DiskStamp`), symlink-safe streaming crash recovery swap files with a per-UID `0o700` fallback directory, and atomic symlink-safe privileged save via `sudo`.
- `src/editor.rs`: Multi-tab editor engine, `file:line:col` parsing, all editing commands, matching bracket lookup, auto-indent, soft wrap, line numbers, mouse click/drag/double-click/triple-click/wheel handling, F1 keybinding overlay, and Ctrl-P fuzzy command palette.
- `src/app.rs`: CLI argument parser (`-h`, `-V`, `-r`, `-w`, `--no-line-numbers`, `--`, `-` for stdin), RAII `TerminalGuard` restoring raw mode and screen state on normal exit, error, signal (`SIGTERM`, `SIGHUP`, `SIGINT`, `SIGQUIT`), and host panic unwind, plus `SIGWINCH` and polled resize handling. Note: on `aarch64-unknown-none`, `panic = "abort"` terminates without unwinding `Drop`, so terminal restoration after a kernel-target abort relies on the shell or terminal reset.

## Verification

Verified on host and `aarch64-unknown-none`:
- `cargo fmt --check -p edit`: pass
- `cargo clippy -p edit --tests -- -D warnings`: pass (0 warnings)
- `cargo clippy -p edit --target aarch64-unknown-none -- -D warnings`: pass (0 warnings)
- `cargo test -p edit`: pass as root and `nobody`, 52 tests total (32 unit tests in `src/` including randomized rope fuzzing against `String`, undo/redo, search/replace, all 12 syntax languages, UTF-8 safety, atomic save, mode/non-regular/symlink hardening, sudo save, and swap recovery, plus 20 integration and pseudo-terminal session tests in `tests/pty_sessions.rs` verified through `fe-term`)
- `cargo build -p edit --release --target aarch64-unknown-none`: pass

## Known gaps

- Not yet run on QEMU or Raspberry Pi 4 hardware, only compiled for `aarch64-unknown-none` and tested interactively through Linux pseudo terminals with `fe-term`.
- Privileged save via `sudo` was verified with a mock helper script because host test runs execute as root and bypass `EACCES` permission checks on local files.
