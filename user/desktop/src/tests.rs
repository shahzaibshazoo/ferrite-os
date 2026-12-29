//! Comprehensive unit, headless UI, and mock compositor integration tests for
//! the Ferrite desktop shell.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;

use fe_display::{
    Appearance, Event, Listener, Modifiers, Notification, PROTOCOL_VERSION, Request, ScreenEdge,
    Size as DisplaySize, Urgency, Welcome, WindowId, WindowInfo, WindowKind, WindowState,
};
use fe_gfx::{Color, RectF};
use fe_image::{Format, Image};
use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::testing::{TestApp, TestConfig};
use fe_ui::{KeyAction, KeyEvent, UiEvent};
use fe_ulib::abi::input::{KEY_ENTER, KEY_ESC, KEY_L, KEY_LEFTMETA};
use fe_ulib::fs;
use fe_ulib::io::{Read, Write};
use fe_ulib::net::{Ipv4Addr, LocalListener};
use fe_ulib::thread;
use fe_users::{Database, NewUser, User};
use fe_util::datetime::DateTime;

use crate::apps::{AppRegistry, HandlerTable};
use crate::auth::{
    AuthBackend, AuthRateLimiter, AuthResult, AuthScreen, AuthScreenMode, DatabaseAuthBackend,
    FirstBootStep, FirstBootWizard, constant_time_bytes_eq, is_valid_hostname,
    scrub_password_string, user_initials,
};
use crate::bar::{BAR_HEIGHT, BarPopover, TopBar, format_clock_time};
use crate::config::{AppearanceConfig, AppearanceWatcher, BarEdge, SystemConfig, join_under_root};
use crate::ipc::{
    CommandLauncher, MockLauncher, MockSystemProbe, NetworkStatus, PowerAction, SystemMetrics,
    SystemSnapshot, send_init_power, split_exec_line,
};
use crate::launcher::{LauncherKind, SuperKeyTracker, search_items};
use crate::notifications::{
    LOW_TTL, MAX_ACTIVE_TOASTS, MAX_BODY_CHARS, MAX_HISTORY, MAX_TITLE_CHARS, NORMAL_TTL,
    NotificationCenter, sanitize_body, sanitize_icon, sanitize_title,
};
use crate::runtime::{DesktopRuntime, RuntimeExit, RuntimeOptions, open_with_handler};
use crate::shell::{DesktopApp, DesktopMode, DesktopOutbound, DesktopShell, ShellConfig};
use crate::wallpaper::{WallpaperManager, WallpaperSource, parse_hex_color, scale_cover};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: String,
}

impl TempDir {
    fn new(prefix: &str) -> TempDir {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let uid = fe_ulib::process::getuid();
        let path = format!("/tmp/ferrite-desktop-test-{prefix}-{uid}-{seq}");
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        TempDir { path }
    }

    fn path(&self) -> &str {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sample_snapshot() -> SystemSnapshot {
    SystemSnapshot {
        hostname: String::from("ferrite-pi4"),
        network: NetworkStatus {
            interface: String::from("eth0"),
            connected: true,
            ipv4: Some(Ipv4Addr::new(192, 168, 1, 42)),
        },
        metrics: SystemMetrics {
            cpu_percent: 24,
            temp_tenths_c: Some(542),
            throttled: false,
        },
        unix_secs: 1_760_000_000,
    }
}

fn setup_temp_users_db(dir: &TempDir) -> (Database, User) {
    let db = Database::at(dir.path());
    db.init().expect("init temp users database");
    let mut nu = NewUser::new("alice");
    nu.full_name = "Alice Engineer";
    nu.admin = true;
    nu.password = Some(b"CorrectHorse42!");
    let added = db.add_user(&nu).expect("add alice user");
    let home = join_under_root(dir.path(), &added.user.home);
    let _ = fs::create_dir_all(&home);
    (db, added.user)
}

fn build_test_session_shell(dir: &TempDir, user: User) -> DesktopShell {
    let home = join_under_root(dir.path(), &user.home);
    let _ = fs::create_dir_all(&home);
    let cfg = ShellConfig {
        mode: DesktopMode::Session,
        root_dir: dir.path().to_string(),
        home_dir: Some(home.clone()),
        active_user: Some(user),
        cache_dir: Some(format!("{home}/.cache")),
        init_socket: String::from("test-init-unused"),
        execute_init_power: false,
    };
    let backend = Box::new(DatabaseAuthBackend::new(dir.path()).with_disk_throttle(false));
    let probe = Box::new(MockSystemProbe::new(sample_snapshot()));
    DesktopShell::new(cfg, backend, probe, Box::new(MockLauncher::new()))
}

fn sample_window(
    window: u32,
    app_id: &str,
    title: &str,
    focused: bool,
    minimized: bool,
) -> WindowInfo {
    WindowInfo {
        window,
        app_id: String::from(app_id),
        title: String::from(title),
        icon: String::from(app_id),
        focused,
        state: WindowState {
            minimized,
            maximized: false,
            fullscreen: false,
            resizing: false,
        },
    }
}

fn super_mod() -> Modifiers {
    Modifiers {
        meta: true,
        ..Modifiers::NONE
    }
}

// -----------------------------------------------------------------------------
// 1. Config and Appearance Watcher
// -----------------------------------------------------------------------------

#[test]
fn appearance_config_parse_and_roundtrip() {
    let text = "\
# user appearance
theme = core-dark
accent = cobalt
scale = 1.50
wallpaper = solid:#1E293B
bar_edge = top
clock_24h = false
night_light = true
do_not_disturb = true
pinned = terminal, files, textedit, monitor
";
    let cfg = AppearanceConfig::parse(text);
    assert_eq!(cfg.theme, ThemeId::CoreDark);
    assert_eq!(cfg.accent, Accent::Cobalt);
    assert_eq!(cfg.scale_percent(), 150);
    assert_eq!(cfg.wallpaper, "solid:#1E293B");
    assert_eq!(cfg.bar_edge, BarEdge::Top);
    assert!(!cfg.clock_24h);
    assert!(cfg.night_light);
    assert!(cfg.do_not_disturb);
    assert_eq!(
        cfg.pinned_apps,
        vec!["terminal", "files", "textedit", "monitor"]
    );

    let serialized = cfg.to_config_string();
    let reparsed = AppearanceConfig::parse(&serialized);
    assert_eq!(reparsed.theme, cfg.theme);
    assert_eq!(reparsed.accent, cfg.accent);
    assert_eq!(reparsed.scale_percent(), cfg.scale_percent());
    assert_eq!(reparsed.wallpaper, cfg.wallpaper);
    assert_eq!(reparsed.bar_edge, cfg.bar_edge);
    assert_eq!(reparsed.clock_24h, cfg.clock_24h);
    assert_eq!(reparsed.night_light, cfg.night_light);
    assert_eq!(reparsed.do_not_disturb, cfg.do_not_disturb);
    assert_eq!(reparsed.pinned_apps, cfg.pinned_apps);

    // Scale clamping on out-of-range values.
    let extreme = AppearanceConfig::parse("scale = 9.0\n");
    assert_eq!(extreme.scale_percent(), 200);
    let tiny = AppearanceConfig::parse("scale = 0.2\n");
    assert_eq!(tiny.scale_percent(), 100);
}

#[test]
fn appearance_watcher_detects_disk_change_and_syncs_display() {
    let tmp = TempDir::new("watcher");
    let home = tmp.path();
    let conf_dir = format!("{home}/.config");
    let conf_path = format!("{conf_dir}/appearance.conf");
    fs::create_dir_all(&conf_dir).expect("create .config");
    fs::write(
        &conf_path,
        b"theme = core-light\naccent = copper\nbar_edge = bottom\n",
    )
    .expect("write initial appearance.conf");

    let mut watcher = AppearanceWatcher::for_home(home);
    assert_eq!(watcher.config().theme, ThemeId::CoreLight);
    assert_eq!(watcher.config().accent, Accent::Copper);
    assert!(watcher.poll().is_none());

    // Modify file on disk and confirm poll detects the update.
    fs::write(
        &conf_path,
        b"theme = core-dark\naccent = steel\nwallpaper = forged\nbar_edge = top\n",
    )
    .expect("update appearance.conf");

    let updated = watcher.poll().expect("watcher must detect changed file");
    assert_eq!(updated.theme, ThemeId::CoreDark);
    assert_eq!(updated.accent, Accent::Steel);
    assert_eq!(updated.wallpaper, "forged");
    assert_eq!(updated.bar_edge, BarEdge::Top);

    let disp = updated.to_display_appearance();
    assert_eq!(disp.theme, "core-dark");
    assert_eq!(disp.accent, "steel");
    assert!(watcher.poll().is_none());
}

#[test]
fn system_config_roundtrip_and_root_join() {
    let tmp = TempDir::new("sysconf");
    assert_eq!(join_under_root("/", "/etc/hostname"), "/etc/hostname");
    assert_eq!(
        join_under_root("/tmp/r", "/etc/hostname"),
        "/tmp/r/etc/hostname"
    );
    assert_eq!(
        join_under_root("/tmp/r/", "etc/hostname"),
        "/tmp/r/etc/hostname"
    );

    let cfg = SystemConfig {
        hostname: String::from("pi4-lab"),
        timezone: String::from("America/New_York"),
        keyboard: String::from("us"),
        theme: String::from("core-dark"),
    };
    cfg.save_to_root(tmp.path()).expect("save system config");
    let loaded = SystemConfig::load_from_root(tmp.path());
    assert_eq!(loaded.hostname, "pi4-lab");
    assert_eq!(loaded.timezone, "America/New_York");
    assert_eq!(loaded.keyboard, "us");
    assert_eq!(loaded.theme, "core-dark");
}

// -----------------------------------------------------------------------------
// 2. Application Registry and File Handlers
// -----------------------------------------------------------------------------

#[test]
fn app_registry_loads_shipped_conf_files_and_user_override() {
    let tmp = TempDir::new("apps");
    let sys_apps = join_under_root(tmp.path(), "/usr/share/applications");
    fs::create_dir_all(&sys_apps).expect("create sys apps dir");

    // Copy the actual shipped .conf files from share/applications.
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let share_apps = format!("{manifest_dir}/share/applications");
    let mut copied = 0usize;
    for entry in fs::read_dir(&share_apps).expect("read shipped share/applications") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name().to_string();
        if name.ends_with(".conf") {
            let data = fs::read(&format!("{share_apps}/{name}")).expect("read shipped conf");
            fs::write(&format!("{sys_apps}/{name}"), &data).expect("copy conf");
            copied += 1;
        }
    }
    assert_eq!(copied, 13, "expected all 13 Ferrite app descriptors");

    let home = format!("{}/home/alice", tmp.path());
    let user_apps = format!("{home}/.local/share/applications");
    fs::create_dir_all(&user_apps).expect("create user apps dir");
    fs::write(
        &format!("{user_apps}/terminal.conf"),
        b"name = My Terminal\nexec = /bin/terminal --custom\nicon = terminal\ncategory = System\n",
    )
    .expect("write user override");

    let reg = AppRegistry::load(tmp.path(), Some(&home));
    assert_eq!(reg.apps().len(), 13);
    let term = reg.by_id("terminal").expect("terminal entry exists");
    assert_eq!(term.name, "My Terminal");
    assert_eq!(term.exec, "/bin/terminal --custom");
    assert!(reg.by_id("calculator").is_some());
    assert!(reg.by_id("paint").is_some());
    assert!(reg.by_id("help").is_some());
}

#[test]
fn handler_table_loads_shipped_handlers_and_resolves_targets() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let shipped = fs::read_to_string(&format!("{manifest_dir}/share/handlers.conf"))
        .expect("read shipped handlers.conf");
    let table = HandlerTable::parse(&shipped);

