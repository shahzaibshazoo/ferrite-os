//! Integration tests for Track 16 (`xtask run` and `xtask test`).
//!
//! Covers QEMU command-line generation, QMP protocol handling against a mock
//! Unix socket server, serial expect and timeout enforcement against a pure-Rust
//! mock child process, loopback SSH banner checks and live `qemu-pi4` smoke
//! probes. Never invokes `flash` or `update`.
#![forbid(unsafe_code)]

use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use fe_util::json::{self, Value};
use xtask::config::EXIT_USAGE;
use xtask::paths::WorkspacePaths;
use xtask::run::{
    ClickPoint, QemuLaunchConfig, QemuSession, QmpClient, RunOptions, allocate_loopback_port,
    build_qemu_args, resolve_qemu_binary, run_managed_session, unique_qmp_socket_path,
    validate_screenshot_bytes,
};
use xtask::test::{
    SerialCredentials, format_test_list, run_boot_check, run_command_with_timeout,
    run_login_sequence, run_persist_sequence, run_screenshot_sequence, wait_for_ssh_banner,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_test_dir(prefix: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!("fe-t16-{prefix}-{}-{seq}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn spawn_mock_guest(mode: &str, state_file: Option<&Path>) -> QemuSession {
    let exe = env::current_exe().expect("current test executable");
    let mut cmd = ProcessCommand::new(exe);
    cmd.args([
        "--exact",
        "mock_guest_helper",
        "--ignored",
        "--nocapture",
        "--quiet",
    ]);
    cmd.env("FERRITE_MOCK_GUEST_MODE", mode);
    if let Some(sf) = state_file {
        cmd.env("FERRITE_MOCK_STATE_FILE", sf);
    }
    QemuSession::spawn_command(cmd, "mock-guest", None, false, None, false)
        .expect("spawn mock guest")
}

/// Pure-Rust child helper spawned by serial expect and timeout tests.
#[test]
#[ignore = "helper process invoked by integration tests"]
fn mock_guest_helper() {
    let Ok(mode) = env::var("FERRITE_MOCK_GUEST_MODE") else {
        return;
    };
    let mut out = std::io::stdout();
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());

    match mode.as_str() {
        "boot" => {
            let _ = writeln!(out, "[    0.001200] Ferrite 0.1.0");
            let _ = writeln!(out, "[    0.014500] board: Raspberry Pi 4 Model B");
            let _ = writeln!(out, "[    0.095000] starting /bin/init");
            let _ = write!(out, "ferrite login: ");
            let _ = out.flush();
            thread::sleep(Duration::from_secs(5));
        }
        "panic" => {
            let _ = writeln!(out, "[    0.001200] Ferrite 0.1.0");
            let _ = writeln!(out, "[    0.020000] kernel panic: out of memory");
            let _ = out.flush();
            thread::sleep(Duration::from_secs(2));
        }
        "hang" => {
            let _ = writeln!(out, "[    0.001200] Ferrite 0.1.0");
            let _ = writeln!(out, "[    0.015000] waiting on device...");
            let _ = out.flush();
            thread::sleep(Duration::from_secs(30));
        }
        "login" | "persist" => {
            let state_path = env::var_os("FERRITE_MOCK_STATE_FILE").map(PathBuf::from);
            let _ = writeln!(out, "[    0.001000] Ferrite 0.1.0");
            let _ = writeln!(out, "[    0.080000] starting /bin/init");
            let _ = write!(out, "ferrite login: ");
            let _ = out.flush();

            let mut user = String::new();
            if reader.read_line(&mut user).unwrap_or(0) == 0 {
                return;
            }
            let user = user.trim().to_string();
            let _ = write!(out, "Password: ");
            let _ = out.flush();

            let mut pass = String::new();
            if reader.read_line(&mut pass).unwrap_or(0) == 0 {
                return;
            }
            let pass = pass.trim().to_string();

            if user != "alice" || pass != "mock-pass-42" {
                let _ = writeln!(out, "Login incorrect");
                let _ = out.flush();
                thread::sleep(Duration::from_secs(2));
                return;
            }

            let prompt = format!("{user}@ferrite:/home/{user}$ ");
            let _ = writeln!(out, "Last login: Mon 28 Dec 2026 12:00 UTC on console");
            let _ = write!(out, "{prompt}");
            let _ = out.flush();

            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim();
                // Echo back the input line like a real serial TTY.
                let _ = writeln!(out, "{trimmed}");
                if trimmed == "echo FERRITE''_LOGIN_OK" {
                    let _ = writeln!(out, "FERRITE_LOGIN_OK");
                } else if trimmed == "echo FERRITE''_PERSIST_WRITTEN" {
                    let _ = writeln!(out, "FERRITE_PERSIST_WRITTEN");
                } else if trimmed == "pwd && echo FERRITE''_PWD_OK" {
                    let _ = writeln!(out, "\x1b[?2004l\x1b[?25h/home/{user}");
                    let _ = writeln!(out, "FERRITE_PWD_OK");
                } else if trimmed == "pwd" {
                    let _ = writeln!(out, "/home/{user}");
                } else if trimmed == "id" {
                    let _ = writeln!(
                        out,
                        "uid=1000({user}) gid=1000({user}) groups=1000({user}),10(admin)"
                    );
                } else if let Some(rest) = trimmed.strip_prefix("echo '")
                    && let Some((payload, tail)) = rest.split_once("' > ")
                {
                    if let Some(ref sf) = state_path {
                        let _ = fs::write(sf, format!("{payload}\n"));
                    }
                    if tail.contains("echo FERRITE''_PERSIST_WRITTEN") {
                        let _ = writeln!(out, "FERRITE_PERSIST_WRITTEN");
                    }
                } else if trimmed == "sync" {
                    // Flushed to host temp file on write.
                } else if trimmed.starts_with("cat ") {
                    if let Some(ref sf) = state_path
                        && let Ok(content) = fs::read_to_string(sf)
                    {
                        let _ = write!(out, "{content}");
                    }
                } else if trimmed == "poweroff" || trimmed == "reboot" {
                    let _ = writeln!(out, "init: shutting down");
                    let _ = out.flush();
                    break;
                }
                let _ = write!(out, "{prompt}");
                let _ = out.flush();
            }
        }
        "early_exit" => {
            let _ = writeln!(out, "[    0.001000] Ferrite early boot failure");
            let _ = out.flush();
            let _ = writeln!(std::io::stderr(), "qemu-mock: fatal config error");
            std::process::exit(42);
        }
        "panic_after_banner" => {
            let _ = writeln!(out, "[    0.001200] Ferrite 0.1.0");
            let _ = out.flush();
            thread::sleep(Duration::from_millis(120));
            let _ = writeln!(out, "[    0.050000] kernel panic: framebuffer init failed");
            let _ = out.flush();
            thread::sleep(Duration::from_secs(5));
        }
        "large_output" => {
            let chunk = vec![b'A'; 4096];
            let err_chunk = vec![b'E'; 4096];
            let mut err = std::io::stderr();
            for _ in 0..48 {
                let _ = out.write_all(&chunk);
                let _ = err.write_all(&err_chunk);
            }
            let _ = out.flush();
            let _ = err.flush();
        }
        "login_broken_pwd" | "login_broken_id" | "login_slow_argon2" => {
            let _ = writeln!(out, "[    0.001000] Ferrite 0.1.0");
            let _ = writeln!(out, "[    0.080000] starting /bin/init");
            let _ = write!(out, "ferrite login: ");
            let _ = out.flush();

            let mut user = String::new();
            if reader.read_line(&mut user).unwrap_or(0) == 0 {
                return;
            }
            let user = user.trim().to_string();
            let _ = write!(out, "Password: ");
            let _ = out.flush();

            let mut pass = String::new();
            if reader.read_line(&mut pass).unwrap_or(0) == 0 {
                return;
            }
            let pass = pass.trim().to_string();

            if mode == "login_slow_argon2" {
                thread::sleep(Duration::from_millis(350));
            }

            if user != "alice" || pass != "mock-pass-42" {
                let _ = writeln!(out, "Login incorrect");
                let _ = out.flush();
                thread::sleep(Duration::from_secs(2));
                return;
            }

            let prompt = format!("{user}@ferrite:/home/{user}$ ");
            let _ = writeln!(out, "Last login: Mon 28 Dec 2026 12:00 UTC on console");
            let _ = write!(out, "{prompt}");
            let _ = out.flush();

            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim();
                let _ = writeln!(out, "{trimmed}");
                if trimmed == "echo FERRITE''_LOGIN_OK" {
                    let _ = writeln!(out, "FERRITE_LOGIN_OK");
                } else if trimmed == "pwd" || trimmed == "pwd && echo FERRITE''_PWD_OK" {
                    if mode == "login_broken_pwd" {
                        let _ = writeln!(out, "pwd: command failed");
                    } else {
                        let _ = writeln!(out, "/home/{user}");
                        if trimmed.contains("FERRITE''_PWD_OK") {
                            let _ = writeln!(out, "FERRITE_PWD_OK");
                        }
                    }
                } else if trimmed == "id" {
                    if mode == "login_broken_id" {
                        let _ = writeln!(out, "id: command failed");
                    } else {
                        let _ = writeln!(
                            out,
                            "uid=1000({user}) gid=1000({user}) groups=1000({user}),10(admin)"
                        );
                    }
                }
                let _ = write!(out, "{prompt}");
                let _ = out.flush();
            }
        }
        _ => {}
    }
}

