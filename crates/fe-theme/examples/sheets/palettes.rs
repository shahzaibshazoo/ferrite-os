//! Each theme used the way programs use it: a window with a side bar, rows,
//! controls, a terminal and source code, and every colour role as a swatch.

use crate::common::Kit;
use fe_gfx::{Canvas, Color, Rect, ShadowCache, Surface};
use fe_theme::{
    Accent, Theme, ThemeId, Wallpaper, WallpaperColors, draw_app_icon, draw_icon, scaled,
};

const W: i32 = 760;
const H: i32 = 540;

fn window(kit: &mut Kit, canvas: &mut Canvas<'_>, cache: &mut ShadowCache, t: &Theme, r: Rect) {
    let c = &t.colors;
    let m = &t.metrics;
    canvas.shadow(r, m.radius_window, &t.shadows.window, cache);
    canvas.fill_round_rect(r, m.radius_window, c.surface);
    let title = Rect::new(r.x, r.y, r.w, m.title_height as i32);
    canvas.fill_round_rect(title, fe_gfx::Radii::top(m.radius_window), c.title_active);
    canvas.edge_line(title, fe_gfx::Side::Bottom, c.line);
    let dialog = scaled(t.fonts.strong, 1.0).color(c.title_active_text.premultiplied());
    draw_app_icon(canvas, "files", Rect::new(r.x + 10, r.y + 9, 16, 16));
    kit.text(canvas, t.id.name(), r.x + 34, r.y + 9, dialog);
    for (i, name) in ["minimise", "maximise", "close"].iter().enumerate() {
        let x = r.x + r.w - 90 + i as i32 * 28;
        draw_icon(canvas, name, Rect::new(x + 6, r.y + 9, 16, 16), c.text2);
    }

    let body = Rect::new(r.x, r.y + 34, r.w, r.h - 34);
    let side = Rect::new(body.x + 1, body.y, 130, body.h - 1);
    canvas.fill_rect(side, c.surface2);
    canvas.edge_line(side, fe_gfx::Side::Right, c.line);
    let places = [
        ("home", "Home"),
        ("documents", "Documents"),
        ("downloads", "Downloads"),
        ("pictures", "Pictures"),
        ("music", "Music"),
    ];
    for (i, (icon, name)) in places.iter().enumerate() {
        let row = Rect::new(side.x + 6, side.y + 8 + i as i32 * 32, side.w - 12, 30);
        if i == 1 {
            canvas.fill_round_rect(row, m.radius_control, c.selection);
        } else if i == 2 {
            canvas.fill_round_rect(row, m.radius_control, c.hover);
        }
        let ink = if i == 1 { c.accent_text } else { c.text2 };
        draw_icon(canvas, icon, Rect::new(row.x + 6, row.y + 7, 16, 16), ink);
        kit.text(
            canvas,
            name,
            row.x + 28,
            row.y + 7,
            t.fonts.body.color(c.text.premultiplied()),
        );
    }

    let x = side.right() + 16;
    let mut y = body.y + 12;
    kit.text(canvas, "Documents", x, y, t.fonts.section_title);
    y += 30;
    kit.text(
        canvas,
        "3 items, 2.4 MB. Secondary text reads here too.",
        x,
        y,
        t.fonts.body.color(c.text2.premultiplied()),
    );
    y += 24;
    let right = r.right() - 16;
    for (i, (icon, name, size)) in [
        ("folder", "Projects", "4 items"),
        ("file-text", "Notes on the weave.txt", "3 KB"),
        ("file-code", "main.rs", "12 KB"),
        ("file-image", "core plane.png", "2.1 MB"),
    ]
    .iter()
    .enumerate()
    {
        let row = Rect::new(x - 8, y, right - x + 8, 32);
        let ground = match i {
            1 => c.selection,
            3 => c.row_alt,
            _ => c.surface,
        };
        canvas.fill_round_rect(row, m.radius_control, ground);
        draw_icon(canvas, icon, Rect::new(x, y + 8, 16, 16), c.text2);
        kit.text(canvas, name, x + 24, y + 8, t.fonts.body);
        kit.text(
            canvas,
            size,
            right - 56,
            y + 9,
            t.fonts.caption.color(c.text2.premultiplied()),
        );
        y += 32;
    }
    y += 12;

    // Controls.
    let button = |kit: &mut Kit,
                  canvas: &mut Canvas<'_>,
                  x: i32,
                  label: &str,
                  fill: Color,
                  ink: Color,
                  border: Color| {
        let b = Rect::new(x, y, 84, 30);
        canvas.fill_round_rect(b, m.radius_control, fill);
        canvas.stroke_round_rect(b, m.radius_control, 1.0, border);
        kit.text(
            canvas,
            label,
            x + 18,
            y + 7,
            t.fonts.label.color(ink.premultiplied()),
        );
    };
    button(kit, canvas, x, "Save", c.accent, c.on_accent, c.accent);
    button(
        kit,
        canvas,
        x + 94,
        "Cancel",
        c.surface,
        c.text,
        c.line_strong,
    );
    button(
        kit,
        canvas,
        x + 188,
        "Delete",
        c.danger,
        c.on_danger,
        c.danger,
    );
    button(kit, canvas, x + 282, "Off", c.surface3, c.text3, c.line);
    let sw = Rect::new(x + 382, y + 5, 36, 20);
    canvas.fill_round_rect(sw, 10.0, c.accent);
    canvas.fill_circle(sw.x as f32 + 26.0, sw.y as f32 + 10.0, 7.0, c.on_accent);
    let cb = Rect::new(x + 432, y + 7, 16, 16);
    canvas.fill_round_rect(cb, m.radius_small, c.accent);
    draw_icon(canvas, "check", cb, c.on_accent);
    y += 40;

    let input = Rect::new(x, y, 270, 30);
    canvas.fill_round_rect(input, m.radius_control, c.surface);
    canvas.stroke_round_rect(input, m.radius_control, 1.0, c.line_strong);
    canvas.stroke_round_rect(input.inset(-4), m.radius_control + 4.0, 2.0, c.focus_ring);
    draw_icon(canvas, "search", Rect::new(x + 8, y + 7, 16, 16), c.text3);
    kit.text(
        canvas,
        "Search files",
        x + 30,
        y + 7,
        t.fonts.body.color(c.text3.premultiplied()),
    );
    kit.text(
        canvas,
        "Open the help page",
        x + 286,
        y + 7,
        t.fonts.body.color(c.accent_text.premultiplied()),
    );
    y += 42;

    let mut bx = x;
    for (icon, soft, ink, label) in [
        ("check-circle", c.ok_soft, c.ok_text, "Saved"),
        ("warning", c.warn_soft, c.warn_text, "Low space"),
        ("error", c.danger_soft, c.danger_text, "Failed"),
        ("info", c.info_soft, c.info_text, "Update"),
    ] {
        let b = Rect::new(bx, y, 108, 30);
        canvas.fill_round_rect(b, m.radius_control, soft);
        draw_icon(canvas, icon, Rect::new(bx + 8, y + 7, 16, 16), ink);
        kit.text(
            canvas,
            label,
            bx + 30,
            y + 7,
            t.fonts.body.color(ink.premultiplied()),
        );
        bx += 116;
    }
    let badge = Rect::new(bx, y + 6, 26, 18);
    canvas.fill_round_rect(badge, 9.0, c.copper);
    kit.label(canvas, "12", badge.x + 7, badge.y + 2, c.on_copper);

    let bar = Rect::new(r.right() - 9, body.y + 8, 6, 120);
    canvas.fill_round_rect(bar, 3.0, c.scrollbar_thumb);
    canvas.stroke_round_rect(r, m.radius_window, 1.0, c.window_border);
}

