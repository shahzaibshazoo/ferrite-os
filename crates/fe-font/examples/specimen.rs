//! Render specimen sheets to PNG files and measure the rasteriser.
//!
//! ```text
//! cargo run --release -p fe-font --example specimen -- <output directory>
//! ```
//!
//! Without an argument the files go to the temporary directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use fe_font::{
    Align, CellStyle, Ellipsis, Family, FontSet, GlyphCache, GlyphSource, LayoutOptions,
    MaskTarget, Outline, Run, TextStyle, Tone, Weight, Wrap, layout, layout_text,
};

macro_rules! plex {
    ($name:literal) => {
        &include_bytes!(concat!("../../../third_party/fonts/plex/", $name))[..]
    };
}

/// An opaque RGB picture that blends masks the way a plain screen does.
struct Image {
    width: usize,
    height: usize,
    pixels: Vec<[u8; 3]>,
}

fn rgb(color: u32) -> [u8; 3] {
    let [_, r, g, b] = color.to_be_bytes();
    [r, g, b]
}

impl Image {
    fn new(width: usize, height: usize, color: u32) -> Image {
        Image {
            width,
            height,
            pixels: vec![rgb(color); width * height],
        }
    }

    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, color: u32) {
        for row in y..(y + h).min(self.height) {
            for col in x..(x + w).min(self.width) {
                self.pixels[row * self.width + col] = rgb(color);
            }
        }
    }

    /// Cut out a part and enlarge it without smoothing.
    fn zoom(&self, x: usize, y: usize, w: usize, h: usize, factor: usize) -> Image {
        let mut out = Image::new(w * factor, h * factor, 0xFF00_0000);
        for row in 0..h * factor {
            for col in 0..w * factor {
                let (sx, sy) = (x + col / factor, y + row / factor);
                if sx < self.width && sy < self.height {
                    out.pixels[row * out.width + col] = self.pixels[sy * self.width + sx];
                }
            }
        }
        out
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        let mut raw = Vec::with_capacity(self.height * (self.width * 3 + 1));
        for row in self.pixels.chunks_exact(self.width) {
            raw.push(0);
            raw.extend(row.iter().flatten());
        }
        // A zlib stream of stored blocks: larger files, no compressor needed.
        let mut zlib = vec![0x78, 0x01];
        let blocks = raw.chunks(0xFFFF).count();
        for (i, block) in raw.chunks(0xFFFF).enumerate() {
            zlib.push(u8::from(i + 1 == blocks));
            let len = block.len() as u16;
            zlib.extend(len.to_le_bytes());
            zlib.extend((!len).to_le_bytes());
            zlib.extend(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in &raw {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        zlib.extend((b << 16 | a).to_be_bytes());

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut header = Vec::new();
        header.extend((self.width as u32).to_be_bytes());
        header.extend((self.height as u32).to_be_bytes());
        header.extend([8, 2, 0, 0, 0]);
        for (kind, data) in [(b"IHDR", &header), (b"IDAT", &zlib), (b"IEND", &Vec::new())] {
            png.extend((data.len() as u32).to_be_bytes());
            let body: Vec<u8> = kind.iter().chain(data).copied().collect();
            png.extend(&body);
            png.extend(crc32(&body).to_be_bytes());
        }
        fs::write(path, png)
    }
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |mut crc, &byte| {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
        crc
    })
}

impl MaskTarget for Image {
    fn mask(&mut self, x: i32, y: i32, w: u32, h: u32, stride: usize, coverage: &[u8], color: u32) {
        let source = rgb(color);
        let alpha = color >> 24;
        for row in 0..h as usize {
            for col in 0..w as usize {
                let (px, py) = (x + col as i32, y + row as i32);
                if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 {
                    continue;
                }
                let cover = u32::from(coverage[row * stride + col]);
                let pixel = &mut self.pixels[py as usize * self.width + px as usize];
                let keep = 255 - alpha * cover / 255;
                for (out, src) in pixel.iter_mut().zip(source) {
                    let v = (u32::from(src) * cover + u32::from(*out) * keep + 127) / 255;
                    *out = v.min(255) as u8;
                }
            }
        }
    }
}

struct Theme {
    name: &'static str,
    surface: u32,
    text: u32,
    text2: u32,
    accent: u32,
    line: u32,
}

const LIGHT: Theme = Theme {
    name: "light",
    surface: 0xFFF7_F9FB,
    text: 0xFF14_181D,
    text2: 0xFF4D_5966,
    accent: 0xFF0B_7358,
    line: 0xFFCC_D4DC,
};

const DARK: Theme = Theme {
    name: "dark",
    surface: 0xFF17_1B21,
    text: 0xFFEE_F2F6,
    text2: 0xFFA9_B5C2,
    accent: 0xFF3C_C79A,
    line: 0xFF33_3C48,
};

const SENTENCE: &str = "Sphinx of black quartz, judge my vow. Settings were saved 12:30.";
const PANGRAM: &str = "AVAILABLE Today: WAVE, Yoke, 0123456789 (fi) {x} & é à ü";

fn specimen(fonts: &FontSet, cache: &mut GlyphCache, theme: &Theme) -> Image {
    let mut image = Image::new(660, 520, theme.surface);
    let mut y = 8;
    let mut line = |image: &mut Image, y: &mut i32, text: &str, style: TextStyle| {
        let options = LayoutOptions::default();
        let l = layout_text(fonts, text, style, &options);
        l.draw(fonts, cache, 10.0, *y, image);
        *y += l.height();
    };
    for size in [11.0, 13.0, 15.0, 20.0, 28.0] {
        for weight in [Weight::REGULAR, Weight::SEMIBOLD] {
            let style = TextStyle::new(size).weight(weight).color(theme.text);
            let text = if size < 20.0 {
                SENTENCE
            } else {
                "Hamburgefonstiv 1248"
            };
            line(&mut image, &mut y, &format!("{size} {text}"), style);
        }
        if size < 20.0 {
            let style = TextStyle::new(size).color(theme.text2);
            line(&mut image, &mut y, PANGRAM, style);
        }
        y += 4;
    }
    for size in [11.0, 13.0, 15.0] {
        let style = TextStyle::new(size).mono().color(theme.text);
        line(
            &mut image,
            &mut y,
            "fn main() { let x = a[0] != b && c >= 10; } // O0 Il1 |",
            style,
        );
    }
    image
}

fn interface(fonts: &FontSet, cache: &mut GlyphCache, theme: &Theme) -> Image {
    let mut image = Image::new(660, 470, theme.surface);
    let body = TextStyle::new(13.0).color(theme.text);

    let wrapped = "Text wraps at word boundaries and breaks a word that is too long by itself, \
                   such as supercalifragilisticexpialidocioussupercalifragilisticexpialidocious, \
                   into pieces that fit.";
    for (i, align) in [Align::Left, Align::Center, Align::Right]
        .into_iter()
        .enumerate()
    {
        let x = 10 + i * 215;
        image.fill(x, 8, 200, 1, theme.line);
        let options = LayoutOptions {
            max_width: Some(200.0),
            wrap: Wrap::Word,
            align,
            ..LayoutOptions::default()
        };
        layout_text(fonts, wrapped, body, &options).draw(fonts, cache, x as f32, 12, &mut image);
    }

    let mut y = 140;
    let path = "/home/anna/projects/ferrite/crates/fe-font/src/specimen-report.txt";
    for (ellipsis, width) in [(Ellipsis::End, 300.0), (Ellipsis::Middle, 300.0)] {
        image.fill(10 + width as usize, y as usize, 1, 17, theme.accent);
        let options = LayoutOptions {
            max_width: Some(width),
            ellipsis,
            ..LayoutOptions::default()
        };
        layout_text(fonts, path, body, &options).draw(fonts, cache, 10.0, y, &mut image);
        y += 22;
    }
    let options = LayoutOptions {
        max_width: Some(300.0),
        wrap: Wrap::Word,
        ellipsis: Ellipsis::End,
        max_lines: Some(2),
        ..LayoutOptions::default()
    };
    layout_text(fonts, wrapped, body, &options).draw(fonts, cache, 10.0, y, &mut image);

    let mut styled = body;
    styled.underline = true;
    styled.color = theme.accent;
    let mut struck = body;
    struck.strikethrough = true;
    struck.color = theme.text2;
    let runs = [
        Run {
            text: "Mixed runs: ",
            style: body,
        },
        Run {
            text: "semibold, ",
            style: body.weight(Weight::SEMIBOLD),
        },
        Run {
            text: "Large ",
            style: TextStyle::new(20.0)
                .weight(Weight::MEDIUM)
                .color(theme.text),
        },
        Run {
            text: "underlined jumpy",
            style: styled,
        },
        Run {
            text: " and ",
            style: body,
        },
        Run {
            text: "struck through",
            style: struck,
        },
    ];
    layout(fonts, &runs, &LayoutOptions::default()).draw(fonts, cache, 10.0, 232, &mut image);

    let mut spaced = TextStyle::new(11.0)
        .weight(Weight::SEMIBOLD)
        .color(theme.text2);
    spaced.letter_spacing = 1.0;
    layout_text(
        fonts,
        "LETTER SPACED CAPTION",
        spaced,
        &LayoutOptions::default(),
    )
    .draw(fonts, cache, 10.0, 266, &mut image);

    let tabs = "Name\tSize\tKind\nkernel8.img\t412 KB\tImage\n\
                e\u{301} a\u{308} n\u{303} q\u{307}\u{323} M\u{302}\tmarks\t✓ ✗ → ← ● ▲ ★ ⚠";
    let options = LayoutOptions {
        tab_width: Some(110.0),
        ..LayoutOptions::default()
    };
    layout_text(fonts, tabs, body, &options).draw(fonts, cache, 10.0, 290, &mut image);
    layout_text(
        fonts,
        "Missing: \u{4E2D}\u{6587} \u{1F600}  Arrows: ← ↑ → ↓ ↔ ↕ ⇐ ⇒ ⇔ ↵  Shapes: ■ □ ▸ ▾ ◆ ◇ ○ •",
        body,
        &LayoutOptions::default(),
    )
    .draw(fonts, cache, 10.0, 350, &mut image);
    layout_text(
        fonts,
        "Page title",
        TextStyle::new(28.0)
            .weight(Weight::SEMIBOLD)
            .color(theme.text),
        &LayoutOptions::default(),
    )
    .draw(fonts, cache, 10.0, 380, &mut image);
    image
}

fn terminal(fonts: &FontSet, cache: &mut GlyphCache, size: f32) -> Image {
    let cell = fonts.cell_metrics(size);
    let rows = [
        "┌──────────┬──────────┐ ╔══════════╦═════╗ ╭──────╮ ┏━━━━┳━━┓",
        "│ name     │ size     │ ║ double   ║     ║ │ arc  │ ┃    ┃  ┃",
        "├──────────┼──────────┤ ╠══════════╬═════╣ ╰──────╯ ┣━━━━╋━━┫",
        "└──────────┴──────────┘ ╚══════════╩═════╝  ╱╲╳     ┗━━━━┻━━┛",
        "╒═╤═╕ ╓─╥─╖ ╞═╪═╡ ╟─╫─╢ ╘═╧═╛ ╙─╨─╜  ┄┄┄ ┈┈┈ ╌╌╌ ┆┊╎",
        "┍┑┎┒┕┙┖┚ ┝┥┞┦┟┧┠┨ ┭┮┯┰┱┲┳ ╼╽╾╿ ╴╵╶╷╸╹╺╻ ┾┽╀╁╂╄╆╈╊",
        "▁▂▃▄▅▆▇█ ▉▊▋▌▍▎▏ ▀▐ ░▒▓ ▖▗▘▙▚▛▜▝▞▟ ⣿⣷⣄⠋⠙⠹ \u{E0B0}\u{E0B1}\u{E0B2}\u{E0B3}",
        "← ↑ → ↓ ⇒ ↵ ✓ ✗ ● ○ ■ □ ▲ ▼ ▶ ◀ ▸ ▾ ◆ ★ ⚠ • ⎺⎻⎼⎽ 中 ≤≥≠π",
        "$ ls -la /usr/share/fonts   # The quick brown fox 0O1lI|",
        "drwxr-xr-x  2 root root 4096 Dec 28 {[()]} <=> !@#$%^&*~`",
        "ΑΒΓΔΘΛΜΞΠΣΦΨΩ αβγδεθλμπσφψω  Äpfel für Öl, ijij !?:; ⇐⇒⇔↵✔✘",
    ];
    let width = 66 * cell.width as usize;
    let mut image = Image::new(width, rows.len() * cell.height as usize + 4, DARK.surface);
    for (row, text) in rows.iter().enumerate() {
        for (column, c) in text.chars().enumerate() {
            let style = CellStyle {
                weight: if row == 8 {
                    Weight::SEMIBOLD
                } else {
                    Weight::REGULAR
                },
                size,
                color: DARK.text,
                span: if c == '中' { 2 } else { 1 },
            };
            let x = (column as u32 * cell.width) as i32;
            let y = (row as u32 * cell.height) as i32 + 2;
            cache.draw_cell(fonts, c, style, &cell, x, y, &mut image);
        }
    }
    image
}

/// The whole alphabet at every small size, to spot shapes that hinting hurts.
fn alphabet(fonts: &FontSet, cache: &mut GlyphCache, theme: &Theme, family: Family) -> Image {
    let lines = [
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ &@$%#?!",
        "abcdefghijklmnopqrstuvwxyz 0123456789",
        "ÀÉÎÖÜÇÑßæœøåłšžđ ({[<>]}) +-=*/_~^|;:'\"",
    ];
    let mut image = Image::new(660, 640, theme.surface);
    let mut y = 4;
    for size in [11.0, 12.0, 13.0, 14.0, 15.0, 16.25, 18.0, 19.5] {
        let mut style = TextStyle::new(size).color(theme.text);
        style.family = family;
        for text in lines {
            let l = layout_text(fonts, text, style, &LayoutOptions::default());
            l.draw(fonts, cache, 6.0, y, &mut image);
            y += l.height();
        }
        y += 5;
    }
    image
}

/// Every shape drawn from geometry, which fonts normally cover in part. An
/// empty font set has no glyphs, so all of them show.
fn symbols(cache: &mut GlyphCache, sizes: &[f32]) -> Image {
    let none = FontSet::new();
    let text = "←↑→↓↔↕↖↗↘↙⇐⇑⇒⇓⇔↵⏎ •●○■□▪▫▲△▴▵▶▷▸▹►▻▼▽▾▿◀◁◂◃◄◅◆◇★☆⚠✓✔✕✖✗✘ ?";
    let mut image = Image::new(900, 100, LIGHT.surface);
    let mut y = 4;
    for &size in sizes {
        let cell = none.cell_metrics(size);
        for (column, c) in text.chars().enumerate() {
            let style = CellStyle {
                weight: Weight::REGULAR,
                size,
                color: LIGHT.text,
                span: 1,
            };
            let x = 4 + (column as u32 * cell.width) as i32;
            cache.draw_cell(&none, c, style, &cell, x, y, &mut image);
        }
        y += cell.height as i32 + 4;
    }
    image
}

/// Time how fast glyph images are made when nothing is cached.
fn speed(fonts: &FontSet) {
    let letters: Vec<GlyphSource> = ('!'..='~')
        .map(|c| fonts.resolve(c, Family::Sans, Weight::REGULAR))
        .collect();
    for size in [11.0, 13.0, 20.0, 28.0, 64.0] {
        // A cache too small for anything, so every call draws.
        let mut cache = GlyphCache::new(0);
        let start = Instant::now();
        let mut count = 0u32;
        while start.elapsed().as_millis() < 300 {
            for &source in &letters {
                let image = cache.glyph(fonts, source, size, (count % 4) as u8, Tone::DarkOnLight);
                std::hint::black_box(&image);
                count += 1;
            }
        }
        let rate = f64::from(count) / start.elapsed().as_secs_f64();
        println!("rasteriser, {size:>2} px: {rate:>9.0} glyphs per second");
    }
    let mut cache = GlyphCache::default();
    let mut outline = Outline::new();
    let font = fonts
        .font(fonts.select(Family::Sans, Weight::REGULAR).unwrap())
        .unwrap();
    let start = Instant::now();
    let mut count = 0u32;
    while start.elapsed().as_millis() < 300 {
        for glyph in 0..font.glyph_count() {
            font.outline(glyph, &mut outline).unwrap();
            std::hint::black_box(&outline);
            count += 1;
        }
    }
    println!(
        "outline decoding:  {:>9.0} glyphs per second",
        f64::from(count) / start.elapsed().as_secs_f64()
    );
    let style = TextStyle::new(13.0);
    let options = LayoutOptions::default();
    let start = Instant::now();
    let mut count = 0usize;
    while start.elapsed().as_millis() < 300 {
        let l = layout_text(fonts, SENTENCE, style, &options);
        count += l.glyphs().len();
        let mut sink = Image::new(1, 1, 0);
        l.draw(fonts, &mut cache, 0.0, 0, &mut sink);
    }
    println!(
        "layout and cached draw: {:>9.0} glyphs per second",
        count as f64 / start.elapsed().as_secs_f64()
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::env::args()
        .nth(1)
        .map_or_else(std::env::temp_dir, PathBuf::from);
    fs::create_dir_all(&directory)?;

    let mut fonts = FontSet::new();
    fonts.add(Family::Sans, plex!("IBMPlexSans-Regular.ttf"))?;
    fonts.add(Family::Sans, plex!("IBMPlexSans-Medium.ttf"))?;
    fonts.add(Family::Sans, plex!("IBMPlexSans-SemiBold.ttf"))?;
    fonts.add(Family::Mono, plex!("IBMPlexMono-Regular.ttf"))?;
    fonts.add(Family::Mono, plex!("IBMPlexMono-SemiBold.ttf"))?;
    let mut cache = GlyphCache::default();

    let save = |image: &Image, name: &str| -> io::Result<()> {
        let path = directory.join(name);
        image.save(&path)?;
        println!("wrote {}", path.display());
        Ok(())
    };
    for theme in [&LIGHT, &DARK] {
        let image = specimen(&fonts, &mut cache, theme);
        save(&image, &format!("specimen-{}.png", theme.name))?;
        save(
            &image.zoom(0, 0, 220, 130, 6),
            &format!("specimen-{}-zoom.png", theme.name),
        )?;
        let image = interface(&fonts, &mut cache, theme);
        save(&image, &format!("interface-{}.png", theme.name))?;
    }
    let image = terminal(&fonts, &mut cache, 13.0);
    save(&image, "terminal-13.png")?;
    save(&image.zoom(0, 0, 240, 138, 5), "terminal-13-zoom.png")?;
    save(&terminal(&fonts, &mut cache, 16.0), "terminal-16.png")?;
    for (family, name) in [(Family::Sans, "sans"), (Family::Mono, "mono")] {
        let image = alphabet(&fonts, &mut cache, &LIGHT, family);
        save(&image, &format!("alphabet-{name}.png"))?;
        save(
            &image.zoom(0, 0, 330, 200, 4),
            &format!("alphabet-{name}-zoom.png"),
        )?;
    }
    let image = symbols(&mut cache, &[13.0, 16.0, 24.0]);
    save(&image, "symbols.png")?;
    save(&image.zoom(0, 0, 300, 80, 5), "symbols-zoom-a.png")?;
    save(&image.zoom(280, 0, 300, 80, 5), "symbols-zoom-b.png")?;
    speed(&fonts);
    Ok(())
}
