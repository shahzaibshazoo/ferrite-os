//! Known facts about IBM Plex, read independently with another tool.

mod common;

use common::*;
use fe_font::{Family, Font, FontError, GlyphSource, Outline, Weight};

#[test]
fn metrics() {
    let sans = font(SANS);
    let m = sans.metrics();
    assert_eq!(m.units_per_em, 1000);
    assert_eq!((m.ascender, m.descender, m.line_gap), (1025, 275, 0));
    assert_eq!((m.x_height, m.cap_height), (516, 698));
    assert_eq!((m.underline_position, m.underline_thickness), (-95, 60));
    assert_eq!((m.strikeout_position, m.strikeout_thickness), (309, 60));
    assert_eq!(m.weight, 400);
    assert!(!m.monospaced && !m.italic);
    assert_eq!(sans.glyph_count(), 1076);
    assert_eq!(sans.family_name(), "IBM Plex Sans");
    assert_eq!(sans.subfamily_name(), "Regular");

    assert_eq!(font(SANS_MEDIUM).metrics().weight, 500);
    let semibold = font(SANS_SEMIBOLD);
    assert_eq!(semibold.metrics().weight, 600);
    assert_eq!(semibold.subfamily_name(), "SemiBold");

    let mono = font(MONO);
    assert!(mono.metrics().monospaced);
    assert_eq!(mono.glyph_count(), 1207);
}

#[test]
fn characters_advances_and_bounds() {
    let sans = font(SANS);
    for (c, glyph, advance, bounds) in [
        ('A', 33, 641, Some([23, 0, 618, 698])),
        ('H', 40, 707, Some([93, 0, 614, 698])),
        ('o', 21, 560, Some([47, -12, 513, 528])),
        ('é', 283, 549, Some([47, -12, 502, 779])),
        (' ', 3, 236, None),
    ] {
        assert_eq!(sans.glyph_index(c), glyph, "{c}");
        assert_eq!(sans.advance(glyph), advance, "{c}");
        assert_eq!(sans.glyph_bounds(glyph), bounds, "{c}");
    }
    assert_eq!(sans.left_side_bearing(33), 23);
    assert_eq!(sans.glyph_index('\u{4E2D}'), 0);
    assert_eq!(sans.glyph_index('\u{1F600}'), 0);
    assert_eq!(sans.glyph_index('\u{10FFFF}'), 0);

    let mono = font(MONO);
    for c in ('!'..='~').chain(['é', '─', '→']) {
        let glyph = mono.glyph_index(c);
        assert_ne!(glyph, 0, "{c}");
        assert_eq!(mono.advance(glyph), 600, "{c}");
    }
}

#[test]
fn every_glyph_of_every_face_decodes() {
    let mut outline = Outline::new();
    for data in [SANS, SANS_MEDIUM, SANS_SEMIBOLD, MONO, MONO_SEMIBOLD] {
        let f = font(data);
        for glyph in 0..f.glyph_count() {
            f.outline(glyph, &mut outline).unwrap();
            if let Some([x0, y0, x1, y1]) = f.glyph_bounds(glyph) {
                // Control points never leave the stored bounding box.
                for p in outline.points() {
                    assert!(
                        p.x >= f32::from(x0) - 1.0
                            && p.x <= f32::from(x1) + 1.0
                            && p.y >= f32::from(y0) - 1.0
                            && p.y <= f32::from(y1) + 1.0,
                        "glyph {glyph}: {p:?} outside {x0} {y0} {x1} {y1}"
                    );
                }
            }
        }
    }
}

#[test]
fn composite_eacute_is_e_plus_acute() {
    let sans = font(SANS);
    let outline = |c: char| {
        let mut o = Outline::new();
        sans.outline(sans.glyph_index(c), &mut o).unwrap();
        o
    };
    let (e, acute, eacute) = (outline('e'), outline('\u{B4}'), outline('é'));
    assert_eq!(e.points().len(), 41);
    assert_eq!(acute.points().len(), 4);
    assert_eq!(eacute.points().len(), 45);
    assert_eq!(
        eacute.contour_count(),
        e.contour_count() + acute.contour_count()
    );
    assert_eq!(&eacute.points()[..41], e.points());
    // The font places the accent 20 units to the left.
    for (got, part) in eacute.points()[41..].iter().zip(acute.points()) {
        assert_eq!((got.x, got.y), (part.x - 20.0, part.y));
    }
}

#[test]
fn kerning_pairs() {
    let pairs = |data: &'static [u8], text: &str| {
        let f = font(data);
        let mut chars = text.chars();
        let (a, b) = (chars.next().unwrap(), chars.next().unwrap());
        f.kerning(f.glyph_index(a), f.glyph_index(b))
    };
    for (text, value) in [
        ("AV", -41),
        ("To", -65),
        ("VA", -41),
        ("LT", -70),
        ("P.", -100),
        ("r.", -80),
        ("Wa", -10),
        ("Av", -20),
        ("HH", 0),
        ("nn", 0),
    ] {
        assert_eq!(pairs(SANS, text), value, "{text}");
    }
    assert_eq!(pairs(SANS_MEDIUM, "AV"), -47);
    assert_eq!(pairs(SANS_SEMIBOLD, "AV"), -50);
    assert_eq!(pairs(SANS_SEMIBOLD, "fi"), 9);
    assert_eq!(pairs(SANS_SEMIBOLD, "To"), -65);
    assert_eq!(pairs(MONO, "AV"), 0);
    assert_eq!(pairs(MONO, "To"), 0);
}

