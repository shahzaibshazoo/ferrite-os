# fe-display, protocol between the compositor and its clients, and keyboard layouts

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-display`
* Builds on: [ulib](ulib.md)

## Task

Messages over the local socket "display" with pixels in shared memory. The crate holds the message definitions with encoding and strict decoding, the client side connection, the server side connection, and keyboard layouts. no_std with alloc on fe-ulib.
Framing: little endian header with length, message type and window id. Decoding never trusts lengths, limits strings and lists, and never panics.
Requests of a client: Hello (protocol version, application id), CreateWindow (id chosen by the client, size, minimum and maximum size, title, icon name, kind: normal, dialog of a parent, popup at a position relative to a parent, desktop background, bar, overlay, lock screen, notification), Attach (shared memory id, width, height, stride), Commit (list of damaged rectangles, serial), SetTitle, SetState (maximise, restore, minimise, full screen), Resize, Move (popups and privileged windows), StartMove, StartResize, Raise, Close, SetPointer (shape), SetClipboard and RequestClipboard (text, limited to 1 MiB), Notify (title, body, icon, urgency), SetOpaqueRegion, SetReserved (space at a screen edge, for the bar), Bell.
Requests that need rights (same user as the session or root, checked by the server): WatchWindows (list with id, title, application id, icon, state, focus, and changes), ActivateWindow, MinimiseWindow, CloseWindow, SetAppearance (theme, accent, scale, reduced motion, wallpaper path) which the server forwards to all clients, SetLocked, Capture (shared memory to receive the screen, then ScreenDamage events), Inject (pointer motion, buttons, wheel, keys, text), SetKeyboardLayout, Quit.
Events to a client: Welcome (screen size, scale, appearance), Configure (new size and state), FrameDone (serial), Focus, PointerEnter, PointerMotion, PointerLeave, Button (with click count), Wheel (with fine steps), Key (evdev code, pressed, repeated or released, modifiers, text produced), CloseRequested, PopupDismissed, AppearanceChanged, ScreenChanged, Clipboard, WindowList and changes, NotificationPosted and closed (for the desktop), LockedChanged, Error.
Client side: Connection with connect (retries while the compositor starts), send, next event with timeout, descriptor for poll. WindowBuffer that manages shared memory, grows it when needed and hands out a &mut [u32] while no frame is pending. Server side: ClientConn with non-blocking reads, bounded output queue, and disconnect of clients that do not read.
Keyboard layouts: us, uk, de, fr, es, it, pt, tr, plus ur and ar phonetic if you can do them properly: code plus modifiers (shift, altgr, caps lock, num lock) to text, dead keys with composition, names for shortcuts ("Ctrl+Shift+T" parse and format).
Tests: round trip of every message, random and truncated input, a client and a server in two threads over the host back end of fe-ulib exchanging buffers, slow reader handling, layouts against the well known characters of each layout. Write a clear README.md, three other authors build on this.

## Notes for users of this module

Read crates/fe-display/README.md.

All wire positions and sizes are screen pixels, not logical. Scale is `Appearance::scale_percent` (100..=200). `stride_pixels` counts pixels.

Client: `Connection::connect(app_id)`, `create_window(WindowSpec::new(kind, w, h, title)) -> WindowId`, `send(&Request)`, `next_event(Option<Duration>) -> Result<Option<Event>>`, `welcome()`. Drain with a zero timeout before `poll`. `WindowBuffer::{new, resize, frame() -> Result<Option<Frame{pixels,width,height,fresh}>>, commit(&mut conn,&[Rect]), handle_event(&Event)}`. Pass it every event. `frame()` is None while pending.

Server: `Listener::bind(&socket_name())`, `accept() -> Result<Option<ClientConn>>`. Poll `poll_events()`. On input `read()` once, then `next_request(session_uid)` until None. On POLLOUT `flush()`. `send(&Event)`. Do not sleep while `has_request()`. Any error means drop the client, except `send` returning EINVAL/EMSGSIZE (bad event). `session_uid` 0 when nobody is logged in. Rights are enforced inside. `ClientBuffer::open(&BufferSpec)`.

Compositor duties: `CreateWindow` -> `Configure`. Exactly one `FrameDone` or `Error(Commit)` per `Commit`. After `Error(Attach)` still answer the commit. `Capture` is one `ScreenDamage` per request. Injected text via `Event::typed_text`. `WatchWindows` subscribes to windows, notifications, lock. `WindowHandle` (global) differs from `WindowId`.

Keys: `Keyboard::handle(code, value) -> Option<KeyStroke>`, `into_event(window)`. `text` is empty with Ctrl/Alt/Super and for Enter, Tab, arrows: use `code`. `symbol` is for shortcuts (`Shortcut::parse/matches/from_event`). `navigation_code` handles the keypad. remoted: `Layout::find_char`.

## Known gaps

* Never run on the Ferrite kernel. Sockets and shared memory were only exercised through the laptop back end of fe-ulib
* No real compositor or client exists yet, so the server contract in the README is untested against one
* Layouts were checked against XKB files, not on physical keyboards or by native users of Urdu, Arabic or Turkish. No compose key or input method
* AltGr levels contain the common characters only, not every XKB third level symbol
* Capture, Inject, notifications and window list are tested as messages, their behaviour belongs to the compositor
* Buffers are read from memory the client can change at any time. On the laptop a client that truncates its shared memory file could crash the server
* No clipboard formats beyond text, no drag and drop, no multiple screens

## Remarks on the contract

* DESIGN.md does not say whether protocol coordinates are logical or physical. I fixed them as screen pixels: fe-ui and compositor must apply the scale themselves
* RequestClipboard and Notify are not on the privileged list, so any local user can connect and read the clipboard. The compositor should give it only to the focused client or one with may_manage
* Additions beyond the task list: CloseNotification request, KeyboardChanged event, keyboard name in Welcome, font_size and clock_24h in Appearance, a symbol field in Key events, Event::typed_text
* Keyboard layouts live in a crate that needs fe-ulib, so the kernel console cannot use them. If it needs layouts, they should move to a crate without that dependency
* fe-usb toggles the lock lights itself, starting off, and programs have no way to set them. Keyboard::set_locks (for example num lock on at login) would disagree with the lights
