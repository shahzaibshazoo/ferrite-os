//! Address space of a program: which ranges exist, what backs them, and safe copies in and out.
//!
//! The kernel never uses program addresses directly. It looks up the page and works on it through
//! the linear map, so a bad pointer is an error and not a fault.

use super::paging::{Kind, Mapping, Prot, UserTable};
use super::{PAGE_SIZE, frame, page_up, phys_to_virt};
use crate::arch::sync_icache;
use crate::sync::SpinLock;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use fe_abi::{Errno, Result, USER_END, USER_MMAP_BASE, USER_STACK_SIZE, USER_STACK_TOP};

/// Memory that several programs can map, for example the pixels of a window.
pub struct SharedMemory {
    pages: Vec<u64>,
    len: usize,
}

/// All pages in shared memory objects, for statistics.
static SHARED_PAGES: AtomicUsize = AtomicUsize::new(0);

impl SharedMemory {
    /// Zero filled memory of at least `len` bytes.
    pub fn new(len: usize) -> Result<Arc<SharedMemory>> {
        if len == 0 || len > 1 << 30 {
            return Err(Errno::EINVAL);
        }
        let count = len.div_ceil(PAGE_SIZE);
        let mut s = SharedMemory {
            pages: Vec::new(),
            len,
        };
        s.pages
            .try_reserve_exact(count)
            .map_err(|_| Errno::ENOMEM)?;
        for _ in 0..count {
            // Pages that exist already are freed when `s` is dropped.
            s.pages.push(frame::alloc_user().ok_or(Errno::ENOMEM)?);
            SHARED_PAGES.fetch_add(1, Ordering::Relaxed);
        }
        Ok(Arc::new(s))
    }

    pub fn len(&self) -> usize {
        self.len
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        SHARED_PAGES.fetch_sub(self.pages.len(), Ordering::Relaxed);
        for &p in &self.pages {
            // SAFETY: no address space maps the object any more, because each mapping holds a reference.
            unsafe { frame::free(p, 0) };
        }
    }
}

pub fn shared_bytes() -> usize {
    SHARED_PAGES.load(Ordering::Relaxed) * PAGE_SIZE
}

#[derive(Clone)]
pub enum Backing {
    /// Private memory, pages appear zero filled on first use.
    Anonymous,
    Shared(Arc<SharedMemory>),
    /// Physical memory that always exists: file data in the ramdisk or the frame buffer.
    Physical {
        phys: u64,
        uncached: bool,
    },
}

#[derive(Clone)]
struct Area {
    end: usize,
    /// False for a guard range without any access.
    read: bool,
    prot: Prot,
    backing: Backing,
}

struct Inner {
    table: UserTable,
    /// Areas by start address. They never overlap.
    areas: BTreeMap<usize, Area>,
    /// Pages that belong to this space alone.
    owned: usize,
}

pub struct AddressSpace {
    inner: SpinLock<Inner>,
    ttbr: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// Unmapping gives the lock back after this many pages, so that interrupts are not held up.
const BATCH: usize = 64;
/// Large areas get this many pages at once when one of them is touched.
const FAULT_AROUND: usize = 16;

impl Inner {
    fn area(&self, va: usize) -> Option<(usize, &Area)> {
        let (&start, a) = self.areas.range(..=va).next_back()?;
        (va < a.end).then_some((start, a))
    }

    fn is_free(&self, start: usize, end: usize) -> bool {
        self.areas
            .range(..end)
            .next_back()
            .is_none_or(|(_, a)| a.end <= start)
    }

    /// Lowest free range at or above the start of the mapping area. One page stays free
    /// between two areas, so that running over the end of one is noticed.
    fn find_room(&self, len: usize) -> Option<usize> {
        let mut at = USER_MMAP_BASE;
        for (&start, a) in self.areas.range(USER_MMAP_BASE..) {
            if start >= at + len + PAGE_SIZE {
                break;
            }
            at = a.end + PAGE_SIZE;
        }
        (at + len <= USER_STACK_TOP - 2 * USER_STACK_SIZE).then_some(at)
    }

