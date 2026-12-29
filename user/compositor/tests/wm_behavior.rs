//! Behavioral, security, hardening and window-management tests for the compositor.

use compositor::{Compositor, CompositorConfig, Limits, Output, SnapKind, req_kind};
use fe_abi::input::*;
use fe_display::{
    BufferSpec, ErrorCode, Event, Input, KeyAction, Notification, PointerShape, Request,
    ResizeEdge, ScreenEdge, Size, WindowKind, WindowSpec,
};
use fe_gfx::Color;
use fe_ulib::abi::sys::Rect as AbiRect;
use fe_ulib::shm::SharedMemory;
use fe_ulib::time::{Duration, Instant};

fn make_compositor(reduce_motion: bool) -> Compositor {
    let mut cfg = CompositorConfig {
        screen: Size::new(1024, 640),
        headless: true,
        session_uid: 1000,
        ..CompositorConfig::default()
    };
    cfg.appearance.reduce_motion = reduce_motion;
    let out = Output::memory(cfg.screen.width, cfg.screen.height).unwrap();
    Compositor::with_output(cfg, out).unwrap()
}

fn attach_solid(
    comp: &mut Compositor,
    cid: u32,
    wid: u32,
    w: u32,
    h: u32,
    color: Color,
    now: Instant,
) -> SharedMemory {
    let mut shm = SharedMemory::create((w * h * 4) as usize).unwrap();
    shm.as_u32_mut_slice().fill(color.premultiplied());
    comp.handle_request(
        cid,
        Request::Attach {
            window: wid,
            buffer: BufferSpec {
                shm: shm.id(),
                width: w,
                height: h,
                stride_pixels: w,
            },
        },
        now,
    );
    comp.handle_request(
        cid,
        Request::SetOpaqueRegion {
            window: wid,
            rects: vec![AbiRect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            }],
        },
        now,
    );
    comp.handle_request(
        cid,
        Request::Commit {
            window: wid,
            serial: 1,
            damage: Vec::new(),
        },
        now,
    );
    shm
}

#[test]
fn lock_screen_isolates_visibility_input_capture_and_management() {
    let mut comp = make_compositor(true);
    let now = Instant::now();

    let cid_app = comp.add_client(1000, "org.ferrite.secret").unwrap();
    let cid_shell = comp.add_client(1000, "org.ferrite.shell").unwrap();
    let _ = comp.take_events(cid_app);
    let _ = comp.take_events(cid_shell);

    let red = Color::rgb(255, 0, 0);
    comp.handle_request(
        cid_app,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 320, 220, "Secret"),
        },
        now,
    );
    let _shm_app = attach_solid(&mut comp, cid_app, 1, 320, 220, red, now);
    comp.render_if_due(now, true).unwrap();

    let red_px = red.premultiplied();
    assert!(
        comp.back_buffer().pixels().contains(&red_px),
        "secret window must be visible before locking"
    );

    let secret_handle = comp.windows()[0].handle;

    // Lock the screen.
    comp.handle_request(cid_shell, Request::SetLocked { locked: true }, now);
    assert!(comp.is_locked());
    assert!(
        !comp.back_buffer().pixels().contains(&red_px),
        "secret window pixels must vanish completely when locked"
    );

    // Capture while locked must also contain zero pixels from non-lock windows.
    let cap_shm = SharedMemory::create(1024 * 640 * 4).unwrap();
    comp.handle_request(
        cid_shell,
        Request::Capture(BufferSpec {
            shm: cap_shm.id(),
            width: 1024,
            height: 640,
            stride_pixels: 1024,
        }),
        now,
    );
    assert!(
        !cap_shm.as_u32_slice().contains(&red_px),
        "capture while locked leaked non-lock window pixels"
    );

    // Drain any previous events on secret app.
    let _ = comp.take_events(cid_app);

    // Inject keyboard, text, pointer and click events while locked: none may reach secret app.
    comp.handle_injected_input(Input::PointerMotion { x: 500, y: 300 }, now);
    comp.handle_injected_input(
        Input::Button {
            button: BTN_LEFT,
            pressed: true,
        },
        now,
    );
    comp.handle_injected_input(
        Input::Button {
            button: BTN_LEFT,
            pressed: false,
        },
        now,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_A,
            action: KeyAction::Pressed,
        },
        now,
    );
    comp.handle_injected_input(Input::Text("password".to_owned()), now);
    // Global shortcuts must also be blocked while locked.
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTALT,
            action: KeyAction::Pressed,
        },
        now,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_F4,
            action: KeyAction::Pressed,
        },
        now,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTALT,
            action: KeyAction::Released,
        },
        now,
    );

    let app_events = comp.take_events(cid_app);
    assert!(
        app_events.is_empty(),
        "non-lock app received events while locked: {app_events:?}"
    );

    // Privileged management on non-lock window returns Busy while locked.
    let _ = comp.take_events(cid_shell);
    comp.handle_request(
        cid_shell,
        Request::ActivateWindow {
            window: secret_handle,
        },
        now,
    );
    let shell_events = comp.take_events(cid_shell);
    assert!(shell_events.iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::Busy,
            ..
        }
    )));

    // Open a LockScreen window: ONLY the lock window renders and receives input.
    let blue = Color::rgb(12, 60, 140);
    comp.handle_request(
        cid_shell,
        Request::CreateWindow {
            window: 10,
            spec: WindowSpec::new(WindowKind::LockScreen, 1024, 640, "Lock"),
        },
        now,
    );
    let _shm_lock = attach_solid(&mut comp, cid_shell, 10, 1024, 640, blue, now);
    comp.render_if_due(now, true).unwrap();
    let _ = comp.take_events(cid_shell);

    assert!(comp.back_buffer().pixels().contains(&blue.premultiplied()));
    assert!(!comp.back_buffer().pixels().contains(&red_px));

    comp.handle_injected_input(Input::Text("1234".to_owned()), now);
    let lock_events = comp.take_events(cid_shell);
    assert!(
        lock_events
            .iter()
            .any(|e| matches!(e, Event::Key { window: 10, text, .. } if text == "1234")),
        "lock screen window should receive typed input"
    );
    assert!(comp.take_events(cid_app).is_empty());

    // Unlock restores normal window visibility and focus.
    comp.handle_request(cid_shell, Request::Close { window: 10 }, now);
    comp.handle_request(cid_shell, Request::SetLocked { locked: false }, now);
    assert!(!comp.is_locked());
    assert!(comp.back_buffer().pixels().contains(&red_px));
    assert_eq!(comp.focused_handle(), Some(secret_handle));
}

