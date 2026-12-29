//! End-to-end integration tests for `user/settings`.
//!
//! Covers CLI argument parsing, config persistence (preserving shell keys),
//! privileged `--apply KEY VALUE` validation and mutation in a sandbox root,
//! SSH authorised-key management and fingerprints, sidebar search and keyboard
//! navigation across all nine pages, live `SetAppearance` and keyboard layout
//! hooks, modal `sudo` password flow, and visual screenshots at 1280x720 and
//! 1024x600 (1.5x scale) in Core Light and Core Dark.

use fe_abi::input::{KEY_DOWN, KEY_ENTER, KEY_ESC, KEY_UP};
use fe_display::Appearance;
use fe_image::PngCompression;
use fe_theme::{Accent, Theme, ThemeId};
use fe_ui::Modifiers;
use fe_ui::testing::{TestApp, TestConfig};
use settings::config::{AppearanceState, InputPrefs, LaunchArgs, SettingsConfig, SettingsPage};
use settings::system::{
    AboutSnapshot, NetInterfaceInfo, RemoteAccessSnapshot, ServiceEntry, StorageMount, SystemEnv,
    add_authorized_key, format_datetime, load_authorized_keys, load_service_log,
    remove_authorized_key, search_timezones,
};
use settings::{ApplyRequest, SettingsApp, SettingsHooks, run_apply};
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Sandbox {
    root: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ferrite_settings_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let home = root.join("home/alice");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::create_dir_all(root.join("var/log")).unwrap();
        fs::create_dir_all(root.join("var/lib")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::create_dir_all(home.join("Documents")).unwrap();
        fs::write(
            home.join("Documents/notes.txt"),
            b"Ferrite OS test document\n",
        )
        .unwrap();
        fs::write(root.join("etc/hostname"), b"ferrite-pi\n").unwrap();
        fs::write(
            root.join("etc/ferrite.conf"),
            b"timezone = Europe/London\nkeyboard = us\n\n[ntp]\nenabled = true\nservers = pool.ntp.org\n",
        )
        .unwrap();
        fs::write(root.join("etc/timezone"), b"Europe/London\n").unwrap();
        fs::write(root.join("etc/network.conf"), b"mode = dhcp\n").unwrap();
        fs::write(
            root.join("etc/sshd.conf"),
            b"port = 22\npassword_auth = true\npublickey_auth = true\n",
        )
        .unwrap();
        fs::write(
            root.join("etc/remoted.conf"),
            b"port = 5900\nlisten = 127.0.0.1\n",
        )
        .unwrap();
        fs::write(
            root.join("var/log/sshd.log"),
            b"2026-12-29 01:00:00 sshd: listening on 0.0.0.0:22\n2026-12-29 01:02:14 sshd: accepted publickey for alice\n",
        )
        .unwrap();

        // Populate a valid user database in the sandbox root.
        let db = fe_users::Database::at(&root.to_string_lossy());
        let mut admin = fe_users::NewUser::new("alice");
        admin.full_name = "Alice Researcher";
        admin.admin = true;
        admin.password = Some(b"secret123");
        db.add_user(&admin).expect("add initial admin alice");

        let mut bob = fe_users::NewUser::new("bob");
        bob.full_name = "Bob Engineer";
        bob.admin = false;
        bob.password = Some(b"bobpass99");
        db.add_user(&bob).expect("add standard user bob");

        Sandbox { root, home }
    }

    fn env(&self) -> SystemEnv {
        SystemEnv {
            root: self.root.to_string_lossy().into_owned(),
            home: self.home.to_string_lossy().into_owned(),
            current_user: String::from("alice"),
            init_socket: self
                .root
                .join("run/init.sock")
                .to_string_lossy()
                .into_owned(),
        }
    }

    fn cfg_path(&self, name: &str) -> String {
        self.home
            .join(".config")
            .join(name)
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn config_and_launch_args_roundtrip_and_preserve_shell_keys() {
    let args = LaunchArgs::parse(["remote"]);
    assert_eq!(args.page, Some(SettingsPage::RemoteAccess));
    assert!(args.unknown_page.is_none());

    let args = LaunchArgs::parse(["--apply", "hostname", "pi4-lab"]);
    assert_eq!(
        args.apply,
        Some((String::from("hostname"), String::from("pi4-lab")))
    );
    assert!(args.cli_error.is_none());

    // Unknown options (including removed --root) and incomplete --apply must fail loudly.
    let rejected_root = LaunchArgs::parse(["--apply", "hostname", "pi4-lab", "--root", "/tmp/r"]);
    assert!(rejected_root.cli_error.is_some());
    let incomplete_apply = LaunchArgs::parse(["--apply", "hostname"]);
    assert!(incomplete_apply.cli_error.is_some());

    let bad = LaunchArgs::parse(["nonexistent-page"]);
    assert_eq!(bad.unknown_page.as_deref(), Some("nonexistent-page"));

    let sb = Sandbox::new("cfg");
    let app_path = sb.cfg_path("appearance.conf");
    fs::write(
        &app_path,
        "theme = core-dark\naccent = copper\nwallpaper = strata\nscale = 1.5\nfont_size = 15\nreduce_motion = true\nclock_24h = false\nbar_edge = top\npinned = terminal,files\ndo_not_disturb = true\nnight_light = true\n",
    )
    .unwrap();

    let mut st = AppearanceState::load_from(&app_path);
    assert_eq!(st.theme, ThemeId::CoreDark);
    assert_eq!(st.accent, Accent::Copper);
    assert_eq!(st.scale_percent(), 150);
    assert_eq!(st.font_size, 15);
    assert!(st.reduce_motion);
    assert!(!st.clock_24h);
    assert_eq!(st.bar_edge, "top");
    assert_eq!(st.pinned.as_deref(), Some("terminal,files"));
    assert!(st.do_not_disturb);
    assert!(st.night_light);

    st.theme = ThemeId::CoreLight;
    st.save_to(&app_path).expect("save appearance");
    let reloaded = AppearanceState::load_from(&app_path);
    assert_eq!(reloaded.theme, ThemeId::CoreLight);
    // Shell-owned keys must survive Settings saves intact.
    assert_eq!(reloaded.bar_edge, "top");
    assert_eq!(reloaded.pinned.as_deref(), Some("terminal,files"));
    assert!(reloaded.do_not_disturb);
    assert!(reloaded.night_light);

    let set_path = sb.cfg_path("settings.conf");
    let sc = SettingsConfig {
        window_width: 1120.0,
        window_height: 700.0,
        last_page: SettingsPage::Storage,
    };
    sc.save_to(&set_path).expect("save settings.conf");
    let sc2 = SettingsConfig::load_from(&set_path);
    assert_eq!(sc2.last_page, SettingsPage::Storage);
    assert!((sc2.window_width - 1120.0).abs() < 1.0);

    let inp_path = sb.cfg_path("input.conf");
    let ip = InputPrefs {
        layout: String::from("de"),
        repeat_delay_ms: 350,
        repeat_rate_cps: 30,
        pointer_speed: 1.4,
        natural_scroll: true,
    };
    ip.save_to(&inp_path).expect("save input.conf");
    let ip2 = InputPrefs::load_from(&inp_path);
    assert_eq!(ip2.layout, "de");
    assert_eq!(ip2.repeat_delay_ms, 350);
    assert_eq!(ip2.repeat_rate_cps, 30);
    assert!(ip2.natural_scroll);
}

#[test]
fn privileged_apply_validates_and_mutates_sandbox() {
    let sb = Sandbox::new("apply");
    let root_str = sb.root.to_string_lossy().into_owned();

    let run = |key: &str, val: &str, secret: Option<&[u8]>| {
        let mut req = ApplyRequest::new(key, val);
        req.root = root_str.clone();
        req.secret = secret.map(|s| s.to_vec());
        run_apply(&req)
    };

    // Hostname validation and write.
    assert!(run("hostname", "bad host!", None).is_err());
    assert!(run("hostname", "ferrite-workstation", None).is_ok());
    let ferrite_conf = fs::read_to_string(sb.root.join("etc/ferrite.conf")).unwrap();
    assert!(
        ferrite_conf.contains("hostname = ferrite-workstation"),
        "expected updated hostname in /etc/ferrite.conf, got: {ferrite_conf}"
    );

    // Network static + auto.
    assert!(run("network.static", "999.1.1.1/24|192.168.1.1|1.1.1.1", None).is_err());
    assert!(
        run(
            "network.static",
            "192.168.1.42/24|192.168.1.1|1.1.1.1,8.8.8.8",
            None
        )
        .is_ok()
    );
    let net_conf = fs::read_to_string(sb.root.join("etc/ferrite.conf")).unwrap();
    assert!(
        net_conf.contains("192.168.1.42"),
        "expected static IP in /etc/ferrite.conf, got: {net_conf}"
    );
    assert!(run("network.auto", "true", None).is_ok());

    // SSH & VNC ports + password auth.
    assert!(run("sshd.port", "0", None).is_err());
    assert!(run("sshd.port", "2222", None).is_ok());
    assert!(run("sshd.password_auth", "false", None).is_ok());
    assert!(run("remoted.port", "80", None).is_err());
    assert!(run("remoted.port", "5901", None).is_ok());

    // Timezone, NTP, manual datetime, keyboard layout.
    assert!(run("timezone", "Mars/Olympus", None).is_err());
    assert!(run("timezone", "Asia/Tokyo", None).is_ok());
    assert_eq!(
        fs::read_to_string(sb.root.join("etc/timezone"))
            .unwrap()
            .trim(),
        "Asia/Tokyo"
    );
    assert!(run("ntp.enabled", "false", None).is_ok());
    assert!(run("datetime", "2026-13-40 99:00:00", None).is_err());
    assert!(run("datetime", "2026-12-29 14:30:00", None).is_ok());
    assert!(run("keyboard.layout", "klingon", None).is_err());
    assert!(run("keyboard.layout", "uk", None).is_ok());

    // Users: refuse removing sole admin rights OR removing the sole admin account.
    assert!(run("user.admin", "alice|false", None).is_err());
    assert!(run("user.remove", "alice", None).is_err());
    // Reject CR/LF/NUL control bytes in passwords.
    assert!(
        run(
            "user.add",
            "carol|true|Carol Scientist",
            Some(b"pass\nword")
        )
        .is_err()
    );
    assert!(run("user.passwd", "alice", Some(b"pass\0word")).is_err());
    assert!(run("user.add", "carol|true|Carol Scientist", Some(b"12")).is_err());
    assert!(run("user.add", "carol|true|Carol Scientist", Some(b"carolpass")).is_ok());
    assert!(run("user.fullname", "carol|Dr Carol Scientist", None).is_ok());
    assert!(run("user.passwd", "carol", Some(b"newpass99")).is_ok());
    assert!(run("user.admin", "carol|false", None).is_ok());
    assert!(run("user.remove", "root", None).is_err());
    assert!(run("user.remove", "carol", None).is_ok());

    // Unknown key rejected.
    assert!(run("unknown.key", "1", None).is_err());

    // Timezone search helper works across region, city, and offset.
    assert!(
        search_timezones("tokyo")
            .iter()
            .any(|z| z.name == "Asia/Tokyo")
    );
    assert!(
        search_timezones("london")
            .iter()
            .any(|z| z.name == "Europe/London")
    );
}

#[test]
fn ssh_authorized_keys_add_fingerprint_dedup_and_remove() {
    let sb = Sandbox::new("sshkeys");
    let home = sb.home.to_string_lossy().into_owned();

    // Generate a deterministic valid ssh-ed25519 public key line via fe-ssh.
    let keypair = fe_ssh::HostKey::from_seed(&[7u8; 32]);
    let pub_line = keypair.public().to_line("alice@workstation");

    let added = add_authorized_key(&home, &pub_line).expect("add valid ed25519 key");
    assert_eq!(added.algorithm, "ssh-ed25519");
    assert!(added.fingerprint.starts_with("SHA256:"));
    assert_eq!(added.comment, "alice@workstation");

    // Duplicate key is rejected.
    assert!(add_authorized_key(&home, &pub_line).is_err());
    // Garbage key is rejected.
    assert!(add_authorized_key(&home, "not-a-valid-key").is_err());

    let loaded = load_authorized_keys(&home).expect("load keys");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].fingerprint, added.fingerprint);

    let removed = remove_authorized_key(&home, &added.fingerprint).expect("remove key");
    assert!(removed);
    assert!(load_authorized_keys(&home).unwrap().is_empty());
}

