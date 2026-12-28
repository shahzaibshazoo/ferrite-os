//! Draws test pictures and saves them as PNG files.
//!
//! `cargo run -p fe-gfx --example gallery -- [directory]`
//!
//! The text comes from `fe-font` and IBM Plex, the way applications draw it.

use fe_font::{Family, FontSet, GlyphCache, LayoutOptions, TextStyle, Weight, layout_text};

use fe_gfx::{
    Canvas, Cap, Color, FillRule, Image, ImagePaint, Join, LinearGradient, Mask, Path,
    RadialGradient, Radii, Rect, RectF, Rotation, Shadow, ShadowCache, Side, Stroke, Surface,
};
use std::io::Write;

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend(kind);
    out.extend(data);
    out.extend(crc32(&out[start..]).to_be_bytes());
}

/// An uncompressed RGB PNG, enough to look at.
fn save(s: &Surface<'_>, path: &std::path::Path) -> std::io::Result<()> {
    let mut raw = Vec::new();
    for y in 0..s.height() {
        raw.push(0);
        for &p in s.row(y) {
            let c = Color::from_premultiplied(p).over(Color::WHITE);
            raw.extend([c.r, c.g, c.b]);
        }
    }
    let mut zlib = vec![0x78, 0x01];
    let blocks = raw.chunks(65535).count();
    for (i, block) in raw.chunks(65535).enumerate() {
        zlib.push(u8::from(i + 1 == blocks));
        let n = block.len() as u16;
        zlib.extend(n.to_le_bytes());
        zlib.extend((!n).to_le_bytes());
        zlib.extend(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &v in &raw {
        a = (a + u32::from(v)) % 65521;
        b = (b + a) % 65521;
    }
    zlib.extend((b << 16 | a).to_be_bytes());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend((s.width() as u32).to_be_bytes());
    header.extend((s.height() as u32).to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    std::fs::File::create(path)?.write_all(&png)
}

/// Enlarges a part of a picture without smoothing, to judge edges.
fn zoom(s: &Surface<'_>, area: Rect, factor: i32) -> Surface<'static> {
    let mut out = Surface::new(area.w * factor, area.h * factor);
    for y in 0..out.height() {
        for x in 0..out.width() {
            let p = s.get(area.x + x / factor, area.y + y / factor);
            out.set(x, y, p.unwrap_or(0));
        }
    }
    out
}

const TEXT: Color = Color::hex(0x14181D);
const TEXT2: Color = Color::hex(0x4D5966);
const LINE: Color = Color::hex(0xCCD4DC);
const SURFACE: Color = Color::hex(0xF7F9FB);
const SURFACE2: Color = Color::hex(0xECF0F4);
const SURFACE3: Color = Color::hex(0xE0E6EC);
const DESKTOP: Color = Color::hex(0xD5DBE1);
const ACCENT: Color = Color::hex(0x0B7358);
const SOFT: Color = Color::hex(0xD6ECE4);
const COPPER: Color = Color::hex(0xB4532A);
const DANGER: Color = Color::hex(0xB4232A);
const INFO: Color = Color::hex(0x1F5FA8);

fn shapes() -> Surface<'static> {
    let mut s = Surface::new(640, 400);
    let mut c = s.canvas();
    c.clear(SURFACE);
    for (i, r) in [0.0, 2.0, 6.0, 10.0, 15.0, 30.0].into_iter().enumerate() {
        let x = 20 + i as i32 * 100;
        c.fill_round_rect(Rect::new(x, 20, 80, 30), r, ACCENT);
        c.stroke_round_rect(Rect::new(x, 60, 80, 30), r, 1.0, TEXT2);
        c.stroke_round_rect(Rect::new(x, 100, 80, 30), r, 2.0, ACCENT);
    }
    c.fill_round_rect(Rect::new(20, 145, 120, 60), Radii::top(12.0), SURFACE3);
    c.fill_round_rect(
        Rect::new(160, 145, 120, 60),
        Radii::new(30.0, 0.0, 30.0, 0.0),
        COPPER,
    );
    c.stroke_round_rect(Rect::new(300, 145, 120, 60), Radii::bottom(20.0), 4.0, INFO);
    // Radio buttons, spinner rings and small dots.
    for i in 0..6 {
        let x = 450.0 + i as f32 * 30.0;
        let r = 3.0 + i as f32 * 1.5;
        c.fill_circle(x, 160.0, r, TEXT);
        c.stroke_circle(x, 190.0, r + 2.0, 1.0, TEXT2);
    }
    c.fill_ellipse(100.0, 270.0, 80.0, 35.0, INFO);
    c.stroke_ellipse(100.0, 270.0, 90.0, 45.0, 2.0, TEXT2);
    // Overlapping translucent discs.
    for (x, y, color) in [
        (240.0, 250.0, ACCENT),
        (290.0, 250.0, COPPER),
        (265.0, 290.0, INFO),
    ] {
        c.fill_circle(x, y, 40.0, color.with_alpha(150));
    }
    // Thick ring with a diagonal wire, the idea of the logo.
    c.save();
    c.translate(420.0, 280.0);
    let mut ring = Path::new();
    ring.arc_to(0.0, 0.0, 0.0, false, false, 0.0, 0.0);
    ring.clear();
    ring.ellipse(0.0, 0.0, 70.0, 48.0);
    c.stroke_path(&ring, &Stroke::new(26.0), TEXT);
    c.line(-90.0, 75.0, 90.0, -75.0, 7.0, COPPER);
    c.restore();
    // Hairlines at a fractional scale stay crisp.
    c.save();
    c.translate(520.0, 240.0);
    c.scale(1.25);
    for i in 0..6 {
        c.hline(0.0, i as f32 * 10.0, 80.0, TEXT2);
        c.fill_round_rect(Rect::new(0, 62 + i * 9, 80, 7), 3.5, ACCENT);
    }
    c.restore();
    c.set_snap(false);
    for i in 0..10 {
        c.fill_rect(RectF::new(20.0 + i as f32 * 14.3, 350.0, 7.0, 30.0), TEXT);
    }
    s
}

const ICONS: [&str; 8] = [
    // Folder
    "M3 7a2 2 0 0 1 2-2h4.5l2 2.5H19a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z",
    // Gear
    "M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6zM19.4 13l1.6 1.3-2 3.4-1.9-.7a7.6 7.6 0 0 1-2 1.2l-.4 2h-4l-.4-2a7.6 7.6 0 0 1-2-1.2l-1.9.7-2-3.4L6 13a7 7 0 0 1 0-2L4.4 9.7l2-3.4 1.9.7a7.6 7.6 0 0 1 2-1.2l.4-2h4l.4 2a7.6 7.6 0 0 1 2 1.2l1.9-.7 2 3.4L19.4 11a7 7 0 0 1 0 2z",
    // Search
    "M10.5 4a6.5 6.5 0 1 1 0 13 6.5 6.5 0 0 1 0-13zM15.5 15.5L21 21",
    // Terminal
    "M3 5h18v14H3zM7 9l3 3-3 3M12.5 15H17",
    // Heart
    "M12 20C7 16.5 3 13.5 3 9.5a4.5 4.5 0 0 1 9-1 4.5 4.5 0 0 1 9 1c0 4-4 7-9 10.5z",
    // Wifi with dot
    "M2.5 9a14 14 0 0 1 19 0M6 12.5a9 9 0 0 1 12 0M9.5 16a4 4 0 0 1 5 0M12 19.5h.01",
    // Power
    "M12 3v9M7 6.3a8 8 0 1 0 10 0",
    // Wave
    "M2 12Q5 4 8 12T14 12T20 12M3 20c3-5 6 3 9 0s4-4 9-1",
];

fn lines() -> Surface<'static> {
    let mut s = Surface::new(640, 420);
    let mut c = s.canvas();
    c.clear(Color::WHITE);
    for (size, y) in [(16.0, 12.0), (24.0, 40.0), (48.0, 76.0)] {
        for (i, data) in ICONS.iter().enumerate() {
            let path = Path::from_svg(data).expect("icon data");
            c.save();
            c.translate(20.0 + i as f32 * 60.0, y);
            c.scale(size / 24.0);
            c.stroke_path(&path, &Stroke::round(1.75), TEXT);
            c.restore();
        }
    }
    // Shallow and steep lines.
    for i in 0..9 {
        let y = 150.0 + i as f32 * 9.0;
        c.line(20.0, y, 300.0, y + i as f32 * 1.0, 1.0, TEXT);
    }
    for i in 0..13 {
        let a = i as f32 * std::f32::consts::PI / 24.0;
        c.line(
            330.0,
            150.0,
            330.0 + 100.0 * a.cos(),
            150.0 + 100.0 * a.sin(),
            1.0,
            TEXT,
        );
    }
    let mut corner = Path::new();
    corner.move_to(0.0, 40.0);
    corner.line_to(25.0, 0.0);
    corner.line_to(50.0, 40.0);
    for (i, (join, cap)) in [
        (Join::Miter, Cap::Butt),
        (Join::Round, Cap::Round),
        (Join::Bevel, Cap::Square),
    ]
    .into_iter()
    .enumerate()
    {
        c.save();
        c.translate(460.0 + i as f32 * 60.0, 160.0);
        c.stroke_path(&corner, &Stroke::new(14.0).join(join).cap(cap), ACCENT);
        c.stroke_path(&corner, &Stroke::new(1.0), Color::WHITE);
        c.restore();
    }
    for (i, pattern) in [
        &[8.0, 4.0][..],
        &[1.0, 3.0],
        &[0.0, 7.0],
        &[12.0, 4.0, 2.0, 4.0],
    ]
    .into_iter()
    .enumerate()
    {
        let y = 225.0 + i as f32 * 10.0;
        let mut p = Path::new();
        p.move_to(450.0, y);
        p.line_to(620.0, y);
        let stroke = Stroke::new(if i == 2 { 4.0 } else { 2.0 })
            .cap(if i == 2 { Cap::Round } else { Cap::Butt })
            .dashed(pattern, 0.0);
        c.stroke_path(&p, &stroke, TEXT);
    }
    // Stars under both fill rules.
    let mut star = Path::new();
    for i in 0..5 {
        let a = -std::f32::consts::FRAC_PI_2 + i as f32 * 4.0 * std::f32::consts::PI / 5.0;
        let (x, y) = (60.0 * a.cos(), 60.0 * a.sin());
        if i == 0 {
            star.move_to(x, y);
        } else {
            star.line_to(x, y);
        }
    }
    star.close();
    for (x, rule) in [(80.0, FillRule::NonZero), (220.0, FillRule::EvenOdd)] {
        c.save();
        c.translate(x, 320.0);
        c.fill_path(&star, rule, COPPER);
        c.restore();
    }
    // Curves stroked thick, including a sharp turn.
    let curve = Path::from_svg("M300 380C360 250 380 420 420 320S480 300 440 380").expect("curve");
    c.stroke_path(&curve, &Stroke::round(18.0), SOFT);
    c.stroke_path(&curve, &Stroke::round(1.0), ACCENT);
    let tight = Path::from_svg("M500 300q60 100 10 0M560 300a12 12 0 1 0 1 0z").expect("curve");
    c.stroke_path(&tight, &Stroke::round(20.0), INFO.with_alpha(160));
    s
}

/// Fonts and glyph images for the mock screens.
struct Text {
    fonts: FontSet,
    cache: GlyphCache,
}

impl Text {
    fn new() -> Text {
        let mut fonts = FontSet::new();
        for data in [
            &include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Regular.ttf")[..],
            include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Medium.ttf"),
            include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-SemiBold.ttf"),
        ] {
            fonts.add(Family::Sans, data).expect("bundled font");
        }
        Text {
            fonts,
            cache: GlyphCache::default(),
        }
    }

    /// Draws one line in the middle of the height of `area`, from its left edge
    /// or centred in it.
    fn line(
        &mut self,
        c: &mut Canvas<'_>,
        text: &str,
        area: Rect,
        (size, weight, color): (f32, Weight, Color),
        centred: bool,
    ) {
        let scale = c.scale_factor();
        let style = TextStyle::new(size * scale)
            .weight(weight)
            .color(color.premultiplied());
        let layout = layout_text(&self.fonts, text, style, &LayoutOptions::default());
        let top = c.to_device(area.x as f32, area.y as f32);
        let spare = (area.w as f32 * scale - layout.width()).max(0.0);
        let x = top.x + if centred { spare / 2.0 } else { 0.0 };
        let y = top.y + (area.h as f32 * scale - layout.height() as f32) / 2.0;
        layout.draw(&self.fonts, &mut self.cache, x, y.round() as i32, c);
    }
}

struct Theme {
    desktop: Color,
    surface: Color,
    surface2: Color,
    surface3: Color,
    line: Color,
    text: Color,
    text2: Color,
    accent: Color,
    on_accent: Color,
    soft: Color,
}

const LIGHT: Theme = Theme {
    desktop: DESKTOP,
    surface: SURFACE,
    surface2: SURFACE2,
    surface3: SURFACE3,
    line: LINE,
    text: TEXT,
    text2: TEXT2,
    accent: ACCENT,
    on_accent: Color::WHITE,
    soft: SOFT,
};

const DARK: Theme = Theme {
    desktop: Color::hex(0x0D1014),
    surface: Color::hex(0x171B21),
    surface2: Color::hex(0x1E232B),
    surface3: Color::hex(0x29303A),
    line: Color::hex(0x333C48),
    text: Color::hex(0xEEF2F6),
    text2: Color::hex(0xA9B5C2),
    accent: Color::hex(0x3CC79A),
    on_accent: Color::hex(0x06130E),
    soft: Color::hex(0x15362C),
};

fn window(c: &mut Canvas<'_>, text: &mut Text, cache: &mut ShadowCache, t: &Theme, r: Rect) {
    let body_text = (13.0, Weight::REGULAR, t.text);
    let shadow = Shadow::new(Color::rgba(0, 0, 0, 90), 0.0, 8.0, 24.0, 0.0);
    c.shadow(r, 10.0, &shadow, cache);
    c.fill_round_rect(r, 10.0, t.surface);
    let (title, body) = r.split_top(34);
    c.fill_round_rect(title, Radii::top(10.0), t.surface2);
    c.edge_line(title, Side::Bottom, t.line);
    let caption = title.inset_edges(14, 0, 40, 0);
    text.line(
        c,
        "Settings",
        caption,
        (13.0, Weight::SEMIBOLD, t.text),
        false,
    );
    let close = (title.right() as f32 - 18.0, title.y as f32 + 17.0);
    let mut p = Path::new();
    p.move_to(close.0 - 4.0, close.1 - 4.0);
    p.line_to(close.0 + 4.0, close.1 + 4.0);
    p.move_to(close.0 + 4.0, close.1 - 4.0);
    p.line_to(close.0 - 4.0, close.1 + 4.0);
    c.stroke_path(&p, &Stroke::round(1.5), t.text2);

    let (side, main) = body.split_left(116);
    c.fill_round_rect(side, Radii::new(0.0, 0.0, 0.0, 10.0), t.surface2);
    c.edge_line(side, Side::Right, t.line);
    let pages = ["Appearance", "Display", "Keyboard", "Network", "About"];
    for (i, name) in pages.into_iter().enumerate() {
        let row = Rect::new(side.x + 6, side.y + 8 + i as i32 * 32, side.w - 13, 30);
        let weight = if i == 0 {
            c.fill_round_rect(row, 6.0, t.soft);
            c.fill_round_rect(Rect::new(row.x, row.y + 7, 3, 16), 1.5, t.accent);
            Weight::MEDIUM
        } else {
            Weight::REGULAR
        };
        text.line(
            c,
            name,
            row.inset_edges(12, 0, 0, 0),
            (13.0, weight, t.text),
            false,
        );
    }

    let x = main.x + 20;
    let wide = main.w - 40;
    let heading = Rect::new(x, main.y + 12, wide, 24);
    text.line(
        c,
        "Appearance",
        heading,
        (20.0, Weight::SEMIBOLD, t.text),
        false,
    );
    let note = Rect::new(x, main.y + 36, wide, 18);
    text.line(
        c,
        "Theme, accent and wallpaper",
        note,
        (13.0, Weight::REGULAR, t.text2),
        false,
    );
    // A focused field.
    let input = Rect::new(x, main.y + 64, wide, 30);
    c.fill_round_rect(input, 6.0, t.surface3);
    c.stroke_round_rect(input, 6.0, 1.0, t.line);
    c.stroke_round_rect(input.inset(-4), 10.0, 2.0, t.accent);
    text.line(
        c,
        "Core Light",
        input.inset_edges(10, 0, 10, 0),
        body_text,
        false,
    );
    // Switches.
    for (i, (on, name)) in [(true, "24 hour"), (false, "Motion")]
        .into_iter()
        .enumerate()
    {
        let sw = Rect::new(x + i as i32 * 108, main.y + 108, 40, 22);
        let (track, knob_x) = if on {
            (t.accent, sw.right() - 11)
        } else {
            (t.surface3, sw.x + 11)
        };
        c.fill_round_rect(sw, 11.0, track);
        let knob = if on { t.on_accent } else { t.text2 };
        c.fill_circle(knob_x as f32, sw.y as f32 + 11.0, 8.0, knob);
        let label = Rect::new(sw.right() + 8, sw.y, 60, sw.h);
        text.line(c, name, label, body_text, false);
    }
    let button = Rect::new(x, main.y + 144, 90, 30);
    c.fill_round_rect(button, 6.0, t.accent);
    text.line(
        c,
        "Apply",
        button,
        (13.0, Weight::MEDIUM, t.on_accent),
        true,
    );
    let other = button.offset(98, 0);
    c.stroke_round_rect(other, 6.0, 1.0, t.line);
    text.line(c, "Cancel", other, (13.0, Weight::MEDIUM, t.text), true);
    // A progress bar.
    let bar = Rect::new(x, main.y + 192, wide, 6);
    c.fill_round_rect(bar, 3.0, t.surface3);
    c.fill_round_rect(bar.split_left(124).0, 3.0, t.accent);
    let caption = Rect::new(x, main.y + 204, wide, 16);
    text.line(
        c,
        "Installing fonts, 3 of 5",
        caption,
        (11.0, Weight::REGULAR, t.text2),
        false,
    );
    c.stroke_round_rect(r, 10.0, 1.0, t.line);
}

fn desktop(text: &mut Text, scale: f32) -> Surface<'static> {
    let mut s = Surface::new((900.0 * scale) as i32, (400.0 * scale) as i32);
    let mut cache = ShadowCache::new();
    let mut c = s.canvas();
    c.scale(scale);
    for (i, theme) in [LIGHT, DARK].iter().enumerate() {
        c.save();
        c.translate(i as f32 * 450.0, 0.0);
        c.clip_rect(Rect::new(0, 0, 450, 400));
        c.clear(theme.desktop);
        window(&mut c, text, &mut cache, theme, Rect::new(20, 20, 370, 270));
        // A menu over the window.
        let menu = Rect::new(292, 238, 150, 108);
        let shadow = Shadow::new(Color::rgba(0, 0, 0, 80), 0.0, 4.0, 12.0, 0.0);
        c.shadow(menu, 6.0, &shadow, &mut cache);
        c.fill_round_rect(menu, 6.0, theme.surface);
        c.stroke_round_rect(menu, 6.0, 1.0, theme.line);
        for (row, name) in ["Copy", "Paste", "Move to bin"].into_iter().enumerate() {
            let r = Rect::new(menu.x + 4, menu.y + 6 + row as i32 * 32, menu.w - 8, 32);
            if row == 1 {
                c.fill_round_rect(r, 4.0, theme.surface3);
            }
            let ink = (13.0, Weight::REGULAR, theme.text);
            text.line(&mut c, name, r.inset_edges(10, 0, 10, 0), ink, false);
        }
        let bar = Rect::new(0, 356, 450, 44);
        c.fill_rect(bar, theme.surface2);
        c.edge_line(bar, Side::Top, theme.line);
        for k in 0..4 {
            let icon = Rect::new(12 + k * 40, 363, 30, 30);
            c.fill_round_rect(icon, 7.0, [ACCENT, COPPER, INFO, DANGER][k as usize]);
            // Folder, terminal, search and power on a 24 unit grid.
            let glyph = Path::from_svg(ICONS[[0, 3, 2, 6][k as usize]]).expect("icon data");
            c.save();
            c.translate(icon.x as f32 + 6.0, icon.y as f32 + 6.0);
            c.scale(18.0 / 24.0);
            c.stroke_path(&glyph, &Stroke::round(2.0), Color::WHITE);
            c.restore();
        }
        let clock = Rect::new(380, 356, 58, 44);
        let ink = (13.0, Weight::MEDIUM, theme.text);
        text.line(&mut c, "14:05", clock, ink, true);
        c.restore();
    }
    s
}

fn test_art() -> Surface<'static> {
    let mut art = Surface::new(96, 64);
    let mut c = art.canvas();
    let sky = LinearGradient::new((0.0, 0.0), (0.0, 64.0), &[(0.0, INFO), (1.0, SOFT)]);
    c.fill_rect(Rect::new(0, 0, 96, 64), &sky);
    c.fill_circle(72.0, 18.0, 10.0, Color::hex(0xE3B341));
    let hill = Path::from_svg("M0 50Q25 20 50 45T96 40V64H0z").expect("hill");
    c.fill_path(&hill, FillRule::NonZero, ACCENT);
    for i in 0..48 {
        c.vline(i as f32 * 2.0, 58.0, 6.0, TEXT);
    }
    c.stroke_rect(Rect::new(0, 0, 96, 64), 1.0, TEXT);
    art
}