#[test]
fn shm_bounds_and_quotas_hardening() {
    let mut cfg = CompositorConfig {
        screen: Size::new(800, 600),
        headless: true,
        session_uid: 1000,
        limits: Limits {
            max_clients: 4,
            max_windows_per_client: 2,
            max_total_windows: 4,
            max_client_buffer_bytes: 256 * 1024,
            max_total_buffer_bytes: 512 * 1024,
            close_timeout: Duration::from_secs(5),
            max_notifications: 4,
            ..Limits::default()
        },
        ..CompositorConfig::default()
    };
    cfg.appearance.reduce_motion = true;
    let out = Output::memory(800, 600).unwrap();
    let mut comp = Compositor::with_output(cfg, out).unwrap();
    let now = Instant::now();

    // Non-privileged client (uid 2000 != session_uid 1000 and != 0).
    let cid_unpriv = comp.add_client(2000, "org.untrusted.app").unwrap();
    let _ = comp.take_events(cid_unpriv);

    for bad_req in [
        Request::WatchWindows,
        Request::SetLocked { locked: true },
        Request::Quit,
        Request::Inject(Input::PointerMotion { x: 1, y: 1 }),
        Request::CreateWindow {
            window: 99,
            spec: WindowSpec::new(WindowKind::LockScreen, 800, 600, "FakeLock"),
        },
    ] {
        comp.handle_request(cid_unpriv, bad_req, now);
        let evs = comp.take_events(cid_unpriv);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                Event::Error {
                    code: ErrorCode::PermissionDenied,
                    ..
                }
            )),
            "expected PermissionDenied, got {evs:?}"
        );
    }

    // Valid window #1.
    comp.handle_request(
        cid_unpriv,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 200, 150, "W1"),
        },
        now,
    );
    let _ = comp.take_events(cid_unpriv);

    // Undersized shared memory: allocate 1024 bytes, announce 200x150 (120,000 bytes).
    let small_shm = SharedMemory::create(1024).unwrap();
    comp.handle_request(
        cid_unpriv,
        Request::Attach {
            window: 1,
            buffer: BufferSpec {
                shm: small_shm.id(),
                width: 200,
                height: 150,
                stride_pixels: 200,
            },
        },
        now,
    );
    comp.handle_request(
        cid_unpriv,
        Request::Commit {
            window: 1,
            serial: 1,
            damage: Vec::new(),
        },
        now,
    );
    let evs = comp.take_events(cid_unpriv);
    assert!(evs.iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::BadBuffer,
            request: req_kind::ATTACH,
            ..
        }
    )));
    assert!(evs.iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::BadBuffer,
            request: req_kind::COMMIT,
            ..
        }
    )));

    // Buffer memory quota exceeded (limit 256 KiB; 300x300x4 = 360 KiB).
    let big_shm = SharedMemory::create(300 * 300 * 4).unwrap();
    comp.handle_request(
        cid_unpriv,
        Request::Attach {
            window: 1,
            buffer: BufferSpec {
                shm: big_shm.id(),
                width: 300,
                height: 300,
                stride_pixels: 300,
            },
        },
        now,
    );
    let evs = comp.take_events(cid_unpriv);
    assert!(evs.iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::Limit,
            request: req_kind::ATTACH,
            ..
        }
    )));

    // Per-client window quota (max 2): window #2 succeeds, window #3 fails with Limit.
    comp.handle_request(
        cid_unpriv,
        Request::CreateWindow {
            window: 2,
            spec: WindowSpec::new(WindowKind::Normal, 200, 150, "W2"),
        },
        now,
    );
    let _ = comp.take_events(cid_unpriv);
    comp.handle_request(
        cid_unpriv,
        Request::CreateWindow {
            window: 3,
            spec: WindowSpec::new(WindowKind::Normal, 200, 150, "W3"),
        },
        now,
    );
    let evs = comp.take_events(cid_unpriv);
    assert!(evs.iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::Limit,
            request: req_kind::CREATE_WINDOW,
            ..
        }
    )));
}