fn populate_demo_state(app: &mut SettingsApp) {
    app.network.interfaces = vec![NetInterfaceInfo {
        name: String::from("eth0"),
        mac: String::from("dc:a6:32:10:44:9b"),
        ip: String::from("192.168.1.42"),
        prefix: 24,
        gateway: String::from("192.168.1.1"),
        dns: vec![String::from("1.1.1.1"), String::from("8.8.8.8")],
        up: true,
        link_mbps: 1000,
        rx_bytes: 184_320_000,
        tx_bytes: 42_190_000,
    }];
    app.network.interfaces_error = None;
    app.remote.ssh_service_state = String::from("running");
    app.remote.remoted_service_state = String::from("running");
    app.remote.ssh_host = String::from("192.168.1.42");
    app.mounts = vec![
        StorageMount {
            mount_point: String::from("/"),
            fs_type: String::from("ext4"),
            total_bytes: 32 * 1024 * 1024 * 1024,
            free_bytes: 21 * 1024 * 1024 * 1024,
            read_only: false,
        },
        StorageMount {
            mount_point: String::from("/boot"),
            fs_type: String::from("fat32"),
            total_bytes: 256 * 1024 * 1024,
            free_bytes: 198 * 1024 * 1024,
            read_only: false,
        },
    ];
    app.services = vec![
        ServiceEntry {
            name: String::from("sshd"),
            state: String::from("running"),
            detail: String::from("pid 114, uptime 3h 12m"),
        },
        ServiceEntry {
            name: String::from("remoted"),
            state: String::from("running"),
            detail: String::from("pid 128, listening 127.0.0.1:5900"),
        },
        ServiceEntry {
            name: String::from("ntpd"),
            state: String::from("stopped"),
            detail: String::from("manual stop"),
        },
    ];
    app.services_error = None;
    app.about = AboutSnapshot {
        os_name: String::from("Ferrite OS"),
        os_release: String::from("0.1.0"),
        os_version: String::from("pure-Rust AArch64 kernel"),
        machine: String::from("aarch64"),
        hostname: String::from("ferrite-pi"),
        model: String::from("Raspberry Pi 4 Model B (4 GiB)"),
        cpus: 4,
        cpu_hz: 1_500_000_000,
        mem_total: 4 * 1024 * 1024 * 1024,
        mem_free: 3_100 * 1024 * 1024,
        mem_kernel: 48 * 1024 * 1024,
        temp_milli_c: 47_200,
        uptime_ns: 11_520_000_000_000,
        emulated: false,
        sysinfo_error: None,
    };
}

