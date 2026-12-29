//! Compositor renderer: server-side window frames, shadows, Alt+Tab switcher,
//! snap preview, pointer sprite, damage clipping and opaque occlusion culling.

use fe_display::{Appearance, PointerShape as ProtoPointer, Size, WindowHandle, WindowKind};
use fe_font::{Align, Ellipsis, Family, FontSet, GlyphCache, LayoutOptions, layout_text};
use fe_gfx::{BlendMode, Color, Image, Radii, Rect, RectF, Shadow, ShadowCache, Side, Surface};
use fe_theme::{
    Pointer, PointerShape as ThemePointer, Theme, Wallpaper, WallpaperColors, draw_app_icon,
    draw_icon, pointer as render_pointer, scaled,
};
use fe_ulib::fs;
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;

use crate::math::round_i32;
use crate::window::{ButtonVisual, FrameMetrics, SnapKind, TitleButton, Window};

const SANS_REGULAR: &[u8] =
    include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Regular.ttf");
const SANS_MEDIUM: &[u8] = include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Medium.ttf");
const SANS_SEMIBOLD: &[u8] =
    include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-SemiBold.ttf");

/// Maximum disjoint sub-rectangles kept during occlusion subtraction.
const MAX_CULL_RECTS: usize = 64;

/// Alt+Tab switcher item shown in the overlay.
#[derive(Clone, Debug)]
pub struct SwitcherItem {
    /// Window handle represented by this tile.
    pub handle: WindowHandle,
    /// Display title.
    pub title: String,
    /// Icon name.
    pub icon: String,
    /// App id used as icon fallback.
    pub app_id: String,
}

/// Active Alt+Tab switcher overlay state.
#[derive(Clone, Debug)]
pub struct SwitcherView {
    /// Candidate windows ordered most-recently-used first.
    pub items: Vec<SwitcherItem>,
    /// Index of the highlighted item.
    pub selected: usize,
}

/// Snapshot of non-window overlays and pointer state needed to paint a frame.
pub struct SceneOverlay<'a> {
    /// Whether the session is locked (hides wallpaper and all non-lock windows).
    pub locked: bool,
    /// Currently keyboard-focused window handle, if any.
    pub focused: Option<WindowHandle>,
    /// Window currently hovered/pressed in its title buttons, if any.
    pub button_target: Option<(WindowHandle, ButtonVisual)>,
    /// Active drag-to-edge snap preview rectangle in screen coordinates.
    pub snap_preview: Option<Rect>,
    /// Active Alt+Tab switcher overlay, if open.
    pub switcher: Option<&'a SwitcherView>,
    /// Current pointer coordinates in screen pixels.
    pub pointer_pos: (i32, i32),
    /// Current pointer shape.
    pub pointer_shape: ProtoPointer,
    /// Whether to draw the software cursor.
    pub pointer_visible: bool,
    /// Current composition timestamp for animation sampling and bell highlight.
    pub now: Instant,
}

/// Stateful renderer caching fonts, rasterized glyphs, drop shadows, wallpaper
/// and pointer sprites.
pub struct Renderer {
    fonts: FontSet,
    glyphs: GlyphCache,
    shadows: ShadowCache,
    theme: Theme,
    scale: f32,
    metrics: FrameMetrics,
    wallpaper_name: String,
    wallpaper: Option<Surface<'static>>,
    pointers: [Option<Pointer>; 11],
}

impl Renderer {
    /// Builds a renderer initialized from `appearance` and `screen` dimensions.
    pub fn new(appearance: &Appearance, screen: Size) -> Self {
        let mut fonts = FontSet::new();
        load_fonts(&mut fonts);
        let theme = theme_from_appearance(appearance);
        let scale = appearance.scale().clamp(1.0, 2.0);
        let metrics = FrameMetrics::from_theme(&theme, scale);
        let mut renderer = Self {
            fonts,
            glyphs: GlyphCache::default(),
            shadows: ShadowCache::new(),
            theme,
            scale,
            metrics,
            wallpaper_name: appearance.wallpaper.clone(),
            wallpaper: None,
            pointers: core::array::from_fn(|_| None),
        };
        renderer.rebuild_wallpaper(screen);
        renderer
    }

