//! Computed wallpapers.
//!
//! Each one is a function of the position, so it can be drawn at any size. The
//! pattern is laid out in a frame of at least 1600 by 900 units around the
//! middle of the screen: two screens of the same shape show the same picture.
//! The result is dithered, slow gradients have no bands, and the same input
//! always gives the same pixels.

mod core_plane;
mod domains;
mod field_lines;
mod strata;

use crate::theme::{Theme, ThemeId};
use alloc::vec::Vec;
use fe_gfx::{Color, MAX_DIMENSION, Surface};

/// The wallpapers that can be chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Wallpaper {
    /// A woven plane of ferrite cores and copper wires.
    #[default]
    CorePlane,
    /// The field lines of a magnetic dipole.
    FieldLines,
    /// The labyrinth of magnetic domains in a thin film.
    Domains,
    /// Calm layered bands.
    Strata,
}

impl Wallpaper {
    /// All wallpapers in the order settings show them.
    pub const ALL: [Wallpaper; 4] = [
        Wallpaper::CorePlane,
        Wallpaper::FieldLines,
        Wallpaper::Domains,
        Wallpaper::Strata,
    ];

    /// The name to show to people.
    pub const fn name(self) -> &'static str {
        match self {
            Wallpaper::CorePlane => "Core plane",
            Wallpaper::FieldLines => "Field lines",
            Wallpaper::Domains => "Domains",
            Wallpaper::Strata => "Strata",
        }
    }

    /// The name to write into `appearance.conf`.
    pub const fn id(self) -> &'static str {
        match self {
            Wallpaper::CorePlane => "core-plane",
            Wallpaper::FieldLines => "field-lines",
            Wallpaper::Domains => "domains",
            Wallpaper::Strata => "strata",
        }
    }

    /// Looks a wallpaper up by its id or its name, ignoring case.
    pub fn from_name(name: &str) -> Option<Wallpaper> {
        let name = name.trim();
        Wallpaper::ALL
            .into_iter()
            .find(|w| name.eq_ignore_ascii_case(w.id()) || name.eq_ignore_ascii_case(w.name()))
    }

    /// Draws the wallpaper over the whole surface.
    ///
    /// A 1920 by 1080 screen takes a noticeable fraction of a second, so draw
    /// it once and keep the surface. [`Wallpaper::painter`] does it in parts.
    pub fn render(self, surface: &mut Surface<'_>, colors: &WallpaperColors) {
        if let Some(painter) = self.painter(surface.width(), surface.height(), colors) {
            painter.paint(surface, 0);
        }
    }

    /// Prepares the wallpaper for a picture of this size, to be painted in
    /// bands: one after the other between other work, or each by its own
    /// thread. `None` when the size is not positive.
    pub fn painter(
        self,
        width: i32,
        height: i32,
        colors: &WallpaperColors,
    ) -> Option<WallpaperPainter> {
        if width <= 0 || height <= 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
            return None;
        }
        let frame = Frame::new(width, height);
        let scene = match self {
            Wallpaper::CorePlane => Scene::CorePlane(core_plane::Scene::new(&frame, colors)),
            Wallpaper::FieldLines => Scene::FieldLines(field_lines::Scene::new(&frame, colors)),
            Wallpaper::Domains => Scene::Domains(domains::Scene::new(&frame, colors)),
            Wallpaper::Strata => Scene::Strata(strata::Scene::new(&frame, colors)),
        };
        Some(WallpaperPainter { frame, scene })
    }

    /// A new surface of the given size with the wallpaper on it, or `None`
    /// when the size is not positive or there is not enough memory. Also the
    /// way to make thumbnails: lines are kept visible at small sizes.
    pub fn to_surface(
        self,
        width: i32,
        height: i32,
        colors: &WallpaperColors,
    ) -> Option<Surface<'static>> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let mut surface = Surface::try_new(width, height)?;
        self.render(&mut surface, colors);
        Some(surface)
    }
}

enum Scene {
    CorePlane(core_plane::Scene),
    FieldLines(field_lines::Scene),
    Domains(domains::Scene),
    Strata(strata::Scene),
}

