//! Cut and damaged files. Nothing may panic, hang or report a partial picture
//! as complete.
//!
//! The files in `tests/data` are small pictures in the variants that need other
//! software to write: progressive, restart markers, separate scans, CMYK and
//! EXIF JPEG, interlaced PNG, animated GIF and run length coded BMP.

mod common;

use common::*;
use fe_image::{
    Format, Image, JpegOptions, Limits, PngCompression, Subsampling, decode, decode_animation,
    detect, encode_bmp, encode_jpeg, encode_png, encode_qoi, probe,
};
use std::time::{Duration, Instant};

struct Sample {
    name: String,
    data: Vec<u8>,
}

fn samples(format: Format) -> Vec<Sample> {
    let mut out = Vec::new();
    let mut add = |name: &str, data: Vec<u8>| {
        out.push(Sample {
            name: name.to_string(),
            data,
        });
    };
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    for path in files {
        let data = std::fs::read(&path).unwrap();
        if detect(&data) == Some(format) {
            add(&path.file_name().unwrap().to_string_lossy(), data);
        }
    }

    let opaque = photo(30, 21);
    let alpha = translucent(30, 21);
    match format {
        Format::Png => {
            add(
                "rgb.png",
                encode_png(&opaque, PngCompression::Default).unwrap(),
            );
            add(
                "rgba.png",
                encode_png(&alpha, PngCompression::Fast).unwrap(),
            );
        }
        Format::Jpeg => {
            for (name, subsampling) in [
                ("420.jpg", Subsampling::Both),
                ("444.jpg", Subsampling::Full),
            ] {
                let options = JpegOptions {
                    quality: 80,
                    subsampling,
                };
                add(name, encode_jpeg(&opaque, &options).unwrap());
            }
        }
        Format::Bmp => add("rgb.bmp", encode_bmp(&opaque).unwrap()),
        Format::Qoi => {
            add("rgb.qoi", encode_qoi(&opaque).unwrap());
            add("rgba.qoi", encode_qoi(&alpha).unwrap());
        }
        Format::Pnm => {
            let mut binary = b"P6\n20 12\n255\n".to_vec();
            binary.extend((0..720).map(|i| (i * 7 % 256) as u8));
            add("binary.ppm", binary);
            let mut text = String::from("P2\n# gray\n12 8\n1000\n");
            for i in 0..96 {
                text += &format!("{}\n", i * 10);
            }
            add("text.pgm", text.into_bytes());
        }
        Format::Gif => {}
    }
    assert!(!out.is_empty());
    out
}

fn small_limits() -> Limits {
    Limits {
        max_width: 2048,
        max_height: 2048,
        max_pixels: 1 << 20,
        max_memory: 32 << 20,
        max_frames: 64,
    }
}

/// Every prefix of a file.
fn truncate(format: Format) {
    for Sample { name, data } in samples(format) {
        let full = whole(&data, &name);
        let animation = decode_animation(&data, &Limits::default()).unwrap();
        let mut partial = 0;
        let mut covered = 0;
        for len in 0..data.len() {
            let cut = &data[..len];
            let what = format!("{name} cut to {len} of {}", data.len());
            if let Ok(info) = probe(cut) {
                assert_eq!(
                    (info.width, info.height),
                    (full.width, full.height),
                    "{what}"
                );
            }
            if let Ok(a) = decode_animation(cut, &Limits::default()) {
                assert!(!a.frames.is_empty(), "{what}");
                assert!(a.frames.len() <= animation.frames.len(), "{what}");
                if !a.truncated {
                    assert_eq!(a.frames, animation.frames, "{what}");
                }
            }
            let Ok(got) = decode(cut, &Limits::default()) else {
                continue;
            };
            assert_eq!(
                (got.image.width, got.image.height),
                (full.width, full.height),
                "{what}"
            );
            if !got.truncated {
                assert_eq!(got.image, full, "{what}: called complete");
                continue;
            }
            partial += 1;
            covered = covered.max(present_pixels(format, &name, &got.image, &full, &what));
        }
        // Headers, tables and palettes give nothing to show, the rest must.
        assert!(
            partial > 32,
            "{name}: only {partial} of {} prefixes gave a picture",
            data.len()
        );
        assert!(
            covered > full.pixels.len() / 2,
            "{name}: never more than {covered} pixels"
        );
    }
}

