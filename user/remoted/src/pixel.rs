//! RFB pixel format representation and 8/16/32-bit LE/BE conversion.

use fe_ulib::prelude::*;

/// RFB wire `PIXEL_FORMAT` (16 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelFormat {
    /// Bits per pixel on the wire: `8`, `16`, or `32`.
    pub bits_per_pixel: u8,
    /// Significant color depth bits (`1..=bits_per_pixel`).
    pub depth: u8,
    /// Byte order of multi-byte pixels (`true` = big-endian, `false` = little-endian).
    pub big_endian: bool,
    /// True-color RGB channel encoding when `true`, 8-bit color map index when `false`.
    pub true_color: bool,
    /// Maximum red channel value.
    pub red_max: u16,
    /// Maximum green channel value.
    pub green_max: u16,
    /// Maximum blue channel value.
    pub blue_max: u16,
    /// Bit shift for red channel.
    pub red_shift: u8,
    /// Bit shift for green channel.
    pub green_shift: u8,
    /// Bit shift for blue channel.
    pub blue_shift: u8,
}

/// How ZRLE compressed pixels (`CPIXEL`, RFC 6143 §7.7.6) are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CPixelLayout {
    /// 1-byte pixel (8 bpp).
    Bytes1,
    /// 2-byte pixel (16 bpp).
    Bytes2,
    /// 3-byte pixel from least significant 24 bits of a 32-bit true-color pixel.
    Bytes3Low,
    /// 3-byte pixel from most significant 24 bits of a 32-bit true-color pixel.
    Bytes3High,
    /// Full 4-byte pixel (32 bpp).
    Bytes4,
}

impl CPixelLayout {
    /// Byte width of one compressed pixel.
    pub const fn byte_len(self) -> usize {
        match self {
            CPixelLayout::Bytes1 => 1,
            CPixelLayout::Bytes2 => 2,
            CPixelLayout::Bytes3Low | CPixelLayout::Bytes3High => 3,
            CPixelLayout::Bytes4 => 4,
        }
    }
}

impl Default for PixelFormat {
    fn default() -> Self {
        Self::DEFAULT_BGRA32_LE
    }
}