#[test]
fn unresponsive_client_force_close_after_5s() {
    let mut comp = make_compositor(true);
    let t0 = Instant::now();

    let cid_app = comp.add_client(1000, "org.ferrite.hung").unwrap();
    let cid_mgr = comp.add_client(1000, "org.ferrite.mgr").unwrap();
    comp.handle_request(cid_mgr, Request::WatchWindows, t0);

    comp.handle_request(
        cid_app,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 300, 200, "Hung App"),
        },
        t0,
    );
    let _shm = attach_solid(
        &mut comp,
        cid_app,
        1,
        300,
        200,
        Color::rgb(90, 100, 110),
        t0,
    );
    let handle = comp.windows()[0].handle;
    let _ = comp.take_events(cid_app);
    let _ = comp.take_events(cid_mgr);

    // First close request sends CloseRequested and starts the 5s timer.
    comp.handle_request(cid_mgr, Request::CloseWindow { window: handle }, t0);
    assert!(
        comp.take_events(cid_app)
            .iter()
            .any(|e| matches!(e, Event::CloseRequested { window: 1 }))
    );
    assert_eq!(comp.windows().len(), 1);

    // At 4 seconds, window is not yet marked unresponsive.
    comp.tick(t0 + Duration::from_secs(4));
    assert!(!comp.windows()[0].unresponsive);

    // Past 5 seconds, tick marks the window unresponsive.
    let t6 = t0 + Duration::from_secs(6);
    comp.tick(t6);
    assert!(comp.windows()[0].unresponsive);

    // User closes again -> compositor force-closes immediately.
    comp.handle_request(cid_mgr, Request::CloseWindow { window: handle }, t6);
    assert!(comp.windows().is_empty());
    assert!(
        comp.take_events(cid_mgr)
            .iter()
            .any(|e| matches!(e, Event::WindowRemoved { window } if *window == handle))
    );
}

