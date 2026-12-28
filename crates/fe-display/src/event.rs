//! What the server tells a client.

use fe_ulib::abi::input::{KEY_ENTER, KEY_TAB};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, Result};

use crate::types::*;
use crate::wire::{self, Reader, Writer};
use crate::{MAX_APP_ID, MAX_CLIPBOARD, MAX_ERROR_TEXT, MAX_KEY_TEXT, MAX_NAME, MAX_WINDOWS, Rect};

/// The numbers of the message types.
mod kind {
    pub const WELCOME: u16 = 0x8001;
    pub const CONFIGURE: u16 = 0x8002;
    pub const FRAME_DONE: u16 = 0x8003;
    pub const FOCUS: u16 = 0x8004;
    pub const POINTER_ENTER: u16 = 0x8005;
    pub const POINTER_MOTION: u16 = 0x8006;
    pub const POINTER_LEAVE: u16 = 0x8007;
    pub const BUTTON: u16 = 0x8008;
    pub const WHEEL: u16 = 0x8009;
    pub const KEY: u16 = 0x800A;
    pub const CLOSE_REQUESTED: u16 = 0x800B;
    pub const POPUP_DISMISSED: u16 = 0x800C;
    pub const APPEARANCE_CHANGED: u16 = 0x800D;
    pub const SCREEN_CHANGED: u16 = 0x800E;
    pub const KEYBOARD_CHANGED: u16 = 0x800F;
    pub const CLIPBOARD: u16 = 0x8010;
    pub const WINDOW_LIST: u16 = 0x8011;
    pub const WINDOW_CHANGED: u16 = 0x8012;
    pub const WINDOW_REMOVED: u16 = 0x8013;
    pub const NOTIFICATION_POSTED: u16 = 0x8014;
    pub const NOTIFICATION_CLOSED: u16 = 0x8015;
    pub const LOCKED_CHANGED: u16 = 0x8016;
    pub const SCREEN_DAMAGE: u16 = 0x8017;
    pub const ERROR: u16 = 0x8018;
}

/// The largest payload of every event but the clipboard and the window list.
const SMALL: usize = 8 * 1024;
const LIST: usize = 256 * 1024;

/// The payload limit of an event type, `None` for unknown ones.
pub(crate) fn max_payload(k: u16) -> Option<usize> {
    match k {
        kind::CLIPBOARD => Some(MAX_CLIPBOARD + 4),
        kind::WINDOW_LIST => Some(LIST),
        kind::WELCOME..=kind::ERROR => Some(SMALL),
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
        kind::CONFIGURE..=kind::POPUP_DISMISSED | kind::WINDOW_CHANGED | kind::WINDOW_REMOVED => {
            Window::Required
        }
        kind::ERROR => Window::Optional,
        _ => Window::Unused,
    }
}

/// The server's answer to [`Request::Hello`](crate::Request).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Welcome {
    /// The protocol version of the server.
    pub version: u32,
    /// The screen, in pixels.
    pub screen: Size,
    /// How things look, with the interface scale.
    pub appearance: Appearance,
    /// Name of the keyboard layout in use.
    pub keyboard: String,
}

