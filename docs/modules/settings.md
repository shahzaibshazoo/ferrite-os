# settings, the control centre

* State on 29 December 2026: **implemented and tested on host and AArch64 (`user/settings`)**
* Paths: `user/settings`
* Builds on: [ui](ui.md), [users](users.md)

## Overview

`user/settings` is the Ferrite OS graphical system control centre (`#![no_std]`, `#![forbid(unsafe_code)]`, built strictly on `fe-ui`).

* **Nine pages with sidebar and live search:**
  1. **Appearance:** real miniature theme preview cards for all six themes, six accent swatches, real procedural previews for all four built-in wallpapers plus a custom picture file chooser, display scale (`100%` to `200%`), interface font size (`11` to `20` px), and reduced motion. Persists to `~/.config/appearance.conf` (preserving shell-owned keys) and broadcasts `Request::SetAppearance` immediately.
  2. **Network:** live interface state, IPv4/gateway/DNS/MAC/traffic display, copyable SSH address for connecting from another computer, computer name (`hostname`) with validation, and automatic DHCP or fixed static IPv4 configuration with validation.
  3. **Remote access:** SSH server status and start/stop/restart controls, password login toggle, SSH port setting, per-user `~/.ssh/authorized_keys` listing with SHA-256 fingerprints plus add/remove (atomic `0600` write), and remote desktop (`remoted`) start/stop, port, and copyable direct and SSH-tunnel VNC commands.
  4. **Users:** current account full name and password change, full user listing with admin badge and password state, administrator role toggle (refusing to remove the last administrator), add account with password confirmation, and remove account confirmation.
  5. **Date and time:** formatted live clock with 24-hour clock toggle, automatic NTP toggle and server display, manual UTC clock input with validation, and searchable time zone list.
  6. **Keyboard and mouse:** all ten `fe-display` layouts with immediate `SetKeyboardLayout` broadcast, system default layout apply, live keyboard test field, repeat delay and rate sliders, pointer speed, and natural scrolling (persisted to `~/.config/input.conf`).
  7. **Storage:** mounted disk capacity bars and non-blocking background folder usage breakdown scan.
  8. **Services:** supervised service list with semantic state badges, Start/Stop/Restart actions, and non-blocking service log viewer.
  9. **About:** rendered Ferrite OS logo lockup, version, hardware model, processor, memory, temperature, uptime, and font and library licences.
* **Direct page launch and privileged helper mode:** `settings PAGE` opens directly to the requested page. Privileged system mutations run `sudo settings --apply KEY VALUE` in a PTY on a dedicated 256 KiB background worker thread after prompting for the user's password in a modal dialog, re-validating every value inside `apply.rs`, and zeroing secret buffers immediately after use.
* **Persistence and responsiveness:** remembers window size (debounced) and last page in `~/.config/settings.conf`, never blocks the UI thread on scans, image decodes, or `sudo`, and explains unavailable services or errors in plain English.
