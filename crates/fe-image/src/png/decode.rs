//! PNG decoder. The compressed data is inflated in pieces and turned into
//! pixels row by row, so only two rows are held besides the result.

use super::{SIGNATURE, paeth};
use crate::error::{Error, Result};
use crate::image::{Image, opaque, premultiply};
use crate::limits::{Budget, Limits};
use crate::util::{Reader, crc32};
use alloc::vec::Vec;
use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

#[derive(Clone, Copy)]
struct Header {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
    interlaced: bool,
}

impl Header {
    fn channels(&self) -> usize {
        match self.color {
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 1,
        }
    }

    fn row_bytes(&self, width: usize) -> usize {
        (width * self.channels() * usize::from(self.depth)).div_ceil(8)
    }
}

struct Chunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    /// Checksum stored in the file, `None` when the file ends before it.
    crc: Option<u32>,
}

impl Chunk<'_> {
    /// False when the file ends inside the chunk.
    fn complete(&self) -> bool {
        self.crc.is_some()
    }

    /// Verifies the checksum of a complete chunk.
    fn check(&self) -> Result<()> {
        match self.crc {
            Some(crc) if crc != crc32(&[&self.kind, self.data]) => {
                Err(Error::Damaged("wrong chunk checksum"))
            }
            _ => Ok(()),
        }
    }
}

/// The next chunk, or `None` when not even its name is in the file.
fn next_chunk<'a>(r: &mut Reader<'a>) -> Result<Option<Chunk<'a>>> {
    let (Some(len), Some(kind)) = (r.u32_be(), r.array::<4>()) else {
        return Ok(None);
    };
    if len > 0x7FFF_FFFF {
        return Err(Error::Damaged("chunk length"));
    }
    if !kind.iter().all(u8::is_ascii_alphabetic) {
        return Err(Error::Damaged("chunk name"));
    }
    let len = len as usize;
    let data = r.bytes(len.min(r.rest().len())).unwrap_or(&[]);
    let crc = if data.len() == len { r.u32_be() } else { None };
    Ok(Some(Chunk { kind, data, crc }))
}

fn read_header(r: &mut Reader) -> Result<Header> {
    if r.array::<8>() != Some(SIGNATURE) {
        return Err(Error::Truncated);
    }
    let chunk = next_chunk(r)?.ok_or(Error::Truncated)?;
    if chunk.kind != *b"IHDR" {
        return Err(Error::Damaged("header chunk is missing"));
    }
    if !chunk.complete() {
        return Err(Error::Truncated);
    }
    chunk.check()?;
    if chunk.data.len() != 13 {
        return Err(Error::Damaged("header length"));
    }
    let mut d = Reader::new(chunk.data);
    let (Some(width), Some(height), Some([depth, color, comp, filter, interlace])) =
        (d.u32_be(), d.u32_be(), d.array())
    else {
        return Err(Error::Damaged("header length"));
    };
    let depth_ok = match color {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(depth, 8 | 16),
        _ => false,
    };
    if !depth_ok {
        return Err(Error::Damaged("colour type and bit depth"));
    }
    if comp != 0 || filter != 0 || interlace > 1 {
        return Err(Error::Unsupported(
            "compression, filter or interlace method",
        ));
    }
    if width == 0 || height == 0 || width > 0x7FFF_FFFF || height > 0x7FFF_FFFF {
        return Err(Error::Damaged("image size"));
    }
    Ok(Header {
        width,
        height,
        depth,
        color,
        interlaced: interlace == 1,
    })
}

pub(crate) fn probe(data: &[u8]) -> Result<(u32, u32)> {
    let h = read_header(&mut Reader::new(data))?;
    Ok((h.width, h.height))
}

/// How the bytes of a row become pixels.
// There is one of these per decode, so the size of the table does not matter.
#[expect(clippy::large_enum_variant)]
enum Colors {
    /// One sample per pixel looked up in a table: palette images and greyscale
    /// up to 8 bits. `len` is the number of valid entries.
    Table {
        table: [u32; 256],
        len: usize,
    },
    /// 16 bit greyscale with an optional transparent value.
    Gray16(Option<u16>),
    GrayAlpha,
    /// Truecolour with an optional transparent colour, at the file's depth.
    Rgb(Option<[u16; 3]>),
    Rgba,
}