/// A message from the server to a client. Positions are pixels of the window's
/// content, counted from its upper left corner.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Event {
    /// The first message of a connection.
    Welcome(Welcome),
    /// The size and state of a window. Sent after it was created and whenever
    /// either changes. The client should draw at this size from now on.
    Configure {
        /// The window.
        window: WindowId,
        /// Content width, never 0.
        width: u32,
        /// Content height, never 0.
        height: u32,
        /// Maximised, full screen and so on.
        state: WindowState,
    },
    /// A committed frame has been copied, the buffer belongs to the client
    /// again.
    FrameDone {
        /// The window.
        window: WindowId,
        /// The serial of the commit.
        serial: u32,
    },
    /// The window got or lost the keyboard.
    Focus {
        /// The window.
        window: WindowId,
        /// True when it has it now.
        focused: bool,
    },
    /// The pointer came over the window.
    PointerEnter {
        /// The window.
        window: WindowId,
        /// Pixels from the left edge.
        x: i32,
        /// Pixels from the upper edge.
        y: i32,
    },
    /// The pointer moved. While a button is held the positions may lie outside
    /// the window.
    PointerMotion {
        /// The window.
        window: WindowId,
        /// Pixels from the left edge.
        x: i32,
        /// Pixels from the upper edge.
        y: i32,
    },
    /// The pointer left the window.
    PointerLeave {
        /// The window.
        window: WindowId,
    },
    /// A pointer button.
    Button {
        /// The window.
        window: WindowId,
        /// Pixels from the left edge.
        x: i32,
        /// Pixels from the upper edge.
        y: i32,
        /// A `BTN_` code of `fe_abi::input`.
        button: u16,
        /// Down or up.
        pressed: bool,
        /// 1 for a single click, 2 for the second of a double click and so on.
        clicks: u8,
        /// Keys held at the time.
        modifiers: Modifiers,
    },
    /// The wheel or a two finger scroll, in steps of which 120 make one notch.
    Wheel {
        /// The window.
        window: WindowId,
        /// Pixels from the left edge.
        x: i32,
        /// Pixels from the upper edge.
        y: i32,
        /// Positive to the right.
        dx: i32,
        /// Positive away from the user, which scrolls up, as in evdev.
        dy: i32,
        /// Keys held at the time.
        modifiers: Modifiers,
    },
    /// A key, to the window with the keyboard.
    Key {
        /// The window.
        window: WindowId,
        /// A `KEY_` code of `fe_abi::input`, 0 for text that no key produced.
        /// For the keypad see
        /// [`navigation_code`](crate::keyboard::navigation_code).
        code: u16,
        /// Down, up or repeating.
        action: KeyAction,
        /// Keys held and locks on.
        modifiers: Modifiers,
        /// The character printed on the key, without Shift, for shortcuts:
        /// `c` for Ctrl+C on every Latin layout. `None` for keys such as
        /// Enter or the arrows.
        symbol: Option<char>,
        /// What the key types, to be inserted as it is. Empty when the key
        /// types nothing: releases, Enter, Tab, arrows, and everything with
        /// Control, Alt or Super. At most [`MAX_KEY_TEXT`] bytes.
        text: String,
    },
    /// The user wants to close the window. The client answers with
    /// [`Request::Close`](crate::Request), perhaps after asking.
    CloseRequested {
        /// The window.
        window: WindowId,
    },
    /// The user clicked outside a popup or pressed Escape. The client closes
    /// it.
    PopupDismissed {
        /// The popup.
        window: WindowId,
    },
    /// Theme, scale or another part of the appearance changed.
    AppearanceChanged(Appearance),
    /// The screen has another size.
    ScreenChanged {
        /// The new size.
        screen: Size,
    },
    /// The keyboard layout changed.
    KeyboardChanged {
        /// Its name, see [`Layout`](crate::keyboard::Layout).
        layout: String,
    },
    /// The answer to [`Request::RequestClipboard`](crate::Request).
    Clipboard {
        /// Empty when there is nothing.
        text: String,
    },
    /// All windows, in answer to
    /// [`Request::WatchWindows`](crate::Request).
    WindowList {
        /// At most [`MAX_WINDOWS`].
        windows: Vec<WindowInfo>,
    },
    /// A window appeared or changed. Only for watchers.
    WindowChanged(WindowInfo),
    /// A window went away. Only for watchers.
    WindowRemoved {
        /// The server's number for it.
        window: WindowHandle,
    },
    /// Somebody sent a notification. Only for watchers.
    NotificationPosted {
        /// Number of the notification.
        id: u32,
        /// Who sent it.
        app_id: String,
        /// What it says.
        notification: Notification,
    },
    /// A notification was closed. Only for watchers.
    NotificationClosed {
        /// Number of the notification.
        id: u32,
    },
    /// The screen was locked or unlocked. Only for watchers.
    LockedChanged {
        /// True when locked.
        locked: bool,
    },
    /// The capture buffer holds a new frame, see
    /// [`Request::Capture`](crate::Request).
    ScreenDamage {
        /// What changed since the last one, in buffer pixels. At most
        /// [`MAX_RECTS`](crate::MAX_RECTS).
        rects: Vec<Rect>,
    },
    /// The server refused a request.
    Error {
        /// The window of the request.
        window: Option<u32>,
        /// Why.
        code: ErrorCode,
        /// The type of the request, see
        /// [`Request::kind`](crate::Request::kind), 0 if it could not be told.
        request: u16,
        /// For the log. Longer than [`MAX_ERROR_TEXT`] bytes is cut.
        message: String,
    },
}