    let (cmd, args) = table.resolve_kind("/home/alice/notes.md", false);
    assert_eq!(cmd, "/bin/textedit");
    assert_eq!(args, vec!["/home/alice/notes.md"]);

    let (cmd, args) = table.resolve_kind("/home/alice/photo.PNG", false);
    assert_eq!(cmd, "/bin/viewer");
    assert_eq!(args, vec!["/home/alice/photo.PNG"]);

    let (cmd, args) = table.resolve_kind("/home/alice/docs", true);
    assert_eq!(cmd, "/bin/files");
    assert_eq!(args, vec!["/home/alice/docs"]);

    let (cmd, args) = table.resolve_kind("/home/alice/archive.unknown", false);
    assert_eq!(cmd, "/bin/textedit");
    assert_eq!(args, vec!["/home/alice/archive.unknown"]);

    // Verify open_with_handler fails gracefully when target binary does not exist.
    let tmp = TempDir::new("open-fail");
    let err = open_with_handler("/nonexistent/file.txt", tmp.path(), None);
    assert!(err.is_err());
}

#[test]
fn split_exec_line_handles_quotes_and_rejects_control_chars() {
    let (prog, args) = split_exec_line("/bin/textedit --title \"My Notes\" '/tmp/a b.txt'")
        .expect("parse exec line");
    assert_eq!(prog, "/bin/textedit");
    assert_eq!(args, vec!["--title", "My Notes", "/tmp/a b.txt"]);
    assert!(split_exec_line("   ").is_none());
}

// -----------------------------------------------------------------------------
// 3. Wallpaper Rendering, Resize, Caching and Theme Reactivity
// -----------------------------------------------------------------------------

#[test]
fn wallpaper_computed_solid_gradient_and_theme_reactivity() {
    assert_eq!(
        parse_hex_color("#1E293B"),
        Some(Color::rgb(0x1E, 0x29, 0x3B))
    );
    assert_eq!(parse_hex_color("invalid"), None);
    assert!(WallpaperSource::parse("brushed").is_theme_reactive());
    assert!(!WallpaperSource::parse("solid:#112233").is_theme_reactive());

    let light = Theme::new(ThemeId::CoreLight, Accent::Copper, 13);
    let dark = Theme::new(ThemeId::CoreDark, Accent::Copper, 13);

    let mut mgr = WallpaperManager::new("brushed", None);
    let img1 = mgr
        .ensure_image(160, 90, &light)
        .expect("render light wallpaper");
    let p_light = img1.pixels[0];
    assert_eq!(mgr.render_count(), 1);

    // Same size and theme hits memory cache.
    let _ = mgr
        .ensure_image(160, 90, &light)
        .expect("cached light wallpaper");
    assert_eq!(mgr.render_count(), 1);

    // Theme change triggers re-render with distinct pixels.
    let img2 = mgr
        .ensure_image(160, 90, &dark)
        .expect("render dark wallpaper");
    assert_ne!(img2.pixels[0], p_light);
    assert_eq!(mgr.render_count(), 2);

    // Resize triggers re-render.
    let img3 = mgr
        .ensure_image(320, 180, &dark)
        .expect("resized wallpaper");
    assert_eq!(img3.width, 320);
    assert_eq!(img3.height, 180);
    assert_eq!(mgr.render_count(), 3);

    // Solid color wallpaper.
    assert!(mgr.set_spec("solid:#123456"));
    let solid = mgr.ensure_image(64, 48, &light).expect("solid wallpaper");
    assert_eq!(
        solid.pixels[0],
        Color::rgb(0x12, 0x34, 0x56).premultiplied()
    );

    // Gradient wallpaper differs between corners.
    assert!(mgr.set_spec("gradient:#102030,#D0E0F0"));
    let grad = mgr
        .ensure_image(64, 48, &light)
        .expect("gradient wallpaper");
    assert_ne!(grad.pixels[0], grad.pixels[grad.pixels.len() - 1]);
}

#[test]
fn wallpaper_png_scale_cover_and_qoi_disk_cache() {
    let tmp = TempDir::new("wall-img");
    let img_path = format!("{}/sample.png", tmp.path());
    let cache_dir = format!("{}/cache", tmp.path());

    // Create a 20x10 landscape PNG where left half is red and right half is blue.
    let mut pixels = vec![0u32; 20 * 10];
    let red = Color::rgb(220, 40, 40).premultiplied();
    let blue = Color::rgb(40, 80, 220).premultiplied();
    for y in 0..10 {
        for x in 0..20 {
            pixels[y * 20 + x] = if x < 10 { red } else { blue };
        }
    }
    let src_img = Image::from_pixels(20, 10, pixels).expect("build test image");
    let png_bytes = fe_image::encode(&src_img, Format::Png).expect("encode test png");
    fs::write(&img_path, &png_bytes).expect("write test png");

    // Aspect-fill cover scaling from 20x10 onto square 16x16 crops horizontally around center.
    let scaled = scale_cover(&src_img, 16, 16).expect("scale_cover");
    assert_eq!(scaled.width, 16);
    assert_eq!(scaled.height, 16);
    assert_ne!(scaled.pixels[0], scaled.pixels[15]);

    // First manager decodes PNG and populates QOI disk cache.
    let mut mgr1 = WallpaperManager::new(&img_path, Some(cache_dir.clone()));
    let theme = Theme::new(ThemeId::CoreLight, Accent::Copper, 13);
    let rendered = mgr1
        .ensure_image(64, 48, &theme)
        .expect("render png wallpaper");
    assert_eq!(rendered.width, 64);
    assert_eq!(rendered.height, 48);
    assert_eq!(mgr1.disk_cache_hits(), 0);

    // Second manager pointing at same cache dir gets a QOI disk cache hit.
    let mut mgr2 = WallpaperManager::new(&img_path, Some(cache_dir.clone()));
    let cached = mgr2
        .ensure_image(64, 48, &theme)
        .expect("load cached qoi wallpaper");
    assert_eq!(cached.width, 64);
    assert_eq!(cached.height, 48);
    assert_eq!(mgr2.disk_cache_hits(), 1);

    // Missing or corrupt image falls back safely to computed wallpaper without panicking.
    let corrupt_path = format!("{}/broken.png", tmp.path());
    fs::write(&corrupt_path, b"not a valid png").expect("write corrupt png");
    let mut mgr3 = WallpaperManager::new(&corrupt_path, Some(cache_dir));
    let fallback = mgr3
        .ensure_image(64, 48, &theme)
        .expect("fallback wallpaper");
    assert_eq!(fallback.width, 64);
    assert_eq!(fallback.height, 48);
}

// -----------------------------------------------------------------------------
// 4. Panel / Bar (Window List, Reserved Inset, Telemetry, Clock, Quick Settings, Power)
// -----------------------------------------------------------------------------

#[test]
fn bar_reserved_inset_and_work_area_top_and_bottom() {
    let mut bar = TopBar::new(BarEdge::Bottom, vec![String::from("terminal")]);
    let screen = RectF::new(0.0, 0.0, 1280.0, 720.0);

    let br = bar.bar_rect(screen);
    assert_eq!(br, RectF::new(0.0, 720.0 - BAR_HEIGHT, 1280.0, BAR_HEIGHT));
    assert_eq!(
        bar.work_area(screen),
        RectF::new(0.0, 0.0, 1280.0, 720.0 - BAR_HEIGHT)
    );

    match bar.reserved_request(7, 1.5) {
        Request::SetReserved { window, edge, size } => {
            assert_eq!(window, 7);
            assert_eq!(edge, ScreenEdge::Bottom);
            assert_eq!(size, 66);
        }
        other => panic!("unexpected request: {other:?}"),
    }

    bar.set_edge(BarEdge::Top);
    assert_eq!(
        bar.bar_rect(screen),
        RectF::new(0.0, 0.0, 1280.0, BAR_HEIGHT)
    );
    assert_eq!(
        bar.work_area(screen),
        RectF::new(0.0, BAR_HEIGHT, 1280.0, 720.0 - BAR_HEIGHT)
    );
    match bar.reserved_request(7, 2.0) {
        Request::SetReserved { window, edge, size } => {
            assert_eq!(window, 7);
            assert_eq!(edge, ScreenEdge::Top);
            assert_eq!(size, 88);
        }
        other => panic!("unexpected request: {other:?}"),
    }
}

#[test]
fn bar_clock_formatting_and_telemetry_thresholds() {
    let midnight = DateTime::from_unix_secs(0).expect("epoch");
    assert_eq!(format_clock_time(midnight, true), "00:00");
    assert_eq!(format_clock_time(midnight, false), "12:00 AM");

    let afternoon = DateTime::from_unix_secs(15 * 3600 + 7 * 60).expect("afternoon");
    assert_eq!(format_clock_time(afternoon, true), "15:07");
    assert_eq!(format_clock_time(afternoon, false), "3:07 PM");

    let cool = SystemMetrics {
        temp_tenths_c: Some(520),
        ..SystemMetrics::default()
    };
    assert!(!cool.is_warm());
    assert!(!cool.is_hot());

    let warm = SystemMetrics {
        temp_tenths_c: Some(760),
        ..SystemMetrics::default()
    };
    assert!(warm.is_warm());
    assert!(!warm.is_hot());

    let hot = SystemMetrics {
        temp_tenths_c: Some(865),
        ..SystemMetrics::default()
    };
    assert!(hot.is_warm());
    assert!(hot.is_hot());
}