/// 16 bit sample to the nearest 8 bit value.
#[inline]
fn narrow(hi: u8, lo: u8) -> u8 {
    let v = u32::from(u16::from_be_bytes([hi, lo]));
    ((v * 255 + 32895) >> 16) as u8
}

/// Writes the pixels of one unfiltered row into `out`, which yields exactly the
/// positions of this row.
fn convert_row<'a>(
    colors: &Colors,
    depth: u8,
    row: &[u8],
    out: impl Iterator<Item = &'a mut u32>,
) -> Result<()> {
    let wide = depth == 16;
    match colors {
        Colors::Table { table, len } => {
            if depth == 8 {
                for (p, &i) in out.zip(row) {
                    if usize::from(i) >= *len {
                        return Err(Error::Damaged("palette index"));
                    }
                    *p = table[usize::from(i)];
                }
            } else {
                let per_byte = usize::from(8 / depth);
                let mask = (1u8 << depth) - 1;
                for (i, p) in out.enumerate() {
                    let shift = 8 - usize::from(depth) * (i % per_byte + 1);
                    let v = usize::from(row[i / per_byte] >> shift & mask);
                    if v >= *len {
                        return Err(Error::Damaged("palette index"));
                    }
                    *p = table[v];
                }
            }
        }
        Colors::Gray16(key) => {
            for (p, s) in out.zip(row.as_chunks::<2>().0) {
                let v = narrow(s[0], s[1]);
                *p = if *key == Some(u16::from_be_bytes([s[0], s[1]])) {
                    0
                } else {
                    opaque(v, v, v)
                };
            }
        }
        Colors::GrayAlpha if wide => {
            for (p, s) in out.zip(row.as_chunks::<4>().0) {
                let v = narrow(s[0], s[1]);
                *p = premultiply(v, v, v, narrow(s[2], s[3]));
            }
        }
        Colors::GrayAlpha => {
            for (p, s) in out.zip(row.as_chunks::<2>().0) {
                *p = premultiply(s[0], s[0], s[0], s[1]);
            }
        }
        Colors::Rgb(key) if wide => {
            for (p, s) in out.zip(row.as_chunks::<6>().0) {
                let raw = [0, 2, 4].map(|i| u16::from_be_bytes([s[i], s[i + 1]]));
                *p = if *key == Some(raw) {
                    0
                } else {
                    opaque(narrow(s[0], s[1]), narrow(s[2], s[3]), narrow(s[4], s[5]))
                };
            }
        }
        Colors::Rgb(None) => {
            for (p, s) in out.zip(row.as_chunks::<3>().0) {
                *p = opaque(s[0], s[1], s[2]);
            }
        }
        Colors::Rgb(key) => {
            for (p, s) in out.zip(row.as_chunks::<3>().0) {
                let raw = [u16::from(s[0]), u16::from(s[1]), u16::from(s[2])];
                *p = if *key == Some(raw) {
                    0
                } else {
                    opaque(s[0], s[1], s[2])
                };
            }
        }
        Colors::Rgba if wide => {
            for (p, s) in out.zip(row.as_chunks::<8>().0) {
                *p = premultiply(
                    narrow(s[0], s[1]),
                    narrow(s[2], s[3]),
                    narrow(s[4], s[5]),
                    narrow(s[6], s[7]),
                );
            }
        }
        Colors::Rgba => {
            for (p, s) in out.zip(row.as_chunks::<4>().0) {
                *p = premultiply(s[0], s[1], s[2], s[3]);
            }
        }
    }
    Ok(())
}

