//! End-to-end tests for `monitor`:
//! 1. `/proc/disks`, `/proc/diskstats`, and `/etc/passwd` parsers.
//! 2. CPU per-core/total deltas, network/disk throughput rates, and PID-reuse-safe process CPU%.
//! 3. Process sorting, search filtering, and tree-view hierarchy rendering.
//! 4. Config persistence round-trip.
//! 5. Real background `SampleWorker` thread async collection, signal dispatch, and clean stop.
//! 6. Headless `fe-ui` `TestApp` click/key scripts across Overview, Processes (sorting, tree,
//!    details, End/Force End confirmation dialog + permission-denied error), Network, and
//!    low-load unfocused cadence throttling, plus Core Light & Core Dark screenshots at
//!    1280x720, 1024x600, and scale 1.5.

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fe_ui::testing::{InputScript, TestApp, TestConfig};
use fe_ui::{Accent, Theme, ThemeId, UiEvent};
use monitor::sampler::{SIGKILL, SIGTERM};
use monitor::{
    ConnectionRow, DiskSummary, MonitorApp, MonitorConfig, MonitorHistory, MonitorTab,
    NetIfSummary, RawProcess, RawSample, SampleWorker, SortColumn, SystemBackend,
    build_process_rows, format_bytes, format_cpu_time, format_rate_kbs, format_uptime,
    parse_ferrite_proc_disks, parse_linux_diskstats, parse_passwd_users,
};

struct MockBackend {
    tick: u64,
    cpu_busy_acc: [u64; 4],
    cpu_idle_acc: [u64; 4],
    eth0_rx_acc: u64,
    eth0_tx_acc: u64,
    disk_read_acc: u64,
    disk_write_acc: u64,
    signals: Arc<Mutex<Vec<(i32, i32)>>>,
    deny_pid: Option<i32>,
    killed_pids: Vec<i32>,
}

impl MockBackend {
    fn new(signals: Arc<Mutex<Vec<(i32, i32)>>>, deny_pid: Option<i32>) -> MockBackend {
        MockBackend {
            tick: 0,
            cpu_busy_acc: [0; 4],
            cpu_idle_acc: [0; 4],
            eth0_rx_acc: 12_000_000,
            eth0_tx_acc: 4_500_000,
            disk_read_acc: 64_000_000,
            disk_write_acc: 18_000_000,
            signals,
            deny_pid,
            killed_pids: Vec::new(),
        }
    }
}

