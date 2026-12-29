//! End-to-end tests for `user/viewer` covering all 6 formats, animated GIFs,
//! zoom/pan/rotate/flip, folder preloading, thumbnails, fullscreen, slideshow,
//! info panel, Trash deletion, wallpaper setting, Save As, damaged files, and
//! Core Light / Core Dark / 1024x600 / 1.5x visual screenshots.

use fe_abi::input::{
    KEY_1, KEY_DELETE, KEY_F, KEY_F11, KEY_H, KEY_I, KEY_R, KEY_RIGHT, KEY_S, KEY_V,
};
use fe_image::{Format, Image, JpegOptions, PngCompression, Subsampling};
use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::testing::{TestApp, TestConfig};
use fe_ui::{Modifiers, WindowCommand};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use viewer::config::ViewerConfig;
use viewer::ops::{Orientation, ZoomMode, apply_orientation, zoom_at_pointer};
use viewer::{LaunchArgs, ViewerApp};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
    pics: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ferrite_viewer_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let home = root.join("home");
        let pics = root.join("pics");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&pics).unwrap();
        Self { root, home, pics }
    }

    fn make_app(&self, cfg: ViewerConfig, launch: LaunchArgs) -> ViewerApp {
        ViewerApp::new(cfg, launch, Some(self.home.to_string_lossy().into_owned()))
    }

    fn wait_idle(ta: &mut TestApp<ViewerApp>, timeout: Duration) {
        let start = Instant::now();
        while start.elapsed() < timeout {
            ta.step();
            if !ta.app().has_pending_work() {
                ta.step();
                return;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        panic!("viewer decode worker did not finish in {:?}", timeout);
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn gradient_image(w: u32, h: u32, transparent_corner: bool) -> Image {
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            if transparent_corner && x < w / 3 && y < h / 3 {
                pixels.push(fe_image::premultiply(40, 180, 140, 128));
            } else {
                let r = ((x * 255) / w.max(1)) as u8;
                let g = ((y * 255) / h.max(1)) as u8;
                let b = (((x + y) * 127) / (w + h).max(1)) as u8;
                pixels.push(fe_image::premultiply(r, g, b, 255));
            }
        }
    }
    Image::from_pixels(w, h, pixels).unwrap()
}

/// Minimal valid 2-frame animated GIF89a (2x2 pixels, frame 1 red, frame 2 green, 50ms delay).
fn make_two_frame_gif() -> Vec<u8> {
    let mut out = Vec::new();
    // Header + Logical Screen Descriptor (2x2, GCT size=2 colors -> flag 0x80)
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.push(0x80); // Global color table flag, 2 entries
    out.push(0x00); // bg index
    out.push(0x00); // aspect
    // Global Color Table: index 0 = red, index 1 = green
    out.extend_from_slice(&[220, 40, 40, 40, 200, 80]);
    // NETSCAPE2.0 looping extension
    out.extend_from_slice(&[
        0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0', 0x03,
        0x01, 0x00, 0x00, 0x00,
    ]);
    // Frame 1: delay 5 (50ms), all index 0
    out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 0x05, 0x00, 0x00, 0x00]);
    out.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0]);
    // LZW min code size = 2; codes: Clear(4,3b), 0(3b), 0(3b), 6=[0,0](3b), EOI(5,4b) = 0x5C04
    out.extend_from_slice(&[0x02, 0x02, 0x04, 0x5C, 0x00]);
    // Frame 2: delay 5 (50ms), all index 1
    out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 0x05, 0x00, 0x00, 0x00]);
    out.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0]);
    // Codes: Clear(4,3b), 1(3b), 1(3b), 6=[1,1](3b), EOI(5,4b) = 0x5C4C
    out.extend_from_slice(&[0x02, 0x02, 0x4C, 0x5C, 0x00]);
    out.push(0x3B); // Trailer
    out
}

fn make_ppm_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            out.push(((x * 255) / w.max(1)) as u8);
            out.push(((y * 255) / h.max(1)) as u8);
            out.push(140);
        }
    }
    out
}

