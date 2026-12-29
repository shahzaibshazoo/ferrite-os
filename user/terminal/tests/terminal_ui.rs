//! End-to-end UI, rendering, incremental-damage, and real-PTY tests for `terminal`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fe_abi::input::{
    KEY_0, KEY_1, KEY_2, KEY_A, KEY_C, KEY_EQUAL, KEY_ESC, KEY_F, KEY_LEFTCTRL, KEY_MINUS,
    KEY_PAGEDOWN, KEY_PAGEUP, KEY_T, KEY_TAB, KEY_V, KEY_W,
};
use fe_gfx::Point;
use fe_term::CursorShape;
use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::testing::{InputScript, TestApp, TestConfig};
use fe_ui::{KeyAction, KeyEvent, Modifiers, PointerButton, PointerShape, Proxy, UiEvent};
use terminal::TerminalApp;
use terminal::config::{LaunchArgs, TerminalConfig};
use terminal::links::{LinkOpener, detect_row_urls, validate_uri};
use terminal::palette::ColorScheme;
use terminal::render::CellGeometry;
use terminal::session::{PtySession, SessionConfig};

#[derive(Clone, Default)]
struct RecordingOpener {
    opened: Arc<Mutex<Vec<String>>>,
}

impl RecordingOpener {
    fn take(&self) -> Vec<String> {
        let mut guard = self.opened.lock().unwrap();
        core::mem::take(&mut *guard)
    }
}

impl LinkOpener for RecordingOpener {
    fn open(&mut self, uri: &str) -> Result<(), String> {
        validate_uri(uri)?;
        self.opened.lock().unwrap().push(uri.to_string());
        Ok(())
    }
}

fn mock_app(config: TerminalConfig) -> (TerminalApp, RecordingOpener) {
    let opener = RecordingOpener::default();
    let app = TerminalApp::new_mock(config, Box::new(opener.clone()));
    (app, opener)
}

fn feed_active(app: &mut TerminalApp, bytes: &[u8]) {
    let tab = app.active_tab_mut().expect("active tab");
    tab.session.as_mock_mut().expect("mock session").feed(bytes);
}

fn take_written(app: &mut TerminalApp) -> Vec<u8> {
    let tab = app.active_tab_mut().expect("active tab");
    let mock = tab.session.as_mock_mut().expect("mock session");
    core::mem::take(&mut mock.written)
}

fn screen_text(app: &mut TerminalApp) -> String {
    let tab = app.active_tab_mut().expect("active tab");
    tab.session.with_shared(|shared| {
        let rows = shared.term.rows();
        let cols = shared.term.cols();
        let mut out = String::new();
        for r in 0..rows {
            let row = shared.term.view_row(r);
            let mut line = String::new();
            for c in row.cells().iter().take(cols) {
                if !c.is_spacer() {
                    line.push(c.ch);
                }
            }
            let trimmed = line.trim_end();
            if !trimmed.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(trimmed);
            }
        }
        out
    })
}

fn press_key_down(ta: &mut TestApp<TerminalApp>, code: u16, modifiers: Modifiers) {
    ta.send_event(UiEvent::Key(KeyEvent {
        code,
        symbol: None,
        action: KeyAction::Pressed,
        modifiers,
        text: String::new(),
    }));
}

fn click_any_label(ta: &mut TestApp<TerminalApp>, label: &str) -> Result<(), String> {
    // Check topmost overlays first (modal dialogs, context menus).
    for ov in ta.overlays().iter().rev() {
        if let Some(w) = ov.widgets.iter().rev().find(|w| w.label == label) {
            let c = w.center();
            ta.click_at(c.x, c.y);
            return Ok(());
        }
    }
    ta.click_label(label).map_err(|e| format!("{e:?}"))
}

fn cell_center(app: &TerminalApp, row: usize, col: usize) -> Point {
    let vp = app.last_viewport_rect();
    let geom = app
        .active_tab()
        .and_then(|t| t.last_geom)
        .expect("tab geometry after step");
    let x = vp.x + (col as f32 + 0.5) * geom.cell_w_logical;
    let y = vp.y + (row as f32 + 0.5) * geom.cell_h_logical;
    Point::new(x, y)
}

fn pty_cfg(rows: usize, cols: usize, cmd: Vec<String>) -> SessionConfig {
    SessionConfig {
        rows,
        cols,
        cell_pixels: (9, 18),
        scrollback_lines: 2000,
        allow_clipboard_write: false,
        cursor_shape: CursorShape::Block,
        cursor_blink: true,
        command: Some(cmd),
        working_directory: Some("/tmp".into()),
    }
}

