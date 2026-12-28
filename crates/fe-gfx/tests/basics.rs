mod common;

use common::Rng;
use fe_gfx::{Color, Rect, RectF, Region, pixel};

#[test]
fn colours_from_text() {
    assert_eq!(Color::from_hex("#0B7358"), Some(Color::rgb(11, 115, 88)));
    assert_eq!(Color::from_hex("0b7358"), Some(Color::rgb(11, 115, 88)));
    assert_eq!(Color::from_hex("#fA0"), Some(Color::rgb(255, 170, 0)));
    assert_eq!(
        Color::from_hex("#fA08"),
        Some(Color::rgba(255, 170, 0, 136))
    );
    assert_eq!(
        Color::from_hex(" #11223344 "),
        Some(Color::rgba(17, 34, 51, 68))
    );
    for bad in [
        "",
        "#",
        "#12",
        "#12345",
        "#1234567",
        "#123456789",
        "#GG0000",
        "#+1+1+1",
        "ää#",
    ] {
        assert_eq!(Color::from_hex(bad), None, "{bad}");
    }
    assert_eq!(Color::hex(0x0B7358).to_string(), "#0B7358");
    assert_eq!(Color::rgba(1, 2, 3, 4).to_string(), "#01020304");
}

#[test]
fn colour_arithmetic() {
    let c = Color::rgb(100, 150, 200);
    assert_eq!(c.mix(Color::BLACK, 0.0), c);
    assert_eq!(c.mix(Color::BLACK, 1.0), Color::BLACK);
    assert_eq!(c.mix(Color::BLACK, f32::NAN), c);
    assert_eq!(c.lighten(1.0), Color::WHITE);
    assert_eq!(c.darken(0.5), Color::rgb(50, 75, 100));
    assert_eq!(c.with_alpha(7).darken(1.0), Color::rgba(0, 0, 0, 7));
    // Mixing towards transparent keeps the hue.
    let half = Color::rgb(200, 100, 0).mix(Color::TRANSPARENT, 0.5);
    assert!(half.a.abs_diff(128) <= 1 && half.r.abs_diff(200) <= 2 && half.g.abs_diff(100) <= 2);
    assert!((Color::BLACK.contrast(Color::WHITE) - 21.0).abs() < 0.01);
    assert!((c.contrast(c) - 1.0).abs() < 1.0e-6);
    // Body text of the light theme on its surface must pass.
    assert!(Color::hex(0x14181D).contrast(Color::hex(0xF7F9FB)) > 4.5);
    assert_eq!(
        Color::BLACK.with_alpha(128).over(Color::WHITE),
        Color::rgb(127, 127, 127)
    );
    assert_eq!(Color::WHITE.fade(0.5).a, 128);
}

#[test]
fn multiplication_is_exact() {
    for a in 0..=255u32 {
        for b in 0..=255u32 {
            let exact = (a * b * 2 + 255) / 510;
            assert_eq!(pixel::mul_div_255(a, b), exact, "{a} * {b}");
            let p = a << 24 | a << 16 | a << 8 | a;
            assert_eq!(pixel::scale(p, b), exact * 0x0101_0101);
        }
    }
    for a in 0..=255u8 {
        let p = pixel::premultiply(255, 128, 0, a);
        assert!((p >> 16) & 255 <= p >> 24);
        let (r, _, _, back) = pixel::unpremultiply(p);
        assert_eq!(back, a);
        assert!(a == 0 || r == 255);
    }
}

#[test]
fn row_loops_match_single_pixels() {
    let mut rng = Rng(7);
    for round in 0..400 {
        let len = rng.below(70) as usize;
        // Long runs of opaque and empty pixels take the shortcuts.
        let mut src = vec![0u32; len];
        let mut kind = 0;
        for p in &mut src {
            if rng.below(12) == 0 {
                kind = rng.below(3);
            }
            *p = match kind {
                0 => 0,
                1 => rng.color().with_alpha(255).premultiplied(),
                _ => rng.color().premultiplied(),
            };
        }
        let dst: Vec<u32> = (0..len).map(|_| rng.color().premultiplied()).collect();
        let mut got = dst.clone();
        pixel::blend_row(&mut got, &src);
        let expected: Vec<u32> = src
            .iter()
            .zip(&dst)
            .map(|(&s, &d)| pixel::over(s, d))
            .collect();
        assert_eq!(got, expected, "round {round}");
    }
}

