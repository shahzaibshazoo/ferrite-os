# fe-display

The protocol between the compositor and its clients, both ends of the connection,
and the keyboard layouts. `no_std` with `alloc` on `fe-ulib`, so it works on Ferrite
and on the laptop.

| For | Use |
|---|---|
| applications, `fe-ui`, `desktop` | `Connection`, `WindowBuffer`, `Request`, `Event` |
| `compositor` | `Listener`, `ClientConn`, `ClientBuffer`, `keyboard::Keyboard` |
| `remoted` | `Connection`, `Request::Capture`, `Request::Inject`, `Layout::find_char` |
| `settings` | `Layout::ALL`, `Shortcut` |

## Rules that everybody follows

* **Positions and sizes on the wire are screen pixels.** `Appearance::scale_percent`
  says how large the interface should be. A client that lays out in logical pixels
  multiplies before it sends and divides what it receives. It draws at full resolution.
* **Pixels** are `0xAARRGGBB` with premultiplied alpha. Shared memory holds
  `stride_pixels * height` of them. The stride counts pixels, not bytes.
* **One frame at a time.** After `Commit` the client does not write to the buffer until
  the answer. Every commit gets exactly one answer: `FrameDone`, or an `Error` naming
  the commit.
* **Two kinds of window numbers.** `WindowId` is chosen by the client and means something
  on its own connection only. `WindowHandle` is chosen by the server and is what the
  window list, `ActivateWindow`, `MinimiseWindow` and `CloseWindow` use.

## A client

```rust,no_run
use fe_display::{Connection, Event, Request, WindowBuffer, WindowKind, WindowSpec};

fn run() -> fe_ulib::Result<()> {
    let mut conn = Connection::connect("org.ferrite.hello")?;
    let window = conn.create_window(WindowSpec::new(WindowKind::Normal, 320, 200, "Hello"))?;
    let mut buffer = WindowBuffer::new(window);
    let mut redraw = false;
    loop {
        let Some(event) = conn.next_event(None)? else {
            continue;
        };
        buffer.handle_event(&event);
        match event {
            Event::Configure { width, height, .. } => {
                buffer.resize(width, height)?;
                redraw = true;
            }
            Event::CloseRequested { .. } => break,
            _ => {}
        }
        // `None` while the last frame is still being copied. Keep the wish to
        // draw and try again after the next event, which may be the `FrameDone`.
        if redraw && let Some(frame) = buffer.frame()? {
            frame.pixels.fill(0xFF17_1B21);
            buffer.commit(&mut conn, &[])?;
            redraw = false;
        }
    }
    conn.send(&Request::Close { window })
}
```

`frame.fresh` says that the pixels do not hold the previous frame (first frame, new size,
after a refused frame). Then draw everything. Otherwise draw what changed and list it in
`commit`. A fresh frame is damaged as a whole whatever the list says.

A program that polls other descriptors too must empty the connection first, because
events that were already read do not wake `poll`:

```rust,no_run
use core::time::Duration;
use fe_display::Connection;
use fe_ulib::poll::{POLLIN, poll, pollfd};

fn run(mut conn: Connection, other: i32) -> fe_ulib::Result<()> {
    loop {
        while let Some(event) = conn.next_event(Some(Duration::ZERO))? {
            let _ = event;
        }
        let mut fds = [pollfd(&conn, POLLIN), pollfd(&other, POLLIN)];
        poll(&mut fds, None)?;
    }
}
```

## The server

```rust,no_run
use fe_display::keyboard::{Keyboard, Layout};
use fe_display::{Event, Listener, Request, Size, Welcome, socket_name};
use fe_ulib::abi::input::InputEvent;

fn serve(session_uid: u32, inputs: &[InputEvent], focused: u32) -> fe_ulib::Result<()> {
    let listener = Listener::bind(&socket_name())?;
    let mut keyboard = Keyboard::new(Layout::from_name("de").unwrap_or_default());
    let Some(mut client) = listener.accept()? else {
        return Ok(());
    };
    // When poll reports POLLIN, POLLHUP or POLLERR for the client:
    client.read()?;
    while let Some(request) = client.next_request(session_uid)? {
        if let Request::Hello { .. } = request {
            client.send(&Event::Welcome(Welcome {
                version: fe_display::PROTOCOL_VERSION,
                screen: Size::new(1280, 720),
                appearance: Default::default(),
                keyboard: keyboard.layout().name().into(),
            }))?;
        }
    }
    // For the keyboard:
    for input in inputs {
        if let Some(stroke) = keyboard.handle(input.code, input.value) {
            client.send(&stroke.into_event(focused))?;
        }
    }
    Ok(())
}
```

The loop of a server, per client:

