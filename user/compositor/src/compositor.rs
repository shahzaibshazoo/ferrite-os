//! Core display server state machine: clients, windows, stacking, input routing,
//! shortcuts, lock-screen isolation, animations, quotas, capture and composition.

use fe_abi::input::*;
use fe_display::keyboard::Layout;
use fe_display::{
    Appearance, BufferSpec, ClientBuffer, ErrorCode, Event, Input, KeyAction, MAX_SIDE, Modifiers,
    Notification, PROTOCOL_VERSION, PointerShape, Request, ResizeEdge, Size, StateRequest, Welcome,
    WindowHandle, WindowId, WindowInfo, WindowKind, WindowSpec, WindowState,
};
use fe_gfx::{Rect, Region, Surface};
use fe_image::{Image as PngImage, PngCompression, encode_png};
use fe_ulib::abi::PAGE_SIZE;
use fe_ulib::abi::sys::Rect as AbiRect;
use fe_ulib::prelude::*;
use fe_ulib::shm::SharedMemory;
use fe_ulib::time::{Instant, SystemTime};
use fe_ulib::{Errno, Result, env, fs};

use crate::config::{CompositorConfig, DEFAULT_MAX_OUTBOX_EVENTS, FRAME_INTERVAL};
use crate::input::InputState;
use crate::output::{FrameStats, Output};
use crate::render::{Renderer, SceneOverlay, SwitcherItem, SwitcherView};
use crate::window::{
    AnimKind, ButtonVisual, DEFAULT_MIN_HEIGHT, DEFAULT_MIN_WIDTH, FrameMetrics, HitZone, Layer,
    SNAP_EDGE_THRESHOLD, SnapKind, TitleButton, Window, WindowAnim, apply_resize_edge,
    center_on_parent, clamp_content_position, content_rect_in_area, pointer_for_resize,
    smart_place, snap_frame_rect, work_area,
};

/// Wire request type constants matching `fe-display` for `Event::Error::request`.
#[allow(missing_docs)]
pub mod req_kind {
    pub const HELLO: u16 = 1;
    pub const CREATE_WINDOW: u16 = 2;
    pub const ATTACH: u16 = 3;
    pub const COMMIT: u16 = 4;
    pub const SET_TITLE: u16 = 5;
    pub const SET_STATE: u16 = 6;
    pub const RESIZE: u16 = 7;
    pub const MOVE: u16 = 8;
    pub const START_MOVE: u16 = 9;
    pub const START_RESIZE: u16 = 10;
    pub const RAISE: u16 = 11;
    pub const CLOSE: u16 = 12;
    pub const SET_POINTER: u16 = 13;
    pub const SET_CLIPBOARD: u16 = 14;
    pub const REQUEST_CLIPBOARD: u16 = 15;
    pub const NOTIFY: u16 = 16;
    pub const SET_OPAQUE_REGION: u16 = 17;
    pub const SET_RESERVED: u16 = 18;
    pub const BELL: u16 = 19;
    pub const WATCH_WINDOWS: u16 = 20;
    pub const ACTIVATE_WINDOW: u16 = 21;
    pub const MINIMISE_WINDOW: u16 = 22;
    pub const CLOSE_WINDOW: u16 = 23;
    pub const CLOSE_NOTIFICATION: u16 = 24;
    pub const SET_APPEARANCE: u16 = 25;
    pub const SET_LOCKED: u16 = 26;
    pub const CAPTURE: u16 = 27;
    pub const INJECT: u16 = 28;
    pub const SET_KEYBOARD_LAYOUT: u16 = 29;
    pub const QUIT: u16 = 30;
}

/// Active screen capture target attached to a privileged client.
struct CaptureTarget {
    buffer: ClientBuffer,
    waiting: bool,
    pending_damage: Region,
}

/// Logical state tracked for one connected client.
struct ClientRecord {
    id: u32,
    app_id: String,
    may_manage: bool,
    watching_windows: bool,
    capture: Option<CaptureTarget>,
    outbox: Vec<Event>,
}

/// Active interactive pointer grab (title-bar drag, edge resize or button press).
#[derive(Clone, Copy, Debug)]
enum Grab {
    Move {
        handle: WindowHandle,
        start_ptr: (i32, i32),
        start_rect: Rect,
        was_snapped: bool,
        unmax_done: bool,
    },
    Resize {
        handle: WindowHandle,
        edge: ResizeEdge,
        start_ptr: (i32, i32),
        start_rect: Rect,
    },
    TitleButton {
        handle: WindowHandle,
        button: TitleButton,
        over: bool,
    },
    /// Button pressed inside a client content area: route motion and release to it.
    Client { handle: WindowHandle },
}

/// Stored active notification forwarded to desktop watchers.
#[derive(Clone, Debug)]
struct ActiveNotification {
    id: u32,
    client_id: u32,
    app_id: String,
    notification: Notification,
}

/// The complete display server state machine.
pub struct Compositor {
    config: CompositorConfig,
    output: Output,
    back: Surface<'static>,
    renderer: Renderer,
    input: InputState,
    clients: Vec<ClientRecord>,
    windows: Vec<Window>,
    mru: Vec<WindowHandle>,
    next_client_id: u32,
    next_handle: WindowHandle,
    next_notification_id: u32,
    cascade_index: u32,
    focused: Option<WindowHandle>,
    hovered: Option<WindowHandle>,
    hovered_zone: Option<HitZone>,
    grab: Option<Grab>,
    snap_preview: Option<(SnapKind, Rect)>,
    switcher: Option<SwitcherView>,
    show_desktop_saved: Vec<WindowHandle>,
    clipboard: String,
    notifications: Vec<ActiveNotification>,
    locked: bool,
    pointer_shape: PointerShape,
    last_pointer_rect: Option<Rect>,
    damage: Region,
    last_frame_at: Option<Instant>,
    stats: FrameStats,
    screenshot_seq: u32,
    should_quit: bool,
}

impl Compositor {
    /// Creates a new compositor backed by the given [`Output`].
    pub fn with_output(mut config: CompositorConfig, output: Output) -> Result<Self> {
        let screen = output.size();
        config.screen = screen;
        let back =
            Surface::try_new(screen.width as i32, screen.height as i32).ok_or(Errno::ENOMEM)?;
        let mut renderer = Renderer::new(&config.appearance, screen);
        let input = InputState::new(screen.width as i32, screen.height as i32, config.keyboard);
        let ptr_rect = renderer.pointer_bounds(PointerShape::Arrow, input.x, input.y);
        let mut damage = Region::new();
        damage.add(Rect::from_size(screen.width as i32, screen.height as i32));
        Ok(Self {
            config,
            output,
            back,
            renderer,
            input,
            clients: Vec::new(),
            windows: Vec::new(),
            mru: Vec::new(),
            next_client_id: 1,
            next_handle: 1,
            next_notification_id: 1,
            cascade_index: 0,
            focused: None,
            hovered: None,
            hovered_zone: None,
            grab: None,
            snap_preview: None,
            switcher: None,
            show_desktop_saved: Vec::new(),
            clipboard: String::new(),
            notifications: Vec::new(),
            locked: false,
            pointer_shape: PointerShape::Arrow,
            last_pointer_rect: ptr_rect,
            damage,
            last_frame_at: None,
            stats: FrameStats::default(),
            screenshot_seq: 0,
            should_quit: false,
        })
    }

    /// Creates a new compositor opening the hardware framebuffer or headless memory buffer.
    pub fn new(config: CompositorConfig) -> Result<Self> {
        let output = Output::open(config.screen, config.headless)?;
        Self::with_output(config, output)
    }

    /// Current screen size in pixels.
    pub fn screen_size(&self) -> Size {
        self.config.screen
    }

    /// Active compositor configuration.
    pub fn config(&self) -> &CompositorConfig {
        &self.config
    }

    /// True if a privileged client requested server shutdown.
    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    /// True if the session is currently locked.
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Currently keyboard-focused global window handle, if any.
    pub fn focused_handle(&self) -> Option<WindowHandle> {
        self.focused
    }

    /// Current pointer position in screen pixels.
    pub fn pointer_pos(&self) -> (i32, i32) {
        (self.input.x, self.input.y)
    }

    /// Current pointer shape.
    pub fn pointer_shape(&self) -> PointerShape {
        self.pointer_shape
    }

    /// True if the Alt+Tab switcher is currently visible.
    pub fn switcher_open(&self) -> bool {
        self.switcher.is_some()
    }

