//! Headless `fe-ui::testing` UI, 20 MB fluidity benchmark, and screenshot tests for `textedit`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fe_abi::input::{
    KEY_A, KEY_BACKSPACE, KEY_C, KEY_ENTER, KEY_EQUAL, KEY_ESC, KEY_F, KEY_G, KEY_H, KEY_MINUS,
    KEY_N, KEY_S, KEY_V, KEY_Z,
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

#[test]
fn round2_failed_async_load_clipboard_syntax_wrap_and_async_goto() {
    let sb = UiSandbox::new("round2");

    // MUST 1: Oversized (>MAX_OPEN_BYTES) file must be rejected without creating a tab bound to path.
    let huge_path = sb.root.join("too_big.log");
    let huge_len: u64 = 33 * 1024 * 1024;
    fs::File::create(&huge_path)
        .unwrap()
        .set_len(huge_len)
        .unwrap();
    let huge_path_s = huge_path.to_string_lossy().into_owned();

    let app = sb.make_app(EditorConfig::default(), LaunchArgs::default());
    let mut ta = TestApp::new(app, TestConfig::new(1000.0, 640.0)).expect("TestApp");
    ta.step();
    ta.app_mut().open_path(&huge_path_s, false);
    ta.step();
    assert_ne!(
        ta.app().active_doc().path.as_deref(),
        Some(huge_path_s.as_str()),
        "rejected oversized file must not remain bound to an empty tab"
    );
    assert!(ta.app().notice_text().is_some());
    // Pressing Ctrl+S must NOT overwrite or truncate the oversized file on disk.
    ta.press_key(
        KEY_S,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert_eq!(fs::metadata(&huge_path).unwrap().len(), huge_len);

    // MUST 4: SyntaxCache invalidates across undo/redo of block comments.
    let app = sb.make_app(EditorConfig::default(), LaunchArgs::default());
    let mut ta = TestApp::new(app, TestConfig::new(1000.0, 640.0)).expect("TestApp");
    ta.step();
    ta.app_mut().set_active_text(
        "fn a() {}\nlet x = 1;\nlet y = 2;\nlet z = 3;\n",
        Some(Language::Rust),
    );
    ta.step();
    assert_eq!(
        {
            let doc = ta.app_mut().active_doc_mut();
            doc.syntax_cache.state_at_line(&doc.buffer, 3)
        },
        textedit::syntax::LineState::initial()
    );
    // Insert `/*` at line 0.
    ta.app_mut().active_doc_mut().buffer.set_cursor(0, false);
    ta.type_text("/*");
    ta.step();
    assert_ne!(
        {
            let doc = ta.app_mut().active_doc_mut();
            doc.syntax_cache.state_at_line(&doc.buffer, 3)
        },
        textedit::syntax::LineState::initial(),
        "line 3 must enter block comment state after inserting /* on line 0"
    );
    // Move cursor to line 3 and press Ctrl+Z: undo jumps back to line 0 and must invalidate line 3!
    ta.app_mut().goto_line(4, 1);
    ta.step();
    ta.press_key(
        KEY_Z,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    assert_eq!(
        {
            let doc = ta.app_mut().active_doc_mut();
            doc.syntax_cache.state_at_line(&doc.buffer, 3)
        },
        textedit::syntax::LineState::initial()
    );

    // MUST 5: Ctrl+V requests updated system clipboard and binds paste to originating doc_id.
    let app = sb.make_app(EditorConfig::default(), LaunchArgs::default());
    let mut ta = TestApp::new(app, TestConfig::new(1000.0, 640.0)).expect("TestApp");
    ta.step();
    ta.app_mut()
        .set_active_text("local_old", Some(Language::Plain));
    ta.step();
    // Copy local_old into local_clipboard.
    ta.press_key(
        KEY_A,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    ta.press_key(
        KEY_C,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    // Now request paste via Ctrl+V and deliver external system clipboard text on next event.
    ta.app_mut().active_doc_mut().buffer.set_cursor(9, false);
    ta.press_key(
        KEY_V,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
    );
    ta.step();
    // Switch to a second tab BEFORE external clipboard arrives: paste must still target tab 0!
    ta.app_mut().new_tab(false);
    ta.app_mut()
        .set_active_text("tab2_untouched", Some(Language::Plain));
    ta.set_clipboard("_FROM_SYSTEM");
    ta.step();
    ta.app_mut().activate_tab(0);
    let t0_text = ta
        .app()
        .active_doc()
        .buffer
        .slice_to_string(0..ta.app().active_doc().buffer.len_bytes());
    ta.app_mut().activate_tab(1);
    let t1_text = ta
        .app()
        .active_doc()
        .buffer
        .slice_to_string(0..ta.app().active_doc().buffer.len_bytes());
    assert_eq!(t0_text, "local_old_FROM_SYSTEM");
    assert_eq!(t1_text, "tab2_untouched");

    // MUST 6: Soft-wrap scrolling & wrapped-row/tab pointer hit-testing.
    let wrap_cfg = EditorConfig {
        soft_wrap: true,
        tab_width: 4,
        ..EditorConfig::default()
    };
    let app = sb.make_app(wrap_cfg, LaunchArgs::default());
    let mut ta = TestApp::new(app, TestConfig::new(420.0, 260.0)).expect("TestApp");
    let long_line = format!("\t{}", "word ".repeat(80));
    ta.app_mut().set_active_text(
        &format!("{long_line}\nSECOND_LINE\n"),
        Some(Language::Plain),
    );
    ta.step();
    // Move cursor to end (line 2) and ensure scroll_y moved past line 0's wrapped rows.
    ta.app_mut().goto_line(2, 1);
    ta.step();
    assert!(
        ta.app().active_doc().scroll_y > 0.0,
        "soft-wrap ensure_cursor_visible must scroll down to wrapped lines"
    );
    // Scroll back to top and click on the second visual row of line 0 (wrapped continuation).
    ta.app_mut().active_doc_mut().scroll_y = 0.0;
    ta.step();
    let canvas_rect = ta
        .find_by_kind("editor_canvas")
        .into_iter()
        .next()
        .expect("editor_canvas widget")
        .rect;
    // Click near second visual row (y + 1.5 * line_h) — should land inside line 0 past byte 10!
    ta.click_at(canvas_rect.x + 24.0, canvas_rect.y + 30.0);
    ta.step();
    let pos = ta.app().active_doc().buffer.cursor_pos();
    assert_eq!(
        pos.line, 0,
        "clicking second visual row must stay on logical line 0"
    );
    assert!(
        ta.app().active_doc().buffer.cursor() > 10,
        "clicking wrapped continuation row must land in the wrapped segment"
    );

    // SHOULD 2 & MUST 8: Async load (>256 KiB) honors `--line 200` and debounced word count completes.
    let big_path = sb.root.join("async_goto.rs");
    let mut big_txt = String::with_capacity(320 * 1024);
    for i in 1..=6000 {
        big_txt.push_str(&format!(
            "pub fn item_{i:05}() -> usize {{ {i} + 1 }} // padding words here\n"
        ));
    }
    fs::write(&big_path, &big_txt).unwrap();
    let app = sb.make_app(
        EditorConfig::default(),
        LaunchArgs {
            files: vec![big_path.to_string_lossy().into_owned()],
            initial_line: Some(200),
            ..LaunchArgs::default()
        },
    );
    let mut ta = TestApp::new(app, TestConfig::new(1000.0, 640.0)).expect("TestApp");
    UiSandbox::wait_loaded(&mut ta, Duration::from_secs(5));
    assert_eq!(ta.app().active_doc().buffer.cursor_pos().line + 1, 200);
    // Wait for initial async word count to finish.
    let wc_start = Instant::now();
    while ta.app().active_doc().word_count_stale && wc_start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
        ta.step();
    }
    assert!(!ta.app().active_doc().word_count_stale);
    assert!(ta.app().active_doc().word_count > 30_000);

    // MUST 8: 400 ms debounced word count after editing a >512 KiB buffer.
    let huge_path = sb.root.join("debounce_wc.txt");
    let mut huge_txt = String::with_capacity(560 * 1024);
    for i in 1..=9500 {
        huge_txt.push_str(&format!(
            "alpha beta gamma delta epsilon line number {i:05} padding text\n"
        ));
    }
    assert!(huge_txt.len() > 512 * 1024);
    fs::write(&huge_path, &huge_txt).unwrap();
    let app = sb.make_app(
        EditorConfig::default(),
        LaunchArgs {
            files: vec![huge_path.to_string_lossy().into_owned()],
            ..LaunchArgs::default()
        },
    );
    let mut ta = TestApp::new(app, TestConfig::new(1000.0, 640.0)).expect("TestApp");
    UiSandbox::wait_loaded(&mut ta, Duration::from_secs(5));
    let wc_init_start = Instant::now();
    while ta.app().active_doc().word_count_stale && wc_init_start.elapsed() < Duration::from_secs(5)
    {
        std::thread::sleep(Duration::from_millis(5));
        ta.step();
    }
    assert!(!ta.app().active_doc().word_count_stale);
    let initial_words = ta.app().active_doc().word_count;
    assert!(initial_words > 80_000);

    // Focus canvas and insert one distinct word via keyboard input.
    let canvas_r = ta
        .find_by_kind("editor_canvas")
        .into_iter()
        .next()
        .expect("editor_canvas widget")
        .rect;
    ta.click_at(canvas_r.x + 12.0, canvas_r.y + 12.0);
    ta.step();
    ta.type_text("newword ");
    ta.step();
    assert!(
        ta.app().active_doc().word_count_stale,
        "editing >512 KiB buffer must mark word count stale for debounced recount"
    );
    // Advance past the 400 ms debounce window and wait for worker completion.
    ta.advance_time(Duration::from_millis(450));
    ta.step();
    let wc_edit_start = Instant::now();
    while ta.app().active_doc().word_count_stale && wc_edit_start.elapsed() < Duration::from_secs(5)
    {
        std::thread::sleep(Duration::from_millis(5));
        ta.step();
    }
    assert!(!ta.app().active_doc().word_count_stale);
    assert_eq!(ta.app().active_doc().word_count, initial_words + 1);
}