impl Event {
    /// The key events that bring text which no key produced, as
    /// [`Input::Text`](crate::Input) does, to a window. The text is cut into
    /// pieces that fit, line breaks and tabs become presses of Enter and Tab,
    /// and other control characters are dropped.
    pub fn typed_text(window: WindowId, text: &str, modifiers: Modifiers) -> Vec<Event> {
        let key = |code, action, text: &str| Event::Key {
            window,
            code,
            action,
            modifiers,
            symbol: None,
            text: text.to_owned(),
        };
        let mut events = Vec::new();
        let mut piece = String::new();
        for c in text.chars() {
            let code = match c {
                '\n' => Some(KEY_ENTER),
                '\t' => Some(KEY_TAB),
                _ => None,
            };
            let full = piece.len() + c.len_utf8() > MAX_KEY_TEXT;
            if (code.is_some() || full) && !piece.is_empty() {
                events.push(key(0, KeyAction::Pressed, &piece));
                piece.clear();
            }
            match code {
                Some(code) => {
                    events.push(key(code, KeyAction::Pressed, ""));
                    events.push(key(code, KeyAction::Released, ""));
                }
                None if !c.is_control() => piece.push(c),
                None => {}
            }
        }
        if !piece.is_empty() {
            events.push(key(0, KeyAction::Pressed, &piece));
        }
        events
    }

    fn kind(&self) -> u16 {
        match self {
            Event::Welcome(_) => kind::WELCOME,
            Event::Configure { .. } => kind::CONFIGURE,
            Event::FrameDone { .. } => kind::FRAME_DONE,
            Event::Focus { .. } => kind::FOCUS,
            Event::PointerEnter { .. } => kind::POINTER_ENTER,
            Event::PointerMotion { .. } => kind::POINTER_MOTION,
            Event::PointerLeave { .. } => kind::POINTER_LEAVE,
            Event::Button { .. } => kind::BUTTON,
            Event::Wheel { .. } => kind::WHEEL,
            Event::Key { .. } => kind::KEY,
            Event::CloseRequested { .. } => kind::CLOSE_REQUESTED,
            Event::PopupDismissed { .. } => kind::POPUP_DISMISSED,
            Event::AppearanceChanged(_) => kind::APPEARANCE_CHANGED,
            Event::ScreenChanged { .. } => kind::SCREEN_CHANGED,
            Event::KeyboardChanged { .. } => kind::KEYBOARD_CHANGED,
            Event::Clipboard { .. } => kind::CLIPBOARD,
            Event::WindowList { .. } => kind::WINDOW_LIST,
            Event::WindowChanged(_) => kind::WINDOW_CHANGED,
            Event::WindowRemoved { .. } => kind::WINDOW_REMOVED,
            Event::NotificationPosted { .. } => kind::NOTIFICATION_POSTED,
            Event::NotificationClosed { .. } => kind::NOTIFICATION_CLOSED,
            Event::LockedChanged { .. } => kind::LOCKED_CHANGED,
            Event::ScreenDamage { .. } => kind::SCREEN_DAMAGE,
            Event::Error { .. } => kind::ERROR,
        }
    }

    /// The window the event is for. [`Event::WindowChanged`] and
    /// [`Event::WindowRemoved`] give the server's [`WindowHandle`], not one of
    /// the receiver's windows, so test for them before dispatching by id.
    pub fn window(&self) -> Option<u32> {
        match *self {
            Event::Configure { window, .. }
            | Event::FrameDone { window, .. }
            | Event::Focus { window, .. }
            | Event::PointerEnter { window, .. }
            | Event::PointerMotion { window, .. }
            | Event::PointerLeave { window }
            | Event::Button { window, .. }
            | Event::Wheel { window, .. }
            | Event::Key { window, .. }
            | Event::CloseRequested { window }
            | Event::PopupDismissed { window }
            | Event::WindowRemoved { window } => Some(window),
            Event::WindowChanged(ref info) => Some(info.window),
            Event::Error { window, .. } => window,
            _ => None,
        }
    }