/// A wallpaper prepared for one size, from [`Wallpaper::painter`].
///
/// Painting does not change it, so threads can share one.
pub struct WallpaperPainter {
    frame: Frame,
    scene: Scene,
}

impl WallpaperPainter {
    /// Paints the lines of the picture from `first_row` on into the surface,
    /// whose line 0 is line `first_row` of the picture. Parts of the surface
    /// outside the picture are left alone.
    ///
    /// For threads, split the pixels with `chunks_mut` and borrow a surface
    /// for each chunk.
    pub fn paint(&self, surface: &mut Surface<'_>, first_row: i32) {
        let (frame, first) = (&self.frame, first_row);
        match &self.scene {
            Scene::CorePlane(scene) => paint(surface, frame, first, scene),
            Scene::FieldLines(scene) => paint(surface, frame, first, scene),
            Scene::Domains(scene) => paint(surface, frame, first, scene),
            Scene::Strata(scene) => paint(surface, frame, first, scene),
        }
    }
}

/// The colours a wallpaper is made from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WallpaperColors {
    /// Light lines and shapes on a dark ground, or the other way round.
    pub dark: bool,
    /// The ground.
    pub base: Color,
    /// What lines and shading lean towards.
    pub ink: Color,
    /// The accent of the theme, used very sparingly.
    pub accent: Color,
    /// The colour of the wires.
    pub copper: Color,
    /// How strongly the pattern stands out, 1 being normal.
    pub strength: f32,
}

impl WallpaperColors {
    /// The colours that go with a theme.
    pub fn for_theme(theme: &Theme) -> WallpaperColors {
        WallpaperColors {
            dark: theme.is_dark(),
            base: theme.colors.desktop,
            ink: theme.colors.text,
            accent: theme.colors.accent,
            copper: theme.colors.copper,
            strength: if theme.id == ThemeId::HighContrast {
                0.7
            } else {
                1.0
            },
        }
    }

    /// The light version, from Core Light.
    pub fn light() -> WallpaperColors {
        WallpaperColors::for_theme(&Theme::default())
    }

    /// The dark version, from Core Dark.
    pub fn dark() -> WallpaperColors {
        WallpaperColors::for_theme(&Theme::new(
            ThemeId::CoreDark,
            Default::default(),
            crate::theme::DEFAULT_FONT_SIZE,
        ))
    }
}

// Shared tools of the scenes.

/// A colour as three numbers from 0 to 255.
pub(crate) type Rgb = [f32; 3];

pub(crate) fn rgb(c: Color) -> Rgb {
    [f32::from(c.r), f32::from(c.g), f32::from(c.b)]
}

