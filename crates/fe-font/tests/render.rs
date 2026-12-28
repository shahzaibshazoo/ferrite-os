//! Rasteriser, hinting, symbols and the glyph cache.

mod common;

use common::*;
use fe_font::{
    CellStyle, Curve, Family, FontSet, GlyphCache, GlyphImage, GlyphSource, LayoutOptions,
    Rasterizer, TextStyle, Tone, Weight, layout_text,
};

fn fill(width: usize, height: usize, points: &[(f32, f32)]) -> Vec<u8> {
    let mut r = Rasterizer::new();
    assert!(r.reset(width, height));
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        r.line(a.0, a.1, b.0, b.1);
    }
    r.coverage()
}

/// Covered area in pixels.
fn area(coverage: &[u8]) -> f32 {
    coverage.iter().map(|&v| f32::from(v) / 255.0).sum()
}

#[test]
fn whole_and_half_pixels() {
    let square = |a: f32, b: f32| [(a, a), (b, a), (b, b), (a, b)];
    let c = fill(4, 4, &square(1.0, 3.0));
    #[rustfmt::skip]
    assert_eq!(c, [0, 0, 0, 0,  0, 255, 255, 0,  0, 255, 255, 0,  0, 0, 0, 0]);
    // Shifted by half a pixel: quarter, half and full coverage.
    let c = fill(4, 4, &square(0.5, 2.5));
    #[rustfmt::skip]
    assert_eq!(c, [64, 128, 64, 0,  128, 255, 128, 0,  64, 128, 64, 0,  0, 0, 0, 0]);
    // The direction of the contour does not matter.
    let mut reversed = square(0.5, 2.5);
    reversed.reverse();
    assert_eq!(fill(4, 4, &reversed), c);
}

#[test]
fn area_is_exact() {
    for triangle in [
        [(0.3_f32, 0.2_f32), (31.7, 5.9), (8.1, 27.4)],
        [(2.0, 29.0), (16.0, 1.0), (30.0, 29.0)],
        // Very flat and very steep.
        [(0.0, 10.0), (32.0, 10.5), (16.0, 11.25)],
        [(10.0, 0.0), (10.5, 32.0), (11.25, 16.0)],
    ] {
        let [a, b, c] = triangle;
        let expected = ((b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1)).abs() / 2.0_f32;
        let got = area(&fill(32, 32, &triangle));
        assert!((got - expected).abs() < 0.3, "{got} instead of {expected}");
    }
    // A parabola segment covers two thirds of its control triangle.
    let mut r = Rasterizer::new();
    r.reset(32, 32);
    r.quad(1.0, 30.0, 16.0, -20.0, 31.0, 30.0);
    r.line(31.0, 30.0, 1.0, 30.0);
    let expected = 30.0 * 50.0 / 2.0 * 2.0 / 3.0;
    let got = area(&r.coverage());
    assert!((got - expected).abs() < 2.0, "{got} instead of {expected}");
}

#[test]
fn shapes_beyond_the_image_are_clipped() {
    let big = [(-10.0, -10.0), (50.0, -10.0), (50.0, 50.0), (-10.0, 50.0)];
    assert!(fill(8, 8, &big).iter().all(|&v| v == 255));
    // A diamond much larger than the image covers it completely.
    let diamond = [(4.0, -40.0), (48.0, 4.0), (4.0, 48.0), (-40.0, 4.0)];
    assert!(fill(8, 8, &diamond).iter().all(|&v| v == 255));
    // A shape wholly to one side leaves nothing.
    for dx in [-30.0, 30.0] {
        let away = [(dx, 1.0), (dx + 5.0, 1.0), (dx + 5.0, 7.0), (dx, 7.0)];
        assert!(fill(8, 8, &away).iter().all(|&v| v == 0), "{dx}");
    }
    // A slanted edge that leaves through the side keeps the covered area:
    // 4 in the two rows where it is inside and 24 below.
    let wedge = [(4.0, 0.0), (20.0, 8.0), (4.0, 8.0)];
    let c = fill(8, 8, &wedge);
    assert!((area(&c) - 28.0).abs() < 0.1, "{}", area(&c));
    assert_eq!(c[7 * 8 + 7], 255);
    assert_eq!(c[0], 0);
}

