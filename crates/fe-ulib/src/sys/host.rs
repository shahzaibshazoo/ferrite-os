//! The laptop back end: the same operations as `ferrite.rs`, done by the Linux
//! underneath. The functions mirror the Ferrite system calls, so everything
//! above this file behaves the same on both.
//!
//! What would change the laptop as a whole (power, clock, host name, mounts,
//! network settings) is refused.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use std::ffi::{CStr, CString};

use fe_abi::fs::{FileType, PollFd, Stat, StatFs, open as oflags};
use fe_abi::net::{self, NetConfig, NetIf, SockAddr, SocketInfo, TcpState};
use fe_abi::process::{self, FdMap, ProcInfo, ProcState, WaitStatus};
use fe_abi::sys::{FbInfo, Rect, SysInfo, Utsname, set_text};
use fe_abi::tty::{self, Termios, WinSize};
use fe_abi::{Errno, Result};

use crate::process::SpawnSpec;

/// The errno of the last failed C library call.
fn last_error() -> Errno {
    let raw = std::io::Error::last_os_error().raw_os_error();
    Errno::from_raw(raw.unwrap_or(Errno::EIO as i32))
}

fn io_error(e: std::io::Error) -> Errno {
    Errno::from_raw(e.raw_os_error().unwrap_or(Errno::EIO as i32))
}

/// Turn the usual "-1 means failure" result into a `Result`.
fn check(r: i32) -> Result<i32> {
    if r == -1 { Err(last_error()) } else { Ok(r) }
}

fn check_size(r: isize) -> Result<usize> {
    if r < 0 {
        Err(last_error())
    } else {
        Ok(r as usize)
    }
}

fn cstr(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Errno::EINVAL)
}

// Program start and end

/// What Rust's runtime would have set up if our `main` had not replaced it.
pub(crate) fn prepare_runtime() {
    // SAFETY: ignoring a signal installs no handler code.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
}

pub(crate) fn at_exit(hook: extern "C" fn()) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: the hook is a plain function that lives as long as the program.
        unsafe { libc::atexit(hook) };
    });
}

/// Leave at once, without running any exit handler.
pub(crate) fn exit_now(code: i32) -> ! {
    // SAFETY: `_exit` only ends the process.
    unsafe { libc::_exit(code) }
}

pub(crate) fn exit(code: i32) -> ! {
    std::process::exit(code)
}

pub(crate) fn args() -> Vec<String> {
    std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

pub(crate) fn initial_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

// Files

fn open_flags(flags: u32) -> i32 {
    let mut out = match flags & (oflags::READ | oflags::WRITE) {
        x if x == oflags::READ | oflags::WRITE => libc::O_RDWR,
        x if x == oflags::WRITE => libc::O_WRONLY,
        _ => libc::O_RDONLY,
    };
    for (ours, theirs) in [
        (oflags::APPEND, libc::O_APPEND),
        (oflags::CREATE, libc::O_CREAT),
        (oflags::EXCL, libc::O_EXCL),
        (oflags::TRUNC, libc::O_TRUNC),
        (oflags::DIRECTORY, libc::O_DIRECTORY),
        (oflags::NONBLOCK, libc::O_NONBLOCK),
        (oflags::NOFOLLOW, libc::O_NOFOLLOW),
    ] {
        if flags & ours != 0 {
            out |= theirs;
        }
    }
    // Descriptors only reach a child through the list given to `spawn`.
    out | libc::O_CLOEXEC | libc::O_NOCTTY
}

pub(crate) fn open(path: &str, flags: u32, mode: u32) -> Result<i32> {
    let path = cstr(path)?;
    // SAFETY: the path is NUL terminated and lives through the call.
    check(unsafe { libc::open(path.as_ptr(), open_flags(flags), mode as libc::c_uint) })
}

pub(crate) fn close(fd: i32) -> Result<()> {
    // SAFETY: closing a number cannot touch memory.
    check(unsafe { libc::close(fd) }).map(drop)
}

pub(crate) fn read(fd: i32, buf: &mut [u8]) -> Result<usize> {
    // SAFETY: the pointer and length describe `buf`.
    check_size(unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) })
}

pub(crate) fn write(fd: i32, buf: &[u8]) -> Result<usize> {
    // SAFETY: the pointer and length describe `buf`.
    check_size(unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) })
}

pub(crate) fn pread(fd: i32, buf: &mut [u8], offset: u64) -> Result<usize> {
    let offset = i64::try_from(offset).map_err(|_| Errno::EINVAL)?;
    // SAFETY: the pointer and length describe `buf`.
    check_size(unsafe { libc::pread(fd, buf.as_mut_ptr().cast(), buf.len(), offset) })
}

pub(crate) fn pwrite(fd: i32, buf: &[u8], offset: u64) -> Result<usize> {
    let offset = i64::try_from(offset).map_err(|_| Errno::EINVAL)?;
    // SAFETY: the pointer and length describe `buf`.
    check_size(unsafe { libc::pwrite(fd, buf.as_ptr().cast(), buf.len(), offset) })
}

pub(crate) fn lseek(fd: i32, offset: i64, whence: u32) -> Result<u64> {
    let whence = match whence {
        fe_abi::fs::SEEK_SET => libc::SEEK_SET,
        fe_abi::fs::SEEK_CUR => libc::SEEK_CUR,
        fe_abi::fs::SEEK_END => libc::SEEK_END,
        _ => return Err(Errno::EINVAL),
    };
    // SAFETY: no memory is involved.
    let r = unsafe { libc::lseek(fd, offset, whence) };
    if r == -1 {
        Err(last_error())
    } else {
        Ok(r as u64)
    }
}

fn kind_of(mode: u32) -> FileType {
    match mode & libc::S_IFMT {
        libc::S_IFDIR => FileType::Dir,
        libc::S_IFCHR => FileType::CharDev,
        libc::S_IFBLK => FileType::BlockDev,
        libc::S_IFIFO => FileType::Pipe,
        libc::S_IFSOCK => FileType::Socket,
        libc::S_IFLNK => FileType::Symlink,
        _ => FileType::File,
    }
}

fn convert_stat(s: &libc::stat) -> Stat {
    let ns = |sec: i64, nsec: i64| sec.saturating_mul(1_000_000_000).saturating_add(nsec);
    Stat {
        ino: s.st_ino,
        size: s.st_size as u64,
        allocated: (s.st_blocks as u64).saturating_mul(512),
        atime: ns(s.st_atime, s.st_atime_nsec),
        mtime: ns(s.st_mtime, s.st_mtime_nsec),
        ctime: ns(s.st_ctime, s.st_ctime_nsec),
        mode: s.st_mode & 0o7777,
        nlink: s.st_nlink as u32,
        uid: s.st_uid,
        gid: s.st_gid,
        dev: s.st_dev as u32,
        kind: kind_of(s.st_mode),
        _pad: [0; 3],
    }
}

pub(crate) fn stat(path: &str, follow: bool) -> Result<Stat> {
    let path = cstr(path)?;
    // SAFETY: all zero is a valid value of the plain C struct.
    let mut out: libc::stat = unsafe { core::mem::zeroed() };
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    // SAFETY: the path is NUL terminated and `out` is writable.
    check(unsafe { libc::fstatat(libc::AT_FDCWD, path.as_ptr(), &mut out, flags) })?;
    Ok(convert_stat(&out))
}

pub(crate) fn fstat(fd: i32) -> Result<Stat> {
    // SAFETY: all zero is a valid value of the plain C struct.
    let mut out: libc::stat = unsafe { core::mem::zeroed() };
    // SAFETY: `out` is writable.
    check(unsafe { libc::fstat(fd, &mut out) })?;
    Ok(convert_stat(&out))
}

/// An open directory being listed.
pub(crate) struct Dir(std::fs::ReadDir);

/// One entry: inode, kind if known, name. "." and ".." are never returned.
pub(crate) type DirItem = (u64, Option<FileType>, String);

pub(crate) fn open_dir(path: &str) -> Result<Dir> {
    std::fs::read_dir(path).map(Dir).map_err(io_error)
}

