//! Memory shared between processes. One creates it and hands the [`id`] to the
//! other, which opens it. The id is random, and knowing it is what grants
//! access.
//!
//! [`id`]: SharedMemory::id
//!
//! The other side can change the bytes at any time. Agree on whose turn it is
//! through a socket or a pipe, and never trust what is read: copy a value out
//! before checking it.

use core::fmt;

use crate::abi::PAGE_SIZE;
use crate::{Errno, Result, back};

#[cfg(not(target_os = "none"))]
static CREATED: crate::sync::Mutex<alloc::vec::Vec<u64>> =
    crate::sync::Mutex::new(alloc::vec::Vec::new());

/// Remove what this process created and did not drop, which the Ferrite kernel
/// does by itself.
pub(crate) fn release_at_exit() {
    #[cfg(not(target_os = "none"))]
    if let Ok(mut ids) = CREATED.try_lock() {
        ids.drain(..).for_each(back::shm_close);
    }
}

/// A mapping of shared memory, readable and writable.
pub struct SharedMemory {
    id: u64,
    ptr: *mut u8,
    len: usize,
    creator: bool,
}

// SAFETY: the mapping belongs to the process, not to a thread.
unsafe impl Send for SharedMemory {}
// SAFETY: a shared reference only reads.
unsafe impl Sync for SharedMemory {}

impl SharedMemory {
    /// New memory of `len` bytes, filled with zeros. `len` must not be 0.
    pub fn create(len: usize) -> Result<SharedMemory> {
        if len == 0 || len > isize::MAX as usize {
            return Err(Errno::EINVAL);
        }
        let (id, map) = back::shm_create(len)?;
        #[cfg(not(target_os = "none"))]
        {
            crate::exit::register();
            if let Ok(mut ids) = CREATED.lock() {
                ids.push(id);
            }
        }
        Ok(SharedMemory {
            id,
            ptr: map.ptr,
            // The kernel may map whole pages, the creator asked for `len`.
            len: len.min(map.len),
            creator: true,
        })
    }

    /// Map memory that another process created. Its length may be the
    /// creator's rounded up to whole pages, so agree on exact sizes.
    pub fn open(id: u64) -> Result<SharedMemory> {
        let map = back::shm_open(id)?;
        if map.len > isize::MAX as usize {
            return Err(Errno::ENOMEM);
        }
        Ok(SharedMemory {
            id,
            ptr: map.ptr,
            len: map.len,
            creator: false,
        })
    }

    /// The number to give to the other process.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The length in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Never true, mappings have at least one byte.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The start of the mapping, page aligned.
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr
    }

    /// The start of the mapping, page aligned.
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr
    }

    /// The bytes. See the warning about the other side above.
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: the mapping is `len` readable bytes and lives as long as
        // `self`.
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// The bytes, writable.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: as above, and `self` is borrowed mutably.
        unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    /// The memory as 32 bit words, for pixels. A rest of less than 4 bytes is
    /// left out.
    pub fn as_u32_slice(&self) -> &[u32] {
        // SAFETY: page aligned, and within the mapping.
        unsafe { core::slice::from_raw_parts(self.ptr.cast(), self.len / 4) }
    }

    /// The memory as writable 32 bit words.
    pub fn as_u32_mut_slice(&mut self) -> &mut [u32] {
        // SAFETY: as above, and `self` is borrowed mutably.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.cast(), self.len / 4) }
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        // The mapping is whole pages, also when fewer bytes were asked for.
        let len = self.len.next_multiple_of(PAGE_SIZE);
        // SAFETY: every slice borrowed from `self` has ended.
        let _ = unsafe { back::unmap(self.ptr, len) };
        if self.creator {
            back::shm_close(self.id);
            #[cfg(not(target_os = "none"))]
            if let Ok(mut ids) = CREATED.lock() {
                ids.retain(|&id| id != self.id);
            }
        }
    }
}

impl fmt::Debug for SharedMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The id grants access, so it is not printed.
        write!(f, "SharedMemory({} bytes)", self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_mappings_see_the_same_bytes() {
        let mut a = SharedMemory::create(10_001).unwrap();
        assert_eq!(a.len(), 10_001);
        assert!(a.as_slice().iter().all(|&b| b == 0));
        let mut b = SharedMemory::open(a.id()).unwrap();
        a.as_mut_slice()[10_000] = 7;
        assert_eq!(b.as_slice()[10_000], 7);
        b.as_u32_mut_slice()[0] = 0x0403_0201;
        assert_eq!(a.as_slice()[..4], [1, 2, 3, 4]);
        assert_eq!(a.as_u32_slice().len(), 2500);
        assert_ne!(a.id(), SharedMemory::create(1).unwrap().id());

        let id = a.id();
        drop(a);
        // The mapping outlives the creator, new ones are not possible.
        assert_eq!(b.as_slice()[10_000], 7);
        assert_eq!(SharedMemory::open(id).err(), Some(Errno::ENOENT));
    }

    #[test]
    fn impossible_requests_are_errors() {
        assert_eq!(SharedMemory::create(0).err(), Some(Errno::EINVAL));
        assert_eq!(SharedMemory::open(1).err(), Some(Errno::ENOENT));
    }
}
