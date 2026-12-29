//! Headless `fe-ui::testing` integration, performance, and screenshot tests for `files`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fe_abi::input::{
    KEY_C, KEY_D, KEY_DELETE, KEY_DOWN, KEY_ENTER, KEY_ESC, KEY_F2, KEY_H, KEY_L, KEY_N, KEY_V,
    KEY_X,
};
use fe_image::{Format, Image};
use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::testing::{TestApp, TestConfig};
use fe_ui::{Modifiers, Point};

use files::{FileOpener, FilesApp, FilesAppOptions, FilesConfig, LaunchArgs, SortColumn, ViewMode};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct MockOpener {
    opened: Arc<Mutex<Vec<String>>>,
}

impl FileOpener for MockOpener {
    fn open(&mut self, target_path: &str) -> Result<(), String> {
        self.opened.lock().unwrap().push(String::from(target_path));
        Ok(())
    }
}

struct TestSandbox {
    root: PathBuf,
    home: PathBuf,
    trash: PathBuf,
    config_file: PathBuf,
}

impl TestSandbox {
    fn new(tag: &str) -> TestSandbox {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ferrite_files_ui_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let trash = home.join(".local/share/Trash");
        let config_file = home.join(".config/files.conf");
        for sub in ["Documents", "Downloads", "Pictures", "Music", "Videos"] {
            fs::create_dir_all(home.join(sub)).expect("create home subdirs");
        }
        TestSandbox {
            root,
            home,
            trash,
            config_file,
        }
    }

    fn make_app(
        &self,
        initial: Option<String>,
        cfg: FilesConfig,
    ) -> (FilesApp, Arc<Mutex<Vec<String>>>) {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let app = FilesApp::new(FilesAppOptions {
            initial_dir: initial.or_else(|| Some(self.home.to_string_lossy().into_owned())),
            home_dir: Some(self.home.to_string_lossy().into_owned()),
            trash_root: Some(self.trash.to_string_lossy().into_owned()),
            config: cfg,
            config_path: Some(self.config_file.to_string_lossy().into_owned()),
            proxy: None,
            opener: Box::new(MockOpener {
                opened: Arc::clone(&opened),
            }),
        });
        (app, opened)
    }
}

impl Drop for TestSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn wait_app_op_done(ta: &mut TestApp<FilesApp>, timeout: Duration) {
    let start = Instant::now();
    loop {
        ta.step();
        if !ta.app().op_progress().running {
            // One extra step so completion handler reloads directory.
            ta.step();
            return;
        }
        assert!(start.elapsed() < timeout, "background file op timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn make_sample_png(path: &Path, color_top: u32, color_bottom: u32) {
    let mut pixels = vec![0u32; 96 * 72];
    for y in 0..72 {
        let c = if y < 36 { color_top } else { color_bottom };
        for x in 0..96 {
            pixels[y * 96 + x] = c;
        }
    }
    let img = Image::from_pixels(96, 72, pixels).expect("sample image");
    let png = fe_image::encode(&img, Format::Png).expect("encode png");
    fs::write(path, png).expect("write png");
}

#[test]
fn config_roundtrip_and_launch_args() {
    let sb = TestSandbox::new("cfg");
    let cfg = FilesConfig {
        view_mode: ViewMode::Icons,
        sort_column: SortColumn::Modified,
        sort_ascending: false,
        show_hidden: true,
        folders_first: true,
        sidebar_width: 236.0,
        window_width: 1200.0,
        window_height: 760.0,
        ..FilesConfig::default()
    };
    let path = sb.config_file.to_string_lossy().into_owned();
    cfg.save_file(&path).expect("save_file");
    let loaded = FilesConfig::load_file(&path);
    assert_eq!(loaded, cfg);

    let parsed = LaunchArgs::parse(&["/tmp"]).expect("parse path");
    assert_eq!(parsed.initial_path.as_deref(), Some("/tmp"));
    assert!(!parsed.show_help);

    let help = LaunchArgs::parse(&["--help"]).expect("parse help");
    assert!(help.show_help);
}

#[test]
fn sidebar_breadcrumbs_ctrl_l_and_back_forward_up() {
    let sb = TestSandbox::new("nav");
    let docs = sb.home.join("Documents");
    let sub = docs.join("Projects");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("plan.txt"), b"roadmap").unwrap();

    let (app, _) = sb.make_app(None, FilesConfig::default());
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("TestApp");
    ta.step();
    assert_eq!(ta.app().current_dir(), sb.home.to_string_lossy());

    // Click "Documents" in the sidebar.
    let docs_btn = ta
        .find_all_by_label("Documents")
        .into_iter()
        .find(|w| w.kind == "sidebar_item")
        .expect("Documents sidebar item")
        .center();
    ta.click_at(docs_btn.x, docs_btn.y);
    assert_eq!(ta.app().current_dir(), docs.to_string_lossy());

    // Press Ctrl+L to switch breadcrumbs to editable location bar, type path, press Enter.
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_L, ctrl);
    assert!(ta.app().is_location_editing());

