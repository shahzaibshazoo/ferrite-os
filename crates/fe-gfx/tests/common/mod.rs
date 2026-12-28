#![allow(dead_code)]

use fe_gfx::{Color, Surface};

/// A small deterministic random number generator.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn int(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo + 1) as u64) as i32
    }

    pub fn float(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.below(1 << 24) as f32 / (1 << 24) as f32) * (hi - lo)
    }

    pub fn color(&mut self) -> Color {
        let v = self.next().to_le_bytes();
        let alpha = match v[4] % 3 {
            0 => 255,
            _ => v[3],
        };
        Color::rgba(v[0], v[1], v[2], alpha)
    }

    /// A number that is often awkward.
    pub fn wild(&mut self) -> f32 {
        match self.below(40) {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            3 => f32::MAX,
            4 => -f32::MAX,
            5 => 1.0e30,
            6 => -1.0e9,
            7 => 0.0,
            8 => -0.0,
            9 => 1.0e-30,
            10 => self.float(-1.0e7, 1.0e7),
            11 => self.int(-50, 100) as f32,
            _ => self.float(-60.0, 120.0),
        }
    }
}

/// The alpha of one pixel.
pub fn alpha(s: &Surface<'_>, x: i32, y: i32) -> u32 {
    s.get(x, y).expect("inside the surface") >> 24
}

/// Sum of all coverage, in pixels.
pub fn covered(s: &Surface<'_>) -> f64 {
    let mut sum = 0u64;
    for y in 0..s.height() {
        sum += s.row(y).iter().map(|&p| u64::from(p >> 24)).sum::<u64>();
    }
    sum as f64 / 255.0
}

/// The alpha values as text, for comparing small pictures.
pub fn alphas(s: &Surface<'_>) -> Vec<Vec<u32>> {
    (0..s.height())
        .map(|y| s.row(y).iter().map(|p| p >> 24).collect())
        .collect()
}

pub fn assert_same(a: &Surface<'_>, b: &Surface<'_>, what: &str) {
    assert_eq!((a.width(), a.height()), (b.width(), b.height()), "{what}");
    for y in 0..a.height() {
        for x in 0..a.width() {
            assert_eq!(
                a.get(x, y),
                b.get(x, y),
                "{what}: pixel {x},{y} differs: {:08X?} {:08X?}",
                a.get(x, y),
                b.get(x, y)
            );
        }
    }
}
