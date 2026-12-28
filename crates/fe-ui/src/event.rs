//! Input events, frame input state, keyboard shortcuts, and widget responses.

use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE};
pub use fe_display::keyboard::Shortcut;
use fe_display::keyboard::navigation_code;
pub use fe_display::{Appearance, KeyAction, Modifiers, PointerShape, WindowState};

use crate::geom::{Point, RectF, Vec2};
use crate::id::Id;

/// Mouse or pointer button identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerButton {
    /// Left / primary button.
    Primary,
    /// Right / context menu button.
    Secondary,
    /// Middle / wheel button.
    Middle,
    /// Side navigation button.
    Side,
    /// Extra navigation button.
    Extra,
    /// Any other raw evdev button code.
    Other(u16),
}

impl PointerButton {
    /// Translates an evdev `BTN_*` code from `fe-abi::input`.
    pub const fn from_evdev(code: u16) -> PointerButton {
        match code {
            BTN_LEFT => PointerButton::Primary,
            BTN_RIGHT => PointerButton::Secondary,
            BTN_MIDDLE => PointerButton::Middle,
            BTN_SIDE => PointerButton::Side,
            BTN_EXTRA => PointerButton::Extra,
            other => PointerButton::Other(other),
        }
    }

    /// Converts back to an evdev `BTN_*` code.
    pub const fn to_evdev(self) -> u16 {
        match self {
            PointerButton::Primary => BTN_LEFT,
            PointerButton::Secondary => BTN_RIGHT,
            PointerButton::Middle => BTN_MIDDLE,
            PointerButton::Side => BTN_SIDE,
            PointerButton::Extra => BTN_EXTRA,
            PointerButton::Other(code) => code,
        }
    }
}

/// A single keyboard event delivered to the focused window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    /// Raw evdev `KEY_*` code, or 0 for synthetic text input.
    pub code: u16,
    /// Pressed, released, or repeated.
    pub action: KeyAction,
    /// Modifiers and lock states active during the event.
    pub modifiers: Modifiers,
    /// Base symbol printed on the key for layout-independent shortcuts.
    pub symbol: Option<char>,
    /// UTF-8 text typed by this key, empty for non-printable or command keys.
    pub text: String,
}

impl KeyEvent {
    /// Returns true when the key was pressed down on this event.
    pub fn is_pressed(&self) -> bool {
        self.action == KeyAction::Pressed
    }

    /// Returns true for an initial press or an auto-repeat press.
    pub fn is_pressed_or_repeat(&self) -> bool {
        matches!(self.action, KeyAction::Pressed | KeyAction::Repeated)
    }

    /// Translates keypad navigation keys when num lock is off.
    pub fn navigation_code(&self) -> u16 {
        navigation_code(self.code, self.modifiers)
    }

    /// Checks whether this key press matches a parsed [`Shortcut`].
    pub fn matches_shortcut(&self, shortcut: &Shortcut) -> bool {
        self.is_pressed() && shortcut.matches(self.code, self.symbol, self.modifiers)
    }
}

/// Wheel or touchpad scroll movement in logical units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollDelta {
    /// Horizontal scroll delta, positive to the right.
    pub x: f32,
    /// Vertical scroll delta, positive scrolls up (matching `fe-display`).
    pub y: f32,
}

impl ScrollDelta {
    /// Zero scroll delta.
    pub const ZERO: ScrollDelta = ScrollDelta { x: 0.0, y: 0.0 };

    /// Converts `fe-display` wheel steps (120 per notch) into logical pixels (36 px per notch).
    pub fn from_wheel(dx: i32, dy: i32) -> ScrollDelta {
        const PIXELS_PER_NOTCH: f32 = 36.0;
        const STEPS_PER_NOTCH: f32 = 120.0;
        ScrollDelta {
            x: dx as f32 * (PIXELS_PER_NOTCH / STEPS_PER_NOTCH),
            y: dy as f32 * (PIXELS_PER_NOTCH / STEPS_PER_NOTCH),
        }
    }
}