#[test]
fn ui_all_nine_pages_clicks_keys_modals_and_screenshots() {
    let sb = Sandbox::new("ui");
    let shot_dir = std::env::var("SETTINGS_SHOT_DIR").ok();
    if let Some(ref d) = shot_dir {
        fs::create_dir_all(d).unwrap();
    }

    let appearances_seen: Rc<RefCell<Vec<Appearance>>> = Rc::new(RefCell::new(Vec::new()));
    let layouts_seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let privileged_seen: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));

    let app_log = Rc::clone(&appearances_seen);
    let kb_log = Rc::clone(&layouts_seen);
    let priv_log = Rc::clone(&privileged_seen);
    let root_for_apply = sb.root.to_string_lossy().into_owned();

    let hooks = SettingsHooks {
        on_appearance: Some(Box::new(move |a| {
            app_log.borrow_mut().push(a.clone());
        })),
        on_keyboard: Some(Box::new(move |l| {
            kb_log.borrow_mut().push(l.to_string());
        })),
        on_privileged: Some(Box::new(move |k, v, pw, sec| {
            assert!(!pw.is_empty(), "sudo password must be passed non-empty");
            priv_log.borrow_mut().push((k.to_string(), v.to_string()));
            let mut req = ApplyRequest::new(k, v);
            req.root = root_for_apply.clone();
            req.secret = sec.map(|s| s.to_vec());
            run_apply(&req).map_err(|e| e.message)
        })),
    };

    let mut app = SettingsApp::new_for_test(
        sb.env(),
        Some(sb.cfg_path("settings.conf")),
        Some(sb.cfg_path("appearance.conf")),
        Some(sb.cfg_path("input.conf")),
        Some(SettingsPage::Appearance),
        hooks,
    );
    populate_demo_state(&mut app);

    let cfg = TestConfig::new(1280.0, 720.0);
    let mut ta = TestApp::new(app, cfg).expect("TestApp");
    ta.set_theme(Theme::load_or_default("core-light", "enamel", 13));
    ta.step();

    let save_shot = |ta: &mut TestApp<SettingsApp>, name: &str| {
        let img = ta.surface().to_image().unwrap();
        assert!(img.width > 0 && img.height > 0);
        if let Some(ref d) = shot_dir {
            let png = fe_image::encode_png(&img, PngCompression::Fast).unwrap();
            fs::write(Path::new(d).join(format!("{name}.png")), png).unwrap();
        }
    };

    // 1. Appearance page in Core Light + click Core Dark card and Copper accent.
    save_shot(&mut ta, "appearance_light_1280");
    ta.click_label("Core Dark")
        .expect("click Core Dark theme card");
    ta.step();
    assert_eq!(ta.app().appearance.theme, ThemeId::CoreDark);
    ta.click_label("Copper")
        .expect("click Copper accent swatch");
    ta.step();
    assert_eq!(ta.app().appearance.accent, Accent::Copper);
    assert!(
        appearances_seen.borrow().len() >= 2,
        "SetAppearance hook must fire on theme and accent changes"
    );

    ta.set_theme(Theme::load_or_default("core-dark", "copper", 13));
    ta.step();
    save_shot(&mut ta, "appearance_dark_1280");

    // Switch back to Core Light Cobalt for remaining light screenshots.
    ta.set_theme(Theme::load_or_default("core-light", "cobalt", 13));
    ta.step();

    // 2. Keyboard navigation down to Network page.
    ta.press_key(KEY_DOWN, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().active_page, SettingsPage::Network);
    save_shot(&mut ta, "network_light_1280");

    // Trigger privileged hostname change -> opens sudo modal dialog.
    ta.click_label("Apply name").expect("click Apply name");
    ta.step();
    assert!(ta.app().has_modal_open(), "sudo modal must open");
    save_shot(&mut ta, "sudo_modal_light_1280");
    // Pressing Escape dismisses modal cleanly.
    ta.press_key(KEY_ESC, Modifiers::NONE);
    ta.step();
    assert!(!ta.app().has_modal_open(), "Esc dismisses sudo modal");

    // Re-open modal, type password into auto-focused field, and submit via Authenticate.
    ta.click_label("Apply name").expect("re-open sudo modal");
    ta.step();
    assert!(ta.app().has_modal_open(), "sudo modal must re-open");
    ta.type_text("secret123");
    ta.step();
    ta.click_label("Authenticate").expect("click Authenticate");
    ta.step();
    assert!(!ta.app().has_modal_open(), "sudo modal closes after submit");
    assert!(
        privileged_seen
            .borrow()
            .iter()
            .any(|(k, _)| k == "hostname"),
        "privileged hook must fire on hostname submit"
    );
    populate_demo_state(ta.app_mut());

    // 3. Remote access in Core Dark.
    ta.app_mut().select_page(SettingsPage::RemoteAccess);
    ta.set_theme(Theme::load_or_default("core-dark", "cobalt", 13));
    ta.step();
    save_shot(&mut ta, "remote_dark_1280");

    // 4. Date and time, Keyboard & mouse, Storage, Services (plus unavailable error state), About.
    ta.set_theme(Theme::load_or_default("core-light", "cobalt", 13));
    ta.app_mut().select_page(SettingsPage::DateTime);
    ta.step();
    save_shot(&mut ta, "datetime_light_1280");

    ta.app_mut().select_page(SettingsPage::KeyboardMouse);
    ta.step();
    ta.click_label("Layout").expect("open Layout combo box");
    ta.step();
    ta.press_key(KEY_DOWN, Modifiers::NONE);
    ta.step();
    ta.press_key(KEY_ENTER, Modifiers::NONE);
    ta.step();
    assert!(
        !layouts_seen.borrow().is_empty(),
        "keyboard layout hook must fire on layout change"
    );

    ta.app_mut().select_page(SettingsPage::Storage);
    ta.step();

    ta.app_mut().select_page(SettingsPage::Services);
    ta.step();
    ta.click_label("Log").expect("click Log for first service");
    ta.step();

    // Error / unavailable state screenshot in Core Dark.
    ta.set_theme(Theme::load_or_default("core-dark", "cobalt", 13));
    ta.app_mut().services.clear();
    ta.app_mut().services_error = Some(String::from(
        "Could not reach the init control socket (/run/init.sock). Service controls are unavailable in this session.",
    ));
    ta.step();
    save_shot(&mut ta, "services_error_dark_1280");

    // About page in Core Light with real rendered Ferrite logo lockup.
    ta.set_theme(Theme::load_or_default("core-light", "cobalt", 13));
    ta.app_mut().select_page(SettingsPage::About);
    ta.step();
    save_shot(&mut ta, "about_light_1280");

    // Sidebar Up navigation from About -> Services.
    ta.press_key(KEY_UP, Modifiers::NONE);
    ta.step();
    assert_eq!(ta.app().active_page, SettingsPage::Services);

    // 5. Compact 1024x600 @ 1.5x scale Users page verification.
    let mut app_compact = SettingsApp::new_for_test(
        sb.env(),
        Some(sb.cfg_path("settings_compact.conf")),
        Some(sb.cfg_path("appearance_compact.conf")),
        Some(sb.cfg_path("input_compact.conf")),
        Some(SettingsPage::Users),
        SettingsHooks::default(),
    );
    populate_demo_state(&mut app_compact);
    let mut cfg_compact = TestConfig::new(1024.0, 600.0);
    cfg_compact.scale = 1.5;
    let mut ta_compact = TestApp::new(app_compact, cfg_compact).expect("compact TestApp");
    ta_compact.set_theme(Theme::load_or_default("core-light", "cobalt", 13));
    ta_compact.step();
    save_shot(&mut ta_compact, "users_light_1024_15x");

    assert!(!layouts_seen.borrow().is_empty());
    assert!(!privileged_seen.borrow().is_empty());
}

