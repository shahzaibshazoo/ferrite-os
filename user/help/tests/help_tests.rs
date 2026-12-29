//! End-to-end tests for `help`:
//! 1. Markdown subset parser (headings, inline bold/italic/code/links, lists, blockquotes,
//!    code blocks, pipe tables).
//! 2. 19-page built-in corpus completeness, factual checks, disk directory override, and
//!    ranked multi-term search + snippets.
//! 3. Background `HelpWorker` non-blocking disk scan & async search.
//! 4. `~/.config/help.conf` round-trip and clamping.
//! 5. Headless `fe-ui` `TestApp` click/key scripts across all 5 Welcome Tour pages, Help
//!    Browser navigation/history/search/empty state/error banner, and Core Light & Core Dark
//!    screenshots at 1280x720, 1024x600, and scale 1.5.

use std::fs;
use std::time::{Duration, Instant};

use fe_abi::input::{KEY_ENTER, KEY_LEFT, KEY_RIGHT};
use fe_ui::testing::{InputScript, TestApp, TestConfig};
use fe_ui::{Accent, Modifiers, Theme, ThemeId};
use help::{
    Block, HelpApp, HelpConfig, HelpCorpus, HelpMode, HelpWorker, Inline, TOUR_PAGE_COUNT,
    WorkerEvent, parse_markdown,
};

#[test]
fn markdown_parser_handles_all_supported_blocks_and_inlines() {
    let md = "\
# Sample Title

Intro with **bold**, *italic*, `cmd`, and [Desktop](desktop.md).

> Keep your keys safe.

## Options

- First item with `ls -la`
- Second item

1. Step one
2. Step two

| Key | Action |
| --- | --- |
| `Super` | Open launcher |
| `Alt+Tab` | Switch windows |

```sh
ssh alex@ferrite.local
```
";
    let doc = parse_markdown(md);
    assert_eq!(doc.title, "Sample Title");
    assert_eq!(doc.headings, vec!["Sample Title", "Options"]);
    assert!(matches!(doc.blocks[0], Block::Heading { level: 1, .. }));
    match &doc.blocks[1] {
        Block::Paragraph(inlines) => {
            assert!(inlines.contains(&Inline::Bold(String::from("bold"))));
            assert!(inlines.contains(&Inline::Italic(String::from("italic"))));
            assert!(inlines.contains(&Inline::Code(String::from("cmd"))));
            assert!(inlines.contains(&Inline::Link {
                label: String::from("Desktop"),
                target: String::from("desktop.md"),
            }));
        }
        other => panic!("expected paragraph, got {other:?}"),
    }
    assert!(matches!(doc.blocks[2], Block::Blockquote(_)));
    assert!(matches!(doc.blocks[4], Block::BulletList(ref items) if items.len() == 2));
    assert!(matches!(doc.blocks[5], Block::NumberedList(ref items) if items.len() == 2));
    assert!(matches!(
        doc.blocks[6],
        Block::Table { ref headers, ref rows } if headers.len() == 2 && rows.len() == 2
    ));
    assert!(matches!(
        doc.blocks[7],
        Block::CodeBlock { ref code, .. } if code.contains("ssh alex@ferrite.local")
    ));
}

