mod common;

use common::{Rng, alpha, alphas, assert_same, covered};
use fe_gfx::{
    BlendMode, Cap, Color, FillRule, Join, LinearGradient, Path, RadialGradient, Rect, RectF, Side,
    Stroke, Surface,
};
use std::f32::consts::PI;

const INK: Color = Color::BLACK;

#[test]
fn whole_pixel_rectangles_are_exact() {
    let mut s = Surface::new(6, 5);
    s.canvas()
        .fill_rect(Rect::new(1, 1, 3, 2), Color::rgb(10, 20, 30));
    for y in 0..5 {
        for x in 0..6 {
            let inside = (1..4).contains(&x) && (1..3).contains(&y);
            assert_eq!(
                s.get(x, y),
                Some(if inside { 0xFF0A_141E } else { 0 }),
                "{x},{y}"
            );
        }
    }
}

#[test]
fn unsnapped_edges_have_area_coverage() {
    let mut s = Surface::new(4, 3);
    let mut c = s.canvas();
    c.set_snap(false);
    c.fill_rect(RectF::new(0.5, 0.0, 2.0, 1.5), INK);
    assert_eq!(
        alphas(&s),
        vec![vec![128, 255, 128, 0], vec![64, 128, 64, 0], vec![0; 4]]
    );
}

#[test]
fn snapping_keeps_neighbours_apart_at_fractional_scale() {
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
        let mut s = Surface::new(200, 8);
        let mut c = s.canvas();
        c.scale(scale);
        // Half transparent neighbours would show a seam or a double edge.
        for i in 0..30 {
            c.fill_rect(Rect::new(i * 3, 0, 3, 2), INK.with_alpha(128));
        }
        let end = (90.0 * scale + 0.5) as i32;
        for x in 0..200 {
            assert_eq!(
                alpha(&s, x, 0),
                if x < end.min(200) { 128 } else { 0 },
                "{scale} {x}"
            );
        }
    }
}

#[test]
fn hairlines_stay_one_crisp_pixel() {
    for (scale, thickness) in [(1.0, 1), (1.25, 1), (1.5, 1), (1.75, 2), (2.0, 2)] {
        let mut s = Surface::new(40, 40);
        let mut c = s.canvas();
        c.scale(scale);
        c.hline(1.0, 3.0, 10.0, INK);
        c.vline(3.0, 8.0, 10.0, INK);
        c.stroke_rect(Rect::new(14, 14, 6, 6), 1.0, INK);
        assert!(
            alphas(&s).iter().flatten().all(|&a| a == 0 || a == 255),
            "{scale}"
        );
        let column =
            (0..(8.0 * scale) as i32).filter(|&y| alpha(&s, (5.0 * scale) as i32, y) == 255);
        assert_eq!(column.count(), thickness, "scale {scale}");
    }
}

#[test]
fn borders_lie_inside_and_do_not_overlap() {
    let mut s = Surface::new(8, 8);
    s.canvas()
        .stroke_rect(Rect::new(1, 1, 6, 6), 2.0, INK.with_alpha(100));
    for y in 0..8 {
        for x in 0..8 {
            let outer = (1..7).contains(&x) && (1..7).contains(&y);
            let inner = (3..5).contains(&x) && (3..5).contains(&y);
            assert_eq!(
                alpha(&s, x, y),
                if outer && !inner { 100 } else { 0 },
                "{x},{y}"
            );
        }
    }
    // A border wider than the box fills it.
    let mut t = Surface::new(8, 8);
    t.canvas().stroke_rect(Rect::new(1, 1, 3, 3), 50.0, INK);
    assert_eq!(covered(&t), 9.0);
}

