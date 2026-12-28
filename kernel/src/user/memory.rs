//! MMAP, MUNMAP and MPROTECT, and what happens when memory runs out.

use super::calls::Call;
use super::{Process, shm, table};
use crate::mm::paging::Prot;
use crate::mm::space::{Backing, shared_bytes};
use crate::mm::{PAGE_SIZE, frame};
use crate::sched;
use crate::sync::SleepLock;
use fe_abi::process::{PROT_EXEC, PROT_READ, PROT_WRITE, SIGKILL, WaitStatus};
use fe_abi::{Errno, Result, USER_END};

/// No access at all gives None. Memory is never writable and executable at the same time.
fn prot(bits: usize) -> Result<Option<Prot>> {
    let bits = u32::try_from(bits).map_err(|_| Errno::EINVAL)?;
    if bits & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let p = Prot {
        write: bits & PROT_WRITE != 0,
        exec: bits & PROT_EXEC != 0,
    };
    if p.write && p.exec {
        return Err(Errno::EACCES);
    }
    Ok((bits != 0).then_some(p))
}

pub fn map(c: &Call) -> Result<usize> {
    let prot = prot(c.args[1])?;
    // More than the machine has can never be used.
    if c.args[0] / PAGE_SIZE > frame::stats().0 {
        return Err(Errno::ENOMEM);
    }
    c.space().map(None, c.args[0], prot, Backing::Anonymous)
}

pub fn unmap(c: &Call) -> Result<usize> {
    c.space().unmap(c.args[0], c.args[1]).map(|()| 0)
}

pub fn protect(c: &Call) -> Result<usize> {
    let prot = prot(c.args[2])?;
    if c.args[0] >= USER_END {
        return Err(Errno::EINVAL);
    }
    c.space().protect(c.args[0], c.args[1], prot).map(|()| 0)
}

/// One thread makes room, the others wait for what comes of it.
static ROOM: SleepLock<()> = SleepLock::new(());
const MS: u64 = 1_000_000;

/// What the process keeps in memory. An object that is mapped twice still exists only once.
fn weight(p: &Process) -> usize {
    let shared = p.space().shared_bytes() + shm::created_bytes(p.pid);
    p.space().owned_bytes() + shared.min(shared_bytes())
}

/// Programs get no more memory. Ends the one that uses most and waits until its memory is back, because
/// otherwise the next one to touch a new page would have to end, whoever that is. Processes with a
/// negative nice value belong to the system and come last, the first process is never chosen.
///
/// Called at the edge to user mode, where no locks are held. Returns whether there is memory again.
pub fn make_room(me: &Process) -> bool {
    let _one = ROOM.lock();
    for _ in 0..5 {
        if !frame::is_short() {
            return true;
        }
        let all = table::all();
        if !all.iter().any(|p| p.is_ending()) {
            let Some(p) = all
                .iter()
                .filter(|p| p.pid != 1)
                .max_by_key(|p| (p.nice() >= 0, weight(p)))
            else {
                return false;
            };
            warn!(
                "out of memory: ending {} ({}), which uses {} MiB",
                p.name,
                p.pid,
                weight(p) >> 20
            );
            p.begin_end(WaitStatus::Killed(SIGKILL));
        }
        drop(all);
        for _ in 0..500 {
            if me.is_ending() {
                // Its own memory comes back only after this thread has ended.
                return false;
            }
            if !frame::is_short() {
                return true;
            }
            sched::sleep_ns(2 * MS);
        }
    }
    false
}