#[test]
fn config_roundtrip_and_atomic_save() {
    let mut cfg = TerminalConfig {
        window_width: 1100.0,
        window_height: 680.0,
        font_size: 16.0,
        scheme: ColorScheme::Nord,
        cursor_shape: CursorShape::Bar,
        cursor_blink: false,
        scrollback_lines: 12_000,
        bold_is_bright: false,
        scroll_on_key: false,
        confirm_close: false,
        allow_clipboard_write: true,
    };
    cfg.sanitize();
    let text = cfg.to_config_string();
    let parsed = TerminalConfig::parse(&text);
    assert_eq!(parsed, cfg);

    let tmp_dir = std::env::temp_dir().join(format!("ferrite_term_cfg_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let path = tmp_dir.join("terminal.conf");
    let path_str = path.to_string_lossy().to_string();
    cfg.save_file(&path_str).expect("atomic config save");
    let reloaded = TerminalConfig::load_file(&path_str);
    assert_eq!(reloaded, cfg);

    // Out-of-range values clamp safely.
    let clamped = TerminalConfig::parse(
        "font_size = 999\nscrollback_lines = 9999999\nwindow_width = 50\ncolor_scheme = bogus\n",
    );
    assert!(clamped.font_size <= 32.0);
    assert!(clamped.scrollback_lines <= 100_000);
    assert!(clamped.window_width >= 420.0);
    assert_eq!(clamped.scheme, ColorScheme::Theme);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn launch_args_parsing() {
    let args = LaunchArgs::parse(&[
        "-d",
        "/tmp",
        "-t",
        "Build Log",
        "--scheme",
        "nord",
        "--font-size",
        "15",
        "-e",
        "/bin/sh",
        "-c",
        "echo hi",
    ])
    .expect("valid launch args");
    assert_eq!(args.working_directory.as_deref(), Some("/tmp"));
    assert_eq!(args.title.as_deref(), Some("Build Log"));
    assert_eq!(args.scheme, Some(ColorScheme::Nord));
    assert_eq!(args.font_size, Some(15.0));
    assert_eq!(
        args.command.as_deref(),
        Some(
            &[
                "/bin/sh".to_string(),
                "-c".to_string(),
                "echo hi".to_string()
            ][..]
        )
    );
    assert!(!args.show_help);

    let help = LaunchArgs::parse(&["--help"]).expect("help flag");
    assert!(help.show_help);
    assert!(LaunchArgs::usage().contains("-e"));

    assert!(LaunchArgs::parse(&["-e"]).is_err());
    assert!(LaunchArgs::parse(&["--scheme", "nope"]).is_err());
    assert!(LaunchArgs::parse(&["--unknown-flag"]).is_err());
}

#[test]
fn tabs_create_switch_close_and_program_title() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("test app");

    assert_eq!(ta.app().tab_count(), 1);
    feed_active(
        ta.app_mut(),
        b"\x1b]2;ferrite@pi4: ~/src\x07hello tab 1\r\n",
    );
    ta.step();
    assert_eq!(
        ta.app().active_tab().unwrap().display_title(),
        "ferrite@pi4: ~/src"
    );

    // Open a second tab with Ctrl+Shift+T.
    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_T, ctrl_shift);
    assert_eq!(ta.app().tab_count(), 2);
    assert_eq!(ta.app().active_tab_index(), 1);
    feed_active(
        ta.app_mut(),
        b"\x1b]2;second-tab-with-a-very-long-program-title-for-ellipsizing\x07tab 2\r\n",
    );
    ta.step();

    // Switch back to tab 1 with Alt+1, then forward with Ctrl+Tab.
    ta.press_key(
        KEY_1,
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    assert_eq!(ta.app().active_tab_index(), 0);

    ta.press_key(
        KEY_TAB,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    assert_eq!(ta.app().active_tab_index(), 1);

    // Switch with Alt+2 and close tab 2 via Ctrl+Shift+W.
    ta.press_key(
        KEY_2,
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    assert_eq!(ta.app().active_tab_index(), 1);
    ta.press_key(KEY_W, ctrl_shift);
    assert_eq!(ta.app().tab_count(), 1);
    assert_eq!(ta.app().active_tab_index(), 0);
}

#[test]
fn scrollback_wheel_keyboard_and_resize_reflow() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("test app");

    let mut payload = String::new();
    for i in 1..=160 {
        payload.push_str(&format!(
            "line-{i:03}: The quick brown fox jumps over the lazy dog across a long wrapping line\r\n"
        ));
    }
    feed_active(ta.app_mut(), payload.as_bytes());
    ta.step();

    let initial_sb = ta
        .app_mut()
        .active_tab_mut()
        .unwrap()
        .session
        .with_shared(|s| s.term.history_len());
    assert!(
        initial_sb > 50,
        "expected substantial scrollback, got {initial_sb}"
    );

    // Shift+PageUp scrolls into history.
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_PAGEUP, shift);
    let offset_after_pgup = ta
        .app_mut()
        .active_tab_mut()
        .unwrap()
        .session
        .with_shared(|s| s.term.view_offset());
    assert!(
        offset_after_pgup > 0,
        "expected view_offset > 0 after Shift+PageUp"
    );

    // Mouse wheel & Shift+PageDown scroll toward live bottom.
    let mid = cell_center(ta.app(), 5, 5);
    ta.move_to(mid.x, mid.y);
    ta.scroll(0.0, -3.0);
    ta.press_key(KEY_PAGEDOWN, shift);
    ta.press_key(KEY_PAGEDOWN, shift);
    let offset_bottom = ta
        .app_mut()
        .active_tab_mut()
        .unwrap()
        .session
        .with_shared(|s| s.term.view_offset());
    assert!(offset_bottom < offset_after_pgup);

    // Resize narrower -> fewer columns and reflowed scrollback.
    let cols_before = ta.app().active_tab().unwrap().last_geom.unwrap().cols;
    ta.resize(560.0, 420.0).expect("resize");
    let cols_after = ta.app().active_tab().unwrap().last_geom.unwrap().cols;
    assert!(
        cols_after < cols_before,
        "expected cols to shrink on resize ({cols_before} -> {cols_after})"
    );
    ta.assert_damage_matches_full()
        .expect("damage after resize");
}

#[test]
fn selection_modes_copy_paste_and_bracketed_paste() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("test app");

    feed_active(
        ta.app_mut(),
        b"alpha beta gamma\r\nsecond line here\r\nthird row 12345\r\n",
    );
    ta.step();

    // Double-click selects word "beta".
    let p_beta = cell_center(ta.app(), 0, 7);
    ta.double_click_at(p_beta.x, p_beta.y);
    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::default()
    };
    press_key_down(&mut ta, KEY_C, ctrl_shift);
    assert_eq!(ta.last_clipboard_written(), Some("beta"));

    // Triple-click selects full line "second line here".
    let p_line2 = cell_center(ta.app(), 1, 3);
    ta.triple_click_at(p_line2.x, p_line2.y);
    press_key_down(&mut ta, KEY_C, ctrl_shift);
    assert_eq!(ta.last_clipboard_written(), Some("second line here"));

    // Character drag selection on row 0 ("alpha").
    let from = cell_center(ta.app(), 0, 0);
    let to = cell_center(ta.app(), 0, 4);
    ta.drag(from, to);
    press_key_down(&mut ta, KEY_C, ctrl_shift);
    let copied = ta.last_clipboard_written().unwrap_or("");
    assert!(
        copied.contains("alph"),
        "expected char drag selection, got {copied:?}"
    );

    // Select all (Ctrl+Shift+A).
    ta.press_key(KEY_A, ctrl_shift);
    press_key_down(&mut ta, KEY_C, ctrl_shift);
    let all = ta.last_clipboard_written().unwrap_or("");
    assert!(all.contains("alpha beta gamma") && all.contains("third row 12345"));

    // Paste with Ctrl+Shift+V (normal mode): requests clipboard, then compositor delivers it.
    let _ = take_written(ta.app_mut());
    press_key_down(&mut ta, KEY_V, ctrl_shift);
    assert!(
        ta.last_commands()
            .iter()
            .any(|c| matches!(c, fe_ui::WindowCommand::RequestClipboard)),
        "Ctrl+Shift+V should request clipboard from compositor"
    );
    ta.set_clipboard("echo pasted");
    assert_eq!(take_written(ta.app_mut()), b"echo pasted");

    // Enable bracketed paste (?2004h): Ctrl+Shift+V wraps pasted newlines in bracketed paste.
    feed_active(ta.app_mut(), b"\x1b[?2004h");
    ta.step();
    press_key_down(&mut ta, KEY_V, ctrl_shift);
    ta.set_clipboard("multi\nline");
    assert_eq!(take_written(ta.app_mut()), b"\x1b[200~multi\rline\x1b[201~");

    // Middle-click pastes primary selection (from earlier double-click / select-all) with brackets.
    let p_beta2 = cell_center(ta.app(), 0, 7);
    ta.double_click_at(p_beta2.x, p_beta2.y);
    let _ = take_written(ta.app_mut());
    let p_mid = cell_center(ta.app(), 0, 2);
    ta.mouse_down(p_mid.x, p_mid.y, PointerButton::Middle);
    ta.mouse_up(p_mid.x, p_mid.y, PointerButton::Middle);
    assert_eq!(take_written(ta.app_mut()), b"\x1b[200~beta\x1b[201~");
}

