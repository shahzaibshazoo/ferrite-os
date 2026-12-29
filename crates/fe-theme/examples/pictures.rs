//! Draws the pictures of the project page into a directory.
//!
//! ```text
//! cargo run --release -p fe-theme --example pictures -- docs/images
//! ```
//!
//! Logo, wallpapers, icons and text all come from the libraries that Ferrite
//! itself uses. The lines in the terminal were printed by the kernel in the
//! emulator, shortened to fit.

#[path = "sheets/common.rs"]
#[allow(dead_code)]
mod common;

use common::Kit;
use fe_font::{TextStyle, Weight};
use fe_gfx::{Canvas, Color, RectF, ShadowCache, Surface};
use fe_theme::{
    Accent, LogoColors, LogoStyle, Theme, ThemeId, Wallpaper, WallpaperColors, app_icon_names,
    draw_app_icon, draw_logo_lockup,
};

type Done = Result<(), Box<dyn std::error::Error>>;

const START: [&str; 9] = [
    "Ferrite 0.1.0",
    "board: Raspberry Pi 4 Model B",
    "memory: 1984 MiB, 1948 MiB free",
    "smp: 4 cores",
    "random: ready",
    "screen: 1280 x 720",
    "genet: link up, 1000 Mbit/s full duplex",
    "net: eth0 address 10.0.2.15/24 from DHCP",
    "starting /bin/selftest",
];

fn style(size: f32, weight: Weight, color: Color) -> TextStyle {
    TextStyle::new(size)
        .weight(weight)
        .color(color.premultiplied())
}

/// A window with its title bar. Returns the area below the bar.
fn window(
    kit: &mut Kit,
    canvas: &mut Canvas<'_>,
    theme: &Theme,
    title: &str,
    at: RectF,
    bar: f32,
) -> RectF {
    let (c, r) = (&theme.colors, theme.metrics.radius_window);
    canvas.shadow(at, r, &theme.shadows.window, &mut ShadowCache::new());
    canvas.fill_round_rect(at, r, c.surface);
    canvas.save();
    canvas.clip_rect(RectF::new(at.x, at.y, at.w, bar));
    canvas.fill_round_rect(RectF::new(at.x, at.y, at.w, bar + r), r, c.surface2);
    canvas.restore();
    canvas.hline(at.x, at.y + bar, at.w, c.line);
    canvas.stroke_round_rect(at, r, 1.0, c.line_strong);
    let size = bar * 0.4;
    let y = at.y + (bar - size * 1.3) / 2.0;
    kit.text(
        canvas,
        title,
        (at.x + 14.0) as i32,
        y as i32,
        style(size, Weight::SEMIBOLD, c.text),
    );
    for (i, color) in [c.danger, c.line_strong, c.line_strong]
        .into_iter()
        .enumerate()
    {
        let x = at.x + at.w - 18.0 - i as f32 * 18.0;
        canvas.fill_circle(x, at.y + bar / 2.0, 5.0, color);
    }
    RectF::new(at.x, at.y + bar + 1.0, at.w, at.h - bar - 1.0)
}

/// The wide picture for the top of the page and for links in social networks.
fn banner(kit: &mut Kit) -> Done {
    let theme = Theme::new(ThemeId::CoreDark, Accent::Enamel, 13);
    let c = &theme.colors;
    let mut surface = Wallpaper::FieldLines
        .to_surface(1280, 640, &WallpaperColors::for_theme(&theme))
        .ok_or("out of memory")?;
    // Mirrored, so that the bright part of the wallpaper is not behind the text.
    for y in 0..surface.height() {
        surface.row_mut(y).reverse();
    }
    let mut canvas = surface.canvas();

    draw_logo_lockup(
        &mut canvas,
        RectF::new(64.0, 84.0, 350.0, 110.0),
        LogoStyle::Flat,
        LogoColors::from_theme(&theme),
        c.text,
    );
    for (i, line) in ["A new operating system", "for the Raspberry Pi 4"]
        .into_iter()
        .enumerate()
    {
        let y = 238 + i as i32 * 56;
        kit.text(
            &mut canvas,
            line,
            72,
            y,
            style(44.0, Weight::SEMIBOLD, c.text),
        );
    }
    for (i, line) in [
        "Written from scratch in Rust and assembly.",
        "Own kernel, drivers, file systems and graphics.",
        "No Linux underneath. No C.",
    ]
    .into_iter()
    .enumerate()
    {
        let y = 374 + i as i32 * 34;
        kit.text(
            &mut canvas,
            line,
            72,
            y,
            style(23.0, Weight::REGULAR, c.text2),
        );
    }
    kit.text(
        &mut canvas,
        "In active development",
        72,
        520,
        style(20.0, Weight::MEDIUM, c.copper_text),
    );

    let inside = window(
        kit,
        &mut canvas,
        &theme,
        "Kernel start in the emulator",
        RectF::new(712.0, 134.0, 500.0, 372.0),
        44.0,
    );
    for (i, line) in START.into_iter().enumerate() {
        let color = if i == 0 { c.accent_text } else { c.text };
        let text = style(17.0, Weight::REGULAR, color).mono();
        let y = inside.y as i32 + 18 + i as i32 * 33;
        kit.text(&mut canvas, line, inside.x as i32 + 22, y, text);
    }
    kit.save("ferrite-os-raspberry-pi-4-rust", &surface)
}

