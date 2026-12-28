//! Small fonts built byte by byte, for the parts of the format that Plex does
//! not use: every composite flag, format 4 range offsets, format 12, the
//! `kern` table, extension lookups and damaged references.

mod common;

use fe_font::{Font, FontError, Outline};

fn be16(out: &mut Vec<u8>, values: &[i32]) {
    for &v in values {
        out.extend((v as u16).to_be_bytes());
    }
}

fn be32(out: &mut Vec<u8>, values: &[u32]) {
    for &v in values {
        out.extend(v.to_be_bytes());
    }
}

fn simple(contours: &[&[(i16, i16, bool)]]) -> Vec<u8> {
    let mut g = Vec::new();
    be16(&mut g, &[contours.len() as i32, 0, 0, 0, 0]);
    let mut end = 0;
    for c in contours {
        end += c.len();
        be16(&mut g, &[end as i32 - 1]);
    }
    be16(&mut g, &[0]); // no instructions
    let points: Vec<_> = contours.iter().flat_map(|c| c.iter()).collect();
    g.extend(points.iter().map(|p| u8::from(p.2)));
    let (mut x, mut y) = (0, 0);
    for p in &points {
        be16(&mut g, &[i32::from(p.0 - x)]);
        x = p.0;
    }
    for p in &points {
        be16(&mut g, &[i32::from(p.1 - y)]);
        y = p.1;
    }
    g
}

const WORDS: i32 = 0x0001;
const XY: i32 = 0x0002;
const ROUND: i32 = 0x0004;
const SCALE: i32 = 0x0008;
const MORE: i32 = 0x0020;
const XY_SCALE: i32 = 0x0040;
const TWO_BY_TWO: i32 = 0x0080;
const INSTRUCTIONS: i32 = 0x0100;
const MY_METRICS: i32 = 0x0200;
const OVERLAP: i32 = 0x0400;
const SCALED: i32 = 0x0800;

struct Part {
    flags: i32,
    glyph: i32,
    args: (i32, i32),
    matrix: Vec<i32>,
}

fn part(flags: i32, glyph: i32, args: (i32, i32)) -> Part {
    Part {
        flags,
        glyph,
        args,
        matrix: Vec::new(),
    }
}

/// F2Dot14.
fn fixed(v: f32) -> i32 {
    (v * 16384.0) as i32
}

fn composite(parts: &[Part]) -> Vec<u8> {
    let mut g = Vec::new();
    be16(&mut g, &[-1, 0, 0, 0, 0]);
    for (i, p) in parts.iter().enumerate() {
        let more = if i + 1 < parts.len() { MORE } else { 0 };
        be16(&mut g, &[p.flags | more, p.glyph]);
        if p.flags & WORDS != 0 {
            be16(&mut g, &[p.args.0, p.args.1]);
        } else {
            g.push(p.args.0 as u8);
            g.push(p.args.1 as u8);
        }
        be16(&mut g, &p.matrix);
    }
    g
}

fn table(tag: &[u8; 4], data: Vec<u8>) -> ([u8; 4], Vec<u8>) {
    (*tag, data)
}

/// Assemble a font. Glyph `i` has advance `100 * (i + 1)`.
fn build(glyphs: &[Vec<u8>], cmap: Vec<u8>, extra: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    let n = glyphs.len();
    let mut head = vec![0; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&1u16.to_be_bytes());
    let mut hhea = vec![0; 36];
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&(n as u16).to_be_bytes());
    let mut maxp = Vec::new();
    be32(&mut maxp, &[0x0000_5000]);
    be16(&mut maxp, &[n as i32]);
    let mut hmtx = Vec::new();
    let mut loca = Vec::new();
    let mut glyf = Vec::new();
    for (i, g) in glyphs.iter().enumerate() {
        be16(&mut hmtx, &[100 * (i as i32 + 1), 0]);
        be32(&mut loca, &[glyf.len() as u32]);
        glyf.extend(g);
    }
    be32(&mut loca, &[glyf.len() as u32]);

    let mut tables = vec![
        table(b"head", head),
        table(b"hhea", hhea),
        table(b"maxp", maxp),
        table(b"hmtx", hmtx),
        table(b"loca", loca),
        table(b"glyf", glyf),
        table(b"cmap", cmap),
    ];
    tables.extend(extra);

    let mut font = Vec::new();
    be32(&mut font, &[0x0001_0000]);
    be16(&mut font, &[tables.len() as i32, 0, 0, 0]);
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        font.extend(tag);
        be32(&mut font, &[0, offset as u32, data.len() as u32]);
        offset += data.len();
    }
    for (_, data) in tables {
        font.extend(data);
    }
    font
}

