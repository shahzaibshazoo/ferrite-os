//! Awkward shapes of memory and numbers that once misbehaved.

mod common;

use fe_gfx::{Color, ImagePaint, Path, Rect, RectF, Shadow, ShadowCache, Stroke, Surface};

#[test]
fn a_borrowed_surface_without_width_is_harmless() {
    let mut memory: [u32; 0] = [];
    let mut s = Surface::borrowed(&mut memory, 0, 10, 100).unwrap();
    s.set(0, 5, 1);
    assert!(s.row_mut(5).is_empty());
    s.clear(Color::WHITE);
    let mut c = s.canvas();
    c.clear(Color::WHITE);
    c.fill_rect(Rect::new(0, 0, 5, 5), Color::BLACK);
}

#[test]
fn a_radius_that_is_not_a_number_draws_nothing() {
    let mut s = Surface::new(32, 32);
    let mut c = s.canvas();
    for (rx, ry) in [(f32::NAN, f32::NAN), (8.0, f32::NAN), (f32::NAN, 8.0)] {
        c.fill_ellipse(16.0, 16.0, rx, ry, Color::BLACK);
        c.stroke_ellipse(16.0, 16.0, rx, ry, 2.0, Color::BLACK);
    }
    c.fill_circle(16.0, 16.0, f32::NAN, Color::BLACK);
    c.stroke_circle(16.0, 16.0, f32::NAN, 2.0, Color::BLACK);
    assert!(s.pixels().iter().all(|&p| p == 0));
}

#[test]
fn a_shadow_radius_that_is_not_a_number_is_square() {
    let shadow = Shadow::new(Color::BLACK, 0.0, 0.0, 6.0, 0.0);
    let draw = |radius: f32| {
        let mut s = Surface::new(64, 64);
        s.canvas().shadow(
            Rect::new(16, 16, 32, 32),
            radius,
            &shadow,
            &mut ShadowCache::new(),
        );
        s.pixels().to_vec()
    };
    assert_eq!(draw(f32::NAN), draw(0.0));
}

/// A box with corners larger than the largest shadow corner must not leave
/// unpainted notches beside its own corners.
#[test]
fn shadows_of_very_round_boxes_reach_their_edge() {
    let mut s = Surface::new(700, 700);
    let shadow = Shadow::new(Color::BLACK, 0.0, 0.0, 16.0, 0.0);
    let mut cache = ShadowCache::new();
    s.canvas()
        .shadow(Rect::new(20, 20, 660, 660), 330.0, &shadow, &mut cache);
    // Just outside the circle of radius 330, so the box will not cover these,
    // and inside the shadow, whose corners are smaller.
    for (x, y) in [(22, 300), (280, 21), (677, 400)] {
        assert!(s.row(y)[x] >> 24 > 90, "{x},{y} is {}", s.row(y)[x] >> 24);
    }
}

#[test]
fn a_line_on_an_empty_path_only_moves() {
    let mut p = Path::new();
    p.line_to(5.0, 5.0);
    let mut s = Surface::new(10, 10);
    s.canvas()
        .stroke_path(&p, &Stroke::round(4.0), Color::BLACK);
    assert!(s.pixels().iter().all(|&v| v == 0));
    assert_eq!(p.current_point().map(|p| (p.x, p.y)), Some((5.0, 5.0)));
}

/// Stretching a large image into a sliver and filling a wide area with it used
/// to build a table of every source column for every column of the area.
#[test]
fn an_image_paint_far_outside_its_rectangle_stays_cheap() {
    let mut art = Surface::new(16384, 1);
    art.clear(Color::WHITE);
    let mut s = Surface::new(16384, 4);
    let start = std::time::Instant::now();
    s.canvas().fill_rect(
        RectF::new(0.0, 0.0, 16384.0, 4.0),
        ImagePaint::new(art.image(), Rect::new(0, 0, 1, 4)),
    );
    assert!(start.elapsed().as_secs() < 3, "{:?}", start.elapsed());
    assert!(s.pixels().iter().all(|&p| p == 0xFFFF_FFFF));
}