impl Dir {
    pub(crate) fn next_entry(&mut self) -> Option<Result<DirItem>> {
        use std::os::unix::fs::{DirEntryExt, FileTypeExt};
        let entry = match self.0.next()? {
            Ok(e) => e,
            Err(e) => return Some(Err(io_error(e))),
        };
        // Ferrite names are UTF-8. A name that is not cannot be passed on,
        // and a changed name would point at another file.
        let Ok(name) = entry.file_name().into_string() else {
            return Some(Err(Errno::EINVAL));
        };
        let kind = entry.file_type().ok().map(|t| {
            if t.is_dir() {
                FileType::Dir
            } else if t.is_symlink() {
                FileType::Symlink
            } else if t.is_char_device() {
                FileType::CharDev
            } else if t.is_block_device() {
                FileType::BlockDev
            } else if t.is_fifo() {
                FileType::Pipe
            } else if t.is_socket() {
                FileType::Socket
            } else {
                FileType::File
            }
        });
        Some(Ok((entry.ino(), kind, name)))
    }
}

pub(crate) fn mkdir(path: &str, mode: u32) -> Result<()> {
    let path = cstr(path)?;
    // SAFETY: NUL terminated path.
    check(unsafe { libc::mkdir(path.as_ptr(), mode) }).map(drop)
}

pub(crate) fn unlink(path: &str) -> Result<()> {
    let path = cstr(path)?;
    // SAFETY: NUL terminated path.
    check(unsafe { libc::unlink(path.as_ptr()) }).map(drop)
}

pub(crate) fn rmdir(path: &str) -> Result<()> {
    let path = cstr(path)?;
    // SAFETY: NUL terminated path.
    check(unsafe { libc::rmdir(path.as_ptr()) }).map(drop)
}

pub(crate) fn rename(from: &str, to: &str) -> Result<()> {
    let (from, to) = (cstr(from)?, cstr(to)?);
    // SAFETY: NUL terminated paths.
    check(unsafe { libc::rename(from.as_ptr(), to.as_ptr()) }).map(drop)
}

pub(crate) fn ftruncate(fd: i32, size: u64) -> Result<()> {
    let size = i64::try_from(size).map_err(|_| Errno::EFBIG)?;
    // SAFETY: no memory is involved.
    check(unsafe { libc::ftruncate(fd, size) }).map(drop)
}

pub(crate) fn chmod(path: &str, mode: u32) -> Result<()> {
    let path = cstr(path)?;
    // SAFETY: NUL terminated path.
    check(unsafe { libc::chmod(path.as_ptr(), mode) }).map(drop)
}

pub(crate) fn chown(path: &str, uid: u32, gid: u32) -> Result<()> {
    let path = cstr(path)?;
    // SAFETY: NUL terminated path. An id of u32::MAX keeps the value.
    check(unsafe { libc::chown(path.as_ptr(), uid, gid) }).map(drop)
}

pub(crate) fn symlink(target: &str, link: &str) -> Result<()> {
    let (target, link) = (cstr(target)?, cstr(link)?);
    // SAFETY: NUL terminated paths.
    check(unsafe { libc::symlink(target.as_ptr(), link.as_ptr()) }).map(drop)
}

pub(crate) fn readlink(path: &str) -> Result<String> {
    std::fs::read_link(path)
        .map_err(io_error)?
        .into_os_string()
        .into_string()
        .map_err(|_| Errno::EINVAL)
}

pub(crate) fn link(from: &str, to: &str) -> Result<()> {
    let (from, to) = (cstr(from)?, cstr(to)?);
    // SAFETY: NUL terminated paths.
    check(unsafe { libc::link(from.as_ptr(), to.as_ptr()) }).map(drop)
}

pub(crate) fn utimens(path: &str, atime_ns: i64, mtime_ns: i64) -> Result<()> {
    let path = cstr(path)?;
    let spec = |ns: i64| libc::timespec {
        tv_sec: ns.div_euclid(1_000_000_000),
        tv_nsec: ns.rem_euclid(1_000_000_000),
    };
    let times = [spec(atime_ns), spec(mtime_ns)];
    // SAFETY: NUL terminated path and an array of two times.
    check(unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) }).map(drop)
}

pub(crate) fn fsync(fd: i32) -> Result<()> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::fsync(fd) }).map(drop)
}

pub(crate) fn sync() -> Result<()> {
    // SAFETY: no memory is involved.
    unsafe { libc::sync() };
    Ok(())
}

pub(crate) fn statfs(path: &str) -> Result<StatFs> {
    let path = cstr(path)?;
    // SAFETY: all zero is a valid value of the plain C struct.
    let mut out: libc::statfs = unsafe { core::mem::zeroed() };
    // SAFETY: NUL terminated path and writable struct.
    check(unsafe { libc::statfs(path.as_ptr(), &mut out) })?;
    // Only the POSIX call says whether the file system is read-only.
    // SAFETY: all zero is a valid value of the plain C struct.
    let mut posix: libc::statvfs = unsafe { core::mem::zeroed() };
    // SAFETY: as above.
    check(unsafe { libc::statvfs(path.as_ptr(), &mut posix) })?;
    let block = out.f_bsize as u64;
    let kind: &str = match out.f_type {
        0xEF53 => "ext2",
        0x4d44 => "fat",
        0x0102_1994 => "tmpfs",
        0x9fa0 => "proc",
        _ => "other",
    };
    let mut fs_type = [0; 16];
    set_text(&mut fs_type, kind);
    Ok(StatFs {
        total_bytes: out.f_blocks.saturating_mul(block),
        free_bytes: out.f_bavail.saturating_mul(block),
        total_inodes: out.f_files,
        free_inodes: out.f_ffree,
        block_size: block as u32,
        flags: u32::from(posix.f_flag & libc::ST_RDONLY != 0),
        fs_type,
    })
}

pub(crate) fn dup(fd: i32) -> Result<i32> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) })
}

pub(crate) fn dup2(old: i32, new: i32) -> Result<()> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::dup2(old, new) }).map(drop)
}

pub(crate) fn pipe(flags: u32) -> Result<(i32, i32)> {
    let mut fds = [0i32; 2];
    let mut theirs = libc::O_CLOEXEC;
    if flags & oflags::NONBLOCK != 0 {
        theirs |= libc::O_NONBLOCK;
    }
    // SAFETY: `fds` holds two integers.
    check(unsafe { libc::pipe2(fds.as_mut_ptr(), theirs) })?;
    Ok((fds[0], fds[1]))
}

/// Change NONBLOCK and CLOEXEC and return how they are now.
pub(crate) fn fdflags(fd: i32, set: u32, clear: u32) -> Result<u32> {
    // SAFETY: these fcntl calls pass integers only.
    unsafe {
        let mut status = check(libc::fcntl(fd, libc::F_GETFL))?;
        let mut descriptor = check(libc::fcntl(fd, libc::F_GETFD))?;
        if (set | clear) & oflags::NONBLOCK != 0 {
            if set & oflags::NONBLOCK != 0 {
                status |= libc::O_NONBLOCK;
            } else {
                status &= !libc::O_NONBLOCK;
            }
            check(libc::fcntl(fd, libc::F_SETFL, status))?;
        }
        if (set | clear) & oflags::CLOEXEC != 0 {
            if set & oflags::CLOEXEC != 0 {
                descriptor |= libc::FD_CLOEXEC;
            } else {
                descriptor &= !libc::FD_CLOEXEC;
            }
            check(libc::fcntl(fd, libc::F_SETFD, descriptor))?;
        }
        let mut now = 0;
        if status & libc::O_NONBLOCK != 0 {
            now |= oflags::NONBLOCK;
        }
        if descriptor & libc::FD_CLOEXEC != 0 {
            now |= oflags::CLOEXEC;
        }
        Ok(now)
    }
}

pub(crate) fn chdir(path: &str) -> Result<()> {
    let path = cstr(path)?;
    // SAFETY: NUL terminated path.
    check(unsafe { libc::chdir(path.as_ptr()) }).map(drop)
}

pub(crate) fn getcwd() -> Result<String> {
    std::env::current_dir()
        .map_err(io_error)?
        .into_os_string()
        .into_string()
        .map_err(|_| Errno::EINVAL)
}