#[test]
fn hostile_coordinates_and_sizes() {
    let mut r = Rasterizer::new();
    assert!(!r.reset(1 << 20, 1 << 20));
    assert!(r.coverage().is_empty());
    r.line(0.0, 0.0, 5.0, 5.0);
    assert!(r.reset(8, 8));
    for v in [f32::NAN, f32::INFINITY, -f32::INFINITY, 1e30, -1e30] {
        r.line(v, 0.0, 3.0, 5.0);
        r.line(1.0, v, 3.0, 5.0);
        r.quad(v, v, v, 2.0, 1.0, v);
    }
    assert_eq!(r.coverage().len(), 64);
}

fn glyph(fonts: &FontSet, cache: &mut GlyphCache, c: char, size: f32) -> GlyphImage {
    let source = fonts.resolve(c, Family::Sans, Weight::REGULAR);
    (*cache.glyph(fonts, source, size, 0, Tone::Linear)).clone()
}

#[test]
fn baseline_and_heights_sit_on_whole_pixels() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    for size in [11.0f32, 12.0, 13.0, 14.0, 15.0] {
        let line = fonts.line_metrics(Family::Sans, Weight::REGULAR, size);
        // Flat and round letters alike end on the baseline, and reach exactly
        // the x height or cap height.
        for (c, height) in [
            ('x', line.x_height),
            ('o', line.x_height),
            ('e', line.x_height),
            ('H', line.cap_height),
            ('O', line.cap_height),
            ('E', line.cap_height),
        ] {
            let image = glyph(&fonts, &mut cache, c, size);
            assert_eq!(image.top, -height, "{c} at {size}");
            assert_eq!(image.height as i32, height, "{c} at {size}");
        }
    }
}

#[test]
fn horizontal_strokes_fill_single_rows() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    for size in [11.0, 13.0, 15.0] {
        // The three bars of E are solid, and nothing but the stem lies between.
        let e = glyph(&fonts, &mut cache, 'E', size);
        let right = e.width - 2;
        let ink: Vec<u8> = (0..e.height).map(|y| e.get(right, y)).collect();
        let solid = ink.iter().filter(|&&v| v > 230).count();
        let empty = ink.iter().filter(|&&v| v < 25).count();
        assert_eq!(solid + empty, ink.len(), "{size}: {ink:?}");
        assert!(solid >= 3 && ink[0] > 230, "{size}: {ink:?}");

        // e keeps both counters open.
        let e = glyph(&fonts, &mut cache, 'e', size);
        let middle: Vec<u8> = (0..e.height).map(|y| e.get(e.width / 2, y)).collect();
        let strokes = middle
            .iter()
            .fold((0, false), |(n, inside), &v| {
                (n + u32::from(!inside && v > 200), v > 200)
            })
            .0;
        assert_eq!(strokes, 3, "{size}: {middle:?}");
    }
}

#[test]
fn hinting_leaves_widths_alone() {
    let fonts = fonts();
    for size in [11.0, 13.0, 40.0] {
        let source = fonts.resolve('H', Family::Sans, Weight::REGULAR);
        assert_eq!(fonts.advance(source, size), 707.0 * size / 1000.0);
    }
}

#[test]
fn subpixel_positions_move_the_ink() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let source = fonts.resolve('l', Family::Sans, Weight::REGULAR);
    let centre = |image: &GlyphImage| {
        let (mut sum, mut weight) = (0.0, 0.0);
        for y in 0..image.height {
            for x in 0..image.width {
                let v = f32::from(image.get(x, y));
                sum += v * (image.left + x as i32) as f32;
                weight += v;
            }
        }
        sum / weight
    };
    let at: Vec<f32> = (0..4)
        .map(|sub| centre(&cache.glyph(&fonts, source, 13.0, sub, Tone::Linear)))
        .collect();
    for i in 1..4 {
        let step = at[i] - at[i - 1];
        assert!((step - 0.25).abs() < 0.08, "{at:?}");
    }
}

