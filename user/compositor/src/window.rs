//! Window records, stacking layers, frame geometry, placement and animations.

use fe_display::{
    ClientBuffer, PointerShape, ResizeEdge, ScreenEdge, Size, WindowHandle, WindowId, WindowInfo,
    WindowKind, WindowState,
};
use fe_gfx::Rect;
use fe_theme::Theme;
use fe_theme::motion;
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;

use crate::math::{ceil_f32, round_i32};

/// Default minimum width for decorated normal windows when the client sets 0.
pub const DEFAULT_MIN_WIDTH: u32 = 200;
/// Default minimum height for decorated normal windows when the client sets 0.
pub const DEFAULT_MIN_HEIGHT: u32 = 120;
/// Hard lower bound on decorated window width so title buttons fit.
pub const HARD_MIN_DECORATED_WIDTH: u32 = 140;
/// Hard lower bound on decorated window height.
pub const HARD_MIN_DECORATED_HEIGHT: u32 = 48;
/// Horizontal pixels kept reachable on screen when clamping a dragged window.
pub const MIN_VISIBLE_X: i32 = 64;
/// Vertical pixels of title bar kept reachable on screen.
pub const MIN_VISIBLE_Y: i32 = 28;
/// Edge distance in pixels that triggers drag-to-edge maximize or half-screen snap.
pub const SNAP_EDGE_THRESHOLD: i32 = 16;

/// Compositor stacking layers, ordered from bottom to top.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Desktop background surface.
    Background = 0,
    /// Normal application windows, dialogs and their popups.
    Normal = 1,
    /// Reserved screen-edge panel bars.
    Bar = 2,
    /// Fullscreen normal windows cover bars but stay below overlays.
    Fullscreen = 3,
    /// Launcher, switcher and bar popups.
    Overlay = 4,
    /// Toast notifications.
    Notification = 5,
    /// Lock screen and lock-screen child windows.
    Lock = 6,
}

/// Interactive button on a server-side title bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TitleButton {
    /// Minimize button.
    Minimize,
    /// Maximize / restore toggle button.
    Maximize,
    /// Close button.
    Close,
}

/// Result of hit-testing a point against a single window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitZone {
    /// Inside client content area.
    Client,
    /// On the draggable title bar strip.
    TitleBar,
    /// On a title bar button.
    Button(TitleButton),
    /// On one of the 8 outer resize edges or corners.
    Resize(ResizeEdge),
}

/// Snap placement state for a normal window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SnapKind {
    /// Free-floating window.
    #[default]
    None,
    /// Snapped to left half of work area.
    Left,
    /// Snapped to right half of work area.
    Right,
    /// Maximized to fill work area.
    Maximize,
}

/// Visual state of a title bar button for rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ButtonVisual {
    /// Currently hovered button on this window, if any.
    pub hovered: Option<TitleButton>,
    /// Currently pressed button on this window, if any.
    pub pressed: Option<TitleButton>,
}

/// Server-side frame metrics scaled to screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameMetrics {
    /// Title bar height in screen pixels (34 at 100 percent scale).
    pub title_h: i32,
    /// 1 px window outline thickness in screen pixels.
    pub border: i32,
    /// Square title bar button side length.
    pub button_size: i32,
    /// Gap between adjacent title buttons.
    pub button_gap: i32,
    /// Horizontal inner padding on title bar.
    pub pad_x: i32,
    /// App icon side length in title bar.
    pub icon_size: i32,
    /// Top corner radius in screen pixels.
    pub radius: f32,
    /// Resize hit zone width around outer frame edges.
    pub resize_margin: i32,
    /// Extra visual margin around frame_rect for drop shadows: (left, top, right, bottom).
    pub shadow_pad: (i32, i32, i32, i32),
}