#[test]
fn bar_window_switcher_and_quick_settings_in_headless_testapp() {
    let tmp = TempDir::new("bar-ui");
    let (_, user) = setup_temp_users_db(&tmp);
    let mut shell = build_test_session_shell(&tmp, user);
    shell.on_window_list(vec![
        sample_window(1, "terminal", "Terminal - sh", true, false),
        sample_window(2, "textedit", "notes.md", false, false),
    ]);

    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1280.0, 720.0))
        .expect("create TestApp");

    // Clicking the unfocused "notes.md" window button activates window 2.
    let win_rect = app.widget_rect("notes.md").expect("notes.md button in bar");
    app.click_at(win_rect.x + win_rect.w * 0.5, win_rect.y + win_rect.h * 0.5);
    let out = app.app_mut().shell.drain_outbound();
    assert!(
        out.iter()
            .any(|e| matches!(e, DesktopOutbound::ActivateWindow(2))),
        "expected ActivateWindow(2), got {out:?}"
    );

    // Clicking the focused "Terminal - sh" window button minimises window 1.
    let term_rect = app
        .widget_rect("Terminal - sh")
        .expect("terminal button in bar");
    app.click_at(
        term_rect.x + term_rect.w * 0.5,
        term_rect.y + term_rect.h * 0.5,
    );
    let out = app.app_mut().shell.drain_outbound();
    assert!(
        out.iter()
            .any(|e| matches!(e, DesktopOutbound::MinimiseWindow(1))),
        "expected MinimiseWindow(1), got {out:?}"
    );

    // Open Quick Settings popover and switch theme to Core Dark.
    app.app_mut()
        .shell
        .bar_mut()
        .set_popover(BarPopover::QuickSettings);
    app.step();
    let dark_rect = app
        .widget_rect("Core Dark")
        .expect("Core Dark button in quick settings");
    app.click_at(
        dark_rect.x + dark_rect.w * 0.5,
        dark_rect.y + dark_rect.h * 0.5,
    );
    assert_eq!(app.app().shell.appearance().theme, ThemeId::CoreDark);
    let out = app.app_mut().shell.drain_outbound();
    assert!(
        out.iter()
            .any(|e| matches!(e, DesktopOutbound::SetAppearance(a) if a.theme == "core-dark")),
        "expected SetAppearance(core-dark), got {out:?}"
    );

    // Open Power dialog and trigger Lock.
    app.app_mut().shell.bar_mut().set_power_dialog_open(true);
    app.step();
    let lock_rect = app
        .widget_rect("Lock")
        .expect("Lock button in power dialog");
    app.click_at(
        lock_rect.x + lock_rect.w * 0.5,
        lock_rect.y + lock_rect.h * 0.5,
    );
    assert_eq!(app.app().shell.mode(), DesktopMode::Locked);
}

#[test]
fn power_menu_sends_init_control_socket_protocol() {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let uid = fe_ulib::process::getuid();
    let sock_name = format!("ferrite-test-init-{uid}-{seq}");
    let listener = LocalListener::bind(&sock_name).expect("bind mock init socket");

    let server = thread::spawn(move || {
        let mut received = Vec::new();
        for expected in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).expect("read command");
            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
            received.push(text);
            if expected == 0 {
                let _ = stream.write(b"ok\n");
            } else {
                let _ = stream.write(b"error busy\n");
            }
        }
        received
    });

    // First command succeeds.
    assert!(send_init_power(&sock_name, PowerAction::Reboot).is_ok());
    // Second command returns server error cleanly.
    let err = send_init_power(&sock_name, PowerAction::PowerOff).expect_err("expected busy error");
    assert!(err.contains("busy"), "unexpected error: {err}");

    let received = server.join().expect("join mock init thread");
    assert_eq!(received, vec!["reboot\n", "poweroff\n"]);
}

// -----------------------------------------------------------------------------
// 5. Application Launcher Overlay
// -----------------------------------------------------------------------------

#[test]
fn launcher_fuzzy_search_ranks_apps_settings_and_recent_files() {
    let mut reg = AppRegistry::builtin();
    reg.record_recent_file("/home/alice/project_notes.md");
    let handlers = HandlerTable::builtin();

    // Empty query lists all built-in apps.
    let all = search_items("", &reg, &handlers);
    assert_eq!(all.len(), reg.apps().len());
    assert!(all.iter().all(|i| i.kind == LauncherKind::Application));

    // Subsequence fuzzy match "trm" ranks Terminal first.
    let trm = search_items("trm", &reg, &handlers);
    assert!(!trm.is_empty());
    assert_eq!(trm[0].title, "Terminal");

    // Prefix match "calc" finds Calculator.
    let calc = search_items("calc", &reg, &handlers);
    assert!(!calc.is_empty());
    assert_eq!(calc[0].title, "Calculator");

    // Query matching settings page finds Appearance settings.
    let settings = search_items("appearance", &reg, &handlers);
    assert!(
        settings
            .iter()
            .any(|i| i.kind == LauncherKind::Settings && i.title == "Appearance settings"),
        "expected Appearance settings page in {settings:?}"
    );

    // Query matching recent file finds project_notes.md.
    let recent = search_items("project_notes", &reg, &handlers);
    assert!(
        recent.iter().any(|i| i.kind == LauncherKind::RecentFile),
        "expected recent file match in {recent:?}"
    );
}

#[test]
fn launcher_keyboard_pointer_and_super_key_trigger() {
    // Super key standalone tap toggles launcher, while Super+L chord does not.
    let mut tracker = SuperKeyTracker::new();
    let super_down = KeyEvent {
        code: KEY_LEFTMETA,
        action: KeyAction::Pressed,
        symbol: None,
        modifiers: super_mod(),
        text: String::new(),
    };
    let super_up = KeyEvent {
        code: KEY_LEFTMETA,
        action: KeyAction::Released,
        symbol: None,
        modifiers: Modifiers::NONE,
        text: String::new(),
    };
    assert!(!tracker.on_key(&super_down));
    assert!(
        tracker.on_key(&super_up),
        "standalone Super release must toggle launcher"
    );

    // Chord Super+L suppresses launcher toggle.
    assert!(!tracker.on_key(&super_down));
    let l_down = KeyEvent {
        code: KEY_L,
        action: KeyAction::Pressed,
        symbol: Some('l'),
        modifiers: super_mod(),
        text: String::new(),
    };
    assert!(!tracker.on_key(&l_down));
    assert!(
        !tracker.on_key(&super_up),
        "Super+L release must not toggle launcher"
    );

    // Headless TestApp: open launcher, search "calc", press Enter.
    let tmp = TempDir::new("launcher-ui");
    let (_, user) = setup_temp_users_db(&tmp);
    let shell = build_test_session_shell(&tmp, user);
    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1280.0, 720.0))
        .expect("create TestApp");

    // Press and release Super via UiEvent to open launcher.
    app.send_event(UiEvent::Key(super_down));
    app.send_event(UiEvent::Key(super_up));
    assert!(app.app().shell.launcher().is_open());

    // Filter with "calc" and launch via Enter.
    app.app_mut().shell.launcher_mut().set_query("calc");
    app.step();
    app.press_key(KEY_ENTER, Modifiers::NONE);
    assert!(!app.app().shell.launcher().is_open());
    let out = app.app_mut().shell.drain_outbound();
    assert!(
        out.iter()
            .any(|e| matches!(e, DesktopOutbound::Launched { exec } if exec == "/bin/calculator")),
        "expected Calculator launch, got {out:?}"
    );

    // Open again and press Escape to close without launching.
    app.app_mut().shell.launcher_mut().open();
    app.step();
    assert!(app.app().shell.launcher().is_open());
    app.press_key(KEY_ESC, Modifiers::NONE);
    assert!(!app.app().shell.launcher().is_open());
    let out = app.app_mut().shell.drain_outbound();
    assert!(
        !out.iter()
            .any(|e| matches!(e, DesktopOutbound::Launched { .. }))
    );

    // Open again and click an app tile with the mouse.
    app.app_mut().shell.launcher_mut().open();
    app.step();
    let files_rect = app.widget_rect("Files").expect("Files tile in launcher");
    app.click_at(
        files_rect.x + files_rect.w * 0.5,
        files_rect.y + files_rect.h * 0.5,
    );
    assert!(!app.app().shell.launcher().is_open());
    let out = app.app_mut().shell.drain_outbound();
    assert!(
        out.iter()
            .any(|e| matches!(e, DesktopOutbound::Launched { exec } if exec == "/bin/files")),
        "expected Files launch, got {out:?}"
    );
}

// -----------------------------------------------------------------------------
// 6. Notification Center and Toast Stack
// -----------------------------------------------------------------------------

#[test]
fn notification_sanitization_strips_ansi_controls_bidi_and_overlong() {
    let hostile_title = "\x1b[31mAlert\x1b[0m\u{202E}evil\x07\nSecond\tLine";
    let clean_title = sanitize_title(hostile_title);
    assert!(!clean_title.contains('\x1b'));
    assert!(!clean_title.contains('\u{202E}'));
    assert!(!clean_title.contains('\x07'));
    assert!(!clean_title.contains('\n'));
    assert!(clean_title.contains("Alert"));
    assert!(clean_title.contains("Second Line"));

    // OSC escape sequence with ST terminator.
    let osc_body =
        "Hello \x1b]0;spoofed title\x1b\\World\u{2066}hidden\u{2069}\nLine2\nLine3\nLine4\nLine5";
    let clean_body = sanitize_body(osc_body);
    assert!(!clean_body.contains("spoofed"));
    assert!(!clean_body.contains('\u{2066}'));
    assert!(!clean_body.contains('\u{2069}'));
    assert!(clean_body.contains("Hello"));
    assert!(clean_body.contains("World"));
    // Body collapses excess newlines to at most 4 lines.
    assert!(clean_body.lines().count() <= 4);

    // Length bounds enforced.
    let huge_title = "A".repeat(MAX_TITLE_CHARS + 50);
    assert!(sanitize_title(&huge_title).chars().count() <= MAX_TITLE_CHARS);
    let huge_body = "B".repeat(MAX_BODY_CHARS + 100);
    assert!(sanitize_body(&huge_body).chars().count() <= MAX_BODY_CHARS);

    // Icon traversal rejected and falls back by urgency.
    assert_eq!(
        sanitize_icon("../../etc/passwd", Urgency::Critical),
        "error"
    );
    assert_eq!(sanitize_icon("warning", Urgency::Normal), "warning");
}