    /// Current resolved [`Theme`].
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Current scaled [`FrameMetrics`].
    pub fn metrics(&self) -> FrameMetrics {
        self.metrics
    }

    /// Current display scale factor.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Applies updated appearance settings, regenerating cached theme resources.
    pub fn set_appearance(&mut self, appearance: &Appearance, screen: Size) {
        let new_theme = theme_from_appearance(appearance);
        let new_scale = appearance.scale().clamp(1.0, 2.0);
        let theme_changed = new_theme != self.theme;
        let scale_changed = (new_scale - self.scale).abs() > 0.001;
        let wall_changed = self.wallpaper_name != appearance.wallpaper;

        self.theme = new_theme;
        self.scale = new_scale;
        self.metrics = FrameMetrics::from_theme(&self.theme, self.scale);
        self.wallpaper_name = appearance.wallpaper.clone();

        if scale_changed {
            self.pointers = core::array::from_fn(|_| None);
            self.shadows.clear();
            self.glyphs.clear();
        } else if theme_changed {
            self.shadows.clear();
        }
        if theme_changed || wall_changed || self.wallpaper.is_none() {
            self.rebuild_wallpaper(screen);
        }
    }

    /// Rebuilds the cached wallpaper surface when the screen size changes.
    pub fn resize_screen(&mut self, screen: Size) {
        self.rebuild_wallpaper(screen);
    }

    fn rebuild_wallpaper(&mut self, screen: Size) {
        let wall = Wallpaper::from_name(&self.wallpaper_name).unwrap_or_default();
        let colors = WallpaperColors::for_theme(&self.theme);
        self.wallpaper = wall.to_surface(screen.width as i32, screen.height as i32, &colors);
    }

    /// Computes the screen bounding rectangle of the pointer sprite at `(x, y)`.
    pub fn pointer_bounds(&mut self, shape: ProtoPointer, x: i32, y: i32) -> Option<Rect> {
        let theme_shape = map_pointer_shape(shape)?;
        let ptr = self.ensure_pointer(theme_shape);
        Some(Rect::new(
            x - ptr.hot_x,
            y - ptr.hot_y,
            ptr.image.width(),
            ptr.image.height(),
        ))
    }

    fn ensure_pointer(&mut self, shape: ThemePointer) -> &Pointer {
        let slot = pointer_slot(shape);
        self.pointers[slot].get_or_insert_with(|| render_pointer(shape, self.scale, 0.0))
    }

    /// Computes the screen bounding rectangle (including shadow) of the Alt+Tab switcher.
    pub fn switcher_bounds(&self, screen: Size, item_count: usize) -> Rect {
        let (card, _, _, _) = switcher_layout(screen, item_count, self.scale);
        let (pl, pt, pr, pb) = self.metrics.shadow_pad;
        Rect::from_edges(
            card.x - pl,
            card.y - pt,
            card.right() + pr,
            card.bottom() + pb,
        )
    }