impl FrameMetrics {
    /// Computes pixel metrics from the active [`Theme`] and display scale factor.
    pub fn from_theme(theme: &Theme, scale: f32) -> Self {
        let s = scale.clamp(1.0, 2.0);
        let title_h = round_i32(theme.metrics.title_height * s).max(24);
        let border = round_i32(theme.metrics.line * s).max(1);
        let button_size = round_i32(theme.metrics.title_button * s).max(20);
        let button_gap = round_i32(theme.metrics.space_1 * s).max(2);
        let pad_x = round_i32(theme.metrics.space_2 * s).max(4);
        let icon_size = round_i32(theme.metrics.icon_small * s).max(12);
        let radius = theme.metrics.radius_window * s;
        let resize_margin = round_i32(6.0 * s).max(5);

        let mut pad = (0i32, 0i32, 0i32, 0i32);
        for sh in [
            theme.shadows.window,
            theme.shadows.window_inactive,
            theme.shadows.dialog,
            theme.shadows.popup,
        ] {
            let reach = ceil_f32((sh.blur * 3.0 + sh.spread.abs()) * s) as i32 + 4;
            let dx = round_i32(sh.dx * s);
            let dy = round_i32(sh.dy * s);
            pad.0 = pad.0.max((reach - dx).max(0));
            pad.1 = pad.1.max((reach - dy).max(0));
            pad.2 = pad.2.max((reach + dx).max(0));
            pad.3 = pad.3.max((reach + dy).max(0));
        }

        Self {
            title_h,
            border,
            button_size,
            button_gap,
            pad_x,
            icon_size,
            radius,
            resize_margin,
            shadow_pad: pad,
        }
    }
}

/// Kind of short window transition animation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimKind {
    /// Window appearing on first commit.
    Open,
    /// Window fading out on close.
    Close,
    /// Window sliding down on minimize.
    Minimize,
    /// Window transitioning between bounds (snap, maximize, restore).
    Geometry,
}

/// In-progress window geometry and opacity animation (120 to 160 ms).
#[derive(Clone, Copy, Debug)]
pub struct WindowAnim {
    /// Animation purpose.
    pub kind: AnimKind,
    /// Timestamp when the animation started.
    pub start: Instant,
    /// Total animation duration.
    pub duration: Duration,
    /// Starting content rectangle.
    pub from: Rect,
    /// Target content rectangle.
    pub to: Rect,
    /// Starting opacity (0..=255).
    pub from_alpha: u8,
    /// Ending opacity (0..=255).
    pub to_alpha: u8,
}

impl WindowAnim {
    /// Creates an open animation (150 ms).
    pub fn open(target: Rect, now: Instant) -> Self {
        let inset_x = (target.w / 32).clamp(4, 16);
        let inset_y = (target.h / 32).clamp(4, 16);
        let from = Rect::new(
            target.x + inset_x,
            target.y + inset_y + 8,
            (target.w - inset_x * 2).max(16),
            (target.h - inset_y * 2).max(16),
        );
        Self {
            kind: AnimKind::Open,
            start: now,
            duration: Duration::from_millis(motion::NORMAL_MS as u64),
            from,
            to: target,
            from_alpha: 0,
            to_alpha: 255,
        }
    }

    /// Creates a close animation (120 ms).
    pub fn close(current: Rect, now: Instant) -> Self {
        let inset_x = (current.w / 32).clamp(4, 16);
        let inset_y = (current.h / 32).clamp(4, 16);
        let to = Rect::new(
            current.x + inset_x,
            current.y + inset_y + 6,
            (current.w - inset_x * 2).max(16),
            (current.h - inset_y * 2).max(16),
        );
        Self {
            kind: AnimKind::Close,
            start: now,
            duration: Duration::from_millis(motion::FAST_MS as u64),
            from: current,
            to,
            from_alpha: 255,
            to_alpha: 0,
        }
    }

    /// Creates a minimize animation sliding toward the bottom bar (130 ms).
    pub fn minimize(current: Rect, screen_h: i32, now: Instant) -> Self {
        let to = Rect::new(
            current.x + current.w / 8,
            (current.y + 48).min(screen_h.saturating_sub(24)),
            (current.w * 3 / 4).max(32),
            (current.h * 3 / 4).max(32),
        );
        Self {
            kind: AnimKind::Minimize,
            start: now,
            duration: Duration::from_millis(130),
            from: current,
            to,
            from_alpha: 255,
            to_alpha: 0,
        }
    }

    /// Creates a geometry transition animation for snap/maximize/restore (140 ms).
    pub fn geometry(from: Rect, to: Rect, now: Instant) -> Self {
        Self {
            kind: AnimKind::Geometry,
            start: now,
            duration: Duration::from_millis(140),
            from,
            to,
            from_alpha: 255,
            to_alpha: 255,
        }
    }