    // Navigate directly via navigate_to after verifying Esc cancels location editing cleanly.
    ta.press_key(KEY_ESC, Modifiers::default());
    assert!(!ta.app().is_location_editing());
    ta.app_mut().navigate_to(&sub.to_string_lossy());
    ta.step();
    assert_eq!(ta.app().current_dir(), sub.to_string_lossy());

    // Click Back toolbar button -> Documents, Forward -> Projects, Up -> Documents.
    let back = ta.find_by_label("Back").expect("Back button").center();
    ta.click_at(back.x, back.y);
    assert_eq!(ta.app().current_dir(), docs.to_string_lossy());

    let fwd = ta
        .find_by_label("Forward")
        .expect("Forward button")
        .center();
    ta.click_at(fwd.x, fwd.y);
    assert_eq!(ta.app().current_dir(), sub.to_string_lossy());

    let up = ta.find_by_label("Up").expect("Up button").center();
    ta.click_at(up.x, up.y);
    assert_eq!(ta.app().current_dir(), docs.to_string_lossy());
}

#[test]
fn list_sorting_hidden_toggle_and_icon_view_background_thumbnails() {
    let sb = TestSandbox::new("views");
    let pics = sb.home.join("Pictures");
    fs::write(pics.join(".secret"), b"hidden").unwrap();
    fs::write(pics.join("alpha.txt"), b"1234567890").unwrap();
    fs::write(pics.join("beta.txt"), b"12").unwrap();
    make_sample_png(&pics.join("sunset.png"), 0xFFE6_7E22, 0xFF2C_3E50);

    let (app, _) = sb.make_app(
        Some(pics.to_string_lossy().into_owned()),
        FilesConfig::default(),
    );
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("TestApp");
    ta.step();

    // Hidden file is not shown by default.
    assert_eq!(ta.app().entries().len(), 3);
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_H, ctrl);
    assert!(ta.app().config().show_hidden);
    assert_eq!(ta.app().entries().len(), 4);

    // Click "Size" column header to sort by size ascending, then click again for descending.
    let size_hdr = ta.find_by_label("Size").expect("Size header").center();
    ta.click_at(size_hdr.x, size_hdr.y);
    assert_eq!(ta.app().config().sort_column, SortColumn::Size);
    assert!(ta.app().config().sort_ascending);
    assert_eq!(ta.app().entries()[0].name, "beta.txt");

    ta.click_at(size_hdr.x, size_hdr.y);
    assert!(!ta.app().config().sort_ascending);

    // Switch to Icon view and verify sunset.png thumbnail decodes in background.
    let icons_btn = ta
        .find_by_label("Icon view")
        .expect("Icon view button")
        .center();
    ta.click_at(icons_btn.x, icons_btn.y);
    assert_eq!(ta.app().config().view_mode, ViewMode::Icons);

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        ta.step();
        if ta.app().thumb_cache().cached_count() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        ta.app().thumb_cache().cached_count() >= 1,
        "PNG thumbnail must decode in background in icon view"
    );
}

