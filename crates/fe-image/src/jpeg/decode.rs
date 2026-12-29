//! Markers, tables and scans.
//!
//! A sequential image is transformed block by block while it is read. For a
//! progressive image all coefficients are kept until the last scan.

use super::ZIGZAG;
use super::exif;
use super::huffman::{Bits, Huffman};
use super::idct::idct;
use super::render::{self, ColorSpace, Plane};
use crate::error::{Error, Result};
use crate::image::Image;
use crate::limits::{Budget, Limits};
use crate::util::Reader;
use alloc::boxed::Box;
use alloc::vec::Vec;

/// More scans than any real progressive file has. It bounds the time a tiny
/// hostile file can cost.
const MAX_SCANS: u32 = 128;

struct Component {
    id: u8,
    /// Sampling factors.
    h: usize,
    v: usize,
    quant_id: usize,
    /// Size in samples.
    width: usize,
    height: usize,
    /// Blocks per row and rows of blocks, padded to whole MCUs.
    stride: usize,
    rows: usize,
    /// Samples, `stride * 8` per line.
    samples: Vec<u8>,
    /// Coefficients of a progressive image, 64 per block.
    coefs: Vec<i16>,
    /// For each block, which AC coefficients are set, one bit for each
    /// position in file order. Later scans only have to visit those.
    nonzero: Vec<u64>,
    /// Quantization table, taken at the first scan of the component.
    quant: Option<[u16; 64]>,
    dc_pred: i32,
    dc_table: usize,
    ac_table: usize,
    scanned: bool,
}

impl Component {
    /// Blocks that carry picture, which is what a scan of one component covers.
    fn blocks(&self) -> (usize, usize) {
        (self.width.div_ceil(8), self.height.div_ceil(8))
    }
}

struct Frame {
    width: u32,
    height: u32,
    progressive: bool,
    components: Vec<Component>,
    h_max: usize,
    v_max: usize,
    mcus_x: usize,
    mcus_y: usize,
}

struct Scan {
    /// Indices into the components of the frame.
    components: [usize; 4],
    count: usize,
    start: usize,
    end: usize,
    high: u32,
    low: u32,
}

/// Where the first scan stopped in a file that is cut off. Everything after
/// `done` units in reading order is missing.
#[derive(Clone, Copy)]
struct Cut {
    done: usize,
    per_row: usize,
    unit_width: usize,
    unit_height: usize,
}

#[derive(Default)]
struct Tables {
    dc: [Option<Box<Huffman>>; 4],
    ac: [Option<Box<Huffman>>; 4],
    /// In file order.
    quant: [Option<[u16; 64]>; 4],
    restart_interval: usize,
}

struct Decoder<'a> {
    data: &'a [u8],
    tables: Tables,
    frame: Option<Frame>,
    jfif: bool,
    adobe: Option<u8>,
    orientation: u8,
    scans: u32,
    cut: Option<Cut>,
    truncated: bool,
    budget: Budget,
}

/// Why a scan stopped early.
enum Stop {
    /// The data ends.
    Incomplete,
    Failed(Error),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        Stop::Failed(e)
    }
}

/// The next marker at or after `pos`, with the position behind it. Bytes that
/// are not part of a marker are skipped.
fn next_marker(data: &[u8], mut pos: usize) -> Option<(u8, usize)> {
    loop {
        pos += data.get(pos..)?.iter().position(|&b| b == 0xFF)?;
        while data.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        match *data.get(pos)? {
            // A stuffed byte inside entropy coded data.
            0x00 => pos += 1,
            m => return Some((m, pos + 1)),
        }
    }
}

/// The payload of a segment with a length field, `None` when the file ends
/// inside it.
fn segment<'a>(r: &mut Reader<'a>) -> Result<Option<&'a [u8]>> {
    let Some(len) = r.u16_be() else {
        return Ok(None);
    };
    let len = usize::from(len)
        .checked_sub(2)
        .ok_or(Error::Damaged("segment length"))?;
    Ok(r.bytes(len))
}

fn is_unsupported_frame(marker: u8) -> bool {
    matches!(marker, 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF)
}