#[test]
fn areas_of_shapes() {
    let close = |got: f64, want: f64, slack: f64, what: &str| {
        assert!(
            (got - want).abs() <= slack,
            "{what}: {got} instead of {want}"
        );
    };

    let mut triangle = Path::new();
    triangle.move_to(2.3, 3.1);
    triangle.line_to(57.9, 9.4);
    triangle.line_to(11.2, 48.8);
    let area = ((57.9 - 2.3) * (48.8 - 3.1) - (11.2 - 2.3) * (9.4 - 3.1)) / 2.0;
    let mut s = Surface::new(64, 64);
    s.canvas().fill_path(&triangle, FillRule::NonZero, INK);
    close(covered(&s), area, 0.3, "triangle");

    let mut s = Surface::new(100, 100);
    s.canvas().fill_circle(50.0, 50.0, 40.0, INK);
    close(covered(&s), f64::from(PI) * 1600.0, 10.0, "circle");

    let mut s = Surface::new(100, 100);
    s.canvas().fill_ellipse(50.0, 50.0, 45.0, 12.5, INK);
    close(covered(&s), f64::from(PI) * 45.0 * 12.5, 6.0, "ellipse");

    let mut s = Surface::new(100, 100);
    s.canvas().stroke_circle(50.0, 50.0, 40.0, 5.0, INK);
    close(covered(&s), f64::from(PI) * (1600.0 - 1225.0), 12.0, "ring");

    let mut s = Surface::new(100, 60);
    s.canvas()
        .fill_round_rect(Rect::new(10, 10, 80, 40), 12.0, INK);
    let corners = (4.0 - f64::from(PI)) * 144.0;
    close(covered(&s), 3200.0 - corners, 2.0, "rounded rectangle");
    assert_eq!(alpha(&s, 10, 10), 0);
    assert_eq!(alpha(&s, 22, 10), 255);
    assert_eq!(alpha(&s, 10, 22), 255);

    // Radii that do not fit are reduced, not crossed over.
    let mut s = Surface::new(60, 60);
    s.canvas()
        .fill_round_rect(Rect::new(10, 10, 40, 40), 1000.0, INK);
    close(covered(&s), f64::from(PI) * 400.0, 4.0, "pill");
}

#[test]
fn shallow_edges_change_in_small_steps() {
    // An edge that rises one pixel over 200 columns: coverage must grow by
    // about one part in 200 per column, with no jumps.
    let mut p = Path::new();
    p.move_to(0.0, 2.0);
    p.line_to(200.0, 1.0);
    p.line_to(200.0, 4.0);
    p.line_to(0.0, 4.0);
    let mut s = Surface::new(200, 5);
    s.canvas().fill_path(&p, FillRule::NonZero, INK);
    let row: Vec<i64> = s.row(1).iter().map(|p| i64::from(p >> 24)).collect();
    assert!(row[0] <= 2 && row[199] >= 253);
    for (x, w) in row.windows(2).enumerate() {
        assert!(
            (0..=3).contains(&(w[1] - w[0])),
            "step of {} at {x}",
            w[1] - w[0]
        );
    }
    assert!(s.row(2).iter().all(|&p| p >> 24 == 255));
    assert!(s.row(0).iter().all(|&p| p == 0));
}

#[test]
fn fill_rules() {
    let mut p = Path::new();
    p.rect(Rect::new(0, 0, 10, 10));
    p.rect(Rect::new(3, 3, 4, 4));
    let mut a = Surface::new(10, 10);
    a.canvas().fill_path(&p, FillRule::NonZero, INK);
    assert_eq!(covered(&a), 100.0);
    let mut b = Surface::new(10, 10);
    b.canvas().fill_path(&p, FillRule::EvenOdd, INK);
    assert_eq!(covered(&b), 84.0);
    assert_eq!(alpha(&b, 5, 5), 0);
}

#[test]
fn line_ends() {
    let mut line = Path::new();
    line.move_to(10.0, 10.0);
    line.line_to(20.0, 10.0);
    let draw = |cap| {
        let mut s = Surface::new(30, 20);
        s.canvas()
            .stroke_path(&line, &Stroke::new(4.0).cap(cap), INK);
        s
    };
    let butt = draw(Cap::Butt);
    assert_eq!(covered(&butt), 40.0);
    assert_eq!(alpha(&butt, 10, 8), 255);
    assert_eq!(alpha(&butt, 19, 11), 255);
    assert_eq!(alpha(&butt, 9, 10), 0);
    assert_eq!(covered(&draw(Cap::Square)), 56.0);
    let round = covered(&draw(Cap::Round));
    assert!(
        (round - (40.0 + 4.0 * f64::from(PI))).abs() < 0.7,
        "{round}"
    );
}