#[test]
fn qemu_cmdline_generation_sd_usb_headless_qmp_and_loopback() {
    let base = QemuLaunchConfig {
        qemu_bin: PathBuf::from("/tmp/ferrite_build/bin/qemu-pi4"),
        kernel: PathBuf::from("/target/kernel8.img"),
        dtb: PathBuf::from("/repo/third_party/firmware/bcm2711-rpi-4-b.dtb"),
        initrd: Some(PathBuf::from("/target/system.img")),
        disk_image: Some(PathBuf::from("/target/ferrite.img")),
        append: Some("panic=0 mem=384".to_string()),
        ssh_port: 2299,
        usb: false,
        headless: true,
        no_reboot: false,
        qmp_socket: Some(PathBuf::from("/tmp/fe-qmp.sock")),
        extra_args: Vec::new(),
    };

    let sd_args = build_qemu_args(&base);
    assert!(sd_args.windows(2).any(|w| w == ["-M", "raspi4b"]));
    assert!(
        sd_args
            .windows(2)
            .any(|w| w == ["-nic", "user,hostfwd=tcp:127.0.0.1:2299-:22"])
    );
    assert!(
        !sd_args
            .iter()
            .any(|a| a.contains("0.0.0.0") || a.contains("hostfwd=tcp::"))
    );
    assert!(
        sd_args
            .windows(2)
            .any(|w| w == ["-drive", "if=sd,format=raw,file=/target/ferrite.img"])
    );
    assert!(sd_args.windows(2).any(|w| w == ["-display", "none"]));
    assert!(
        sd_args
            .windows(2)
            .any(|w| w == ["-qmp", "unix:/tmp/fe-qmp.sock,server=on,wait=off"])
    );

    let mut usb_cfg = base;
    usb_cfg.usb = true;
    let usb_args = build_qemu_args(&usb_cfg);
    assert!(
        usb_args
            .windows(2)
            .any(|w| { w == ["-device", "qemu-xhci,msi=off,msix=off,id=xhci,bus=pcie.1",] })
    );
    assert!(
        usb_args
            .windows(2)
            .any(|w| w == ["-device", "usb-kbd,bus=xhci.0"])
    );
    assert!(
        usb_args
            .windows(2)
            .any(|w| w == ["-device", "usb-tablet,bus=xhci.0"])
    );
    assert!(usb_args.windows(2).any(|w| {
        w == [
            "-drive",
            "if=none,id=stick,format=raw,file=/target/ferrite.img",
        ]
    }));
    assert!(
        usb_args
            .windows(2)
            .any(|w| w == ["-device", "usb-storage,drive=stick,bus=xhci.0"])
    );
    assert!(!usb_args.iter().any(|a| a.contains("if=sd")));
}

