//! Image transforms, viewport compositing, thumbnails, atomic save, trash, and wallpaper.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use fe_image::{Format, Image, JpegOptions, PngCompression, Subsampling};
use fe_ulib::fs::{self, OpenOptions};
use fe_ulib::io::{Read, Write};
use fe_ulib::{path, process};

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Maximum file size accepted when reading an image from disk (64 MiB).
pub const MAX_IMAGE_FILE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum decode dimension in pixels along either axis.
pub const MAX_IMAGE_DIM: u32 = 8192;
/// Minimum zoom factor (5 %).
pub const MIN_ZOOM: f32 = 0.05;
/// Maximum zoom factor (1600 %).
pub const MAX_ZOOM: f32 = 16.0;
/// Thumbnail logical width in pixels.
pub const THUMB_W: u32 = 80;
/// Thumbnail logical height in pixels.
pub const THUMB_H: u32 = 58;

/// How the active image is fitted inside the viewer canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomMode {
    /// Fit entire image within the viewport (never upscaling small images above 100 % unless zoomed).
    Fit,
    /// Display at 1:1 actual image pixels (100 %).
    ActualSize,
    /// Explicit user-controlled zoom factor.
    Custom,
}

/// Lossless orthogonal rotation and flip state applied to the viewed image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Orientation {
    /// Clockwise 90-degree quarter-turns (`0`, `1`, `2`, `3`).
    pub quarter_turns: u8,
    /// Horizontal mirror applied after rotation.
    pub flip_h: bool,
    /// Vertical mirror applied after rotation.
    pub flip_v: bool,
}

impl Orientation {
    /// Identity orientation (no rotation or flip).
    pub const fn identity() -> Self {
        Self {
            quarter_turns: 0,
            flip_h: false,
            flip_v: false,
        }
    }

    /// True if no rotation or flip is active.
    pub const fn is_identity(self) -> bool {
        (self.quarter_turns & 3) == 0 && !self.flip_h && !self.flip_v
    }

    /// Rotates 90 degrees clockwise in display space.
    pub fn rotate_cw(&mut self) {
        if self.flip_h ^ self.flip_v {
            self.quarter_turns = (self.quarter_turns + 3) & 3;
        } else {
            self.quarter_turns = (self.quarter_turns + 1) & 3;
        }
    }

    /// Rotates 90 degrees counter-clockwise in display space.
    pub fn rotate_ccw(&mut self) {
        if self.flip_h ^ self.flip_v {
            self.quarter_turns = (self.quarter_turns + 1) & 3;
        } else {
            self.quarter_turns = (self.quarter_turns + 3) & 3;
        }
    }

    /// Flips horizontally in display space.
    pub fn toggle_flip_h(&mut self) {
        self.flip_h = !self.flip_h;
    }

    /// Flips vertically in display space.
    pub fn toggle_flip_v(&mut self) {
        self.flip_v = !self.flip_v;
    }

    /// Returns the display `(width, height)` after applying this orientation.
    pub const fn dimensions(self, src_w: u32, src_h: u32) -> (u32, u32) {
        if (self.quarter_turns & 1) == 1 {
            (src_h, src_w)
        } else {
            (src_w, src_h)
        }
    }

    /// Human-readable description of the current transform.
    pub fn describe(self) -> String {
        let deg = u32::from(self.quarter_turns & 3) * 90;
        let mut parts = Vec::new();
        if deg != 0 {
            parts.push(format!("{deg} deg"));
        }
        if self.flip_h {
            parts.push(String::from("Flip H"));
        }
        if self.flip_v {
            parts.push(String::from("Flip V"));
        }
        if parts.is_empty() {
            String::from("Normal")
        } else {
            parts.join(", ")
        }
    }