/// Checks that what a partial picture shows is right and counts the pixels.
fn present_pixels(format: Format, name: &str, got: &Image, full: &Image, what: &str) -> usize {
    let present = got.pixels.iter().filter(|&&p| p != 0).count();
    match format {
        // Lossless formats show exact pixels or nothing. A cut text file may
        // end inside a number, which spoils that one pixel.
        Format::Png | Format::Bmp | Format::Qoi | Format::Pnm | Format::Gif => {
            let wrong = got
                .pixels
                .iter()
                .zip(&full.pixels)
                .filter(|&(&g, &f)| g != 0 && g != f)
                .count();
            let allowed = usize::from(name == "text.pgm");
            // The palette picture has holes where a disposed frame was.
            assert!(wrong <= allowed, "{what}: {wrong} wrong pixels");
        }
        // Sequential JPEG with one scan: everything well above the first hole
        // is exact. Turned pictures and later scans are not rows.
        Format::Jpeg if name == "420.jpg" || name == "444.jpg" || name == "restart.jpg" => {
            let first_hole = got.pixels.iter().position(|&p| p == 0);
            let rows = first_hole.map_or(full.height, |i| i as u32 / full.width);
            let sure = (rows.saturating_sub(17) * full.width) as usize;
            assert_eq!(got.pixels[..sure], full.pixels[..sure], "{what}");
        }
        Format::Jpeg => {}
    }
    present
}

#[test]
fn every_truncation_of_png() {
    truncate(Format::Png);
}

#[test]
fn every_truncation_of_jpeg() {
    truncate(Format::Jpeg);
}

#[test]
fn every_truncation_of_gif() {
    truncate(Format::Gif);
}

#[test]
fn every_truncation_of_bmp() {
    truncate(Format::Bmp);
}

#[test]
fn every_truncation_of_qoi() {
    truncate(Format::Qoi);
}

#[test]
fn every_truncation_of_pnm() {
    truncate(Format::Pnm);
}

/// One random change to a file.
fn damage(data: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = data.to_vec();
    match rng.below(8) {
        0 => {
            let at = rng.below(out.len());
            out[at] ^= 1 << rng.below(8);
        }
        1 => {
            for _ in 0..1 + rng.below(16) {
                let at = rng.below(out.len());
                out[at] = rng.byte();
            }
        }
        // Extreme values in what may be a size, a length or an offset. Headers
        // get half of them.
        2 => {
            let range = if rng.below(2) == 0 {
                out.len().min(64)
            } else {
                out.len()
            };
            let at = rng.below(range);
            let value: u32 = [
                0,
                1,
                0x7F,
                0xFF,
                0x7FFF,
                0xFFFF,
                0x0001_0000,
                0x7FFF_FFFF,
                0x8000_0000,
                u32::MAX,
            ][rng.below(10)];
            let bytes = if rng.below(2) == 0 {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            let n = [1, 2, 4][rng.below(3)];
            for (slot, &b) in out[at..].iter_mut().zip(&bytes[..n]) {
                *slot = b;
            }
        }
        // Remove, repeat or swap a range.
        3 => {
            let at = rng.below(out.len());
            let end = (at + 1 + rng.below(64)).min(out.len());
            out.drain(at..end);
        }
        4 => {
            let at = rng.below(out.len());
            let end = (at + 1 + rng.below(64)).min(out.len());
            let part = out[at..end].to_vec();
            let to = rng.below(out.len());
            out.splice(to..to, part);
        }
        // Cut and append noise.
        5 => {
            out.truncate(rng.below(out.len()));
            for _ in 0..rng.below(64) {
                out.push(rng.byte());
            }
        }
        // Flood a range with one value.
        6 => {
            let at = rng.below(out.len());
            let end = (at + 1 + rng.below(200)).min(out.len());
            let value = [0, 0xFF, 0x80, rng.byte()][rng.below(4)];
            out[at..end].fill(value);
        }
        _ => {
            for _ in 0..1 + rng.below(4) {
                let a = rng.below(out.len());
                let b = rng.below(out.len());
                out.swap(a, b);
            }
        }
    }
    out
}

/// Decodes in every way. Returns whether the still decode succeeded.
fn exercise(data: &[u8], what: &str) -> bool {
    let limits = small_limits();
    let started = Instant::now();
    let _ = probe(data);
    let still = decode(data, &limits);
    if let Ok(d) = &still {
        assert_eq!(
            d.image.pixels.len(),
            (d.image.width * d.image.height) as usize,
            "{what}"
        );
        assert!(d.image.pixels.len() <= 1 << 20, "{what}: over the limit");
    }
    let _ = decode_animation(data, &limits);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(5), "{what}: took {took:?}");
    still.is_ok()
}