#[test]
fn qmp_client_against_mock_unix_server_capabilities_events_screendump_input_quit() {
    let dir = temp_test_dir("qmp");
    let sock_path = unique_qmp_socket_path(&dir, "mock").expect("socket path");
    let listener = UnixListener::bind(&sock_path).expect("bind mock QMP listener");
    let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let received_server = Arc::clone(&received);

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept client");
        let mut writer = stream.try_clone().expect("clone stream");
        let mut reader = BufReader::new(stream);

        let greeting = r#"{"QMP":{"version":{"qemu":{"major":11,"minor":2,"micro":0}},"capabilities":["oob"]}}"#;
        writeln!(writer, "{greeting}").expect("send greeting");
        writer.flush().expect("flush greeting");

        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let trimmed = line.trim().to_string();
            let parsed = json::parse(&trimmed).expect("valid JSON request");
            let cmd = parsed
                .get("execute")
                .and_then(Value::as_str)
                .expect("execute field")
                .to_string();
            received_server.lock().expect("lock").push(trimmed.clone());

            match cmd.as_str() {
                "qmp_capabilities" => {
                    writeln!(writer, r#"{{"return":{{}}}}"#).expect("caps reply");
                }
                "screendump" => {
                    // Emit an async event first to confirm the client skips it.
                    writeln!(
                        writer,
                        r#"{{"timestamp":{{"seconds":1,"microseconds":0}},"event":"RESUME"}}"#
                    )
                    .expect("event");
                    let filename = parsed
                        .get("arguments")
                        .and_then(|a| a.get("filename"))
                        .and_then(Value::as_str)
                        .expect("filename arg");
                    let mut ppm = b"P6\n4 3\n255\n".to_vec();
                    ppm.extend_from_slice(&[0x33u8; 4 * 3 * 3]);
                    fs::write(filename, &ppm).expect("write mock ppm");
                    writeln!(writer, r#"{{"return":{{}}}}"#).expect("screendump reply");
                }
                "input-send-event" => {
                    writeln!(writer, r#"{{"return":{{}}}}"#).expect("input reply");
                }
                "quit" => {
                    writeln!(
                        writer,
                        r#"{{"timestamp":{{"seconds":2,"microseconds":0}},"event":"SHUTDOWN"}}"#
                    )
                    .expect("shutdown event");
                    writeln!(writer, r#"{{"return":{{}}}}"#).expect("quit reply");
                    writer.flush().expect("flush");
                    break;
                }
                _ => {
                    writeln!(
                        writer,
                        r#"{{"error":{{"class":"CommandNotFound","desc":"unknown"}}}}"#
                    )
                    .expect("err reply");
                }
            }
            writer.flush().expect("flush");
            line.clear();
        }
    });

    let mut client = QmpClient::connect(&sock_path, Duration::from_secs(3)).expect("connect");

    let png_path = dir.join("frame.png");
    client
        .screendump(&png_path, Duration::from_secs(3))
        .expect("screendump png");
    let png_bytes = fs::read(&png_path).expect("read png");
    assert_eq!(
        validate_screenshot_bytes(&png_bytes).expect("valid png"),
        (4, 3)
    );

    let ppm_path = dir.join("frame.ppm");
    client
        .screendump(&ppm_path, Duration::from_secs(3))
        .expect("screendump ppm");
    let ppm_bytes = fs::read(&ppm_path).expect("read ppm");
    assert_eq!(
        validate_screenshot_bytes(&ppm_bytes).expect("valid ppm"),
        (4, 3)
    );

    client
        .send_keys("ctrl+c ret", Duration::from_secs(3))
        .expect("send keys");
    client
        .click(
            ClickPoint { x: 640, y: 360 },
            1280,
            720,
            Duration::from_secs(3),
        )
        .expect("send click");
    client.quit(Duration::from_secs(3)).expect("quit");

    server.join().expect("server thread");

    let log = received.lock().expect("lock");
    assert!(log[0].contains("qmp_capabilities"));
    assert!(log.iter().any(|m| m.contains(r#""data":"ctrl""#)));
    assert!(log.iter().any(|m| m.contains(r#""data":"ret""#)));
    assert!(log.iter().any(|m| m.contains(r#""type":"abs""#)));
    assert!(log.iter().any(|m| m.contains(r#""button":"left""#)));
    assert!(log.last().is_some_and(|m| m.contains("quit")));

    let _ = fs::remove_file(&sock_path);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn qmp_client_propagates_errors_and_enforces_timeouts() {
    let dir = temp_test_dir("qmp-err");

    // 1. Connect timeout on missing socket path.
    let missing_sock = dir.join("does-not-exist.sock");
    let start = Instant::now();
    let err = QmpClient::connect(&missing_sock, Duration::from_millis(120)).err();
    assert!(err.is_some(), "missing socket must fail");
    assert!(start.elapsed() < Duration::from_secs(2));

    // 2. QMP error payload and command response timeout.
    let sock_path = unique_qmp_socket_path(&dir, "err").expect("socket path");
    let listener = UnixListener::bind(&sock_path).expect("bind err listener");
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        writeln!(writer, r#"{{"QMP":{{"version":{{}},"capabilities":[]}}}}"#).expect("greeting");
        writer.flush().expect("flush");

        let mut line = String::new();
        // capabilities
        let _ = reader.read_line(&mut line);
        writeln!(writer, r#"{{"return":{{}}}}"#).expect("caps");
        writer.flush().expect("flush");
        line.clear();

        // error command
        let _ = reader.read_line(&mut line);
        writeln!(
            writer,
            r#"{{"error":{{"class":"DeviceNotFound","desc":"display missing"}}}}"#
        )
        .expect("err");
        writer.flush().expect("flush");
        line.clear();

        // hung command: read request and sleep without replying
        let _ = reader.read_line(&mut line);
        thread::sleep(Duration::from_millis(700));
    });

    let mut client = QmpClient::connect(&sock_path, Duration::from_secs(2)).expect("connect");
    let err = client
        .execute("screendump", None, Duration::from_secs(2))
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("DeviceNotFound") && msg.contains("display missing"));

    let t_start = Instant::now();
    let timeout_err = client
        .execute("query-status", None, Duration::from_millis(180))
        .unwrap_err();
    assert!(t_start.elapsed() < Duration::from_secs(2));
    assert!(
        timeout_err
            .to_string()
            .contains("failed reading QMP response")
            || timeout_err.to_string().contains("timed out")
    );

    server.join().expect("server thread");
    let _ = fs::remove_file(&sock_path);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn serial_expect_boot_login_and_persist_against_mock_child() {
    let dir = temp_test_dir("serial");

    // 1. Boot marker check.
    let mut boot_session = spawn_mock_guest("boot", None);
    let detail = run_boot_check(&mut boot_session, Duration::from_secs(5)).expect("boot check");
    assert!(detail.contains("init startup"));
    assert!(detail.contains("login prompt"));
    let _ = boot_session.kill_and_reap();

    // 2. Serial login + command verification (valid credentials).
    let good_creds = SerialCredentials {
        user: "alice".to_string(),
        password: "mock-pass-42".to_string(),
    };
    let mut login_session = spawn_mock_guest("login", None);
    run_boot_check(&mut login_session, Duration::from_secs(5)).expect("boot before login");
    let login_detail = run_login_sequence(&mut login_session, &good_creds, Duration::from_secs(5))
        .expect("login check");
    assert!(login_detail.contains("alice"));
    let _ = login_session.kill_and_reap();

    // 3. Invalid credentials must fail promptly with Login incorrect.
    let bad_creds = SerialCredentials {
        user: "alice".to_string(),
        password: "wrong-password".to_string(),
    };
    let mut bad_session = spawn_mock_guest("login", None);
    run_boot_check(&mut bad_session, Duration::from_secs(5)).expect("boot before bad login");
    let bad_err =
        run_login_sequence(&mut bad_session, &bad_creds, Duration::from_secs(5)).unwrap_err();
    assert!(bad_err.to_string().contains("Login incorrect"));
    let _ = bad_session.kill_and_reap();

    // 4. Two-boot persistence check across two separate child processes.
    let state_file = dir.join("persist-disk.txt");
    let persist_detail = run_persist_sequence(
        |_boot_num| Ok(spawn_mock_guest("persist", Some(&state_file))),
        &good_creds,
        "persist-token-987654",
        Duration::from_secs(10),
    )
    .expect("persist sequence");
    assert!(persist_detail.contains("survived clean restart"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn serial_expect_detects_panic_and_enforces_hard_watchdog_timeout() {
    // 1. Fail-fast on kernel panic.
    let mut panic_session = spawn_mock_guest("panic", None);
    let err = run_boot_check(&mut panic_session, Duration::from_secs(5)).unwrap_err();
    assert!(err.to_string().contains("kernel panic"));
    let _ = panic_session.kill_and_reap();

    // 2. Timeout when markers never arrive + watchdog kills hung child cleanly.
    let mut hang_session = spawn_mock_guest("hang", None);
    let start = Instant::now();
    let err = run_boot_check(&mut hang_session, Duration::from_millis(350)).unwrap_err();
    let elapsed = start.elapsed();
    assert!(elapsed < Duration::from_secs(3));
    assert!(err.to_string().contains("timed out"));
    assert!(err.to_string().contains("waiting on device"));

    let exit_err = hang_session
        .wait_exit(Duration::from_millis(200))
        .unwrap_err();
    assert!(exit_err.to_string().contains("terminated"));
}

#[test]
fn ssh_banner_probe_succeeds_on_loopback_and_fails_clearly_when_closed() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock sshd");
    let port = listener.local_addr().expect("addr").port();
    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.write_all(b"SSH-2.0-Ferrite_0.1\r\n");
            let _ = stream.flush();
        }
    });

    let banner = wait_for_ssh_banner(port, Duration::from_secs(2)).expect("ssh banner");
    assert_eq!(banner, "SSH-2.0-Ferrite_0.1");
    server.join().expect("server thread");

    // Closed loopback port must fail clearly (never fake a pass).
    let closed_port = allocate_loopback_port().expect("free loopback port");
    let err = wait_for_ssh_banner(closed_port, Duration::from_millis(350)).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("sshd"));
    assert!(msg.contains("127.0.0.1"));
}

#[test]
fn cli_test_list_and_unknown_test_dispatch() {
    let list = format_test_list();
    for name in ["boot", "login", "persist", "ssh", "screenshot"] {
        assert!(list.contains(name), "test list missing {name}");
    }

    let paths = WorkspacePaths::new("/repo", "/target");
    xtask::dispatch(&paths, &["test".to_string(), "--list".to_string()])
        .expect("xtask test --list succeeds");

    let err =
        xtask::dispatch(&paths, &["test".to_string(), "not-a-real-test".to_string()]).unwrap_err();
    assert_eq!(err.exit_code(), EXIT_USAGE);
}

#[test]
fn qemu_live_smoke_version_qmp_screendump_and_usb_flags() {
    let qemu_bin = resolve_qemu_binary().expect("qemu-pi4 binary available");

    // 1. Verify qemu-pi4 --version runs cleanly.
    let ver = ProcessCommand::new(&qemu_bin)
        .arg("--version")
        .output()
        .expect("run qemu --version");
    assert!(ver.status.success(), "qemu --version failed");
    let ver_text = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_text.contains("QEMU emulator version"));

    let dir = temp_test_dir("qemu-smoke");
    let disk = dir.join("empty-sd.img");
    let f = File::create(&disk).expect("create empty disk");
    f.set_len(1024 * 1024).expect("size disk");
    drop(f);

    // 2. Headless raspi4b smoke launch (stopped at reset with -S) + real QMP screendump -> PNG.
    let port_sd = allocate_loopback_port().expect("loopback port");
    let sock_sd = unique_qmp_socket_path(&dir, "sd").expect("sd qmp sock");
    let mut cmd_sd = ProcessCommand::new(&qemu_bin);
    cmd_sd.args([
        "-M",
        "raspi4b",
        "-display",
        "none",
        "-serial",
        "stdio",
        "-S",
        "-nic",
        &format!("user,hostfwd=tcp:127.0.0.1:{port_sd}-:22"),
        "-drive",
        &format!("if=sd,format=raw,file={}", disk.display()),
        "-qmp",
        &format!("unix:{},server=on,wait=off", sock_sd.display()),
    ]);
    let mut sess_sd =
        QemuSession::spawn_command(cmd_sd, "qemu-pi4", Some(sock_sd), true, None, false)
            .expect("spawn headless qemu sd");
    let mut qmp = sess_sd
        .connect_qmp(Duration::from_secs(5))
        .expect("connect real qemu QMP");
    let png_out = dir.join("real-qemu.png");
    qmp.screendump(&png_out, Duration::from_secs(5))
        .expect("real qemu screendump to png");
    let png_bytes = fs::read(&png_out).expect("read real png");
    let (w, h) = validate_screenshot_bytes(&png_bytes).expect("valid real qemu png");
    assert!(w > 0 && h > 0, "expected non-zero framebuffer dimensions");
    qmp.quit(Duration::from_secs(5)).expect("quit qemu sd");
    let status = sess_sd
        .wait_exit(Duration::from_secs(5))
        .expect("qemu sd clean exit");
    assert!(status.success(), "qemu sd exited with {status}");

    // 3. Headless raspi4b smoke launch with exact docs/kernel-open.md section 3 USB flags.
    let port_usb = allocate_loopback_port().expect("loopback port");
    let sock_usb = unique_qmp_socket_path(&dir, "usb").expect("usb qmp sock");
    let mut cmd_usb = ProcessCommand::new(&qemu_bin);
    cmd_usb.args([
        "-M",
        "raspi4b",
        "-display",
        "none",
        "-serial",
        "stdio",
        "-S",
        "-nic",
        &format!("user,hostfwd=tcp:127.0.0.1:{port_usb}-:22"),
        "-device",
        "qemu-xhci,msi=off,msix=off,id=xhci,bus=pcie.1",
        "-device",
        "usb-kbd,bus=xhci.0",
        "-device",
        "usb-tablet,bus=xhci.0",
        "-drive",
        &format!("if=none,id=stick,format=raw,file={}", disk.display()),
        "-device",
        "usb-storage,drive=stick,bus=xhci.0",
        "-qmp",
        &format!("unix:{},server=on,wait=off", sock_usb.display()),
    ]);
    let mut sess_usb =
        QemuSession::spawn_command(cmd_usb, "qemu-pi4", Some(sock_usb), true, None, false)
            .expect("spawn headless qemu usb");
    let mut qmp_usb = sess_usb
        .connect_qmp(Duration::from_secs(5))
        .expect("connect real qemu USB QMP");
    qmp_usb.quit(Duration::from_secs(5)).expect("quit qemu usb");
    let status_usb = sess_usb
        .wait_exit(Duration::from_secs(5))
        .expect("qemu usb clean exit");
    assert!(status_usb.success(), "qemu usb exited with {status_usb}");

    let _ = fs::remove_dir_all(&dir);
}

fn spawn_mock_guest_with_qmp(mode: &str, qmp_sock: PathBuf) -> QemuSession {
    let exe = env::current_exe().expect("current test executable");
    let mut cmd = ProcessCommand::new(exe);
    cmd.args([
        "--exact",
        "mock_guest_helper",
        "--ignored",
        "--nocapture",
        "--quiet",
    ]);
    cmd.env("FERRITE_MOCK_GUEST_MODE", mode);
    QemuSession::spawn_command(cmd, "mock-guest", Some(qmp_sock), true, None, false)
        .expect("spawn mock guest with qmp")
}

#[test]
fn connect_qmp_fails_fast_when_child_exits_early() {
    let dir = temp_test_dir("qmp-early-exit");
    let sock_path = unique_qmp_socket_path(&dir, "never").expect("sock path");
    let mut session = spawn_mock_guest_with_qmp("early_exit", sock_path);

    let start = Instant::now();
    let err = session
        .connect_qmp(Duration::from_secs(4))
        .err()
        .expect("connect_qmp must fail when child exits early");
    let elapsed = start.elapsed();
    let msg = err.to_string();

    assert!(
        elapsed < Duration::from_secs(2),
        "connect_qmp stalled for {elapsed:?} instead of failing fast: {msg}"
    );
    assert!(
        msg.contains("42"),
        "expected exit status in error, got: {msg}"
    );
    assert!(
        msg.contains("Ferrite early boot failure"),
        "expected serial tail in error, got: {msg}"
    );
    assert!(
        msg.contains("qemu-mock: fatal config error"),
        "expected stderr in error, got: {msg}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn screenshot_sequence_detects_panic_during_settle_before_qmp() {
    let dir = temp_test_dir("shot-panic");
    let sock_path = unique_qmp_socket_path(&dir, "panic").expect("sock path");
    let shot_path = dir.join("out.png");
    let mut session = spawn_mock_guest_with_qmp("panic_after_banner", sock_path);

    let start = Instant::now();
    let err = run_screenshot_sequence(
        &mut session,
        &shot_path,
        Duration::from_millis(600),
        Duration::from_secs(4),
    )
    .unwrap_err();
    let elapsed = start.elapsed();
    let msg = err.to_string();

    assert!(
        elapsed < Duration::from_secs(2),
        "screenshot sequence stalled for {elapsed:?}: {msg}"
    );
    assert!(
        msg.contains("kernel panic"),
        "expected kernel panic error, got: {msg}"
    );
    let _ = session.kill_and_reap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_command_with_timeout_drains_large_stdout_and_stderr_without_deadlock() {
    let exe = env::current_exe().expect("current test executable");
    let mut cmd = ProcessCommand::new(exe);
    cmd.args([
        "--exact",
        "mock_guest_helper",
        "--ignored",
        "--nocapture",
        "--quiet",
    ]);
    cmd.env("FERRITE_MOCK_GUEST_MODE", "large_output");

    let output = run_command_with_timeout(cmd, "large-output-mock", Duration::from_secs(2))
        .expect("large output command must complete without pipe deadlock");
    assert!(
        output.len() >= 192 * 1024,
        "expected at least 192 KiB stdout, got {} bytes",
        output.len()
    );
    assert!(output.contains("AAAA"));
}

#[test]
fn headless_screenshot_with_timeout_exits_cleanly_and_timeout_reports_configured_secs() {
    let dir = temp_test_dir("run-shot-timeout");

    // 1. Headless --screenshot with --timeout watchdog must save PNG, quit QEMU and return Ok(()).
    let qemu_bin = resolve_qemu_binary().expect("qemu-pi4 binary available");
    let sock_path = unique_qmp_socket_path(&dir, "shot").expect("qmp sock");
    let shot_path = dir.join("headless-shot.png");
    let mut cmd = ProcessCommand::new(&qemu_bin);
    cmd.args([
        "-M",
        "raspi4b",
        "-display",
        "none",
        "-serial",
        "stdio",
        "-S",
        "-qmp",
        &format!("unix:{},server=on,wait=off", sock_path.display()),
    ]);
    let mut session =
        QemuSession::spawn_command(cmd, "qemu-pi4", Some(sock_path.clone()), true, None, false)
            .expect("spawn headless qemu");

    let shot_opts = RunOptions {
        image: dir.join("none.img"),
        kernel: dir.join("kernel8.img"),
        initrd: dir.join("system.img"),
        dtb: dir.join("dtb"),
        append: None,
        ssh_port: 0,
        usb: false,
        headless: true,
        qmp: Some(sock_path),
        screenshot: Some(shot_path.clone()),
        screenshot_delay_secs: 0,
        keys: None,
        click: None,
        timeout_secs: Some(4),
    };
    let start = Instant::now();
    run_managed_session(&mut session, &shot_opts)
        .expect("headless --screenshot with --timeout must succeed cleanly");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "headless --screenshot idled for {elapsed:?} instead of shutting down after capture"
    );
    let png_bytes = fs::read(&shot_path).expect("read screenshot");
    let (w, h) = validate_screenshot_bytes(&png_bytes).expect("valid png");
    assert!(w > 0 && h > 0);

    // 2. When a session does hit --timeout after prior QMP work, error must report configured opts.timeout_secs.
    let sock2 = unique_qmp_socket_path(&dir, "to").expect("qmp sock 2");
    let listener = UnixListener::bind(&sock2).expect("bind mock qmp");
    let server = thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let mut writer = stream.try_clone().expect("clone");
            let mut reader = BufReader::new(stream);
            let _ = writeln!(writer, r#"{{"QMP":{{"version":{{}},"capabilities":[]}}}}"#);
            let _ = writer.flush();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                let is_input = line.contains("input-send-event");
                if is_input {
                    thread::sleep(Duration::from_millis(350));
                }
                let _ = writeln!(writer, r#"{{"return":{{}}}}"#);
                let _ = writer.flush();
                line.clear();
            }
        }
    });

    let mut hang_session = spawn_mock_guest_with_qmp("hang", sock2.clone());
    let timeout_opts = RunOptions {
        image: dir.join("none.img"),
        kernel: dir.join("kernel8.img"),
        initrd: dir.join("system.img"),
        dtb: dir.join("dtb"),
        append: None,
        ssh_port: 0,
        usb: false,
        headless: true,
        qmp: Some(sock2.clone()),
        screenshot: None,
        screenshot_delay_secs: 0,
        keys: Some("ret".to_string()),
        click: None,
        timeout_secs: Some(1),
    };
    let err = run_managed_session(&mut hang_session, &timeout_opts).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("exceeded 1s timeout"),
        "expected configured 1s timeout in error, got: {msg}"
    );
    let _ = hang_session.kill_and_reap();
    let _ = server.join();
    let _ = fs::remove_file(&sock2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn login_sequence_does_not_false_match_prompt_on_broken_pwd_or_id() {
    let creds = SerialCredentials {
        user: "alice".to_string(),
        password: "mock-pass-42".to_string(),
    };

    let mut bad_pwd = spawn_mock_guest("login_broken_pwd", None);
    run_boot_check(&mut bad_pwd, Duration::from_secs(5)).expect("boot");
    let pwd_res = run_login_sequence(&mut bad_pwd, &creds, Duration::from_millis(900));
    assert!(
        pwd_res.is_err(),
        "run_login_sequence must fail when pwd fails instead of matching prompt slash"
    );
    let _ = bad_pwd.kill_and_reap();

    let mut bad_id = spawn_mock_guest("login_broken_id", None);
    run_boot_check(&mut bad_id, Duration::from_secs(5)).expect("boot");
    let id_res = run_login_sequence(&mut bad_id, &creds, Duration::from_millis(900));
    assert!(
        id_res.is_err(),
        "run_login_sequence must fail when id omits uid= instead of matching prompt username"
    );
    let _ = bad_id.kill_and_reap();

    let mut slow = spawn_mock_guest("login_slow_argon2", None);
    run_boot_check(&mut slow, Duration::from_secs(5)).expect("boot");
    let detail = run_login_sequence(&mut slow, &creds, Duration::from_secs(5))
        .expect("slow Argon2id login should succeed by waiting for prompt");
    assert!(detail.contains("alice"));
    let _ = slow.kill_and_reap();
}