    /// Composes the visible windows and overlays onto `back` within `damage`.
    ///
    /// When `use_occlusion` is true, opaque window regions cull lower layers and
    /// background fills inside each damaged rectangle. Setting `damage` to the
    /// full screen and `use_occlusion = false` yields the reference full-frame
    /// composition used for pixel-equivalence verification.
    pub fn compose(
        &mut self,
        back: &mut Surface<'_>,
        windows: &[&Window],
        damage: &[Rect],
        overlay: &SceneOverlay<'_>,
        use_occlusion: bool,
    ) {
        if damage.is_empty() {
            return;
        }
        let screen_bounds = back.bounds();
        let screen_size = Size::new(screen_bounds.w as u32, screen_bounds.h as u32);

        // Precompute per-window visual bounds and opaque screen rectangles once.
        let win_count = windows.len();
        let mut vis_bounds: Vec<Rect> = Vec::with_capacity(win_count);
        let mut opaque_lists: Vec<Vec<Rect>> = Vec::with_capacity(win_count);
        for w in windows {
            vis_bounds.push(w.visual_bounds(&self.metrics, overlay.now));
            if use_occlusion {
                opaque_lists.push(w.opaque_screen_rects(&self.metrics, overlay.now));
            } else {
                opaque_lists.push(Vec::new());
            }
        }

        // Pre-fetch pointer sprite before borrowing `back` mutably.
        let ptr_theme_shape = if overlay.pointer_visible {
            map_pointer_shape(overlay.pointer_shape)
        } else {
            None
        };
        if let Some(s) = ptr_theme_shape {
            let _ = self.ensure_pointer(s);
        }

        let mut win_clips: Vec<Vec<Rect>> = vec![Vec::new(); win_count];
        let mut bg_clips: Vec<Rect> = Vec::new();

        for &raw_dmg in damage {
            let dmg = raw_dmg.intersect(screen_bounds);
            if dmg.is_empty() {
                continue;
            }

            bg_clips.clear();
            for list in &mut win_clips {
                list.clear();
            }

            if use_occlusion {
                let mut uncovered = vec![dmg];
                for i in (0..win_count).rev() {
                    if uncovered.is_empty() {
                        break;
                    }
                    let vb = vis_bounds[i];
                    for &u in &uncovered {
                        let c = u.intersect(vb);
                        if !c.is_empty() {
                            win_clips[i].push(c);
                        }
                    }
                    for &occ in &opaque_lists[i] {
                        subtract_rect(&mut uncovered, occ);
                        if uncovered.is_empty() {
                            break;
                        }
                    }
                }
                bg_clips.extend_from_slice(&uncovered);
            } else {
                bg_clips.push(dmg);
                for i in 0..win_count {
                    let c = dmg.intersect(vis_bounds[i]);
                    if !c.is_empty() {
                        win_clips[i].push(c);
                    }
                }
            }

            // 1. Paint desktop wallpaper or lock backdrop in remaining uncovered regions.
            for &clip in &bg_clips {
                self.paint_background(back, clip, overlay.locked);
            }

            // 2. Paint windows bottom-to-top inside their visible clip rectangles.
            for (i, w) in windows.iter().enumerate() {
                if win_clips[i].is_empty() {
                    continue;
                }
                let is_focused = overlay.focused == Some(w.handle);
                let btn_vis = match overlay.button_target {
                    Some((h, v)) if h == w.handle => v,
                    _ => ButtonVisual::default(),
                };
                for &clip in &win_clips[i] {
                    self.paint_window(back, w, clip, is_focused, btn_vis, overlay.now);
                }
            }

            // 3. Paint snap preview overlay when dragging to an edge.
            if !overlay.locked
                && let Some(snap_rect) = overlay.snap_preview
                && snap_rect.intersects(dmg)
            {
                self.paint_snap_preview(back, snap_rect, dmg);
            }

            // 4. Paint Alt+Tab switcher overlay.
            if !overlay.locked
                && let Some(sw) = overlay.switcher
                && !sw.items.is_empty()
            {
                let sw_bounds = self.switcher_bounds(screen_size, sw.items.len());
                if sw_bounds.intersects(dmg) {
                    self.paint_switcher(back, screen_size, sw, dmg);
                }
            }

            // 5. Paint software pointer sprite on top of everything.
            if let Some(theme_shape) = ptr_theme_shape
                && let Some(ptr) = self.pointers[pointer_slot(theme_shape)].as_ref()
            {
                let px = overlay.pointer_pos.0 - ptr.hot_x;
                let py = overlay.pointer_pos.1 - ptr.hot_y;
                let ptr_rect = Rect::new(px, py, ptr.image.width(), ptr.image.height());
                if ptr_rect.intersects(dmg) {
                    let mut canvas = back.canvas();
                    canvas.clip_device(dmg);
                    canvas.blit(&ptr.image.image(), px as f32, py as f32);
                }
            }
        }
    }

    fn paint_background(&self, back: &mut Surface<'_>, clip: Rect, locked: bool) {
        if locked {
            let lock_bg = Color::rgb(14, 18, 24);
            back.fill_rect(clip, lock_bg);
            return;
        }
        if let Some(wall) = &self.wallpaper {
            let img = wall.image();
            let area = clip.intersect(img.bounds());
            if !area.is_empty() {
                back.copy_from(&img, area, area.x, area.y);
                return;
            }
        }
        back.fill_rect(clip, self.theme.colors.desktop);
    }

