//! Helpers shared by the integration tests.

#![allow(dead_code)]

use fe_image::{Image, Limits, decode, unpremultiply};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Small deterministic random numbers.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    pub fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }
}

/// An opaque picture with smooth areas, edges and a little noise.
pub fn photo(width: u32, height: u32) -> Image {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut image = Image::new(width, height).unwrap();
    for y in 0..height {
        for x in 0..width {
            let mut r = x * 255 / width.max(2);
            let mut g = y * 255 / height.max(2);
            let mut b = (x + y) % 64 * 2 + 60;
            let (dx, dy) = (
                i64::from(x) - i64::from(width / 3),
                i64::from(y) - i64::from(height / 2),
            );
            if dx * dx + dy * dy < i64::from(width.min(height) / 4).pow(2) {
                (r, g, b) = (230, 60, 40);
            }
            let noise = (rng.next() % 9) as u32;
            let pix = |v: u32| (v + noise).min(255);
            image.pixels[(y * width + x) as usize] =
                0xFF00_0000 | pix(r) << 16 | pix(g) << 8 | pix(b);
        }
    }
    image
}

/// A picture with every kind of alpha.
pub fn translucent(width: u32, height: u32) -> Image {
    let base = photo(width, height);
    let mut bytes = Vec::new();
    for (i, &p) in base.pixels.iter().enumerate() {
        let x = i as u32 % width;
        let [r, g, b, _] = unpremultiply(p);
        let a = match x % 7 {
            0 => 0,
            1 => 255,
            _ => (x * 255 / width.max(2)) as u8,
        };
        bytes.extend_from_slice(&[r, g, b, a]);
    }
    Image::from_straight_rgba(width, height, &bytes).unwrap()
}

/// Largest and mean difference over all four channels.
pub fn difference(a: &Image, b: &Image) -> (u32, f64) {
    assert_eq!((a.width, a.height), (b.width, b.height), "sizes differ");
    let mut max = 0;
    let mut sum = 0u64;
    for (&x, &y) in a.pixels.iter().zip(&b.pixels) {
        for (c, d) in x.to_be_bytes().into_iter().zip(y.to_be_bytes()) {
            let diff = u32::from(c.abs_diff(d));
            max = max.max(diff);
            sum += u64::from(diff);
        }
    }
    (max, sum as f64 / (a.pixels.len() * 4) as f64)
}

#[track_caller]
pub fn assert_close(got: &Image, want: &Image, max: u32, mean: f64, what: &str) {
    let (m, a) = difference(got, want);
    assert!(
        m <= max && a <= mean,
        "{what}: largest difference {m} (allowed {max}), mean {a:.3} (allowed {mean})"
    );
}

/// Decodes a complete file, failing the test on errors and partial results.
#[track_caller]
pub fn whole(data: &[u8], what: &str) -> Image {
    match decode(data, &Limits::default()) {
        Ok(d) => {
            assert!(!d.truncated, "{what}: reported as truncated");
            d.image
        }
        Err(e) => panic!("{what}: {e}"),
    }
}

pub fn tmp_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fe-image-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn have(tool: &str) -> bool {
    let found = Command::new(tool)
        .arg("-version")
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok();
    if !found {
        eprintln!("skipped: {tool} is not installed");
    }
    found
}

pub fn have_pil() -> bool {
    let found = Command::new("python3")
        .args(["-I", "-c", "import PIL"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !found {
        eprintln!("skipped: python3 with PIL is not installed");
    }
    found
}

#[track_caller]
pub fn run(dir: &Path, program: &str, args: &[&str]) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Runs a Python script inside `dir`, isolated from user settings.
#[track_caller]
pub fn python(dir: &Path, script: &str) {
    run(dir, "python3", &["-I", "-c", script]);
}

/// ImageMagick's own reading of a file (first frame only).
pub fn magick_rgba(dir: &Path, file: &str, width: u32, height: u32) -> Image {
    run(
        dir,
        "convert",
        &[&format!("{file}[0]"), "-depth", "8", "RGBA:reference.raw"],
    );
    let raw = std::fs::read(dir.join("reference.raw")).unwrap();
    Image::from_straight_rgba(width, height, &raw).unwrap()
}

/// Reads a reference written as width, height and straight RGBA bytes.
pub fn load_raw(path: &Path) -> Image {
    let data = std::fs::read(path).unwrap();
    let width = u32::from_le_bytes(data[..4].try_into().unwrap());
    let height = u32::from_le_bytes(data[4..8].try_into().unwrap());
    Image::from_straight_rgba(width, height, &data[8..]).unwrap()
}
