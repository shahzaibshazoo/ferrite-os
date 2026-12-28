# fe-gfx, 2D drawing on memory surfaces

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-gfx`

## Task

All drawing of the system goes through this crate, on a Cortex-A72 without a GPU, so quality and speed both matter.
- Color (r, g, b, a without premultiplication, from hex text, mix, lighten, darken, luminance, contrast ratio) and premultiplied u32 pixels 0xAARRGGBB.
- Surface: owned or borrowed &mut [u32] with width, height, stride. Rect helpers in i32 and f32 (intersect, union, inset, contains, split), a small Region type that keeps a list of damaged rectangles and merges them sensibly.
- Canvas over a surface: clip stack of rectangles, translation, scale factor f32, save and restore. Fill and stroke of rectangles, rounded rectangles with separate corner radii, circles, ellipses, lines. Path with move, line, quadratic, cubic, arc, close, SVG path data parser (all commands), fill with nonzero and even-odd rules, stroke with width, caps and joins, dash pattern. Exact area coverage anti-aliasing, no visible steps on shallow angles.
- Paints: solid, linear and radial gradient with stops, image. Blend modes source-over and copy.
- Images: blit, blit with opacity, scaled drawing with good quality in both directions (box filter when shrinking, bilinear when growing), rotation by 90 degree steps. draw_mask for 8 bit coverage in a colour, used for text, with clipping at every edge.
- Soft shadows of rounded rectangles with radius, spread, offset and colour, fast enough to use for windows (nine-patch cache), and an opaque box blur for small images.
- Inner loops written so that the compiler vectorises them (chunks_exact, no bounds checks inside), no architecture intrinsics. Avoid per pixel division.
Every function must be safe with negative, huge and NaN coordinates and zero sized surfaces. No overflow panics.
Tests: pixel exact results for simple cases, coverage sums for paths, clipping equals drawing everything and cropping, random input never panics. An example "gallery" writes PNG files (use fe-image if it is ready, otherwise a tiny stored-deflate PNG writer in the example) that you open and judge critically. An example "bench" prints megapixels per second for fill, blend, blit, scaled blit, rounded rectangle and shadow.

## Notes for users of this module

Surface: new, try_new, from_vec, borrowed(&mut [u32], w, h, stride_in_pixels) -> Option, canvas(), image(), row/row_mut, copy_from(&Image, area, x, y), scroll(area, dx, dy), blur(area, radius, passes). Image::new(&[u32], w, h, stride): crop, scaled, rotated. Mask::new(&[u8], w, h, stride).

Canvas: save, restore, translate, scale(factor), clip_rect (logical), clip_device (pixels), set_blend, set_snap, to_device. fill_rect, fill_round_rect(rect, radii, paint), stroke_rect(rect, width, paint), stroke_round_rect(rect, radii, width, paint), fill_circle, stroke_circle, fill_ellipse, stroke_ellipse, line, hline, vline, edge_line(rect, Side, color), fill_path(&Path, FillRule, paint), stroke_path(&Path, &Stroke, paint), shadow(rect, radii, &Shadow, &mut ShadowCache), blit, blit_opacity, blit_rotated, draw_image(&Image, dst), draw_mask, draw_mask_device. Rect arguments accept Rect or RectF. Paint accepts Color, &LinearGradient, &RadialGradient, ImagePaint.

Shadow::new(color, dx, dy, blur, spread). Path::from_svg(str). Stroke::round(1.75) for icons. Region: add, rects, take, clip.

Pitfalls:
FbInfo.stride is bytes, Surface stride is pixels.
Pixels are premultiplied. Color is straight alpha, use premultiplied().
Canvas implements fe_font::MaskTarget in surface pixels: no translation or scale, clip applies. Scale glyph sizes yourself.
blit and draw_mask never resize, draw_image does.
Shape borders lie inside the shape. line and stroke_path are centred.
Use edge_line for separators, hline at right-1 leaves gaps at scale 1.25.
Draw the box after its shadow, the covered middle is not painted. Keep one ShadowCache per program.
Reuse a Canvas within a frame, it holds buffers and corner tiles.
Scaled drawing is the slowest operation: cache scaled wallpapers in a Surface.

## Known gaps

* Never executed on AArch64, neither QEMU nor the board. Both targets were only compiled.
* Speed on the Cortex-A72 is unmeasured. Benchmarks are from the x86_64 laptop and vary with its load.
* Vectorisation was checked in library assembly with LTO off, not in a final thin-LTO Pi binary.
* No compositor or toolkit uses the crate yet. The fe-font connection is tested with a synthetic mask only, not with real glyphs.
* The gallery uses its own PNG writer because fe-image was still an empty stub. Text in it is drawn as grey bars.
* Not provided: rotation or skew transforms, clipping to a path or rounded shape, gamma correct blending, blend modes other than source-over and copy.
* Allocation failure is only reported by Surface::try_new (Surface::new returns an empty surface). Rasterizer, resampler and shadow buffers use ordinary allocation and abort when memory runs out.
* Coverage is approximate where edges of one path cross inside a single pixel. Shrinking beyond 256 to 1 skips source pixels.

## Found in review and still open

* major, .cargo/config.toml, target aarch64-unknown-none (not owned by this module): The target's default +strict-align cripples the pixel loops of every user program, the compositor included. Instruction counts from a thin-LTO bare metal probe in QEMU, strict versus -strict-align: opaque fill 2.26M vs 0.54M, opaque blit 4.32M vs 0.66M, rounded rectangle 2.28M vs 0.59M, gradient 13.9M vs 9.4M, icons 14.0M vs 8.1M. These are instruction counts, not times. The author checked vectorisation with LTO off, which does not show this. Suggested fix: add ,-strict-align to the target-feature flag of aarch64-unknown-none. This needs SCTLR_EL1.A = 0 and frame buffer and shared memory mapped as Normal memory, not Device memory, or unaligned accesses fault. I did not edit the file.

## Remarks of the review

* Integrator: decide on -strict-align for aarch64-unknown-none in .cargo/config.toml (see the first finding).
* Never run on the real board. The AArch64 run used QEMU virt with an identity-mapped cached memory, and speed on the Cortex-A72 is still unmeasured. The softfloat target was only compiled.
* Copies go through the precompiled memcpy of compiler_builtins: copy_from of 640x360 to an unevenly aligned position took about 11 instructions per pixel with either flag setting. Merging opaque runs in blend_row made things worse, so I reverted it.
* Still scalar and comparatively heavy on AArch64: scaled drawing (40 to 47M instructions for a 1280x720 enlargement) and box blur (about 9 to 10M for 320x180, radius 8, 3 passes).
* A very wide stroke on a path with very many points is still slow (edges times lines). Only the flattened curve count is bounded.
* Allocations in the rasterizer, resampler, shadow tiles and blur abort when memory runs out. Only Surface::try_new reports it.
* Not provided: rotation or skew, clipping to a path or rounded shape, gamma correct blending, other blend modes. Coverage is approximate where edges cross inside one pixel.
