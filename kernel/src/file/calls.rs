//! System calls on descriptors and paths.

use super::tree::{Node, TreeFile, vfs};
pub use super::tree::{mount, unmount};
use super::{File, OpenFile, pipe as pipes};
use crate::dev;
use crate::sync::{PollSet, Sleep};
use crate::user::calls::Call;
use crate::user::signal;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::fs::*;
use fe_abi::process::SIGPIPE;
use fe_abi::{Errno, Result};
use fe_vfs::Cred;

/// Data is copied in pieces of this size.
const CHUNK: usize = 64 << 10;
const MAX_POLL: usize = 1024;

fn buffer(len: usize) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
    v.resize(len, 0);
    Ok(v)
}

/// Runs `f` with the identity and the working directory of the caller.
fn with_place<T>(c: &Call, f: impl FnOnce(&Cred, &Node) -> Result<T>) -> Result<T> {
    let identity = c.process.identity();
    let cwd = c.process.directory()?;
    f(&identity.cred, &cwd)
}

/// OPEN
pub fn open(c: &Call) -> Result<usize> {
    let path = c.path(0)?;
    let flags = c.args[2] as u32;
    let mode = c.args[3] as u32;
    let slot = c.process.files.reserve()?;
    let node = with_place(c, |cred, cwd| vfs().open(cred, cwd, &path, flags, mode))?;
    let keep = flags & (open::READ | open::WRITE | open::APPEND | open::NONBLOCK);
    let file = match node.device() {
        Some(number) => dev::open(number, node, keep)?,
        None => OpenFile::new(Arc::new(TreeFile(node)), keep),
    };
    Ok(slot.fill(file, flags & open::CLOEXEC != 0) as usize)
}