#[test]
fn opens_all_six_formats_and_animates_gif_with_preloading() {
    let sb = Sandbox::new("six_formats");
    let img = gradient_image(96, 64, true);

    let p_png = sb.pics.join("01_sample.png");
    let p_jpg = sb.pics.join("02_sample.jpg");
    let p_gif = sb.pics.join("03_anim.gif");
    let p_bmp = sb.pics.join("04_sample.bmp");
    let p_qoi = sb.pics.join("05_sample.qoi");
    let p_ppm = sb.pics.join("06_sample.ppm");

    fs::write(
        &p_png,
        fe_image::encode_png(&img, PngCompression::Fast).unwrap(),
    )
    .unwrap();
    fs::write(
        &p_jpg,
        fe_image::encode_jpeg(
            &img,
            &JpegOptions {
                quality: 88,
                subsampling: Subsampling::Auto,
            },
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(&p_gif, make_two_frame_gif()).unwrap();
    fs::write(&p_bmp, fe_image::encode_bmp(&img).unwrap()).unwrap();
    fs::write(&p_qoi, fe_image::encode_qoi(&img).unwrap()).unwrap();
    fs::write(&p_ppm, make_ppm_bytes(48, 36)).unwrap();

    let app = sb.make_app(
        ViewerConfig::default(),
        LaunchArgs {
            initial_path: Some(p_png.to_string_lossy().into_owned()),
            ..LaunchArgs::default()
        },
    );
    let mut ta = TestApp::new(app, TestConfig::new(1120.0, 700.0)).expect("TestApp");
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));

    assert_eq!(ta.app().folder_len(), 6);
    assert_eq!(ta.app().active_media().unwrap().format, Format::Png);
    assert!(!ta.app().active_media().unwrap().opaque);
    // Neighbor preloading populated at least 2 images and thumbnails.
    assert!(ta.app().cached_image_count() >= 2);
    assert!(ta.app().cached_thumb_count() >= 2);

    // Step through JPEG, animated GIF, BMP, QOI, PPM via Right arrow key.
    let expected = [
        Format::Jpeg,
        Format::Gif,
        Format::Bmp,
        Format::Qoi,
        Format::Pnm,
    ];
    for fmt in expected {
        ta.press_key(KEY_RIGHT, Modifiers::NONE);
        Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
        let media = ta.app().active_media().expect("decoded media");
        assert_eq!(media.format, fmt);
        if fmt == Format::Gif {
            assert_eq!(media.frames.len(), 2);
            assert_eq!(ta.app().anim_frame(), 0);
            ta.advance_time(Duration::from_millis(80));
            ta.step();
            assert_eq!(ta.app().anim_frame(), 1);
        }
    }
}