pub(crate) fn poll(fds: &mut [PollFd], timeout_ns: u64) -> Result<usize> {
    // The bit values of the Ferrite flags are those of Linux, and so is the layout.
    const {
        assert!(size_of::<PollFd>() == size_of::<libc::pollfd>());
        assert!(fe_abi::fs::POLLIN as i16 == libc::POLLIN);
        assert!(fe_abi::fs::POLLOUT as i16 == libc::POLLOUT);
        assert!(fe_abi::fs::POLLHUP as i16 == libc::POLLHUP);
        assert!(fe_abi::fs::POLLERR as i16 == libc::POLLERR);
        assert!(fe_abi::fs::POLLNVAL as i16 == libc::POLLNVAL);
    }
    let timeout = libc::timespec {
        tv_sec: (timeout_ns / 1_000_000_000) as i64,
        tv_nsec: (timeout_ns % 1_000_000_000) as i64,
    };
    let timeout = if timeout_ns == u64::MAX {
        core::ptr::null()
    } else {
        &timeout as *const libc::timespec
    };
    // SAFETY: the two structs have the same layout, checked above, and the
    // length is that of the slice.
    let n = check(unsafe {
        libc::ppoll(
            fds.as_mut_ptr().cast(),
            fds.len() as libc::nfds_t,
            timeout,
            core::ptr::null(),
        )
    })?;
    Ok(n as usize)
}

pub(crate) fn mount(_source: &str, _target: &str, _fs_type: &str, _flags: u32) -> Result<()> {
    Err(Errno::EPERM)
}

pub(crate) fn umount(_target: &str) -> Result<()> {
    Err(Errno::EPERM)
}

// Terminals

pub(crate) fn openpty() -> Result<(i32, i32)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: the two integers are writable, the rest may be null.
    check(unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            core::ptr::null_mut(),
            core::ptr::null(),
            core::ptr::null(),
        )
    })?;
    for fd in [master, slave] {
        fdflags(fd, oflags::CLOEXEC, 0)?;
    }
    Ok((master, slave))
}

/// The complete terminal settings, to restore them exactly.
#[derive(Clone, Copy)]
pub(crate) struct SavedMode(libc::termios);

pub(crate) fn save_mode(fd: i32) -> Result<SavedMode> {
    // SAFETY: all zero is a valid value of the plain C struct.
    let mut t: libc::termios = unsafe { core::mem::zeroed() };
    // SAFETY: `t` is writable.
    check(unsafe { libc::tcgetattr(fd, &mut t) })?;
    Ok(SavedMode(t))
}

pub(crate) fn restore_mode(fd: i32, mode: &SavedMode) -> Result<()> {
    // SAFETY: the struct came from `tcgetattr`.
    check(unsafe { libc::tcsetattr(fd, libc::TCSADRAIN, &mode.0) }).map(drop)
}

const CC_MAP: [(usize, usize); 9] = [
    (tty::VINTR, libc::VINTR),
    (tty::VQUIT, libc::VQUIT),
    (tty::VERASE, libc::VERASE),
    (tty::VKILL, libc::VKILL),
    (tty::VEOF, libc::VEOF),
    (tty::VSUSP, libc::VSUSP),
    (tty::VWERASE, libc::VWERASE),
    (tty::VMIN, libc::VMIN),
    (tty::VTIME, libc::VTIME),
];

pub(crate) fn get_termios(fd: i32) -> Result<Termios> {
    let t = save_mode(fd)?.0;
    let pick = |value: u32, theirs: u32, ours: u32| if value & theirs != 0 { ours } else { 0 };
    let mut cc = [0; 12];
    for (ours, theirs) in CC_MAP {
        cc[ours] = t.c_cc[theirs];
    }
    Ok(Termios {
        iflag: pick(t.c_iflag, libc::ICRNL, tty::ICRNL) | pick(t.c_iflag, libc::IXON, tty::IXON),
        oflag: pick(t.c_oflag, libc::ONLCR, tty::ONLCR),
        lflag: pick(t.c_lflag, libc::ICANON, tty::ICANON)
            | pick(t.c_lflag, libc::ECHO, tty::ECHO)
            | pick(t.c_lflag, libc::ISIG, tty::ISIG)
            | pick(t.c_lflag, libc::ECHOCTL, tty::ECHOCTL),
        cc,
    })
}

pub(crate) fn set_termios(fd: i32, new: &Termios) -> Result<()> {
    let mut t = save_mode(fd)?.0;
    let put = |field: &mut u32, on: bool, bit: u32| {
        if on {
            *field |= bit;
        } else {
            *field &= !bit;
        }
    };
    put(&mut t.c_iflag, new.iflag & tty::ICRNL != 0, libc::ICRNL);
    put(&mut t.c_iflag, new.iflag & tty::IXON != 0, libc::IXON);
    put(&mut t.c_oflag, new.oflag & tty::ONLCR != 0, libc::ONLCR);
    if new.oflag & tty::ONLCR != 0 {
        t.c_oflag |= libc::OPOST;
    }
    put(&mut t.c_lflag, new.lflag & tty::ICANON != 0, libc::ICANON);
    // Line editing extensions of Linux belong to the line mode.
    put(&mut t.c_lflag, new.lflag & tty::ICANON != 0, libc::IEXTEN);
    put(&mut t.c_lflag, new.lflag & tty::ECHO != 0, libc::ECHO);
    put(&mut t.c_lflag, new.lflag & tty::ISIG != 0, libc::ISIG);
    put(&mut t.c_lflag, new.lflag & tty::ECHOCTL != 0, libc::ECHOCTL);
    if new.iflag == 0 {
        t.c_iflag &= !(libc::INLCR | libc::IGNCR | libc::ISTRIP | libc::BRKINT);
    }
    for (ours, theirs) in CC_MAP {
        t.c_cc[theirs] = new.cc[ours];
    }
    restore_mode(fd, &SavedMode(t))
}

pub(crate) fn get_winsize(fd: i32) -> Result<WinSize> {
    let mut size = WinSize::default();
    // SAFETY: `WinSize` has the layout of the C struct winsize.
    check(unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) })?;
    Ok(size)
}

pub(crate) fn set_winsize(fd: i32, size: &WinSize) -> Result<()> {
    // SAFETY: `WinSize` has the layout of the C struct winsize.
    check(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, size) }).map(drop)
}

pub(crate) fn get_foreground(fd: i32) -> Result<i32> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::tcgetpgrp(fd) })
}

pub(crate) fn set_foreground(fd: i32, pgid: i32) -> Result<()> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::tcsetpgrp(fd, pgid) }).map(drop)
}

pub(crate) fn bytes_ready(fd: i32) -> Result<usize> {
    let mut n: libc::c_int = 0;
    // SAFETY: FIONREAD writes one int.
    check(unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) })?;
    Ok(n.max(0) as usize)
}

pub(crate) fn pts_number(fd: i32) -> Result<u32> {
    let mut n: libc::c_uint = 0;
    // SAFETY: TIOCGPTN writes one unsigned int.
    check(unsafe { libc::ioctl(fd, libc::TIOCGPTN, &mut n) })?;
    Ok(n)
}

// Processes

