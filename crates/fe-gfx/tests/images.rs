mod common;

use common::{Rng, assert_same};
use fe_gfx::{BlendMode, Color, Image, ImagePaint, Mask, Rect, RectF, Rotation, Surface};

fn noise(w: i32, h: i32, seed: u64) -> Surface<'static> {
    let mut rng = Rng(seed);
    let mut s = Surface::new(w, h);
    for y in 0..h {
        for x in 0..w {
            s.set(x, y, rng.color().premultiplied());
        }
    }
    s
}

fn gray(values: &[&[u8]]) -> Surface<'static> {
    let mut s = Surface::new(values[0].len() as i32, values.len() as i32);
    for (y, row) in values.iter().enumerate() {
        for (x, &v) in row.iter().enumerate() {
            s.set(x as i32, y as i32, Color::rgb(v, v, v).premultiplied());
        }
    }
    s
}

fn blues(s: &Surface<'_>) -> Vec<Vec<u8>> {
    (0..s.height())
        .map(|y| s.row(y).iter().map(|&p| p as u8).collect())
        .collect()
}

#[test]
fn borrowed_surfaces_check_their_size() {
    let mut memory = vec![0u32; 30];
    assert!(Surface::borrowed(&mut memory, 8, 3, 11).is_some());
    assert!(Surface::borrowed(&mut memory, 8, 4, 8).is_none());
    assert!(Surface::borrowed(&mut memory, 8, 3, 7).is_none());
    assert!(Surface::borrowed(&mut memory, -1, 3, 8).is_none());
    assert!(Surface::borrowed(&mut memory, 8, 3, usize::MAX).is_none());
    assert!(Surface::borrowed(&mut memory, 0, 0, 0).is_some());
    assert!(Image::new(&memory, 6, 5, 6).is_some());
    assert!(Image::new(&memory, 6, 6, 6).is_none());
    assert!(Mask::new(&[0; 7], 4, 2, 4).is_none());
    assert_eq!(Surface::new(-4, 10).width(), 0);
    assert_eq!(Surface::new(i32::MAX, i32::MAX).width(), 0);
    assert!(Surface::try_new(20000, 1).is_none());
    assert!(Surface::from_vec(vec![0; 6], 3, 2).is_some());
    assert!(Surface::from_vec(vec![0; 7], 3, 2).is_none());
}

#[test]
fn drawing_stays_inside_the_stride() {
    let mut memory = vec![0xDEAD_BEEF_u32; 12 * 6];
    {
        let mut s = Surface::borrowed(&mut memory[..], 9, 5, 12).unwrap();
        let mut c = s.canvas();
        c.clear(Color::WHITE);
        c.fill_circle(9.0, 3.0, 20.0, Color::BLACK);
        c.blit(&noise(30, 30, 3).image(), -2.0, -2.0);
    }
    for (i, &p) in memory.iter().enumerate() {
        let outside = i % 12 >= 9 || i / 12 >= 5;
        assert_eq!(p == 0xDEAD_BEEF, outside, "word {i}");
    }
}

#[test]
fn blits_are_exact_and_clip_on_every_edge() {
    let art = noise(7, 5, 11);
    let back = noise(20, 14, 12);
    for (x, y) in [
        (3, 4),
        (-4, -2),
        (17, 11),
        (-7, 0),
        (0, -5),
        (20, 0),
        (-100, 3),
        (2, 100),
    ] {
        let mut got = Surface::new(20, 14);
        got.copy_from(&back.image(), back.bounds(), 0, 0);
        got.canvas().blit(&art.image(), x as f32, y as f32);
        let mut want = Surface::new(20, 14);
        for yy in 0..14 {
            for xx in 0..20 {
                let below = back.get(xx, yy).unwrap();
                let above = art.get(xx - x, yy - y).unwrap_or(0);
                want.set(xx, yy, fe_gfx::pixel::over(above, below));
            }
        }
        assert_same(&got, &want, &format!("blit at {x},{y}"));

        let mut copied = Surface::new(20, 14);
        copied.copy_from(&back.image(), back.bounds(), 0, 0);
        let mut c = copied.canvas();
        c.set_blend(BlendMode::Copy);
        c.blit(&art.image(), x as f32, y as f32);
        let mut direct = Surface::new(20, 14);
        direct.copy_from(&back.image(), back.bounds(), 0, 0);
        direct.copy_from(&art.image(), art.bounds(), x, y);
        assert_same(&copied, &direct, &format!("copy at {x},{y}"));
    }
}

