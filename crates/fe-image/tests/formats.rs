//! Hand built files with exactly known pixels: the corners of each format that
//! common software does not write.

mod common;

use common::*;
use fe_image::{
    Error, Format, GifDecoder, Image, Limits, PngCompression, decode, decode_animation, detect,
    encode_bmp, encode_png, encode_qoi, premultiply, probe,
};

// PNG.

fn crc(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1));
        }
    }
    !c
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let sum = crc(&out[start..]);
    out.extend_from_slice(&sum.to_be_bytes());
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i32::from(a) + i32::from(b) - i32::from(c);
    let d = |v: u8| (p - i32::from(v)).abs();
    if d(a) <= d(b) && d(a) <= d(c) {
        a
    } else if d(b) <= d(c) {
        b
    } else {
        c
    }
}

struct PngSpec {
    width: usize,
    height: usize,
    color: u8,
    depth: u8,
    interlace: bool,
    /// Filter for row `n` is `filter + n`, modulo 5.
    filter: usize,
    trns: bool,
}

fn channels(color: u8) -> usize {
    match color {
        2 => 3,
        4 => 2,
        6 => 4,
        _ => 1,
    }
}

/// The samples of the test picture, at the file's depth.
fn sample(spec: &PngSpec, x: usize, y: usize, channel: usize) -> u16 {
    let v = (x * 7919 + y * 104_729 + channel * 31_337 + x * y * 211) as u32;
    let max = (1u32 << spec.depth) - 1;
    (v % (max + 1)) as u16
}

fn palette_len(depth: u8) -> usize {
    (1 << depth).min(200)
}

fn palette_color(i: usize) -> [u8; 3] {
    [(i * 37) as u8, (i * 91 + 5) as u8, (255 - i) as u8]
}