#[test]
fn security_hardening_symlinks_vnc_and_datetime_regression() {
    let sb = Sandbox::new("sec");
    let root_str = sb.root.to_string_lossy().into_owned();

    // 1. Symlink refusal in privileged apply and authorized_keys / service logs.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let victim = sb.root.join("etc/victim.txt");
        fs::write(&victim, b"do-not-touch\n").unwrap();
        let sym_tz = sb.root.join("etc/timezone");
        let _ = fs::remove_file(&sym_tz);
        symlink(&victim, &sym_tz).unwrap();

        let req = ApplyRequest::new("timezone", "Asia/Tokyo").with_root(root_str.clone());
        assert!(
            run_apply(&req).is_err(),
            "apply must reject symlink /etc/timezone"
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "do-not-touch\n");

        let ssh_link = sb.home.join(".ssh");
        symlink(sb.root.join("etc"), &ssh_link).unwrap();
        assert!(load_authorized_keys(&sb.home.to_string_lossy()).is_err());
        let keypair = fe_ssh::HostKey::from_seed(&[9u8; 32]);
        assert!(
            add_authorized_key(
                &sb.home.to_string_lossy(),
                &keypair.public().to_line("test")
            )
            .is_err()
        );

        let log_link = sb.root.join("var/log/sym.log");
        symlink(&victim, &log_link).unwrap();
        assert!(load_service_log(&sb.env(), "sym").is_err());
    }

    // 2. Wallpaper control-character injection rejected on load/save.
    let app_path = sb.cfg_path("evil_appearance.conf");
    let st = AppearanceState {
        wallpaper: String::from("/tmp/ok.png\nscale = 3.0"),
        ..AppearanceState::default()
    };
    st.save_to(&app_path).unwrap();
    let raw = fs::read_to_string(&app_path).unwrap();
    assert!(!raw.contains("/tmp/ok.png"));
    assert!(raw.contains("wallpaper = core-plane"));

    // 3. Date/time tuple order: (date, time).
    let (date_str, time_str) = format_datetime(1_798_545_600, 0, true);
    assert_eq!(date_str, "2026-12-29");
    assert_eq!(time_str, "12:00:00");

    // 4. VNC command formatting for loopback vs LAN and high ports (> 5999).
    let mut snap = RemoteAccessSnapshot {
        ssh_port: 2222,
        remoted_port: 5901,
        remoted_listen: String::from("127.0.0.1"),
        ssh_host: String::from("192.168.1.42"),
        current_user: String::from("alice"),
        ..RemoteAccessSnapshot::default()
    };
    assert_eq!(snap.vnc_connect_command(), "vncviewer 127.0.0.1:1");
    assert_eq!(
        snap.vnc_tunnel_command(),
        "ssh -p 2222 -L 5901:127.0.0.1:5901 alice@192.168.1.42"
    );
    snap.remoted_listen = String::from("0.0.0.0");
    snap.remoted_port = 6100;
    assert_eq!(snap.vnc_connect_command(), "vncviewer 192.168.1.42::6100");
}

