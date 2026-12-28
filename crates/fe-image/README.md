# fe-image

Image file formats for the viewer, the paint program, wallpapers and screenshots. `no_std` with `alloc`,
no `unsafe`, deflate from `miniz_oxide`.

## Usage

```rust
use fe_image::{Limits, PngCompression};

// Format by content. `truncated` says that the file was incomplete.
let decoded = fe_image::decode(&bytes, &Limits::default())?;
let picture = decoded.image; // width, height, premultiplied 0xAARRGGBB

// Animations, or any still picture as a single frame.
let animation = fe_image::decode_animation(&bytes, &Limits::default())?;

// Screenshots and saving.
let file = fe_image::encode_png(&picture, PngCompression::Fast)?;
```

`probe` returns format and size without decoding. `GifDecoder` plays long animations frame by frame.

## Formats

| format | reads | writes |
|---|---|---|
| PNG | all colour types and depths, palettes, tRNS, Adam7 | 8 bit RGB and RGBA |
| JPEG | baseline, extended and progressive Huffman, grey, YCbCr, RGB, CMYK, YCCK, all sampling factors, restart markers, EXIF orientation | baseline, grey or YCbCr |
| GIF | all frames, disposal, transparency, interlacing, loop count | no |
| BMP | 1, 4, 8, 16, 24, 32 bit, RLE4, RLE8, bit fields, top down, OS/2 core header | 24 bit |
| QOI | yes | yes |
| PNM | P2, P3, P5, P6 up to 16 bit | no |

## Behaviour

- A cut off file gives the pixels it holds with `truncated` set. Missing pixels are transparent. If nothing of
  the picture is there, the result is `Error::Truncated`. A cut progressive JPEG usually shows the whole picture
  in lower quality.
- A file that breaks the rules of its format gives `Error::Damaged`. JPEG, BMP, QOI and PNM carry no checksums,
  so damage that stays within the rules changes pixels without an error.
- `Limits` is checked before anything is allocated. The default is 16384 pixels per side, 64 megapixels and
  512 MiB per decode.
- JPEG and BMP have no alpha. Their encoders lay the image over white.

## Limits of the implementation

- No arithmetic coded, lossless, hierarchical or 12 bit JPEG, and no JPEG whose height comes in a DNL marker.
- PNG gamma and colour profiles are ignored, APNG shows its still picture. JPEG and BMP colour profiles are
  ignored too.
- No scaled decoding for thumbnails.
- A PNM text file whose last number is not followed by white space counts as truncated, since digits could
  be missing.

## Tests

`cargo test -p fe-image`. The comparisons in `tests/tools.rs` use Python with PIL, ImageMagick, `cjpeg` and
`djpeg` when they are installed and are skipped otherwise. Speed:
`cargo test --release -p fe-image --test speed -- --nocapture`.