/// Builds the file and the pixels it stands for.
fn build_png(spec: &PngSpec) -> (Vec<u8>, Image) {
    let n = channels(spec.color);
    let value = |x, y, c| {
        let v = sample(spec, x, y, c);
        if spec.color == 3 {
            v % palette_len(spec.depth) as u16
        } else {
            v
        }
    };
    let bpp = (n * usize::from(spec.depth)).div_ceil(8);
    let passes: &[(usize, usize, usize, usize)] = if spec.interlace {
        &[
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ]
    } else {
        &[(0, 0, 1, 1)]
    };
    let mut raw = Vec::new();
    let mut rows = spec.filter;
    for &(x0, y0, dx, dy) in passes {
        let xs: Vec<usize> = (x0..spec.width).step_by(dx).collect();
        if xs.is_empty() {
            continue;
        }
        let mut prev = vec![0u8; (xs.len() * n * usize::from(spec.depth)).div_ceil(8)];
        for y in (y0..spec.height).step_by(dy) {
            let mut bits = Vec::new();
            for &x in &xs {
                for c in 0..n {
                    let v = value(x, y, c);
                    for bit in (0..spec.depth).rev() {
                        bits.push((v >> bit) & 1);
                    }
                }
            }
            let row: Vec<u8> = bits
                .chunks(8)
                .map(|b| {
                    b.iter()
                        .enumerate()
                        .fold(0, |v, (i, &bit)| v | (bit as u8) << (7 - i))
                })
                .collect();
            let filter = rows % 5;
            rows += 1;
            raw.push(filter as u8);
            for i in 0..row.len() {
                let a = if i >= bpp { row[i - bpp] } else { 0 };
                let b = prev[i];
                let c = if i >= bpp { prev[i - bpp] } else { 0 };
                let predicted = match filter {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                    _ => paeth(a, b, c),
                };
                raw.push(row[i].wrapping_sub(predicted));
            }
            prev = row;
        }
    }

    let mut out = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(spec.width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(spec.height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[spec.depth, spec.color, 0, 0, u8::from(spec.interlace)]);
    chunk(&mut out, b"IHDR", &ihdr);
    // An ancillary chunk that must be skipped, even with a bad checksum.
    chunk(&mut out, b"tEXt", b"Comment\0test");
    *out.last_mut().unwrap() ^= 1;
    if spec.color == 3 {
        let table: Vec<u8> = (0..palette_len(spec.depth))
            .flat_map(palette_color)
            .collect();
        chunk(&mut out, b"PLTE", &table);
    }
    let key: Vec<u16> = (0..n).map(|c| value(1, 1, c)).collect();
    if spec.trns {
        let data: Vec<u8> = if spec.color == 3 {
            vec![0, 77, 255]
                .into_iter()
                .take(palette_len(spec.depth))
                .collect()
        } else {
            key.iter().flat_map(|k| k.to_be_bytes()).collect()
        };
        chunk(&mut out, b"tRNS", &data);
    }
    // Several small data chunks, one of them empty.
    let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
    chunk(&mut out, b"IDAT", &[]);
    for part in zlib.chunks(13) {
        chunk(&mut out, b"IDAT", part);
    }
    chunk(&mut out, b"IEND", &[]);

    let max = (1u32 << spec.depth) - 1;
    let to8 = |v: u16| ((u32::from(v) * 255 + max / 2) / max) as u8;
    let mut image = Image::new(spec.width as u32, spec.height as u32).unwrap();
    for y in 0..spec.height {
        for x in 0..spec.width {
            let s: Vec<u16> = (0..n).map(|c| value(x, y, c)).collect();
            let keyed = spec.trns && s == key;
            let [r, g, b, a] = match spec.color {
                0 => [to8(s[0]), to8(s[0]), to8(s[0]), 255],
                2 => [to8(s[0]), to8(s[1]), to8(s[2]), 255],
                3 => {
                    let i = usize::from(s[0]);
                    let [r, g, b] = palette_color(i);
                    let a = if spec.trns {
                        *[0, 77, 255].get(i).unwrap_or(&255)
                    } else {
                        255
                    };
                    [r, g, b, a]
                }
                4 => [to8(s[0]), to8(s[0]), to8(s[0]), to8(s[1])],
                _ => [to8(s[0]), to8(s[1]), to8(s[2]), to8(s[3])],
            };
            let keyed = keyed && matches!(spec.color, 0 | 2);
            image.pixels[y * spec.width + x] = if keyed { 0 } else { premultiply(r, g, b, a) };
        }
    }
    (out, image)
}

#[test]
fn png_every_layout_filter_and_interlacing() {
    let types: [(u8, &[u8]); 5] = [
        (0, &[1, 2, 4, 8, 16]),
        (2, &[8, 16]),
        (3, &[1, 2, 4, 8]),
        (4, &[8, 16]),
        (6, &[8, 16]),
    ];
    let sizes = [(1, 1), (2, 3), (5, 1), (8, 8), (9, 7), (33, 20)];
    let mut count = 0;
    for (color, depths) in types {
        for &depth in depths {
            for (i, &(width, height)) in sizes.iter().enumerate() {
                for interlace in [false, true] {
                    for trns in [false, true] {
                        if trns && color >= 4 {
                            continue;
                        }
                        let spec = PngSpec {
                            width,
                            height,
                            color,
                            depth,
                            interlace,
                            filter: i + count,
                            trns,
                        };
                        let (file, want) = build_png(&spec);
                        let what = format!(
                            "type {color} depth {depth} {width}x{height} \
                             interlace {interlace} key {trns}"
                        );
                        assert_eq!(whole(&file, &what), want, "{what}");
                        count += 1;
                    }
                }
            }
        }
    }
    assert!(count > 300);
}

#[test]
fn png_rules_are_enforced() {
    let spec = PngSpec {
        width: 4,
        height: 4,
        color: 2,
        depth: 8,
        interlace: false,
        filter: 0,
        trns: false,
    };
    let (good, _) = build_png(&spec);
    let damaged = |data: &[u8]| {
        assert!(
            matches!(decode(data, &Limits::default()), Err(Error::Damaged(_))),
            "{:?}",
            decode(data, &Limits::default())
        );
    };
    // A changed byte in the header or in the data breaks a checksum.
    let mut bad = good.clone();
    bad[19] ^= 1;
    damaged(&bad);
    let mut bad = good.clone();
    let idat = good.windows(4).rposition(|w| w == b"IDAT").unwrap();
    bad[idat + 5] ^= 1;
    damaged(&bad);

    // A palette image whose index has no entry.
    let header = |color: u8| {
        let mut out = good[..8].to_vec();
        chunk(
            &mut out,
            b"IHDR",
            &[0, 0, 0, 1, 0, 0, 0, 1, 8, color, 0, 0, 0],
        );
        out
    };
    let finish = |mut out: Vec<u8>, raw: &[u8]| {
        chunk(
            &mut out,
            b"IDAT",
            &miniz_oxide::deflate::compress_to_vec_zlib(raw, 6),
        );
        chunk(&mut out, b"IEND", &[]);
        out
    };
    let mut out = header(3);
    chunk(&mut out, b"PLTE", &[1, 2, 3]);
    damaged(&finish(out, &[0, 1]));
    damaged(&finish(header(3), &[0, 0]));
    // Unknown filter, too little data, no data.
    damaged(&finish(header(0), &[5, 0]));
    damaged(&finish(header(0), &[0]));
    let mut out = header(0);
    chunk(&mut out, b"IEND", &[]);
    damaged(&out);

    // A critical chunk we do not know.
    let mut out = header(0);
    chunk(&mut out, b"ABCD", &[1]);
    assert!(matches!(
        decode(&finish(out, &[0, 9]), &Limits::default()),
        Err(Error::Unsupported(_))
    ));
}

// GIF.

/// LZW with a clear code before every pair of colours, which keeps the code
/// width constant.
fn lzw(pixels: &[u8], min_size: u8) -> Vec<u8> {
    let clear = 1u32 << min_size;
    let mut codes = Vec::new();
    for pair in pixels.chunks(2) {
        codes.push(clear);
        codes.extend(pair.iter().map(|&p| u32::from(p)));
    }
    codes.push(clear + 1);
    let size = u32::from(min_size) + 1;
    let mut out = vec![min_size];
    let bytes = pack(codes.into_iter().map(|c| (c, size)));
    for part in bytes.chunks(255) {
        out.push(part.len() as u8);
        out.extend_from_slice(part);
    }
    out.push(0);
    out
}

/// Packs codes of the given widths, least significant bit first.
fn pack(codes: impl Iterator<Item = (u32, u32)>) -> Vec<u8> {
    let (mut acc, mut bits, mut out) = (0u32, 0, Vec::new());
    for (code, size) in codes {
        acc |= code << bits;
        bits += size;
        while bits >= 8 {
            out.push(acc as u8);
            acc >>= 8;
            bits -= 8;
        }
    }
    if bits > 0 {
        out.push(acc as u8);
    }
    out
}

const COLORS: [[u8; 3]; 4] = [[10, 20, 30], [200, 0, 0], [0, 200, 0], [0, 0, 200]];

fn gif_header(width: u16, height: u16) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&[0x81, 0, 0]);
    out.extend_from_slice(&COLORS.concat());
    out
}