#[test]
fn context_menu_open_and_actions() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("test app");

    feed_active(ta.app_mut(), b"hello context menu\r\n");
    ta.step();

    let p = cell_center(ta.app(), 0, 2);
    ta.right_click_at(p.x, p.y);
    assert!(!ta.overlays().is_empty(), "expected context menu overlay");
    let ov_id = ta.overlays()[0].id();
    let labels = ta.overlay_labels(ov_id).unwrap_or_default();
    assert!(
        labels.iter().any(|l| l.contains("Copy"))
            && labels.iter().any(|l| l.contains("Paste"))
            && labels.iter().any(|l| l.contains("Find"))
            && labels.iter().any(|l| l.contains("Preferences")),
        "missing expected context menu items: {labels:?}"
    );
}

#[test]
fn search_bar_find_next_prev_and_case_toggle() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("test app");

    feed_active(
        ta.app_mut(),
        b"Ferrite kernel boot\r\nferrite shell ready\r\nFERRITE terminal ok\r\n",
    );
    ta.step();

    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_F, ctrl_shift);
    assert!(ta.app().is_search_open());

    ta.type_text("ferrite");
    ta.step();
    assert_eq!(
        ta.app().search_match_count(),
        3,
        "case-insensitive search should match all 3 occurrences"
    );

    // Toggle case sensitivity via the "Aa" button.
    ta.click_label("Aa").expect("click Aa");
    assert_eq!(
        ta.app().search_match_count(),
        1,
        "case-sensitive search should match only lowercase 'ferrite'"
    );

    // Navigate and close with Done.
    ta.click_label("Next").expect("click Next");
    ta.click_label("Prev").expect("click Prev");
    ta.click_label("Done").expect("click Done");
    assert!(!ta.app().is_search_open());
}

#[test]
fn ctrl_click_plain_and_osc8_links() {
    assert!(validate_uri("https://ferrite.example/docs").is_ok());
    assert!(validate_uri("javascript:alert(1)").is_err());

    let (app, opener) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("test app");

    feed_active(
        ta.app_mut(),
        b"Docs: https://ferrite.example/guide\r\n\x1b]8;;https://example.org/spec\x1b\\Read Spec\x1b]8;;\x1b\\\r\n",
    );
    ta.step();

    // Verify link extraction directly as well.
    let links_row0 = ta
        .app_mut()
        .active_tab_mut()
        .unwrap()
        .session
        .with_shared(|s| {
            let row = s.term.view_row(0);
            detect_row_urls(row.cells(), 0)
        });
    assert_eq!(links_row0.len(), 1);
    assert_eq!(links_row0[0].uri, "https://ferrite.example/guide");

    // Hold Ctrl via KeyDown, then hover and click plain URL on row 0, col 10.
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    ta.send_event(UiEvent::Key(KeyEvent {
        code: KEY_LEFTCTRL,
        symbol: None,
        action: KeyAction::Pressed,
        modifiers: ctrl,
        text: String::new(),
    }));
    let p_plain = cell_center(ta.app(), 0, 10);
    ta.move_to(p_plain.x, p_plain.y);
    assert_eq!(ta.pointer_shape(), PointerShape::Hand);
    ta.send_event(UiEvent::PointerButton {
        pos: p_plain,
        button: PointerButton::Primary,
        pressed: true,
        clicks: 1,
        modifiers: ctrl,
    });
    ta.send_event(UiEvent::PointerButton {
        pos: p_plain,
        button: PointerButton::Primary,
        pressed: false,
        clicks: 1,
        modifiers: ctrl,
    });
    assert_eq!(opener.take(), vec!["https://ferrite.example/guide"]);

    // Ctrl+click OSC 8 hyperlink on row 1, col 2.
    let p_osc8 = cell_center(ta.app(), 1, 2);
    ta.move_to(p_osc8.x, p_osc8.y);
    assert_eq!(ta.pointer_shape(), PointerShape::Hand);
    ta.send_event(UiEvent::PointerButton {
        pos: p_osc8,
        button: PointerButton::Primary,
        pressed: true,
        clicks: 1,
        modifiers: ctrl,
    });
    ta.send_event(UiEvent::PointerButton {
        pos: p_osc8,
        button: PointerButton::Primary,
        pressed: false,
        clicks: 1,
        modifiers: ctrl,
    });
    assert_eq!(opener.take(), vec!["https://example.org/spec"]);

    // Release Ctrl.
    ta.send_event(UiEvent::Key(KeyEvent {
        code: KEY_LEFTCTRL,
        symbol: None,
        action: KeyAction::Released,
        modifiers: Modifiers::default(),
        text: String::new(),
    }));
}

#[test]
fn zoom_and_cell_geometry_at_every_scale() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1280.0, 720.0)).expect("test app");

    // Check cell geometry exact integer physical metrics across 1.0, 1.5, 2.0 scales.
    for &scale in &[1.0_f32, 1.5_f32, 2.0_f32] {
        ta.set_scale(scale).expect("set scale");
        let geom: CellGeometry = ta.app().active_tab().unwrap().last_geom.unwrap();
        assert!(geom.metrics.width > 0 && geom.metrics.height > 0);
        assert!(geom.cols >= 40 && geom.rows >= 15);
        // Logical width * scale equals exact integer physical width (zero subpixel drift).
        let phys_w = geom.cell_w_logical * scale;
        let phys_h = geom.cell_h_logical * scale;
        assert!(
            (phys_w - geom.metrics.width as f32).abs() < 1e-3,
            "scale {scale}: phys_w {phys_w} != width {}",
            geom.metrics.width
        );
        assert!(
            (phys_h - geom.metrics.height as f32).abs() < 1e-3,
            "scale {scale}: phys_h {phys_h} != height {}",
            geom.metrics.height
        );
    }
    ta.set_scale(1.0).expect("reset scale");

    // Zoom in, zoom out, reset with Ctrl+Plus / Ctrl+Minus / Ctrl+0.
    let base_sz = ta.app().config().font_size;
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_EQUAL, ctrl);
    assert!(ta.app().config().font_size > base_sz);
    ta.press_key(KEY_MINUS, ctrl);
    assert!((ta.app().config().font_size - base_sz).abs() < 0.01);
    ta.press_key(KEY_EQUAL, ctrl);
    ta.press_key(KEY_EQUAL, ctrl);
    ta.press_key(KEY_0, ctrl);
    assert!((ta.app().config().font_size - 13.0).abs() < 0.01);
}