fn frame_size(payload: &[u8]) -> Result<(u32, u32)> {
    let mut r = Reader::new(payload);
    let (Some(precision), Some(height), Some(width)) = (r.u8(), r.u16_be(), r.u16_be()) else {
        return Err(Error::Damaged("frame header"));
    };
    if precision != 8 {
        return Err(Error::Unsupported("sample precision other than 8 bits"));
    }
    if height == 0 {
        return Err(Error::Unsupported("height defined after the first scan"));
    }
    if width == 0 {
        return Err(Error::Damaged("width is zero"));
    }
    Ok((u32::from(width), u32::from(height)))
}

/// Size of the picture as it will be decoded.
pub(crate) fn probe(data: &[u8]) -> Result<(u32, u32)> {
    let mut pos = 2;
    let mut orientation = 1;
    while let Some((marker, at)) = next_marker(data, pos) {
        pos = at;
        match marker {
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => return Err(Error::Damaged("no frame header")),
            m if is_unsupported_frame(m) => {
                return Err(Error::Unsupported("this JPEG coding process"));
            }
            _ => {}
        }
        let mut r = Reader::new(data);
        r.seek(at).ok_or(Error::Truncated)?;
        let Some(payload) = segment(&mut r)? else {
            break;
        };
        pos = r.pos();
        match marker {
            0xC0..=0xC2 => {
                let (w, h) = frame_size(payload)?;
                return Ok(if orientation >= 5 { (h, w) } else { (w, h) });
            }
            0xE1 => orientation = exif::orientation(payload).unwrap_or(orientation),
            _ => {}
        }
    }
    Err(Error::Truncated)
}

impl<'a> Decoder<'a> {
    fn quant_tables(&mut self, payload: &[u8]) -> Result<()> {
        let bad = Error::Damaged("quantization table");
        let mut r = Reader::new(payload);
        while let Some(info) = r.u8() {
            let (wide, id) = (info >> 4, usize::from(info & 15));
            if wide > 1 || id > 3 {
                return Err(bad);
            }
            let mut table = [0u16; 64];
            for q in &mut table {
                *q = if wide == 1 {
                    r.u16_be().ok_or(bad)?
                } else {
                    u16::from(r.u8().ok_or(bad)?)
                };
            }
            self.tables.quant[id] = Some(table);
        }
        Ok(())
    }

    fn huffman_tables(&mut self, payload: &[u8]) -> Result<()> {
        let bad = Error::Damaged("Huffman table");
        let mut r = Reader::new(payload);
        while let Some(info) = r.u8() {
            let (class, id) = (info >> 4, usize::from(info & 15));
            if class > 1 || id > 3 {
                return Err(bad);
            }
            let counts = r.array::<16>().ok_or(bad)?;
            let total = counts.iter().map(|&c| usize::from(c)).sum();
            let values = r.bytes(total).ok_or(bad)?;
            let table = Box::new(Huffman::new(&counts, values)?);
            if class == 0 {
                self.tables.dc[id] = Some(table);
            } else {
                self.tables.ac[id] = Some(table);
            }
        }
        Ok(())
    }

