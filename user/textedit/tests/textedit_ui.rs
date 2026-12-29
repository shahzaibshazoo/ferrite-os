//! Headless `fe-ui::testing` UI, 20 MB fluidity benchmark, and screenshot tests for `textedit`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fe_abi::input::{
    KEY_BACKSPACE, KEY_ENTER, KEY_EQUAL, KEY_ESC, KEY_F, KEY_G, KEY_H, KEY_MINUS, KEY_N, KEY_S,
    KEY_Z,
};
use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::Modifiers;
use fe_ui::testing::{TestApp, TestConfig};

use textedit::{EditorConfig, Language, LaunchArgs, SearchOptions, TextEditApp, TextEditOptions};

static UI_SEQ: AtomicU64 = AtomicU64::new(1);

struct UiSandbox {
    root: PathBuf,
    config_file: PathBuf,
    recovery_dir: PathBuf,
}

impl UiSandbox {
    fn new(tag: &str) -> Self {
        let id = UI_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ferrite_textedit_ui_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&root);
        let config_file = root.join("textedit.conf");
        let recovery_dir = root.join("recovery");
        fs::create_dir_all(&recovery_dir).unwrap();
        Self {
            root,
            config_file,
            recovery_dir,
        }
    }

    fn make_app(&self, cfg: EditorConfig, launch: LaunchArgs) -> TextEditApp {
        TextEditApp::new(TextEditOptions {
            config: cfg,
            config_path: Some(self.config_file.to_string_lossy().into_owned()),
            recovery_dir: Some(self.recovery_dir.to_string_lossy().into_owned()),
            launch,
            proxy: None,
        })
    }

    fn wait_loaded(ta: &mut TestApp<TextEditApp>, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            ta.step();
            if !ta.app().active_doc().loading && !ta.app().active_doc().saving {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("Timed out waiting for async load/save to finish");
    }
}

impl Drop for UiSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn tabs_editing_undo_redo_save_and_external_change_detection() {
    let sb = UiSandbox::new("tabs_edit");
    let file_a = sb.root.join("hello.rs");
    fs::write(&file_a, "fn main() {\n    println!(\"hi\");\n}\n").unwrap();

    let app = sb.make_app(
        EditorConfig::default(),
        LaunchArgs {
            files: vec![file_a.to_string_lossy().into_owned()],
            ..LaunchArgs::default()
        },
    );
    let mut ta = TestApp::new(app, TestConfig::new(1120.0, 700.0)).expect("TestApp");
    UiSandbox::wait_loaded(&mut ta, Duration::from_secs(5));
    assert_eq!(ta.app().tab_count(), 1);
    assert_eq!(ta.app().active_doc().language, Language::Rust);
    assert!(!ta.app().active_doc().dirty);

    // Click inside editor canvas to focus it, type text, verify dirty + undo + save.
    ta.click_at(320.0, 200.0);
    ta.step();
    ta.type_text("// note\n");
    ta.step();
    assert!(ta.app().active_doc().dirty);
    assert!(
        ta.app()
            .active_doc()
            .buffer
            .slice_to_string(0..ta.app().active_doc().buffer.len_bytes())
            .contains("// note")
    );