/// Only functions that are safe between `fork` and `execve` may be used here:
/// no allocation and no locks. Returns the errno that stopped the start.
///
/// # Safety
/// Must only run in the child of a `fork`, with every pointer prepared before it.
unsafe fn start_child(
    spec: &SpawnSpec<'_>,
    path: &CStr,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
    cwd: Option<&CStr>,
    scratch: &mut [i32],
    top: i32,
) -> i32 {
    // SAFETY: plain system calls on integers and on the prepared strings.
    unsafe {
        let errno = || *libc::__errno_location();
        // Park every source above every destination, so that no `dup2` can
        // overwrite a descriptor that is still needed.
        for (slot, map) in scratch.iter_mut().zip(spec.fds) {
            *slot = libc::fcntl(map.parent, libc::F_DUPFD_CLOEXEC, top);
            if *slot == -1 {
                return errno();
            }
        }
        // Whatever is not listed is not inherited.
        for fd in 0..3 {
            libc::close(fd);
        }
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        );
        for (slot, map) in scratch.iter().zip(spec.fds) {
            if libc::dup2(*slot, map.child) == -1 {
                return errno();
            }
        }

        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        let mut empty: libc::sigset_t = core::mem::zeroed();
        libc::sigemptyset(&mut empty);
        libc::sigprocmask(libc::SIG_SETMASK, &empty, core::ptr::null_mut());

        if spec.flags & process::SPAWN_NEW_SESSION != 0 {
            if libc::setsid() == -1 {
                return errno();
            }
        } else if spec.flags & process::SPAWN_NEW_PGROUP != 0 {
            if libc::setpgid(0, 0) == -1 {
                return errno();
            }
        } else if spec.pgid != 0 && libc::setpgid(0, spec.pgid) == -1 {
            return errno();
        }
        if spec.ctty >= 0 && libc::ioctl(spec.ctty, libc::TIOCSCTTY, 0) == -1 {
            return errno();
        }
        if spec.flags & process::SPAWN_FOREGROUND != 0 {
            // Taking the terminal from the background would stop us.
            libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            for fd in 0..3 {
                if libc::isatty(fd) == 1 {
                    libc::tcsetpgrp(fd, libc::getpgrp());
                    break;
                }
            }
            libc::signal(libc::SIGTTOU, libc::SIG_DFL);
        }
        if spec.gid != process::KEEP_ID {
            let gr = if spec.groups.is_empty() {
                libc::setgroups(0, core::ptr::null())
            } else {
                libc::setgroups(spec.groups.len() as _, spec.groups.as_ptr())
            };
            if gr == -1 || libc::setgid(spec.gid) == -1 {
                return errno();
            }
        }
        if spec.uid != process::KEEP_ID && libc::setuid(spec.uid) == -1 {
            return errno();
        }
        if let Some(cwd) = cwd
            && libc::chdir(cwd.as_ptr()) == -1
        {
            return errno();
        }
        libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
        errno()
    }
}

pub(crate) fn spawn(spec: &SpawnSpec<'_>) -> Result<i32> {
    // Ferrite takes a relative program path from the caller's directory, but
    // the child changes directory before it runs the program.
    let path = if spec.path.starts_with('/') || spec.cwd.is_empty() {
        cstr(spec.path)?
    } else {
        cstr(&crate::path::join(&getcwd()?, spec.path))?
    };
    let argv: Vec<CString> = spec.argv.iter().map(|s| cstr(s)).collect::<Result<_>>()?;
    let envp: Vec<CString> = spec.env.iter().map(|s| cstr(s)).collect::<Result<_>>()?;
    let pointers = |v: &[CString]| {
        v.iter()
            .map(|s| s.as_ptr())
            .chain([core::ptr::null()])
            .collect::<Vec<_>>()
    };
    let (argv_p, envp_p) = (pointers(&argv), pointers(&envp));
    let cwd = if spec.cwd.is_empty() {
        None
    } else {
        Some(cstr(spec.cwd)?)
    };
    let mut top = 3;
    for &FdMap { child, .. } in spec.fds {
        if !(0..=65535).contains(&child) {
            return Err(Errno::EBADF);
        }
        top = top.max(child + 1);
    }
    let mut scratch = alloc::vec![-1; spec.fds.len()];

    // The child reports a failed start through this pipe. A successful
    // `execve` closes it without a word.
    let (read_end, write_end) = pipe(0)?;
    // SAFETY: no memory is involved.
    let report = check(unsafe { libc::fcntl(write_end, libc::F_DUPFD_CLOEXEC, top) });
    let _ = close(write_end);
    let report = match report {
        Ok(fd) => fd,
        Err(e) => {
            let _ = close(read_end);
            return Err(e);
        }
    };

    // SAFETY: the child only calls async signal safe functions and then
    // executes or exits.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: this is the child, and everything was prepared above.
        unsafe {
            let error = start_child(
                spec,
                &path,
                &argv_p,
                &envp_p,
                cwd.as_deref(),
                &mut scratch,
                top,
            );
            let bytes = error.to_ne_bytes();
            libc::write(report, bytes.as_ptr().cast(), bytes.len());
            libc::_exit(127);
        }
    }
    let forked = check(pid);
    let _ = close(report);
    let mut bytes = [0u8; 4];
    let answer = loop {
        match read(read_end, &mut bytes) {
            Err(Errno::EINTR) => continue,
            other => break other,
        }
    };
    let _ = close(read_end);
    let pid = forked?;
    match answer {
        Ok(0) => Ok(pid),
        other => {
            // The child is on its way out. Collect it so it leaves no zombie.
            while waitpid(pid, 0) == Err(Errno::EINTR) {}
            match other {
                Ok(4) => Err(Errno::from_raw(i32::from_ne_bytes(bytes))),
                _ => Err(Errno::EIO),
            }
        }
    }
}

pub(crate) fn waitpid(pid: i32, flags: u32) -> Result<Option<(i32, WaitStatus)>> {
    let mut theirs = 0;
    if flags & process::WNOHANG != 0 {
        theirs |= libc::WNOHANG;
    }
    if flags & process::WUNTRACED != 0 {
        theirs |= libc::WUNTRACED | libc::WCONTINUED;
    }
    let mut status = 0;
    // SAFETY: `status` is writable.
    let got = check(unsafe { libc::waitpid(pid, &mut status, theirs) })?;
    if got == 0 {
        return Ok(None);
    }
    let status = if libc::WIFEXITED(status) {
        WaitStatus::Exited(libc::WEXITSTATUS(status) as u8)
    } else if libc::WIFSIGNALED(status) {
        WaitStatus::Killed(libc::WTERMSIG(status))
    } else if libc::WIFSTOPPED(status) {
        WaitStatus::Stopped(libc::WSTOPSIG(status))
    } else {
        WaitStatus::Continued
    };
    Ok(Some((got, status)))
}

pub(crate) fn kill(pid: i32, signal: i32) -> Result<()> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::kill(pid, signal) }).map(drop)
}

pub(crate) fn getpid() -> i32 {
    // SAFETY: cannot fail.
    unsafe { libc::getpid() }
}

pub(crate) fn getppid() -> i32 {
    // SAFETY: cannot fail.
    unsafe { libc::getppid() }
}

pub(crate) fn setpgid(pid: i32, pgid: i32) -> Result<()> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::setpgid(pid, pgid) }).map(drop)
}

pub(crate) fn getpgid(pid: i32) -> Result<i32> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::getpgid(pid) })
}

pub(crate) fn setsid() -> Result<i32> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::setsid() })
}

pub(crate) fn getuid() -> (u32, u32) {
    // SAFETY: cannot fail.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

pub(crate) fn getruid() -> (u32, u32) {
    // SAFETY: cannot fail.
    unsafe { (libc::getuid(), libc::getgid()) }
}

pub(crate) fn set_groups(groups: &[u32]) -> Result<()> {
    let p = if groups.is_empty() {
        core::ptr::null()
    } else {
        groups.as_ptr()
    };
    // SAFETY: pointer is valid for `groups.len()` elements or null when empty.
    unsafe { check(libc::setgroups(groups.len() as _, p)) }.map(drop)
}

pub(crate) fn setuid(uid: u32, gid: u32) -> Result<()> {
    // The group first, while there is still the right to change it.
    // SAFETY: no memory is involved.
    unsafe {
        if gid != process::KEEP_ID {
            check(libc::setgid(gid))?;
        }
        if uid != process::KEEP_ID {
            check(libc::setuid(uid))?;
        }
    }
    Ok(())
}

pub(crate) fn set_priority(pid: i32, nice: i32) -> Result<()> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice) }).map(drop)
}

pub(crate) fn set_sched(_tid: i32, class: u32, budget_us: u32, period_us: u32) -> Result<()> {
    match class {
        fe_abi::process::SCHED_FAIR => Ok(()),
        fe_abi::process::SCHED_REALTIME => {
            if !(fe_abi::process::RT_MIN_BUDGET_US..=fe_abi::process::RT_MAX_BUDGET_US)
                .contains(&budget_us)
                || !(fe_abi::process::RT_MIN_PERIOD_US..=fe_abi::process::RT_MAX_PERIOD_US)
                    .contains(&period_us)
                || u64::from(budget_us) * 100
                    > u64::from(period_us) * u64::from(fe_abi::process::RT_MAX_BANDWIDTH_PCT)
            {
                return Err(fe_abi::Errno::EINVAL);
            }
            Ok(())
        }
        _ => Err(fe_abi::Errno::EINVAL),
    }
}

pub(crate) fn ioctl_raw(_fd: i32, _request: usize, _arg: usize) -> Result<usize> {
    Err(fe_abi::Errno::ENOSYS)
}

