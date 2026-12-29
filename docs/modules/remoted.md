# remoted, the remote desktop server

* State on 29 December 2026: **implemented and tested**
* Paths: `user/remoted`
* Builds on: [display](display.md)

## Task

Shows the screen of the Pi on another computer with any VNC viewer. The laptop connects through SSH, for example "vncviewer -via user@pi localhost:0". RFB protocol 3.8, and 3.3 and 3.7 clients.
- Listens on 127.0.0.1:5900 by default, address and port in /etc/remoted.conf. Security type None is offered only on the loopback address, any other address is refused at start with an explanation. Accept a connection only when the process that owns the other end belongs to root or to the owner of the session (look the peer port up in socket_list and compare the uid from the process list).
- Uses Capture and Inject of the fe-display protocol. Sends only changed areas, combines damage while the client is slow, never builds up a queue. Encodings Raw, CopyRect when cheap to detect, Hextile, Zlib or ZRLE and Tight without JPEG if time allows, chosen from the client's list, pixel format conversion for 8, 16 and 32 bit in both byte orders. Pseudo encodings Cursor, DesktopSize, ExtendedDesktopSize (screen only), LastRect, and extended clipboard or cut text for UTF-8 text in both directions.
- Input: pointer with buttons and wheel, X11 key symbols mapped to evdev codes and text, releases all keys when a client leaves. Several viewers at once with a limit of 4, view only option.
- A local web page is not wanted. Hostile clients cannot crash it or use unbounded memory.
Tests: a small RFB client in the tests that decodes every encoding and compares the picture with the source, random and truncated client messages, key symbol table. On the laptop with the headless compositor when it is ready (user/compositor), otherwise with a fake display server in the test. /usr/bin/vncviewer exists, but there is no spare screen, so rely on your own client. Report bandwidth and frame rate for typing, scrolling and window moving at 1280 x 720.

## Implementation

`user/remoted` is a `#![no_std]` and `#![forbid(unsafe_code)]` pure-Rust library with a minimal daemon entry point in `user/remoted/src/main.rs`. It uses only the workspace crates `fe-util`, `fe-ulib`, `fe-display`, and `fe-abi`.

- `src/config.rs`: loads `/etc/remoted.conf` (`listen`/`address`, `port`, `view_only`, `max_clients`, `session_uid`, `display`/`display_socket`, `desktop_name`/`name`) and CLI flags (`--config`, `--listen`, `--port`, `--view-only`, `--max-clients`, `--display`/`--display-socket`, `--name`, `--session-uid`). Refuses any non-loopback bind address at startup with a plain error explaining that Security type None requires `127.0.0.1`. Caps `max_clients` at 4. When launched as a regular user `session_uid` defaults to `getuid()`; when launched as root (uid 0, e.g. from a system service) it checks `FERRITE_SESSION_UID` and `SUDO_UID`, otherwise defaulting fail-closed to `0` (root-only) until `session_uid` or `--session-uid` is explicitly set.
- `src/auth.rs`: checks local peer ownership through a pluggable `PeerAuthorizer` trait. On Ferrite (`target_os = "none"`) it matches the TCP peer port in `fe_ulib::net::socket_list` against `fe_ulib::sys::processes` and accepts only root (uid 0) or `session_uid`. On host Linux tests it parses `/proc/net/tcp`.
- `src/rfb.rs`: implements RFB 3.8 with fallback to 3.3 and 3.7, incremental bounded client message parsing, `SetPixelFormat`, `SetEncodings`, `FramebufferUpdateRequest`, `KeyEvent`, `PointerEvent`, legacy `ClientCutText` and `ServerCutText`, Extended Clipboard (`CAPS`, `REQUEST`, `PEEK`, `NOTIFY`, `PROVIDE` for UTF-8 text), and `SetDesktopSize`. Enforces strict upper bounds on encoding counts, clipboard payloads, and per-client read buffers.
- `src/pixel.rs`: converts 32-bit `XRGB8888` frames to and from 8, 16, and 32-bit pixel formats in both little-endian and big-endian byte orders, including 8-bit RGB332 color-map mode (`SetColourMapEntries`) and RFC 6143 ZRLE `CPIXEL` packing.
- `src/zlib.rs`: pure-Rust streaming RFC 1950/1951 deflate encoder (`Z_SYNC_FLUSH` with a 32 KiB sliding window and Adler-32) and decoder (stored, fixed, and dynamic Huffman blocks with a hard output limit against zip bombs).
- `src/encode.rs`: coalesces damage into at most 32 non-overlapping rectangles per client, detects cheap vertical scrolling and 2D window moves for `CopyRect`, and encodes `Raw`, `CopyRect`, `Hextile`, `Zlib`, and `ZRLE` rectangles alongside `Cursor`, `DesktopSize`, `ExtendedDesktopSize` (screen only, replies prohibited on client resize requests), and `LastRect`.
- `src/keysym.rs`: maps X11 keysyms (ASCII, Latin-1, direct X11 Unicode `0x01000100..=0x0110FFFF`, legacy European/punctuation/Euro symbols, navigation, keypad, F1 to F12, modifiers, and XF86 media keys) to `fe_abi::input::KEY_*` evdev codes and UTF-8 characters.
- `src/server.rs`: single-threaded non-blocking `poll` loop connected to `fe-display` `Capture`, `Inject`, `WatchWindows`, `ScreenDamage`, `ScreenChanged`, `LockedChanged`, and clipboard messages. Drains buffered `fe-display` events before polling, holds one pending update per client with a hard 4 MiB per-client outgoing write buffer cap and coalesced control/clipboard replies, enforces a 10 s pre-handshake timeout and 30 s write-stall timeout, pauses clipboard synchronization while the screen is locked, handles exclusive (`shared = 0`) client handshakes cleanly, enforces view-only mode and the 4-viewer limit, and automatically releases all pressed keys and mouse buttons when a client disconnects.