    /// Reference to the composed back-buffer surface.
    pub fn back_buffer(&self) -> &Surface<'static> {
        &self.back
    }

    /// Reference to the output backend.
    pub fn output(&self) -> &Output {
        &self.output
    }

    /// Frame timing statistics.
    pub fn stats(&self) -> &FrameStats {
        &self.stats
    }

    /// Current usable work area after reserved bar insets.
    pub fn current_work_area(&self) -> Rect {
        work_area(self.config.screen, &self.windows)
    }

    /// Frame metrics for the current theme and scale.
    pub fn frame_metrics(&self) -> FrameMetrics {
        self.renderer.metrics()
    }

    /// Read-only slice of current windows in bottom-to-top stacking order.
    pub fn windows(&self) -> &[Window] {
        &self.windows
    }

    /// Current number of connected clients.
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Registers a new client after protocol `Hello`, queueing its `Welcome` event.
    /// Returns `Err(Errno::ENOSPC)` if `limits.max_clients` is reached.
    pub fn add_client(&mut self, uid: u32, app_id: &str) -> Result<u32> {
        if self.clients.len() >= self.config.limits.max_clients {
            return Err(Errno::ENOSPC);
        }
        let id = self.next_client_id;
        self.next_client_id = self.next_client_id.wrapping_add(1).max(1);
        let may_manage = uid == 0 || uid == self.config.session_uid;
        let welcome = Event::Welcome(Welcome {
            version: PROTOCOL_VERSION,
            screen: self.config.screen,
            appearance: self.config.appearance.clone(),
            keyboard: self.input.layout().name().to_owned(),
        });
        self.clients.push(ClientRecord {
            id,
            app_id: app_id.to_owned(),
            may_manage,
            watching_windows: false,
            capture: None,
            outbox: vec![welcome],
        });
        Ok(id)
    }

    /// Updates a client's `app_id` (used when `server.rs` receives `Hello` asynchronously).
    pub fn set_client_app_id(&mut self, client_id: u32, app_id: &str) {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
            c.app_id = app_id.to_owned();
        }
    }

    /// Drains all queued outgoing protocol events for `client_id`.
    pub fn take_events(&mut self, client_id: u32) -> Vec<Event> {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
            core::mem::take(&mut c.outbox)
        } else {
            Vec::new()
        }
    }

    /// Re-queues unsent events into `client_id`'s bounded, coalescing outbox
    /// when a privileged socket write buffer is temporarily saturated.
    pub fn requeue_events(&mut self, client_id: u32, events: Vec<Event>) {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
            let tail = core::mem::take(&mut c.outbox);
            for ev in events.into_iter().chain(tail) {
                enqueue_event(&mut c.outbox, ev);
            }
        }
    }

    /// Removes a disconnected or stalled client and cleans up all of its windows.
    pub fn remove_client(&mut self, client_id: u32, now: Instant) {
        let handles: Vec<WindowHandle> = self
            .windows
            .iter()
            .filter(|w| w.client_id == client_id)
            .map(|w| w.handle)
            .collect();
        for h in handles {
            self.destroy_window_immediately(h, now);
        }
        self.clients.retain(|c| c.id != client_id);
    }

    /// True if there is pending damage or an active animation or pending frame delivery.
    pub fn needs_render(&self) -> bool {
        !self.damage.is_empty()
            || self.windows.iter().any(|w| w.anim.is_some())
            || self
                .windows
                .iter()
                .any(|w| w.pending_frame_serial.is_some())
    }

    /// Returns the earliest deadline at which the compositor needs to wake up
    /// (frame pacing, active animation, key repeat, close timeout, visual bell),
    /// or `None` when completely idle (enabling zero-CPU sleep).
    pub fn next_wake(&self, now: Instant) -> Option<Instant> {
        let mut wake: Option<Instant> = None;
        let mut consider = |t: Instant| {
            wake = Some(match wake {
                Some(cur) => cur.min(t),
                None => t,
            });
        };

        if self.needs_render() {
            let next_frame = match self.last_frame_at {
                Some(prev) => {
                    let target = prev + FRAME_INTERVAL;
                    if target > now { target } else { now }
                }
                None => now,
            };
            consider(next_frame);
        }

        if let Some(rep) = self.input.next_repeat_at() {
            consider(rep);
        }

        for w in &self.windows {
            if let Some(sent) = w.close_sent_at
                && !w.unresponsive
            {
                consider(sent + self.config.limits.close_timeout);
            }
            if let Some(until) = w.bell_until {
                consider(until);
            }
        }

        wake
    }

    /// Advances timers: key repeat, window animations, visual bells and 5-second
    /// unresponsive-close detection.
    pub fn tick(&mut self, now: Instant) {
        // 1. Key repeat.
        while let Some(stroke) = self.input.poll_repeat(now) {
            if let Some(handle) = self.focused
                && let Some(w) = self.window_by_handle(handle)
                && (!self.locked || w.base_layer == Layer::Lock)
            {
                let cid = w.client_id;
                let wid = w.id;
                self.push_event(cid, stroke.into_event(wid));
            }
        }

        // 2. Unresponsive close timeout and visual bell expiry.
        let timeout = self.config.limits.close_timeout;
        let m = self.renderer.metrics();
        let mut bell_damage = Vec::new();
        let mut unresp_damage = Vec::new();
        for w in &mut self.windows {
            if let Some(sent) = w.close_sent_at
                && !w.unresponsive
                && now.saturating_duration_since(sent) >= timeout
            {
                w.unresponsive = true;
                unresp_damage.push(w.visual_bounds(&m, now));
            }
            if let Some(until) = w.bell_until
                && now >= until
            {
                w.bell_until = None;
                bell_damage.push(w.visual_bounds(&m, now));
            }
        }
        for r in unresp_damage.into_iter().chain(bell_damage) {
            self.add_damage(r);
        }

        // 3. Advance window animations.
        let mut finished_close: Vec<WindowHandle> = Vec::new();
        let mut anim_damage: Vec<Rect> = Vec::new();
        for w in &mut self.windows {
            let Some(anim) = w.anim else {
                continue;
            };
            if let Some(last_drawn) = w.last_drawn_bounds {
                anim_damage.push(last_drawn);
            }
            let cur_bounds = w.visual_bounds(&m, now);
            let (_, _, done) = anim.sample(now);
            anim_damage.push(cur_bounds);
            if done {
                w.anim = None;
                anim_damage.push(w.visual_bounds(&m, now));
                if anim.kind == AnimKind::Close || w.closing {
                    finished_close.push(w.handle);
                }
            }
        }
        for r in anim_damage {
            self.add_damage(r);
        }
        for h in finished_close {
            self.destroy_window_immediately(h, now);
        }
    }

    /// Composes damaged rectangles into the back buffer, presents only damaged
    /// rectangles to the screen output, delivers `FrameDone` events and updates
    /// waiting capture clients.
    ///
    /// Returns `Ok(true)` if a frame was composed and presented, `Ok(false)` if
    /// skipped due to no damage or 60 FPS frame pacing.
    pub fn render_if_due(&mut self, now: Instant, force: bool) -> Result<bool> {
        if !force && !self.needs_render() {
            return Ok(false);
        }
        if !force
            && let Some(prev) = self.last_frame_at
            && now.saturating_duration_since(prev) < FRAME_INTERVAL
        {
            return Ok(false);
        }

        // Update pointer damage if pointer bounds shifted.
        let new_ptr_rect =
            self.renderer
                .pointer_bounds(self.pointer_shape, self.input.x, self.input.y);
        if new_ptr_rect != self.last_pointer_rect {
            if let Some(old) = self.last_pointer_rect {
                self.add_damage(old);
            }
            if let Some(new_r) = new_ptr_rect {
                self.add_damage(new_r);
            }
            self.last_pointer_rect = new_ptr_rect;
        }

        let dmg_rects = self.damage.take();
        let has_damage = !dmg_rects.is_empty();

        if has_damage {
            let t0 = Instant::now();
            self.compose_region(&dmg_rects, true, now);
            let compose_dur = t0.elapsed();

            let t1 = Instant::now();
            let pixels = self.output.present(&self.back, &dmg_rects)?;
            let flush_dur = t1.elapsed();

            self.stats.record(compose_dur, flush_dur, pixels);
            if self.config.stats {
                fe_ulib::eprintln!(
                    "compositor: frame={} compose={}us flush={}us pixels={}",
                    self.stats.frames,
                    self.stats.last_compose_us,
                    self.stats.last_flush_us,
                    pixels
                );
            }

            // Record damage for active capture clients and flush waiting captures.
            self.update_captures(&dmg_rects);
        }

        self.last_frame_at = Some(now);

        // Deliver FrameDone to clients whose Commit was included in this frame.
        let mut frame_dones: Vec<(u32, WindowId, u32)> = Vec::new();
        for w in &mut self.windows {
            if let Some(serial) = w.pending_frame_serial.take() {
                frame_dones.push((w.client_id, w.id, serial));
            }
        }
        for (cid, wid, serial) in frame_dones {
            self.push_event(
                cid,
                Event::FrameDone {
                    window: wid,
                    serial,
                },
            );
        }

        Ok(has_damage)
    }

    /// Composes `damage` onto `self.back` (exposed for pixel-exact testing).
    pub fn compose_region(&mut self, damage: &[Rect], use_occlusion: bool, now: Instant) {
        let overlay = make_scene_overlay(
            self.locked,
            self.focused,
            self.grab,
            self.hovered,
            self.hovered_zone,
            self.snap_preview,
            self.switcher.as_ref(),
            (self.input.x, self.input.y),
            self.pointer_shape,
            now,
        );
        let visible: Vec<&Window> = self
            .windows
            .iter()
            .filter(|w| w.is_visible(self.locked))
            .collect();
        self.renderer
            .compose(&mut self.back, &visible, damage, &overlay, use_occlusion);
        let m = self.renderer.metrics();
        for w in &mut self.windows {
            if w.is_visible(self.locked) {
                w.last_drawn_bounds = Some(w.visual_bounds(&m, now));
            } else {
                w.last_drawn_bounds = None;
            }
        }
    }

    /// Renders a full unculled reference surface of the current scene (for testing).
    pub fn render_reference_full(&mut self, now: Instant) -> Surface<'static> {
        let mut surface = Surface::new(
            self.config.screen.width as i32,
            self.config.screen.height as i32,
        );
        let full = [surface.bounds()];
        let overlay = make_scene_overlay(
            self.locked,
            self.focused,
            self.grab,
            self.hovered,
            self.hovered_zone,
            self.snap_preview,
            self.switcher.as_ref(),
            (self.input.x, self.input.y),
            self.pointer_shape,
            now,
        );
        let visible: Vec<&Window> = self
            .windows
            .iter()
            .filter(|w| w.is_visible(self.locked))
            .collect();
        self.renderer
            .compose(&mut surface, &visible, &full, &overlay, false);
        surface
    }

    /// Processes a single protocol request from `client_id`.
    pub fn handle_request(&mut self, client_id: u32, request: Request, now: Instant) {
        let Some(may_manage) = self.client_may_manage(client_id) else {
            return;
        };

        // Defense-in-depth privilege gate (ClientConn already checks this on wire).
        if request_needs_rights(&request) && !may_manage {
            self.send_error(
                client_id,
                request_window(&request),
                ErrorCode::PermissionDenied,
                request_kind(&request),
                "privileged request requires session owner or root",
            );
            return;
        }

        match request {
            Request::Hello { .. } => {
                self.send_error(
                    client_id,
                    None,
                    ErrorCode::Protocol,
                    req_kind::HELLO,
                    "duplicate hello",
                );
            }
            Request::CreateWindow { window, spec } => {
                self.req_create_window(client_id, window, spec, may_manage, now);
            }
            Request::Attach { window, buffer } => {
                self.req_attach(client_id, window, buffer);
            }
            Request::Commit {
                window,
                serial,
                damage,
            } => {
                self.req_commit(client_id, window, serial, damage, now);
            }
            Request::SetTitle { window, title } => {
                self.req_set_title(client_id, window, title, now);
            }
            Request::SetState { window, state } => {
                self.req_set_state(client_id, window, state, now);
            }
            Request::Resize {
                window,
                width,
                height,
            } => {
                self.req_resize(client_id, window, width, height, now);
            }
            Request::Move { window, x, y } => {
                self.req_move(client_id, window, x, y, now);
            }
            Request::StartMove { window } => {
                self.req_start_move(client_id, window);
            }
            Request::StartResize { window, edge } => {
                self.req_start_resize(client_id, window, edge);
            }
            Request::Raise { window } => {
                self.req_raise(client_id, window, now);
            }
            Request::Close { window } => {
                self.req_close(client_id, window, now);
            }
            Request::SetPointer { window, shape } => {
                self.req_set_pointer(client_id, window, shape);
            }
            Request::SetClipboard { text } => {
                self.req_set_clipboard(client_id, text, may_manage);
            }
            Request::RequestClipboard => {
                self.req_get_clipboard(client_id, may_manage);
            }
            Request::Notify(notification) => {
                self.req_notify(client_id, notification);
            }
            Request::SetOpaqueRegion { window, rects } => {
                self.req_set_opaque_region(client_id, window, rects, now);
            }
            Request::SetReserved { window, edge, size } => {
                self.req_set_reserved(client_id, window, edge, size, may_manage, now);
            }
            Request::Bell { window } => {
                self.req_bell(client_id, window, may_manage, now);
            }
            Request::WatchWindows => {
                self.req_watch_windows(client_id);
            }
            Request::ActivateWindow { window } => {
                self.req_activate_window(client_id, window, now);
            }
            Request::MinimiseWindow { window } => {
                self.req_minimise_window(client_id, window, now);
            }
            Request::CloseWindow { window } => {
                self.req_close_window(client_id, window, now);
            }
            Request::CloseNotification { id } => {
                self.req_close_notification(id);
            }
            Request::SetAppearance(appearance) => {
                self.req_set_appearance(client_id, appearance, now);
            }
            Request::SetLocked { locked } => {
                self.set_locked(locked, now);
            }
            Request::Capture(spec) => {
                self.req_capture(client_id, spec, now);
            }
            Request::Inject(input) => {
                self.handle_injected_input(input, now);
            }
            Request::SetKeyboardLayout { name } => {
                self.req_set_keyboard_layout(client_id, &name);
            }
            Request::Quit => {
                self.should_quit = true;
            }
        }
    }

    /// Processes a hardware input event from `/dev/input`.
    pub fn handle_hardware_input(&mut self, ev: fe_abi::input::InputEvent, now: Instant) {
        let sw = self.config.screen.width as i32;
        let sh = self.config.screen.height as i32;
        match ev.kind {
            EV_REL => match ev.code {
                REL_X => {
                    if self.input.apply_relative(ev.value, 0, sw, sh, now) {
                        self.on_pointer_moved(now);
                    }
                }
                REL_Y => {
                    if self.input.apply_relative(0, ev.value, sw, sh, now) {
                        self.on_pointer_moved(now);
                    }
                }
                REL_WHEEL => {
                    self.on_wheel(0, ev.value, now);
                }
                REL_HWHEEL => {
                    self.on_wheel(ev.value, 0, now);
                }
                _ => {}
            },
            EV_ABS => match ev.code {
                ABS_X => {
                    if self.input.apply_abs_x(ev.value, sw) {
                        self.on_pointer_moved(now);
                    }
                }
                ABS_Y => {
                    if self.input.apply_abs_y(ev.value, sh) {
                        self.on_pointer_moved(now);
                    }
                }
                _ => {}
            },
            EV_KEY => {
                if is_pointer_button(ev.code) {
                    let pressed = ev.value != 0;
                    self.on_pointer_button(ev.code, pressed, now);
                } else {
                    let action = match ev.value {
                        0 => KeyAction::Released,
                        1 => KeyAction::Pressed,
                        _ => KeyAction::Repeated,
                    };
                    self.on_key(ev.code, action, now);
                }
            }
            _ => {}
        }
    }

    /// Processes an injected input event from a privileged client (`uictl`, `remoted`).
    pub fn handle_injected_input(&mut self, input: Input, now: Instant) {
        let sw = self.config.screen.width as i32;
        let sh = self.config.screen.height as i32;
        match input {
            Input::PointerMotion { x, y } => {
                if self.input.set_position(x, y, sw, sh) {
                    self.on_pointer_moved(now);
                }
            }
            Input::PointerDelta { dx, dy } => {
                if self.input.apply_delta_raw(dx, dy, sw, sh) {
                    self.on_pointer_moved(now);
                }
            }
            Input::Button { button, pressed } => {
                self.on_pointer_button(button, pressed, now);
            }
            Input::Wheel { dx, dy } => {
                self.on_wheel(dx, dy, now);
            }
            Input::Key { code, action } => {
                self.on_key(code, action, now);
            }
            Input::Text(text) => {
                self.on_injected_text(&text);
            }
        }
    }

    // ---------------------------------------------------------------------
    // Protocol request handlers
    // ---------------------------------------------------------------------

    fn req_create_window(
        &mut self,
        client_id: u32,
        wid: WindowId,
        spec: WindowSpec,
        may_manage: bool,
        now: Instant,
    ) {
        if spec.kind.needs_rights() && !may_manage {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::PermissionDenied,
                req_kind::CREATE_WINDOW,
                "privileged window kind not allowed",
            );
            return;
        }
        if self.find_window_index(client_id, wid).is_some() {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::CREATE_WINDOW,
                "window id already exists",
            );
            return;
        }
        let active_total = self.windows.len();
        let client_count = self
            .windows
            .iter()
            .filter(|w| w.client_id == client_id)
            .count();
        if active_total >= self.config.limits.max_total_windows
            || client_count >= self.config.limits.max_windows_per_client
        {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::Limit,
                req_kind::CREATE_WINDOW,
                "window quota exceeded",
            );
            return;
        }

        // Resolve parent for Dialog / Popup.
        let parent_handle = match spec.kind {
            WindowKind::Dialog { parent } | WindowKind::Popup { parent, .. } => {
                let Some(idx) = self.find_window_index(client_id, parent) else {
                    self.send_error(
                        client_id,
                        Some(wid),
                        ErrorCode::BadWindow,
                        req_kind::CREATE_WINDOW,
                        "parent window does not exist",
                    );
                    return;
                };
                Some(self.windows[idx].handle)
            }
            _ => None,
        };

        let base_layer = match spec.kind {
            WindowKind::Desktop => Layer::Background,
            WindowKind::Normal => Layer::Normal,
            WindowKind::Bar => Layer::Bar,
            WindowKind::Overlay => Layer::Overlay,
            WindowKind::Notification => Layer::Notification,
            WindowKind::LockScreen => Layer::Lock,
            WindowKind::Dialog { .. } => {
                if let Some(ph) = parent_handle
                    && let Some(p) = self.window_by_handle(ph)
                {
                    if p.base_layer == Layer::Lock {
                        Layer::Lock
                    } else {
                        Layer::Normal
                    }
                } else {
                    Layer::Normal
                }
            }
            WindowKind::Popup { .. } => {
                if let Some(ph) = parent_handle
                    && let Some(p) = self.window_by_handle(ph)
                {
                    match p.base_layer {
                        Layer::Lock => Layer::Lock,
                        Layer::Bar | Layer::Overlay => Layer::Overlay,
                        Layer::Notification => Layer::Notification,
                        _ => Layer::Normal,
                    }
                } else {
                    Layer::Normal
                }
            }
        };

        let decorated = matches!(spec.kind, WindowKind::Normal | WindowKind::Dialog { .. });
        let m = self.renderer.metrics();
        let work = self.current_work_area();
        let screen = self.config.screen;

        let min_size = if decorated {
            Size::new(
                if spec.min_size.width == 0 {
                    DEFAULT_MIN_WIDTH
                } else {
                    spec.min_size.width
                },
                if spec.min_size.height == 0 {
                    DEFAULT_MIN_HEIGHT
                } else {
                    spec.min_size.height
                },
            )
        } else {
            spec.min_size
        };

        let (cw, ch) = match spec.kind {
            WindowKind::Desktop | WindowKind::LockScreen => {
                (screen.width as i32, screen.height as i32)
            }
            _ => {
                let raw_w = (spec.size.width as i32).max(1);
                let raw_h = (spec.size.height as i32).max(1);
                let min_w = if decorated {
                    min_size.width.max(140) as i32
                } else {
                    min_size.width.max(1) as i32
                };
                let min_h = if decorated {
                    min_size.height.max(48) as i32
                } else {
                    min_size.height.max(1) as i32
                };
                let max_w = if spec.max_size.width > 0 {
                    (spec.max_size.width as i32).max(min_w)
                } else {
                    screen.width as i32
                };
                let max_h = if spec.max_size.height > 0 {
                    (spec.max_size.height as i32).max(min_h)
                } else {
                    screen.height as i32
                };
                (raw_w.clamp(min_w, max_w), raw_h.clamp(min_h, max_h))
            }
        };

        let rect = match spec.kind {
            WindowKind::Desktop | WindowKind::LockScreen => {
                Rect::from_size(screen.width as i32, screen.height as i32)
            }
            WindowKind::Bar => Rect::new(0, 0, cw, ch),
            WindowKind::Overlay => {
                let x = ((screen.width as i32) - cw) / 2;
                let y = ((screen.height as i32) - ch) / 2;
                Rect::new(x.max(0), y.max(0), cw, ch)
            }
            WindowKind::Notification => {
                let x = (work.right() - cw - 12).max(work.x);
                let y = work.y + 12;
                Rect::new(x, y, cw, ch)
            }
            WindowKind::Dialog { .. } => {
                let parent_frame = parent_handle
                    .and_then(|ph| self.window_by_handle(ph))
                    .map(|p| p.frame_rect(&m))
                    .unwrap_or(work);
                center_on_parent(cw, ch, parent_frame, work, screen, decorated, &m)
            }
            WindowKind::Popup { x, y, .. } => {
                let (px, py) = parent_handle
                    .and_then(|ph| self.window_by_handle(ph))
                    .map(|p| (p.rect.x, p.rect.y))
                    .unwrap_or((0, 0));
                let rx = px
                    .saturating_add(x)
                    .clamp(0, (screen.width as i32 - cw).max(0));
                let ry = py
                    .saturating_add(y)
                    .clamp(0, (screen.height as i32 - ch).max(0));
                Rect::new(rx, ry, cw, ch)
            }
            WindowKind::Normal => {
                let existing: Vec<Rect> = self
                    .windows
                    .iter()
                    .filter(|w| {
                        !w.closing
                            && !w.state.minimized
                            && w.base_layer == Layer::Normal
                            && matches!(w.kind, WindowKind::Normal)
                    })
                    .map(|w| w.frame_rect(&m))
                    .collect();
                let placed =
                    smart_place(cw, ch, work, &existing, decorated, &m, self.cascade_index);
                self.cascade_index = self.cascade_index.wrapping_add(1);
                clamp_content_position(placed, work, screen, decorated, &m)
            }
        };

        let app_id = self
            .clients
            .iter()
            .find(|c| c.id == client_id)
            .map(|c| c.app_id.clone())
            .unwrap_or_default();

        let handle = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1).max(1);

        let win = Window {
            handle,
            client_id,
            id: wid,
            app_id,
            title: spec.title,
            icon: spec.icon,
            kind: spec.kind,
            parent_handle,
            base_layer,
            decorated,
            rect,
            saved_rect: None,
            min_size,
            max_size: spec.max_size,
            state: WindowState::default(),
            snapped: SnapKind::None,
            pointer: PointerShape::Arrow,
            reserved: None,
            opaque_rects: Vec::new(),
            buffer: None,
            buffer_mapped_bytes: 0,
            pending_buffer: None,
            pending_buffer_mapped_bytes: 0,
            attach_failed: false,
            mapped: false,
            closing: false,
            close_sent_at: None,
            unresponsive: false,
            last_configured: None,
            pending_frame_serial: None,
            anim: None,
            last_drawn_bounds: None,
            bell_until: None,
        };

        let is_task = win.is_task_window();
        self.windows.push(win);
        self.sort_stack();

        // Send initial Configure with final clamped size.
        self.send_configure(handle);

        // Focus new interactive windows (respecting lock isolation).
        let should_focus = match spec.kind {
            WindowKind::LockScreen => self.locked,
            WindowKind::Normal | WindowKind::Dialog { .. } | WindowKind::Overlay => !self.locked,
            _ => false,
        };
        if should_focus {
            self.set_focus(Some(handle), now);
            self.show_desktop_saved.clear();
        }
        if is_task {
            self.broadcast_window_changed(handle);
        }
    }

    fn req_attach(&mut self, client_id: u32, wid: WindowId, spec: BufferSpec) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::ATTACH,
                "unknown window",
            );
            return;
        };

        // Validate dimensions and page-aligned byte length against quotas before opening shm.
        let raw_bytes = match spec.byte_len() {
            Ok(b) => b,
            Err(_) => {
                self.windows[idx].attach_failed = true;
                self.send_error(
                    client_id,
                    Some(wid),
                    ErrorCode::BadBuffer,
                    req_kind::ATTACH,
                    "invalid buffer dimensions",
                );
                return;
            }
        };
        let aligned_spec_bytes = page_aligned_bytes(raw_bytes);

        // Account for replacing this window's pending buffer (or committed buffer on commit).
        let old_pending = self.windows[idx].pending_buffer_mapped_bytes;
        let client_bytes: usize = self
            .windows
            .iter()
            .filter(|w| w.client_id == client_id)
            .map(Window::buffer_bytes)
            .sum::<usize>()
            .saturating_sub(old_pending);
        let total_bytes: usize = self
            .windows
            .iter()
            .map(Window::buffer_bytes)
            .sum::<usize>()
            .saturating_sub(old_pending);

        if client_bytes.saturating_add(aligned_spec_bytes)
            > self.config.limits.max_client_buffer_bytes
            || total_bytes.saturating_add(aligned_spec_bytes)
                > self.config.limits.max_total_buffer_bytes
        {
            self.windows[idx].attach_failed = true;
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::Limit,
                req_kind::ATTACH,
                "buffer memory quota exceeded",
            );
            return;
        }

        // Inspect the actual mapped shared-memory size and enforce page-aligned quotas.
        let actual_bytes = match SharedMemory::open(spec.shm) {
            Ok(probe) => {
                if probe.len() < raw_bytes {
                    self.windows[idx].attach_failed = true;
                    self.send_error(
                        client_id,
                        Some(wid),
                        ErrorCode::BadBuffer,
                        req_kind::ATTACH,
                        "shared memory missing or smaller than announced size",
                    );
                    return;
                }
                page_aligned_bytes(probe.len())
            }
            Err(_) => {
                self.windows[idx].attach_failed = true;
                self.send_error(
                    client_id,
                    Some(wid),
                    ErrorCode::BadBuffer,
                    req_kind::ATTACH,
                    "shared memory missing or smaller than announced size",
                );
                return;
            }
        };

        if client_bytes.saturating_add(actual_bytes) > self.config.limits.max_client_buffer_bytes
            || total_bytes.saturating_add(actual_bytes) > self.config.limits.max_total_buffer_bytes
        {
            self.windows[idx].attach_failed = true;
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::Limit,
                req_kind::ATTACH,
                "buffer memory quota exceeded",
            );
            return;
        }

        match ClientBuffer::open(&spec) {
            Ok(buf) => {
                self.windows[idx].pending_buffer = Some(buf);
                self.windows[idx].pending_buffer_mapped_bytes = actual_bytes;
                self.windows[idx].attach_failed = false;
            }
            Err(_) => {
                self.windows[idx].attach_failed = true;
                self.send_error(
                    client_id,
                    Some(wid),
                    ErrorCode::BadBuffer,
                    req_kind::ATTACH,
                    "shared memory missing or smaller than announced size",
                );
            }
        }
    }

    fn req_commit(
        &mut self,
        client_id: u32,
        wid: WindowId,
        serial: u32,
        damage: Vec<AbiRect>,
        now: Instant,
    ) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::COMMIT,
                "unknown window",
            );
            return;
        };

        if self.windows[idx].attach_failed {
            self.windows[idx].attach_failed = false;
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadBuffer,
                req_kind::COMMIT,
                "previous attach failed",
            );
            return;
        }

        let swapped_buffer = if let Some(new_buf) = self.windows[idx].pending_buffer.take() {
            let mapped = self.windows[idx].pending_buffer_mapped_bytes;
            self.windows[idx].pending_buffer_mapped_bytes = 0;
            self.windows[idx].buffer = Some(new_buf);
            self.windows[idx].buffer_mapped_bytes = mapped;
            true
        } else {
            false
        };

        if self.windows[idx].buffer.is_none() {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadBuffer,
                req_kind::COMMIT,
                "commit without attached buffer",
            );
            return;
        }

        let first_map = !self.windows[idx].mapped;
        self.windows[idx].mapped = true;
        self.windows[idx].pending_frame_serial = Some(serial);

        let m = self.renderer.metrics();
        if first_map
            && !self.config.appearance.reduce_motion
            && matches!(
                self.windows[idx].kind,
                WindowKind::Normal | WindowKind::Dialog { .. }
            )
        {
            let target = self.windows[idx].rect;
            self.windows[idx].anim = Some(WindowAnim::open(target, now));
        }

        let visible = self.windows[idx].is_visible(self.locked);
        if visible {
            if first_map || swapped_buffer || damage.is_empty() {
                let vb = self.windows[idx].visual_bounds(&m, now);
                self.add_damage(vb);
            } else {
                let content = self.windows[idx].rect;
                for r in damage {
                    let Some(gr) = sanitize_wire_rect(r) else {
                        continue;
                    };
                    let shifted = Rect::new(
                        content.x.saturating_add(gr.x),
                        content.y.saturating_add(gr.y),
                        gr.w,
                        gr.h,
                    );
                    let clipped = shifted.intersect(content);
                    if !clipped.is_empty() {
                        self.add_damage(clipped);
                    }
                }
            }
        }
    }

    fn req_set_title(&mut self, client_id: u32, wid: WindowId, title: String, now: Instant) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::SET_TITLE,
                "unknown window",
            );
            return;
        };
        if self.windows[idx].title != title {
            self.windows[idx].title = title;
            let handle = self.windows[idx].handle;
            let m = self.renderer.metrics();
            if self.windows[idx].is_visible(self.locked)
                && let Some(tb) = self.windows[idx].title_bar_rect(&m)
            {
                self.add_damage(tb);
            }
            if self.windows[idx].is_task_window() {
                self.broadcast_window_changed(handle);
            }
        }
        let _ = now;
    }

    fn req_set_state(
        &mut self,
        client_id: u32,
        wid: WindowId,
        req_state: StateRequest,
        now: Instant,
    ) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::SET_STATE,
                "unknown window",
            );
            return;
        };
        let handle = self.windows[idx].handle;
        if !matches!(self.windows[idx].kind, WindowKind::Normal) {
            return;
        }
        match req_state {
            StateRequest::Maximize => self.snap_or_maximize_window(handle, SnapKind::Maximize, now),
            StateRequest::Restore => self.restore_window(handle, now),
            StateRequest::Minimize => self.minimize_window(handle, now),
            StateRequest::Fullscreen => self.set_fullscreen(handle, true, now),
        }
    }

    fn req_resize(&mut self, client_id: u32, wid: WindowId, width: u32, height: u32, now: Instant) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::RESIZE,
                "unknown window",
            );
            return;
        };
        let handle = self.windows[idx].handle;
        if self.windows[idx].state.maximized || self.windows[idx].state.fullscreen {
            self.send_configure(handle);
            return;
        }
        let m = self.renderer.metrics();
        let old_vb = self.windows[idx].visual_bounds(&m, now);
        let (cw, ch) =
            self.windows[idx].clamp_content_size(width as i32, height as i32, self.config.screen);
        self.windows[idx].rect.w = cw;
        self.windows[idx].rect.h = ch;
        let new_vb = self.windows[idx].visual_bounds(&m, now);
        if self.windows[idx].is_visible(self.locked) {
            self.add_damage(old_vb);
            self.add_damage(new_vb);
        }
        self.send_configure(handle);
    }

    fn req_move(&mut self, client_id: u32, wid: WindowId, x: i32, y: i32, now: Instant) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::MOVE,
                "unknown window",
            );
            return;
        };
        let kind = self.windows[idx].kind;
        // Normal/Dialog windows are positioned by the compositor unless privileged.
        let may_manage = self.client_may_manage(client_id).unwrap_or(false);
        if matches!(kind, WindowKind::Normal | WindowKind::Dialog { .. }) && !may_manage {
            return;
        }
        let m = self.renderer.metrics();
        let old_vb = self.windows[idx].visual_bounds(&m, now);
        let work = self.current_work_area();
        let target = Rect::new(x, y, self.windows[idx].rect.w, self.windows[idx].rect.h);
        let clamped = if matches!(kind, WindowKind::Normal | WindowKind::Dialog { .. }) {
            clamp_content_position(
                target,
                work,
                self.config.screen,
                self.windows[idx].has_frame(),
                &m,
            )
        } else {
            Rect::new(
                x.clamp(0, (self.config.screen.width as i32 - target.w).max(0)),
                y.clamp(0, (self.config.screen.height as i32 - target.h).max(0)),
                target.w,
                target.h,
            )
        };
        self.windows[idx].rect = clamped;
        let new_vb = self.windows[idx].visual_bounds(&m, now);
        if self.windows[idx].is_visible(self.locked) {
            self.add_damage(old_vb);
            self.add_damage(new_vb);
        }
    }

    fn req_start_move(&mut self, client_id: u32, wid: WindowId) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::START_MOVE,
                "unknown window",
            );
            return;
        };
        if !self.input.any_button_pressed() {
            return;
        }
        let w = &self.windows[idx];
        let handle = w.handle;
        if self.locked && w.base_layer != Layer::Lock {
            return;
        }
        if !w.mapped || w.state.minimized {
            return;
        }
        let pointer_on_window = matches!(self.grab, Some(Grab::Client { handle: gh }) if gh == handle)
            || self.hovered == Some(handle);
        if !pointer_on_window {
            return;
        }
        if matches!(w.kind, WindowKind::Normal | WindowKind::Dialog { .. }) && !w.state.fullscreen {
            let was_snapped = w.state.maximized || w.snapped != SnapKind::None;
            self.grab = Some(Grab::Move {
                handle,
                start_ptr: (self.input.x, self.input.y),
                start_rect: w.rect,
                was_snapped,
                unmax_done: false,
            });
            self.set_pointer_shape(PointerShape::Move);
        }
    }

    fn req_start_resize(&mut self, client_id: u32, wid: WindowId, edge: ResizeEdge) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::START_RESIZE,
                "unknown window",
            );
            return;
        };
        if !self.input.any_button_pressed() {
            return;
        }
        let handle = self.windows[idx].handle;
        if self.locked && self.windows[idx].base_layer != Layer::Lock {
            return;
        }
        if !self.windows[idx].mapped || self.windows[idx].state.minimized {
            return;
        }
        let pointer_on_window = matches!(self.grab, Some(Grab::Client { handle: gh }) if gh == handle)
            || self.hovered == Some(handle);
        if !pointer_on_window {
            return;
        }
        if self.windows[idx].can_resize() && !self.windows[idx].state.maximized {
            self.windows[idx].state.resizing = true;
            let start_rect = self.windows[idx].rect;
            self.grab = Some(Grab::Resize {
                handle,
                edge,
                start_ptr: (self.input.x, self.input.y),
                start_rect,
            });
            self.set_pointer_shape(pointer_for_resize(edge));
            self.send_configure(handle);
        }
    }

    fn req_raise(&mut self, client_id: u32, wid: WindowId, now: Instant) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::RAISE,
                "unknown window",
            );
            return;
        };
        let handle = self.windows[idx].handle;
        if self.locked && self.windows[idx].base_layer != Layer::Lock {
            return;
        }
        if !self.windows[idx].mapped || self.windows[idx].state.minimized {
            return;
        }
        self.raise_and_focus(handle, now);
    }

    fn req_close(&mut self, client_id: u32, wid: WindowId, now: Instant) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::CLOSE,
                "unknown window",
            );
            return;
        };
        let handle = self.windows[idx].handle;
        self.close_window_graceful(handle, now);
    }

    fn req_set_pointer(&mut self, client_id: u32, wid: WindowId, shape: PointerShape) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::SET_POINTER,
                "unknown window",
            );
            return;
        };
        self.windows[idx].pointer = shape;
        let handle = self.windows[idx].handle;
        if self.grab.is_none()
            && self.hovered == Some(handle)
            && self.hovered_zone == Some(HitZone::Client)
        {
            self.set_pointer_shape(shape);
        }
    }

    fn req_set_clipboard(&mut self, client_id: u32, text: String, may_manage: bool) {
        let allowed = if self.locked {
            self.focused
                .and_then(|h| self.window_by_handle(h))
                .is_some_and(|w| w.client_id == client_id && w.base_layer == Layer::Lock)
        } else {
            may_manage
                || self
                    .focused
                    .and_then(|h| self.window_by_handle(h))
                    .is_some_and(|w| w.client_id == client_id)
        };
        if !allowed {
            self.send_error(
                client_id,
                None,
                ErrorCode::PermissionDenied,
                req_kind::SET_CLIPBOARD,
                "only the focused window may write the clipboard",
            );
            return;
        }
        self.clipboard = text;
    }

    fn req_get_clipboard(&mut self, client_id: u32, may_manage: bool) {
        let allowed = if self.locked {
            may_manage
                || self
                    .focused
                    .and_then(|h| self.window_by_handle(h))
                    .is_some_and(|w| w.client_id == client_id && w.base_layer == Layer::Lock)
        } else {
            may_manage
                || self
                    .focused
                    .and_then(|h| self.window_by_handle(h))
                    .is_some_and(|w| w.client_id == client_id)
        };
        if !allowed {
            self.send_error(
                client_id,
                None,
                ErrorCode::PermissionDenied,
                req_kind::REQUEST_CLIPBOARD,
                "only the focused window may read the clipboard",
            );
            return;
        }
        let text = if self.locked && !may_manage {
            String::new()
        } else {
            self.clipboard.clone()
        };
        self.push_event(client_id, Event::Clipboard { text });
    }

    fn req_notify(&mut self, client_id: u32, notification: Notification) {
        let client_notifs = self
            .notifications
            .iter()
            .filter(|n| n.client_id == client_id)
            .count();
        if client_notifs >= self.config.limits.max_notifications_per_client {
            self.send_error(
                client_id,
                None,
                ErrorCode::Limit,
                req_kind::NOTIFY,
                "per-client notification limit exceeded",
            );
            return;
        }

        let app_id = self
            .clients
            .iter()
            .find(|c| c.id == client_id)
            .map(|c| c.app_id.clone())
            .unwrap_or_default();

        if self.notifications.len() >= self.config.limits.max_notifications
            && !self.notifications.is_empty()
        {
            let dropped = self.notifications.remove(0);
            self.broadcast_to_watchers(Event::NotificationClosed { id: dropped.id });
        }

        let id = self.next_notification_id;
        self.next_notification_id = self.next_notification_id.wrapping_add(1).max(1);
        self.notifications.push(ActiveNotification {
            id,
            client_id,
            app_id: app_id.clone(),
            notification: notification.clone(),
        });
        self.broadcast_to_watchers(Event::NotificationPosted {
            id,
            app_id,
            notification,
        });
    }

    fn req_set_opaque_region(
        &mut self,
        client_id: u32,
        wid: WindowId,
        rects: Vec<AbiRect>,
        now: Instant,
    ) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::SET_OPAQUE_REGION,
                "unknown window",
            );
            return;
        };
        let converted: Vec<Rect> = rects.into_iter().filter_map(sanitize_wire_rect).collect();
        self.windows[idx].opaque_rects = converted;
        let m = self.renderer.metrics();
        if self.windows[idx].is_visible(self.locked) {
            let vb = self.windows[idx].visual_bounds(&m, now);
            self.add_damage(vb);
        }
    }

    fn req_set_reserved(
        &mut self,
        client_id: u32,
        wid: WindowId,
        edge: fe_display::ScreenEdge,
        size: u32,
        may_manage: bool,
        now: Instant,
    ) {
        let Some(idx) = self.find_window_index(client_id, wid) else {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::BadWindow,
                req_kind::SET_RESERVED,
                "unknown window",
            );
            return;
        };
        if !may_manage || !matches!(self.windows[idx].kind, WindowKind::Bar) {
            self.send_error(
                client_id,
                Some(wid),
                ErrorCode::PermissionDenied,
                req_kind::SET_RESERVED,
                "only privileged bar windows may reserve screen edges",
            );
            return;
        }
        self.windows[idx].reserved = if size == 0 { None } else { Some((edge, size)) };
        self.reflow_for_work_area(now);
    }

    fn req_bell(&mut self, client_id: u32, wid: Option<WindowId>, may_manage: bool, now: Instant) {
        let target_idx = match wid {
            Some(id) => self.find_window_index(client_id, id),
            None => self
                .focused
                .and_then(|h| self.windows.iter().position(|w| w.handle == h)),
        };
        let Some(idx) = target_idx else {
            return;
        };
        if self.locked && self.windows[idx].base_layer != Layer::Lock {
            return;
        }
        if wid.is_none() && !may_manage && self.windows[idx].client_id != client_id {
            self.send_error(
                client_id,
                None,
                ErrorCode::PermissionDenied,
                req_kind::BELL,
                "only the focused client may ring the focused bell",
            );
            return;
        }
        self.windows[idx].bell_until = Some(now + Duration::from_millis(160));
        let m = self.renderer.metrics();
        if self.windows[idx].is_visible(self.locked) {
            let vb = self.windows[idx].visual_bounds(&m, now);
            self.add_damage(vb);
        }
    }

    fn req_watch_windows(&mut self, client_id: u32) {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
            c.watching_windows = true;
        }
        let list: Vec<WindowInfo> = self
            .windows
            .iter()
            .filter(|w| w.is_task_window())
            .map(|w| w.info(self.focused == Some(w.handle)))
            .collect();
        self.push_event(client_id, Event::WindowList { windows: list });
        let locked = self.locked;
        self.push_event(client_id, Event::LockedChanged { locked });
        let existing_notifs: Vec<ActiveNotification> = self.notifications.clone();
        for n in existing_notifs {
            self.push_event(
                client_id,
                Event::NotificationPosted {
                    id: n.id,
                    app_id: n.app_id,
                    notification: n.notification,
                },
            );
        }
    }

    fn req_activate_window(&mut self, client_id: u32, handle: WindowHandle, now: Instant) {
        let Some(idx) = self
            .windows
            .iter()
            .position(|w| w.handle == handle && !w.closing)
        else {
            self.send_error(
                client_id,
                Some(handle),
                ErrorCode::BadWindow,
                req_kind::ACTIVATE_WINDOW,
                "unknown window handle",
            );
            return;
        };
        if self.locked && self.windows[idx].base_layer != Layer::Lock {
            self.send_error(
                client_id,
                Some(handle),
                ErrorCode::Busy,
                req_kind::ACTIVATE_WINDOW,
                "screen is locked",
            );
            return;
        }
        if self.windows[idx].state.minimized {
            self.unminimize_window(handle, now);
        }
        self.raise_and_focus(handle, now);
    }

    fn req_minimise_window(&mut self, client_id: u32, handle: WindowHandle, now: Instant) {
        let Some(idx) = self
            .windows
            .iter()
            .position(|w| w.handle == handle && !w.closing)
        else {
            self.send_error(
                client_id,
                Some(handle),
                ErrorCode::BadWindow,
                req_kind::MINIMISE_WINDOW,
                "unknown window handle",
            );
            return;
        };
        if self.locked && self.windows[idx].base_layer != Layer::Lock {
            self.send_error(
                client_id,
                Some(handle),
                ErrorCode::Busy,
                req_kind::MINIMISE_WINDOW,
                "screen is locked",
            );
            return;
        }
        self.minimize_window(handle, now);
    }

    fn req_close_window(&mut self, client_id: u32, handle: WindowHandle, now: Instant) {
        let Some(idx) = self
            .windows
            .iter()
            .position(|w| w.handle == handle && !w.closing)
        else {
            self.send_error(
                client_id,
                Some(handle),
                ErrorCode::BadWindow,
                req_kind::CLOSE_WINDOW,
                "unknown window handle",
            );
            return;
        };
        if self.locked && self.windows[idx].base_layer != Layer::Lock {
            self.send_error(
                client_id,
                Some(handle),
                ErrorCode::Busy,
                req_kind::CLOSE_WINDOW,
                "screen is locked",
            );
            return;
        }
        self.request_user_close(handle, now);
    }

    fn req_close_notification(&mut self, id: u32) {
        let before = self.notifications.len();
        self.notifications.retain(|n| n.id != id);
        if self.notifications.len() != before {
            self.broadcast_to_watchers(Event::NotificationClosed { id });
        }
    }

    fn req_set_appearance(&mut self, client_id: u32, mut appearance: Appearance, now: Instant) {
        if !appearance.theme.is_empty() && fe_theme::ThemeId::from_name(&appearance.theme).is_none()
        {
            self.send_error(
                client_id,
                None,
                ErrorCode::NotSupported,
                req_kind::SET_APPEARANCE,
                "unknown theme name",
            );
            return;
        }
        if !appearance.accent.is_empty()
            && fe_theme::Accent::from_name(&appearance.accent).is_none()
        {
            self.send_error(
                client_id,
                None,
                ErrorCode::NotSupported,
                req_kind::SET_APPEARANCE,
                "unknown accent name",
            );
            return;
        }
        if appearance.theme.is_empty() {
            appearance.theme = self.config.appearance.theme.clone();
        }
        if appearance.accent.is_empty() {
            appearance.accent = self.config.appearance.accent.clone();
        }
        if appearance.wallpaper.is_empty() {
            appearance.wallpaper = self.config.appearance.wallpaper.clone();
        }
        if appearance.font_size == 0 {
            appearance.font_size = self.config.appearance.font_size;
        }
        let old_metrics = self.renderer.metrics();
        self.config.appearance = appearance.clone();
        self.renderer
            .set_appearance(&self.config.appearance, self.config.screen);
        if self.renderer.metrics() != old_metrics {
            self.reflow_for_work_area(now);
        }
        self.damage_full_screen();
        let ev = Event::AppearanceChanged(appearance);
        self.broadcast_all(ev);
    }

    fn req_set_keyboard_layout(&mut self, client_id: u32, name: &str) {
        let Some(layout) = Layout::from_name(name) else {
            self.send_error(
                client_id,
                None,
                ErrorCode::NotSupported,
                req_kind::SET_KEYBOARD_LAYOUT,
                "unknown keyboard layout",
            );
            return;
        };
        self.input.set_layout(layout);
        self.config.keyboard = layout;
        self.broadcast_all(Event::KeyboardChanged {
            layout: layout.name().to_owned(),
        });
    }

    fn req_capture(&mut self, client_id: u32, spec: BufferSpec, now: Instant) {
        let screen = self.config.screen;
        if spec.width != screen.width || spec.height != screen.height {
            self.send_error(
                client_id,
                None,
                ErrorCode::BadBuffer,
                req_kind::CAPTURE,
                "capture buffer dimensions do not match screen size",
            );
            return;
        }

        // Ensure the back buffer reflects the latest state before copying.
        if !self.damage.is_empty() {
            let _ = self.render_if_due(now, true);
        }

        let same_shm = self
            .clients
            .iter()
            .find(|c| c.id == client_id)
            .and_then(|c| c.capture.as_ref())
            .is_some_and(|cap| cap.buffer.spec().shm == spec.shm);

        if same_shm {
            let mut to_send: Option<Vec<AbiRect>> = None;
            if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id)
                && let Some(cap) = c.capture.as_mut()
            {
                let rects = cap.pending_damage.take();
                if rects.is_empty() {
                    cap.waiting = true;
                } else {
                    copy_back_to_capture(&self.back, &mut cap.buffer, &rects);
                    cap.waiting = false;
                    to_send = Some(rects.into_iter().map(AbiRect::from).collect());
                }
            }
            if let Some(rects) = to_send {
                self.push_event(client_id, Event::ScreenDamage { rects });
            }
            return;
        }

        let Ok(mut buf) = ClientBuffer::open(&spec) else {
            self.send_error(
                client_id,
                None,
                ErrorCode::BadBuffer,
                req_kind::CAPTURE,
                "failed to open capture shared memory",
            );
            return;
        };

        let full = [Rect::from_size(screen.width as i32, screen.height as i32)];
        copy_back_to_capture(&self.back, &mut buf, &full);

        if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
            c.capture = Some(CaptureTarget {
                buffer: buf,
                waiting: false,
                pending_damage: Region::new(),
            });
        }
        self.push_event(
            client_id,
            Event::ScreenDamage {
                rects: vec![AbiRect::from(full[0])],
            },
        );
    }

    // ---------------------------------------------------------------------
    // Lock-screen isolation
    // ---------------------------------------------------------------------

    /// Locks or unlocks the session, strictly isolating visibility, input,
    /// capture and management while locked.
    pub fn set_locked(&mut self, locked: bool, now: Instant) {
        if self.locked == locked {
            return;
        }
        self.locked = locked;
        self.grab = None;
        self.snap_preview = None;
        self.close_switcher(false, now);
        self.dismiss_all_popups(now);
        self.input.reset_keyboard();

        if locked {
            // Focus lock window if one already exists, otherwise clear focus so
            // no non-lock window can ever receive keyboard input while locked.
            let lock_handle = self
                .windows
                .iter()
                .rev()
                .find(|w| !w.closing && w.base_layer == Layer::Lock)
                .map(|w| w.handle);
            self.set_focus(lock_handle, now);
            // Send PointerLeave to any hovered non-lock window.
            if let Some(h) = self.hovered.take()
                && let Some(w) = self.window_by_handle(h)
                && w.base_layer != Layer::Lock
            {
                let cid = w.client_id;
                let wid = w.id;
                self.push_event(cid, Event::PointerLeave { window: wid });
            }
            self.hovered_zone = None;
        } else {
            // Restore focus to top MRU normal window.
            let next = self.top_focusable_handle();
            self.set_focus(next, now);
        }

        self.damage_full_screen();
        self.broadcast_to_watchers(Event::LockedChanged { locked });
        // Immediately compose so any capture sees the new lock state without stale pixels.
        let _ = self.render_if_due(now, true);
    }

    // ---------------------------------------------------------------------
    // Input routing and window management interactions
    // ---------------------------------------------------------------------

    fn on_pointer_moved(&mut self, now: Instant) {
        let px = self.input.x;
        let py = self.input.y;

        // Pointer sprite moved -> schedule pointer rect damage on next frame.
        let new_ptr = self.renderer.pointer_bounds(self.pointer_shape, px, py);
        if new_ptr != self.last_pointer_rect {
            if let Some(old) = self.last_pointer_rect {
                self.add_damage(old);
            }
            if let Some(r) = new_ptr {
                self.add_damage(r);
            }
            self.last_pointer_rect = new_ptr;
        }

        if let Some(grab) = self.grab {
            match grab {
                Grab::Move {
                    handle,
                    start_ptr,
                    start_rect,
                    was_snapped,
                    unmax_done,
                } => {
                    let dx = px - start_ptr.0;
                    let dy = py - start_ptr.1;
                    let m = self.renderer.metrics();
                    let work = self.current_work_area();

                    if was_snapped
                        && !unmax_done
                        && (dx.abs() > 6 || dy.abs() > 6)
                        && let Some(idx) = self.windows.iter().position(|w| w.handle == handle)
                    {
                        let old_vb = self.windows[idx].visual_bounds(&m, now);
                        let restored = self.windows[idx].saved_rect.take().unwrap_or(Rect::new(
                            start_rect.x,
                            start_rect.y,
                            640,
                            420,
                        ));
                        let new_x = (px - restored.w / 2)
                            .clamp(0, (self.config.screen.width as i32 - restored.w).max(0));
                        let new_y = py + m.title_h / 2;
                        self.windows[idx].state.maximized = false;
                        self.windows[idx].snapped = SnapKind::None;
                        self.windows[idx].rect = Rect::new(new_x, new_y, restored.w, restored.h);
                        let new_start_rect = self.windows[idx].rect;
                        self.grab = Some(Grab::Move {
                            handle,
                            start_ptr: (px, py),
                            start_rect: new_start_rect,
                            was_snapped: false,
                            unmax_done: true,
                        });
                        let new_vb = self.windows[idx].visual_bounds(&m, now);
                        self.add_damage(old_vb);
                        self.add_damage(new_vb);
                        self.send_configure(handle);
                        if self.windows[idx].is_task_window() {
                            self.broadcast_window_changed(handle);
                        }
                        return;
                    }

                    if let Some(idx) = self.windows.iter().position(|w| w.handle == handle) {
                        let old_vb = self.windows[idx].visual_bounds(&m, now);
                        let moved = Rect::new(
                            start_rect.x + dx,
                            start_rect.y + dy,
                            start_rect.w,
                            start_rect.h,
                        );
                        self.windows[idx].rect = clamp_content_position(
                            moved,
                            work,
                            self.config.screen,
                            self.windows[idx].has_frame(),
                            &m,
                        );
                        let new_vb = self.windows[idx].visual_bounds(&m, now);
                        self.add_damage(old_vb);
                        self.add_damage(new_vb);

                        // Drag-to-edge snap preview for Normal windows.
                        let next_snap = if self.windows[idx].can_maximize() && !self.locked {
                            if py <= work.y + SNAP_EDGE_THRESHOLD {
                                SnapKind::Maximize
                            } else if px <= work.x + SNAP_EDGE_THRESHOLD {
                                SnapKind::Left
                            } else if px >= work.right() - SNAP_EDGE_THRESHOLD {
                                SnapKind::Right
                            } else {
                                SnapKind::None
                            }
                        } else {
                            SnapKind::None
                        };
                        let next_preview = snap_frame_rect(next_snap, work).map(|r| (next_snap, r));
                        if next_preview != self.snap_preview {
                            if let Some((_, old_r)) = self.snap_preview {
                                self.add_damage(old_r);
                            }
                            if let Some((_, new_r)) = next_preview {
                                self.add_damage(new_r);
                            }
                            self.snap_preview = next_preview;
                        }
                    }
                    return;
                }
                Grab::Resize {
                    handle,
                    edge,
                    start_ptr,
                    start_rect,
                } => {
                    let dx = px - start_ptr.0;
                    let dy = py - start_ptr.1;
                    let m = self.renderer.metrics();
                    let work = self.current_work_area();
                    if let Some(idx) = self.windows.iter().position(|w| w.handle == handle) {
                        let old_vb = self.windows[idx].visual_bounds(&m, now);
                        let new_rect = apply_resize_edge(
                            start_rect,
                            edge,
                            (dx, dy),
                            &self.windows[idx],
                            self.config.screen,
                            work,
                            &m,
                        );
                        if new_rect != self.windows[idx].rect {
                            self.windows[idx].rect = new_rect;
                            self.windows[idx].snapped = SnapKind::None;
                            let new_vb = self.windows[idx].visual_bounds(&m, now);
                            self.add_damage(old_vb);
                            self.add_damage(new_vb);
                            self.send_configure(handle);
                        }
                    }
                    return;
                }
                Grab::TitleButton {
                    handle,
                    button,
                    over,
                } => {
                    let m = self.renderer.metrics();
                    let now_over = self
                        .window_by_handle(handle)
                        .and_then(|w| w.button_rect(&m, button))
                        .is_some_and(|r| r.contains(px, py));
                    if now_over != over {
                        self.grab = Some(Grab::TitleButton {
                            handle,
                            button,
                            over: now_over,
                        });
                        if let Some(tb) = self
                            .window_by_handle(handle)
                            .and_then(|w| w.title_bar_rect(&m))
                        {
                            self.add_damage(tb);
                        }
                    }
                    return;
                }
                Grab::Client { handle } => {
                    if let Some(w) = self.window_by_handle(handle)
                        && (!self.locked || w.base_layer == Layer::Lock)
                    {
                        let cid = w.client_id;
                        let wid = w.id;
                        let lx = px - w.rect.x;
                        let ly = py - w.rect.y;
                        self.push_event(
                            cid,
                            Event::PointerMotion {
                                window: wid,
                                x: lx,
                                y: ly,
                            },
                        );
                    }
                    return;
                }
            }
        }

        // No active grab: hit-test top-to-bottom.
        let hit = self.hit_test_screen(px, py);
        let prev_hover = self.hovered;
        let prev_zone = self.hovered_zone;
        let new_hover = hit.map(|(h, _)| h);
        let new_zone = hit.map(|(_, z)| z);

        let m = self.renderer.metrics();

        // Damage title bar when hovering/unhovering title buttons.
        if (prev_hover != new_hover || prev_zone != new_zone)
            && (matches!(prev_zone, Some(HitZone::Button(_)))
                || matches!(new_zone, Some(HitZone::Button(_))))
        {
            if let Some(h) = prev_hover
                && let Some(tb) = self.window_by_handle(h).and_then(|w| w.title_bar_rect(&m))
            {
                self.add_damage(tb);
            }
            if let Some(h) = new_hover
                && let Some(tb) = self.window_by_handle(h).and_then(|w| w.title_bar_rect(&m))
            {
                self.add_damage(tb);
            }
        }

        let prev_in_client = prev_zone == Some(HitZone::Client);
        let new_in_client = new_zone == Some(HitZone::Client);

        if prev_in_client
            && (prev_hover != new_hover || !new_in_client)
            && let Some(h) = prev_hover
            && let Some(w) = self.window_by_handle(h)
        {
            let cid = w.client_id;
            let wid = w.id;
            self.push_event(cid, Event::PointerLeave { window: wid });
        }

        self.hovered = new_hover;
        self.hovered_zone = new_zone;

        if let Some((h, zone)) = hit {
            match zone {
                HitZone::Client => {
                    if let Some(w) = self.window_by_handle(h) {
                        let cid = w.client_id;
                        let wid = w.id;
                        let lx = px - w.rect.x;
                        let ly = py - w.rect.y;
                        let shape = w.pointer;
                        if !prev_in_client || prev_hover != Some(h) {
                            self.push_event(
                                cid,
                                Event::PointerEnter {
                                    window: wid,
                                    x: lx,
                                    y: ly,
                                },
                            );
                        } else {
                            self.push_event(
                                cid,
                                Event::PointerMotion {
                                    window: wid,
                                    x: lx,
                                    y: ly,
                                },
                            );
                        }
                        self.set_pointer_shape(shape);
                    }
                }
                HitZone::Resize(edge) => {
                    self.set_pointer_shape(pointer_for_resize(edge));
                }
                HitZone::TitleBar => {
                    self.set_pointer_shape(PointerShape::Arrow);
                }
                HitZone::Button(_) => {
                    self.set_pointer_shape(PointerShape::Hand);
                }
            }
        } else {
            self.set_pointer_shape(PointerShape::Arrow);
        }
    }

    fn on_pointer_button(&mut self, raw_button: u16, pressed: bool, now: Instant) {
        let button = if raw_button == BTN_TOUCH {
            BTN_LEFT
        } else {
            raw_button
        };
        let clicks = self.input.handle_button(button, pressed, now);
        let px = self.input.x;
        let py = self.input.y;

        if !pressed {
            if let Some(grab) = self.grab.take() {
                match grab {
                    Grab::Move { handle, .. } => {
                        if let Some((snap, snap_rect)) = self.snap_preview.take() {
                            self.add_damage(snap_rect);
                            if snap != SnapKind::None {
                                self.snap_or_maximize_window(handle, snap, now);
                            }
                        }
                        self.set_pointer_shape(PointerShape::Arrow);
                    }
                    Grab::Resize { handle, .. } => {
                        if let Some(idx) = self.windows.iter().position(|w| w.handle == handle) {
                            self.windows[idx].state.resizing = false;
                            self.send_configure(handle);
                        }
                        self.set_pointer_shape(PointerShape::Arrow);
                    }
                    Grab::TitleButton {
                        handle,
                        button: tb_btn,
                        over,
                    } => {
                        let m = self.renderer.metrics();
                        if let Some(tb) = self
                            .window_by_handle(handle)
                            .and_then(|w| w.title_bar_rect(&m))
                        {
                            self.add_damage(tb);
                        }
                        if over {
                            match tb_btn {
                                TitleButton::Minimize => self.minimize_window(handle, now),
                                TitleButton::Maximize => self.toggle_maximize(handle, now),
                                TitleButton::Close => self.request_user_close(handle, now),
                            }
                        }
                    }
                    Grab::Client { handle } => {
                        if let Some(w) = self.window_by_handle(handle)
                            && (!self.locked || w.base_layer == Layer::Lock)
                        {
                            let cid = w.client_id;
                            let wid = w.id;
                            let lx = px - w.rect.x;
                            let ly = py - w.rect.y;
                            let modifiers = self.input.modifiers();
                            self.push_event(
                                cid,
                                Event::Button {
                                    window: wid,
                                    x: lx,
                                    y: ly,
                                    button,
                                    pressed: false,
                                    clicks,
                                    modifiers,
                                },
                            );
                        }
                    }
                }
                // Re-evaluate hover state after releasing grab.
                self.on_pointer_moved(now);
            }
            return;
        }

        // Button press.
        if self.switcher.is_some() {
            self.close_switcher(false, now);
        }

        let hit = self.hit_test_screen(px, py);

        // Dismiss open popups if clicking outside any popup.
        let clicked_popup = hit.is_some_and(|(h, _)| {
            self.window_by_handle(h)
                .is_some_and(|w| matches!(w.kind, WindowKind::Popup { .. }))
        });
        if !clicked_popup {
            self.dismiss_all_popups(now);
        }

        let Some((handle, zone)) = hit else {
            if !self.locked {
                self.set_focus(None, now);
            }
            return;
        };

        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        if self.locked && self.windows[idx].base_layer != Layer::Lock {
            return;
        }

        let kind = self.windows[idx].kind;
        let focusable = !matches!(kind, WindowKind::Bar | WindowKind::Notification);
        if focusable {
            self.raise_and_focus(handle, now);
        }

        match zone {
            HitZone::Button(tb_btn) if button == BTN_LEFT => {
                self.grab = Some(Grab::TitleButton {
                    handle,
                    button: tb_btn,
                    over: true,
                });
                let m = self.renderer.metrics();
                if let Some(tb) = self
                    .window_by_handle(handle)
                    .and_then(|w| w.title_bar_rect(&m))
                {
                    self.add_damage(tb);
                }
            }
            HitZone::TitleBar if button == BTN_LEFT => {
                if clicks >= 2
                    && self
                        .window_by_handle(handle)
                        .is_some_and(Window::can_maximize)
                {
                    self.toggle_maximize(handle, now);
                } else if let Some(w) = self.window_by_handle(handle) {
                    let was_snapped = w.state.maximized || w.snapped != SnapKind::None;
                    self.grab = Some(Grab::Move {
                        handle,
                        start_ptr: (px, py),
                        start_rect: w.rect,
                        was_snapped,
                        unmax_done: false,
                    });
                    self.set_pointer_shape(PointerShape::Move);
                }
            }
            HitZone::Resize(edge) if button == BTN_LEFT => {
                if let Some(i) = self.windows.iter().position(|w| w.handle == handle) {
                    self.windows[i].state.resizing = true;
                    let start_rect = self.windows[i].rect;
                    self.grab = Some(Grab::Resize {
                        handle,
                        edge,
                        start_ptr: (px, py),
                        start_rect,
                    });
                    self.set_pointer_shape(pointer_for_resize(edge));
                    self.send_configure(handle);
                }
            }
            HitZone::Client => {
                if let Some(w) = self.window_by_handle(handle) {
                    let cid = w.client_id;
                    let wid = w.id;
                    let lx = px - w.rect.x;
                    let ly = py - w.rect.y;
                    let modifiers = self.input.modifiers();
                    self.grab = Some(Grab::Client { handle });
                    self.push_event(
                        cid,
                        Event::Button {
                            window: wid,
                            x: lx,
                            y: ly,
                            button,
                            pressed: true,
                            clicks,
                            modifiers,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    fn on_wheel(&mut self, dx: i32, dy: i32, _now: Instant) {
        if dx == 0 && dy == 0 {
            return;
        }
        let px = self.input.x;
        let py = self.input.y;
        let Some((handle, HitZone::Client)) = self.hit_test_screen(px, py) else {
            return;
        };
        if let Some(w) = self.window_by_handle(handle)
            && (!self.locked || w.base_layer == Layer::Lock)
        {
            let cid = w.client_id;
            let wid = w.id;
            let lx = px - w.rect.x;
            let ly = py - w.rect.y;
            let modifiers = self.input.modifiers();
            self.push_event(
                cid,
                Event::Wheel {
                    window: wid,
                    x: lx,
                    y: ly,
                    dx,
                    dy,
                    modifiers,
                },
            );
        }
    }

    fn on_key(&mut self, code: u16, action: KeyAction, now: Instant) {
        let (stroke_opt, super_tap) = self.input.handle_key(code, action, now);
        let mods = self.input.modifiers();

        // While locked, block all global WM shortcuts and forward strictly to lock window.
        if self.locked {
            if let Some(stroke) = stroke_opt
                && let Some(handle) = self.focused
                && let Some(w) = self.window_by_handle(handle)
                && w.base_layer == Layer::Lock
            {
                let cid = w.client_id;
                let wid = w.id;
                self.push_event(cid, stroke.into_event(wid));
            }
            return;
        }

        // Handle Alt release committing the Alt+Tab switcher.
        if self.switcher.is_some()
            && action == KeyAction::Released
            && matches!(code, KEY_LEFTALT | KEY_RIGHTALT)
        {
            self.close_switcher(true, now);
            return;
        }

        // Handle Escape cancelling switcher or dismissing popups.
        if action == KeyAction::Pressed && code == KEY_ESC {
            if self.switcher.is_some() {
                self.close_switcher(false, now);
                return;
            }
            if self
                .windows
                .iter()
                .any(|w| !w.closing && matches!(w.kind, WindowKind::Popup { .. }))
            {
                self.dismiss_all_popups(now);
                return;
            }
        }

        // Global shortcuts on key press/repeat.
        if matches!(action, KeyAction::Pressed | KeyAction::Repeated) {
            // Alt+Tab / Alt+Shift+Tab switcher.
            if mods.alt && !mods.ctrl && !mods.meta && code == KEY_TAB {
                self.advance_switcher(mods.shift);
                return;
            }
            // Alt+F4 closes focused window.
            if action == KeyAction::Pressed
                && mods.alt
                && !mods.ctrl
                && !mods.meta
                && code == KEY_F4
            {
                if let Some(h) = self.focused {
                    self.request_user_close(h, now);
                }
                return;
            }
            // Super shortcuts.
            if action == KeyAction::Pressed && mods.meta && !mods.ctrl && !mods.alt {
                match code {
                    KEY_LEFT => {
                        if let Some(h) = self.focused {
                            self.snap_or_maximize_window(h, SnapKind::Left, now);
                        }
                        return;
                    }
                    KEY_RIGHT => {
                        if let Some(h) = self.focused {
                            self.snap_or_maximize_window(h, SnapKind::Right, now);
                        }
                        return;
                    }
                    KEY_UP => {
                        if let Some(h) = self.focused {
                            self.snap_or_maximize_window(h, SnapKind::Maximize, now);
                        }
                        return;
                    }
                    KEY_DOWN => {
                        if let Some(h) = self.focused {
                            let is_max_or_snap = self
                                .window_by_handle(h)
                                .is_some_and(|w| w.state.maximized || w.snapped != SnapKind::None);
                            if is_max_or_snap {
                                self.restore_window(h, now);
                            } else {
                                self.minimize_window(h, now);
                            }
                        }
                        return;
                    }
                    KEY_D => {
                        self.toggle_show_desktop(now);
                        return;
                    }
                    KEY_L => {
                        self.set_locked(true, now);
                        return;
                    }
                    _ => {}
                }
            }
            // Print key saves a screenshot PNG.
            if action == KeyAction::Pressed && code == KEY_SYSRQ {
                let _ = self.save_screenshot(now);
                return;
            }
        }

        // Super alone tap opens the launcher on the desktop shell client.
        if super_tap {
            self.send_launcher_tap(code);
            return;
        }

        // While switcher is open, swallow non-shortcut keys.
        if self.switcher.is_some() {
            return;
        }

        // Forward to focused window.
        if let Some(stroke) = stroke_opt
            && let Some(handle) = self.focused
            && let Some(w) = self.window_by_handle(handle)
        {
            let cid = w.client_id;
            let wid = w.id;
            self.push_event(cid, stroke.into_event(wid));
        }
    }

    fn on_injected_text(&mut self, text: &str) {
        let Some(handle) = self.focused else {
            return;
        };
        let Some(w) = self.window_by_handle(handle) else {
            return;
        };
        if self.locked && w.base_layer != Layer::Lock {
            return;
        }
        let cid = w.client_id;
        let wid = w.id;
        let events = Event::typed_text(wid, text, Modifiers::NONE);
        for ev in events {
            self.push_event(cid, ev);
        }
    }

    fn send_launcher_tap(&mut self, code: u16) {
        // Prefer Overlay, then Bar, then Desktop belonging to a privileged client.
        let target = [Layer::Overlay, Layer::Bar, Layer::Background]
            .into_iter()
            .find_map(|layer| {
                self.windows.iter().rev().find_map(|w| {
                    if !w.closing
                        && w.base_layer == layer
                        && self.client_may_manage(w.client_id).unwrap_or(false)
                    {
                        Some((w.client_id, w.id))
                    } else {
                        None
                    }
                })
            });

        if let Some((cid, wid)) = target {
            for action in [KeyAction::Pressed, KeyAction::Released] {
                self.push_event(
                    cid,
                    Event::Key {
                        window: wid,
                        code,
                        action,
                        modifiers: Modifiers::NONE,
                        symbol: None,
                        text: String::new(),
                    },
                );
            }
        }
    }

    /// Saves the current back buffer to a PNG file in the configured screenshot directory.
    pub fn save_screenshot(&mut self, now: Instant) -> Result<String> {
        if !self.damage.is_empty() {
            let _ = self.render_if_due(now, true);
        }
        let dir = self.config.screenshot_dir.clone().unwrap_or_else(|| {
            if let Some(home) = env::home_dir() {
                format!("{home}/Pictures")
            } else {
                "/tmp".to_owned()
            }
        });
        let _ = fs::create_dir_all(&dir);
        self.screenshot_seq = self.screenshot_seq.wrapping_add(1);
        let secs = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = format!("{dir}/screenshot-{secs}-{}.png", self.screenshot_seq);
        let w = self.back.width() as u32;
        let h = self.back.height() as u32;
        let img =
            PngImage::from_pixels(w, h, self.back.pixels().to_vec()).map_err(|_| Errno::EINVAL)?;
        let png = encode_png(&img, PngCompression::Fast).map_err(|_| Errno::EIO)?;
        fs::write_atomic(&path, &png)?;
        Ok(path)
    }

    // ---------------------------------------------------------------------
    // Window state transitions, switcher, stacking and focus
    // ---------------------------------------------------------------------

    fn advance_switcher(&mut self, reverse: bool) {
        let screen = self.config.screen;
        if let Some(sw) = self.switcher.as_mut() {
            if sw.items.is_empty() {
                return;
            }
            let len = sw.items.len();
            sw.selected = if reverse {
                (sw.selected + len - 1) % len
            } else {
                (sw.selected + 1) % len
            };
            let bounds = self.renderer.switcher_bounds(screen, len);
            self.add_damage(bounds);
            return;
        }

        // Build MRU list of Normal task windows.
        let mut items: Vec<SwitcherItem> = Vec::new();
        for &h in self.mru.iter().rev() {
            if let Some(w) = self.window_by_handle(h)
                && w.is_task_window()
            {
                items.push(SwitcherItem {
                    handle: w.handle,
                    title: w.title.clone(),
                    icon: w.icon.clone(),
                    app_id: w.app_id.clone(),
                });
            }
        }
        for w in self.windows.iter().rev() {
            if w.is_task_window() && !items.iter().any(|i| i.handle == w.handle) {
                items.push(SwitcherItem {
                    handle: w.handle,
                    title: w.title.clone(),
                    icon: w.icon.clone(),
                    app_id: w.app_id.clone(),
                });
            }
        }
        if items.is_empty() {
            return;
        }
        let selected = if items.len() > 1 {
            if reverse { items.len() - 1 } else { 1 }
        } else {
            0
        };
        let bounds = self.renderer.switcher_bounds(screen, items.len());
        self.switcher = Some(SwitcherView { items, selected });
        self.add_damage(bounds);
    }

    fn close_switcher(&mut self, activate: bool, now: Instant) {
        let Some(sw) = self.switcher.take() else {
            return;
        };
        let bounds = self
            .renderer
            .switcher_bounds(self.config.screen, sw.items.len());
        self.add_damage(bounds);
        if activate && let Some(item) = sw.items.get(sw.selected) {
            let handle = item.handle;
            if self
                .window_by_handle(handle)
                .is_some_and(|w| w.state.minimized)
            {
                self.unminimize_window(handle, now);
            }
            self.raise_and_focus(handle, now);
        }
    }

    fn toggle_show_desktop(&mut self, now: Instant) {
        let visible_tasks: Vec<WindowHandle> = self
            .windows
            .iter()
            .filter(|w| w.is_task_window() && !w.state.minimized)
            .map(|w| w.handle)
            .collect();
        if !visible_tasks.is_empty() {
            self.show_desktop_saved = visible_tasks.clone();
            for h in visible_tasks {
                self.minimize_window(h, now);
            }
        } else {
            let saved = core::mem::take(&mut self.show_desktop_saved);
            for h in saved {
                if self.window_by_handle(h).is_some() {
                    self.unminimize_window(h, now);
                }
            }
            if let Some(top) = self.top_focusable_handle() {
                self.raise_and_focus(top, now);
            }
        }
    }

    fn toggle_maximize(&mut self, handle: WindowHandle, now: Instant) {
        let is_max = self
            .window_by_handle(handle)
            .is_some_and(|w| w.state.maximized);
        if is_max {
            self.restore_window(handle, now);
        } else {
            self.snap_or_maximize_window(handle, SnapKind::Maximize, now);
        }
    }

    fn snap_or_maximize_window(&mut self, handle: WindowHandle, snap: SnapKind, now: Instant) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        if !self.windows[idx].can_maximize() {
            return;
        }
        let work = self.current_work_area();
        let Some(target_frame) = snap_frame_rect(snap, work) else {
            return;
        };
        let m = self.renderer.metrics();
        let old_vb = self.windows[idx].visual_bounds(&m, now);
        let old_rect = self.windows[idx].rect;

        if !self.windows[idx].state.maximized
            && !self.windows[idx].state.fullscreen
            && self.windows[idx].snapped == SnapKind::None
        {
            self.windows[idx].saved_rect = Some(old_rect);
        }

        self.windows[idx].state.fullscreen = false;
        self.windows[idx].state.minimized = false;
        self.windows[idx].state.maximized = snap == SnapKind::Maximize;
        self.windows[idx].snapped = snap;
        let decorated = self.windows[idx].decorated;
        let new_rect = content_rect_in_area(target_frame, decorated, true, &m);
        self.windows[idx].rect = new_rect;

        if !self.config.appearance.reduce_motion && old_rect != new_rect {
            self.windows[idx].anim = Some(WindowAnim::geometry(old_rect, new_rect, now));
        } else {
            self.windows[idx].anim = None;
        }

        let new_vb = self.windows[idx].visual_bounds(&m, now);
        self.sort_stack();
        self.add_damage(old_vb);
        self.add_damage(new_vb);
        self.send_configure(handle);
        self.broadcast_window_changed(handle);
    }

    fn restore_window(&mut self, handle: WindowHandle, now: Instant) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        let m = self.renderer.metrics();
        let work = self.current_work_area();
        let old_vb = self.windows[idx].visual_bounds(&m, now);
        let old_rect = self.windows[idx].rect;

        let was_minimized = self.windows[idx].state.minimized;
        self.windows[idx].state.minimized = false;
        self.windows[idx].state.maximized = false;
        self.windows[idx].state.fullscreen = false;
        self.windows[idx].snapped = SnapKind::None;

        if let Some(saved) = self.windows[idx].saved_rect.take() {
            self.windows[idx].rect = clamp_content_position(
                saved,
                work,
                self.config.screen,
                self.windows[idx].has_frame(),
                &m,
            );
        }

        let new_rect = self.windows[idx].rect;
        if !self.config.appearance.reduce_motion {
            if was_minimized {
                self.windows[idx].anim = Some(WindowAnim::open(new_rect, now));
            } else if old_rect != new_rect {
                self.windows[idx].anim = Some(WindowAnim::geometry(old_rect, new_rect, now));
            }
        } else {
            self.windows[idx].anim = None;
        }

        let new_vb = self.windows[idx].visual_bounds(&m, now);
        self.sort_stack();
        self.add_damage(old_vb);
        self.add_damage(new_vb);
        self.send_configure(handle);
        if self.windows[idx].is_task_window() {
            self.broadcast_window_changed(handle);
        }
    }

    fn set_fullscreen(&mut self, handle: WindowHandle, fullscreen: bool, now: Instant) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        if self.windows[idx].state.fullscreen == fullscreen {
            return;
        }
        let m = self.renderer.metrics();
        let old_vb = self.windows[idx].visual_bounds(&m, now);
        if fullscreen {
            if !self.windows[idx].state.maximized && self.windows[idx].snapped == SnapKind::None {
                self.windows[idx].saved_rect = Some(self.windows[idx].rect);
            }
            self.windows[idx].state.fullscreen = true;
            self.windows[idx].state.maximized = false;
            self.windows[idx].state.minimized = false;
            self.windows[idx].snapped = SnapKind::None;
            self.windows[idx].rect = Rect::from_size(
                self.config.screen.width as i32,
                self.config.screen.height as i32,
            );
            self.windows[idx].anim = None;
        } else {
            self.restore_window(handle, now);
            return;
        }
        let new_vb = self.windows[idx].visual_bounds(&m, now);
        self.sort_stack();
        self.add_damage(old_vb);
        self.add_damage(new_vb);
        self.send_configure(handle);
        if self.windows[idx].is_task_window() {
            self.broadcast_window_changed(handle);
        }
    }

    fn minimize_window(&mut self, handle: WindowHandle, now: Instant) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        if !self.windows[idx].can_minimize() || self.windows[idx].state.minimized {
            return;
        }
        let m = self.renderer.metrics();
        let old_vb = self.windows[idx].visual_bounds(&m, now);
        let last_drawn = self.windows[idx].last_drawn_bounds;
        let cur_rect = self.windows[idx].rect;
        self.windows[idx].state.minimized = true;
        if !self.config.appearance.reduce_motion {
            self.windows[idx].anim = Some(WindowAnim::minimize(
                cur_rect,
                self.config.screen.height as i32,
                now,
            ));
        } else {
            self.windows[idx].anim = None;
        }
        self.add_damage(old_vb);
        if let Some(prev) = last_drawn {
            self.add_damage(prev);
        }
        self.send_configure(handle);
        self.broadcast_window_changed(handle);

        if self.focused == Some(handle) {
            let next = self.top_focusable_handle();
            self.set_focus(next, now);
        }
    }

    fn unminimize_window(&mut self, handle: WindowHandle, now: Instant) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        if !self.windows[idx].state.minimized {
            return;
        }
        self.windows[idx].state.minimized = false;
        let target = self.windows[idx].rect;
        if !self.config.appearance.reduce_motion {
            self.windows[idx].anim = Some(WindowAnim::open(target, now));
        } else {
            self.windows[idx].anim = None;
        }
        let m = self.renderer.metrics();
        let vb = self.windows[idx].visual_bounds(&m, now);
        self.add_damage(vb);
        self.send_configure(handle);
        if self.windows[idx].is_task_window() {
            self.broadcast_window_changed(handle);
        }
    }

    fn request_user_close(&mut self, handle: WindowHandle, now: Instant) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        if self.windows[idx].unresponsive {
            // Client ignored CloseRequested for >5s: user force-closes immediately.
            self.destroy_window_immediately(handle, now);
            return;
        }
        if self.windows[idx].close_sent_at.is_none() {
            self.windows[idx].close_sent_at = Some(now);
        }
        let cid = self.windows[idx].client_id;
        let wid = self.windows[idx].id;
        self.push_event(cid, Event::CloseRequested { window: wid });
    }

    fn close_window_graceful(&mut self, handle: WindowHandle, now: Instant) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        let should_anim = !self.config.appearance.reduce_motion
            && self.windows[idx].mapped
            && !self.windows[idx].state.minimized
            && matches!(
                self.windows[idx].kind,
                WindowKind::Normal | WindowKind::Dialog { .. }
            );
        if should_anim {
            let was_task = self.windows[idx].is_task_window();
            let rect = self.windows[idx].rect;
            self.windows[idx].closing = true;
            self.windows[idx].anim = Some(WindowAnim::close(rect, now));
            self.clear_references_to(handle);
            if was_task {
                self.broadcast_to_watchers(Event::WindowRemoved { window: handle });
            }
            let m = self.renderer.metrics();
            let vb = self.windows[idx].visual_bounds(&m, now);
            let last_drawn = self.windows[idx].last_drawn_bounds;
            self.add_damage(vb);
            if let Some(prev) = last_drawn {
                self.add_damage(prev);
            }
            if self.focused == Some(handle) {
                let next = self.top_focusable_handle();
                self.set_focus(next, now);
            }
        } else {
            self.destroy_window_immediately(handle, now);
        }
    }

    fn destroy_window_immediately(&mut self, handle: WindowHandle, now: Instant) {
        // Also close child dialogs/popups parented to this window.
        let children: Vec<WindowHandle> = self
            .windows
            .iter()
            .filter(|w| w.parent_handle == Some(handle))
            .map(|w| w.handle)
            .collect();
        for ch in children {
            self.destroy_window_immediately(ch, now);
        }

        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        let m = self.renderer.metrics();
        let vb = self.windows[idx].visual_bounds(&m, now);
        let last_drawn = self.windows[idx].last_drawn_bounds;
        let was_visible = self.windows[idx].is_visible(self.locked);
        let was_task = self.windows[idx].is_task_window();
        let had_reserved = self.windows[idx].reserved.is_some();

        self.windows.remove(idx);
        self.clear_references_to(handle);

        if was_visible {
            self.add_damage(vb);
        }
        if let Some(prev) = last_drawn {
            self.add_damage(prev);
        }
        if was_task {
            self.broadcast_to_watchers(Event::WindowRemoved { window: handle });
        }
        if self.focused == Some(handle) {
            let next = self.top_focusable_handle();
            self.set_focus(next, now);
        }
        if had_reserved {
            self.reflow_for_work_area(now);
        }
    }

    fn clear_references_to(&mut self, handle: WindowHandle) {
        self.mru.retain(|&h| h != handle);
        self.show_desktop_saved.retain(|&h| h != handle);
        if self.hovered == Some(handle) {
            self.hovered = None;
            self.hovered_zone = None;
        }
        if let Some(grab) = self.grab {
            let matches = match grab {
                Grab::Move { handle: h, .. }
                | Grab::Resize { handle: h, .. }
                | Grab::TitleButton { handle: h, .. }
                | Grab::Client { handle: h } => h == handle,
            };
            if matches {
                self.grab = None;
                if let Some((_, r)) = self.snap_preview.take() {
                    self.add_damage(r);
                }
                self.set_pointer_shape(PointerShape::Arrow);
            }
        }
        if let Some(sw) = self.switcher.as_mut() {
            sw.items.retain(|i| i.handle != handle);
            if sw.items.is_empty() {
                let bounds = self.renderer.switcher_bounds(self.config.screen, 1);
                self.switcher = None;
                self.add_damage(bounds);
            } else if sw.selected >= sw.items.len() {
                sw.selected = sw.items.len() - 1;
            }
        }
    }

    fn dismiss_all_popups(&mut self, now: Instant) {
        let popups: Vec<(WindowHandle, u32, WindowId)> = self
            .windows
            .iter()
            .filter(|w| !w.closing && matches!(w.kind, WindowKind::Popup { .. }))
            .map(|w| (w.handle, w.client_id, w.id))
            .collect();
        for (handle, cid, wid) in popups {
            self.push_event(cid, Event::PopupDismissed { window: wid });
            self.destroy_window_immediately(handle, now);
        }
    }

    fn raise_and_focus(&mut self, handle: WindowHandle, now: Instant) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        // Collect this window and all descendant dialogs/popups so children stay above parent.
        let mut group = vec![handle];
        let mut changed = true;
        while changed {
            changed = false;
            for w in &self.windows {
                if let Some(ph) = w.parent_handle
                    && group.contains(&ph)
                    && !group.contains(&w.handle)
                {
                    group.push(w.handle);
                    changed = true;
                }
            }
        }

        let m = self.renderer.metrics();
        let mut moved = Vec::new();
        let mut kept = Vec::new();
        for w in self.windows.drain(..) {
            if group.contains(&w.handle) {
                if w.is_visible(self.locked) {
                    let vb = w.visual_bounds(&m, now);
                    self.damage.add(vb);
                }
                moved.push(w);
            } else {
                kept.push(w);
            }
        }
        kept.extend(moved);
        self.windows = kept;
        self.sort_stack();
        self.set_focus(Some(handle), now);
        let _ = idx;
    }

    fn set_focus(&mut self, next: Option<WindowHandle>, now: Instant) {
        if self.focused == next {
            return;
        }
        self.input.stop_repeat();
        let prev = self.focused;
        self.focused = next;
        let m = self.renderer.metrics();

        if let Some(old_h) = prev
            && let Some(w) = self.window_by_handle(old_h)
        {
            let cid = w.client_id;
            let wid = w.id;
            let vb = w.visual_bounds(&m, now);
            let vis = w.is_visible(self.locked);
            let task = w.is_task_window();
            self.push_event(
                cid,
                Event::Focus {
                    window: wid,
                    focused: false,
                },
            );
            if vis {
                self.add_damage(vb);
            }
            if task {
                self.broadcast_window_changed(old_h);
            }
        }

        if let Some(new_h) = next {
            self.mru.retain(|&h| h != new_h);
            self.mru.push(new_h);
            if let Some(w) = self.window_by_handle(new_h) {
                let cid = w.client_id;
                let wid = w.id;
                let vb = w.visual_bounds(&m, now);
                let vis = w.is_visible(self.locked);
                let task = w.is_task_window();
                self.push_event(
                    cid,
                    Event::Focus {
                        window: wid,
                        focused: true,
                    },
                );
                if vis {
                    self.add_damage(vb);
                }
                if task {
                    self.broadcast_window_changed(new_h);
                }
            }
        }
    }

    fn top_focusable_handle(&self) -> Option<WindowHandle> {
        if self.locked {
            return self
                .windows
                .iter()
                .rev()
                .find(|w| !w.closing && w.base_layer == Layer::Lock)
                .map(|w| w.handle);
        }
        self.windows
            .iter()
            .rev()
            .find(|w| {
                !w.closing
                    && !w.state.minimized
                    && matches!(
                        w.kind,
                        WindowKind::Normal | WindowKind::Dialog { .. } | WindowKind::Overlay
                    )
            })
            .map(|w| w.handle)
    }

    /// Maintains strict layer ordering and ensures every dialog/popup sits above its parent.
    fn sort_stack(&mut self) {
        let layers: Vec<(WindowHandle, Layer)> = self
            .windows
            .iter()
            .map(|w| (w.handle, w.effective_layer_in(&self.windows)))
            .collect();
        let layer_of = |handle: WindowHandle| -> Layer {
            layers
                .iter()
                .find(|&&(h, _)| h == handle)
                .map_or(Layer::Normal, |&(_, l)| l)
        };
        self.windows.sort_by_key(|w| layer_of(w.handle));
        // Ensure children stay after their parent within the same layer.
        for _ in 0..self.windows.len() {
            let mut moved = false;
            for i in 0..self.windows.len() {
                let Some(ph) = self.windows[i].parent_handle else {
                    continue;
                };
                if let Some(p_idx) = self.windows.iter().position(|w| w.handle == ph)
                    && layer_of(self.windows[i].handle) == layer_of(self.windows[p_idx].handle)
                    && i < p_idx
                {
                    let child = self.windows.remove(i);
                    self.windows.insert(p_idx, child);
                    moved = true;
                    break;
                }
            }
            if !moved {
                break;
            }
        }
    }

    fn reflow_for_work_area(&mut self, now: Instant) {
        let work = self.current_work_area();
        let m = self.renderer.metrics();
        let mut updates: Vec<WindowHandle> = Vec::new();
        for w in &mut self.windows {
            if w.closing || !matches!(w.kind, WindowKind::Normal | WindowKind::Dialog { .. }) {
                continue;
            }
            if w.state.fullscreen {
                continue;
            }
            let old_rect = w.rect;
            if w.state.maximized || w.snapped != SnapKind::None {
                let snap = if w.state.maximized {
                    SnapKind::Maximize
                } else {
                    w.snapped
                };
                if let Some(frame) = snap_frame_rect(snap, work) {
                    w.rect = content_rect_in_area(frame, w.decorated, true, &m);
                }
            } else {
                w.rect =
                    clamp_content_position(w.rect, work, self.config.screen, w.has_frame(), &m);
            }
            if w.rect != old_rect {
                updates.push(w.handle);
            }
        }
        if !updates.is_empty() {
            self.damage_full_screen();
            for h in updates {
                self.send_configure(h);
            }
        }
        let _ = now;
    }

    fn hit_test_screen(&self, x: i32, y: i32) -> Option<(WindowHandle, HitZone)> {
        let m = self.renderer.metrics();
        for w in self.windows.iter().rev() {
            if !w.is_visible(self.locked) || w.closing {
                continue;
            }
            if let Some(zone) = w.hit_test(x, y, &m) {
                return Some((w.handle, zone));
            }
        }
        None
    }

    // ---------------------------------------------------------------------
    // Internal helpers
    // ---------------------------------------------------------------------

    fn set_pointer_shape(&mut self, shape: PointerShape) {
        if self.pointer_shape == shape {
            return;
        }
        if let Some(old) = self.last_pointer_rect {
            self.add_damage(old);
        }
        self.pointer_shape = shape;
        let new_r = self
            .renderer
            .pointer_bounds(shape, self.input.x, self.input.y);
        if let Some(r) = new_r {
            self.add_damage(r);
        }
        self.last_pointer_rect = new_r;
    }

    fn add_damage(&mut self, rect: Rect) {
        let clipped = rect.intersect(self.back.bounds());
        if !clipped.is_empty() {
            self.damage.add(clipped);
        }
    }

    fn damage_full_screen(&mut self) {
        self.damage.add(self.back.bounds());
    }

    fn update_captures(&mut self, dmg_rects: &[Rect]) {
        let mut ready: Vec<(u32, Vec<AbiRect>)> = Vec::new();
        for c in &mut self.clients {
            let Some(cap) = c.capture.as_mut() else {
                continue;
            };
            for &r in dmg_rects {
                cap.pending_damage.add(r);
            }
            if cap.waiting {
                let rects = cap.pending_damage.take();
                if !rects.is_empty() {
                    copy_back_to_capture(&self.back, &mut cap.buffer, &rects);
                    cap.waiting = false;
                    ready.push((c.id, rects.into_iter().map(AbiRect::from).collect()));
                }
            }
        }
        for (cid, rects) in ready {
            self.push_event(cid, Event::ScreenDamage { rects });
        }
    }

    fn send_configure(&mut self, handle: WindowHandle) {
        let Some(idx) = self.windows.iter().position(|w| w.handle == handle) else {
            return;
        };
        let w = &mut self.windows[idx];
        let width = w.rect.w.max(1) as u32;
        let height = w.rect.h.max(1) as u32;
        let state = w.state;
        if w.last_configured == Some((width, height, state)) {
            return;
        }
        w.last_configured = Some((width, height, state));
        let cid = w.client_id;
        let wid = w.id;
        self.push_event(
            cid,
            Event::Configure {
                window: wid,
                width,
                height,
                state,
            },
        );
    }

    fn broadcast_window_changed(&mut self, handle: WindowHandle) {
        let Some(info) = self
            .window_by_handle(handle)
            .map(|w| w.info(self.focused == Some(handle)))
        else {
            return;
        };
        self.broadcast_to_watchers(Event::WindowChanged(info));
    }

    fn broadcast_to_watchers(&mut self, event: Event) {
        for c in &mut self.clients {
            if c.watching_windows {
                enqueue_event(&mut c.outbox, event.clone());
            }
        }
    }

    fn broadcast_all(&mut self, event: Event) {
        for c in &mut self.clients {
            enqueue_event(&mut c.outbox, event.clone());
        }
    }

    fn push_event(&mut self, client_id: u32, event: Event) {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
            enqueue_event(&mut c.outbox, event);
        }
    }

    fn send_error(
        &mut self,
        client_id: u32,
        window: Option<u32>,
        code: ErrorCode,
        request: u16,
        message: &str,
    ) {
        self.push_event(
            client_id,
            Event::Error {
                window: window.filter(|&w| w != 0),
                code,
                request,
                message: message.to_owned(),
            },
        );
    }

    fn client_may_manage(&self, client_id: u32) -> Option<bool> {
        self.clients
            .iter()
            .find(|c| c.id == client_id)
            .map(|c| c.may_manage)
    }

    fn find_window_index(&self, client_id: u32, wid: WindowId) -> Option<usize> {
        self.windows
            .iter()
            .position(|w| w.client_id == client_id && w.id == wid && !w.closing)
    }

    fn window_by_handle(&self, handle: WindowHandle) -> Option<&Window> {
        self.windows.iter().find(|w| w.handle == handle)
    }
}