fn code(kit: &mut Kit, canvas: &mut Canvas<'_>, t: &Theme, r: Rect) {
    let s = &t.syntax;
    canvas.fill_round_rect(r, 10.0, t.colors.surface);
    canvas.fill_rect(Rect::new(r.x, r.y + 8 + 2 * 18, r.w, 18), t.colors.surface2);
    let lines: [&[(&str, Color)]; 6] = [
        &[("// Thread the next core.", s.comment)],
        &[
            ("pub fn ", s.keyword),
            ("thread", s.function),
            ("(n: ", s.punctuation),
            ("u32", s.type_name),
            (") {", s.punctuation),
        ],
        &[
            ("    let ", s.keyword),
            ("name ", s.text),
            ("= ", s.punctuation),
            ("\"ferrite\"", s.string),
            (";", s.punctuation),
        ],
        &[
            ("    if ", s.keyword),
            ("n > ", s.text),
            ("4096", s.number),
            (" { ", s.punctuation),
            ("LIMIT", s.constant),
            (" }", s.punctuation),
        ],
        &[
            ("    println!", s.attribute),
            ("(", s.punctuation),
            ("# Heading ", s.heading),
            ("@@", s.invalid),
            (");", s.punctuation),
        ],
        &[("}", s.punctuation)],
    ];
    for (i, line) in lines.iter().enumerate() {
        let mut x = r.x + 10;
        for (text, color) in line.iter() {
            kit.text(
                canvas,
                text,
                x,
                r.y + 9 + i as i32 * 18,
                t.fonts.mono.color(color.premultiplied()),
            );
            x += text.chars().count() as i32 * 8;
        }
    }
}