// Threads

pub(crate) fn spawn_thread(
    main: Box<dyn FnOnce() + Send + 'static>,
    stack: usize,
    name: Option<&str>,
) -> Result<()> {
    let mut builder = std::thread::Builder::new().stack_size(stack);
    if let Some(name) = name {
        builder = builder.name(name.into());
    }
    builder.spawn(main).map(drop).map_err(io_error)
}

/// A number above 0 that tells the threads of this program apart.
pub(crate) fn thread_token() -> usize {
    std::thread_local! {
        static TID: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    }
    // The number is asked for on every lock of standard output, so keep it.
    TID.with(|cached| {
        if cached.get() == 0 {
            // SAFETY: cannot fail.
            cached.set(unsafe { libc::syscall(libc::SYS_gettid) } as usize);
        }
        cached.get()
    })
}

pub(crate) fn yield_now() {
    // SAFETY: cannot fail.
    unsafe { libc::sched_yield() };
}

pub(crate) fn parallelism() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

pub(crate) fn sleep_ns(ns: u64) -> Result<()> {
    let time = libc::timespec {
        tv_sec: (ns / 1_000_000_000) as i64,
        tv_nsec: (ns % 1_000_000_000) as i64,
    };
    // SAFETY: a valid time and no remainder wanted.
    check(unsafe { libc::nanosleep(&time, core::ptr::null_mut()) }).map(drop)
}

/// Sleep while the word holds `value`. May return early for no reason.
pub(crate) fn futex_wait(word: &AtomicU32, value: u32, timeout_ns: u64) {
    let time = libc::timespec {
        tv_sec: (timeout_ns / 1_000_000_000) as i64,
        tv_nsec: (timeout_ns % 1_000_000_000) as i64,
    };
    let time = if timeout_ns == u64::MAX {
        core::ptr::null()
    } else {
        &time as *const libc::timespec
    };
    // SAFETY: the word is valid for the whole call. Errors (value changed,
    // timeout, signal) all mean the caller should look again.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
            value,
            time,
        )
    };
}

pub(crate) fn futex_wake(word: &AtomicU32, count: u32) {
    // SAFETY: the address identifies the waiters, nothing is read or written.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
            count.min(i32::MAX as u32),
        )
    };
}

// Signals

static PENDING: AtomicU32 = AtomicU32::new(0);

extern "C" fn note_signal(signal: libc::c_int) {
    if (1..process::NSIG).contains(&signal) {
        PENDING.fetch_or(1 << signal, Ordering::SeqCst);
    }
}

/// Set the disposition and return the previous one.
pub(crate) fn sigaction(signal: i32, disposition: usize) -> Result<usize> {
    if !(1..process::NSIG).contains(&signal) {
        return Err(Errno::EINVAL);
    }
    // SAFETY: all zero is a valid value of the plain C struct.
    let mut new: libc::sigaction = unsafe { core::mem::zeroed() };
    // SAFETY: as above.
    let mut old: libc::sigaction = unsafe { core::mem::zeroed() };
    let handler: extern "C" fn(libc::c_int) = note_signal;
    new.sa_sigaction = match disposition {
        process::SIG_DEFAULT => libc::SIG_DFL,
        process::SIG_IGNORE => libc::SIG_IGN,
        process::SIG_NOTIFY => handler as usize,
        _ => return Err(Errno::EINVAL),
    };
    // No SA_RESTART: a blocking call returns EINTR, as on Ferrite.
    // SAFETY: both structs are valid and the handler only touches an atomic.
    check(unsafe { libc::sigaction(signal, &new, &mut old) })?;
    Ok(match old.sa_sigaction {
        libc::SIG_DFL => process::SIG_DEFAULT,
        libc::SIG_IGN => process::SIG_IGNORE,
        _ => process::SIG_NOTIFY,
    })
}

/// The lowest pending signal, cleared by the call, or 0.
pub(crate) fn sigtake() -> i32 {
    let mut seen = PENDING.load(Ordering::SeqCst);
    loop {
        if seen == 0 {
            return 0;
        }
        let lowest = seen.trailing_zeros();
        match PENDING.compare_exchange(
            seen,
            seen & !(1 << lowest),
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => return lowest as i32,
            Err(now) => seen = now,
        }
    }
}

// Clocks