/// A format 12 table mapping 'A' onwards to glyph 1 onwards, and one astral
/// character to glyph 2.
fn cmap12() -> Vec<u8> {
    let mut c = Vec::new();
    be16(&mut c, &[0, 1, 3, 10]);
    be32(&mut c, &[12]);
    be16(&mut c, &[12, 0]);
    be32(&mut c, &[16 + 2 * 12, 0, 2]);
    be32(&mut c, &[65, 70, 1]);
    be32(&mut c, &[0x1F600, 0x1F600, 2]);
    c
}

fn square() -> Vec<u8> {
    simple(&[&[
        (100, 100, true),
        (100, 200, true),
        (200, 200, true),
        (200, 100, true),
    ]])
}

fn corners(font: &Font, glyph: u16) -> Vec<(f32, f32)> {
    let mut o = Outline::new();
    font.outline(glyph, &mut o).unwrap();
    o.points().iter().map(|p| (p.x, p.y)).collect()
}

const SQUARE: [(f32, f32); 4] = [(100., 100.), (100., 200.), (200., 200.), (200., 100.)];

fn moved(f: impl Fn(f32, f32) -> (f32, f32)) -> Vec<(f32, f32)> {
    SQUARE.iter().map(|&(x, y)| f(x, y)).collect()
}

fn composites() -> Font {
    let with = |mut p: Part, matrix: &[f32]| {
        p.matrix = matrix.iter().map(|&v| fixed(v)).collect();
        p
    };
    let glyphs = vec![
        Vec::new(),
        square(),
        // 2: offset in words, with flags that need no action.
        composite(&[part(
            WORDS | XY | ROUND | INSTRUCTIONS | OVERLAP,
            1,
            (300, -50),
        )]),
        // 3: offset in signed bytes.
        composite(&[part(XY, 1, (-5, 7))]),
        // 4: uniform scale, offset not scaled.
        composite(&[with(part(WORDS | XY | SCALE, 1, (100, 0)), &[0.5])]),
        // 5: separate scales.
        composite(&[with(part(WORDS | XY | XY_SCALE, 1, (0, 0)), &[1.5, 0.5])]),
        // 6: quarter turn.
        composite(&[with(
            part(WORDS | XY | TWO_BY_TWO, 1, (0, 0)),
            &[0., 1., -1., 0.],
        )]),
        // 7: scaled offset.
        composite(&[with(
            part(WORDS | XY | SCALE | SCALED, 1, (100, 40)),
            &[0.5],
        )]),
        // 8: point matching: point 0 of the second square lands on point 2 of
        // the first.
        composite(&[part(WORDS | XY, 1, (0, 0)), part(WORDS, 1, (2, 0))]),
        // 9: takes the advance of glyph 1.
        composite(&[part(WORDS | XY | MY_METRICS, 1, (0, 0))]),
        // 10: refers to itself.
        composite(&[part(WORDS | XY, 10, (0, 0))]),
        // 11: refers to a glyph that does not exist.
        composite(&[part(WORDS | XY, 999, (0, 0))]),
        // 12: matches a point that does not exist.
        composite(&[part(WORDS | XY, 1, (0, 0)), part(WORDS, 1, (9, 0))]),
        // 13: a composite of a composite, both offsets apply.
        composite(&[with(part(WORDS | XY | SCALE, 2, (10, 10)), &[0.5])]),
    ];
    Font::parse(build(&glyphs, cmap12(), Vec::new())).unwrap()
}

