//! The Ferrite back end: every operation is a system call.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use fe_abi::fs::{FileType, MountArgs, PollFd, STAT_NOFOLLOW, Stat, StatFs, open as oflags};
use fe_abi::input::InputEvent;
use fe_abi::net::{self, NetConfig, NetIf, SockAddr, SocketInfo};
use fe_abi::process::{FdMap, ProcInfo, SpawnArgs, StartInfo, Str, WaitStatus};
use fe_abi::sys::{FbInfo, Rect, SysInfo, Utsname};
use fe_abi::tty::{self, Termios, WinSize};
use fe_abi::{Errno, PAGE_SIZE, Result, decode, nr};

use crate::process::SpawnSpec;

/// A system call with up to five arguments.
///
/// # Safety
/// The arguments must be what the call expects: pointers valid for the lengths
/// given and for the direction the kernel uses them in.
unsafe fn syscall(number: usize, a: [usize; 5]) -> Result<usize> {
    let raw: usize;
    // SAFETY: the kernel changes x0 only. What it does with memory is covered
    // by the caller's promise, so the block is not marked `nomem`.
    unsafe {
        asm!(
            "svc #0",
            in("x8") number,
            inlateout("x0") a[0] => raw,
            in("x1") a[1],
            in("x2") a[2],
            in("x3") a[3],
            in("x4") a[4],
            options(nostack),
        );
    }
    decode(raw)
}

/// A system call that takes numbers only and so cannot touch our memory.
fn plain(number: usize, a: usize, b: usize, c: usize) -> Result<usize> {
    // SAFETY: none of the callers passes a pointer.
    unsafe { syscall(number, [a, b, c, 0, 0]) }
}

fn ptr<T>(r: &T) -> usize {
    core::ptr::from_ref(r) as usize
}

fn mut_ptr<T>(r: &mut T) -> usize {
    core::ptr::from_mut(r) as usize
}

/// A call whose arguments are one path and up to three numbers.
fn path_call(number: usize, path: &str, b: usize, c: usize, d: usize) -> Result<usize> {
    // SAFETY: the string is valid for its length and only read.
    unsafe { syscall(number, [path.as_ptr() as usize, path.len(), b, c, d]) }
}

/// A call whose arguments are two strings.
fn two_paths(number: usize, a: &str, b: &str) -> Result<usize> {
    // SAFETY: both strings are valid for their lengths and only read.
    unsafe {
        syscall(
            number,
            [
                a.as_ptr() as usize,
                a.len(),
                b.as_ptr() as usize,
                b.len(),
                0,
            ],
        )
    }
}

/// A call that fills a byte buffer: (first, buffer, length, fourth).
fn fill_call(number: usize, first: usize, buf: &mut [u8], fourth: usize) -> Result<usize> {
    // SAFETY: the buffer is writable for its length.
    let n = unsafe {
        syscall(
            number,
            [first, buf.as_mut_ptr() as usize, buf.len(), fourth, 0],
        )
    }?;
    Ok(n)
}

/// A call that reads a byte buffer: (first, buffer, length, fourth).
fn drain_call(number: usize, first: usize, buf: &[u8], fourth: usize) -> Result<usize> {
    // SAFETY: the buffer is readable for its length.
    unsafe { syscall(number, [first, buf.as_ptr() as usize, buf.len(), fourth, 0]) }
}

// Program start and end

static START: AtomicPtr<StartInfo> = AtomicPtr::new(core::ptr::null_mut());

pub(crate) fn set_start_info(info: *const StartInfo) {
    START.store(info.cast_mut(), Ordering::Release);
}

/// The strings of one of the two lists in the StartInfo.
fn start_strings(pick: fn(&StartInfo) -> (*const Str, usize)) -> &'static [Str] {
    // SAFETY: the kernel passes a StartInfo that lives as long as the process,
    // and nothing writes to it.
    unsafe {
        let Some(info) = START.load(Ordering::Acquire).as_ref() else {
            return &[];
        };
        let (list, count) = pick(info);
        if list.is_null() {
            &[]
        } else {
            core::slice::from_raw_parts(list, count)
        }
    }
}

fn text_of(s: &Str) -> &'static [u8] {
    if s.ptr.is_null() {
        return &[];
    }
    // SAFETY: a string of the StartInfo, see `start_strings`.
    unsafe { core::slice::from_raw_parts(s.ptr, s.len) }
}

pub(crate) fn args() -> Vec<String> {
    start_strings(|i| (i.argv, i.argc))
        .iter()
        .map(|s| String::from_utf8_lossy(text_of(s)).into_owned())
        .collect()
}