    /// Makes sure that the page is there and allows the access.
    fn page(&mut self, va: usize, access: Access) -> Result<Mapping> {
        let va = va & !(PAGE_SIZE - 1);
        let (start, area) = self.area(va).ok_or(Errno::EFAULT)?;
        let allowed = area.read
            && match access {
                Access::Read => true,
                Access::Write => area.prot.write,
                Access::Execute => area.prot.exec,
            };
        if !allowed {
            return Err(Errno::EFAULT);
        }
        if let Some(m) = self.table.lookup(va) {
            return Ok(m);
        }
        let (end, prot) = (area.end, area.prot);
        if !matches!(area.backing, Backing::Anonymous) {
            return Err(Errno::EFAULT);
        }
        let phys = frame::alloc_user().ok_or(Errno::ENOMEM)?;
        if !self.table.map(va, phys, prot, Kind::Owned) {
            // SAFETY: allocated above and not mapped.
            unsafe { frame::free(phys, 0) };
            return Err(Errno::ENOMEM);
        }
        self.owned += 1;
        if end - start >= 4 * FAULT_AROUND * PAGE_SIZE {
            let chunk = va & !(FAULT_AROUND * PAGE_SIZE - 1);
            let first = chunk.max(start);
            let last = (chunk + FAULT_AROUND * PAGE_SIZE).min(end);
            for other in (first..last).step_by(PAGE_SIZE) {
                if self.table.lookup(other).is_none() {
                    let Some(p) = frame::alloc_user() else { break };
                    if !self.table.map(other, p, prot, Kind::Owned) {
                        // SAFETY: allocated above and not mapped.
                        unsafe { frame::free(p, 0) };
                        break;
                    }
                    self.owned += 1;
                }
            }
        }
        self.table.publish();
        Ok(Mapping {
            phys,
            prot,
            owned: true,
        })
    }

    /// Splits the area that contains `at`, so that an area boundary lies there.
    fn split(&mut self, at: usize) {
        let Some((start, area)) = self.area(at) else {
            return;
        };
        if start == at {
            return;
        }
        let mut upper = area.clone();
        if let Backing::Physical { phys, .. } = &mut upper.backing {
            *phys += (at - start) as u64;
        }
        if let Some(lower) = self.areas.get_mut(&start) {
            lower.end = at;
        }
        self.areas.insert(at, upper);
    }

    /// Unmaps the pages of a range and returns where it stopped after `BATCH` pages.
    fn release(&mut self, start: usize, end: usize) -> usize {
        let mut freed = [0u64; BATCH];
        let mut count = 0;
        let mut va = start;
        while va < end && count < BATCH {
            if !self.table.has_table(va) {
                va = (va + (2 << 20)) & !((2 << 20) - 1);
                continue;
            }
            if let Some(m) = self.table.unmap(va)
                && m.owned
            {
                freed[count] = m.phys;
                count += 1;
            }
            va += PAGE_SIZE;
        }
        let va = va.min(end);
        self.table.flush();
        self.owned -= count;
        for &p in &freed[..count] {
            // SAFETY: the page was owned by this space, and no core can reach it after the flush.
            unsafe { frame::free(p, 0) };
        }
        va
    }
}

fn check_range(start: usize, len: usize) -> Result<usize> {
    let end = start.checked_add(len).ok_or(Errno::EINVAL)?;
    if len == 0 || !start.is_multiple_of(PAGE_SIZE) || end > USER_END {
        return Err(Errno::EINVAL);
    }
    Ok(page_up(end))
}

impl AddressSpace {
    pub fn new() -> Result<Arc<AddressSpace>> {
        let table = UserTable::new().ok_or(Errno::ENOMEM)?;
        Ok(Arc::new(AddressSpace {
            ttbr: table.ttbr(),
            inner: SpinLock::new(Inner {
                table,
                areas: BTreeMap::new(),
                owned: 0,
            }),
        }))
    }

    /// Value for the translation table register.
    pub fn ttbr(&self) -> u64 {
        self.ttbr
    }

    /// Bytes of private memory in use.
    pub fn owned_bytes(&self) -> usize {
        self.inner.lock().owned * PAGE_SIZE
    }