#[test]
fn contrast_curves() {
    for curve in [
        Curve::IDENTITY,
        Curve {
            gamma: 1.4,
            contrast: 0.5,
        },
        Curve {
            gamma: f32::NAN,
            contrast: f32::INFINITY,
        },
    ] {
        let table = curve.table();
        assert_eq!((table[0], table[255]), (0, 255));
        assert!(table.windows(2).all(|w| w[0] <= w[1]), "{curve:?}");
    }
    assert_eq!(Curve::IDENTITY.table()[77], 77);

    assert_eq!(Tone::for_color(0xFF14_181D), Tone::DarkOnLight);
    assert_eq!(Tone::for_color(0xFFEE_F2F6), Tone::LightOnDark);
    assert_eq!(Tone::for_color(0xFF0B_7358), Tone::DarkOnLight);
    assert_eq!(Tone::for_color(0xFF3C_C79A), Tone::LightOnDark);
    // Premultiplied half transparent white is still light.
    assert_eq!(Tone::for_color(0x8080_8080), Tone::LightOnDark);

    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let source = fonts.resolve('o', Family::Sans, Weight::REGULAR);
    let sum = |cache: &mut GlyphCache, tone| -> u32 {
        let image = cache.glyph(&fonts, source, 13.0, 0, tone);
        image.coverage.iter().map(|&v| u32::from(v)).sum()
    };
    // Light text is made heavier.
    assert!(sum(&mut cache, Tone::LightOnDark) > sum(&mut cache, Tone::DarkOnLight));
    assert_eq!(cache.len(), 2);
}

#[test]
fn cache_respects_its_limit_and_drops_the_oldest() {
    let fonts = fonts();
    let source = |c| fonts.resolve(c, Family::Sans, Weight::REGULAR);
    let mut cache = GlyphCache::new(2000);
    let get = |cache: &mut GlyphCache, c| {
        cache.glyph(&fonts, source(c), 20.0, 0, Tone::Linear);
    };
    get(&mut cache, 'a');
    get(&mut cache, 'b');
    assert_eq!((cache.len(), cache.misses()), (2, 2));
    get(&mut cache, 'a');
    assert_eq!(cache.misses(), 2);
    // Fill until something goes. 'a' was used after 'b', so 'b' goes first.
    let mut extra = 'c';
    while cache.len() as u64 == cache.misses() {
        get(&mut cache, extra);
        extra = char::from(extra as u8 + 1);
        assert!(cache.bytes() <= 2000);
    }
    let before = cache.misses();
    get(&mut cache, 'a');
    assert_eq!(cache.misses(), before, "a was evicted too early");
    get(&mut cache, 'b');
    assert_eq!(cache.misses(), before + 1, "b should have been evicted");

    for c in ('!'..='~').chain('!'..='~') {
        get(&mut cache, c);
        assert!(cache.bytes() <= 2000);
    }
    // Empty images are charged too, so spaces cannot pile up without bound.
    for i in 0..200 {
        cache.glyph(&fonts, source(' '), 8.0 + i as f32 * 0.5, 0, Tone::Linear);
        assert!(cache.bytes() <= 2000);
    }
    assert!(cache.len() < 20);

    // Images larger than the whole cache are drawn but not kept.
    let mut small = GlyphCache::new(100);
    let image = small.glyph(&fonts, source('W'), 100.0, 0, Tone::Linear);
    assert!(image.width > 0 && small.is_empty() && small.bytes() == 0);
}

#[test]
fn cache_is_emptied_for_another_font_set() {
    let one = fonts();
    let mut two = FontSet::new();
    two.add(Family::Sans, SANS_SEMIBOLD).unwrap();
    let mut cache = GlyphCache::default();
    let source = one.resolve('a', Family::Sans, Weight::REGULAR);
    let a = cache.glyph(&one, source, 30.0, 0, Tone::Linear);
    let source = two.resolve('a', Family::Sans, Weight::REGULAR);
    let b = cache.glyph(&two, source, 30.0, 0, Tone::Linear);
    assert_ne!(a.coverage, b.coverage);
    assert_eq!(cache.len(), 1);
}

