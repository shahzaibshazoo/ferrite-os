# monitor, clock and calculator

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/monitor`, `user/clock`, `user/calculator`
* Builds on: [ui](ui.md)

## Task

monitor: overview with processor load per core and total, memory, temperature, network and disk throughput as smooth charts over the last minutes, process table (name, user, processor, memory, threads, time) with sorting, search, tree, end and force end with question, details, network connections, uptime. Low own load: update once per second, less when hidden.
clock: local time with a carefully designed large display (digital, numerals from Plex Sans, no fake analogue kitsch), world clocks with search and day difference, stopwatch with laps, timers with notification, alarms, month calendar with week numbers.
calculator: standard, scientific and programmer mode (hex, dec, oct, bin with bit display, word sizes, shifts and logic), typed expressions with correct precedence, exact decimal arithmetic for ordinary numbers so that 0.1 + 0.2 is 0.3, history that can be reused, memory, unit converter (length, mass, temperature, data, time, speed, area, volume, energy), full keyboard use, copy and paste. The evaluation engine is its own tested module compared with python3 -I for random expressions.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.