#[test]
fn line_corners() {
    let mut corner = Path::new();
    corner.move_to(5.0, 25.0);
    corner.line_to(25.0, 25.0);
    corner.line_to(25.0, 5.0);
    let draw = |join| {
        let mut s = Surface::new(40, 40);
        s.canvas()
            .stroke_path(&corner, &Stroke::new(8.0).join(join), INK);
        s
    };
    // Two 20 x 8 bars share a 4 x 4 square, the corner adds another 4 x 4.
    assert_eq!(covered(&draw(Join::Miter)), 320.0);
    assert!((covered(&draw(Join::Bevel)) - 312.0).abs() < 0.05);
    let round = covered(&draw(Join::Round));
    assert!(
        (round - (304.0 + 4.0 * f64::from(PI))).abs() < 0.7,
        "{round}"
    );
}

#[test]
fn strokes_of_closed_paths_are_rings() {
    for reversed in [false, true] {
        let mut p = Path::new();
        p.move_to(10.0, 10.0);
        let mut corners = [(30.0, 10.0), (30.0, 30.0), (10.0, 30.0)];
        if reversed {
            corners.reverse();
        }
        for (x, y) in corners {
            p.line_to(x, y);
        }
        p.close();
        // A line across the ring must add to it, whichever way it was drawn.
        p.move_to(20.0, 2.0);
        p.line_to(20.0, 38.0);
        let mut s = Surface::new(40, 40);
        s.canvas().stroke_path(&p, &Stroke::new(4.0), INK);
        assert_eq!(alpha(&s, 20, 9), 255, "crossing, reversed {reversed}");
        assert_eq!(alpha(&s, 20, 30), 255);
        assert_eq!(alpha(&s, 8, 8), 255);
        assert_eq!(alpha(&s, 15, 15), 0);
        assert_eq!(alpha(&s, 20, 20), 255);
    }
}

#[test]
fn strokes_wider_than_their_curves_have_no_holes() {
    let mut s = Surface::new(80, 80);
    let mut p = Path::new();
    p.circle(40.0, 40.0, 6.0);
    s.canvas().stroke_path(&p, &Stroke::round(30.0), INK);
    for y in 0..80 {
        for x in 0..80 {
            let d = ((x as f32 + 0.5 - 40.0).powi(2) + (y as f32 + 0.5 - 40.0).powi(2)).sqrt();
            if d < 20.0 {
                assert_eq!(alpha(&s, x, y), 255, "hole at {x},{y}");
            } else if d > 22.0 {
                assert_eq!(alpha(&s, x, y), 0, "spill at {x},{y}");
            }
        }
    }
    // A zigzag with short legs and a thick pen.
    let mut zigzag = Path::new();
    zigzag.move_to(20.0, 40.0);
    for i in 1..20 {
        zigzag.line_to(20.0 + i as f32 * 2.0, if i % 2 == 0 { 40.0 } else { 43.0 });
    }
    let mut s = Surface::new(80, 80);
    s.canvas().stroke_path(&zigzag, &Stroke::round(16.0), INK);
    for x in 20..58 {
        for y in 36..47 {
            assert_eq!(alpha(&s, x, y), 255, "hole at {x},{y}");
        }
    }
}

#[test]
fn smooth_ring_from_a_flattened_curve() {
    // A stroked circle must look like a filled ring of the same size.
    let mut stroked = Surface::new(120, 120);
    let mut p = Path::new();
    p.circle(60.0, 60.0, 50.0);
    stroked.canvas().stroke_path(&p, &Stroke::new(3.0), INK);
    let mut ring = Surface::new(120, 120);
    ring.canvas().stroke_circle(60.0, 60.0, 51.5, 3.0, INK);
    let mut worst = 0;
    for y in 0..120 {
        for x in 0..120 {
            worst = worst.max(alpha(&stroked, x, y).abs_diff(alpha(&ring, x, y)));
        }
    }
    assert!(worst <= 45, "worst difference {worst}");
    assert!((covered(&stroked) - covered(&ring)).abs() < 25.0);
}