    fn paint_window(
        &mut self,
        back: &mut Surface<'_>,
        window: &Window,
        clip: Rect,
        focused: bool,
        buttons: ButtonVisual,
        now: Instant,
    ) {
        let (content, alpha) = window.display_geometry(now);
        if alpha == 0 || content.is_empty() {
            return;
        }
        let m = self.metrics;
        let frame = window.frame_rect_for(content, &m);
        let radius = window.corner_radius(&m);
        let radii = Radii::top(radius);
        let alpha_f = alpha as f32 / 255.0;

        let mut canvas = back.canvas();
        canvas.clip_device(clip);

        // Soft drop shadow behind floating decorated windows, dialogs and popups.
        if window.casts_shadow() {
            let base_shadow = match window.kind {
                WindowKind::Dialog { .. } => self.theme.shadows.dialog,
                WindowKind::Popup { .. } => self.theme.shadows.popup,
                _ if focused => self.theme.shadows.window,
                _ => self.theme.shadows.window_inactive,
            };
            let shadow = Shadow {
                color: base_shadow.color.fade(alpha_f),
                dx: base_shadow.dx * self.scale,
                dy: base_shadow.dy * self.scale,
                blur: base_shadow.blur * self.scale,
                spread: base_shadow.spread * self.scale,
            };
            let sh_radii = if window.has_frame() {
                radii
            } else {
                Radii::all(self.theme.metrics.radius_control * self.scale)
            };
            canvas.shadow(frame, sh_radii, &shadow, &mut self.shadows);
        }

        // Server-side window frame and title bar.
        if window.has_frame() {
            let bell_active = window.bell_until.is_some_and(|until| now < until);
            let mut title_bg = if focused {
                self.theme.colors.title_active
            } else {
                self.theme.colors.title_inactive
            };
            if window.unresponsive {
                title_bg = title_bg.mix(self.theme.colors.danger_soft, 0.45);
            } else if bell_active {
                title_bg = title_bg.mix(self.theme.colors.accent_soft, 0.55);
            }
            let title_text_col = if focused {
                self.theme.colors.title_active_text
            } else {
                self.theme.colors.title_inactive_text
            };

            let tb = window
                .title_bar_rect_for(content, &m)
                .unwrap_or(Rect::EMPTY);

            // Paint rounded title bar area.
            if !tb.is_empty() {
                let tb_radii = if radius > 0.0 {
                    Radii::top((radius - m.border as f32).max(0.0))
                } else {
                    Radii::all(0.0)
                };
                canvas.fill_round_rect(tb, tb_radii, title_bg.fade(alpha_f));
                // 1 px divider between title bar and client content.
                canvas.edge_line(tb, Side::Bottom, self.theme.colors.line.fade(alpha_f));
            }

            // Fill content backdrop if buffer is missing or smaller than content rect.
            let needs_backdrop = match &window.buffer {
                None => true,
                Some(buf) => {
                    let s = buf.spec();
                    (s.width as i32) < content.w || (s.height as i32) < content.h
                }
            };
            if needs_backdrop {
                canvas.fill_rect(content, self.theme.colors.surface.fade(alpha_f));
            }

            // Title bar app icon, title text and buttons.
            if !tb.is_empty() {
                let icon_x = tb.x + m.pad_x;
                let icon_y = tb.y + (tb.h - m.icon_size) / 2;
                let icon_name = resolve_icon_name(&window.icon, &window.app_id);
                let icon_rect = Rect::new(icon_x, icon_y, m.icon_size, m.icon_size);
                if alpha == 255 {
                    draw_app_icon(&mut canvas, icon_name, icon_rect);
                }

                // Title text between icon and buttons.
                let text_left = icon_x + m.icon_size + m.pad_x;
                let text_right = tb.right() - window.buttons_total_width(&m);
                let text_w = text_right - text_left;
                if text_w > 12 {
                    let display_title: String = if window.unresponsive {
                        if window.title.is_empty() {
                            "Not responding".to_owned()
                        } else {
                            format!("{} (not responding)", window.title)
                        }
                    } else {
                        window.title.clone()
                    };
                    if !display_title.is_empty() {
                        let base_style = if focused {
                            self.theme.fonts.strong
                        } else {
                            self.theme.fonts.label
                        };
                        let style = scaled(base_style, self.scale)
                            .color(title_text_col.fade(alpha_f).premultiplied());
                        let opts = LayoutOptions {
                            max_width: Some(text_w as f32),
                            ellipsis: Ellipsis::End,
                            max_lines: Some(1),
                            ..LayoutOptions::default()
                        };
                        let laid = layout_text(&self.fonts, &display_title, style, &opts);
                        let ty = tb.y + round_i32((tb.h as f32 - laid.height() as f32) * 0.5);
                        canvas.save();
                        canvas
                            .clip_device(Rect::new(text_left, tb.y, text_w, tb.h).intersect(clip));
                        laid.draw(
                            &self.fonts,
                            &mut self.glyphs,
                            text_left as f32,
                            ty,
                            &mut canvas,
                        );
                        canvas.restore();
                    }
                }

                // Title bar buttons: Minimize, Maximize/Restore, Close.
                for btn in [
                    TitleButton::Minimize,
                    TitleButton::Maximize,
                    TitleButton::Close,
                ] {
                    let Some(br) = window.button_rect_for(content, &m, btn) else {
                        continue;
                    };
                    let is_pressed = buttons.pressed == Some(btn);
                    let is_hovered = buttons.hovered == Some(btn);
                    let btn_radius = Radii::all(self.theme.metrics.radius_small * self.scale);

                    let (bg_col, fg_col) = match btn {
                        TitleButton::Close if is_pressed => (
                            Some(self.theme.colors.danger.darken(0.15)),
                            self.theme.colors.on_danger,
                        ),
                        TitleButton::Close if is_hovered => {
                            (Some(self.theme.colors.danger), self.theme.colors.on_danger)
                        }
                        _ if is_pressed => (Some(self.theme.colors.pressed), title_text_col),
                        _ if is_hovered => (Some(self.theme.colors.hover), title_text_col),
                        _ => (None, title_text_col),
                    };

                    if let Some(bg) = bg_col {
                        canvas.fill_round_rect(br, btn_radius, bg.fade(alpha_f));
                    }
                    let glyph_side = round_i32(14.0 * self.scale).max(10);
                    let gx = br.x + (br.w - glyph_side) / 2;
                    let gy = br.y + (br.h - glyph_side) / 2;
                    let glyph_name = match btn {
                        TitleButton::Minimize => "minimise",
                        TitleButton::Maximize => {
                            if window.state.maximized {
                                "restore"
                            } else {
                                "maximise"
                            }
                        }
                        TitleButton::Close => "close",
                    };
                    draw_icon(
                        &mut canvas,
                        glyph_name,
                        Rect::new(gx, gy, glyph_side, glyph_side),
                        fg_col.fade(alpha_f),
                    );
                }
            }
        }

        // Client pixel buffer.
        if let Some(buf) = &window.buffer {
            let spec = buf.spec();
            if let Some(img) = Image::new(
                buf.pixels(),
                spec.width as i32,
                spec.height as i32,
                spec.stride_pixels as usize,
            ) {
                let is_scaled = window.anim.is_some()
                    && (content.w != window.rect.w || content.h != window.rect.h);
                if is_scaled {
                    canvas.save();
                    canvas.clip_device(content.intersect(clip));
                    canvas.draw_image_opacity(&img, content, alpha);
                    canvas.restore();
                } else if alpha == 255 && !window.opaque_rects.is_empty() {
                    // Draw translucent portions with SourceOver and declared opaque
                    // rectangles with Copy so occlusion culling is bit-exact.
                    let buf_rect = Rect::new(
                        content.x,
                        content.y,
                        (spec.width as i32).min(content.w),
                        (spec.height as i32).min(content.h),
                    );
                    let mut opaque_screen: Vec<Rect> =
                        Vec::with_capacity(window.opaque_rects.len());
                    for &r in &window.opaque_rects {
                        let sr = Rect::new(
                            content.x.saturating_add(r.x),
                            content.y.saturating_add(r.y),
                            r.w,
                            r.h,
                        )
                        .intersect(buf_rect);
                        if !sr.is_empty() {
                            opaque_screen.push(sr);
                        }
                    }
                    let mut non_opaque = vec![buf_rect];
                    for &occ in &opaque_screen {
                        subtract_rect(&mut non_opaque, occ);
                    }
                    for r in non_opaque {
                        let sub = r.intersect(clip);
                        if !sub.is_empty() {
                            canvas.save();
                            canvas.clip_device(sub);
                            canvas.set_blend(BlendMode::SourceOver);
                            canvas.blit(&img, content.x as f32, content.y as f32);
                            canvas.restore();
                        }
                    }
                    for r in opaque_screen {
                        let sub = r.intersect(clip);
                        if !sub.is_empty() {
                            canvas.save();
                            canvas.clip_device(sub);
                            canvas.set_blend(BlendMode::Copy);
                            canvas.blit(&img, content.x as f32, content.y as f32);
                            canvas.restore();
                        }
                    }
                } else {
                    canvas.save();
                    canvas.clip_device(content.intersect(clip));
                    canvas.set_blend(BlendMode::SourceOver);
                    canvas.blit_opacity(&img, content.x as f32, content.y as f32, alpha);
                    canvas.restore();
                }
            }
        }

        // Outer 1 px window outline drawn last so it stays crisp around the frame.
        if window.has_frame() && !window.state.maximized && window.snapped == SnapKind::None {
            let border_col = if focused {
                self.theme.colors.window_border
            } else {
                self.theme.colors.window_border_inactive
            };
            canvas.stroke_round_rect(frame, radii, m.border as f32, border_col.fade(alpha_f));
        }
    }

