//! Wallpaper decoding, aspect-fill scaling, QOI disk caching and background rendering.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use fe_gfx::{Color, Image as GfxImage, LinearGradient, Point, RectF, Surface};
use fe_image::{Format, Image, Limits};
use fe_theme::{Accent, Theme, ThemeId, Wallpaper, WallpaperColors};
use fe_ui::{MenuItem, Ui};
use fe_ulib::{fs, path};

use crate::config::fnv1a_64;
use crate::config::round_f32;

/// Maximum wallpaper image file size accepted from disk (32 MiB).
const MAX_WALLPAPER_FILE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum wallpaper decode dimensions (4096 x 4096) to bound memory use.
const MAX_WALLPAPER_DIM: u32 = 4096;

/// Parsed wallpaper specification from `appearance.conf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WallpaperSource {
    /// Procedural wallpaper computed by `fe-theme`.
    Computed(Wallpaper),
    /// Flat solid color (`solid:#RRGGBB`).
    Solid(Color),
    /// Two-stop linear gradient (`gradient:#RRGGBB,#RRGGBB`).
    Gradient {
        /// Starting color at the top-left.
        start: Color,
        /// Ending color at the bottom-right.
        end: Color,
    },
    /// User picture file path (PNG, JPEG, QOI, BMP, GIF or PNM).
    ImageFile(String),
}

impl WallpaperSource {
    /// Parses a wallpaper setting string. Empty or unrecognized non-path names default to `CorePlane`.
    pub fn parse(spec: &str) -> WallpaperSource {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return WallpaperSource::Computed(Wallpaper::CorePlane);
        }
        if let Some(wp) = Wallpaper::from_name(trimmed) {
            return WallpaperSource::Computed(wp);
        }
        if let Some(hex) = trimmed
            .strip_prefix("solid:")
            .or_else(|| trimmed.strip_prefix("SOLID:"))
            && let Some(color) = parse_hex_color(hex)
        {
            return WallpaperSource::Solid(color);
        }
        if let Some(rest) = trimmed
            .strip_prefix("gradient:")
            .or_else(|| trimmed.strip_prefix("GRADIENT:"))
            && let Some((a, b)) = rest.split_once(',')
            && let (Some(start), Some(end)) = (parse_hex_color(a), parse_hex_color(b))
        {
            return WallpaperSource::Gradient { start, end };
        }
        if trimmed.contains('/') || trimmed.contains('.') {
            return WallpaperSource::ImageFile(trimmed.to_string());
        }
        WallpaperSource::Computed(Wallpaper::CorePlane)
    }

    /// Returns true if this wallpaper changes automatically when the active theme or accent changes.
    pub fn is_theme_reactive(&self) -> bool {
        matches!(self, WallpaperSource::Computed(_))
    }

    /// Canonical string representation suitable for `appearance.conf`.
    pub fn to_spec_string(&self) -> String {
        match self {
            WallpaperSource::Computed(w) => w.id().to_string(),
            WallpaperSource::Solid(c) => format!("solid:#{:02X}{:02X}{:02X}", c.r, c.g, c.b),
            WallpaperSource::Gradient { start, end } => format!(
                "gradient:#{:02X}{:02X}{:02X},#{:02X}{:02X}{:02X}",
                start.r, start.g, start.b, end.r, end.g, end.b
            ),
            WallpaperSource::ImageFile(p) => p.clone(),
        }
    }
}

/// Parses `#RRGGBB` or `RRGGBB` into an opaque [`Color`].
pub fn parse_hex_color(raw: &str) -> Option<Color> {
    let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u32::from_str_radix(s, 16).ok()?;
    Some(Color::hex(val))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheKey {
    spec: String,
    theme_id: ThemeId,
    accent: Accent,
    width: u32,
    height: u32,
}

/// Actions emitted by the desktop wallpaper surface (such as context menu clicks).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WallpaperAction {
    /// Cycle to the next built-in computed wallpaper.
    CycleWallpaper,
    /// Launch the terminal application.
    OpenTerminal,
    /// Open appearance settings.
    OpenSettings,
}