#[test]
fn corpus_covers_all_required_pages_and_search_ranks_accurately() {
    let corpus = HelpCorpus::builtin();
    let required_slugs = [
        "getting-started",
        "desktop",
        "keyboard-shortcuts",
        "files-and-disks",
        "terminal-and-shell",
        "cmd-files",
        "cmd-text",
        "cmd-shell",
        "cmd-system",
        "cmd-network",
        "cmd-accounts",
        "ssh-and-transfer",
        "remote-desktop",
        "network",
        "users-and-sudo",
        "settings",
        "updating",
        "troubleshooting",
        "about-and-limits",
    ];
    for slug in required_slugs {
        let p = corpus
            .by_slug(slug)
            .unwrap_or_else(|| panic!("missing required help page '{slug}'"));
        assert!(!p.title().is_empty());
        assert!(!p.doc.blocks.is_empty());
    }

    // Factual checks: limits explicitly mention no Wi-Fi, Bluetooth, sound, or HTTPS
    let limits = corpus.by_slug("about-and-limits").unwrap();
    let lower = limits.doc.plain_text.to_ascii_lowercase();
    assert!(lower.contains("wi-fi"));
    assert!(lower.contains("bluetooth"));
    assert!(lower.contains("sound"));
    assert!(lower.contains("https"));

    // Search ranking: "vnc" hits remote-desktop first, "forgotten password" hits troubleshooting
    let vnc_hits = corpus.search("vnc");
    assert!(!vnc_hits.is_empty());
    assert_eq!(vnc_hits[0].slug, "remote-desktop");

    let pw_hits = corpus.search("forgotten password");
    assert!(!pw_hits.is_empty());
    assert_eq!(pw_hits[0].slug, "troubleshooting");

    assert!(corpus.search("zzzznonexistenttopic999").is_empty());
}