    fn paint_snap_preview(&self, back: &mut Surface<'_>, target: Rect, clip: Rect) {
        let pad = round_i32(6.0 * self.scale);
        let rect = target.inset(pad);
        if rect.is_empty() {
            return;
        }
        let mut canvas = back.canvas();
        canvas.clip_device(clip);
        let radii = Radii::all(self.theme.metrics.radius_window * self.scale);
        canvas.fill_round_rect(rect, radii, self.theme.colors.accent.with_alpha(48));
        canvas.stroke_round_rect(
            rect,
            radii,
            (2.0 * self.scale).max(2.0),
            self.theme.colors.accent.with_alpha(210),
        );
    }

    fn paint_switcher(
        &mut self,
        back: &mut Surface<'_>,
        screen: Size,
        sw: &SwitcherView,
        clip: Rect,
    ) {
        let (card, tile_w, tile_h, pad) = switcher_layout(screen, sw.items.len(), self.scale);
        let radii = Radii::all(self.theme.metrics.radius_window * self.scale);
        let mut canvas = back.canvas();
        canvas.clip_device(clip);

        let sh = self.theme.shadows.dialog;
        let scaled_sh = Shadow {
            color: sh.color,
            dx: sh.dx * self.scale,
            dy: sh.dy * self.scale,
            blur: sh.blur * self.scale,
            spread: sh.spread * self.scale,
        };
        canvas.shadow(card, radii, &scaled_sh, &mut self.shadows);
        canvas.fill_round_rect(card, radii, self.theme.colors.surface);
        canvas.stroke_round_rect(
            card,
            radii,
            self.metrics.border as f32,
            self.theme.colors.window_border,
        );

        let gap = round_i32(8.0 * self.scale);
        let icon_side = round_i32(40.0 * self.scale);
        let max_visible = sw.items.len().min(MAX_SWITCHER_VISIBLE);
        let start_idx = if sw.selected >= max_visible {
            sw.selected + 1 - max_visible
        } else {
            0
        };

        for slot in 0..max_visible {
            let idx = start_idx + slot;
            let item = &sw.items[idx];
            let tx = card.x + pad + slot as i32 * (tile_w + gap);
            let ty = card.y + pad;
            let tile = Rect::new(tx, ty, tile_w, tile_h);
            let tile_radii = Radii::all(self.theme.metrics.radius_control * self.scale);
            let selected = idx == sw.selected;

            if selected {
                canvas.fill_round_rect(tile, tile_radii, self.theme.colors.accent_soft);
                canvas.stroke_round_rect(
                    tile,
                    tile_radii,
                    (2.0 * self.scale).max(2.0),
                    self.theme.colors.accent,
                );
            }

            let ix = tile.x + (tile.w - icon_side) / 2;
            let iy = tile.y + round_i32(12.0 * self.scale);
            let icon_name = resolve_icon_name(&item.icon, &item.app_id);
            draw_app_icon(
                &mut canvas,
                icon_name,
                Rect::new(ix, iy, icon_side, icon_side),
            );

            let label_y = iy + icon_side + round_i32(8.0 * self.scale);
            let label_w = tile.w - round_i32(12.0 * self.scale);
            let label_style = scaled(self.theme.fonts.caption, self.scale)
                .color(self.theme.colors.text.premultiplied());
            let opts = LayoutOptions {
                max_width: Some(label_w as f32),
                ellipsis: Ellipsis::End,
                align: Align::Center,
                max_lines: Some(1),
                ..LayoutOptions::default()
            };
            let title_text = if item.title.is_empty() {
                item.app_id.as_str()
            } else {
                item.title.as_str()
            };
            let laid = layout_text(&self.fonts, title_text, label_style, &opts);
            let lx = tile.x + round_i32((tile.w as f32 - laid.width()) * 0.5);
            laid.draw(
                &self.fonts,
                &mut self.glyphs,
                lx as f32,
                label_y,
                &mut canvas,
            );
        }

        // Full title caption of the selected window along the bottom of the card.
        if let Some(sel) = sw.items.get(sw.selected) {
            let cap_text = if sel.title.is_empty() {
                sel.app_id.as_str()
            } else {
                sel.title.as_str()
            };
            let cap_style = scaled(self.theme.fonts.strong, self.scale)
                .color(self.theme.colors.text.premultiplied());
            let cap_w = (card.w - pad * 2).max(32);
            let opts = LayoutOptions {
                max_width: Some(cap_w as f32),
                ellipsis: Ellipsis::End,
                align: Align::Center,
                max_lines: Some(1),
                ..LayoutOptions::default()
            };
            let laid = layout_text(&self.fonts, cap_text, cap_style, &opts);
            let cx = card.x + round_i32((card.w as f32 - laid.width()) * 0.5);
            let cy = card.y + pad + tile_h + round_i32(10.0 * self.scale);
            laid.draw(&self.fonts, &mut self.glyphs, cx as f32, cy, &mut canvas);
        }
    }
}