/// Normalized window and input events in logical coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    /// Window size or window manager state changed.
    Configure {
        /// Logical width.
        width: f32,
        /// Logical height.
        height: f32,
        /// Maximized, minimized, fullscreen, or resizing flags.
        state: WindowState,
    },
    /// Window gained or lost keyboard focus.
    Focus(bool),
    /// Pointer entered the window at `pos`.
    PointerEnter {
        /// Pointer position in logical pixels.
        pos: Point,
    },
    /// Pointer moved inside or while captured by the window.
    PointerMove {
        /// Pointer position in logical pixels.
        pos: Point,
    },
    /// Pointer left the window bounds.
    PointerLeave,
    /// Pointer button pressed or released.
    PointerButton {
        /// Pointer position in logical pixels.
        pos: Point,
        /// Button that changed state.
        button: PointerButton,
        /// True for press, false for release.
        pressed: bool,
        /// Click multiplicity (1 single, 2 double, 3 triple).
        clicks: u8,
        /// Modifiers held during the click.
        modifiers: Modifiers,
    },
    /// Mouse wheel or trackpad scroll.
    Scroll {
        /// Pointer position in logical pixels.
        pos: Point,
        /// Logical scroll movement.
        delta: ScrollDelta,
        /// Modifiers held during scrolling.
        modifiers: Modifiers,
    },
    /// Key press, release, or repeat.
    Key(KeyEvent),
    /// Direct UTF-8 text injection.
    Text(String),
    /// Global theme, accent, scale, or font size changed.
    AppearanceChanged(Appearance),
    /// Clipboard contents arrived after a request.
    Clipboard(String),
    /// User asked to close the window.
    CloseRequested,
    /// Active popup window was dismissed.
    PopupDismissed,
    /// Background worker woke the UI loop through [`crate::app::Proxy`].
    Wake,
    /// Synthetic or timer tick advancing elapsed time by `dt`.
    Tick(Duration),
}

impl UiEvent {
    /// Converts a wire `fe-display::Event` into a logical-coordinate [`UiEvent`].
    pub fn from_display(event: &fe_display::Event, scale: f32) -> Option<UiEvent> {
        let inv = if scale > 0.0 && scale.is_finite() {
            1.0 / scale
        } else {
            1.0
        };
        let pt = |x: i32, y: i32| Point::new(x as f32 * inv, y as f32 * inv);
        match event {
            fe_display::Event::Configure {
                width,
                height,
                state,
                ..
            } => Some(UiEvent::Configure {
                width: *width as f32 * inv,
                height: *height as f32 * inv,
                state: *state,
            }),
            fe_display::Event::Focus { focused, .. } => Some(UiEvent::Focus(*focused)),
            fe_display::Event::PointerEnter { x, y, .. } => {
                Some(UiEvent::PointerEnter { pos: pt(*x, *y) })
            }
            fe_display::Event::PointerMotion { x, y, .. } => {
                Some(UiEvent::PointerMove { pos: pt(*x, *y) })
            }
            fe_display::Event::PointerLeave { .. } => Some(UiEvent::PointerLeave),
            fe_display::Event::Button {
                x,
                y,
                button,
                pressed,
                clicks,
                modifiers,
                ..
            } => Some(UiEvent::PointerButton {
                pos: pt(*x, *y),
                button: PointerButton::from_evdev(*button),
                pressed: *pressed,
                clicks: *clicks,
                modifiers: *modifiers,
            }),
            fe_display::Event::Wheel {
                x,
                y,
                dx,
                dy,
                modifiers,
                ..
            } => Some(UiEvent::Scroll {
                pos: pt(*x, *y),
                delta: ScrollDelta::from_wheel(*dx, *dy),
                modifiers: *modifiers,
            }),
            fe_display::Event::Key {
                code,
                action,
                modifiers,
                symbol,
                text,
                ..
            } => Some(UiEvent::Key(KeyEvent {
                code: *code,
                action: *action,
                modifiers: *modifiers,
                symbol: *symbol,
                text: text.clone(),
            })),
            fe_display::Event::CloseRequested { .. } => Some(UiEvent::CloseRequested),
            fe_display::Event::PopupDismissed { .. } => Some(UiEvent::PopupDismissed),
            fe_display::Event::AppearanceChanged(a) => Some(UiEvent::AppearanceChanged(a.clone())),
            fe_display::Event::Clipboard { text } => Some(UiEvent::Clipboard(text.clone())),
            _ => None,
        }
    }
}

/// Pointer snapshot accumulated for the current frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerState {
    /// Current logical pointer coordinates, if known.
    pub pos: Option<Point>,
    /// Pointer coordinates from the previous frame.
    pub prev_pos: Option<Point>,
    /// True while the pointer is inside the window.
    pub inside: bool,
    /// True while the primary button is held.
    pub primary_down: bool,
    /// True while the secondary button is held.
    pub secondary_down: bool,
    /// True while the middle button is held.
    pub middle_down: bool,
    /// Button pressed during this frame.
    pub just_pressed: Option<PointerButton>,
    /// Button released during this frame.
    pub just_released: Option<PointerButton>,
    /// Click multiplicity of the latest button event in this frame.
    pub clicks: u8,
    /// Position where the active primary press began.
    pub press_origin: Option<Point>,
    /// Scroll delta accumulated during this frame.
    pub scroll_delta: ScrollDelta,
}