/// Runs `f` and names the input if it panics.
fn guard(data: &[u8], what: &str, f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("fe-image-failure.bin");
        std::fs::write(&path, data).unwrap();
        panic!("{what} failed, input saved to {}", path.display());
    }
}

fn corrupt(format: Format, rounds: usize) {
    let samples = samples(format);
    let mut rng = Rng(0x1234_5678 + format as u64);
    let mut survived = 0;
    for round in 0..rounds {
        let sample = &samples[round % samples.len()];
        let mut data = damage(&sample.data, &mut rng);
        while rng.below(3) == 0 && !data.is_empty() {
            data = damage(&data, &mut rng);
        }
        let what = format!("{} round {round}", sample.name);
        guard(&data, &what, || {
            survived += usize::from(exercise(&data, &what));
        });
    }
    println!("{format:?}: {survived} of {rounds} damaged files still decoded");
}

#[test]
fn corrupted_png() {
    corrupt(Format::Png, 4000);
}

#[test]
fn corrupted_jpeg() {
    corrupt(Format::Jpeg, 8000);
}

#[test]
fn corrupted_gif() {
    corrupt(Format::Gif, 4000);
}

#[test]
fn corrupted_bmp() {
    corrupt(Format::Bmp, 4000);
}

#[test]
fn corrupted_qoi() {
    corrupt(Format::Qoi, 4000);
}

#[test]
fn corrupted_pnm() {
    corrupt(Format::Pnm, 4000);
}

/// Checksums would stop most damaged PNG files at once. Here they are made
/// right again, so that the damage reaches the code behind them.
#[test]
fn corrupted_png_with_valid_checksums() {
    fn repair(data: &mut [u8]) {
        let mut at = 8;
        while at + 12 <= data.len() {
            let len = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let Some(end) = at.checked_add(8 + len).filter(|&e| e + 4 <= data.len()) else {
                break;
            };
            let mut c = !0u32;
            for &b in &data[at + 4..end] {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1));
                }
            }
            data[end..end + 4].copy_from_slice(&(!c).to_be_bytes());
            at = end + 4;
        }
    }
    let samples = samples(Format::Png);
    let mut rng = Rng(99);
    let mut survived = 0;
    for round in 0..6000 {
        let sample = &samples[round % samples.len()];
        let mut data = damage(&sample.data, &mut rng);
        repair(&mut data);
        let what = format!("{} round {round}", sample.name);
        guard(&data, &what, || {
            survived += usize::from(exercise(&data, &what));
        });
    }
    println!("{survived} of 6000 still decoded");
}