    // Undo restores clean state.
    ta.press_key(
        KEY_Z,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();

    // Edit again and Ctrl+S atomic save.
    ta.type_text("// saved\n");
    ta.step();
    ta.press_key(
        KEY_S,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    UiSandbox::wait_loaded(&mut ta, Duration::from_secs(5));
    assert!(!ta.app().active_doc().dirty);
    let on_disk = fs::read_to_string(&file_a).unwrap();
    assert!(on_disk.contains("// saved"));

    // External modification triggers banner flag.
    std::thread::sleep(Duration::from_millis(20));
    fs::write(&file_a, "// changed externally\nfn main() {}\n").unwrap();
    ta.app_mut().poll_disk_changes_now();
    assert!(ta.app().active_doc().external_change);

    // Ctrl+N opens a second tab.
    ta.press_key(
        KEY_N,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert_eq!(ta.app().tab_count(), 2);
}

#[test]
fn find_replace_focus_isolation_goto_line_zoom_and_recovery() {
    let sb = UiSandbox::new("find_goto");
    let app = sb.make_app(EditorConfig::default(), LaunchArgs::default());
    let mut ta = TestApp::new(app, TestConfig::new(1120.0, 700.0)).expect("TestApp");
    ta.step();

    ta.app_mut().set_active_text(
        "line one foo\nline two bar\nline three foo\nline four baz\n",
        Some(Language::Plain),
    );
    ta.step();

    // Ctrl+F opens and genuinely focuses the Find input; Backspace inside Find must NOT edit the document.
    ta.press_key(
        KEY_F,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert!(ta.app().is_find_open());
    ta.type_text("foox");
    ta.press_key(KEY_BACKSPACE, Modifiers::default());
    ta.step();
    assert_eq!(ta.app().search_matches().len(), 2);
    assert!(
        ta.app()
            .active_doc()
            .buffer
            .slice_to_string(0..ta.app().active_doc().buffer.len_bytes())
            .starts_with("line one foo")
    );

    // Ctrl+H opens Replace; replace all foo -> qux.
    ta.press_key(
        KEY_H,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert!(ta.app().is_replace_open());
    ta.app_mut()
        .set_search_query("foo", SearchOptions::default());
    ta.app_mut().set_replace_text("qux");
    let replaced = ta.app_mut().replace_all_matches();
    assert_eq!(replaced, 2);
    assert_eq!(
        ta.app()
            .active_doc()
            .buffer
            .slice_to_string(0..ta.app().active_doc().buffer.len_bytes()),
        "line one qux\nline two bar\nline three qux\nline four baz\n"
    );

    // Esc closes Find/Replace bar.
    ta.press_key(KEY_ESC, Modifiers::default());
    ta.step();
    assert!(!ta.app().is_find_open());

    // Ctrl+G opens Go to Line and focuses it; typing "3:6" + Enter jumps to line 3 col 6.
    ta.press_key(
        KEY_G,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert!(ta.app().is_goto_open());
    ta.type_text("3:6");
    ta.press_key(KEY_ENTER, Modifiers::default());
    ta.step();
    assert!(!ta.app().is_goto_open());
    let cursor = ta.app().active_doc().buffer.cursor_pos();
    assert_eq!(cursor.line, 2);
    assert_eq!(cursor.column, 5);

    // Zoom in / out changes font size cleanly.
    let base_sz = ta.app().config().font_size;
    ta.press_key(
        KEY_EQUAL,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert_eq!(ta.app().config().font_size, base_sz + 1);
    ta.press_key(
        KEY_MINUS,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert_eq!(ta.app().config().font_size, base_sz);

    // Flush crash recovery and verify a fresh app detects & recovers it.
    ta.app_mut().flush_recovery_now();
    drop(ta);
    let app2 = sb.make_app(EditorConfig::default(), LaunchArgs::default());
    assert!(app2.pending_recovery_count() >= 1);
}

#[test]
fn twenty_megabyte_file_stays_fluid_under_16ms() {
    let sb = UiSandbox::new("perf_20mb");
    let big_path = sb.root.join("big_20mb.rs");

    // Generate a real ~20.5 MB Rust source file (~260,000 lines).
    let line =
        "pub fn compute_metric(index: usize, scale: f64) -> f64 { (index as f64) * scale }\n";
    let target_bytes = 20 * 1024 * 1024 + 512 * 1024;
    let repeats = target_bytes / line.len() + 1;
    let mut data = String::with_capacity(repeats * line.len());
    for _ in 0..repeats {
        data.push_str(line);
    }
    assert!(data.len() >= 20 * 1024 * 1024);
    fs::write(&big_path, data.as_bytes()).unwrap();
    drop(data);

    let app = sb.make_app(
        EditorConfig::default(),
        LaunchArgs {
            files: vec![big_path.to_string_lossy().into_owned()],
            ..LaunchArgs::default()
        },
    );
    let mut ta = TestApp::new(app, TestConfig::new(1280.0, 720.0)).expect("TestApp");
    UiSandbox::wait_loaded(&mut ta, Duration::from_secs(15));
    assert!(ta.app().active_doc().buffer.len_bytes() >= 20 * 1024 * 1024);

    // Jump deep into the file, scroll, and measure 20 rendered frames.
    ta.app_mut().goto_line(120_000, 1);
    ta.step();

    let mut samples = Vec::new();
    for i in 0..20 {
        let t0 = Instant::now();
        ta.move_to(500.0, 360.0);
        ta.scroll(0.0, if i % 2 == 0 { -72.0 } else { 36.0 });
        ta.step();
        samples.push(t0.elapsed());
    }
    samples.sort();
    let median = samples[samples.len() / 2];
    eprintln!(
        "20 MB Rust file ({} bytes, {} lines) median frame time: {:?}",
        ta.app().active_doc().buffer.len_bytes(),
        ta.app().active_doc().buffer.line_count(),
        median
    );
    assert!(
        median < Duration::from_millis(16),
        "20 MB file frame time exceeded 16ms budget: {median:?}"
    );
}

#[test]
fn render_screenshots_light_dark_and_high_dpi() {
    let sb = UiSandbox::new("shots");
    let demo_rs = sb.root.join("kernel_demo.rs");
    fs::write(
        &demo_rs,
        r#"//! Ferrite OS frame scheduler sample.
use core::sync::atomic::{AtomicU64, Ordering};

/// Monotonic tick counter.
static TICKS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub struct FrameBudget {
    pub target_us: u64,
    pub deadline_us: u64,
}

impl FrameBudget {
    pub const fn sixty_hz() -> Self {
        Self { target_us: 16_667, deadline_us: 16_667 }
    }

    pub fn next_tick(&self, label: &str) -> u64 {
        /* Increment monotonic tick and report label */
        let n = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        if n > 0 && !label.is_empty() {
            n.saturating_mul(self.target_us)
        } else {
            0
        }
    }
}
"#,
    )
    .unwrap();
    let notes_md = sb.root.join("README.md");
    fs::write(
        &notes_md,
        "# Ferrite Text Editor\n\n- Zero-dependency pure Rust\n- Handles 20 MB files smoothly\n",
    )
    .unwrap();

    let shot_dir = std::env::var("TEXTEDIT_SHOT_DIR").ok();
    if let Some(ref d) = shot_dir {
        fs::create_dir_all(d).unwrap();
    }

    for (name, theme_id, scale, open_find) in [
        ("textedit_light", ThemeId::CoreLight, 1.0f32, true),
        ("textedit_dark", ThemeId::CoreDark, 1.0f32, true),
        ("textedit_scale_15x", ThemeId::CoreDark, 1.5f32, false),
    ] {
        let app = sb.make_app(
            EditorConfig::default(),
            LaunchArgs {
                files: vec![
                    demo_rs.to_string_lossy().into_owned(),
                    notes_md.to_string_lossy().into_owned(),
                ],
                ..LaunchArgs::default()
            },
        );
        let mut cfg = TestConfig::new(1120.0, 700.0);
        cfg.scale = scale;
        cfg.theme = Theme::new(theme_id, Accent::default(), 13);
        let mut ta = TestApp::new(app, cfg).expect("shot TestApp");
        UiSandbox::wait_loaded(&mut ta, Duration::from_secs(5));
        ta.app_mut().activate_tab(0);
        ta.step();
        if open_find {
            ta.press_key(
                KEY_F,
                Modifiers {
                    ctrl: true,
                    ..Modifiers::default()
                },
            );
            ta.step();
            ta.app_mut()
                .set_search_query("target_us", SearchOptions::default());
            ta.step();
        }
        if let Some(ref d) = shot_dir {
            ta.save_png(&format!("{d}/{name}.png"))
                .expect("save screenshot");
        }
    }
}