#[test]
fn dashes_and_dots() {
    let mut line = Path::new();
    line.move_to(0.0, 1.0);
    line.line_to(20.0, 1.0);
    let draw = |pattern: &[f32], offset: f32| {
        let mut s = Surface::new(20, 2);
        s.canvas()
            .stroke_path(&line, &Stroke::new(2.0).dashed(pattern, offset), INK);
        s.row(0)
            .iter()
            .map(|&p| if p >> 24 == 255 { '#' } else { '.' })
            .collect::<String>()
    };
    assert_eq!(draw(&[4.0, 2.0], 0.0), "####..####..####..##");
    assert_eq!(draw(&[4.0, 2.0], 3.0), "#..####..####..####.");
    assert_eq!(draw(&[4.0, 2.0], -2.0), "..####..####..####..");
    // An odd list is repeated.
    assert_eq!(draw(&[3.0], 0.0), "###...###...###...##");
    // Useless patterns draw a solid line.
    for bad in [
        &[][..],
        &[0.0, 0.0],
        &[-1.0, 2.0],
        &[f32::NAN],
        &[1.0e-9, 1.0e-9],
    ] {
        assert_eq!(draw(bad, 0.0), "#".repeat(20), "{bad:?}");
    }
    let mut s = Surface::new(20, 10);
    let mut p = Path::new();
    p.move_to(5.0, 5.0);
    p.line_to(5.0, 5.0);
    p.move_to(15.0, 5.0);
    p.close();
    s.canvas().stroke_path(&p, &Stroke::round(6.0), INK);
    assert_eq!(alpha(&s, 5, 5), 255);
    assert_eq!(alpha(&s, 15, 5), 255);
    assert!(
        (covered(&s) - 18.0 * f64::from(PI)).abs() < 1.5,
        "{}",
        covered(&s)
    );
    // Dots from a dash of length zero.
    let mut long = Path::new();
    long.move_to(5.0, 5.0);
    long.line_to(65.0, 5.0);
    let mut s = Surface::new(70, 10);
    s.canvas()
        .stroke_path(&long, &Stroke::round(4.0).dashed(&[0.0, 10.0], 0.0), INK);
    assert_eq!(alpha(&s, 25, 5), 255);
    assert_eq!(alpha(&s, 20, 5), 0);
}

#[test]
fn transforms() {
    let mut a = Surface::new(40, 40);
    let mut c = a.canvas();
    c.save();
    c.translate(5.0, 7.0);
    c.scale(2.0);
    c.translate(1.0, 1.0);
    c.fill_rect(Rect::new(0, 0, 4, 3), INK);
    c.restore();
    c.fill_rect(Rect::new(0, 0, 1, 1), INK);
    c.restore();
    c.restore();
    assert_eq!(covered(&a), 48.0 + 1.0);
    assert_eq!(alpha(&a, 7, 9), 255);
    assert_eq!(alpha(&a, 14, 14), 255);
    assert_eq!(alpha(&a, 15, 14), 0);
    assert_eq!(alpha(&a, 0, 0), 255);

    // Scaling by nonsense is ignored.
    let mut s = Surface::new(4, 4);
    let mut c = s.canvas();
    c.scale(0.0);
    c.scale(-1.0);
    c.scale(f32::NAN);
    c.translate(f32::INFINITY, 0.0);
    assert_eq!(c.scale_factor(), 1.0);
    c.fill_rect(Rect::new(0, 0, 1, 1), INK);
    assert_eq!(covered(&s), 1.0);
}

#[test]
fn clips_nest_and_restore() {
    let mut s = Surface::new(10, 10);
    let mut c = s.canvas();
    c.save();
    c.clip_rect(Rect::new(2, 2, 6, 6));
    c.save();
    c.clip_rect(Rect::new(0, 0, 4, 100));
    assert_eq!(c.clip_bounds(), Rect::new(2, 2, 2, 6));
    assert!(c.is_visible(Rect::new(3, 3, 1, 1)) && !c.is_visible(Rect::new(4, 3, 1, 1)));
    c.fill_rect(Rect::new(-5, -5, 100, 100), INK);
    c.restore();
    assert_eq!(c.clip_bounds(), Rect::new(2, 2, 6, 6));
    c.restore();
    assert_eq!(c.clip_bounds(), Rect::new(0, 0, 10, 10));
    assert_eq!(covered(&s), 12.0);
}

#[test]
fn copy_replaces_and_source_over_blends() {
    let mut s = Surface::new(4, 1);
    let mut c = s.canvas();
    c.clear(Color::WHITE);
    c.fill_rect(Rect::new(0, 0, 1, 1), INK.with_alpha(128));
    c.set_blend(BlendMode::Copy);
    c.fill_rect(Rect::new(1, 0, 1, 1), INK.with_alpha(128));
    c.set_snap(false);
    c.fill_rect(RectF::new(2.0, 0.0, 0.5, 1.0), Color::TRANSPARENT);
    assert_eq!(
        s.row(0),
        [0xFF7F_7F7F, 0x8000_0000, 0x7F7F_7F7F, 0xFFFF_FFFF]
    );
}