## Verification

All checks passed on host and `aarch64-unknown-none`:

- `cargo fmt --check -p remoted`: passed
- `cargo clippy -p remoted --tests -- -D warnings`: passed
- `cargo clippy -p remoted --target aarch64-unknown-none -- -D warnings`: passed
- `cargo test -p remoted`: 49 passed, 0 failed (32 library unit tests and 17 integration tests in `tests/integration.rs`)
- `cargo build -p remoted --release --target aarch64-unknown-none`: passed

The integration suite runs a built-in RFB test client against `RemotedServer` and a fake `fe-display` compositor over real local sockets. It verifies RFB 3.3, 3.7, and 3.8 handshakes, pixel-exact decoding of Raw, CopyRect, Hextile, Zlib, and ZRLE across 8/16/32-bit LE and BE pixel formats, `Cursor`, `DesktopSize`, `ExtendedDesktopSize`, `LastRect`, legacy and Extended Clipboard UTF-8 in both directions, pointer/wheel/keyboard injection with automatic key and button release on disconnect, peer UID enforcement, non-loopback refusal, the 4-client cap, view-only mode, slow-client damage coalescing, and malformed/truncated/fuzzed client input. Streaming `Z_SYNC_FLUSH` and one-shot zlib output were also cross-checked in both directions against system C zlib.

## 1280x720 benchmark

Measured end to end against the fake `fe-display` server on host with ZRLE, CopyRect, and LastRect enabled (isolated single-thread run via `cargo test -p remoted --test integration benchmark_1280x720_typing_scrolling_and_window_moving -- --nocapture --test-threads=1`):

| Workload | Frames | Total payload (B) | Bytes/frame (B) | Elapsed (ms) | Rate (FPS) | Bandwidth (KiB/s) | CopyRects |
|---|---:|---:|---:|---:|---:|---:|---:|
| Typing | 30 | 1250 | 41.7 | 81.7 | 367.0 | 14.9 | 0 |
| Scrolling | 20 | 1619 | 81.0 | 233.1 | 85.8 | 6.8 | 20 |
| Window moving | 20 | 10430 | 521.5 | 206.9 | 96.7 | 49.2 | 20 |
