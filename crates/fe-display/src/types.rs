//! The values that requests and events carry.

use fe_ulib::prelude::*;
use fe_ulib::{Errno, Result};

use crate::wire::{Reader, Writer};
use crate::{MAX_APP_ID, MAX_BODY, MAX_ICON, MAX_NAME, MAX_PATH, MAX_SIDE, MAX_TITLE};

/// A window, as its client numbers it. Never 0.
pub type WindowId = u32;

/// A window as the server numbers it, across all clients. It is what
/// [`WindowInfo`] carries and what [`ActivateWindow`](crate::Request) takes.
/// Never 0. It has nothing to do with the [`WindowId`] the owner chose.
pub type WindowHandle = u32;

/// A plain enum that travels as one byte.
macro_rules! wire_enum {
    (
        $(#[$doc:meta])*
        $name:ident { $($(#[$item_doc:meta])* $item:ident = $value:literal,)* }
    ) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(u8)]
        pub enum $name {
            $($(#[$item_doc])* $item = $value,)*
        }

        impl $name {
            /// Every value.
            pub const ALL: &'static [$name] = &[$($name::$item,)*];

            pub(crate) fn put(self, w: &mut Writer<'_>) {
                w.u8(self as u8);
            }

            pub(crate) fn get(r: &mut Reader<'_>) -> Result<$name> {
                match r.u8()? {
                    $($value => Ok($name::$item),)*
                    _ => Err(Errno::EPROTO),
                }
            }
        }
    };
}

wire_enum! {
    /// A change of the window state that a client asks for.
    StateRequest {
        /// Fill the screen apart from reserved space.
        Maximize = 0,
        /// Back to the normal size, from maximised, minimised or full screen.
        Restore = 1,
        /// Hide the window until it is activated again.
        Minimize = 2,
        /// Cover the whole screen, without decorations.
        Fullscreen = 3,
    }
}

wire_enum! {
    /// Which edge or corner an interactive resize drags.
    ResizeEdge {
        /// Upper edge.
        Top = 0,
        /// Lower edge.
        Bottom = 1,
        /// Left edge.
        Left = 2,
        /// Right edge.
        Right = 3,
        /// Upper left corner.
        TopLeft = 4,
        /// Upper right corner.
        TopRight = 5,
        /// Lower left corner.
        BottomLeft = 6,
        /// Lower right corner.
        BottomRight = 7,
    }
}

wire_enum! {
    /// The look of the pointer over a window.
    PointerShape {
        /// The normal arrow.
        Arrow = 0,
        /// The I beam over text.
        Text = 1,
        /// A hand, over links.
        Hand = 2,
        /// Busy, input is not taken.
        Wait = 3,
        /// Busy, but input is taken.
        Progress = 4,
        /// Precise selection.
        Crosshair = 5,
        /// Moving something.
        Move = 6,
        /// Resizing to the left or right.
        ResizeHorizontal = 7,
        /// Resizing up or down.
        ResizeVertical = 8,
        /// Resizing along the diagonal from upper left to lower right.
        ResizeNwSe = 9,
        /// Resizing along the diagonal from upper right to lower left.
        ResizeNeSw = 10,
        /// The action is not possible here.
        NotAllowed = 11,
        /// Something can be grabbed.
        Grab = 12,
        /// Something is being dragged.
        Grabbing = 13,
        /// No pointer at all.
        Hidden = 14,
    }
}

wire_enum! {
    /// A side of the screen.
    ScreenEdge {
        /// Upper side.
        Top = 0,
        /// Lower side.
        Bottom = 1,
        /// Left side.
        Left = 2,
        /// Right side.
        Right = 3,
    }
}

wire_enum! {
    /// How much a notification matters.
    Urgency {
        /// Can wait, shown quietly.
        Low = 0,
        /// The usual case.
        Normal = 1,
        /// Stays until dismissed.
        Critical = 2,
    }
}

wire_enum! {
    /// What happened to a key. The numbers are those of evdev.
    KeyAction {
        /// The key went up.
        Released = 0,
        /// The key went down.
        Pressed = 1,
        /// The key is held and repeats.
        Repeated = 2,
    }
}

wire_enum! {
    /// Why the server refused something.
    ErrorCode {
        /// A message was malformed or came at the wrong time. The connection
        /// is closed.
        Protocol = 0,
        /// The server does not speak this protocol version.
        Version = 1,
        /// The request needs rights the client does not have.
        PermissionDenied = 2,
        /// No such window, or an id that is already in use.
        BadWindow = 3,
        /// Shared memory that cannot be opened or is too small.
        BadBuffer = 4,
        /// Too many windows, notifications or the like.
        Limit = 5,
        /// Something else is in the way, for example the screen is locked.
        Busy = 6,
        /// The server cannot do this.
        NotSupported = 7,
        /// Anything else, see the message.
        Failed = 8,
    }
}

impl ErrorCode {
    /// The error number that says the same.
    pub fn errno(self) -> Errno {
        match self {
            ErrorCode::Protocol => Errno::EPROTO,
            ErrorCode::Version => Errno::EPROTONOSUPPORT,
            ErrorCode::PermissionDenied => Errno::EACCES,
            ErrorCode::BadWindow => Errno::EBADF,
            ErrorCode::BadBuffer => Errno::EINVAL,
            ErrorCode::Limit => Errno::ENOSPC,
            ErrorCode::Busy => Errno::EBUSY,
            ErrorCode::NotSupported => Errno::EOPNOTSUPP,
            ErrorCode::Failed => Errno::EIO,
        }
    }
}

/// The state of the modifier and lock keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Modifiers {
    /// Either Shift key.
    pub shift: bool,
    /// Either Control key.
    pub ctrl: bool,
    /// Alt. The right Alt key counts here only on layouts without AltGr.
    pub alt: bool,
    /// The right Alt key on layouts that use it to type more characters.
    pub altgr: bool,
    /// The key with the logo, also called Super or Meta.
    pub meta: bool,
    /// Caps lock is on.
    pub caps_lock: bool,
    /// Num lock is on.
    pub num_lock: bool,
}

impl Modifiers {
    /// No key held, no lock on.
    pub const NONE: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        altgr: false,
        meta: false,
        caps_lock: false,
        num_lock: false,
    };

    /// True while a key is held that turns typing into a command: Control, Alt
    /// or Super.
    pub fn command(self) -> bool {
        self.ctrl || self.alt || self.meta
    }

    pub(crate) fn put(self, w: &mut Writer<'_>) {
        let bits = [
            self.shift,
            self.ctrl,
            self.alt,
            self.altgr,
            self.meta,
            self.caps_lock,
            self.num_lock,
        ];
        w.u8(bits
            .iter()
            .enumerate()
            .fold(0, |v, (i, &on)| v | u8::from(on) << i));
    }

    pub(crate) fn get(r: &mut Reader<'_>) -> Result<Modifiers> {
        let v = r.u8()?;
        if v & 0x80 != 0 {
            return Err(Errno::EPROTO);
        }
        let on = |i: u8| v & (1 << i) != 0;
        Ok(Modifiers {
            shift: on(0),
            ctrl: on(1),
            alt: on(2),
            altgr: on(3),
            meta: on(4),
            caps_lock: on(5),
            num_lock: on(6),
        })
    }
}

/// How a window is shown at the moment.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct WindowState {
    /// Fills the screen apart from reserved space.
    pub maximized: bool,
    /// Hidden.
    pub minimized: bool,
    /// Covers the whole screen.
    pub fullscreen: bool,
    /// The user is dragging an edge, more sizes will follow.
    pub resizing: bool,
}

impl WindowState {
    pub(crate) fn put(self, w: &mut Writer<'_>) {
        w.u8(u8::from(self.maximized)
            | u8::from(self.minimized) << 1
            | u8::from(self.fullscreen) << 2
            | u8::from(self.resizing) << 3);
    }

    pub(crate) fn get(r: &mut Reader<'_>) -> Result<WindowState> {
        let v = r.u8()?;
        if v & !0x0F != 0 {
            return Err(Errno::EPROTO);
        }
        Ok(WindowState {
            maximized: v & 1 != 0,
            minimized: v & 2 != 0,
            fullscreen: v & 4 != 0,
            resizing: v & 8 != 0,
        })
    }
}

/// A width and a height in pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Size {
    /// Pixels from left to right.
    pub width: u32,
    /// Lines.
    pub height: u32,
}

