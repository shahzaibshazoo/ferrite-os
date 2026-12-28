//! Icons as they are used: every one at every size, scales and clips.

use fe_gfx::{Color, Rect, Surface};
use fe_theme::{app_icon_names, draw_app_icon, draw_icon, has_icon, icon_names};

fn ink(surface: &Surface<'_>) -> usize {
    surface.pixels().iter().filter(|&&p| p >> 24 > 100).count()
}

#[test]
fn every_icon_draws_inside_its_square_at_every_size() {
    for name in icon_names() {
        for size in [16, 20, 24, 48] {
            let mut s = Surface::new(size + 8, size + 8);
            let mut c = s.canvas();
            assert!(draw_icon(
                &mut c,
                name,
                Rect::new(4, 4, size, size),
                Color::BLACK
            ));
            assert!(ink(&s) as i32 >= size / 2, "{name} at {size} is faint");
            // Snapping never pushes anything out of the square.
            for y in 0..size + 8 {
                for x in 0..size + 8 {
                    if !Rect::new(4, 4, size, size).contains(x, y) {
                        assert_eq!(s.get(x, y), Some(0), "{name} at {size} leaks to {x} {y}");
                    }
                }
            }
        }
    }
}

#[test]
fn icons_carry_about_the_same_weight() {
    // Ink coverage of the line icons at 48 pixels. A far lighter or heavier
    // one would stand out in a tool bar.
    let small = [
        "remove",
        "minimise",
        "chevron-left",
        "chevron-right",
        "chevron-up",
        "chevron-down",
        "check",
        "more",
        "more-vertical",
    ];
    let solid = ["apps", "ferrite"];
    for name in icon_names() {
        let mut s = Surface::new(48, 48);
        draw_icon(&mut s.canvas(), name, Rect::new(0, 0, 48, 48), Color::BLACK);
        let cover: u32 = s.pixels().iter().map(|p| p >> 24).sum();
        let share = cover as f32 / (255.0 * 48.0 * 48.0);
        if small.contains(&name) {
            assert!(share > 0.02, "{name}: {share}");
        } else if !solid.contains(&name) {
            assert!((0.05..0.34).contains(&share), "{name}: {share}");
        }
    }
}

#[test]
fn icons_follow_the_canvas_scale_and_translation() {
    let mut plain = Surface::new(64, 64);
    draw_icon(
        &mut plain.canvas(),
        "save",
        Rect::new(8, 8, 32, 32),
        Color::BLACK,
    );
    let mut scaled = Surface::new(64, 64);
    let mut c = scaled.canvas();
    c.translate(8.0, 8.0);
    c.scale(2.0);
    draw_icon(&mut c, "save", Rect::new(0, 0, 16, 16), Color::BLACK);
    assert_eq!(plain.pixels(), scaled.pixels());
}

#[test]
fn an_unknown_icon_is_reported_and_visible() {
    let mut s = Surface::new(32, 32);
    assert!(!has_icon("no-such-icon"));
    assert!(!draw_icon(
        &mut s.canvas(),
        "no-such-icon",
        Rect::new(4, 4, 24, 24),
        Color::BLACK
    ));
    assert!(ink(&s) > 20);
}

#[test]
fn absurd_rectangles_draw_nothing() {
    let nan = f32::NAN;
    let mut s = Surface::new(16, 16);
    let mut c = s.canvas();
    for (x, w, h) in [
        (0.0, 0.0, 0.0),
        (0.0, -4.0, 9.0),
        (0.0, nan, 5.0),
        (0.0, 5.0, nan),
        (nan, 8.0, 8.0),
        (f32::INFINITY, 8.0, 8.0),
    ] {
        let rect = fe_gfx::RectF::new(x, 0.0, w, h);
        draw_icon(&mut c, "home", rect, Color::BLACK);
        draw_app_icon(&mut c, "files", rect);
    }
    assert!(s.pixels().iter().all(|&p| p == 0));
    // Far larger than the surface is allowed and only clipped.
    let huge = fe_gfx::RectF::new(0.0, 0.0, 1.0e9, 1.0e9);
    draw_icon(&mut s.canvas(), "home", huge, Color::BLACK);
    draw_app_icon(&mut s.canvas(), "files", huge);
}

#[test]
fn application_icons_fill_their_square() {
    for name in app_icon_names() {
        for size in [20, 32, 48, 96] {
            let mut s = Surface::new(size, size);
            assert!(draw_app_icon(
                &mut s.canvas(),
                name,
                Rect::new(0, 0, size, size)
            ));
            let middle = s.get(size / 2, size / 2).unwrap_or(0);
            assert_eq!(middle >> 24, 255, "{name}");
            // Rounded corners.
            assert!(s.get(0, 0).unwrap_or(0) >> 24 < 40, "{name}");
        }
    }
    let mut s = Surface::new(32, 32);
    assert!(!draw_app_icon(
        &mut s.canvas(),
        "unknown",
        Rect::new(0, 0, 32, 32)
    ));
    assert!(ink(&s) > 500);
}