#[test]
fn gradients() {
    let stops = [(0.0, Color::BLACK), (1.0, Color::WHITE)];
    let linear = LinearGradient::new((0.0, 0.0), (256.0, 0.0), &stops);
    let mut s = Surface::new(256, 4);
    s.canvas().fill_rect(Rect::new(0, 0, 256, 4), &linear);
    for y in 0..4 {
        let mut last = 0;
        for x in 0..256 {
            let v = s.row(y)[x] & 255;
            assert_eq!(s.row(y)[x] >> 24, 255);
            assert!(v.abs_diff(x as u32) <= 1 && v + 1 >= last, "{x}: {v}");
            last = v;
        }
    }
    // Equal stops give exactly that colour despite the dither.
    let flat = Color::rgba(33, 66, 99, 200);
    let g = LinearGradient::new((0.0, 0.0), (7.0, 9.0), &[(0.0, flat), (1.0, flat)]);
    let mut s = Surface::new(9, 9);
    s.canvas().fill_rect(Rect::new(0, 0, 9, 9), &g);
    assert!((0..9).all(|y| s.row(y).iter().all(|&p| p == flat.premultiplied())));

    let radial = RadialGradient::new((32.0, 32.0), 30.0, &stops);
    let mut s = Surface::new(64, 64);
    s.canvas().fill_rect(Rect::new(0, 0, 64, 64), &radial);
    assert!(s.row(32)[32] & 255 < 12);
    assert!((s.row(32)[47] & 255).abs_diff(128) < 12);
    assert_eq!(s.row(0)[0], 0xFFFF_FFFF);

    // Hard stops and degenerate shapes.
    let hard = LinearGradient::new(
        (0.0, 0.0),
        (8.0, 0.0),
        &[(0.5, Color::BLACK), (0.5, Color::WHITE)],
    );
    let mut s = Surface::new(8, 1);
    s.canvas().fill_rect(Rect::new(0, 0, 8, 1), &hard);
    assert_eq!(s.row(0)[3], 0xFF00_0000);
    assert_eq!(s.row(0)[4], 0xFFFF_FFFF);
    let point = LinearGradient::new((1.0, 1.0), (1.0, 1.0), &stops);
    s.canvas().fill_rect(Rect::new(0, 0, 8, 1), &point);
    assert_eq!(s.row(0)[0], 0xFFFF_FFFF);
    let empty = LinearGradient::new((0.0, 0.0), (8.0, 0.0), &[]);
    s.canvas().fill_rect(Rect::new(0, 0, 8, 1), &empty);
    assert_eq!(s.row(0)[0], 0xFFFF_FFFF);
}

