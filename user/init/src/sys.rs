//! System abstraction layer separating pid 1 logic from direct OS calls.
//!
//! [`RealSystem`] forwards every operation to `fe-ulib`. Host tests use
//! [`mock::MockSystem`] to test mounts, timeouts, backoff, shutdown and control
//! flows deterministically, with optional real helper processes.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use fe_ulib::abi::process::WaitStatus;
use fe_ulib::fs::{self, File};
use fe_ulib::io::{self, PipeReader};
use fe_ulib::poll::{self, PollFd};
use fe_ulib::prelude::*;
use fe_ulib::process::{self, Command, Stdio, WNOHANG};
use fe_ulib::signal::{self, SIGCHLD, SIGINT, SIGPIPE, SIGTERM, SIGUSR1, SIGUSR2};
use fe_ulib::sys::{self, Power};
use fe_ulib::time::{Duration, Instant, SystemTime};
use fe_ulib::{Errno, Result, env, path, thread};

/// Parameters for launching a supervised child process.
#[derive(Clone, Debug)]
pub struct SpawnRequest {
    /// Executable path or program name.
    pub program: String,
    /// Arguments passed after `argv[0]`.
    pub args: Vec<String>,
    /// Extra environment variables merged onto the service environment.
    pub env: BTreeMap<String, String>,
    /// Target user id when different from the current process.
    pub uid: Option<u32>,
    /// Target group id when different from the current process.
    pub gid: Option<u32>,
    /// Terminal device path when attached to a console or tty.
    pub tty: Option<String>,
    /// Optional scheduling priority (`-10..=10`).
    pub nice: Option<i32>,
    /// Start the child in its own session without claiming a controlling tty.
    pub new_session: bool,
    /// Claim the opened tty (fd 0) as the child session's controlling terminal.
    pub controlling_tty: bool,
    /// Capture stdout and stderr through a pipe for rotating service logs.
    pub capture_logs: bool,
}

/// Handle returned when a child process starts.
#[derive(Debug)]
pub struct SpawnedProcess {
    /// Process identifier.
    pub pid: u32,
    /// Non-blocking pipe reader collecting combined stdout and stderr.
    pub log_pipe: Option<PipeReader>,
}

/// Operating system boundary used by every subsystem of `init`.
pub trait System {
    /// Root prefix (`"/"` on Ferrite, a temporary directory in host tests).
    fn root(&self) -> &str;

    /// Maps an absolute target path beneath [`System::root`].
    fn resolve(&self, absolute: &str) -> String {
        if self.root() == "/" {
            String::from(absolute)
        } else {
            path::join(self.root(), absolute.trim_start_matches('/'))
        }
    }

    /// Lists device entry names under `/dev`.
    fn list_dev(&self) -> Result<Vec<String>>;

    /// Reads bytes from `/dev/<dev_name>` starting at `offset`.
    fn read_dev_at(&self, dev_name: &str, offset: u64, buf: &mut [u8]) -> Result<usize>;

    /// Mounts a file system at `target`.
    fn mount(&mut self, source: &str, target: &str, fs_type: &str, flags: u32) -> Result<()>;

    /// Unmounts `target`.
    fn umount(&mut self, target: &str) -> Result<()>;

    /// Flushes all file system buffers to storage.
    fn sync(&mut self) -> Result<()>;

    /// Sets the machine hostname.
    fn set_hostname(&mut self, name: &str) -> Result<()>;

    /// Monotonic time elapsed since `init` started.
    fn now_monotonic(&self) -> Duration;

    /// Current wall clock time.
    fn now_realtime(&self) -> SystemTime;

    /// Sets the machine wall clock time.
    fn set_clock(&mut self, time: SystemTime) -> Result<()>;

    /// Sleeps for `duration`.
    fn sleep(&mut self, duration: Duration);

    /// Sets an environment variable in `init` for future child processes.
    fn set_env(&mut self, key: &str, value: &str);

