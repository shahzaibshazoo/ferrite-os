//! What a client asks of the server.

use fe_ulib::prelude::*;
use fe_ulib::{Errno, Result};

use crate::types::*;
use crate::wire::{self, Reader, Writer};
use crate::{MAX_APP_ID, MAX_CLIPBOARD, MAX_INJECT_TEXT, MAX_NAME, MAX_SIDE, MAX_TITLE, Rect};

/// The numbers of the message types.
pub(crate) mod kind {
    pub const HELLO: u16 = 1;
    pub const CREATE_WINDOW: u16 = 2;
    pub const ATTACH: u16 = 3;
    pub const COMMIT: u16 = 4;
    pub const SET_TITLE: u16 = 5;
    pub const SET_STATE: u16 = 6;
    pub const RESIZE: u16 = 7;
    pub const MOVE: u16 = 8;
    pub const START_MOVE: u16 = 9;
    pub const START_RESIZE: u16 = 10;
    pub const RAISE: u16 = 11;
    pub const CLOSE: u16 = 12;
    pub const SET_POINTER: u16 = 13;
    pub const SET_CLIPBOARD: u16 = 14;
    pub const REQUEST_CLIPBOARD: u16 = 15;
    pub const NOTIFY: u16 = 16;
    pub const SET_OPAQUE_REGION: u16 = 17;
    pub const SET_RESERVED: u16 = 18;
    pub const BELL: u16 = 19;
    pub const WATCH_WINDOWS: u16 = 20;
    pub const ACTIVATE_WINDOW: u16 = 21;
    pub const MINIMISE_WINDOW: u16 = 22;
    pub const CLOSE_WINDOW: u16 = 23;
    pub const CLOSE_NOTIFICATION: u16 = 24;
    pub const SET_APPEARANCE: u16 = 25;
    pub const SET_LOCKED: u16 = 26;
    pub const CAPTURE: u16 = 27;
    pub const INJECT: u16 = 28;
    pub const SET_KEYBOARD_LAYOUT: u16 = 29;
    pub const QUIT: u16 = 30;
}

/// The largest payload of every request but the clipboard.
const SMALL: usize = 8 * 1024;

/// The payload limit of a request type, `None` for unknown ones.
pub(crate) fn max_payload(k: u16) -> Option<usize> {
    match k {
        kind::SET_CLIPBOARD => Some(MAX_CLIPBOARD + 4),
        kind::HELLO..=kind::QUIT => Some(SMALL),
        _ => None,
    }
}

/// Whether the window field of the header is used.
#[derive(Clone, Copy, PartialEq)]
enum Window {
    Required,
    Optional,
    Unused,
}

fn window_rule(k: u16) -> Window {
    match k {
        kind::CREATE_WINDOW..=kind::SET_POINTER
        | kind::SET_OPAQUE_REGION
        | kind::SET_RESERVED
        | kind::ACTIVATE_WINDOW..=kind::CLOSE_WINDOW => Window::Required,
        kind::BELL => Window::Optional,
        _ => Window::Unused,
    }
}

/// Input that a privileged client feeds into the server, as if it came from
/// the user. Positions are screen pixels.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Input {
    /// Put the pointer there.
    PointerMotion {
        /// Pixels from the left edge of the screen.
        x: i32,
        /// Lines from the upper edge of the screen.
        y: i32,
    },
    /// Move the pointer relative to where it is.
    PointerDelta {
        /// Pixels to the right.
        dx: i32,
        /// Pixels down.
        dy: i32,
    },
    /// A pointer button, with the `BTN_` codes of `fe_abi::input`.
    Button {
        /// Which button.
        button: u16,
        /// Down or up.
        pressed: bool,
    },
    /// The wheel, in steps of which 120 make one notch. Signs as in
    /// [`Event::Wheel`](crate::Event).
    Wheel {
        /// Positive to the right.
        dx: i32,
        /// Positive away from the user, which scrolls up.
        dy: i32,
    },
    /// A key, with the `KEY_` codes of `fe_abi::input`. The server turns it
    /// into text with its keyboard layout.
    Key {
        /// Which key.
        code: u16,
        /// Down, up or repeating.
        action: KeyAction,
    },
    /// Text to type as it is, whatever the layout. At most
    /// [`MAX_INJECT_TEXT`] bytes.
    Text(String),
}

