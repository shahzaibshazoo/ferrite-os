//! Baseline JPEG encoder with the example tables of the standard.

use super::ZIGZAG;
use crate::error::{Error, Result};
use crate::image::Image;
use crate::limits::{try_extend, try_vec};
use alloc::vec::Vec;

/// Resolution of the two colour components.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Subsampling {
    /// 4:4:4 from quality 90 on, 4:2:0 below.
    #[default]
    Auto,
    /// 4:4:4, colour at full resolution.
    Full,
    /// 4:2:2, colour halved horizontally.
    Horizontal,
    /// 4:2:0, colour halved in both directions.
    Both,
}

/// Settings of [`encode_jpeg`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegOptions {
    /// 1 (smallest) to 100 (best). Other values are clamped.
    pub quality: u8,
    /// Colour resolution. Gray images are stored without colour.
    pub subsampling: Subsampling,
}

impl Default for JpegOptions {
    fn default() -> Self {
        JpegOptions {
            quality: 90,
            subsampling: Subsampling::Auto,
        }
    }
}

/// The example quantization tables of annex K, in natural order.
const LUMA_QUANT: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const CHROMA_QUANT: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// Number of codes per length and symbols of the example Huffman tables.
const DC_LUMA: ([u8; 16], [u8; 12]) = (
    [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
);
const DC_CHROMA: ([u8; 16], [u8; 12]) = (
    [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
);
const AC_LUMA: ([u8; 16], [u8; 162]) = (
    [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125],
    [
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61,
        0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52,
        0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25,
        0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45,
        0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64,
        0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83,
        0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
        0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6,
        0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3,
        0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8,
        0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
    ],
);
const AC_CHROMA: ([u8; 16], [u8; 162]) = (
    [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119],
    [
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61,
        0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33,
        0x52, 0xF0, 0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18,
        0x19, 0x1A, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44,
        0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63,
        0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A,
        0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97,
        0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4,
        0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA,
        0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7,
        0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
    ],
);

/// Code and length for every symbol.
struct Codes([(u16, u8); 256]);

impl Codes {
    fn new(counts: &[u8; 16], values: &[u8]) -> Codes {
        let mut codes = [(0, 0); 256];
        let mut code = 0u16;
        let mut values = values.iter();
        for (len, &n) in (1u8..).zip(counts) {
            for &symbol in values.by_ref().take(usize::from(n)) {
                codes[usize::from(symbol)] = (code, len);
                code += 1;
            }
            code <<= 1;
        }
        Codes(codes)
    }
}

struct Writer {
    out: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl Writer {
    /// Appends the low `len` bits of `value`, at most 32. Room must have been
    /// reserved.
    fn put(&mut self, value: u32, len: u32) {
        let mask = (1u64 << len) - 1;
        self.acc = self.acc << len | (u64::from(value) & mask);
        self.bits += len;
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = (self.acc >> self.bits) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0);
            }
        }
    }

    fn symbol(&mut self, codes: &Codes, symbol: u8) {
        let (code, len) = codes.0[usize::from(symbol)];
        self.put(u32::from(code), u32::from(len));
    }

    /// A value as its category (after `run` zeros) and the bits that follow.
    fn value(&mut self, codes: &Codes, run: u32, value: i32) {
        let size = 32 - value.unsigned_abs().leading_zeros();
        self.symbol(codes, (run << 4 | size) as u8);
        let bits = if value < 0 { value - 1 } else { value };
        self.put(bits as u32, size);
    }
}

/// Forward transform of a block of level shifted samples, in place. The result
/// is eight times the transform of the standard.
fn fdct(block: &mut [i32; 64]) {
    /// One line. `up` scales the two outputs without multiplication and
    /// `down` is the shift of the others.
    #[inline(always)]
    fn line(v: [i32; 8], dc: impl Fn(i32) -> i32, down: u32) -> [i32; 8] {
        let descale = |x: i32| (x + (1 << (down - 1))) >> down;
        let (t0, t7) = (v[0] + v[7], v[0] - v[7]);
        let (t1, t6) = (v[1] + v[6], v[1] - v[6]);
        let (t2, t5) = (v[2] + v[5], v[2] - v[5]);
        let (t3, t4) = (v[3] + v[4], v[3] - v[4]);

        let (e0, e3) = (t0 + t3, t0 - t3);
        let (e1, e2) = (t1 + t2, t1 - t2);
        let z = (e2 + e3) * 4433;

        let z1 = (t4 + t7) * -7373;
        let z2 = (t5 + t6) * -20995;
        let z5 = (t4 + t6 + t5 + t7) * 9633;
        let z3 = (t4 + t6) * -16069 + z5;
        let z4 = (t5 + t7) * -3196 + z5;

        [
            dc(e0 + e1),
            descale(t7 * 12299 + z1 + z4),
            descale(z + e3 * 6270),
            descale(t6 * 25172 + z2 + z3),
            dc(e0 - e1),
            descale(t5 * 16819 + z2 + z4),
            descale(z - e2 * 15137),
            descale(t4 * 2446 + z1 + z3),
        ]
    }

    for row in block.as_chunks_mut::<8>().0 {
        let r = line(core::array::from_fn(|i| row[i]), |x| x << 2, 11);
        row.copy_from_slice(&r);
    }
    for x in 0..8 {
        let v = core::array::from_fn(|y| block[y * 8 + x]);
        let r = line(v, |x| (x + 2) >> 2, 15);
        for y in 0..8 {
            block[y * 8 + x] = r[y];
        }
    }
}

