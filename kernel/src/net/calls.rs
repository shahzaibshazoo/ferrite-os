//! System calls on sockets.

use super::{create, inet};
use crate::file::OpenFile;
use crate::user::calls::Call;
use crate::user::{info, signal};
use alloc::vec::Vec;
use fe_abi::fs::open;
use fe_abi::net::{SHUT_RDWR, SockAddr};
use fe_abi::process::SIGPIPE;
use fe_abi::{Errno, Result};

/// Largest piece of data in one call. Datagrams are never larger.
const MAX_DATA: usize = 64 << 10;

fn address(c: &Call, i: usize) -> Result<SockAddr> {
    let a: SockAddr = c.space().get(c.args[i])?;
    if a.name_len as usize > a.name.len() {
        return Err(Errno::EINVAL);
    }
    Ok(a)
}

fn put_address(c: &Call, i: usize, a: &SockAddr) -> Result<()> {
    if c.args[i] == 0 {
        return Ok(());
    }
    c.space().put(c.args[i], a)
}

pub fn socket(c: &Call) -> Result<usize> {
    let object = create(c.args[0] as u32, c.args[1] as u32)?;
    let file = OpenFile::new(object, open::READ | open::WRITE);
    c.process.files.add(file, false).map(|fd| fd as usize)
}

pub fn bind(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    file.socket()?.bind(&address(c, 1)?).map(|()| 0)
}

pub fn listen(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    file.socket()?.listen(c.args[1].clamp(1, 128)).map(|()| 0)
}

pub fn accept(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    let flags = c.args[2] as u32;
    if flags & !(open::NONBLOCK | open::CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    if c.args[1] != 0 {
        c.space().check_write(c.args[1], size_of::<SockAddr>())?;
    }
    let slot = c.process.files.reserve()?;
    let (object, peer) = file.socket()?.accept(file.how())?;
    put_address(c, 1, &peer)?;
    let new = OpenFile::new(object, open::READ | open::WRITE | flags & open::NONBLOCK);
    Ok(slot.fill(new, flags & open::CLOEXEC != 0) as usize)
}

pub fn connect(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    file.socket()?
        .connect(&address(c, 1)?, file.how())
        .map(|()| 0)
}

/// SENDTO. Streams send everything unless they are set to NONBLOCK.
pub fn send(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    let socket = file.socket()?;
    let to = match c.args[3] {
        0 => None,
        _ => Some(address(c, 3)?),
    };
    let len = c.args[2];
    let stream = socket.is_stream();
    if !stream && len > MAX_DATA {
        return Err(Errno::EMSGSIZE);
    }
    let mut done = 0;
    loop {
        let data = match c
            .space()
            .read_vec(c.args[1] + done, (len - done).min(MAX_DATA), MAX_DATA)
        {
            Ok(d) => d,
            Err(_) if done > 0 => return Ok(done),
            Err(e) => return Err(e),
        };
        match socket.send(&data, to.as_ref(), file.how()) {
            Ok(0) if stream && len > done => {
                return if done > 0 { Ok(done) } else { Err(Errno::EIO) };
            }
            Ok(n) => done += n,
            Err(_) if done > 0 => return Ok(done),
            Err(e) => {
                if e == Errno::EPIPE {
                    signal::send(c.process, SIGPIPE);
                }
                return Err(e);
            }
        }
        if !stream || done >= len {
            return Ok(done);
        }
    }
}

pub fn receive(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    let mut buf = Vec::new();
    let len = c.args[2].min(MAX_DATA);
    buf.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
    buf.resize(len, 0);
    let (n, from) = file.socket()?.receive(&mut buf, file.how())?;
    c.space().write(c.args[1], &buf[..n])?;
    put_address(c, 3, &from)?;
    Ok(n)
}

pub fn shutdown(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    let side = c.args[1] as u32;
    if side > SHUT_RDWR {
        return Err(Errno::EINVAL);
    }
    file.socket()?.shutdown(side).map(|()| 0)
}

pub fn local_address(c: &Call) -> Result<usize> {
    let a = c.file(0)?.socket()?.local_address()?;
    c.space().put(c.args[1], &a).map(|()| 0)
}

pub fn peer_address(c: &Call) -> Result<usize> {
    let a = c.file(0)?.socket()?.peer_address()?;
    c.space().put(c.args[1], &a).map(|()| 0)
}

pub fn set_option(c: &Call) -> Result<usize> {
    let file = c.file(0)?;
    file.socket()?
        .set_option(c.args[1] as u32, c.args[2])
        .map(|()| 0)
}

pub fn get_option(c: &Call) -> Result<usize> {
    c.file(0)?.socket()?.option(c.args[1] as u32)
}

/// NETIF_LIST
pub fn interfaces(c: &Call) -> Result<usize> {
    info::put_list(c, &inet::interfaces())
}

/// NETIF_CONFIG
pub fn configure(c: &Call) -> Result<usize> {
    c.need_root()?;
    inet::configure(&c.space().get(c.args[0])?).map(|()| 0)
}

/// SOCKET_LIST
pub fn list(c: &Call) -> Result<usize> {
    info::put_list(c, &inet::sockets())
}