pub(crate) fn initial_env() -> Vec<(String, String)> {
    start_strings(|i| (i.envp, i.envc))
        .iter()
        .filter_map(|s| {
            let s = String::from_utf8_lossy(text_of(s));
            let (name, value) = s.split_once('=')?;
            Some((name.into(), value.into()))
        })
        .collect()
}

/// The last part of argv\[0\], without using the heap: the panic handler needs it.
pub(crate) fn program_name() -> &'static str {
    let path = start_strings(|i| (i.argv, i.argc))
        .first()
        .map_or(&[][..], text_of);
    let name = path.rsplit(|&b| b == b'/').next().unwrap_or(path);
    match core::str::from_utf8(name) {
        Ok(n) if !n.is_empty() => n,
        _ => "program",
    }
}

pub(crate) fn exit(code: i32) -> ! {
    loop {
        let _ = plain(nr::EXIT, code as usize, 0, 0);
    }
}

pub(crate) use exit as exit_now;

// Memory

/// Private zero filled memory for the allocator and for stacks.
pub(crate) fn map(len: usize) -> Result<*mut u8> {
    let prot = fe_abi::process::PROT_READ | fe_abi::process::PROT_WRITE;
    plain(nr::MMAP, len, prot as usize, 0).map(|a| a as *mut u8)
}

/// # Safety
/// `ptr` and `len` are a whole mapping that nothing refers to any more.
pub(crate) unsafe fn unmap(ptr: *mut u8, len: usize) -> Result<()> {
    plain(nr::MUNMAP, ptr as usize, len, 0).map(drop)
}

// Files

pub(crate) fn open(path: &str, flags: u32, mode: u32) -> Result<i32> {
    path_call(nr::OPEN, path, flags as usize, mode as usize, 0).map(|fd| fd as i32)
}

pub(crate) fn close(fd: i32) -> Result<()> {
    plain(nr::CLOSE, fd as usize, 0, 0).map(drop)
}

pub(crate) fn read(fd: i32, buf: &mut [u8]) -> Result<usize> {
    fill_call(nr::READ, fd as usize, buf, 0).map(|n| n.min(buf.len()))
}

pub(crate) fn write(fd: i32, buf: &[u8]) -> Result<usize> {
    drain_call(nr::WRITE, fd as usize, buf, 0).map(|n| n.min(buf.len()))
}

pub(crate) fn pread(fd: i32, buf: &mut [u8], offset: u64) -> Result<usize> {
    fill_call(nr::PREAD, fd as usize, buf, offset as usize).map(|n| n.min(buf.len()))
}

pub(crate) fn pwrite(fd: i32, buf: &[u8], offset: u64) -> Result<usize> {
    drain_call(nr::PWRITE, fd as usize, buf, offset as usize).map(|n| n.min(buf.len()))
}

pub(crate) fn lseek(fd: i32, offset: i64, whence: u32) -> Result<u64> {
    plain(nr::LSEEK, fd as usize, offset as usize, whence as usize).map(|p| p as u64)
}

pub(crate) fn stat(path: &str, follow: bool) -> Result<Stat> {
    let mut out = Stat::default();
    let flags = if follow { 0 } else { STAT_NOFOLLOW };
    path_call(nr::STAT, path, mut_ptr(&mut out), flags as usize, 0)?;
    Ok(out)
}

pub(crate) fn fstat(fd: i32) -> Result<Stat> {
    let mut out = Stat::default();
    // SAFETY: `out` is a writable Stat.
    unsafe { syscall(nr::FSTAT, [fd as usize, mut_ptr(&mut out), 0, 0, 0]) }?;
    Ok(out)
}

/// One entry: inode, kind if known, name. "." and ".." are never returned.
pub(crate) type DirItem = (u64, Option<FileType>, String);

/// An open directory being listed.
pub(crate) struct Dir {
    fd: i32,
    buf: Vec<u8>,
    len: usize,
    at: usize,
    done: bool,
}

pub(crate) fn open_dir(path: &str) -> Result<Dir> {
    let fd = open(path, oflags::READ | oflags::DIRECTORY | oflags::CLOEXEC, 0)?;
    Ok(Dir {
        fd,
        buf: vec![0; PAGE_SIZE],
        len: 0,
        at: 0,
        done: false,
    })
}