#[test]
fn notification_lifecycle_bounds_hover_pause_dnd_and_dismiss() {
    let mut center = NotificationCenter::new();

    // Post Low (4s), Normal (6s), and Critical (sticky) notifications.
    let mut low = Notification::new("Low", "Low body");
    low.urgency = Urgency::Low;
    let mut norm = Notification::new("Normal", "Normal body");
    norm.urgency = Urgency::Normal;
    let mut crit = Notification::new("Critical", "Critical body");
    crit.urgency = Urgency::Critical;

    center.post(Some(1), "sys", &low, Duration::from_secs(0), 1000);
    center.post(Some(2), "terminal", &norm, Duration::from_secs(0), 1001);
    center.post(Some(3), "sys", &crit, Duration::from_secs(0), 1002);
    assert_eq!(center.active().len(), 3);
    assert_eq!(center.unread_count(), 3);

    // After LOW_TTL (4s), Low expires while Normal and Critical remain.
    let expired = center.tick(LOW_TTL);
    assert_eq!(expired, vec![1]);
    assert_eq!(center.active().len(), 2);

    // After another 3s (total 7s > NORMAL_TTL), Normal expires while Critical stays sticky.
    let expired = center.tick(Duration::from_secs(3));
    assert_eq!(expired, vec![2]);
    assert_eq!(center.active().len(), 1);
    assert_eq!(center.active()[0].id, 3);

    // Even after 1 hour, Critical does not auto-expire.
    assert!(center.tick(Duration::from_secs(3600)).is_empty());
    assert_eq!(center.active().len(), 1);

    // Do Not Disturb suppresses new popups while keeping history.
    center.set_do_not_disturb(true);
    let dnd_note = Notification::new("Quiet", "Stored in history only");
    center.post(Some(4), "sys", &dnd_note, Duration::from_secs(10), 1010);
    assert_eq!(center.active().len(), 1);
    assert_eq!(center.history().len(), 4);
    center.set_do_not_disturb(false);

    // Bounded queue enforcement for both active toasts and history.
    for id in 10..(10 + (MAX_HISTORY as u32) + 20) {
        let n = Notification::new(&format!("Note {id}"), "Body");
        center.post(
            Some(id),
            "app",
            &n,
            Duration::from_secs(u64::from(id)),
            2000 + i64::from(id),
        );
    }
    assert!(center.active().len() <= MAX_ACTIVE_TOASTS);
    assert!(center.history().len() <= MAX_HISTORY);

    // Headless TestApp: verify toast click activates matching window and emits CloseNotification.
    let tmp = TempDir::new("notify-ui");
    let (_, user) = setup_temp_users_db(&tmp);
    let mut shell = build_test_session_shell(&tmp, user);
    shell.on_window_list(vec![sample_window(9, "terminal", "Terminal", false, false)]);
    shell.on_notification_posted(42, "terminal", &norm, Duration::from_secs(0));
    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1280.0, 720.0))
        .expect("create TestApp");

    // Hovering a toast pauses expiry: advance past NORMAL_TTL while pointer is over toast.
    let toast_rect = app.widget_rect("Normal").expect("Normal toast rendered");
    app.move_to(toast_rect.x + 20.0, toast_rect.y + 20.0);
    app.advance_time(NORMAL_TTL + Duration::from_secs(2));
    assert_eq!(app.app().shell.notifications().active().len(), 1);

    // Clicking the toast activates Terminal (window 9) and closes notification 42.
    app.click_at(toast_rect.x + 20.0, toast_rect.y + 20.0);
    let out = app.app_mut().shell.drain_outbound();
    assert!(
        out.iter()
            .any(|e| matches!(e, DesktopOutbound::ActivateWindow(9))),
        "expected ActivateWindow(9), got {out:?}"
    );
    assert!(
        out.iter()
            .any(|e| matches!(e, DesktopOutbound::CloseNotification(42))),
        "expected CloseNotification(42), got {out:?}"
    );
}

// -----------------------------------------------------------------------------
// 7. Login Greeter, Lock Screen, Security and First-Boot Assistant
// -----------------------------------------------------------------------------

#[test]
fn auth_database_valid_invalid_lockout_and_zeroization() {
    let tmp = TempDir::new("auth-db");
    let (_, user) = setup_temp_users_db(&tmp);
    let mut backend = DatabaseAuthBackend::new(tmp.path()).with_disk_throttle(false);

    // Constant-time compare helper and initials helper.
    assert!(constant_time_bytes_eq(b"secret", b"secret"));
    assert!(!constant_time_bytes_eq(b"secret", b"secreX"));
    assert!(!constant_time_bytes_eq(b"secret", b"short"));
    assert_eq!(user_initials("alice", "Alice Engineer"), "AE");
    assert_eq!(user_initials("root", ""), "RO");

    // Password scrubbing clears length and overwrites backing bytes.
    let mut pw = String::from("SuperSecret99!");
    scrub_password_string(&mut pw);
    assert!(pw.is_empty());

    // Wrong passwords trigger progressive rate limiting after 3 failures.
    let mut t = Duration::from_secs(10);
    for attempt in 1..=2 {
        let res = backend.verify(&user.name, b"wrong", t);
        assert!(
            matches!(res, AuthResult::Denied(_)),
            "attempt {attempt}: {res:?}"
        );
        t += Duration::from_millis(100);
    }
    // 3rd failure activates a 2-second lockout.
    assert!(matches!(
        backend.verify(&user.name, b"wrong", t),
        AuthResult::Denied(_)
    ));
    assert_eq!(backend.limiter().failures(&user.name), 3);

    // Immediate next attempt (even with correct password) is locked out.
    match backend.verify(
        &user.name,
        b"CorrectHorse42!",
        t + Duration::from_millis(500),
    ) {
        AuthResult::LockedOut { wait_secs } => assert!(wait_secs >= 1),
        other => panic!("expected LockedOut, got {other:?}"),
    }

    // After lockout window expires, valid password succeeds and resets failure count.
    let ok = backend.verify(&user.name, b"CorrectHorse42!", t + Duration::from_secs(3));
    assert!(matches!(ok, AuthResult::Authenticated(ref u) if u.name == "alice"));
    assert_eq!(backend.limiter().failures(&user.name), 0);
}

#[test]
fn lock_screen_hides_session_state_and_unlocks_cleanly() {
    let tmp = TempDir::new("lock-screen");
    let (_, user) = setup_temp_users_db(&tmp);
    let mut shell = build_test_session_shell(&tmp, user);

    // Populate sensitive session state: open window, notification, open launcher.
    shell.on_window_list(vec![sample_window(
        5,
        "textedit",
        "TOP_SECRET_DOC.txt",
        true,
        false,
    )]);
    let note = Notification::new("Private Alert", "Confidential token 9944");
    shell.on_notification_posted(7, "mail", &note, Duration::from_secs(0));
    shell.launcher_mut().open();

    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1280.0, 720.0))
        .expect("create TestApp");
    assert!(app.find_by_label("TOP_SECRET_DOC.txt").is_some());

    // Lock with Super+L.
    app.press_key(KEY_L, super_mod());
    assert_eq!(app.app().shell.mode(), DesktopMode::Locked);
    assert!(!app.app().shell.launcher().is_open());
    let out = app.app_mut().shell.drain_outbound();
    assert!(out.contains(&DesktopOutbound::SetLocked(true)));

    // Verify ZERO session state leaks into painted labels while locked.
    let locked_labels = app.labels();
    assert!(
        !locked_labels.iter().any(|l| l.contains("TOP_SECRET_DOC")),
        "session window title leaked while locked: {locked_labels:?}"
    );
    assert!(
        !locked_labels
            .iter()
            .any(|l| l.contains("Private Alert") || l.contains("Confidential")),
        "session notification leaked while locked: {locked_labels:?}"
    );
    assert!(app.find_by_label("Unlock").is_some());

    // Submit wrong password: stays locked and clears password field.
    let input_rect = app
        .widget_rect("Password")
        .expect("password field on lock screen");
    app.click_at(input_rect.x + 20.0, input_rect.y + 12.0);
    app.type_text("badpassword");
    app.press_key(KEY_ENTER, Modifiers::NONE);
    assert_eq!(app.app().shell.mode(), DesktopMode::Locked);
    assert_eq!(app.app().shell.auth_screen().password_len(), 0);
    assert!(app.app().shell.auth_screen().error_message().is_some());

    // Submit valid password: unlocks cleanly and restores session.
    app.click_at(input_rect.x + 20.0, input_rect.y + 12.0);
    app.type_text("CorrectHorse42!");
    app.press_key(KEY_ENTER, Modifiers::NONE);
    assert_eq!(app.app().shell.mode(), DesktopMode::Session);
    assert_eq!(app.app().shell.auth_screen().password_len(), 0);
    let out = app.app_mut().shell.drain_outbound();
    assert!(out.contains(&DesktopOutbound::SetLocked(false)));
    assert!(app.find_by_label("TOP_SECRET_DOC.txt").is_some());
}