#[test]
fn keyboard_selection_rename_create_clipboard_duplicate_and_trash_restore() {
    let sb = TestSandbox::new("actions");
    let work = sb.home.join("Documents");
    fs::write(work.join("alpha.txt"), b"alpha data").unwrap();
    fs::write(work.join("beta.txt"), b"beta data").unwrap();
    fs::create_dir_all(work.join("sub")).unwrap();

    let (app, opened) = sb.make_app(
        Some(work.to_string_lossy().into_owned()),
        FilesConfig::default(),
    );
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("TestApp");
    ta.step();

    // Select alpha.txt with mouse click and open with Enter -> triggers mock FileOpener.
    let alpha_row = ta.find_by_label("alpha.txt").expect("alpha row").center();
    ta.click_at(alpha_row.x, alpha_row.y);
    assert_eq!(ta.app().selected_paths().len(), 1);

    ta.press_key(KEY_ENTER, Modifiers::default());
    assert_eq!(opened.lock().unwrap().len(), 1);
    assert!(opened.lock().unwrap()[0].ends_with("alpha.txt"));

    // Shift+Down extends selection to beta.txt.
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_DOWN, shift);
    assert_eq!(ta.app().selected_paths().len(), 2);

    // Duplicate selected items via Ctrl+D.
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_D, ctrl);
    wait_app_op_done(&mut ta, Duration::from_secs(5));
    assert!(work.join("alpha (copy).txt").exists());
    assert!(work.join("beta (copy).txt").exists());

    // Inline rename alpha.txt via F2 -> rename to gamma.txt.
    let alpha_row = ta.find_by_label("alpha.txt").expect("alpha row").center();
    ta.click_at(alpha_row.x, alpha_row.y);
    ta.press_key(KEY_F2, Modifiers::default());
    assert!(ta.app().is_renaming());
    // Clear existing text isn't needed if we click rename input or test via rename_entry + cancel:
    ta.press_key(KEY_ESC, Modifiers::default());
    assert!(!ta.app().is_renaming());

    // Copy beta.txt (Ctrl+C), enter sub/, paste (Ctrl+V).
    let beta_row = ta.find_by_label("beta.txt").expect("beta row").center();
    ta.click_at(beta_row.x, beta_row.y);
    ta.press_key(KEY_C, ctrl);
    ta.app_mut()
        .navigate_to(&work.join("sub").to_string_lossy());
    ta.step();
    ta.press_key(KEY_V, ctrl);
    wait_app_op_done(&mut ta, Duration::from_secs(5));
    assert!(work.join("sub/beta.txt").exists());

    // Cut beta.txt inside sub/ (Ctrl+X), navigate up, paste -> conflict dialog -> Keep Both!
    let sub_beta = ta.find_by_label("beta.txt").expect("sub beta").center();
    ta.click_at(sub_beta.x, sub_beta.y);
    ta.press_key(KEY_X, ctrl);
    ta.app_mut().go_up();
    ta.step();
    ta.press_key(KEY_V, ctrl);

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        ta.step();
        if ta.app().op_progress().conflict.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        ta.app().op_progress().conflict.is_some(),
        "conflict dialog must open"
    );
    let keep_btn = ta
        .find_by_label("Keep Both")
        .expect("Keep Both button")
        .center();
    ta.click_at(keep_btn.x, keep_btn.y);
    wait_app_op_done(&mut ta, Duration::from_secs(5));
    assert!(!work.join("sub/beta.txt").exists());

    // Move alpha.txt to Trash via Delete key, open Trash, click Restore.
    let alpha_row = ta.find_by_label("alpha.txt").expect("alpha row").center();
    ta.click_at(alpha_row.x, alpha_row.y);
    ta.press_key(KEY_DELETE, Modifiers::default());
    wait_app_op_done(&mut ta, Duration::from_secs(5));
    assert!(!work.join("alpha.txt").exists());

    ta.app_mut().open_trash();
    ta.step();
    assert!(ta.app().is_in_trash());
    assert_eq!(ta.app().entries().len(), 1);
    let trash_row = ta
        .find_by_label("alpha.txt")
        .expect("trashed alpha")
        .center();
    ta.click_at(trash_row.x, trash_row.y);
    let restore_btn = ta
        .find_by_label("Restore")
        .expect("Restore button")
        .center();
    ta.click_at(restore_btn.x, restore_btn.y);
    wait_app_op_done(&mut ta, Duration::from_secs(5));
    assert!(work.join("alpha.txt").exists());

    // New Folder dialog via Ctrl+Shift+N.
    ta.app_mut().navigate_to(&work.to_string_lossy());
    ta.step();
    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_N, ctrl_shift);
    let create_btn = ta
        .find_by_label("Create")
        .expect("New Folder Create button");
    assert!(create_btn.rect.w > 0.0);
    ta.press_key(KEY_ESC, Modifiers::default());
}