#[test]
fn opacity_fades() {
    let art = gray(&[&[200]]);
    let mut s = Surface::new(1, 1);
    s.clear(Color::BLACK);
    s.canvas().blit_opacity(&art.image(), 0.0, 0.0, 128);
    assert_eq!(s.get(0, 0), Some(0xFF64_6464));
}

#[test]
fn copy_from_takes_an_area() {
    let art = noise(10, 8, 5);
    let mut rng = Rng(31);
    for _ in 0..500 {
        let area = Rect::new(
            rng.int(-6, 12),
            rng.int(-6, 10),
            rng.int(-2, 16),
            rng.int(-2, 12),
        );
        let (x, y) = (rng.int(-12, 14), rng.int(-10, 12));
        let mut got = Surface::new(9, 7);
        got.copy_from(&art.image(), area, x, y);
        let mut want = Surface::new(9, 7);
        for dy in 0..7 {
            for dx in 0..9 {
                let (sx, sy) = (area.x + dx - x, area.y + dy - y);
                if area.contains(sx, sy) {
                    want.set(dx, dy, art.get(sx, sy).unwrap_or(0));
                }
            }
        }
        assert_same(&got, &want, &format!("{area:?} to {x},{y}"));
    }
    let mut s = Surface::new(3, 3);
    s.copy_from(
        &art.image(),
        Rect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX),
        i32::MAX,
        i32::MIN,
    );
}

#[test]
fn scrolling_moves_pixels_inside_the_area() {
    let art = noise(11, 9, 6);
    let mut rng = Rng(32);
    for _ in 0..500 {
        let area = Rect::new(
            rng.int(-3, 8),
            rng.int(-3, 6),
            rng.int(0, 12),
            rng.int(0, 10),
        );
        let (dx, dy) = (rng.int(-6, 6), rng.int(-6, 6));
        let mut got = Surface::new(11, 9);
        got.copy_from(&art.image(), art.bounds(), 0, 0);
        got.scroll(area, dx, dy);
        let mut want = Surface::new(11, 9);
        want.copy_from(&art.image(), art.bounds(), 0, 0);
        let inside = area.intersect(art.bounds());
        for y in 0..9 {
            for x in 0..11 {
                if inside.contains(x, y) && inside.contains(x - dx, y - dy) {
                    want.set(x, y, art.get(x - dx, y - dy).unwrap());
                }
            }
        }
        assert_same(&got, &want, &format!("{area:?} by {dx},{dy}"));
    }
    let mut s = Surface::new(3, 3);
    s.scroll(s.bounds(), i32::MIN, i32::MAX);
}

#[test]
fn quarter_turns() {
    let art = gray(&[&[1, 2, 3], &[4, 5, 6]]);
    let turned = |r| blues(&art.image().rotated(r));
    assert_eq!(turned(Rotation::R0), vec![vec![1, 2, 3], vec![4, 5, 6]]);
    assert_eq!(
        turned(Rotation::R90),
        vec![vec![4, 1], vec![5, 2], vec![6, 3]]
    );
    assert_eq!(turned(Rotation::R180), vec![vec![6, 5, 4], vec![3, 2, 1]]);
    assert_eq!(
        turned(Rotation::R270),
        vec![vec![3, 6], vec![2, 5], vec![1, 4]]
    );

    let art = noise(6, 4, 8);
    for r in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
        let full = art.image().rotated(r);
        for (x, y) in [(0, 0), (-3, -1), (6, 4), (8, -5)] {
            let mut got = Surface::new(9, 7);
            got.canvas()
                .blit_rotated(&art.image(), x as f32, y as f32, r);
            let mut want = Surface::new(9, 7);
            want.canvas().blit(&full.image(), x as f32, y as f32);
            assert_same(&got, &want, &format!("{r:?} at {x},{y}"));
        }
    }
}