fn page_aligned_bytes(bytes: usize) -> usize {
    if bytes == 0 {
        0
    } else {
        bytes
            .checked_next_multiple_of(PAGE_SIZE)
            .unwrap_or(usize::MAX)
    }
}

fn sanitize_wire_rect(r: AbiRect) -> Option<Rect> {
    let max = MAX_SIDE as i32;
    let x0 = r.x.clamp(0, max);
    let y0 = r.y.clamp(0, max);
    let x1 = r.x.saturating_add(r.w.max(0)).clamp(0, max);
    let y1 = r.y.saturating_add(r.h.max(0)).clamp(0, max);
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
}

fn enqueue_event(outbox: &mut Vec<Event>, event: Event) {
    // Coalesce WindowChanged per window handle anywhere in the pending outbox.
    if let Event::WindowChanged(info) = event {
        if let Some(existing) = outbox.iter_mut().find_map(|e| match e {
            Event::WindowChanged(old) if old.window == info.window => Some(old),
            _ => None,
        }) {
            *existing = info;
            return;
        }
        if outbox.len() >= DEFAULT_MAX_OUTBOX_EVENTS {
            if let Some(pos) = outbox
                .iter()
                .position(|e| matches!(e, Event::WindowChanged(_) | Event::PointerMotion { .. }))
            {
                outbox.remove(pos);
            } else {
                return;
            }
        }
        outbox.push(Event::WindowChanged(info));
        return;
    }

    // Coalesce consecutive trailing high-frequency state events.
    let replace_last = match (outbox.last(), &event) {
        (
            Some(Event::PointerMotion { window: w1, .. }),
            Event::PointerMotion { window: w2, .. },
        ) => w1 == w2,
        (Some(Event::Configure { window: w1, .. }), Event::Configure { window: w2, .. }) => {
            w1 == w2
        }
        (Some(Event::AppearanceChanged(_)), Event::AppearanceChanged(_)) => true,
        (Some(Event::ScreenChanged { .. }), Event::ScreenChanged { .. }) => true,
        _ => false,
    };
    if replace_last && let Some(last) = outbox.last_mut() {
        *last = event;
        return;
    }

    if outbox.len() >= DEFAULT_MAX_OUTBOX_EVENTS {
        // Shed oldest replaceable broadcast event if full so outbox stays bounded.
        if let Some(pos) = outbox.iter().position(|e| {
            matches!(
                e,
                Event::PointerMotion { .. }
                    | Event::WindowChanged(_)
                    | Event::NotificationPosted { .. }
                    | Event::NotificationClosed { .. }
            )
        }) {
            outbox.remove(pos);
        } else {
            return;
        }
    }
    outbox.push(event);
}

