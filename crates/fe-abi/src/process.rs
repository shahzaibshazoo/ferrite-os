//! Starting, watching and signalling processes.

/// Borrowed bytes, used wherever a string crosses the boundary.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Str {
    pub ptr: *const u8,
    pub len: usize,
}

impl Str {
    pub const EMPTY: Str = Str {
        ptr: core::ptr::null(),
        len: 0,
    };
    pub fn new(s: &str) -> Str {
        Str {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }
}

/// Gives descriptor `parent` of the caller to the child as `child`.
/// Descriptors that are not listed are not inherited.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct FdMap {
    pub parent: i32,
    pub child: i32,
}

/// The child becomes the leader of a new session.
pub const SPAWN_NEW_SESSION: u32 = 1;
/// The child becomes the leader of a new process group in the same session.
pub const SPAWN_NEW_PGROUP: u32 = 2;
/// The child's process group becomes the foreground group of its terminal.
pub const SPAWN_FOREGROUND: u32 = 4;

/// Keep the caller's value for uid or gid.
pub const KEEP_ID: u32 = u32::MAX;

/// Maximum number of supplementary groups per process.
pub const MAX_GROUPS: usize = 32;

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct SpawnArgs {
    /// Absolute path, or relative to the caller's directory. PATH lookup is done by ulib.
    pub path: Str,
    pub argv: *const Str,
    pub argc: usize,
    /// "NAME=value" strings.
    pub envp: *const Str,
    pub envc: usize,
    pub fds: *const FdMap,
    pub fd_count: usize,
    /// Working directory of the child, empty keeps the caller's.
    pub cwd: Str,
    /// Changing uid or gid needs root. `KEEP_ID` keeps the caller's.
    pub uid: u32,
    pub gid: u32,
    pub flags: u32,
    /// Child descriptor that becomes the controlling terminal, or -1.
    /// Needs `SPAWN_NEW_SESSION`.
    pub ctty: i32,
    /// Join this process group when it is not 0.
    pub pgid: i32,
    pub _pad: u32,
    /// Supplementary group ids (root only, up to `MAX_GROUPS`).
    pub groups: *const u32,
    pub group_count: usize,
}

/// What a new program finds in x0 at its entry point.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct StartInfo {
    pub argc: usize,
    pub argv: *const Str,
    pub envc: usize,
    pub envp: *const Str,
}

pub const WNOHANG: u32 = 1;
/// Also report children that were stopped or continued.
pub const WUNTRACED: u32 = 2;

/// Result of `WAITPID`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WaitStatus {
    Exited(u8),
    Killed(i32),
    Stopped(i32),
    Continued,
}

impl WaitStatus {
    pub fn to_raw(self) -> i32 {
        match self {
            WaitStatus::Exited(c) => c as i32,
            WaitStatus::Killed(s) => 0x100 | s,
            WaitStatus::Stopped(s) => 0x200 | s,
            WaitStatus::Continued => 0x300,
        }
    }
    pub fn from_raw(v: i32) -> WaitStatus {
        match v & 0xF00 {
            0x100 => WaitStatus::Killed(v & 0xFF),
            0x200 => WaitStatus::Stopped(v & 0xFF),
            0x300 => WaitStatus::Continued,
            _ => WaitStatus::Exited(v as u8),
        }
    }
    /// Exit code as a shell reports it.
    pub fn shell_code(self) -> i32 {
        match self {
            WaitStatus::Exited(c) => c as i32,
            WaitStatus::Killed(s) | WaitStatus::Stopped(s) => 128 + s,
            WaitStatus::Continued => 0,
        }
    }
}

pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGQUIT: i32 = 3;
pub const SIGILL: i32 = 4;
pub const SIGABRT: i32 = 6;
pub const SIGBUS: i32 = 7;
pub const SIGFPE: i32 = 8;
pub const SIGKILL: i32 = 9;
pub const SIGUSR1: i32 = 10;
pub const SIGSEGV: i32 = 11;
pub const SIGUSR2: i32 = 12;
pub const SIGPIPE: i32 = 13;
pub const SIGALRM: i32 = 14;
pub const SIGTERM: i32 = 15;
pub const SIGCHLD: i32 = 17;
pub const SIGCONT: i32 = 18;
pub const SIGSTOP: i32 = 19;
pub const SIGTSTP: i32 = 20;
pub const SIGTTIN: i32 = 21;
pub const SIGTTOU: i32 = 22;
pub const SIGWINCH: i32 = 28;
pub const NSIG: i32 = 32;

/// Dispositions for `SIGACTION`. There are no asynchronous handlers: a signal
/// with NOTIFY is marked pending, interrupts a blocking call with EINTR and is
/// collected with `SIGTAKE`. KILL and STOP cannot be changed. IGNORE survives
/// a spawn, NOTIFY goes back to DEFAULT in the child.
pub const SIG_DEFAULT: usize = 0;
pub const SIG_IGNORE: usize = 1;
pub const SIG_NOTIFY: usize = 2;

/// Name without the SIG prefix.
pub fn signal_name(sig: i32) -> &'static str {
    match sig {
        SIGHUP => "HUP",
        SIGINT => "INT",
        SIGQUIT => "QUIT",
        SIGILL => "ILL",
        SIGABRT => "ABRT",
        SIGBUS => "BUS",
        SIGFPE => "FPE",
        SIGKILL => "KILL",
        SIGUSR1 => "USR1",
        SIGSEGV => "SEGV",
        SIGUSR2 => "USR2",
        SIGPIPE => "PIPE",
        SIGALRM => "ALRM",
        SIGTERM => "TERM",
        SIGCHLD => "CHLD",
        SIGCONT => "CONT",
        SIGSTOP => "STOP",
        SIGTSTP => "TSTP",
        SIGTTIN => "TTIN",
        SIGTTOU => "TTOU",
        SIGWINCH => "WINCH",
        _ => "UNKNOWN",
    }
}

pub const PROT_READ: u32 = 1;
pub const PROT_WRITE: u32 = 2;
pub const PROT_EXEC: u32 = 4;

/// Sleep while `*addr == value`.
pub const FUTEX_WAIT: usize = 0;
/// Wake up to `value` waiters.
pub const FUTEX_WAKE: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum ProcState {
    #[default]
    Sleeping = 0,
    Running = 1,
    Ready = 2,
    Stopped = 3,
    Zombie = 4,
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct ProcInfo {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    pub sid: i32,
    pub uid: u32,
    pub gid: u32,
    pub threads: u32,
    pub nice: i32,
    pub cpu_time_ns: u64,
    /// Monotonic clock value at the start of the process.
    pub start_ns: u64,
    pub mem_bytes: u64,
    pub state: ProcState,
    /// Core the process ran on last.
    pub cpu: u8,
    pub _pad: [u8; 6],
    /// Program name, padded with zeros. Kernel threads have pid 0 as parent and a name in brackets.
    pub name: [u8; 32],
}

/// Standard fair-share scheduling class for user threads.
pub const SCHED_FAIR: u32 = 0;
/// Bounded realtime scheduling class for user threads (requires root or `GID_GPIO`).
pub const SCHED_REALTIME: u32 = 1;
/// Minimum realtime budget in microseconds per period.
pub const RT_MIN_BUDGET_US: u32 = 100;
/// Maximum realtime budget in microseconds per period (50 ms).
pub const RT_MAX_BUDGET_US: u32 = 50_000;
/// Minimum realtime period in microseconds (1 ms).
pub const RT_MIN_PERIOD_US: u32 = 1_000;
/// Maximum realtime period in microseconds (1 s).
pub const RT_MAX_PERIOD_US: u32 = 1_000_000;
/// Maximum percentage of CPU time a realtime user thread may reserve (`budget / period`).
pub const RT_MAX_BANDWIDTH_PCT: u32 = 80;
