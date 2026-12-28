//! Shared helpers for the tests.
#![allow(dead_code)]

use fe_font::{Family, Font, FontSet, MaskTarget};

macro_rules! plex {
    ($name:literal) => {
        include_bytes!(concat!("../../../../third_party/fonts/plex/", $name))
    };
}

pub const SANS: &[u8] = plex!("IBMPlexSans-Regular.ttf");
pub const SANS_MEDIUM: &[u8] = plex!("IBMPlexSans-Medium.ttf");
pub const SANS_SEMIBOLD: &[u8] = plex!("IBMPlexSans-SemiBold.ttf");
pub const MONO: &[u8] = plex!("IBMPlexMono-Regular.ttf");
pub const MONO_SEMIBOLD: &[u8] = plex!("IBMPlexMono-SemiBold.ttf");

pub fn font(data: &'static [u8]) -> Font {
    Font::parse(data).expect("Plex parses")
}

pub fn fonts() -> FontSet {
    let mut set = FontSet::new();
    set.add(Family::Sans, SANS).unwrap();
    set.add(Family::Sans, SANS_MEDIUM).unwrap();
    set.add(Family::Sans, SANS_SEMIBOLD).unwrap();
    set.add(Family::Mono, MONO).unwrap();
    set.add(Family::Mono, MONO_SEMIBOLD).unwrap();
    set
}

/// A coverage buffer that records what was drawn, ignoring colour.
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
    pub calls: usize,
}

impl Canvas {
    pub fn new(width: usize, height: usize) -> Canvas {
        Canvas {
            width,
            height,
            data: vec![0; width * height],
            calls: 0,
        }
    }

    pub fn get(&self, x: usize, y: usize) -> u8 {
        self.data[y * self.width + x]
    }
}

impl MaskTarget for Canvas {
    fn mask(&mut self, x: i32, y: i32, w: u32, h: u32, stride: usize, coverage: &[u8], _: u32) {
        self.calls += 1;
        // The promise made by the trait.
        assert!(w > 0 && h > 0 && stride >= w as usize);
        assert!(coverage.len() >= stride * (h as usize - 1) + w as usize);
        for row in 0..h as i64 {
            for col in 0..w as i64 {
                let (px, py) = (i64::from(x) + col, i64::from(y) + row);
                if px >= 0 && py >= 0 && px < self.width as i64 && py < self.height as i64 {
                    let at = py as usize * self.width + px as usize;
                    self.data[at] =
                        self.data[at].max(coverage[row as usize * stride + col as usize]);
                }
            }
        }
    }
}

/// A small deterministic random number generator.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
}