#[test]
fn background_worker_loads_disk_overrides_and_runs_async_search() {
    let dir = std::env::temp_dir().join("ferrite_help_worker_test");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("custom-note.md"),
        "# Custom Board Note\n\nPin header calibration test phrase xenon42.\n",
    )
    .unwrap();

    let mut worker = HelpWorker::spawn(HelpCorpus::builtin());
    worker.load_dir(dir.to_string_lossy().to_string(), true);

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut loaded_custom = false;
    while Instant::now() < deadline {
        for ev in worker.poll_events() {
            if let WorkerEvent::DiskLoaded {
                corpus,
                loaded_count,
                warning,
            } = ev
            {
                assert_eq!(loaded_count, 1);
                assert!(warning.is_none());
                assert!(corpus.by_slug("custom-note").is_some());
                loaded_custom = true;
            }
        }
        if loaded_custom {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(loaded_custom, "worker should load custom-note.md from disk");

    worker.request_search(7, String::from("xenon42"));
    let deadline2 = Instant::now() + Duration::from_secs(3);
    let mut got_search = false;
    while Instant::now() < deadline2 {
        for ev in worker.poll_events() {
            if let WorkerEvent::SearchReady { seq, hits, .. } = ev {
                assert_eq!(seq, 7);
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].slug, "custom-note");
                got_search = true;
            }
        }
        if got_search {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(got_search, "worker should return async search hit");
    worker.stop();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_roundtrip_and_clamping() {
    let cfg = HelpConfig {
        window_width: 1200,
        window_height: 760,
        tour_completed: true,
        last_page: String::from("ssh-and-transfer"),
        sidebar_visible: false,
    };
    let text = cfg.to_conf_string();
    let parsed = HelpConfig::parse(&text);
    assert_eq!(parsed, cfg);

    let tiny = HelpConfig::parse("window_width = 100\nwindow_height = 50\nlast_page = \n");
    assert_eq!(tiny.window_width, 760);
    assert_eq!(tiny.window_height, 560);
    assert_eq!(tiny.last_page, "getting-started");
}

#[test]
fn ui_welcome_tour_browser_search_errors_and_screenshots() {
    let shots_dir = std::env::var("HELP_SHOTS_DIR").ok();
    if let Some(ref dir) = shots_dir {
        fs::create_dir_all(dir).unwrap();
    }

    // Start in Welcome Tour mode (Page 1 of 5)
    let app = HelpApp::new(
        HelpConfig::default(),
        HelpMode::Tour,
        None,
        None,
        false,
        false,
    );
    let mut test_app = TestApp::new(
        app,
        TestConfig {
            width: 1280.0,
            height: 720.0,
            theme: Theme::new(ThemeId::CoreLight, Accent::default(), 13),
            ..TestConfig::default()
        },
    )
    .unwrap();

    assert_eq!(test_app.app().mode(), HelpMode::Tour);
    assert_eq!(test_app.app().tour_page(), 0);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/tour1_launcher_light_1280.png"))
            .unwrap();
    }

    // Advance to Page 2 (Windows & Snapping) in Core Dark 1280x720
    test_app
        .run_script(
            &InputScript::new().click_label("Next").set_theme(Theme::new(
                ThemeId::CoreDark,
                Accent::default(),
                13,
            )),
        )
        .unwrap();
    assert_eq!(test_app.app().tour_page(), 1);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/tour2_snapping_dark_1280.png"))
            .unwrap();
    }

    // Keyboard Right -> Page 3 (Files & Saving), Right -> Page 4 (SSH) at 1024x600 Light
    test_app
        .run_script(
            &InputScript::new()
                .press_key(KEY_RIGHT, Modifiers::NONE)
                .press_key(KEY_RIGHT, Modifiers::NONE)
                .set_theme(Theme::new(ThemeId::CoreLight, Accent::default(), 13))
                .resize(1024.0, 600.0),
        )
        .unwrap();
    assert_eq!(test_app.app().tour_page(), 3);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/tour4_ssh_light_1024.png"))
            .unwrap();
    }

    // Back one page with Left arrow -> Page 3, then jump to Page 5 (Remote & Themes)
    test_app
        .run_script(
            &InputScript::new()
                .press_key(KEY_LEFT, Modifiers::NONE)
                .click_label("Tour Page 5")
                .set_theme(Theme::new(ThemeId::CoreDark, Accent::default(), 13))
                .resize(1280.0, 720.0),
        )
        .unwrap();
    assert_eq!(test_app.app().tour_page(), TOUR_PAGE_COUNT - 1);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/tour5_remote_themes_dark_1280.png"))
            .unwrap();
    }

    // Finish tour -> marks tour_completed and switches to Help Browser
    test_app
        .run_script(&InputScript::new().click_label("Finish & Browse"))
        .unwrap();
    assert_eq!(test_app.app().mode(), HelpMode::Browser);
    assert!(test_app.app().config().tour_completed);

    // Navigate to Keyboard Shortcuts table page (Core Light 1280x720)
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreLight, Accent::default(), 13))
                .click_label("Keyboard Shortcuts")
                .step(),
        )
        .unwrap();
    assert_eq!(test_app.app().current_slug(), "keyboard-shortcuts");
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/browser_shortcuts_light_1280.png"))
            .unwrap();
    }

    // Search for "vnc", hit Enter to jump directly to Remote Desktop, then Back button
    test_app
        .run_script(
            &InputScript::new()
                .click_label("Search Help")
                .type_text("vnc")
                .press_key(KEY_ENTER, Modifiers::NONE),
        )
        .unwrap();
    assert_eq!(test_app.app().current_slug(), "remote-desktop");

    // Capture search results + reading pane at scale 1.5 in Core Dark
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreDark, Accent::default(), 13))
                .set_scale(1.5),
        )
        .unwrap();
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/browser_search_dark_scale15.png"))
            .unwrap();
    }

    // Back button returns to keyboard-shortcuts
    test_app
        .run_script(&InputScript::new().click_label("<"))
        .unwrap();
    assert_eq!(test_app.app().current_slug(), "keyboard-shortcuts");

    // Empty search state & missing docs-dir plain-word error state
    let err_app = HelpApp::new(
        HelpConfig::default(),
        HelpMode::Browser,
        None,
        Some(("/nonexistent/ferrite-help-missing-dir", true)),
        false,
        false,
    );
    let mut err_test = TestApp::new(
        err_app,
        TestConfig {
            width: 1024.0,
            height: 600.0,
            theme: Theme::new(ThemeId::CoreLight, Accent::default(), 13),
            ..TestConfig::default()
        },
    )
    .unwrap();
    assert!(err_test.app().error_banner().is_some());
    err_test
        .run_script(
            &InputScript::new()
                .click_label("Search Help")
                .type_text("qqqnomatch"),
        )
        .unwrap();
    assert!(err_test.app().search_hits().is_empty());
    if let Some(ref dir) = shots_dir {
        err_test
            .save_png(&format!("{dir}/browser_empty_error_light_1024.png"))
            .unwrap();
    }
}