impl Input {
    fn put(&self, w: &mut Writer<'_>) -> Result<()> {
        match self {
            Input::PointerMotion { x, y } => {
                w.u8(0);
                w.i32(*x);
                w.i32(*y);
            }
            Input::PointerDelta { dx, dy } => {
                w.u8(1);
                w.i32(*dx);
                w.i32(*dy);
            }
            Input::Button { button, pressed } => {
                w.u8(2);
                w.u16(*button);
                w.bool(*pressed);
            }
            Input::Wheel { dx, dy } => {
                w.u8(3);
                w.i32(*dx);
                w.i32(*dy);
            }
            Input::Key { code, action } => {
                w.u8(4);
                w.u16(*code);
                action.put(w);
            }
            Input::Text(text) => {
                w.u8(5);
                w.string(text, MAX_INJECT_TEXT)?;
            }
        }
        Ok(())
    }

    fn get(r: &mut Reader<'_>) -> Result<Input> {
        Ok(match r.u8()? {
            0 => Input::PointerMotion {
                x: r.i32()?,
                y: r.i32()?,
            },
            1 => Input::PointerDelta {
                dx: r.i32()?,
                dy: r.i32()?,
            },
            2 => Input::Button {
                button: r.u16()?,
                pressed: r.bool()?,
            },
            3 => Input::Wheel {
                dx: r.i32()?,
                dy: r.i32()?,
            },
            4 => Input::Key {
                code: r.u16()?,
                action: KeyAction::get(r)?,
            },
            5 => Input::Text(r.string(MAX_INJECT_TEXT)?),
            _ => return Err(Errno::EPROTO),
        })
    }
}