/// Undoes the filter for a pixel width known at compile time, which lets the
/// compiler keep the previous pixel in registers.
fn unfilter_n<const N: usize>(kind: u8, row: &mut [u8], prev: &[u8]) {
    let mut a = [0u8; N];
    let mut c = [0u8; N];
    let pixels = row
        .as_chunks_mut::<N>()
        .0
        .iter_mut()
        .zip(prev.as_chunks::<N>().0);
    match kind {
        1 => {
            for (x, _) in pixels {
                for i in 0..N {
                    a[i] = x[i].wrapping_add(a[i]);
                    x[i] = a[i];
                }
            }
        }
        3 => {
            for (x, b) in pixels {
                for i in 0..N {
                    let avg = ((u16::from(a[i]) + u16::from(b[i])) / 2) as u8;
                    a[i] = x[i].wrapping_add(avg);
                    x[i] = a[i];
                }
            }
        }
        _ => {
            for (x, b) in pixels {
                for i in 0..N {
                    a[i] = x[i].wrapping_add(paeth(a[i], b[i], c[i]));
                    x[i] = a[i];
                    c[i] = b[i];
                }
            }
        }
    }
}

/// Undoes the filter of one row. `prev` is the row above, zero for the first
/// row. Both have the same length, a whole number of `bpp`.
fn unfilter(kind: u8, row: &mut [u8], prev: &[u8], bpp: usize) -> Result<()> {
    match kind {
        0 => {}
        2 => {
            for (x, &b) in row.iter_mut().zip(prev) {
                *x = x.wrapping_add(b);
            }
        }
        1 | 3 | 4 => match bpp {
            1 => unfilter_n::<1>(kind, row, prev),
            2 => unfilter_n::<2>(kind, row, prev),
            3 => unfilter_n::<3>(kind, row, prev),
            4 => unfilter_n::<4>(kind, row, prev),
            6 => unfilter_n::<6>(kind, row, prev),
            _ => unfilter_n::<8>(kind, row, prev),
        },
        _ => return Err(Error::Damaged("row filter")),
    }
    Ok(())
}

/// Where the pixels of one pass go: first column and row, then the steps.
type Pass = (usize, usize, usize, usize);

const ADAM7: [Pass; 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

/// Collects inflated bytes into rows and draws them.
struct Rows<'h> {
    header: &'h Header,
    colors: Colors,
    image: Image,
    /// Filter byte and data of the row being collected, and of the row above.
    /// The two change places after every row.
    cur: Vec<u8>,
    prev: Vec<u8>,
    fill: usize,
    passes: &'static [Pass],
    pass: usize,
    /// Size of the current pass in its own pixels.
    pass_width: usize,
    pass_height: usize,
    y: usize,
    finished_rows: usize,
}

impl<'h> Rows<'h> {
    fn new(header: &'h Header, colors: Colors, image: Image, budget: &mut Budget) -> Result<Self> {
        let longest = header.row_bytes(header.width as usize);
        let mut rows = Rows {
            header,
            colors,
            image,
            cur: budget.vec(longest + 1, 0)?,
            prev: budget.vec(longest + 1, 0)?,
            fill: 0,
            passes: if header.interlaced {
                &ADAM7
            } else {
                &[(0, 0, 1, 1)]
            },
            pass: 0,
            pass_width: 0,
            pass_height: 0,
            y: 0,
            finished_rows: 0,
        };
        rows.start_pass();
        Ok(rows)
    }

    /// Sets up the current pass, skipping passes without any pixel.
    fn start_pass(&mut self) {
        while let Some(&(x0, y0, dx, dy)) = self.passes.get(self.pass) {
            self.pass_width = (self.header.width as usize).saturating_sub(x0).div_ceil(dx);
            self.pass_height = (self.header.height as usize)
                .saturating_sub(y0)
                .div_ceil(dy);
            if self.pass_width > 0 && self.pass_height > 0 {
                break;
            }
            self.pass += 1;
        }
        self.y = 0;
        self.prev.fill(0);
    }

    fn done(&self) -> bool {
        self.pass >= self.passes.len()
    }

    fn feed(&mut self, mut data: &[u8]) -> Result<()> {
        while !self.done() && !data.is_empty() {
            let need = 1 + self.header.row_bytes(self.pass_width);
            let take = data.len().min(need - self.fill);
            self.cur[self.fill..self.fill + take].copy_from_slice(&data[..take]);
            self.fill += take;
            data = &data[take..];
            if self.fill == need {
                self.fill = 0;
                self.finish_row(need - 1)?;
            }
        }
        Ok(())
    }

