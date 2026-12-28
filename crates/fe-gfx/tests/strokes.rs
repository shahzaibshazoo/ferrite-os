//! Thick lines compared with the distance from the line, pixel by pixel. This
//! finds holes and spills at joins, caps and closing corners.

mod common;

use common::{Rng, alpha};
use fe_gfx::{Cap, Color, Join, Path, Stroke, Surface};

const SIZE: i32 = 96;

/// Distance from `p` to the segment, and whether `p` lies beside it (not
/// beyond one of its ends).
fn distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> (f32, bool) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length
    } else {
        -1.0
    };
    let c = t.clamp(0.0, 1.0);
    let d = (p.0 - a.0 - c * dx).hypot(p.1 - a.1 - c * dy);
    (d, (0.0..=1.0).contains(&t))
}

struct Case {
    points: Vec<(f32, f32)>,
    closed: bool,
    width: f32,
}

fn case(rng: &mut Rng) -> Case {
    let count = rng.int(2, 7);
    // Short legs stress the inner side of corners.
    let step = if rng.below(2) == 0 { 6.0 } else { 40.0 };
    let mut at = (rng.float(30.0, 66.0), rng.float(30.0, 66.0));
    let mut points = vec![at];
    for _ in 1..count {
        at = (
            (at.0 + rng.float(-step, step)).clamp(20.0, 76.0),
            (at.1 + rng.float(-step, step)).clamp(20.0, 76.0),
        );
        points.push(at);
    }
    Case {
        points,
        closed: rng.below(3) == 0,
        width: rng.float(1.5, 24.0),
    }
}

fn draw(case: &Case, cap: Cap, join: Join) -> Surface<'static> {
    let mut path = Path::new();
    path.move_to(case.points[0].0, case.points[0].1);
    for &(x, y) in &case.points[1..] {
        path.line_to(x, y);
    }
    if case.closed {
        path.close();
    }
    let mut s = Surface::new(SIZE, SIZE);
    let stroke = Stroke::new(case.width).cap(cap).join(join);
    s.canvas().stroke_path(&path, &stroke, Color::BLACK);
    s
}

fn segments(case: &Case) -> Vec<((f32, f32), (f32, f32))> {
    let mut out: Vec<_> = case.points.windows(2).map(|w| (w[0], w[1])).collect();
    if case.closed {
        out.push((case.points[case.points.len() - 1], case.points[0]));
    }
    out
}

#[test]
fn round_strokes_are_everything_within_half_a_width() {
    let mut rng = Rng(4321);
    for round in 0..600 {
        let case = case(&mut rng);
        let s = draw(&case, Cap::Round, Join::Round);
        let half = case.width / 2.0;
        let segments = segments(&case);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let p = (x as f32 + 0.5, y as f32 + 0.5);
                let d = segments
                    .iter()
                    .map(|&(a, b)| distance(p, a, b).0)
                    .fold(f32::MAX, f32::min);
                let a = alpha(&s, x, y);
                if d < half - 0.75 {
                    assert!(
                        a >= 250,
                        "round {round}: hole at {x},{y}: {a}, {d} of {half}"
                    );
                } else if d > half + 0.75 {
                    assert!(
                        a <= 5,
                        "round {round}: spill at {x},{y}: {a}, {d} of {half}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_join_style_covers_the_segments() {
    let mut rng = Rng(8765);
    for round in 0..300 {
        let case = case(&mut rng);
        for join in [Join::Miter, Join::Bevel, Join::Round] {
            let s = draw(&case, Cap::Butt, join);
            let half = case.width / 2.0;
            let segments = segments(&case);
            for y in 0..SIZE {
                for x in 0..SIZE {
                    let p = (x as f32 + 0.5, y as f32 + 0.5);
                    let beside = segments.iter().any(|&(a, b)| {
                        let (d, inside) = distance(p, a, b);
                        // Stay clear of the flat ends of the segment.
                        let near_end = (p.0 - a.0)
                            .hypot(p.1 - a.1)
                            .min((p.0 - b.0).hypot(p.1 - b.1))
                            < half + 0.75;
                        inside && d < half - 0.75 && !near_end
                    });
                    if beside {
                        let a = alpha(&s, x, y);
                        assert!(a >= 250, "round {round} {join:?}: hole at {x},{y}: {a}");
                    }
                    // Nothing reaches further than the miter limit allows.
                    let d = segments
                        .iter()
                        .map(|&(a, b)| distance(p, a, b).0)
                        .fold(f32::MAX, f32::min);
                    let reach = if join == Join::Miter {
                        4.0 * half
                    } else {
                        half
                    };
                    if d > reach + 0.75 {
                        assert_eq!(
                            alpha(&s, x, y),
                            0,
                            "round {round} {join:?}: spill at {x},{y}"
                        );
                    }
                }
            }
        }
    }
}