#[test]
fn composite_flags() {
    let font = composites();
    assert_eq!(corners(&font, 1), SQUARE);
    assert_eq!(corners(&font, 2), moved(|x, y| (x + 300., y - 50.)));
    assert_eq!(corners(&font, 3), moved(|x, y| (x - 5., y + 7.)));
    assert_eq!(corners(&font, 4), moved(|x, y| (x * 0.5 + 100., y * 0.5)));
    assert_eq!(corners(&font, 5), moved(|x, y| (x * 1.5, y * 0.5)));
    assert_eq!(corners(&font, 6), moved(|x, y| (-y, x)));
    assert_eq!(
        corners(&font, 7),
        moved(|x, y| (x * 0.5 + 50., y * 0.5 + 20.))
    );
    let matched = corners(&font, 8);
    assert_eq!(&matched[..4], SQUARE);
    assert_eq!(&matched[4..], moved(|x, y| (x + 100., y + 100.)));
    assert_eq!(
        corners(&font, 13),
        moved(|x, y| ((x + 300.) * 0.5 + 10., (y - 50.) * 0.5 + 10.))
    );
    assert_eq!(font.advance(9), 200);
    assert_eq!(font.advance(2), 300);
}

#[test]
fn broken_composites_are_errors() {
    let font = composites();
    let mut o = Outline::new();
    assert_eq!(font.outline(10, &mut o), Err(FontError::TooComplex));
    assert!(o.points().is_empty());
    assert!(matches!(
        font.outline(11, &mut o),
        Err(FontError::Malformed(_))
    ));
    assert!(matches!(
        font.outline(12, &mut o),
        Err(FontError::Malformed(_))
    ));
    assert!(matches!(
        font.outline(500, &mut o),
        Err(FontError::Malformed(_))
    ));
}

#[test]
fn exponential_composites_stop_early() {
    // Each glyph uses the next one many times: 40 to the 7th parts in all.
    let mut glyphs = vec![Vec::new()];
    for next in 2..8 {
        let parts: Vec<Part> = (0..40).map(|_| part(WORDS | XY, next, (0, 0))).collect();
        glyphs.push(composite(&parts));
    }
    glyphs.push(square());
    let font = Font::parse(build(&glyphs, cmap12(), Vec::new())).unwrap();
    let mut o = Outline::new();
    let start = std::time::Instant::now();
    assert_eq!(font.outline(1, &mut o), Err(FontError::TooComplex));
    assert!(start.elapsed().as_millis() < 500);
}

#[test]
fn curves_and_implied_points() {
    // A contour of control points only.
    let glyphs = vec![
        Vec::new(),
        simple(&[&[
            (0, 0, false),
            (0, 100, false),
            (100, 100, false),
            (100, 0, false),
        ]]),
    ];
    let font = Font::parse(build(&glyphs, cmap12(), Vec::new())).unwrap();
    let mut o = Outline::new();
    font.outline(1, &mut o).unwrap();
    let mut curves = Vec::new();
    o.for_each_segment(|s| match s {
        fe_font::Segment::Quad(a, _, b) => curves.push((a.x, a.y, b.x, b.y)),
        other => panic!("{other:?}"),
    });
    assert_eq!(curves.len(), 4);
    assert_eq!(curves[0], (0., 50., 50., 100.));
    assert_eq!(curves[3], (50., 0., 0., 50.));
}

#[test]
fn cmap_format_12() {
    let font = composites();
    assert_eq!(font.glyph_index('A'), 1);
    assert_eq!(font.glyph_index('F'), 6);
    assert_eq!(font.glyph_index('G'), 0);
    assert_eq!(font.glyph_index('@'), 0);
    assert_eq!(font.glyph_index('\u{1F600}'), 2);
}

