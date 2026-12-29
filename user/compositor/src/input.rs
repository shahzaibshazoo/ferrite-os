//! Hardware and injected input translation: pointer acceleration, tablet
//! absolute coordinates, multi-click counting, key repeat and keyboard layouts.

use fe_abi::input::*;
use fe_display::keyboard::{KeyStroke, Keyboard, Layout};
use fe_display::{KeyAction, Modifiers};
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;

use crate::math::{round_i32, sqrt_f32};

/// Maximum delay between clicks to count as a multi-click.
pub const DOUBLE_CLICK_MS: u64 = 400;
/// Maximum pointer travel in pixels allowed between clicks of a multi-click.
pub const DOUBLE_CLICK_DIST: i32 = 5;
/// Initial delay before a held key starts repeating.
pub const KEY_REPEAT_DELAY: Duration = Duration::from_millis(400);
/// Period between repeated key events once repeat has started.
pub const KEY_REPEAT_INTERVAL: Duration = Duration::from_millis(40);

/// State of a held key being auto-repeated by the compositor.
#[derive(Clone, Copy, Debug)]
struct RepeatState {
    code: u16,
    next_fire: Instant,
}

/// Tracks multi-click sequences per pointer button.
#[derive(Clone, Copy, Debug)]
struct LastClick {
    button: u16,
    x: i32,
    y: i32,
    time: Instant,
    count: u8,
}

/// Manages pointer coordinates, acceleration, buttons, multi-click state and
/// keyboard layout/repeat state.
#[derive(Debug)]
pub struct InputState {
    /// Current pointer X in screen pixels.
    pub x: i32,
    /// Current pointer Y in screen pixels.
    pub y: i32,
    /// Sub-pixel fractional remainder from accelerated relative movement.
    frac_x: f32,
    frac_y: f32,
    /// Timestamp of the last relative mouse motion event for velocity estimation.
    last_rel_time: Option<Instant>,
    /// Last pointer click for double/triple click detection.
    last_click: Option<LastClick>,
    /// Bitmask of currently pressed pointer buttons (0..5 for left..extra).
    pressed_buttons: u8,
    /// Keyboard layout and modifier/dead-key tracker.
    keyboard: Keyboard,
    /// Active key-repeat timer.
    repeat: Option<RepeatState>,
    /// Tracks whether Super was pressed without any intervening key or button.
    super_tap_code: Option<u16>,
    /// Whether any other key or pointer action happened while Super was held.
    super_used: bool,
}

impl InputState {
    /// Creates an input tracker centered on a screen of `width` by `height`.
    pub fn new(width: i32, height: i32, layout: Layout) -> Self {
        Self {
            x: width / 2,
            y: height / 2,
            frac_x: 0.0,
            frac_y: 0.0,
            last_rel_time: None,
            last_click: None,
            pressed_buttons: 0,
            keyboard: Keyboard::new(layout),
            repeat: None,
            super_tap_code: None,
            super_used: false,
        }
    }

    /// Current keyboard modifiers.
    pub fn modifiers(&self) -> Modifiers {
        self.keyboard.modifiers()
    }

    /// Current keyboard layout.
    pub fn layout(&self) -> Layout {
        self.keyboard.layout()
    }

    /// Changes the active keyboard layout.
    pub fn set_layout(&mut self, layout: Layout) {
        self.keyboard.set_layout(layout);
    }

    /// Resets held modifiers, repeat state and button mask (e.g. on lock).
    pub fn reset_keyboard(&mut self) {
        self.keyboard.reset();
        self.pressed_buttons = 0;
        self.repeat = None;
        self.super_tap_code = None;
        self.super_used = false;
    }

    /// True if any pointer button is currently held down.
    pub fn any_button_pressed(&self) -> bool {
        self.pressed_buttons != 0
    }

    /// Marks the current Super hold as consumed by a combo or pointer action.
    pub fn cancel_super_tap(&mut self) {
        if self.super_tap_code.is_some() {
            self.super_used = true;
        }
    }

