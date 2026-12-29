# games and help

* State on 29 December 2026: **implemented and verified on host and aarch64-unknown-none**
* Paths: `user/games`, `user/help`, `user/help/share/help`
* Builds on: [ui](ui.md)

## Implemented

### `user/games`

Single binary launched as `games mines`, `games snake`, or `games blocks` with top-bar mode switching, persistent settings and high scores in `~/.config/games.conf`, automatic pause on window focus loss, dirty-cell tracking (`dirty_cells` bitsets and dirty-count telemetry), and fixed-timestep accumulation.

* **Mines** (`user/games/src/mines.rs`): Beginner (9x9, 10 mines), Intermediate (16x16, 40 mines), Expert (30x16, 99 mines), and Custom (5..30 x 5..24, clamped mines). First click is always safe (3x3 clear zone when space allows), optional deterministic no-guess generator using a constraint solver, left/right click + chording + flag/question-mark cycling, full keyboard cursor navigation, live timer, and per-difficulty best times.
* **Snake** (`user/games/src/snake.rs`): Smooth continuous interpolation between grid cells, growing speed as food is eaten, Walls or Wrap-Around toggle, five obstacle levels (Open Field, Center Gate, Four Pillars, Cross Roads, Twin Chambers), buffered turn queue to prevent instant reversal, and persistent per-level/mode high scores.
* **Blocks** (`user/games/src/blocks.rs`): Modern standard rules with 7-piece bag randomizer, SRS rotation with I/JLSTZ wall-kick tables, ghost piece preview, hold slot (once per drop), next-3 queue, soft drop, hard drop, lock delay (0.5 s with move reset cap), level progression, back-to-back and combo scoring, and persistent high scores.

### `user/help`

Single binary launched as `help`, `help --welcome` (or `--tour`), `help --browser`, `help <topic>`, or `help --docs-dir <path>`. Remembers window size, tour completion, last page, and sidebar state in `~/.config/help.conf`.

* **Welcome Tour** (`user/help/src/tour.rs`): Five first-login pages with custom vector miniature drawings of the Ferrite OS desktop:
  1. Launcher (`Super` key and top panel)
  2. Window snapping (`Super+Left`/`Right`/`Up`/`Down`, `Alt+Tab`)
  3. Files and saving (home tree, USB auto-mount, `Ctrl+S`)
  4. Connecting with SSH (`sshd` on port 22, Ed25519 keys, `sftp`/`scp`)
  5. Remote desktop and themes (`remoted` on `127.0.0.1:5900`, SSH tunnel, all six themes and six accents)
* **Help Browser & Search** (`user/help/src/app.rs`, `markdown.rs`, `corpus.rs`, `worker.rs`): Renders a compact Markdown subset (headings, paragraphs, bold/italic/inline code, links, blockquotes, bullet and numbered lists, fenced code blocks with one-click Copy, and tables). Embeds 19 verified Markdown pages from `user/help/share/help/` and loads optional disk overrides from `/usr/share/help`, `FERRITE_HELP_DIR`, or `--docs-dir` on a background thread (`HelpWorker`) without blocking the UI. Plain-language wrapped error banners handle missing directories or unknown page slugs.
* **Documentation Corpus** (`user/help/share/help/*.md`, 19 pages): `getting-started.md`, `desktop.md`, `keyboard-shortcuts.md`, `files-and-disks.md`, `terminal-and-shell.md`, `cmd-files.md`, `cmd-text.md`, `cmd-shell.md`, `cmd-system.md`, `cmd-network.md`, `cmd-accounts.md`, `ssh-and-transfer.md`, `remote-desktop.md`, `network.md`, `users-and-sudo.md`, `settings.md`, `updating.md`, `troubleshooting.md`, and `about-and-limits.md`.

## Verification

* `cargo fmt -p games -p help -- --check`: PASS
* `cargo test --offline -p games -p help`: 12/12 PASS (6 games, 6 help)
* `cargo clippy --offline -p games -p help --all-targets -- -D warnings`: PASS
* `cargo clippy --offline --target aarch64-unknown-none -p games -p help -- -D warnings`: PASS
* `cargo build --offline --release --target aarch64-unknown-none -p games -p help`: PASS
* Headless `fe-ui` screenshot suite visually verified in Core Light and Core Dark at 1280x720, 1024x600, and scale 1.5 across all three games, the Welcome Tour, the Help Browser, search results, empty search, and error banners.