    fn start_frame(&mut self, marker: u8, payload: &[u8], limits: &Limits) -> Result<()> {
        if self.frame.is_some() {
            return Err(Error::Unsupported("more than one frame"));
        }
        let bad = Error::Damaged("frame header");
        let (width, height) = frame_size(payload)?;
        limits.check_size(width, height)?;
        if self.orientation >= 5 {
            limits.check_size(height, width)?;
        }
        let mut r = Reader::new(payload);
        r.bytes(5).ok_or(bad)?;
        let count = usize::from(r.u8().ok_or(bad)?);
        if !matches!(count, 1 | 3 | 4) {
            return Err(Error::Unsupported("number of colour components"));
        }
        let mut components = Vec::new();
        components
            .try_reserve_exact(count)
            .map_err(|_| Error::OutOfMemory)?;
        for _ in 0..count {
            let [id, sampling, quant_id] = r.array().ok_or(bad)?;
            let (h, v) = (usize::from(sampling >> 4), usize::from(sampling & 15));
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || quant_id > 3 {
                return Err(bad);
            }
            if components.iter().any(|c: &Component| c.id == id) {
                return Err(bad);
            }
            components.push(Component {
                id,
                h,
                v,
                quant_id: usize::from(quant_id),
                width: 0,
                height: 0,
                stride: 0,
                rows: 0,
                samples: Vec::new(),
                coefs: Vec::new(),
                nonzero: Vec::new(),
                quant: None,
                dc_pred: 0,
                dc_table: 0,
                ac_table: 0,
                scanned: false,
            });
        }
        // A single component is always coded block by block, whatever its
        // factors say.
        if count == 1 {
            components[0].h = 1;
            components[0].v = 1;
        }
        let h_max = components.iter().map(|c| c.h).max().unwrap_or(1);
        let v_max = components.iter().map(|c| c.v).max().unwrap_or(1);
        let (w, h) = (width as usize, height as usize);
        let mcus_x = w.div_ceil(8 * h_max);
        let mcus_y = h.div_ceil(8 * v_max);
        let progressive = marker == 0xC2;
        for c in &mut components {
            c.width = (w * c.h).div_ceil(h_max);
            c.height = (h * c.v).div_ceil(v_max);
            c.stride = mcus_x * c.h;
            c.rows = mcus_y * c.v;
            let blocks = c.stride.checked_mul(c.rows).ok_or(Error::TooLarge)?;
            // Neutral gray where nothing gets decoded.
            c.samples = self
                .budget
                .vec(blocks.checked_mul(64).ok_or(Error::TooLarge)?, 128)?;
            if progressive {
                c.coefs = self.budget.vec(blocks * 64, 0)?;
                c.nonzero = self.budget.vec(blocks, 0)?;
            }
        }
        self.frame = Some(Frame {
            width,
            height,
            progressive,
            components,
            h_max,
            v_max,
            mcus_x,
            mcus_y,
        });
        Ok(())
    }

    fn scan_header(&mut self, payload: &[u8]) -> Result<Scan> {
        let bad = Error::Damaged("scan header");
        let frame = self
            .frame
            .as_mut()
            .ok_or(Error::Damaged("scan before frame"))?;
        let mut r = Reader::new(payload);
        let count = usize::from(r.u8().ok_or(bad)?);
        if !(1..=4).contains(&count) || count > frame.components.len() {
            return Err(bad);
        }
        let mut scan = Scan {
            components: [0; 4],
            count,
            start: 0,
            end: 63,
            high: 0,
            low: 0,
        };
        let mut blocks_per_mcu = 0;
        for i in 0..count {
            let [id, tables] = r.array().ok_or(bad)?;
            let index = frame
                .components
                .iter()
                .position(|c| c.id == id)
                .ok_or(bad)?;
            if scan.components[..i].contains(&index) || tables >> 4 > 3 || tables & 15 > 3 {
                return Err(bad);
            }
            scan.components[i] = index;
            let c = &mut frame.components[index];
            c.dc_table = usize::from(tables >> 4);
            c.ac_table = usize::from(tables & 15);
            c.dc_pred = 0;
            blocks_per_mcu += c.h * c.v;
            if c.quant.is_none() {
                c.quant = Some(
                    self.tables.quant[c.quant_id]
                        .ok_or(Error::Damaged("missing quantization table"))?,
                );
            }
        }
        if count > 1 && blocks_per_mcu > 10 {
            return Err(bad);
        }
        let [start, end, approx] = r.array().ok_or(bad)?;
        if frame.progressive {
            scan.start = usize::from(start);
            scan.end = usize::from(end);
            scan.high = u32::from(approx >> 4);
            scan.low = u32::from(approx & 15);
            let dc = scan.start == 0;
            if scan.end > 63
                || scan.start > scan.end
                || (dc && scan.end != 0)
                || (!dc && count != 1)
                || scan.high > 13
                || scan.low > 13
            {
                return Err(bad);
            }
        }
        for &i in &scan.components[..count] {
            let c = &frame.components[i];
            let dc_needed = scan.start == 0 && scan.high == 0;
            let ac_needed = scan.end > 0;
            if (dc_needed && self.tables.dc[c.dc_table].is_none())
                || (ac_needed && self.tables.ac[c.ac_table].is_none())
            {
                return Err(Error::Damaged("missing Huffman table"));
            }
        }
        Ok(scan)
    }