/// Draws a picture that uses every kind of operation.
fn scene(s: &mut Surface<'_>, seed: u64, clip: Option<Rect>, shift: (i32, i32)) {
    let mut rng = Rng(seed);
    let art = {
        let mut a = Surface::new(9, 7);
        for y in 0..7 {
            for x in 0..9 {
                a.set(x, y, rng.color().premultiplied());
            }
        }
        a
    };
    let mask_bytes: Vec<u8> = (0..12 * 10).map(|_| rng.next() as u8).collect();
    let mask = fe_gfx::Mask::new(&mask_bytes, 12, 10, 12).unwrap();
    let gradient = LinearGradient::new(
        (-5.0, 3.0),
        (50.0, 40.0),
        &[(0.0, rng.color()), (1.0, rng.color())],
    );
    let radial = RadialGradient::new(
        (30.0, 20.0),
        25.0,
        &[(0.0, rng.color()), (1.0, rng.color())],
    );
    let mut cache = fe_gfx::ShadowCache::new();
    let mut c = s.canvas();
    if let Some(r) = clip {
        c.clip_device(r);
    }
    c.translate(shift.0 as f32, shift.1 as f32);
    for _ in 0..24 {
        let paint: fe_gfx::Paint = match rng.below(8) {
            0 => (&gradient).into(),
            1 => (&radial).into(),
            2 => fe_gfx::ImagePaint::new(
                art.image(),
                RectF::new(rng.float(-5.0, 30.0), 4.0, 33.0, 21.0),
            )
            .into(),
            _ => rng.color().into(),
        };
        c.set_snap(rng.below(2) == 0);
        c.set_blend(if rng.below(5) == 0 {
            BlendMode::Copy
        } else {
            BlendMode::SourceOver
        });
        // Quarters survive the shift by whole pixels exactly.
        let mut n = |lo: i32, hi: i32| rng.int(lo * 4, hi * 4) as f32 / 4.0;
        let r = RectF::new(n(-20, 60), n(-20, 40), n(1, 50), n(1, 40));
        let (a, b, d, e) = (n(-20, 80), n(-20, 60), n(-20, 80), n(-20, 60));
        let radius = n(0, 14);
        match rng.below(12) {
            0 => c.fill_rect(r, paint),
            1 => c.stroke_rect(r, 2.0, paint),
            2 => c.fill_round_rect(r, radius, paint),
            3 => c.stroke_round_rect(r, radius, 1.5, paint),
            4 => c.fill_circle(a, b, radius, paint),
            5 => c.line(a, b, d, e, 3.0, paint),
            6 => {
                let mut p = Path::new();
                p.move_to(a, b);
                p.cubic_to(d, b, a, e, d, e);
                p.quad_to(b, a, e, d);
                c.stroke_path(&p, &Stroke::round(4.0).dashed(&[6.0, 3.0], radius), paint);
                c.fill_path(&p, FillRule::EvenOdd, rng.color());
            }
            7 => c.draw_image(&art.image(), r),
            8 => c.blit_rotated(&art.image(), a, b, fe_gfx::Rotation::R90),
            9 => c.draw_mask(&mask, a, b, rng.color()),
            10 => {
                let shadow = fe_gfx::Shadow::new(rng.color(), 2.0, 4.0, radius, 1.0);
                c.shadow(r, radius, &shadow, &mut cache);
            }
            _ => c.draw_image_opacity(&art.image(), RectF::new(a, b, 4.0, 3.0), 99),
        }
    }
}

#[test]
fn clipping_equals_drawing_everything_and_cropping() {
    let mut rng = Rng(2024);
    for seed in 1..200u64 {
        let clip = Rect::new(
            rng.int(-5, 50),
            rng.int(-5, 40),
            rng.int(0, 40),
            rng.int(0, 30),
        );
        let mut whole = Surface::new(64, 48);
        scene(&mut whole, seed, None, (0, 0));
        let mut clipped = Surface::new(64, 48);
        scene(&mut clipped, seed, Some(clip), (0, 0));
        let mut expected = Surface::new(64, 48);
        expected.copy_from(&whole.image(), clip, clip.x, clip.y);
        assert_same(&clipped, &expected, &format!("seed {seed}, clip {clip:?}"));
    }
}

#[test]
fn moving_by_whole_pixels_moves_the_picture() {
    // Gradients are left out: their dither pattern is fixed to the screen.
    for seed in 1..60u64 {
        let mut mask = Surface::new(64, 48);
        let mut moved = Surface::new(64, 48);
        for (s, shift) in [(&mut mask, (0, 0)), (&mut moved, (5, 3))] {
            let mut rng = Rng(seed);
            let mut c = s.canvas();
            c.translate(shift.0 as f32, shift.1 as f32);
            for _ in 0..10 {
                let mut n = |lo: i32, hi: i32| rng.int(lo * 4, hi * 4) as f32 / 4.0;
                let (a, b, d, e, w) = (n(0, 40), n(0, 30), n(0, 40), n(0, 30), n(1, 6));
                c.line(a, b, d, e, w, INK.with_alpha(90));
                c.fill_circle(d, e, w, INK.with_alpha(90));
                c.fill_round_rect(RectF::new(a, b, d, e), w, INK.with_alpha(40));
            }
        }
        for y in 0..45 {
            for x in 0..59 {
                let (a, b) = (alpha(&mask, x, y), alpha(&moved, x + 5, y + 3));
                assert!(a.abs_diff(b) <= 1, "seed {seed} at {x},{y}: {a} {b}");
            }
        }
    }
}