/// Manages wallpaper rendering, aspect-fill scaling, in-memory caching and QOI disk caching.
pub struct WallpaperManager {
    spec: String,
    source: WallpaperSource,
    cache_dir: Option<String>,
    cached_key: Option<CacheKey>,
    cached_image: Option<Image>,
    render_count: u64,
    disk_cache_hits: u64,
    context_menu_open: bool,
    context_menu_pos: Point,
}

impl Default for WallpaperManager {
    fn default() -> WallpaperManager {
        WallpaperManager::new(Wallpaper::CorePlane.id(), None)
    }
}

impl WallpaperManager {
    /// Creates a wallpaper manager with initial `spec` and optional QOI cache directory (`~/.cache`).
    pub fn new(spec: &str, cache_dir: Option<String>) -> WallpaperManager {
        let source = WallpaperSource::parse(spec);
        WallpaperManager {
            spec: spec.trim().to_string(),
            source,
            cache_dir,
            cached_key: None,
            cached_image: None,
            render_count: 0,
            disk_cache_hits: 0,
            context_menu_open: false,
            context_menu_pos: Point::new(0.0, 0.0),
        }
    }

    /// Updates the wallpaper specification string, invalidating the cache if changed.
    pub fn set_spec(&mut self, spec: &str) -> bool {
        let trimmed = spec.trim();
        if self.spec == trimmed {
            return false;
        }
        self.spec = trimmed.to_string();
        self.source = WallpaperSource::parse(trimmed);
        self.cached_key = None;
        self.cached_image = None;
        true
    }

    /// Active parsed [`WallpaperSource`].
    pub fn source(&self) -> &WallpaperSource {
        &self.source
    }

    /// Active raw specification string.
    pub fn spec(&self) -> &str {
        &self.spec
    }

    /// Number of times a wallpaper image was rendered or decoded on cache miss.
    pub fn render_count(&self) -> u64 {
        self.render_count
    }

    /// Number of times a cached QOI file satisfied a cache miss from disk.
    pub fn disk_cache_hits(&self) -> u64 {
        self.disk_cache_hits
    }