    /// Reads the entropy coded data of a scan that starts at `pos` and returns
    /// where it stopped reading.
    fn scan(&mut self, scan: &Scan, pos: usize) -> Result<usize> {
        let mut bits = Bits::new(self.data, pos);
        let Some(frame) = self.frame.as_mut() else {
            return Err(Error::Damaged("scan before frame"));
        };
        let interleaved = scan.count > 1;
        let (per_row, unit_rows) = if interleaved {
            (frame.mcus_x, frame.mcus_y)
        } else {
            frame.components[scan.components[0]].blocks()
        };
        let total = per_row * unit_rows;
        let mut done = 0;
        let result = run_scan(
            frame,
            &self.tables,
            scan,
            &mut bits,
            per_row,
            total,
            &mut done,
        );
        match result {
            Ok(()) => {}
            Err(Stop::Incomplete) => {
                self.truncated = true;
                // Only the first pass over the picture leaves holes. Later ones
                // refine what is already there.
                if self.scans == 1 && scan.start == 0 {
                    let c = &frame.components[scan.components[0]];
                    let (unit_width, unit_height) = if interleaved {
                        (8 * frame.h_max, 8 * frame.v_max)
                    } else {
                        (8 * frame.h_max / c.h, 8 * frame.v_max / c.v)
                    };
                    self.cut = Some(Cut {
                        done,
                        per_row,
                        unit_width,
                        unit_height,
                    });
                }
            }
            Err(Stop::Failed(e)) => return Err(e),
        }
        for &i in &scan.components[..scan.count] {
            frame.components[i].scanned |= done > 0;
        }
        Ok(bits.pos())
    }

    /// Reads the whole file.
    fn run(&mut self, limits: &Limits) -> Result<()> {
        let mut pos = 2;
        loop {
            let Some((marker, at)) = next_marker(self.data, pos) else {
                self.truncated = true;
                return Ok(());
            };
            pos = at;
            match marker {
                0xD9 => return Ok(()),
                0x01 | 0xD0..=0xD7 => continue,
                0xD8 => return Err(Error::Damaged("second start of image")),
                m if is_unsupported_frame(m) => {
                    return Err(Error::Unsupported("this JPEG coding process"));
                }
                _ => {}
            }
            let mut r = Reader::new(self.data);
            r.seek(at).ok_or(Error::Truncated)?;
            let Some(payload) = segment(&mut r)? else {
                self.truncated = true;
                return Ok(());
            };
            pos = r.pos();
            match marker {
                0xC0..=0xC2 => self.start_frame(marker, payload, limits)?,
                0xC4 => self.huffman_tables(payload)?,
                0xDB => self.quant_tables(payload)?,
                0xDD => {
                    let mut p = Reader::new(payload);
                    let interval = p.u16_be().ok_or(Error::Damaged("restart interval"))?;
                    self.tables.restart_interval = usize::from(interval);
                }
                0xDA => {
                    self.scans += 1;
                    if self.scans > MAX_SCANS {
                        return Err(Error::Unsupported("too many scans"));
                    }
                    let scan = self.scan_header(payload)?;
                    pos = self.scan(&scan, pos)?;
                    if self.truncated {
                        return Ok(());
                    }
                }
                0xE0 => self.jfif |= payload.starts_with(b"JFIF\0"),
                // Only in front of the frame header, where `probe` looks too.
                0xE1 if self.frame.is_none() => {
                    self.orientation = exif::orientation(payload).unwrap_or(self.orientation);
                }
                0xEE if payload.starts_with(b"Adobe") => {
                    self.adobe = payload.get(11).copied();
                }
                _ => {}
            }
        }
    }

