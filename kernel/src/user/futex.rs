//! Sleeping on a number in memory, the base of all locks in programs.
//!
//! Waiters are found by physical address, so this also works between programs that share memory.

use super::calls::Call;
use crate::sched::{self, Thread};
use crate::sync::{Sleep, SpinLock};
use crate::time::now_ns;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use fe_abi::process::{FUTEX_WAIT, FUTEX_WAKE};
use fe_abi::{Errno, Result};

struct Waiter {
    key: u64,
    thread: *const Thread,
    woken: *const AtomicBool,
}

// SAFETY: a waiter takes itself off the list, under the lock, before what the pointers refer to goes away.
unsafe impl Send for Waiter {}

const BUCKETS: usize = 64;
static WAITERS: [SpinLock<Vec<Waiter>>; BUCKETS] =
    [const { SpinLock::new(Vec::new()) }; BUCKETS];

fn bucket(key: u64) -> &'static SpinLock<Vec<Waiter>> {
    &WAITERS[((key >> 2).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize]
}

/// FUTEX
pub fn futex(c: &Call) -> Result<usize> {
    let address = c.args[0];
    if !address.is_multiple_of(4) {
        return Err(Errno::EINVAL);
    }
    match c.args[1] {
        FUTEX_WAIT => wait(c, address, c.args[2] as u32, c.args[3] as u64).map(|()| 0),
        FUTEX_WAKE => Ok(wake(c.space().physical(address)?, c.args[2])),
        _ => Err(Errno::EINVAL),
    }
}

fn wait(c: &Call, address: usize, expected: u32, timeout_ns: u64) -> Result<()> {
    let how = Sleep::for_user(timeout_ns);
    let me = sched::current();
    let woken = AtomicBool::new(false);
    let key = c.space().physical(address)?;
    let list = bucket(key);
    {
        // Whoever changes the value wakes afterwards and needs this lock for it, so either we see
        // the new value here or the other side sees us in the list.
        let mut l = list.lock();
        let now = c
            .space()
            .with_u32(address, |v| v.load(Ordering::SeqCst))?;
        if now != expected {
            return Err(Errno::EAGAIN);
        }
        l.push(Waiter {
            key,
            thread: me,
            woken: &woken,
        });
    }
    let result = loop {
        sched::prepare_to_sleep(true);
        if woken.load(Ordering::SeqCst) {
            break Ok(());
        }
        if me.interrupt_pending() {
            break Err(Errno::EINTR);
        }
        if now_ns() >= how.deadline {
            break Err(Errno::ETIMEDOUT);
        }
        sched::sleep(how.deadline);
    };
    sched::stay_awake();
    let mut l = list.lock();
    if let Some(i) = l.iter().position(|w| core::ptr::eq(w.woken, &woken)) {
        l.remove(i);
        return result;
    }
    // Somebody counted this thread as woken, so it must not report anything else.
    Ok(())
}

/// Wakes up to `count` waiters, those that wait longest first.
pub fn wake(key: u64, count: usize) -> usize {
    let mut l = bucket(key).lock();
    let mut n = 0;
    let mut i = 0;
    while i < l.len() && n < count {
        if l[i].key == key {
            let w = l.remove(i);
            // SAFETY: the waiter cannot leave before it gets the lock that is held here.
            unsafe {
                (*w.woken).store(true, Ordering::SeqCst);
                sched::wake(&*w.thread);
            }
            n += 1;
        } else {
            i += 1;
        }
    }
    n
}
