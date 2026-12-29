//! End-to-end and core integration tests for Ferrite `paint`.

use fe_abi::input::{KEY_B, KEY_C, KEY_EQUAL, KEY_M, KEY_P, KEY_V, KEY_X, KEY_Z};
use fe_image::Format;
use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::testing::{TestApp, TestConfig};
use fe_ui::{Modifiers, load_system_fonts};
use paint::{
    Anchor, DEFAULT_HISTORY_BUDGET, LaunchArgs, PaintApp, PaintConfig, PaintOptions, RectI,
    ShapeMode, Tool,
};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ferrite_paint_{tag}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&root);
        Self { root }
    }

    fn wait_idle(ta: &mut TestApp<PaintApp>, timeout: Duration) {
        let start = Instant::now();
        ta.step();
        while ta.app().is_busy() && start.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(5));
            ta.step();
        }
        // One final frame to drain outcomes.
        ta.step();
        assert!(!ta.app().is_busy(), "paint worker did not finish in time");
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn all_twelve_tools_dirty_rect_and_bounded_history() {
    let fonts = load_system_fonts();
    let cfg = PaintConfig {
        default_width: 400,
        default_height: 300,
        transparent_bg: true,
        ..PaintConfig::default()
    };
    let app = PaintApp::new(PaintOptions {
        config: cfg,
        config_path: None,
        launch: LaunchArgs::default(),
        history_budget: 96 * 1024, // 96 KiB budget to verify bounded eviction
        proxy: None,
    });
    let mut ta = TestApp::new(
        app,
        TestConfig::new(1120.0, 700.0).fonts(load_system_fonts()),
    )
    .expect("TestApp");
    ta.step();

    // 1. Pencil segment (dirty rect stays tiny).
    let r = ta
        .app_mut()
        .canvas_mut()
        .draw_pencil_segment(20, 20, 40, 20, 3, 0xFFFF_0000);
    assert!(
        r.w < 40 && r.h < 20,
        "pencil dirty rect should be compact: {r:?}"
    );
    let px = ta.app().canvas().sample_color(30, 20).unwrap();
    assert_eq!((px.r, px.g, px.b, px.a), (255, 0, 0, 255));

    // Verify ViewportCache partial update only touches mapped dirty sub-rect (far less than full viewport).
    ta.step();
    let updated_small = ta.app().last_viewport_updated_pixels();
    assert!(
        updated_small > 0 && updated_small < 10_000,
        "partial stroke updated too many viewport pixels: {updated_small}"
    );

    // 2. Soft-edge brush produces smooth alpha falloff at edges.
    ta.app_mut()
        .canvas_mut()
        .draw_brush_segment(80.0, 60.0, 120.0, 60.0, 20, 0.8, 0xFF00_80FF);
    let center = ta.app().canvas().sample_color(100, 60).unwrap();
    let edge = ta.app().canvas().sample_color(100, 68).unwrap();
    assert!(center.a > 240 && edge.a > 0 && edge.a < center.a);

    // 3. Eraser clears alpha back to transparent.
    ta.app_mut().canvas_mut().draw_eraser_segment(
        100.0,
        60.0,
        100.0,
        60.0,
        12,
        0.0,
        true,
        0xFFFF_FFFF,
    );
    let erased = ta.app().canvas().sample_color(100, 60).unwrap();
    assert_eq!(erased.a, 0);

    // 4. Line, Rectangle, RoundedRect, Ellipse, Polygon.
    ta.app_mut()
        .canvas_mut()
        .draw_line(10, 100, 110, 100, 4, 0xFF0B_7358);
    assert!(ta.app().canvas().sample_color(60, 100).unwrap().a > 200);

    ta.app_mut().canvas_mut().draw_rect(
        RectI::new(140, 20, 60, 50),
        3,
        Some(0xFF1E_5FA8),
        Some(0xFF79_C0FF),
    );
    assert_eq!(ta.app().canvas().sample_color(170, 45).unwrap().b, 255);

    ta.app_mut().canvas_mut().draw_rounded_rect(
        RectI::new(220, 20, 70, 50),
        14,
        3,
        Some(0xFF7A_3E9D),
        Some(0xFFF7_78BA),
    );
    // Corner pixel (220, 20) should stay transparent because of corner radius 14.
    assert_eq!(ta.app().canvas().sample_color(220, 20).unwrap().a, 0);
    assert!(ta.app().canvas().sample_color(255, 45).unwrap().a > 240);

    ta.app_mut().canvas_mut().draw_ellipse(
        RectI::new(220, 90, 80, 60),
        3,
        Some(0xFFC6_2828),
        Some(0xFFFDE047),
    );
    assert!(ta.app().canvas().sample_color(260, 120).unwrap().a > 240);

    let poly = [(320, 40), (380, 70), (360, 140), (310, 120)];
    ta.app_mut()
        .canvas_mut()
        .draw_polygon(&poly, 2, Some(0xFF00_0000), Some(0xFF2E_A043));
    let p_in = ta.app().canvas().sample_color(345, 90).unwrap();
    assert_eq!((p_in.r, p_in.g, p_in.b), (0x2E, 0xA0, 0x43));

    // 5. Bucket fill with tolerance fills slightly varying interior shades.
    ta.app_mut()
        .canvas_mut()
        .draw_rect(RectI::new(20, 150, 50, 50), 1, None, Some(0xFF80_8080));
    ta.app_mut()
        .canvas_mut()
        .draw_rect(RectI::new(30, 160, 20, 20), 1, None, Some(0xFF88_8888));
    ta.app_mut()
        .canvas_mut()
        .bucket_fill(25, 155, 0xFFD9_7706, 16);
    assert_eq!(ta.app().canvas().sample_color(40, 170).unwrap().r, 0xD9);

    // 6. Text stamping via fe-font MaskTarget.
    ta.app_mut().set_primary_color(0xFF11_1827);
    ta.app_mut().set_text_size(24);
    ta.app_mut()
        .stamp_text_with_fonts(20, 220, "Ferrite", &fonts);
    let mut text_pixels = 0usize;
    for y in 218..255 {
        for x in 18..140 {
            if ta.app().canvas().sample_color(x, y).unwrap().a > 40 {
                text_pixels += 1;
            }
        }
    }
    assert!(
        text_pixels > 50,
        "text tool should render visible glyph pixels"
    );

    // 7. Selection: copy, move, paste, crop.
    ta.app_mut().set_selection(RectI::new(140, 20, 60, 50));
    assert!(ta.app_mut().copy_selection());
    ta.app_mut().move_selection_by(10, 10);
    ta.app_mut().commit_selection();
    assert!(ta.app_mut().paste_selection());
    ta.app_mut().commit_selection();
    // Pasted at (8, 8) should now contain the blue rectangle pixels.
    assert!(ta.app().canvas().sample_color(20, 20).unwrap().a > 200);

    // 8. Bounded-memory undo history evicts oldest patches cleanly under tight 96 KiB cap.
    for i in 0..45 {
        let x = 10 + (i % 15) * 20;
        let y = 10 + (i / 15) * 40;
        ta.app_mut()
            .canvas_mut()
            .draw_rect(RectI::new(x, y, 24, 24), 1, None, Some(0xFFAA_3344));
    }
    let stats = ta.app().canvas().history_stats();
    assert!(
        stats.bytes_used <= stats.budget_bytes,
        "history exceeded budget: {} > {}",
        stats.bytes_used,
        stats.budget_bytes
    );
    assert!(ta.app_mut().undo());
    assert!(ta.app_mut().redo());

    // 9. Crop to selection shrinks canvas cleanly and undo restores full size.
    ta.app_mut().set_selection(RectI::new(10, 10, 120, 90));
    assert!(ta.app_mut().crop_to_selection());
    assert_eq!(
        (ta.app().canvas().width(), ta.app().canvas().height()),
        (120, 90)
    );
    assert!(ta.app_mut().undo());
    assert_eq!(
        (ta.app().canvas().width(), ta.app().canvas().height()),
        (400, 300)
    );
}

