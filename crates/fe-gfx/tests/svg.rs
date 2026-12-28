use fe_gfx::{Path, PathErrorKind, Point, Verb};

fn p(x: f32, y: f32) -> Point {
    Point::new(x, y)
}

fn verbs(data: &str) -> Vec<Verb> {
    Path::from_svg(data).unwrap().verbs().to_vec()
}

#[test]
fn lines_absolute_and_relative() {
    use Verb::{Close, Line, Move};
    let want = vec![
        Move(p(1.0, 2.0)),
        Line(p(4.0, 6.0)),
        Line(p(9.0, 6.0)),
        Line(p(9.0, 1.0)),
        Close,
    ];
    assert_eq!(verbs("M1,2 L4,6 H9 V1 Z"), want);
    assert_eq!(verbs("m1 2 l3 4 h5 v-5 z"), want);
    // Values after a move are lines.
    assert_eq!(verbs("M1 2 4 6 9 6 9 1z"), want);
    assert_eq!(verbs("m1,2,3,4,5,0,0,-5z"), want);
    // After a close, drawing starts again at the start of the subpath.
    assert_eq!(
        verbs("M1 2h3zv4"),
        vec![
            Move(p(1.0, 2.0)),
            Line(p(4.0, 2.0)),
            Close,
            Move(p(1.0, 2.0)),
            Line(p(1.0, 6.0))
        ]
    );
    assert_eq!(
        verbs("m1 1h1zm1 1h1")[3..],
        [Move(p(2.0, 2.0)), Line(p(3.0, 2.0))]
    );
}

#[test]
fn packed_numbers() {
    use Verb::{Line, Move};
    assert_eq!(
        verbs("M1.5.5-1-2"),
        vec![Move(p(1.5, 0.5)), Line(p(-1.0, -2.0))]
    );
    assert_eq!(
        verbs("M1e1 2E-1L+3 -.5e+1"),
        vec![Move(p(10.0, 0.2)), Line(p(3.0, -5.0))]
    );
    assert_eq!(verbs("\n\t M 0 0 \r"), vec![Move(p(0.0, 0.0))]);
    assert_eq!(verbs("M3. 4."), vec![Move(p(3.0, 4.0))]);
    assert!(Path::from_svg("").unwrap().is_empty());
}

#[test]
fn curves_and_reflection() {
    use Verb::{Cubic, Move, Quad};
    assert_eq!(
        verbs("M0 0C1 2 3 4 5 6S9 10 11 12s1 1 2 2"),
        vec![
            Move(p(0.0, 0.0)),
            Cubic(p(1.0, 2.0), p(3.0, 4.0), p(5.0, 6.0)),
            Cubic(p(7.0, 8.0), p(9.0, 10.0), p(11.0, 12.0)),
            Cubic(p(13.0, 14.0), p(12.0, 13.0), p(13.0, 14.0)),
        ]
    );
    // Without a curve before, the first control point is the current point.
    assert_eq!(
        verbs("M2 2S3 3 4 4")[1],
        Cubic(p(2.0, 2.0), p(3.0, 3.0), p(4.0, 4.0))
    );
    assert_eq!(
        verbs("M0 0q1 1 2 0t2 0 2 0T8 0"),
        vec![
            Move(p(0.0, 0.0)),
            Quad(p(1.0, 1.0), p(2.0, 0.0)),
            Quad(p(3.0, -1.0), p(4.0, 0.0)),
            Quad(p(5.0, 1.0), p(6.0, 0.0)),
            Quad(p(7.0, -1.0), p(8.0, 0.0)),
        ]
    );
    assert_eq!(verbs("M1 1L2 2T3 3")[2], Quad(p(2.0, 2.0), p(3.0, 3.0)));
}

/// Every point of the flattened arc stays on a circle of radius 10 around
/// (`cx`, `cy`).
fn on_circle(data: &str, cx: f32, cy: f32) {
    let path = Path::from_svg(data).unwrap();
    for v in path.verbs() {
        if let Verb::Cubic(_, _, end) = v {
            let d = (end.x - cx).hypot(end.y - cy);
            assert!((d - 10.0).abs() < 1.0e-3, "{data}: {end:?}");
        }
    }
}

#[test]
fn arcs() {
    // The four arcs from (10, 0) to (0, 10) with radius 10.
    for (data, cx, cy) in [
        ("M10 0A10 10 0 0 1 0 10", 0.0, 0.0),
        ("M10 0A10 10 0 1 0 0 10", 0.0, 0.0),
        ("M10 0A10 10 0 0 0 0 10", 10.0, 10.0),
        ("M10 0A10 10 0 1 1 0 10", 10.0, 10.0),
        // Flags need no separators.
        ("M10 0a10 10 0 01-10 10", 0.0, 0.0),
        ("M10 0a10,10,0,11-10,10", 10.0, 10.0),
    ] {
        on_circle(data, cx, cy);
        let path = Path::from_svg(data).unwrap();
        assert_eq!(path.current_point(), Some(p(0.0, 10.0)), "{data}");
    }
    let small = Path::from_svg("M10 0A10 10 0 0 1 0 10")
        .unwrap()
        .bounds()
        .unwrap();
    assert!(small.x >= -0.01 && small.right() <= 10.01);
    let large = Path::from_svg("M10 0A10 10 0 1 0 0 10")
        .unwrap()
        .bounds()
        .unwrap();
    assert!(large.x < -9.9 && large.y < -9.9);
    // Radii too small for the distance are enlarged to a half circle.
    let half = Path::from_svg("M0 0A1 1 0 0 1 20 0")
        .unwrap()
        .bounds()
        .unwrap();
    assert!((half.y + 10.0).abs() < 0.01, "{half:?}");
    assert_eq!(verbs("M0 0A0 5 0 0 1 3 3")[1], Verb::Line(p(3.0, 3.0)));
    assert_eq!(verbs("M3 3A5 5 0 0 1 3 3").len(), 1);
    // A rotated ellipse must still end where told.
    let r = Path::from_svg("M0 0A20 10 30 1 1 15 7").unwrap();
    assert_eq!(r.current_point(), Some(p(15.0, 7.0)));
}

#[test]
fn errors_say_where() {
    use PathErrorKind::{Command, Flag, NoMove, Number};
    for (data, offset, kind) in [
        ("L1 2", 0, NoMove),
        ("1 2", 0, NoMove),
        ("M1", 2, Number),
        ("M1 2 X", 5, Command),
        ("M1 2 Z 3", 7, Command),
        ("M1 2 ;", 5, Command),
        ("M0 0 A1 1 0 2 0 3 3", 12, Flag),
        ("M0 0 C1 1 2 2", 13, Number),
        ("M1 . 2", 3, Number),
        ("M1e99 0", 1, Number),
    ] {
        let e = Path::from_svg(data).unwrap_err();
        assert_eq!((e.offset, e.kind), (offset, kind), "{data}");
    }
    assert_eq!(
        Path::from_svg("M1").unwrap_err().to_string(),
        "expected a number at byte 2"
    );
}