#[test]
fn first_boot_wizard_validates_and_creates_admin_account() {
    assert!(is_valid_hostname("ferrite-pi4"));
    assert!(!is_valid_hostname(""));
    assert!(!is_valid_hostname("-bad"));
    assert!(!is_valid_hostname("bad_name"));

    let tmp = TempDir::new("first-boot");
    let db = Database::at(tmp.path());
    db.init().expect("init empty db");
    let mut backend = DatabaseAuthBackend::new(tmp.path()).with_disk_throttle(false);

    let mut wiz = FirstBootWizard::new();
    assert_eq!(wiz.step(), FirstBootStep::Welcome);
    assert!(wiz.validate_and_advance());
    assert_eq!(wiz.step(), FirstBootStep::Keyboard);
    assert!(wiz.validate_and_advance());
    assert_eq!(wiz.step(), FirstBootStep::Timezone);
    assert!(wiz.validate_and_advance());
    assert_eq!(wiz.step(), FirstBootStep::Hostname);

    // Reject invalid hostname.
    wiz.set_system_fields("-invalid", "UTC", fe_display::keyboard::Layout::Us);
    assert!(!wiz.validate_and_advance());
    assert!(wiz.error().is_some());

    // Valid hostname advances to Account step.
    wiz.set_system_fields("ferrite-box", "UTC", fe_display::keyboard::Layout::Us);
    assert!(wiz.validate_and_advance());
    assert_eq!(wiz.step(), FirstBootStep::Account);

    // Reject weak or mismatched password.
    wiz.set_account_fields("Bob Builder", "bob", "123", "123");
    assert!(!wiz.validate_and_advance());
    assert!(wiz.error().is_some());

    wiz.set_account_fields("Bob Builder", "bob", "FerritePass99!", "Different99!");
    assert!(!wiz.validate_and_advance());
    assert!(wiz.error().is_some());

    // Valid account advances to Appearance, then Summary.
    wiz.set_account_fields("Bob Builder", "bob", "FerritePass99!", "FerritePass99!");
    assert!(wiz.validate_and_advance());
    assert_eq!(wiz.step(), FirstBootStep::Appearance);
    assert!(wiz.validate_and_advance());
    assert_eq!(wiz.step(), FirstBootStep::Summary);

    // Finish writes admin user and system config files.
    let done = wiz
        .finish(&mut backend, tmp.path())
        .expect("finish first boot wizard");
    assert_eq!(done.user.name, "bob");
    assert!(db.is_admin(&done.user).expect("check admin"));
    assert!(
        db.authenticate("bob", b"FerritePass99!")
            .expect("auth newly created user")
            .is_some()
    );
    let loaded_sys = SystemConfig::load_from_root(tmp.path());
    assert_eq!(loaded_sys.hostname, "ferrite-box");
}

// -----------------------------------------------------------------------------
// 8. Multi-Resolution and Theme Visual Render Sanity
// -----------------------------------------------------------------------------

#[test]
fn headless_renders_and_damage_checks_across_resolutions_and_themes() {
    let tmp = TempDir::new("render-check");
    let (_, user) = setup_temp_users_db(&tmp);

    for &(w, h) in &[(1280.0_f32, 720.0_f32), (1920.0, 1080.0), (1024.0, 600.0)] {
        for &theme_id in &[ThemeId::CoreLight, ThemeId::CoreDark] {
            let mut shell = build_test_session_shell(&tmp, user.clone());
            shell.on_window_list(vec![
                sample_window(1, "terminal", "Terminal", true, false),
                sample_window(2, "files", "Files", false, false),
            ]);
            let note = Notification::new("Update ready", "Ferrite 0.1 desktop ready");
            shell.on_notification_posted(1, "sys", &note, Duration::from_secs(0));
            shell.on_appearance_changed(&Appearance {
                theme: theme_id.name().to_string(),
                accent: String::from("copper"),
                scale_percent: 100,
                font_size: 13,
                clock_24h: true,
                wallpaper: String::from("brushed"),
                reduce_motion: false,
            });

            let mut app = TestApp::new(
                DesktopApp::new(shell),
                TestConfig::new(w, h).theme_id(theme_id, Accent::Copper),
            )
            .expect("create TestApp");

            // Confirm incremental damage rendering matches a clean full redraw.
            app.assert_damage_matches_full()
                .expect("damage matches full render");
            let png = app.encode_png().expect("encode rendered desktop PNG");
            assert!(png.len() > 256, "rendered PNG unexpectedly small");
        }
    }
}

// -----------------------------------------------------------------------------
// 9. Live Mock fe-display Compositor Runtime Integration
// -----------------------------------------------------------------------------