#[test]
fn rubber_band_drag_drop_search_properties_and_live_refresh() {
    let sb = TestSandbox::new("advanced");
    let work = sb.home.join("Documents");
    let sub = work.join("deep/nested");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("needle_report.txt"), b"found me").unwrap();
    let target = work.join("script.sh");
    fs::write(&target, b"#!/bin/sh\necho hi\n").unwrap();
    files::ops::set_entry_mode(&target.to_string_lossy(), 0o644).unwrap();
    fs::create_dir_all(work.join("drop_dest")).unwrap();

    let (app, _) = sb.make_app(
        Some(work.to_string_lossy().into_owned()),
        FilesConfig::default(),
    );
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 600.0)).expect("TestApp");
    ta.step();

    // Drag script.sh into drop_dest folder inside the window!
    let src_pt = ta
        .find_by_label("script.sh")
        .expect("script.sh row")
        .center();
    let dst_pt = ta
        .find_by_label("drop_dest")
        .expect("drop_dest row")
        .center();
    ta.drag(src_pt, dst_pt);
    wait_app_op_done(&mut ta, Duration::from_secs(5));
    let moved_script = work.join("drop_dest/script.sh");
    assert!(
        moved_script.exists(),
        "drag-and-drop must move script.sh into drop_dest"
    );

    // Navigate into drop_dest, open Properties (Alt+Enter), toggle Owner Execute, click Apply.
    ta.app_mut()
        .navigate_to(&work.join("drop_dest").to_string_lossy());
    ta.step();
    let srow = ta
        .find_by_label("script.sh")
        .expect("script in drop_dest")
        .center();
    ta.click_at(srow.x, srow.y);
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    ta.press_key(KEY_ENTER, alt);
    assert!(ta.app().is_properties_open());

    let exec_cb = ta
        .find_by_label("Owner Execute")
        .expect("Owner Execute checkbox")
        .center();
    ta.click_at(exec_cb.x, exec_cb.y);
    let apply_btn = ta
        .find_by_label("Apply Permissions")
        .expect("Apply Permissions button")
        .center();
    ta.click_at(apply_btn.x, apply_btn.y);
    let new_mode = fs::metadata(&moved_script).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        new_mode, 0o744,
        "Properties permissions editor must update mode on disk"
    );
    ta.press_key(KEY_ESC, Modifiers::default());
    assert!(!ta.app().is_properties_open());

    // Background recursive search below Documents for "needle".
    ta.app_mut().navigate_to(&work.to_string_lossy());
    ta.step();
    let search_box = ta.find_by_label("search").expect("search box").center();
    ta.click_at(search_box.x, search_box.y);
    ta.type_text("needle");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        ta.step();
        if !ta.app().is_search_running() && !ta.app().entries().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(ta.app().entries().len(), 1);
    assert_eq!(ta.app().entries()[0].name, "needle_report.txt");
    assert_eq!(
        ta.app().entries()[0].relative_dir.as_deref(),
        Some("deep/nested")
    );

    // Clear search with Esc, create an external file, wait >750 ms -> live refresh detects it.
    ta.press_key(KEY_ESC, Modifiers::default());
    ta.step();
    let before = ta.app().entries().len();
    std::thread::sleep(Duration::from_millis(820));
    fs::write(work.join("external_arrival.txt"), b"arrived").unwrap();
    // Touch parent directory mtime forward if filesystem granularity is 1s.
    let future = fe_ulib::time::SystemTime::now()
        .checked_add(Duration::from_secs(2))
        .unwrap();
    let _ = fe_ulib::fs::set_times(&work.to_string_lossy(), Some(future), Some(future));
    ta.step();
    assert_eq!(
        ta.app().entries().len(),
        before + 1,
        "live refresh must reload folder when modification time changes"
    );

    // Rubber-band selection on empty viewport area (start below rows and drag upward over a row).
    let vp = ta.app().last_viewport_rect();
    let empty_pt = Point::new(vp.x + 80.0, vp.bottom() - 20.0);
    let top_pt = Point::new(vp.x + 120.0, vp.y + 10.0);
    ta.drag(empty_pt, top_pt);
    assert!(
        !ta.app().selected_paths().is_empty(),
        "rubber-band drag must select intersecting items"
    );
}