#[test]
fn zoom_pan_rotate_flip_fullscreen_slideshow_trash_wallpaper_and_save_as() {
    let sb = Sandbox::new("actions");
    let img_a = gradient_image(320, 200, true);
    let img_b = gradient_image(180, 180, false);
    let path_a = sb.pics.join("alpha.png");
    let path_b = sb.pics.join("beta.qoi");
    fs::write(&path_a, fe_image::encode(&img_a, Format::Png).unwrap()).unwrap();
    fs::write(&path_b, fe_image::encode(&img_b, Format::Qoi).unwrap()).unwrap();

    // Verify pointer-centered zoom math preserves anchor point.
    let (nz, nx, ny) = zoom_at_pointer(1.0, 2.0, 0.0, 0.0, 600.0, 400.0, 500.0, 350.0);
    assert!((nz - 2.0).abs() < 1e-5);
    assert!((nx - (-100.0)).abs() < 1e-4);
    assert!((ny - (-50.0)).abs() < 1e-4);

    // Verify lossless orientation math.
    let mut orient = Orientation::identity();
    orient.rotate_cw();
    assert_eq!(orient.dimensions(320, 200), (200, 320));
    let rot_img = apply_orientation(&img_a, orient);
    assert_eq!((rot_img.width, rot_img.height), (200, 320));

    let app = sb.make_app(
        ViewerConfig::default(),
        LaunchArgs {
            initial_path: Some(path_a.to_string_lossy().into_owned()),
            ..LaunchArgs::default()
        },
    );
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("TestApp");
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));

    // Actual size (1) then Fit (F).
    ta.press_key(KEY_1, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().zoom_mode(), ZoomMode::ActualSize);
    assert!((ta.app().zoom() - 1.0).abs() < 1e-4);

    ta.press_key(KEY_F, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().zoom_mode(), ZoomMode::Fit);

    // Rotate CW (R), Flip H (H), Flip V (V), Info panel (I).
    ta.press_key(KEY_R, Modifiers::NONE);
    ta.press_key(KEY_H, Modifiers::NONE);
    ta.press_key(KEY_V, Modifiers::NONE);
    ta.press_key(KEY_I, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().orientation().dimensions(320, 200), (200, 320));
    assert!(ta.app().orientation().flip_h);
    assert!(ta.app().orientation().flip_v);
    assert!(ta.app().show_info());

    // Save As QOI runs asynchronously on worker and applies orientation atomically.
    let out_qoi = sb.root.join("exported.qoi");
    ta.app_mut()
        .save_active_as(&out_qoi.to_string_lossy(), Format::Qoi)
        .expect("queue save as qoi");
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    let reloaded = fe_image::decode(&fs::read(&out_qoi).unwrap(), &fe_image::Limits::default())
        .expect("decode saved qoi");
    assert_eq!((reloaded.image.width, reloaded.image.height), (200, 320));

    // Set as wallpaper runs asynchronously on worker and updates ~/.config/appearance.conf.
    ta.app_mut()
        .apply_as_wallpaper()
        .expect("queue set wallpaper");
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    let conf_path = sb.home.join(".config/appearance.conf");
    let conf_txt = fs::read_to_string(&conf_path).unwrap();
    assert!(conf_txt.contains(&format!("wallpaper = {}", path_a.to_string_lossy())));

    // Fullscreen (F11) toggles state and emits StateRequest::Fullscreen on the press frame.
    ta.send_event(fe_ui::UiEvent::Key(fe_ui::KeyEvent {
        code: KEY_F11,
        action: fe_ui::KeyAction::Pressed,
        modifiers: Modifiers::NONE,
        symbol: None,
        text: String::new(),
    }));
    assert!(ta.app().is_fullscreen());
    assert!(ta.last_commands().iter().any(|c| matches!(
        c,
        WindowCommand::SetState(fe_display::StateRequest::Fullscreen)
    )));
    ta.send_event(fe_ui::UiEvent::Key(fe_ui::KeyEvent {
        code: KEY_F11,
        action: fe_ui::KeyAction::Released,
        modifiers: Modifiers::NONE,
        symbol: None,
        text: String::new(),
    }));
    ta.press_key(KEY_F11, Modifiers::NONE);
    ta.step();
    assert!(!ta.app().is_fullscreen());

    // Slideshow advances automatically after configured interval.
    ta.press_key(KEY_S, Modifiers::NONE);
    ta.step();
    assert!(ta.app().is_slideshow());
    ta.advance_time(Duration::from_millis(4500));
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    assert_eq!(
        ta.app().active_path(),
        Some(path_b.to_string_lossy().as_ref())
    );

    // Delete to Trash runs asynchronously on the worker, moves beta.qoi into ~/.local/share/Trash/{files,info}, and switches back to alpha.png.
    ta.app_mut().trash_active().expect("enqueue move to trash");
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    assert!(sb.home.join(".local/share/Trash/files/beta.qoi").exists());
    assert!(!path_b.exists());
    assert!(
        sb.home
            .join(".local/share/Trash/info/beta.qoi.trashinfo")
            .exists()
    );
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    assert_eq!(
        ta.app().active_path(),
        Some(path_a.to_string_lossy().as_ref())
    );
}

