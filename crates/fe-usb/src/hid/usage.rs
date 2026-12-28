//! HID usages to key codes of the Linux evdev numbering.
//! Source: HID Usage Tables 1.4, pages 0x01, 0x07, 0x09 and 0x0C. The pairing with key
//! codes follows FreeBSD `sys/dev/evdev/evdev_utils.c` and `sys/dev/hid/hcons.c`.

use fe_abi::input as k;

/// Keyboard page, usages 0x00 to 0x98. 0 means no key.
#[rustfmt::skip]
const KEYBOARD: [u16; 0x99] = [
    0, 0, 0, 0,
    k::KEY_A, k::KEY_B, k::KEY_C, k::KEY_D, k::KEY_E, k::KEY_F, k::KEY_G, k::KEY_H, k::KEY_I,
    k::KEY_J, k::KEY_K, k::KEY_L, k::KEY_M, k::KEY_N, k::KEY_O, k::KEY_P, k::KEY_Q, k::KEY_R,
    k::KEY_S, k::KEY_T, k::KEY_U, k::KEY_V, k::KEY_W, k::KEY_X, k::KEY_Y, k::KEY_Z,
    k::KEY_1, k::KEY_2, k::KEY_3, k::KEY_4, k::KEY_5, k::KEY_6, k::KEY_7, k::KEY_8, k::KEY_9,
    k::KEY_0,
    // 0x28
    k::KEY_ENTER, k::KEY_ESC, k::KEY_BACKSPACE, k::KEY_TAB, k::KEY_SPACE, k::KEY_MINUS,
    k::KEY_EQUAL, k::KEY_LEFTBRACE, k::KEY_RIGHTBRACE, k::KEY_BACKSLASH, k::KEY_BACKSLASH,
    k::KEY_SEMICOLON, k::KEY_APOSTROPHE, k::KEY_GRAVE, k::KEY_COMMA, k::KEY_DOT, k::KEY_SLASH,
    k::KEY_CAPSLOCK,
    // 0x3A
    k::KEY_F1, k::KEY_F2, k::KEY_F3, k::KEY_F4, k::KEY_F5, k::KEY_F6, k::KEY_F7, k::KEY_F8,
    k::KEY_F9, k::KEY_F10, k::KEY_F11, k::KEY_F12,
    // 0x46
    k::KEY_SYSRQ, k::KEY_SCROLLLOCK, k::KEY_PAUSE, k::KEY_INSERT, k::KEY_HOME, k::KEY_PAGEUP,
    k::KEY_DELETE, k::KEY_END, k::KEY_PAGEDOWN, k::KEY_RIGHT, k::KEY_LEFT, k::KEY_DOWN,
    k::KEY_UP,
    // 0x53, keypad
    k::KEY_NUMLOCK, k::KEY_KPSLASH, k::KEY_KPASTERISK, k::KEY_KPMINUS, k::KEY_KPPLUS,
    k::KEY_KPENTER, k::KEY_KP1, k::KEY_KP2, k::KEY_KP3, k::KEY_KP4, k::KEY_KP5, k::KEY_KP6,
    k::KEY_KP7, k::KEY_KP8, k::KEY_KP9, k::KEY_KP0, k::KEY_KPDOT,
    // 0x64
    k::KEY_102ND, k::KEY_COMPOSE, k::KEY_POWER, k::KEY_KPEQUAL,
    // 0x68, F13 to F24
    183, 184, 185, 186, 187, 188, 189, 190, 191, 192, 193, 194,
    // 0x74: open, help, menu, select, stop, again, undo, cut, copy, paste, find
    134, 138, 130, 132, 128, 129, 131, 137, 133, 135, 136,
    // 0x7F
    k::KEY_MUTE, k::KEY_VOLUMEUP, k::KEY_VOLUMEDOWN,
    // 0x82: locking keys, keypad comma and equal
    0, 0, 0, 121, 0,
    // 0x87: international 1 to 9
    89, 93, 124, 92, 94, 95, 0, 0, 0,
    // 0x90: language 1 to 9
    122, 123, 90, 91, 85, 0, 0, 0, 0,
];

/// Left control to right GUI, usages 0xE0 to 0xE7.
const MODIFIERS: [u16; 8] = [
    k::KEY_LEFTCTRL,
    k::KEY_LEFTSHIFT,
    k::KEY_LEFTALT,
    k::KEY_LEFTMETA,
    k::KEY_RIGHTCTRL,
    k::KEY_RIGHTSHIFT,
    k::KEY_RIGHTALT,
    k::KEY_RIGHTMETA,
];

pub const PAGE_GENERIC: u16 = 0x01;
pub const PAGE_KEYBOARD: u16 = 0x07;
pub const PAGE_LED: u16 = 0x08;
pub const PAGE_BUTTON: u16 = 0x09;
pub const PAGE_CONSUMER: u16 = 0x0C;
pub const PAGE_DIGITIZER: u16 = 0x0D;

/// Keyboard page usage that says more keys are down than the keyboard can report.
pub const ROLLOVER: u32 = 0x0007_0001;

/// Key code of a usage that stands for a key or button, 0 when there is none.
pub fn key(usage: u32) -> u16 {
    let (page, id) = ((usage >> 16) as u16, usage as u16);
    match page {
        PAGE_KEYBOARD => match id {
            0xE0..=0xE7 => MODIFIERS[(id - 0xE0) as usize],
            _ => KEYBOARD.get(id as usize).copied().unwrap_or(0),
        },
        // Button 1 is the left one, then right, middle, side, extra, forward, back, task.
        PAGE_BUTTON => match id {
            1..=8 => k::BTN_LEFT + id - 1,
            _ => 0,
        },
        PAGE_GENERIC => match id {
            0x81 => k::KEY_POWER,
            0x82 => 142, // sleep
            0x83 => 143, // wake up
            _ => 0,
        },
        PAGE_CONSUMER => match id {
            0x30 => k::KEY_POWER,
            0x32 | 0x34 => 142,
            0x40 => 139, // menu
            0x6F => 225, // brightness up
            0x70 => 224, // brightness down
            0xB0 => 207, // play
            0xB1 => 201, // pause
            0xB2 => 167, // record
            0xB3 => 208, // fast forward
            0xB4 => 168, // rewind
            0xB5 => 163, // next
            0xB6 => 165, // previous
            0xB7 => 166, // stop
            0xB8 => 161, // eject
            0xCD => 164, // play or pause
            0xE2 => k::KEY_MUTE,
            0xE9 => k::KEY_VOLUMEUP,
            0xEA => k::KEY_VOLUMEDOWN,
            0x183 => 171, // media player
            0x18A => 155, // mail
            0x192 => 140, // calculator
            0x194 => 144, // files
            0x196 => 150, // web browser
            0x221 => 217, // search
            0x223 => 172, // home page
            0x224 => 158, // back
            0x225 => 159, // forward
            0x226 => 128, // stop
            0x227 => 173, // refresh
            0x22A => 156, // bookmarks
            _ => 0,
        },
        _ => 0,
    }
}

/// Keys that repeat while held. Modifiers, lock keys and switches do not.
pub fn repeats(code: u16) -> bool {
    code < 0x100
        && !MODIFIERS.contains(&code)
        && !matches!(
            code,
            k::KEY_CAPSLOCK
                | k::KEY_NUMLOCK
                | k::KEY_SCROLLLOCK
                | k::KEY_POWER
                | k::KEY_MUTE
                | k::KEY_PAUSE
                | 142
                | 143
                | 161
                | 164
        )
}

pub fn is_modifier(code: u16) -> bool {
    MODIFIERS.contains(&code)
}