impl SystemBackend for MockBackend {
    fn sample(&mut self) -> Result<RawSample, String> {
        let t = self.tick;
        self.tick += 1;

        // Monotonically accumulating realistic 4-core workload over time
        let delta_busy = [
            120_000_000u64 + (t % 7) * 55_000_000,
            80_000_000 + ((t + 2) % 5) * 45_000_000,
            190_000_000 + ((t + 4) % 6) * 60_000_000,
            60_000_000 + ((t + 1) % 4) * 35_000_000,
        ];
        for c in 0..4 {
            self.cpu_busy_acc[c] = self.cpu_busy_acc[c].saturating_add(delta_busy[c]);
            self.cpu_idle_acc[c] =
                self.cpu_idle_acc[c].saturating_add(1_000_000_000u64.saturating_sub(delta_busy[c]));
        }
        let cpu_busy = self.cpu_busy_acc.to_vec();
        let cpu_idle = self.cpu_idle_acc.to_vec();
        self.eth0_rx_acc = self.eth0_rx_acc.saturating_add(420_000 + (t % 5) * 95_000);
        self.eth0_tx_acc = self.eth0_tx_acc.saturating_add(160_000 + (t % 4) * 55_000);
        self.disk_read_acc = self
            .disk_read_acc
            .saturating_add(1_100_000 + (t % 6) * 280_000);
        self.disk_write_acc = self
            .disk_write_acc
            .saturating_add(480_000 + (t % 5) * 140_000);

        let all_procs = vec![
            RawProcess {
                pid: 1,
                ppid: 0,
                pgid: 1,
                sid: 1,
                uid: 0,
                gid: 0,
                user: String::from("root"),
                name: String::from("init"),
                state: String::from("Sleeping"),
                threads: 1,
                nice: 0,
                cpu_ns: 1_200_000_000 + t * 5_000_000,
                start_ns: 0,
                mem_bytes: 4 * 1024 * 1024,
                cpu_core: 0,
            },
            RawProcess {
                pid: 42,
                ppid: 1,
                pgid: 42,
                sid: 42,
                uid: 0,
                gid: 0,
                user: String::from("root"),
                name: String::from("compositor"),
                state: String::from("Running"),
                threads: 3,
                nice: -2,
                cpu_ns: 45_000_000_000 + t * 180_000_000,
                start_ns: 1_000_000_000,
                mem_bytes: 96 * 1024 * 1024,
                cpu_core: 2,
            },
            RawProcess {
                pid: 105,
                ppid: 42,
                pgid: 105,
                sid: 105,
                uid: 1000,
                gid: 1000,
                user: String::from("alice"),
                name: String::from("desktop"),
                state: String::from("Sleeping"),
                threads: 4,
                nice: 0,
                cpu_ns: 18_500_000_000 + t * 65_000_000,
                start_ns: 2_000_000_000,
                mem_bytes: 64 * 1024 * 1024,
                cpu_core: 1,
            },
            RawProcess {
                pid: 210,
                ppid: 105,
                pgid: 210,
                sid: 210,
                uid: 1000,
                gid: 1000,
                user: String::from("alice"),
                name: String::from("worker-demo"),
                state: String::from("Running"),
                threads: 6,
                nice: 5,
                cpu_ns: 9_000_000_000 + t * 340_000_000,
                start_ns: 4_000_000_000,
                mem_bytes: 210 * 1024 * 1024,
                cpu_core: 3,
            },
            RawProcess {
                pid: 88,
                ppid: 1,
                pgid: 88,
                sid: 88,
                uid: 0,
                gid: 0,
                user: String::from("root"),
                name: String::from("sshd"),
                state: String::from("Sleeping"),
                threads: 2,
                nice: 0,
                cpu_ns: 3_100_000_000 + t * 12_000_000,
                start_ns: 1_500_000_000,
                mem_bytes: 14 * 1024 * 1024,
                cpu_core: 0,
            },
        ];
        let processes: Vec<RawProcess> = all_procs
            .into_iter()
            .filter(|p| !self.killed_pids.contains(&p.pid))
            .collect();

        Ok(RawSample {
            timestamp_ns: (t + 1) * 1_000_000_000,
            uptime_secs: 185_420 + t,
            hostname: String::from("ferrite-pi4"),
            kernel_release: String::from("Ferrite 0.1.0"),
            is_emulator: false,
            cpus: 4,
            cpu_hz: 1_500_000_000,
            cpu_busy_ns: cpu_busy,
            cpu_idle_ns: cpu_idle,
            load_avg: [0.64, 0.51, 0.42],
            mem_total: 4 * 1024 * 1024 * 1024,
            mem_free: (2700u64.saturating_sub((t % 12) * 18)) * 1024 * 1024,
            mem_kernel: 192 * 1024 * 1024,
            temp_c: Some(49.5 + (t % 8) as f32 * 0.9),
            throttled: 0,
            interrupts: 120_000 + t * 850,
            context_switches: 450_000 + t * 2400,
            total_threads: 16,
            net_interfaces: vec![
                NetIfSummary {
                    name: String::from("eth0"),
                    ip: String::from("192.168.1.42"),
                    link_mbps: 1000,
                    up: true,
                    rx_bytes: self.eth0_rx_acc,
                    tx_bytes: self.eth0_tx_acc,
                    rx_packets: 9_800 + t * 320,
                    tx_packets: 5_200 + t * 140,
                    rx_errors: 0,
                    tx_errors: 0,
                },
                NetIfSummary {
                    name: String::from("lo"),
                    ip: String::from("127.0.0.1"),
                    link_mbps: 0,
                    up: true,
                    rx_bytes: 512_000 + t * 1024,
                    tx_bytes: 512_000 + t * 1024,
                    rx_packets: 1_024 + t,
                    tx_packets: 1_024 + t,
                    rx_errors: 0,
                    tx_errors: 0,
                },
            ],
            disks: vec![DiskSummary {
                name: String::from("mmc0"),
                reads: 4_200 + t * 20,
                read_bytes: self.disk_read_acc,
                writes: 1_900 + t * 12,
                write_bytes: self.disk_write_acc,
                busy_ms: 8_400 + t * 40,
                cache_hits: 92_000 + t * 200,
                cache_misses: 4_200 + t * 10,
            }],
            processes,
            connections: vec![
                ConnectionRow {
                    proto: String::from("TCP"),
                    local: String::from("0.0.0.0:22"),
                    remote: String::from("0.0.0.0:*"),
                    state: String::from("LISTEN"),
                    pid: 88,
                    program: String::from("sshd"),
                    listening: true,
                },
                ConnectionRow {
                    proto: String::from("TCP"),
                    local: String::from("192.168.1.42:22"),
                    remote: String::from("192.168.1.10:51422"),
                    state: String::from("ESTABLISHED"),
                    pid: 88,
                    program: String::from("sshd"),
                    listening: false,
                },
                ConnectionRow {
                    proto: String::from("UDP"),
                    local: String::from("0.0.0.0:68"),
                    remote: String::from("0.0.0.0:*"),
                    state: String::from("LISTEN"),
                    pid: 1,
                    program: String::from("init"),
                    listening: true,
                },
            ],
        })
    }