    /// Maps a display coordinate `(dx, dy)` inside `dimensions(src_w, src_h)` back to source `(sx, sy)`.
    #[inline]
    pub fn map_dst_to_src(self, dx: u32, dy: u32, src_w: u32, src_h: u32) -> (u32, u32) {
        let (dw, dh) = self.dimensions(src_w, src_h);
        let x1 = if self.flip_h { dw - 1 - dx } else { dx };
        let y1 = if self.flip_v { dh - 1 - dy } else { dy };
        match self.quarter_turns & 3 {
            0 => (x1, y1),
            1 => (y1, src_h - 1 - x1),
            2 => (src_w - 1 - x1, src_h - 1 - y1),
            _ => (src_w - 1 - y1, x1),
        }
    }
}

/// Applies `orient` to produce a new materialized [`Image`] (used for Save As).
pub fn apply_orientation(src: &Image, orient: Orientation) -> Image {
    if orient.is_identity() || src.width == 0 || src.height == 0 {
        return src.clone();
    }
    let (dw, dh) = orient.dimensions(src.width, src.height);
    let mut pixels = vec![0u32; (dw as usize).saturating_mul(dh as usize)];
    let sw = src.width as usize;
    let dw_u = dw as usize;
    for dy in 0..dh {
        let row_off = dy as usize * dw_u;
        for dx in 0..dw {
            let (sx, sy) = orient.map_dst_to_src(dx, dy, src.width, src.height);
            pixels[row_off + dx as usize] = src.pixels[sy as usize * sw + sx as usize];
        }
    }
    Image::from_pixels(dw, dh, pixels).unwrap_or_else(|_| src.clone())
}

