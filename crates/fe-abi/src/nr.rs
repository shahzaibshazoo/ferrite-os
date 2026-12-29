//! System call numbers. The comment gives the arguments and the result.
//! `ptr,len` pairs describe user memory. Timeouts are nanoseconds and
//! `u64::MAX` means wait for ever.

// Processes and threads
/// (code) -> never. Ends the whole process.
pub const EXIT: usize = 0;
/// (*const SpawnArgs) -> pid
pub const SPAWN: usize = 1;
/// (pid, *mut i32 status, flags) -> pid. pid -1 waits for any child, 0 is returned with WNOHANG when nothing changed.
pub const WAITPID: usize = 2;
/// (pid, signal). A negative pid names a process group.
pub const KILL: usize = 3;
pub const GETPID: usize = 4;
pub const GETPPID: usize = 5;
/// (pid, pgid). 0 means the caller.
pub const SETPGID: usize = 6;
/// (pid) -> pgid
pub const GETPGID: usize = 7;
/// () -> session id
pub const SETSID: usize = 8;
/// () -> uid | gid << 32
pub const GETUID: usize = 9;
/// (uid, gid). Root only.
pub const SETUID: usize = 10;
pub const YIELD: usize = 11;
/// (nanoseconds). Fails with EINTR when a signal arrives.
pub const SLEEP: usize = 12;
/// (entry, arg, stack_top, tls) -> tid. The thread starts at entry with x0 = arg.
pub const THREAD_CREATE: usize = 13;
/// (*mut u32 or 0) -> never. If the pointer is set, writes 0 there and wakes futex waiters on it.
pub const THREAD_EXIT: usize = 14;
pub const GETTID: usize = 15;
/// (*const u32, op, value, timeout_ns) -> woken count or 0
pub const FUTEX: usize = 16;
/// (signal, disposition) -> previous disposition. See `process::SIG_*`.
pub const SIGACTION: usize = 17;
/// () -> lowest pending signal with NOTIFY disposition, cleared by the call, or 0
pub const SIGTAKE: usize = 18;
/// (pid, nice) nice is -10..=10, lower runs first. Lowering needs root.
pub const SETPRIORITY: usize = 19;

// Memory
/// (len, prot) -> address. Private zero filled memory, pages appear on demand.
pub const MMAP: usize = 20;
/// (address, len)
pub const MUNMAP: usize = 21;
/// (address, len, prot)
pub const MPROTECT: usize = 22;
/// (len, *mut u64 id). Creates shared memory with a random id.
pub const SHM_CREATE: usize = 23;
/// (id, *mut usize len) -> address. Maps read and write.
pub const SHM_MAP: usize = 24;
/// (id). Drops the creator's reference. The memory lives on while it is mapped.
pub const SHM_CLOSE: usize = 25;

// Files
/// (path,len, flags, mode) -> fd
pub const OPEN: usize = 30;
pub const CLOSE: usize = 31;
/// (fd, ptr,len) -> bytes, 0 at end of file
pub const READ: usize = 32;
/// (fd, ptr,len) -> bytes
pub const WRITE: usize = 33;
/// (fd, ptr,len, offset) -> bytes
pub const PREAD: usize = 34;
/// (fd, ptr,len, offset) -> bytes
pub const PWRITE: usize = 35;
/// (fd, offset, whence) -> new offset
pub const LSEEK: usize = 36;
/// (path,len, *mut Stat, flags). STAT_NOFOLLOW looks at a symbolic link itself.
pub const STAT: usize = 37;
/// (fd, *mut Stat)
pub const FSTAT: usize = 38;
/// (fd, ptr,len) -> bytes of packed `fs::DirentHeader` records, 0 at the end
pub const READDIR: usize = 39;
/// (path,len, mode)
pub const MKDIR: usize = 40;
/// (path,len)
pub const UNLINK: usize = 41;
/// (path,len)
pub const RMDIR: usize = 42;
/// (old,len, new,len)
pub const RENAME: usize = 43;
/// (fd, size)
pub const FTRUNCATE: usize = 44;
/// (path,len, mode)
pub const CHMOD: usize = 45;
/// (path,len, uid, gid)
pub const CHOWN: usize = 46;
/// (target,len, link path,len)
pub const SYMLINK: usize = 47;
/// (path,len, ptr,len) -> bytes
pub const READLINK: usize = 48;
/// (old,len, new,len)
pub const LINK: usize = 49;
/// (path,len, atime_ns, mtime_ns)
pub const UTIMENS: usize = 50;
pub const FSYNC: usize = 51;
/// (). Writes every dirty block to its device.
pub const SYNC: usize = 52;
/// (path,len, *mut StatFs)
pub const STATFS: usize = 53;
/// (fd) -> new fd
pub const DUP: usize = 54;
/// (old, new) -> new
pub const DUP2: usize = 55;
/// (*mut [i32; 2], flags). Index 0 reads, index 1 writes.
pub const PIPE: usize = 56;
/// (fd, set_mask, clear_mask) -> flags. Only NONBLOCK and CLOEXEC can change.
pub const FDFLAGS: usize = 57;
/// (path,len)
pub const CHDIR: usize = 58;
/// (ptr,len) -> bytes
pub const GETCWD: usize = 59;
/// (fd, request, argument). See `tty::IOCTL_*`.
pub const IOCTL: usize = 60;
/// (*mut PollFd, count, timeout_ns) -> ready count
pub const POLL: usize = 61;
/// (*const MountArgs). Root only.
pub const MOUNT: usize = 62;
/// (path,len). Root only.
pub const UMOUNT: usize = 63;
/// (*mut [i32; 2]). Index 0 is the master, index 1 the terminal side.
pub const OPENPTY: usize = 64;

