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
pub(crate) const MAX_PER_USER: usize = 512;

struct Entry {
    memory: Arc<SharedMemory>,
    creator: i32,
    owner_uid: u32,
}

struct ShmState {
    objects: BTreeMap<u64, Entry>,
    reserved_pages: usize,
    /// Pending object reservations per creator pid, sorted by pid.
    reserved_per_pid: Vec<(i32, usize)>,
    /// Pending `(uid, count, pages)` reservations for non-root users, sorted by uid.
    reserved_per_uid: Vec<(u32, usize, usize)>,
}

impl ShmState {
    const fn new() -> ShmState {
        ShmState {
            objects: BTreeMap::new(),
            reserved_pages: 0,
            reserved_per_pid: Vec::new(),
            reserved_per_uid: Vec::new(),
        }
    }

    fn unreserve(&mut self, pid: i32, uid: u32, pages: usize) {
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
        if uid != 0
            && let Ok(i) = self
                .reserved_per_uid
                .binary_search_by_key(&uid, |&(u, _, _)| u)
        {
            self.reserved_per_uid[i].1 -= 1;
            self.reserved_per_uid[i].2 -= pages;
            if self.reserved_per_uid[i].1 == 0 {
                self.reserved_per_uid.remove(i);
            }
        }
    }
}

/// Lock order: `STATE` before `frame::MAIN` (via `frame::stats`).
static STATE: SpinLock<ShmState> = SpinLock::new(ShmState::new());

/// A reserved shared-memory count and page budget, returned on drop unless committed.
pub(crate) struct ShmSlot {
    pid: i32,
    uid: u32,
    pages: usize,
    active: bool,
}

impl ShmSlot {
    pub(crate) fn reserve(pid: i32, len: usize) -> Result<ShmSlot> {
        Self::reserve_for(pid, 0, len)
    }

    pub(crate) fn reserve_for(pid: i32, uid: u32, len: usize) -> Result<ShmSlot> {
        if len == 0 || len > 1 << 30 {
            return Err(Errno::EINVAL);
        }
        let pages = len.div_ceil(PAGE_SIZE);
        let mut state = STATE.lock();
        let total_ram_pages = frame::stats().0;
        // Shared memory is never more than half of the machine.
        let used_pages = shared_bytes() / PAGE_SIZE;
        if used_pages
            .saturating_add(state.reserved_pages)
            .saturating_add(pages)
            > total_ram_pages / 2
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
        let uid_pos = if uid != 0 {
            let mut existing_u = 0usize;
            let mut existing_u_pages = 0usize;
            for e in state.objects.values().filter(|e| e.owner_uid == uid) {
                existing_u += 1;
                existing_u_pages =
                    existing_u_pages.saturating_add(e.memory.len().div_ceil(PAGE_SIZE));
            }
            let upos = state
                .reserved_per_uid
                .binary_search_by_key(&uid, |&(u, _, _)| u);
            let (pending_u, pending_u_pages) = upos.map_or((0, 0), |i| {
                (state.reserved_per_uid[i].1, state.reserved_per_uid[i].2)
            });
            if existing_u + pending_u >= MAX_PER_USER {
                return Err(Errno::EMFILE);
            }
            if existing_u_pages
                .saturating_add(pending_u_pages)
                .saturating_add(pages)
                > total_ram_pages / 4
            {
                return Err(Errno::ENOMEM);
            }
            if upos.is_err() {
                state
                    .reserved_per_uid
                    .try_reserve(1)
                    .map_err(|_| Errno::ENOMEM)?;
            }
            Some(upos)
        } else {
            None
        };
        if pos.is_err() {
            state
                .reserved_per_pid
                .try_reserve(1)
                .map_err(|_| Errno::ENOMEM)?;
        }
        match pos {
            Ok(i) => state.reserved_per_pid[i].1 += 1,
            Err(i) => state.reserved_per_pid.insert(i, (pid, 1)),
        }
        if let Some(upos) = uid_pos {
            match upos {
                Ok(i) => {
                    state.reserved_per_uid[i].1 += 1;
                    state.reserved_per_uid[i].2 += pages;
                }
                Err(i) => state.reserved_per_uid.insert(i, (uid, 1, pages)),
            }
        }
        state.reserved_pages += pages;
        Ok(ShmSlot {
            pid,
            uid,
            pages,
            active: true,
        })
    }
}

impl Drop for ShmSlot {
    fn drop(&mut self) {
        if self.active {
            STATE.lock().unreserve(self.pid, self.uid, self.pages);
        }
    }
}

/// Creates a shared-memory object for `pid`, reserving count and page limits atomically.
pub(crate) fn create_for(pid: i32, len: usize) -> Result<u64> {
    create_for_uid(pid, 0, len)
}

pub(crate) fn create_for_uid(pid: i32, uid: u32, len: usize) -> Result<u64> {
    let mut slot = ShmSlot::reserve_for(pid, uid, len)?;
    let mut raw = [0; 8];
    random::fill_seeded(&mut raw)?;
    let memory = SharedMemory::new(len)?;
    loop {
        let id = u64::from_le_bytes(raw);
        if id != 0 {
            let mut state = STATE.lock();
            if !state.objects.contains_key(&id) {
                slot.active = false;
                state.unreserve(slot.pid, slot.uid, slot.pages);
                state.objects.insert(
                    id,
                    Entry {
                        memory,
                        creator: pid,
                        owner_uid: uid,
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
    let uid = c.process.identity().real_uid;
    let id = create_for_uid(c.process.pid, uid, c.args[0])?;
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