/// A message from a client to the server.
///
/// Requests from [`WatchWindows`](Request::WatchWindows) on, together with
/// [`SetReserved`](Request::SetReserved) and windows of privileged kinds, are
/// only taken from the user of the session and from root, see
/// [`Request::needs_rights`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Request {
    /// The first message of a connection, answered with
    /// [`Event::Welcome`](crate::Event).
    Hello {
        /// [`PROTOCOL_VERSION`](crate::PROTOCOL_VERSION).
        version: u32,
        /// Such as `org.ferrite.terminal`. 1 to [`MAX_APP_ID`] bytes without
        /// control characters.
        app_id: String,
    },
    /// Make a window. It is answered with
    /// [`Event::Configure`](crate::Event) and shows up with the first
    /// [`Request::Commit`].
    CreateWindow {
        /// A number the client has not used for another open window.
        window: WindowId,
        /// What kind of window, how large, with which title.
        spec: WindowSpec,
    },
    /// Use this shared memory for the window from the next commit on.
    Attach {
        /// The window.
        window: WindowId,
        /// The memory and its layout.
        buffer: BufferSpec,
    },
    /// The buffer holds a new frame. The server copies the damaged parts and
    /// answers with [`Event::FrameDone`](crate::Event). Until then the client
    /// does not write to the buffer.
    ///
    /// Every commit gets exactly one answer: `FrameDone`, or an
    /// [`Event::Error`](crate::Event) that names the commit. A server that
    /// cannot use the memory of an `Attach` sends an error that names the
    /// `Attach`, and still answers the commit that follows.
    Commit {
        /// The window.
        window: WindowId,
        /// Comes back in `FrameDone`.
        serial: u32,
        /// What changed, in buffer pixels. At most
        /// [`MAX_RECTS`](crate::MAX_RECTS). Empty means nothing changed.
        damage: Vec<Rect>,
    },
    /// Change the title.
    SetTitle {
        /// The window.
        window: WindowId,
        /// Longer than [`MAX_TITLE`] bytes is cut.
        title: String,
    },
    /// Maximise, restore, minimise or go full screen.
    SetState {
        /// The window.
        window: WindowId,
        /// What to do.
        state: StateRequest,
    },
    /// Ask for another content size. A [`Event::Configure`](crate::Event)
    /// with the size that was granted follows.
    Resize {
        /// The window.
        window: WindowId,
        /// 1 to [`MAX_SIDE`].
        width: u32,
        /// 1 to [`MAX_SIDE`].
        height: u32,
    },
    /// Place a window. Only for popups, relative to the parent, and for
    /// privileged windows, relative to the screen.
    Move {
        /// The window.
        window: WindowId,
        /// Pixels to the right.
        x: i32,
        /// Pixels down.
        y: i32,
    },
    /// The user pressed a button on something that drags the window: move it
    /// with the pointer until the button is let go.
    StartMove {
        /// The window.
        window: WindowId,
    },
    /// The same for resizing.
    StartResize {
        /// The window.
        window: WindowId,
        /// What is being dragged.
        edge: ResizeEdge,
    },
    /// Bring the window to the front.
    Raise {
        /// The window.
        window: WindowId,
    },
    /// Destroy the window. Its id may be used again.
    Close {
        /// The window.
        window: WindowId,
    },
    /// The pointer shape to show while it is over the window.
    SetPointer {
        /// The window.
        window: WindowId,
        /// The shape.
        shape: PointerShape,
    },
    /// Replace the clipboard.
    SetClipboard {
        /// At most [`MAX_CLIPBOARD`] bytes.
        text: String,
    },
    /// Ask for the clipboard, answered with
    /// [`Event::Clipboard`](crate::Event).
    RequestClipboard,
    /// Show a notification.
    Notify(Notification),
    /// The parts of the window that hide everything behind them, which saves
    /// the server from drawing there. Replaces the previous region.
    SetOpaqueRegion {
        /// The window.
        window: WindowId,
        /// At most [`MAX_RECTS`](crate::MAX_RECTS), in buffer pixels.
        rects: Vec<Rect>,
    },
    /// Keep a strip at a screen edge free of maximised windows, for a bar.
    /// Needs rights.
    SetReserved {
        /// The window the strip belongs to. The strip goes away with it.
        window: WindowId,
        /// Which side of the screen.
        edge: ScreenEdge,
        /// Width of the strip in pixels, 0 to remove it.
        size: u32,
    },
    /// Ring: sound or flash.
    Bell {
        /// The window that rings.
        window: Option<WindowId>,
    },
    /// Subscribe to the window list, to notifications and to the lock state.
    /// The answer is [`Event::WindowList`](crate::Event), changes follow.
    /// Needs rights.
    WatchWindows,
    /// Raise, restore and focus a window of any client. Needs rights.
    ActivateWindow {
        /// The server's number for it.
        window: WindowHandle,
    },
    /// Minimise a window of any client. Needs rights.
    MinimiseWindow {
        /// The server's number for it.
        window: WindowHandle,
    },
    /// Ask a window of any client to close. Its owner gets
    /// [`Event::CloseRequested`](crate::Event). Needs rights.
    CloseWindow {
        /// The server's number for it.
        window: WindowHandle,
    },
    /// The user dismissed a notification. Needs rights.
    CloseNotification {
        /// As in [`Event::NotificationPosted`](crate::Event).
        id: u32,
    },
    /// Change theme, scale and so on. The server tells every client with
    /// [`Event::AppearanceChanged`](crate::Event). Needs rights.
    SetAppearance(Appearance),
    /// Lock or unlock the screen. Needs rights.
    SetLocked {
        /// True to lock.
        locked: bool,
    },
    /// Copy the screen into shared memory, one frame per request. The server
    /// writes the buffer and then sends
    /// [`Event::ScreenDamage`](crate::Event), and does not touch it again
    /// until the next `Capture`. The first request with a buffer is answered
    /// at once with the whole screen, later ones with the same buffer when
    /// something has changed. Needs rights.
    Capture(BufferSpec),
    /// Act as the user. Needs rights.
    Inject(Input),
    /// Change the keyboard layout of the system. Needs rights.
    SetKeyboardLayout {
        /// A name that
        /// [`Layout::from_name`](crate::keyboard::Layout::from_name) knows.
        name: String,
    },
    /// End the server, and with it the graphical session. Needs rights.
    Quit,
}

