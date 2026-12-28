//! Decode and encode speed of a 12 megapixel picture. The numbers are printed,
//! nothing is asserted about them. Meaningful figures need
//! `cargo test --release -p fe-image --test speed -- --nocapture`.

mod common;

use common::*;
use fe_image::{
    Image, JpegOptions, Limits, PngCompression, Subsampling, decode, encode_bmp, encode_jpeg,
    encode_png, encode_qoi,
};
use std::time::Instant;

fn timed<T>(what: &str, pixels: usize, extra: &str, f: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let out = f();
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "{what:<28} {:>7.1} MP/s {:>7.0} ms {extra}",
        pixels as f64 / 1e6 / seconds,
        seconds * 1e3
    );
    out
}

fn measure(what: &str, data: &[u8], pixels: usize) {
    let size = format!("({:.1} MB file)", data.len() as f64 / 1e6);
    let out = timed(what, pixels, &size, || {
        decode(data, &Limits::default()).unwrap()
    });
    assert!(!out.truncated);
    assert_eq!(out.image.pixels.len(), pixels);
}

#[test]
fn twelve_megapixels() {
    let image: Image = photo(4000, 3000);
    let n = image.pixels.len();
    if cfg!(debug_assertions) {
        println!("this is a debug build, the numbers say little");
    }

    for (name, mode) in [
        ("encode PNG fast", PngCompression::Fast),
        ("encode PNG default", PngCompression::Default),
    ] {
        let file = timed(name, n, "", || encode_png(&image, mode).unwrap());
        measure(&name.replace("encode", "decode"), &file, n);
    }
    for (label, quality, subsampling) in [
        ("4:2:0", 85, Subsampling::Both),
        ("4:4:4", 92, Subsampling::Full),
    ] {
        let options = JpegOptions {
            quality,
            subsampling,
        };
        let file = timed(&format!("encode JPEG {label}"), n, "", || {
            encode_jpeg(&image, &options).unwrap()
        });
        measure(&format!("decode JPEG baseline {label}"), &file, n);
    }
    for (name, file) in [
        ("BMP", encode_bmp(&image).unwrap()),
        ("QOI", encode_qoi(&image).unwrap()),
    ] {
        measure(&format!("decode {name}"), &file, n);
    }

    // Progressive files need another encoder.
    if have("cjpeg") {
        let dir = tmp_dir("speed");
        let mut ppm = b"P6\n4000 3000\n255\n".to_vec();
        for &p in &image.pixels {
            ppm.extend_from_slice(&p.to_be_bytes()[1..]);
        }
        std::fs::write(dir.join("in.ppm"), ppm).unwrap();
        run(
            &dir,
            "cjpeg",
            &[
                "-quality",
                "85",
                "-progressive",
                "-outfile",
                "p.jpg",
                "in.ppm",
            ],
        );
        let file = std::fs::read(dir.join("p.jpg")).unwrap();
        measure("decode JPEG progressive", &file, n);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