/// True for objects with positions, false for streams (ESPIPE). Other errors pass through.
fn is_positioned(object: &dyn File) -> Result<bool> {
    match object.size() {
        Ok(_) => Ok(true),
        Err(Errno::ESPIPE) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Core of [`read_into`], with `deliver` copying each chunk into its destination.
pub(crate) fn read_with(
    file: &OpenFile,
    at: Option<u64>,
    len: usize,
    mut deliver: impl FnMut(usize, &[u8]) -> Result<()>,
) -> Result<usize> {
    file.need(open::READ)?;
    let object = file.object();
    let positioned = is_positioned(object.as_ref())?;
    if at.is_some() && !positioned {
        return Err(Errno::ESPIPE);
    }
    if len == 0 {
        return Ok(0);
    }
    let mut buf = buffer(len.min(CHUNK))?;
    if !positioned {
        let n = object.read(&mut 0, &mut buf, file.how())?;
        deliver(0, &buf[..n])?;
        return Ok(n);
    }
    let mut shared = at.is_none().then(|| file.position.lock());
    let mut own = at.unwrap_or(0);
    let at = match &mut shared {
        Some(p) => &mut **p,
        None => &mut own,
    };
    let mut done = 0;
    while done < len {
        let want = (len - done).min(CHUNK);
        let before = *at;
        let n = match object.read(at, &mut buf[..want], file.how()) {
            Ok(n) => n,
            Err(e) if done == 0 => return Err(e),
            Err(_) => break,
        };
        if let Err(e) = deliver(done, &buf[..n]) {
            *at = before;
            return if done > 0 { Ok(done) } else { Err(e) };
        }
        done += n;
        if n < want {
            break;
        }
    }
    Ok(done)
}

/// Core of [`write_from`], with `fetch` reading each chunk from its source.
pub(crate) fn write_with(
    file: &OpenFile,
    at: Option<u64>,
    len: usize,
    mut fetch: impl FnMut(usize, &mut [u8]) -> Result<()>,
) -> Result<usize> {
    file.need(open::WRITE)?;
    let object = file.object();
    let positioned = is_positioned(object.as_ref())?;
    if at.is_some() && !positioned {
        return Err(Errno::ESPIPE);
    }
    if object.socket().is_some_and(|s| !s.is_stream()) && len > CHUNK {
        return Err(Errno::EMSGSIZE);
    }
    let mut buf = buffer(len.min(CHUNK))?;
    let append = positioned && at.is_none() && (file.flags() & open::APPEND != 0);
    let mut shared = (positioned && at.is_none()).then(|| file.position.lock());
    let mut own = at.unwrap_or(0);
    let at = match &mut shared {
        Some(p) => &mut **p,
        None => &mut own,
    };
    let mut done = 0;
    while done < len {
        let n = (len - done).min(CHUNK);
        let mut result = fetch(done, &mut buf[..n]);
        let mut sent = 0;
        while sent < n && result.is_ok() {
            if append {
                match object.size() {
                    Ok(end) => *at = end,
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
            }
            match object.write(at, &buf[sent..n], file.how()) {
                Ok(0) => result = Err(Errno::EIO),
                Ok(k) => sent += k,
                Err(e) => result = Err(e),
            }
        }
        done += sent;
        if let Err(e) = result {
            if done > 0 {
                break;
            }
            return Err(e);
        }
    }
    Ok(done)
}

/// Reads into program memory. `at` is None for the position of the file itself.
fn read_into(c: &Call, file: &OpenFile, at: Option<u64>) -> Result<usize> {
    let (address, len) = (c.args[1], c.args[2].min(isize::MAX as usize));
    read_with(file, at, len, |done, data| {
        c.space().write(address + done, data)
    })
}

fn write_from(c: &Call, file: &OpenFile, at: Option<u64>) -> Result<usize> {
    let (address, len) = (c.args[1], c.args[2].min(isize::MAX as usize));
    match write_with(file, at, len, |done, data| {
        c.space().read(address + done, data)
    }) {
        Err(Errno::EPIPE) => {
            signal::send(c.process, SIGPIPE);
            Err(Errno::EPIPE)
        }
        other => other,
    }
}

/// READ
pub fn read(c: &Call) -> Result<usize> {
    read_into(c, &*c.file(0)?, None)
}

/// WRITE
pub fn write(c: &Call) -> Result<usize> {
    write_from(c, &*c.file(0)?, None)
}

/// PREAD
pub fn read_at(c: &Call) -> Result<usize> {
    read_into(c, &*c.file(0)?, Some(c.args[3] as u64))
}

/// PWRITE
pub fn write_at(c: &Call) -> Result<usize> {
    write_from(c, &*c.file(0)?, Some(c.args[3] as u64))
}

/// LSEEK
pub fn seek(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    let size = file.object().size()?;
    let offset = c.args[1] as i64;
    let mut at = file.position.lock();
    let base = match c.args[2] as u32 {
        SEEK_SET => 0,
        SEEK_CUR => *at,
        SEEK_END => size,
        _ => return Err(Errno::EINVAL),
    };
    let new = base.checked_add_signed(offset).ok_or(Errno::EINVAL)?;
    if new > i64::MAX as u64 {
        return Err(Errno::EINVAL);
    }
    *at = new;
    Ok(new as usize)
}

/// STAT
pub fn stat(c: &Call) -> Result<usize> {
    let path = c.path(0)?;
    let s = with_place(c, |cred, cwd| {
        vfs().stat(cred, cwd, &path, c.args[3] as u32)
    })?;
    c.space().put(c.args[2], &s).map(|()| 0)
}

/// FSTAT
pub fn stat_open(c: &Call) -> Result<usize> {
    let s = c.file(0)?.stat()?;
    c.space().put(c.args[1], &s).map(|()| 0)
}

/// READDIR
pub fn read_dir(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    file.need(open::READ)?;
    let mut buf = buffer(c.args[2].min(CHUNK))?;
    let mut at = file.position.lock();
    let mut next = *at;
    let n = file.object().read_dir(&mut next, &mut buf)?;
    c.space().write(c.args[1], &buf[..n])?;
    // Only now, so that entries are not lost when the copy fails.
    *at = next;
    Ok(n)
}

/// A call that takes one path and answers nothing.
fn on_path(c: &Call, f: impl FnOnce(&Cred, &Node, &str) -> Result<()>) -> Result<usize> {
    let path = c.path(0)?;
    with_place(c, |cred, cwd| f(cred, cwd, &path)).map(|()| 0)
}

/// A call that takes two paths and answers nothing.
fn on_paths(c: &Call, f: impl FnOnce(&Cred, &Node, &str, &str) -> Result<()>) -> Result<usize> {
    let (a, b) = (c.path(0)?, c.path(2)?);
    with_place(c, |cred, cwd| f(cred, cwd, &a, &b)).map(|()| 0)
}

pub fn make_dir(c: &Call) -> Result<usize> {
    on_path(c, |cred, cwd, p| {
        vfs().mkdir(cred, cwd, p, c.args[2] as u32)
    })
}

pub fn unlink(c: &Call) -> Result<usize> {
    on_path(c, |cred, cwd, p| vfs().unlink(cred, cwd, p))
}

pub fn remove_dir(c: &Call) -> Result<usize> {
    on_path(c, |cred, cwd, p| vfs().rmdir(cred, cwd, p))
}

pub fn rename(c: &Call) -> Result<usize> {
    on_paths(c, |cred, cwd, a, b| vfs().rename(cred, cwd, a, b))
}

pub fn link(c: &Call) -> Result<usize> {
    on_paths(c, |cred, cwd, a, b| vfs().link(cred, cwd, a, b))
}

pub fn symlink(c: &Call) -> Result<usize> {
    on_paths(c, |cred, cwd, a, b| vfs().symlink(cred, cwd, a, b))
}

pub fn change_mode(c: &Call) -> Result<usize> {
    on_path(c, |cred, cwd, p| {
        vfs().chmod(cred, cwd, p, c.args[2] as u32)
    })
}

pub fn change_owner(c: &Call) -> Result<usize> {
    on_path(c, |cred, cwd, p| {
        vfs().chown(cred, cwd, p, c.args[2] as u32, c.args[3] as u32)
    })
}

pub fn set_times(c: &Call) -> Result<usize> {
    on_path(c, |cred, cwd, p| {
        vfs().utimens(cred, cwd, p, Some(c.args[2] as i64), Some(c.args[3] as i64))
    })
}

pub fn read_link(c: &Call) -> Result<usize> {
    let path = c.path(0)?;
    let target = with_place(c, |cred, cwd| vfs().readlink(cred, cwd, &path))?;
    let n = target.len().min(c.args[3]);
    c.space().write(c.args[2], &target.as_bytes()[..n])?;
    Ok(n)
}

pub fn truncate(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    file.need(open::WRITE)?;
    file.object().truncate(c.args[1] as u64).map(|()| 0)
}

pub fn sync_open(c: &Call) -> Result<usize> {
    c.file(0)?.object().sync().map(|()| 0)
}

pub fn sync_all(_c: &Call) -> Result<usize> {
    vfs().sync().map(|()| 0)
}

pub fn file_system_info(c: &Call) -> Result<usize> {
    let path = c.path(0)?;
    let s = with_place(c, |cred, cwd| vfs().statfs(cred, cwd, &path))?;
    c.space().put(c.args[2], &s).map(|()| 0)
}

pub fn duplicate(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    c.process.files.add(file, false).map(|fd| fd as usize)
}

pub fn duplicate_to(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    if c.int(0) != c.int(1) {
        c.process.files.put(c.int(1), file, false)?;
    }
    Ok(c.int(1) as usize)
}

/// Puts two new descriptors into the table and tells the program their numbers.
pub fn add_pair(
    c: &Call,
    address: usize,
    first: Arc<OpenFile>,
    second: Arc<OpenFile>,
    close_on_exec: bool,
) -> Result<usize> {
    let files = &c.process.files;
    let a = files.add(first, close_on_exec)?;
    let undo = |fds: &[i32]| {
        for &fd in fds {
            drop(files.remove(fd));
        }
    };
    let b = files
        .add(second, close_on_exec)
        .inspect_err(|_| undo(&[a]))?;
    c.space()
        .put(address, &[a, b])
        .inspect_err(|_| undo(&[a, b]))?;
    Ok(0)
}

/// PIPE
pub fn pipe(c: &Call) -> Result<usize> {
    let flags = c.args[1] as u32;
    if flags & !(open::NONBLOCK | open::CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let (reader, writer) = pipes::new();
    let wait = flags & open::NONBLOCK;
    add_pair(
        c,
        c.args[0],
        OpenFile::new(reader, open::READ | wait),
        OpenFile::new(writer, open::WRITE | wait),
        flags & open::CLOEXEC != 0,
    )
}

/// FDFLAGS
pub fn descriptor_flags(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    let (set, clear) = (c.args[1] as u32, c.args[2] as u32);
    if (set | clear) & !(open::NONBLOCK | open::CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    if (set | clear) & open::NONBLOCK != 0 {
        file.set_nonblocking(set & open::NONBLOCK != 0);
    }
    let files = &c.process.files;
    if (set | clear) & open::CLOEXEC != 0 {
        files.set_close_on_exec(c.int(0), set & open::CLOEXEC != 0)?;
    }
    let mut flags = file.flags();
    if files.close_on_exec(c.int(0))? {
        flags |= open::CLOEXEC;
    }
    Ok(flags as usize)
}

pub fn change_dir(c: &Call) -> Result<usize> {
    let path = c.path(0)?;
    let node = with_place(c, |cred, cwd| vfs().chdir(cred, cwd, &path))?;
    c.process.set_directory(Arc::new(node));
    Ok(0)
}

pub fn current_dir(c: &Call) -> Result<usize> {
    let path = c.process.directory()?.path()?;
    if path.len() > c.args[1] {
        return Err(Errno::ERANGE);
    }
    c.space().write(c.args[0], path.as_bytes())?;
    Ok(path.len())
}

pub fn ioctl(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    file.need(open::READ | open::WRITE)?;
    file.object()
        .ioctl(c.args[1], c.args[2], c.space(), file.flags())
}

/// POLL
pub fn poll(c: &Call) -> Result<usize> {
    let count = c.args[1];
    if count > MAX_POLL {
        return Err(Errno::EINVAL);
    }
    let how = Sleep::for_user(c.args[2] as u64);
    let mut list = Vec::new();
    list.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)?;
    for i in 0..count {
        let e: PollFd = c.space().get(c.args[0] + i * size_of::<PollFd>())?;
        let file = if e.fd < 0 {
            None
        } else {
            c.process.files.get(e.fd).ok()
        };
        list.push((e, file));
    }
    let queues = list
        .iter()
        .filter_map(|(_, f)| f.as_ref())
        .flat_map(|f| f.object().queues())
        .flatten();
    let mut set = PollSet::try_new(queues)?;
    let mut found = Vec::new();
    found.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)?;
    let result = set.wait_until(how, || {
        found.clear();
        found.extend(list.iter().map(|(e, f)| match f {
            Some(f) => f.object().poll() & (e.events | POLLERR | POLLHUP),
            None if e.fd < 0 => 0,
            None => POLLNVAL,
        }));
        found.iter().any(|&r| r != 0)
    });
    drop(set);
    match result {
        Ok(()) | Err(Errno::ETIMEDOUT) => {}
        Err(e) => return Err(e),
    }
    for (i, &revents) in found.iter().enumerate() {
        let e = PollFd {
            revents,
            ..list[i].0
        };
        c.space().put(c.args[0] + i * size_of::<PollFd>(), &e)?;
    }
    Ok(found.iter().filter(|&&r| r != 0).count())
}