impl PointerState {
    /// Pointer displacement since the previous frame.
    pub fn delta(&self) -> Vec2 {
        match (self.pos, self.prev_pos) {
            (Some(cur), Some(prev)) => Vec2::new(cur.x - prev.x, cur.y - prev.y),
            _ => Vec2::ZERO,
        }
    }

    /// True when the primary button went down during this frame.
    pub fn primary_pressed(&self) -> bool {
        self.just_pressed == Some(PointerButton::Primary)
    }

    /// True when the primary button went up during this frame.
    pub fn primary_released(&self) -> bool {
        self.just_released == Some(PointerButton::Primary)
    }

    /// True when the secondary button went up during this frame.
    pub fn secondary_released(&self) -> bool {
        self.just_released == Some(PointerButton::Secondary)
    }
}

/// Complete input state available to widgets during a single frame update.
#[derive(Clone, Debug, PartialEq)]
pub struct InputState {
    /// Pointer coordinates, buttons, and wheel state.
    pub pointer: PointerState,
    /// Current modifier keys and locks.
    pub modifiers: Modifiers,
    /// Key events received since the previous frame.
    pub keys: Vec<KeyEvent>,
    /// Text typed during this frame.
    pub text: String,
    /// Whether the window holds keyboard focus.
    pub window_focused: bool,
    /// Clipboard text received during this frame.
    pub clipboard_received: Option<String>,
    /// True if the window manager requested closing this window.
    pub close_requested: bool,
    /// True if a compositor popup dismissal occurred during this frame.
    pub popup_dismissed: bool,
    /// Monotonic time elapsed since the session started.
    pub elapsed: Duration,
    /// Time elapsed since the previous frame.
    pub dt: Duration,
}

impl Default for InputState {
    fn default() -> InputState {
        InputState {
            pointer: PointerState::default(),
            modifiers: Modifiers::NONE,
            keys: Vec::new(),
            text: String::new(),
            window_focused: true,
            clipboard_received: None,
            close_requested: false,
            popup_dismissed: false,
            elapsed: Duration::ZERO,
            dt: Duration::ZERO,
        }
    }
}

impl InputState {
    /// Clears per-frame transient flags while preserving persistent button and focus state.
    pub fn begin_frame(&mut self) {
        self.pointer.prev_pos = self.pointer.pos;
        self.pointer.just_pressed = None;
        self.pointer.just_released = None;
        self.pointer.clicks = 0;
        self.pointer.scroll_delta = ScrollDelta::ZERO;
        self.keys.clear();
        self.text.clear();
        self.clipboard_received = None;
        self.close_requested = false;
        self.popup_dismissed = false;
        self.dt = Duration::ZERO;
    }

    /// Applies one normalized [`UiEvent`] to this frame's input state.
    pub fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Focus(focused) => self.window_focused = focused,
            UiEvent::PointerEnter { pos } => {
                self.pointer.inside = true;
                self.pointer.pos = Some(pos);
            }
            UiEvent::PointerMove { pos } => {
                self.pointer.inside = true;
                self.pointer.pos = Some(pos);
            }
            UiEvent::PointerLeave => {
                self.pointer.inside = false;
            }
            UiEvent::PointerButton {
                pos,
                button,
                pressed,
                clicks,
                modifiers,
            } => {
                self.pointer.inside = true;
                self.pointer.pos = Some(pos);
                self.modifiers = modifiers;
                match button {
                    PointerButton::Primary => self.pointer.primary_down = pressed,
                    PointerButton::Secondary => self.pointer.secondary_down = pressed,
                    PointerButton::Middle => self.pointer.middle_down = pressed,
                    _ => {}
                }
                if pressed {
                    self.pointer.just_pressed = Some(button);
                    if button == PointerButton::Primary {
                        self.pointer.press_origin = Some(pos);
                    }
                } else {
                    self.pointer.just_released = Some(button);
                }
                self.pointer.clicks = clicks;
            }
            UiEvent::Scroll {
                pos,
                delta,
                modifiers,
            } => {
                self.pointer.pos = Some(pos);
                self.pointer.scroll_delta.x += delta.x;
                self.pointer.scroll_delta.y += delta.y;
                self.modifiers = modifiers;
            }
            UiEvent::Key(key) => {
                self.modifiers = key.modifiers;
                if key.is_pressed_or_repeat() && !key.text.is_empty() {
                    self.text.push_str(&key.text);
                }
                self.keys.push(key);
            }
            UiEvent::Text(text) => {
                self.text.push_str(&text);
            }
            UiEvent::Clipboard(text) => {
                self.clipboard_received = Some(text);
            }
            UiEvent::CloseRequested => {
                self.close_requested = true;
            }
            UiEvent::PopupDismissed => {
                self.popup_dismissed = true;
            }
            UiEvent::Tick(dt) => {
                self.dt = self.dt.saturating_add(dt);
                self.elapsed = self.elapsed.saturating_add(dt);
            }
            UiEvent::Configure { .. } | UiEvent::AppearanceChanged(_) | UiEvent::Wake => {}
        }
    }

    /// Returns true if a key with the given evdev `code` was pressed this frame.
    pub fn key_pressed(&self, code: u16) -> bool {
        self.keys
            .iter()
            .any(|k| k.is_pressed() && k.navigation_code() == code)
    }

    /// Returns true if a key with the given evdev `code` was pressed or repeated this frame.
    pub fn key_pressed_or_repeat(&self, code: u16) -> bool {
        self.keys
            .iter()
            .any(|k| k.is_pressed_or_repeat() && k.navigation_code() == code)
    }

    /// Returns true if any key press this frame matches a shortcut specification such as `"Ctrl+S"`.
    pub fn shortcut_pressed(&self, spec: &str) -> bool {
        let Ok(shortcut) = Shortcut::parse(spec) else {
            return false;
        };
        self.keys.iter().any(|k| k.matches_shortcut(&shortcut))
    }
}

