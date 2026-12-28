# edit, a text editor for the terminal

* State on 29 December 2026: **not started, only a placeholder**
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