/// The six themes, each with its wallpaper and a sample of its colours.
fn themes(kit: &mut Kit) -> Done {
    let page = Theme::new(ThemeId::CoreDark, Accent::Enamel, 13);
    let (w, h, gap) = (400, 270, 20);
    let mut surface = Surface::new(3 * w + 4 * gap, 2 * h + 3 * gap);
    let mut canvas = surface.canvas();
    canvas.clear(page.colors.desktop);
    let looks = [
        (ThemeId::CoreLight, Accent::Enamel, Wallpaper::CorePlane),
        (ThemeId::CoreDark, Accent::Enamel, Wallpaper::FieldLines),
        (ThemeId::Basalt, Accent::Cobalt, Wallpaper::Domains),
        (ThemeId::Paper, Accent::Copper, Wallpaper::Strata),
        (ThemeId::Moss, Accent::Amber, Wallpaper::FieldLines),
        (ThemeId::HighContrast, Accent::Steel, Wallpaper::CorePlane),
    ];
    for (i, (id, accent, wallpaper)) in looks.into_iter().enumerate() {
        let theme = Theme::new(id, accent, 13);
        let c = &theme.colors;
        let x = (gap + (i as i32 % 3) * (w + gap)) as f32;
        let y = (gap + (i as i32 / 3) * (h + gap)) as f32;
        let wall = wallpaper
            .to_surface(w, h, &WallpaperColors::for_theme(&theme))
            .ok_or("out of memory")?;
        canvas.blit(&wall.image(), x, y);
        let inside = window(
            kit,
            &mut canvas,
            &theme,
            id.name(),
            RectF::new(x + 60.0, y + 44.0, 280.0, 182.0),
            36.0,
        );
        let (left, top) = (inside.x as i32 + 18, inside.y as i32 + 14);
        let body = style(15.0, Weight::REGULAR, c.text);
        kit.text(&mut canvas, "Text on this theme", left, top, body);
        let second = style(13.0, Weight::REGULAR, c.text2);
        kit.text(&mut canvas, "Second line of text", left, top + 24, second);
        for (k, color) in [c.accent, c.copper, c.ok, c.warn, c.danger, c.info]
            .into_iter()
            .enumerate()
        {
            let at = RectF::new((left + k as i32 * 28) as f32, (top + 54) as f32, 20.0, 20.0);
            canvas.fill_round_rect(at, theme.metrics.radius_small, color);
        }
        let button = RectF::new(left as f32, (top + 88) as f32, 92.0, 30.0);
        canvas.fill_round_rect(button, theme.metrics.radius_control, c.accent);
        let label = style(14.0, Weight::MEDIUM, c.on_accent);
        kit.text(&mut canvas, "Accent", left + 22, top + 94, label);
    }
    kit.save("ferrite-os-themes", &surface)
}

/// All application icons.
fn icons(kit: &mut Kit) -> Done {
    let theme = Theme::new(ThemeId::CoreDark, Accent::Enamel, 13);
    let names: Vec<_> = app_icon_names().filter(|n| *n != "generic").collect();
    let (columns, cell) = (names.len() as i32, 96);
    let mut surface = Surface::new(columns * cell + 32, cell + 32);
    let mut canvas = surface.canvas();
    canvas.clear(theme.colors.desktop);
    for (i, name) in names.into_iter().enumerate() {
        let x = 16 + i as i32 * cell + 16;
        draw_app_icon(&mut canvas, name, RectF::new(x as f32, 32.0, 64.0, 64.0));
    }
    kit.save("ferrite-os-app-icons", &surface)
}

fn main() -> Done {
    let out = std::env::args().nth(1).ok_or("give a directory")?;
    let mut kit = Kit::new(out.into())?;
    banner(&mut kit)?;
    themes(&mut kit)?;
    icons(&mut kit)
}
