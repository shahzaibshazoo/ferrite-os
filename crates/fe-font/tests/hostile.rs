//! Random and damaged files. Nothing here may panic, hang or use a lot of
//! memory.

mod common;

use common::*;
use fe_font::{
    Family, FontSet, GlyphCache, LayoutOptions, Outline, TextStyle, Tone, Weight, layout_text,
};

#[test]
fn random_bytes_are_never_a_problem() {
    let mut random = Random(0x0123_4567_89AB_CDEF);
    for round in 0..4000 {
        let mut bytes: Vec<u8> = (0..random.below(600))
            .map(|_| random.next() as u8)
            .collect();
        // Half of them start like a font, so the directory gets parsed.
        if round % 2 == 0 && bytes.len() >= 6 {
            bytes[..6].copy_from_slice(&[0, 1, 0, 0, 0, 8]);
        }
        let mut set = FontSet::new();
        let _ = set.add(Family::Sans, bytes);
    }
}

/// Offset and length of each table of a good font.
fn tables(data: &[u8]) -> Vec<(usize, usize)> {
    let u16_at = |i: usize| usize::from(u16::from_be_bytes([data[i], data[i + 1]]));
    let u32_at = |i: usize| u16_at(i) * 65536 + u16_at(i + 2);
    (0..u16_at(4))
        .map(|t| (u32_at(12 + t * 16 + 8), u32_at(12 + t * 16 + 12)))
        .collect()
}

/// Use every part of a font that accepted the bytes.
fn exercise(bytes: Vec<u8>, random: &mut Random) -> bool {
    let mut set = FontSet::new();
    let Ok(id) = set.add(Family::Sans, bytes) else {
        return false;
    };
    let font = set.font(id).unwrap();
    let count = usize::from(font.glyph_count());
    let mut outline = Outline::new();
    for _ in 0..60 {
        let (a, b) = (
            random.below(count + 2) as u16,
            random.below(count + 2) as u16,
        );
        if font.outline(a, &mut outline).is_ok() {
            outline.for_each_segment(|_| {});
        }
        font.advance(a);
        font.left_side_bearing(a);
        font.kerning(a, b);
        font.mark_offset(a, b);
    }
    let mut cache = GlyphCache::new(1 << 16);
    let text = "AVAToy fi e\u{301}H\u{308} \u{B4}é.,\u{2026}\u{4E2D}\u{2192}";
    let layout = layout_text(&set, text, TextStyle::new(13.0), &LayoutOptions::default());
    for g in layout.glyphs() {
        cache.glyph(&set, g.source, g.size, 1, Tone::DarkOnLight);
    }
    for c in ['g', '&', '\u{C9}'] {
        let source = set.resolve(c, Family::Sans, Weight::REGULAR);
        cache.glyph(&set, source, 200.0, 0, Tone::Linear);
    }
    let metrics = set.cell_metrics(13.0);
    cache.cell(&set, 'W', Weight::REGULAR, 13.0, &metrics, 1, Tone::Linear);
    true
}

#[test]
fn damaged_copies_of_plex_are_never_a_problem() {
    let mut random = Random(0xFEED_FACE);
    let tables = tables(SANS);
    let mut accepted = 0;
    for _ in 0..700 {
        let mut bytes = SANS.to_vec();
        // Damage the start of one table, where the offsets and counts are,
        // and a few places anywhere in it.
        let (offset, len) = tables[random.below(tables.len())];
        for i in 0..1 + random.below(24) {
            let span = if i % 2 == 0 { len.min(64) } else { len };
            let at = offset + random.below(span.max(1));
            if at < bytes.len() {
                bytes[at] = match random.below(4) {
                    0 => 0,
                    1 => 0xFF,
                    2 => 0x80,
                    _ => random.next() as u8,
                };
            }
        }
        accepted += u32::from(exercise(bytes, &mut random));
    }
    // The test is only worth something if most copies get that far.
    assert!(accepted > 300, "{accepted}");
}

#[test]
fn truncated_copies_of_plex_are_never_a_problem() {
    let mut random = Random(77);
    for step in 0..400 {
        let len = SANS.len() * step / 400 + random.below(16);
        exercise(SANS[..len.min(SANS.len())].to_vec(), &mut random);
    }
}

#[test]
fn damaged_glyph_offsets_are_never_a_problem() {
    let mut random = Random(5);
    let tables = tables(SANS);
    // Scramble large parts of the outline data and its index.
    let tag_at = |tag: &[u8]| {
        (0..tables.len())
            .find(|&t| &SANS[12 + t * 16..12 + t * 16 + 4] == tag)
            .map(|t| tables[t])
            .unwrap()
    };
    for tag in [b"glyf", b"loca", b"GPOS", b"cmap", b"hmtx"] {
        let (offset, len) = tag_at(tag);
        for _ in 0..20 {
            let mut bytes = SANS.to_vec();
            for _ in 0..len / 50 {
                bytes[offset + random.below(len)] = random.next() as u8;
            }
            exercise(bytes, &mut random);
        }
    }
}