#[test]
fn mark_anchors() {
    let sans = font(SANS);
    let offset =
        |base: char, mark: char| sans.mark_offset(sans.glyph_index(base), sans.glyph_index(mark));
    assert_eq!(offset('e', '\u{301}'), Some((279, 0)));
    assert_eq!(offset('a', '\u{308}'), Some((252, 0)));
    assert_eq!(offset('H', '\u{301}'), Some((354, 158)));
    assert_eq!(offset('e', 'e'), None);
}

#[test]
fn not_every_file_is_a_font() {
    let error = |data: &'static [u8]| Font::parse(data).err();
    assert_eq!(error(b""), Some(FontError::NotAFont));
    assert_eq!(error(b"hello, world"), Some(FontError::NotAFont));
    assert_eq!(error(b"OTTO\0\0\0\0\0\0\0\0"), Some(FontError::Unsupported));
    assert_eq!(
        error(b"ttcf\0\x01\0\0\0\0\0\0"),
        Some(FontError::Unsupported)
    );
    assert_eq!(
        error(b"\0\x01\0\0\0\0\0\0\0\0\0\0"),
        Some(FontError::MissingTable(*b"head"))
    );
    assert_eq!(
        FontError::MissingTable(*b"OS/2").to_string(),
        "the font has no OS/2 table"
    );
    // An owned buffer works as well as a borrowed one.
    assert!(Font::parse(SANS.to_vec()).is_ok());
}

#[test]
fn font_set_chooses_weights_and_falls_back() {
    let set = fonts();
    let face = |family, weight| {
        let id = set.select(family, weight).unwrap();
        let m = set.font(id).unwrap().metrics();
        (m.monospaced, m.weight)
    };
    assert_eq!(face(Family::Sans, Weight::REGULAR), (false, 400));
    assert_eq!(face(Family::Sans, Weight::MEDIUM), (false, 500));
    assert_eq!(face(Family::Sans, Weight::SEMIBOLD), (false, 600));
    assert_eq!(face(Family::Sans, Weight::BOLD), (false, 600));
    assert_eq!(face(Family::Sans, Weight(100)), (false, 400));
    assert_eq!(face(Family::Mono, Weight::MEDIUM), (true, 600));
    assert_eq!(face(Family::Mono, Weight(450)), (true, 400));

    let source = |c, family| set.resolve(c, family, Weight::REGULAR);
    let font_of = |s| match s {
        GlyphSource::Glyph { font, .. } => font,
        other => panic!("{other:?}"),
    };
    let sans = set.select(Family::Sans, Weight::REGULAR).unwrap();
    let mono = set.select(Family::Mono, Weight::REGULAR).unwrap();
    assert_eq!(font_of(source('a', Family::Sans)), sans);
    assert_eq!(font_of(source('a', Family::Mono)), mono);
    // Plex Sans has no box drawing, Plex Mono does.
    assert_eq!(font_of(source('─', Family::Sans)), mono);
    assert_eq!(source('⠋', Family::Sans), GlyphSource::Symbol('⠋'));
    assert_eq!(source('\u{4E2D}', Family::Sans), GlyphSource::Missing);

    let empty = fe_font::FontSet::new();
    assert_eq!(empty.select(Family::Sans, Weight::REGULAR), None);
    assert_eq!(
        empty.resolve('a', Family::Sans, Weight::REGULAR),
        GlyphSource::Missing
    );
}

#[test]
fn line_and_cell_metrics_are_whole_pixels() {
    let set = fonts();
    let line = set.line_metrics(Family::Sans, Weight::REGULAR, 13.0);
    assert_eq!((line.ascent, line.descent, line.line_height), (13, 4, 17));
    assert_eq!((line.x_height, line.cap_height), (7, 9));
    assert!(line.underline_thickness >= 1 && line.underline_offset >= 1);

    let cell = set.cell_metrics(13.0);
    assert_eq!((cell.width, cell.height, cell.baseline), (8, 17, 13));
    assert!(cell.underline_row + cell.line_thickness <= cell.height);
    assert!(cell.strikeout_row < cell.baseline);
    let big = set.cell_metrics(20.0);
    assert_eq!((big.width, big.height), (12, 26));

    // Nonsense sizes are tamed.
    for size in [f32::NAN, f32::INFINITY, -4.0, 0.0, 1e30] {
        let cell = set.cell_metrics(size);
        assert!((1..=1024).contains(&cell.width) && (1..=1024).contains(&cell.height));
    }
}