impl PixelFormat {
    /// Default 32-bit little-endian true-color format matching Ferrite `0xAARRGGBB`.
    pub const DEFAULT_BGRA32_LE: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        depth: 24,
        big_endian: false,
        true_color: true,
        red_max: 255,
        green_max: 255,
        blue_max: 255,
        red_shift: 16,
        green_shift: 8,
        blue_shift: 0,
    };

    /// Parse a 16-byte RFB `PIXEL_FORMAT` and validate all fields.
    pub fn from_bytes(bytes: &[u8; 16]) -> Option<PixelFormat> {
        let pf = PixelFormat {
            bits_per_pixel: bytes[0],
            depth: bytes[1],
            big_endian: bytes[2] != 0,
            true_color: bytes[3] != 0,
            red_max: u16::from_be_bytes([bytes[4], bytes[5]]),
            green_max: u16::from_be_bytes([bytes[6], bytes[7]]),
            blue_max: u16::from_be_bytes([bytes[8], bytes[9]]),
            red_shift: bytes[10],
            green_shift: bytes[11],
            blue_shift: bytes[12],
        };
        pf.validate().then_some(pf)
    }

    /// Encode this `PIXEL_FORMAT` into 16 wire bytes.
    pub fn to_bytes(self) -> [u8; 16] {
        let rm = self.red_max.to_be_bytes();
        let gm = self.green_max.to_be_bytes();
        let bm = self.blue_max.to_be_bytes();
        [
            self.bits_per_pixel,
            self.depth,
            u8::from(self.big_endian),
            u8::from(self.true_color),
            rm[0],
            rm[1],
            gm[0],
            gm[1],
            bm[0],
            bm[1],
            self.red_shift,
            self.green_shift,
            self.blue_shift,
            0,
            0,
            0,
        ]
    }

    /// Check that bit widths, shifts, and channel ranges are valid and safe.
    pub fn validate(&self) -> bool {
        if !matches!(self.bits_per_pixel, 8 | 16 | 32) {
            return false;
        }
        if self.depth == 0 || self.depth > self.bits_per_pixel {
            return false;
        }
        if !self.true_color {
            // Color-map mode is supported for 8-bit pixels (256-entry RGB332 map).
            return self.bits_per_pixel == 8;
        }
        let bpp = u32::from(self.bits_per_pixel);
        for (max, shift) in [
            (self.red_max, self.red_shift),
            (self.green_max, self.green_shift),
            (self.blue_max, self.blue_shift),
        ] {
            if u32::from(shift) >= bpp {
                return false;
            }
            let bits = 16 - max.leading_zeros();
            if u32::from(shift) + bits > bpp {
                return false;
            }
        }
        true
    }

    /// Bytes per uncompressed pixel (`1`, `2`, or `4`).
    #[inline]
    pub const fn bytes_per_pixel(&self) -> usize {
        (self.bits_per_pixel / 8) as usize
    }

    /// True when the format matches native Ferrite `0x00RRGGBB` 32-bit LE directly.
    #[inline]
    pub const fn is_native_rgbx32_le(&self) -> bool {
        self.true_color
            && self.bits_per_pixel == 32
            && !self.big_endian
            && self.red_max == 255
            && self.green_max == 255
            && self.blue_max == 255
            && self.red_shift == 16
            && self.green_shift == 8
            && self.blue_shift == 0
    }

    /// Determine the RFC 6143 §7.7.6 `CPIXEL` layout for ZRLE.
    pub fn cpixel_layout(&self) -> CPixelLayout {
        match self.bits_per_pixel {
            8 => CPixelLayout::Bytes1,
            16 => CPixelLayout::Bytes2,
            32 => {
                if self.true_color && self.depth <= 24 {
                    let mask = ((self.red_max as u32) << self.red_shift)
                        | ((self.green_max as u32) << self.green_shift)
                        | ((self.blue_max as u32) << self.blue_shift);
                    if mask & 0xFF00_0000 == 0 {
                        CPixelLayout::Bytes3Low
                    } else if mask & 0x0000_00FF == 0 {
                        CPixelLayout::Bytes3High
                    } else {
                        CPixelLayout::Bytes4
                    }
                } else {
                    CPixelLayout::Bytes4
                }
            }
            _ => CPixelLayout::Bytes4,
        }
    }

    /// Convert a Ferrite `0xAARRGGBB` pixel into a packed numeric pixel value.
    #[inline]
    pub fn encode_pixel(&self, argb: u32) -> u32 {
        let r = (argb >> 16) & 0xFF;
        let g = (argb >> 8) & 0xFF;
        let b = argb & 0xFF;
        if !self.true_color {
            // Fixed 256-entry RGB332 palette index.
            let r3 = (r * 7 + 127) / 255;
            let g3 = (g * 7 + 127) / 255;
            let b2 = (b * 3 + 127) / 255;
            return (r3 << 5) | (g3 << 2) | b2;
        }
        let rs = scale_channel(r, self.red_max);
        let gs = scale_channel(g, self.green_max);
        let bs = scale_channel(b, self.blue_max);
        (rs << self.red_shift) | (gs << self.green_shift) | (bs << self.blue_shift)
    }

    /// Append one encoded pixel value in the format's byte order.
    #[inline]
    pub fn write_encoded_pixel(&self, packed: u32, out: &mut Vec<u8>) {
        match self.bits_per_pixel {
            8 => out.push(packed as u8),
            16 => {
                let v = packed as u16;
                let bytes = if self.big_endian {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                };
                out.extend_from_slice(&bytes);
            }
            _ => {
                let bytes = if self.big_endian {
                    packed.to_be_bytes()
                } else {
                    packed.to_le_bytes()
                };
                out.extend_from_slice(&bytes);
            }
        }
    }

    /// Convert and append one Ferrite `0xAARRGGBB` pixel.
    #[inline]
    pub fn write_pixel(&self, argb: u32, out: &mut Vec<u8>) {
        self.write_encoded_pixel(self.encode_pixel(argb), out);
    }

    /// Convert and append a slice of Ferrite `0xAARRGGBB` pixels.
    pub fn write_pixels(&self, src: &[u32], out: &mut Vec<u8>) {
        out.reserve(src.len() * self.bytes_per_pixel());
        if self.is_native_rgbx32_le() {
            for &p in src {
                out.extend_from_slice(&(p & 0x00FF_FFFF).to_le_bytes());
            }
            return;
        }
        for &p in src {
            self.write_encoded_pixel(self.encode_pixel(p), out);
        }
    }

    /// Write one already-encoded pixel in ZRLE `CPIXEL` format.
    #[inline]
    pub fn write_encoded_cpixel(&self, packed: u32, layout: CPixelLayout, out: &mut Vec<u8>) {
        match layout {
            CPixelLayout::Bytes1 => out.push(packed as u8),
            CPixelLayout::Bytes2 => {
                let v = packed as u16;
                let b = if self.big_endian {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                };
                out.extend_from_slice(&b);
            }
            CPixelLayout::Bytes3Low => {
                let b = if self.big_endian {
                    packed.to_be_bytes()
                } else {
                    packed.to_le_bytes()
                };
                if self.big_endian {
                    out.extend_from_slice(&b[1..4]);
                } else {
                    out.extend_from_slice(&b[0..3]);
                }
            }
            CPixelLayout::Bytes3High => {
                let b = if self.big_endian {
                    packed.to_be_bytes()
                } else {
                    packed.to_le_bytes()
                };
                if self.big_endian {
                    out.extend_from_slice(&b[0..3]);
                } else {
                    out.extend_from_slice(&b[1..4]);
                }
            }
            CPixelLayout::Bytes4 => {
                let b = if self.big_endian {
                    packed.to_be_bytes()
                } else {
                    packed.to_le_bytes()
                };
                out.extend_from_slice(&b);
            }
        }
    }

    /// Decode a wire pixel back into a packed numeric pixel value.
    #[inline]
    pub fn read_encoded_pixel(&self, bytes: &[u8]) -> Option<u32> {
        match self.bits_per_pixel {
            8 => bytes.first().copied().map(u32::from),
            16 => {
                let arr: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
                let v = if self.big_endian {
                    u16::from_be_bytes(arr)
                } else {
                    u16::from_le_bytes(arr)
                };
                Some(u32::from(v))
            }
            32 => {
                let arr: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
                let v = if self.big_endian {
                    u32::from_be_bytes(arr)
                } else {
                    u32::from_le_bytes(arr)
                };
                Some(v)
            }
            _ => None,
        }
    }

    /// Decode a ZRLE `CPIXEL` back into a packed numeric pixel value.
    #[inline]
    pub fn read_encoded_cpixel(&self, bytes: &[u8], layout: CPixelLayout) -> Option<u32> {
        match layout {
            CPixelLayout::Bytes1 => bytes.first().copied().map(u32::from),
            CPixelLayout::Bytes2 => {
                let arr: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
                let v = if self.big_endian {
                    u16::from_be_bytes(arr)
                } else {
                    u16::from_le_bytes(arr)
                };
                Some(u32::from(v))
            }
            CPixelLayout::Bytes3Low => {
                let s = bytes.get(..3)?;
                let arr = if self.big_endian {
                    [0, s[0], s[1], s[2]]
                } else {
                    [s[0], s[1], s[2], 0]
                };
                Some(if self.big_endian {
                    u32::from_be_bytes(arr)
                } else {
                    u32::from_le_bytes(arr)
                })
            }
            CPixelLayout::Bytes3High => {
                let s = bytes.get(..3)?;
                let arr = if self.big_endian {
                    [s[0], s[1], s[2], 0]
                } else {
                    [0, s[0], s[1], s[2]]
                };
                Some(if self.big_endian {
                    u32::from_be_bytes(arr)
                } else {
                    u32::from_le_bytes(arr)
                })
            }
            CPixelLayout::Bytes4 => {
                let arr: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
                Some(if self.big_endian {
                    u32::from_be_bytes(arr)
                } else {
                    u32::from_le_bytes(arr)
                })
            }
        }
    }

    /// Convert a packed pixel value back into an opaque `0xFFRRGGBB` Ferrite pixel.
    pub fn decode_to_argb(&self, packed: u32) -> u32 {
        if !self.true_color {
            let idx = packed & 0xFF;
            let r = ((idx >> 5) & 7) * 255 / 7;
            let g = ((idx >> 2) & 7) * 255 / 7;
            let b = (idx & 3) * 255 / 3;
            return 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
        let r = unscale_channel(
            (packed >> self.red_shift) & u32::from(self.red_max),
            self.red_max,
        );
        let g = unscale_channel(
            (packed >> self.green_shift) & u32::from(self.green_max),
            self.green_max,
        );
        let b = unscale_channel(
            (packed >> self.blue_shift) & u32::from(self.blue_max),
            self.blue_max,
        );
        0xFF00_0000 | (r << 16) | (g << 8) | b
    }

    /// Build the 256-entry RGB332 `SetColourMapEntries` payload (16-bit R, G, B per entry).
    pub fn default_colour_map_rgb16() -> Vec<(u16, u16, u16)> {
        let mut map = Vec::with_capacity(256);
        for idx in 0u32..256 {
            let r = (((idx >> 5) & 7) * 65535 / 7) as u16;
            let g = (((idx >> 2) & 7) * 65535 / 7) as u16;
            let b = ((idx & 3) * 65535 / 3) as u16;
            map.push((r, g, b));
        }
        map
    }
}