    /// Samples interpolated `(content_rect, opacity, finished)` at `now`.
    pub fn sample(&self, now: Instant) -> (Rect, u8, bool) {
        let elapsed = now.saturating_duration_since(self.start);
        if elapsed >= self.duration || self.duration.is_zero() {
            return (self.to, self.to_alpha, true);
        }
        let raw_t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        let t = motion::ease_out(raw_t);
        let lerp = |a: i32, b: i32| a + round_i32((b - a) as f32 * t);
        let rect = Rect::new(
            lerp(self.from.x, self.to.x),
            lerp(self.from.y, self.to.y),
            lerp(self.from.w, self.to.w).max(1),
            lerp(self.from.h, self.to.h).max(1),
        );
        let alpha = (self.from_alpha as f32 + (self.to_alpha as f32 - self.from_alpha as f32) * t)
            .clamp(0.0, 255.0);
        (rect, round_i32(alpha).clamp(0, 255) as u8, false)
    }
}

/// Compositor window object owned by a connected client.
pub struct Window {
    /// Global compositor-assigned handle visible to watchers and management requests.
    pub handle: WindowHandle,
    /// Owning client connection id.
    pub client_id: u32,
    /// Client-local window identifier.
    pub id: WindowId,
    /// Owning client's application identifier.
    pub app_id: String,
    /// Window title text.
    pub title: String,
    /// Icon name from `fe-theme`.
    pub icon: String,
    /// Window role and optional parent.
    pub kind: WindowKind,
    /// Resolved parent global handle for dialogs and popups.
    pub parent_handle: Option<WindowHandle>,
    /// Base stacking layer for this window.
    pub base_layer: Layer,
    /// Whether this window receives server-side decorations (when not fullscreen).
    pub decorated: bool,
    /// Client content rectangle in screen coordinates.
    pub rect: Rect,
    /// Saved floating content rectangle before maximize, snap or fullscreen.
    pub saved_rect: Option<Rect>,
    /// Minimum client content size.
    pub min_size: Size,
    /// Maximum client content size (`0` means unbounded on that axis).
    pub max_size: Size,
    /// Maximized, minimized, fullscreen and resizing flags.
    pub state: WindowState,
    /// Current snap state.
    pub snapped: SnapKind,
    /// Pointer shape requested by the client when hovering over content.
    pub pointer: PointerShape,
    /// Optional reserved screen edge inset for `Bar` windows.
    pub reserved: Option<(ScreenEdge, u32)>,
    /// Client-declared opaque rectangles in client-local coordinates.
    pub opaque_rects: Vec<Rect>,
    /// Currently committed shared-memory pixel buffer.
    pub buffer: Option<ClientBuffer>,
    /// Actual page-aligned mapped bytes for `buffer`.
    pub buffer_mapped_bytes: usize,
    /// Newly attached shared-memory buffer waiting for `Commit`.
    pub pending_buffer: Option<ClientBuffer>,
    /// Actual page-aligned mapped bytes for `pending_buffer`.
    pub pending_buffer_mapped_bytes: usize,
    /// Set when the last `Attach` failed so the following `Commit` also errors cleanly.
    pub attach_failed: bool,
    /// Whether at least one `Commit` has succeeded.
    pub mapped: bool,
    /// Whether the window is playing a close fade-out animation after being closed.
    pub closing: bool,
    /// Timestamp when `CloseRequested` was first sent without a response.
    pub close_sent_at: Option<Instant>,
    /// True once `close_timeout` has elapsed with no client close.
    pub unresponsive: bool,
    /// Last `Configure` payload sent to avoid redundant events.
    pub last_configured: Option<(u32, u32, WindowState)>,
    /// Serial of the latest `Commit` waiting for a `FrameDone` reply after composition.
    pub pending_frame_serial: Option<u32>,
    /// Active transition animation, if any.
    pub anim: Option<WindowAnim>,
    /// Visual bounds last drawn for this window during composition.
    pub last_drawn_bounds: Option<Rect>,
    /// Visual bell highlight expiry timestamp.
    pub bell_until: Option<Instant>,
}

impl Window {
    /// Effective stacking layer taking fullscreen promotion into account.
    pub fn effective_layer(&self) -> Layer {
        if self.state.fullscreen && self.base_layer == Layer::Normal {
            Layer::Fullscreen
        } else {
            self.base_layer
        }
    }

