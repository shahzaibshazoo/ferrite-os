//! Windows and OS/2 bitmaps.

use crate::error::{Error, Result};
use crate::image::{Image, opaque, premultiply};
use crate::limits::{Budget, Limits, try_extend, try_vec};
use crate::util::Reader;
use alloc::vec::Vec;

const RGB: u32 = 0;
const RLE8: u32 = 1;
const RLE4: u32 = 2;
const BITFIELDS: u32 = 3;
const ALPHA_BITFIELDS: u32 = 6;

/// "BM" alone is weak, so the header size must be one that exists.
pub(crate) fn looks_like(data: &[u8]) -> bool {
    data.starts_with(b"BM")
        && match data.get(14..18) {
            Some(&[a, b, c, d]) => {
                matches!(
                    u32::from_le_bytes([a, b, c, d]),
                    12 | 40 | 52 | 56 | 64 | 108 | 124
                )
            }
            _ => true,
        }
}

struct Header {
    width: u32,
    height: u32,
    top_down: bool,
    bpp: u16,
    compression: u32,
    /// Red, green, blue and alpha bits of 16 and 32 bit pixels.
    masks: [u32; 4],
    /// Size of one palette entry, its number of entries and its position.
    palette_entry: usize,
    palette_len: usize,
    palette_at: usize,
    data_at: usize,
}

fn read_header(data: &[u8]) -> Result<Header> {
    let cut = Error::Truncated;
    let mut r = Reader::new(data);
    if r.array::<2>() != Some(*b"BM") {
        return Err(cut);
    }
    r.bytes(8).ok_or(cut)?;
    let data_at = r.u32_le().ok_or(cut)? as usize;
    let size = r.u32_le().ok_or(cut)?;
    let core = size == 12;
    let (width, height, bpp);
    let mut compression = RGB;
    let mut colors_used = 0;
    let mut masks = [0; 4];
    if core {
        width = i64::from(r.u16_le().ok_or(cut)?);
        height = i64::from(r.u16_le().ok_or(cut)?);
        r.u16_le().ok_or(cut)?;
        bpp = r.u16_le().ok_or(cut)?;
    } else {
        if !matches!(size, 40 | 52 | 56 | 64 | 108 | 124) {
            return Err(Error::Unsupported("header version"));
        }
        width = i64::from(r.u32_le().ok_or(cut)? as i32);
        height = i64::from(r.u32_le().ok_or(cut)? as i32);
        r.u16_le().ok_or(cut)?;
        bpp = r.u16_le().ok_or(cut)?;
        compression = r.u32_le().ok_or(cut)?;
        r.bytes(12).ok_or(cut)?;
        colors_used = r.u32_le().ok_or(cut)?;
        r.u32_le().ok_or(cut)?;
    }
    if width <= 0 || height == 0 {
        return Err(Error::Damaged("image size"));
    }

    // The masks are part of the newer headers and follow the old one.
    let mut header_end = 14 + size as usize;
    let mask_count = match (size, compression) {
        (52, _) => 3,
        (56 | 108 | 124, _) => 4,
        (40, BITFIELDS) => 3,
        (40, ALPHA_BITFIELDS) => 4,
        _ => 0,
    };
    for mask in masks.iter_mut().take(mask_count) {
        *mask = r.u32_le().ok_or(cut)?;
    }
    if size == 40 {
        header_end += mask_count * 4;
    }

    let depth_ok = match compression {
        RGB => matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32),
        RLE8 => bpp == 8 && height > 0,
        RLE4 => bpp == 4 && height > 0,
        BITFIELDS | ALPHA_BITFIELDS => size != 64 && matches!(bpp, 16 | 32),
        _ => false,
    };
    if !depth_ok {
        return Err(Error::Unsupported("compression or bit depth"));
    }
    match compression {
        RGB => {
            // Alpha of plain 32 bit files counts only when a new header says so.
            let alpha = if bpp == 32 && size >= 108 {
                masks[3]
            } else {
                0
            };
            masks = if bpp == 16 {
                [0x7C00, 0x03E0, 0x001F, 0]
            } else {
                [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, alpha]
            };
        }
        BITFIELDS | ALPHA_BITFIELDS => {}
        _ => masks = [0; 4],
    }

    let palette_entry = if core { 3 } else { 4 };
    let palette_at = header_end;
    if data_at < palette_at {
        return Err(Error::Damaged("pixel data offset"));
    }
    let mut palette_len = 0;
    if bpp <= 8 {
        let most = 1usize << bpp;
        palette_len = match colors_used as usize {
            0 => most,
            n if n <= most => n,
            _ => return Err(Error::Damaged("palette size")),
        };
        // Some files store fewer entries than their header promises.
        palette_len = palette_len.min((data_at - palette_at) / palette_entry);
        if palette_len == 0 {
            return Err(Error::Damaged("palette is missing"));
        }
    }
    Ok(Header {
        width: u32::try_from(width).map_err(|_| Error::Damaged("image size"))?,
        height: u32::try_from(height.unsigned_abs()).map_err(|_| Error::TooLarge)?,
        top_down: height < 0,
        bpp,
        compression,
        masks,
        palette_entry,
        palette_len,
        palette_at,
        data_at,
    })
}