#[test]
fn the_quick_rounded_rectangle_matches_the_general_one() {
    // Turning snapping off takes the path filler, on whole pixels both must
    // give the same picture up to rounding.
    for (w, h, r) in [
        (40, 30, 6.0),
        (41, 22, 11.0),
        (64, 64, 10.0),
        (30, 18, 2.0),
        (90, 70, 33.5),
    ] {
        for border in [0.0, 1.0, 2.0, 5.0] {
            let radii = fe_gfx::Radii::new(r, r * 0.5, 0.0, r);
            let draw = |snap: bool| {
                let mut s = Surface::new(w + 6, h + 6);
                let mut c = s.canvas();
                c.set_snap(snap);
                let rect = Rect::new(3, 3, w, h);
                if border == 0.0 {
                    c.fill_round_rect(rect, radii, INK);
                } else {
                    c.stroke_round_rect(rect, radii, border, INK);
                }
                s
            };
            let (quick, general) = (draw(true), draw(false));
            for y in 0..quick.height() {
                for x in 0..quick.width() {
                    let (a, b) = (alpha(&quick, x, y), alpha(&general, x, y));
                    assert!(
                        a.abs_diff(b) <= 3,
                        "{w}x{h} r{r} b{border} at {x},{y}: {a} {b}"
                    );
                }
            }
        }
    }
}

#[test]
fn thin_borders_keep_their_weight_around_curves() {
    // Both edges of a one pixel ring pass through the same pixels. The inner
    // area must be subtracted there, not added.
    let mut s = Surface::new(100, 100);
    s.canvas().stroke_circle(50.0, 50.0, 40.0, 1.0, INK);
    let area = f64::from(PI) * (1600.0 - 1521.0);
    assert!((covered(&s) - area).abs() < 5.0, "{} {area}", covered(&s));
    let mut s = Surface::new(100, 60);
    let mut c = s.canvas();
    c.set_snap(false);
    c.stroke_round_rect(Rect::new(10, 10, 80, 40), 12.0, 1.0, INK);
    let area = 3200.0 - 78.0 * 38.0 - (4.0 - f64::from(PI)) * (144.0 - 121.0);
    assert!((covered(&s) - area).abs() < 2.0, "{} {area}", covered(&s));
}

#[test]
fn gradients_do_not_depend_on_where_a_run_starts() {
    let g = LinearGradient::new(
        (-3.7, 1.3),
        (911.3, 77.9),
        &[(0.0, Color::BLACK), (1.0, Color::WHITE)],
    );
    let mut whole = Surface::new(1000, 3);
    whole.canvas().fill_rect(Rect::new(0, 0, 1000, 3), &g);
    for left in (1..999).step_by(7) {
        let mut part = Surface::new(1000, 3);
        part.canvas()
            .fill_rect(Rect::new(left, 0, 1000 - left, 3), &g);
        for y in 0..3 {
            assert_eq!(
                part.row(y)[left as usize..],
                whole.row(y)[left as usize..],
                "{left}"
            );
        }
    }
}

#[test]
fn edge_lines_sit_flush_inside_their_rectangle() {
    let panel = Color::rgb(0, 255, 0);
    for (scale, t) in [(1.0, 1), (1.25, 1), (1.5, 1), (1.75, 2), (2.0, 2)] {
        for offset in 0..5 {
            let rect = Rect::new(3 + offset, 4 + offset, 21, 17);
            for side in [Side::Left, Side::Top, Side::Right, Side::Bottom] {
                let mut s = Surface::new(70, 70);
                let mut c = s.canvas();
                c.scale(scale);
                c.fill_rect(rect, panel);
                let mut before = Surface::new(70, 70);
                {
                    let mut c = before.canvas();
                    c.scale(scale);
                    c.fill_rect(rect, panel);
                }
                c.edge_line(rect, side, INK);
                // The filled area in pixels.
                let filled = |x, y| before.get(x, y) == Some(panel.premultiplied());
                for y in 0..70 {
                    for x in 0..70 {
                        let (dx, dy) = match side {
                            Side::Left => (-t, 0),
                            Side::Top => (0, -t),
                            Side::Right => (t, 0),
                            Side::Bottom => (0, t),
                        };
                        // A line pixel is a panel pixel near that side.
                        let line = filled(x, y) && !filled(x + dx, y + dy);
                        let want = if line {
                            Some(INK.premultiplied())
                        } else {
                            before.get(x, y)
                        };
                        assert_eq!(s.get(x, y), want, "{scale} {side:?} {offset} at {x},{y}");
                    }
                }
            }
        }
    }
    let mut s = Surface::new(4, 4);
    s.canvas().edge_line(Rect::new(1, 1, 0, 3), Side::Left, INK);
    s.canvas()
        .edge_line(RectF::new(f32::NAN, 0.0, 2.0, 2.0), Side::Top, INK);
    assert!(covered(&s) <= 2.0);
}