#[test]
fn transforms_all_four_formats_and_config_roundtrip() {
    let sb = Sandbox::new("io");
    let cfg_path = sb.root.join("paint.conf");
    let mut cfg = PaintConfig {
        brush_size: 12,
        fill_tolerance: 24,
        ..PaintConfig::default()
    };
    cfg.record_recent_color(0xFF12_3456);
    cfg.save_to(&cfg_path.to_string_lossy())
        .expect("save config");
    let loaded_cfg = PaintConfig::load_from(&cfg_path.to_string_lossy());
    assert_eq!(loaded_cfg.brush_size, 12);
    assert_eq!(loaded_cfg.fill_tolerance, 24);
    assert_eq!(loaded_cfg.recent_colors, vec![0xFF12_3456]);

    let args = LaunchArgs::parse([
        "--width",
        "320",
        "--height",
        "240",
        "--transparent",
        "demo.png",
    ]);
    assert_eq!(args.width, Some(320));
    assert_eq!(args.height, Some(240));
    assert_eq!(args.transparent, Some(true));
    assert_eq!(args.initial_path.as_deref(), Some("demo.png"));

    let app = PaintApp::new(PaintOptions {
        config: PaintConfig {
            default_width: 120,
            default_height: 80,
            transparent_bg: true,
            ..PaintConfig::default()
        },
        config_path: Some(cfg_path.to_string_lossy().into_owned()),
        launch: LaunchArgs::default(),
        history_budget: DEFAULT_HISTORY_BUDGET,
        proxy: None,
    });
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("TestApp");
    ta.step();

    // Paint distinct top-left red block and leave bottom-right transparent.
    ta.app_mut()
        .canvas_mut()
        .draw_rect(RectI::new(0, 0, 30, 20), 1, None, Some(0xFFFF_2020));
    // Rotate CW: (120x80) -> (80x120), red block moves to top-right.
    ta.app_mut().rotate_cw();
    assert_eq!(
        (ta.app().canvas().width(), ta.app().canvas().height()),
        (80, 120)
    );
    assert_eq!(ta.app().canvas().sample_color(75, 5).unwrap().r, 255);

    // Rotate CCW restores (120x80).
    ta.app_mut().rotate_ccw();
    assert_eq!(
        (ta.app().canvas().width(), ta.app().canvas().height()),
        (120, 80)
    );
    assert_eq!(ta.app().canvas().sample_color(5, 5).unwrap().r, 255);

    // Flip H moves red block to top-right; Flip V moves it to bottom-right.
    ta.app_mut().flip_h();
    assert_eq!(ta.app().canvas().sample_color(115, 5).unwrap().r, 255);
    ta.app_mut().flip_v();
    assert_eq!(ta.app().canvas().sample_color(115, 75).unwrap().r, 255);

    // Invert flips red (255,32,32,255) -> cyan (0,223,223,255) while keeping transparent pixels at alpha 0.
    ta.app_mut().invert();
    let inv = ta.app().canvas().sample_color(115, 75).unwrap();
    assert_eq!((inv.r, inv.g, inv.b, inv.a), (0, 223, 223, 255));
    assert_eq!(ta.app().canvas().sample_color(5, 5).unwrap().a, 0);

    // Resize canvas centered to 160x100 keeps cyan pixel shifted by (+20, +10).
    ta.app_mut().resize_canvas(160, 100, Anchor::Center);
    assert_eq!(
        (ta.app().canvas().width(), ta.app().canvas().height()),
        (160, 100)
    );
    assert_eq!(ta.app().canvas().sample_color(135, 85).unwrap().g, 223);

    // Resize image bilinear to 80x50.
    ta.app_mut().resize_image(80, 50, true);
    assert_eq!(
        (ta.app().canvas().width(), ta.app().canvas().height()),
        (80, 50)
    );

    // Roundtrip all 4 writable formats asynchronously: PNG, JPEG, BMP, QOI.
    for (fname, fmt) in [
        ("out.png", Format::Png),
        ("out.qoi", Format::Qoi),
        ("out.bmp", Format::Bmp),
        ("out.jpg", Format::Jpeg),
    ] {
        let p = sb.root.join(fname);
        ta.app_mut()
            .save_as_async(p.to_string_lossy().into_owned(), fmt);
        Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
        assert!(p.exists(), "expected {fname} to be saved");
        assert!(
            !ta.app().is_dirty(),
            "dirty flag should clear after saving {fname}"
        );

        ta.app_mut()
            .open_path_async(p.to_string_lossy().into_owned());
        Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
        assert_eq!(
            (ta.app().canvas().width(), ta.app().canvas().height()),
            (80, 50)
        );
        if matches!(fmt, Format::Png | Format::Qoi) {
            assert_eq!(
                ta.app().canvas().sample_color(2, 2).unwrap().a,
                0,
                "{fname} must preserve transparent pixels"
            );
        }
    }

    // Opening a damaged file displays a clear plain-English error without panicking.
    let broken = sb.root.join("broken.png");
    fs::write(&broken, b"\x89PNG\r\n\x1a\nCORRUPT").unwrap();
    ta.app_mut()
        .open_path_async(broken.to_string_lossy().into_owned());
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    let (msg, is_err) = ta.app().notice_text().expect("error notice expected");
    assert!(
        is_err && (msg.contains("damaged") || msg.contains("unexpectedly")),
        "unexpected notice: {msg}"
    );
}