    /// Creates an area at a fixed address or anywhere. `prot` of `None` makes a guard area without access.
    pub fn map(
        &self,
        at: Option<usize>,
        len: usize,
        prot: Option<Prot>,
        backing: Backing,
    ) -> Result<usize> {
        if len == 0 || len > USER_END / 2 {
            return Err(Errno::EINVAL);
        }
        let len = page_up(len);
        let mut s = self.inner.lock();
        let start = match at {
            Some(a) => {
                let end = check_range(a, len)?;
                if !s.is_free(a, end) {
                    return Err(Errno::EEXIST);
                }
                a
            }
            None => s.find_room(len).ok_or(Errno::ENOMEM)?,
        };
        let access = prot.unwrap_or_default();
        let shared = match &backing {
            Backing::Shared(m) => Some(m.clone()),
            _ => None,
        };
        let physical = match backing {
            Backing::Physical { phys, uncached } => Some((phys, uncached)),
            _ => None,
        };
        if let Some(m) = &shared
            && len > page_up(m.len)
        {
            return Err(Errno::EINVAL);
        }
        s.areas.insert(
            start,
            Area {
                end: start + len,
                read: prot.is_some(),
                prot: access,
                backing,
            },
        );
        // Everything that exists already is mapped at once.
        let mut ok = true;
        for i in 0..len / PAGE_SIZE {
            let va = start + i * PAGE_SIZE;
            ok = match (&shared, physical) {
                (Some(m), _) => s.table.map(va, m.pages[i], access, Kind::Borrowed),
                (_, Some((phys, uncached))) => {
                    let kind = if uncached {
                        Kind::BorrowedUncached
                    } else {
                        Kind::Borrowed
                    };
                    s.table
                        .map(va, phys + (i * PAGE_SIZE) as u64, access, kind)
                }
                _ => break,
            };
            if !ok {
                break;
            }
        }
        s.table.publish();
        drop(s);
        if !ok {
            let _ = self.unmap(start, len);
            return Err(Errno::ENOMEM);
        }
        Ok(start)
    }

    /// Removes everything in the range. Parts that are not mapped are ignored.
    pub fn unmap(&self, start: usize, len: usize) -> Result<()> {
        let end = check_range(start, len)?;
        let mut list = Vec::new();
        {
            let mut s = self.inner.lock();
            s.split(start);
            s.split(end);
            for (&at, a) in s.areas.range_mut(start..end) {
                // No new page can appear, but the range stays taken until the old ones are gone.
                a.read = false;
                list.push((at, a.end));
            }
        }
        for &(at, end) in &list {
            let mut at = at;
            while at < end {
                at = self.inner.lock().release(at, end);
            }
        }
        for (at, _) in list {
            // Shared memory is released here, after its pages are unmapped and without the lock.
            let gone = self.inner.lock().areas.remove(&at);
            drop(gone);
        }
        Ok(())
    }

    pub fn protect(&self, start: usize, len: usize, prot: Option<Prot>) -> Result<()> {
        let end = check_range(start, len)?;
        let mut s = self.inner.lock();
        // The whole range must be mapped.
        let mut at = start;
        while at < end {
            let area = s.area(at).ok_or(Errno::ENOMEM)?.1;
            // File data in the ramdisk is shared by all programs.
            if prot.is_some_and(|p| p.write)
                && matches!(area.backing, Backing::Physical { uncached: false, .. })
            {
                return Err(Errno::EACCES);
            }
            at = area.end;
        }
        s.split(start);
        s.split(end);
        let access = prot.unwrap_or_default();
        for (_, a) in s.areas.range_mut(start..end) {
            a.prot = access;
            a.read = prot.is_some();
        }
        let mut drop_pages = Vec::new();
        for va in (start..end).step_by(PAGE_SIZE) {
            if prot.is_some() {
                s.table.protect(va, access);
                if access.exec
                    && let Some(m) = s.table.lookup(va)
                {
                    sync_icache(phys_to_virt(m.phys), PAGE_SIZE);
                }
            } else if let Some(m) = s.table.unmap(va)
                && m.owned
            {
                // The table format has no page without read access, so the page goes away.
                drop_pages.push(m.phys);
            }
        }
        s.table.flush();
        s.owned -= drop_pages.len();
        drop(s);
        for p in drop_pages {
            // SAFETY: unmapped and flushed above.
            unsafe { frame::free(p, 0) };
        }
        Ok(())
    }

    /// Handles a page fault of the program. An error means the program did something that is not allowed.
    pub fn fault(&self, va: usize, access: Access) -> Result<()> {
        if va >= USER_END {
            return Err(Errno::EFAULT);
        }
        self.inner.lock().page(va, access).map(|_| ())
    }

    /// Removes all areas and pages. Called when the last thread of a program ends.
    pub fn clear(&self) {
        let _ = self.unmap(0, USER_END);
    }

