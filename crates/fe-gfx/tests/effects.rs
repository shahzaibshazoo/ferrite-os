mod common;

use common::{alpha, covered};
use fe_gfx::{Color, Rect, RectF, Shadow, ShadowCache, Surface};

#[test]
fn shadows_fade_evenly_and_end() {
    let mut s = Surface::new(200, 160);
    let mut cache = ShadowCache::new();
    let shadow = Shadow::new(Color::BLACK, 0.0, 0.0, 16.0, 0.0);
    s.canvas()
        .shadow(Rect::new(50, 40, 100, 80), 10.0, &shadow, &mut cache);
    // Outwards from the middle of the left edge.
    let mut last = 0;
    for x in 34..50 {
        let a = alpha(&s, x, 80);
        assert!(a >= last, "{x}");
        last = a;
    }
    assert!(
        (100..160).contains(&last),
        "half way at the edge, got {last}"
    );
    assert_eq!(alpha(&s, 33, 80), 0);
    assert_eq!(alpha(&s, 166, 80), 0);
    // The same on all four sides.
    for d in 1..16 {
        let left = alpha(&s, 50 - d, 80);
        assert!(left.abs_diff(alpha(&s, 149 + d, 80)) <= 1);
        assert!(left.abs_diff(alpha(&s, 100, 40 - d)) <= 1);
        assert!(left.abs_diff(alpha(&s, 100, 119 + d)) <= 1);
    }
    // The covered part of the box is not painted.
    assert_eq!(alpha(&s, 100, 80), 0);
    assert_eq!(alpha(&s, 100, 40), 0);
    assert_eq!(cache.len(), 1);
}

#[test]
fn offset_spread_and_colour() {
    let mut s = Surface::new(100, 100);
    let mut cache = ShadowCache::new();
    let shadow = Shadow::new(Color::rgba(255, 0, 0, 128), 10.0, 20.0, 0.0, 2.0);
    s.canvas()
        .shadow(Rect::new(20, 20, 30, 30), 0.0, &shadow, &mut cache);
    // Shape is (28, 38, 34, 34) without the box (20, 20, 30, 30).
    assert_eq!(s.get(61, 71), Some(0x8080_0000));
    assert_eq!(s.get(28, 50), Some(0x8080_0000));
    assert_eq!(s.get(62, 50), Some(0));
    assert_eq!(s.get(40, 40), Some(0));
    assert_eq!(covered(&s), f64::from(34 * 34 - 22 * 12) * 128.0 / 255.0);
}

#[test]
fn small_boxes_and_scales_work() {
    let mut cache = ShadowCache::new();
    let shadow = Shadow::new(Color::BLACK, 0.0, 4.0, 24.0, -2.0);
    for scale in [1.0, 1.25, 2.0] {
        for (w, h) in [(1, 1), (8, 40), (40, 8), (60, 30), (500, 300)] {
            let mut s = Surface::new(200, 200);
            let mut c = s.canvas();
            c.scale(scale);
            c.shadow(Rect::new(30, 30, w, h), 6.0, &shadow, &mut cache);
        }
    }
    // A shape shrunk away draws nothing.
    let mut s = Surface::new(50, 50);
    let gone = Shadow::new(Color::BLACK, 0.0, 0.0, 4.0, -20.0);
    s.canvas()
        .shadow(Rect::new(10, 10, 30, 30), 4.0, &gone, &mut cache);
    assert_eq!(covered(&s), 0.0);
    assert!(cache.bytes() <= 4 << 20);
    cache.clear();
    assert!(cache.is_empty());
}

#[test]
fn blur_is_opaque_and_keeps_flat_areas() {
    let mut s = Surface::new(40, 30);
    s.clear(Color::rgb(30, 90, 200));
    for radius in [0, 1, 5, 127, 100_000] {
        s.blur(s.bounds(), radius, 3);
        assert!(s.pixels().iter().all(|&p| p == 0xFF1E_5AC8), "{radius}");
    }
    let mut s = Surface::new(41, 41);
    s.clear(Color::BLACK);
    s.fill_rect(Rect::new(20, 20, 1, 1), Color::WHITE);
    s.blur(Rect::new(0, 0, 41, 41), 3, 1);
    // One pass spreads a dot evenly over 7 x 7.
    assert_eq!(s.get(17, 17), Some(0xFF05_0505));
    assert_eq!(s.get(23, 23), Some(0xFF05_0505));
    assert_eq!(s.get(24, 20), Some(0xFF00_0000));
    // Only the given area changes.
    let mut s = Surface::new(10, 10);
    s.fill_rect(Rect::new(0, 0, 5, 10), Color::WHITE);
    s.blur(Rect::new(2, 2, 6, 6), 2, 3);
    assert_eq!(s.get(1, 5), Some(0xFFFF_FFFF));
    assert_eq!(s.get(8, 5), Some(0));
    assert_eq!(s.get(7, 5).unwrap() >> 24, 255);
    let mid = s.get(5, 5).unwrap() & 255;
    assert!((40..215).contains(&mid), "{mid}");
    s.blur(
        Rect::new(-100, -100, i32::MAX, i32::MAX),
        u32::MAX,
        u32::MAX,
    );
}

#[test]
fn no_gap_under_a_box_between_two_pixels() {
    let mut s = Surface::new(60, 40);
    let mut cache = ShadowCache::new();
    let shadow = Shadow::new(Color::BLACK, 0.0, 0.0, 8.0, 0.0);
    let mut c = s.canvas();
    c.set_snap(false);
    c.shadow(RectF::new(10.4, 10.0, 30.0, 20.0), 0.0, &shadow, &mut cache);
    // Columns 10 and 40 are only partly under the box and need their shadow.
    assert!(alpha(&s, 10, 20) > 0);
    assert!(alpha(&s, 40, 20) > 0);
    assert_eq!(alpha(&s, 11, 20), 0);
    assert_eq!(alpha(&s, 39, 20), 0);
}