#[test]
fn damaged_file_shows_clear_error_and_renders_screenshots() {
    let sb = Sandbox::new("damaged_and_shots");
    let good = sb.pics.join("landscape.png");
    let second = sb.pics.join("portrait.qoi");
    let damaged = sb.pics.join("broken.png");

    fs::write(
        &good,
        fe_image::encode(&gradient_image(480, 300, true), Format::Png).unwrap(),
    )
    .unwrap();
    fs::write(
        &second,
        fe_image::encode(&gradient_image(200, 320, false), Format::Qoi).unwrap(),
    )
    .unwrap();
    // Valid PNG signature followed by corrupt chunk payload.
    fs::write(&damaged, b"\x89PNG\r\n\x1a\nCORRUPT_CHUNKS_HERE").unwrap();

    // 1. Damaged file produces a plain-English error without panicking.
    let app_err = sb.make_app(
        ViewerConfig::default(),
        LaunchArgs {
            initial_path: Some(damaged.to_string_lossy().into_owned()),
            ..LaunchArgs::default()
        },
    );
    let mut ta_err = TestApp::new(app_err, TestConfig::new(1024.0, 600.0)).expect("TestApp");
    Sandbox::wait_idle(&mut ta_err, Duration::from_secs(5));
    let err = ta_err.app().load_error().expect("damaged error");
    assert!(err.contains("damaged") || err.contains("decoded"));

    let shot_dir = std::env::var("VIEWER_SHOT_DIR").ok();
    if let Some(ref d) = shot_dir {
        fs::create_dir_all(d).unwrap();
        let png = fe_image::encode_png(&ta_err.surface().to_image().unwrap(), PngCompression::Fast)
            .unwrap();
        fs::write(Path::new(d).join("viewer_error.png"), png).unwrap();
    }

    // 2. Screenshots in Core Light, Core Dark (1280x720 with info panel), and 1.5x scale (1024x600).
    for (name, theme_id, w, h, scale, show_info) in [
        (
            "viewer_light",
            ThemeId::CoreLight,
            1280.0,
            720.0,
            1.0f32,
            true,
        ),
        (
            "viewer_dark",
            ThemeId::CoreDark,
            1280.0,
            720.0,
            1.0f32,
            true,
        ),
        (
            "viewer_1024_scale15",
            ThemeId::CoreDark,
            1024.0,
            600.0,
            1.5f32,
            false,
        ),
    ] {
        let cfg = ViewerConfig {
            show_info,
            ..ViewerConfig::default()
        };
        let app = sb.make_app(
            cfg,
            LaunchArgs {
                initial_path: Some(good.to_string_lossy().into_owned()),
                ..LaunchArgs::default()
            },
        );
        let mut tcfg = TestConfig::new(w, h);
        tcfg.scale = scale;
        tcfg.theme = Theme::new(theme_id, Accent::default(), 13);
        let mut ta = TestApp::new(app, tcfg).expect("shot TestApp");
        Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
        let img = ta.surface().to_image().unwrap();
        assert!(img.width > 0 && img.height > 0);
        if let Some(ref d) = shot_dir {
            let png = fe_image::encode_png(&img, PngCompression::Fast).unwrap();
            fs::write(Path::new(d).join(format!("{name}.png")), png).unwrap();
        }
    }
}

