//! Live system telemetry backend and low-overhead background sampling worker thread.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::net::{AF_LOCAL, SOCK_DGRAM, SOCK_PING, SOCK_STREAM};
use fe_abi::process::ProcState;
use fe_ulib::net::{self, Ipv4Addr, SockAddr, TcpState};
use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::sys as system;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, fs, process, thread};

use crate::metrics::{
    ConnectionRow, DiskSummary, NetIfSummary, RawProcess, RawSample, parse_ferrite_proc_disks,
    parse_linux_diskstats, parse_passwd_users,
};

/// POSIX / Ferrite signal numbers used for ending processes.
pub const SIGTERM: i32 = 15;
pub const SIGKILL: i32 = 9;

/// Pluggable backend for reading system metrics and signaling processes.
pub trait SystemBackend: Send {
    fn sample(&mut self) -> Result<RawSample, String>;
    fn send_signal(&mut self, pid: i32, signal: i32) -> Result<(), String>;
}

/// Live Ferrite OS (and Linux host) telemetry backend using `fe-ulib`.
pub struct LiveBackend {
    origin: Instant,
    users: BTreeMap<u32, String>,
    users_loaded: bool,
}

impl Default for LiveBackend {
    fn default() -> LiveBackend {
        LiveBackend::new()
    }
}

impl LiveBackend {
    pub fn new() -> LiveBackend {
        LiveBackend {
            origin: Instant::now(),
            users: BTreeMap::new(),
            users_loaded: false,
        }
    }

    fn resolve_user(&mut self, uid: u32) -> String {
        if !self.users_loaded {
            self.users_loaded = true;
            if let Ok(text) = fs::read_to_string("/etc/passwd") {
                self.users = parse_passwd_users(&text);
            }
        }
        if let Some(name) = self.users.get(&uid) {
            return name.clone();
        }
        if uid == 0 {
            String::from("root")
        } else {
            format!("{uid}")
        }
    }
}

impl SystemBackend for LiveBackend {
    fn sample(&mut self) -> Result<RawSample, String> {
        let ts_ns = self.origin.elapsed().as_nanos() as u64;
        let info = system::info()
            .map_err(|e| format!("Could not read system information: {}", describe_errno(e)))?;
        let uname = system::uname().ok();
        let hostname = uname
            .as_ref()
            .map(|u| u.hostname.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("ferrite"));
        let kernel_release = uname
            .as_ref()
            .map(|u| format!("{} {}", u.sysname, u.release))
            .unwrap_or_else(|| String::from("Ferrite OS"));

        let cpus = (info.cpus as usize).clamp(1, info.cpu_busy_ns.len());
        let cpu_busy_ns = info.cpu_busy_ns[..cpus].to_vec();
        let cpu_idle_ns = info.cpu_idle_ns[..cpus].to_vec();

        let temp_c = if info.temp_milli_c > 0 {
            Some(info.temp_milli_c as f32 / 1000.0)
        } else {
            read_linux_temp_c()
        };

        let raw_procs = system::processes().unwrap_or_default();
        let mut pid_names: BTreeMap<i32, String> = BTreeMap::new();
        let mut processes = Vec::with_capacity(raw_procs.len());
        for p in raw_procs {
            let name = c_bytes_to_str(&p.name);
            pid_names.insert(p.pid, name.clone());
            let user = self.resolve_user(p.uid);
            processes.push(RawProcess {
                pid: p.pid,
                ppid: p.ppid,
                pgid: p.pgid,
                sid: p.sid,
                uid: p.uid,
                gid: p.gid,
                user,
                name,
                state: proc_state_label(p.state).to_string(),
                threads: p.threads.max(1),
                nice: p.nice,
                cpu_ns: p.cpu_time_ns,
                start_ns: p.start_ns,
                mem_bytes: p.mem_bytes,
                cpu_core: p.cpu,
            });
        }

        let net_interfaces = net::interfaces()
            .unwrap_or_default()
            .into_iter()
            .map(|ni| {
                let name = c_bytes_to_str(&ni.name);
                let ip = Ipv4Addr::from(ni.ip);
                NetIfSummary {
                    name,
                    ip: format!("{ip}"),
                    link_mbps: ni.link_mbps,
                    up: (ni.flags & 1) != 0,
                    rx_bytes: ni.rx_bytes,
                    tx_bytes: ni.tx_bytes,
                    rx_packets: ni.rx_packets,
                    tx_packets: ni.tx_packets,
                    rx_errors: ni.rx_errors,
                    tx_errors: ni.tx_errors,
                }
            })
            .collect();

        let connections = net::socket_list()
            .unwrap_or_default()
            .into_iter()
            .map(|s| {
                let proto = match s.kind {
                    SOCK_STREAM => "TCP",
                    SOCK_DGRAM => "UDP",
                    SOCK_PING => "ICMP",
                    _ => "OTHER",
                }
                .to_string();
                let listening = match s.kind {
                    SOCK_STREAM => s.state == TcpState::Listen,
                    SOCK_DGRAM | SOCK_PING => s.remote.port == 0 && s.remote.ip == [0; 4],
                    _ => false,
                };
                let state = if s.kind == SOCK_STREAM {
                    tcp_state_label(s.state).to_string()
                } else if listening {
                    String::from("LISTEN")
                } else {
                    String::from("ACTIVE")
                };
                let program = pid_names
                    .get(&s.pid)
                    .cloned()
                    .unwrap_or_else(|| String::from("-"));
                ConnectionRow {
                    proto,
                    local: format_sockaddr(&s.local, false),
                    remote: format_sockaddr(&s.remote, true),
                    state,
                    pid: s.pid,
                    program,
                    listening,
                }
            })
            .collect();

        let disks = read_disks();

        Ok(RawSample {
            timestamp_ns: ts_ns,
            uptime_secs: info.uptime_ns / 1_000_000_000,
            hostname,
            kernel_release,
            is_emulator: (info.flags & 1) != 0,
            cpus,
            cpu_hz: info.cpu_hz,
            cpu_busy_ns,
            cpu_idle_ns,
            load_avg: [
                info.load[0] as f32 / 100.0,
                info.load[1] as f32 / 100.0,
                info.load[2] as f32 / 100.0,
            ],
            mem_total: info.mem_total,
            mem_free: info.mem_free,
            mem_kernel: info.mem_kernel,
            temp_c,
            throttled: info.throttled,
            interrupts: info.interrupts,
            context_switches: info.context_switches,
            total_threads: info.threads,
            net_interfaces,
            disks,
            processes,
            connections,
        })
    }