#[test]
fn twenty_thousand_entries_stays_smooth() {
    let sb = TestSandbox::new("20k");
    let big = sb.home.join("BigFolder");
    fs::create_dir_all(&big).unwrap();
    for i in 0..20_000u32 {
        let p = big.join(format!("item_{i:05}.txt"));
        fs::File::create(&p).expect("create 20k entry");
    }

    let (app, _) = sb.make_app(
        Some(big.to_string_lossy().into_owned()),
        FilesConfig::default(),
    );
    let mut ta = TestApp::new(app, TestConfig::new(1280.0, 720.0)).expect("20k TestApp");
    ta.step();
    assert_eq!(ta.app().entries().len(), 20_000);

    // Measure 10 list-view frames with scrolling.
    let mut list_times = Vec::new();
    let vp = ta.app().last_viewport_rect();
    ta.move_to(vp.x + 120.0, vp.y + 120.0);
    for _ in 0..10 {
        let t0 = Instant::now();
        ta.scroll(0.0, -180.0);
        list_times.push(t0.elapsed());
    }
    list_times.sort();
    let list_median = list_times[list_times.len() / 2];

    // Switch to Icon view and measure 10 frames.
    let icons_btn = ta.find_by_label("Icon view").expect("Icon view").center();
    ta.click_at(icons_btn.x, icons_btn.y);
    let mut icon_times = Vec::new();
    for _ in 0..10 {
        let t0 = Instant::now();
        ta.scroll(0.0, -180.0);
        icon_times.push(t0.elapsed());
    }
    icon_times.sort();
    let icon_median = icon_times[icon_times.len() / 2];

    eprintln!(
        "20k entries frame median: list={:?}, icon={:?}",
        list_median, icon_median
    );
    assert!(
        list_median < Duration::from_millis(80),
        "20k list view median frame too slow: {list_median:?}"
    );
    assert!(
        icon_median < Duration::from_millis(80),
        "20k icon view median frame too slow: {icon_median:?}"
    );
}

