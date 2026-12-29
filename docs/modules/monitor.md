# monitor, clock and calculator

* State on 29 December 2026: **implemented and verified on host and aarch64-unknown-none**
* Paths: `user/monitor`, `user/clock`, `user/calculator`
* Builds on: [ui](ui.md)

## Task

monitor: overview with processor load per core and total, memory, temperature, network and disk throughput as smooth charts over the last minutes, process table (name, user, processor, memory, threads, time) with sorting, search, tree, end and force end with question, details, network connections, uptime. Low own load: update once per second, less when hidden.
clock: local time with a carefully designed large display (digital, numerals from Plex Sans, no fake analogue kitsch), world clocks with search and day difference, stopwatch with laps, timers with notification, alarms, month calendar with week numbers.
calculator: standard, scientific and programmer mode (hex, dec, oct, bin with bit display, word sizes, shifts and logic), typed expressions with correct precedence, exact decimal arithmetic for ordinary numbers so that 0.1 + 0.2 is 0.3, history that can be reused, memory, unit converter (length, mass, temperature, data, time, speed, area, volume, energy), full keyboard use, copy and paste. The evaluation engine is its own tested module compared with python3 -I for random expressions.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.

## Implementation Summary

* `user/calculator`: Standard, Scientific, Programmer (HEX/DEC/OCT/BIN, 64/32/16/8-bit signed and unsigned, interactive bit grid, bitwise logic, shifts, rotates, popcnt, clz, bswap), and Unit Converter (9 categories). Exact `i128` base-10 `Decimal` evaluator with Pratt precedence parsing and pure `no_std` IEEE-754 scientific math, differential-tested against `python3 -I` on 120 random expressions. History, memory registers, clipboard copy/paste, and `~/.config/calculator.conf`.
* `user/clock`: Large digital IBM Plex Sans local time display, searchable IANA world clocks (`fe_util::tz`) with UTC offset delta and day difference, millisecond stopwatch with laps and fastest/slowest highlight, concurrent timers with desktop notifications, repeating weekday alarms with trigger, snooze, and dismiss, month calendar with ISO-8601 week numbers, adaptive repaint cadence, and `~/.config/clock.conf`.
* `user/monitor`: Overview with 4 KPI cards and 4 rolling 180-sample smooth charts (total and per-core CPU %, memory and temperature, network RX/TX, disk read/write), sortable/searchable 6-column process table with tree view, process details card, modal confirmation for End (SIGTERM) and Force End (SIGKILL) with plain-language permission errors, network interfaces and filterable TCP/UDP/Listening connections table, uptime badge, background sampling thread (1 s active, 5 s unfocused/hidden), and `~/.config/monitor.conf`.

## Verification

* `cargo fmt -p calculator -p clock -p monitor --check` passed.
* `cargo test --offline -p calculator -p clock -p monitor` passed (17/17 tests across all three crates).
* `cargo clippy --offline -p calculator -p clock -p monitor --all-targets -- -D warnings` passed.
* `cargo clippy --offline -p calculator -p clock -p monitor --target aarch64-unknown-none -- -D warnings` passed.
* `cargo build --offline -p calculator -p clock -p monitor --target aarch64-unknown-none --release` passed.
* Visual screenshots inspected at 1280 x 720, 1024 x 600, and scale 1.5 in Core Light and Core Dark across all three applications.
* Physical Raspberry Pi 4 hardware remains untested (host tests and AArch64 cross-builds only).