#[test]
fn ui_shortcuts_zoom_grid_and_screenshots() {
    let fonts = load_system_fonts();
    let build_scene = |app: &mut PaintApp| {
        // Draw a clean multi-tool showcase on a 640x400 canvas with transparent corners.
        app.canvas_mut().draw_rounded_rect(
            RectI::new(30, 30, 580, 340),
            24,
            3,
            Some(0xFF0B_7358),
            Some(0xFFF4_F7FA),
        );
        app.canvas_mut().draw_ellipse(
            RectI::new(70, 80, 150, 150),
            4,
            Some(0xFF1E_5FA8),
            Some(0xCC79_C0FF),
        );
        app.canvas_mut().draw_polygon(
            &[(270, 230), (350, 85), (430, 230)],
            4,
            Some(0xFFB4_532A),
            Some(0xCCFDE047),
        );
        app.canvas_mut()
            .draw_brush_segment(460.0, 110.0, 560.0, 210.0, 22, 0.75, 0xFF7A_3E9D);
        app.canvas_mut()
            .draw_line(70, 275, 560, 275, 4, 0xFF2E_A043);
        app.set_primary_color(0xFF11_1827);
        app.set_text_size(28);
        app.stamp_text_with_fonts(74, 294, "Ferrite Paint 1.0", &fonts);
        app.set_selection(RectI::new(450, 95, 125, 130));
    };

    let shot_dir = std::env::var("PAINT_SHOT_DIR").ok().map(PathBuf::from);
    if let Some(dir) = &shot_dir {
        let _ = fs::create_dir_all(dir);
    }

    // 1. Core Light @ 1280x720 + keyboard shortcut verification.
    let mut app = PaintApp::new(PaintOptions {
        config: PaintConfig {
            default_width: 640,
            default_height: 400,
            transparent_bg: true,
            ..PaintConfig::default()
        },
        config_path: None,
        launch: LaunchArgs::default(),
        history_budget: DEFAULT_HISTORY_BUDGET,
        proxy: None,
    });
    build_scene(&mut app);
    let mut ta = TestApp::new(
        app,
        TestConfig::new(1280.0, 720.0)
            .theme(Theme::new(ThemeId::CoreLight, Accent::Enamel, 14))
            .fonts(load_system_fonts()),
    )
    .expect("TestApp");
    ta.step();
    ta.step();

    // Test keyboard tool switching, color swap, copy/paste, zoom, undo/redo.
    ta.press_key(KEY_P, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().tool(), Tool::Pencil);
    ta.press_key(KEY_B, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().tool(), Tool::Brush);
    let p_before = ta.app().primary_color();
    let s_before = ta.app().secondary_color();
    ta.press_key(KEY_X, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().primary_color(), s_before);
    assert_eq!(ta.app().secondary_color(), p_before);
    ta.press_key(KEY_X, Modifiers::NONE);
    ta.step();

    ta.press_key(KEY_M, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().tool(), Tool::Select);
    ta.press_key(
        KEY_C,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    ta.press_key(
        KEY_V,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    ta.press_key(
        KEY_Z,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();

    // Re-set clean selection for light screenshot.
    ta.app_mut().set_selection(RectI::new(450, 95, 125, 130));
    ta.app_mut().set_shape_mode(ShapeMode::Both);
    ta.step();
    if let Some(dir) = &shot_dir {
        ta.save_png(
            dir.join("paint_light_1280.png")
                .to_str()
                .expect("utf8 path"),
        )
        .expect("save light png");
    }

    // 2. Zoom to 800% with pixel grid active.
    ta.app_mut().commit_selection();
    ta.app_mut().set_zoom(8.0);
    ta.step();
    assert!((ta.app().zoom() - 8.0).abs() < 0.01);
    assert!(ta.app().show_grid());
    ta.press_key(
        KEY_EQUAL,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert!((ta.app().zoom() - 16.0).abs() < 0.01);
    ta.app_mut().set_zoom(8.0);
    ta.step();
    if let Some(dir) = &shot_dir {
        ta.save_png(dir.join("paint_zoom_grid.png").to_str().expect("utf8 path"))
            .expect("save zoom grid png");
    }

    // 3. Core Dark @ 1280x720.
    let mut app_dark = PaintApp::new(PaintOptions {
        config: PaintConfig {
            default_width: 640,
            default_height: 400,
            transparent_bg: true,
            ..PaintConfig::default()
        },
        config_path: None,
        launch: LaunchArgs::default(),
        history_budget: DEFAULT_HISTORY_BUDGET,
        proxy: None,
    });
    build_scene(&mut app_dark);
    let mut ta_dark = TestApp::new(
        app_dark,
        TestConfig::new(1280.0, 720.0)
            .theme(Theme::new(ThemeId::CoreDark, Accent::Enamel, 14))
            .fonts(load_system_fonts()),
    )
    .expect("TestApp");
    ta_dark.step();
    ta_dark.step();
    if let Some(dir) = &shot_dir {
        ta_dark
            .save_png(dir.join("paint_dark_1280.png").to_str().expect("utf8 path"))
            .expect("save dark png");
    }

    // 4. Compact 1024x600 @ scale 1.5 in Core Dark.
    let mut app_small = PaintApp::new(PaintOptions {
        config: PaintConfig {
            default_width: 640,
            default_height: 400,
            transparent_bg: true,
            ..PaintConfig::default()
        },
        config_path: None,
        launch: LaunchArgs::default(),
        history_budget: DEFAULT_HISTORY_BUDGET,
        proxy: None,
    });
    build_scene(&mut app_small);
    let mut ta_small = TestApp::new(
        app_small,
        TestConfig::new(1024.0, 600.0)
            .scale(1.5)
            .theme(Theme::new(ThemeId::CoreDark, Accent::Enamel, 14))
            .fonts(fonts),
    )
    .expect("TestApp");
    ta_small.step();
    ta_small.step();
    if let Some(dir) = &shot_dir {
        ta_small
            .save_png(
                dir.join("paint_1024_scale15.png")
                    .to_str()
                    .expect("utf8 path"),
            )
            .expect("save 1024 scale15 png");
    }
}