    fn send_signal(&mut self, pid: i32, signal: i32) -> Result<(), String> {
        if pid <= 0 {
            return Err(String::from(
                "Cannot send a signal to an invalid process ID.",
            ));
        }
        process::kill(pid, signal).map_err(|e| describe_kill_error(pid, e))
    }
}

fn read_disks() -> Vec<DiskSummary> {
    if let Ok(text) = fs::read_to_string("/proc/disks") {
        let parsed = parse_ferrite_proc_disks(&text);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    if let Ok(text) = fs::read_to_string("/proc/diskstats") {
        return parse_linux_diskstats(&text);
    }
    Vec::new()
}

fn read_linux_temp_c() -> Option<f32> {
    let text = fs::read_to_string("/sys/class/thermal/thermal_zone0/temp").ok()?;
    let milli: i64 = text.trim().parse().ok()?;
    if milli > 0 {
        Some(milli as f32 / 1000.0)
    } else {
        None
    }
}

fn c_bytes_to_str(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn proc_state_label(state: ProcState) -> &'static str {
    match state {
        ProcState::Running => "Running",
        ProcState::Ready => "Ready",
        ProcState::Sleeping => "Sleeping",
        ProcState::Stopped => "Stopped",
        ProcState::Zombie => "Zombie",
    }
}

fn tcp_state_label(state: TcpState) -> &'static str {
    match state {
        TcpState::Closed => "CLOSED",
        TcpState::Listen => "LISTEN",
        TcpState::SynSent => "SYN_SENT",
        TcpState::SynReceived => "SYN_RECV",
        TcpState::Established => "ESTABLISHED",
        TcpState::FinWait1 => "FIN_WAIT1",
        TcpState::FinWait2 => "FIN_WAIT2",
        TcpState::CloseWait => "CLOSE_WAIT",
        TcpState::Closing => "CLOSING",
        TcpState::LastAck => "LAST_ACK",
        TcpState::TimeWait => "TIME_WAIT",
    }
}

fn format_sockaddr(addr: &SockAddr, is_remote: bool) -> String {
    if addr.family as u32 == AF_LOCAL {
        let name = addr.local_name();
        return if name.is_empty() {
            String::from("*")
        } else {
            format!("local:{name}")
        };
    }
    let ip = Ipv4Addr::from(addr.ip);
    if addr.port == 0 {
        if is_remote && ip.is_unspecified() {
            String::from("0.0.0.0:*")
        } else {
            format!("{ip}:*")
        }
    } else {
        format!("{ip}:{}", addr.port)
    }
}

fn describe_errno(e: Errno) -> &'static str {
    match e {
        Errno::EPERM | Errno::EACCES => "permission denied",
        Errno::ENOENT => "resource not found",
        Errno::ESRCH => "process not found",
        Errno::ENOMEM => "out of memory",
        _ => "system call failed",
    }
}

fn describe_kill_error(pid: i32, e: Errno) -> String {
    match e {
        Errno::EPERM | Errno::EACCES => {
            format!("Permission denied for PID {pid} (owner or administrator required).")
        }
        Errno::ESRCH => format!("Process {pid} has already exited."),
        _ => format!("Could not signal process {pid}: {}.", describe_errno(e)),
    }
}

