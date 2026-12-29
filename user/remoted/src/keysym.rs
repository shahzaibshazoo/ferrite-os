//! Complete X11 keysym to Linux evdev keycode (`fe_abi::input::KEY_*`) and
//! UTF-8 text mapping.

use fe_abi::input::*;

/// Result of translating an X11 keysym received in RFB `KeyEvent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyMapping {
    /// Linux evdev `KEY_*` code when the keysym corresponds to a physical key.
    pub code: Option<u16>,
    /// Whether this ASCII character requires Shift on the US QWERTY layout.
    pub us_shift: Option<bool>,
    /// Printable Unicode character represented by this keysym, if any.
    pub text: Option<char>,
}

impl KeyMapping {
    const fn key(code: u16) -> Self {
        Self {
            code: Some(code),
            us_shift: None,
            text: None,
        }
    }

    const fn ascii(code: u16, shift: bool, ch: char) -> Self {
        Self {
            code: Some(code),
            us_shift: Some(shift),
            text: Some(ch),
        }
    }

    const fn text_only(ch: char) -> Self {
        Self {
            code: None,
            us_shift: None,
            text: Some(ch),
        }
    }

    /// Empty mapping for unrecognized keysyms.
    pub const NONE: Self = Self {
        code: None,
        us_shift: None,
        text: None,
    };
}

/// True if an evdev keycode is a Shift modifier key.
pub const fn is_shift_key(code: u16) -> bool {
    matches!(code, KEY_LEFTSHIFT | KEY_RIGHTSHIFT)
}

/// True if an evdev keycode is a command modifier (Ctrl, Alt, Meta).
pub const fn is_command_modifier(code: u16) -> bool {
    matches!(
        code,
        KEY_LEFTCTRL | KEY_RIGHTCTRL | KEY_LEFTALT | KEY_RIGHTALT | KEY_LEFTMETA | KEY_RIGHTMETA
    )
}

