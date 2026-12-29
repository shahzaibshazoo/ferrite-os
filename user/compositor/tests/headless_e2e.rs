//! Multi-process headless integration tests: starts the real `compositor`
//! executable in an isolated `FERRITE_RUNTIME` directory, spawns real client
//! child processes, drives them with the real `uictl` executable, verifies PNG
//! screenshots, window management, theme switching, input injection, reliable
//! exit codes and `SIGKILL` client crash recovery. Every child process is
//! terminated and reaped on exit via `ChildGuard`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output as CmdOutput, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use fe_display::{Connection, Event, Request, WindowBuffer, WindowKind, WindowSpec};
use fe_gfx::Color;
use fe_image::{Limits, decode};
use fe_ulib::abi::sys::Rect as AbiRect;

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn kill_now(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<i32> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if let Some(c) = self.0.as_mut()
                && let Ok(Some(status)) = c.try_wait()
            {
                self.0 = None;
                return status.code();
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

fn temp_runtime_dir(tag: &str) -> PathBuf {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("ferrite-comp-{tag}-{pid}-{nanos}"));
    fs::create_dir_all(&dir).expect("create runtime dir");
    dir
}

fn run_uictl(runtime_dir: &Path, args: &[&str]) -> CmdOutput {
    Command::new(env!("CARGO_BIN_EXE_uictl"))
        .env("FERRITE_RUNTIME", runtime_dir)
        .args(args)
        .output()
        .expect("spawn uictl")
}

fn wait_for_compositor(runtime_dir: &Path, timeout: Duration) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        let out = run_uictl(runtime_dir, &["size"]);
        if out.status.success() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("compositor did not become ready within {:?}", timeout);
}