pub(crate) fn probe(data: &[u8]) -> Result<(u32, u32)> {
    let h = read_header(data)?;
    Ok((h.width, h.height))
}

/// One colour channel inside a 16 or 32 bit pixel.
#[derive(Clone, Copy)]
struct Field {
    shift: u32,
    max: u32,
}

impl Field {
    fn new(mask: u32) -> Result<Field> {
        if mask == 0 {
            return Ok(Field { shift: 0, max: 0 });
        }
        let shift = mask.trailing_zeros();
        let max = mask >> shift;
        if max & max.wrapping_add(1) != 0 {
            return Err(Error::Damaged("colour mask"));
        }
        Ok(Field { shift, max })
    }

    /// The channel scaled to 8 bits, `absent` when the mask is empty.
    #[inline]
    fn get(self, pixel: u32, absent: u8) -> u8 {
        if self.max == 0 {
            return absent;
        }
        let v = u64::from(pixel >> self.shift & self.max);
        let max = u64::from(self.max);
        ((v * 255 + max / 2) / max) as u8
    }
}

/// Converts one row and returns the number of pixels found in `row`.
fn convert_row(
    header: &Header,
    palette: &[u32],
    fields: &[Field; 4],
    row: &[u8],
    out: &mut [u32],
) -> Result<usize> {
    let bpp = usize::from(header.bpp);
    let have = out.len().min(row.len() * 8 / bpp);
    let out = &mut out[..have];
    match header.bpp {
        1 | 4 | 8 => {
            let per_byte = 8 / bpp;
            for (x, p) in out.iter_mut().enumerate() {
                let shift = 8 - bpp * (x % per_byte + 1);
                let index = usize::from(row[x / per_byte]) >> shift & ((1 << bpp) - 1);
                *p = *palette.get(index).ok_or(Error::Damaged("palette index"))?;
            }
        }
        24 => {
            for (p, s) in out.iter_mut().zip(row.as_chunks::<3>().0) {
                *p = opaque(s[2], s[1], s[0]);
            }
        }
        _ => {
            for (p, s) in out.iter_mut().zip(row.chunks_exact(bpp / 8)) {
                let v = s.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b));
                *p = premultiply(
                    fields[0].get(v, 0),
                    fields[1].get(v, 0),
                    fields[2].get(v, 0),
                    fields[3].get(v, 255),
                );
            }
        }
    }
    Ok(have)
}

/// Many writers declare an alpha channel and leave it zero everywhere. Taken
/// at its word such a picture would be invisible, so like web browsers we call
/// it opaque.
fn uses_alpha(header: &Header, pixels: &[u8], stride: usize) -> bool {
    let size = usize::from(header.bpp / 8);
    let line = header.width as usize * size;
    pixels
        .chunks(stride)
        .take(header.height as usize)
        .any(|row| {
            row[..row.len().min(line)].chunks_exact(size).any(|s| {
                s.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b)) & header.masks[3] != 0
            })
        })
}

/// Decodes run length encoded rows. True when the whole picture was described.
fn decode_rle(header: &Header, palette: &[u32], data: &[u8], image: &mut Image) -> Result<bool> {
    let (width, height) = (header.width as usize, header.height as usize);
    let four = header.compression == RLE4;
    let color = |i: u8| {
        palette
            .get(usize::from(i))
            .copied()
            .ok_or(Error::Damaged("palette index"))
    };
    let background = color(0)?;
    let mut r = Reader::new(data);
    // Position in file order: rows count from the bottom. `at` never goes back,
    // so skipped pixels can be filled with the first colour on the way.
    let mut at = 0usize;
    let total = width * height;
    let mut x = 0usize;
    let mut y = 0usize;
    let row_of = |y: usize| (height - 1 - y) * width;
    let skip_to = |image: &mut Image, at: &mut usize, target: usize| {
        let target = target.min(total);
        while *at < target {
            let (y, x) = (*at / width, *at % width);
            let n = (width - x).min(target - *at);
            let start = row_of(y) + x;
            image.pixels[start..start + n].fill(background);
            *at += n;
        }
    };
    // Writes one pixel and moves right. Pixels beyond the line are dropped.
    let put = |image: &mut Image, at: &mut usize, x: &mut usize, y: usize, c: u32| {
        if *x < width && y < height {
            image.pixels[row_of(y) + *x] = c;
            *x += 1;
            *at = y * width + *x;
        }
    };

    loop {
        let Some([count, value]) = r.array() else {
            return Ok(at >= total);
        };
        if count > 0 {
            let colors = if four {
                [color(value >> 4)?, color(value & 15)?]
            } else {
                [color(value)?; 2]
            };
            for i in 0..usize::from(count) {
                put(image, &mut at, &mut x, y, colors[i % 2]);
            }
            continue;
        }
        match value {
            // End of line.
            0 => {
                x = 0;
                y = (y + 1).min(height);
                skip_to(image, &mut at, y * width);
            }
            // End of bitmap.
            1 => {
                skip_to(image, &mut at, total);
                return Ok(true);
            }
            // Jump right and down.
            2 => {
                let Some([dx, dy]) = r.array() else {
                    return Ok(at >= total);
                };
                x = (x + usize::from(dx)).min(width);
                y = (y + usize::from(dy)).min(height);
                skip_to(image, &mut at, y * width + x);
            }
            // Literal pixels, padded to an even number of bytes.
            n => {
                let n = usize::from(n);
                let bytes = if four { n.div_ceil(2) } else { n };
                let have = bytes.min(r.rest().len());
                let literal = r.bytes(have).unwrap_or(&[]);
                for i in 0..n {
                    let index = if four {
                        literal.get(i / 2).map(|b| b >> (4 * (1 - i % 2)) & 15)
                    } else {
                        literal.get(i).copied()
                    };
                    let Some(index) = index else {
                        return Ok(false);
                    };
                    put(image, &mut at, &mut x, y, color(index)?);
                }
                if bytes % 2 == 1 && r.u8().is_none() {
                    return Ok(at >= total);
                }
            }
        }
    }
}

