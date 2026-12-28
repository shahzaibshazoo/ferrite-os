//! Descriptor-pinned Linux host filesystem operations.
//!
//! Used on host builds so directory repair, staging, and recursive removal
//! operate strictly relative to open directory descriptors without symlink
//! traversal races. The Ferrite target (`target_os = "none"`) keeps
//! `#![forbid(unsafe_code)]` and does not compile this module.

#![allow(unsafe_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use std::ffi::CString;

use fe_ulib::fs::{self, File};
use fe_ulib::poll::{AsFd, OwnedFd};
use fe_ulib::{Errno, Result};

const O_RDONLY: i32 = 0;
const O_NONBLOCK: i32 = 0o4000;
const O_CLOEXEC: i32 = 0o2000000;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const O_DIRECTORY: i32 = 0o40000;
#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
const O_DIRECTORY: i32 = 0o200000;
#[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
const O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
const O_NOFOLLOW: i32 = 0o400000;

const AT_REMOVEDIR: i32 = 0x200;
const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;

unsafe extern "C" {
    fn openat(dirfd: i32, pathname: *const u8, flags: i32, ...) -> i32;
    fn mkdirat(dirfd: i32, pathname: *const u8, mode: u32) -> i32;
    fn renameat(olddirfd: i32, oldpath: *const u8, newdirfd: i32, newpath: *const u8) -> i32;
    fn unlinkat(dirfd: i32, pathname: *const u8, flags: i32) -> i32;
    fn fchown(fd: i32, owner: u32, group: u32) -> i32;
    fn fchmod(fd: i32, mode: u32) -> i32;
    fn flock(fd: i32, operation: i32) -> i32;
}

fn last_errno() -> Errno {
    let raw = std::io::Error::last_os_error().raw_os_error();
    Errno::from_raw(raw.unwrap_or(Errno::EIO as i32))
}

fn check_single_component(name: &str) -> Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(Errno::EINVAL);
    }
    CString::new(name).map_err(|_| Errno::EINVAL)
}

/// Open a direct child directory relative to `dir` without following symlinks.
pub(crate) fn openat_dir(dir: &File, name: &str) -> Result<File> {
    let c_name = check_single_component(name)?;
    let flags = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
    // SAFETY: `dir` is an open file descriptor and `c_name` is a valid
    // NUL-terminated string living for the duration of the call.
    let fd = unsafe { openat(dir.as_raw_fd(), c_name.as_ptr().cast(), flags, 0u32) };
    if fd < 0 {
        return Err(last_errno());
    }
    // SAFETY: `openat` returned a newly owned non-negative file descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    Ok(File::from(owned))
}

/// Open a direct child entry relative to `dir` without following symlinks or
/// blocking on FIFOs.
pub(crate) fn openat_entry(dir: &File, name: &str) -> Result<File> {
    let c_name = check_single_component(name)?;
    let flags = O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC;
    // SAFETY: `dir` is an open file descriptor and `c_name` is a valid
    // NUL-terminated string living for the duration of the call.
    let fd = unsafe { openat(dir.as_raw_fd(), c_name.as_ptr().cast(), flags, 0u32) };
    if fd < 0 {
        return Err(last_errno());
    }
    // SAFETY: `openat` returned a newly owned non-negative file descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    Ok(File::from(owned))
}

/// Create a direct child directory relative to `dir` with `mode`.
pub(crate) fn mkdirat_child(dir: &File, name: &str, mode: u32) -> Result<()> {
    let c_name = check_single_component(name)?;
    // SAFETY: `dir` is an open directory descriptor and `c_name` is valid.
    let rc = unsafe { mkdirat(dir.as_raw_fd(), c_name.as_ptr().cast(), mode & 0o7777) };
    if rc < 0 { Err(last_errno()) } else { Ok(()) }
}

/// Rename a direct child entry between two open directory descriptors.
pub(crate) fn renameat_child(
    old_dir: &File,
    old_name: &str,
    new_dir: &File,
    new_name: &str,
) -> Result<()> {
    let old_c = check_single_component(old_name)?;
    let new_c = check_single_component(new_name)?;
    // SAFETY: both directory descriptors are open and both C strings are valid.
    let rc = unsafe {
        renameat(
            old_dir.as_raw_fd(),
            old_c.as_ptr().cast(),
            new_dir.as_raw_fd(),
            new_c.as_ptr().cast(),
        )
    };
    if rc < 0 { Err(last_errno()) } else { Ok(()) }
}

/// Unlink a direct child file, symlink, or empty directory relative to `dir`.
pub(crate) fn unlinkat_child(dir: &File, name: &str, is_dir: bool) -> Result<()> {
    let c_name = check_single_component(name)?;
    let flags = if is_dir { AT_REMOVEDIR } else { 0 };
    // SAFETY: `dir` is an open directory descriptor and `c_name` is valid.
    let rc = unsafe { unlinkat(dir.as_raw_fd(), c_name.as_ptr().cast(), flags) };
    if rc < 0 { Err(last_errno()) } else { Ok(()) }
}

/// Change owner and group on an open file descriptor without path resolution.
pub(crate) fn fchown_fd(file: &File, uid: Option<u32>, gid: Option<u32>) -> Result<()> {
    let owner = uid.unwrap_or(u32::MAX);
    let group = gid.unwrap_or(u32::MAX);
    // SAFETY: `file` is an open descriptor and `fchown` touches no pointers.
    let rc = unsafe { fchown(file.as_raw_fd(), owner, group) };
    if rc < 0 { Err(last_errno()) } else { Ok(()) }
}

/// Change permission bits on an open file descriptor without path resolution.
pub(crate) fn fchmod_fd(file: &File, mode: u32) -> Result<()> {
    // SAFETY: `file` is an open descriptor and `fchmod` touches no pointers.
    let rc = unsafe { fchmod(file.as_raw_fd(), mode & 0o7777) };
    if rc < 0 { Err(last_errno()) } else { Ok(()) }
}

/// List entry names of an open directory descriptor without walking any path.
pub(crate) fn read_dir_names(dir: &File) -> Result<Vec<String>> {
    let proc_fd = format!("/proc/self/fd/{}", dir.as_raw_fd());
    let mut names = Vec::new();
    for entry in fs::read_dir(&proc_fd)? {
        let entry = entry?;
        names.push(entry.file_name());
    }
    Ok(names)
}

/// Try to acquire a non-blocking exclusive `flock` on an open file descriptor.
#[allow(dead_code)]
pub(crate) fn try_flock_exclusive(file: &File) -> Result<bool> {
    // SAFETY: `file` is an open descriptor and `flock` touches no pointers.
    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
    if rc == 0 {
        Ok(true)
    } else {
        let err = last_errno();
        if err == Errno::EAGAIN {
            Ok(false)
        } else {
            Err(err)
        }
    }
}