#[test]
fn snapping_alttab_dialogs_popups_shortcuts_and_animations() {
    let mut comp = make_compositor(false);
    let t0 = Instant::now();

    let cid_desk = comp.add_client(1000, "org.ferrite.desktop").unwrap();
    let cid_app = comp.add_client(1000, "org.ferrite.app").unwrap();

    // Create a top bar reserving 40px.
    comp.handle_request(
        cid_desk,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Bar, 1024, 40, "TopBar"),
        },
        t0,
    );
    let _shm_bar = attach_solid(&mut comp, cid_desk, 1, 1024, 40, Color::rgb(24, 28, 36), t0);
    comp.handle_request(
        cid_desk,
        Request::SetReserved {
            window: 1,
            edge: ScreenEdge::Top,
            size: 40,
        },
        t0,
    );
    let work = comp.current_work_area();
    assert_eq!(work.y, 40);
    assert_eq!(work.h, 600);

    // Create two normal windows and verify smart placement avoids full overlap & open animation starts.
    comp.handle_request(
        cid_app,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 320, 220, "First"),
        },
        t0,
    );
    let _shm1 = attach_solid(
        &mut comp,
        cid_app,
        1,
        320,
        220,
        Color::rgb(200, 210, 220),
        t0,
    );
    assert!(comp.windows().iter().any(|w| w.id == 1 && w.anim.is_some()));

    // Finish open animation (>160ms).
    let t1 = t0 + Duration::from_millis(200);
    comp.tick(t1);
    assert!(comp.windows().iter().all(|w| w.anim.is_none()));

    comp.handle_request(
        cid_app,
        Request::CreateWindow {
            window: 2,
            spec: WindowSpec::new(WindowKind::Normal, 320, 220, "Second"),
        },
        t1,
    );
    let _shm2 = attach_solid(
        &mut comp,
        cid_app,
        2,
        320,
        220,
        Color::rgb(180, 200, 190),
        t1,
    );
    let t2 = t1 + Duration::from_millis(200);
    comp.tick(t2);

    let r1 = comp
        .windows()
        .iter()
        .find(|w| w.id == 1 && w.client_id == cid_app)
        .unwrap()
        .rect;
    let r2 = comp
        .windows()
        .iter()
        .find(|w| w.id == 2 && w.client_id == cid_app)
        .unwrap()
        .rect;
    assert_ne!(
        (r1.x, r1.y),
        (r2.x, r2.y),
        "second window should not sit directly on top of first"
    );

    let h1 = comp
        .windows()
        .iter()
        .find(|w| w.id == 1 && w.client_id == cid_app)
        .unwrap()
        .handle;
    let h2 = comp
        .windows()
        .iter()
        .find(|w| w.id == 2 && w.client_id == cid_app)
        .unwrap()
        .handle;
    assert_eq!(comp.focused_handle(), Some(h2));

    // Super+Left snaps focused window (h2) to left half of work area.
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFT,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFT,
            action: KeyAction::Released,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Released,
        },
        t2,
    );
    let w2 = comp.windows().iter().find(|w| w.handle == h2).unwrap();
    assert_eq!(w2.snapped, SnapKind::Left);
    assert_eq!(w2.rect.w, work.w / 2);

    // Super+Up maximizes h2.
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_UP,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_UP,
            action: KeyAction::Released,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Released,
        },
        t2,
    );
    let w2 = comp.windows().iter().find(|w| w.handle == h2).unwrap();
    assert!(w2.state.maximized);
    assert_eq!(w2.rect.w, work.w);

    // Alt+Tab switches focus back to h1.
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTALT,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_TAB,
            action: KeyAction::Pressed,
        },
        t2,
    );
    assert!(comp.switcher_open());
    comp.handle_injected_input(
        Input::Key {
            code: KEY_TAB,
            action: KeyAction::Released,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTALT,
            action: KeyAction::Released,
        },
        t2,
    );
    assert!(!comp.switcher_open());
    assert_eq!(comp.focused_handle(), Some(h1));

    // Super alone tap delivers launcher key event to desktop client's Bar window.
    let _ = comp.take_events(cid_desk);
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Released,
        },
        t2,
    );
    let desk_evs = comp.take_events(cid_desk);
    assert!(
        desk_evs.iter().any(|e| matches!(
            e,
            Event::Key {
                window: 1,
                code: KEY_LEFTMETA,
                action: KeyAction::Pressed,
                ..
            }
        )),
        "Super tap should notify desktop shell client"
    );

    // Dialog centered over parent and stays stacked above parent when parent is raised.
    comp.handle_request(
        cid_app,
        Request::CreateWindow {
            window: 3,
            spec: WindowSpec::new(WindowKind::Dialog { parent: 1 }, 200, 120, "Confirm"),
        },
        t2,
    );
    let _shm3 = attach_solid(
        &mut comp,
        cid_app,
        3,
        200,
        120,
        Color::rgb(240, 240, 240),
        t2,
    );
    comp.handle_request(cid_app, Request::Raise { window: 1 }, t2);
    let p_pos = comp.windows().iter().position(|w| w.handle == h1).unwrap();
    let d_pos = comp
        .windows()
        .iter()
        .position(|w| w.client_id == cid_app && w.id == 3)
        .unwrap();
    assert!(d_pos > p_pos, "dialog must remain stacked above its parent");

    // Popup auto-dismisses on outside click.
    comp.handle_request(
        cid_app,
        Request::CreateWindow {
            window: 4,
            spec: WindowSpec::new(
                WindowKind::Popup {
                    parent: 1,
                    x: 10,
                    y: 10,
                },
                120,
                80,
                "Menu",
            ),
        },
        t2,
    );
    let _shm4 = attach_solid(
        &mut comp,
        cid_app,
        4,
        120,
        80,
        Color::rgb(250, 250, 250),
        t2,
    );
    let _ = comp.take_events(cid_app);
    comp.handle_injected_input(Input::PointerMotion { x: 5, y: 630 }, t2);
    comp.handle_injected_input(
        Input::Button {
            button: BTN_LEFT,
            pressed: true,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Button {
            button: BTN_LEFT,
            pressed: false,
        },
        t2,
    );
    assert!(
        comp.take_events(cid_app)
            .iter()
            .any(|e| matches!(e, Event::PopupDismissed { window: 4 }))
    );

    // Super+D toggles show desktop (minimizes all normal windows, then restores them).
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_D,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_D,
            action: KeyAction::Released,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Released,
        },
        t2,
    );
    assert!(
        comp.windows()
            .iter()
            .filter(|w| w.is_task_window())
            .all(|w| w.state.minimized)
    );

    // Keyboard layout switch: German layout maps KEY_Y (21) to 'z'.
    comp.handle_request(
        cid_desk,
        Request::SetKeyboardLayout {
            name: "de".to_owned(),
        },
        t2,
    );
    // Restore windows with Super+D again.
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_D,
            action: KeyAction::Pressed,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_D,
            action: KeyAction::Released,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Key {
            code: KEY_LEFTMETA,
            action: KeyAction::Released,
        },
        t2,
    );
    let _ = comp.take_events(cid_app);
    comp.handle_injected_input(
        Input::Key {
            code: KEY_Y,
            action: KeyAction::Pressed,
        },
        t2,
    );
    assert!(
        comp.take_events(cid_app)
            .iter()
            .any(|e| matches!(e, Event::Key { text, .. } if text == "z"))
    );

    // Raise h1 above maximized h2 so its resize borders are exposed.
    comp.handle_request(cid_app, Request::Raise { window: 1 }, t2);

    // 8-way resize cursor shape check on right edge of h1.
    let w1_before = comp.windows().iter().find(|w| w.handle == h1).unwrap().rect;
    let f1 = comp
        .windows()
        .iter()
        .find(|w| w.handle == h1)
        .unwrap()
        .frame_rect(&comp.frame_metrics());
    comp.handle_injected_input(
        Input::PointerMotion {
            x: f1.right(),
            y: f1.y + f1.h / 2,
        },
        t2,
    );
    assert_eq!(comp.pointer_shape(), PointerShape::ResizeHorizontal);
    // Bottom-right corner resize cursor shape and interactive resize drag.
    comp.handle_injected_input(
        Input::PointerMotion {
            x: f1.right(),
            y: f1.bottom(),
        },
        t2,
    );
    assert_eq!(comp.pointer_shape(), PointerShape::ResizeNwSe);
    comp.handle_injected_input(
        Input::Button {
            button: BTN_LEFT,
            pressed: true,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::PointerMotion {
            x: f1.right() + 40,
            y: f1.bottom() + 30,
        },
        t2,
    );
    comp.handle_injected_input(
        Input::Button {
            button: BTN_LEFT,
            pressed: false,
        },
        t2,
    );
    let w1_after = comp.windows().iter().find(|w| w.handle == h1).unwrap().rect;
    assert_eq!(w1_after.w, w1_before.w + 40);
    assert_eq!(w1_after.h, w1_before.h + 30);
    let _ = ResizeEdge::BottomRight;
}