    fn finish_row(&mut self, len: usize) -> Result<()> {
        let bpp = (self.header.channels() * usize::from(self.header.depth)).div_ceil(8);
        let (kind, row) = self.cur[..=len].split_at_mut(1);
        unfilter(kind[0], row, &self.prev[1..=len], bpp)?;

        let (x0, y0, dx, dy) = self.passes[self.pass];
        let width = self.header.width as usize;
        let start = (y0 + self.y * dy) * width;
        let line = &mut self.image.pixels[start..start + width];
        let depth = self.header.depth;
        if dx == 1 {
            convert_row(&self.colors, depth, row, line[x0..].iter_mut())?;
        } else {
            convert_row(&self.colors, depth, row, line[x0..].iter_mut().step_by(dx))?;
        }

        core::mem::swap(&mut self.cur, &mut self.prev);
        self.finished_rows += 1;
        self.y += 1;
        if self.y == self.pass_height {
            self.pass += 1;
            self.start_pass();
        }
        Ok(())
    }
}

/// Bytes the compressed stream may hold beyond the image before we stop looking.
const MAX_EXCESS: usize = 1 << 16;

struct Inflater {
    state: alloc::boxed::Box<InflateState>,
    out: Vec<u8>,
    ended: bool,
    excess: usize,
}

impl Inflater {
    fn feed(&mut self, mut input: &[u8], rows: &mut Rows) -> Result<()> {
        while !self.ended && self.excess <= MAX_EXCESS {
            let r = inflate(&mut self.state, input, &mut self.out, MZFlush::None);
            input = &input[r.bytes_consumed..];
            let produced = &self.out[..r.bytes_written];
            if rows.done() {
                self.excess += produced.len();
            } else {
                rows.feed(produced)?;
            }
            match r.status {
                Ok(MZStatus::StreamEnd) => self.ended = true,
                // `Buf` only says that more input is needed.
                Ok(_) | Err(MZError::Buf) => {}
                Err(_) => return Err(Error::Damaged("compressed data")),
            }
            // Output can still be pending when all input is taken, so go on
            // until a call does nothing.
            if r.bytes_consumed == 0 && r.bytes_written == 0 {
                break;
            }
        }
        Ok(())
    }
}

fn parse_trns(header: &Header, data: &[u8], colors: &mut Colors) -> Result<()> {
    let bad = Error::Damaged("transparency chunk");
    let sample = |i: usize| -> Result<u16> {
        match data.get(i * 2..i * 2 + 2) {
            Some(b) => Ok(u16::from_be_bytes([b[0], b[1]])),
            None => Err(bad),
        }
    };
    match colors {
        Colors::Table { table, len } if header.color == 3 => {
            if data.len() > *len {
                return Err(bad);
            }
            for (entry, &a) in table.iter_mut().zip(data) {
                let [_, r, g, b] = entry.to_be_bytes();
                *entry = premultiply(r, g, b, a);
            }
        }
        Colors::Table { table, len } => {
            let key = usize::from(sample(0)?);
            if key < *len {
                table[key] = 0;
            }
        }
        Colors::Gray16(key) => *key = Some(sample(0)?),
        Colors::Rgb(key) => *key = Some([sample(0)?, sample(1)?, sample(2)?]),
        // Images with a full alpha channel must not have this chunk.
        Colors::GrayAlpha | Colors::Rgba => {}
    }
    Ok(())
}

/// The table for greyscale images up to 8 bits, `None` colours otherwise.
fn initial_colors(header: &Header) -> Colors {
    match (header.color, header.depth) {
        (0, 16) => Colors::Gray16(None),
        (0, depth) => {
            let len = 1usize << depth;
            let mut table = [0; 256];
            for (i, entry) in table.iter_mut().take(len).enumerate() {
                let v = (i * 255 / (len - 1)) as u8;
                *entry = opaque(v, v, v);
            }
            Colors::Table { table, len }
        }
        (2, _) => Colors::Rgb(None),
        (3, _) => Colors::Table {
            table: [0; 256],
            len: 0,
        },
        (4, _) => Colors::GrayAlpha,
        _ => Colors::Rgba,
    }
}