pub(crate) fn clock_get(clock: usize) -> Result<u64> {
    let id = match clock {
        fe_abi::sys::CLOCK_MONOTONIC => libc::CLOCK_MONOTONIC,
        fe_abi::sys::CLOCK_REALTIME => libc::CLOCK_REALTIME,
        fe_abi::sys::CLOCK_PROCESS => libc::CLOCK_PROCESS_CPUTIME_ID,
        _ => return Err(Errno::EINVAL),
    };
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is writable.
    check(unsafe { libc::clock_gettime(id, &mut time) })?;
    Ok((time.tv_sec.max(0) as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(time.tv_nsec as u64))
}

pub(crate) fn clock_set(_ns: u64) -> Result<()> {
    Err(Errno::EPERM)
}

// Sockets

const SUN_PATH_MAX: usize = 107;

/// Where local sockets live on the laptop. The directory is created on first
/// use and must be ours: /tmp is shared with other users.
fn runtime_dir() -> Result<String> {
    // Through `env`, so that a program that sets it agrees with its children.
    let dir = match crate::env::var("FERRITE_RUNTIME") {
        Ok(d) if !d.is_empty() => d,
        _ => alloc::format!("/tmp/ferrite-{}", getuid().0),
    };
    match mkdir(&dir, 0o700) {
        Ok(()) | Err(Errno::EEXIST) => {}
        Err(e) => return Err(e),
    }
    let found = stat(&dir, false)?;
    if found.kind != FileType::Dir || found.uid != getuid().0 {
        return Err(Errno::EACCES);
    }
    Ok(dir)
}

pub(crate) fn local_path(name: &str) -> Result<String> {
    let path = crate::path::join(&runtime_dir()?, name);
    if path.len() > SUN_PATH_MAX {
        return Err(Errno::ENAMETOOLONG);
    }
    Ok(path)
}

struct HostAddr {
    storage: libc::sockaddr_storage,
    len: libc::socklen_t,
}

impl HostAddr {
    fn empty() -> HostAddr {
        HostAddr {
            // SAFETY: all zero is a valid value of the plain C struct.
            storage: unsafe { core::mem::zeroed() },
            len: size_of::<libc::sockaddr_storage>() as libc::socklen_t,
        }
    }

    fn from_abi(addr: &SockAddr) -> Result<HostAddr> {
        let mut out = HostAddr::empty();
        match u32::from(addr.family) {
            net::AF_INET => {
                let sin = (&raw mut out.storage).cast::<libc::sockaddr_in>();
                // SAFETY: sockaddr_storage is large and aligned enough for any
                // socket address.
                unsafe {
                    (*sin).sin_family = libc::AF_INET as libc::sa_family_t;
                    (*sin).sin_port = addr.port.to_be();
                    (*sin).sin_addr.s_addr = u32::from_ne_bytes(addr.ip);
                }
                out.len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
            }
            net::AF_LOCAL => {
                let path = local_path(addr.local_name())?;
                let sun = (&raw mut out.storage).cast::<libc::sockaddr_un>();
                // SAFETY: as above, and `local_path` limits the length so that a
                // NUL byte remains from the zeroed storage.
                unsafe {
                    (*sun).sun_family = libc::AF_UNIX as libc::sa_family_t;
                    let target = (&raw mut (*sun).sun_path).cast::<u8>();
                    core::ptr::copy_nonoverlapping(path.as_ptr(), target, path.len());
                }
                out.len = size_of::<libc::sockaddr_un>() as libc::socklen_t;
            }
            _ => return Err(Errno::EAFNOSUPPORT),
        }
        Ok(out)
    }

    fn to_abi(&self) -> SockAddr {
        match i32::from(self.storage.ss_family) {
            libc::AF_INET => {
                // SAFETY: the family says which struct the storage holds.
                let sin = unsafe { &*(&raw const self.storage).cast::<libc::sockaddr_in>() };
                SockAddr::inet(
                    sin.sin_addr.s_addr.to_ne_bytes(),
                    u16::from_be(sin.sin_port),
                )
            }
            libc::AF_UNIX => {
                // SAFETY: as above.
                let sun = unsafe { &*(&raw const self.storage).cast::<libc::sockaddr_un>() };
                let path: Vec<u8> = sun
                    .sun_path
                    .iter()
                    .map(|&c| c as u8)
                    .take_while(|&c| c != 0)
                    .collect();
                let name = path.rsplit(|&c| c == b'/').next().unwrap_or(&[]);
                let mut out = SockAddr::inet([0; 4], 0);
                out.family = net::AF_LOCAL as u16;
                let n = name.len().min(out.name.len());
                out.name[..n].copy_from_slice(&name[..n]);
                out.name_len = n as u32;
                out
            }
            _ => SockAddr::default(),
        }
    }

    fn as_ptr(&self) -> *const libc::sockaddr {
        (&raw const self.storage).cast()
    }

    fn as_mut_ptr(&mut self) -> *mut libc::sockaddr {
        (&raw mut self.storage).cast()
    }
}

pub(crate) fn socket(family: u32, kind: u32) -> Result<i32> {
    let family = match family {
        net::AF_LOCAL => libc::AF_UNIX,
        net::AF_INET => libc::AF_INET,
        _ => return Err(Errno::EAFNOSUPPORT),
    };
    let (kind, protocol) = match kind {
        net::SOCK_STREAM => (libc::SOCK_STREAM, 0),
        net::SOCK_DGRAM => (libc::SOCK_DGRAM, 0),
        net::SOCK_PING => (libc::SOCK_DGRAM, libc::IPPROTO_ICMP),
        _ => return Err(Errno::EPROTONOSUPPORT),
    };
    // SAFETY: no memory is involved.
    check(unsafe { libc::socket(family, kind | libc::SOCK_CLOEXEC, protocol) })
}

pub(crate) fn bind(fd: i32, addr: &SockAddr) -> Result<()> {
    let addr = HostAddr::from_abi(addr)?;
    // SAFETY: the address and its length belong together.
    check(unsafe { libc::bind(fd, addr.as_ptr(), addr.len) }).map(drop)
}

/// Remove the file of a local socket. On Ferrite the name goes away by itself.
pub(crate) fn release_local_name(name: &str) {
    if let Ok(path) = local_path(name) {
        let _ = unlink(&path);
    }
}

pub(crate) fn listen(fd: i32, backlog: u32) -> Result<()> {
    // SAFETY: no memory is involved.
    check(unsafe { libc::listen(fd, backlog.min(4096) as i32) }).map(drop)
}

pub(crate) fn accept(fd: i32) -> Result<(i32, SockAddr)> {
    let mut addr = HostAddr::empty();
    // SAFETY: the storage and its length are writable.
    let got =
        check(unsafe { libc::accept4(fd, addr.as_mut_ptr(), &mut addr.len, libc::SOCK_CLOEXEC) })?;
    Ok((got, addr.to_abi()))
}

pub(crate) fn connect(fd: i32, addr: &SockAddr) -> Result<()> {
    let addr = HostAddr::from_abi(addr)?;
    // SAFETY: the address and its length belong together.
    check(unsafe { libc::connect(fd, addr.as_ptr(), addr.len) }).map(drop)
}

pub(crate) fn sendto(fd: i32, buf: &[u8], to: Option<&SockAddr>) -> Result<usize> {
    let to = to.map(HostAddr::from_abi).transpose()?;
    let (ptr, len) = to
        .as_ref()
        .map_or((core::ptr::null(), 0), |a| (a.as_ptr(), a.len));
    // SAFETY: the buffer and the optional address are valid for their lengths.
    check_size(unsafe {
        libc::sendto(
            fd,
            buf.as_ptr().cast(),
            buf.len(),
            libc::MSG_NOSIGNAL,
            ptr,
            len,
        )
    })
}

pub(crate) fn recvfrom(fd: i32, buf: &mut [u8]) -> Result<(usize, SockAddr)> {
    let mut addr = HostAddr::empty();
    // SAFETY: the buffer and the address storage are writable for their lengths.
    let n = check_size(unsafe {
        libc::recvfrom(
            fd,
            buf.as_mut_ptr().cast(),
            buf.len(),
            0,
            addr.as_mut_ptr(),
            &mut addr.len,
        )
    })?;
    Ok((n, addr.to_abi()))
}

pub(crate) fn shutdown(fd: i32, how: u32) -> Result<()> {
    let how = match how {
        net::SHUT_RD => libc::SHUT_RD,
        net::SHUT_WR => libc::SHUT_WR,
        net::SHUT_RDWR => libc::SHUT_RDWR,
        _ => return Err(Errno::EINVAL),
    };
    // SAFETY: no memory is involved.
    check(unsafe { libc::shutdown(fd, how) }).map(drop)
}

fn socket_name(fd: i32, peer: bool) -> Result<SockAddr> {
    let mut addr = HostAddr::empty();
    // SAFETY: the storage and its length are writable.
    check(unsafe {
        if peer {
            libc::getpeername(fd, addr.as_mut_ptr(), &mut addr.len)
        } else {
            libc::getsockname(fd, addr.as_mut_ptr(), &mut addr.len)
        }
    })?;
    Ok(addr.to_abi())
}

pub(crate) fn getsockname(fd: i32) -> Result<SockAddr> {
    socket_name(fd, false)
}

pub(crate) fn getpeername(fd: i32) -> Result<SockAddr> {
    socket_name(fd, true)
}

fn set_raw<T>(fd: i32, level: i32, option: i32, value: &T) -> Result<()> {
    // SAFETY: the pointer and size describe `value`.
    check(unsafe {
        libc::setsockopt(
            fd,
            level,
            option,
            (value as *const T).cast(),
            size_of::<T>() as libc::socklen_t,
        )
    })
    .map(drop)
}

pub(crate) fn setsockopt(fd: i32, option: u32, value: usize) -> Result<()> {
    let number = i32::try_from(value).unwrap_or(i32::MAX);
    let on = i32::from(value != 0);
    match option {
        net::SO_REUSEADDR => set_raw(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, &on),
        net::SO_NODELAY => set_raw(fd, libc::IPPROTO_TCP, libc::TCP_NODELAY, &on),
        net::SO_KEEPALIVE => {
            set_raw(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, &on)?;
            if value != 0 {
                set_raw(fd, libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, &number)?;
                set_raw(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, &number)?;
            }
            Ok(())
        }
        net::SO_RCVTIMEO => {
            let time = libc::timeval {
                tv_sec: (value / 1000) as i64,
                tv_usec: (value % 1000) as i64 * 1000,
            };
            set_raw(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &time)
        }
        net::SO_BROADCAST => set_raw(fd, libc::SOL_SOCKET, libc::SO_BROADCAST, &on),
        net::SO_JOIN_GROUP => {
            let request = libc::ip_mreq {
                imr_multiaddr: libc::in_addr {
                    s_addr: (value as u32).to_be(),
                },
                imr_interface: libc::in_addr { s_addr: 0 },
            };
            set_raw(fd, libc::IPPROTO_IP, libc::IP_ADD_MEMBERSHIP, &request)
        }
        net::SO_TTL => {
            set_raw(fd, libc::IPPROTO_IP, libc::IP_TTL, &number)?;
            set_raw(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_TTL, &number)
        }
        _ => Err(Errno::EINVAL),
    }
}

pub(crate) fn getsockopt(fd: i32, option: u32) -> Result<usize> {
    fn get<T>(fd: i32, level: i32, option: i32, mut value: T) -> Result<T> {
        let mut len = size_of::<T>() as libc::socklen_t;
        // SAFETY: the pointer and length describe `value`, and every type used
        // here is plain data.
        check(unsafe { libc::getsockopt(fd, level, option, (&raw mut value).cast(), &mut len) })?;
        Ok(value)
    }
    match option {
        net::SO_ERROR => Ok(get(fd, libc::SOL_SOCKET, libc::SO_ERROR, 0i32)? as usize),
        net::SO_PEERUID => {
            let none = libc::ucred {
                pid: 0,
                uid: u32::MAX,
                gid: u32::MAX,
            };
            let cred = get(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, none)?;
            if cred.uid == u32::MAX {
                return Err(Errno::ENOTCONN);
            }
            Ok(cred.uid as usize)
        }
        net::SO_NODELAY => Ok(get(fd, libc::IPPROTO_TCP, libc::TCP_NODELAY, 0i32)? as usize),
        _ => Err(Errno::EINVAL),
    }
}

fn read_text(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn resolv_conf_servers() -> Vec<[u8; 4]> {
    read_text("/etc/resolv.conf")
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("nameserver"))
                .then(|| words.next())??
                .parse::<core::net::Ipv4Addr>()
                .ok()
                .map(|a| a.octets())
        })
        .collect()
}