#[test]
fn colors_styles_box_drawing_cursor_shapes_bell_and_incremental_damage() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1280.0, 720.0)).expect("test app");

    // Rich ANSI: 16-color, 256-color, 24-bit truecolor, bold, italic, underlines, box drawing, cursor bar, bell.
    let rich = concat!(
        "\x1b[1;31mBOLD RED\x1b[0m \x1b[3;34mITALIC BLUE\x1b[0m \x1b[4:3;32mCURLY GREEN\x1b[0m\r\n",
        "\x1b[38;5;208m256-ORANGE\x1b[0m \x1b[38;2;120;220;180;48;2;20;30;45mTRUECOLOR\x1b[0m\r\n",
        "┌──────┬──────┐\r\n",
        "│ Left │Right │\r\n",
        "├──────┼──────┤\r\n",
        "│  OK  │ 100% │\r\n",
        "└──────┴──────┘\r\n",
        "\x1b[6 q\x07",
    );
    feed_active(ta.app_mut(), rich.as_bytes());
    ta.step();
    ta.assert_damage_matches_full()
        .expect("full paint matches after rich ANSI");

    // Advance past visual bell expiry and settle.
    ta.advance_time(Duration::from_millis(250));
    ta.step();

    // Feed a single-line incremental update on the bottom row: only 1 row should re-rasterize!
    feed_active(ta.app_mut(), b"single line delta");
    ta.step();
    let metrics = ta.app().active_render_metrics();
    assert!(
        metrics.last_frame_rows <= 2,
        "expected incremental row render (<=2 rows for cursor+line), rendered {}",
        metrics.last_frame_rows
    );
    ta.assert_damage_matches_full()
        .expect("incremental update must match full render pixel-for-pixel");

    // Verify all color schemes resolve and render cleanly.
    for scheme in ColorScheme::ALL {
        ta.app_mut().config_mut().scheme = scheme;
        ta.step();
        ta.assert_damage_matches_full()
            .unwrap_or_else(|e| panic!("scheme {scheme:?} damage mismatch: {e}"));
    }
}

#[test]
fn close_confirmation_when_program_running() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("test app");
    let win_id = ta.active_window_id();

    // Mark mock tab as having a running foreground program.
    ta.app_mut()
        .active_tab_mut()
        .unwrap()
        .session
        .as_mock_mut()
        .unwrap()
        .running_program = Some("top".into());

    let closed = ta.close_window(win_id).expect("close request");
    assert!(
        !closed,
        "window must not close while running program without confirmation"
    );
    assert!(ta.app().is_close_confirmation_open());
    ta.step();

    // Cancel keeps it open.
    click_any_label(&mut ta, "Cancel").expect("click Cancel");
    assert!(!ta.app().is_close_confirmation_open());

    // Request close again and confirm.
    let closed2 = ta.close_window(win_id).expect("second close request");
    assert!(!closed2);
    assert!(ta.app().is_close_confirmation_open());
    ta.step();
    click_any_label(&mut ta, "Close Anyway").expect("click Close Anyway");
    assert!(!ta.app().is_close_confirmation_open());
}