/// A valid start followed by nothing but noise.
#[test]
fn noise_after_a_signature() {
    let starts: [&[u8]; 8] = [
        b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR",
        b"\xFF\xD8\xFF",
        b"\xFF\xD8\xFF\xC0\x00\x11\x08\x00\x20\x00\x20\x03\x01\x22\x00\x02\x11\x00\x03\x11\x00",
        b"\xFF\xD8\xFF\xC2\x00\x11\x08\x00\x20\x00\x20\x03\x01\x22\x00\x02\x11\x00\x03\x11\x00",
        b"GIF89a\x08\x00\x08\x00\x80\x00\x00",
        b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x08\0\0\0\x08\0\0\0\x01\0\x08\0",
        b"qoif\0\0\0\x10\0\0\0\x10\x04\x00",
        b"P6 16 16 255 ",
    ];
    let mut rng = Rng(5);
    for round in 0..6000 {
        let mut data = starts[round % starts.len()].to_vec();
        for _ in 0..rng.below(300) {
            // Plenty of 0xFF to produce markers inside JPEG data.
            data.push(if rng.below(5) == 0 { 0xFF } else { rng.byte() });
        }
        let what = format!("noise round {round}");
        guard(&data, &what, || {
            exercise(&data, &what);
        });
    }
}

/// Hostile files that are small but ask for a lot of work.
#[test]
fn small_files_stay_cheap() {
    let base = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/progressive.jpg"),
    )
    .unwrap();
    // The first scan repeated hundreds of times.
    let sos = base.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let next = sos
        + 2
        + base[sos + 2..]
            .windows(2)
            .position(|w| w[0] == 0xFF && w[1] != 0 && !(0xD0..=0xD7).contains(&w[1]))
            .unwrap();
    let mut many = base[..sos].to_vec();
    for _ in 0..1000 {
        many.extend_from_slice(&base[sos..next]);
    }
    many.extend_from_slice(&[0xFF, 0xD9]);
    assert!(decode(&many, &Limits::default()).is_err());

    // Endless blocks that do nothing, in a GIF.
    let mut gif = b"GIF89a\x04\x00\x04\x00\x00\x00\x00".to_vec();
    gif.extend(std::iter::repeat_n(0u8, 1 << 20));
    let started = Instant::now();
    assert!(decode(&gif, &Limits::default()).is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// A progressive JPEG of a few kilobytes in which every scan says "nothing
/// changes" for the whole picture. Walking each block coefficient by
/// coefficient for that takes many seconds.
#[test]
fn empty_refinement_scans_stay_cheap() {
    let side = 4096u16;
    let mut file = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 67, 0];
    file.extend([1u8; 64]);
    file.extend([0xFF, 0xC2, 0, 11, 8]);
    file.extend(side.to_be_bytes());
    file.extend(side.to_be_bytes());
    file.extend([1, 1, 0x11, 0]);
    // One code of one bit: the block ends here, and 16383 to 32766 after it.
    file.extend([0xFF, 0xC4, 0, 20, 0x10, 1]);
    file.extend([0u8; 15]);
    file.push(0xE0);
    let runs = (usize::from(side / 8).pow(2)).div_ceil(32767);
    for scan in 0..127 {
        let approximation = if scan == 0 { 0x00 } else { 0x10 };
        file.extend([0xFF, 0xDA, 0, 8, 1, 1, 0x00, 1, 63, approximation]);
        let (mut acc, mut bits) = (0u64, 0);
        for _ in 0..runs {
            acc = acc << 15 | 0x3FFF;
            bits += 15;
            while bits >= 8 {
                bits -= 8;
                let byte = (acc >> bits) as u8;
                file.push(byte);
                if byte == 0xFF {
                    file.push(0);
                }
            }
        }
        if bits > 0 {
            let byte = (acc << (8 - bits)) as u8 | ((1 << (8 - bits)) - 1);
            file.push(byte);
            if byte == 0xFF {
                file.push(0);
            }
        }
    }
    file.extend([0xFF, 0xD9]);
    assert!(file.len() < 8192);

    let started = Instant::now();
    let got = decode(&file, &Limits::default()).unwrap();
    let took = started.elapsed();
    assert!(!got.truncated);
    assert!(got.image.pixels.iter().all(|&p| p == 0xFF80_8080));
    assert!(took < Duration::from_secs(4), "took {took:?}");
}
