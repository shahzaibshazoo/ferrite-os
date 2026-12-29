# Text Editor (`user/textedit`)

## Purpose
`textedit` is the graphical plain-text and source-code editor for Ferrite OS, built directly on `fe-ui`, `fe-theme`, `fe-font`, `fe-gfx`, and `fe-ulib` in pure `no_std` Rust with `#![forbid(unsafe_code)]`.

## Architecture
- `src/syntax.rs`: Hand-written incremental lexer and `SyntaxCache` covering 13 languages (Plain, Rust, Shell, C/C++, Python, JSON, TOML, Config/INI, Markdown, HTML, CSS, JavaScript/TypeScript, Assembly) with multi-line block comment and string state tracking, auto-detection from file extension or shebang, and theme-adaptive `fe_theme::SyntaxColors` mapping.
- `src/storage.rs`: Encoding detection (UTF-8, UTF-8 BOM, Latin-1 fallback), line-ending detection and preservation (LF and CRLF, plus missing trailing newline), symlink-preserving atomic save via `O_CREAT | O_EXCL` sibling temp file + `sync_all()` + byte-size verification + permission preservation (`0o0777`) + atomic `rename` + parent-directory `sync_all()`, disk-stamp external modification detection, and percent-escaped crash-recovery snapshots capped at `MAX_OPEN_BYTES`.
- `src/search.rs`: Pure-Rust literal and Thompson-NFA regular expression search with capture groups (`$0`..`$9`), case-sensitivity and whole-word options, and a single reusable `SearchWorker` background thread with synchronized generation cancellation, `Proxy` wakeup, and clean `Drop` joining for buffers above 128 KiB.
- `src/document.rs`: Per-tab `Document` state backed by `fe_ui::EditBuffer` (chunked UTF-8 rope for 20 MB+ files), smart auto-indent, Tab/Shift+Tab multi-line indent/unindent, matching bracket finder, word counting, per-session untitled recovery keys, revision-aware save tracking, and char-boundary soft-wrap range calculation.
- `src/config.rs`: Persistent key-value editor configuration (`~/.config/textedit/config.conf`, font size, soft wrap, line numbers, whitespace indicators, auto-indent, tab width, spaces vs tabs, recent files) saved atomically with `create_new` temp cleanup, and CLI argument parsing (`-R`/`--read-only`, `--line N`, `+N`, file paths).
- `src/app.rs`: Multi-tab `fe_ui::App` with toolbar, tab strip with dirty indicators and close prompts, synchronized line-number gutter, syntax-highlighted virtual viewport with soft-wrap scrolling and tab-aware hit-testing, Find & Replace bar, Go to Line bar, external-change and crash-recovery banners, status bar (cursor line/col, selection, word count, encoding, line ending, language, zoom), and prioritized/coalesced background `IoWorker` for non-blocking file load/save, debounced word counts, and large-file recovery snapshots.

## Verification
- `cargo fmt -p textedit -- --check`
- `cargo test -p textedit` (core + headless UI + 20 MB fluidity benchmark + Light/Dark/1.5x screenshots)
- `cargo clippy -p textedit --all-targets -- -D warnings`
- `cargo clippy -p textedit --target aarch64-unknown-none -- -D warnings`
- `cargo build -p textedit --release --target aarch64-unknown-none`
- `cargo check -p textedit --locked`