fn copy_back_to_capture(back: &Surface<'_>, target: &mut ClientBuffer, rects: &[Rect]) {
    let spec = target.spec();
    let dst_w = spec.width as i32;
    let dst_h = spec.height as i32;
    let dst_stride = spec.stride_pixels as usize;
    let bounds = Rect::from_size(dst_w, dst_h).intersect(back.bounds());
    let dst_pixels = target.pixels_mut();

    for &r in rects {
        let area = r.intersect(bounds);
        if area.is_empty() {
            continue;
        }
        let x0 = area.x as usize;
        let w = area.w as usize;
        for y in area.y..area.bottom() {
            let src_row = back.row(y);
            let dst_off = y as usize * dst_stride + x0;
            if dst_off + w <= dst_pixels.len() && x0 + w <= src_row.len() {
                dst_pixels[dst_off..dst_off + w].copy_from_slice(&src_row[x0..x0 + w]);
            }
        }
    }
}

fn is_pointer_button(code: u16) -> bool {
    matches!(
        code,
        BTN_LEFT | BTN_RIGHT | BTN_MIDDLE | BTN_SIDE | BTN_EXTRA | BTN_TOUCH
    )
}

fn request_needs_rights(req: &Request) -> bool {
    matches!(
        req,
        Request::WatchWindows
            | Request::ActivateWindow { .. }
            | Request::MinimiseWindow { .. }
            | Request::CloseWindow { .. }
            | Request::CloseNotification { .. }
            | Request::SetAppearance(_)
            | Request::SetLocked { .. }
            | Request::Capture(_)
            | Request::Inject(_)
            | Request::SetKeyboardLayout { .. }
            | Request::Quit
    )
}