    fn color_space(&self, frame: &Frame) -> ColorSpace {
        match frame.components.len() {
            1 => ColorSpace::Gray,
            3 => {
                let rgb_ids = frame.components.iter().map(|c| c.id).eq(*b"RGB");
                match self.adobe {
                    Some(0) => ColorSpace::Rgb,
                    Some(_) => ColorSpace::YCbCr,
                    None if !self.jfif && rgb_ids => ColorSpace::Rgb,
                    None => ColorSpace::YCbCr,
                }
            }
            _ => match self.adobe {
                Some(2) => ColorSpace::Ycck,
                Some(_) => ColorSpace::CmykInverted,
                None => ColorSpace::Cmyk,
            },
        }
    }

    fn finish(mut self, limits: &Limits) -> Result<(Image, bool)> {
        let Some(mut frame) = self.frame.take() else {
            return Err(if self.truncated {
                Error::Truncated
            } else {
                Error::Damaged("no frame header")
            });
        };
        if frame.components.iter().all(|c| !c.scanned) {
            return Err(if self.truncated {
                Error::Truncated
            } else {
                Error::Damaged("no picture data")
            });
        }
        if frame.progressive {
            for c in &mut frame.components {
                transform(c);
            }
        }
        // A file that ends properly may still have left out a component.
        self.truncated |= frame.components.iter().any(|c| !c.scanned);

        let space = self.color_space(&frame);
        let mut image = Image::alloc(frame.width, frame.height, &mut self.budget)?;
        let planes: Vec<Plane> = frame
            .components
            .iter()
            .map(|c| Plane {
                samples: &c.samples,
                stride: c.stride * 8,
                width: c.width,
                height: c.height,
                h: c.h,
                v: c.v,
            })
            .collect();
        render::render(
            &planes,
            frame.h_max,
            frame.v_max,
            space,
            &mut image,
            &mut self.budget,
        )?;
        if let Some(cut) = self.cut {
            clear_missing(&mut image, cut);
        }
        // Turning needs a second picture. What the picture was made from is no
        // longer needed for that, and a large photograph would not fit.
        drop(planes);
        for c in frame.components {
            self.budget.release::<u8>(c.samples.len());
            self.budget.release::<i16>(c.coefs.len());
            self.budget.release::<u64>(c.nonzero.len());
        }
        if self.orientation >= 5 {
            limits.check_size(image.height, image.width)?;
        }
        let image = image.oriented(self.orientation, &mut self.budget)?;
        Ok((image, self.truncated))
    }
}

/// Makes the pixels transparent that the file holds no data for.
fn clear_missing(image: &mut Image, cut: Cut) {
    let width = image.width as usize;
    let full_rows = cut.done / cut.per_row;
    let in_row = cut.done % cut.per_row;
    for (y, line) in image.pixels.chunks_exact_mut(width).enumerate() {
        let row = y / cut.unit_height;
        let from = if row < full_rows {
            width
        } else if row == full_rows {
            (in_row * cut.unit_width).min(width)
        } else {
            0
        };
        line[from..].fill(0);
    }
}

/// Turns the coefficients of a progressive component into samples.
fn transform(c: &mut Component) {
    let Some(quant) = c.quant else {
        return;
    };
    let stride = c.stride * 8;
    let mut block = [0i32; 64];
    for (i, coefs) in c.coefs.as_chunks::<64>().0.iter().enumerate() {
        for k in 0..64 {
            let at = usize::from(ZIGZAG[k]);
            block[at] = i32::from(coefs[at]).saturating_mul(i32::from(quant[k]));
        }
        let offset = (i / c.stride) * 8 * stride + (i % c.stride) * 8;
        idct(&block, &mut c.samples[offset..], stride);
    }
}

fn clamp_i16(v: i32) -> i32 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX))
}

/// Reads a DC difference and returns the new value of the component.
fn dc_value(bits: &mut Bits, table: &Huffman, pred: &mut i32) -> Result<i32> {
    let size = table.decode(bits)?;
    if size > 15 {
        return Err(Error::Damaged("DC size"));
    }
    *pred = clamp_i16(*pred + bits.receive_extend(u32::from(size)));
    Ok(*pred)
}

