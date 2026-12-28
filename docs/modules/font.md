# fe-font, TrueType fonts and text layout

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-font`

## Task

Write a TrueType reader and rasteriser and a text layout engine. Fonts are IBM Plex Sans and Mono in third_party/fonts/plex.
- Parser with full bounds checking for head, hhea, hmtx, maxp, loca, glyf (simple and composite with all flags), cmap formats 4 and 12, kern, GPOS pair adjustment (formats 1 and 2, with extension lookups, enough for Plex kerning), OS/2 metrics, name. Hostile fonts never panic, loop or use unbounded memory.
- Rasteriser with exact area coverage to 8 bit masks at any pixel size, horizontal subpixel positions in quarters. Text at 11 to 15 pixels must look crisp on an ordinary screen: snap baseline, x-height and cap height to whole pixels by scaling vertically within the zones (light vertical hinting without bytecode), keep widths unhinted, and offer a gamma or contrast adjustment for light text on dark and dark text on light.
- Glyph cache with a byte limit and least recently used eviction, keyed by font, glyph, size and subpixel position.
- FontSet with families (sans, mono), weights and a fallback chain, a visible box for missing glyphs. Provide line and box drawing characters U+2500 to U+259F, arrows and common symbols that Plex Mono may lack by drawing them geometrically to fill the cell exactly, for terminals.
- Layout: measure, single line with ellipsis (end and middle), wrapping at words with fallback to characters, alignment, tabs, line height, letter spacing, runs with different colour, weight and size, underline and strike-through metrics. Hit testing from x to character index and back, by grapheme for combining marks. Results are cheap to cache.
- Drawing through a trait MaskTarget { fn mask(&mut self, x: i32, y: i32, w: u32, h: u32, stride: usize, coverage: &[u8], color: u32) } so that fe-gfx is not needed here.
Tests: known metrics of Plex, kerning of AV and To, composite glyphs such as eacute, layout widths equal the sum of advances, hit testing round trips, random bytes as a font never panic. An example renders specimens at 11, 13, 15, 20 and 28 pixels in both weights, light on dark and dark on light, to PNG. Open them, zoom by rendering enlarged crops, and improve until small text is really crisp. Print rasteriser speed in glyphs per second.

## Notes for users of this module

Setup: `FontSet::new()`, `add(Family::Sans|Mono, bytes: impl Into<Cow<'static,[u8]>>) -> Result<FontId, FontError>` (weight read from the file), `add_fallback(bytes)`. Keep one `GlyphCache::default()` (2 MiB) per FontSet.

Layout: `TextStyle::new(px).mono().weight(Weight::SEMIBOLD).color(argb_premultiplied)`, fields `letter_spacing`, `underline`, `strikethrough`. `layout_text(&fonts, text, style, &LayoutOptions)`, `layout(&fonts, &[Run{text,style}], &opts)`, `measure(&fonts, text, style) -> f32`. Options: `max_width`, `wrap: Wrap::{None,Word}`, `ellipsis: {None,End,Middle}`, `align`, `line_height`, `tab_width`, `max_lines`, `kerning`.

`Layout`: `width()`, `height()`, `baseline()`, `lines()`, `is_truncated()`, `caret(byte) -> Caret{index,x,top,height,line}`, `hit_test(x: f32, y: i32) -> byte`, `selection(range) -> Vec<(i32,i32,u32,u32)>`, `draw(&fonts, &mut cache, x: f32, top_y: i32, &mut target)`.

Target: `trait MaskTarget { fn mask(&mut self, x:i32, y:i32, w:u32, h:u32, stride:usize, coverage:&[u8], color:u32); }`. It must clip. Coordinates can be far outside.

Terminal: `fonts.cell_metrics(px)` (8x17, baseline 13 at 13 px). `cache.draw_cell(&fonts, ch, CellStyle{weight,size,color,span}, &metrics, x, y, &mut target)`. Paint background and underline yourself. Combining marks: call again for the same cell.

Metrics: `fonts.line_metrics(family, weight, px)` gives integer ascent, descent, line_height, cap_height, x_height. Centre button labels with cap_height.

Pitfalls: all units are device pixels, so apply UI scale first. Indices are byte offsets. Coverage is contrast-corrected for plain sRGB-space blending. A linear-light blender should use `draw_with(.., Some(Tone::Linear), ..)` for layouts (cells take tone from colour, so use `cache.set_gamma` with identity curves).

## Known gaps

* Not run on the Pi or in QEMU: host tests and bare metal compilation only. Speed on the Cortex-A72 is not measured and will be lower than on the laptop.
* Crispness was judged by eye from PNGs blended in sRGB space by the example. It has not been compared on a real screen, with fe-gfx blending, or against FreeType.
* No horizontal hinting (advances and quarter-pixel positions are exact), so some vertical stems spread over two columns, and at 11 to 12 px the two dots of a diaeresis nearly run together.
* No GSUB or ligatures, no right-to-left or complex scripts, no mark-to-mark stacking, no CFF, TTC or variable fonts. Only kern table version 0 format 0.
* Grapheme and line-break rules are simplified: no emoji sequences, flags or Hangul jamo, not full UAX 14.
* Box drawing tiles exactly only through the cell interface. In proportional layout the Plex Mono glyphs are used.
* The geometric double-headed double arrow is cramped in an 8 px cell. It is used only when no loaded font has the character.
* Hostile input was tested with random bytes, truncations and random table damage, not with coverage-guided fuzzing. The worst-case time of a maximal hostile glyph was not measured.

## Remarks on the contract

* MaskTarget is defined in fe-font, as the task required. fe-gfx does not currently depend on fe-font, and because of the orphan rule fe-ui cannot implement the trait directly for an fe-gfx type. Either fe-gfx adds the fe-font dependency and implements it, or fe-ui uses a newtype wrapper.
* DESIGN.md does not say where the fonts live in system.img or under what names. xtask, fe-ui and the terminal must agree, for example /usr/share/fonts/plex/<original file name> with the licence file beside them.

## Found in review and still open

* minor, crates/fe-font/src/gamma.rs Tone::for_color: The tone is guessed from the text colour alone. Core Dark text3 (#6F7C8A) is classed as dark-on-light although it sits on a dark surface, so disabled and placeholder text there is a little thinner. The colours of the two themes overlap in brightness, so no threshold fixes it. Callers can use Layout::draw_with, now noted in the README.
* minor, crates/fe-font/src/layout.rs Shaper: U+2028 and U+2029 are treated as invisible and do not break lines, and a soft hyphen gives no break opportunity.

## Remarks of the review

* Not run on the Pi or in QEMU. Speed on the Cortex-A72 is not measured. A maximal hostile glyph may take a second or more there.
* Crispness was judged from PNGs blended in sRGB by the example, not on a real screen, not through fe-gfx blending and not against FreeType.
* No horizontal hinting apart from the new dot snapping, so at quarter-pixel positions a 1 px stem can spread over two grey columns.
* Below 11 px a few accented letters can still touch their accent. Decomposed combining marks are placed by font anchors and get no extra gap.
* Geometric double arrows remain dense in an 8 px column. The missing-glyph box for CJK and emoji in proportional text is only one column wide.
* No coverage-guided fuzzing, only random bytes, damaged and truncated Plex, synthetic fonts and random layout input.
* Rasteriser and outline scratch buffers (a few MB at worst) stay allocated outside the glyph cache byte limit.
* No GSUB or ligatures, no right-to-left or complex scripts, no emoji or Hangul grapheme rules, only a simplified line breaking.
* For the integrator: DESIGN.md still does not say where the Plex fonts live in system.img and under what names. The author's other contract issue (MaskTarget for fe-gfx) is resolved, fe-gfx implements it.
* No public function was changed or removed. Behaviour changes to know about: GlyphCache::cell returns an empty image for spaces and invisible characters, and FontSet::add empties glyph caches.