#[test]
fn client_crash_cleanup_and_notifications_and_clipboard() {
    let mut comp = make_compositor(true);
    let now = Instant::now();

    let cid_desk = comp.add_client(1000, "org.ferrite.desktop").unwrap();
    let cid_a = comp.add_client(1000, "org.ferrite.alpha").unwrap();
    let cid_b = comp.add_client(1000, "org.ferrite.beta").unwrap();
    comp.handle_request(cid_desk, Request::WatchWindows, now);

    comp.handle_request(
        cid_a,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 280, 180, "Alpha"),
        },
        now,
    );
    let _sa = attach_solid(&mut comp, cid_a, 1, 280, 180, Color::rgb(60, 120, 180), now);
    let ha = comp
        .windows()
        .iter()
        .find(|w| w.client_id == cid_a)
        .unwrap()
        .handle;

    comp.handle_request(
        cid_b,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 280, 180, "Beta"),
        },
        now,
    );
    let _sb = attach_solid(&mut comp, cid_b, 1, 280, 180, Color::rgb(180, 120, 60), now);
    let hb = comp
        .windows()
        .iter()
        .find(|w| w.client_id == cid_b)
        .unwrap()
        .handle;
    assert_eq!(comp.focused_handle(), Some(hb));

    // Clipboard written by focused client B and read back.
    comp.handle_request(
        cid_b,
        Request::SetClipboard {
            text: "ferrite-clip".to_owned(),
        },
        now,
    );
    let _ = comp.take_events(cid_b);
    comp.handle_request(cid_b, Request::RequestClipboard, now);
    assert!(
        comp.take_events(cid_b)
            .iter()
            .any(|e| matches!(e, Event::Clipboard { text } if text == "ferrite-clip"))
    );

    // Notification forwarded to desktop watcher.
    let _ = comp.take_events(cid_desk);
    comp.handle_request(
        cid_b,
        Request::Notify(Notification::new("Build", "Done")),
        now,
    );
    assert!(comp.take_events(cid_desk).iter().any(|e| matches!(
        e,
        Event::NotificationPosted { app_id, notification, .. }
            if app_id == "org.ferrite.beta" && notification.title == "Build"
    )));

    // Simulate abrupt client B crash: all windows cleaned up, focus returns to Alpha.
    comp.remove_client(cid_b, now);
    assert_eq!(comp.focused_handle(), Some(ha));
    assert!(
        comp.take_events(cid_desk)
            .iter()
            .any(|e| matches!(e, Event::WindowRemoved { window } if *window == hb))
    );
    comp.render_if_due(now, true).unwrap();
}

