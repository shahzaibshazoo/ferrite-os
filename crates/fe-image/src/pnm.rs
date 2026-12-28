//! Portable pixmaps (P3, P6) and graymaps (P2, P5).

use crate::error::{Error, Result};
use crate::image::{Image, opaque};
use crate::limits::{Budget, Limits};

pub(crate) fn looks_like(data: &[u8]) -> bool {
    matches!(data, [b'P', b'2' | b'3' | b'5' | b'6', c, ..] if c.is_ascii_whitespace() || *c == b'#')
}

struct Text<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Text<'_> {
    /// The next decimal number after white space and comments. `None` when the
    /// data ends before one.
    fn number(&mut self) -> Result<Option<u32>> {
        loop {
            match self.data.get(self.pos) {
                None => return Ok(None),
                Some(b'#') => {
                    while !matches!(self.data.get(self.pos), None | Some(b'\n' | b'\r')) {
                        self.pos += 1;
                    }
                }
                Some(c) if c.is_ascii_whitespace() => self.pos += 1,
                Some(_) => break,
            }
        }
        let mut value = 0u32;
        let start = self.pos;
        while let Some(c @ b'0'..=b'9') = self.data.get(self.pos) {
            value = value
                .checked_mul(10)
                .and_then(|v| v.checked_add(u32::from(c - b'0')))
                .ok_or(Error::Damaged("number too large"))?;
            self.pos += 1;
        }
        let ended_well = match self.data.get(self.pos) {
            None => true,
            Some(&c) => c.is_ascii_whitespace() || c == b'#',
        };
        if self.pos == start || !ended_well {
            return Err(Error::Damaged("expected a number"));
        }
        Ok(Some(value))
    }

    fn at_end(&self) -> bool {
        self.pos >= self.data.len()
    }
}

struct Header {
    kind: u8,
    width: u32,
    height: u32,
    max: u32,
}

fn read_header(text: &mut Text) -> Result<Header> {
    let Some(&[b'P', kind]) = text.data.get(..2) else {
        return Err(Error::Truncated);
    };
    text.pos = 2;
    let mut next = || -> Result<u32> {
        let v = text.number()?.ok_or(Error::Truncated)?;
        // A number that touches the end may be missing digits.
        if text.at_end() {
            return Err(Error::Truncated);
        }
        Ok(v)
    };
    let (width, height, max) = (next()?, next()?, next()?);
    if !(1..=65535).contains(&max) {
        return Err(Error::Damaged("maximum value"));
    }
    Ok(Header {
        kind,
        width,
        height,
        max,
    })
}

pub(crate) fn probe(data: &[u8]) -> Result<(u32, u32)> {
    let h = read_header(&mut Text { data, pos: 0 })?;
    Ok((h.width, h.height))
}

pub(crate) fn decode(data: &[u8], limits: &Limits) -> Result<(Image, bool)> {
    let mut text = Text { data, pos: 0 };
    let header = read_header(&mut text)?;
    limits.check_size(header.width, header.height)?;
    let binary = matches!(header.kind, b'5' | b'6');
    let color = matches!(header.kind, b'3' | b'6');
    let channels = if color { 3 } else { 1 };
    if binary {
        // Exactly one white space character separates header and samples.
        if !text.data[text.pos].is_ascii_whitespace() {
            return Err(Error::Damaged("header"));
        }
        text.pos += 1;
    }
    let mut image = Image::alloc(header.width, header.height, &mut Budget::new(limits))?;

    let max = header.max;
    let mut truncated = false;
    let mut decoded = 0;
    let wide = max > 255;
    'pixels: for p in &mut image.pixels {
        let mut rgb = [0u8; 3];
        for c in rgb.iter_mut().take(channels) {
            let sample = if binary {
                let n = if wide { 2 } else { 1 };
                let Some(bytes) = text.data.get(text.pos..text.pos + n) else {
                    truncated = true;
                    break 'pixels;
                };
                text.pos += n;
                bytes.iter().fold(0, |v, &b| v << 8 | u32::from(b))
            } else {
                let Some(v) = text.number()? else {
                    truncated = true;
                    break 'pixels;
                };
                // The file may be cut inside this last number.
                truncated |= text.at_end();
                v
            };
            if sample > max {
                return Err(Error::Damaged("sample above the maximum"));
            }
            *c = ((sample * 255 + max / 2) / max) as u8;
        }
        *p = if color {
            opaque(rgb[0], rgb[1], rgb[2])
        } else {
            opaque(rgb[0], rgb[0], rgb[0])
        };
        decoded += 1;
    }
    if decoded == 0 {
        return Err(Error::Truncated);
    }
    Ok((image, truncated))
}
