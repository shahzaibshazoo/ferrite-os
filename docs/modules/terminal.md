# terminal, the terminal window

* State on 29 December 2026: **implemented and tested on host, built for aarch64-unknown-none, awaiting independent review**
* Paths: `user/terminal`
* Builds on: [ui](ui.md), [term](term.md)

## Task

Terminal emulator on fe-term with a pseudo terminal from fe-ulib that runs the user's shell. Tabs, scrollback with scrollbar, selection (character, word, line, block), copy and paste with Ctrl+Shift+C and V and middle click, context menu, search bar, clickable links with Ctrl, zoom with Ctrl plus and minus, colours from the theme and a few extra schemes, cursor shapes and blinking, bell as a short flash, title from the program, box drawing without gaps, bold and italic, 256 and true colours, correct cell geometry at every scale, resize reflow, question when closing with a running program, "terminal -e COMMAND". Drawing must be fast: only changed lines, "yes" and "cat bigfile" stay responsive with at most 60 updates per second while the output is read as fast as possible. Measure it.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.

## Implementation Notes

* `user/terminal/src/config.rs`: `TerminalConfig` (`~/.config/terminal.conf` bounded read, clamping, and atomic write via temp file plus rename) and `LaunchArgs` (`-e` / `--command`, `--`, `-d` / `--working-directory`, `-t` / `--title`, `--scheme`, `--font-size`, `-h` / `--help`).
* `user/terminal/src/palette.rs`: 7 color schemes (`Theme` following live Core Light / Core Dark, `FerriteDark`, `FerriteLight`, `SolarizedDark`, `SolarizedLight`, `Nord`, `HighContrast`) with selection and search highlight colors.
* `user/terminal/src/links.rs`: OSC 8 explicit hyperlink and plain-text URL detection (`http`, `https`, `file`, `ftp`, `mailto`), URI validation, and `LinkOpener` / `SystemLinkOpener` integration.
* `user/terminal/src/session.rs`: `PtySession` backed by `fe_ulib::term::Pty`, non-blocking wakeup stop pipe via `poll` for zero idle CPU, 64 KiB reader chunks, UI fairness yield flag, 60 Hz `Proxy::wake` throttling with trailing flush, and foreground process-group detection for close confirmation.
* `user/terminal/src/render.rs`: `CellGeometry` pixel-snapped to exact `fe_font::FontSet::cell_metrics` at scales 1.0, 1.5, and 2.0 for 1:1 `fe_gfx` blits, `RowRenderer` per-row cached strips rasterizing only `term.take_damage()` and changed overlay signatures, gapless box drawing via `GlyphCache::draw_cell`, antialiased oblique synthetic italics, semibold bold, all underline styles, strikethrough, and block/underline/bar cursors.
* `user/terminal/src/app.rs` and `user/terminal/src/main.rs`: `TerminalApp` on `fe_ui::run_with_proxy` with multi-tab bar, search bar, plain-words error and exit banners, failed-session empty card, right-click context menu, preferences modal, close confirmation dialog, and persistent window geometry.

## Verification

* `cargo test -p terminal` on Linux host: 15/15 integration and PTY tests pass, including pixel-exact incremental damage checks, Core Light and Core Dark renders at 1280 x 720, 1024 x 600, and scale 1.5, and live PTY throughput measurements.
* Live PTY measurements (Linux host, debug test binary): streaming a 4 MiB file via `cat` drained 4,258,803 bytes in 0.333 to 0.585 s (6.94 to 12.19 MiB/s) at 54.7 to 60.0 Hz UI wake rate, and a 400 ms `yes` flood read 1.45 to 2.10 MB at 47.1 to 59.4 Hz UI wake rate with 5.4 to 10.8 ms Ctrl+C stop latency.
* `cargo clippy -p terminal --all-targets -- -D warnings`: pass (0 warnings).
* `cargo clippy -p terminal --target aarch64-unknown-none -- -D warnings`: pass (0 warnings).
* `cargo build -p terminal --release --target aarch64-unknown-none`: pass.
* Real Raspberry Pi 4 hardware and QEMU live GUI interactive session: not yet tested.