/// Map an X11 keysym to its Linux evdev keycode and/or Unicode text character.
pub fn map_keysym(keysym: u32) -> KeyMapping {
    // Printable ASCII (0x0020..=0x007E): maps to both US evdev keycode and char.
    if (0x0020..=0x007E).contains(&keysym) {
        let ch = char::from(keysym as u8);
        return match keysym as u8 {
            b' ' => KeyMapping::ascii(KEY_SPACE, false, ' '),
            b'!' => KeyMapping::ascii(KEY_1, true, '!'),
            b'"' => KeyMapping::ascii(KEY_APOSTROPHE, true, '"'),
            b'#' => KeyMapping::ascii(KEY_3, true, '#'),
            b'$' => KeyMapping::ascii(KEY_4, true, '$'),
            b'%' => KeyMapping::ascii(KEY_5, true, '%'),
            b'&' => KeyMapping::ascii(KEY_7, true, '&'),
            b'\'' => KeyMapping::ascii(KEY_APOSTROPHE, false, '\''),
            b'(' => KeyMapping::ascii(KEY_9, true, '('),
            b')' => KeyMapping::ascii(KEY_0, true, ')'),
            b'*' => KeyMapping::ascii(KEY_8, true, '*'),
            b'+' => KeyMapping::ascii(KEY_EQUAL, true, '+'),
            b',' => KeyMapping::ascii(KEY_COMMA, false, ','),
            b'-' => KeyMapping::ascii(KEY_MINUS, false, '-'),
            b'.' => KeyMapping::ascii(KEY_DOT, false, '.'),
            b'/' => KeyMapping::ascii(KEY_SLASH, false, '/'),
            b'0' => KeyMapping::ascii(KEY_0, false, '0'),
            b'1' => KeyMapping::ascii(KEY_1, false, '1'),
            b'2' => KeyMapping::ascii(KEY_2, false, '2'),
            b'3' => KeyMapping::ascii(KEY_3, false, '3'),
            b'4' => KeyMapping::ascii(KEY_4, false, '4'),
            b'5' => KeyMapping::ascii(KEY_5, false, '5'),
            b'6' => KeyMapping::ascii(KEY_6, false, '6'),
            b'7' => KeyMapping::ascii(KEY_7, false, '7'),
            b'8' => KeyMapping::ascii(KEY_8, false, '8'),
            b'9' => KeyMapping::ascii(KEY_9, false, '9'),
            b':' => KeyMapping::ascii(KEY_SEMICOLON, true, ':'),
            b';' => KeyMapping::ascii(KEY_SEMICOLON, false, ';'),
            b'<' => KeyMapping::ascii(KEY_COMMA, true, '<'),
            b'=' => KeyMapping::ascii(KEY_EQUAL, false, '='),
            b'>' => KeyMapping::ascii(KEY_DOT, true, '>'),
            b'?' => KeyMapping::ascii(KEY_SLASH, true, '?'),
            b'@' => KeyMapping::ascii(KEY_2, true, '@'),
            b'A' => KeyMapping::ascii(KEY_A, true, 'A'),
            b'B' => KeyMapping::ascii(KEY_B, true, 'B'),
            b'C' => KeyMapping::ascii(KEY_C, true, 'C'),
            b'D' => KeyMapping::ascii(KEY_D, true, 'D'),
            b'E' => KeyMapping::ascii(KEY_E, true, 'E'),
            b'F' => KeyMapping::ascii(KEY_F, true, 'F'),
            b'G' => KeyMapping::ascii(KEY_G, true, 'G'),
            b'H' => KeyMapping::ascii(KEY_H, true, 'H'),
            b'I' => KeyMapping::ascii(KEY_I, true, 'I'),
            b'J' => KeyMapping::ascii(KEY_J, true, 'J'),
            b'K' => KeyMapping::ascii(KEY_K, true, 'K'),
            b'L' => KeyMapping::ascii(KEY_L, true, 'L'),
            b'M' => KeyMapping::ascii(KEY_M, true, 'M'),
            b'N' => KeyMapping::ascii(KEY_N, true, 'N'),
            b'O' => KeyMapping::ascii(KEY_O, true, 'O'),
            b'P' => KeyMapping::ascii(KEY_P, true, 'P'),
            b'Q' => KeyMapping::ascii(KEY_Q, true, 'Q'),
            b'R' => KeyMapping::ascii(KEY_R, true, 'R'),
            b'S' => KeyMapping::ascii(KEY_S, true, 'S'),
            b'T' => KeyMapping::ascii(KEY_T, true, 'T'),
            b'U' => KeyMapping::ascii(KEY_U, true, 'U'),
            b'V' => KeyMapping::ascii(KEY_V, true, 'V'),
            b'W' => KeyMapping::ascii(KEY_W, true, 'W'),
            b'X' => KeyMapping::ascii(KEY_X, true, 'X'),
            b'Y' => KeyMapping::ascii(KEY_Y, true, 'Y'),
            b'Z' => KeyMapping::ascii(KEY_Z, true, 'Z'),
            b'[' => KeyMapping::ascii(KEY_LEFTBRACE, false, '['),
            b'\\' => KeyMapping::ascii(KEY_BACKSLASH, false, '\\'),
            b']' => KeyMapping::ascii(KEY_RIGHTBRACE, false, ']'),
            b'^' => KeyMapping::ascii(KEY_6, true, '^'),
            b'_' => KeyMapping::ascii(KEY_MINUS, true, '_'),
            b'`' => KeyMapping::ascii(KEY_GRAVE, false, '`'),
            b'a' => KeyMapping::ascii(KEY_A, false, 'a'),
            b'b' => KeyMapping::ascii(KEY_B, false, 'b'),
            b'c' => KeyMapping::ascii(KEY_C, false, 'c'),
            b'd' => KeyMapping::ascii(KEY_D, false, 'd'),
            b'e' => KeyMapping::ascii(KEY_E, false, 'e'),
            b'f' => KeyMapping::ascii(KEY_F, false, 'f'),
            b'g' => KeyMapping::ascii(KEY_G, false, 'g'),
            b'h' => KeyMapping::ascii(KEY_H, false, 'h'),
            b'i' => KeyMapping::ascii(KEY_I, false, 'i'),
            b'j' => KeyMapping::ascii(KEY_J, false, 'j'),
            b'k' => KeyMapping::ascii(KEY_K, false, 'k'),
            b'l' => KeyMapping::ascii(KEY_L, false, 'l'),
            b'm' => KeyMapping::ascii(KEY_M, false, 'm'),
            b'n' => KeyMapping::ascii(KEY_N, false, 'n'),
            b'o' => KeyMapping::ascii(KEY_O, false, 'o'),
            b'p' => KeyMapping::ascii(KEY_P, false, 'p'),
            b'q' => KeyMapping::ascii(KEY_Q, false, 'q'),
            b'r' => KeyMapping::ascii(KEY_R, false, 'r'),
            b's' => KeyMapping::ascii(KEY_S, false, 's'),
            b't' => KeyMapping::ascii(KEY_T, false, 't'),
            b'u' => KeyMapping::ascii(KEY_U, false, 'u'),
            b'v' => KeyMapping::ascii(KEY_V, false, 'v'),
            b'w' => KeyMapping::ascii(KEY_W, false, 'w'),
            b'x' => KeyMapping::ascii(KEY_X, false, 'x'),
            b'y' => KeyMapping::ascii(KEY_Y, false, 'y'),
            b'z' => KeyMapping::ascii(KEY_Z, false, 'z'),
            b'{' => KeyMapping::ascii(KEY_LEFTBRACE, true, '{'),
            b'|' => KeyMapping::ascii(KEY_BACKSLASH, true, '|'),
            b'}' => KeyMapping::ascii(KEY_RIGHTBRACE, true, '}'),
            b'~' => KeyMapping::ascii(KEY_GRAVE, true, '~'),
            _ => KeyMapping::text_only(ch),
        };
    }

    // Latin-1 supplement (0x00A0..=0x00FF) maps directly to Unicode U+00A0..U+00FF.
    if (0x00A0..=0x00FF).contains(&keysym)
        && let Some(ch) = char::from_u32(keysym)
    {
        return KeyMapping::text_only(ch);
    }

    // Direct X11 Unicode keysym encoding (0x0100_0100..=0x0110_FFFF).
    if (0x0100_0100..=0x0110_FFFF).contains(&keysym) {
        let cp = keysym - 0x0100_0000;
        if let Some(ch) = char::from_u32(cp)
            && !ch.is_control()
        {
            return KeyMapping::text_only(ch);
        }
        return KeyMapping::NONE;
    }

    match keysym {
        // TTY / Edit / Control keys
        0xFF08 => KeyMapping::key(KEY_BACKSPACE),
        0xFF09 | 0xFE20 => KeyMapping::key(KEY_TAB), // Tab, ISO_Left_Tab
        0xFF0D => KeyMapping::key(KEY_ENTER),        // Return
        0xFF13 => KeyMapping::key(KEY_PAUSE),        // Pause
        0xFF14 => KeyMapping::key(KEY_SCROLLLOCK),   // Scroll_Lock
        0xFF15 | 0xFF61 => KeyMapping::key(KEY_SYSRQ), // Sys_Req, Print
        0xFF1B => KeyMapping::key(KEY_ESC),          // Escape
        0xFFFF => KeyMapping::key(KEY_DELETE),       // Delete

        // Cursor & Navigation
        0xFF50 => KeyMapping::key(KEY_HOME),
        0xFF51 => KeyMapping::key(KEY_LEFT),
        0xFF52 => KeyMapping::key(KEY_UP),
        0xFF53 => KeyMapping::key(KEY_RIGHT),
        0xFF54 => KeyMapping::key(KEY_DOWN),
        0xFF55 => KeyMapping::key(KEY_PAGEUP),
        0xFF56 => KeyMapping::key(KEY_PAGEDOWN),
        0xFF57 => KeyMapping::key(KEY_END),
        0xFF63 => KeyMapping::key(KEY_INSERT),
        0xFF67 | 0xFF20 => KeyMapping::key(KEY_COMPOSE), // Menu, Multi_key
        0xFF7F => KeyMapping::key(KEY_NUMLOCK),

        // Keypad keys (both NumLock on and NumLock off variants)
        0xFF80 => KeyMapping::key(KEY_SPACE),        // KP_Space
        0xFF89 => KeyMapping::key(KEY_TAB),          // KP_Tab
        0xFF8D => KeyMapping::key(KEY_KPENTER),      // KP_Enter
        0xFF95 | 0xFFB7 => KeyMapping::key(KEY_KP7), // KP_Home / KP_7
        0xFF96 | 0xFFB4 => KeyMapping::key(KEY_KP4), // KP_Left / KP_4
        0xFF97 | 0xFFB8 => KeyMapping::key(KEY_KP8), // KP_Up / KP_8
        0xFF98 | 0xFFB6 => KeyMapping::key(KEY_KP6), // KP_Right / KP_6
        0xFF99 | 0xFFB2 => KeyMapping::key(KEY_KP2), // KP_Down / KP_2
        0xFF9A | 0xFFB9 => KeyMapping::key(KEY_KP9), // KP_Prior / KP_9
        0xFF9B | 0xFFB3 => KeyMapping::key(KEY_KP3), // KP_Next / KP_3
        0xFF9C | 0xFFB1 => KeyMapping::key(KEY_KP1), // KP_End / KP_1
        0xFF9D | 0xFFB5 => KeyMapping::key(KEY_KP5), // KP_Begin / KP_5
        0xFF9E | 0xFFB0 => KeyMapping::key(KEY_KP0), // KP_Insert / KP_0
        0xFF9F | 0xFFAE => KeyMapping::key(KEY_KPDOT), // KP_Delete / KP_Decimal
        0xFFAA => KeyMapping::key(KEY_KPASTERISK),
        0xFFAB => KeyMapping::key(KEY_KPPLUS),
        0xFFAD => KeyMapping::key(KEY_KPMINUS),
        0xFFAF => KeyMapping::key(KEY_KPSLASH),
        0xFFBD => KeyMapping::key(KEY_KPEQUAL),

        // Function keys F1..F12
        0xFFBE => KeyMapping::key(KEY_F1),
        0xFFBF => KeyMapping::key(KEY_F2),
        0xFFC0 => KeyMapping::key(KEY_F3),
        0xFFC1 => KeyMapping::key(KEY_F4),
        0xFFC2 => KeyMapping::key(KEY_F5),
        0xFFC3 => KeyMapping::key(KEY_F6),
        0xFFC4 => KeyMapping::key(KEY_F7),
        0xFFC5 => KeyMapping::key(KEY_F8),
        0xFFC6 => KeyMapping::key(KEY_F9),
        0xFFC7 => KeyMapping::key(KEY_F10),
        0xFFC8 => KeyMapping::key(KEY_F11),
        0xFFC9 => KeyMapping::key(KEY_F12),

        // Modifiers
        0xFFE1 => KeyMapping::key(KEY_LEFTSHIFT),
        0xFFE2 => KeyMapping::key(KEY_RIGHTSHIFT),
        0xFFE3 => KeyMapping::key(KEY_LEFTCTRL),
        0xFFE4 => KeyMapping::key(KEY_RIGHTCTRL),
        0xFFE5 => KeyMapping::key(KEY_CAPSLOCK),
        0xFFE7 | 0xFFE9 => KeyMapping::key(KEY_LEFTALT), // Meta_L / Alt_L
        0xFFE8 | 0xFFEA | 0xFE03 | 0xFF7E => KeyMapping::key(KEY_RIGHTALT), // Meta_R / Alt_R / ISO_Level3_Shift / Mode_switch
        0xFFEB => KeyMapping::key(KEY_LEFTMETA),                            // Super_L
        0xFFEC => KeyMapping::key(KEY_RIGHTMETA),                           // Super_R

        // XF86 media & power keys
        0x1008_FF11 => KeyMapping::key(KEY_VOLUMEDOWN),
        0x1008_FF12 => KeyMapping::key(KEY_MUTE),
        0x1008_FF13 => KeyMapping::key(KEY_VOLUMEUP),
        0x1008_FF2A => KeyMapping::key(KEY_POWER),

        // Common legacy X11 non-Latin-1 character keysyms
        0x20AC => KeyMapping::text_only('\u{20AC}'), // EuroSign
        0x01A1 => KeyMapping::text_only('\u{0104}'), // Aogonek
        0x01B1 => KeyMapping::text_only('\u{0105}'), // aogonek
        0x01A3 => KeyMapping::text_only('\u{0141}'), // Lstroke
        0x01B3 => KeyMapping::text_only('\u{0142}'), // lstroke
        0x01A6 => KeyMapping::text_only('\u{015A}'), // Sacute
        0x01B6 => KeyMapping::text_only('\u{015B}'), // sacute
        0x01A9 => KeyMapping::text_only('\u{0160}'), // Scaron
        0x01B9 => KeyMapping::text_only('\u{0161}'), // scaron
        0x01AE => KeyMapping::text_only('\u{017D}'), // Zcaron
        0x01BE => KeyMapping::text_only('\u{017E}'), // zcaron
        0x01C6 => KeyMapping::text_only('\u{0106}'), // Cacute
        0x01E6 => KeyMapping::text_only('\u{0107}'), // cacute
        0x01C8 => KeyMapping::text_only('\u{010C}'), // Ccaron
        0x01E8 => KeyMapping::text_only('\u{010D}'), // ccaron
        0x01D1 => KeyMapping::text_only('\u{0143}'), // Nacute
        0x01F1 => KeyMapping::text_only('\u{0144}'), // nacute
        0x01D2 => KeyMapping::text_only('\u{0147}'), // Ncaron
        0x01F2 => KeyMapping::text_only('\u{0148}'), // ncaron
        0x02A9 => KeyMapping::text_only('\u{0130}'), // Iabovedot (Turkish)
        0x02B9 => KeyMapping::text_only('\u{0131}'), // idotless (Turkish)
        0x02AB => KeyMapping::text_only('\u{011E}'), // Gbreve (Turkish)
        0x02BB => KeyMapping::text_only('\u{011F}'), // gbreve (Turkish)
        0x02AA => KeyMapping::text_only('\u{015E}'), // Scedilla (Turkish)
        0x02BA => KeyMapping::text_only('\u{015F}'), // scedilla (Turkish)
        0x13BC => KeyMapping::text_only('\u{0152}'), // OE
        0x13BD => KeyMapping::text_only('\u{0153}'), // oe
        0x13BE => KeyMapping::text_only('\u{0178}'), // Ydiaeresis
        0x0AA2 => KeyMapping::text_only('\u{2002}'), // enspace
        0x0AA9 => KeyMapping::text_only('\u{2014}'), // emdash
        0x0AAA => KeyMapping::text_only('\u{2013}'), // endash
        0x0AAE => KeyMapping::text_only('\u{2026}'), // ellipsis
        0x0AD0 => KeyMapping::text_only('\u{2018}'), // leftsinglequotemark
        0x0AD1 => KeyMapping::text_only('\u{2019}'), // rightsinglequotemark
        0x0AD2 => KeyMapping::text_only('\u{201C}'), // leftdoublequotemark
        0x0AD3 => KeyMapping::text_only('\u{201D}'), // rightdoublequotemark

        _ => KeyMapping::NONE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_printable_ascii_to_evdev_and_char() {
        for b in 0x20u8..=0x7Eu8 {
            let m = map_keysym(u32::from(b));
            assert!(m.code.is_some(), "missing evdev code for ASCII 0x{b:02x}");
            assert_eq!(m.text, Some(char::from(b)));
            assert!(m.us_shift.is_some());
        }
    }

    #[test]
    fn maps_navigation_function_modifier_and_keypad_keysyms() {
        assert_eq!(map_keysym(0xFF08).code, Some(KEY_BACKSPACE));
        assert_eq!(map_keysym(0xFF09).code, Some(KEY_TAB));
        assert_eq!(map_keysym(0xFF0D).code, Some(KEY_ENTER));
        assert_eq!(map_keysym(0xFF1B).code, Some(KEY_ESC));
        assert_eq!(map_keysym(0xFFFF).code, Some(KEY_DELETE));
        assert_eq!(map_keysym(0xFF51).code, Some(KEY_LEFT));
        assert_eq!(map_keysym(0xFF52).code, Some(KEY_UP));
        assert_eq!(map_keysym(0xFF53).code, Some(KEY_RIGHT));
        assert_eq!(map_keysym(0xFF54).code, Some(KEY_DOWN));
        assert_eq!(map_keysym(0xFFBE).code, Some(KEY_F1));
        assert_eq!(map_keysym(0xFFC9).code, Some(KEY_F12));
        assert_eq!(map_keysym(0xFFE1).code, Some(KEY_LEFTSHIFT));
        assert_eq!(map_keysym(0xFFE3).code, Some(KEY_LEFTCTRL));
        assert_eq!(map_keysym(0xFFE9).code, Some(KEY_LEFTALT));
        assert_eq!(map_keysym(0xFFEB).code, Some(KEY_LEFTMETA));
        assert_eq!(map_keysym(0xFF8D).code, Some(KEY_KPENTER));
        assert_eq!(map_keysym(0xFFB0).code, Some(KEY_KP0));
        assert_eq!(map_keysym(0x1008_FF12).code, Some(KEY_MUTE));
    }

    #[test]
    fn maps_latin1_legacy_and_unicode_keysyms() {
        assert_eq!(map_keysym(0x00E9).text, Some('é'));
        assert_eq!(map_keysym(0x00FC).text, Some('ü'));
        assert_eq!(map_keysym(0x20AC).text, Some('€'));
        assert_eq!(map_keysym(0x0100_0627).text, Some('ا'));
        assert_eq!(map_keysym(0x0100_03B1).text, Some('α'));
        assert_eq!(map_keysym(0x0101_0348).text, Some('\u{10348}'));
        assert_eq!(map_keysym(0xDEAD_BEEF), KeyMapping::NONE);
    }
}
