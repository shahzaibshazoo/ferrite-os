//! Colours: the 256 entry palette, the default colours and how a cell's style
//! turns into the two colours to paint.

use crate::cell::{Attrs, Color, Style};

/// An opaque colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// From `0xRRGGBB`.
    pub const fn from_u32(v: u32) -> Rgb {
        Rgb {
            r: (v >> 16) as u8,
            g: (v >> 8) as u8,
            b: v as u8,
        }
    }

    /// As an opaque `0xFFRRGGBB` pixel.
    pub const fn to_argb(self) -> u32 {
        0xFF00_0000 | (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }

    /// Two thirds of the way from `bg` to this colour, for faint text.
    fn faded(self, bg: Rgb) -> Rgb {
        let mix = |a: u8, b: u8| ((u16::from(a) * 2 + u16::from(b)) / 3) as u8;
        Rgb {
            r: mix(self.r, bg.r),
            g: mix(self.g, bg.g),
            b: mix(self.b, bg.b),
        }
    }

    /// Read a colour as written in operating system commands: `rgb:rr/gg/bb`
    /// with 1 to 4 digits each, or `#rgb`, `#rrggbb`, `#rrrgggbbb`,
    /// `#rrrrggggbbbb`.
    pub fn parse(s: &str) -> Option<Rgb> {
        fn hex(part: &str) -> Option<u32> {
            if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(part, 16).ok()
        }
        let mut out = [0u8; 3];
        if let Some(rest) = s.strip_prefix("rgb:") {
            let mut parts = rest.split('/');
            for c in &mut out {
                let part = parts.next()?;
                let max = (1u32 << (4 * part.len().min(4))) - 1;
                *c = (hex(part)? * 255 / max) as u8;
            }
            if parts.next().is_some() {
                return None;
            }
        } else {
            let rest = s.strip_prefix('#')?;
            if !rest.is_ascii() || rest.len() % 3 != 0 {
                return None;
            }
            let n = rest.len() / 3;
            for (i, c) in out.iter_mut().enumerate() {
                let v = hex(rest.get(i * n..(i + 1) * n)?)?;
                // The digits given are the most significant ones.
                *c = ((v << (4 * (4 - n))) >> 8) as u8;
            }
        }
        Some(Rgb {
            r: out[0],
            g: out[1],
            b: out[2],
        })
    }
}

/// All colours a terminal draws with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    /// The 256 numbered colours.
    pub indexed: [Rgb; 256],
    /// Default text colour.
    pub foreground: Rgb,
    /// Default background colour.
    pub background: Rgb,
    /// Cursor colour.
    pub cursor: Rgb,
}

impl Default for Palette {
    /// The colours of xterm.
    fn default() -> Self {
        const BASE: [u32; 16] = [
            0x000000, 0xCD0000, 0x00CD00, 0xCDCD00, 0x0000EE, 0xCD00CD, 0x00CDCD, 0xE5E5E5,
            0x7F7F7F, 0xFF0000, 0x00FF00, 0xFFFF00, 0x5C5CFF, 0xFF00FF, 0x00FFFF, 0xFFFFFF,
        ];
        let mut indexed = [Rgb::default(); 256];
        for (i, c) in indexed.iter_mut().enumerate() {
            *c = match i {
                0..16 => Rgb::from_u32(BASE[i]),
                16..232 => {
                    let n = i - 16;
                    let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
                    Rgb {
                        r: level(n / 36),
                        g: level(n / 6 % 6),
                        b: level(n % 6),
                    }
                }
                _ => {
                    let v = (8 + 10 * (i - 232)) as u8;
                    Rgb { r: v, g: v, b: v }
                }
            };
        }
        Palette {
            indexed,
            foreground: Rgb::from_u32(0xE5E5E5),
            background: Rgb::from_u32(0x000000),
            cursor: Rgb::from_u32(0xE5E5E5),
        }
    }
}

impl Palette {
    /// The colour for `color`, with `default` for [`Color::Default`].
    pub fn color(&self, color: Color, default: Rgb) -> Rgb {
        match color {
            Color::Default => default,
            Color::Indexed(i) => self.indexed[usize::from(i)],
            Color::Rgb(r, g, b) => Rgb { r, g, b },
        }
    }

    /// Foreground and background to paint a cell with, after inverse, faint,
    /// hidden and the screen wide reverse mode. `bold_is_bright` shows bold
    /// text in the first eight colours with the bright ones.
    pub fn resolve(&self, style: &Style, reverse_screen: bool, bold_is_bright: bool) -> (Rgb, Rgb) {
        let attrs = style.attrs;
        let fg_color = match style.fg {
            Color::Indexed(i) if i < 8 && bold_is_bright && attrs.contains(Attrs::BOLD) => {
                Color::Indexed(i + 8)
            }
            other => other,
        };
        let mut fg = self.color(fg_color, self.foreground);
        let mut bg = self.color(style.bg, self.background);
        if attrs.contains(Attrs::INVERSE) != reverse_screen {
            core::mem::swap(&mut fg, &mut bg);
        }
        if attrs.contains(Attrs::DIM) {
            fg = fg.faded(bg);
        }
        if attrs.contains(Attrs::HIDDEN) {
            fg = bg;
        }
        (fg, bg)
    }
}