#[test]
fn review_regressions_parser_min_size_and_disk_topic() {
    // 1. Table row without trailing pipe must not fabricate an empty first column
    let doc = parse_markdown(
        "| Key | Action
| --- | ---
| Super | Launcher",
    );
    match &doc.blocks[0] {
        Block::Table { headers, rows } => {
            assert_eq!(headers, &["Key", "Action"]);
            assert_eq!(rows, &[vec!["Super".to_string(), "Launcher".to_string()]]);
        }
        other => panic!("expected table, got {other:?}"),
    }

    // 2. Non-link bracket before a real link must not be merged greedily
    let inlines = help::markdown::parse_inlines("[note] see [Desktop](desktop.md)");
    assert!(inlines.iter().any(|i| matches!(
        i,
        Inline::Link { label, target } if label == "Desktop" && target == "desktop.md"
    )));
    assert!(!inlines.iter().any(|i| matches!(
        i,
        Inline::Link { label, .. } if label.contains("[note]")
    )));

    // 3. Welcome Tour at min_size 760x560 keeps related button strictly above footer on all 5 pages
    for page in 0..TOUR_PAGE_COUNT {
        let mut app = HelpApp::new(
            HelpConfig::default(),
            HelpMode::Tour,
            None,
            None,
            false,
            false,
        );
        app.set_tour_page(page);
        let mut ta = TestApp::new(
            app,
            TestConfig {
                width: 760.0,
                height: 560.0,
                ..TestConfig::default()
            },
        )
        .unwrap();
        ta.step();
        let next_r = ta
            .widget_rect(if page + 1 == TOUR_PAGE_COUNT {
                "Finish & Browse"
            } else {
                "Next"
            })
            .expect("footer next/finish button");
        let back_r = ta.widget_rect("Back").expect("footer back button");
        assert!(back_r.bottom() <= 560.0 - 26.0);
        assert!(next_r.bottom() <= 560.0 - 26.0);
        let rel_lbl = help::tour::TOUR_PAGES[page].related_label;
        let rel_r = ta.widget_rect(rel_lbl).expect("related topic pill");
        assert!(
            rel_r.bottom() <= back_r.y - 4.0,
            "tour page {page} related pill bottom {} collides with footer top {} at 760x560",
            rel_r.bottom(),
            back_r.y
        );
    }

    // 4. Tour Page 3 (Files & Saving) screenshot
    if let Ok(dir) = std::env::var("HELP_SHOTS_DIR") {
        let mut app = HelpApp::new(
            HelpConfig::default(),
            HelpMode::Tour,
            None,
            None,
            false,
            false,
        );
        app.set_tour_page(2);
        let mut ta = TestApp::new(
            app,
            TestConfig {
                width: 1280.0,
                height: 720.0,
                ..TestConfig::default()
            },
        )
        .unwrap();
        ta.step();
        ta.save_png(&format!("{dir}/tour3_files_light_1280.png"))
            .unwrap();
    }

    // 5. CLI --docs-dir <dir> <disk-only-topic> resolves asynchronously once worker finishes DiskLoaded
    let tmp = std::env::temp_dir().join("ferrite_help_async_topic_test");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(
        tmp.join("custom-sensor.md"),
        "# Custom Sensor Guide\n\nWired on bus 1.\n",
    )
    .unwrap();
    let app = HelpApp::new(
        HelpConfig::default(),
        HelpMode::Browser,
        Some("custom-sensor"),
        Some((tmp.to_str().unwrap(), true)),
        false,
        true,
    );
    let mut ta = TestApp::new(app, TestConfig::default()).unwrap();
    for _ in 0..40 {
        ta.step();
        if ta.app().current_slug() == "custom-sensor" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(ta.app().current_slug(), "custom-sensor");
    assert!(ta.app().error_banner().is_none());
    let _ = std::fs::remove_dir_all(&tmp);
}
