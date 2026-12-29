# desktop, everything around the windows

* State on 29 December 2026: **implemented and verified**
* Paths: `user/desktop`
* Builds on: [compositor](compositor.md), [users](users.md)

## Task

One program with several roles, started as "desktop greeter" by init and "desktop session" for the user after login. It is the first thing people see, so it has to look excellent and feel fast.
- Greeter: shown after boot, full screen with wallpaper, clock and date, list of users with initials in a circle, password field, clear message for a wrong password with increasing delay, buttons for restart and power off, network status. Verifies through fe-users, then starts the session as that user with HOME, USER, SHELL and PATH set, waits for its end, and returns.
- First boot assistant when no account exists: welcome with the logo, keyboard layout, time zone (searchable list), computer name, user name and password with strength hint and confirmation, appearance (theme and accent with live preview), summary, finish. It creates the account in the admin group. Can go back, checks every input.
- Session: wallpaper (computed by fe-theme once and cached as QOI in ~/.cache, or a picture of the user scaled to fill), bar of 44 pixels at the bottom with launcher button (logo), pinned and running applications with title, indicator and context menu (pin, unpin, close, new window), and on the right network, temperature warning, notifications and clock with date. Launcher: opens at once, search field with fuzzy matching over applications, settings pages and recent files, grid of applications with icons, power and lock buttons, full keyboard control. Quick settings panel: network address and state, theme, accent, night light if simple, do not disturb, power. Calendar panel under the clock. Notification pop-ups and a list of recent ones. Desktop icons are not needed, a context menu on the desktop offers wallpaper, terminal, settings.
- Power dialog: lock, log out, restart, power off with the consequences explained in one line. Asks init through its local socket "init" (text protocol, one line per command: "poweroff", "reboot", answer "ok" or "error reason").
- Lock screen: same design as the greeter, password checked with the helper program "/bin/checkpass" (password on standard input, exit code 0 when right).
- Applications come from /usr/share/applications/*.conf (keys name, exec, icon, category, keywords), plus the same directory in ~/.local/share. Write these files for terminal, files, textedit, settings, monitor, calculator, clock, viewer, paint, mines, snake, blocks (exec "games mines" and so on) and help into user/desktop/share/applications, xtask copies them into the image. Handler table for file types in user/desktop/share/handlers.conf and a small library function or program "open FILE" (src/bin/open.rs) that starts the right application.
- Settings are read from ~/.config/appearance.conf and followed when they change.

## Implementation

`user/desktop` is implemented as a `#![no_std]` and `#![forbid(unsafe_code)]` Rust library (`src/lib.rs`) paired with two binaries: `desktop` (`src/main.rs`) for `greeter`, `session`, `lock` and `open` roles, and `open` (`src/bin/open.rs`) for direct file launching.

Modules under `user/desktop/src/`:
- `config.rs`: parses and serializes `~/.config/appearance.conf` and `/etc/ferrite/system.conf`, clamps interface scale to `1.0..=2.0`, supports configurable bottom or top panel edge, and provides `AppearanceWatcher` to detect on-disk config edits and sync with `fe-theme` and `fe-display`.
- `apps.rs`: loads `/usr/share/applications/*.conf` and `~/.local/share/applications/*.conf` (with built-in fallback), tracks settings pages and recent files, and parses `handlers.conf` for file-type resolution.
- `ipc.rs`: implements the `init` control socket text protocol (`reboot` and `poweroff`), probes network status and CPU/thermal metrics through `fe-ulib::sys` and `fe-ulib::net`, and launches applications with quoted argument parsing.
- `wallpaper.rs`: renders theme-reactive computed `fe-theme` wallpapers, `solid:#RRGGBB`, `gradient:#RRGGBB,#RRGGBB`, and PNG/JPEG/QOI/BMP/GIF/PNM image files with aspect-fill cover scaling (`scale_cover`), memory caching, QOI disk caching under `~/.cache`, and a desktop right-click context menu.
- `bar.rs`: draws the 44 px panel (bottom by default, top configurable), emits `Request::SetReserved`, renders the Ferrite launcher button, pinned and active window switcher with right-click Pin/Unpin/New/Close menu, network/CPU/thermal/notification/clock tray, Quick Settings popover, Calendar popover, and Power confirmation dialog.
- `launcher.rs`: provides fuzzy search (`fe-util::text::fuzzy::fuzzy_match`) across applications, settings pages and recent files, keyboard navigation (arrows, Tab, Home, End, Enter, Escape), pointer click launch, and standalone Super key tap detection (`SuperKeyTracker`) without firing on chords such as Super+L.
- `notifications.rs`: manages bounded active toast stacks and notification history, urgency-based auto-expiry (4 s Low, 6 s Normal, sticky Critical), hover expiry pause, Do Not Disturb, Notification Center panel, and strict sanitization stripping ANSI CSI/OSC escapes, C0/C1 controls, Unicode bidi overrides, invalid icon paths, and excess length or lines.
- `auth.rs`: implements the greeter, lock screen, and 7-step first-boot administrator setup wizard, authenticating via `fe-users::Database` (greeter/root) or `/bin/checkpass` (unprivileged lock screen), enforcing monotonic exponential lockout after 3 failures, and scrubbing passwords via `fe_users::Zeroizing` plus widget state cleanup.
- `shell.rs`: coordinates all layers, suppresses all session UI and notifications while locked, handles Super and Super+L shortcuts, and exposes `DesktopApp` (`fe_ui::App`) for headless testing.
- `runtime.rs`: connects to `fe-display`, manages `WindowKind::Desktop`, `WindowKind::Bar` and `WindowKind::LockScreen` surfaces with incremental `DamageTracker` commits, watches window lists and notifications, and implements `run_greeter_service`, `run_session_service`, `run_lock_service`, and `open_with_handler`.

Shipped data under `user/desktop/share/`:
- `share/applications/*.conf`: 13 descriptors (`terminal`, `files`, `textedit`, `settings`, `monitor`, `calculator`, `clock`, `viewer`, `paint`, `mines`, `snake`, `blocks`, `help`).
- `share/handlers.conf`: directory, text/code, and image file-type handlers.

## Verification

Verified on branch `t32-desktop`:
- `cargo fmt --check -p desktop`: passed
- `cargo clippy -p desktop --tests -- -D warnings`: passed
- `cargo clippy -p desktop --target aarch64-unknown-none -- -D warnings`: passed
- `cargo test -p desktop`: 30 passed, 0 failed, 0 ignored (unit, headless `fe-ui::testing::TestApp` at 1280x720, 1920x1080 and 1024x600 in Core Light and Core Dark, real temp `fe-users::Database`, real `LocalListener` mock `init` socket, and live `fe-display::Listener` mock compositor tests)
- `cargo build -p desktop --release --target aarch64-unknown-none`: passed