    /// Cycles through the four built-in computed wallpapers and returns the new wallpaper id.
    pub fn cycle_computed(&mut self) -> &'static str {
        let next = match self.source {
            WallpaperSource::Computed(current) => {
                let idx = Wallpaper::ALL
                    .iter()
                    .position(|&w| w == current)
                    .unwrap_or(0);
                Wallpaper::ALL[(idx + 1) % Wallpaper::ALL.len()]
            }
            _ => Wallpaper::CorePlane,
        };
        let id = next.id();
        self.set_spec(id);
        id
    }

    /// Ensures the cached wallpaper matches `(width, height, theme)` and returns it.
    pub fn ensure_image(&mut self, width: u32, height: u32, theme: &Theme) -> Option<&Image> {
        let width = width.clamp(1, MAX_WALLPAPER_DIM);
        let height = height.clamp(1, MAX_WALLPAPER_DIM);
        let key = CacheKey {
            spec: self.spec.clone(),
            theme_id: theme.id,
            accent: theme.accent,
            width,
            height,
        };
        if self.cached_key.as_ref() == Some(&key) && self.cached_image.is_some() {
            return self.cached_image.as_ref();
        }

        // Try QOI disk cache for computed wallpapers (and image files keyed by source mtime/len).
        if let Some(cache_path) = self.disk_cache_path(&key)
            && let Some(loaded) = load_qoi_cache(&cache_path, width, height)
        {
            self.disk_cache_hits = self.disk_cache_hits.saturating_add(1);
            self.cached_key = Some(key);
            self.cached_image = Some(loaded);
            return self.cached_image.as_ref();
        }

        let image = self.render_fresh(width, height, theme);
        if let Some(cache_path) = self.disk_cache_path(&key) {
            save_qoi_cache(&cache_path, &image);
        }
        self.render_count = self.render_count.saturating_add(1);
        self.cached_key = Some(key);
        self.cached_image = Some(image);
        self.cached_image.as_ref()
    }

    fn disk_cache_path(&self, key: &CacheKey) -> Option<String> {
        let dir = self.cache_dir.as_deref()?;
        let mut fingerprint = format!(
            "wp-v1|{}|{}|{}|{}x{}",
            key.spec,
            key.theme_id.id(),
            key.accent.id(),
            key.width,
            key.height
        );
        if let WallpaperSource::ImageFile(ref file_path) = self.source
            && let Ok(meta) = fs::metadata(file_path)
        {
            let mtime = meta.modified().ok().map_or(0, |t| t.unix_nanos());
            fingerprint.push_str(&format!("|{}|{}", meta.len(), mtime));
        }
        let hash = fnv1a_64(fingerprint.as_bytes());
        Some(path::join(dir, &format!("ferrite-wp-{hash:016x}.qoi")))
    }

    fn render_fresh(&self, width: u32, height: u32, theme: &Theme) -> Image {
        match &self.source {
            WallpaperSource::Computed(wp) => render_computed(*wp, width, height, theme),
            WallpaperSource::Solid(color) => Image::filled(width, height, color.premultiplied())
                .unwrap_or_else(|_| fallback_solid(width, height, theme.colors.desktop)),
            WallpaperSource::Gradient { start, end } => {
                render_gradient(*start, *end, width, height)
            }
            WallpaperSource::ImageFile(file_path) => {
                decode_and_scale_image_file(file_path, width, height)
                    .unwrap_or_else(|| render_computed(Wallpaper::CorePlane, width, height, theme))
            }
        }
    }

    /// Paints the wallpaper across `rect` in `ui` and handles right-click desktop context menu.
    pub fn show(
        &mut self,
        ui: &mut Ui<'_>,
        rect: RectF,
        allow_context_menu: bool,
    ) -> Option<WallpaperAction> {
        let scale = ui.scale();
        let px_w = (round_f32(rect.w * scale)).clamp(1, MAX_WALLPAPER_DIM as i32) as u32;
        let px_h = (round_f32(rect.h * scale)).clamp(1, MAX_WALLPAPER_DIM as i32) as u32;
        let theme = *ui.theme();
        if let Some(image) = self.ensure_image(px_w, px_h, &theme).cloned() {
            let mut p = ui.painter();
            p.image(rect, &image);
        } else {
            let mut p = ui.painter();
            p.fill_rect(rect, theme.colors.desktop);
        }

        if !allow_context_menu {
            self.context_menu_open = false;
            return None;
        }

        let id = ui.make_id("desktop_wallpaper_bg");
        let resp = ui.interact(id, rect, false);
        if resp.secondary_clicked {
            self.context_menu_open = true;
            self.context_menu_pos = ui.input().pointer.pos.unwrap_or(Point::new(0.0, 0.0));
            ui.request_repaint();
        }

        if self.context_menu_open {
            let items = vec![
                MenuItem::new("Next wallpaper").icon("palette"),
                MenuItem::new("Open terminal").icon("terminal"),
                MenuItem::new("Appearance settings").icon("settings"),
            ];
            let anchor = RectF::new(self.context_menu_pos.x, self.context_menu_pos.y, 1.0, 1.0);
            if let Some(idx) = ui.context_menu_at(
                fe_ui::Id::new("wallpaper.ctx_menu"),
                anchor,
                &mut self.context_menu_open,
                &items,
            ) {
                return match idx {
                    0 => Some(WallpaperAction::CycleWallpaper),
                    1 => Some(WallpaperAction::OpenTerminal),
                    2 => Some(WallpaperAction::OpenSettings),
                    _ => None,
                };
            }
        }
        None
    }
}

fn render_computed(wp: Wallpaper, width: u32, height: u32, theme: &Theme) -> Image {
    let colors = WallpaperColors::for_theme(theme);
    if let Some(surface) = wp.to_surface(width as i32, height as i32, &colors) {
        return surface_to_image(&surface)
            .unwrap_or_else(|| fallback_solid(width, height, theme.colors.desktop));
    }
    fallback_solid(width, height, theme.colors.desktop)
}

fn render_gradient(start: Color, end: Color, width: u32, height: u32) -> Image {
    let w = width as i32;
    let h = height as i32;
    let Some(mut surface) = Surface::try_new(w, h) else {
        return fallback_solid(width, height, start);
    };
    {
        let mut canvas = surface.canvas();
        let grad = LinearGradient::new(
            (0.0, 0.0),
            (w as f32, h as f32),
            &[(0.0, start), (1.0, end)],
        );
        canvas.fill_rect(RectF::new(0.0, 0.0, w as f32, h as f32), &grad);
    }
    surface_to_image(&surface).unwrap_or_else(|| fallback_solid(width, height, start))
}