    /// Effective stacking layer considering fullscreen promotion of parent windows.
    ///
    /// Dialogs and popups attached to a fullscreen ancestor are promoted into
    /// [`Layer::Fullscreen`] so they remain visible above their parent.
    pub fn effective_layer_in(&self, windows: &[Window]) -> Layer {
        let own = self.effective_layer();
        if own == Layer::Fullscreen {
            return Layer::Fullscreen;
        }
        if matches!(
            self.kind,
            WindowKind::Dialog { .. } | WindowKind::Popup { .. }
        ) && self.base_layer == Layer::Normal
        {
            let mut cur = self.parent_handle;
            let mut hops = 0;
            while let Some(ph) = cur {
                if hops >= windows.len() {
                    break;
                }
                hops += 1;
                let Some(parent) = windows.iter().find(|w| w.handle == ph) else {
                    break;
                };
                if parent.effective_layer() == Layer::Fullscreen {
                    return Layer::Fullscreen;
                }
                cur = parent.parent_handle;
            }
        }
        own
    }

    /// True if this window draws server-side decorations right now.
    pub fn has_frame(&self) -> bool {
        self.decorated && !self.state.fullscreen
    }

    /// True if this window can be minimized.
    pub fn can_minimize(&self) -> bool {
        matches!(self.kind, WindowKind::Normal)
    }

    /// True if this window can be maximized or resized.
    pub fn can_maximize(&self) -> bool {
        matches!(self.kind, WindowKind::Normal)
    }

    /// True if this window can be interactively resized.
    pub fn can_resize(&self) -> bool {
        matches!(self.kind, WindowKind::Normal | WindowKind::Dialog { .. })
            && !self.state.fullscreen
    }

    /// True if this window should appear in `WindowList` / Alt+Tab.
    pub fn is_task_window(&self) -> bool {
        matches!(self.kind, WindowKind::Normal) && !self.closing
    }

    /// True if this window is currently visible during composition.
    pub fn is_visible(&self, locked: bool) -> bool {
        if !self.mapped {
            return false;
        }
        if locked && self.base_layer != Layer::Lock {
            return false;
        }
        if self.state.minimized && self.anim.is_none() {
            return false;
        }
        true
    }

    /// Current rendered content rectangle and opacity, accounting for active animations.
    pub fn display_geometry(&self, now: Instant) -> (Rect, u8) {
        if let Some(anim) = self.anim {
            let (rect, alpha, _) = anim.sample(now);
            (rect, alpha)
        } else {
            (self.rect, 255)
        }
    }

    /// Outer frame rectangle for a given content rectangle.
    pub fn frame_rect_for(&self, content: Rect, m: &FrameMetrics) -> Rect {
        if !self.has_frame() {
            return content;
        }
        if self.state.maximized || self.snapped != SnapKind::None {
            Rect::new(
                content.x,
                content.y - m.title_h,
                content.w,
                content.h + m.title_h,
            )
        } else {
            Rect::new(
                content.x - m.border,
                content.y - m.title_h - m.border,
                content.w + m.border * 2,
                content.h + m.title_h + m.border * 2,
            )
        }
    }

    /// Outer frame rectangle at the window's logical position.
    pub fn frame_rect(&self, m: &FrameMetrics) -> Rect {
        self.frame_rect_for(self.rect, m)
    }

    /// Visual bounding box including drop shadows for damage tracking.
    pub fn visual_bounds_for(&self, content: Rect, m: &FrameMetrics) -> Rect {
        let frame = self.frame_rect_for(content, m);
        let has_shadow = self.casts_shadow();
        if !has_shadow {
            return frame;
        }
        let (pl, pt, pr, pb) = m.shadow_pad;
        Rect::from_edges(
            frame.x - pl,
            frame.y - pt,
            frame.right() + pr,
            frame.bottom() + pb,
        )
    }

    /// Visual bounding box at the current display geometry (including animations).
    pub fn visual_bounds(&self, m: &FrameMetrics, now: Instant) -> Rect {
        let (content, _) = self.display_geometry(now);
        self.visual_bounds_for(content, m)
    }

    /// True if this window casts a server-side drop shadow.
    pub fn casts_shadow(&self) -> bool {
        if self.state.fullscreen || self.state.maximized || self.snapped != SnapKind::None {
            return false;
        }
        matches!(
            self.kind,
            WindowKind::Normal | WindowKind::Dialog { .. } | WindowKind::Popup { .. }
        )
    }

    /// Corner radii for the outer window frame.
    pub fn corner_radius(&self, m: &FrameMetrics) -> f32 {
        if !self.has_frame() || self.state.maximized || self.snapped != SnapKind::None {
            0.0
        } else {
            m.radius
        }
    }