    /// Runs `each` on the pieces of a user range, one page at most, with a pointer the kernel can use.
    fn pieces(
        &self,
        va: usize,
        len: usize,
        access: Access,
        mut each: impl FnMut(*mut u8, usize, usize),
    ) -> Result<()> {
        let end = va.checked_add(len).ok_or(Errno::EFAULT)?;
        if end > USER_END {
            return Err(Errno::EFAULT);
        }
        let mut done = 0;
        while done < len {
            let at = va + done;
            let n = (PAGE_SIZE - at % PAGE_SIZE).min(len - done);
            let mut s = self.inner.lock();
            let m = s.page(at, access)?;
            // The lock keeps the page mapped while it is used.
            each(
                (phys_to_virt(m.phys) + at % PAGE_SIZE) as *mut u8,
                done,
                n,
            );
            done += n;
        }
        Ok(())
    }

    /// Copies from the program.
    pub fn read(&self, va: usize, buf: &mut [u8]) -> Result<()> {
        let dst = buf.as_mut_ptr();
        self.pieces(va, buf.len(), Access::Read, |p, at, n| {
            // SAFETY: `p` is valid for `n` bytes, and `at + n` is within `buf`.
            unsafe { core::ptr::copy_nonoverlapping(p, dst.add(at), n) }
        })
    }

    /// Copies to the program.
    pub fn write(&self, va: usize, data: &[u8]) -> Result<()> {
        self.pieces(va, data.len(), Access::Write, |p, at, n| {
            // SAFETY: as in `read`.
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr().add(at), p, n) }
        })
    }

    /// Reads one plain struct of the interface.
    pub fn get<T: Copy>(&self, va: usize) -> Result<T> {
        let mut v = core::mem::MaybeUninit::<T>::zeroed();
        // SAFETY: the bytes of `v` are initialised with zeros and any bytes are written over them. Callers only
        // use structs from fe-abi without invalid bit patterns.
        unsafe {
            let bytes =
                core::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, size_of::<T>());
            self.read(va, bytes)?;
            Ok(v.assume_init())
        }
    }

    /// Writes one plain struct of the interface.
    pub fn put<T: Copy>(&self, va: usize, value: &T) -> Result<()> {
        // SAFETY: structs of the interface have no hidden padding, so all bytes are initialised.
        let bytes = unsafe {
            core::slice::from_raw_parts(value as *const T as *const u8, size_of::<T>())
        };
        self.write(va, bytes)
    }

    /// Reads a block of bytes of limited size.
    pub fn read_vec(&self, va: usize, len: usize, max: usize) -> Result<Vec<u8>> {
        if len > max {
            return Err(Errno::EINVAL);
        }
        let mut v = Vec::new();
        v.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
        v.resize(len, 0);
        self.read(va, &mut v)?;
        Ok(v)
    }

    pub fn read_string(&self, va: usize, len: usize, max: usize) -> Result<String> {
        if len > max {
            return Err(Errno::ENAMETOOLONG);
        }
        String::from_utf8(self.read_vec(va, len, max)?).map_err(|_| Errno::EINVAL)
    }

    /// Runs `f` on an aligned 32 bit value while its page cannot go away.
    pub fn with_u32<R>(
        &self,
        va: usize,
        f: impl FnOnce(&core::sync::atomic::AtomicU32) -> R,
    ) -> Result<R> {
        if !va.is_multiple_of(4) || va >= USER_END {
            return Err(Errno::EFAULT);
        }
        let mut s = self.inner.lock();
        let m = s.page(va, Access::Write)?;
        // SAFETY: aligned, mapped and kept by the lock. Programs only change it with plain or atomic stores.
        let v = unsafe {
            &*((phys_to_virt(m.phys) + va % PAGE_SIZE) as *const core::sync::atomic::AtomicU32)
        };
        Ok(f(v))
    }

    /// Physical address behind a program address, the same for all programs that share the page.
    pub fn physical(&self, va: usize) -> Result<u64> {
        let m = self.inner.lock().page(va, Access::Read)?;
        Ok(m.phys + (va % PAGE_SIZE) as u64)
    }

    /// Fills memory of a new program, also where the program itself may only read.
    pub fn load(&self, va: usize, data: &[u8], exec: bool) -> Result<()> {
        self.pieces(va, data.len(), Access::Read, |p, at, n| {
            // SAFETY: as in `read`. The page belongs to the new space alone.
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr().add(at), p, n) };
            if exec {
                sync_icache(p as usize, n);
            }
        })
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        self.clear();
    }
}