struct Channel<'t> {
    dc: &'t Codes,
    ac: &'t Codes,
    quant: &'t [u8; 64],
    pred: i32,
}

impl Channel<'_> {
    /// Transforms, quantizes and writes one block of level shifted samples.
    fn block(&mut self, w: &mut Writer, block: &mut [i32; 64]) {
        fdct(block);
        let mut q = [0i32; 64];
        for (k, out) in q.iter_mut().enumerate() {
            let at = usize::from(ZIGZAG[k]);
            let divisor = i32::from(self.quant[at]) * 8;
            let v = block[at];
            let rounded = (v.abs() + divisor / 2) / divisor;
            *out = if v < 0 { -rounded } else { rounded };
        }
        // The standard tables reach 11 bits for DC differences and 10 for AC.
        let dc = q[0].clamp(-1023, 1023);
        w.value(self.dc, 0, dc - self.pred);
        self.pred = dc;
        let mut run = 0;
        for &v in &q[1..] {
            if v == 0 {
                run += 1;
                continue;
            }
            while run > 15 {
                w.symbol(self.ac, 0xF0);
                run -= 16;
            }
            w.value(self.ac, run, v.clamp(-1023, 1023));
            run = 0;
        }
        if run > 0 {
            w.symbol(self.ac, 0x00);
        }
    }
}

fn scaled(base: &[u8; 64], quality: u8) -> [u8; 64] {
    let q = u32::from(quality.clamp(1, 100));
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    base.map(|v| ((u32::from(v) * scale + 50) / 100).clamp(1, 255) as u8)
}

fn marker(out: &mut Vec<u8>, code: u8, payload: &[u8]) -> Result<()> {
    // All segments written here are far below the 65535 byte limit.
    let len = payload.len() as u16 + 2;
    try_extend(out, &[0xFF, code])?;
    try_extend(out, &len.to_be_bytes())?;
    try_extend(out, payload)
}

/// Straight colour of a premultiplied pixel laid over white.
#[inline]
fn over_white(p: u32) -> [i32; 3] {
    let [a, r, g, b] = p.to_be_bytes();
    let back = 255 - i32::from(a);
    [r, g, b].map(|c| (i32::from(c) + back).min(255))
}

