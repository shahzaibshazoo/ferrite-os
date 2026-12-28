//! Shared memory that programs find by a random number. Knowing the number is the permission.

use super::calls::Call;
use crate::mm::paging::Prot;
use crate::mm::space::{Backing, SharedMemory, shared_bytes};
use crate::mm::{PAGE_SIZE, frame};
use crate::random;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::{Errno, Result};

const MAX_PER_PROCESS: usize = 256;

struct Entry {
    memory: Arc<SharedMemory>,
    creator: i32,
}

static OBJECTS: SpinLock<BTreeMap<u64, Entry>> = SpinLock::new(BTreeMap::new());

/// SHM_CREATE
pub fn create(c: &Call) -> Result<usize> {
    let len = c.args[0];
    let pid = c.process.pid;
    // Shared memory is never more than half of the machine.
    if shared_bytes().saturating_add(len) > frame::stats().0 * PAGE_SIZE / 2 {
        return Err(Errno::ENOMEM);
    }
    if OBJECTS.lock().values().filter(|e| e.creator == pid).count() >= MAX_PER_PROCESS {
        return Err(Errno::EMFILE);
    }
    let memory = SharedMemory::new(len)?;
    let id = loop {
        let mut raw = [0; 8];
        random::fill_seeded(&mut raw)?;
        let id = u64::from_le_bytes(raw);
        let mut all = OBJECTS.lock();
        if id != 0 && !all.contains_key(&id) {
            all.insert(
                id,
                Entry {
                    memory,
                    creator: pid,
                },
            );
            break id;
        }
    };
    if let Err(e) = c.space().put(c.args[1], &id) {
        let gone = OBJECTS.lock().remove(&id);
        drop(gone);
        return Err(e);
    }
    Ok(0)
}

/// SHM_MAP
pub fn map(c: &Call) -> Result<usize> {
    let id = c.args[0] as u64;
    let memory = OBJECTS
        .lock()
        .get(&id)
        .map(|e| e.memory.clone())
        .ok_or(Errno::ENOENT)?;
    let len = memory.len();
    let prot = Prot {
        write: true,
        exec: false,
    };
    let at = c
        .space()
        .map(None, len, Some(prot), Backing::Shared(memory))?;
    if c.args[1] != 0
        && let Err(e) = c.space().put(c.args[1], &len)
    {
        let _ = c.space().unmap(at, len);
        return Err(e);
    }
    Ok(at)
}

/// SHM_CLOSE
pub fn close(c: &Call) -> Result<usize> {
    let id = c.args[0] as u64;
    let gone = {
        let mut all = OBJECTS.lock();
        match all.get(&id) {
            Some(e) if e.creator == c.process.pid => all.remove(&id),
            Some(_) => return Err(Errno::EPERM),
            None => return Err(Errno::ENOENT),
        }
    };
    drop(gone);
    Ok(0)
}

/// Memory in objects that the process has created and not closed.
pub(super) fn created_bytes(pid: i32) -> usize {
    let all = OBJECTS.lock();
    let own = all.values().filter(|e| e.creator == pid);
    own.map(|e| e.memory.len()).sum()
}

/// Drops what an ended process has created.
pub(super) fn forget_all(pid: i32) {
    let gone: Vec<Entry> = {
        let mut all = OBJECTS.lock();
        let ids: Vec<u64> = all
            .iter()
            .filter(|(_, e)| e.creator == pid)
            .map(|(&id, _)| id)
            .collect();
        ids.iter().filter_map(|id| all.remove(id)).collect()
    };
    drop(gone);
}