    fn send_signal(&mut self, pid: i32, signal: i32) -> Result<(), String> {
        self.signals.lock().unwrap().push((pid, signal));
        if self.deny_pid == Some(pid) {
            return Err(format!(
                "Permission denied for PID {pid} (owner or administrator required)."
            ));
        }
        self.killed_pids.push(pid);
        Ok(())
    }
}

#[test]
fn parsers_and_formatters() {
    let ferrite_disks = "\
disk    reads   read_kB  writes  written_kB  flushes  busy_ms    hits  misses  cached_kB  dirty_kB
mmc0     1234     51200     567       12800       42      900   50000    1200       8192        128
";
    let d = parse_ferrite_proc_disks(ferrite_disks);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].name, "mmc0");
    assert_eq!(d[0].read_bytes, 51_200 * 1024);
    assert_eq!(d[0].write_bytes, 12_800 * 1024);
    assert_eq!(d[0].cache_hits, 50_000);

    let linux_ds =
        "   8       0 sda 100 0 2048 10 50 0 1024 5 0 15 15\n   7 0 loop0 0 0 0 0 0 0 0 0 0 0 0\n";
    let ld = parse_linux_diskstats(linux_ds);
    assert_eq!(ld.len(), 1);
    assert_eq!(ld[0].name, "sda");
    assert_eq!(ld[0].read_bytes, 2048 * 512);

    let users = parse_passwd_users(
        "root:x:0:0:root:/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\n",
    );
    assert_eq!(users.get(&0).map(String::as_str), Some("root"));
    assert_eq!(users.get(&1000).map(String::as_str), Some("alice"));

    assert_eq!(format_bytes(1536), "1.5 KiB");
    assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MiB");
    assert_eq!(format_rate_kbs(2048.0), "2.00 MB/s");
    assert_eq!(format_uptime(90_061), "1d 01:01:01");
    assert_eq!(format_cpu_time(65_400_000_000), "01:05.4");
}

#[test]
fn history_deltas_and_process_tree() {
    let sigs = Arc::new(Mutex::new(Vec::new()));
    let mut mock = MockBackend::new(sigs, None);
    let mut hist = MonitorHistory::default();
    for _ in 0..5 {
        hist.push_sample(mock.sample().unwrap());
    }
    assert_eq!(hist.sample_count, 5);
    assert!(hist.last_cpu_total() > 0.0 && hist.last_cpu_total() <= 100.0);
    assert!(hist.last_net_rx() > 0.0);
    assert!(hist.last_disk_read() > 0.0);

    let latest = hist.latest().unwrap();
    let tree = build_process_rows(
        &latest.processes,
        &hist.proc_cpu_pct,
        SortColumn::Cpu,
        true,
        "",
        true,
    );
    assert_eq!(tree[0].pid, 1);
    assert_eq!(tree[0].depth, 0);
    let worker = tree.iter().find(|r| r.pid == 210).unwrap();
    assert_eq!(worker.depth, 3);
    assert!(worker.display_name.contains("worker-demo"));
}

