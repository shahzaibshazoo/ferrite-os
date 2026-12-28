# fe-gfx

2D drawing on memory surfaces for a machine without a GPU. All drawing of the
system goes through this crate. It is `no_std` with `alloc`, uses no
architecture intrinsics and builds for both bare metal targets.

## Example

```rust
use fe_gfx::{Color, Path, Rect, Shadow, ShadowCache, Stroke, Surface};

let mut screen = Surface::new(640, 480);
let mut cache = ShadowCache::new();
let mut canvas = screen.canvas();
canvas.scale(1.25);
canvas.clear(Color::hex(0xD5DBE1));

let window = Rect::new(20, 20, 300, 200);
let shadow = Shadow::new(Color::rgba(0, 0, 0, 90), 0.0, 8.0, 24.0, 0.0);
canvas.shadow(window, 10.0, &shadow, &mut cache);
canvas.fill_round_rect(window, 10.0, Color::hex(0xF7F9FB));
canvas.stroke_round_rect(window, 10.0, 1.0, Color::hex(0xCCD4DC));

let icon = Path::from_svg("M10.5 4a6.5 6.5 0 1 1 0 13 6.5 6.5 0 0 1 0-13zM15.5 15.5L21 21").unwrap();
canvas.save();
canvas.translate(32.0, 32.0);
canvas.stroke_path(&icon, &Stroke::round(1.75), Color::hex(0x14181D));
canvas.restore();
```

## What is where

| Type | Use |
|---|---|
| `Color` | straight alpha colour, hex text, mix, lighten, darken, luminance, contrast |
| `Surface` | owned or borrowed premultiplied `0xAARRGGBB` pixels, `copy_from`, `scroll`, `blur` |
| `Image`, `Mask` | read only pixels and 8 bit coverage, `crop`, `scaled`, `rotated` |
| `Canvas` | clip, translate, scale, shapes, paths, images, masks, shadows |
| `Path`, `Stroke` | lines, curves, arcs, SVG path data, caps, joins, dashes |
| `Paint` | a `Color`, `&LinearGradient`, `&RadialGradient` or `ImagePaint` |
| `Rect`, `RectF`, `Region` | pixel and logical rectangles, damage lists |
| `ShadowCache` | blurred corner tiles, keep one for the life of the program |
| `pixel` | the blend loops, for code that handles rows itself |

## Text

`Canvas` implements `fe_font::MaskTarget`, so layouts and terminal cells from
`fe-font` draw onto it directly. Those positions are surface pixels: clip and
blend mode apply, translation and scale do not. Use `Canvas::to_device` to find
the pixel position of a logical point and render glyphs at the size times
`scale_factor()`.

## Rules worth knowing

- `Surface::stride` counts pixels. `FbInfo::stride` counts bytes, divide by 4.
- Canvas coordinates are logical. The clip (`clip_bounds`) is in surface pixels.
  Use `clip_device` for damage rectangles that are already pixels.
- Rectangles and rounded rectangles snap to whole pixels. `set_snap(false)`
  gives exact area coverage for things that move smoothly.
- Borders of shapes lie inside the shape. `line` and `stroke_path` are centred,
  so a 1 unit line on a whole coordinate covers two half pixels. Use `hline` and
  `vline` for crisp lines.
- `blit` maps one image pixel to one surface pixel at any scale. `draw_image`
  resizes to a logical rectangle. `draw_mask` is never resized.
- `shadow` leaves out the part an opaque box would hide. Draw the box after it.
- A canvas keeps work buffers and corner tiles. Make one per frame or per
  window rather than one per shape.

## Limits

- Surfaces and images are at most 16384 pixels wide and high.
- Device coordinates are limited to plus or minus 10 million.
- A single path flattens into about half a million points at most. Curves beyond
  that become straight lines.
- Shadows blur at most 128 pixels and round at most 256. `box_blur_opaque`
  has a radius of at most 127.
- Shrinking uses 8 bit weights, so beyond 256 to 1 some source pixels are not
  counted.
- Coverage is the exact area per pixel of the winding sum. Where two edges of
  one path cross inside a single pixel the value is approximate, as in other
  area rasterizers.
- Blending works on sRGB values without gamma correction.
- There are no rotated or skewed transforms. Images turn in quarter turns only.

## Examples

```text
cargo run -p fe-gfx --example gallery            # PNG files in $CARGO_TARGET_DIR/tmp
cargo run --release -p fe-gfx --example bench    # megapixels per second
```