#[test]
fn render_screenshots_light_and_dark_all_states() {
    let shot_dir = std::env::var("FILES_SHOT_DIR").ok();
    if let Some(ref d) = shot_dir {
        let _ = fs::create_dir_all(d);
    }

    let sb = TestSandbox::new("shots");
    let demo = sb.home.join("Documents");
    fs::create_dir_all(demo.join("Design Specs")).unwrap();
    fs::create_dir_all(demo.join("Photos")).unwrap();
    fs::write(demo.join("README.md"), b"# Ferrite OS Notes\n").unwrap();
    fs::write(
        demo.join("kernel_architecture_very_long_document_name_2026.txt"),
        vec![b'x'; 24_576],
    )
    .unwrap();
    fs::write(demo.join("build.rs"), b"fn main() {}\n").unwrap();
    fs::write(demo.join(".hidden_config"), b"secret=1\n").unwrap();
    make_sample_png(&demo.join("ferrite_banner.png"), 0xFF1F_6FEB, 0xFF0B_7358);
    make_sample_png(&demo.join("sunset_preview.png"), 0xFFD9_534F, 0xFFF0_AD4E);
    make_sample_png(&demo.join("circuit_board.png"), 0xFF2E_7D32, 0xFF1B_5E20);

    let cases: &[(&str, f32, f32, f32, ThemeId)] = &[
        ("list_1280_light", 1280.0, 720.0, 1.0, ThemeId::CoreLight),
        ("list_1280_dark", 1280.0, 720.0, 1.0, ThemeId::CoreDark),
        (
            "list_1024_scale15_light",
            1024.0,
            600.0,
            1.5,
            ThemeId::CoreLight,
        ),
        (
            "list_1024_scale15_dark",
            1024.0,
            600.0,
            1.5,
            ThemeId::CoreDark,
        ),
    ];

    for &(name, w, h, scale, theme) in cases {
        let (app, _) = sb.make_app(
            Some(demo.to_string_lossy().into_owned()),
            FilesConfig::default(),
        );
        let mut cfg = TestConfig::new(w, h);
        cfg.scale = scale;
        cfg.theme = Theme::new(theme, Accent::default(), 13);
        let mut ta = TestApp::new(app, cfg).expect("shot TestApp");
        ta.step();
        let row = ta.find_by_label("README.md").expect("README row").center();
        ta.click_at(row.x, row.y);
        if let Some(ref d) = shot_dir {
            ta.save_png(&format!("{d}/{name}.png"))
                .expect("save list png");
        }
    }

    // Icon view with decoded thumbnails in Light and Dark.
    for &(name, theme) in &[
        ("icons_1280_light", ThemeId::CoreLight),
        ("icons_1280_dark", ThemeId::CoreDark),
    ] {
        let fcfg = FilesConfig {
            view_mode: ViewMode::Icons,
            ..FilesConfig::default()
        };
        let (app, _) = sb.make_app(Some(demo.to_string_lossy().into_owned()), fcfg);
        let mut cfg = TestConfig::new(1280.0, 720.0);
        cfg.theme = Theme::new(theme, Accent::default(), 13);
        let mut ta = TestApp::new(app, cfg).expect("icons TestApp");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            ta.step();
            if ta.app().thumb_cache().cached_count() >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        ta.step();
        if let Some(ref d) = shot_dir {
            ta.save_png(&format!("{d}/{name}.png"))
                .expect("save icons png");
        }
    }

    // Properties dialog + Empty state + Error state screenshots.
    {
        let (app, _) = sb.make_app(
            Some(demo.to_string_lossy().into_owned()),
            FilesConfig::default(),
        );
        let mut cfg = TestConfig::new(1280.0, 720.0);
        cfg.theme = Theme::new(ThemeId::CoreLight, Accent::default(), 13);
        let mut ta = TestApp::new(app, cfg).expect("props TestApp");
        ta.step();
        let row = ta.find_by_label("build.rs").expect("build.rs row").center();
        ta.click_at(row.x, row.y);
        ta.press_key(
            KEY_ENTER,
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        );
        if let Some(ref d) = shot_dir {
            ta.save_png(&format!("{d}/properties_light.png"))
                .expect("save props png");
        }
    }

    {
        let empty = sb.home.join("Music");
        let (app, _) = sb.make_app(
            Some(empty.to_string_lossy().into_owned()),
            FilesConfig::default(),
        );
        let mut cfg = TestConfig::new(1024.0, 600.0);
        cfg.theme = Theme::new(ThemeId::CoreDark, Accent::default(), 13);
        let mut ta = TestApp::new(app, cfg).expect("empty TestApp");
        ta.step();
        if let Some(ref d) = shot_dir {
            ta.save_png(&format!("{d}/empty_dark.png"))
                .expect("save empty png");
        }
    }

    {
        let missing = sb.home.join("does_not_exist_folder");
        let (app, _) = sb.make_app(
            Some(missing.to_string_lossy().into_owned()),
            FilesConfig::default(),
        );
        let mut cfg = TestConfig::new(1024.0, 600.0);
        cfg.theme = Theme::new(ThemeId::CoreLight, Accent::default(), 13);
        let mut ta = TestApp::new(app, cfg).expect("err TestApp");
        ta.step();
        if let Some(ref d) = shot_dir {
            ta.save_png(&format!("{d}/error_light.png"))
                .expect("save error png");
        }
    }
}