fn images() -> Surface<'static> {
    let mut s = Surface::new(640, 420);
    let mut c = s.canvas();
    c.clear(SURFACE);
    let art = test_art();
    let art_image: Image<'_> = art.image();
    c.blit(&art_image, 10.0, 10.0);
    c.draw_image(&art_image, Rect::new(116, 10, 288, 192));
    c.draw_image(&art_image, Rect::new(10, 84, 48, 32));
    c.draw_image(&art_image, Rect::new(64, 84, 32, 21));
    c.draw_image(&art_image, Rect::new(10, 124, 13, 9));
    c.blit_rotated(&art_image, 414.0, 10.0, Rotation::R90);
    c.blit_rotated(&art_image, 488.0, 10.0, Rotation::R180);
    c.blit_rotated(&art_image, 488.0, 84.0, Rotation::R270);
    c.blit_opacity(&art_image, 10.0, 138.0, 110);
    c.fill_circle(
        598.0,
        132.0,
        32.0,
        ImagePaint::new(art_image, Rect::new(550, 100, 96, 64)),
    );
    let slow = LinearGradient::new(
        (10.0, 0.0),
        (630.0, 0.0),
        &[(0.0, Color::hex(0x0D1014)), (1.0, Color::hex(0x29303A))],
    );
    c.fill_rect(Rect::new(10, 212, 620, 50), &slow);
    let rainbow = LinearGradient::new(
        (10.0, 270.0),
        (300.0, 330.0),
        &[(0.0, DANGER), (0.5, Color::hex(0xE3B341)), (1.0, INFO)],
    );
    c.fill_round_rect(Rect::new(10, 270, 290, 60), 12.0, &rainbow);
    let fade = RadialGradient::new(
        (380.0, 340.0),
        70.0,
        &[(0.0, ACCENT), (1.0, ACCENT.with_alpha(0))],
    );
    c.fill_rect(Rect::new(310, 270, 140, 140), &fade);
    // A mask drawn in two colours, like a large glyph.
    let size = 48;
    let mut glyph = Surface::new(size, size);
    glyph
        .canvas()
        .stroke_circle(24.0, 24.0, 22.0, 7.0, Color::WHITE);
    let coverage: Vec<u8> = glyph.pixels().iter().map(|p| (p >> 24) as u8).collect();
    let mask = Mask::new(&coverage, size, size, size as usize).expect("mask");
    c.draw_mask(&mask, 470.0, 280.0, TEXT);
    c.draw_mask(&mask, 520.0, 280.0, COPPER);
    // A blurred and dimmed copy, as behind the lock screen.
    let small = art_image.scaled(48, 32);
    let mut soft = Surface::new(48, 32);
    soft.copy_from(&small.image(), small.bounds(), 0, 0);
    soft.blur(soft.bounds(), 3, 3);
    c.draw_image(&soft.image(), Rect::new(10, 340, 108, 72));
    c.fill_rect(Rect::new(10, 340, 108, 72), Color::rgba(0, 0, 0, 60));
    s
}

fn main() -> std::io::Result<()> {
    let dir = std::env::args_os()
        .nth(1)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let target = std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());
            std::path::PathBuf::from(target).join("tmp/fe-gfx-gallery")
        });
    std::fs::create_dir_all(&dir)?;
    let lines = lines();
    let mut text = Text::new();
    let desktop1 = desktop(&mut text, 1.0);
    let desktop125 = desktop(&mut text, 1.25);
    for (name, picture) in [
        ("shapes", shapes()),
        (
            "zoom-shapes",
            zoom(&shapes(), Rect::new(340, 230, 160, 100), 6),
        ),
        ("zoom-lines", zoom(&lines, Rect::new(0, 0, 200, 135), 6)),
        (
            "zoom-corner",
            zoom(&desktop1, Rect::new(340, 0, 70, 50), 10),
        ),
        ("lines", lines),
        ("desktop", desktop1),
        ("desktop-125", desktop125),
        ("images", images()),
    ] {
        let path = dir.join(format!("{name}.png"));
        save(&picture, &path)?;
        println!("{}", path.display());
    }
    Ok(())
}