/// One block of a sequential scan, dequantized into natural order.
fn block_sequential(
    bits: &mut Bits,
    dc: &Huffman,
    ac: &Huffman,
    pred: &mut i32,
    quant: &[u16; 64],
    block: &mut [i32; 64],
) -> Result<()> {
    block[0] = dc_value(bits, dc, pred)?.saturating_mul(i32::from(quant[0]));
    let bad = Error::Damaged("coefficient index");
    let mut put = |k: usize, v: i32| {
        block[usize::from(ZIGZAG[k])] = v.saturating_mul(i32::from(quant[k]));
    };
    let mut k = 1;
    while k < 64 {
        if let Some((run, value)) = ac.decode_fast_ac(bits) {
            k += run;
            if k > 63 {
                return Err(bad);
            }
            put(k, value);
            k += 1;
            continue;
        }
        let symbol = ac.decode(bits)?;
        let (run, size) = (usize::from(symbol >> 4), u32::from(symbol & 15));
        if size == 0 {
            if run != 15 {
                break;
            }
            k += 16;
        } else {
            k += run;
            if k > 63 {
                return Err(bad);
            }
            put(k, bits.receive_extend(size));
            k += 1;
        }
    }
    Ok(())
}

/// First pass over a band of AC coefficients.
fn block_ac_first(
    bits: &mut Bits,
    ac: &Huffman,
    scan: &Scan,
    eob_run: &mut u32,
    coefs: &mut [i16],
    nonzero: &mut u64,
) -> Result<()> {
    if *eob_run > 0 {
        *eob_run -= 1;
        return Ok(());
    }
    let mut k = scan.start;
    while k <= scan.end {
        let symbol = ac.decode(bits)?;
        let (run, size) = (usize::from(symbol >> 4), u32::from(symbol & 15));
        if size == 0 {
            if run < 15 {
                *eob_run = (1 << run) - 1 + bits.get(run as u32);
                break;
            }
            k += 16;
        } else {
            k += run;
            if k > scan.end {
                return Err(Error::Damaged("coefficient index"));
            }
            let v = bits.receive_extend(size) << scan.low;
            // Past the end of the data the reader makes up zero bits, which
            // would read as a large value and show as a speck.
            if bits.overrun() {
                break;
            }
            coefs[usize::from(ZIGZAG[k])] = clamp_i16(v) as i16;
            *nonzero |= 1 << k;
            k += 1;
        }
    }
    Ok(())
}

/// Adds one bit of precision to a coefficient that is already not zero.
fn refine(bits: &mut Bits, c: &mut i16, bit: i16) {
    if bits.bit() && *c & bit == 0 {
        *c = c.saturating_add(if *c >= 0 { bit } else { -bit });
    }
}

/// A later pass over a band of AC coefficients.
fn block_ac_refine(
    bits: &mut Bits,
    ac: &Huffman,
    scan: &Scan,
    eob_run: &mut u32,
    coefs: &mut [i16],
    nonzero: &mut u64,
) -> Result<()> {
    let bit = 1i16 << scan.low;
    let mut k = scan.start;
    if *eob_run == 0 {
        while k <= scan.end {
            let symbol = ac.decode(bits)?;
            let (mut run, size) = (symbol >> 4, symbol & 15);
            let mut new = 0;
            match size {
                0 if run < 15 => {
                    *eob_run = (1 << run) + bits.get(u32::from(run));
                    break;
                }
                0 => {}
                1 => new = if bits.bit() { bit } else { -bit },
                _ => return Err(Error::Damaged("refinement code")),
            }
            // Skip `run` zero coefficients, refining the others on the way.
            while k <= scan.end {
                let c = &mut coefs[usize::from(ZIGZAG[k])];
                if *c != 0 {
                    refine(bits, c, bit);
                } else if run == 0 {
                    break;
                } else {
                    run -= 1;
                }
                k += 1;
            }
            if bits.overrun() {
                break;
            }
            if new != 0 {
                if k > scan.end {
                    return Err(Error::Damaged("coefficient index"));
                }
                coefs[usize::from(ZIGZAG[k])] = new;
                *nonzero |= 1 << k;
            }
            k += 1;
        }
    }
    if *eob_run > 0 {
        // Only coefficients that are set take a bit. A run can cover tens of
        // thousands of blocks, so nothing else is looked at.
        let mut rest = if k <= scan.end {
            *nonzero & (u64::MAX << k) & (u64::MAX >> (63 - scan.end))
        } else {
            0
        };
        while rest != 0 {
            let at = usize::from(ZIGZAG[rest.trailing_zeros() as usize]);
            refine(bits, &mut coefs[at], bit);
            rest &= rest - 1;
        }
        *eob_run -= 1;
    }
    Ok(())
}

