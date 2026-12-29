//! MMAP, MUNMAP and MPROTECT, and what happens when memory runs out.

use super::calls::Call;
use super::{Process, shm, table};
use crate::mm::paging::Prot;
use crate::mm::space::{Backing, shared_bytes};
use crate::mm::{PAGE_SIZE, frame};
use crate::sched;
use crate::sync::SleepLock;
use alloc::collections::BTreeMap;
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
/// Picks the process to end when memory runs out. Unprivileged users come before root so a
/// multi-process unprivileged swarm cannot force a root daemon out, system processes with negative
/// nice values come last within their privilege class, and PID 1 is never chosen.
pub(crate) fn choose_victim(
    all: &[alloc::sync::Arc<Process>],
) -> Option<alloc::sync::Arc<Process>> {
    let mut uid_weight: BTreeMap<u32, usize> = BTreeMap::new();
    let mut weights: alloc::vec::Vec<(usize, u32, usize)> = alloc::vec::Vec::new();
    for (idx, p) in all.iter().enumerate() {
        let uid = p.identity().real_uid;
        let w = weight(p);
        *uid_weight.entry(uid).or_insert(0) =
            uid_weight.get(&uid).copied().unwrap_or(0).saturating_add(w);
        weights.push((idx, uid, w));
    }
    weights
        .into_iter()
        .filter(|&(idx, _, _)| all[idx].pid != 1)
        .max_by_key(|&(idx, uid, w)| {
            let p = &all[idx];
            (
                uid != 0,
                p.nice() >= 0,
                uid_weight.get(&uid).copied().unwrap_or(w),
                w,
            )
        })
        .map(|(idx, _, _)| all[idx].clone())
}

pub fn make_room(me: &Process) -> bool {
    for _ in 0..5 {
        if me.is_ending() {
            return false;
        }
        {
            let _one = ROOM.lock();
            if !frame::is_short() {
                return true;
            }
            let all = table::all();
            if !all.iter().any(|p| p.is_ending()) {
                let Some(p) = choose_victim(&all) else {
                    return false;
                };
                warn!(
                    "out of memory: ending {} ({}), which uses {} MiB",
                    p.name,
                    p.pid,
                    weight(&p) >> 20
                );
                p.begin_end(WaitStatus::Killed(SIGKILL));
            }
        }
        // Wait without holding ROOM so a chosen victim can observe `me.is_ending()` and release its
        // frames instead of deadlocking behind ROOM.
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