pub(crate) fn dns_servers() -> Result<Vec<[u8; 4]>> {
    Ok(resolv_conf_servers())
}

/// Default gateways by interface name, from the kernel's routing table.
fn gateways() -> Vec<(String, [u8; 4])> {
    read_text("/proc/net/route")
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if *f.get(1)? != "00000000" {
                return None;
            }
            let gateway = u32::from_str_radix(f.get(2)?, 16).ok()?;
            Some((f[0].into(), gateway.to_ne_bytes()))
        })
        .collect()
}

pub(crate) fn netif_list() -> Result<Vec<NetIf>> {
    let mut list = core::ptr::null_mut();
    // SAFETY: `list` receives a list that is freed below.
    check(unsafe { libc::getifaddrs(&mut list) })?;
    let gateways = gateways();
    let dns = resolv_conf_servers();
    let mut out: Vec<NetIf> = Vec::new();
    let mut at = list;
    while !at.is_null() {
        // SAFETY: a node of the list, valid until `freeifaddrs`.
        let entry = unsafe { &*at };
        at = entry.ifa_next;
        // SAFETY: the name is a NUL terminated string.
        let name = unsafe { CStr::from_ptr(entry.ifa_name) }.to_string_lossy();
        let index = match out.iter().position(|n| fe_abi::sys::text(&n.name) == name) {
            Some(i) => i,
            None => {
                let mut card = NetIf::default();
                set_text(&mut card.name, &name);
                let sys = alloc::format!("/sys/class/net/{name}");
                let number = |file: &str| {
                    read_text(&alloc::format!("{sys}/{file}"))
                        .trim()
                        .parse::<u64>()
                        .unwrap_or(0)
                };
                for (slot, part) in card.mac.iter_mut().zip(
                    read_text(&alloc::format!("{sys}/address"))
                        .trim()
                        .split(':'),
                ) {
                    *slot = u8::from_str_radix(part, 16).unwrap_or(0);
                }
                card.link_mbps = number("speed") as u32;
                card.rx_bytes = number("statistics/rx_bytes");
                card.tx_bytes = number("statistics/tx_bytes");
                card.rx_packets = number("statistics/rx_packets");
                card.tx_packets = number("statistics/tx_packets");
                card.rx_errors = number("statistics/rx_errors");
                card.tx_errors = number("statistics/tx_errors");
                let flags = entry.ifa_flags as i32;
                if flags & libc::IFF_UP != 0 {
                    card.flags |= net::NETIF_UP;
                }
                if flags & libc::IFF_RUNNING != 0 {
                    card.flags |= net::NETIF_LINK;
                }
                if flags & libc::IFF_LOOPBACK != 0 {
                    card.flags |= net::NETIF_LOOPBACK;
                } else {
                    for (slot, server) in card.dns.iter_mut().zip(&dns) {
                        *slot = *server;
                    }
                }
                if let Some((_, g)) = gateways.iter().find(|(n, _)| *n == name) {
                    card.gateway = *g;
                }
                out.push(card);
                out.len() - 1
            }
        };
        // SAFETY: the pointers are null or point to addresses of the stated family.
        unsafe {
            if !entry.ifa_addr.is_null() && i32::from((*entry.ifa_addr).sa_family) == libc::AF_INET
            {
                let sin = &*entry.ifa_addr.cast::<libc::sockaddr_in>();
                out[index].ip = sin.sin_addr.s_addr.to_ne_bytes();
                if !entry.ifa_netmask.is_null() {
                    let mask = &*entry.ifa_netmask.cast::<libc::sockaddr_in>();
                    out[index].prefix = mask.sin_addr.s_addr.count_ones() as u8;
                }
            }
        }
    }
    // SAFETY: the list came from `getifaddrs` and is not used after this.
    unsafe { libc::freeifaddrs(list) };
    Ok(out)
}

pub(crate) fn netif_config(_config: &NetConfig) -> Result<()> {
    Err(Errno::EOPNOTSUPP)
}

/// Sockets from /proc/net. The owning process is not known without a search
/// through every process, so `pid` is 0.
pub(crate) fn socket_list() -> Result<Vec<SocketInfo>> {
    let parse = |text: &str| -> Option<SockAddr> {
        let (ip, port) = text.split_once(':')?;
        let ip = u32::from_str_radix(ip, 16).ok()?;
        let port = u16::from_str_radix(port, 16).ok()?;
        Some(SockAddr::inet(ip.to_ne_bytes(), port))
    };
    let mut out = Vec::new();
    for (file, kind) in [
        ("/proc/net/tcp", net::SOCK_STREAM),
        ("/proc/net/udp", net::SOCK_DGRAM),
    ] {
        for line in read_text(file).lines().skip(1) {
            let mut words = line.split_whitespace().skip(1);
            let (Some(local), Some(remote), Some(state)) = (
                words.next().and_then(parse),
                words.next().and_then(parse),
                words.next(),
            ) else {
                continue;
            };
            let state = match (kind, u8::from_str_radix(state, 16).unwrap_or(0)) {
                (net::SOCK_STREAM, 0x01) => TcpState::Established,
                (net::SOCK_STREAM, 0x02) => TcpState::SynSent,
                (net::SOCK_STREAM, 0x03) => TcpState::SynReceived,
                (net::SOCK_STREAM, 0x04) => TcpState::FinWait1,
                (net::SOCK_STREAM, 0x05) => TcpState::FinWait2,
                (net::SOCK_STREAM, 0x06) => TcpState::TimeWait,
                (net::SOCK_STREAM, 0x08) => TcpState::CloseWait,
                (net::SOCK_STREAM, 0x09) => TcpState::LastAck,
                (net::SOCK_STREAM, 0x0A) => TcpState::Listen,
                (net::SOCK_STREAM, 0x0B) => TcpState::Closing,
                _ => TcpState::Closed,
            };
            out.push(SocketInfo {
                local,
                remote,
                kind,
                pid: 0,
                state,
                _pad: [0; 7],
            });
        }
    }
    Ok(out)
}

// System information

