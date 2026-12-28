mod common;

use common::Rng;
use fe_gfx::{
    BlendMode, FillRule, Image, ImagePaint, LinearGradient, Mask, Path, RadialGradient, Radii,
    Rect, RectF, Region, Rotation, Shadow, ShadowCache, Stroke, Surface,
};

fn wild_rect(rng: &mut Rng) -> RectF {
    RectF::new(rng.wild(), rng.wild(), rng.wild(), rng.wild())
}

fn wild_int(rng: &mut Rng) -> i32 {
    match rng.below(6) {
        0 => i32::MIN,
        1 => i32::MAX,
        2 => 0,
        _ => rng.int(-70, 90),
    }
}

fn wild_path(rng: &mut Rng) -> Path {
    let mut p = Path::new();
    for _ in 0..rng.below(8) {
        match rng.below(10) {
            0 => p.move_to(rng.wild(), rng.wild()),
            1 => p.line_to(rng.wild(), rng.wild()),
            2 => p.quad_to(rng.wild(), rng.wild(), rng.wild(), rng.wild()),
            3 => p.cubic_to(
                rng.wild(),
                rng.wild(),
                rng.wild(),
                rng.wild(),
                rng.wild(),
                rng.wild(),
            ),
            4 => p.arc(rng.wild(), rng.wild(), rng.wild(), rng.wild(), rng.wild()),
            5 => p.arc_to(
                rng.wild(),
                rng.wild(),
                rng.wild(),
                true,
                rng.below(2) == 0,
                rng.wild(),
                rng.wild(),
            ),
            6 => p.close(),
            7 => p.ellipse(rng.wild(), rng.wild(), rng.wild(), rng.wild()),
            8 => p.round_rect(wild_rect(rng), rng.wild()),
            _ => p.rect(wild_rect(rng)),
        }
    }
    p
}

#[test]
fn awkward_numbers_never_panic() {
    let mut rng = Rng(0x5EED);
    let mut cache = ShadowCache::new();
    let art = Surface::new(5, 3);
    let empty = Surface::new(0, 0);
    let bytes = [200u8; 30];
    let mask = Mask::new(&bytes, 6, 5, 6).unwrap();
    for round in 0..2500 {
        let (w, h) = match round % 5 {
            0 => (0, 0),
            1 => (1, 1),
            2 => (0, 9),
            _ => (rng.int(1, 70), rng.int(1, 50)),
        };
        let mut s = Surface::new(w, h);
        let gradient = LinearGradient::new(
            (rng.wild(), rng.wild()),
            (rng.wild(), rng.wild()),
            &[(rng.wild(), rng.color()), (rng.wild(), rng.color())],
        );
        let radial = RadialGradient::new(
            (rng.wild(), rng.wild()),
            rng.wild(),
            &[(rng.wild(), rng.color())],
        );
        let mut c = s.canvas();
        for _ in 0..6 {
            match rng.below(10) {
                0 => c.translate(rng.wild(), rng.wild()),
                1 => c.scale(rng.wild()),
                2 => c.clip_rect(wild_rect(&mut rng)),
                3 => c.save(),
                4 => c.restore(),
                5 => c.set_snap(rng.below(2) == 0),
                6 => c.set_blend(BlendMode::Copy),
                7 => c.clip_device(Rect::new(
                    wild_int(&mut rng),
                    wild_int(&mut rng),
                    wild_int(&mut rng),
                    wild_int(&mut rng),
                )),
                _ => {}
            }
            let source = if rng.below(4) == 0 {
                empty.image()
            } else {
                art.image()
            };
            let paint: fe_gfx::Paint = match rng.below(5) {
                0 => (&gradient).into(),
                1 => (&radial).into(),
                2 => ImagePaint::new(source, wild_rect(&mut rng)).into(),
                _ => rng.color().into(),
            };
            let radii = Radii::new(rng.wild(), rng.wild(), rng.wild(), rng.wild());
            let (a, b, d, e, f) = (rng.wild(), rng.wild(), rng.wild(), rng.wild(), rng.wild());
            let r = wild_rect(&mut rng);
            match rng.below(18) {
                0 => c.fill_rect(r, paint),
                1 => c.stroke_rect(r, a, paint),
                2 => c.fill_round_rect(r, radii, paint),
                3 => c.stroke_round_rect(r, radii, a, paint),
                4 => c.fill_circle(a, b, d, paint),
                5 => c.stroke_ellipse(a, b, d, e, f, paint),
                6 => c.line(a, b, d, e, f, paint),
                7 => c.hline(a, b, d, rng.color()),
                8 => c.vline(a, b, d, rng.color()),
                9 => c.fill_path(&wild_path(&mut rng), FillRule::EvenOdd, paint),
                10 => {
                    let stroke = Stroke::round(a).dashed(&[b, d], e);
                    c.stroke_path(&wild_path(&mut rng), &stroke, paint);
                }
                11 => {
                    let mut stroke = Stroke::new(a);
                    stroke.miter_limit = b;
                    c.stroke_path(&wild_path(&mut rng), &stroke, paint);
                }
                12 => c.blit(&source, a, b),
                13 => c.blit_rotated(&source, a, b, Rotation::R270),
                14 => c.draw_image(&source, r),
                15 => c.draw_mask(&mask, a, b, rng.color()),
                16 => c.shadow(r, radii, &Shadow::new(rng.color(), a, b, d, e), &mut cache),
                _ => c.clear(rng.color()),
            }
            let _ = (c.to_device(a, b), c.is_visible(r));
        }
        let mut region = Region::new();
        for _ in 0..30 {
            region.add(Rect::new(
                wild_int(&mut rng),
                wild_int(&mut rng),
                wild_int(&mut rng),
                wild_int(&mut rng),
            ));
        }
        s.blur(
            Rect::new(
                wild_int(&mut rng),
                wild_int(&mut rng),
                wild_int(&mut rng),
                9,
            ),
            rng.below(200) as u32,
            2,
        );
        s.fill_rect(
            Rect::new(
                wild_int(&mut rng),
                0,
                wild_int(&mut rng),
                wild_int(&mut rng),
            ),
            rng.color(),
        );
    }
}

#[test]
fn random_path_text_never_panics() {
    let mut rng = Rng(77);
    let alphabet = b"MmLlHhVvCcSsQqTtAaZz0123456789012345 .,-+eE#x\n";
    let mut s = Surface::new(32, 32);
    for _ in 0..20000 {
        let text: String = (0..rng.below(40))
            .map(|_| char::from(alphabet[rng.below(alphabet.len() as u64) as usize]))
            .collect();
        let text = if rng.below(2) == 0 {
            format!("M1 1{text}")
        } else {
            text
        };
        if let Ok(path) = Path::from_svg(&text) {
            let mut c = s.canvas();
            c.fill_path(&path, FillRule::NonZero, rng.color());
            c.stroke_path(&path, &Stroke::round(2.0), rng.color());
        }
    }
    let _ = Path::from_svg("M\u{e9}");
    let _ = Image::new(&[], 0, 5, 0);
}