fn decode_and_scale_image_file(file_path: &str, target_w: u32, target_h: u32) -> Option<Image> {
    let meta = fs::metadata(file_path).ok()?;
    if meta.len() as usize > MAX_WALLPAPER_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(file_path).ok()?;
    let limits = Limits {
        max_width: MAX_WALLPAPER_DIM,
        max_height: MAX_WALLPAPER_DIM,
        max_pixels: u64::from(MAX_WALLPAPER_DIM) * u64::from(MAX_WALLPAPER_DIM),
        max_memory: 96 * 1024 * 1024,
        max_frames: 1,
    };
    let decoded = fe_image::decode(&bytes, &limits).ok()?;
    scale_cover(&decoded.image, target_w, target_h)
}

/// Scales `src` preserving aspect ratio to completely cover `(target_w, target_h)` (center crop).
pub fn scale_cover(src: &Image, target_w: u32, target_h: u32) -> Option<Image> {
    if src.width == 0 || src.height == 0 || target_w == 0 || target_h == 0 {
        return None;
    }
    if src.width == target_w && src.height == target_h {
        return Some(src.clone());
    }
    let sw = src.width as f32;
    let sh = src.height as f32;
    let tw = target_w as f32;
    let th = target_h as f32;
    let scale = (tw / sw).max(th / sh);
    let draw_w = sw * scale;
    let draw_h = sh * scale;
    let ox = (tw - draw_w) * 0.5;
    let oy = (th - draw_h) * 0.5;

    let mut surface = Surface::try_new(target_w as i32, target_h as i32)?;
    let gfx_src = GfxImage::new(
        &src.pixels,
        src.width as i32,
        src.height as i32,
        src.width as usize,
    )?;
    {
        let mut canvas = surface.canvas();
        canvas.draw_image(&gfx_src, RectF::new(ox, oy, draw_w, draw_h));
    }
    surface_to_image(&surface)
}

fn surface_to_image(surface: &Surface<'_>) -> Option<Image> {
    let w = u32::try_from(surface.width()).ok()?;
    let h = u32::try_from(surface.height()).ok()?;
    let mut pixels = Vec::with_capacity(w as usize * h as usize);
    for y in 0..surface.height() {
        let row = surface.row(y);
        pixels.extend_from_slice(&row[..w as usize]);
    }
    Image::from_pixels(w, h, pixels).ok()
}

fn fallback_solid(width: u32, height: u32, color: Color) -> Image {
    Image::filled(width, height, color.premultiplied()).unwrap_or_else(|_| {
        Image::filled(1, 1, color.premultiplied()).unwrap_or_else(|_| unreachable!())
    })
}

fn load_qoi_cache(file_path: &str, expected_w: u32, expected_h: u32) -> Option<Image> {
    let meta = fs::metadata(file_path).ok()?;
    if meta.len() as usize > MAX_WALLPAPER_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(file_path).ok()?;
    if fe_image::detect(&bytes) != Some(Format::Qoi) {
        return None;
    }
    let limits = Limits {
        max_width: MAX_WALLPAPER_DIM,
        max_height: MAX_WALLPAPER_DIM,
        max_pixels: u64::from(MAX_WALLPAPER_DIM) * u64::from(MAX_WALLPAPER_DIM),
        max_memory: 96 * 1024 * 1024,
        max_frames: 1,
    };
    let decoded = fe_image::decode(&bytes, &limits).ok()?;
    if decoded.image.width == expected_w && decoded.image.height == expected_h {
        Some(decoded.image)
    } else {
        None
    }
}

fn save_qoi_cache(file_path: &str, image: &Image) {
    if let Some(parent) = path::parent(file_path)
        && !parent.is_empty()
        && parent != "/"
    {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(encoded) = fe_image::encode(image, Format::Qoi) {
        let _ = fs::write_atomic(file_path, &encoded);
    }
}