impl Size {
    /// A size of `width` by `height`.
    pub const fn new(width: u32, height: u32) -> Size {
        Size { width, height }
    }

    /// Both sides between `min` and [`MAX_SIDE`].
    fn check(self, min: u32) -> Result<()> {
        let ok = |v| (min..=MAX_SIDE).contains(&v);
        if ok(self.width) && ok(self.height) {
            Ok(())
        } else {
            Err(Errno::EINVAL)
        }
    }

    pub(crate) fn put(self, w: &mut Writer<'_>, min: u32) -> Result<()> {
        self.check(min)?;
        w.u32(self.width);
        w.u32(self.height);
        Ok(())
    }

    pub(crate) fn get(r: &mut Reader<'_>, min: u32) -> Result<Size> {
        let s = Size::new(r.u32()?, r.u32()?);
        s.check(min).map_err(|_| Errno::EPROTO)?;
        Ok(s)
    }
}

/// What a window is for. The server places, decorates and stacks it
/// accordingly.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WindowKind {
    /// An application window with a title bar.
    #[default]
    Normal,
    /// Stays above its parent, a window of the same client.
    Dialog {
        /// The window this belongs to.
        parent: WindowId,
    },
    /// A menu or tooltip without decorations. `x` and `y` place its upper left
    /// corner relative to the upper left corner of the parent's content. A
    /// click outside sends [`PopupDismissed`](crate::Event).
    Popup {
        /// The window this belongs to.
        parent: WindowId,
        /// Pixels to the right of the parent's left edge.
        x: i32,
        /// Pixels below the parent's upper edge.
        y: i32,
    },
    /// Behind everything else, covering the screen. Needs rights.
    Desktop,
    /// A panel above normal windows, see
    /// [`SetReserved`](crate::Request). Needs rights.
    Bar,
    /// Above normal windows and the bar, such as a launcher. Needs rights.
    Overlay,
    /// Covers everything while the screen is locked. Needs rights.
    LockScreen,
    /// A notification bubble. Needs rights.
    Notification,
}