/// Computes the zoom scale that fits an image `(img_w, img_h)` inside viewport `(vp_w, vp_h)`.
pub fn compute_fit_zoom(img_w: u32, img_h: u32, vp_w: f32, vp_h: f32) -> f32 {
    if img_w == 0 || img_h == 0 || vp_w <= 1.0 || vp_h <= 1.0 {
        return 1.0;
    }
    let pad = 24.0;
    let avail_w = (vp_w - pad).max(32.0);
    let avail_h = (vp_h - pad).max(32.0);
    let zx = avail_w / img_w as f32;
    let zy = avail_h / img_h as f32;
    zx.min(zy).clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Computes the updated `(new_zoom, new_pan_x, new_pan_y)` when zooming around pointer `(px, py)`
/// relative to the viewport center `(cx, cy)`.
#[allow(clippy::too_many_arguments)]
pub fn zoom_at_pointer(
    old_zoom: f32,
    target_zoom: f32,
    pan_x: f32,
    pan_y: f32,
    pointer_x: f32,
    pointer_y: f32,
    center_x: f32,
    center_y: f32,
) -> (f32, f32, f32) {
    let new_zoom = target_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    if old_zoom <= 0.0 || (new_zoom - old_zoom).abs() < 1e-6 {
        return (new_zoom, pan_x, pan_y);
    }
    let rel_x = pointer_x - center_x;
    let rel_y = pointer_y - center_y;
    let ratio = new_zoom / old_zoom;
    let new_pan_x = rel_x - (rel_x - pan_x) * ratio;
    let new_pan_y = rel_y - (rel_y - pan_y) * ratio;
    (new_zoom, new_pan_x, new_pan_y)
}

/// Clamps pan offsets so the image never disappears completely off-screen.
pub fn clamp_pan(
    pan_x: f32,
    pan_y: f32,
    img_w: u32,
    img_h: u32,
    zoom: f32,
    vp_w: f32,
    vp_h: f32,
) -> (f32, f32) {
    let disp_w = img_w as f32 * zoom;
    let disp_h = img_h as f32 * zoom;
    let max_x = ((disp_w - vp_w) * 0.5).max(0.0) + 48.0;
    let max_y = ((disp_h - vp_h) * 0.5).max(0.0) + 48.0;
    let cx = if disp_w <= vp_w {
        0.0
    } else {
        pan_x.clamp(-max_x, max_x)
    };
    let cy = if disp_h <= vp_h {
        0.0
    } else {
        pan_y.clamp(-max_y, max_y)
    };
    (cx, cy)
}

/// Composites the visible portion of `src` (under `orient`, `zoom`, `pan`) into a viewport-sized
/// premultiplied [`Image`], with a transparency checkerboard behind non-opaque pixels.
///
/// Only viewport pixels that intersect the image are sampled, so panning and zooming huge
/// images remains O(viewport_pixels).
#[allow(clippy::too_many_arguments)]
pub fn render_viewport_tile(
    src: &Image,
    orient: Orientation,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    vp_w: u32,
    vp_h: u32,
    checker_a: u32,
    checker_b: u32,
    bg_color: u32,
) -> Image {
    let vw = vp_w.max(1);
    let vh = vp_h.max(1);
    let mut pixels = vec![bg_color; (vw as usize).saturating_mul(vh as usize)];
    if src.width == 0 || src.height == 0 || zoom <= 0.0 {
        return Image::from_pixels(vw, vh, pixels).unwrap_or_else(|_| Image::new(1, 1).unwrap());
    }

    let (dw, dh) = orient.dimensions(src.width, src.height);
    let disp_w = dw as f32 * zoom;
    let disp_h = dh as f32 * zoom;
    let origin_x = (vw as f32 - disp_w) * 0.5 + pan_x;
    let origin_y = (vh as f32 - disp_h) * 0.5 + pan_y;

    let x0 = floor_i32(origin_x).clamp(0, vw as i32) as u32;
    let y0 = floor_i32(origin_y).clamp(0, vh as i32) as u32;
    let x1 = ceil_i32(origin_x + disp_w).clamp(0, vw as i32) as u32;
    let y1 = ceil_i32(origin_y + disp_h).clamp(0, vh as i32) as u32;
    if x0 >= x1 || y0 >= y1 {
        return Image::from_pixels(vw, vh, pixels).unwrap_or_else(|_| Image::new(1, 1).unwrap());
    }

    let inv_zoom = 1.0 / zoom;
    let bilinear = zoom < 1.0 && dw > 1 && dh > 1;
    let sw = src.width as usize;
    let vw_u = vw as usize;
    let opaque = src.is_opaque();

    for py in y0..y1 {
        let fy = (py as f32 + 0.5 - origin_y) * inv_zoom - 0.5;
        let row_off = py as usize * vw_u;
        let cy_cell = (py >> 3) & 1;

        for px in x0..x1 {
            let fx = (px as f32 + 0.5 - origin_x) * inv_zoom - 0.5;
            let sample = if bilinear {
                sample_bilinear_oriented(src, orient, dw, dh, fx, fy)
            } else {
                let ix = round_clamp(fx, dw);
                let iy = round_clamp(fy, dh);
                let (sx, sy) = orient.map_dst_to_src(ix, iy, src.width, src.height);
                src.pixels[sy as usize * sw + sx as usize]
            };

            let out_px = if opaque || (sample >> 24) == 0xFF {
                sample
            } else {
                let checker = if ((px >> 3) & 1) == cy_cell {
                    checker_a
                } else {
                    checker_b
                };
                blend_premul_over_opaque(sample, checker)
            };
            pixels[row_off + px as usize] = out_px;
        }
    }

    Image::from_pixels(vw, vh, pixels).unwrap_or_else(|_| Image::new(1, 1).unwrap())
}

#[inline]
fn round_clamp(v: f32, limit: u32) -> u32 {
    if v <= 0.0 {
        0
    } else if v >= (limit - 1) as f32 {
        limit - 1
    } else {
        (v + 0.5) as u32
    }
}

#[inline]
fn sample_bilinear_oriented(
    src: &Image,
    orient: Orientation,
    dw: u32,
    dh: u32,
    fx: f32,
    fy: f32,
) -> u32 {
    let x = fx.clamp(0.0, (dw - 1) as f32);
    let y = fy.clamp(0.0, (dh - 1) as f32);
    let x0 = x as u32;
    let y0 = y as u32;
    let x1 = (x0 + 1).min(dw - 1);
    let y1 = (y0 + 1).min(dh - 1);
    let tx = ((x - x0 as f32) * 256.0) as u32;
    let ty = ((y - y0 as f32) * 256.0) as u32;
    let itx = 256 - tx;
    let ity = 256 - ty;

    let sw = src.width as usize;
    let (sx00, sy00) = orient.map_dst_to_src(x0, y0, src.width, src.height);
    let (sx10, sy10) = orient.map_dst_to_src(x1, y0, src.width, src.height);
    let (sx01, sy01) = orient.map_dst_to_src(x0, y1, src.width, src.height);
    let (sx11, sy11) = orient.map_dst_to_src(x1, y1, src.width, src.height);

    let p00 = src.pixels[sy00 as usize * sw + sx00 as usize];
    let p10 = src.pixels[sy10 as usize * sw + sx10 as usize];
    let p01 = src.pixels[sy01 as usize * sw + sx01 as usize];
    let p11 = src.pixels[sy11 as usize * sw + sx11 as usize];

    let w00 = itx * ity;
    let w10 = tx * ity;
    let w01 = itx * ty;
    let w11 = tx * ty;

    let a = (((p00 >> 24) & 0xFF) * w00
        + ((p10 >> 24) & 0xFF) * w10
        + ((p01 >> 24) & 0xFF) * w01
        + ((p11 >> 24) & 0xFF) * w11
        + 32_768)
        >> 16;
    let r = (((p00 >> 16) & 0xFF) * w00
        + ((p10 >> 16) & 0xFF) * w10
        + ((p01 >> 16) & 0xFF) * w01
        + ((p11 >> 16) & 0xFF) * w11
        + 32_768)
        >> 16;
    let g = (((p00 >> 8) & 0xFF) * w00
        + ((p10 >> 8) & 0xFF) * w10
        + ((p01 >> 8) & 0xFF) * w01
        + ((p11 >> 8) & 0xFF) * w11
        + 32_768)
        >> 16;
    let b = ((p00 & 0xFF) * w00
        + (p10 & 0xFF) * w10
        + (p01 & 0xFF) * w01
        + (p11 & 0xFF) * w11
        + 32_768)
        >> 16;
    ((a.min(255)) << 24) | ((r.min(255)) << 16) | ((g.min(255)) << 8) | b.min(255)
}

/// Composites premultiplied `src` over opaque `dst`.
#[inline]
pub fn blend_premul_over_opaque(src: u32, dst: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return src;
    }
    let inv = 255 - sa;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (sr + ((dr * inv + 127) / 255)).min(255);
    let g = (sg + ((dg * inv + 127) / 255)).min(255);
    let b = (sb + ((db * inv + 127) / 255)).min(255);
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

/// Generates an aspect-fitted thumbnail of `src` at `(max_w, max_h)`.
pub fn make_thumbnail(src: &Image, max_w: u32, max_h: u32) -> Image {
    if src.width == 0 || src.height == 0 || max_w == 0 || max_h == 0 {
        return Image::new(1, 1).unwrap();
    }
    let scale = (max_w as f32 / src.width as f32).min(max_h as f32 / src.height as f32);
    let tw = ((src.width as f32 * scale) as u32).clamp(1, max_w);
    let th = ((src.height as f32 * scale) as u32).clamp(1, max_h);
    let mut pixels = vec![0u32; (tw as usize).saturating_mul(th as usize)];
    let sw = src.width as usize;
    let tw_u = tw as usize;
    for y in 0..th {
        let sy = ((y as u64 * src.height as u64) / th as u64).min(src.height as u64 - 1) as usize;
        let dst_row = y as usize * tw_u;
        let src_row = sy * sw;
        for x in 0..tw {
            let sx = ((x as u64 * src.width as u64) / tw as u64).min(src.width as u64 - 1) as usize;
            pixels[dst_row + x as usize] = src.pixels[src_row + sx];
        }
    }
    Image::from_pixels(tw, th, pixels).unwrap_or_else(|_| Image::new(1, 1).unwrap())
}

/// Explains an [`fe_image::Error`] in plain, friendly language for users.
pub fn describe_decode_error(err: &fe_image::Error) -> String {
    match err {
        fe_image::Error::UnknownFormat => String::from(
            "This file is not a supported image format (PNG, JPEG, GIF, BMP, QOI, or PPM).",
        ),
        fe_image::Error::Damaged(detail) => {
            format!("This image file appears damaged and could not be decoded ({detail}).")
        }
        fe_image::Error::Unsupported(feature) => {
            format!("This image uses an unsupported format feature ({feature}).")
        }
        fe_image::Error::TooLarge => {
            String::from("This image exceeds the safe viewer size or memory limit.")
        }
        fe_image::Error::OutOfMemory => {
            String::from("There is not enough memory available to decode this image.")
        }
        fe_image::Error::Truncated => {
            String::from("This image file ends unexpectedly and appears incomplete.")
        }
        fe_image::Error::InvalidArgument(msg) => {
            format!("Invalid image operation ({msg}).")
        }
    }
}

/// Resolves `file_path` to an absolute normalized path using `current_dir` when relative.
pub fn resolve_absolute_path(file_path: &str) -> String {
    let trimmed = file_path.trim();
    let combined = if trimmed.starts_with('/') {
        String::from(trimmed)
    } else if let Ok(cwd) = fe_ulib::env::current_dir() {
        path::join(&cwd, trimmed)
    } else {
        String::from(trimmed)
    };
    let mut parts: Vec<&str> = Vec::new();
    let is_abs = combined.starts_with('/');
    for seg in combined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if !parts.is_empty() && parts.last() != Some(&"..") {
                    parts.pop();
                } else if !is_abs {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    if is_abs {
        if parts.is_empty() {
            String::from("/")
        } else {
            format!("/{}", parts.join("/"))
        }
    } else if parts.is_empty() {
        String::from(".")
    } else {
        parts.join("/")
    }
}

/// Reads up to `max_bytes` from a regular file using a bounded streaming loop (no TOCTOU/OOM).
pub fn read_bounded_file(file_path: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut file =
        fs::File::open(file_path).map_err(|_| format!("Could not open '{file_path}'."))?;
    let meta = file
        .metadata()
        .map_err(|_| format!("Could not inspect '{file_path}'."))?;
    if meta.is_dir() {
        return Err(format!("'{file_path}' is a folder, not an image file."));
    }
    if !meta.is_file() {
        return Err(format!("'{file_path}' is not a regular file."));
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!(
            "Image file is too large ({} MiB; limit is {} MiB).",
            meta.len() / (1024 * 1024),
            max_bytes / (1024 * 1024)
        ));
    }
    let mut out = Vec::with_capacity((meta.len() as usize).min(max_bytes).min(1024 * 1024));
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let n = file
            .read(&mut chunk)
            .map_err(|_| format!("Could not read '{file_path}'."))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > max_bytes {
            return Err(format!(
                "Image file is too large (limit is {} MiB).",
                max_bytes / (1024 * 1024)
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

/// Encodes `image` in `format` (using `jpeg_quality` for JPEG) and writes it atomically to `dst_path`.
pub fn save_image_as(
    image: &Image,
    orient: Orientation,
    dst_path: &str,
    format: Format,
    jpeg_quality: u8,
) -> Result<(), String> {
    if !format.can_encode() {
        return Err(format!(
            "Saving as {} is not supported. Choose PNG, JPEG, BMP, or QOI.",
            format.name()
        ));
    }
    let transformed = apply_orientation(image, orient);
    let encoded = match format {
        Format::Png => fe_image::encode_png(&transformed, PngCompression::Default),
        Format::Jpeg => fe_image::encode_jpeg(
            &transformed,
            &JpegOptions {
                quality: jpeg_quality.clamp(40, 100),
                subsampling: Subsampling::Auto,
            },
        ),
        Format::Bmp => fe_image::encode_bmp(&transformed),
        Format::Qoi => fe_image::encode_qoi(&transformed),
        _ => return Err(String::from("Unsupported save format.")),
    }
    .map_err(|e| {
        format!(
            "Could not encode {}: {}",
            format.name(),
            describe_decode_error(&e)
        )
    })?;

    atomic_write_bytes(dst_path, &encoded, 0o644)
}

/// Writes `bytes` atomically using an `O_CREAT | O_EXCL` temporary file in the same directory,
/// `fsync`, and `rename`.
pub fn atomic_write_bytes(dst_path: &str, bytes: &[u8], mode: u32) -> Result<(), String> {
    let parent = parent_dir(dst_path);
    if !parent.is_empty() && parent != "/" {
        let _ = fs::create_dir_all(parent);
    }
    let base = basename(dst_path);
    let pid = process::id();

    let mut tmp_path = String::new();
    let mut file_opt = None;
    for _ in 0..32 {
        let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = if parent.is_empty() {
            format!(".{base}.tmp.{pid}.{nonce}")
        } else {
            path::join(parent, &format!(".{base}.tmp.{pid}.{nonce}"))
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&candidate)
        {
            Ok(f) => {
                tmp_path = candidate;
                file_opt = Some(f);
                break;
            }
            Err(fe_abi::Errno::EEXIST) => continue,
            Err(_) => return Err(format!("Could not create temporary file for '{dst_path}'.")),
        }
    }
    let Some(mut file) = file_opt else {
        return Err(format!(
            "Could not allocate temporary file for '{dst_path}'."
        ));
    };

    if file.write_all(bytes).is_err() || file.sync_all().is_err() {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed writing data for '{dst_path}'."));
    }
    drop(file);
    if fs::rename(&tmp_path, dst_path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Could not replace '{dst_path}'."));
    }
    let sync_dir = if parent.is_empty() { "." } else { parent };
    if let Ok(dir) = fs::File::open(sync_dir) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Moves `file_path` into the FreeDesktop Trash directory under `home_dir`
/// (`<home>/.local/share/Trash/{files,info}`), returning the trash destination path.
pub fn move_to_trash(file_path: &str, home_dir: &str) -> Result<String, String> {
    if file_path.is_empty() || file_path == "/" {
        return Err(String::from("Cannot move root path to Trash."));
    }
    let trash_root = path::join(home_dir, ".local/share/Trash");
    let files_dir = path::join(&trash_root, "files");
    let info_dir = path::join(&trash_root, "info");
    fs::create_dir_all(&files_dir).map_err(|_| String::from("Could not create Trash/files."))?;
    fs::create_dir_all(&info_dir).map_err(|_| String::from("Could not create Trash/info."))?;

    let base = basename(file_path);
    let now_sec = fe_ulib::time::SystemTime::now()
        .duration_since(fe_ulib::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let abs_orig = resolve_absolute_path(file_path);

    for attempt in 0u32..1000 {
        let candidate_name = if attempt == 0 {
            String::from(base)
        } else {
            format!("{base}.{attempt}")
        };
        let info_path = path::join(&info_dir, &format!("{candidate_name}.trashinfo"));
        let dst_path = path::join(&files_dir, &candidate_name);

        // Avoid overwriting any orphaned file already present in Trash/files.
        if fs::symlink_metadata(&dst_path).is_ok() {
            continue;
        }

        let mut info_file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_path)
        {
            Ok(f) => f,
            Err(fe_abi::Errno::EEXIST) => continue,
            Err(_) => return Err(String::from("Could not reserve Trash metadata slot.")),
        };

        let encoded_orig = percent_encode_path(&abs_orig);
        let info_body = format!(
            "[Trash Info]\nPath={encoded_orig}\nDeletionDate={}\n",
            format_iso_date(now_sec as i64)
        );
        let ok_write =
            info_file.write_all(info_body.as_bytes()).is_ok() && info_file.sync_all().is_ok();
        drop(info_file);
        if !ok_write {
            let _ = fs::remove_file(&info_path);
            return Err(String::from("Could not write Trash metadata."));
        }

        if fs::rename(&abs_orig, &dst_path).is_ok() {
            return Ok(dst_path);
        }
        // Fallback for cross-device move: bounded regular-file read + atomic copy then remove.
        if let Ok(data) = read_bounded_file(&abs_orig, MAX_IMAGE_FILE_BYTES)
            && atomic_write_bytes(&dst_path, &data, 0o600).is_ok()
        {
            if fs::remove_file(&abs_orig).is_ok() {
                return Ok(dst_path);
            }
            let _ = fs::remove_file(&dst_path);
        }
        let _ = fs::remove_file(&info_path);
        return Err(format!("Could not move '{base}' to Trash."));
    }

    Err(String::from("Could not find a free Trash slot."))
}

/// Sets `image_path` as the desktop wallpaper by atomically updating
/// `<home_dir>/.config/appearance.conf`.
pub fn set_as_wallpaper(image_path: &str, home_dir: &str) -> Result<String, String> {
    let abs_image = resolve_absolute_path(image_path);
    let image_path = abs_image.as_str();
    if image_path.is_empty()
        || image_path.len() > fe_display::MAX_PATH
        || image_path.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(String::from(
            "Wallpaper path contains invalid characters or exceeds length limit.",
        ));
    }
    let conf_path = path::join(home_dir, ".config/appearance.conf");
    let existing = fs::read_to_string(&conf_path).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    let mut replaced = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        if let Some((k, _)) = trimmed.split_once('=')
            && k.trim() == "wallpaper"
        {
            lines.push(format!("wallpaper = {image_path}"));
            replaced = true;
            continue;
        }
        lines.push(String::from(line));
    }
    if !replaced {
        if lines.is_empty() {
            lines.push(String::from("# Ferrite desktop appearance settings"));
        }
        lines.push(format!("wallpaper = {image_path}"));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    atomic_write_bytes(&conf_path, out.as_bytes(), 0o644)?;
    Ok(conf_path)
}

/// Case-insensitive natural ordering (`img2.png` sorts before `img10.png`).
pub fn cmp_natural_ci(a: &str, b: &str) -> core::cmp::Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let i0 = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let j0 = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na = &ab[i0..i];
            let nb = &bb[j0..j];
            let ta = na
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |k| &na[k..]);
            let tb = nb
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |k| &nb[k..]);
            match ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb)) {
                core::cmp::Ordering::Equal => {
                    // Tie-break on leading-zero count (shorter first).
                    match na.len().cmp(&nb.len()) {
                        core::cmp::Ordering::Equal => continue,
                        other => return other,
                    }
                }
                other => return other,
            }
        }
        let ca = ab[i].to_ascii_lowercase();
        let cb = bb[j].to_ascii_lowercase();
        if ca != cb {
            return ca.cmp(&cb);
        }
        i += 1;
        j += 1;
    }
    ab.len().cmp(&bb.len())
}