pub(crate) fn getrandom(buf: &mut [u8]) -> Result<()> {
    let mut done = 0;
    while done < buf.len() {
        let rest = &mut buf[done..];
        // SAFETY: the pointer and length describe the rest of the buffer.
        match check_size(unsafe { libc::getrandom(rest.as_mut_ptr().cast(), rest.len(), 0) }) {
            Ok(0) => return Err(Errno::EIO),
            Ok(n) => done += n,
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(crate) fn sysinfo() -> Result<SysInfo> {
    let mut out = SysInfo::default();
    let memory = read_text("/proc/meminfo");
    let field = |name: &str| {
        memory
            .lines()
            .find_map(|l| {
                l.strip_prefix(name)?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
            .map_or(0, |kib: u64| kib.saturating_mul(1024))
    };
    out.mem_total = field("MemTotal:");
    out.mem_free = field("MemAvailable:");
    out.mem_kernel = field("Slab:");
    out.uptime_ns = clock_get(fe_abi::sys::CLOCK_MONOTONIC)?;
    out.cpus = parallelism() as u32;
    let load = read_text("/proc/loadavg");
    let mut words = load.split_whitespace();
    for slot in &mut out.load {
        let value: f32 = words.next().and_then(|w| w.parse().ok()).unwrap_or(0.0);
        *slot = (value * 100.0) as u32;
    }
    // "0.00 0.00 0.00 2/1234 5678": the last part of the fourth word is the
    // number of threads.
    out.threads = words
        .next()
        .and_then(|w| w.split_once('/')?.1.parse().ok())
        .unwrap_or(0);
    let stat = read_text("/proc/stat");
    // SAFETY: cannot fail for this name.
    let tick_ns = 1_000_000_000 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    for line in stat.lines() {
        let mut words = line.split_whitespace();
        let Some(name) = words.next() else { continue };
        let values: Vec<u64> = words.map_while(|w| w.parse().ok()).collect();
        if name == "intr" {
            out.interrupts = values.first().copied().unwrap_or(0);
        } else if name == "ctxt" {
            out.context_switches = values.first().copied().unwrap_or(0);
        } else if let Some(core) = name
            .strip_prefix("cpu")
            .and_then(|n| n.parse::<usize>().ok())
            && core < 4
            && values.len() >= 5
        {
            let idle = values[3] + values[4];
            let total: u64 = values.iter().take(8).sum();
            out.cpu_idle_ns[core] = idle.saturating_mul(tick_ns);
            out.cpu_busy_ns[core] = total.saturating_sub(idle).saturating_mul(tick_ns);
        }
    }
    out.temp_milli_c = read_text("/sys/class/thermal/thermal_zone0/temp")
        .trim()
        .parse()
        .unwrap_or(0);
    out.processes = std::fs::read_dir("/proc").map_or(0, |d| {
        d.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .count() as u32
    });
    Ok(out)
}

pub(crate) fn proc_list() -> Result<Vec<ProcInfo>> {
    // SAFETY: these names always have a value.
    let (tick, page) = unsafe {
        (
            libc::sysconf(libc::_SC_CLK_TCK).max(1) as u64,
            libc::sysconf(libc::_SC_PAGESIZE).max(1) as u64,
        )
    };
    let tick_ns = 1_000_000_000 / tick;
    let mut out = Vec::new();
    for entry in std::fs::read_dir("/proc").map_err(io_error)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.parse::<i32>().ok()) else {
            continue;
        };
        // A process may end while we look. It is then left out.
        let Ok(stat) = std::fs::read(alloc::format!("/proc/{pid}/stat")) else {
            continue;
        };
        let stat = String::from_utf8_lossy(&stat);
        // "pid (name) state ...": the name may itself contain brackets.
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        if close < open {
            continue;
        }
        let f: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        if f.len() < 37 {
            continue;
        }
        let number = |i: usize| f[i].parse::<i64>().unwrap_or(0);
        let mut info = ProcInfo {
            pid,
            ppid: number(1) as i32,
            pgid: number(2) as i32,
            sid: number(3) as i32,
            threads: number(17) as u32,
            nice: number(16) as i32,
            cpu_time_ns: ((number(11) + number(12)) as u64).saturating_mul(tick_ns),
            start_ns: (number(19) as u64).saturating_mul(tick_ns),
            mem_bytes: (number(21) as u64).saturating_mul(page),
            cpu: number(36) as u8,
            state: match f[0] {
                "R" => ProcState::Running,
                "T" | "t" => ProcState::Stopped,
                "Z" | "X" => ProcState::Zombie,
                _ => ProcState::Sleeping,
            },
            ..ProcInfo::default()
        };
        if let Ok(owner) = crate::back::stat(&alloc::format!("/proc/{pid}"), true) {
            info.uid = owner.uid;
            info.gid = owner.gid;
        }
        set_text(&mut info.name, &stat[open + 1..close]);
        out.push(info);
    }
    out.sort_by_key(|p| p.pid);
    Ok(out)
}

pub(crate) fn klog_read(buf: &mut [u8], offset: u64) -> Result<usize> {
    // Action 10 asks for the size of the log buffer, 3 reads all of it.
    // SAFETY: the calls get a null pointer or one that matches the length.
    let size = check(unsafe { libc::klogctl(10, core::ptr::null_mut(), 0) })?;
    let mut all = alloc::vec![0u8; size.max(0) as usize];
    // SAFETY: as above.
    let n = check(unsafe { libc::klogctl(3, all.as_mut_ptr().cast(), size) })? as usize;
    let start = usize::try_from(offset).unwrap_or(n).min(n);
    let count = (n - start).min(buf.len());
    buf[..count].copy_from_slice(&all[start..start + count]);
    Ok(count)
}

pub(crate) fn power(_mode: usize) -> Result<()> {
    Err(Errno::EPERM)
}

pub(crate) fn uname() -> Result<Utsname> {
    // SAFETY: all zero is a valid value of the plain C struct.
    let mut theirs: libc::utsname = unsafe { core::mem::zeroed() };
    // SAFETY: `theirs` is writable.
    check(unsafe { libc::uname(&mut theirs) })?;
    let mut out = Utsname {
        sysname: [0; 32],
        hostname: [0; 64],
        release: [0; 32],
        version: [0; 64],
        machine: [0; 32],
    };
    let copy = |to: &mut [u8], from: &[libc::c_char]| {
        let bytes: Vec<u8> = from
            .iter()
            .map(|&c| c as u8)
            .take_while(|&c| c != 0)
            .collect();
        set_text(to, &String::from_utf8_lossy(&bytes));
    };
    copy(&mut out.sysname, &theirs.sysname);
    copy(&mut out.hostname, &theirs.nodename);
    copy(&mut out.release, &theirs.release);
    copy(&mut out.version, &theirs.version);
    copy(&mut out.machine, &theirs.machine);
    Ok(out)
}

pub(crate) fn sethostname(_name: &str) -> Result<()> {
    Err(Errno::EPERM)
}

// Shared memory, as files in /dev/shm

/// A mapped shared memory object.
pub(crate) struct Mapping {
    pub ptr: *mut u8,
    pub len: usize,
}

fn shm_path(id: u64) -> String {
    alloc::format!("/dev/shm/ferrite-shm-{id:016x}")
}

fn map_file(fd: i32, len: usize) -> Result<Mapping> {
    // SAFETY: a new shared mapping of an open file, placed by the system.
    let ptr = unsafe {
        libc::mmap(
            core::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        Err(last_error())
    } else {
        Ok(Mapping {
            ptr: ptr.cast(),
            len,
        })
    }
}

pub(crate) fn shm_create(len: usize) -> Result<(u64, Mapping)> {
    if len == 0 {
        return Err(Errno::EINVAL);
    }
    let mut id = [0; 8];
    getrandom(&mut id)?;
    let id = u64::from_ne_bytes(id);
    let path = shm_path(id);
    let fd = open(
        &path,
        oflags::READ | oflags::WRITE | oflags::CREATE | oflags::EXCL,
        0o600,
    )?;
    let mapped = ftruncate(fd, len as u64).and_then(|()| map_file(fd, len));
    let _ = close(fd);
    match mapped {
        Ok(m) => Ok((id, m)),
        Err(e) => {
            let _ = unlink(&path);
            Err(e)
        }
    }
}

pub(crate) fn shm_open(id: u64) -> Result<Mapping> {
    let fd = open(
        &shm_path(id),
        oflags::READ | oflags::WRITE | oflags::NOFOLLOW,
        0,
    )?;
    let mapped = fstat(fd).and_then(|s| {
        let len = usize::try_from(s.size).map_err(|_| Errno::ENOMEM)?;
        if len == 0 {
            return Err(Errno::EINVAL);
        }
        map_file(fd, len)
    });
    let _ = close(fd);
    mapped
}

/// The creator's reference goes away. Existing mappings stay usable.
pub(crate) fn shm_close(id: u64) {
    let _ = unlink(&shm_path(id));
}

/// # Safety
/// `ptr` and `len` are a whole mapping that nothing refers to any more.
pub(crate) unsafe fn unmap(ptr: *mut u8, len: usize) -> Result<()> {
    // SAFETY: the caller's promise.
    check(unsafe { libc::munmap(ptr.cast(), len) }).map(drop)
}

// Display: there is none that a program may take over on the laptop.

pub(crate) fn fb_info() -> Result<FbInfo> {
    Err(Errno::ENODEV)
}

pub(crate) fn fb_map() -> Result<*mut u8> {
    Err(Errno::ENODEV)
}

pub(crate) fn fb_setmode(_width: u32, _height: u32) -> Result<FbInfo> {
    Err(Errno::ENODEV)
}

pub(crate) fn fb_flush(_areas: &[Rect]) -> Result<()> {
    Err(Errno::ENODEV)
}

/// The path of the input device, or ENODEV where there is none.
pub(crate) fn input_path() -> Result<&'static str> {
    Err(Errno::ENODEV)
}
