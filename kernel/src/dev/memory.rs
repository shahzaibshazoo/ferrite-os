//! /dev/null, zero, full, random, urandom and kmsg.

use super::add;
use crate::file::File;
use crate::sync::{Sleep, WaitQueue};
use crate::{log, random};
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use fe_abi::fs::{POLLIN, POLLOUT, Stat};
use fe_abi::{Errno, Result};
use fe_vfs::Perm;

#[derive(Clone, Copy)]
enum Kind {
    Null,
    Zero,
    Full,
    Random,
}

struct Simple(Kind);

impl File for Simple {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat::default())
    }

    fn read(&self, _at: &mut u64, buf: &mut [u8], _how: Sleep) -> Result<usize> {
        match self.0 {
            Kind::Null => return Ok(0),
            Kind::Zero | Kind::Full => buf.fill(0),
            Kind::Random => random::fill_seeded(buf)?,
        }
        Ok(buf.len())
    }

    fn write(&self, _at: &mut u64, buf: &[u8], _how: Sleep) -> Result<usize> {
        match self.0 {
            Kind::Full => return Err(Errno::ENOSPC),
            Kind::Random => random::add_entropy(buf, false),
            _ => {}
        }
        Ok(buf.len())
    }
}

/// The kernel log. Every descriptor has its own position. Reading waits for new messages.
struct Messages {
    at: AtomicU64,
}

impl File for Messages {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat::default())
    }

    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        log::queue().wait_io(how, || {
            let (n, next) = log::read(self.at.load(Ordering::Relaxed), buf);
            self.at.store(next, Ordering::Relaxed);
            (n > 0).then_some(n)
        })
    }

    /// Every line becomes a message.
    fn write(&self, _at: &mut u64, buf: &[u8], _how: Sleep) -> Result<usize> {
        for line in String::from_utf8_lossy(buf).lines() {
            if !line.is_empty() {
                let text: String = line.chars().filter(|c| !c.is_control()).take(500).collect();
                info!("{text}");
            }
        }
        Ok(buf.len())
    }

    fn poll(&self) -> u16 {
        let news = log::end() > self.at.load(Ordering::Relaxed);
        POLLOUT | if news { POLLIN } else { 0 }
    }

    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [Some(log::queue()), None, None]
    }
}

pub fn init() -> Result<()> {
    for (name, kind) in [
        ("null", Kind::Null),
        ("zero", Kind::Zero),
        ("full", Kind::Full),
        ("random", Kind::Random),
        ("urandom", Kind::Random),
    ] {
        add(name, Perm::new(0o666), move |_| Ok(Arc::new(Simple(kind))))?;
    }
    add("kmsg", Perm::new(0o600), |_| {
        Ok(Arc::new(Messages {
            at: AtomicU64::new(log::start()),
        }))
    })
}