impl Request {
    /// The message type number, as in [`Event::Error`](crate::Event).
    pub fn kind(&self) -> u16 {
        match self {
            Request::Hello { .. } => kind::HELLO,
            Request::CreateWindow { .. } => kind::CREATE_WINDOW,
            Request::Attach { .. } => kind::ATTACH,
            Request::Commit { .. } => kind::COMMIT,
            Request::SetTitle { .. } => kind::SET_TITLE,
            Request::SetState { .. } => kind::SET_STATE,
            Request::Resize { .. } => kind::RESIZE,
            Request::Move { .. } => kind::MOVE,
            Request::StartMove { .. } => kind::START_MOVE,
            Request::StartResize { .. } => kind::START_RESIZE,
            Request::Raise { .. } => kind::RAISE,
            Request::Close { .. } => kind::CLOSE,
            Request::SetPointer { .. } => kind::SET_POINTER,
            Request::SetClipboard { .. } => kind::SET_CLIPBOARD,
            Request::RequestClipboard => kind::REQUEST_CLIPBOARD,
            Request::Notify(_) => kind::NOTIFY,
            Request::SetOpaqueRegion { .. } => kind::SET_OPAQUE_REGION,
            Request::SetReserved { .. } => kind::SET_RESERVED,
            Request::Bell { .. } => kind::BELL,
            Request::WatchWindows => kind::WATCH_WINDOWS,
            Request::ActivateWindow { .. } => kind::ACTIVATE_WINDOW,
            Request::MinimiseWindow { .. } => kind::MINIMISE_WINDOW,
            Request::CloseWindow { .. } => kind::CLOSE_WINDOW,
            Request::CloseNotification { .. } => kind::CLOSE_NOTIFICATION,
            Request::SetAppearance(_) => kind::SET_APPEARANCE,
            Request::SetLocked { .. } => kind::SET_LOCKED,
            Request::Capture(_) => kind::CAPTURE,
            Request::Inject(_) => kind::INJECT,
            Request::SetKeyboardLayout { .. } => kind::SET_KEYBOARD_LAYOUT,
            Request::Quit => kind::QUIT,
        }
    }

    /// The window the request is about. For the three requests of the window
    /// list it is a [`WindowHandle`], otherwise the client's own id.
    pub fn window(&self) -> Option<u32> {
        match *self {
            Request::CreateWindow { window, .. }
            | Request::Attach { window, .. }
            | Request::Commit { window, .. }
            | Request::SetTitle { window, .. }
            | Request::SetState { window, .. }
            | Request::Resize { window, .. }
            | Request::Move { window, .. }
            | Request::StartMove { window }
            | Request::StartResize { window, .. }
            | Request::Raise { window }
            | Request::Close { window }
            | Request::SetPointer { window, .. }
            | Request::SetOpaqueRegion { window, .. }
            | Request::SetReserved { window, .. }
            | Request::ActivateWindow { window }
            | Request::MinimiseWindow { window }
            | Request::CloseWindow { window } => Some(window),
            Request::Bell { window } => window,
            _ => None,
        }
    }