impl WindowKind {
    /// Parent window for dialogs and popups.
    pub(crate) fn parent(self) -> Option<WindowId> {
        match self {
            WindowKind::Dialog { parent } | WindowKind::Popup { parent, .. } => Some(parent),
            _ => None,
        }
    }

    /// Whether only the session user and root may create such a window.
    pub fn needs_rights(self) -> bool {
        matches!(
            self,
            WindowKind::Desktop
                | WindowKind::Bar
                | WindowKind::Overlay
                | WindowKind::LockScreen
                | WindowKind::Notification
        )
    }

    fn put(self, w: &mut Writer<'_>) -> Result<()> {
        match self {
            WindowKind::Normal => w.u8(0),
            WindowKind::Dialog { parent } => {
                w.u8(1);
                put_window(w, parent)?;
            }
            WindowKind::Popup { parent, x, y } => {
                w.u8(2);
                put_window(w, parent)?;
                w.i32(x);
                w.i32(y);
            }
            WindowKind::Desktop => w.u8(3),
            WindowKind::Bar => w.u8(4),
            WindowKind::Overlay => w.u8(5),
            WindowKind::LockScreen => w.u8(6),
            WindowKind::Notification => w.u8(7),
        }
        Ok(())
    }

    fn get(r: &mut Reader<'_>) -> Result<WindowKind> {
        Ok(match r.u8()? {
            0 => WindowKind::Normal,
            1 => WindowKind::Dialog {
                parent: get_window(r)?,
            },
            2 => WindowKind::Popup {
                parent: get_window(r)?,
                x: r.i32()?,
                y: r.i32()?,
            },
            3 => WindowKind::Desktop,
            4 => WindowKind::Bar,
            5 => WindowKind::Overlay,
            6 => WindowKind::LockScreen,
            7 => WindowKind::Notification,
            _ => return Err(Errno::EPROTO),
        })
    }
}

/// A window id inside a payload, which may not be 0.
fn put_window(w: &mut Writer<'_>, window: u32) -> Result<()> {
    if window == 0 {
        return Err(Errno::EINVAL);
    }
    w.u32(window);
    Ok(())
}

fn get_window(r: &mut Reader<'_>) -> Result<u32> {
    match r.u32()? {
        0 => Err(Errno::EPROTO),
        v => Ok(v),
    }
}

