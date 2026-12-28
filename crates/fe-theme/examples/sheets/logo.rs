//! The mark and the word mark.

use crate::common::Kit;
use fe_gfx::{Rect, Surface};
use fe_theme::{LogoColors, LogoStyle, Theme, draw_logo, draw_logo_lockup};

pub fn sheets(kit: &mut Kit) -> Result<(), Box<dyn std::error::Error>> {
    let light = Theme::default();
    let dark = Theme::load("core-dark", "enamel", 13)?;
    let mut surface = Surface::new(1100, 760);
    let mut canvas = surface.canvas();
    for (row, theme) in [&light, &dark].into_iter().enumerate() {
        let y = row as i32 * 380;
        canvas.fill_rect(Rect::new(0, y, 1100, 380), theme.colors.surface);
        let colors = LogoColors::from_theme(theme);
        draw_logo(
            &mut canvas,
            Rect::new(20, y + 20, 200, 200),
            LogoStyle::Flat,
            colors,
        );
        draw_logo(
            &mut canvas,
            Rect::new(240, y + 20, 200, 200),
            LogoStyle::Outline,
            colors,
        );
        let mut x = 470;
        for size in [96, 64, 48, 32, 24, 16] {
            draw_logo(
                &mut canvas,
                Rect::new(x, y + 40, size, size),
                LogoStyle::Flat,
                colors,
            );
            draw_logo(
                &mut canvas,
                Rect::new(x, y + 150, size, size),
                LogoStyle::Outline,
                colors,
            );
            x += size + 24;
        }
        draw_logo_lockup(
            &mut canvas,
            Rect::new(20, y + 250, 520, 110),
            LogoStyle::Flat,
            colors,
            theme.colors.text,
        );
        draw_logo_lockup(
            &mut canvas,
            Rect::new(580, y + 270, 250, 60),
            LogoStyle::Outline,
            colors,
            theme.colors.text,
        );
        draw_logo_lockup(
            &mut canvas,
            Rect::new(880, y + 285, 130, 26),
            LogoStyle::Flat,
            LogoColors::mono(theme.colors.text2),
            theme.colors.text2,
        );
    }
    kit.save("logo", &surface)?;
    Ok(())
}