fn terminal(kit: &mut Kit, canvas: &mut Canvas<'_>, t: &Theme, r: Rect) {
    let term = &t.terminal;
    canvas.fill_round_rect(r, 10.0, term.background);
    canvas.stroke_round_rect(r, 10.0, 1.0, t.colors.line);
    for (i, color) in term.ansi.iter().enumerate() {
        let (x, y) = (
            r.x + 10 + (i as i32 % 8) * 40,
            r.y + 8 + (i as i32 / 8) * 18,
        );
        kit.text(
            canvas,
            &format!("{i:>2}ab"),
            x,
            y,
            t.fonts.mono.color(color.premultiplied()),
        );
        canvas.fill_rect(Rect::new(x, r.y + 48 + (i as i32 / 8) * 15, 36, 11), *color);
    }
    kit.text(
        canvas,
        "ferrite:~$ ls",
        r.x + 10,
        r.y + 86,
        t.fonts.mono.color(term.foreground.premultiplied()),
    );
    canvas.fill_rect(Rect::new(r.x + 118, r.y + 86, 8, 16), term.cursor);
}

fn swatches(kit: &mut Kit, canvas: &mut Canvas<'_>, t: &Theme, r: Rect) {
    let c = &t.colors;
    let all = [
        ("desktop", c.desktop),
        ("surface", c.surface),
        ("surface2", c.surface2),
        ("surface3", c.surface3),
        ("line", c.line),
        ("line strong", c.line_strong),
        ("text", c.text),
        ("text2", c.text2),
        ("text3", c.text3),
        ("accent", c.accent),
        ("accent soft", c.accent_soft),
        ("copper", c.copper),
        ("ok", c.ok),
        ("warn", c.warn),
        ("danger", c.danger),
        ("info", c.info),
    ];
    for (i, (name, color)) in all.iter().enumerate() {
        let (x, y) = (r.x + (i as i32 % 8) * 94, r.y + (i as i32 / 8) * 34);
        canvas.fill_round_rect(Rect::new(x, y, 24, 24), 6.0, *color);
        canvas.stroke_round_rect(Rect::new(x, y, 24, 24), 6.0, 1.0, c.line_strong);
        kit.label(canvas, name, x + 30, y + 5, c.text);
    }
}