/// Everything about a new window.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct WindowSpec {
    /// The content size the client would like, without decorations.
    pub size: Size,
    /// The smallest useful size. A side of 0 means no limit.
    pub min_size: Size,
    /// The largest useful size. A side of 0 means no limit.
    pub max_size: Size,
    /// Shown in the title bar and the window list.
    pub title: String,
    /// Name of an icon, may be empty.
    pub icon: String,
    /// What the window is for.
    pub kind: WindowKind,
}

impl WindowSpec {
    /// A window of the given kind and size, without limits and without icon.
    pub fn new(kind: WindowKind, width: u32, height: u32, title: &str) -> WindowSpec {
        WindowSpec {
            size: Size::new(width, height),
            title: title.to_owned(),
            kind,
            ..WindowSpec::default()
        }
    }

    fn valid_bounds(&self) -> bool {
        (self.max_size.width == 0 || self.min_size.width <= self.max_size.width)
            && (self.max_size.height == 0 || self.min_size.height <= self.max_size.height)
    }

    pub(crate) fn put(&self, w: &mut Writer<'_>) -> Result<()> {
        if !self.valid_bounds() {
            return Err(Errno::EINVAL);
        }
        self.size.put(w, 1)?;
        self.min_size.put(w, 0)?;
        self.max_size.put(w, 0)?;
        w.text(&self.title, MAX_TITLE)?;
        w.string(&self.icon, MAX_ICON)?;
        self.kind.put(w)
    }

    pub(crate) fn get(r: &mut Reader<'_>) -> Result<WindowSpec> {
        let spec = WindowSpec {
            size: Size::get(r, 1)?,
            min_size: Size::get(r, 0)?,
            max_size: Size::get(r, 0)?,
            title: r.string(MAX_TITLE)?,
            icon: r.string(MAX_ICON)?,
            kind: WindowKind::get(r)?,
        };
        if !spec.valid_bounds() {
            return Err(Errno::EPROTO);
        }
        Ok(spec)
    }
}

/// Pixels in shared memory: `stride_pixels * height` words of 0xAARRGGBB with
/// premultiplied alpha, line after line.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BufferSpec {
    /// The id of the shared memory.
    pub shm: u64,
    /// Visible pixels in a line.
    pub width: u32,
    /// Lines.
    pub height: u32,
    /// Pixels from the start of one line to the start of the next.
    pub stride_pixels: u32,
}

impl BufferSpec {
    /// The bytes the pixels take, or `EINVAL` when the numbers make no sense:
    /// a side of 0 or above [`MAX_SIDE`], or a stride below the width.
    pub fn byte_len(&self) -> Result<usize> {
        let side = |v| (1..=MAX_SIDE).contains(&v);
        if !side(self.width)
            || !side(self.height)
            || !side(self.stride_pixels)
            || self.stride_pixels < self.width
        {
            return Err(Errno::EINVAL);
        }
        (self.stride_pixels as usize)
            .checked_mul(self.height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or(Errno::EINVAL)
    }

    pub(crate) fn put(&self, w: &mut Writer<'_>) -> Result<()> {
        self.byte_len()?;
        w.u64(self.shm);
        w.u32(self.width);
        w.u32(self.height);
        w.u32(self.stride_pixels);
        Ok(())
    }

    pub(crate) fn get(r: &mut Reader<'_>) -> Result<BufferSpec> {
        let spec = BufferSpec {
            shm: r.u64()?,
            width: r.u32()?,
            height: r.u32()?,
            stride_pixels: r.u32()?,
        };
        spec.byte_len().map_err(|_| Errno::EPROTO)?;
        Ok(spec)
    }
}

/// The user's choice of how things look. The keys follow
/// `~/.config/appearance.conf`. Empty names and paths mean the system default.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Appearance {
    /// Name of the theme.
    pub theme: String,
    /// Name of the accent colour.
    pub accent: String,
    /// Interface scale in percent, 100 to 200.
    pub scale_percent: u32,
    /// No animations.
    pub reduce_motion: bool,
    /// Path or name of the wallpaper.
    pub wallpaper: String,
    /// Body text size in logical pixels, 0 for the default.
    pub font_size: u32,
    /// Times of day from 0 to 23 instead of am and pm.
    pub clock_24h: bool,
}

