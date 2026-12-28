//! The hand picked base colours of every theme and accent.
//!
//! Everything else is derived from these in `theme.rs`, so a new theme only
//! needs one [`Base`] entry.

use fe_gfx::Color;

/// The colours a theme is built from.
pub(crate) struct Base {
    pub dark: bool,
    pub desktop: u32,
    pub surface: u32,
    pub surface2: u32,
    pub surface3: u32,
    pub line: u32,
    pub line_strong: u32,
    pub text: u32,
    pub text2: u32,
    pub text3: u32,
}

/// The first six rows of the table in the design.
pub(crate) const CORE_LIGHT: Base = Base {
    dark: false,
    desktop: 0xD5DBE1,
    surface: 0xF7F9FB,
    surface2: 0xECF0F4,
    surface3: 0xE0E6EC,
    line: 0xCCD4DC,
    line_strong: 0xA9B4BF,
    text: 0x14181D,
    text2: 0x4D5966,
    text3: 0x78848F,
};

pub(crate) const CORE_DARK: Base = Base {
    dark: true,
    desktop: 0x0D1014,
    surface: 0x171B21,
    surface2: 0x1E232B,
    surface3: 0x29303A,
    line: 0x333C48,
    line_strong: 0x4A5665,
    text: 0xEEF2F6,
    text2: 0xA9B5C2,
    text3: 0x6F7C8A,
};

/// Blue grey, like the stone.
pub(crate) const BASALT: Base = Base {
    dark: true,
    desktop: 0x151B24,
    surface: 0x1F2632,
    surface2: 0x252E3C,
    surface3: 0x2F3949,
    line: 0x394456,
    line_strong: 0x536179,
    text: 0xEDF1F7,
    text2: 0xB2BED0,
    text3: 0x77849A,
};

/// Neutral white with warm grey lines.
pub(crate) const PAPER: Base = Base {
    dark: false,
    desktop: 0xE3E2DF,
    surface: 0xFFFFFF,
    surface2: 0xF5F5F3,
    surface3: 0xECEBE8,
    line: 0xDCDBD7,
    line_strong: 0xB4B3AD,
    text: 0x171717,
    text2: 0x52524E,
    text3: 0x84847D,
};

/// Dark green.
pub(crate) const MOSS: Base = Base {
    dark: true,
    desktop: 0x0C120E,
    surface: 0x151D17,
    surface2: 0x1B251E,
    surface3: 0x25322A,
    line: 0x2F3F34,
    line_strong: 0x475C4D,
    text: 0xECF2EC,
    text2: 0xA9BAAC,
    text3: 0x6E8273,
};

pub(crate) const HIGH_CONTRAST: Base = Base {
    dark: true,
    desktop: 0x000000,
    surface: 0x000000,
    surface2: 0x0C0C0C,
    surface3: 0x1C1C1C,
    line: 0x8F8F8F,
    line_strong: 0xFFFFFF,
    text: 0xFFFFFF,
    text2: 0xE8E8E8,
    text3: 0xA8A8A8,
};

/// One accent in its three forms: on light, on dark and for high contrast.
pub(crate) struct AccentColors {
    pub light: u32,
    pub dark: u32,
    pub high: u32,
}

pub(crate) const ENAMEL: AccentColors = AccentColors {
    light: 0x0B7358,
    dark: 0x3CC79A,
    high: 0x5CF2BE,
};
pub(crate) const COPPER: AccentColors = AccentColors {
    light: 0xA8481F,
    dark: 0xEE9268,
    high: 0xFFB08A,
};
pub(crate) const COBALT: AccentColors = AccentColors {
    light: 0x2857B4,
    dark: 0x7FAAF4,
    high: 0x9FC4FF,
};
pub(crate) const PLUM: AccentColors = AccentColors {
    light: 0x813C8E,
    dark: 0xCC93DA,
    high: 0xEDB2FA,
};
pub(crate) const AMBER: AccentColors = AccentColors {
    light: 0x865800,
    dark: 0xE5B148,
    high: 0xFFD257,
};
pub(crate) const STEEL: AccentColors = AccentColors {
    light: 0x47596D,
    dark: 0x9FB3CA,
    high: 0xC6DAF2,
};

/// Fixed meaning colours: copper, ok, warn, danger, info.
pub(crate) struct Status {
    pub copper: u32,
    pub ok: u32,
    pub warn: u32,
    pub danger: u32,
    pub info: u32,
}

pub(crate) const STATUS_LIGHT: Status = Status {
    copper: 0xB4532A,
    ok: 0x1F7A3D,
    warn: 0x9A6200,
    danger: 0xB4232A,
    info: 0x1F5FA8,
};

pub(crate) const STATUS_DARK: Status = Status {
    copper: 0xE08A5E,
    ok: 0x5CC97E,
    warn: 0xE3B341,
    danger: 0xF0716B,
    info: 0x6FA8F0,
};

pub(crate) const STATUS_HIGH: Status = Status {
    copper: 0xFFAA80,
    ok: 0x6FE897,
    warn: 0xFFD257,
    danger: 0xFF8C86,
    info: 0x92C4FF,
};

/// The sixteen terminal colours in the usual order, for dark backgrounds.
pub(crate) const TERMINAL_DARK: [u32; 16] = [
    0x2A313B, 0xEC7771, 0x63C684, 0xDDB04A, 0x74A9EC, 0xC592D8, 0x55C3BC, 0xC3CCD6, //
    0x7C8997, 0xFF9B95, 0x89DFA3, 0xF2CA6A, 0x99C3FF, 0xDEB1EE, 0x7DDED7, 0xF4F7FA,
];

/// For light backgrounds. "White" is a readable grey here, programs print
/// text in it and expect to see it.
pub(crate) const TERMINAL_LIGHT: [u32; 16] = [
    0x14181D, 0xAE232B, 0x1D7239, 0x835300, 0x1F5AA0, 0x843890, 0x0A6670, 0x646F7A, //
    0x55606B, 0xC22F36, 0x1F7F42, 0x925D00, 0x2769BC, 0x9A45A6, 0x0B747F, 0x7C8792,
];

pub(crate) const TERMINAL_HIGH: [u32; 16] = [
    0x333333, 0xFF8C86, 0x6FE897, 0xFFD257, 0x92C4FF, 0xEDB2FA, 0x6CEBE2, 0xE8E8E8, //
    0xA8A8A8, 0xFFB3AF, 0xA5F5BF, 0xFFE28F, 0xB9D9FF, 0xF6D0FF, 0xA8F7F1, 0xFFFFFF,
];

pub(crate) const fn hex(rgb: u32) -> Color {
    Color::hex(rgb)
}
