//! Every icon at 16, 20, 24 and 48 pixels.

use crate::common::{Kit, zoom};
use fe_gfx::{Rect, Surface};
use fe_theme::{Theme, draw_icon, icon_names};

const COLUMNS: i32 = 5;
const CELL_W: i32 = 190;
const CELL_H: i32 = 68;
const PER_SHEET: usize = 75;

fn sheet(kit: &mut Kit, theme: &Theme, names: &[&str], title: &str) -> Surface<'static> {
    let c = &theme.colors;
    let rows = (names.len() as i32 + COLUMNS - 1) / COLUMNS;
    let mut surface = Surface::new(COLUMNS * CELL_W, rows * CELL_H + 8);
    let mut canvas = surface.canvas();
    canvas.clear(c.surface);
    for (i, name) in names.iter().enumerate() {
        let (x, y) = (
            (i as i32 % COLUMNS) * CELL_W + 8,
            (i as i32 / COLUMNS) * CELL_H + 4,
        );
        let mut left = x;
        for size in [16, 20, 24, 48] {
            draw_icon(
                &mut canvas,
                name,
                Rect::new(left, y + (48 - size) / 2, size, size),
                c.text,
            );
            left += size + 10;
        }
        kit.label(&mut canvas, name, x, y + 50, c.text2);
    }
    let _ = title;
    surface
}

pub fn sheets(kit: &mut Kit) -> Result<(), Box<dyn std::error::Error>> {
    let names: Vec<&str> = icon_names().collect();
    let light = Theme::default();
    let dark = Theme::load("core-dark", "enamel", 13)?;
    for (i, chunk) in names.chunks(PER_SHEET).enumerate() {
        let s = sheet(kit, &light, chunk, "light");
        kit.save(&format!("icons-{}", i + 1), &s)?;
        if i == 0 {
            let s = sheet(kit, &dark, chunk, "dark");
            kit.save("icons-dark", &s)?;
        }
    }
    // Pixels of the small sizes, enlarged.
    for (i, chunk) in names.chunks(30).enumerate() {
        let mut surface = Surface::new(10 * 70, 3 * 28);
        let mut canvas = surface.canvas();
        canvas.clear(light.colors.surface);
        for (k, name) in chunk.iter().enumerate() {
            let (x, y) = ((k as i32 % 10) * 70 + 4, (k as i32 / 10) * 28 + 2);
            let mut left = x;
            for size in [16, 20, 24] {
                draw_icon(
                    &mut canvas,
                    name,
                    Rect::new(left, y + (24 - size) / 2, size, size),
                    light.colors.text,
                );
                left += size + 2;
            }
        }
        let big = zoom(&surface, surface.bounds(), 2);
        kit.save(&format!("pixels-{}", i + 1), &big)?;
    }
    // A few at a large size, to check the drawing itself.
    let mut surface = Surface::new(6 * 200, 200);
    let mut canvas = surface.canvas();
    canvas.clear(light.colors.surface);
    for (k, name) in ["ferrite", "rotate", "brush", "hand", "eye-off", "apps"]
        .iter()
        .enumerate()
    {
        draw_icon(
            &mut canvas,
            name,
            Rect::new(k as i32 * 200 + 4, 4, 192, 192),
            light.colors.text,
        );
    }
    kit.save("icons-large", &surface)?;
    // The same icons at a display scale of 1.25 and 1.5.
    let mut surface = Surface::new(900, 2 * 120);
    let mut canvas = surface.canvas();
    canvas.clear(light.colors.surface);
    for (row, scale) in [1.25f32, 1.5].into_iter().enumerate() {
        canvas.save();
        canvas.translate(0.0, row as f32 * 120.0);
        canvas.scale(scale);
        for (k, name) in names.iter().take(48).enumerate() {
            let (x, y) = ((k as i32 % 24) * 24 + 8, (k as i32 / 24) * 30 + 8);
            draw_icon(
                &mut canvas,
                name,
                Rect::new(x, y, 16, 16),
                light.colors.text,
            );
        }
        canvas.restore();
    }
    kit.save("icons-scaled", &surface)?;
    Ok(())
}