    /// Applies mouse velocity acceleration to relative `(dx, dy)` and clamps
    /// the resulting pointer coordinates to `0..width`, `0..height`.
    /// Returns true if the integer pointer coordinate changed.
    pub fn apply_relative(
        &mut self,
        dx: i32,
        dy: i32,
        width: i32,
        height: i32,
        now: Instant,
    ) -> bool {
        if dx == 0 && dy == 0 {
            return false;
        }
        let dt_ms = match self.last_rel_time {
            Some(prev) => now
                .saturating_duration_since(prev)
                .as_millis()
                .clamp(1, 200) as f32,
            None => 16.0,
        };
        self.last_rel_time = Some(now);

        let dx_f = dx as f32;
        let dy_f = dy as f32;
        let dist = sqrt_f32(dx_f * dx_f + dy_f * dy_f);
        let speed = dist / dt_ms; // counts per ms
        // Smooth piecewise acceleration curve: 1.0x for fine motion, up to 2.2x for fast flicks.
        let factor = if speed <= 0.35 {
            1.0
        } else if speed >= 2.35 {
            2.2
        } else {
            1.0 + (speed - 0.35) * 0.6
        };

        let fx = self.frac_x + dx as f32 * factor;
        let fy = self.frac_y + dy as f32 * factor;
        let step_x = round_i32(fx);
        let step_y = round_i32(fy);
        self.frac_x = fx - step_x as f32;
        self.frac_y = fy - step_y as f32;

        self.set_position(
            self.x.saturating_add(step_x),
            self.y.saturating_add(step_y),
            width,
            height,
        )
    }

    /// Moves the pointer by an unaccelerated relative delta (for protocol injection).
    pub fn apply_delta_raw(&mut self, dx: i32, dy: i32, width: i32, height: i32) -> bool {
        self.set_position(
            self.x.saturating_add(dx),
            self.y.saturating_add(dy),
            width,
            height,
        )
    }

    /// Maps an absolute evdev tablet coordinate (`0..=ABS_MAX`) onto the screen.
    pub fn apply_abs_x(&mut self, raw: i32, width: i32) -> bool {
        let clamped = raw.clamp(0, ABS_MAX) as i64;
        let max_x = (width - 1).max(0) as i64;
        let nx = ((clamped * max_x + (ABS_MAX as i64 / 2)) / ABS_MAX as i64) as i32;
        self.frac_x = 0.0;
        if nx != self.x {
            self.x = nx;
            true
        } else {
            false
        }
    }

    /// Maps an absolute evdev tablet Y coordinate (`0..=ABS_MAX`) onto the screen.
    pub fn apply_abs_y(&mut self, raw: i32, height: i32) -> bool {
        let clamped = raw.clamp(0, ABS_MAX) as i64;
        let max_y = (height - 1).max(0) as i64;
        let ny = ((clamped * max_y + (ABS_MAX as i64 / 2)) / ABS_MAX as i64) as i32;
        self.frac_y = 0.0;
        if ny != self.y {
            self.y = ny;
            true
        } else {
            false
        }
    }

    /// Sets pointer position directly, clamped inside the screen.
    pub fn set_position(&mut self, x: i32, y: i32, width: i32, height: i32) -> bool {
        let nx = x.clamp(0, (width - 1).max(0));
        let ny = y.clamp(0, (height - 1).max(0));
        if nx != self.x || ny != self.y {
            self.x = nx;
            self.y = ny;
            true
        } else {
            false
        }
    }

    /// Records a pointer button press or release and returns the multi-click count
    /// (1, 2, 3, ... on press; last click count or 1 on release).
    pub fn handle_button(&mut self, button: u16, pressed: bool, now: Instant) -> u8 {
        self.cancel_super_tap();
        let norm_btn = if button == BTN_TOUCH {
            BTN_LEFT
        } else {
            button
        };
        if let Some(bit) = button_bit(norm_btn) {
            if pressed {
                self.pressed_buttons |= bit;
            } else {
                self.pressed_buttons &= !bit;
            }
        }
        if !pressed {
            return self
                .last_click
                .filter(|c| c.button == norm_btn)
                .map_or(1, |c| c.count);
        }
        let count = match self.last_click {
            Some(prev)
                if prev.button == norm_btn
                    && now.saturating_duration_since(prev.time)
                        <= Duration::from_millis(DOUBLE_CLICK_MS)
                    && (self.x - prev.x).abs() <= DOUBLE_CLICK_DIST
                    && (self.y - prev.y).abs() <= DOUBLE_CLICK_DIST =>
            {
                prev.count.saturating_add(1)
            }
            _ => 1,
        };
        self.last_click = Some(LastClick {
            button: norm_btn,
            x: self.x,
            y: self.y,
            time: now,
            count,
        });
        count
    }

