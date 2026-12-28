//! Every wallpaper at 1280 x 720, thumbnails, crops and timings.

use crate::common::{Kit, zoom};
use fe_gfx::{Rect, Surface};
use fe_theme::{Theme, ThemeId, Wallpaper, WallpaperColors};
use std::time::Instant;

pub fn sheets(kit: &mut Kit) -> Result<(), Box<dyn std::error::Error>> {
    for wallpaper in Wallpaper::ALL {
        for (tone, colors) in [
            ("light", WallpaperColors::light()),
            ("dark", WallpaperColors::dark()),
        ] {
            let surface = wallpaper
                .to_surface(1280, 720, &colors)
                .ok_or("out of memory")?;
            kit.save(&format!("wall-{}-{tone}", wallpaper.id()), &surface)?;
        }
    }

    // All themes, as thumbnails.
    let mut surface = Surface::new(4 * 250 + 10, 6 * 145 + 10);
    let mut canvas = surface.canvas();
    canvas.clear(Theme::default().colors.surface);
    for (row, id) in ThemeId::ALL.into_iter().enumerate() {
        let colors = WallpaperColors::for_theme(&Theme::new(id, Default::default(), 13));
        for (column, wallpaper) in Wallpaper::ALL.into_iter().enumerate() {
            let small = wallpaper
                .to_surface(240, 135, &colors)
                .ok_or("out of memory")?;
            canvas.blit(
                &small.image(),
                (column * 250 + 10) as f32,
                (row * 145 + 10) as f32,
            );
        }
    }
    kit.save("wall-thumbnails", &surface)?;

    // Pixels, to judge line work and dithering.
    let mut surface = Surface::new(4 * 480, 2 * 360);
    let mut canvas = surface.canvas();
    for (column, wallpaper) in Wallpaper::ALL.into_iter().enumerate() {
        for (row, colors) in [WallpaperColors::light(), WallpaperColors::dark()]
            .into_iter()
            .enumerate()
        {
            let full = wallpaper
                .to_surface(1920, 1080, &colors)
                .ok_or("out of memory")?;
            let area = match wallpaper {
                Wallpaper::CorePlane => Rect::new(1290, 390, 160, 120),
                Wallpaper::FieldLines => Rect::new(490, 640, 160, 120),
                Wallpaper::Domains => Rect::new(1500, 800, 160, 120),
                Wallpaper::Strata => Rect::new(700, 560, 160, 120),
            };
            let big = zoom(&full, area, 3);
            canvas.blit(&big.image(), (column * 480) as f32, (row * 360) as f32);
        }
    }
    kit.save("wall-pixels", &surface)?;

    // The smallest screen the system supports.
    let mut small = Surface::new(2 * 1024 + 8, 2 * 600 + 8);
    let mut canvas = small.canvas();
    canvas.clear(Theme::default().colors.surface);
    for (i, wallpaper) in Wallpaper::ALL.into_iter().enumerate() {
        let colors = if i % 2 == 0 {
            WallpaperColors::dark()
        } else {
            WallpaperColors::light()
        };
        let one = wallpaper
            .to_surface(1024, 600, &colors)
            .ok_or("out of memory")?;
        canvas.blit(
            &one.image(),
            ((i % 2) * 1032) as f32,
            ((i / 2) * 608) as f32,
        );
    }
    kit.save("wall-1024x600", &small)?;

    // Time for a full screen.
    let mut full = Surface::new(1920, 1080);
    for wallpaper in Wallpaper::ALL {
        for (tone, colors) in [
            ("light", WallpaperColors::light()),
            ("dark", WallpaperColors::dark()),
        ] {
            let mut best = f64::MAX;
            for _ in 0..3 {
                let start = Instant::now();
                wallpaper.render(&mut full, &colors);
                best = best.min(start.elapsed().as_secs_f64());
            }
            println!(
                "1920x1080 {} {tone}: {:.0} ms",
                wallpaper.id(),
                best * 1000.0
            );
        }
    }
    Ok(())
}