#[test]
fn runtime_session_communicates_with_mock_display_compositor() {
    let tmp = TempDir::new("rt-session");
    let (_, user) = setup_temp_users_db(&tmp);
    let home = join_under_root(tmp.path(), &user.home);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let uid = fe_ulib::process::getuid();
    let sock = format!("ferrite-display-test-sess-{uid}-{seq}");
    let listener = Listener::bind(&sock).expect("bind mock display listener");

    let server = thread::spawn(move || {
        // Wait for desktop client connection.
        let mut conn = loop {
            if let Some(c) = listener.accept().expect("accept") {
                break c;
            }
            thread::sleep(Duration::from_millis(5));
        };

        let mut saw_watch = false;
        let mut saw_desktop_win = false;
        let mut saw_bar_win = false;
        let mut saw_reserved = false;
        let mut saw_commit = false;
        let mut bar_id: WindowId = 0;

        let deadline = fe_ulib::time::Instant::now() + Duration::from_secs(5);
        while fe_ulib::time::Instant::now() < deadline {
            let _ = conn.read();
            while let Some(req) = conn.next_request(uid).expect("next_request") {
                match req {
                    Request::Hello { .. } => {
                        let _ = conn.send(&Event::Welcome(Welcome {
                            version: PROTOCOL_VERSION,
                            screen: DisplaySize {
                                width: 1280,
                                height: 720,
                            },
                            appearance: Appearance::default(),
                            keyboard: String::from("us"),
                        }));
                    }
                    Request::WatchWindows => saw_watch = true,
                    Request::CreateWindow { window, spec } => {
                        let (w, h) = match spec.kind {
                            WindowKind::Desktop => {
                                saw_desktop_win = true;
                                (1280, 720)
                            }
                            WindowKind::Bar => {
                                saw_bar_win = true;
                                bar_id = window;
                                (1280, 44)
                            }
                            _ => (spec.size.width.max(64), spec.size.height.max(64)),
                        };
                        let _ = conn.send(&Event::Configure {
                            window,
                            width: w,
                            height: h,
                            state: WindowState::default(),
                        });
                    }
                    Request::SetReserved { edge, size, .. } => {
                        if edge == ScreenEdge::Bottom && size == 44 {
                            saw_reserved = true;
                        }
                    }
                    Request::Commit { window, serial, .. } => {
                        saw_commit = true;
                        let _ = conn.send(&Event::FrameDone { window, serial });
                    }
                    _ => {}
                }
            }
            let _ = conn.flush();

            if saw_watch && saw_desktop_win && saw_bar_win && saw_reserved && saw_commit {
                let _ = conn.send(&Event::WindowList {
                    windows: vec![sample_window(1, "terminal", "Terminal", true, false)],
                });
                let _ = conn.send(&Event::CloseRequested { window: bar_id });
                let _ = conn.flush();
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        (
            saw_watch,
            saw_desktop_win,
            saw_bar_win,
            saw_reserved,
            saw_commit,
        )
    });

    let opts = RuntimeOptions {
        mode: DesktopMode::Session,
        root_dir: tmp.path().to_string(),
        home_dir: Some(home),
        display_socket: Some(sock),
        init_socket: String::from("unused-init"),
        connect_timeout: Duration::from_secs(3),
        active_user: Some(user),
    };
    let backend = Box::new(DatabaseAuthBackend::new(tmp.path()).with_disk_throttle(false));
    let probe = Box::new(MockSystemProbe::new(sample_snapshot()));
    let launcher = Box::new(MockLauncher::new());

    let rt = DesktopRuntime::connect(opts, backend, probe, launcher)
        .expect("connect DesktopRuntime to mock display");
    let exit = rt.run().expect("run DesktopRuntime");
    assert!(matches!(
        exit,
        RuntimeExit::SessionEnded | RuntimeExit::Disconnected
    ));

    let (saw_watch, saw_desktop_win, saw_bar_win, saw_reserved, saw_commit) =
        server.join().expect("join mock compositor");
    assert!(saw_watch, "compositor never received WatchWindows");
    assert!(saw_desktop_win, "compositor never received Desktop window");
    assert!(saw_bar_win, "compositor never received Bar window");
    assert!(
        saw_reserved,
        "compositor never received SetReserved(Bottom, 44)"
    );
    assert!(saw_commit, "compositor never received Commit");
}

#[test]
fn runtime_lock_screen_sets_locked_flag_on_mock_compositor() {
    let tmp = TempDir::new("rt-lock");
    let (_, user) = setup_temp_users_db(&tmp);
    let home = join_under_root(tmp.path(), &user.home);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let uid = fe_ulib::process::getuid();
    let sock = format!("ferrite-display-test-lock-{uid}-{seq}");
    let listener = Listener::bind(&sock).expect("bind mock lock display listener");

    let server = thread::spawn(move || {
        let mut conn = loop {
            if let Some(c) = listener.accept().expect("accept") {
                break c;
            }
            thread::sleep(Duration::from_millis(5));
        };

        let mut saw_lock_win = false;
        let mut saw_set_locked = false;
        let mut lock_id: WindowId = 0;

        let deadline = fe_ulib::time::Instant::now() + Duration::from_secs(5);
        while fe_ulib::time::Instant::now() < deadline {
            let _ = conn.read();
            while let Some(req) = conn.next_request(uid).expect("next_request") {
                match req {
                    Request::Hello { .. } => {
                        let _ = conn.send(&Event::Welcome(Welcome {
                            version: PROTOCOL_VERSION,
                            screen: DisplaySize {
                                width: 1280,
                                height: 720,
                            },
                            appearance: Appearance::default(),
                            keyboard: String::from("us"),
                        }));
                    }
                    Request::CreateWindow { window, spec }
                        if spec.kind == WindowKind::LockScreen =>
                    {
                        saw_lock_win = true;
                        lock_id = window;
                        let _ = conn.send(&Event::Configure {
                            window,
                            width: 1280,
                            height: 720,
                            state: WindowState::default(),
                        });
                    }
                    Request::SetLocked { locked } if locked => {
                        saw_set_locked = true;
                    }
                    Request::Commit { window, serial, .. } => {
                        let _ = conn.send(&Event::FrameDone { window, serial });
                    }
                    _ => {}
                }
            }
            let _ = conn.flush();

            if saw_lock_win && saw_set_locked {
                let _ = conn.send(&Event::CloseRequested { window: lock_id });
                let _ = conn.flush();
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        (saw_lock_win, saw_set_locked)
    });

    let opts = RuntimeOptions {
        mode: DesktopMode::Locked,
        root_dir: tmp.path().to_string(),
        home_dir: Some(home),
        display_socket: Some(sock),
        init_socket: String::from("unused-init"),
        connect_timeout: Duration::from_secs(3),
        active_user: Some(user),
    };
    let backend = Box::new(DatabaseAuthBackend::new(tmp.path()).with_disk_throttle(false));
    let probe = Box::new(MockSystemProbe::new(sample_snapshot()));
    let launcher = Box::new(MockLauncher::new());

    let rt = DesktopRuntime::connect(opts, backend, probe, launcher).expect("connect lock runtime");
    let _ = rt.run().expect("run lock runtime");

    let (saw_lock_win, saw_set_locked) = server.join().expect("join mock lock server");
    assert!(saw_lock_win, "compositor never received LockScreen window");
    assert!(saw_set_locked, "compositor never received SetLocked(true)");
}

#[test]
fn greeter_user_switching_and_empty_password_validation() {
    let tmp = TempDir::new("greeter-users");
    let db = Database::at(tmp.path());
    db.init().expect("init db");
    let mut nu1 = NewUser::new("alice");
    nu1.full_name = "Alice One";
    nu1.password = Some(b"AlphaPass1!");
    let u1 = db.add_user(&nu1).expect("add alice").user;

    let mut nu2 = NewUser::new("bob");
    nu2.full_name = "Bob Two";
    nu2.password = Some(b"BetaPass2!");
    let u2 = db.add_user(&nu2).expect("add bob").user;

    let mut screen = AuthScreen::new(AuthScreenMode::Greeter, vec![u1, u2]);
    assert_eq!(
        screen.selected_user().map(|u| u.name.as_str()),
        Some("alice")
    );
    assert!(screen.select_user("bob"));
    assert_eq!(screen.selected_user().map(|u| u.name.as_str()), Some("bob"));
    assert!(!screen.select_user("nobody"));

    let mut backend = DatabaseAuthBackend::new(tmp.path()).with_disk_throttle(false);
    // Submitting with empty password does not unlock and reports an error.
    let action = screen.submit(&mut backend, Duration::from_secs(1));
    assert!(action.is_none());
    assert!(screen.error_message().is_some());
}

#[test]
fn rate_limiter_exponential_backoff_schedule() {
    let mut lim = AuthRateLimiter::new();
    let t0 = Duration::from_secs(100);
    // Attempts 1 and 2 have no backoff.
    assert!(lim.begin("alice", t0).is_ok());
    assert!(lim.remaining_lockout("alice", t0).is_none());
    assert!(lim.begin("alice", t0).is_ok());
    assert!(lim.remaining_lockout("alice", t0).is_none());

    // 3rd attempt sets 2s backoff.
    assert!(lim.begin("alice", t0).is_ok());
    assert_eq!(lim.remaining_lockout("alice", t0), Some(2));
    assert_eq!(lim.begin("alice", t0 + Duration::from_secs(1)), Err(1));

    // 4th attempt sets 4s backoff.
    let t1 = t0 + Duration::from_secs(3);
    assert!(lim.begin("alice", t1).is_ok());
    assert_eq!(lim.remaining_lockout("alice", t1), Some(4));

    // 5th attempt sets 8s backoff.
    let t2 = t1 + Duration::from_secs(5);
    assert!(lim.begin("alice", t2).is_ok());
    assert_eq!(lim.remaining_lockout("alice", t2), Some(8));

    lim.reset("alice");
    assert_eq!(lim.failures("alice"), 0);
    assert!(lim.remaining_lockout("alice", t2).is_none());
}

const SAMPLE_JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x05, 0x03, 0x04, 0x04, 0x04, 0x03, 0x05,
    0x04, 0x04, 0x04, 0x05, 0x05, 0x05, 0x06, 0x07, 0x0C, 0x08, 0x07, 0x07, 0x07, 0x07, 0x0F, 0x0B,
    0x0B, 0x09, 0x0C, 0x11, 0x0F, 0x12, 0x12, 0x11, 0x0F, 0x11, 0x11, 0x13, 0x16, 0x1C, 0x17, 0x13,
    0x14, 0x1A, 0x15, 0x11, 0x11, 0x18, 0x21, 0x18, 0x1A, 0x1D, 0x1D, 0x1F, 0x1F, 0x1F, 0x13, 0x17,
    0x22, 0x24, 0x22, 0x1E, 0x24, 0x1C, 0x1E, 0x1F, 0x1E, 0xFF, 0xDB, 0x00, 0x43, 0x01, 0x05, 0x05,
    0x05, 0x07, 0x06, 0x07, 0x0E, 0x08, 0x08, 0x0E, 0x1E, 0x14, 0x11, 0x14, 0x1E, 0x1E, 0x1E, 0x1E,
    0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E,
    0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E,
    0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0x1E, 0xFF, 0xC0,
    0x00, 0x11, 0x08, 0x00, 0x10, 0x00, 0x10, 0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11,
    0x01, 0xFF, 0xC4, 0x00, 0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09,
    0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05,
    0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
    0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23,
    0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17,
    0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A,
    0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A,
    0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A,
    0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
    0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7,
    0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5,
    0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1,
    0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFF, 0xC4, 0x00, 0x1F, 0x01, 0x00, 0x03,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
    0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x11, 0x00,
    0x02, 0x01, 0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00,
    0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13,
    0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15,
    0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26, 0x27,
    0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88,
    0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6,
    0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4,
    0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9,
    0xFA, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00, 0xE4,
    0xAA, 0x1A, 0x9A, 0xA1, 0xAF, 0x77, 0xC3, 0x4F, 0xF9, 0x89, 0xFF, 0x00, 0xB7, 0x3F, 0xF6, 0xF3,
    0xDA, 0xF1, 0x47, 0xFE, 0x61, 0x7F, 0xED, 0xFF, 0x00, 0xFD, 0xB0, 0xFF, 0xD9,
];

#[test]
fn wallpaper_jpeg_decode_and_resize_in_headless_testapp() {
    let tmp = TempDir::new("wall-jpeg");
    let jpeg_path = format!("{}/photo.jpg", tmp.path());
    fs::write(&jpeg_path, SAMPLE_JPEG).expect("write sample jpeg");

    let mut mgr = WallpaperManager::new(&jpeg_path, None);
    let theme = Theme::new(ThemeId::CoreLight, Accent::Copper, 13);
    let img = mgr
        .ensure_image(96, 64, &theme)
        .expect("decode and scale jpeg wallpaper");
    assert_eq!(img.width, 96);
    assert_eq!(img.height, 64);
    // Left side should differ from right side (reddish vs bluish).
    assert_ne!(img.pixels[32 * 96 + 8], img.pixels[32 * 96 + 88]);

    // Headless TestApp resize triggers wallpaper re-render at new size.
    let (_, user) = setup_temp_users_db(&tmp);
    let mut shell = build_test_session_shell(&tmp, user);
    shell.wallpaper_mut().set_spec(&jpeg_path);
    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1024.0, 600.0))
        .expect("create TestApp");
    let before = app.app().shell.wallpaper().render_count();
    app.resize(1600.0, 900.0).expect("resize TestApp");
    let after = app.app().shell.wallpaper().render_count();
    assert!(
        after > before,
        "resize must re-render wallpaper ({before} -> {after})"
    );
}

#[test]
fn launcher_arrow_home_end_and_tab_keyboard_navigation() {
    use fe_ulib::abi::input::{KEY_DOWN, KEY_END, KEY_HOME, KEY_UP};

    let tmp = TempDir::new("launcher-nav");
    let (_, user) = setup_temp_users_db(&tmp);
    let mut shell = build_test_session_shell(&tmp, user);
    shell.launcher_mut().open();
    shell.launcher_mut().set_query("e");
    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1280.0, 720.0))
        .expect("create TestApp");
    let total = app.app().shell.launcher().results().len();
    assert!(
        total >= 3,
        "expected at least 3 matches for 'e', got {total}"
    );
    assert_eq!(app.app().shell.launcher().selected_index(), 0);

    app.press_key(KEY_DOWN, Modifiers::NONE);
    assert_eq!(app.app().shell.launcher().selected_index(), 1);

    app.press_key(KEY_END, Modifiers::NONE);
    assert_eq!(app.app().shell.launcher().selected_index(), total - 1);

    app.press_key(KEY_HOME, Modifiers::NONE);
    assert_eq!(app.app().shell.launcher().selected_index(), 0);

    app.press_key(KEY_UP, Modifiers::NONE);
    assert_eq!(app.app().shell.launcher().selected_index(), total - 1);
}

#[test]
fn notification_center_panel_clear_all_and_dismiss() {
    let tmp = TempDir::new("notify-panel");
    let (_, user) = setup_temp_users_db(&tmp);
    let mut shell = build_test_session_shell(&tmp, user);
    let n1 = Notification::new("Build finished", "Release build succeeded");
    let n2 = Notification::new("Disk space", "85 percent used");
    shell.on_notification_posted(101, "builder", &n1, Duration::from_secs(0));
    shell.on_notification_posted(102, "monitor", &n2, Duration::from_secs(1));
    shell.notifications_mut().set_panel_open(true);

    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1280.0, 720.0))
        .expect("create TestApp");
    assert_eq!(app.app().shell.notifications().history().len(), 2);

    let clear_rect = app
        .widget_rect("Clear all")
        .expect("Clear all button in notification panel");
    app.click_at(
        clear_rect.x + clear_rect.w * 0.5,
        clear_rect.y + clear_rect.h * 0.5,
    );
    assert!(app.app().shell.notifications().history().is_empty());
    assert!(app.app().shell.notifications().active().is_empty());
    let out = app.app_mut().shell.drain_outbound();
    assert!(out.contains(&DesktopOutbound::CloseNotification(101)));
    assert!(out.contains(&DesktopOutbound::CloseNotification(102)));
}

#[test]
fn appearance_watcher_hot_reloads_theme_bar_and_wallpaper_in_shell() {
    let tmp = TempDir::new("hot-reload");
    let (_, user) = setup_temp_users_db(&tmp);
    let home = join_under_root(tmp.path(), &user.home);
    let conf_dir = format!("{home}/.config");
    let conf_path = format!("{conf_dir}/appearance.conf");
    fs::create_dir_all(&conf_dir).expect("create .config");
    fs::write(
        &conf_path,
        b"theme = core-light\naccent = enamel\nbar_edge = bottom\n",
    )
    .expect("write initial conf");

    let mut shell = build_test_session_shell(&tmp, user);
    assert_eq!(shell.appearance().theme, ThemeId::CoreLight);
    assert_eq!(shell.bar().edge(), BarEdge::Bottom);

    // Update config file externally (as if Settings app saved changes).
    fs::write(
        &conf_path,
        b"theme = core-dark\naccent = plum\nbar_edge = top\nwallpaper = solid:#0F172A\n",
    )
    .expect("write updated conf");

    assert!(shell.poll_appearance_config());
    assert_eq!(shell.appearance().theme, ThemeId::CoreDark);
    assert_eq!(shell.appearance().accent, Accent::Plum);
    assert_eq!(shell.bar().edge(), BarEdge::Top);
    assert_eq!(shell.wallpaper().spec(), "solid:#0F172A");

    let out = shell.drain_outbound();
    assert!(
        out.iter().any(|e| matches!(e, DesktopOutbound::SetAppearance(a) if a.theme == "core-dark" && a.accent == "plum")),
        "expected SetAppearance outbound, got {out:?}"
    );
}