#[inline]
pub(crate) fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
pub(crate) fn saturate(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

/// 0 below `from`, 1 above `to`, smooth in between.
#[inline]
pub(crate) fn smooth(from: f32, to: f32, v: f32) -> f32 {
    let t = saturate((v - from) / (to - from));
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub(crate) fn length(x: f32, y: f32) -> f32 {
    libm::sqrtf(x * x + y * y)
}

/// The nearest point of an ellipse with semi axes `a` and `b` to `x`, `y`.
pub(crate) fn nearest_on_ellipse(x: f32, y: f32, a: f32, b: f32) -> (f32, f32) {
    let (px, py) = (x.abs(), y.abs());
    let (mut tx, mut ty) = (
        core::f32::consts::FRAC_1_SQRT_2,
        core::f32::consts::FRAC_1_SQRT_2,
    );
    for _ in 0..3 {
        let (ex, ey) = (
            (a * a - b * b) * tx * tx * tx / a,
            (b * b - a * a) * ty * ty * ty / b,
        );
        let (rx, ry) = (a * tx - ex, b * ty - ey);
        let (qx, qy) = (px - ex, py - ey);
        let ratio = length(rx, ry) / length(qx, qy).max(1.0e-6);
        tx = saturate((qx * ratio + ex) / a);
        ty = saturate((qy * ratio + ey) / b);
        let n = length(tx, ty).max(1.0e-6);
        tx /= n;
        ty /= n;
    }
    ((a * tx).copysign(x), (b * ty).copysign(y))
}

/// How the screen maps onto the frame the patterns are designed in.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    pub width: usize,
    pub height: usize,
    /// Pixels per frame unit.
    pub scale: f32,
}

impl Frame {
    fn new(width: i32, height: i32) -> Frame {
        let scale = (width as f32 / 1600.0).max(height as f32 / 900.0);
        Frame {
            width: width as usize,
            height: height as usize,
            scale,
        }
    }

    /// Frame position of the middle of a pixel. The middle of the screen is 0.
    #[inline]
    pub fn at(&self, x: usize, y: usize) -> (f32, f32) {
        (
            (x as f32 + 0.5 - self.width as f32 / 2.0) / self.scale,
            (y as f32 + 0.5 - self.height as f32 / 2.0) / self.scale,
        )
    }

    /// Half of the visible width and height in frame units.
    pub fn half_extent(&self) -> (f32, f32) {
        (
            self.width as f32 / 2.0 / self.scale,
            self.height as f32 / 2.0 / self.scale,
        )
    }

    /// Coverage of a line `width` units wide, `distance` units from the pixel.
    ///
    /// Thinner than a pixel means fainter, but in thumbnails a line keeps
    /// enough strength to be seen.
    #[inline]
    pub fn line(&self, distance: f32, width: f32) -> f32 {
        let pixels = width * self.scale;
        let thumbnail_floor = if self.scale < 0.45 { 0.7 } else { 0.0 };
        saturate(pixels.max(1.0) * 0.5 + 0.5 - distance * self.scale)
            * pixels.clamp(thumbnail_floor, 1.0)
    }

    /// Coverage of an area, `inside` units being how far the pixel is within
    /// its edge.
    #[inline]
    pub fn fill(&self, inside: f32) -> f32 {
        saturate(inside * self.scale + 0.5)
    }
}

/// A wallpaper prepared for one size and set of colours.
pub(crate) trait Shade {
    /// The colour of pixel column `x` at frame position `u`, `v`.
    fn shade(&self, x: usize, u: f32, v: f32) -> Rgb;
}

/// Interleaved gradient noise: even, without visible structure, and the same
/// every time. Rounding with it hides the steps of slow gradients.
#[inline]
fn noise(x: usize, y: usize) -> f32 {
    let t = 0.067_110_56 * x as f32 + 0.005_837_15 * y as f32;
    let t = 52.982_918 * (t - libm::floorf(t));
    t - libm::floorf(t)
}

fn paint(surface: &mut Surface<'_>, frame: &Frame, first_row: i32, scene: &impl Shade) {
    let width = frame.width.min(surface.width().max(0) as usize);
    let mut line: Vec<u32> = alloc::vec![0; width];
    for row in 0..surface.height() {
        let Some(y) = first_row
            .checked_add(row)
            .and_then(|y| usize::try_from(y).ok())
            .filter(|&y| y < frame.height)
        else {
            continue;
        };
        for (x, pixel) in line.iter_mut().enumerate() {
            let (u, v) = frame.at(x, y);
            let color = scene.shade(x, u, v);
            let n = noise(x, y);
            // A conversion to u8 saturates, NaN becomes 0.
            let [r, g, b] = color.map(|c| u32::from((c + n) as u8));
            *pixel = 0xFF00_0000 | r << 16 | g << 8 | b;
        }
        if let Some(target) = surface.row_mut(row).get_mut(..width) {
            target.copy_from_slice(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_wallpaper_is_opaque_deterministic_and_calm() {
        for wallpaper in Wallpaper::ALL {
            for colors in [WallpaperColors::light(), WallpaperColors::dark()] {
                let a = wallpaper.to_surface(160, 90, &colors).unwrap();
                let b = wallpaper.to_surface(160, 90, &colors).unwrap();
                assert_eq!(a.pixels(), b.pixels(), "{}", wallpaper.name());

                let base = colors.base.luminance();
                let (mut sum, mut different) = (0.0, 0);
                for &p in a.pixels() {
                    assert_eq!(p >> 24, 255);
                    let c = Color::from_premultiplied(p);
                    sum += c.luminance();
                    different += usize::from(
                        c != a
                            .pixels()
                            .first()
                            .map_or(c, |&f| Color::from_premultiplied(f)),
                    );
                }
                let mean = sum / a.pixels().len() as f32;
                // Close to the ground on average, and not one flat colour.
                let ratio = (mean.max(base) + 0.05) / (mean.min(base) + 0.05);
                assert!(ratio < 1.25, "{}: {ratio}", wallpaper.name());
                assert!(different > 1000, "{}: {different}", wallpaper.name());
            }
        }
    }

    #[test]
    fn odd_sizes_work() {
        let colors = WallpaperColors::dark();
        for wallpaper in Wallpaper::ALL {
            for (w, h) in [(1, 1), (3, 500), (700, 2), (101, 57)] {
                assert!(wallpaper.to_surface(w, h, &colors).is_some());
            }
            assert!(wallpaper.to_surface(0, 10, &colors).is_none());
            assert!(wallpaper.to_surface(10, -1, &colors).is_none());
            assert!(wallpaper.to_surface(1 << 20, 10, &colors).is_none());
        }
    }

    #[test]
    fn a_borrowed_surface_with_padding_keeps_the_padding() {
        let mut pixels = alloc::vec![0x1234_5678u32; 80 * 20];
        let mut surface = Surface::borrowed(&mut pixels, 64, 20, 80).unwrap();
        Wallpaper::Strata.render(&mut surface, &WallpaperColors::light());
        assert!(pixels.chunks(80).all(|row| {
            row[..64].iter().all(|&p| p >> 24 == 255) && row[64..].iter().all(|&p| p == 0x1234_5678)
        }));
    }

    #[test]
    fn nearest_point_lies_on_the_ellipse() {
        for (x, y) in [(50.0, 3.0), (-2.0, 40.0), (1.0, -1.0), (30.0, -30.0)] {
            let (cx, cy) = nearest_on_ellipse(x, y, 40.0, 20.0);
            let on = (cx / 40.0) * (cx / 40.0) + (cy / 20.0) * (cy / 20.0);
            assert!((on - 1.0).abs() < 1.0e-3, "{x} {y}: {on}");
            // No point of a fine walk around the ellipse is nearer.
            let found = length(x - cx, y - cy);
            for i in 0..3600 {
                let t = i as f32 * core::f32::consts::TAU / 3600.0;
                let d = length(x - 40.0 * libm::cosf(t), y - 20.0 * libm::sinf(t));
                assert!(found <= d + 0.05, "{x} {y}: {found} > {d}");
            }
        }
    }

    #[test]
    fn bands_join_into_the_same_picture() {
        fn shared<T: Send + Sync>(_: &T) {}
        let colors = WallpaperColors::light();
        for wallpaper in Wallpaper::ALL {
            let whole = wallpaper.to_surface(96, 61, &colors).unwrap();
            let painter = wallpaper.painter(96, 61, &colors).unwrap();
            shared(&painter);
            let mut pixels = alloc::vec![0u32; 96 * 61];
            for (i, chunk) in pixels.chunks_mut(96 * 8).enumerate() {
                let rows = (chunk.len() / 96) as i32;
                let mut band = Surface::borrowed(chunk, 96, rows, 96).unwrap();
                painter.paint(&mut band, i as i32 * 8);
            }
            assert_eq!(pixels, whole.pixels(), "{}", wallpaper.name());
            // Lines outside the picture stay as they were.
            let mut extra = Surface::new(100, 4);
            painter.paint(&mut extra, 59);
            assert_eq!(extra.get(0, 1).unwrap() >> 24, 255);
            assert_eq!(extra.get(0, 2), Some(0));
            assert_eq!(extra.get(96, 0), Some(0));
            painter.paint(&mut extra, i32::MIN);
            painter.paint(&mut extra, i32::MAX);
        }
    }

    #[test]
    fn names_work_both_ways() {
        for w in Wallpaper::ALL {
            assert_eq!(Wallpaper::from_name(w.id()), Some(w));
            assert_eq!(Wallpaper::from_name(w.name()), Some(w));
        }
        assert_eq!(Wallpaper::from_name("photo.png"), None);
    }
}