struct GifFrame<'a> {
    left: u16,
    top: u16,
    width: u16,
    height: u16,
    disposal: u8,
    transparent: Option<u8>,
    delay: u16,
    pixels: &'a [u8],
}

fn gif_frame(out: &mut Vec<u8>, f: &GifFrame) {
    out.extend_from_slice(&[
        0x21,
        0xF9,
        4,
        f.disposal << 2 | u8::from(f.transparent.is_some()),
    ]);
    out.extend_from_slice(&f.delay.to_le_bytes());
    out.extend_from_slice(&[f.transparent.unwrap_or(0), 0]);
    out.push(0x2C);
    for v in [f.left, f.top, f.width, f.height] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.push(0);
    out.extend_from_slice(&lzw(f.pixels, 2));
}

/// A canvas written as one letter per pixel.
fn canvas(rows: &[&str]) -> Image {
    let mut image = Image::new(rows[0].len() as u32, rows.len() as u32).unwrap();
    for (y, row) in rows.iter().enumerate() {
        for (x, c) in row.bytes().enumerate() {
            image.pixels[y * row.len() + x] = match c {
                b'.' => 0,
                _ => {
                    let [r, g, b] = COLORS[usize::from(c - b'0')];
                    premultiply(r, g, b, 255)
                }
            };
        }
    }
    image
}