    /// Append the message to `out`. `EMSGSIZE` for something too long and
    /// `EINVAL` for a bad number, `out` is unchanged then.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        let k = self.kind();
        let window = self.window().unwrap_or(0);
        let max = max_payload(k).ok_or(Errno::EINVAL)?;
        if (window_rule(k) == Window::Required && window == 0)
            || matches!(
                self,
                Event::Error {
                    window: Some(0),
                    ..
                }
            )
        {
            return Err(Errno::EINVAL);
        }
        wire::frame(out, k, window, max, |w| self.put(w))
    }

    fn put(&self, w: &mut Writer<'_>) -> Result<()> {
        match self {
            Event::Welcome(welcome) => {
                w.u32(welcome.version);
                welcome.screen.put(w, 1)?;
                welcome.appearance.put(w)?;
                w.string(&welcome.keyboard, MAX_NAME)?;
            }
            Event::Configure {
                width,
                height,
                state,
                ..
            } => {
                Size::new(*width, *height).put(w, 1)?;
                state.put(w);
            }
            Event::FrameDone { serial, .. } => w.u32(*serial),
            Event::Focus { focused, .. } => w.bool(*focused),
            Event::PointerEnter { x, y, .. } | Event::PointerMotion { x, y, .. } => {
                w.i32(*x);
                w.i32(*y);
            }
            Event::PointerLeave { .. }
            | Event::CloseRequested { .. }
            | Event::PopupDismissed { .. }
            | Event::WindowRemoved { .. } => {}
            Event::Button {
                x,
                y,
                button,
                pressed,
                clicks,
                modifiers,
                ..
            } => {
                w.i32(*x);
                w.i32(*y);
                w.u16(*button);
                w.bool(*pressed);
                w.u8(*clicks);
                modifiers.put(w);
            }
            Event::Wheel {
                x,
                y,
                dx,
                dy,
                modifiers,
                ..
            } => {
                for v in [x, y, dx, dy] {
                    w.i32(*v);
                }
                modifiers.put(w);
            }
            Event::Key {
                code,
                action,
                modifiers,
                symbol,
                text,
                ..
            } => {
                if *symbol == Some('\0') {
                    return Err(Errno::EINVAL);
                }
                w.u16(*code);
                action.put(w);
                modifiers.put(w);
                w.u32(symbol.map_or(0, u32::from));
                w.string(text, MAX_KEY_TEXT)?;
            }
            Event::AppearanceChanged(a) => a.put(w)?,
            Event::ScreenChanged { screen } => screen.put(w, 1)?,
            Event::KeyboardChanged { layout } => w.string(layout, MAX_NAME)?,
            Event::Clipboard { text } => w.string(text, MAX_CLIPBOARD)?,
            Event::WindowList { windows } => {
                w.count(windows.len(), MAX_WINDOWS)?;
                for info in windows {
                    info.put(w)?;
                }
            }
            Event::WindowChanged(info) => info.put(w)?,
            Event::NotificationPosted {
                id,
                app_id,
                notification,
            } => {
                w.u32(*id);
                w.string(app_id, MAX_APP_ID)?;
                notification.put(w)?;
            }
            Event::NotificationClosed { id } => w.u32(*id),
            Event::LockedChanged { locked } => w.bool(*locked),
            Event::ScreenDamage { rects } => w.rects(rects)?,
            Event::Error {
                code,
                request,
                message,
                ..
            } => {
                code.put(w);
                w.u16(*request);
                w.text(message, MAX_ERROR_TEXT)?;
            }
        }
        Ok(())
    }

    /// Read one message, header included. Anything that is not exactly one
    /// well formed event is `EPROTO`.
    pub fn decode(message: &[u8]) -> Result<Event> {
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
        let event = match k {
            kind::WELCOME => Event::Welcome(Welcome {
                version: r.u32()?,
                screen: Size::get(&mut r, 1)?,
                appearance: Appearance::get(&mut r)?,
                keyboard: r.string(MAX_NAME)?,
            }),
            kind::CONFIGURE => {
                let size = Size::get(&mut r, 1)?;
                Event::Configure {
                    window,
                    width: size.width,
                    height: size.height,
                    state: WindowState::get(&mut r)?,
                }
            }
            kind::FRAME_DONE => Event::FrameDone {
                window,
                serial: r.u32()?,
            },
            kind::FOCUS => Event::Focus {
                window,
                focused: r.bool()?,
            },
            kind::POINTER_ENTER => Event::PointerEnter {
                window,
                x: r.i32()?,
                y: r.i32()?,
            },
            kind::POINTER_MOTION => Event::PointerMotion {
                window,
                x: r.i32()?,
                y: r.i32()?,
            },
            kind::POINTER_LEAVE => Event::PointerLeave { window },
            kind::BUTTON => Event::Button {
                window,
                x: r.i32()?,
                y: r.i32()?,
                button: r.u16()?,
                pressed: r.bool()?,
                clicks: r.u8()?,
                modifiers: Modifiers::get(&mut r)?,
            },
            kind::WHEEL => Event::Wheel {
                window,
                x: r.i32()?,
                y: r.i32()?,
                dx: r.i32()?,
                dy: r.i32()?,
                modifiers: Modifiers::get(&mut r)?,
            },
            kind::KEY => {
                let code = r.u16()?;
                let action = KeyAction::get(&mut r)?;
                let modifiers = Modifiers::get(&mut r)?;
                let symbol = match r.u32()? {
                    0 => None,
                    v => Some(char::from_u32(v).ok_or(Errno::EPROTO)?),
                };
                Event::Key {
                    window,
                    code,
                    action,
                    modifiers,
                    symbol,
                    text: r.string(MAX_KEY_TEXT)?,
                }
            }
            kind::CLOSE_REQUESTED => Event::CloseRequested { window },
            kind::POPUP_DISMISSED => Event::PopupDismissed { window },
            kind::APPEARANCE_CHANGED => Event::AppearanceChanged(Appearance::get(&mut r)?),
            kind::SCREEN_CHANGED => Event::ScreenChanged {
                screen: Size::get(&mut r, 1)?,
            },
            kind::KEYBOARD_CHANGED => Event::KeyboardChanged {
                layout: r.string(MAX_NAME)?,
            },
            kind::CLIPBOARD => Event::Clipboard {
                text: r.string(MAX_CLIPBOARD)?,
            },
            kind::WINDOW_LIST => {
                let n = r.count(MAX_WINDOWS, WindowInfo::MIN_BYTES)?;
                let mut windows = Vec::with_capacity(n);
                for _ in 0..n {
                    windows.push(WindowInfo::get(&mut r)?);
                }
                Event::WindowList { windows }
            }
            kind::WINDOW_CHANGED => {
                let info = WindowInfo::get(&mut r)?;
                if info.window != window {
                    return Err(Errno::EPROTO);
                }
                Event::WindowChanged(info)
            }
            kind::WINDOW_REMOVED => Event::WindowRemoved { window },
            kind::NOTIFICATION_POSTED => Event::NotificationPosted {
                id: r.u32()?,
                app_id: r.string(MAX_APP_ID)?,
                notification: Notification::get(&mut r)?,
            },
            kind::NOTIFICATION_CLOSED => Event::NotificationClosed { id: r.u32()? },
            kind::LOCKED_CHANGED => Event::LockedChanged { locked: r.bool()? },
            kind::SCREEN_DAMAGE => Event::ScreenDamage { rects: r.rects()? },
            kind::ERROR => Event::Error {
                window: (window != 0).then_some(window),
                code: ErrorCode::get(&mut r)?,
                request: r.u16()?,
                message: r.string(MAX_ERROR_TEXT)?,
            },
            _ => return Err(Errno::EPROTO),
        };
        r.finish()?;
        Ok(event)
    }
}
