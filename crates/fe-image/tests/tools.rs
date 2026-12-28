//! Files written by other software, compared with that software's own reading
//! of them, and our files read back by that software. Each test is skipped when
//! the software is missing.

mod common;

use common::*;
use fe_image::{
    Format, Image, JpegOptions, Limits, PngCompression, Subsampling, decode, decode_animation,
    detect, encode_bmp, encode_jpeg, encode_png, encode_qoi, probe,
};
use std::path::Path;

/// Common start of the Python scripts: a test picture and `keep`, which stores
/// PIL's reading of a file next to it.
const PRELUDE: &str = r#"
import struct, random
from PIL import Image, ImageDraw, ImageOps

def picture(mode='RGB', w=67, h=45):
    random.seed(7)
    im = Image.new('RGB', (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            n = random.randrange(6)
            px[x, y] = (min(255, x * 255 // w + n), min(255, y * 255 // h + n), (x + y) * 3 % 256)
    d = ImageDraw.Draw(im)
    d.ellipse((w // 5, h // 5, w // 2, h // 2 + 8), fill=(230, 60, 40))
    d.line((0, h - 1, w - 1, 0), fill=(10, 250, 120), width=3)
    if mode == 'RGBA':
        a = Image.new('L', (w, h))
        a.putdata([(x * 255 // w) for y in range(h) for x in range(w)])
        im.putalpha(a)
        return im
    if mode == 'LA':
        g = im.convert('L')
        return Image.merge('LA', (g, g.transpose(Image.Transpose.FLIP_LEFT_RIGHT)))
    return im.convert(mode)

def keep(name, turn=False):
    im = Image.open(name)
    if turn:
        im = ImageOps.exif_transpose(im)
    if im.mode.startswith('I'):
        im = im.point(lambda v: v * (1 / 256)).convert('L')
    im = im.convert('RGBA')
    with open(name + '.raw', 'wb') as f:
        f.write(struct.pack('<II', *im.size) + im.tobytes())
"#;

/// Decodes every file for which the script stored a reference.
fn compare_all(dir: &Path, limit: impl Fn(&str) -> (u32, f64)) -> usize {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            e.unwrap()
                .file_name()
                .to_str()?
                .strip_suffix(".raw")
                .map(String::from)
        })
        .collect();
    names.sort();
    let mut failures = Vec::new();
    for name in &names {
        let data = std::fs::read(dir.join(name)).unwrap();
        let want = load_raw(&dir.join(format!("{name}.raw")));
        let (max, mean) = limit(name);
        match decode(&data, &Limits::default()) {
            Ok(d) => {
                let info = probe(&data).unwrap();
                assert_eq!(
                    (info.width, info.height),
                    (want.width, want.height),
                    "{name}"
                );
                if (d.image.width, d.image.height) != (want.width, want.height) {
                    failures.push(format!("{name}: size {:?}", d.image));
                    continue;
                }
                let (m, a) = difference(&d.image, &want);
                if m > max || a > mean || d.truncated {
                    failures.push(format!(
                        "{name}: max {m} mean {a:.3} truncated {}",
                        d.truncated
                    ));
                }
            }
            Err(e) => failures.push(format!("{name}: {e}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    names.len()
}

#[test]
fn png_from_pil() {
    if !have_pil() {
        return;
    }
    let dir = tmp_dir("pil-png");
    let script = r#"
for mode in ['1', 'L', 'LA', 'P', 'RGB', 'RGBA']:
    for size in [(1, 1), (7, 3), (67, 45), (300, 2)]:
        name = f'{mode}-{size[0]}x{size[1]}.png'
        picture(mode, *size).save(name)
        keep(name)
for bits in [1, 2, 4, 8]:
    name = f'palette{bits}.png'
    picture('RGB').quantize(1 << bits).save(name, bits=bits)
    keep(name)
    name = f'palette{bits}-trns.png'
    picture('RGB').quantize(1 << bits).save(name, bits=bits, transparency=1)
    keep(name)
    name = f'palette{bits}-alphas.png'
    picture('RGB').quantize(1 << bits).save(name, bits=bits, transparency=bytes([0, 128][:1 << bits]))
    keep(name)
g = picture('L'); g.save('grey-key.png', transparency=g.getpixel((20, 15))); keep('grey-key.png')
c = picture('RGB'); c.save('rgb-key.png', transparency=c.getpixel((20, 15))); keep('rgb-key.png')
im = Image.new('I;16', (40, 30)); im.putdata([(i * 55) % 65536 for i in range(1200)])
im.save('grey16.png'); keep('grey16.png')
"#;
    python(&dir, &format!("{PRELUDE}{script}"));
    // PIL cuts 16 bit samples off, we round them, so one step may differ.
    let count = compare_all(&dir, |n| {
        if n == "grey16.png" {
            (1, 1.0)
        } else {
            (0, 0.0)
        }
    });
    assert!(count >= 38, "only {count} files");
}

#[test]
fn png_from_imagemagick() {
    if !have("convert") {
        return;
    }
    let dir = tmp_dir("magick-png");
    let source = photo(53, 37);
    std::fs::write(
        dir.join("opaque.png"),
        encode_png(&source, PngCompression::Fast).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("alpha.png"),
        encode_png(&translucent(53, 37), PngCompression::Fast).unwrap(),
    )
    .unwrap();
    let mut count = 0;
    // Colour type, bit depth and the input that has what the type needs.
    let types = [
        (0, 1),
        (0, 2),
        (0, 4),
        (0, 8),
        (0, 16),
        (2, 8),
        (2, 16),
        (3, 1),
        (3, 2),
        (3, 4),
        (3, 8),
        (4, 8),
        (4, 16),
        (6, 8),
        (6, 16),
    ];
    for (color, depth) in types {
        for interlace in ["none", "PNG"] {
            let input = if color >= 4 {
                "alpha.png"
            } else {
                "opaque.png"
            };
            let name = format!("c{color}d{depth}-{interlace}.png");
            let mut args = vec![input.to_string()];
            let mut push = |s: &[&str]| args.extend(s.iter().map(|s| s.to_string()));
            if color == 0 || color == 4 {
                push(&["-colorspace", "Gray"]);
            }
            if color == 3 {
                push(&["-colors", &(1 << depth).to_string()]);
            }
            if color == 0 && depth < 8 {
                push(&["+dither", "-colors", &(1 << depth).to_string()]);
            }
            push(&["-interlace", interlace]);
            push(&["-define", &format!("png:color-type={color}")]);
            push(&["-define", &format!("png:bit-depth={depth}")]);
            args.push(name.clone());
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            run(&dir, "convert", &args);
            let data = std::fs::read(dir.join(&name)).unwrap();
            // ImageMagick may choose another type than asked for. The test is
            // only meaningful when it did what we wanted.
            let got_depth = data[24];
            let got_color = data[25];
            let got = whole(&data, &name);
            let want = magick_rgba(&dir, &name, got.width, got.height);
            assert_close(&got, &want, 1, 0.6, &name);
            if (got_color, got_depth) == (color, depth) {
                count += 1;
            } else {
                eprintln!("{name}: ImageMagick wrote type {got_color} depth {got_depth}");
            }
        }
    }
    // ImageMagick writes low depth gray as 8 bit. `formats.rs` covers those.
    assert!(count >= 24, "only {count} of 30 layouts were produced");
}

#[test]
fn jpeg_from_pil() {
    if !have_pil() {
        return;
    }
    let dir = tmp_dir("pil-jpeg");
    let script = r#"
im = picture('RGB', 141, 93)
for q in [5, 50, 75, 95, 100]:
    for sub in [0, 1, 2]:
        for prog in [False, True]:
            name = f'q{q}-s{sub}-p{int(prog)}.jpg'
            im.save(name, quality=q, subsampling=sub, progressive=prog)
            keep(name)
for size in [(1, 1), (8, 8), (9, 9), (16, 16), (17, 15), (2, 40), (40, 2), (3, 3)]:
    for sub in [0, 2]:
        for prog in [False, True]:
            name = f'size{size[0]}x{size[1]}-s{sub}-p{int(prog)}.jpg'
            picture('RGB', *size).save(name, quality=90, subsampling=sub, progressive=prog)
            keep(name)
for prog in [False, True]:
    name = f'grey-p{int(prog)}.jpg'
    picture('L', 77, 51).save(name, quality=85, progressive=prog); keep(name)
    for n in [1, 3, 7]:
        name = f'restart{n}-p{int(prog)}.jpg'
        im.save(name, quality=80, subsampling=2, progressive=prog, restart_marker_blocks=n); keep(name)
    name = f'cmyk-p{int(prog)}.jpg'
    cmyk = Image.merge('CMYK', (*picture('RGB', 90, 60).split(), picture('L', 90, 60).point(lambda v: v // 3)))
    cmyk.save(name, quality=92, progressive=prog); keep(name)
    # The same data declared as YCCK in the Adobe marker.
    data = bytearray(open(name, 'rb').read())
    at = data.index(b'Adobe')
    assert data[at + 11] == 0
    data[at + 11] = 2
    open(f'ycck-p{int(prog)}.jpg', 'wb').write(data); keep(f'ycck-p{int(prog)}.jpg')
im.save('rgb.jpg', quality=90, keep_rgb=True, subsampling=0); keep('rgb.jpg')
im.save('optimized.jpg', quality=90, optimize=True); keep('optimized.jpg')
for o in range(1, 9):
    exif = Image.Exif(); exif[0x0112] = o
    name = f'orient{o}.jpg'
    picture('RGB', 48, 32).save(name, quality=95, subsampling=0, exif=exif); keep(name, turn=True)
"#;
    python(&dir, &format!("{PRELUDE}{script}"));
    // libjpeg has a different but equally good inverse transform and chroma
    // filter, and its CMYK and YCCK rounding differs.
    let count = compare_all(&dir, |n| {
        if n.starts_with("cmyk") || n.starts_with("ycck") {
            (6, 1.2)
        } else {
            (4, 0.8)
        }
    });
    assert!(count >= 80, "only {count} files");
}

/// Unusual sampling factors and scan layouts, made with the libjpeg tools.
#[test]
fn jpeg_from_cjpeg() {
    if !have("cjpeg") || !have("djpeg") {
        return;
    }
    let dir = tmp_dir("cjpeg");
    let source = photo(123, 77);
    let mut ppm = b"P6\n123 77\n255\n".to_vec();
    for &p in &source.pixels {
        ppm.extend_from_slice(&p.to_be_bytes()[1..]);
    }
    std::fs::write(dir.join("in.ppm"), ppm).unwrap();
    // Sequential with one scan per component, and a progressive script that
    // splits the spectrum and the bits differently from the default.
    std::fs::write(dir.join("separate.txt"), "0;\n1;\n2;\n").unwrap();
    std::fs::write(
        dir.join("script.txt"),
        "0,1,2: 0-0, 0, 2;\n0: 1-2, 0, 0;\n0: 3-63, 0, 2;\n1: 1-63, 0, 1;\n2: 1-63, 0, 1;\n\
         0,1,2: 0-0, 2, 1;\n0,1,2: 0-0, 1, 0;\n0: 3-63, 2, 1;\n0: 3-63, 1, 0;\n\
         1: 1-63, 1, 0;\n2: 1-63, 1, 0;\n",
    )
    .unwrap();
    let samplings = [
        "1x1", "2x1", "1x2", "2x2", "4x1", "1x4", "4x2", "2x4", "3x1", "3x2",
    ];
    let layouts: [&[&str]; 6] = [
        &[],
        &["-progressive"],
        &["-restart", "1"],
        &["-restart", "5B"],
        &["-scans", "separate.txt"],
        &["-scans", "script.txt"],
    ];
    for sampling in samplings {
        for (i, layout) in layouts.iter().enumerate() {
            let name = format!("{sampling}-{i}.jpg");
            let mut args = vec!["-quality", "90", "-sample", sampling];
            args.extend_from_slice(layout);
            args.extend_from_slice(&["-outfile", &name, "in.ppm"]);
            run(&dir, "cjpeg", &args);
            // Without the fancy filter libjpeg repeats samples, which is what
            // it does anyway for factors of 3 and 4.
            run(&dir, "djpeg", &["-outfile", "out.ppm", &name]);
            let out = std::fs::read(dir.join("out.ppm")).unwrap();
            let want = whole(&out, "djpeg output");
            let got = whole(&std::fs::read(dir.join(&name)).unwrap(), &name);
            // djpeg only interpolates factors of 2, so compare on the whole
            // for the others.
            let smooth = sampling.contains('3') || sampling.contains('4');
            let (max, mean) = if smooth { (255, 3.0) } else { (6, 0.8) };
            assert_close(&got, &want, max, mean, &name);
            assert_close(&got, &source, 255, 9.0, &name);
        }
    }
}

#[test]
fn gif_from_pil_and_imagemagick() {
    if !have_pil() || !have("convert") {
        return;
    }
    let dir = tmp_dir("gif");
    let script = r#"
def frame(i, w=40, h=30):
    im = Image.new('RGBA', (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rectangle((i * 5, i * 3, i * 5 + 14, i * 3 + 11), fill=(200, 40 * i, 90, 255))
    d.ellipse((20 - i, 5, 34 - i, 19), fill=(40, 180, 30 * i, 255))
    return im

frames = [frame(i) for i in range(5)]
for disposal in [0, 1, 2, 3]:
    frames[0].save(f'anim-d{disposal}.gif', save_all=True, append_images=frames[1:],
                   duration=[30, 40, 50, 60, 70], loop=3, disposal=disposal, optimize=False)
    opaque = [picture('RGB', 40, 30).rotate(i * 40) for i in range(4)]
    opaque[0].save(f'full-d{disposal}.gif', save_all=True, append_images=opaque[1:],
                   duration=100, disposal=disposal)
for i, size in enumerate([(1, 1), (3, 2), (64, 64), (300, 200), (17, 33)]):
    picture('RGB', *size).save(f'still{i}.gif')
picture('RGB', 70, 50).save('lace.gif', interlace=True)
picture('L', 70, 50).save('grey.gif', interlace=False)
picture('1', 70, 50).save('bilevel.gif')
"#;
    python(&dir, &format!("{PRELUDE}{script}"));
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        // PIL encodes this one as if "restore previous" on the first frame kept
        // it, and ImageMagick reads it that way. We restore an empty canvas, as
        // web browsers do. `formats.rs` checks that case exactly.
        if !name.ends_with(".gif") || name == "full-d3.gif" {
            continue;
        }
        let data = std::fs::read(dir.join(&name)).unwrap();
        let ours = decode_animation(&data, &Limits::default()).unwrap();
        assert!(!ours.truncated, "{name}");
        // ImageMagick composes the frames the way browsers do.
        run(
            &dir,
            "convert",
            &[&name, "-coalesce", "-depth", "8", "RGBA:all.raw"],
        );
        let raw = std::fs::read(dir.join("all.raw")).unwrap();
        let size = (ours.width * ours.height * 4) as usize;
        assert_eq!(raw.len(), size * ours.frames.len(), "{name}: frame count");
        for (i, (frame, want)) in ours.frames.iter().zip(raw.chunks(size)).enumerate() {
            let want = Image::from_straight_rgba(ours.width, ours.height, want).unwrap();
            assert_close(&frame.image, &want, 0, 0.0, &format!("{name} frame {i}"));
        }
        if name.starts_with("anim") {
            assert_eq!(ours.plays, Some(4), "{name}");
            let delays: Vec<u32> = ours.frames.iter().map(|f| f.delay_ms).collect();
            assert_eq!(delays, [30, 40, 50, 60, 70], "{name}");
        }
        checked += 1;
    }
    assert!(checked >= 15, "only {checked} files");
}

#[test]
fn bmp_qoi_and_pnm_from_pil() {
    if !have_pil() {
        return;
    }
    let dir = tmp_dir("pil-others");
    let script = r#"
for size in [(1, 1), (2, 3), (3, 2), (5, 5), (67, 45)]:
    for mode in ['1', 'L', 'P', 'RGB', 'RGBA']:
        name = f'{mode}-{size[0]}x{size[1]}.bmp'
        picture(mode, *size).save(name); keep(name)
    for mode in ['L', 'RGB']:
        name = f'{mode}-{size[0]}x{size[1]}.ppm'
        picture(mode, *size).save(name); keep(name)
im = Image.new('I;16', (40, 30)); im.putdata([(i * 55) % 65536 for i in range(1200)])
im.save('grey16.pgm'); keep('grey16.pgm')
"#;
    python(&dir, &format!("{PRELUDE}{script}"));
    // PIL drops the alpha channel of 32 bit bitmaps without masks, as we do.
    let count = compare_all(&dir, |n| {
        if n == "grey16.pgm" {
            (1, 1.0)
        } else {
            (0, 0.0)
        }
    });
    assert!(count >= 36, "only {count} files");
}

#[test]
fn bmp_qoi_and_pnm_from_imagemagick() {
    if !have("convert") {
        return;
    }
    let dir = tmp_dir("magick-others");
    std::fs::write(
        dir.join("in.png"),
        encode_png(&photo(61, 43), PngCompression::Fast).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("alpha.png"),
        encode_png(&translucent(61, 43), PngCompression::Fast).unwrap(),
    )
    .unwrap();
    // A few flat colours make ImageMagick choose real runs.
    run(
        &dir,
        "convert",
        &[
            "-size",
            "90x40",
            "xc:navy",
            "-fill",
            "orange",
            "-draw",
            "circle 30,20 30,3",
            "-fill",
            "white",
            "-draw",
            "rectangle 60,10 80,30",
            "flat.png",
        ],
    );
    // No ARGB4444 here: ImageMagick widens 4 bit channels by shifting, which is
    // off by up to 15. `formats.rs` checks the exact values.
    let cases: [(&str, &str, &[&str]); 13] = [
        ("in.png", "v3.bmp", &["-define", "bmp:format=bmp3"]),
        ("in.png", "v2.bmp", &["-define", "bmp:format=bmp2"]),
        ("in.png", "rgb565.bmp", &["-define", "bmp:subtype=RGB565"]),
        ("in.png", "rgb555.bmp", &["-define", "bmp:subtype=RGB555"]),
        ("alpha.png", "v4.bmp", &[]),
        (
            "flat.png",
            "rle8.bmp",
            &["-type", "Palette", "-compress", "RLE"],
        ),
        (
            "in.png",
            "bits8.bmp",
            &["-colors", "200", "-compress", "none"],
        ),
        (
            "in.png",
            "bits4.bmp",
            &["-colors", "16", "-compress", "none"],
        ),
        ("in.png", "bits1.bmp", &["-monochrome"]),
        ("alpha.png", "alpha.qoi", &[]),
        ("flat.png", "flat.qoi", &[]),
        ("in.png", "plain.ppm", &["-compress", "none"]),
        (
            "in.png",
            "plain.pgm",
            &["-colorspace", "Gray", "-compress", "none"],
        ),
    ];
    for (input, output, options) in cases {
        let mut args = vec![input];
        args.extend_from_slice(options);
        args.push(output);
        run(&dir, "convert", &args);
        let data = std::fs::read(dir.join(output)).unwrap();
        let got = whole(&data, output);
        let want = magick_rgba(&dir, output, got.width, got.height);
        assert_close(&got, &want, 1, 0.5, output);
    }
}

#[test]
fn other_software_reads_our_files() {
    if !have_pil() || !have("convert") {
        return;
    }
    let dir = tmp_dir("ours");
    let opaque = photo(131, 87);
    let alpha = translucent(131, 87);
    let gray = whole(&gray_pnm(131, 87), "gray");
    let mut files: Vec<(String, Vec<u8>, &Image)> = Vec::new();
    for (i, mode) in [
        PngCompression::Fast,
        PngCompression::Default,
        PngCompression::Best,
    ]
    .into_iter()
    .enumerate()
    {
        files.push((
            format!("o{i}.png"),
            encode_png(&opaque, mode).unwrap(),
            &opaque,
        ));
        files.push((
            format!("a{i}.png"),
            encode_png(&alpha, mode).unwrap(),
            &alpha,
        ));
    }
    files.push(("o.qoi".into(), encode_qoi(&opaque).unwrap(), &opaque));
    files.push(("a.qoi".into(), encode_qoi(&alpha).unwrap(), &alpha));
    files.push(("o.bmp".into(), encode_bmp(&opaque).unwrap(), &opaque));
    for (i, subsampling) in [
        Subsampling::Full,
        Subsampling::Horizontal,
        Subsampling::Both,
    ]
    .into_iter()
    .enumerate()
    {
        let options = JpegOptions {
            quality: 92,
            subsampling,
        };
        files.push((
            format!("j{i}.jpg"),
            encode_jpeg(&opaque, &options).unwrap(),
            &opaque,
        ));
    }
    files.push((
        "g.jpg".into(),
        encode_jpeg(&gray, &JpegOptions::default()).unwrap(),
        &gray,
    ));
    for (name, data, source) in &files {
        std::fs::write(dir.join(name), data).unwrap();
        let theirs = magick_rgba(&dir, name, source.width, source.height);
        if name.ends_with(".jpg") {
            assert_close(&theirs, source, 120, 5.0, name);
            assert_close(&whole(data, name), &theirs, 4, 0.8, name);
        } else {
            assert_close(&theirs, source, 0, 0.0, name);
        }
        // PIL must accept it without complaint as well.
        python(
            &dir,
            &format!("from PIL import Image; Image.open('{name}').load()"),
        );
    }
}

fn gray_pnm(width: u32, height: u32) -> Vec<u8> {
    let mut out = format!("P5\n{width} {height}\n255\n").into_bytes();
    for y in 0..height {
        for x in 0..width {
            out.push(((x * 3 + y * 2) % 256) as u8);
        }
    }
    assert_eq!(detect(&out), Some(Format::Pnm));
    out
}