/// Encodes an image as a baseline JPEG file.
///
/// JPEG has no transparency, so the image is laid over white.
pub fn encode_jpeg(image: &Image, options: &JpegOptions) -> Result<Vec<u8>> {
    image.check()?;
    if image.width > 65535 || image.height > 65535 {
        return Err(Error::Unsupported("JPEG sides above 65535 pixels"));
    }
    let (width, height) = (image.width as usize, image.height as usize);
    let gray = image.pixels.iter().all(|&p| {
        let [r, g, b] = over_white(p);
        r == g && g == b
    });
    let subsampling = match options.subsampling {
        Subsampling::Auto if options.quality >= 90 => Subsampling::Full,
        Subsampling::Auto => Subsampling::Both,
        other => other,
    };
    // Sampling factors of the luma component.
    let (h, v) = match subsampling {
        _ if gray => (1, 1),
        Subsampling::Full => (1, 1),
        Subsampling::Horizontal => (2, 1),
        Subsampling::Auto | Subsampling::Both => (2, 2),
    };

    let luma_quant = scaled(&LUMA_QUANT, options.quality);
    let chroma_quant = scaled(&CHROMA_QUANT, options.quality);

    let mut out = Vec::new();
    try_extend(&mut out, &[0xFF, 0xD8])?;
    marker(&mut out, 0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0")?;
    let tables = if gray { 1 } else { 2 };
    for (id, quant) in [luma_quant, chroma_quant].iter().take(tables).enumerate() {
        let mut payload = [0u8; 65];
        payload[0] = id as u8;
        for k in 0..64 {
            payload[1 + k] = quant[usize::from(ZIGZAG[k])];
        }
        marker(&mut out, 0xDB, &payload)?;
    }
    let count = if gray { 1 } else { 3 };
    let mut frame = [0u8; 15];
    frame[0] = 8;
    frame[1..3].copy_from_slice(&(image.height as u16).to_be_bytes());
    frame[3..5].copy_from_slice(&(image.width as u16).to_be_bytes());
    frame[5] = count;
    frame[6..15].copy_from_slice(&[1, (h << 4 | v) as u8, 0, 2, 0x11, 1, 3, 0x11, 1]);
    marker(&mut out, 0xC0, &frame[..6 + 3 * usize::from(count)])?;

    let huffman: [(u8, &[u8; 16], &[u8]); 4] = [
        (0x00, &DC_LUMA.0, &DC_LUMA.1),
        (0x10, &AC_LUMA.0, &AC_LUMA.1),
        (0x01, &DC_CHROMA.0, &DC_CHROMA.1),
        (0x11, &AC_CHROMA.0, &AC_CHROMA.1),
    ];
    for (id, counts, values) in huffman.into_iter().take(tables * 2) {
        let mut payload = Vec::new();
        try_extend(&mut payload, &[id])?;
        try_extend(&mut payload, counts)?;
        try_extend(&mut payload, values)?;
        marker(&mut out, 0xC4, &payload)?;
    }
    let scan: &[u8] = if gray {
        &[1, 1, 0x00, 0, 63, 0]
    } else {
        &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]
    };
    marker(&mut out, 0xDA, scan)?;

    let dc_luma = Codes::new(&DC_LUMA.0, &DC_LUMA.1);
    let ac_luma = Codes::new(&AC_LUMA.0, &AC_LUMA.1);
    let dc_chroma = Codes::new(&DC_CHROMA.0, &DC_CHROMA.1);
    let ac_chroma = Codes::new(&AC_CHROMA.0, &AC_CHROMA.1);
    let mut channels = [
        (&dc_luma, &ac_luma, &luma_quant),
        (&dc_chroma, &ac_chroma, &chroma_quant),
        (&dc_chroma, &ac_chroma, &chroma_quant),
    ]
    .map(|(dc, ac, quant)| Channel {
        dc,
        ac,
        quant,
        pred: 0,
    });

    let mcu_w = 8 * h;
    let mcu_h = 8 * v;
    let mut w = Writer {
        out,
        acc: 0,
        bits: 0,
    };
    // Three planes of one MCU, at full resolution.
    let mut planes = try_vec(3 * mcu_w * mcu_h, 0i32)?;
    let mut block = [0i32; 64];
    for top in (0..height).step_by(mcu_h) {
        for left in (0..width).step_by(mcu_w) {
            // Six blocks of 64 codes with at most 27 bits each, doubled by byte
            // stuffing, stay below this.
            w.out.try_reserve(6 * 448).map_err(|_| Error::OutOfMemory)?;
            let (ys, rest) = planes.split_at_mut(mcu_w * mcu_h);
            let (cbs, crs) = rest.split_at_mut(mcu_w * mcu_h);
            for dy in 0..mcu_h {
                // Edges are repeated to fill whole MCUs.
                let row = (top + dy).min(height - 1) * width;
                for dx in 0..mcu_w {
                    let p = image.pixels[row + (left + dx).min(width - 1)];
                    let [r, g, b] = over_white(p);
                    let i = dy * mcu_w + dx;
                    ys[i] = ((19595 * r + 38470 * g + 7471 * b + (1 << 15)) >> 16) - 128;
                    cbs[i] = (-11059 * r - 21709 * g + 32768 * b + (1 << 15) - 1) >> 16;
                    crs[i] = (32768 * r - 27439 * g - 5329 * b + (1 << 15) - 1) >> 16;
                }
            }
            for by in 0..v {
                for bx in 0..h {
                    for y in 0..8 {
                        let from = (by * 8 + y) * mcu_w + bx * 8;
                        block[y * 8..y * 8 + 8].copy_from_slice(&ys[from..from + 8]);
                    }
                    channels[0].block(&mut w, &mut block);
                }
            }
            if gray {
                continue;
            }
            for (channel, plane) in channels[1..].iter_mut().zip([cbs, crs]) {
                // Average the samples that share one stored value.
                let n = (h * v) as i32;
                for y in 0..8 {
                    for x in 0..8 {
                        let mut sum = 0;
                        for dy in 0..v {
                            for dx in 0..h {
                                sum += plane[(y * v + dy) * mcu_w + x * h + dx];
                            }
                        }
                        block[y * 8 + x] = (sum + n / 2).div_euclid(n);
                    }
                }
                channel.block(&mut w, &mut block);
            }
        }
    }
    // The last byte is padded with ones.
    w.out.try_reserve(8).map_err(|_| Error::OutOfMemory)?;
    w.put(0x7F, 7);
    let mut out = w.out;
    try_extend(&mut out, &[0xFF, 0xD9])?;
    Ok(out)
}