    /// Title bar rectangle in screen coordinates, if decorated.
    pub fn title_bar_rect_for(&self, content: Rect, m: &FrameMetrics) -> Option<Rect> {
        if !self.has_frame() {
            return None;
        }
        let frame = self.frame_rect_for(content, m);
        let inset = if self.state.maximized || self.snapped != SnapKind::None {
            0
        } else {
            m.border
        };
        Some(Rect::new(
            frame.x + inset,
            frame.y + inset,
            (frame.w - inset * 2).max(0),
            m.title_h,
        ))
    }

    /// Title bar rectangle at logical position.
    pub fn title_bar_rect(&self, m: &FrameMetrics) -> Option<Rect> {
        self.title_bar_rect_for(self.rect, m)
    }

    /// Rectangle of a specific title bar button in screen coordinates.
    pub fn button_rect_for(
        &self,
        content: Rect,
        m: &FrameMetrics,
        btn: TitleButton,
    ) -> Option<Rect> {
        let tb = self.title_bar_rect_for(content, m)?;
        let by = tb.y + (tb.h - m.button_size) / 2;
        let close_x = tb.right() - m.pad_x - m.button_size;
        let max_x = close_x - m.button_gap - m.button_size;
        let min_x = max_x - m.button_gap - m.button_size;
        let x = match btn {
            TitleButton::Close => close_x,
            TitleButton::Maximize if self.can_maximize() => max_x,
            TitleButton::Minimize if self.can_minimize() => min_x,
            _ => return None,
        };
        if x < tb.x + m.pad_x {
            return None;
        }
        Some(Rect::new(x, by, m.button_size, m.button_size))
    }

    /// Rectangle of a specific title bar button at logical position.
    pub fn button_rect(&self, m: &FrameMetrics, btn: TitleButton) -> Option<Rect> {
        self.button_rect_for(self.rect, m, btn)
    }

    /// Total width reserved on the right side of the title bar for buttons.
    pub fn buttons_total_width(&self, m: &FrameMetrics) -> i32 {
        let count = 1 + i32::from(self.can_maximize()) + i32::from(self.can_minimize());
        m.pad_x + count * m.button_size + (count - 1) * m.button_gap + m.pad_x
    }

    /// Hit-tests screen point `(x, y)` against this window's frame, buttons,
    /// resize borders and content area.
    pub fn hit_test(&self, x: i32, y: i32, m: &FrameMetrics) -> Option<HitZone> {
        let frame = self.frame_rect(m);

        // Check outer 8-way resize band first for resizable floating windows.
        if self.can_resize() && !self.state.maximized && !self.state.fullscreen {
            let outer = Rect::from_edges(
                frame.x - m.resize_margin,
                frame.y - m.resize_margin,
                frame.right() + m.resize_margin,
                frame.bottom() + m.resize_margin,
            );
            if !outer.contains(x, y) {
                return None;
            }
            let near_left = x < frame.x + m.resize_margin;
            let near_right = x >= frame.right() - m.resize_margin;
            let near_top = y < frame.y + m.resize_margin;
            let near_bottom = y >= frame.bottom() - m.resize_margin;

            // Avoid stealing clicks from the title bar buttons.
            let on_button = [
                TitleButton::Close,
                TitleButton::Maximize,
                TitleButton::Minimize,
            ]
            .into_iter()
            .any(|b| self.button_rect(m, b).is_some_and(|r| r.contains(x, y)));

            if !on_button {
                let edge = match (near_left, near_right, near_top, near_bottom) {
                    (true, false, true, false) => Some(ResizeEdge::TopLeft),
                    (false, true, true, false) => Some(ResizeEdge::TopRight),
                    (true, false, false, true) => Some(ResizeEdge::BottomLeft),
                    (false, true, false, true) => Some(ResizeEdge::BottomRight),
                    (true, false, false, false) => Some(ResizeEdge::Left),
                    (false, true, false, false) => Some(ResizeEdge::Right),
                    (false, false, true, false) => Some(ResizeEdge::Top),
                    (false, false, false, true) => Some(ResizeEdge::Bottom),
                    _ => None,
                };
                if let Some(e) = edge {
                    // Only treat inner strip as resize if outside content or on frame border.
                    if !self.rect.contains(x, y) || !frame.contains(x, y) {
                        return Some(HitZone::Resize(e));
                    }
                }
            }
        }

        if !frame.contains(x, y) {
            return None;
        }

        if let Some(tb) = self.title_bar_rect(m)
            && tb.contains(x, y)
        {
            for btn in [
                TitleButton::Close,
                TitleButton::Maximize,
                TitleButton::Minimize,
            ] {
                if let Some(r) = self.button_rect(m, btn)
                    && r.contains(x, y)
                {
                    return Some(HitZone::Button(btn));
                }
            }
            return Some(HitZone::TitleBar);
        }

        if self.rect.contains(x, y) {
            return Some(HitZone::Client);
        }

        // Border pixel on a non-resizable decorated window falls back to title bar / client.
        if self.has_frame() {
            Some(HitZone::TitleBar)
        } else {
            Some(HitZone::Client)
        }
    }