#[test]
fn gif_disposal_and_transparency() {
    let full = |disposal, pixels| GifFrame {
        left: 0,
        top: 0,
        width: 3,
        height: 2,
        disposal,
        transparent: Some(0),
        delay: 0,
        pixels,
    };
    let patch = |left, disposal, pixels| GifFrame {
        left,
        top: 0,
        width: 1,
        height: 2,
        disposal,
        transparent: Some(0),
        delay: 7,
        pixels,
    };
    let mut file = gif_header(3, 2);
    // Restore previous on the first frame gives back an empty canvas.
    gif_frame(&mut file, &full(3, &[1; 6]));
    gif_frame(&mut file, &full(1, &[2, 2, 0, 0, 2, 2]));
    // Keep, then clear the rectangle, then undo, then draw on what is left.
    gif_frame(&mut file, &patch(0, 2, &[3, 0]));
    gif_frame(&mut file, &patch(1, 3, &[1, 1]));
    gif_frame(&mut file, &patch(2, 0, &[3, 3]));
    // A frame reaching outside of the canvas is clipped.
    gif_frame(&mut file, &patch(3, 1, &[1, 1]));
    file.push(0x3B);

    let a = decode_animation(&file, &Limits::default()).unwrap();
    assert!(!a.truncated);
    assert_eq!(a.plays, Some(1));
    let want = [
        canvas(&["111", "111"]),
        canvas(&["22.", ".22"]),
        canvas(&["32.", ".22"]),
        canvas(&[".1.", ".12"]),
        canvas(&[".23", ".23"]),
        canvas(&[".23", ".23"]),
    ];
    assert_eq!(a.frames.len(), want.len());
    for (i, (got, want)) in a.frames.iter().zip(&want).enumerate() {
        assert_eq!(&got.image, want, "frame {i}");
    }
    assert_eq!(a.frames[0].delay_ms, 0);
    assert_eq!(a.frames[0].display_delay_ms(), 100);
    assert_eq!(a.frames[2].delay_ms, 70);
    assert_eq!(a.frames[2].display_delay_ms(), 70);
    // The still picture is the first frame.
    assert_eq!(whole(&file, "first frame"), want[0]);

    // Streaming gives the same, also after starting over.
    let mut gif = fe_image::GifDecoder::new(&file, &Limits::default()).unwrap();
    for _ in 0..2 {
        for (i, want) in want.iter().enumerate() {
            let delay = gif.next_frame().unwrap().unwrap();
            assert!(delay >= 20);
            assert_eq!(gif.canvas(), want, "frame {i}");
        }
        assert_eq!(gif.next_frame().unwrap(), None);
        assert!(!gif.truncated());
        gif.rewind();
    }
}

#[test]
fn gif_long_strings_and_interlacing() {
    // A run of one colour written with the code that is being defined, which
    // is the special case of LZW: clear, 1, 6, 7, 8, end.
    let codes: [(u32, u32); 6] = [(4, 3), (1, 3), (6, 3), (7, 3), (8, 4), (5, 4)];
    let data = pack(codes.into_iter());
    let mut file = gif_header(5, 2);
    file.extend_from_slice(&[0x2C, 0, 0, 0, 0, 5, 0, 2, 0, 0, 2, data.len() as u8]);
    file.extend_from_slice(&data);
    file.extend_from_slice(&[0, 0x3B]);
    assert_eq!(whole(&file, "kwkwk"), canvas(&["11111", "11111"]));

    // Ten rows stored in the four passes of interlacing.
    let order = [0, 8, 4, 2, 6, 1, 3, 5, 7, 9];
    let pixels: Vec<u8> = order.iter().map(|&y| (y % 4) as u8).collect();
    let mut file = gif_header(1, 10);
    file.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 10, 0, 0x40]);
    file.extend_from_slice(&lzw(&pixels, 2));
    file.push(0x3B);
    let rows = ["0", "1", "2", "3", "0", "1", "2", "3", "0", "1"];
    assert_eq!(whole(&file, "interlaced"), canvas(&rows));
}

#[test]
fn gif_errors() {
    let decode_one = |file: &[u8]| decode(file, &Limits::default());
    // A colour number beyond the table.
    let mut file = gif_header(2, 1);
    file.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 1, 0, 0]);
    file.extend_from_slice(&lzw(&[1, 5], 3));
    file.push(0x3B);
    assert!(matches!(decode_one(&file), Err(Error::Damaged(_))));
    // No frame at all.
    let mut file = gif_header(2, 1);
    file.push(0x3B);
    assert!(matches!(decode_one(&file), Err(Error::Damaged(_))));
    // Fewer pixels than the frame has: the rest stays empty and is flagged.
    let mut file = gif_header(3, 1);
    file.extend_from_slice(&[0x2C, 0, 0, 0, 0, 3, 0, 1, 0, 0]);
    file.extend_from_slice(&lzw(&[1, 2], 2));
    file.push(0x3B);
    let got = decode_one(&file).unwrap();
    assert!(got.truncated);
    assert_eq!(got.image, canvas(&["12."]));
}

// BMP.

struct Bmp {
    width: i32,
    height: i32,
    bpp: u16,
    compression: u32,
    header: u32,
    masks: Vec<u32>,
    palette: Vec<[u8; 3]>,
    data: Vec<u8>,
}