/// Interaction result returned by every widget call.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Response {
    /// Stable identifier of the widget.
    pub id: Id,
    /// Bounding rectangle in logical coordinates.
    pub rect: RectF,
    /// True when the widget was activated by a primary click or keyboard Enter/Space.
    pub clicked: bool,
    /// True when the widget was double-clicked.
    pub double_clicked: bool,
    /// True when the widget received a secondary (context menu) click.
    pub secondary_clicked: bool,
    /// True when the widget modified its bound value this frame.
    pub changed: bool,
    /// True while the pointer hovers over the widget.
    pub hovered: bool,
    /// True while the widget is actively pressed.
    pub pressed: bool,
    /// True while the widget holds focus.
    pub focused: bool,
    /// True when focus was reached by keyboard navigation (drives the focus ring).
    pub keyboard_focused: bool,
    /// True while the user is dragging the widget.
    pub dragged: bool,
    /// Logical drag displacement during this frame.
    pub drag_delta: Vec2,
}

impl Response {
    /// Creates an inactive response for `id` occupying `rect`.
    pub const fn new(id: Id, rect: RectF) -> Response {
        Response {
            id,
            rect,
            clicked: false,
            double_clicked: false,
            secondary_clicked: false,
            changed: false,
            hovered: false,
            pressed: false,
            focused: false,
            keyboard_focused: false,
            dragged: false,
            drag_delta: Vec2::ZERO,
        }
    }

    /// Combines two responses from a composite widget.
    pub fn union(&self, other: &Response) -> Response {
        Response {
            id: if self.id.is_null() { other.id } else { self.id },
            rect: self.rect.union(other.rect),
            clicked: self.clicked || other.clicked,
            double_clicked: self.double_clicked || other.double_clicked,
            secondary_clicked: self.secondary_clicked || other.secondary_clicked,
            changed: self.changed || other.changed,
            hovered: self.hovered || other.hovered,
            pressed: self.pressed || other.pressed,
            focused: self.focused || other.focused,
            keyboard_focused: self.keyboard_focused || other.keyboard_focused,
            dragged: self.dragged || other.dragged,
            drag_delta: if self.dragged {
                self.drag_delta
            } else {
                other.drag_delta
            },
        }
    }

    /// Returns true if the widget was clicked or keyboard-activated.
    pub const fn clicked(&self) -> bool {
        self.clicked
    }

    /// Returns true if the widget was double-clicked.
    pub const fn double_clicked(&self) -> bool {
        self.double_clicked
    }

    /// Returns true if the widget value changed this frame.
    pub const fn changed(&self) -> bool {
        self.changed
    }

    /// Returns true if the pointer is over this widget.
    pub const fn hovered(&self) -> bool {
        self.hovered
    }

    /// Returns true if this widget holds focus.
    pub const fn focused(&self) -> bool {
        self.focused
    }

    /// Returns true if this widget is being dragged.
    pub const fn dragged(&self) -> bool {
        self.dragged
    }
}