#[test]
fn real_pty_command_execution_and_echo() {
    let cfg = pty_cfg(
        24,
        80,
        vec![
            "/bin/sh".into(),
            "-c".into(),
            "printf 'FERRITE_PTY_MARKER_42\\n'".into(),
        ],
    );
    let mut sess = PtySession::spawn(&cfg, None).expect("spawn real PTY");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_marker = false;
    let mut exited = false;
    while Instant::now() < deadline {
        sess.with_shared(|s| {
            for r in 0..s.term.rows() {
                let row = s.term.view_row(r);
                let line: String = row
                    .cells()
                    .iter()
                    .filter(|c| !c.is_spacer())
                    .map(|c| c.ch)
                    .collect();
                if line.contains("FERRITE_PTY_MARKER_42") {
                    saw_marker = true;
                }
            }
        });
        if sess.poll_exit().is_some() {
            exited = true;
        }
        if saw_marker && exited {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_marker, "did not observe expected output from real PTY");
    assert!(exited, "PTY child did not exit cleanly");
}

#[test]
fn real_pty_high_throughput_cat_bigfile_and_yes_responsiveness() {
    // 1. Create a 4 MiB test file and stream it through a real PTY via `cat`.
    let tmp_file =
        std::env::temp_dir().join(format!("ferrite_term_bigfile_{}.txt", std::process::id()));
    let line = "0123456789abcdef_ferrite_terminal_throughput_benchmark_line_end!\n";
    let target_bytes = 4 * 1024 * 1024;
    let repeats = target_bytes / line.len();
    let mut buf = String::with_capacity(target_bytes + 128);
    for _ in 0..repeats {
        buf.push_str(line);
    }
    buf.push_str("BIGFILE_DONE_MARKER\n");
    std::fs::write(&tmp_file, &buf).expect("write bigfile");

    let proxy = Proxy::new();
    let cat_cfg = pty_cfg(
        30,
        100,
        vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("cat {}", tmp_file.display()),
        ],
    );
    let start = Instant::now();
    let mut cat_sess = PtySession::spawn(&cat_cfg, Some(proxy.clone())).expect("spawn cat bigfile");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_done = false;
    while Instant::now() < deadline {
        cat_sess.with_shared(|s| {
            for r in 0..s.term.rows() {
                let row = s.term.view_row(r);
                let text: String = row
                    .cells()
                    .iter()
                    .filter(|c| !c.is_spacer())
                    .map(|c| c.ch)
                    .collect();
                if text.contains("BIGFILE_DONE_MARKER") {
                    saw_done = true;
                }
            }
        });
        if saw_done && cat_sess.poll_exit().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let elapsed = start.elapsed();
    let wakes = cat_sess.wake_count();
    let bytes_read = cat_sess.with_shared(|s| s.bytes_read);
    let mib_s = (bytes_read as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64().max(1e-6);
    let wake_hz = wakes as f64 / elapsed.as_secs_f64().max(1e-3);
    eprintln!(
        "[BENCH cat bigfile] bytes={bytes_read} elapsed={:.3}s throughput={mib_s:.2} MiB/s wakes={wakes} wake_hz={wake_hz:.1} Hz",
        elapsed.as_secs_f64()
    );
    let _ = std::fs::remove_file(&tmp_file);
    assert!(
        saw_done,
        "cat bigfile did not finish reading BIGFILE_DONE_MARKER"
    );
    assert!(
        bytes_read >= target_bytes as u64,
        "short read: {bytes_read}"
    );
    let max_expected_wakes = (elapsed.as_secs_f64() * 62.0).ceil() as u64 + 4;
    assert!(
        wakes <= max_expected_wakes,
        "wake rate exceeded 60 Hz cap: {wakes} wakes in {:.3}s (max {max_expected_wakes})",
        elapsed.as_secs_f64()
    );

    // 2. Run `yes` flood for 400ms, verify high read rate, <= 60 Hz wakes, and fast Ctrl+C stop.
    let yes_cfg = pty_cfg(
        30,
        100,
        vec!["/bin/sh".into(), "-c".into(), "exec yes".into()],
    );
    let yes_start = Instant::now();
    let mut yes_sess = PtySession::spawn(&yes_cfg, Some(proxy)).expect("spawn yes");
    std::thread::sleep(Duration::from_millis(400));
    let flood_elapsed = yes_start.elapsed();
    let flood_bytes = yes_sess.with_shared(|s| s.bytes_read);
    let flood_wakes = yes_sess.wake_count();
    let flood_hz = flood_wakes as f64 / flood_elapsed.as_secs_f64();

    // Send Ctrl+C and measure stop latency.
    let ctrl_c_start = Instant::now();
    yes_sess.write_input(&[0x03]);
    let mut stopped = false;
    while ctrl_c_start.elapsed() < Duration::from_secs(3) {
        if yes_sess.poll_exit().is_some() {
            stopped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let ctrl_c_ms = ctrl_c_start.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[BENCH yes flood] bytes={flood_bytes} elapsed={:.3}s wakes={flood_wakes} wake_hz={flood_hz:.1} Hz ctrl_c_stop={ctrl_c_ms:.1} ms",
        flood_elapsed.as_secs_f64()
    );
    assert!(
        flood_bytes > 50_000,
        "yes produced too few bytes: {flood_bytes}"
    );
    let max_yes_wakes = (flood_elapsed.as_secs_f64() * 62.0).ceil() as u64 + 4;
    assert!(
        flood_wakes <= max_yes_wakes,
        "yes wake rate exceeded 60 Hz cap: {flood_wakes} > {max_yes_wakes}"
    );
    assert!(stopped, "yes did not stop promptly on Ctrl+C");
}

#[test]
fn render_screenshots_light_and_dark_states() {
    let shot_dir = std::env::var("TERMINAL_SHOT_DIR").ok();
    if let Some(ref dir) = shot_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    let sample_output = concat!(
        "\x1b]2;dev@ferrite-pi4: ~/ferrite-os\x07",
        "\x1b[1;32mdev@ferrite-pi4\x1b[0m:\x1b[1;34m~/ferrite-os\x1b[0m$ \x1b[1mcargo test -p terminal\x1b[0m\r\n",
        "   \x1b[1;32mCompiling\x1b[0m fe-term v0.1.0 (/home/dev/ferrite-os/crates/fe-term)\r\n",
        "   \x1b[1;32mCompiling\x1b[0m terminal v0.1.0 (/home/dev/ferrite-os/user/terminal)\r\n",
        "    \x1b[1;32mFinished\x1b[0m `test` profile [optimized + debuginfo] in 1.24s\r\n",
        "\r\n",
        "┌──────────────────────────┬──────────┬───────────────┬────────────┐\r\n",
        "│ \x1b[1mSubsystem\x1b[0m                │ \x1b[1mStatus\x1b[0m   │ \x1b[1mThroughput\x1b[0m    │ \x1b[1mMode\x1b[0m       │\r\n",
        "├──────────────────────────┼──────────┼───────────────┼────────────┤\r\n",
        "│ \x1b[3mRowRenderer (dirty only)\x1b[0m │ \x1b[32mPASS\x1b[0m     │ 60.0 Hz cap   │ \x1b[38;5;39m1:1 blit\x1b[0m   │\r\n",
        "│ \x1b[3mPTY async reader\x1b[0m         │ \x1b[32mPASS\x1b[0m     │ \x1b[38;2;230;140;30m64 KiB chunks\x1b[0m │ 0% idle    │\r\n",
        "│ \x1b[3mBox drawing + Unicode\x1b[0m    │ \x1b[32mPASS\x1b[0m     │ gapless grid  │ \x1b[4:3;35mcurly ul\x1b[0m   │\r\n",
        "└──────────────────────────┴──────────┴───────────────┴────────────┘\r\n",
        "\r\n",
        "Docs: https://ferrite.example/docs/terminal  |  \x1b]8;;https://ferrite.example/spec\x1b\\OSC-8 Spec Link\x1b]8;;\x1b\\\r\n",
        "\x1b[38;5;196m■\x1b[38;5;208m■\x1b[38;5;226m■\x1b[38;5;46m■\x1b[38;5;51m■\x1b[38;5;21m■\x1b[38;5;201m■\x1b[0m  ",
        "\x1b[48;2;30;60;114;38;2;255;255;255m 24-bit TrueColor \x1b[0m  \x1b[1;3mBold Italic\x1b[0m\r\n",
        "\x1b[1;32mdev@ferrite-pi4\x1b[0m:\x1b[1;34m~/ferrite-os\x1b[0m$ "
    );

    let themes = [
        (
            "light",
            Theme::new(ThemeId::CoreLight, Accent::default(), 13),
        ),
        ("dark", Theme::new(ThemeId::CoreDark, Accent::default(), 13)),
    ];

    for (tag, theme) in themes {
        // 1. Main view (1280x720) with 2 tabs, colors, box drawing, links.
        let (app, _) = mock_app(TerminalConfig::default());
        let mut ta =
            TestApp::new(app, TestConfig::new(1280.0, 720.0).theme(theme)).expect("main test app");
        feed_active(ta.app_mut(), sample_output.as_bytes());
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        };
        ta.press_key(KEY_T, ctrl_shift);
        feed_active(
            ta.app_mut(),
            b"\x1b]2;ssh pi4-lab\x07Connected to raspi4b.\r\n",
        );
        ta.press_key(
            KEY_1,
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        );
        ta.step();
        ta.assert_damage_matches_full().expect("main damage");
        assert!(screen_text(ta.app_mut()).contains("RowRenderer"));
        if let Some(ref dir) = shot_dir {
            ta.save_png(&format!("{dir}/01_main_1280x720_{tag}.png"))
                .expect("save main png");
        }

        // 2. Search bar open with highlighted matches.
        ta.press_key(KEY_F, ctrl_shift);
        ta.type_text("PASS");
        ta.step();
        ta.assert_damage_matches_full().expect("search damage");
        if let Some(ref dir) = shot_dir {
            ta.save_png(&format!("{dir}/02_search_1280x720_{tag}.png"))
                .expect("save search png");
        }
        ta.press_key(KEY_ESC, Modifiers::default());

        // 2b. Context menu open.
        let p_ctx = cell_center(ta.app(), 4, 8);
        ta.right_click_at(p_ctx.x, p_ctx.y);
        if let Some(ref dir) = shot_dir {
            ta.save_png(&format!("{dir}/02b_context_menu_1280x720_{tag}.png"))
                .expect("save context menu png");
        }
        ta.dismiss_popup();
        ta.step();

        // 3. Preferences modal open.
        if ta.click_label("Preferences").is_err() {
            let p = cell_center(ta.app(), 1, 2);
            ta.right_click_at(p.x, p.y);
            if let Some(ov) = ta.overlays().first().cloned()
                && let Some(w) = ov.widgets.iter().find(|w| w.label.contains("Preferences"))
            {
                let cx = w.rect.x + w.rect.w * 0.5;
                let cy = w.rect.y + w.rect.h * 0.5;
                ta.click_at(cx, cy);
            }
        }
        ta.step();
        if let Some(ref dir) = shot_dir {
            ta.save_png(&format!("{dir}/03_preferences_1280x720_{tag}.png"))
                .expect("save prefs png");
        }
        if ta.app().is_settings_open() {
            let _ = click_any_label(&mut ta, "Close");
        }

        // 4. Close confirmation dialog with running program.
        ta.app_mut()
            .active_tab_mut()
            .unwrap()
            .session
            .as_mock_mut()
            .unwrap()
            .running_program = Some("make -j4".into());
        let wid = ta.active_window_id();
        let _ = ta.close_window(wid);
        ta.step();
        if let Some(ref dir) = shot_dir {
            ta.save_png(&format!("{dir}/04_close_confirm_1280x720_{tag}.png"))
                .expect("save close confirm png");
        }
        let _ = click_any_label(&mut ta, "Cancel");

        // 5. Error state banner.
        ta.app_mut().push_failed_tab(
            "Could not start shell '/bin/missing-shell': file not found. Check your shell setting in Preferences.",
        );
        ta.step();
        if let Some(ref dir) = shot_dir {
            ta.save_png(&format!("{dir}/05_error_state_1280x720_{tag}.png"))
                .expect("save error state png");
        }

        // 6. Compact 1024x600 viewport & scale 1.5 HiDPI.
        let (app2, _) = mock_app(TerminalConfig::default());
        let mut ta2 = TestApp::new(app2, TestConfig::new(1024.0, 600.0).scale(1.5).theme(theme))
            .expect("1024x600 scale 1.5");
        feed_active(ta2.app_mut(), sample_output.as_bytes());
        ta2.step();
        ta2.assert_damage_matches_full()
            .expect("1024x600@1.5x damage");
        if let Some(ref dir) = shot_dir {
            ta2.save_png(&format!("{dir}/06_compact_1024x600_1.5x_{tag}.png"))
                .expect("save compact 1.5x png");
        }
    }
}

#[test]
fn scripted_input_sequence_end_to_end() {
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("scripted app");
    feed_active(ta.app_mut(), b"ready> alpha beta\r\n");
    ta.step();

    let script = InputScript::new()
        .press_key(
            KEY_T,
            Modifiers {
                ctrl: true,
                shift: true,
                ..Modifiers::default()
            },
        )
        .press_key(
            KEY_EQUAL,
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
        )
        .resize(1280.0, 720.0)
        .set_scale(1.5)
        .step();

    ta.run_script(&script).expect("run input script");
    assert_eq!(ta.app().tab_count(), 2);
    assert!(ta.app().config().font_size > 13.0);
    ta.assert_damage_matches_full().expect("scripted damage");
}

#[test]
fn utf8_links_box_drawing_cjk_and_osc8_validation() {
    // MUST 1: multibyte UTF-8 rows and non-ASCII OSC 8 URIs must never panic on char boundaries.
    let (app, opener) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("utf8 links");
    ta.step();

    let line0 = "┌──┤ https://ferrite.example/a ├──┐\r\n";
    let line1 = "日本語テスト https://ferrite.example/b café\r\n";
    let line2 = "\x1b]8;;日本語テスト\x1b\\badlink\x1b]8;;\x1b\\\r\n";
    feed_active(ta.app_mut(), line0.as_bytes());
    feed_active(ta.app_mut(), line1.as_bytes());
    feed_active(ta.app_mut(), line2.as_bytes());
    ta.step();

    let (link0, link1, link2) = ta.app_mut().tabs_mut()[0].session.with_shared(|sh| {
        let l0 = detect_row_urls(sh.term.view_row(0).cells(), 0);
        let l1 = detect_row_urls(sh.term.view_row(1).cells(), 1);
        let l2 = terminal::links::link_at(&sh.term, 2, 1);
        (l0, l1, l2)
    });
    assert_eq!(link0.len(), 1);
    assert_eq!(link0[0].uri, "https://ferrite.example/a");
    assert_eq!(link1.len(), 1);
    assert_eq!(link1[0].uri, "https://ferrite.example/b");
    assert_eq!(link2.as_ref().map(|l| l.uri.as_str()), Some("日本語テスト"));

    // validate_uri on multibyte non-ASCII URI and Unicode C1 control chars must return Err cleanly.
    assert!(validate_uri("日本語テスト").is_err());
    assert!(validate_uri("https://ferrite.example/\u{0085}ctrl").is_err());

    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    let url_pt = cell_center(ta.app(), 0, link0[0].start_col + 2);
    press_key_down(&mut ta, KEY_LEFTCTRL, ctrl);
    ta.move_to(url_pt.x, url_pt.y);
    assert_eq!(ta.pointer_shape(), PointerShape::Hand);
    ta.right_click_at(url_pt.x, url_pt.y);
    ta.dismiss_popup();

    // Ctrl-click on the multibyte non-ASCII OSC 8 link must be rejected cleanly with an error.
    let bad_pt = cell_center(ta.app(), 2, 2);
    ta.move_to(bad_pt.x, bad_pt.y);
    ta.send_event(UiEvent::PointerButton {
        pos: bad_pt,
        button: PointerButton::Primary,
        pressed: true,
        clicks: 1,
        modifiers: ctrl,
    });
    ta.send_event(UiEvent::PointerButton {
        pos: bad_pt,
        button: PointerButton::Primary,
        pressed: false,
        clicks: 1,
        modifiers: ctrl,
    });
    assert!(opener.take().is_empty());
    assert!(ta.app().last_error().is_some());
}

#[test]
fn multi_key_same_frame_tab_close_and_open_no_panic() {
    // MUST 2: Deliver two key events in a SINGLE frame to exercise the key loop in handle_terminal_keyboard.
    use fe_ui::{App, InputState, PaintList, Size, StateStore, ThemeContext, Ui};

    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::default()
    };
    let fonts = fe_ui::load_system_fonts();
    let theme_ctx = ThemeContext::new(Theme::new(ThemeId::CoreDark, Accent::Cobalt, 14), 1.0);
    let win_size = Size::new(800.0, 500.0);

    let run_frame = |app: &mut TerminalApp, state: &mut StateStore, input: &InputState| {
        let mut paint = PaintList::new();
        let mut widgets = Vec::new();
        let mut ui = Ui::new(
            win_size,
            &theme_ctx,
            input,
            state,
            &mut paint,
            &fonts,
            &mut widgets,
        );
        app.update(&mut ui);
        let _ = ui.finish_frame();
    };

    // Case A: 1 tab open -> [Ctrl+Shift+W, 'a'] in one frame closes cleanly without OOB.
    let (mut app1, _) = mock_app(TerminalConfig::default());
    let mut state1 = StateStore::new();
    let mut input1 = InputState::default();
    run_frame(&mut app1, &mut state1, &input1);
    input1.begin_frame();
    input1.apply_event(UiEvent::Key(KeyEvent {
        code: KEY_W,
        symbol: Some('W'),
        action: KeyAction::Pressed,
        modifiers: ctrl_shift,
        text: String::new(),
    }));
    input1.apply_event(UiEvent::Key(KeyEvent {
        code: KEY_A,
        symbol: Some('a'),
        action: KeyAction::Pressed,
        modifiers: Modifiers::default(),
        text: String::from("a"),
    }));
    run_frame(&mut app1, &mut state1, &input1);
    assert_eq!(app1.tab_count(), 0);

    // Case B: 2 tabs open, active = 1 -> [Ctrl+Shift+W, 'a'] in one frame routes 'a' to remaining tab 0.
    let (mut app2, _) = mock_app(TerminalConfig::default());
    let mut state2 = StateStore::new();
    let mut input2 = InputState::default();
    run_frame(&mut app2, &mut state2, &input2);
    input2.begin_frame();
    input2.apply_event(UiEvent::Key(KeyEvent {
        code: KEY_T,
        symbol: Some('T'),
        action: KeyAction::Pressed,
        modifiers: ctrl_shift,
        text: String::new(),
    }));
    run_frame(&mut app2, &mut state2, &input2);
    assert_eq!(app2.tab_count(), 2);
    assert_eq!(app2.active_tab_index(), 1);
    input2.begin_frame();
    input2.apply_event(UiEvent::Key(KeyEvent {
        code: KEY_W,
        symbol: Some('W'),
        action: KeyAction::Pressed,
        modifiers: ctrl_shift,
        text: String::new(),
    }));
    input2.apply_event(UiEvent::Key(KeyEvent {
        code: KEY_A,
        symbol: Some('a'),
        action: KeyAction::Pressed,
        modifiers: Modifiers::default(),
        text: String::from("a"),
    }));
    run_frame(&mut app2, &mut state2, &input2);
    assert_eq!(app2.tab_count(), 1);
    assert_eq!(app2.active_tab_index(), 0);
    assert_eq!(app2.tabs()[0].session.as_mock().unwrap().written, b"a");

    // Case C: 1 tab open -> [Ctrl+Shift+T, 'a'] in one frame routes 'a' to newly opened tab 1.
    let (mut app3, _) = mock_app(TerminalConfig::default());
    let mut state3 = StateStore::new();
    let mut input3 = InputState::default();
    run_frame(&mut app3, &mut state3, &input3);
    input3.begin_frame();
    input3.apply_event(UiEvent::Key(KeyEvent {
        code: KEY_T,
        symbol: Some('T'),
        action: KeyAction::Pressed,
        modifiers: ctrl_shift,
        text: String::new(),
    }));
    input3.apply_event(UiEvent::Key(KeyEvent {
        code: KEY_A,
        symbol: Some('a'),
        action: KeyAction::Pressed,
        modifiers: Modifiers::default(),
        text: String::from("a"),
    }));
    run_frame(&mut app3, &mut state3, &input3);
    assert_eq!(app3.tab_count(), 2);
    assert_eq!(app3.active_tab_index(), 1);
    assert!(app3.tabs()[0].session.as_mock().unwrap().written.is_empty());
    assert_eq!(app3.tabs()[1].session.as_mock().unwrap().written, b"a");
}

#[test]
fn closing_earlier_inactive_tab_keeps_active_tab_selected() {
    // MUST 3: 3 tabs open, active = 2, close tab 0 -> original tab 2 stays active at index 1.
    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::default()
    };
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("3-tab app");
    ta.step();
    feed_active(ta.app_mut(), b"\x1b]2;TabZero\x07zero\r\n");
    ta.press_key(KEY_T, ctrl_shift);
    feed_active(ta.app_mut(), b"\x1b]2;TabOne\x07one\r\n");
    ta.press_key(KEY_T, ctrl_shift);
    feed_active(ta.app_mut(), b"\x1b]2;TabTwo\x07two\r\n");
    ta.step();

    assert_eq!(ta.app().tab_count(), 3);
    assert_eq!(ta.app().active_tab_index(), 2);
    let kept_id = ta.app().tabs()[2].id;
    assert_eq!(ta.app().tabs()[2].display_title(), "TabTwo");

    // Click the close button of tab 0 ("Close TabZero").
    let close0 = ta
        .find_by_label("Close TabZero")
        .expect("Close TabZero button")
        .center();
    ta.click_at(close0.x, close0.y);

    assert_eq!(ta.app().tab_count(), 2);
    assert_eq!(ta.app().active_tab_index(), 1);
    assert_eq!(ta.app().tabs()[1].id, kept_id);
    assert_eq!(ta.app().tabs()[1].display_title(), "TabTwo");
}