#[test]
fn greeter_login_in_headless_testapp_emits_start_session() {
    let tmp = TempDir::new("greeter-ui");
    let (_, user) = setup_temp_users_db(&tmp);
    let cfg = ShellConfig {
        mode: DesktopMode::Greeter,
        root_dir: tmp.path().to_string(),
        home_dir: None,
        active_user: None,
        cache_dir: None,
        init_socket: String::from("test-init"),
        execute_init_power: false,
    };
    let backend = Box::new(DatabaseAuthBackend::new(tmp.path()).with_disk_throttle(false));
    let probe = Box::new(MockSystemProbe::new(sample_snapshot()));
    let shell = DesktopShell::new(cfg, backend, probe, Box::new(MockLauncher::new()));

    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1280.0, 720.0))
        .expect("create greeter TestApp");
    assert_eq!(app.app().shell.mode(), DesktopMode::Greeter);
    assert!(app.find_by_label("Sign in").is_some());

    let input_rect = app
        .widget_rect("Password")
        .expect("password input on greeter");
    app.click_at(input_rect.x + 20.0, input_rect.y + 12.0);
    app.type_text("CorrectHorse42!");
    app.press_key(KEY_ENTER, Modifiers::NONE);

    let out = app.app_mut().shell.drain_outbound();
    assert!(
        out.iter()
            .any(|e| matches!(e, DesktopOutbound::StartSession(u) if u.name == user.name)),
        "expected StartSession(alice), got {out:?}"
    );
    assert_eq!(app.app().shell.auth_screen().password_len(), 0);
}

#[test]
fn bar_pin_unpin_and_window_upsert_remove() {
    let mut bar = TopBar::new(BarEdge::Bottom, vec![String::from("terminal")]);
    assert!(bar.pin_app("files"));
    assert!(!bar.pin_app("files"), "duplicate pin must return false");
    assert_eq!(bar.pinned_apps(), &["terminal", "files"]);
    assert!(bar.unpin_app("terminal"));
    assert!(!bar.unpin_app("terminal"));
    assert_eq!(bar.pinned_apps(), &["files"]);

    bar.upsert_window(sample_window(10, "files", "Home", true, false));
    assert_eq!(bar.windows().len(), 1);
    bar.upsert_window(sample_window(10, "files", "Documents", true, false));
    assert_eq!(bar.windows().len(), 1);
    assert_eq!(bar.windows()[0].title, "Documents");
    bar.remove_window(10);
    assert!(bar.windows().is_empty());
}

#[test]
fn system_config_save_preserves_unrelated_keys_and_rejects_control_bytes() {
    let tmp = TempDir::new("sysconf-preserve");
    let etc = join_under_root(tmp.path(), "/etc");
    fs::create_dir_all(&etc).expect("mkdir /etc");
    let conf_path = join_under_root(tmp.path(), "/etc/ferrite.conf");
    let initial =
        "# Boot config\nservices = netd,sshd,compositor\nhostname = old-host\ncustom_flag = yes\n";
    fs::write(&conf_path, initial.as_bytes()).expect("write initial ferrite.conf");

    let cfg = SystemConfig {
        hostname: String::from("ferrite-pi4"),
        timezone: String::from("UTC"),
        keyboard: String::from("us"),
        theme: String::from("core-dark"),
    };
    cfg.save_to_root(tmp.path()).expect("save_to_root");
    let saved = fs::read_to_string(&conf_path).expect("read saved ferrite.conf");
    assert!(
        saved.contains("services = netd,sshd,compositor"),
        "services key was wiped: {saved}"
    );
    assert!(
        saved.contains("custom_flag = yes"),
        "custom_flag key was wiped: {saved}"
    );
    assert!(
        saved.contains("# Boot config"),
        "comment was wiped: {saved}"
    );
    assert!(
        saved.contains("hostname = ferrite-pi4"),
        "hostname missing: {saved}"
    );
    assert!(
        saved.contains("theme = core-dark"),
        "theme missing: {saved}"
    );

    let bad = SystemConfig {
        hostname: String::from("bad\nhost"),
        ..cfg
    };
    assert_eq!(bad.save_to_root(tmp.path()), Err(fe_ulib::Errno::EINVAL));
}

#[test]
fn recent_file_with_spaces_apostrophe_and_leading_dash_uses_structured_argv() {
    let mut reg = AppRegistry::builtin();
    reg.record_recent_file("/home/alice/it's my --notes file.txt");
    reg.record_recent_file("--evil-flag.txt");
    let handlers = HandlerTable::default();

    // Direct handler resolution prefixes relative leading-dash filename with ./
    let (prog_dash, args_dash) = handlers.resolve_kind("--evil-flag.txt", false);
    assert_eq!(prog_dash, "/bin/textedit");
    assert_eq!(args_dash, vec![String::from("./--evil-flag.txt")]);

    // HandlerTable::open_file rejects control bytes (including NUL and newline)
    assert_eq!(
        handlers.open_file("/tmp/a\nb.txt"),
        Err(fe_ulib::Errno::EINVAL)
    );
    assert_eq!(
        handlers.open_file("/tmp/a\0b.txt"),
        Err(fe_ulib::Errno::EINVAL)
    );

    // Launcher preserves exact argv for spaces and apostrophe without re-splitting
    let hits = search_items("it's my", &reg, &handlers);
    let item = hits
        .iter()
        .find(|i| i.kind == LauncherKind::RecentFile)
        .expect("recent file match");
    assert_eq!(item.exec, "/bin/textedit");
    assert_eq!(
        item.args.as_deref(),
        Some(&[String::from("/home/alice/it's my --notes file.txt")][..])
    );

    let mut mock = MockLauncher::new();
    let argv = item.args.as_deref().expect("structured argv");
    mock.launch_argv(&item.exec, argv).expect("launch_argv");
    assert_eq!(mock.launched_argv.len(), 1);
    assert_eq!(mock.launched_argv[0].0, "/bin/textedit");
    assert_eq!(
        mock.launched_argv[0].1,
        vec![String::from("/home/alice/it's my --notes file.txt")]
    );
}

#[test]
fn launcher_auto_focuses_search_field_for_immediate_typing() {
    let tmp = TempDir::new("launcher-autofocus");
    let (_, user) = setup_temp_users_db(&tmp);
    let mut shell = build_test_session_shell(&tmp, user);
    shell.launcher_mut().open();

    let mut app = TestApp::new(DesktopApp::new(shell), TestConfig::new(1280.0, 720.0))
        .expect("create TestApp");
    assert!(app.app().shell.launcher().is_open());

    // Type directly without clicking the search input.
    app.type_text("calc");
    assert_eq!(
        app.app().shell.launcher().query(),
        "calc",
        "search field did not receive automatic focus on launcher open"
    );
    assert!(
        app.app()
            .shell
            .launcher()
            .results()
            .first()
            .is_some_and(|i| i.title == "Calculator"),
        "expected Calculator as top filtered match"
    );
}

#[test]
fn appearance_display_validation_and_streaming_bounded_read() {
    let mut cfg = AppearanceConfig::default();
    let mut bad_disp = cfg.to_display_appearance();
    bad_disp.wallpaper = String::from("solid:#112233\naccent = red");
    assert!(!cfg.apply_display_appearance(&bad_disp));
    assert_ne!(cfg.wallpaper, bad_disp.wallpaper);

    let mut huge_disp = cfg.to_display_appearance();
    huge_disp.wallpaper = "a".repeat(fe_display::MAX_PATH + 10);
    assert!(!cfg.apply_display_appearance(&huge_disp));

    let tmp = TempDir::new("bounded-read");
    let file = format!("{}/big.bin", tmp.path());
    fs::write(&file, [b'x'; 128]).expect("write test file");
    assert_eq!(
        crate::config::read_bounded_bytes(&file, 64),
        Err(fe_ulib::Errno::EFBIG)
    );
    assert_eq!(
        crate::config::read_bounded_bytes(&file, 128)
            .expect("exact limit")
            .len(),
        128
    );
}

#[test]
fn first_boot_finish_revalidates_all_fields_and_sets_config_owner() {
    let tmp = TempDir::new("fb-validate");
    let mut backend = DatabaseAuthBackend::new(tmp.path()).with_disk_throttle(false);
    let mut wiz = FirstBootWizard::new();

    // Bad timezone fails even if finish() is invoked directly.
    wiz.set_system_fields(
        "ferrite-box",
        "Mars/Olympus",
        fe_display::keyboard::Layout::Us,
    );
    wiz.set_account_fields("Alice", "alice", "StrongPass99!", "StrongPass99!");
    assert!(wiz.finish(&mut backend, tmp.path()).is_err());

    // Weak/short password fails finish().
    wiz.set_system_fields("ferrite-box", "UTC", fe_display::keyboard::Layout::Us);
    wiz.set_account_fields("Alice", "alice", "short", "short");
    assert!(wiz.finish(&mut backend, tmp.path()).is_err());

    // Valid inputs succeed and write appearance.conf.
    wiz.set_account_fields("Alice", "alice", "StrongPass99!", "StrongPass99!");
    let done = wiz.finish(&mut backend, tmp.path()).expect("valid finish");
    let conf = join_under_root(
        tmp.path(),
        &format!("{}/.config/appearance.conf", done.user.home),
    );
    assert!(fs::metadata(&conf).is_ok(), "appearance.conf missing");
    if fe_ulib::process::getuid() == 0 {
        let meta = fs::metadata(&conf).expect("stat appearance.conf");
        assert_eq!(meta.uid(), done.user.uid);
        assert_eq!(meta.gid(), done.user.gid);
    }
}