/// Draw one character into a cell of an empty canvas.
fn cell(fonts: &FontSet, cache: &mut GlyphCache, c: char, size: f32) -> Canvas {
    let metrics = fonts.cell_metrics(size);
    let mut canvas = Canvas::new(metrics.width as usize, metrics.height as usize);
    let style = CellStyle {
        weight: Weight::REGULAR,
        size,
        color: 0xFFFF_FFFF,
        span: 1,
    };
    // Symbols must cover exactly the cell, so nothing may be clipped.
    let image = cache.cell(fonts, c, Weight::REGULAR, size, &metrics, 1, Tone::Linear);
    if matches!(c, '\u{2500}'..='\u{259F}') {
        assert_eq!(
            (image.left, image.top, image.width, image.height),
            (0, 0, metrics.width, metrics.height),
            "{c}"
        );
    }
    cache.draw_cell(fonts, c, style, &metrics, 0, 0, &mut canvas);
    canvas
}

#[test]
fn box_lines_join_their_neighbours() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    for size in [9.0, 11.0, 13.0, 14.0, 15.0, 16.0, 20.0, 28.0, 40.0] {
        let mut draw = |c| cell(&fonts, &mut cache, c, size);
        let column =
            |c: &Canvas, x: usize| -> Vec<u8> { (0..c.height).map(|y| c.get(x, y)).collect() };
        let row = |c: &Canvas, y: usize| -> Vec<u8> { (0..c.width).map(|x| c.get(x, y)).collect() };
        // What an edge looks like where a light, heavy or double line leaves.
        let straight: Vec<Canvas> = "─━═│┃║".chars().map(&mut draw).collect();
        let horizontal: Vec<Vec<u8>> = straight[..3].iter().map(|c| column(c, 0)).collect();
        let vertical: Vec<Vec<u8>> = straight[3..].iter().map(|c| row(c, 0)).collect();
        for c in &straight[..3] {
            assert_eq!(column(c, 0), column(c, c.width - 1));
        }
        for c in &straight[3..] {
            assert_eq!(row(c, 0), row(c, c.height - 1));
        }
        assert!(horizontal[0] != horizontal[1] && horizontal[1] != horizontal[2]);

        let dashed = |c: char| matches!(c, '\u{2504}'..='\u{250B}' | '\u{254C}'..='\u{254F}');
        for c in '\u{2500}'..='\u{2570}' {
            if dashed(c) {
                continue;
            }
            let shape = draw(c);
            let name = |edge: &[u8], lines: &[Vec<u8>], which: &str| {
                assert!(
                    edge.iter().all(|&v| v == 0) || lines.iter().any(|l| close(l, edge)),
                    "{c} at {size}, {which} edge: {edge:?}"
                );
            };
            name(&column(&shape, 0), &horizontal, "left");
            name(&column(&shape, shape.width - 1), &horizontal, "right");
            name(&row(&shape, 0), &vertical, "top");
            name(&row(&shape, shape.height - 1), &vertical, "bottom");
        }
    }
}

/// Arcs are smoothed, so their ends may differ from a line by rounding.
fn close(a: &[u8], b: &[u8]) -> bool {
    a.iter().zip(b).all(|(&a, &b)| a.abs_diff(b) <= 3)
}