#[test]
fn review_fixes_notification_cap_and_window_changed_coalescing() {
    let mut cfg = CompositorConfig {
        screen: Size::new(1024, 640),
        headless: true,
        session_uid: 1000,
        limits: Limits {
            max_notifications: 10,
            max_notifications_per_client: 2,
            ..Limits::default()
        },
        ..CompositorConfig::default()
    };
    cfg.appearance.reduce_motion = true;
    let out = Output::memory(cfg.screen.width, cfg.screen.height).unwrap();
    let mut comp = Compositor::with_output(cfg, out).unwrap();
    let now = Instant::now();

    let cid_watch = comp.add_client(1000, "org.ferrite.desktop").unwrap();
    let cid_a = comp.add_client(1001, "org.ferrite.alpha").unwrap();
    let cid_b = comp.add_client(1002, "org.ferrite.beta").unwrap();
    comp.handle_request(cid_watch, Request::WatchWindows, now);
    let _ = comp.take_events(cid_watch);

    // Client B posts 1 notification; client A posts up to its cap (2), then 3rd is rejected.
    comp.handle_request(cid_b, Request::Notify(Notification::new("B1", "ok")), now);
    comp.handle_request(cid_a, Request::Notify(Notification::new("A1", "ok")), now);
    comp.handle_request(cid_a, Request::Notify(Notification::new("A2", "ok")), now);
    let _ = comp.take_events(cid_a);
    let _ = comp.take_events(cid_watch);

    comp.handle_request(cid_a, Request::Notify(Notification::new("A3", "spam")), now);
    let errs = comp.take_events(cid_a);
    assert!(errs.iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::Limit,
            request: req_kind::NOTIFY,
            ..
        }
    )));
    // Watcher must not receive spam or eviction of B1.
    let watch_evs = comp.take_events(cid_watch);
    assert!(
        watch_evs.is_empty(),
        "expected no watcher events, got {watch_evs:?}"
    );

    // Coalesce WindowChanged spam from repeated SetTitle on one window.
    comp.handle_request(
        cid_a,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 300, 200, "Initial"),
        },
        now,
    );
    let _ = comp.take_events(cid_watch);
    for i in 0..100 {
        comp.handle_request(
            cid_a,
            Request::SetTitle {
                window: 1,
                title: format!("Title {i}"),
            },
            now,
        );
    }
    let watch_evs = comp.take_events(cid_watch);
    let changed: Vec<_> = watch_evs
        .iter()
        .filter_map(|e| match e {
            Event::WindowChanged(info) => Some(info.title.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(changed, vec!["Title 99"]);
}

#[test]
fn review_fixes_closing_window_quota_and_oversized_shm_page_accounting() {
    let mut cfg = CompositorConfig {
        screen: Size::new(1024, 640),
        headless: true,
        session_uid: 1000,
        limits: Limits {
            max_windows_per_client: 2,
            max_total_windows: 4,
            max_client_buffer_bytes: 16 * 4096,
            max_total_buffer_bytes: 32 * 4096,
            ..Limits::default()
        },
        ..CompositorConfig::default()
    };
    cfg.appearance.reduce_motion = false;
    let out = Output::memory(cfg.screen.width, cfg.screen.height).unwrap();
    let mut comp = Compositor::with_output(cfg, out).unwrap();
    let now = Instant::now();

    let cid = comp.add_client(1001, "org.ferrite.quota").unwrap();
    comp.handle_request(
        cid,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 100, 100, "W1"),
        },
        now,
    );
    let _s1 = attach_solid(&mut comp, cid, 1, 16, 16, Color::rgb(10, 20, 30), now);
    // Page-aligned accounting: 16*16*4 = 1024 bytes rounds up to 4096.
    assert_eq!(comp.windows()[0].buffer_bytes(), 4096);

    comp.handle_request(
        cid,
        Request::CreateWindow {
            window: 2,
            spec: WindowSpec::new(WindowKind::Normal, 100, 100, "W2"),
        },
        now,
    );
    let _s2 = attach_solid(&mut comp, cid, 2, 16, 16, Color::rgb(20, 30, 40), now);
    let _ = comp.take_events(cid);

    // Close W2 (enters closing animation); it must still count against max_windows_per_client.
    comp.handle_request(cid, Request::Close { window: 2 }, now);
    assert_eq!(comp.windows().len(), 2);
    comp.handle_request(
        cid,
        Request::CreateWindow {
            window: 3,
            spec: WindowSpec::new(WindowKind::Normal, 100, 100, "W3"),
        },
        now,
    );
    assert!(comp.take_events(cid).iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::Limit,
            request: req_kind::CREATE_WINDOW,
            ..
        }
    )));

    // Oversized SHM backing a tiny 1x1 BufferSpec must be rejected by actual mapped len.
    let huge_shm = SharedMemory::create(20 * 4096).unwrap();
    let _ = comp.take_events(cid);
    comp.handle_request(
        cid,
        Request::Attach {
            window: 1,
            buffer: BufferSpec {
                shm: huge_shm.id(),
                width: 1,
                height: 1,
                stride_pixels: 1,
            },
        },
        now,
    );
    assert!(comp.take_events(cid).iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::Limit,
            request: req_kind::ATTACH,
            ..
        }
    )));
}