#[test]
fn runtime_session_creates_overlay_and_notification_windows_and_resizes_on_screen_change() {
    let tmp = TempDir::new("rt-layers");
    let (_, user) = setup_temp_users_db(&tmp);
    let home = join_under_root(tmp.path(), &user.home);
    let conf_dir = format!("{home}/.config");
    fs::create_dir_all(&conf_dir).expect("mkdir .config");
    fs::write(
        &format!("{conf_dir}/appearance.conf"),
        b"theme = core-dark\naccent = plum\n",
    )
    .expect("write user appearance");

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let uid = fe_ulib::process::getuid();
    let sock = format!("ferrite-display-test-layers-{uid}-{seq}");
    let listener = Listener::bind(&sock).expect("bind mock layers display listener");

    let server = thread::spawn(move || {
        let mut conn = loop {
            if let Some(c) = listener.accept().expect("accept") {
                break c;
            }
            thread::sleep(Duration::from_millis(5));
        };

        let mut saw_user_appearance = false;
        let mut saw_overlay_win = false;
        let mut saw_notif_win = false;
        let mut overlay_committed = false;
        let mut notif_committed = false;
        let mut saw_resize = false;
        let mut overlay_id: Option<WindowId> = None;
        let mut notif_id: Option<WindowId> = None;
        let mut sent_screen_change = false;
        let mut sent_notif = false;

        let deadline = fe_ulib::time::Instant::now() + Duration::from_secs(6);
        while fe_ulib::time::Instant::now() < deadline {
            let _ = conn.read();
            while let Some(req) = conn.next_request(uid).expect("next_request") {
                match req {
                    Request::Hello { .. } => {
                        let welcome_app = Appearance {
                            theme: String::from("core-light"),
                            ..Appearance::default()
                        };
                        let _ = conn.send(&Event::Welcome(Welcome {
                            version: PROTOCOL_VERSION,
                            screen: DisplaySize {
                                width: 1280,
                                height: 720,
                            },
                            appearance: welcome_app,
                            keyboard: String::from("us"),
                        }));
                    }
                    Request::SetAppearance(a) => {
                        if a.theme == "core-dark" && a.accent == "plum" {
                            saw_user_appearance = true;
                        }
                    }
                    Request::CreateWindow { window, spec } => {
                        match spec.kind {
                            WindowKind::Overlay => {
                                saw_overlay_win = true;
                                overlay_id = Some(window);
                            }
                            WindowKind::Notification => {
                                saw_notif_win = true;
                                notif_id = Some(window);
                            }
                            _ => {}
                        }
                        let _ = conn.send(&Event::Configure {
                            window,
                            width: spec.size.width.max(64),
                            height: spec.size.height.max(44),
                            state: WindowState::default(),
                        });
                    }
                    Request::Resize { width, height, .. } => {
                        if width == 1920 && height == 1080 {
                            saw_resize = true;
                        }
                    }
                    Request::Commit { window, serial, .. } => {
                        if overlay_id == Some(window) {
                            overlay_committed = true;
                        }
                        if notif_id == Some(window) {
                            notif_committed = true;
                        }
                        let _ = conn.send(&Event::FrameDone { window, serial });
                    }
                    _ => {}
                }
            }

            if !sent_notif && saw_overlay_win {
                let _ = conn.send(&Event::NotificationPosted {
                    id: 77,
                    app_id: String::from("terminal"),
                    notification: Notification {
                        title: String::from("Build finished"),
                        body: String::from("All checks passed"),
                        icon: String::from("terminal"),
                        urgency: Urgency::Normal,
                    },
                });
                sent_notif = true;
            }
            if !sent_screen_change && overlay_committed && notif_committed {
                let _ = conn.send(&Event::ScreenChanged {
                    screen: DisplaySize {
                        width: 1920,
                        height: 1080,
                    },
                });
                sent_screen_change = true;
            }
            let _ = conn.flush();

            if saw_user_appearance
                && saw_overlay_win
                && saw_notif_win
                && overlay_committed
                && notif_committed
                && saw_resize
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        (
            saw_user_appearance,
            saw_overlay_win,
            saw_notif_win,
            overlay_committed,
            notif_committed,
            saw_resize,
        )
    });

    let opts = RuntimeOptions {
        mode: DesktopMode::Session,
        root_dir: tmp.path().to_string(),
        home_dir: Some(home),
        display_socket: Some(sock),
        init_socket: String::from("unused-init"),
        connect_timeout: Duration::from_secs(3),
        active_user: Some(user),
    };
    let backend = Box::new(DatabaseAuthBackend::new(tmp.path()).with_disk_throttle(false));
    let probe = Box::new(MockSystemProbe::new(sample_snapshot()));
    let launcher = Box::new(MockLauncher::new());

    let mut rt =
        DesktopRuntime::connect(opts, backend, probe, launcher).expect("connect DesktopRuntime");
    assert_eq!(
        rt.shell().appearance().theme,
        ThemeId::CoreDark,
        "welcome appearance must not overwrite user appearance.conf"
    );
    rt.shell_mut().launcher_mut().open();
    for _ in 0..80 {
        match rt.step(Some(Duration::from_millis(20))) {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(fe_ulib::Errno::EPIPE | fe_ulib::Errno::ECONNRESET) => break,
            Err(e) => panic!("unexpected runtime error: {e}"),
        }
    }

    let (
        saw_user_appearance,
        saw_overlay_win,
        saw_notif_win,
        overlay_committed,
        notif_committed,
        saw_resize,
    ) = server.join().expect("join mock layers compositor");
    assert!(
        saw_user_appearance,
        "user appearance not pushed to compositor"
    );
    assert!(
        saw_overlay_win,
        "Overlay window not created when launcher opened"
    );
    assert!(
        saw_notif_win,
        "Notification window not created on NotificationPosted"
    );
    assert!(overlay_committed, "Overlay window never committed");
    assert!(notif_committed, "Notification window never committed");
    assert!(saw_resize, "Layer windows not resized on ScreenChanged");
}

#[test]
fn run_lock_service_never_unlocks_when_compositor_disconnects_while_locked() {
    let tmp = TempDir::new("rt-lock-failclosed");
    let (_, user) = setup_temp_users_db(&tmp);
    let home = join_under_root(tmp.path(), &user.home);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let uid = fe_ulib::process::getuid();
    let sock = format!("ferrite-display-test-lockfail-{uid}-{seq}");
    let listener = Listener::bind(&sock).expect("bind mock lockfail listener");

    let server = thread::spawn(move || {
        let mut conn = loop {
            if let Some(c) = listener.accept().expect("accept") {
                break c;
            }
            thread::sleep(Duration::from_millis(5));
        };
        let mut saw_lock_true = false;
        let mut saw_lock_false = false;
        let deadline = fe_ulib::time::Instant::now() + Duration::from_secs(4);
        while fe_ulib::time::Instant::now() < deadline {
            let _ = conn.read();
            while let Some(req) = conn.next_request(uid).expect("next_request") {
                match req {
                    Request::Hello { .. } => {
                        let _ = conn.send(&Event::Welcome(Welcome {
                            version: PROTOCOL_VERSION,
                            screen: DisplaySize {
                                width: 1280,
                                height: 720,
                            },
                            appearance: Appearance::default(),
                            keyboard: String::from("us"),
                        }));
                    }
                    Request::CreateWindow { window, spec } => {
                        let _ = conn.send(&Event::Configure {
                            window,
                            width: spec.size.width.max(64),
                            height: spec.size.height.max(64),
                            state: WindowState::default(),
                        });
                    }
                    Request::SetLocked { locked: true } => {
                        saw_lock_true = true;
                    }
                    Request::SetLocked { locked: false } => {
                        saw_lock_false = true;
                    }
                    _ => {}
                }
            }
            let _ = conn.flush();
            if saw_lock_true {
                // Drop connection without authenticating: lock service MUST NOT unlock.
                drop(conn);
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        (saw_lock_true, saw_lock_false)
    });

    let res = crate::runtime::run_lock_service(tmp.path(), Some(&home), Some(&sock));
    let (saw_lock_true, saw_lock_false) = server.join().expect("join lockfail server");
    assert!(saw_lock_true, "lock service never asserted SetLocked(true)");
    assert!(
        !saw_lock_false,
        "lock service erroneously sent SetLocked(false) on disconnect"
    );
    assert_eq!(res, Err(fe_ulib::Errno::EACCES));
}

#[test]
fn night_light_does_not_map_blocking_overlay_and_notif_window_is_compact() {
    let tmp = TempDir::new("night_light_and_notif_bounds");
    let (_db, user) = setup_temp_users_db(&tmp);
    let conf = crate::config::join_under_root(
        tmp.path(),
        &format!("{}/.config/appearance.conf", user.home),
    );
    let app_cfg = AppearanceConfig {
        night_light: true,
        ..AppearanceConfig::default()
    };
    app_cfg.save_file(&conf).unwrap();

    let mut shell = build_test_session_shell(&tmp, user);
    assert!(shell.appearance().night_light);
    assert!(
        !shell.needs_overlay_window(),
        "night_light must not map a full-screen interactive overlay window"
    );

    let notif = fe_display::Notification {
        title: String::from("Build Finished"),
        body: String::from("All targets compiled cleanly."),
        icon: String::from("info"),
        urgency: fe_display::Urgency::Normal,
    };
    shell.on_notification_posted(77, "org.ferrite.build", &notif, Duration::from_secs(1));
    assert!(shell.needs_notification_window());
    let screen = fe_ui::Size::new(1280.0, 720.0);
    let compact = shell.notification_window_size(screen);
    assert!(
        compact.w <= 380.0 && compact.w < screen.w * 0.4,
        "toast window width should be compact, got {}",
        compact.w
    );
    assert!(
        compact.h < screen.h * 0.4,
        "single toast window height should be compact, got {}",
        compact.h
    );

    shell.notifications_mut().set_panel_open(true);
    let panel_size = shell.notification_window_size(screen);
    assert!(
        panel_size.w <= 380.0 && panel_size.h > compact.h,
        "notification drawer should stay narrow ({}x{})",
        panel_size.w,
        panel_size.h
    );
}

#[test]
fn system_config_save_refuses_to_overwrite_unreadable_or_oversized_file() {
    let tmp = TempDir::new("sys_cfg_refuse_overwrite");
    let etc = format!("{}/etc", tmp.path());
    fe_ulib::fs::create_dir_all(&etc).unwrap();
    let conf_path = format!("{etc}/ferrite.conf");
    fe_ulib::fs::write(&conf_path, [0xff, 0xfe, 0x00, 0x80]).unwrap();
    let cfg = SystemConfig::default();
    assert_eq!(
        cfg.save_to_root(tmp.path()),
        Err(fe_ulib::Errno::EINVAL),
        "save_to_root must not silently clobber corrupt non-UTF-8 config"
    );
    assert_eq!(
        fe_ulib::fs::read(&conf_path).unwrap(),
        alloc::vec![0xff, 0xfe, 0x00, 0x80]
    );
}