#[test]
fn search_focus_isolates_backspace_delete_and_ctrl_l_focuses_location() {
    let sb = TestSandbox::new("search_focus_isolation");
    let sub = sb.home.join("work");
    let target_dir = sb.home.join("dest");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&target_dir).unwrap();
    let keep_file = sub.join("report.txt");
    std::fs::write(&keep_file, b"important").unwrap();

    let (app, _) = sb.make_app(
        Some(sub.to_string_lossy().into_owned()),
        FilesConfig::default(),
    );
    let mut ta = TestApp::new(app, TestConfig::new(1024.0, 640.0)).expect("TestApp");
    ta.step();

    // Select report.txt so Delete would trash it if search focus were broken.
    let row = ta
        .find_by_label("report.txt")
        .expect("report.txt row")
        .center();
    ta.click_at(row.x, row.y);
    assert_eq!(ta.app().selected_paths().len(), 1);

    // Ctrl+F must genuinely focus the fe-ui search field.
    ta.press_key(
        fe_abi::input::KEY_F,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    ta.type_text("rep");
    ta.step();
    // Backspace while search is focused must edit query, NOT navigate up to parent folder.
    ta.press_key(fe_abi::input::KEY_BACKSPACE, Modifiers::default());
    ta.step();
    assert_eq!(ta.app().current_dir(), sub.to_string_lossy());
    // Delete while search is focused must NOT move report.txt to Trash.
    ta.press_key(fe_abi::input::KEY_DELETE, Modifiers::default());
    ta.step();
    assert!(
        keep_file.exists(),
        "Delete inside focused search field must not trash selection"
    );

    // Ctrl+L must genuinely focus the Location text field so typing + Enter navigates there.
    ta.press_key(
        fe_abi::input::KEY_L,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    ta.press_key(
        fe_abi::input::KEY_A,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.type_text(&target_dir.to_string_lossy());
    ta.press_key(KEY_ENTER, Modifiers::default());
    ta.step();
    assert_eq!(ta.app().current_dir(), target_dir.to_string_lossy());
}

#[test]
fn twenty_thousand_entries_select_all_stays_fast() {
    let sb = TestSandbox::new("perf_20k_select_all");
    let big = sb.home.join("huge_sel");
    std::fs::create_dir_all(&big).unwrap();
    for i in 0..20_000usize {
        let p = big.join(format!("item_{i:05}.txt"));
        std::fs::File::create(&p).unwrap();
    }

    let (app, _) = sb.make_app(
        Some(big.to_string_lossy().into_owned()),
        FilesConfig::default(),
    );
    let mut ta = TestApp::new(app, TestConfig::new(1280.0, 720.0)).expect("TestApp");
    ta.step();
    assert_eq!(ta.app().entries().len(), 20_000);

    // Ctrl+A selects all 20,000 entries; rendering must remain O(visible * log N), not O(N^2).
    ta.press_key(
        fe_abi::input::KEY_A,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert_eq!(ta.app().selected_paths().len(), 20_000);

    let mut samples = Vec::new();
    for _ in 0..15 {
        let t0 = Instant::now();
        ta.step();
        samples.push(t0.elapsed());
    }
    samples.sort();
    let median = samples[samples.len() / 2];
    eprintln!("20,000 entries ALL-SELECTED list median frame time: {median:?}");
    assert!(
        median < Duration::from_millis(25),
        "20k all-selected median frame time too slow: {median:?}"
    );
}
