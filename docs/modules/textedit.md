# textedit, the graphical text editor

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/textedit`
* Builds on: [ui](ui.md)

## Task

Editor for notes and source code: tabs, line numbers, current line highlight, syntax colours for Rust, shell, C, Python, JSON, TOML, Markdown, HTML, CSS, JavaScript and assembly with colours from the theme, find and replace bar with regular expressions and match count, go to line, undo and redo, automatic indentation, bracket matching, soft wrap toggle, whitespace display, zoom, status bar with position, encoding, line ending, language and word count, recent files, open and save dialogs, question for unsaved work, warning when the file changed on disk, safe atomic saving, recovery after a crash, read-only mode, files up to 20 MB stay fluid. Use the edit buffer of fe-ui.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.