impl Default for Appearance {
    fn default() -> Appearance {
        Appearance {
            theme: String::new(),
            accent: String::new(),
            scale_percent: 100,
            reduce_motion: false,
            wallpaper: String::new(),
            font_size: 0,
            clock_24h: true,
        }
    }
}

impl Appearance {
    /// The scale as a factor, 1.0 to 2.0.
    pub fn scale(&self) -> f32 {
        self.scale_percent as f32 / 100.0
    }

    fn check(&self) -> bool {
        (100..=200).contains(&self.scale_percent) && self.font_size <= 96
    }

    pub(crate) fn put(&self, w: &mut Writer<'_>) -> Result<()> {
        if !self.check() {
            return Err(Errno::EINVAL);
        }
        w.string(&self.theme, MAX_NAME)?;
        w.string(&self.accent, MAX_NAME)?;
        w.u32(self.scale_percent);
        w.bool(self.reduce_motion);
        w.string(&self.wallpaper, MAX_PATH)?;
        w.u32(self.font_size);
        w.bool(self.clock_24h);
        Ok(())
    }

    pub(crate) fn get(r: &mut Reader<'_>) -> Result<Appearance> {
        let a = Appearance {
            theme: r.string(MAX_NAME)?,
            accent: r.string(MAX_NAME)?,
            scale_percent: r.u32()?,
            reduce_motion: r.bool()?,
            wallpaper: r.string(MAX_PATH)?,
            font_size: r.u32()?,
            clock_24h: r.bool()?,
        };
        if a.check() { Ok(a) } else { Err(Errno::EPROTO) }
    }
}

/// A message for the user that is not tied to a window.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Notification {
    /// One line. Longer than [`MAX_TITLE`] bytes is cut.
    pub title: String,
    /// The text below, may be empty. Longer than [`MAX_BODY`] bytes is cut.
    pub body: String,
    /// Name of an icon, may be empty.
    pub icon: String,
    /// How much it matters.
    pub urgency: Urgency,
}

impl Notification {
    /// A notification of normal urgency without icon.
    pub fn new(title: &str, body: &str) -> Notification {
        Notification {
            title: title.to_owned(),
            body: body.to_owned(),
            icon: String::new(),
            urgency: Urgency::Normal,
        }
    }

    pub(crate) fn put(&self, w: &mut Writer<'_>) -> Result<()> {
        w.text(&self.title, MAX_TITLE)?;
        w.text(&self.body, MAX_BODY)?;
        w.string(&self.icon, MAX_ICON)?;
        self.urgency.put(w);
        Ok(())
    }

    pub(crate) fn get(r: &mut Reader<'_>) -> Result<Notification> {
        Ok(Notification {
            title: r.string(MAX_TITLE)?,
            body: r.string(MAX_BODY)?,
            icon: r.string(MAX_ICON)?,
            urgency: Urgency::get(r)?,
        })
    }
}

/// One entry of the window list.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct WindowInfo {
    /// The server's number for the window, not 0.
    pub window: WindowHandle,
    /// The title. Longer than [`MAX_TITLE`] bytes is cut.
    pub title: String,
    /// The application id of the owner.
    pub app_id: String,
    /// Name of an icon, may be empty.
    pub icon: String,
    /// Maximised, minimised and so on.
    pub state: WindowState,
    /// Whether it has the keyboard.
    pub focused: bool,
}

impl WindowInfo {
    /// The bytes of an entry with empty strings, to check list counts.
    pub(crate) const MIN_BYTES: usize = 4 + 3 * 4 + 2;

    pub(crate) fn put(&self, w: &mut Writer<'_>) -> Result<()> {
        put_window(w, self.window)?;
        w.text(&self.title, MAX_TITLE)?;
        w.string(&self.app_id, MAX_APP_ID)?;
        w.string(&self.icon, MAX_ICON)?;
        self.state.put(w);
        w.bool(self.focused);
        Ok(())
    }

    pub(crate) fn get(r: &mut Reader<'_>) -> Result<WindowInfo> {
        Ok(WindowInfo {
            window: get_window(r)?,
            title: r.string(MAX_TITLE)?,
            app_id: r.string(MAX_APP_ID)?,
            icon: r.string(MAX_ICON)?,
            state: WindowState::get(r)?,
            focused: r.bool()?,
        })
    }
}