#[test]
fn pty_drop_reaps_child_without_zombie_and_large_paste_is_nonblocking() {
    // MUST 4a: Dropping a PtySession whose child delays briefly on SIGHUP reaps it without zombies.
    let cfg = SessionConfig {
        rows: 24,
        cols: 80,
        cell_pixels: (8, 16),
        scrollback_lines: 500,
        allow_clipboard_write: false,
        cursor_shape: CursorShape::Block,
        cursor_blink: true,
        command: Some(vec![
            String::from("/bin/sh"),
            String::from("-c"),
            String::from("trap 'sleep 0.03; exit 0' HUP; sleep 10"),
        ]),
        working_directory: None,
    };
    let session = PtySession::spawn(&cfg, None).expect("spawn trapping child");
    let pid = session.child_pid();
    fe_ulib::thread::sleep(Duration::from_millis(50));
    let t0 = Instant::now();
    drop(session);
    let drop_elapsed = t0.elapsed();
    assert!(
        drop_elapsed < Duration::from_secs(2),
        "PtySession::drop took too long: {drop_elapsed:?}"
    );
    let proc_stat = format!("/proc/{pid}/stat");
    if let Ok(stat_txt) = std::fs::read_to_string(&proc_stat) {
        assert!(
            !stat_txt.contains(") Z "),
            "child {pid} leaked as zombie: {stat_txt}"
        );
    }

    // MUST 4b: Pasting 32 KiB into a non-reading sleep child must never block the UI thread.
    let cfg_sleep = SessionConfig {
        command: Some(vec![
            String::from("/bin/sh"),
            String::from("-c"),
            String::from("sleep 5"),
        ]),
        ..cfg
    };
    let mut sess_sleep = PtySession::spawn(&cfg_sleep, None).expect("spawn sleep child");
    let big_paste = vec![b'x'; 32 * 1024];
    let t_write = Instant::now();
    sess_sleep.write_input(&big_paste);
    let write_elapsed = t_write.elapsed();
    assert!(
        write_elapsed < Duration::from_millis(200),
        "write_input blocked UI thread for {write_elapsed:?}"
    );
    drop(sess_sleep);
}

