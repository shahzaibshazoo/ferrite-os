//! Fonts, labels and PNG files for the sheets.

use fe_font::{Family, FontSet, GlyphCache, LayoutOptions, TextStyle, layout_text};
use fe_gfx::{Canvas, Color, Rect, Surface};
use std::path::PathBuf;

pub struct Kit {
    pub out: PathBuf,
    pub fonts: FontSet,
    pub cache: GlyphCache,
}

impl Kit {
    pub fn new(out: PathBuf) -> Result<Kit, Box<dyn std::error::Error>> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/fonts/plex/");
        let mut fonts = FontSet::new();
        for (family, file) in [
            (Family::Sans, "IBMPlexSans-Regular.ttf"),
            (Family::Sans, "IBMPlexSans-Medium.ttf"),
            (Family::Sans, "IBMPlexSans-SemiBold.ttf"),
            (Family::Mono, "IBMPlexMono-Regular.ttf"),
            (Family::Mono, "IBMPlexMono-SemiBold.ttf"),
        ] {
            fonts.add(family, std::fs::read(format!("{dir}{file}"))?)?;
        }
        Ok(Kit {
            out,
            fonts,
            cache: GlyphCache::default(),
        })
    }

    /// Writes a label with its top left corner at surface pixel `x`, `y`.
    pub fn text(&mut self, canvas: &mut Canvas<'_>, text: &str, x: i32, y: i32, style: TextStyle) {
        let layout = layout_text(&self.fonts, text, style, &LayoutOptions::default());
        layout.draw(&self.fonts, &mut self.cache, x as f32, y, canvas);
    }

    pub fn label(&mut self, canvas: &mut Canvas<'_>, text: &str, x: i32, y: i32, color: Color) {
        self.text(
            canvas,
            text,
            x,
            y,
            TextStyle::new(11.0).color(color.premultiplied()),
        );
    }

    pub fn save(
        &self,
        name: &str,
        surface: &Surface<'_>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (w, h) = (surface.width(), surface.height());
        let mut pixels = Vec::with_capacity(w as usize * h as usize);
        for y in 0..h {
            pixels.extend_from_slice(surface.row(y));
        }
        let image = fe_image::Image {
            width: w as u32,
            height: h as u32,
            pixels,
        };
        let data = fe_image::encode_png(&image, fe_image::PngCompression::Fast)?;
        let path = self.out.join(format!("{name}.png"));
        std::fs::write(&path, data)?;
        println!("{}", path.display());
        Ok(())
    }
}

/// An area enlarged without smoothing, to look at single pixels.
pub fn zoom(source: &Surface<'_>, area: Rect, factor: i32) -> Surface<'static> {
    let mut out = Surface::new(area.w * factor, area.h * factor);
    for y in 0..out.height() {
        for x in 0..out.width() {
            let p = source
                .get(area.x + x / factor, area.y + y / factor)
                .unwrap_or(0);
            out.set(x, y, p);
        }
    }
    out
}