fn spawn_client_process(
    runtime_dir: &Path,
    title: &str,
    icon: &str,
    color_hex: &str,
    log_path: &Path,
) -> ChildGuard {
    let exe = std::env::current_exe().expect("current test exe");
    let child = Command::new(exe)
        .args([
            "--exact",
            "helper_client_process",
            "--ignored",
            "--nocapture",
        ])
        .env("FERRITE_RUNTIME", runtime_dir)
        .env("TEST_CLIENT_TITLE", title)
        .env("TEST_CLIENT_ICON", icon)
        .env("TEST_CLIENT_COLOR", color_hex)
        .env("TEST_CLIENT_LOG", log_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn helper client");
    ChildGuard::new(child)
}

/// Real client child process spawned by the e2e test to exercise multi-process
/// IPC, shared-memory buffers, input delivery, theme broadcasts and crash cleanup.
#[test]
#[ignore]
fn helper_client_process() {
    let title = std::env::var("TEST_CLIENT_TITLE").unwrap_or_else(|_| "Client".to_owned());
    let icon = std::env::var("TEST_CLIENT_ICON").unwrap_or_else(|_| "terminal".to_owned());
    let color_hex = std::env::var("TEST_CLIENT_COLOR").unwrap_or_else(|_| "224488".to_owned());
    let log_path = std::env::var("TEST_CLIENT_LOG").ok();

    let rgb = u32::from_str_radix(&color_hex, 16).unwrap_or(0x224488);
    let bg = Color::hex(rgb).premultiplied();
    let accent = Color::hex(rgb).lighten(0.25).premultiplied();

    let mut conn = Connection::connect(&format!("org.ferrite.test.{icon}")).expect("connect");
    let mut spec = WindowSpec::new(WindowKind::Normal, 380, 240, &title);
    spec.icon = icon;
    let wid = conn.create_window(spec).expect("create window");
    let mut buf = WindowBuffer::new(wid);
    let mut log_lines: Vec<String> = Vec::new();

    let flush_log = |lines: &[String]| {
        if let Some(p) = &log_path {
            let _ = fs::write(p, lines.join("\n"));
        }
    };

    loop {
        match conn.next_event(Some(fe_ulib::time::Duration::from_millis(200))) {
            Ok(Some(ev)) => {
                buf.handle_event(&ev);
                match ev {
                    Event::Configure { width, height, .. } => {
                        let _ = buf.resize(width, height);
                        let _ = conn.send(&Request::SetOpaqueRegion {
                            window: wid,
                            rects: vec![AbiRect {
                                x: 0,
                                y: 0,
                                w: width as i32,
                                h: height as i32,
                            }],
                        });
                    }
                    Event::Key { text, .. } if !text.is_empty() => {
                        log_lines.push(format!("TEXT:{text}"));
                        flush_log(&log_lines);
                    }
                    Event::Wheel { dx, dy, .. } => {
                        log_lines.push(format!("WHEEL:{dx},{dy}"));
                        flush_log(&log_lines);
                    }
                    Event::Button {
                        button,
                        pressed: true,
                        clicks,
                        ..
                    } => {
                        log_lines.push(format!("CLICK:{button}:{clicks}"));
                        flush_log(&log_lines);
                    }
                    Event::AppearanceChanged(app) => {
                        log_lines.push(format!("THEME:{}", app.theme));
                        flush_log(&log_lines);
                    }
                    Event::CloseRequested { .. } => {
                        log_lines.push("CLOSE_REQUESTED".to_owned());
                        flush_log(&log_lines);
                        let _ = conn.send(&Request::Close { window: wid });
                        break;
                    }
                    _ => {}
                }
                if let Ok(Some(frame)) = buf.frame()
                    && frame.fresh
                {
                    let w = frame.width as usize;
                    let h = frame.height as usize;
                    for y in 0..h {
                        for x in 0..w {
                            let stripe = (x / 24 + y / 24) % 2 == 0;
                            frame.pixels[y * w + x] = if stripe { bg } else { accent };
                        }
                    }
                    let _ = buf.commit(&mut conn, &[]);
                }
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }
}

#[test]
fn headless_compositor_clients_uictl_and_crash_recovery() {
    let runtime = temp_runtime_dir("e2e");
    let shot_light = runtime.join("light.png");
    let shot_dark = runtime.join("dark.png");
    let log_alpha = runtime.join("alpha.log");
    let log_beta = runtime.join("beta.log");

    let comp_child = Command::new(env!("CARGO_BIN_EXE_compositor"))
        .env("FERRITE_RUNTIME", &runtime)
        .args(["--headless", "1280x720", "--stats"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn compositor");
    let mut comp_guard = ChildGuard::new(comp_child);

    wait_for_compositor(&runtime, Duration::from_secs(5));

    // 1. Verify `uictl size`.
    let out = run_uictl(&runtime, &["size"]);
    assert!(out.status.success(), "uictl size failed: {:?}", out);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1280x720");

    // 2. Verify reliable error exit codes (usage = 2, runtime miss = 1).
    assert_eq!(run_uictl(&runtime, &["bogus-cmd"]).status.code(), Some(2));
    assert_eq!(
        run_uictl(&runtime, &["theme", "no-such-theme"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run_uictl(&runtime, &["wait-window", "NeverAppears", "0.2"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run_uictl(&runtime, &["activate", "NeverAppears"])
            .status
            .code(),
        Some(1)
    );

    // 3. Spawn two real client processes and wait for them via `uictl wait-window`.
    let mut client_a =
        spawn_client_process(&runtime, "Alpha Editor", "textedit", "2C5E9E", &log_alpha);
    let wait_a = run_uictl(&runtime, &["wait-window", "Alpha Editor", "5"]);
    assert!(
        wait_a.status.success(),
        "wait-window Alpha failed: {:?}",
        wait_a
    );
    let handle_a: u32 = String::from_utf8_lossy(&wait_a.stdout)
        .trim()
        .parse()
        .expect("numeric handle for Alpha");
    assert!(handle_a > 0);

    let mut client_b =
        spawn_client_process(&runtime, "Beta Terminal", "terminal", "225C48", &log_beta);
    let wait_b = run_uictl(&runtime, &["wait-window", "Beta Terminal", "5"]);
    assert!(
        wait_b.status.success(),
        "wait-window Beta failed: {:?}",
        wait_b
    );

    // Give clients a brief moment to commit their initial frame.
    thread::sleep(Duration::from_millis(120));

    // 4. List windows via `uictl windows`.
    let wins = run_uictl(&runtime, &["windows"]);
    assert!(wins.status.success());
    let wins_txt = String::from_utf8_lossy(&wins.stdout);
    assert!(
        wins_txt.contains("Alpha Editor"),
        "windows output: {wins_txt}"
    );
    assert!(
        wins_txt.contains("Beta Terminal"),
        "windows output: {wins_txt}"
    );

    // 5. Capture PNG screenshot in Core Light and verify valid 1280x720 PNG.
    let shot1 = run_uictl(&runtime, &["shot", shot_light.to_str().unwrap()]);
    assert!(shot1.status.success(), "uictl shot failed: {:?}", shot1);
    let png_bytes1 = fs::read(&shot_light).expect("read light.png");
    let img1 = decode(&png_bytes1, &Limits::default())
        .expect("decode light.png")
        .image;
    assert_eq!((img1.width, img1.height), (1280, 720));

    // 6. Activate Alpha, type text, move pointer, click and scroll wheel.
    assert!(
        run_uictl(&runtime, &["activate", "Alpha Editor"])
            .status
            .success()
    );
    assert!(run_uictl(&runtime, &["type", "hello"]).status.success());
    assert!(run_uictl(&runtime, &["key", "Super+Left"]).status.success());
    assert!(
        run_uictl(&runtime, &["move", "200", "200"])
            .status
            .success()
    );
    assert!(
        run_uictl(&runtime, &["click", "200", "200"])
            .status
            .success()
    );
    assert!(run_uictl(&runtime, &["wheel", "0", "-3"]).status.success());
    assert!(
        run_uictl(&runtime, &["drag", "200", "200", "260", "240", "4"])
            .status
            .success()
    );

    // 7. Switch theme via `uictl theme core-dark` and verify screenshot changes and client hears it.
    let th = run_uictl(&runtime, &["theme", "core-dark"]);
    assert!(th.status.success(), "uictl theme failed: {:?}", th);
    thread::sleep(Duration::from_millis(80));

    let shot2 = run_uictl(&runtime, &["shot", shot_dark.to_str().unwrap()]);
    assert!(
        shot2.status.success(),
        "uictl shot dark failed: {:?}",
        shot2
    );
    let png_bytes2 = fs::read(&shot_dark).expect("read dark.png");
    let img2 = decode(&png_bytes2, &Limits::default())
        .expect("decode dark.png")
        .image;
    assert_eq!((img2.width, img2.height), (1280, 720));
    assert_ne!(
        img1.pixels, img2.pixels,
        "core-dark theme switch must visibly change the rendered output"
    );

    // Wait briefly for Alpha's log file to record received input and theme broadcast.
    let mut alpha_log = String::new();
    for _ in 0..20 {
        if let Ok(s) = fs::read_to_string(&log_alpha)
            && s.contains("TEXT:hello")
            && s.contains("THEME:core-dark")
        {
            alpha_log = s;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        alpha_log.contains("TEXT:hello"),
        "Alpha did not receive typed text; log: {alpha_log}"
    );
    assert!(
        alpha_log.contains("THEME:core-dark"),
        "Alpha did not receive theme broadcast; log: {alpha_log}"
    );
    assert!(
        alpha_log.contains("WHEEL:0,-3"),
        "Alpha did not receive wheel event; log: {alpha_log}"
    );

    // 8. Abruptly SIGKILL Beta and verify compositor cleans up Beta without crashing.
    client_b.kill_now();
    let mut beta_gone = false;
    for _ in 0..30 {
        let out = run_uictl(&runtime, &["windows"]);
        if out.status.success() && !String::from_utf8_lossy(&out.stdout).contains("Beta Terminal") {
            beta_gone = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(
        beta_gone,
        "compositor did not clean up SIGKILLed client window"
    );

    // 9. Gracefully close Alpha via `uictl close` and verify it exits cleanly.
    assert!(
        run_uictl(&runtime, &["close", "Alpha Editor"])
            .status
            .success()
    );
    let exit_code = client_a.wait_exit(Duration::from_secs(3));
    assert_eq!(
        exit_code,
        Some(0),
        "Alpha client should exit cleanly on CloseRequested"
    );

    // Verify compositor still answers `uictl windows` with empty list.
    let final_wins = run_uictl(&runtime, &["windows"]);
    assert!(final_wins.status.success());
    assert!(
        String::from_utf8_lossy(&final_wins.stdout)
            .trim()
            .is_empty()
    );

    // Stop compositor cleanly.
    comp_guard.kill_now();
    let _ = fs::remove_dir_all(&runtime);
}

#[test]
fn uictl_validates_pure_arguments_before_connecting() {
    let fake_dir = std::env::temp_dir().join("ferrite-uictl-nosock");
    let _ = fs::create_dir_all(&fake_dir);
    let bad_invocations: &[&[&str]] = &[
        &["move", "abc", "10"],
        &["click", "bogus"],
        &["drag", "1", "2", "3", "4", "999"],
        &["key", "NotARealKey+ZZZ"],
        &["wheel", "nan"],
        &["wait-window", "App", "-5"],
        &["theme", "no-such-theme"],
    ];
    for args in bad_invocations {
        let out = run_uictl(&fake_dir, args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected usage exit 2 without server for {args:?}, got {out:?}"
        );
    }
    let _ = fs::remove_dir_all(&fake_dir);
}