#[test]
fn cmap_format_4() {
    // One segment with a delta, one that goes through the glyph array, and the
    // required final segment.
    let mut c = Vec::new();
    be16(&mut c, &[0, 1, 3, 1]);
    be32(&mut c, &[12]);
    be16(&mut c, &[4, 46, 0, 6, 0, 0, 0]);
    be16(&mut c, &[67, 100, 0xFFFF]); // end codes
    be16(&mut c, &[0]);
    be16(&mut c, &[65, 98, 0xFFFF]); // start codes
    be16(&mut c, &[-64, 1, 1]); // deltas
    be16(&mut c, &[0, 4, 0]); // range offsets
    be16(&mut c, &[2, 0, 3]); // glyphs for 98, 99, 100
    let glyphs = vec![Vec::new(), square(), square(), square(), square()];
    let font = Font::parse(build(&glyphs, c, Vec::new())).unwrap();
    assert_eq!(font.glyph_index('A'), 1);
    assert_eq!(font.glyph_index('C'), 3);
    assert_eq!(font.glyph_index('D'), 0);
    assert_eq!(font.glyph_index('b'), 3); // 2 plus delta
    assert_eq!(font.glyph_index('c'), 0); // zero stays missing
    assert_eq!(font.glyph_index('d'), 4);
    assert_eq!(font.glyph_index('\u{FFFF}'), 0);
    assert_eq!(font.glyph_index('\u{1F600}'), 0);
}

fn kern_table() -> Vec<u8> {
    let mut k = Vec::new();
    be16(&mut k, &[0, 1]);
    be16(&mut k, &[0, 14 + 2 * 6, 1, 2, 0, 0, 0]);
    be16(&mut k, &[1, 2, -50]);
    be16(&mut k, &[2, 1, 30]);
    k
}

/// Pair adjustment of both formats, the first behind an extension lookup.
fn gpos_table() -> Vec<u8> {
    let mut g = Vec::new();
    be16(&mut g, &[1, 0, 10, 30, 44]);
    // Script list at 10: one script, DFLT, with a default language.
    be16(&mut g, &[1]);
    g.extend(b"DFLT");
    be16(&mut g, &[8]);
    be16(&mut g, &[4, 0]); // script table at 18
    be16(&mut g, &[0, 0xFFFF, 1, 0]); // language system at 22
    assert_eq!(g.len(), 30);
    // Feature list: one kern feature with lookup 0.
    be16(&mut g, &[1]);
    g.extend(b"kern");
    be16(&mut g, &[8]);
    be16(&mut g, &[0, 1, 0]);
    assert_eq!(g.len(), 44);
    // Lookup list with one extension lookup of two subtables.
    be16(&mut g, &[1, 4]);
    be16(&mut g, &[9, 0, 2, 10, 18]); // lookup at 48
    // Extension subtables at 58 and 66, pointing forward.
    be16(&mut g, &[1, 2]);
    be32(&mut g, &[16]); // to 74
    be16(&mut g, &[1, 2]);
    be32(&mut g, &[44]); // to 110
    assert_eq!(g.len(), 74);
    // Format 1 with x placement, x advance and a second value record.
    be16(&mut g, &[1, 12, 0x0005, 0x0004, 1, 18]);
    be16(&mut g, &[1, 1, 1]); // coverage at +12: glyph 1
    be16(&mut g, &[2]); // pair set at +18
    be16(&mut g, &[2, 7, -70, 9]);
    be16(&mut g, &[3, 7, -80, 9]);
    assert_eq!(g.len(), 110);
    // Format 2 with coverage and classes in range form.
    be16(&mut g, &[2, 24, 0x0004, 0, 34, 44, 2, 2]);
    be16(&mut g, &[0, 0]); // class 0 row
    be16(&mut g, &[0, -25]); // class 1 row
    be16(&mut g, &[2, 1, 1, 3, 0]); // coverage: glyphs 1 to 3
    be16(&mut g, &[2, 1, 2, 3, 1]); // first classes: glyphs 2 to 3 are class 1
    be16(&mut g, &[1, 3, 1, 1]); // second classes: glyph 3 is class 1
    g
}