fn request_kind(req: &Request) -> u16 {
    match req {
        Request::Hello { .. } => req_kind::HELLO,
        Request::CreateWindow { .. } => req_kind::CREATE_WINDOW,
        Request::Attach { .. } => req_kind::ATTACH,
        Request::Commit { .. } => req_kind::COMMIT,
        Request::SetTitle { .. } => req_kind::SET_TITLE,
        Request::SetState { .. } => req_kind::SET_STATE,
        Request::Resize { .. } => req_kind::RESIZE,
        Request::Move { .. } => req_kind::MOVE,
        Request::StartMove { .. } => req_kind::START_MOVE,
        Request::StartResize { .. } => req_kind::START_RESIZE,
        Request::Raise { .. } => req_kind::RAISE,
        Request::Close { .. } => req_kind::CLOSE,
        Request::SetPointer { .. } => req_kind::SET_POINTER,
        Request::SetClipboard { .. } => req_kind::SET_CLIPBOARD,
        Request::RequestClipboard => req_kind::REQUEST_CLIPBOARD,
        Request::Notify(_) => req_kind::NOTIFY,
        Request::SetOpaqueRegion { .. } => req_kind::SET_OPAQUE_REGION,
        Request::SetReserved { .. } => req_kind::SET_RESERVED,
        Request::Bell { .. } => req_kind::BELL,
        Request::WatchWindows => req_kind::WATCH_WINDOWS,
        Request::ActivateWindow { .. } => req_kind::ACTIVATE_WINDOW,
        Request::MinimiseWindow { .. } => req_kind::MINIMISE_WINDOW,
        Request::CloseWindow { .. } => req_kind::CLOSE_WINDOW,
        Request::CloseNotification { .. } => req_kind::CLOSE_NOTIFICATION,
        Request::SetAppearance(_) => req_kind::SET_APPEARANCE,
        Request::SetLocked { .. } => req_kind::SET_LOCKED,
        Request::Capture(_) => req_kind::CAPTURE,
        Request::Inject(_) => req_kind::INJECT,
        Request::SetKeyboardLayout { .. } => req_kind::SET_KEYBOARD_LAYOUT,
        Request::Quit => req_kind::QUIT,
    }
}