const MAX_SWITCHER_VISIBLE: usize = 8;

fn switcher_layout(screen: Size, item_count: usize, scale: f32) -> (Rect, i32, i32, i32) {
    let visible = item_count.clamp(1, MAX_SWITCHER_VISIBLE) as i32;
    let pad = round_i32(16.0 * scale);
    let gap = round_i32(8.0 * scale);
    let tile_w = round_i32(104.0 * scale);
    let tile_h = round_i32(84.0 * scale);
    let footer_h = round_i32(28.0 * scale);

    let card_w = (pad * 2 + visible * tile_w + (visible - 1) * gap).min(screen.width as i32 - 32);
    let card_h = pad * 2 + tile_h + footer_h;
    let cx = ((screen.width as i32) - card_w) / 2;
    let cy = ((screen.height as i32) - card_h) / 2;
    (
        Rect::new(cx, cy, card_w.max(64), card_h.max(64)),
        tile_w,
        tile_h,
        pad,
    )
}

/// Subtracts `cut` from every rectangle in `rects`, keeping `rects` pairwise disjoint.
pub fn subtract_rect(rects: &mut Vec<Rect>, cut: Rect) {
    if cut.is_empty() || rects.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(rects.len() + 3);
    for &r in rects.iter() {
        let inter = r.intersect(cut);
        if inter.is_empty() {
            out.push(r);
            continue;
        }
        if inter == r {
            continue;
        }
        if out.len() + 4 > MAX_CULL_RECTS {
            out.push(r);
            continue;
        }
        // Top strip
        if inter.y > r.y {
            out.push(Rect::from_edges(r.x, r.y, r.right(), inter.y));
        }
        // Bottom strip
        if inter.bottom() < r.bottom() {
            out.push(Rect::from_edges(r.x, inter.bottom(), r.right(), r.bottom()));
        }
        // Left strip
        if inter.x > r.x {
            out.push(Rect::from_edges(r.x, inter.y, inter.x, inter.bottom()));
        }
        // Right strip
        if inter.right() < r.right() {
            out.push(Rect::from_edges(
                inter.right(),
                inter.y,
                r.right(),
                inter.bottom(),
            ));
        }
    }
    *rects = out;
}

