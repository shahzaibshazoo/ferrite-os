//! Application icons at the sizes programs use.

use crate::common::Kit;
use fe_gfx::{Rect, Surface};
use fe_theme::{Theme, app_icon_names, draw_app_icon};

pub fn sheets(kit: &mut Kit) -> Result<(), Box<dyn std::error::Error>> {
    let names: Vec<&str> = app_icon_names().collect();
    let light = Theme::default();
    let dark = Theme::load("core-dark", "enamel", 13)?;

    let mut surface = Surface::new(7 * 128, 4 * 130);
    let mut canvas = surface.canvas();
    canvas.clear(light.colors.desktop);
    canvas.fill_rect(Rect::new(0, 260, 7 * 128, 260), dark.colors.desktop);
    for (i, name) in names.iter().enumerate() {
        let (x, col) = ((i % 7) as i32 * 128 + 16, (i / 7) as i32 * 130 + 8);
        for (top, theme) in [(col, &light), (col + 260, &dark)] {
            draw_app_icon(&mut canvas, name, Rect::new(x, top, 96, 96));
            kit.label(&mut canvas, name, x, top + 100, theme.colors.text);
        }
    }
    kit.save("apps-large", &surface)?;

    let mut surface = Surface::new(14 * 60 + 8, 6 * 56);
    let mut canvas = surface.canvas();
    canvas.clear(light.colors.surface2);
    canvas.fill_rect(
        Rect::new(0, 3 * 56, 14 * 60 + 8, 3 * 56),
        dark.colors.surface2,
    );
    for (i, name) in names.iter().enumerate() {
        let x = i as i32 * 60 + 8;
        for theme_row in [0, 3 * 56] {
            for (row, size) in [(0, 48), (1, 32), (2, 20)] {
                draw_app_icon(
                    &mut canvas,
                    name,
                    Rect::new(x, theme_row + row * 56 + 4, size, size),
                );
            }
        }
    }
    kit.save("apps-small", &surface)?;
    Ok(())
}