    /// Whether only the session user and root may send this.
    /// [`ClientConn::next_request`](crate::ClientConn::next_request) enforces
    /// it, the server does not have to.
    pub fn needs_rights(&self) -> bool {
        match self {
            Request::CreateWindow { spec, .. } => spec.kind.needs_rights(),
            Request::SetReserved { .. }
            | Request::WatchWindows
            | Request::ActivateWindow { .. }
            | Request::MinimiseWindow { .. }
            | Request::CloseWindow { .. }
            | Request::CloseNotification { .. }
            | Request::SetAppearance(_)
            | Request::SetLocked { .. }
            | Request::Capture(_)
            | Request::Inject(_)
            | Request::SetKeyboardLayout { .. }
            | Request::Quit => true,
            _ => false,
        }
    }

    /// Append the message to `out`. Values that the other side would refuse
    /// are refused here: `EMSGSIZE` for something too long, `EINVAL` for a
    /// bad number. `out` is unchanged then.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        let k = self.kind();
        let window = self.window().unwrap_or(0);
        let max = max_payload(k).ok_or(Errno::EINVAL)?;
        if (window_rule(k) == Window::Required && window == 0)
            || matches!(self, Request::Bell { window: Some(0) })
        {
            return Err(Errno::EINVAL);
        }
        wire::frame(out, k, window, max, |w| self.put(w))
    }

    fn put(&self, w: &mut Writer<'_>) -> Result<()> {
        match self {
            Request::Hello { version, app_id } => {
                if !valid_app_id(app_id) {
                    return Err(Errno::EINVAL);
                }
                w.u32(*version);
                w.string(app_id, MAX_APP_ID)?;
            }
            Request::CreateWindow { window, spec } => {
                if spec.kind.parent() == Some(*window) {
                    return Err(Errno::EINVAL);
                }
                spec.put(w)?;
            }
            Request::Attach { buffer, .. } => buffer.put(w)?,
            Request::Commit { serial, damage, .. } => {
                w.u32(*serial);
                w.rects(damage)?;
            }
            Request::SetTitle { title, .. } => w.text(title, MAX_TITLE)?,
            Request::SetState { state, .. } => state.put(w),
            Request::Resize { width, height, .. } => Size::new(*width, *height).put(w, 1)?,
            Request::Move { x, y, .. } => {
                w.i32(*x);
                w.i32(*y);
            }
            Request::StartMove { .. }
            | Request::Raise { .. }
            | Request::Close { .. }
            | Request::RequestClipboard
            | Request::Bell { .. }
            | Request::WatchWindows
            | Request::ActivateWindow { .. }
            | Request::MinimiseWindow { .. }
            | Request::CloseWindow { .. }
            | Request::Quit => {}
            Request::StartResize { edge, .. } => edge.put(w),
            Request::SetPointer { shape, .. } => shape.put(w),
            Request::SetClipboard { text } => w.string(text, MAX_CLIPBOARD)?,
            Request::Notify(n) => n.put(w)?,
            Request::SetOpaqueRegion { rects, .. } => w.rects(rects)?,
            Request::SetReserved { edge, size, .. } => {
                if *size > MAX_SIDE {
                    return Err(Errno::EINVAL);
                }
                edge.put(w);
                w.u32(*size);
            }
            Request::CloseNotification { id } => w.u32(*id),
            Request::SetAppearance(a) => a.put(w)?,
            Request::SetLocked { locked } => w.bool(*locked),
            Request::Capture(buffer) => buffer.put(w)?,
            Request::Inject(input) => input.put(w)?,
            Request::SetKeyboardLayout { name } => w.string(name, MAX_NAME)?,
        }
        Ok(())
    }

    /// Read one message, header included. Anything that is not exactly one
    /// well formed request is `EPROTO`.
    pub fn decode(message: &[u8]) -> Result<Request> {
        let (header, payload) = wire::split(message)?;
        let k = header.kind;
        let max = max_payload(k).ok_or(Errno::EPROTO)?;
        let window = header.window;
        match window_rule(k) {
            Window::Required if window == 0 => return Err(Errno::EPROTO),
            Window::Unused if window != 0 => return Err(Errno::EPROTO),
            _ => {}
        }
        if payload.len() > max {
            return Err(Errno::EPROTO);
        }
        let mut r = Reader::new(payload);
        let request = match k {
            kind::HELLO => {
                let version = r.u32()?;
                let app_id = r.string(MAX_APP_ID)?;
                if !valid_app_id(&app_id) {
                    return Err(Errno::EPROTO);
                }
                Request::Hello { version, app_id }
            }
            kind::CREATE_WINDOW => {
                let spec = WindowSpec::get(&mut r)?;
                if spec.kind.parent() == Some(window) {
                    return Err(Errno::EPROTO);
                }
                Request::CreateWindow { window, spec }
            }
            kind::ATTACH => Request::Attach {
                window,
                buffer: BufferSpec::get(&mut r)?,
            },
            kind::COMMIT => Request::Commit {
                window,
                serial: r.u32()?,
                damage: r.rects()?,
            },
            kind::SET_TITLE => Request::SetTitle {
                window,
                title: r.string(MAX_TITLE)?,
            },
            kind::SET_STATE => Request::SetState {
                window,
                state: StateRequest::get(&mut r)?,
            },
            kind::RESIZE => {
                let size = Size::get(&mut r, 1)?;
                Request::Resize {
                    window,
                    width: size.width,
                    height: size.height,
                }
            }
            kind::MOVE => Request::Move {
                window,
                x: r.i32()?,
                y: r.i32()?,
            },
            kind::START_MOVE => Request::StartMove { window },
            kind::START_RESIZE => Request::StartResize {
                window,
                edge: ResizeEdge::get(&mut r)?,
            },
            kind::RAISE => Request::Raise { window },
            kind::CLOSE => Request::Close { window },
            kind::SET_POINTER => Request::SetPointer {
                window,
                shape: PointerShape::get(&mut r)?,
            },
            kind::SET_CLIPBOARD => Request::SetClipboard {
                text: r.string(MAX_CLIPBOARD)?,
            },
            kind::REQUEST_CLIPBOARD => Request::RequestClipboard,
            kind::NOTIFY => Request::Notify(Notification::get(&mut r)?),
            kind::SET_OPAQUE_REGION => Request::SetOpaqueRegion {
                window,
                rects: r.rects()?,
            },
            kind::SET_RESERVED => {
                let edge = ScreenEdge::get(&mut r)?;
                let size = r.u32()?;
                if size > MAX_SIDE {
                    return Err(Errno::EPROTO);
                }
                Request::SetReserved { window, edge, size }
            }
            kind::BELL => Request::Bell {
                window: (window != 0).then_some(window),
            },
            kind::WATCH_WINDOWS => Request::WatchWindows,
            kind::ACTIVATE_WINDOW => Request::ActivateWindow { window },
            kind::MINIMISE_WINDOW => Request::MinimiseWindow { window },
            kind::CLOSE_WINDOW => Request::CloseWindow { window },
            kind::CLOSE_NOTIFICATION => Request::CloseNotification { id: r.u32()? },
            kind::SET_APPEARANCE => Request::SetAppearance(Appearance::get(&mut r)?),
            kind::SET_LOCKED => Request::SetLocked { locked: r.bool()? },
            kind::CAPTURE => Request::Capture(BufferSpec::get(&mut r)?),
            kind::INJECT => Request::Inject(Input::get(&mut r)?),
            kind::SET_KEYBOARD_LAYOUT => Request::SetKeyboardLayout {
                name: r.string(MAX_NAME)?,
            },
            kind::QUIT => Request::Quit,
            _ => return Err(Errno::EPROTO),
        };
        r.finish()?;
        Ok(request)
    }
}

/// Application ids end up in window lists and logs.
fn valid_app_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_APP_ID && !id.chars().any(char::is_control)
}