/// Builds a [`Theme`] from a protocol [`Appearance`].
pub fn theme_from_appearance(appearance: &Appearance) -> Theme {
    let font_size = if appearance.font_size == 0 {
        fe_theme::DEFAULT_FONT_SIZE
    } else {
        appearance
            .font_size
            .clamp(fe_theme::MIN_FONT_SIZE, fe_theme::MAX_FONT_SIZE)
    };
    Theme::load_or_default(&appearance.theme, &appearance.accent, font_size)
}

/// Maps a protocol pointer shape onto the closest `fe-theme` sprite shape.
pub fn map_pointer_shape(shape: ProtoPointer) -> Option<ThemePointer> {
    match shape {
        ProtoPointer::Arrow => Some(ThemePointer::Arrow),
        ProtoPointer::Text => Some(ThemePointer::Text),
        ProtoPointer::Hand => Some(ThemePointer::Hand),
        ProtoPointer::Wait | ProtoPointer::Progress => Some(ThemePointer::Wait),
        ProtoPointer::Crosshair => Some(ThemePointer::Crosshair),
        ProtoPointer::Move | ProtoPointer::Grab | ProtoPointer::Grabbing => {
            Some(ThemePointer::Move)
        }
        ProtoPointer::ResizeHorizontal => Some(ThemePointer::ResizeHorizontal),
        ProtoPointer::ResizeVertical => Some(ThemePointer::ResizeVertical),
        ProtoPointer::ResizeNwSe => Some(ThemePointer::ResizeNwse),
        ProtoPointer::ResizeNeSw => Some(ThemePointer::ResizeNesw),
        ProtoPointer::NotAllowed => Some(ThemePointer::NotAllowed),
        ProtoPointer::Hidden => None,
    }
}