#[inline]
fn scale_channel(c8: u32, max: u16) -> u32 {
    match max {
        0 => 0,
        255 => c8,
        m => (c8 * u32::from(m) + 127) / 255,
    }
}

#[inline]
fn unscale_channel(v: u32, max: u16) -> u32 {
    match max {
        0 => 0,
        255 => v & 0xFF,
        m => (v * 255 + u32::from(m) / 2) / u32::from(m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_formats_roundtrip_all_depths_and_endianness() {
        let formats = [
            PixelFormat::DEFAULT_BGRA32_LE,
            PixelFormat {
                big_endian: true,
                ..PixelFormat::DEFAULT_BGRA32_LE
            },
            PixelFormat {
                bits_per_pixel: 32,
                depth: 24,
                big_endian: false,
                true_color: true,
                red_max: 255,
                green_max: 255,
                blue_max: 255,
                red_shift: 24,
                green_shift: 16,
                blue_shift: 8,
            },
            PixelFormat {
                bits_per_pixel: 32,
                depth: 24,
                big_endian: true,
                true_color: true,
                red_max: 255,
                green_max: 255,
                blue_max: 255,
                red_shift: 24,
                green_shift: 16,
                blue_shift: 8,
            },
            PixelFormat {
                bits_per_pixel: 16,
                depth: 16,
                big_endian: false,
                true_color: true,
                red_max: 31,
                green_max: 63,
                blue_max: 31,
                red_shift: 11,
                green_shift: 5,
                blue_shift: 0,
            },
            PixelFormat {
                bits_per_pixel: 16,
                depth: 16,
                big_endian: true,
                true_color: true,
                red_max: 31,
                green_max: 63,
                blue_max: 31,
                red_shift: 11,
                green_shift: 5,
                blue_shift: 0,
            },
            PixelFormat {
                bits_per_pixel: 8,
                depth: 8,
                big_endian: false,
                true_color: true,
                red_max: 7,
                green_max: 7,
                blue_max: 3,
                red_shift: 5,
                green_shift: 2,
                blue_shift: 0,
            },
            PixelFormat {
                bits_per_pixel: 8,
                depth: 8,
                big_endian: true,
                true_color: false,
                red_max: 0,
                green_max: 0,
                blue_max: 0,
                red_shift: 0,
                green_shift: 0,
                blue_shift: 0,
            },
        ];
        let samples = [
            0xFF00_0000,
            0xFFFF_FFFF,
            0xFF12_3456,
            0xFFAA_55CC,
            0xFF00_FF00,
        ];
        for pf in formats {
            assert!(pf.validate());
            assert_eq!(PixelFormat::from_bytes(&pf.to_bytes()), Some(pf));
            let layout = pf.cpixel_layout();
            for &argb in &samples {
                let packed = pf.encode_pixel(argb);
                let mut raw = Vec::new();
                pf.write_encoded_pixel(packed, &mut raw);
                assert_eq!(raw.len(), pf.bytes_per_pixel());
                assert_eq!(pf.read_encoded_pixel(&raw), Some(packed));

                let mut cp = Vec::new();
                pf.write_encoded_cpixel(packed, layout, &mut cp);
                assert_eq!(cp.len(), layout.byte_len());
                assert_eq!(pf.read_encoded_cpixel(&cp, layout), Some(packed));
            }
        }
    }

    #[test]
    fn rejects_invalid_pixel_formats() {
        let mut bad = PixelFormat::DEFAULT_BGRA32_LE;
        bad.bits_per_pixel = 24;
        assert!(!bad.validate());

        let mut bad_shift = PixelFormat::DEFAULT_BGRA32_LE;
        bad_shift.red_shift = 28;
        assert!(!bad_shift.validate());

        let mut bad_depth = PixelFormat::DEFAULT_BGRA32_LE;
        bad_depth.depth = 0;
        assert!(!bad_depth.validate());
    }
}