fn request_window(req: &Request) -> Option<u32> {
    match *req {
        Request::CreateWindow { window, .. }
        | Request::Attach { window, .. }
        | Request::Commit { window, .. }
        | Request::SetTitle { window, .. }
        | Request::SetState { window, .. }
        | Request::Resize { window, .. }
        | Request::Move { window, .. }
        | Request::StartMove { window }
        | Request::StartResize { window, .. }
        | Request::Raise { window }
        | Request::Close { window }
        | Request::SetPointer { window, .. }
        | Request::SetOpaqueRegion { window, .. }
        | Request::SetReserved { window, .. }
        | Request::ActivateWindow { window }
        | Request::MinimiseWindow { window }
        | Request::CloseWindow { window } => Some(window),
        Request::Bell { window } => window,
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_scene_overlay<'a>(
    locked: bool,
    focused: Option<WindowHandle>,
    grab: Option<Grab>,
    hovered: Option<WindowHandle>,
    hovered_zone: Option<HitZone>,
    snap_preview: Option<(SnapKind, Rect)>,
    switcher: Option<&'a SwitcherView>,
    pointer_pos: (i32, i32),
    pointer_shape: PointerShape,
    now: Instant,
) -> SceneOverlay<'a> {
    let button_target = match grab {
        Some(Grab::TitleButton {
            handle,
            button,
            over,
        }) => Some((
            handle,
            ButtonVisual {
                hovered: over.then_some(button),
                pressed: over.then_some(button),
            },
        )),
        _ => match (hovered, hovered_zone) {
            (Some(h), Some(HitZone::Button(b))) => Some((
                h,
                ButtonVisual {
                    hovered: Some(b),
                    pressed: None,
                },
            )),
            _ => None,
        },
    };
    SceneOverlay {
        locked,
        focused,
        button_target,
        snap_preview: snap_preview.map(|(_, r)| r),
        switcher,
        pointer_pos,
        pointer_shape,
        pointer_visible: pointer_shape != PointerShape::Hidden,
        now,
    }
}