/// Expects the restart marker number `number` behind the current segment.
fn restart(bits: &mut Bits, number: usize) -> core::result::Result<(), Stop> {
    let data = bits.data();
    let Some((marker, after)) = next_marker(data, bits.pos()) else {
        return Err(Stop::Incomplete);
    };
    if marker == 0xD9 {
        return Err(Stop::Incomplete);
    }
    if usize::from(marker) != 0xD0 + number % 8 {
        return Err(Error::Damaged("restart marker").into());
    }
    *bits = Bits::new(data, after);
    Ok(())
}

/// Decodes the units of a scan. `done` counts the complete ones.
fn run_scan(
    frame: &mut Frame,
    tables: &Tables,
    scan: &Scan,
    bits: &mut Bits,
    per_row: usize,
    total: usize,
    done: &mut usize,
) -> core::result::Result<(), Stop> {
    let interleaved = scan.count > 1;
    let progressive = frame.progressive;
    let mut eob_run = 0;
    let interval = tables.restart_interval;

    for unit in 0..total {
        if interval > 0 && unit > 0 && unit % interval == 0 {
            restart(bits, unit / interval - 1)?;
            eob_run = 0;
            for &i in &scan.components[..scan.count] {
                frame.components[i].dc_pred = 0;
            }
        }
        let (ux, uy) = (unit % per_row, unit / per_row);
        for &i in &scan.components[..scan.count] {
            let c = &mut frame.components[i];
            let (nx, ny) = if interleaved { (c.h, c.v) } else { (1, 1) };
            for n in 0..nx * ny {
                let bx = ux * nx + n % nx;
                let by = uy * ny + n / nx;
                // Both table indices were checked with the scan header.
                let dc = tables.dc[c.dc_table].as_deref();
                let ac = tables.ac[c.ac_table].as_deref();
                let result;
                if !progressive {
                    let (Some(dc), Some(ac), Some(quant)) = (dc, ac, c.quant.as_ref()) else {
                        return Err(Error::Damaged("missing table").into());
                    };
                    let mut block = [0i32; 64];
                    result = block_sequential(bits, dc, ac, &mut c.dc_pred, quant, &mut block);
                    if result.is_ok() && !bits.overrun() {
                        let stride = c.stride * 8;
                        idct(&block, &mut c.samples[by * 8 * stride + bx * 8..], stride);
                    }
                } else {
                    let block_at = by * c.stride + bx;
                    let coefs = &mut c.coefs[block_at * 64..block_at * 64 + 64];
                    let nonzero = &mut c.nonzero[block_at];
                    result = match (scan.start, scan.high) {
                        (0, 0) => match dc {
                            Some(dc) => dc_value(bits, dc, &mut c.dc_pred).map(|v| {
                                if !bits.overrun() {
                                    coefs[0] = clamp_i16(v << scan.low) as i16;
                                }
                            }),
                            None => Err(Error::Damaged("missing table")),
                        },
                        (0, _) => {
                            if bits.bit() {
                                coefs[0] |= 1 << scan.low;
                            }
                            Ok(())
                        }
                        (_, high) => match ac {
                            Some(ac) if high == 0 => {
                                block_ac_first(bits, ac, scan, &mut eob_run, coefs, nonzero)
                            }
                            Some(ac) => {
                                block_ac_refine(bits, ac, scan, &mut eob_run, coefs, nonzero)
                            }
                            None => Err(Error::Damaged("missing table")),
                        },
                    };
                }
                // Missing data shows up as made up bits, possibly followed by
                // an error they caused.
                if bits.overrun() {
                    return Err(if bits.at_end_of_image() {
                        Stop::Incomplete
                    } else {
                        Error::Damaged("data segment ends too early").into()
                    });
                }
                result?;
            }
        }
        *done = unit + 1;
    }
    Ok(())
}