#[test]
fn natural_sort_trash_collision_and_bounded_read() {
    let sb = Sandbox::new("regress");
    let img = gradient_image(16, 16, false);
    let png = fe_image::encode(&img, Format::Png).unwrap();
    for name in ["img10.png", "img2.png", "img1.png", "img20.png"] {
        fs::write(sb.root.join(name), &png).unwrap();
    }
    let listed = viewer::ops::list_folder_images(&sb.root.to_string_lossy());
    let names: Vec<&str> = listed.iter().map(|p| viewer::ops::basename(p)).collect();
    assert_eq!(
        names,
        vec!["img1.png", "img2.png", "img10.png", "img20.png"]
    );

    // Orphan file in Trash/files must not be overwritten by move_to_trash.
    let files_dir = sb.home.join(".local/share/Trash/files");
    fs::create_dir_all(&files_dir).unwrap();
    let orphan = files_dir.join("img1.png");
    fs::write(&orphan, b"KEEP_ORPHAN").unwrap();
    let moved = viewer::ops::move_to_trash(
        &sb.root.join("img1.png").to_string_lossy(),
        &sb.home.to_string_lossy(),
    )
    .expect("trash avoids orphan collision");
    assert_ne!(PathBuf::from(&moved), orphan);
    assert_eq!(fs::read(&orphan).unwrap(), b"KEEP_ORPHAN");

    // Bounded read rejects directories and files over limit.
    assert!(viewer::ops::read_bounded_file(&sb.root.to_string_lossy(), 1024).is_err());
    assert!(
        viewer::ops::read_bounded_file(&sb.root.join("img2.png").to_string_lossy(), 8).is_err()
    );
}

#[test]
fn async_trash_while_navigated_away_resyncs_index_and_slideshow_pauses_in_modal() {
    let sb = Sandbox::new("r3_trash_slide");
    let img = gradient_image(32, 24, false);
    let png = fe_image::encode(&img, Format::Png).unwrap();
    for name in ["1.png", "2.png", "3.png", "4.png"] {
        fs::write(sb.pics.join(name), &png).unwrap();
    }

    let first = sb.pics.join("1.png").to_string_lossy().into_owned();
    let cfg = ViewerConfig {
        slideshow_ms: 1000,
        ..ViewerConfig::default()
    };
    let launch = LaunchArgs {
        initial_path: Some(first),
        ..LaunchArgs::default()
    };
    let app = ViewerApp::new(cfg, launch, Some(sb.home.to_string_lossy().into_owned()));
    let tcfg = TestConfig::new(1024.0, 640.0);
    let mut ta = TestApp::new(app, tcfg).expect("TestApp");
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    assert_eq!(ta.app().folder_len(), 4);
    assert_eq!(ta.app().current_index(), Some(0));

    // Queue asynchronous trash of 1.png and 2.png while navigating immediately to 4.png (index 3).
    let p1 = sb.pics.join("1.png").to_string_lossy().into_owned();
    let p2 = sb.pics.join("2.png").to_string_lossy().into_owned();
    let p3 = sb.pics.join("3.png").to_string_lossy().into_owned();
    let p4 = sb.pics.join("4.png").to_string_lossy().into_owned();
    ta.app_mut().trash_path(p1);
    ta.app_mut().trash_path(p2);
    ta.app_mut().next_image();
    ta.app_mut().next_image();
    ta.app_mut().next_image();
    assert_eq!(ta.app().current_index(), Some(3));
    assert_eq!(ta.app().active_path(), Some(p4.as_str()));

    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    assert_eq!(ta.app().folder_len(), 2);
    // Index must resync to 4.png's new position (1) instead of staying stale at 3.
    assert_eq!(ta.app().current_index(), Some(1));

    // prev_image() must cleanly select 3.png without out-of-bounds panic.
    ta.app_mut().prev_image();
    Sandbox::wait_idle(&mut ta, Duration::from_secs(5));
    assert_eq!(ta.app().current_index(), Some(0));
    assert_eq!(ta.app().active_path(), Some(p3.as_str()));

    // Start slideshow, open ConfirmTrash modal with Delete key, and advance past slideshow interval.
    ta.app_mut().toggle_slideshow();
    assert!(ta.app().is_slideshow());
    ta.press_key(KEY_DELETE, Modifiers::NONE);
    ta.step();
    for _ in 0..8 {
        ta.advance_time(Duration::from_millis(250));
        ta.step();
    }
    // Slideshow must pause while ConfirmTrash modal is open (still showing 3.png).
    assert_eq!(ta.app().active_path(), Some(p3.as_str()));
    assert!(sb.pics.join("3.png").exists());
    assert!(sb.pics.join("4.png").exists());
}