/// Lists supported sibling image files in `dir_path`, sorted naturally and case-insensitively.
pub fn list_folder_images(dir_path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let abs_dir = resolve_absolute_path(dir_path);
    let Ok(entries) = fs::read_dir(&abs_dir) else {
        return out;
    };
    for ent in entries.flatten() {
        let name = ent.file_name();
        if name.starts_with('.') {
            continue;
        }
        if Format::from_file_name(&name).is_none() {
            continue;
        }
        let full = path::join(&abs_dir, &name);
        if let Ok(meta) = fs::metadata(&full)
            && meta.is_file()
        {
            out.push(full);
        }
    }
    out.sort_by(|a, b| {
        let ba = basename(a);
        let bb = basename(b);
        cmp_natural_ci(ba, bb).then_with(|| a.cmp(b))
    });
    out
}

/// Returns the parent directory of `p` (or `""` if none).
pub fn parent_dir(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) => "/",
        Some(idx) => &p[..idx],
        None => "",
    }
}

/// Returns the filename component of `p`.
pub fn basename(p: &str) -> &str {
    let trimmed = p.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    }
}

/// Formats a byte count into human-readable B / KiB / MiB text.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn percent_encode_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    for b in p.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn format_iso_date(unix_secs: i64) -> String {
    // Civil date from days since 1970-01-01 (Howard Hinnant algorithm).
    let secs = unix_secs.max(0);
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = y + i64::from(m <= 2);
    format!("{yr:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}")
}

#[inline]
fn floor_i32(x: f32) -> i32 {
    let i = x as i32;
    if (i as f32) > x { i - 1 } else { i }
}

#[inline]
fn ceil_i32(x: f32) -> i32 {
    let i = x as i32;
    if (i as f32) < x { i + 1 } else { i }
}