fn sheet(kit: &mut Kit, t: &Theme) -> Result<Surface<'static>, Box<dyn std::error::Error>> {
    let mut surface = Surface::new(W, H);
    Wallpaper::Strata.render(&mut surface, &WallpaperColors::for_theme(t));
    let mut cache = ShadowCache::new();
    let mut canvas = surface.canvas();
    window(kit, &mut canvas, &mut cache, t, Rect::new(16, 14, 620, 390));
    // A menu over the edge of the window.
    let menu = Rect::new(600, 90, 144, 130);
    canvas.shadow(menu, 10.0, &t.shadows.popup, &mut cache);
    canvas.fill_round_rect(menu, 10.0, t.colors.surface);
    canvas.stroke_round_rect(menu, 10.0, 1.0, t.colors.line);
    for (i, (icon, name)) in [
        ("copy", "Copy"),
        ("paste", "Paste"),
        ("rename", "Rename"),
        ("delete", "Delete"),
    ]
    .iter()
    .enumerate()
    {
        let row = Rect::new(menu.x + 5, menu.y + 8 + i as i32 * 28, menu.w - 10, 28);
        if i == 1 {
            canvas.fill_round_rect(row, 6.0, t.colors.hover);
        }
        draw_icon(
            &mut canvas,
            icon,
            Rect::new(row.x + 8, row.y + 6, 16, 16),
            t.colors.text2,
        );
        kit.text(&mut canvas, name, row.x + 32, row.y + 6, t.fonts.body);
    }
    code(kit, &mut canvas, t, Rect::new(16, 414, 340, 118));
    terminal(kit, &mut canvas, t, Rect::new(370, 414, 374, 118));
    Ok(surface)
}

pub fn sheets(kit: &mut Kit) -> Result<(), Box<dyn std::error::Error>> {
    let mut all = Surface::new(2 * W + 8, 3 * H + 16);
    all.clear(Color::hex(0x808080));
    for (i, id) in ThemeId::ALL.into_iter().enumerate() {
        let theme = Theme::new(id, Accent::Enamel, 13);
        let s = sheet(kit, &theme)?;
        kit.save(&format!("theme-{}", id.id()), &s)?;
        all.copy_from(
            &s.image(),
            s.bounds(),
            (i as i32 % 2) * (W + 8),
            (i as i32 / 2) * (H + 8),
        );
    }
    kit.save("themes", &all)?;

    // Swatches of every theme.
    let mut surface = Surface::new(8 * 94 + 16, 6 * 90);
    let mut canvas = surface.canvas();
    for (row, id) in ThemeId::ALL.into_iter().enumerate() {
        let theme = Theme::new(id, Accent::Enamel, 13);
        let y = row as i32 * 90;
        canvas.fill_rect(Rect::new(0, y, 8 * 94 + 16, 90), theme.colors.surface);
        kit.text(&mut canvas, id.name(), 10, y + 4, theme.fonts.strong);
        swatches(kit, &mut canvas, &theme, Rect::new(10, y + 24, 750, 60));
    }
    kit.save("swatches", &surface)?;

    // Every accent in every theme, on the things that use it.
    let mut surface = Surface::new(6 * 210, 6 * 84);
    let mut canvas = surface.canvas();
    for (row, id) in ThemeId::ALL.into_iter().enumerate() {
        for (column, accent) in Accent::ALL.into_iter().enumerate() {
            let t = Theme::new(id, accent, 13);
            let c = &t.colors;
            let (x, y) = (column as i32 * 210, row as i32 * 84);
            canvas.fill_rect(Rect::new(x, y, 210, 84), c.surface);
            let b = Rect::new(x + 10, y + 10, 90, 30);
            canvas.fill_round_rect(b, 6.0, c.accent);
            kit.text(
                &mut canvas,
                accent.name(),
                x + 24,
                y + 17,
                t.fonts.label.color(c.on_accent.premultiplied()),
            );
            let h = Rect::new(x + 110, y + 10, 90, 30);
            canvas.fill_round_rect(h, 6.0, c.accent_pressed);
            kit.text(
                &mut canvas,
                "Pressed",
                x + 130,
                y + 17,
                t.fonts.label.color(c.on_accent.premultiplied()),
            );
            let row_rect = Rect::new(x + 10, y + 46, 190, 30);
            canvas.fill_round_rect(row_rect, 6.0, c.accent_soft);
            kit.text(&mut canvas, "Selected", x + 18, y + 53, t.fonts.body);
            kit.text(
                &mut canvas,
                "Link text",
                x + 120,
                y + 53,
                t.fonts.body.color(c.accent_text.premultiplied()),
            );
        }
    }
    kit.save("accents", &surface)?;
    Ok(())
}