    /// Clamps a requested content size to this window's min/max constraints and screen limits.
    pub fn clamp_content_size(&self, w: i32, h: i32, screen: Size) -> (i32, i32) {
        let hard_min_w = if self.decorated {
            HARD_MIN_DECORATED_WIDTH as i32
        } else {
            1
        };
        let hard_min_h = if self.decorated {
            HARD_MIN_DECORATED_HEIGHT as i32
        } else {
            1
        };
        let min_w = (self.min_size.width as i32).max(hard_min_w);
        let min_h = (self.min_size.height as i32).max(hard_min_h);
        let max_w = if self.max_size.width > 0 {
            (self.max_size.width as i32).max(min_w)
        } else {
            (screen.width as i32).max(min_w)
        };
        let max_h = if self.max_size.height > 0 {
            (self.max_size.height as i32).max(min_h)
        } else {
            (screen.height as i32).max(min_h)
        };
        (w.clamp(min_w, max_w), h.clamp(min_h, max_h))
    }

    /// Builds a protocol [`WindowInfo`] snapshot for watchers.
    pub fn info(&self, focused: bool) -> WindowInfo {
        WindowInfo {
            window: self.handle,
            title: self.title.clone(),
            app_id: self.app_id.clone(),
            icon: self.icon.clone(),
            state: self.state,
            focused,
        }
    }

    /// Total page-aligned mapped shared-memory bytes held by this window (committed + pending).
    pub fn buffer_bytes(&self) -> usize {
        self.buffer_mapped_bytes
            .saturating_add(self.pending_buffer_mapped_bytes)
    }

    /// Returns guaranteed-opaque rectangles in screen space for occlusion culling.
    ///
    /// Only populated when opacity is 255 and the window is not undergoing a
    /// scaled animation.
    pub fn opaque_screen_rects(&self, m: &FrameMetrics, now: Instant) -> Vec<Rect> {
        let mut out = Vec::new();
        let (content, alpha) = self.display_geometry(now);
        if alpha < 255 || self.anim.is_some() {
            return out;
        }
        if let Some(buf) = &self.buffer {
            let spec = buf.spec();
            let buf_rect = Rect::new(
                content.x,
                content.y,
                (spec.width as i32).min(content.w),
                (spec.height as i32).min(content.h),
            );
            for &r in &self.opaque_rects {
                let shifted = Rect::new(
                    content.x.saturating_add(r.x),
                    content.y.saturating_add(r.y),
                    r.w,
                    r.h,
                );
                let clipped = shifted.intersect(buf_rect);
                if !clipped.is_empty() {
                    out.push(clipped);
                }
            }
        }
        // The straight lower strip of an opaque decorated title bar (below rounded top corners)
        // is guaranteed opaque because the title background has alpha 255.
        if let Some(tb) = self.title_bar_rect_for(content, m) {
            let r = ceil_f32(self.corner_radius(m)) as i32;
            let solid_tb = Rect::from_edges(tb.x, tb.y + r, tb.right(), tb.bottom());
            if !solid_tb.is_empty() {
                out.push(solid_tb);
            }
        }
        out
    }
}

/// Maps a resize edge to the matching protocol pointer shape.
pub fn pointer_for_resize(edge: ResizeEdge) -> PointerShape {
    match edge {
        ResizeEdge::Left | ResizeEdge::Right => PointerShape::ResizeHorizontal,
        ResizeEdge::Top | ResizeEdge::Bottom => PointerShape::ResizeVertical,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => PointerShape::ResizeNwSe,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => PointerShape::ResizeNeSw,
    }
}

