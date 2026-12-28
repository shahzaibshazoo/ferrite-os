# fe-font

TrueType fonts, a glyph cache and text layout. `no_std` with `alloc`, depends only on `libm`.

## Use

```rust
use fe_font::*;

let mut fonts = FontSet::new();
fonts.add(Family::Sans, regular_bytes)?;      // weight is read from the file
fonts.add(Family::Sans, semibold_bytes)?;
fonts.add(Family::Mono, mono_bytes)?;
let mut cache = GlyphCache::default();        // 2 MiB of images

// A label cut to 200 pixels.
let options = LayoutOptions { max_width: Some(200.0), ellipsis: Ellipsis::End, ..Default::default() };
let label = layout_text(&fonts, "A long window title", TextStyle::new(13.0).color(text), &options);
label.draw(&fonts, &mut cache, x, y, &mut target);   // (x, y) is the top left corner

// Cursor positions are byte offsets.
let caret = label.caret(index);
let index = label.hit_test(mouse_x, mouse_y);

// A terminal.
let cell = fonts.cell_metrics(13.0);
let style = CellStyle { weight: Weight::REGULAR, size: 13.0, color, span: 1 };
cache.draw_cell(&fonts, ch, style, &cell, column * cell.width as i32, row * cell.height as i32, &mut target);
```

`target` is anything that implements `MaskTarget`: it blends a colour through an 8 bit mask and clips.

## Behaviour

* Sizes are em sizes in pixels, clamped to 1..512. Coordinates are pixels: apply the display scale to sizes and
  positions before calling.
* Advances are never hinted, so line breaks are the same at every scale. Glyphs are placed in quarter pixels.
* Vertically, baseline, x height, capital height, ascender and descender are aligned to whole pixels, and up to 40
  pixels horizontal strokes are moved onto whole rows.
* Parts that are separate in the design stay separate: an empty row remains between the dot and stem of an i or an
  accent and its letter (up to 40 pixels), and an empty column between the dots of a diaeresis (up to 24 pixels).
* Coverage is corrected for dark or light text, chosen from the colour. See `TextGamma` and `Tone`.
* Characters no font has are drawn from geometry when they are box drawing, blocks, braille, arrows, common shapes
  or marks, and as a hollow box otherwise. In `cell`, box drawing and blocks are always drawn from geometry, spaces,
  joiners and variation selectors draw nothing, and a fallback glyph wider than its columns is squeezed to fit.
* `Tone::for_color` sees only the text colour. For text whose background goes the other way, such as dim text on a
  dark theme, pass the tone to `Layout::draw_with`.
* Font files are untrusted input. Damage gives an error or a missing glyph box.

## Limits

* TrueType outlines only: no CFF, no collections, no variable font axes, no colour glyphs.
* No shaping beyond kerning and mark to base attachment: no ligatures, no `GSUB`, no right to left or complex
  scripts, no stacking of marks on marks (`mkmk`). Grapheme rules are simplified and do not cover emoji sequences or
  Hangul jamo.
* Line breaking is at spaces, after hyphens, dashes and slashes, and between ideographs. It is not full UAX 14.
* A glyph image is at most 2048 pixels on a side and 1 MiB. The worst glyph a hostile font can hold takes a few
  hundred milliseconds to draw on a laptop.
* Below 11 pixels an accent may still touch its letter. Combining marks that are separate characters are placed by
  the anchors of the font and get no extra gap.

## Specimens

```
cargo run --release -p fe-font --example specimen -- <output directory>
```

writes PNG sheets and prints rasteriser speed.