#[test]
fn box_shapes_have_the_arms_their_names_say() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let mut arms = |c| {
        let s = cell(&fonts, &mut cache, c, 16.0);
        let ink = |x: usize, y: usize| u32::from(s.get(x, y) > 0);
        // Number of inked pixels on the left, right, top and bottom edges.
        [
            (0..s.height).map(|y| ink(0, y)).sum::<u32>(),
            (0..s.height).map(|y| ink(s.width - 1, y)).sum(),
            (0..s.width).map(|x| ink(x, 0)).sum(),
            (0..s.width).map(|x| ink(x, s.height - 1)).sum(),
        ]
    };
    let [light, ..] = arms('─');
    let [heavy, ..] = arms('━');
    let [double, ..] = arms('═');
    let [_, _, narrow, _] = arms('│');
    let [_, _, thick, _] = arms('┃');
    let [_, _, two, _] = arms('║');
    assert!(light < heavy && narrow < thick);
    assert_eq!(arms('┌'), [0, light, 0, narrow]);
    assert_eq!(arms('╯'), [light, 0, narrow, 0]);
    assert_eq!(arms('┼'), [light, light, narrow, narrow]);
    assert_eq!(arms('╋'), [heavy, heavy, thick, thick]);
    assert_eq!(arms('╬'), [double, double, two, two]);
    assert_eq!(arms('┍'), [0, heavy, 0, narrow]);
    assert_eq!(arms('╟'), [0, light, two, two]);
    assert_eq!(arms('╧'), [double, double, narrow, 0]);
}

#[test]
fn double_junctions_are_hollow() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let cross = cell(&fonts, &mut cache, '╬', 16.0);
    let metrics = fonts.cell_metrics(16.0);
    let (w, h) = (metrics.width as usize, metrics.height as usize);
    // The centre of a double cross is empty.
    assert_eq!(cross.get(w / 2, h / 2), 0);
}

#[test]
fn blocks_tile() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    for size in [11.0, 13.0, 16.0, 23.0] {
        let mut draw = |c| cell(&fonts, &mut cache, c, size).data;
        let amount = |v: Vec<u8>| v.iter().map(|&v| u32::from(v)).sum::<u32>();
        let eighths: Vec<u32> = "▁▂▃▄▅▆▇█".chars().map(|c| amount(draw(c))).collect();
        assert!(eighths.windows(2).all(|w| w[0] < w[1]), "{eighths:?}");
        let full = draw('█');
        assert!(full.iter().all(|&v| v == 255));
        for (a, b) in [('▀', '▄'), ('▌', '▐')] {
            let (a, b) = (draw(a), draw(b));
            assert!(a.iter().zip(&b).all(|(&a, &b)| (a == 255) != (b == 255)));
        }
        let quadrants: Vec<Vec<u8>> = "▘▝▖▗".chars().map(&mut draw).collect();
        for i in 0..full.len() {
            assert_eq!(quadrants.iter().filter(|q| q[i] == 255).count(), 1);
        }
        let metrics = fonts.cell_metrics(size);
        for (c, level) in [('░', 64), ('▒', 128), ('▓', 192)] {
            let tone = Tone::LightOnDark;
            let image = cache.cell(&fonts, c, Weight::REGULAR, size, &metrics, 1, tone);
            assert!(image.coverage.iter().all(|&v| v == level), "{c}");
        }
    }
}

#[test]
fn every_symbol_draws_something() {
    let none = FontSet::new();
    let mut cache = GlyphCache::default();
    let ranges = [
        0x2022..=0x2022,
        0x2190..=0x2199,
        0x21B5..=0x21B5,
        0x21D0..=0x21D4,
        0x23BA..=0x23BD,
        0x23CE..=0x23CE,
        0x2500..=0x259F,
        0x25A0..=0x25A1,
        0x25AA..=0x25AB,
        0x25B2..=0x25C7,
        0x25CB..=0x25CB,
        0x25CF..=0x25CF,
        0x2605..=0x2606,
        0x26A0..=0x26A0,
        0x2713..=0x2718,
        0x2801..=0x28FF,
        0xE0B0..=0xE0B3,
    ];
    for c in ranges
        .into_iter()
        .flatten()
        .map(|c| char::from_u32(c).unwrap())
    {
        assert_eq!(
            none.resolve(c, Family::Mono, Weight::REGULAR),
            GlyphSource::Symbol(c)
        );
        for size in [1.0, 8.0, 13.0, 64.0] {
            let metrics = none.cell_metrics(size);
            let image = cache.cell(&none, c, Weight::REGULAR, size, &metrics, 1, Tone::Linear);
            assert_eq!(image.coverage.len(), (image.width * image.height) as usize);
            if size >= 8.0 {
                assert!(image.coverage.iter().any(|&v| v >= 64), "{c} at {size}");
            }
        }
    }
}