1. Poll for `client.poll_events()`. If `client.has_request()`, do not sleep.
2. On `POLLIN`, `POLLHUP`, `POLLERR`: `read()` once, then `next_request()` until `Ok(None)`.
3. On `POLLOUT`: `flush()`.
4. **Any error from `read`, `next_request`, `flush` or `send` means: drop the client and
   destroy its windows.** The one exception: `send` returns `EINVAL` or `EMSGSIZE` when the
   event itself is wrong (a size of 0, more than `MAX_RECTS` rectangles, more than
   `MAX_WINDOWS` windows). Then nothing was queued and the connection is fine.

No call blocks. A client that does not read is dropped when 4 MiB or 4096 events wait for
it (`ENOBUFS`) or when nothing was taken for 30 s (`ETIMEDOUT`). The second is noticed by
`flush` and `send`, so call `flush` from a timer for quiet clients with
`queued_bytes() > 0`. Waiting `PointerMotion` and `Configure` events of a window are
replaced by newer ones.

### What the library checks, and what the server must do

Checked by `ClientConn`: the form of every message, limits, `Hello` first and once, the
protocol version, and rights. Requests with `Request::needs_rights()` from a user who is
neither root nor `session_uid` are answered with `PermissionDenied` and never returned.
Pass 0 while nobody is logged in.

Left to the server:

* Window ids: unused on create, existing for everything else, parents of dialogs and popups,
  a limit per client. `Move` only for popups and privileged windows.
* Answer `CreateWindow` with `Configure`, every `Commit` with one `FrameDone` or `Error`,
  `RequestClipboard` with `Clipboard`, `WatchWindows` with `WindowList`.
* Open buffers with `ClientBuffer::open`, which checks the size. On failure send
  `Error` naming the `Attach`, then still answer the commit.
* Damage rectangles have no negative sizes but may lie outside the buffer. Clip them.
* **`RequestClipboard` and `Notify` are not privileged.** Any local user can connect.
  Give the clipboard only to the focused client or one with `may_manage`.
* `Request::Capture`: write the buffer, send `ScreenDamage`, then leave it alone until the
  next `Capture`. A new shm id gets the whole screen at once, the same id gets what changed
  since the last answer, when there is something.
* `Input::Text`: use `Event::typed_text`.
* Send `AppearanceChanged`, `ScreenChanged`, `KeyboardChanged` to all clients. Send window
  changes, notifications and `LockedChanged` to those that sent `WatchWindows`.

## Keyboard

`Keyboard::handle(code, value)` takes evdev key events and tracks modifiers, caps and num
lock and dead keys. Layouts: `us uk de fr es it pt tr ur ar`. Urdu is the CRULP phonetic
layout, Arabic the Macintosh phonetic one.

In `Event::Key`:

* `text` is what to insert. It is empty for releases, for Enter, Tab, Backspace and the
  arrows, and whenever Ctrl, Alt or Super is held. Handle those keys by `code`.
* `symbol` names the key for shortcuts (`c` for Ctrl+C on every layout, US letters on Urdu
  and Arabic, digits on the digit row also in French).
* `code` is the raw evdev code. With num lock off, pass it through
  `keyboard::navigation_code` to get Home, Up and so on from the keypad.
* `code` 0 is text that no key produced.

```rust
use fe_display::Modifiers;
use fe_display::keyboard::Shortcut;

let new_tab = Shortcut::parse("Ctrl+Shift+T")?;
assert_eq!(new_tab.to_string(), "Ctrl+Shift+T");
let held = Modifiers { ctrl: true, shift: true, ..Modifiers::NONE };
assert!(new_tab.matches(20, Some('t'), held));
# Ok::<(), fe_ulib::Errno>(())
```

Both locks start off, as the lights of a keyboard do. `set_locks` changes the state but not
the lights.

## Wire format

Header of 12 bytes, little endian: payload length `u32`, type `u16`, zero `u16`, window `u32`
(0 for none). Requests are types 1 to 30, events `0x8001` to `0x8018`. Strings and lists are
a `u32` count followed by the items. Booleans and enums are one byte. Decoding is strict:
a message that decodes encodes back to the same bytes. Change `PROTOCOL_VERSION` with any
change to the format.

## Limits

* Clipboard 1 MiB of text, one format. No drag and drop, no images.
* A buffer is at most 8192 by 8192 pixels, one screen only.
* The other side can write to shared memory at any time. The bytes are only ever used as
  pixels. On the laptop a client that truncates its shared memory file can crash the server
  (Ferrite has no way to shrink shared memory).
* Characters that need a compose key or an input method cannot be typed. The dead keys
  cover the accented letters of the layouts.

## Tests

`cargo test -p fe-display`. The session tests run a client and a server over real local
sockets and shared memory, with the sockets below the target directory.