    /// Translates a key code and evdev action value (0=release, 1=press, 2=repeat),
    /// updating key-repeat and Super-alone tap detection.
    ///
    /// Returns `(Option<KeyStroke>, super_tap_triggered)`.
    pub fn handle_key(
        &mut self,
        code: u16,
        action: KeyAction,
        now: Instant,
    ) -> (Option<KeyStroke>, bool) {
        let value = match action {
            KeyAction::Released => 0,
            KeyAction::Pressed => 1,
            KeyAction::Repeated => 2,
        };

        let is_super = matches!(code, KEY_LEFTMETA | KEY_RIGHTMETA);
        let mut super_tap = false;
        if is_super {
            match action {
                KeyAction::Pressed => {
                    if self.super_tap_code.is_none() {
                        self.super_tap_code = Some(code);
                        self.super_used = false;
                    }
                }
                KeyAction::Released => {
                    if self.super_tap_code == Some(code) {
                        super_tap = !self.super_used;
                        self.super_tap_code = None;
                        self.super_used = false;
                    }
                }
                KeyAction::Repeated => {}
            }
        } else if self.super_tap_code.is_some() {
            self.super_used = true;
        }

        // Maintain compositor-driven key repeat for non-modifier, non-lock keys.
        if !is_modifier_or_lock(code) && code < 0x100 {
            match action {
                KeyAction::Pressed => {
                    self.repeat = Some(RepeatState {
                        code,
                        next_fire: now + KEY_REPEAT_DELAY,
                    });
                }
                KeyAction::Repeated => {
                    self.repeat = Some(RepeatState {
                        code,
                        next_fire: now + KEY_REPEAT_INTERVAL,
                    });
                }
                KeyAction::Released => {
                    if self.repeat.is_some_and(|r| r.code == code) {
                        self.repeat = None;
                    }
                }
            }
        }

        let stroke = self.keyboard.handle(code, value);
        (stroke, super_tap)
    }

    /// Returns the instant when the next key repeat should fire, if any.
    pub fn next_repeat_at(&self) -> Option<Instant> {
        self.repeat.map(|r| r.next_fire)
    }

    /// Checks whether a key repeat is due at `now` and returns the repeated [`KeyStroke`].
    pub fn poll_repeat(&mut self, now: Instant) -> Option<KeyStroke> {
        let state = self.repeat?;
        if now < state.next_fire {
            return None;
        }
        self.repeat = Some(RepeatState {
            code: state.code,
            next_fire: now + KEY_REPEAT_INTERVAL,
        });
        self.keyboard.handle(state.code, 2)
    }

    /// Stops any active key repeat (for example when focus changes or lock activates).
    pub fn stop_repeat(&mut self) {
        self.repeat = None;
    }
}

fn button_bit(button: u16) -> Option<u8> {
    match button {
        BTN_LEFT => Some(1 << 0),
        BTN_RIGHT => Some(1 << 1),
        BTN_MIDDLE => Some(1 << 2),
        BTN_SIDE => Some(1 << 3),
        BTN_EXTRA => Some(1 << 4),
        _ => None,
    }
}

fn is_modifier_or_lock(code: u16) -> bool {
    matches!(
        code,
        KEY_LEFTSHIFT
            | KEY_RIGHTSHIFT
            | KEY_LEFTCTRL
            | KEY_RIGHTCTRL
            | KEY_LEFTALT
            | KEY_RIGHTALT
            | KEY_LEFTMETA
            | KEY_RIGHTMETA
            | KEY_CAPSLOCK
            | KEY_NUMLOCK
            | KEY_SCROLLLOCK
    )
}