#[test]
fn shrinking_averages_every_pixel() {
    let art = gray(&[&[0, 100, 10, 20], &[200, 100, 30, 40]]);
    assert_eq!(blues(&art.image().scaled(2, 1)), vec![vec![100, 25]]);
    assert_eq!(blues(&art.image().scaled(1, 1)), vec![vec![63]]);
    // Three into two: each new pixel takes one and a half old ones.
    let art = gray(&[&[0, 90, 180]]);
    assert_eq!(blues(&art.image().scaled(2, 1)), vec![vec![30, 150]]);
    // A fine checkerboard turns into an even grey, it must not alias.
    let mut checker = Surface::new(300, 300);
    for y in 0..300 {
        for x in 0..300 {
            let v = if (x + y) % 2 == 0 { 0 } else { 255 };
            checker.set(x, y, Color::rgb(v, v, v).premultiplied());
        }
    }
    let small = checker.image().scaled(37, 41);
    for row in blues(&small) {
        assert!(row.iter().all(|&v| v.abs_diff(128) <= 6), "{row:?}");
    }
}

#[test]
fn growing_interpolates() {
    let art = gray(&[&[0, 200]]);
    assert_eq!(
        blues(&art.image().scaled(4, 1)),
        vec![vec![0, 50, 150, 200]]
    );
    assert_eq!(blues(&art.image().scaled(2, 3)), vec![vec![0, 200]; 3]);
}

#[test]
fn one_colour_stays_one_colour() {
    let color = Color::rgba(201, 17, 93, 77).premultiplied();
    let mut art = Surface::new(13, 9);
    art.pixels_mut().fill(color);
    for (w, h) in [
        (1, 1),
        (5, 3),
        (13, 9),
        (14, 2),
        (100, 77),
        (7, 300),
        (2000, 1),
    ] {
        let out = art.image().scaled(w, h);
        assert_eq!((out.width(), out.height()), (w, h));
        assert!(out.pixels().iter().all(|&p| p == color), "{w}x{h}");
    }
    // Very large reductions add many tiny weights.
    let mut long = Surface::new(16384, 1);
    long.pixels_mut().fill(color);
    for w in [1, 2, 3, 16000] {
        assert!(
            long.image()
                .scaled(w, 2)
                .pixels()
                .iter()
                .all(|&p| p == color),
            "{w}"
        );
    }
}

#[test]
fn drawing_scaled_matches_scaling_then_blitting() {
    let art = noise(23, 17, 9);
    for (w, h) in [(50, 40), (11, 7), (23, 40), (300, 700), (1, 1)] {
        let scaled = art.image().scaled(w, h);
        for (x, y) in [(0, 0), (-9, -13), (20, 15)] {
            let mut got = Surface::new(40, 30);
            got.canvas().draw_image(&art.image(), Rect::new(x, y, w, h));
            let mut want = Surface::new(40, 30);
            want.canvas().blit(&scaled.image(), x as f32, y as f32);
            assert_same(&got, &want, &format!("{w}x{h} at {x},{y}"));
        }
    }
    // An enormous target only costs what is visible.
    let mut s = Surface::new(40, 30);
    s.canvas()
        .draw_image(&art.image(), RectF::new(-5.0e6, -5.0e6, 1.0e7, 1.0e7));
    assert!(s.get(20, 15).unwrap() != 0);
}

#[test]
fn images_fill_shapes() {
    let mut art = Surface::new(4, 4);
    art.pixels_mut().fill(Color::rgb(9, 8, 7).premultiplied());
    let paint = ImagePaint::new(art.image(), Rect::new(10, 10, 40, 40));
    let mut s = Surface::new(60, 60);
    s.canvas().fill_circle(30.0, 30.0, 20.0, paint);
    assert_eq!(s.get(30, 30), Some(0xFF09_0807));
    assert_eq!(s.get(11, 11), Some(0));
    let edge = s.get(30, 10).unwrap() >> 24;
    assert!((100..=255).contains(&edge), "{edge}");
    // The image is placed, not tiled: its edge pixels go on outside.
    let art = gray(&[&[10, 20]]);
    let mut s = Surface::new(6, 1);
    s.canvas().fill_rect(
        Rect::new(0, 0, 6, 1),
        ImagePaint::new(art.image(), Rect::new(2, 0, 2, 1)),
    );
    assert_eq!(blues(&s), vec![vec![10, 10, 10, 20, 20, 20]]);
}