struct WorkerShared {
    latest: Option<Result<RawSample, String>>,
    sample_seq: u64,
    interval_ms: u32,
    paused: bool,
    refresh_now: bool,
    stop: bool,
    pending_signal: Option<(i32, i32)>,
    signal_result: Option<(i32, i32, Result<(), String>)>,
}

/// Asynchronous background sampling worker that keeps all `/proc` and kernel syscalls
/// off the UI frame thread and reduces polling rate when the window is hidden or unfocused.
pub struct SampleWorker {
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl SampleWorker {
    pub fn spawn(mut backend: Box<dyn SystemBackend>, interval_ms: u32) -> SampleWorker {
        let shared = Arc::new((
            Mutex::new(WorkerShared {
                latest: None,
                sample_seq: 0,
                interval_ms: interval_ms.clamp(200, 30_000),
                paused: false,
                refresh_now: true,
                stop: false,
                pending_signal: None,
                signal_result: None,
            }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&shared);
        let handle = thread::spawn(move || {
            let mut last_sample_at: Option<Instant> = None;
            loop {
                let (should_stop, paused, force_refresh, sig_req) = {
                    let (lock, cv) = &*bg;
                    let mut st = match lock.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    loop {
                        if st.stop {
                            return;
                        }
                        if let Some(req) = st.pending_signal.take() {
                            st.refresh_now = false;
                            break (false, st.paused, true, Some(req));
                        }
                        if st.refresh_now {
                            st.refresh_now = false;
                            break (false, st.paused, true, None);
                        }
                        if st.paused {
                            let (st2, _) = match cv.wait_timeout(st, Duration::from_millis(500)) {
                                Ok(v) => v,
                                Err(p) => p.into_inner(),
                            };
                            st = st2;
                            continue;
                        }
                        let target = Duration::from_millis(st.interval_ms as u64);
                        let remaining = match last_sample_at {
                            Some(prev) => target.saturating_sub(prev.elapsed()),
                            None => Duration::ZERO,
                        };
                        if remaining.is_zero() {
                            break (false, false, false, None);
                        }
                        let (st2, _) = match cv.wait_timeout(st, remaining) {
                            Ok(v) => v,
                            Err(p) => p.into_inner(),
                        };
                        st = st2;
                    }
                };
                if should_stop {
                    return;
                }

                if let Some((pid, sig)) = sig_req {
                    let res = backend.send_signal(pid, sig);
                    // Sample outside the mutex so UI polls never block on /proc or syscalls.
                    let sample = backend.sample();
                    last_sample_at = Some(Instant::now());
                    let (lock, _) = &*bg;
                    let mut st = match lock.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    st.signal_result = Some((pid, sig, res));
                    st.latest = Some(sample);
                    st.sample_seq = st.sample_seq.saturating_add(1);
                    continue;
                }

                if paused && !force_refresh {
                    continue;
                }

                let sample = backend.sample();
                last_sample_at = Some(Instant::now());
                let (lock, _) = &*bg;
                let mut st = match lock.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                st.latest = Some(sample);
                st.sample_seq = st.sample_seq.saturating_add(1);
            }
        });

        SampleWorker {
            shared,
            handle: Some(handle),
        }
    }

    pub fn set_interval_ms(&self, interval_ms: u32) {
        let (lock, cv) = &*self.shared;
        let mut st = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let clamped = interval_ms.clamp(200, 30_000);
        if st.interval_ms != clamped {
            st.interval_ms = clamped;
            cv.notify_one();
        }
    }

    pub fn set_paused(&self, paused: bool) {
        let (lock, cv) = &*self.shared;
        let mut st = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if st.paused != paused {
            st.paused = paused;
            cv.notify_one();
        }
    }

    pub fn request_refresh(&self) {
        let (lock, cv) = &*self.shared;
        let mut st = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        st.refresh_now = true;
        cv.notify_one();
    }

    pub fn request_signal(&self, pid: i32, sig: i32) {
        let (lock, cv) = &*self.shared;
        let mut st = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        st.pending_signal = Some((pid, sig));
        cv.notify_one();
    }

    pub fn poll_sample(&self, last_seq: &mut u64) -> Option<Result<RawSample, String>> {
        let (lock, _) = &*self.shared;
        let mut st = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if st.sample_seq != *last_seq {
            *last_seq = st.sample_seq;
            st.latest.take()
        } else {
            None
        }
    }

    pub fn poll_signal_result(&self) -> Option<(i32, i32, Result<(), String>)> {
        let (lock, _) = &*self.shared;
        let mut st = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        st.signal_result.take()
    }

    pub fn stop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut st = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            st.stop = true;
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for SampleWorker {
    fn drop(&mut self) {
        self.stop();
    }
}