#[test]
fn missing_characters_show_a_box() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let shape = cell(&fonts, &mut cache, '\u{4E2D}', 16.0);
    let metrics = fonts.cell_metrics(16.0);
    let (w, base) = (metrics.width as usize, metrics.baseline as usize);
    // An outline that stands on the baseline and is hollow.
    assert_eq!(shape.get(w / 2, base - 1), 255);
    assert_eq!(shape.get(w / 2, base - 4), 0);
    assert_eq!(shape.get(1, base - 4), 255);

    // In proportional text as well.
    let layout = layout_text(
        &fonts,
        "\u{4E2D}",
        TextStyle::new(16.0),
        &LayoutOptions::default(),
    );
    assert_eq!(layout.width(), 10.0);
    let mut canvas = Canvas::new(20, 24);
    layout.draw(&fonts, &mut cache, 2.0, 0, &mut canvas);
    assert!(canvas.data.iter().filter(|&&v| v == 255).count() > 10);
}

#[test]
fn drawing_places_glyphs_and_lines() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let mut style = TextStyle::new(13.0);
    style.underline = true;
    let layout = layout_text(&fonts, "Hi", style, &LayoutOptions::default());
    let mut canvas = Canvas::new(40, 30);
    layout.draw(&fonts, &mut cache, 3.0, 5, &mut canvas);
    let baseline = 5 + layout.baseline() as usize;
    // Capitals stand on the baseline and reach nine rows up.
    let inked = |y: usize| (0..40).any(|x| canvas.get(x, y) > 0);
    assert!(inked(baseline - 1) && inked(baseline - 9));
    assert!(!inked(baseline) && !inked(baseline - 11));
    // The underline is one solid row below.
    let d = layout.decorations()[0];
    let y = (5 + d.y) as usize;
    assert!(y > baseline);
    assert!((0..d.width).all(|x| canvas.get(3 + x as usize, y) == 255));

    // Drawing outside the target is left to the target and must not fail.
    layout.draw(&fonts, &mut cache, -500.0, -500, &mut canvas);
    layout.draw(&fonts, &mut cache, f32::MAX, i32::MAX, &mut canvas);
    layout.draw(&fonts, &mut cache, f32::NAN, i32::MIN, &mut canvas);
}

#[test]
fn decomposed_accents_look_like_precomposed_ones() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let mut draw = |text| {
        let layout = layout_text(
            &fonts,
            text,
            TextStyle::new(64.0),
            &LayoutOptions::default(),
        );
        let mut canvas = Canvas::new(64, 90);
        layout.draw_with(&fonts, &mut cache, 8.0, 4, Some(Tone::Linear), &mut canvas);
        canvas.data
    };
    let (whole, parts) = (draw("é"), draw("e\u{301}"));
    let ink: u32 = whole.iter().map(|&v| u32::from(v)).sum();
    let difference: u32 = whole
        .iter()
        .zip(&parts)
        .map(|(&a, &b)| u32::from(a.abs_diff(b)))
        .sum();
    // The accent may land an eighth of a pixel apart.
    assert!(difference * 20 < ink, "{difference} of {ink}");
}

#[test]
fn huge_and_tiny_sizes() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let source = fonts.resolve('W', Family::Sans, Weight::REGULAR);
    for size in [0.0, 0.5, 1.0, 3.0, 200.0, 512.0, 1e9, f32::NAN, -1.0] {
        let image = cache.glyph(&fonts, source, size, 7, Tone::DarkOnLight);
        assert_eq!(image.coverage.len(), (image.width * image.height) as usize);
        assert!(image.width <= 2048 && image.height <= 2048, "{size}");
    }
}

/// Rows (or columns) of an image that hold ink, counted as separate runs.
fn runs(image: &GlyphImage, rows: bool) -> usize {
    let (outer, inner) = if rows {
        (image.height, image.width)
    } else {
        (image.width, image.height)
    };
    let inked: Vec<bool> = (0..outer)
        .map(|a| {
            (0..inner).any(|b| {
                let (x, y) = if rows { (b, a) } else { (a, b) };
                image.get(x, y) >= 110
            })
        })
        .collect();
    inked
        .iter()
        .enumerate()
        .filter(|&(i, &ink)| ink && (i == 0 || !inked[i - 1]))
        .count()
}