    /// Requests power off, reboot or halt from the kernel.
    fn power(&mut self, action: Power) -> Result<()>;

    /// Spawns a child process.
    fn spawn(&mut self, req: &SpawnRequest) -> Result<SpawnedProcess>;

    /// Sends a signal to `pid`.
    fn kill(&mut self, pid: u32, sig: i32) -> Result<()>;

    /// Collects one exited child process without blocking.
    fn wait_any_nohang(&mut self) -> Result<Option<(u32, WaitStatus)>>;

    /// Adjusts the scheduling priority of `pid`.
    fn set_priority(&mut self, pid: u32, nice: i32) -> Result<()>;

    /// Polls descriptors until ready, interrupted or timed out.
    fn poll_fds(&mut self, fds: &mut [PollFd], timeout: Option<Duration>) -> Result<usize>;

    /// Takes the lowest pending notified signal, if any.
    fn take_signal(&mut self) -> Option<i32>;

    /// Lists live non-zombie user process PIDs other than pid 1 and `self`.
    fn list_other_user_pids(&mut self) -> Vec<u32>;

    /// Sends `sig` to every user process other than pid 1 and `self`.
    fn kill_all_other_processes(&mut self, sig: i32) -> Result<()>;
}

/// Real operating system implementation backed by `fe-ulib`.
pub struct RealSystem {
    root: String,
    started: Instant,
}

impl RealSystem {
    /// Connects to the live system rooted at `/`.
    pub fn live() -> Self {
        Self::at("/")
    }

    /// Registers pid 1 signal notifications without changing child defaults across `exec`.
    pub fn install_signal_handlers() {
        for sig in [SIGCHLD, SIGTERM, SIGINT, SIGUSR1, SIGUSR2, SIGPIPE] {
            let _ = signal::notify(sig);
        }
    }

    /// Creates a real system backend anchored at `root`.
    pub fn at(root: &str) -> Self {
        let trimmed = root.trim_end_matches('/');
        let root = if trimmed.is_empty() && root.starts_with('/') {
            String::from("/")
        } else {
            String::from(trimmed)
        };
        Self {
            root,
            started: Instant::now(),
        }
    }

    /// Spawns a real OS process using `fe-ulib::process::Command`.
    pub fn spawn_real(root: &str, req: &SpawnRequest) -> Result<SpawnedProcess> {
        let mut cmd = Command::new(&req.program);
        cmd.args(&req.args);
        for (k, v) in &req.env {
            cmd.env(k, v);
        }
        if let Some(uid) = req.uid {
            let cur_uid = process::getuid();
            if uid != cur_uid {
                cmd.uid(uid);
            }
        }
        if let Some(gid) = req.gid {
            let cur_gid = process::getgid();
            if gid != cur_gid {
                cmd.gid(gid);
            }
        }
        if req.new_session {
            cmd.new_session();
        }

        let mut log_reader = None;
        if let Some(tty_path) = &req.tty {
            let resolved = if root == "/" {
                String::from(tty_path.as_str())
            } else {
                path::join(root, tty_path.trim_start_matches('/'))
            };
            let tty_in = File::options().read(true).write(true).open(&resolved)?;
            // Reset terminal modes to sane cooked defaults before each login or shell start.
            let _ = fe_ulib::term::set_attributes(&tty_in, &fe_ulib::term::Termios::default());
            let tty_out = tty_in.try_clone()?;
            let tty_err = tty_in.try_clone()?;
            cmd.stdin(tty_in);
            cmd.stdout(tty_out);
            cmd.stderr(tty_err);
            if req.controlling_tty {
                cmd.controlling_terminal(0);
                cmd.foreground(true);
            }
        } else if req.capture_logs {
            let (reader, writer) = io::pipe()?;
            let writer_err = writer.try_clone()?;
            let _ = poll::set_nonblocking(&reader, true);
            cmd.stdin(Stdio::null());
            cmd.stdout(writer);
            cmd.stderr(writer_err);
            log_reader = Some(reader);
        } else {
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::null());
            cmd.stderr(Stdio::null());
        }