#[test]
fn rectangles() {
    let a = Rect::new(0, 0, 10, 10);
    let b = Rect::new(5, -5, 10, 10);
    assert_eq!(a.intersect(b), Rect::new(5, 0, 5, 5));
    assert_eq!(a.union(b), Rect::new(0, -5, 15, 15));
    assert_eq!(a.intersect(Rect::new(10, 0, 5, 5)), Rect::EMPTY);
    assert_eq!(a.union(Rect::EMPTY), a);
    assert!(a.contains(9, 9) && !a.contains(10, 9) && !a.contains(-1, 0));
    assert!(a.contains_rect(Rect::new(2, 2, 8, 8)) && !a.contains_rect(Rect::new(2, 2, 9, 1)));
    assert_eq!(a.inset(3), Rect::new(3, 3, 4, 4));
    assert!(a.inset(6).is_empty());
    assert_eq!(
        a.split_top(3),
        (Rect::new(0, 0, 10, 3), Rect::new(0, 3, 10, 7))
    );
    assert_eq!(
        a.split_right(3),
        (Rect::new(7, 0, 3, 10), Rect::new(0, 0, 7, 10))
    );
    assert_eq!(a.split_bottom(30), (a, Rect::new(0, 0, 10, 0)));
    assert_eq!(a.centered(4, 2), Rect::new(3, 4, 4, 2));

    // Extreme values saturate.
    let huge = Rect::new(i32::MAX - 1, i32::MIN, i32::MAX, i32::MAX);
    assert_eq!(huge.right(), i32::MAX);
    assert!(!huge.union(Rect::new(i32::MIN, 0, 5, 5)).is_empty());
    let _ = (
        huge.inset(i32::MIN),
        huge.offset(i32::MAX, i32::MIN),
        huge.centered(i32::MIN, 0),
    );

    let f = RectF::new(0.4, 0.6, 2.0, 2.0);
    assert_eq!(f.round(), Rect::new(0, 1, 2, 2));
    assert_eq!(f.round_out(), Rect::new(0, 0, 3, 3));
    assert!(RectF::new(0.0, 0.0, f32::NAN, 1.0).is_empty());
}

#[test]
fn damage_covers_everything_without_overlap() {
    let mut rng = Rng(99);
    for round in 0..300 {
        let mut region = Region::new();
        let mut added = Vec::new();
        let size = if round % 2 == 0 { 120 } else { 4000 };
        for _ in 0..rng.below(60) {
            let r = Rect::new(
                rng.int(0, size),
                rng.int(0, size),
                rng.int(-2, 30),
                rng.int(-2, 30),
            );
            added.push(r);
            region.add(r);
            assert!(region.rects().len() <= Region::MAX_RECTS);
        }
        let rects = region.rects();
        for (i, a) in rects.iter().enumerate() {
            assert!(!a.is_empty());
            for b in &rects[i + 1..] {
                assert!(!a.intersects(*b), "{a:?} overlaps {b:?}");
            }
        }
        for r in added.iter().filter(|r| !r.is_empty()) {
            let held: i64 = rects.iter().map(|q| q.intersect(*r).area()).sum();
            assert_eq!(held, r.area(), "{r:?} is not covered in round {round}");
        }
    }
}

#[test]
fn damage_far_apart_stays_apart() {
    let mut region = Region::new();
    region.add(Rect::new(0, 0, 20, 20));
    region.add(Rect::new(1000, 700, 20, 20));
    assert_eq!(region.rects().len(), 2);
    region.add(Rect::new(20, 0, 20, 20));
    assert_eq!(region.rects().len(), 2);
    assert_eq!(region.bounds(), Rect::new(0, 0, 1020, 720));
    region.clip(Rect::new(0, 0, 30, 30));
    assert_eq!(region.rects(), [Rect::new(0, 0, 30, 20)]);
    assert_eq!(region.take().len(), 1);
    assert!(region.is_empty());
}