/// Computes the usable work area after subtracting reserved bar insets.
pub fn work_area(screen: Size, windows: &[Window]) -> Rect {
    let mut top = 0i32;
    let mut bottom = 0i32;
    let mut left = 0i32;
    let mut right = 0i32;

    for w in windows {
        if w.closing || !w.mapped || w.state.minimized {
            continue;
        }
        if let Some((edge, size)) = w.reserved {
            let s = size as i32;
            match edge {
                ScreenEdge::Top => top = top.max(s),
                ScreenEdge::Bottom => bottom = bottom.max(s),
                ScreenEdge::Left => left = left.max(s),
                ScreenEdge::Right => right = right.max(s),
            }
        }
    }

    let sw = screen.width as i32;
    let sh = screen.height as i32;
    // Never allow reserved space to collapse the work area below a usable minimum.
    if left + right > sw - 160 {
        left = 0;
        right = 0;
    }
    if top + bottom > sh - 120 {
        top = 0;
        bottom = 0;
    }
    Rect::from_edges(left, top, sw - right, sh - bottom)
}

/// Computes the content rectangle for a window snapped or maximized to `target_frame`.
pub fn content_rect_in_area(
    target_frame: Rect,
    decorated: bool,
    maximized_or_snapped: bool,
    m: &FrameMetrics,
) -> Rect {
    if !decorated {
        return target_frame;
    }
    if maximized_or_snapped {
        Rect::new(
            target_frame.x,
            target_frame.y + m.title_h,
            target_frame.w.max(1),
            (target_frame.h - m.title_h).max(1),
        )
    } else {
        Rect::new(
            target_frame.x + m.border,
            target_frame.y + m.title_h + m.border,
            (target_frame.w - m.border * 2).max(1),
            (target_frame.h - m.title_h - m.border * 2).max(1),
        )
    }
}

/// Computes the target outer frame rectangle for a snap kind inside `work`.
pub fn snap_frame_rect(snap: SnapKind, work: Rect) -> Option<Rect> {
    let half_w = work.w / 2;
    match snap {
        SnapKind::None => None,
        SnapKind::Maximize => Some(work),
        SnapKind::Left => Some(Rect::new(work.x, work.y, half_w.max(1), work.h)),
        SnapKind::Right => Some(Rect::new(
            work.x + half_w,
            work.y,
            (work.w - half_w).max(1),
            work.h,
        )),
    }
}

/// Clamps a window's content position so its title bar (or top strip) stays
/// reachable on screen and out of top reserved bars.
pub fn clamp_content_position(
    content: Rect,
    work: Rect,
    screen: Size,
    has_frame: bool,
    m: &FrameMetrics,
) -> Rect {
    let sw = screen.width as i32;
    let sh = screen.height as i32;
    let min_x = MIN_VISIBLE_X - content.w;
    let max_x = sw - MIN_VISIBLE_X.min(content.w);
    let top_inset = if has_frame { m.title_h + m.border } else { 0 };
    let min_y = work.y + top_inset;
    let max_y = (sh - MIN_VISIBLE_Y).max(min_y);
    Rect::new(
        content.x.clamp(min_x, max_x.max(min_x)),
        content.y.clamp(min_y, max_y),
        content.w,
        content.h,
    )
}

