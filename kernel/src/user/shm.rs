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

pub(crate) const MAX_PER_PROCESS: usize = 256;

struct Entry {
    memory: Arc<SharedMemory>,
    creator: i32,
}

struct ShmState {
    objects: BTreeMap<u64, Entry>,
    reserved_pages: usize,
    /// Pending object reservations per creator pid, sorted by pid.
    reserved_per_pid: Vec<(i32, usize)>,
}

impl ShmState {
    const fn new() -> ShmState {
        ShmState {
            objects: BTreeMap::new(),
            reserved_pages: 0,
            reserved_per_pid: Vec::new(),
        }
    }

    fn unreserve(&mut self, pid: i32, pages: usize) {
        self.reserved_pages -= pages;
        if let Ok(i) = self
            .reserved_per_pid
            .binary_search_by_key(&pid, |&(p, _)| p)
        {
            self.reserved_per_pid[i].1 -= 1;
            if self.reserved_per_pid[i].1 == 0 {
                self.reserved_per_pid.remove(i);
            }
        }
    }
}

/// Lock order: `STATE` before `frame::MAIN` (via `frame::stats`).
static STATE: SpinLock<ShmState> = SpinLock::new(ShmState::new());

/// A reserved shared-memory count and page budget, returned on drop unless committed.
pub(crate) struct ShmSlot {
    pid: i32,
    pages: usize,
    active: bool,
}

impl ShmSlot {
    pub(crate) fn reserve(pid: i32, len: usize) -> Result<ShmSlot> {
        if len == 0 || len > 1 << 30 {
            return Err(Errno::EINVAL);
        }
        let pages = len.div_ceil(PAGE_SIZE);
        let mut state = STATE.lock();
        // Shared memory is never more than half of the machine.
        let used_pages = shared_bytes() / PAGE_SIZE;
        if used_pages
            .saturating_add(state.reserved_pages)
            .saturating_add(pages)
            > frame::stats().0 / 2
        {
            return Err(Errno::ENOMEM);
        }
        let existing = state.objects.values().filter(|e| e.creator == pid).count();
        let pos = state
            .reserved_per_pid
            .binary_search_by_key(&pid, |&(p, _)| p);
        let pending = pos.map_or(0, |i| state.reserved_per_pid[i].1);
        if existing + pending >= MAX_PER_PROCESS {
            return Err(Errno::EMFILE);
        }
        match pos {
            Ok(i) => state.reserved_per_pid[i].1 += 1,
            Err(i) => {
                state
                    .reserved_per_pid
                    .try_reserve(1)
                    .map_err(|_| Errno::ENOMEM)?;
                state.reserved_per_pid.insert(i, (pid, 1));
            }
        }
        state.reserved_pages += pages;
        Ok(ShmSlot {
            pid,
            pages,
            active: true,
        })
    }
}

impl Drop for ShmSlot {
    fn drop(&mut self) {
        if self.active {
            STATE.lock().unreserve(self.pid, self.pages);
        }
    }
}

/// Creates a shared-memory object for `pid`, reserving count and page limits atomically.
pub(crate) fn create_for(pid: i32, len: usize) -> Result<u64> {
    let mut slot = ShmSlot::reserve(pid, len)?;
    let mut raw = [0; 8];
    random::fill_seeded(&mut raw)?;
    let memory = SharedMemory::new(len)?;
    loop {
        let id = u64::from_le_bytes(raw);
        if id != 0 {
            let mut state = STATE.lock();
            if !state.objects.contains_key(&id) {
                slot.active = false;
                state.unreserve(slot.pid, slot.pages);
                state.objects.insert(
                    id,
                    Entry {
                        memory,
                        creator: pid,
                    },
                );
                return Ok(id);
            }
        }
        random::fill_seeded(&mut raw)?;
    }
}

/// SHM_CREATE
pub fn create(c: &Call) -> Result<usize> {
    let id = create_for(c.process.pid, c.args[0])?;
    if let Err(e) = c.space().put(c.args[1], &id) {
        let gone = STATE.lock().objects.remove(&id);
        drop(gone);
        return Err(e);
    }
    Ok(0)
}

/// SHM_MAP
pub fn map(c: &Call) -> Result<usize> {
    let id = c.args[0] as u64;
    let memory = STATE
        .lock()
        .objects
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
        let mut state = STATE.lock();
        match state.objects.get(&id) {
            Some(e) if e.creator == c.process.pid => state.objects.remove(&id),
            Some(_) => return Err(Errno::EPERM),
            None => return Err(Errno::ENOENT),
        }
    };
    drop(gone);
    Ok(0)
}

/// Memory in objects that the process has created and not closed.
pub(super) fn created_bytes(pid: i32) -> usize {
    let state = STATE.lock();
    let own = state.objects.values().filter(|e| e.creator == pid);
    own.map(|e| e.memory.len()).sum()
}

/// Drops what an ended process has created.
pub(super) fn forget_all(pid: i32) {
    let gone: Vec<Entry> = {
        let mut state = STATE.lock();
        let ids: Vec<u64> = state
            .objects
            .iter()
            .filter(|(_, e)| e.creator == pid)
            .map(|(&id, _)| id)
            .collect();
        ids.iter()
            .filter_map(|id| state.objects.remove(id))
            .collect()
    };
    drop(gone);
}