#[test]
fn kern_table_and_extension_lookups() {
    let glyphs = || vec![Vec::new(), square(), square(), square()];

    let font = Font::parse(build(
        &glyphs(),
        cmap12(),
        vec![table(b"kern", kern_table())],
    ))
    .unwrap();
    assert_eq!(font.kerning(1, 2), -50);
    assert_eq!(font.kerning(2, 1), 30);
    assert_eq!(font.kerning(1, 1), 0);
    assert_eq!(font.kerning(9999, 1), 0);

    let both = vec![table(b"kern", kern_table()), table(b"GPOS", gpos_table())];
    let font = Font::parse(build(&glyphs(), cmap12(), both)).unwrap();
    // GPOS wins over kern, and the first subtable that applies wins.
    assert_eq!(font.kerning(1, 2), -70);
    assert_eq!(font.kerning(1, 3), -80);
    // Glyph 1 has no pair with 1 in format 1, so format 2 decides.
    assert_eq!(font.kerning(1, 1), 0);
    assert_eq!(font.kerning(2, 3), -25);
    assert_eq!(font.kerning(3, 3), -25);
    assert_eq!(font.kerning(2, 1), 0);
    assert_eq!(font.kerning(0, 3), 0);
}

#[test]
fn damaged_tables_do_not_panic() {
    let glyphs = vec![Vec::new(), square(), square(), square()];
    let extra = vec![table(b"kern", kern_table()), table(b"GPOS", gpos_table())];
    let good = build(&glyphs, cmap12(), extra);
    let mut random = common::Random(0x5EED);
    for _ in 0..30_000 {
        let mut bytes = good.clone();
        for _ in 0..1 + random.below(8) {
            let at = random.below(bytes.len());
            bytes[at] = match random.below(3) {
                0 => 0xFF,
                1 => 0,
                _ => random.next() as u8,
            };
        }
        if let Ok(font) = Font::parse(bytes) {
            let mut o = Outline::new();
            for glyph in 0..6 {
                let _ = font.outline(glyph, &mut o);
                let _ = font.advance(glyph);
                let _ = font.kerning(glyph, 3);
                let _ = font.kerning(2, glyph);
                let _ = font.mark_offset(1, glyph);
            }
            for c in ['A', 'C', '\u{1F600}', '\u{FFFF}'] {
                let _ = font.glyph_index(c);
            }
        }
    }
}

/// The most expensive glyph the limits allow: as many curves as possible, each
/// crossing the whole image.
#[test]
fn the_heaviest_glyph_is_drawn_in_bounded_time() {
    let zigzag: Vec<(i16, i16, bool)> = (0..19_999)
        .map(|i| {
            let far = |odd: bool| if odd { 1000 } else { 0 };
            (far(i % 2 == 1), far(i % 4 >= 2), i % 3 == 0)
        })
        .collect();
    let font = build(&[square(), simple(&[&zigzag])], cmap12(), Vec::new());
    let mut fonts = fe_font::FontSet::new();
    let id = fonts.add(fe_font::Family::Sans, font).unwrap();
    let mut cache = fe_font::GlyphCache::default();
    let start = std::time::Instant::now();
    let source = fe_font::GlyphSource::Glyph { font: id, glyph: 1 };
    let image = cache.glyph(&fonts, source, 512.0, 0, fe_font::Tone::Linear);
    assert_eq!((image.width, image.height), (512, 512));
    let took = start.elapsed();
    println!("heaviest glyph: {took:?}");
    assert!(took.as_secs() < 10);
}