/// Places a new normal window inside `work` avoiding complete occlusion of
/// existing floating windows.
pub fn smart_place(
    content_w: i32,
    content_h: i32,
    work: Rect,
    existing_frames: &[Rect],
    has_frame: bool,
    m: &FrameMetrics,
    cascade_index: u32,
) -> Rect {
    let extra_w = if has_frame { m.border * 2 } else { 0 };
    let extra_h = if has_frame {
        m.title_h + m.border * 2
    } else {
        0
    };
    let fw = content_w + extra_w;
    let fh = content_h + extra_h;

    let min_fx = work.x;
    let min_fy = work.y;
    let max_fx = (work.right() - fw).max(min_fx);
    let max_fy = (work.bottom() - fh).max(min_fy);

    let to_content = |fx: i32, fy: i32| {
        if has_frame {
            Rect::new(
                fx + m.border,
                fy + m.title_h + m.border,
                content_w,
                content_h,
            )
        } else {
            Rect::new(fx, fy, content_w, content_h)
        }
    };

    if existing_frames.is_empty() {
        let fx = work.x + (work.w - fw).max(0) / 2;
        let fy = work.y + (work.h - fh).max(0) / 2;
        return to_content(fx.clamp(min_fx, max_fx), fy.clamp(min_fy, max_fy));
    }

    let step = 36;
    let mut candidates: Vec<(i32, i32)> = Vec::new();
    // Try cascade positions first so sequential launches feel structured.
    let cx_base = work.x + 32;
    let cy_base = work.y + 32;
    for i in 0..8 {
        let idx = (cascade_index + i) % 8;
        let fx = (cx_base + idx as i32 * step).clamp(min_fx, max_fx);
        let fy = (cy_base + idx as i32 * step).clamp(min_fy, max_fy);
        candidates.push((fx, fy));
    }
    // Also sample grid positions across the work area with a small edge margin.
    let pad = 20;
    let g_min_x = (work.x + pad).clamp(min_fx, max_fx);
    let g_max_x = (work.right() - fw - pad).clamp(g_min_x, max_fx);
    let g_min_y = (work.y + pad).clamp(min_fy, max_fy);
    let g_max_y = (work.bottom() - fh - pad).clamp(g_min_y, max_fy);
    let cols = 4;
    let rows = 3;
    for r in 0..rows {
        for c in 0..cols {
            let fx = if cols > 1 {
                g_min_x + (g_max_x - g_min_x) * c / (cols - 1)
            } else {
                g_min_x
            };
            let fy = if rows > 1 {
                g_min_y + (g_max_y - g_min_y) * r / (rows - 1)
            } else {
                g_min_y
            };
            candidates.push((fx, fy));
        }
    }

    let mut best = candidates[0];
    let mut best_score = i64::MAX;
    for (fx, fy) in candidates {
        let cand = Rect::new(fx, fy, fw, fh);
        let mut overlap = 0i64;
        let mut covers_any = 0i64;
        for &ex in existing_frames {
            let inter = cand.intersect(ex);
            overlap += inter.area();
            if cand.contains_rect(ex) || ex.contains_rect(cand) {
                covers_any += 1;
            }
        }
        // Heavily penalize completely covering an existing window.
        let score = covers_any * 100_000_000 + overlap;
        if score < best_score {
            best_score = score;
            best = (fx, fy);
            if score == 0 {
                break;
            }
        }
    }

    to_content(best.0, best.1)
}

/// Centers a dialog over its parent window, clamped to remain reachable on screen.
pub fn center_on_parent(
    content_w: i32,
    content_h: i32,
    parent_frame: Rect,
    work: Rect,
    screen: Size,
    has_frame: bool,
    m: &FrameMetrics,
) -> Rect {
    let extra_w = if has_frame { m.border * 2 } else { 0 };
    let extra_h = if has_frame {
        m.title_h + m.border * 2
    } else {
        0
    };
    let fw = content_w + extra_w;
    let fh = content_h + extra_h;
    let fx = parent_frame.x + (parent_frame.w - fw) / 2;
    let fy = parent_frame.y + (parent_frame.h - fh) / 2;
    let content = if has_frame {
        Rect::new(
            fx + m.border,
            fy + m.title_h + m.border,
            content_w,
            content_h,
        )
    } else {
        Rect::new(fx, fy, content_w, content_h)
    };
    clamp_content_position(content, work, screen, has_frame, m)
}

/// Computes the new content rectangle during an interactive 8-way resize.
pub fn apply_resize_edge(
    start_rect: Rect,
    edge: ResizeEdge,
    delta: (i32, i32),
    window: &Window,
    screen: Size,
    work: Rect,
    m: &FrameMetrics,
) -> Rect {
    let (dx, dy) = delta;
    let mut left = start_rect.x;
    let mut right = start_rect.right();
    let mut top = start_rect.y;
    let mut bottom = start_rect.bottom();

    let resize_left = matches!(
        edge,
        ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft
    );
    let resize_right = matches!(
        edge,
        ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight
    );
    let resize_top = matches!(
        edge,
        ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight
    );
    let resize_bottom = matches!(
        edge,
        ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight
    );

    if resize_left {
        left = left.saturating_add(dx);
    }
    if resize_right {
        right = right.saturating_add(dx);
    }
    if resize_top {
        top = top.saturating_add(dy);
    }
    if resize_bottom {
        bottom = bottom.saturating_add(dy);
    }

    let raw_w = right.saturating_sub(left);
    let raw_h = bottom.saturating_sub(top);
    let (clamped_w, clamped_h) = window.clamp_content_size(raw_w, raw_h, screen);

    if resize_left {
        left = right - clamped_w;
    } else {
        right = left + clamped_w;
    }
    if resize_top {
        top = bottom - clamped_h;
        let min_top = work.y
            + if window.has_frame() {
                m.title_h + m.border
            } else {
                0
            };
        if top < min_top {
            top = min_top;
            let (_, h2) = window.clamp_content_size(clamped_w, bottom - top, screen);
            top = bottom - h2;
        }
    } else {
        bottom = top + clamped_h;
    }

    Rect::from_edges(left, top, right, bottom)
}