/// The dot of an i and the accent of a letter must not fuse with it, and the
/// two dots of a diaeresis or a quotation mark must stay two.
#[test]
fn separate_parts_stay_separate_at_text_sizes() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    for (family, weight) in [
        (Family::Sans, Weight::REGULAR),
        (Family::Sans, Weight::MEDIUM),
        (Family::Sans, Weight::SEMIBOLD),
        (Family::Mono, Weight::REGULAR),
        (Family::Mono, Weight::SEMIBOLD),
    ] {
        for size in [11.0, 13.0, 14.0, 15.0, 16.0, 20.0, 28.0] {
            let mut image = |c: char| {
                let source = fonts.resolve(c, family, weight);
                cache.glyph(&fonts, source, size, 0, Tone::DarkOnLight)
            };
            for c in "ij!?:;=äöüïëéàèîôûñõÄÖÜÉÈÀÎÔÑÕÅåšžčŠŽČ".chars()
            {
                let n = runs(&image(c), true);
                assert!(n >= 2, "{c} is one blob at {size} {family:?} {weight:?}");
            }
            for c in ['\u{a8}', '"'] {
                let n = runs(&image(c), false);
                assert!(n >= 2, "{c} is one blob at {size} {family:?} {weight:?}");
            }
        }
    }
}

#[test]
fn geometric_shapes_keep_clear_of_their_neighbours() {
    let none = FontSet::new();
    let mut cache = GlyphCache::default();
    for size in [13.0, 16.0, 24.0] {
        let cell = none.cell_metrics(size);
        for c in "←→●○■□▪▫▲▼▶◀◆◇".chars() {
            let image = cache.cell(&none, c, Weight::REGULAR, size, &cell, 1, Tone::Linear);
            let last = image.width - 1;
            for y in 0..image.height {
                assert!(
                    image.get(0, y) < 40 && image.get(last, y) < 40,
                    "{c} {size}"
                );
            }
        }
    }
}

#[test]
fn joiners_and_spaces_draw_nothing_in_a_cell() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    let cell = fonts.cell_metrics(13.0);
    for c in [
        ' ', '\0', '\u{a0}', '\u{2003}', '\u{3000}', '\u{200B}', '\u{200D}', '\u{FE0F}',
        '\u{FEFF}', '\u{2028}', '\r',
    ] {
        let image = cache.cell(&fonts, c, Weight::REGULAR, 13.0, &cell, 1, Tone::Linear);
        assert_eq!(image.width, 0, "{c:?}");
    }
}

/// Plex Mono has no Greek, and the Sans glyphs that stand in are often wider
/// than a column.
#[test]
fn wide_fallback_glyphs_are_fitted_into_the_cell() {
    let fonts = fonts();
    let mut cache = GlyphCache::default();
    for size in [13.0, 16.0, 24.0] {
        let cell = fonts.cell_metrics(size);
        for c in "ΜΩΦΨ⸻".chars() {
            let image = cache.cell(&fonts, c, Weight::REGULAR, size, &cell, 1, Tone::Linear);
            assert!(image.width > 0, "{c}");
            assert!(image.left >= -1, "{c} {size} left {}", image.left);
            let right = image.left + image.width as i32;
            assert!(right <= cell.width as i32 + 1, "{c} {size} right {right}");
        }
    }
}

#[test]
fn adding_a_font_empties_the_cache() {
    let mut fonts = FontSet::new();
    let mut cache = GlyphCache::default();
    let before = cache.glyph(&fonts, GlyphSource::Missing, 20.0, 0, Tone::Linear);
    fonts.add(Family::Mono, MONO).unwrap();
    let after = cache.glyph(&fonts, GlyphSource::Missing, 20.0, 0, Tone::Linear);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.misses(), 2);
    assert_eq!(before.width, after.width);
}