// Sockets
/// (family, type) -> fd
pub const SOCKET: usize = 70;
/// (fd, *const SockAddr)
pub const BIND: usize = 71;
/// (fd, backlog)
pub const LISTEN: usize = 72;
/// (fd, *mut SockAddr or 0, flags) -> fd
pub const ACCEPT: usize = 73;
/// (fd, *const SockAddr)
pub const CONNECT: usize = 74;
/// (fd, ptr,len, *const SockAddr or 0) -> bytes
pub const SENDTO: usize = 75;
/// (fd, ptr,len, *mut SockAddr or 0) -> bytes
pub const RECVFROM: usize = 76;
/// (fd, how)
pub const SHUTDOWN: usize = 77;
/// (fd, *mut SockAddr)
pub const GETSOCKNAME: usize = 78;
/// (fd, *mut SockAddr)
pub const GETPEERNAME: usize = 79;
/// (fd, option, value)
pub const SETSOCKOPT: usize = 80;
/// (fd, option) -> value
pub const GETSOCKOPT: usize = 81;
/// (*mut NetIf, max) -> interface count
pub const NETIF_LIST: usize = 82;
/// (*const NetConfig). Root only.
pub const NETIF_CONFIG: usize = 83;
/// (*mut SocketInfo, max) -> count
pub const SOCKET_LIST: usize = 84;

// System
/// (clock) -> nanoseconds
pub const CLOCK_GET: usize = 90;
/// (nanoseconds since 1970). Root only.
pub const CLOCK_SET: usize = 91;
/// (ptr,len)
pub const GETRANDOM: usize = 92;
/// (*mut SysInfo)
pub const SYSINFO: usize = 93;
/// (*mut ProcInfo, max) -> count
pub const PROC_LIST: usize = 94;
/// (ptr,len, start offset) -> bytes of kernel log text
pub const KLOG_READ: usize = 95;
/// (mode). Root only. See `sys::POWER_*`.
pub const POWER: usize = 96;
/// (*mut Utsname)
pub const UNAME: usize = 97;
/// (ptr,len). Root only.
pub const SETHOSTNAME: usize = 98;

/// () -> real uid | real gid << 32. Differs from GETUID only in a program whose file
/// has the set-user-id bit (0o4000): it runs with the uid of the file's owner.
/// The bit counts only on file systems mounted without NOSUID, which is the romfs alone.
pub const GETRUID: usize = 100;
/// (tid_or_0, class, budget_us, period_us). Root or gid GID_GPIO for SCHED_REALTIME.
pub const SET_SCHED: usize = 101;
/// (*const u32, count). Root only. Sets supplementary groups (up to `MAX_GROUPS`).
pub const SET_GROUPS: usize = 102;

// Display, for the compositor only (root or gid GID_VIDEO)
/// (*mut FbInfo)
pub const FB_INFO: usize = 110;
/// () -> address of the frame buffer mapping
pub const FB_MAP: usize = 111;
/// (width, height, *mut FbInfo)
pub const FB_SETMODE: usize = 112;
/// (*const Rect list, count). Pushes finished areas to the screen.
pub const FB_FLUSH: usize = 113;