#[test]
fn r3_sudo_prompt_detection_secret_scrubbing_and_cli_apply_extra_args() {
    use settings::worker::{detect_sudo_rejection, is_sudo_password_prompt, pick_safe_helper_line};

    // Actual interactive sudo prompts must match.
    assert!(is_sudo_password_prompt("[sudo] password for alice: "));
    assert!(is_sudo_password_prompt("Password:"));
    assert!(is_sudo_password_prompt("password for root: "));
    assert!(is_sudo_password_prompt("line1\n[sudo] password for pi: "));

    // Completed helper outputs mentioning "password" must NEVER trigger a password write.
    assert!(!is_sudo_password_prompt("SSH password login enabled.\n"));
    assert!(!is_sudo_password_prompt(
        "SSH password login disabled (keys only)."
    ));
    assert!(!is_sudo_password_prompt("Password changed for 'alice'.\n"));
    assert!(!is_sudo_password_prompt(
        "Password: must be at least 8 characters.\n"
    ));
    assert!(!is_sudo_password_prompt("FERRITE_SECRET_PROMPT\nPassword:"));

    // Upfront sudoers denials must be detected even before sending a password.
    assert!(
        detect_sudo_rejection(
            "bob is not in the sudoers file. This incident will be reported.",
            false
        )
        .is_some()
    );
    assert!(detect_sudo_rejection(
        "Sorry, user bob is not allowed to execute '/bin/settings --apply sshd.password_auth on' as root.",
        false
    )
    .is_some());
    assert!(detect_sudo_rejection("sudo: authentication failure", false).is_some());
    // Retry messages only trigger after we already sent a password.
    assert!(detect_sudo_rejection("Sorry, try again.", false).is_none());
    assert!(detect_sudo_rejection("Sorry, try again.", true).is_some());

    // Secret scrubbing guarantees no echoed password can leak to the UI banner.
    let raw = "SSH password login enabled.\nSuperSecretPass123!\n";
    let picked = pick_safe_helper_line(raw, &[b"SuperSecretPass123!"], "Setting updated.");
    assert_eq!(picked, "SSH password login enabled.");
    let only_secret = "SuperSecretPass123!\n";
    let picked_fb =
        pick_safe_helper_line(only_secret, &[b"SuperSecretPass123!"], "Setting updated.");
    assert_eq!(picked_fb, "Setting updated.");

    // Trailing positional arguments with --apply must be rejected.
    let parsed = LaunchArgs::parse(&[
        String::from("--apply"),
        String::from("hostname"),
        String::from("pi4"),
        String::from("about"),
    ]);
    assert!(parsed.cli_error.is_some());
}