#[test]
fn cropped_images_share_memory() {
    let art = gray(&[&[1, 2, 3], &[4, 5, 6], &[7, 8, 9]]);
    let part = art.image().crop(Rect::new(1, 1, 5, 5));
    assert_eq!((part.width(), part.height()), (2, 2));
    assert_eq!(
        part.row(1).iter().map(|&p| p as u8).collect::<Vec<_>>(),
        [8, 9]
    );
    assert!(art.image().crop(Rect::new(3, 0, 1, 1)).is_empty());
    assert_eq!(part.row(2), []);
}

#[test]
fn masks_paint_coverage() {
    let bytes = [0, 128, 255, 7, 255, 0, 9, 9];
    let mask = Mask::new(&bytes, 3, 2, 4).unwrap();
    let ink = Color::rgb(255, 0, 0);
    let mut s = Surface::new(3, 2);
    s.canvas().draw_mask(&mask, 0.0, 0.0, ink);
    assert_eq!(s.row(0), [0, 0x8080_0000, 0xFFFF_0000]);
    assert_eq!(s.row(1), [0xFFFF_0000, 0, 0x0909_0000]);
    let mut s = Surface::new(2, 1);
    s.canvas().draw_mask(&mask, -1.0, -1.0, ink);
    assert_eq!(s.row(0), [0, 0x0909_0000]);
    // Scale moves the position but does not resize the mask.
    let mut s = Surface::new(8, 8);
    let mut c = s.canvas();
    c.scale(2.0);
    c.draw_mask(&mask, 1.0, 1.0, ink);
    assert_eq!(s.row(2)[3], 0x8080_0000);
    assert_eq!(s.row(2)[5], 0);
}

#[test]
fn an_image_paint_at_its_own_size_is_a_copy() {
    let art = noise(13, 11, 21);
    let paint = ImagePaint::new(art.image(), Rect::new(4, 3, 13, 11));
    let mut got = Surface::new(24, 18);
    got.canvas().fill_rect(Rect::new(0, 0, 24, 18), paint);
    for y in 0..18 {
        for x in 0..24 {
            let (sx, sy) = ((x - 4).clamp(0, 12), (y - 3).clamp(0, 10));
            assert_eq!(got.get(x, y), art.get(sx, sy), "{x},{y}");
        }
    }
    // Rounded window contents, as a compositor shows them.
    let mut got = Surface::new(24, 18);
    got.canvas()
        .fill_round_rect(Rect::new(4, 3, 13, 11), 4.0, paint);
    assert_eq!(got.get(10, 8), art.get(6, 5));
    assert_eq!(got.get(4, 3), Some(0));
}

#[test]
fn text_masks_from_the_font_crate_use_surface_pixels() {
    use fe_font::MaskTarget;
    let ink = Color::rgb(0, 0, 255).premultiplied();
    let coverage = [255, 128, 9, 255, 0];
    let mut s = Surface::new(4, 3);
    let mut c = s.canvas();
    c.translate(100.0, 100.0);
    c.scale(3.0);
    c.clip_device(Rect::new(0, 0, 4, 2));
    // Two lines of two pixels, three bytes apart, the second one clipped.
    c.mask(1, 1, 2, 2, 3, &coverage, ink);
    // Too little data and absurd sizes are ignored.
    c.mask(0, 0, 3, 2, 3, &coverage, ink);
    c.mask(0, 0, u32::MAX, 1, 1, &coverage, ink);
    c.mask(i32::MIN, i32::MAX, 2, 2, 3, &coverage, ink);
    assert_eq!(s.row(0), [0; 4]);
    assert_eq!(s.row(1), [0, 0xFF00_00FF, 0x8000_0080, 0]);
    assert_eq!(s.row(2), [0; 4]);
}