#[test]
fn review_fixes_wire_overflow_bell_auth_guards_fullscreen_dialog_and_anim_damage() {
    let mut comp = make_compositor(false);
    let t0 = Instant::now();

    let cid_owner = comp.add_client(1000, "org.ferrite.owner").unwrap();
    let cid_other = comp.add_client(1001, "org.ferrite.other").unwrap();

    // Create a Bar + Normal window + Dialog + Popup with extreme wire coordinates.
    comp.handle_request(
        cid_owner,
        Request::CreateWindow {
            window: 10,
            spec: WindowSpec::new(WindowKind::Bar, 1024, 32, "Bar"),
        },
        t0,
    );
    let _sbar = attach_solid(
        &mut comp,
        cid_owner,
        10,
        1024,
        32,
        Color::rgb(40, 40, 50),
        t0,
    );

    comp.handle_request(
        cid_owner,
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Normal, 400, 300, "Main"),
        },
        t0,
    );
    // Unmapped window must ignore Raise and StartMove.
    comp.handle_request(cid_owner, Request::Raise { window: 1 }, t0);
    let _smain = attach_solid(
        &mut comp,
        cid_owner,
        1,
        400,
        300,
        Color::rgb(20, 60, 120),
        t0,
    );
    comp.render_if_due(t0, true).unwrap();

    // Step animation mid-way and through completion; incremental damage must match full reference.
    let t_mid = t0 + Duration::from_millis(60);
    comp.tick(t_mid);
    comp.render_if_due(t_mid, true).unwrap();
    let ref_mid = comp.render_reference_full(t_mid);
    assert_eq!(
        comp.back_buffer().pixels(),
        ref_mid.pixels(),
        "mid-animation frame left stale/ghost pixels"
    );
    let t_done = t0 + Duration::from_millis(250);
    comp.tick(t_done);
    comp.render_if_due(t_done, true).unwrap();
    let ref_done = comp.render_reference_full(t_done);
    assert_eq!(
        comp.back_buffer().pixels(),
        ref_done.pixels(),
        "post-animation frame left stale/ghost pixels"
    );

    // Extreme wire coordinates in Popup, SetOpaqueRegion, and Commit damage must not overflow.
    comp.handle_request(
        cid_owner,
        Request::CreateWindow {
            window: 2,
            spec: WindowSpec::new(
                WindowKind::Popup {
                    parent: 1,
                    x: i32::MAX,
                    y: i32::MAX,
                },
                80,
                40,
                "Pop",
            ),
        },
        t_done,
    );
    let _spop = attach_solid(
        &mut comp,
        cid_owner,
        2,
        80,
        40,
        Color::rgb(200, 200, 200),
        t_done,
    );
    comp.handle_request(
        cid_owner,
        Request::SetOpaqueRegion {
            window: 1,
            rects: vec![AbiRect {
                x: i32::MAX,
                y: i32::MIN,
                w: i32::MAX,
                h: i32::MAX,
            }],
        },
        t_done,
    );
    comp.handle_request(
        cid_owner,
        Request::Commit {
            window: 1,
            serial: 2,
            damage: vec![AbiRect {
                x: i32::MAX,
                y: i32::MAX,
                w: i32::MAX,
                h: i32::MAX,
            }],
        },
        t_done,
    );
    comp.render_if_due(t_done, true).unwrap();

    // Bell(None) from unfocused unprivileged client must be rejected.
    let _ = comp.take_events(cid_other);
    comp.handle_request(cid_other, Request::Bell { window: None }, t_done);
    assert!(comp.take_events(cid_other).iter().any(|e| matches!(
        e,
        Event::Error {
            code: ErrorCode::PermissionDenied,
            request: req_kind::BELL,
            ..
        }
    )));
    assert!(comp.windows().iter().all(|w| w.bell_until.is_none()));

    // Dialog and Popup parented to a Fullscreen window must stack above Bar.
    comp.handle_request(
        cid_owner,
        Request::CreateWindow {
            window: 3,
            spec: WindowSpec::new(WindowKind::Dialog { parent: 1 }, 200, 140, "Dlg"),
        },
        t_done,
    );
    let _sdlg = attach_solid(
        &mut comp,
        cid_owner,
        3,
        200,
        140,
        Color::rgb(240, 240, 240),
        t_done,
    );
    comp.handle_request(
        cid_owner,
        Request::SetState {
            window: 1,
            state: fe_display::StateRequest::Fullscreen,
        },
        t_done,
    );
    let bar_pos = comp.windows().iter().position(|w| w.id == 10).unwrap();
    let main_pos = comp.windows().iter().position(|w| w.id == 1).unwrap();
    let dlg_pos = comp.windows().iter().position(|w| w.id == 3).unwrap();
    let pop_pos = comp.windows().iter().position(|w| w.id == 2).unwrap();
    assert!(main_pos > bar_pos);
    assert!(
        dlg_pos > main_pos,
        "dialog should sit above fullscreen parent"
    );
    assert!(
        pop_pos > main_pos,
        "popup should sit above fullscreen parent"
    );

    // StartMove without pointer hovered/grabbed on that window must not start a move grab.
    comp.handle_request(
        cid_owner,
        Request::SetState {
            window: 1,
            state: fe_display::StateRequest::Restore,
        },
        t_done,
    );
    let orig_rect = comp.windows().iter().find(|w| w.id == 1).unwrap().rect;
    // Press button in empty corner outside Main, then try StartMove on Main.
    comp.handle_request(
        cid_owner,
        Request::Inject(Input::PointerMotion { x: 1, y: 1 }),
        t_done,
    );
    comp.handle_request(
        cid_owner,
        Request::Inject(Input::Button {
            button: BTN_LEFT,
            pressed: true,
        }),
        t_done,
    );
    comp.handle_request(cid_owner, Request::StartMove { window: 1 }, t_done);
    comp.handle_request(
        cid_owner,
        Request::Inject(Input::PointerMotion { x: 50, y: 50 }),
        t_done,
    );
    let after_rect = comp.windows().iter().find(|w| w.id == 1).unwrap().rect;
    assert_eq!(
        after_rect, orig_rect,
        "unhovered window must not hijack move grab"
    );

    // Locking resets held pointer buttons (so post-lock motion does not drag), and blocks non-lock Bell.
    comp.handle_request(cid_owner, Request::SetLocked { locked: true }, t_done);
    comp.handle_request(cid_owner, Request::Bell { window: Some(1) }, t_done);
    assert!(comp.windows().iter().all(|w| w.bell_until.is_none()));
    comp.handle_request(cid_owner, Request::SetLocked { locked: false }, t_done);

    // Changing appearance scale_percent reflows maximized windows.
    comp.handle_request(
        cid_owner,
        Request::SetState {
            window: 1,
            state: fe_display::StateRequest::Maximize,
        },
        t_done,
    );
    let max_rect_100 = comp.windows().iter().find(|w| w.id == 1).unwrap().rect;
    let mut app = compositor::default_appearance();
    app.scale_percent = 150;
    comp.handle_request(cid_owner, Request::SetAppearance(app), t_done);
    let max_rect_150 = comp.windows().iter().find(|w| w.id == 1).unwrap().rect;
    assert_ne!(
        max_rect_100, max_rect_150,
        "maximized window should reflow when scale_percent changes frame metrics"
    );
}