pub(crate) fn decode(data: &[u8], limits: &Limits) -> Result<(Image, bool)> {
    let header = read_header(data)?;
    limits.check_size(header.width, header.height)?;
    let pixels = data.get(header.data_at..).ok_or(Error::Truncated)?;
    if pixels.is_empty() {
        return Err(Error::Truncated);
    }

    let mut palette = [0u32; 256];
    let entries = data
        .get(header.palette_at..)
        .ok_or(Error::Truncated)?
        .chunks_exact(header.palette_entry);
    // `data_at` is inside the data, so all promised entries are too.
    for (slot, e) in palette.iter_mut().zip(entries.take(header.palette_len)) {
        *slot = opaque(e[2], e[1], e[0]);
    }
    let palette = &palette[..header.palette_len];

    let mut budget = Budget::new(limits);
    let mut image = Image::alloc(header.width, header.height, &mut budget)?;
    if header.compression == RLE8 || header.compression == RLE4 {
        let whole = decode_rle(&header, palette, pixels, &mut image)?;
        return Ok((image, !whole));
    }

    let mut fields = [Field { shift: 0, max: 0 }; 4];
    for (field, mask) in fields.iter_mut().zip(header.masks) {
        *field = Field::new(mask)?;
    }
    let width = header.width as usize;
    // Rows are padded to four bytes.
    let stride = (width as u64 * u64::from(header.bpp)).div_ceil(32) * 4;
    let stride = usize::try_from(stride).map_err(|_| Error::TooLarge)?;
    if header.masks[3] != 0 && !uses_alpha(&header, pixels, stride) {
        fields[3] = Field { shift: 0, max: 0 };
    }
    let mut rows = pixels.chunks(stride);
    let mut lines = image.pixels.chunks_exact_mut(width);
    let mut truncated = false;
    for _ in 0..header.height {
        let line = if header.top_down {
            lines.next()
        } else {
            lines.next_back()
        };
        let (Some(line), Some(row)) = (line, rows.next()) else {
            truncated = true;
            break;
        };
        if convert_row(&header, palette, &fields, row, line)? < width {
            truncated = true;
            break;
        }
    }
    Ok((image, truncated))
}

/// Encodes an image as a 24 bit bitmap. The format has no transparency, so the
/// image is laid over white.
pub fn encode_bmp(image: &Image) -> Result<Vec<u8>> {
    image.check()?;
    let width = image.width as usize;
    let stride = (width as u64 * 24).div_ceil(32) * 4;
    let size = stride * u64::from(image.height) + 54;
    let size32 = u32::try_from(size).map_err(|_| Error::TooLarge)?;
    let (Ok(w), Ok(h)) = (i32::try_from(image.width), i32::try_from(image.height)) else {
        return Err(Error::TooLarge);
    };

    let mut out = Vec::new();
    out.try_reserve_exact(size32 as usize)
        .map_err(|_| Error::OutOfMemory)?;
    try_extend(&mut out, b"BM")?;
    for v in [size32, 0, 54, 40, w as u32, h as u32] {
        try_extend(&mut out, &v.to_le_bytes())?;
    }
    // One plane of 24 bits.
    try_extend(&mut out, &[1, 0, 24, 0])?;
    // No compression, image size, 72 dpi in both directions, no palette.
    for v in [RGB, size32 - 54, 2835, 2835, 0, 0] {
        try_extend(&mut out, &v.to_le_bytes())?;
    }

    let mut row = try_vec(stride as usize, 0u8)?;
    for line in image.pixels.chunks_exact(width).rev() {
        for (d, &p) in row.as_chunks_mut::<3>().0.iter_mut().zip(line) {
            let [a, r, g, b] = p.to_be_bytes();
            let white = 255 - a;
            d.copy_from_slice(&[b, g, r].map(|c| c.saturating_add(white)));
        }
        try_extend(&mut out, &row)?;
    }
    Ok(out)
}