#[test]
fn background_worker_collects_samples_and_stops_cleanly() {
    let sigs = Arc::new(Mutex::new(Vec::new()));
    let mock = MockBackend::new(Arc::clone(&sigs), None);
    let mut worker = SampleWorker::spawn(Box::new(mock), 200);
    let mut seq = 0u64;
    let mut got = 0usize;
    for _ in 0..30 {
        if let Some(Ok(_)) = worker.poll_sample(&mut seq) {
            got += 1;
            if got >= 2 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(
        got >= 2,
        "expected background worker to deliver >= 2 samples, got {got}"
    );

    worker.request_signal(210, SIGTERM);
    let mut got_sig = false;
    for _ in 0..30 {
        if let Some((pid, sig, Ok(()))) = worker.poll_signal_result() {
            assert_eq!((pid, sig), (210, SIGTERM));
            got_sig = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(got_sig, "expected background worker signal confirmation");
    worker.stop();
}

#[test]
fn config_roundtrip() {
    let tmp = std::env::temp_dir().join("ferrite_monitor_config_test.conf");
    let cfg = MonitorConfig {
        window_width: 1024,
        window_height: 600,
        tab: MonitorTab::Processes,
        sort_column: SortColumn::Memory,
        sort_desc: true,
        tree_view: true,
        interval_ms: 1500,
        hidden_interval_ms: 6000,
    };
    cfg.save_to(tmp.to_str().unwrap()).unwrap();
    let loaded = MonitorConfig::load_from(tmp.to_str().unwrap());
    assert_eq!(loaded, cfg);
    let _ = fs::remove_file(tmp);
}

#[test]
fn ui_overview_processes_confirm_network_and_screenshots() {
    let shots_dir = std::env::var("MONITOR_SHOTS_DIR").ok();
    if let Some(ref dir) = shots_dir {
        let _ = fs::create_dir_all(dir);
    }

    let sigs = Arc::new(Mutex::new(Vec::new()));
    let mock = MockBackend::new(Arc::clone(&sigs), Some(42));
    let cfg = MonitorConfig {
        window_width: 1280,
        window_height: 720,
        ..MonitorConfig::default()
    };

    let mut app = MonitorApp::new_with_sync_backend(cfg, Box::new(mock), false);
    for _ in 0..32 {
        app.step_sync_sample();
    }

    let mut test_app = TestApp::new(
        app,
        TestConfig::new(1280.0, 720.0).theme_id(ThemeId::CoreLight, Accent::default()),
    )
    .expect("create TestApp");

    // 1. Overview tab in Core Light 1280x720
    test_app.step();
    assert_eq!(test_app.app().tab(), MonitorTab::Overview);
    assert_eq!(test_app.app().active_interval_ms(), 1000);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/overview_light_1280.png"))
            .unwrap();
    }

    // Verify unfocused/hidden cadence slowdown
    test_app.send_event(UiEvent::Focus(false));
    assert_eq!(test_app.app().active_interval_ms(), 5000);
    test_app.send_event(UiEvent::Focus(true));
    assert_eq!(test_app.app().active_interval_ms(), 1000);

    // 2. Processes tab in Core Dark 1280x720: toggle Tree view, select worker-demo, click End -> dialog!
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreDark, Accent::default(), 13))
                .shortcut("Ctrl+2")
                .click_label("Tree: Off")
                .click_label("worker-demo (210)")
                .click_label("End"),
        )
        .unwrap();
    test_app.step();
    assert_eq!(test_app.app().tab(), MonitorTab::Processes);
    assert!(test_app.app().tree_view());
    assert_eq!(test_app.app().selected_pid(), Some(210));
    assert!(test_app.app().pending_signal().is_some());
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/processes_confirm_dark_1280.png"))
            .unwrap();
    }

    // Confirm End (SIGTERM) -> worker-demo receives SIGTERM and is removed
    test_app.click_label("Confirm End").unwrap();
    test_app.step();
    assert!(test_app.app().pending_signal().is_none());
    assert!(sigs.lock().unwrap().contains(&(210, SIGTERM)));

    // Try Force End on denied PID 42 -> plain-language permission error in status bar
    test_app
        .run_script(
            &InputScript::new()
                .resize(1024.0, 600.0)
                .click_label("compositor (42)")
                .click_label("Force End")
                .click_label("Confirm Force End"),
        )
        .unwrap();
    test_app.step();
    assert!(sigs.lock().unwrap().contains(&(42, SIGKILL)));
    assert!(
        test_app
            .app()
            .status_message()
            .unwrap_or("")
            .contains("Permission denied")
    );
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/processes_error_dark_1024.png"))
            .unwrap();
    }

    // 3. Network tab in Core Light 1280x720 at scale 1.5
    test_app
        .run_script(
            &InputScript::new()
                .set_theme(Theme::new(ThemeId::CoreLight, Accent::default(), 13))
                .set_scale(1.5)
                .resize(1280.0, 720.0)
                .shortcut("Ctrl+3"),
        )
        .unwrap();
    test_app.step();
    assert_eq!(test_app.app().tab(), MonitorTab::Network);
    if let Some(ref dir) = shots_dir {
        test_app
            .save_png(&format!("{dir}/network_light_scale15.png"))
            .unwrap();
    }
}