fn pointer_slot(shape: ThemePointer) -> usize {
    match shape {
        ThemePointer::Arrow => 0,
        ThemePointer::Text => 1,
        ThemePointer::Hand => 2,
        ThemePointer::Wait => 3,
        ThemePointer::Crosshair => 4,
        ThemePointer::Move => 5,
        ThemePointer::ResizeHorizontal => 6,
        ThemePointer::ResizeVertical => 7,
        ThemePointer::ResizeNwse => 8,
        ThemePointer::ResizeNesw => 9,
        ThemePointer::NotAllowed => 10,
    }
}

fn resolve_icon_name<'a>(icon: &'a str, app_id: &'a str) -> &'a str {
    if !icon.is_empty() {
        return icon;
    }
    if let Some((_, tail)) = app_id.rsplit_once('.')
        && !tail.is_empty()
    {
        return tail;
    }
    if !app_id.is_empty() {
        app_id
    } else {
        "generic"
    }
}

fn load_fonts(fonts: &mut FontSet) {
    let files = [
        (
            "/usr/share/fonts/plex/IBMPlexSans-Regular.ttf",
            SANS_REGULAR,
        ),
        ("/usr/share/fonts/plex/IBMPlexSans-Medium.ttf", SANS_MEDIUM),
        (
            "/usr/share/fonts/plex/IBMPlexSans-SemiBold.ttf",
            SANS_SEMIBOLD,
        ),
    ];
    for (disk_path, embedded) in files {
        if let Ok(bytes) = fs::read(disk_path)
            && fonts.add(Family::Sans, bytes).is_ok()
        {
            continue;
        }
        let _ = fonts.add(Family::Sans, embedded);
    }
}

#[allow(dead_code)]
fn _rectf(r: Rect) -> RectF {
    RectF::from(r)
}