pub(crate) fn decode(data: &[u8], limits: &Limits) -> Result<(Image, bool)> {
    let mut decoder = Decoder {
        data,
        tables: Tables::default(),
        frame: None,
        jfif: false,
        adobe: None,
        orientation: 1,
        scans: 0,
        cut: None,
        truncated: false,
        budget: Budget::new(limits),
    };
    decoder.run(limits)?;
    decoder.finish(limits)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the data ends the reader goes on with zero bits. Nothing that was
    /// built from them may be stored.
    #[test]
    fn oriented_dimensions_respect_asymmetric_limits() {
        // Minimal 16x8 baseline JPEG with EXIF orientation 6 (90 deg CW -> 8x16).
        let mut img = Image::new(16, 8).unwrap();
        img.pixels.fill(0xFF204060u32);
        // Build a valid JPEG using crate::encode_jpeg, then insert an APP1 EXIF orientation 6.
        let base = crate::encode_jpeg(&img, &crate::JpegOptions::default()).unwrap();
        let exif_app1: &[u8] = &[
            0xFF, 0xE1, 0x00, 0x22, // APP1, length 34
            b'E', b'x', b'i', b'f', 0, 0, // Exif header
            b'M', b'M', 0x00, 0x2A, // big-endian TIFF
            0x00, 0x00, 0x00, 0x08, // IFD0 offset 8
            0x00, 0x01, // 1 entry
            0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x06, 0x00,
            0x00, // Orientation = 6
            0x00, 0x00, 0x00, 0x00, // next IFD = 0
        ];
        let mut rotated = Vec::with_capacity(base.len() + exif_app1.len());
        rotated.extend_from_slice(&base[..2]); // SOI
        rotated.extend_from_slice(exif_app1);
        rotated.extend_from_slice(&base[2..]);

        // Unrotated 16x8 fits max_width=16, max_height=8, but oriented 8x16 exceeds max_height=8.
        let strict = Limits {
            max_width: 16,
            max_height: 8,
            ..Limits::default()
        };
        assert!(matches!(decode(&rotated, &strict), Err(Error::TooLarge)));
        // Allowing 8x16 succeeds and produces 8x16.
        let allow = Limits {
            max_width: 16,
            max_height: 16,
            ..Limits::default()
        };
        let (out, _) = decode(&rotated, &allow).unwrap();
        assert_eq!((out.width, out.height), (8, 16));
    }

    #[test]
    fn a_cut_scan_stores_no_made_up_coefficients() {
        // The code 0 means no zeros and then a value of eight bits.
        let mut counts = [0; 16];
        counts[0] = 1;
        let table = Huffman::new(&counts, &[0x08]).unwrap();
        let scan = Scan {
            components: [0; 4],
            count: 1,
            start: 1,
            end: 63,
            high: 0,
            low: 0,
        };
        // One byte holds the code and seven of the eight bits.
        let data = [0x7F];
        let mut bits = Bits::new(&data, 0);
        let (mut eob_run, mut coefs, mut nonzero) = (0, [0i16; 64], 0);
        let _ = block_ac_first(
            &mut bits,
            &table,
            &scan,
            &mut eob_run,
            &mut coefs,
            &mut nonzero,
        );
        assert!(bits.overrun());
        assert_eq!((coefs, nonzero), ([0; 64], 0));

        // The same for a later pass, where the code 0 brings a new value of
        // one bit whose sign is missing.
        let table = Huffman::new(&counts, &[0x01]).unwrap();
        let scan = Scan { high: 1, ..scan };
        let data = [0x7E];
        let mut bits = Bits::new(&data, 0);
        bits.get(7);
        let _ = block_ac_refine(
            &mut bits,
            &table,
            &scan,
            &mut eob_run,
            &mut coefs,
            &mut nonzero,
        );
        assert!(bits.overrun());
        assert_eq!((coefs, nonzero), ([0; 64], 0));
    }
}