        let child = cmd.spawn()?;
        let pid = child.id();
        if let Some(nice) = req.nice {
            let _ = process::set_priority(pid as i32, nice);
        }
        Ok(SpawnedProcess {
            pid,
            log_pipe: log_reader,
        })
    }
}

impl System for RealSystem {
    fn root(&self) -> &str {
        &self.root
    }

    fn list_dev(&self) -> Result<Vec<String>> {
        let dev = self.resolve("/dev");
        let mut names = Vec::new();
        for entry in fs::read_dir(&dev)?.flatten() {
            names.push(entry.file_name());
        }
        names.sort();
        Ok(names)
    }

    fn read_dev_at(&self, dev_name: &str, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let dev_path = self.resolve(&format!("/dev/{dev_name}"));
        let file = File::open(&dev_path)?;
        let mut total = 0;
        while total < buf.len() {
            match file.read_at(&mut buf[total..], offset + total as u64) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(Errno::EINTR) => continue,
                Err(e) => {
                    if total > 0 {
                        break;
                    }
                    return Err(e);
                }
            }
        }
        Ok(total)
    }

    fn mount(&mut self, source: &str, target: &str, fs_type: &str, flags: u32) -> Result<()> {
        fs::mount(source, target, fs_type, flags)
    }

    fn umount(&mut self, target: &str) -> Result<()> {
        fs::umount(target)
    }

    fn sync(&mut self) -> Result<()> {
        fs::sync()
    }

    fn set_hostname(&mut self, name: &str) -> Result<()> {
        sys::set_hostname(name)
    }

    fn now_monotonic(&self) -> Duration {
        self.started.elapsed()
    }

    fn now_realtime(&self) -> SystemTime {
        SystemTime::now()
    }

    fn set_clock(&mut self, time: SystemTime) -> Result<()> {
        SystemTime::set(time)
    }

    fn sleep(&mut self, duration: Duration) {
        thread::sleep(duration);
    }

    fn set_env(&mut self, key: &str, value: &str) {
        env::set_var(key, value);
    }

    fn power(&mut self, action: Power) -> Result<()> {
        sys::power(action)
    }

    fn spawn(&mut self, req: &SpawnRequest) -> Result<SpawnedProcess> {
        Self::spawn_real(&self.root, req)
    }

    fn kill(&mut self, pid: u32, sig: i32) -> Result<()> {
        let Ok(raw) = i32::try_from(pid) else {
            return Err(Errno::EINVAL);
        };
        process::kill(raw, sig)
    }

    fn wait_any_nohang(&mut self) -> Result<Option<(u32, WaitStatus)>> {
        match process::wait_any(WNOHANG) {
            Ok(Some((pid, status))) => Ok(Some((pid, status.status()))),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn set_priority(&mut self, pid: u32, nice: i32) -> Result<()> {
        let Ok(raw) = i32::try_from(pid) else {
            return Err(Errno::EINVAL);
        };
        process::set_priority(raw, nice)
    }

    fn poll_fds(&mut self, fds: &mut [PollFd], timeout: Option<Duration>) -> Result<usize> {
        poll::poll(fds, timeout)
    }

    fn take_signal(&mut self) -> Option<i32> {
        signal::take()
    }

    fn list_other_user_pids(&mut self) -> Vec<u32> {
        #[cfg(target_os = "none")]
        {
            let self_pid = process::id();
            let Ok(procs) = sys::processes() else {
                return Vec::new();
            };
            procs
                .into_iter()
                .filter(|p| {
                    p.pid > 1
                        && (p.pid as u32) != self_pid
                        && p.ppid != 0
                        && p.name[0] != b'['
                        && p.state != fe_ulib::abi::process::ProcState::Zombie
                })
                .map(|p| p.pid as u32)
                .collect()
        }
        #[cfg(not(target_os = "none"))]
        {
            Vec::new()
        }
    }

    fn kill_all_other_processes(&mut self, sig: i32) -> Result<()> {
        #[cfg(target_os = "none")]
        {
            match process::kill(-1, sig) {
                Ok(()) | Err(Errno::ESRCH) => Ok(()),
                Err(e) => Err(e),
            }
        }
        #[cfg(not(target_os = "none"))]
        {
            let _ = sig;
            Ok(())
        }
    }
}

#[cfg(test)]
pub mod mock {
    //! Deterministic mock [`System`] backed by a temporary directory on disk.

    use alloc::collections::{BTreeMap, VecDeque};
    use alloc::string::String;
    use alloc::vec::Vec;

    use fe_ulib::abi::process::WaitStatus;
    use fe_ulib::fs;
    use fe_ulib::poll::{self, PollFd};
    use fe_ulib::prelude::*;
    use fe_ulib::process::{self, WNOHANG};
    use fe_ulib::signal::{SIGKILL, SIGTERM};
    use fe_ulib::sys::Power;
    use fe_ulib::time::{Duration, Instant, SystemTime};
    use fe_ulib::{Errno, Result, path, rand, thread};

    use super::{RealSystem, SpawnRequest, SpawnedProcess, System};

    /// Recorded mount syscall arguments.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct MountCall {
        /// Source device or directory.
        pub source: String,
        /// Target mount point.
        pub target: String,
        /// File system type (`ext2`, `fat`, `tmpfs`, `bind`).
        pub fs_type: String,
        /// Mount flags.
        pub flags: u32,
    }

    /// Scripted behaviour for a simulated child process.
    #[derive(Clone, Debug)]
    pub struct MockProcBehavior {
        /// Optional exit after this duration from spawn.
        pub exit_after: Option<Duration>,
        /// Exit status when exiting on its own.
        pub exit_status: WaitStatus,
        /// Whether the process ignores `SIGTERM` and requires `SIGKILL`.
        pub ignore_sigterm: bool,
    }

    impl Default for MockProcBehavior {
        fn default() -> Self {
            Self {
                exit_after: None,
                exit_status: WaitStatus::Exited(0),
                ignore_sigterm: false,
            }
        }
    }

    #[derive(Clone, Debug)]
    struct MockProc {
        pid: u32,
        program: String,
        started_at: Duration,
        behavior: MockProcBehavior,
        terminated: Option<WaitStatus>,
    }

    /// Fake block device appearing at a specified monotonic timestamp.
    #[derive(Clone, Debug)]
    struct MockDevice {
        appear_at: Duration,
        data: Vec<u8>,
    }

    /// Temporary directory removed automatically when dropped.
    pub struct TempRoot {
        path: String,
    }

    impl TempRoot {
        /// Allocates a fresh temporary root directory under `$CARGO_TARGET_DIR/tmp` or `/tmp`.
        pub fn new(tag: &str) -> Self {
            let base = fe_ulib::env::var("CARGO_TARGET_DIR")
                .map(|d| format!("{d}/tmp"))
                .unwrap_or_else(|_| String::from("/tmp"));
            let _ = fs::create_dir_all(&base);
            let dir = format!("{base}/init-test-{tag}-{:016x}", rand::u64());
            fs::create_dir_all(&dir).expect("create temp root");
            for d in [
                "/dev",
                "/proc",
                "/tmp",
                "/run",
                "/data",
                "/etc",
                "/home",
                "/var",
                "/boot",
                "/usr/share/defaults/etc/services",
                "/usr/share/defaults/home",
            ] {
                let full = path::join(&dir, d.trim_start_matches('/'));
                fs::create_dir_all(&full).expect("create mount point dir");
            }
            Self { path: dir }
        }

        /// Returns the root path.
        pub fn path(&self) -> &str {
            &self.path
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Mock system implementation for thorough host testing.
    pub struct MockSystem {
        root: TempRoot,
        devices: BTreeMap<String, MockDevice>,
        /// Recorded mount calls in execution order.
        pub mounts: Vec<MountCall>,
        /// Recorded unmount calls in execution order.
        pub umounts: Vec<String>,
        /// Live mock PIDs still running at the moment each `umount` was called.
        pub live_procs_at_umount: Vec<(String, Vec<u32>)>,
        /// Injected mount failures keyed by target or `"source->target"`.
        pub fail_mounts: BTreeMap<String, Errno>,
        /// Injected unmount failures keyed by target.
        pub fail_umounts: BTreeMap<String, Errno>,
        /// Recorded hostname updates.
        pub hostnames: Vec<String>,
        /// Recorded clock updates.
        pub clock_sets: Vec<SystemTime>,
        /// Recorded environment updates.
        pub env_vars: BTreeMap<String, String>,
        /// Number of sync calls.
        pub sync_count: u32,
        /// Optional injected error returned by `sync`.
        pub fail_sync: Option<Errno>,
        /// Recorded power calls.
        pub power_calls: Vec<Power>,
        /// Recorded spawn requests.
        pub spawn_log: Vec<SpawnRequest>,
        /// Recorded signals sent `(pid, sig)`.
        pub kill_log: Vec<(u32, i32)>,
        /// Recorded priority updates `(pid, nice)`.
        pub priorities: Vec<(u32, i32)>,
        /// Pending signal queue delivered via `take_signal`.
        pub pending_signals: VecDeque<i32>,
        /// Virtual monotonic clock.
        pub monotonic: Duration,
        /// Virtual wall clock.
        pub realtime: SystemTime,
        /// When true, spawn/kill/wait/poll use real OS processes and real sleep.
        pub use_real_processes: bool,
        real_started: Instant,
        next_pid: u32,
        procs: BTreeMap<u32, MockProc>,
        reap_queue: VecDeque<(u32, WaitStatus)>,
        /// Scripted behaviors per program path (consumed in order, last stays default).
        pub scripted: BTreeMap<String, VecDeque<MockProcBehavior>>,
        /// Scripted spawn errors per program path.
        pub fail_spawns: BTreeMap<String, Errno>,
    }

    impl MockSystem {
        /// Creates a mock system with virtual clocks and fake processes.
        pub fn new(tag: &str) -> Self {
            Self {
                root: TempRoot::new(tag),
                devices: BTreeMap::new(),
                mounts: Vec::new(),
                umounts: Vec::new(),
                live_procs_at_umount: Vec::new(),
                fail_mounts: BTreeMap::new(),
                fail_umounts: BTreeMap::new(),
                hostnames: Vec::new(),
                clock_sets: Vec::new(),
                env_vars: BTreeMap::new(),
                sync_count: 0,
                fail_sync: None,
                power_calls: Vec::new(),
                spawn_log: Vec::new(),
                kill_log: Vec::new(),
                priorities: Vec::new(),
                pending_signals: VecDeque::new(),
                monotonic: Duration::ZERO,
                realtime: SystemTime::from_unix_nanos(0),
                use_real_processes: false,
                real_started: Instant::now(),
                next_pid: 100,
                procs: BTreeMap::new(),
                reap_queue: VecDeque::new(),
                scripted: BTreeMap::new(),
                fail_spawns: BTreeMap::new(),
            }
        }

        /// Switches process management to real OS processes for integration tests.
        pub fn with_real_processes(mut self) -> Self {
            self.use_real_processes = true;
            self
        }

        /// Inserts a running unmanaged process (not owned by any service) for shutdown tests.
        pub fn add_unmanaged_process(&mut self, program: &str, behavior: MockProcBehavior) -> u32 {
            let pid = self.next_pid;
            self.next_pid += 1;
            self.procs.insert(
                pid,
                MockProc {
                    pid,
                    program: String::from(program),
                    started_at: self.monotonic,
                    behavior,
                    terminated: None,
                },
            );
            pid
        }

        /// Registers a virtual block device that becomes visible at `appear_at`.
        pub fn add_device(&mut self, name: &str, appear_at: Duration, data: Vec<u8>) {
            self.devices
                .insert(String::from(name), MockDevice { appear_at, data });
        }

        /// Builds a valid minimal ext2 image buffer with the given volume label.
        pub fn make_ext2_image(label: &str) -> Vec<u8> {
            let mut buf = alloc::vec![0u8; 2048];
            let sb = &mut buf[1024..2048];
            // s_magic = 0xEF53 at offset 56
            sb[56..58].copy_from_slice(&0xEF53u16.to_le_bytes());
            // s_log_block_size = 0 (1 KiB) at offset 24
            sb[24..28].copy_from_slice(&0u32.to_le_bytes());
            // s_rev_level = 1 at offset 76
            sb[76..80].copy_from_slice(&1u32.to_le_bytes());
            // s_volume_name at offset 120..136
            let bytes = label.as_bytes();
            let n = bytes.len().min(16);
            sb[120..120 + n].copy_from_slice(&bytes[..n]);
            buf
        }

        /// Builds a valid minimal FAT32 boot sector with the given 11-byte label.
        pub fn make_fat32_image(label: &str) -> Vec<u8> {
            let mut buf = alloc::vec![0u8; 1024];
            buf[510] = 0x55;
            buf[511] = 0xAA;
            let mut lbl = [b' '; 11];
            let bytes = label.as_bytes();
            let n = bytes.len().min(11);
            lbl[..n].copy_from_slice(&bytes[..n]);
            buf[71..82].copy_from_slice(&lbl);
            buf[82..90].copy_from_slice(b"FAT32   ");
            buf
        }

        /// Schedules a mock behavior for spawns of `program`.
        pub fn script_program(&mut self, program: &str, behavior: MockProcBehavior) {
            self.scripted
                .entry(String::from(program))
                .or_default()
                .push_back(behavior);
        }

        /// Injects an orphaned zombie process ready to be reaped.
        pub fn inject_orphan(&mut self, pid: u32, status: WaitStatus) {
            self.reap_queue.push_back((pid, status));
        }

        fn advance_mock_procs(&mut self) {
            let now = self.monotonic;
            let mut finished = Vec::new();
            for (&pid, proc) in &self.procs {
                if let Some(status) = proc.terminated {
                    finished.push((pid, status));
                } else if let Some(after) = proc.behavior.exit_after
                    && now.saturating_sub(proc.started_at) >= after
                {
                    finished.push((pid, proc.behavior.exit_status));
                }
            }
            for (pid, status) in finished {
                self.procs.remove(&pid);
                self.reap_queue.push_back((pid, status));
            }
        }
    }

    impl System for MockSystem {
        fn root(&self) -> &str {
            self.root.path()
        }

        fn list_dev(&self) -> Result<Vec<String>> {
            let now = self.now_monotonic();
            let mut names: Vec<String> = self
                .devices
                .iter()
                .filter(|(_, d)| d.appear_at <= now)
                .map(|(k, _)| k.clone())
                .collect();
            names.sort();
            Ok(names)
        }

        fn read_dev_at(&self, dev_name: &str, offset: u64, buf: &mut [u8]) -> Result<usize> {
            let now = self.now_monotonic();
            let Some(dev) = self.devices.get(dev_name).filter(|d| d.appear_at <= now) else {
                return Err(Errno::ENOENT);
            };
            let off = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
            if off >= dev.data.len() {
                return Ok(0);
            }
            let avail = &dev.data[off..];
            let n = avail.len().min(buf.len());
            buf[..n].copy_from_slice(&avail[..n]);
            Ok(n)
        }

        fn mount(&mut self, source: &str, target: &str, fs_type: &str, flags: u32) -> Result<()> {
            let pair_key = format!("{source}->{target}");
            if let Some(&err) = self
                .fail_mounts
                .get(&pair_key)
                .or_else(|| self.fail_mounts.get(target))
            {
                return Err(err);
            }
            self.mounts.push(MountCall {
                source: String::from(source),
                target: String::from(target),
                fs_type: String::from(fs_type),
                flags,
            });
            // Simulate bind mounts by making the mount target (/etc, /home, /var) a
            // real directory holding the data tree and symlinking /data/* -> target.
            // Keeping /home, /etc, and /var as real directories matches kernel bind
            // mounts and satisfies fe-users' symlink checks on /home.
            if fs_type == "bind" {
                let src_real = self.resolve(source);
                let dst_real = self.resolve(target);
                let src_is_link = fs::symlink_metadata(&src_real).is_ok_and(|m| m.is_symlink());
                if !src_is_link {
                    let _ = fs::create_dir_all(&src_real);
                    let _ = fs::remove_dir_all(&dst_real);
                    fs::rename(&src_real, &dst_real)?;
                    fs::symlink(&dst_real, &src_real)?;
                }
            }
            Ok(())
        }

        fn umount(&mut self, target: &str) -> Result<()> {
            if let Some(&err) = self.fail_umounts.get(target) {
                return Err(err);
            }
            self.advance_mock_procs();
            let live: Vec<u32> = self
                .procs
                .values()
                .filter(|p| p.terminated.is_none())
                .map(|p| p.pid)
                .collect();
            self.live_procs_at_umount.push((String::from(target), live));
            self.umounts.push(String::from(target));
            Ok(())
        }

        fn sync(&mut self) -> Result<()> {
            self.sync_count += 1;
            if let Some(err) = self.fail_sync {
                return Err(err);
            }
            Ok(())
        }

        fn set_hostname(&mut self, name: &str) -> Result<()> {
            self.hostnames.push(String::from(name));
            Ok(())
        }

        fn now_monotonic(&self) -> Duration {
            if self.use_real_processes {
                self.real_started.elapsed()
            } else {
                self.monotonic
            }
        }

        fn now_realtime(&self) -> SystemTime {
            self.realtime
        }

        fn set_clock(&mut self, time: SystemTime) -> Result<()> {
            self.realtime = time;
            self.clock_sets.push(time);
            Ok(())
        }

        fn sleep(&mut self, duration: Duration) {
            if self.use_real_processes {
                thread::sleep(duration);
            } else {
                self.monotonic += duration;
                self.realtime += duration;
                self.advance_mock_procs();
            }
        }

        fn set_env(&mut self, key: &str, value: &str) {
            self.env_vars.insert(String::from(key), String::from(value));
        }

        fn power(&mut self, action: Power) -> Result<()> {
            self.power_calls.push(action);
            Ok(())
        }

        fn spawn(&mut self, req: &SpawnRequest) -> Result<SpawnedProcess> {
            self.spawn_log.push(req.clone());
            if let Some(&err) = self.fail_spawns.get(&req.program) {
                return Err(err);
            }
            if self.use_real_processes {
                return RealSystem::spawn_real(self.root.path(), req);
            }
            let pid = self.next_pid;
            self.next_pid += 1;
            let behavior = self
                .scripted
                .get_mut(&req.program)
                .and_then(|q| {
                    if q.len() > 1 {
                        q.pop_front()
                    } else {
                        q.front().cloned()
                    }
                })
                .unwrap_or_default();
            if let Some(nice) = req.nice {
                self.priorities.push((pid, nice));
            }
            self.procs.insert(
                pid,
                MockProc {
                    pid,
                    program: req.program.clone(),
                    started_at: self.monotonic,
                    behavior,
                    terminated: None,
                },
            );
            Ok(SpawnedProcess {
                pid,
                log_pipe: None,
            })
        }

        fn kill(&mut self, pid: u32, sig: i32) -> Result<()> {
            self.kill_log.push((pid, sig));
            if self.use_real_processes {
                let raw = i32::try_from(pid).map_err(|_| Errno::EINVAL)?;
                return process::kill(raw, sig);
            }
            let Some(proc) = self.procs.get_mut(&pid) else {
                return Err(Errno::ESRCH);
            };
            if sig == SIGKILL {
                proc.terminated = Some(WaitStatus::Killed(SIGKILL));
            } else if sig == SIGTERM && !proc.behavior.ignore_sigterm {
                proc.terminated = Some(WaitStatus::Killed(SIGTERM));
            }
            let _ = (&proc.pid, &proc.program);
            Ok(())
        }

        fn wait_any_nohang(&mut self) -> Result<Option<(u32, WaitStatus)>> {
            if self.use_real_processes {
                return match process::wait_any(WNOHANG) {
                    Ok(Some((pid, status))) => Ok(Some((pid, status.status()))),
                    Ok(None) => Ok(None),
                    Err(e) => Err(e),
                };
            }
            self.advance_mock_procs();
            Ok(self.reap_queue.pop_front())
        }

        fn set_priority(&mut self, pid: u32, nice: i32) -> Result<()> {
            self.priorities.push((pid, nice));
            Ok(())
        }

        fn poll_fds(&mut self, fds: &mut [PollFd], timeout: Option<Duration>) -> Result<usize> {
            if self.use_real_processes {
                return poll::poll(fds, timeout);
            }
            if let Some(d) = timeout {
                self.sleep(d);
            }
            Ok(0)
        }

        fn take_signal(&mut self) -> Option<i32> {
            self.pending_signals.pop_front()
        }

        fn list_other_user_pids(&mut self) -> Vec<u32> {
            if self.use_real_processes {
                return Vec::new();
            }
            self.advance_mock_procs();
            self.procs
                .values()
                .filter(|p| p.pid > 1 && p.terminated.is_none())
                .map(|p| p.pid)
                .collect()
        }

        fn kill_all_other_processes(&mut self, sig: i32) -> Result<()> {
            if self.use_real_processes {
                return Ok(());
            }
            let pids = self.list_other_user_pids();
            for pid in pids {
                let _ = self.kill(pid, sig);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::poll::AsFd;
    use fe_ulib::process;
    use fe_ulib::term::{self, Pty, Termios};

    #[test]
    fn spawn_real_resets_tty_modes_to_cooked_defaults_and_sets_ctty() {
        let _guard = crate::service::test_lock::RealProcGuard::acquire();
        let pty = Pty::open().expect("open pty");
        term::set_attributes(&pty.slave, &Termios::raw()).expect("set raw mode");
        assert_eq!(term::attributes(&pty.slave).unwrap(), Termios::raw());

        let slave_path = fs::read_link(&format!("/proc/self/fd/{}", pty.slave.as_raw_fd()))
            .expect("resolve pty slave path");

        let req = SpawnRequest {
            program: String::from("/bin/sh"),
            args: alloc::vec![
                String::from("-c"),
                String::from("exec < /dev/tty >/dev/tty 2>&1"),
            ],
            env: BTreeMap::new(),
            uid: None,
            gid: None,
            tty: Some(slave_path),
            nice: None,
            new_session: true,
            controlling_tty: true,
            capture_logs: false,
        };
        let spawned = RealSystem::spawn_real("/", &req).expect("spawn on pty");
        let (_, status) = process::waitpid(spawned.pid as i32, 0)
            .expect("wait child")
            .expect("child exited");
        assert_eq!(
            status.status(),
            WaitStatus::Exited(0),
            "child with controlling_tty=true must be able to open /dev/tty read-write"
        );
        assert_eq!(
            term::attributes(&pty.slave).unwrap(),
            Termios::default(),
            "tty modes must be reset to cooked defaults before spawning"
        );
    }
}