impl Bmp {
    fn build(&self) -> Vec<u8> {
        let mut dib = self.header.to_le_bytes().to_vec();
        let core = self.header == 12;
        if core {
            dib.extend_from_slice(&(self.width as u16).to_le_bytes());
            dib.extend_from_slice(&(self.height as u16).to_le_bytes());
            dib.extend_from_slice(&[1, 0]);
            dib.extend_from_slice(&self.bpp.to_le_bytes());
        } else {
            dib.extend_from_slice(&self.width.to_le_bytes());
            dib.extend_from_slice(&self.height.to_le_bytes());
            dib.extend_from_slice(&[1, 0]);
            dib.extend_from_slice(&self.bpp.to_le_bytes());
            dib.extend_from_slice(&self.compression.to_le_bytes());
            dib.resize(32, 0);
            dib.extend_from_slice(&(self.palette.len() as u32).to_le_bytes());
            dib.resize(40, 0);
            for m in &self.masks {
                dib.extend_from_slice(&m.to_le_bytes());
            }
            dib.resize(dib.len().max(self.header as usize), 0);
        }
        for &[r, g, b] in &self.palette {
            dib.extend_from_slice(&[b, g, r]);
            if !core {
                dib.push(0);
            }
        }
        let offset = 14 + dib.len() as u32;
        let mut out = b"BM".to_vec();
        out.extend_from_slice(&(offset + self.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&dib);
        out.extend_from_slice(&self.data);
        out
    }
}

fn bmp(width: i32, height: i32, bpp: u16, data: Vec<u8>) -> Bmp {
    Bmp {
        width,
        height,
        bpp,
        compression: 0,
        header: 40,
        masks: Vec::new(),
        palette: Vec::new(),
        data,
    }
}

#[test]
fn bmp_variants() {
    let c = |i: usize| {
        let [r, g, b] = COLORS[i];
        premultiply(r, g, b, 255)
    };
    let image =
        |w: u32, pixels: Vec<u32>| Image::from_pixels(w, pixels.len() as u32 / w, pixels).unwrap();

    // Top down, 24 bit, with padded rows.
    let mut file = bmp(1, -2, 24, vec![3, 2, 1, 0, 6, 5, 4, 0]);
    let want = image(1, vec![0xFF01_0203, 0xFF04_0506]);
    assert_eq!(whole(&file.build(), "top down"), want);
    file.height = 2;
    let flipped = image(1, vec![0xFF04_0506, 0xFF01_0203]);
    assert_eq!(whole(&file.build(), "bottom up"), flipped);

    // The old OS/2 header with a three byte palette.
    let mut file = bmp(3, 1, 8, vec![2, 1, 0, 0]);
    file.header = 12;
    file.palette = COLORS.to_vec();
    file.palette.resize(256, [0; 3]);
    let want = image(3, vec![c(2), c(1), c(0)]);
    assert_eq!(whole(&file.build(), "core header"), want);

    // 4 bit run length coding with a literal block and a jump.
    let mut file = bmp(
        6,
        3,
        4,
        vec![
            5, 0x12, 0, 0, // Bottom row: five pixels alternating, end of line.
            0, 3, 0x32, 0x10, // Three literal pixels.
            0, 2, 1, 1, // One right, one up.
            2, 0x33, 0, 1, // Two more, end of bitmap.
        ],
    );
    file.compression = 2;
    file.palette = COLORS.to_vec();
    let want = image(
        6,
        vec![
            // Top row: skipped pixels show the first colour.
            c(0),
            c(0),
            c(0),
            c(0),
            c(3),
            c(3),
            // Middle row: the literals.
            c(3),
            c(2),
            c(1),
            c(0),
            c(0),
            c(0),
            // Bottom row.
            c(1),
            c(2),
            c(1),
            c(2),
            c(1),
            c(0),
        ],
    );
    assert_eq!(whole(&file.build(), "rle4"), want);

    // 16 bit with the default 5-5-5 layout.
    let file = bmp(2, 1, 16, vec![0x1F, 0x00, 0x00, 0x7C]);
    let want = image(2, vec![0xFF00_00FF, 0xFFFF_0000]);
    assert_eq!(whole(&file.build(), "555"), want);

    // 4-4-4-4 with alpha: every 4 bit value stands for 17 times itself.
    let mut file = bmp(16, 1, 16, Vec::new());
    for i in 0..16u16 {
        let v = i << 12 | 0xF00 | i << 4 | (15 - i);
        file.data.extend_from_slice(&v.to_le_bytes());
    }
    file.compression = 3;
    file.header = 108;
    file.masks = vec![0x0F00, 0x00F0, 0x000F, 0xF000];
    let want = image(
        16,
        (0..16)
            .map(|i: u8| premultiply(255, i * 17, (15 - i) * 17, i * 17))
            .collect(),
    );
    assert_eq!(whole(&file.build(), "4444"), want);

    // Ten bit channels after a plain 40 byte header.
    let mut file = bmp(1, 1, 32, (1023u32 << 20 | 512 << 10).to_le_bytes().to_vec());
    file.compression = 3;
    file.masks = vec![0x3FF0_0000, 0x000F_FC00, 0x0000_03FF];
    assert_eq!(whole(&file.build(), "10 bit"), image(1, vec![0xFFFF_8000]));

    // A colour number without a palette entry.
    let mut file = bmp(1, 1, 8, vec![9, 0, 0, 0]);
    file.palette = COLORS.to_vec();
    assert!(matches!(
        decode(&file.build(), &Limits::default()),
        Err(Error::Damaged(_))
    ));
    // Compressed formats inside a bitmap are not handled.
    let mut file = bmp(1, 1, 24, vec![0; 4]);
    file.compression = 4;
    assert!(matches!(
        decode(&file.build(), &Limits::default()),
        Err(Error::Unsupported(_))
    ));
}

// PNM, QOI and general behaviour.

#[test]
fn pnm_text_and_binary() {
    let want = Image::from_pixels(2, 1, vec![0xFF00_80FF, 0xFFFF_0000]).unwrap();
    let text = b"P3 # colours\n# more\n2 1\n100\n0 50 100 100 0 0\n";
    assert_eq!(whole(text, "P3"), want);
    let mut wide = b"P6\n2 1\n65535\n".to_vec();
    for v in [0u16, 32896, 65535, 65535, 0, 0] {
        wide.extend_from_slice(&v.to_be_bytes());
    }
    assert_eq!(whole(&wide, "wide P6"), want);
    let gray = Image::from_pixels(2, 1, vec![0xFF00_0000, 0xFFFF_FFFF]).unwrap();
    assert_eq!(whole(b"P2 2 1 1 0 1\n", "P2"), gray);
    assert_eq!(whole(b"P5 2 1 255\n\x00\xFF", "P5"), gray);
    for bad in [
        &b"P2 2 1 0 0 0\n"[..],
        b"P2 2 1 70000 0 0\n",
        b"P2 2 1 9 10 0\n",
        b"P2 2 x 9 0 0\n",
        b"P5 2 1 255x\x00\x00",
        b"P2 99999999999 1 9 0\n",
    ] {
        assert!(
            matches!(decode(bad, &Limits::default()), Err(Error::Damaged(_))),
            "{:?}",
            String::from_utf8_lossy(bad)
        );
    }
}

#[test]
fn round_trips_are_exact() {
    let sizes = [
        (1, 1),
        (1, 9),
        (9, 1),
        (7, 5),
        (64, 64),
        (101, 57),
        (700, 3),
    ];
    for (w, h) in sizes {
        for image in [photo(w, h), translucent(w, h), Image::new(w, h).unwrap()] {
            for mode in [
                PngCompression::Fast,
                PngCompression::Default,
                PngCompression::Best,
            ] {
                let file = encode_png(&image, mode).unwrap();
                assert_eq!(whole(&file, "png"), image, "png {w}x{h} {mode:?}");
            }
            let file = encode_qoi(&image).unwrap();
            assert_eq!(detect(&file), Some(Format::Qoi));
            assert_eq!(whole(&file, "qoi"), image, "qoi {w}x{h}");
            if image.is_opaque() {
                let file = encode_bmp(&image).unwrap();
                assert_eq!(whole(&file, "bmp"), image, "bmp {w}x{h}");
            }
        }
    }
}

#[test]
fn premultiplied_pixels_survive_straight_alpha() {
    for a in 0..=255u8 {
        for c in 0..=a {
            let p = u32::from_be_bytes([a, c, a - c, c / 2]);
            let [r, g, b, alpha] = fe_image::unpremultiply(p);
            assert_eq!(premultiply(r, g, b, alpha), p, "alpha {a} colour {c}");
        }
    }
    // Rounded to nearest, not cut off.
    for a in 0..=255u32 {
        for c in 0..=255u32 {
            let got = premultiply(c as u8, 0, 0, a as u8) >> 16 & 0xFF;
            assert_eq!(got, (c * a + 127) / 255);
        }
    }
}

#[test]
fn names_and_detection() {
    assert_eq!(Format::from_file_name("a.b.JPEG"), Some(Format::Jpeg));
    assert_eq!(Format::from_file_name("pic.pgm"), Some(Format::Pnm));
    assert_eq!(Format::from_file_name("png"), None);
    assert_eq!(Format::from_file_name("notes.txt"), None);
    for data in [
        &b""[..],
        b"BMW is a car maker",
        b"P7\n",
        b"GIF88a",
        b"\x89PNG",
    ] {
        assert_eq!(detect(data), None, "{data:?}");
        assert_eq!(probe(data), Err(Error::UnknownFormat));
    }
}

#[test]
fn encoders_reject_nonsense() {
    let bad = Image {
        width: 3,
        height: 3,
        pixels: vec![0; 8],
    };
    let empty = Image {
        width: 0,
        height: 5,
        pixels: Vec::new(),
    };
    for image in [bad, empty] {
        for format in [Format::Png, Format::Jpeg, Format::Bmp, Format::Qoi] {
            assert!(matches!(
                fe_image::encode(&image, format),
                Err(Error::InvalidArgument(_))
            ));
        }
    }
    let one = Image::new(1, 1).unwrap();
    assert!(!Format::Gif.can_encode());
    assert!(matches!(
        fe_image::encode(&one, Format::Gif),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn limits_are_checked_before_allocating() {
    let limits = Limits::default();
    // Headers that ask for absurd sizes, a few bytes each.
    let mut png = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
    chunk(
        &mut png,
        b"IHDR",
        &[
            0x7F, 0xFF, 0xFF, 0xFF, 0x7F, 0xFF, 0xFF, 0xFF, 8, 6, 0, 0, 0,
        ],
    );
    let gif = gif_header(65535, 65535);
    let jpeg = [
        0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0xFF, 0xFF, 0xFF, 0xFF, 1, 1, 0x11, 0, 0xFF, 0xD9,
    ];
    let bmp = bmp(1 << 30, 1 << 30, 24, vec![0; 4]).build();
    let qoi = b"qoif\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF\x04\x00";
    let pnm = b"P6 4000000000 4000000000 255\n";
    for (name, data) in [
        ("png", &png[..]),
        ("gif", &gif),
        ("jpeg", &jpeg),
        ("bmp", &bmp),
        ("qoi", qoi),
        ("pnm", pnm),
    ] {
        assert_eq!(decode(data, &limits), Err(Error::TooLarge), "{name}");
        assert!(probe(data).is_ok(), "{name} can still be probed");
    }

    // Each limit on its own.
    let file = encode_png(&photo(100, 50), PngCompression::Fast).unwrap();
    for small in [
        Limits {
            max_width: 99,
            ..limits
        },
        Limits {
            max_height: 49,
            ..limits
        },
        Limits {
            max_pixels: 4999,
            ..limits
        },
        Limits {
            max_memory: 20_000,
            ..limits
        },
    ] {
        assert_eq!(decode(&file, &small), Err(Error::TooLarge), "{small:?}");
    }
    let exact = Limits {
        max_width: 100,
        max_height: 50,
        max_pixels: 5000,
        ..limits
    };
    assert!(decode(&file, &exact).is_ok());

    // An animation that is too long.
    let mut file = gif_header(2, 2);
    for _ in 0..5 {
        gif_frame(
            &mut file,
            &GifFrame {
                left: 0,
                top: 0,
                width: 2,
                height: 2,
                disposal: 1,
                transparent: None,
                delay: 5,
                pixels: &[1; 4],
            },
        );
    }
    file.push(0x3B);
    let few = Limits {
        max_frames: 4,
        ..limits
    };
    assert_eq!(decode_animation(&file, &few), Err(Error::TooLarge));
    assert_eq!(decode_animation(&file, &limits).unwrap().frames.len(), 5);
}

/// After an error the decoder must not go on reading what follows the broken
/// place as if it were new frames.
#[test]
fn gif_decoder_stops_after_an_error() {
    let frame = GifFrame {
        left: 0,
        top: 0,
        width: 2,
        height: 2,
        disposal: 1,
        transparent: None,
        delay: 5,
        pixels: &[1; 4],
    };
    let mut file = gif_header(2, 2);
    gif_frame(&mut file, &frame);
    // A block type that does not exist, followed by a good frame.
    file.push(0x77);
    gif_frame(&mut file, &frame);
    file.push(0x3B);

    let mut gif = GifDecoder::new(&file, &Limits::default()).unwrap();
    assert!(gif.next_frame().unwrap().is_some());
    assert!(matches!(gif.next_frame(), Err(Error::Damaged(_))));
    assert_eq!(gif.next_frame(), Ok(None));
    gif.rewind();
    assert!(gif.next_frame().unwrap().is_some());
}

/// A photograph held upright: the coefficients and planes are no longer needed
/// while the picture is turned, so they must not count against the memory
/// limit at that moment.
#[test]
fn turning_a_jpeg_does_not_count_the_working_memory() {
    let (w, h) = (640u32, 480u32);
    let options = fe_image::JpegOptions {
        quality: 80,
        subsampling: fe_image::Subsampling::Full,
    };
    let plain = fe_image::encode_jpeg(&photo(w, h), &options).unwrap();
    // An EXIF segment that asks for a quarter turn.
    let exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
    let mut turned = plain[..2].to_vec();
    turned.extend([0xFF, 0xE1]);
    turned.extend((exif.len() as u16 + 2).to_be_bytes());
    turned.extend_from_slice(exif);
    turned.extend_from_slice(&plain[2..]);

    // Three planes and two pictures are 11 bytes per pixel, two pictures are 8.
    let limits = Limits {
        max_memory: (w * h * 9) as usize,
        ..Limits::default()
    };
    let upright = whole(&plain, "plain");
    let got = decode(&turned, &limits).unwrap().image;
    assert_eq!((got.width, got.height), (h, w));
    // The turn goes clockwise, and it is checked for every pixel.
    for y in 0..got.height {
        for x in 0..got.width {
            assert_eq!(got.pixel(x, y), upright.pixel(y, h - 1 - x), "{x},{y}");
        }
    }
}

#[test]
fn bmp_with_an_alpha_mask_that_is_never_used_is_opaque() {
    for bpp in [16u16, 32] {
        let (masks, one, clear): (Vec<u32>, u32, u32) = if bpp == 16 {
            (vec![0x7C00, 0x03E0, 0x001F, 0x8000], 0x7C00, 0x8000)
        } else {
            (
                vec![0x00FF_0000, 0xFF00, 0xFF, 0xFF00_0000],
                0x00FF_0000,
                0xFF00_0000,
            )
        };
        let pack = |values: [u32; 2]| -> Vec<u8> {
            let size = usize::from(bpp / 8);
            let mut row: Vec<u8> = values
                .iter()
                .flat_map(|v| v.to_le_bytes()[..size].to_vec())
                .collect();
            row.resize(row.len().next_multiple_of(4), 0);
            row
        };
        let mut file = bmp(2, 1, bpp, pack([one, one]));
        file.compression = 3;
        file.header = 108;
        file.masks = masks;
        let red = Image::from_pixels(2, 1, vec![0xFFFF_0000; 2]).unwrap();
        assert_eq!(whole(&file.build(), "alpha never set"), red, "{bpp}");

        // As soon as one pixel is opaque the mask counts.
        file.data = pack([one, one | clear]);
        let mixed = Image::from_pixels(2, 1, vec![0, 0xFFFF_0000]).unwrap();
        assert_eq!(whole(&file.build(), "alpha used"), mixed, "{bpp}");
    }
}

#[test]
fn gif_without_a_colour_table() {
    // The usual invisible pixel: no table, and colour 1 is transparent.
    let file =
        b"GIF89a\x01\0\x01\0\0\0\0!\xF9\x04\x01\x0a\0\x01\0,\0\0\0\0\x01\0\x01\0\0\x02\x02L\x01\0;";
    assert_eq!(whole(file, "invisible pixel"), Image::new(1, 1).unwrap());

    // Without transparency the first two colours are black and white.
    let mut file = gif_header(2, 1);
    // Drop the global table and its flag.
    file.truncate(13);
    file[10] = 0;
    file.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 1, 0, 0]);
    file.extend_from_slice(&lzw(&[0, 1], 2));
    file.push(0x3B);
    let want = Image::from_pixels(2, 1, vec![0xFF00_0000, 0xFFFF_FFFF]).unwrap();
    assert_eq!(whole(&file, "no table"), want);
}

/// `probe` stops at the frame header, so a turn asked for behind it must not
/// change the size that `decode` gives.
#[test]
fn exif_behind_the_frame_header_is_ignored() {
    let plain = fe_image::encode_jpeg(&photo(24, 16), &fe_image::JpegOptions::default()).unwrap();
    let exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
    let scan = plain.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let mut file = plain[..scan].to_vec();
    file.extend([0xFF, 0xE1]);
    file.extend((exif.len() as u16 + 2).to_be_bytes());
    file.extend_from_slice(exif);
    file.extend_from_slice(&plain[scan..]);
    let info = probe(&file).unwrap();
    assert_eq!((info.width, info.height), (24, 16));
    assert_eq!(whole(&file, "late EXIF"), whole(&plain, "plain"));
}