pub(crate) fn decode(data: &[u8], limits: &Limits) -> Result<(Image, bool)> {
    let mut r = Reader::new(data);
    let header = read_header(&mut r)?;
    limits.check_size(header.width, header.height)?;
    let mut colors = initial_colors(&header);

    // Everything up to the first data chunk.
    let first_idat = loop {
        let chunk = next_chunk(&mut r)?.ok_or(Error::Truncated)?;
        match &chunk.kind {
            b"IDAT" => break chunk,
            b"PLTE" | b"tRNS" if !chunk.complete() => return Err(Error::Truncated),
            b"PLTE" => {
                chunk.check()?;
                let n = chunk.data.len() / 3;
                if chunk.data.len() % 3 != 0 || n == 0 || n > 256 {
                    return Err(Error::Damaged("palette size"));
                }
                // For truecolour images the palette is only a suggestion.
                if let Colors::Table { table, len } = &mut colors
                    && header.color == 3
                {
                    for (entry, c) in table.iter_mut().zip(chunk.data.as_chunks::<3>().0) {
                        *entry = opaque(c[0], c[1], c[2]);
                    }
                    *len = n;
                }
            }
            b"tRNS" => {
                chunk.check()?;
                parse_trns(&header, chunk.data, &mut colors)?;
            }
            b"IEND" => return Err(Error::Damaged("no image data")),
            b"IHDR" => return Err(Error::Damaged("second header chunk")),
            kind if kind[0].is_ascii_uppercase() => {
                return Err(Error::Unsupported("unknown critical chunk"));
            }
            _ => {}
        }
    };
    if matches!(colors, Colors::Table { len: 0, .. }) {
        return Err(Error::Damaged("palette is missing"));
    }

    let mut budget = Budget::new(limits);
    let image = Image::alloc(header.width, header.height, &mut budget)?;
    let mut rows = Rows::new(&header, colors, image, &mut budget)?;
    let mut inflater = Inflater {
        state: InflateState::new_boxed(DataFormat::Zlib),
        out: budget.vec(32 * 1024, 0)?,
        ended: false,
        excess: 0,
    };

    // The data chunks follow each other without anything in between.
    let mut chunk = Some(first_idat);
    let mut cut = false;
    let after = loop {
        match chunk {
            Some(c) if c.kind == *b"IDAT" => {
                c.check()?;
                inflater.feed(c.data, &mut rows)?;
                if !c.complete() {
                    cut = true;
                    break None;
                }
                chunk = next_chunk(&mut r)?;
            }
            other => {
                cut |= other.is_none();
                break other;
            }
        }
    };
    if !cut && (!rows.done() || !inflater.ended) {
        return Err(Error::Damaged("image data ends too early"));
    }
    if rows.finished_rows == 0 {
        return Err(Error::Truncated);
    }

    // Look for the end chunk. Extra chunks on the way do not matter.
    let mut chunk = after;
    let truncated = loop {
        match chunk {
            None => break true,
            Some(c) if c.kind == *b"IEND" => {
                c.check()?;
                break !c.complete();
            }
            Some(c) if c.kind == *b"IDAT" => return Err(Error::Damaged("data chunks are split")),
            Some(c) if !c.complete() => break true,
            Some(_) => chunk = next_chunk(&mut r)?,
        }
    };
    Ok((rows.image, truncated || cut))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_matches_the_standard_check_value() {
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
        // Splitting must not change the result, whatever the alignment.
        assert_eq!(crc32(&[b"12", b"3456789"]), 0xCBF4_3926);
        assert_eq!(crc32(&[b""]), 0);
        // The end chunk of every PNG file.
        assert_eq!(crc32(&[b"IEND"]), 0xAE42_6082);
    }

    #[test]
    fn sixteen_bit_samples_round_to_nearest() {
        assert_eq!(narrow(0, 0), 0);
        assert_eq!(narrow(0xFF, 0xFF), 255);
        for v in 0..=u16::MAX {
            let exact = (u32::from(v) * 255 + 32767) / 65535;
            let [hi, lo] = v.to_be_bytes();
            assert_eq!(u32::from(narrow(hi, lo)), exact, "sample {v}");
        }
    }
}