impl Dir {
    pub(crate) fn next_entry(&mut self) -> Option<Result<DirItem>> {
        loop {
            if self.done {
                return None;
            }
            if self.at >= self.len {
                match fill_call(nr::READDIR, self.fd as usize, &mut self.buf, 0) {
                    Ok(0) => {
                        self.done = true;
                        return None;
                    }
                    Ok(n) => {
                        self.len = n.min(self.buf.len());
                        self.at = 0;
                    }
                    Err(Errno::EINTR) => continue,
                    Err(e) => {
                        self.done = true;
                        return Some(Err(e));
                    }
                }
            }
            match crate::dirent::record(&self.buf[..self.len], self.at) {
                Ok(r) => {
                    let item = (r.ino, r.kind, String::from(r.name));
                    self.at = r.next;
                    if item.2 != "." && item.2 != ".." {
                        return Some(Ok(item));
                    }
                }
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = close(self.fd);
    }
}

pub(crate) fn mkdir(path: &str, mode: u32) -> Result<()> {
    path_call(nr::MKDIR, path, mode as usize, 0, 0).map(drop)
}

pub(crate) fn unlink(path: &str) -> Result<()> {
    path_call(nr::UNLINK, path, 0, 0, 0).map(drop)
}

pub(crate) fn rmdir(path: &str) -> Result<()> {
    path_call(nr::RMDIR, path, 0, 0, 0).map(drop)
}

pub(crate) fn rename(from: &str, to: &str) -> Result<()> {
    two_paths(nr::RENAME, from, to).map(drop)
}

pub(crate) fn ftruncate(fd: i32, size: u64) -> Result<()> {
    plain(nr::FTRUNCATE, fd as usize, size as usize, 0).map(drop)
}

pub(crate) fn chmod(path: &str, mode: u32) -> Result<()> {
    path_call(nr::CHMOD, path, mode as usize, 0, 0).map(drop)
}

pub(crate) fn chown(path: &str, uid: u32, gid: u32) -> Result<()> {
    path_call(nr::CHOWN, path, uid as usize, gid as usize, 0).map(drop)
}

pub(crate) fn symlink(target: &str, link: &str) -> Result<()> {
    two_paths(nr::SYMLINK, target, link).map(drop)
}

pub(crate) fn readlink(path: &str) -> Result<String> {
    let mut buf = vec![0u8; fe_abi::fs::PATH_MAX];
    // SAFETY: the path is readable and the buffer writable for their lengths.
    let n = unsafe {
        syscall(
            nr::READLINK,
            [
                path.as_ptr() as usize,
                path.len(),
                buf.as_mut_ptr() as usize,
                buf.len(),
                0,
            ],
        )
    }?;
    buf.truncate(n);
    String::from_utf8(buf).map_err(|_| Errno::EINVAL)
}

pub(crate) fn link(from: &str, to: &str) -> Result<()> {
    two_paths(nr::LINK, from, to).map(drop)
}

pub(crate) fn utimens(path: &str, atime_ns: i64, mtime_ns: i64) -> Result<()> {
    path_call(nr::UTIMENS, path, atime_ns as usize, mtime_ns as usize, 0).map(drop)
}

pub(crate) fn fsync(fd: i32) -> Result<()> {
    plain(nr::FSYNC, fd as usize, 0, 0).map(drop)
}

pub(crate) fn sync() -> Result<()> {
    plain(nr::SYNC, 0, 0, 0).map(drop)
}

pub(crate) fn statfs(path: &str) -> Result<StatFs> {
    let mut out = StatFs::default();
    path_call(nr::STATFS, path, mut_ptr(&mut out), 0, 0)?;
    Ok(out)
}

pub(crate) fn dup(fd: i32) -> Result<i32> {
    plain(nr::DUP, fd as usize, 0, 0).map(|fd| fd as i32)
}

pub(crate) fn dup2(old: i32, new: i32) -> Result<()> {
    plain(nr::DUP2, old as usize, new as usize, 0).map(drop)
}

pub(crate) fn pipe(flags: u32) -> Result<(i32, i32)> {
    let mut fds = [0i32; 2];
    // SAFETY: the kernel writes two integers.
    unsafe {
        syscall(
            nr::PIPE,
            [
                mut_ptr(&mut fds),
                (flags | oflags::CLOEXEC) as usize,
                0,
                0,
                0,
            ],
        )
    }?;
    Ok((fds[0], fds[1]))
}

/// Change NONBLOCK and CLOEXEC and return how they are now.
pub(crate) fn fdflags(fd: i32, set: u32, clear: u32) -> Result<u32> {
    plain(nr::FDFLAGS, fd as usize, set as usize, clear as usize).map(|f| f as u32)
}

pub(crate) fn chdir(path: &str) -> Result<()> {
    path_call(nr::CHDIR, path, 0, 0, 0).map(drop)
}

pub(crate) fn getcwd() -> Result<String> {
    let mut buf = vec![0u8; fe_abi::fs::PATH_MAX];
    // SAFETY: the buffer is writable for its length.
    let n = unsafe { syscall(nr::GETCWD, [buf.as_mut_ptr() as usize, buf.len(), 0, 0, 0]) }?;
    buf.truncate(n);
    String::from_utf8(buf).map_err(|_| Errno::EINVAL)
}

pub(crate) fn poll(fds: &mut [PollFd], timeout_ns: u64) -> Result<usize> {
    // SAFETY: the slice is writable and the count is its length.
    unsafe {
        syscall(
            nr::POLL,
            [
                fds.as_mut_ptr() as usize,
                fds.len(),
                timeout_ns as usize,
                0,
                0,
            ],
        )
    }
}

pub(crate) fn mount(source: &str, target: &str, fs_type: &str, flags: u32) -> Result<()> {
    let args = MountArgs {
        source: Str::new(source),
        target: Str::new(target),
        fs_type: Str::new(fs_type),
        flags,
        _pad: 0,
    };
    // SAFETY: the struct and the strings it points to live through the call.
    unsafe { syscall(nr::MOUNT, [ptr(&args), 0, 0, 0, 0]) }.map(drop)
}

pub(crate) fn umount(target: &str) -> Result<()> {
    path_call(nr::UMOUNT, target, 0, 0, 0).map(drop)
}

// Terminals

pub(crate) fn openpty() -> Result<(i32, i32)> {
    let mut fds = [0i32; 2];
    // SAFETY: the kernel writes two integers.
    unsafe { syscall(nr::OPENPTY, [mut_ptr(&mut fds), 0, 0, 0, 0]) }?;
    for fd in fds {
        fdflags(fd, oflags::CLOEXEC, 0)?;
    }
    Ok((fds[0], fds[1]))
}

/// An ioctl whose third argument points to `value`.
fn ioctl<T>(fd: i32, request: usize, value: &mut T) -> Result<()> {
    // SAFETY: every caller passes the type that the request works on.
    unsafe { syscall(nr::IOCTL, [fd as usize, request, mut_ptr(value), 0, 0]) }.map(drop)
}

/// The complete terminal settings, to restore them exactly.
pub(crate) type SavedMode = Termios;

pub(crate) fn save_mode(fd: i32) -> Result<SavedMode> {
    get_termios(fd)
}

pub(crate) fn restore_mode(fd: i32, mode: &SavedMode) -> Result<()> {
    set_termios(fd, mode)
}

pub(crate) fn get_termios(fd: i32) -> Result<Termios> {
    let mut t = Termios::default();
    ioctl(fd, tty::IOCTL_GET_TERMIOS, &mut t)?;
    Ok(t)
}

pub(crate) fn set_termios(fd: i32, new: &Termios) -> Result<()> {
    let mut t = *new;
    ioctl(fd, tty::IOCTL_SET_TERMIOS, &mut t)
}

pub(crate) fn get_winsize(fd: i32) -> Result<WinSize> {
    let mut size = WinSize::default();
    ioctl(fd, tty::IOCTL_GET_WINSIZE, &mut size)?;
    Ok(size)
}

pub(crate) fn set_winsize(fd: i32, size: &WinSize) -> Result<()> {
    let mut size = *size;
    ioctl(fd, tty::IOCTL_SET_WINSIZE, &mut size)
}

pub(crate) fn get_foreground(fd: i32) -> Result<i32> {
    let mut pgid = 0i32;
    ioctl(fd, tty::IOCTL_GET_FOREGROUND, &mut pgid)?;
    Ok(pgid)
}

pub(crate) fn set_foreground(fd: i32, pgid: i32) -> Result<()> {
    let mut pgid = pgid;
    ioctl(fd, tty::IOCTL_SET_FOREGROUND, &mut pgid)
}

pub(crate) fn bytes_ready(fd: i32) -> Result<usize> {
    let mut n = 0u32;
    ioctl(fd, tty::IOCTL_BYTES_READY, &mut n)?;
    Ok(n as usize)
}

pub(crate) fn pts_number(fd: i32) -> Result<u32> {
    let mut n = 0u32;
    ioctl(fd, tty::IOCTL_GET_PTS, &mut n)?;
    Ok(n)
}

// Processes

pub(crate) fn spawn(spec: &SpawnSpec<'_>) -> Result<i32> {
    let argv: Vec<Str> = spec.argv.iter().map(|s| Str::new(s)).collect();
    let envp: Vec<Str> = spec.env.iter().map(|s| Str::new(s)).collect();
    let fds: &[FdMap] = spec.fds;
    let args = SpawnArgs {
        path: Str::new(spec.path),
        argv: argv.as_ptr(),
        argc: argv.len(),
        envp: envp.as_ptr(),
        envc: envp.len(),
        fds: fds.as_ptr(),
        fd_count: fds.len(),
        cwd: Str::new(spec.cwd),
        uid: spec.uid,
        gid: spec.gid,
        flags: spec.flags,
        ctty: spec.ctty,
        pgid: spec.pgid,
        _pad: 0,
        groups: if spec.groups.is_empty() {
            core::ptr::null()
        } else {
            spec.groups.as_ptr()
        },
        group_count: spec.groups.len(),
    };
    // SAFETY: the struct, both arrays and every string live through the call.
    unsafe { syscall(nr::SPAWN, [ptr(&args), 0, 0, 0, 0]) }.map(|pid| pid as i32)
}

pub(crate) fn waitpid(pid: i32, flags: u32) -> Result<Option<(i32, WaitStatus)>> {
    let mut status = 0i32;
    // SAFETY: the kernel writes one integer.
    let got = unsafe {
        syscall(
            nr::WAITPID,
            [pid as usize, mut_ptr(&mut status), flags as usize, 0, 0],
        )
    }?;
    Ok((got != 0).then(|| (got as i32, WaitStatus::from_raw(status))))
}

pub(crate) fn kill(pid: i32, signal: i32) -> Result<()> {
    plain(nr::KILL, pid as usize, signal as usize, 0).map(drop)
}

pub(crate) fn getpid() -> i32 {
    plain(nr::GETPID, 0, 0, 0).map_or(0, |v| v as i32)
}

pub(crate) fn getppid() -> i32 {
    plain(nr::GETPPID, 0, 0, 0).map_or(0, |v| v as i32)
}

pub(crate) fn setpgid(pid: i32, pgid: i32) -> Result<()> {
    plain(nr::SETPGID, pid as usize, pgid as usize, 0).map(drop)
}

pub(crate) fn getpgid(pid: i32) -> Result<i32> {
    plain(nr::GETPGID, pid as usize, 0, 0).map(|v| v as i32)
}

pub(crate) fn setsid() -> Result<i32> {
    plain(nr::SETSID, 0, 0, 0).map(|v| v as i32)
}

fn ids(number: usize) -> (u32, u32) {
    // These calls cannot fail. The packed result is not an error value, so it
    // is taken apart without looking for one.
    let raw: usize;
    // SAFETY: the call has no arguments and only changes x0.
    unsafe {
        asm!("svc #0", in("x8") number, lateout("x0") raw, options(nostack, nomem));
    }
    (raw as u32, (raw >> 32) as u32)
}

pub(crate) fn getuid() -> (u32, u32) {
    ids(nr::GETUID)
}

pub(crate) fn getruid() -> (u32, u32) {
    ids(nr::GETRUID)
}

pub(crate) fn setuid(uid: u32, gid: u32) -> Result<()> {
    plain(nr::SETUID, uid as usize, gid as usize, 0).map(drop)
}

pub(crate) fn set_groups(groups: &[u32]) -> Result<()> {
    let p = if groups.is_empty() {
        0
    } else {
        groups.as_ptr() as usize
    };
    // SAFETY: `p` points to `groups.len()` valid `u32` values for the duration of the syscall.
    unsafe { syscall(nr::SET_GROUPS, [p, groups.len(), 0, 0, 0]) }.map(drop)
}

pub(crate) fn set_priority(pid: i32, nice: i32) -> Result<()> {
    plain(nr::SETPRIORITY, pid as usize, nice as usize, 0).map(drop)
}

pub(crate) fn set_sched(tid: i32, class: u32, budget_us: u32, period_us: u32) -> Result<()> {
    // SAFETY: pure register arguments, no memory pointers.
    unsafe {
        syscall(
            nr::SET_SCHED,
            [
                tid as usize,
                class as usize,
                budget_us as usize,
                period_us as usize,
                0,
            ],
        )
    }
    .map(drop)
}

pub(crate) fn ioctl_raw(fd: i32, request: usize, arg: usize) -> Result<usize> {
    // SAFETY: caller ensures `arg` satisfies the contract of `request`.
    unsafe { syscall(nr::IOCTL, [fd as usize, request, arg, 0, 0]) }
}

// Threads

/// What a new thread needs, handed to it in x0.
struct ThreadStart {
    main: Box<dyn FnOnce() + Send + 'static>,
    stack: *mut u8,
    len: usize,
}

extern "C" fn thread_entry(start: *mut ThreadStart) -> ! {
    // SAFETY: `spawn_thread` leaked this box for exactly this thread.
    let ThreadStart { main, stack, len } = *unsafe { Box::from_raw(start) };
    main();
    // The stack is given back by the thread that stands on it, so from the
    // first system call on nothing may touch it. Both calls take their
    // arguments in registers, and registers survive a system call.
    // SAFETY: nothing on this stack is used by anyone any more, and there are
    // no signal handlers that could run on it.
    unsafe {
        asm!(
            "svc #0",
            "mov x8, {exit}",
            "mov x0, #0",
            "svc #0",
            "brk #1",
            exit = const nr::THREAD_EXIT,
            in("x8") nr::MUNMAP,
            in("x0") stack,
            in("x1") len,
            options(noreturn),
        );
    }
}

pub(crate) fn spawn_thread(
    main: Box<dyn FnOnce() + Send + 'static>,
    stack: usize,
    _name: Option<&str>,
) -> Result<()> {
    let size = stack
        .max(4 * PAGE_SIZE)
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(Errno::ENOMEM)?;
    // One page below the stack stays without access, so that an overflow
    // faults instead of writing into the neighbouring mapping.
    let len = size.checked_add(PAGE_SIZE).ok_or(Errno::ENOMEM)?;
    let base = map(len)?;
    let release = || {
        // SAFETY: the mapping was just made and no thread uses it.
        let _ = unsafe { unmap(base, len) };
    };
    if let Err(e) = plain(nr::MPROTECT, base as usize, PAGE_SIZE, 0) {
        release();
        return Err(e);
    }
    let start = Box::into_raw(Box::new(ThreadStart {
        main,
        stack: base,
        len,
    }));
    // SAFETY: the address one past the mapping is page aligned and so a valid
    // initial stack pointer. The entry function takes the pointer we pass.
    let made = unsafe {
        syscall(
            nr::THREAD_CREATE,
            [
                thread_entry as *const () as usize,
                start as usize,
                base as usize + len,
                // The thread register, see `thread_token`.
                base as usize,
                0,
            ],
        )
    };
    if let Err(e) = made {
        // SAFETY: no thread was created, so the box is still ours.
        drop(unsafe { Box::from_raw(start) });
        release();
        return Err(e);
    }
    Ok(())
}

/// A number above 0 that tells the threads of this program apart. It costs no
/// system call, which matters because every print asks for it: the thread
/// register holds the address of the thread's stack, and `_start` clears it for
/// the first thread.
pub(crate) fn thread_token() -> usize {
    let register: usize;
    // SAFETY: reading the thread register touches nothing else.
    unsafe {
        asm!("mrs {}, tpidr_el0", out(reg) register, options(nomem, nostack, preserves_flags))
    };
    register | 1
}

pub(crate) fn yield_now() {
    let _ = plain(nr::YIELD, 0, 0, 0);
}

pub(crate) fn parallelism() -> usize {
    sysinfo().map_or(1, |i| (i.cpus as usize).max(1))
}

pub(crate) fn sleep_ns(ns: u64) -> Result<()> {
    plain(nr::SLEEP, ns as usize, 0, 0).map(drop)
}

/// Sleep while the word holds `value`. May return early for no reason.
pub(crate) fn futex_wait(word: &AtomicU32, value: u32, timeout_ns: u64) {
    // SAFETY: the word is valid for the whole call. Errors (value changed,
    // timeout, signal) all mean the caller should look again.
    let _ = unsafe {
        syscall(
            nr::FUTEX,
            [
                word.as_ptr() as usize,
                fe_abi::process::FUTEX_WAIT,
                value as usize,
                timeout_ns as usize,
                0,
            ],
        )
    };
}

pub(crate) fn futex_wake(word: &AtomicU32, count: u32) {
    // SAFETY: the address identifies the waiters, nothing is read or written.
    let _ = unsafe {
        syscall(
            nr::FUTEX,
            [
                word.as_ptr() as usize,
                fe_abi::process::FUTEX_WAKE,
                count as usize,
                0,
                0,
            ],
        )
    };
}

// Signals

pub(crate) fn sigaction(signal: i32, disposition: usize) -> Result<usize> {
    plain(nr::SIGACTION, signal as usize, disposition, 0)
}

pub(crate) fn sigtake() -> i32 {
    plain(nr::SIGTAKE, 0, 0, 0).map_or(0, |v| v as i32)
}

// Clocks

pub(crate) fn clock_get(clock: usize) -> Result<u64> {
    plain(nr::CLOCK_GET, clock, 0, 0).map(|v| v as u64)
}

pub(crate) fn clock_set(ns: u64) -> Result<()> {
    plain(nr::CLOCK_SET, ns as usize, 0, 0).map(drop)
}

// Sockets

/// Local socket names need no directory on Ferrite.
pub(crate) fn release_local_name(_name: &str) {}

pub(crate) fn socket(family: u32, kind: u32) -> Result<i32> {
    plain(nr::SOCKET, family as usize, kind as usize, 0).map(|fd| fd as i32)
}

pub(crate) fn bind(fd: i32, addr: &SockAddr) -> Result<()> {
    // SAFETY: the kernel reads one address.
    unsafe { syscall(nr::BIND, [fd as usize, ptr(addr), 0, 0, 0]) }.map(drop)
}

pub(crate) fn listen(fd: i32, backlog: u32) -> Result<()> {
    plain(nr::LISTEN, fd as usize, backlog as usize, 0).map(drop)
}

pub(crate) fn accept(fd: i32) -> Result<(i32, SockAddr)> {
    let mut addr = SockAddr::default();
    // SAFETY: the kernel writes one address.
    let got = unsafe {
        syscall(
            nr::ACCEPT,
            [
                fd as usize,
                mut_ptr(&mut addr),
                oflags::CLOEXEC as usize,
                0,
                0,
            ],
        )
    }?;
    Ok((got as i32, addr))
}

pub(crate) fn connect(fd: i32, addr: &SockAddr) -> Result<()> {
    // SAFETY: the kernel reads one address.
    unsafe { syscall(nr::CONNECT, [fd as usize, ptr(addr), 0, 0, 0]) }.map(drop)
}

pub(crate) fn sendto(fd: i32, buf: &[u8], to: Option<&SockAddr>) -> Result<usize> {
    drain_call(nr::SENDTO, fd as usize, buf, to.map_or(0, ptr))
}

pub(crate) fn recvfrom(fd: i32, buf: &mut [u8]) -> Result<(usize, SockAddr)> {
    let mut from = SockAddr::default();
    let n = fill_call(nr::RECVFROM, fd as usize, buf, mut_ptr(&mut from))?;
    Ok((n.min(buf.len()), from))
}

pub(crate) fn shutdown(fd: i32, how: u32) -> Result<()> {
    plain(nr::SHUTDOWN, fd as usize, how as usize, 0).map(drop)
}

fn socket_name(number: usize, fd: i32) -> Result<SockAddr> {
    let mut addr = SockAddr::default();
    // SAFETY: the kernel writes one address.
    unsafe { syscall(number, [fd as usize, mut_ptr(&mut addr), 0, 0, 0]) }?;
    Ok(addr)
}

pub(crate) fn getsockname(fd: i32) -> Result<SockAddr> {
    socket_name(nr::GETSOCKNAME, fd)
}

pub(crate) fn getpeername(fd: i32) -> Result<SockAddr> {
    socket_name(nr::GETPEERNAME, fd)
}

pub(crate) fn setsockopt(fd: i32, option: u32, value: usize) -> Result<()> {
    plain(nr::SETSOCKOPT, fd as usize, option as usize, value).map(drop)
}

pub(crate) fn getsockopt(fd: i32, option: u32) -> Result<usize> {
    plain(nr::GETSOCKOPT, fd as usize, option as usize, 0)
}

/// Run a call of the form (buffer, capacity) -> count, with a larger buffer
/// for as long as the answer fills it.
fn list<T: Copy + Default>(number: usize) -> Result<Vec<T>> {
    let mut capacity = 64;
    loop {
        let mut items = vec![T::default(); capacity];
        // SAFETY: the buffer holds `capacity` records, and the callers use the
        // record type that the call writes.
        let count = unsafe { syscall(number, [items.as_mut_ptr() as usize, capacity, 0, 0, 0]) }?;
        if count < capacity || capacity >= 16 * 1024 {
            items.truncate(count);
            return Ok(items);
        }
        capacity *= 4;
    }
}

pub(crate) fn netif_list() -> Result<Vec<NetIf>> {
    list(nr::NETIF_LIST)
}

pub(crate) fn netif_config(config: &NetConfig) -> Result<()> {
    // SAFETY: the kernel reads one struct.
    unsafe { syscall(nr::NETIF_CONFIG, [ptr(config), 0, 0, 0, 0]) }.map(drop)
}

pub(crate) fn socket_list() -> Result<Vec<SocketInfo>> {
    list(nr::SOCKET_LIST)
}

/// The DNS servers of the interfaces that are up.
pub(crate) fn dns_servers() -> Result<Vec<[u8; 4]>> {
    let mut out = Vec::new();
    for card in netif_list()? {
        if card.flags & net::NETIF_UP == 0 {
            continue;
        }
        for server in card.dns {
            if server != [0; 4] && !out.contains(&server) {
                out.push(server);
            }
        }
    }
    Ok(out)
}

// System information

pub(crate) fn getrandom(buf: &mut [u8]) -> Result<()> {
    for chunk in buf.chunks_mut(256) {
        let mut done = 0;
        while done < chunk.len() {
            match fill_bytes(&mut chunk[done..]) {
                // The call says nothing about a count, so zero means success.
                Ok(0) => break,
                Ok(n) => done += n,
                Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

fn fill_bytes(buf: &mut [u8]) -> Result<usize> {
    // SAFETY: the buffer is writable for its length.
    unsafe {
        syscall(
            nr::GETRANDOM,
            [buf.as_mut_ptr() as usize, buf.len(), 0, 0, 0],
        )
    }
}

pub(crate) fn sysinfo() -> Result<SysInfo> {
    let mut out = SysInfo::default();
    // SAFETY: the kernel writes one struct.
    unsafe { syscall(nr::SYSINFO, [mut_ptr(&mut out), 0, 0, 0, 0]) }?;
    Ok(out)
}

pub(crate) fn proc_list() -> Result<Vec<ProcInfo>> {
    list(nr::PROC_LIST)
}

pub(crate) fn klog_read(buf: &mut [u8], offset: u64) -> Result<usize> {
    // SAFETY: the buffer is writable for its length.
    let n = unsafe {
        syscall(
            nr::KLOG_READ,
            [buf.as_mut_ptr() as usize, buf.len(), offset as usize, 0, 0],
        )
    }?;
    Ok(n.min(buf.len()))
}

pub(crate) fn power(mode: usize) -> Result<()> {
    plain(nr::POWER, mode, 0, 0).map(drop)
}

pub(crate) fn uname() -> Result<Utsname> {
    let mut out = Utsname {
        sysname: [0; 32],
        hostname: [0; 64],
        release: [0; 32],
        version: [0; 64],
        machine: [0; 32],
    };
    // SAFETY: the kernel writes one struct.
    unsafe { syscall(nr::UNAME, [mut_ptr(&mut out), 0, 0, 0, 0]) }?;
    Ok(out)
}

pub(crate) fn sethostname(name: &str) -> Result<()> {
    path_call(nr::SETHOSTNAME, name, 0, 0, 0).map(drop)
}

// Shared memory

/// A mapped shared memory object.
pub(crate) struct Mapping {
    pub ptr: *mut u8,
    pub len: usize,
}

fn shm_map(id: u64) -> Result<Mapping> {
    let mut len = 0usize;
    // SAFETY: the kernel writes one length.
    let address = unsafe { syscall(nr::SHM_MAP, [id as usize, mut_ptr(&mut len), 0, 0, 0]) }?;
    Ok(Mapping {
        ptr: address as *mut u8,
        len,
    })
}

pub(crate) fn shm_create(len: usize) -> Result<(u64, Mapping)> {
    let mut id = 0u64;
    // SAFETY: the kernel writes one id.
    unsafe { syscall(nr::SHM_CREATE, [len, mut_ptr(&mut id), 0, 0, 0]) }?;
    match shm_map(id) {
        Ok(m) => Ok((id, m)),
        Err(e) => {
            shm_close(id);
            Err(e)
        }
    }
}

pub(crate) fn shm_open(id: u64) -> Result<Mapping> {
    shm_map(id)
}

/// The creator's reference goes away. Existing mappings stay usable.
pub(crate) fn shm_close(id: u64) {
    let _ = plain(nr::SHM_CLOSE, id as usize, 0, 0);
}

// Display

pub(crate) fn fb_info() -> Result<FbInfo> {
    let mut out = FbInfo::default();
    // SAFETY: the kernel writes one struct.
    unsafe { syscall(nr::FB_INFO, [mut_ptr(&mut out), 0, 0, 0, 0]) }?;
    Ok(out)
}

pub(crate) fn fb_map() -> Result<*mut u8> {
    plain(nr::FB_MAP, 0, 0, 0).map(|a| a as *mut u8)
}

pub(crate) fn fb_setmode(width: u32, height: u32) -> Result<FbInfo> {
    let mut out = FbInfo::default();
    // SAFETY: the kernel writes one struct.
    unsafe {
        syscall(
            nr::FB_SETMODE,
            [width as usize, height as usize, mut_ptr(&mut out), 0, 0],
        )
    }?;
    Ok(out)
}

pub(crate) fn fb_flush(areas: &[Rect]) -> Result<()> {
    // SAFETY: the list is readable and the count is its length.
    unsafe {
        syscall(
            nr::FB_FLUSH,
            [areas.as_ptr() as usize, areas.len(), 0, 0, 0],
        )
    }
    .map(drop)
}

/// The path of the input device.
pub(crate) fn input_path() -> Result<&'static str> {
    Ok("/dev/input")
}

// `InputEvent` is read and written as bytes, so it must have no padding.
const _: () = assert!(size_of::<InputEvent>() == 16);
const _: () = assert!(size_of::<SockAddr>() == 64);