#[test]
fn preferences_live_toggle_cursor_blink_and_osc52_on_open_tab() {
    // MUST 5: Start with cursor_blink=false and allow_clipboard_write=false, toggle both ON in Preferences.
    let cfg = TerminalConfig {
        cursor_blink: false,
        allow_clipboard_write: false,
        ..TerminalConfig::default()
    };
    let (app, _) = mock_app(cfg);
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("prefs app");
    ta.step();

    // Initially OSC 52 is blocked and cursor does not blink.
    feed_active(ta.app_mut(), b"\x1b]52;c;YmxvY2tlZA==\x07");
    ta.advance_time(Duration::from_millis(700));
    assert!(
        ta.app().cursor_blink_visible(),
        "cursor must stay steady when disabled"
    );
    assert_eq!(ta.app().last_clipboard_text(), "");

    // Open Preferences via Ctrl+, and toggle both ON.
    ta.press_key(
        fe_abi::input::KEY_COMMA,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    assert!(ta.app().is_settings_open());

    click_any_label(&mut ta, "Blinking cursor").expect("toggle blinking cursor");
    click_any_label(&mut ta, "Allow programs to write clipboard (OSC 52)").expect("toggle OSC 52");
    click_any_label(&mut ta, "Close").expect("close preferences");
    assert!(!ta.app().is_settings_open());
    assert!(ta.app().config().cursor_blink);
    assert!(ta.app().config().allow_clipboard_write);

    // Cursor blink must engage on the already-open tab after >530ms.
    ta.advance_time(Duration::from_millis(600));
    assert!(
        !ta.app().cursor_blink_visible(),
        "cursor blink must engage after enabling in Preferences"
    );

    // OSC 52 on the already-open tab must now update clipboard ("hello" = aGVsbG8=).
    feed_active(ta.app_mut(), b"\x1b]52;c;aGVsbG8=\x07");
    ta.step();
    assert_eq!(ta.app().last_clipboard_text(), "hello");
}

#[test]
fn search_updates_on_clear_and_resize_and_preserves_manual_scroll_on_output() {
    // MUST 6: Search invalidates on clear & resize, and never yanks scrollback on new output.
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("search app");
    ta.step();

    for i in 0..80 {
        let line = format!("row-{i:03} NEEDLE_TOKEN padding text here\r\n");
        feed_active(ta.app_mut(), line.as_bytes());
    }
    ta.step();

    ta.press_key(
        KEY_F,
        Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        },
    );
    ta.type_text("NEEDLE_TOKEN");
    ta.step();
    assert_eq!(ta.app().search_match_count(), 80);

    // Manually scroll up into history away from active_match.
    ta.app_mut().tabs_mut()[0]
        .session
        .with_shared(|sh| sh.term.scroll_view(25));
    let scrolled_offset = ta.app_mut().tabs_mut()[0]
        .session
        .with_shared(|sh| sh.term.view_offset());
    assert!(scrolled_offset >= 20);

    // Live output arrives: match count increases, but manual scroll offset is NOT snapped back!
    feed_active(ta.app_mut(), b"extra live NEEDLE_TOKEN line\r\n");
    ta.step();
    assert_eq!(ta.app().search_match_count(), 81);
    let offset_after_output = ta.app_mut().tabs_mut()[0]
        .session
        .with_shared(|sh| sh.term.view_offset());
    assert!(
        offset_after_output >= scrolled_offset,
        "manual scrollback offset ({scrolled_offset}) was yanked to {offset_after_output} on live output"
    );

    // Resize reflow updates match coordinates cleanly without panics.
    ta.resize(640.0, 400.0).expect("resize");
    ta.step();
    assert_eq!(ta.app().search_match_count(), 81);

    // Focus terminal viewport while search stays open, then Ctrl+Shift+K clears matches immediately.
    let vp = ta.app().last_viewport_rect();
    ta.click_at(vp.x + 20.0, vp.y + 20.0);
    ta.press_key(
        fe_abi::input::KEY_K,
        Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert_eq!(ta.app().search_match_count(), 0);
}

#[test]
fn block_selection_and_scrollbar_thumb_drag_and_horizontal_wheel() {
    // SHOULD 3 & SHOULD 5: Alt+drag block selection, scrollbar thumb drag, and horizontal wheel ignored.
    let (app, _) = mock_app(TerminalConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("block+scroll app");
    ta.step();

    for i in 0..80 {
        let line = format!("COL1_{i:02} COL2_{i:02} COL3_{i:02}\r\n");
        feed_active(ta.app_mut(), line.as_bytes());
    }
    ta.step();

    // Pure horizontal wheel scroll must NOT change vertical scrollback offset.
    let vp = ta.app().last_viewport_rect();
    ta.move_to(vp.x + 40.0, vp.y + 40.0);
    ta.scroll(24.0, 0.0);
    let offset_after_horiz = ta.app_mut().tabs_mut()[0]
        .session
        .with_shared(|sh| sh.term.view_offset());
    assert_eq!(
        offset_after_horiz, 0,
        "horizontal scroll must not move vertical scrollback"
    );

    // Drag the scrollbar thumb upward to scroll into history.
    let sb = ta.find_by_label("Scrollback").expect("scrollbar widget");
    let sb_x = sb.center().x;
    let sb_bottom = sb.rect.bottom() - 10.0;
    let sb_top = sb.rect.y + 10.0;
    ta.drag(Point::new(sb_x, sb_bottom), Point::new(sb_x, sb_top));
    let offset_after_drag = ta.app_mut().tabs_mut()[0]
        .session
        .with_shared(|sh| sh.term.view_offset());
    assert!(
        offset_after_drag > 0,
        "dragging scrollbar thumb upward must scroll into history"
    );

    // Alt+drag rectangular block selection selects only columns 0..=3 across 3 rows.
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    let start_pt = cell_center(ta.app(), 0, 0);
    let end_pt = cell_center(ta.app(), 2, 3);
    ta.send_event(UiEvent::PointerButton {
        pos: start_pt,
        button: PointerButton::Primary,
        pressed: true,
        clicks: 1,
        modifiers: alt,
    });
    ta.send_event(UiEvent::PointerMove { pos: end_pt });
    ta.send_event(UiEvent::PointerButton {
        pos: end_pt,
        button: PointerButton::Primary,
        pressed: false,
        clicks: 1,
        modifiers: alt,
    });
    let block_txt = ta.app_mut().tabs_mut()[0]
        .session
        .with_shared(|sh| sh.term.selection_text())
        .unwrap_or_default();
    let lines: Vec<&str> = block_txt.lines().collect();
    assert_eq!(
        lines.len(),
        3,
        "block selection should span 3 rows: {block_txt:?}"
    );
    for l in &lines {
        assert_eq!(
            *l, "COL1",
            "each block-selected row should only include columns 0..=3: {lines:?}"
        );
    }
}
