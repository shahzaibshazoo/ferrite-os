//! Address space of a program: which ranges exist, what backs them, and safe copies in and out.
//!
//! The kernel never uses program addresses directly. It looks up the page and works on it through
//! the linear map, so a bad pointer is an error and not a fault.

use super::paging::{Kind, Prot, UserTable};
use super::{PAGE_SIZE, frame, page_up, phys_to_virt};
use crate::arch::sync_icache;
use crate::sync::{SleepLock, SpinLock};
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

    pub fn read_at(&self, offset: usize, dst: &mut [u8]) -> usize {
        if offset >= self.len {
            return 0;
        }
        let n = dst.len().min(self.len - offset);
        let mut done = 0;
        while done < n {
            let at = offset + done;
            let page = self.pages[at / PAGE_SIZE];
            let off = at % PAGE_SIZE;
            let take = (PAGE_SIZE - off).min(n - done);
            // SAFETY: `page` is owned by this SharedMemory for the duration of `&self`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (phys_to_virt(page) + off) as *const u8,
                    dst.as_mut_ptr().add(done),
                    take,
                );
            }
            done += take;
        }
        n
    }

    pub fn write_at(&self, offset: usize, src: &[u8]) -> usize {
        if offset >= self.len {
            return 0;
        }
        let n = src.len().min(self.len - offset);
        let mut done = 0;
        while done < n {
            let at = offset + done;
            let page = self.pages[at / PAGE_SIZE];
            let off = at % PAGE_SIZE;
            let take = (PAGE_SIZE - off).min(n - done);
            // SAFETY: `page` is owned by this SharedMemory for the duration of `&self`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    src.as_ptr().add(done),
                    (phys_to_virt(page) + off) as *mut u8,
                    take,
                );
            }
            done += take;
        }
        n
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

/// Counts active user-space areas mapped against an external resource such as the frame buffer.
pub struct MappingCount(Arc<AtomicUsize>);

/// Held by an `Area` while it maps a tracked resource. Cloning on split increments the count;
/// dropping after pages are unmapped and TLB-flushed decrements it with release ordering.
pub struct MappingGuard(Arc<AtomicUsize>);

impl MappingCount {
    pub fn new() -> MappingCount {
        MappingCount(Arc::new(AtomicUsize::new(0)))
    }

    pub fn count(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    pub fn guard(&self) -> MappingGuard {
        self.0.fetch_add(1, Ordering::Relaxed);
        MappingGuard(self.0.clone())
    }
}

impl Clone for MappingGuard {
    fn clone(&self) -> MappingGuard {
        self.0.fetch_add(1, Ordering::Relaxed);
        MappingGuard(self.0.clone())
    }
}

impl Drop for MappingGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

#[derive(Clone)]
struct Area {
    end: usize,
    /// None for a range without any access.
    prot: Option<Prot>,
    backing: Backing,
    _guard: Option<MappingGuard>,
}

struct Inner {
    table: UserTable,
    /// Areas by start address. They never overlap.
    areas: BTreeMap<usize, Area>,
    /// Pages that belong to this space alone.
    owned: usize,
    /// Pages of shared memory in areas.
    shared: usize,
    /// Real user id charged for areas in this address space (0 is uncapped).
    owner_uid: u32,
}

impl Drop for Inner {
    fn drop(&mut self) {
        release_user_areas(self.owner_uid, self.areas.len());
    }
}

pub struct AddressSpace {
    /// Held by everything that adds, changes or removes areas, from the first step to the last. The
    /// lock below is released in between. Taken after the lock of the screen, never while holding `inner`.
    layout: SleepLock<()>,
    inner: SpinLock<Inner>,
    ttbr: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// Interrupts are masked while the inner lock is held, so work on a range stops after this many pages.
const BATCH: usize = 64;
/// The same for pages that only have to be looked at.
const VISITS: usize = 512;
/// Large areas get this many pages at once when one of them is touched.
const FAULT_AROUND: usize = 16;
/// Every area costs memory of the kernel.
const MAX_AREAS: usize = 4096;
/// Total mapped areas one non-root user may hold across all processes.
const MAX_USER_AREAS: usize = 8192;

static USER_AREAS: SpinLock<BTreeMap<u32, usize>> = SpinLock::new(BTreeMap::new());

fn reserve_user_areas(uid: u32, count: usize) -> Result<()> {
    if uid == 0 || count == 0 {
        return Ok(());
    }
    let mut map = USER_AREAS.lock();
    let cur = map.get(&uid).copied().unwrap_or(0);
    if cur.saturating_add(count) > MAX_USER_AREAS {
        return Err(Errno::ENOMEM);
    }
    map.insert(uid, cur + count);
    Ok(())
}

fn release_user_areas(uid: u32, count: usize) {
    if uid == 0 || count == 0 {
        return;
    }
    let mut map = USER_AREAS.lock();
    if let Some(cur) = map.get_mut(&uid) {
        *cur = cur.saturating_sub(count);
        if *cur == 0 {
            map.remove(&uid);
        }
    }
}

/// A page for an area with these rights.
fn new_page(prot: Prot) -> Option<u64> {
    let phys = frame::alloc_user()?;
    if prot.exec {
        // The instruction caches may still know what the page contained before.
        sync_icache(phys_to_virt(phys), PAGE_SIZE);
    }
    Some(phys)
}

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

    /// Makes sure that the page is there and allows the access. Returns its physical address.
    fn page(&mut self, va: usize, access: Access) -> Result<u64> {
        let va = va & !(PAGE_SIZE - 1);
        let (start, area) = self.area(va).ok_or(Errno::EFAULT)?;
        let prot = area.prot.ok_or(Errno::EFAULT)?;
        let allowed = match access {
            Access::Read => true,
            Access::Write => prot.write,
            Access::Execute => prot.exec,
        };
        if !allowed {
            return Err(Errno::EFAULT);
        }
        if let Some(m) = self.table.lookup(va) {
            return Ok(m.phys);
        }
        let end = area.end;
        if !matches!(area.backing, Backing::Anonymous) {
            return Err(Errno::EFAULT);
        }
        let phys = self.add_page(va, prot).ok_or(Errno::ENOMEM)?;
        if end - start >= 4 * FAULT_AROUND * PAGE_SIZE {
            let chunk = va & !(FAULT_AROUND * PAGE_SIZE - 1);
            let first = chunk.max(start);
            let last = (chunk + FAULT_AROUND * PAGE_SIZE).min(end);
            for other in (first..last).step_by(PAGE_SIZE) {
                if self.table.lookup(other).is_none() && self.add_page(other, prot).is_none() {
                    break;
                }
            }
        }
        self.table.publish();
        Ok(phys)
    }

    fn add_page(&mut self, va: usize, prot: Prot) -> Option<u64> {
        let phys = new_page(prot)?;
        if !self.table.map(va, phys, Some(prot), Kind::Owned) {
            // SAFETY: allocated above and not mapped.
            unsafe { frame::free(phys, 0) };
            return None;
        }
        self.owned += 1;
        Some(phys)
    }

    /// Whether an area boundary would have to be added at the address.
    fn cuts(&self, at: usize) -> bool {
        self.area(at).is_some_and(|(start, _)| start != at)
    }

    /// Splits areas so that the range starts and ends at area boundaries.
    fn split_range(&mut self, start: usize, end: usize) -> Result<()> {
        let more = self.cuts(start) as usize + self.cuts(end) as usize;
        if more > 0 {
            if self.areas.len() + more > MAX_AREAS {
                return Err(Errno::ENOMEM);
            }
            reserve_user_areas(self.owner_uid, more)?;
        }
        self.split(start);
        self.split(end);
        Ok(())
    }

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

    /// Unmaps the pages of a range and returns where it stopped.
    fn release(&mut self, start: usize, end: usize) -> usize {
        let mut freed = [0u64; BATCH];
        let mut count = 0;
        let mut va = start;
        for _ in 0..VISITS {
            if va >= end || count == BATCH {
                break;
            }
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
        self.table.flush();
        self.owned -= count;
        for &p in &freed[..count] {
            // SAFETY: the page was owned by this space, and no core can reach it after the flush.
            unsafe { frame::free(p, 0) };
        }
        va.min(end)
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
        Self::new_for(0)
    }

    pub fn new_for(owner_uid: u32) -> Result<Arc<AddressSpace>> {
        let table = UserTable::new().ok_or(Errno::ENOMEM)?;
        Ok(Arc::new(AddressSpace {
            ttbr: table.ttbr(),
            layout: SleepLock::new(()),
            inner: SpinLock::new(Inner {
                table,
                areas: BTreeMap::new(),
                owned: 0,
                shared: 0,
                owner_uid,
            }),
        }))
    }

    /// Value for the translation table register.
    pub fn ttbr(&self) -> u64 {
        self.ttbr
    }

    /// Bytes of private memory in use, with the page tables.
    pub fn owned_bytes(&self) -> usize {
        let s = self.inner.lock();
        (s.owned + s.table.pages()) * PAGE_SIZE
    }

    /// Bytes of shared memory that are mapped here.
    pub fn shared_bytes(&self) -> usize {
        self.inner.lock().shared * PAGE_SIZE
    }

    /// Lowest free range at or above the start of the mapping area. One page stays free between two
    /// areas, so that running over the end of one is noticed. Needs the layout lock.
    fn find_room(&self, len: usize) -> Option<usize> {
        let mut at = USER_MMAP_BASE;
        let mut from = USER_MMAP_BASE;
        'search: loop {
            let s = self.inner.lock();
            let mut seen = 0;
            for (&start, a) in s.areas.range(from..).take(VISITS) {
                if start >= at + len + PAGE_SIZE {
                    break 'search;
                }
                at = a.end + PAGE_SIZE;
                from = start + 1;
                seen += 1;
            }
            if seen < VISITS {
                break;
            }
        }
        (at + len <= USER_STACK_TOP - 2 * USER_STACK_SIZE).then_some(at)
    }

    /// Creates an area at a fixed address or anywhere. `prot` of `None` makes a guard area without access.
    pub fn map(
        &self,
        at: Option<usize>,
        len: usize,
        prot: Option<Prot>,
        backing: Backing,
    ) -> Result<usize> {
        self.map_inner(at, len, prot, backing, None)
    }

    /// Creates a mapped area that holds `guard` until every page of the area is unmapped and flushed.
    pub fn map_guarded(
        &self,
        at: Option<usize>,
        len: usize,
        prot: Option<Prot>,
        backing: Backing,
        guard: MappingGuard,
    ) -> Result<usize> {
        self.map_inner(at, len, prot, backing, Some(guard))
    }

    fn map_inner(
        &self,
        at: Option<usize>,
        len: usize,
        prot: Option<Prot>,
        backing: Backing,
        guard: Option<MappingGuard>,
    ) -> Result<usize> {
        if len == 0 || len > USER_END / 2 {
            return Err(Errno::EINVAL);
        }
        let len = page_up(len);
        if let Backing::Shared(m) = &backing
            && len > page_up(m.len)
        {
            return Err(Errno::EINVAL);
        }
        let _layout = self.layout.lock();
        let start = match at {
            Some(a) => {
                let end = check_range(a, len)?;
                if !self.inner.lock().is_free(a, end) {
                    return Err(Errno::EEXIST);
                }
                a
            }
            None => self.find_room(len).ok_or(Errno::ENOMEM)?,
        };
        {
            let mut s = self.inner.lock();
            if s.areas.len() >= MAX_AREAS {
                return Err(Errno::ENOMEM);
            }
            reserve_user_areas(s.owner_uid, 1)?;
            let area = Area {
                end: start + len,
                prot,
                backing: backing.clone(),
                _guard: guard,
            };
            s.areas.insert(start, area);
            if matches!(backing, Backing::Shared(_)) {
                s.shared += len / PAGE_SIZE;
            }
        }
        // Everything that exists already is mapped at once.
        let count = match backing {
            Backing::Anonymous => 0,
            _ => len / PAGE_SIZE,
        };
        for first in (0..count).step_by(BATCH) {
            let mut s = self.inner.lock();
            for i in first..(first + BATCH).min(count) {
                let (phys, kind) = match &backing {
                    Backing::Shared(m) => (m.pages[i], Kind::Borrowed),
                    Backing::Physical { phys, uncached } => (
                        phys + (i * PAGE_SIZE) as u64,
                        if *uncached {
                            Kind::BorrowedUncached
                        } else {
                            Kind::Borrowed
                        },
                    ),
                    Backing::Anonymous => break,
                };
                if !s.table.map(start + i * PAGE_SIZE, phys, prot, kind) {
                    drop(s);
                    let _ = self.remove(start, start + len);
                    return Err(Errno::ENOMEM);
                }
            }
            s.table.publish();
        }
        Ok(start)
    }

    /// Removes everything in the range. Parts that are not mapped are ignored.
    pub fn unmap(&self, start: usize, len: usize) -> Result<()> {
        let end = check_range(start, len)?;
        let _layout = self.layout.lock();
        self.remove(start, end)
    }

    /// The work of `unmap`. Needs the layout lock.
    fn remove(&self, start: usize, end: usize) -> Result<()> {
        self.inner.lock().split_range(start, end)?;
        loop {
            let (at, stop) = {
                let mut s = self.inner.lock();
                let Some((&at, a)) = s.areas.range_mut(start..end).next() else {
                    return Ok(());
                };
                // No new page can appear, but the range stays taken until the old ones are gone.
                a.prot = None;
                (at, a.end)
            };
            let mut next = at;
            while next < stop {
                next = self.inner.lock().release(next, stop);
            }
            let gone = {
                let mut s = self.inner.lock();
                let gone = s.areas.remove(&at);
                if let Some(a) = &gone {
                    release_user_areas(s.owner_uid, 1);
                    if matches!(a.backing, Backing::Shared(_)) {
                        s.shared -= (stop - at) / PAGE_SIZE;
                    }
                }
                gone
            };
            // Shared memory may be freed here, after its pages are unmapped and without the inner lock.
            drop(gone);
        }
    }

    /// Changes the rights of a range, which must be mapped completely. Without any access the content stays.
    pub fn protect(&self, start: usize, len: usize, prot: Option<Prot>) -> Result<()> {
        let end = check_range(start, len)?;
        let _layout = self.layout.lock();
        let mut at = start;
        while at < end {
            let s = self.inner.lock();
            for _ in 0..VISITS {
                if at >= end {
                    break;
                }
                let area = s.area(at).ok_or(Errno::ENOMEM)?.1;
                // File data in the ramdisk is shared by all programs.
                if prot.is_some_and(|p| p.write)
                    && matches!(
                        area.backing,
                        Backing::Physical {
                            uncached: false,
                            ..
                        }
                    )
                {
                    return Err(Errno::EACCES);
                }
                at = area.end;
            }
        }
        self.inner.lock().split_range(start, end)?;
        let mut at = start;
        while at < end {
            // Pages that appear from now on have the new rights.
            let stop = {
                let mut s = self.inner.lock();
                let Some(a) = s.areas.get_mut(&at) else {
                    break;
                };
                a.prot = prot;
                a.end
            };
            while at < stop {
                at = self.protect_some(at, stop, prot);
            }
        }
        Ok(())
    }

    /// Changes pages that exist and returns where it stopped. Needs the layout lock, which keeps the
    /// pages where they are.
    fn protect_some(&self, start: usize, end: usize, prot: Option<Prot>) -> usize {
        let mut found = [0usize; BATCH];
        let mut count = 0;
        let mut va = start;
        {
            let mut s = self.inner.lock();
            for _ in 0..VISITS {
                if va >= end || count == BATCH {
                    break;
                }
                if !s.table.has_table(va) {
                    va = (va + (2 << 20)) & !((2 << 20) - 1);
                    continue;
                }
                if s.table.lookup(va).is_some() {
                    found[count] = va;
                    count += 1;
                }
                va += PAGE_SIZE;
            }
            if prot.is_some_and(|p| p.exec) && count > 0 {
                // Strip WRITE and flush TLBs across cores before syncing icache so no sibling
                // thread can modify the pages concurrently with cache maintenance.
                let ro = Some(Prot {
                    write: false,
                    exec: false,
                });
                let mut pages = [None; BATCH];
                for i in 0..count {
                    let page_va = found[i];
                    pages[i] = s.table.lookup(page_va).map(|m| m.phys);
                    s.table.protect(page_va, ro);
                }
                s.table.flush();
                drop(s);
                for phys in pages[..count].iter().flatten() {
                    sync_icache(phys_to_virt(*phys), PAGE_SIZE);
                }
            }
        }
        let mut s = self.inner.lock();
        for &va in &found[..count] {
            s.table.protect(va, prot);
        }
        s.table.flush();
        va.min(end)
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
            let phys = s.page(at, access)?;
            // The lock keeps the page mapped while it is used.
            each((phys_to_virt(phys) + at % PAGE_SIZE) as *mut u8, done, n);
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

    /// Checks that `[va, va + len)` is mapped and writable without modifying its contents.
    pub fn check_write(&self, va: usize, len: usize) -> Result<()> {
        self.pieces(va, len, Access::Write, |_, _, _| {})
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
            let bytes = core::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, size_of::<T>());
            self.read(va, bytes)?;
            Ok(v.assume_init())
        }
    }

    /// Writes one plain struct of the interface.
    pub fn put<T: Copy>(&self, va: usize, value: &T) -> Result<()> {
        // SAFETY: structs of the interface have no hidden padding, so all bytes are initialised.
        let bytes =
            unsafe { core::slice::from_raw_parts(value as *const T as *const u8, size_of::<T>()) };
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
        let phys = s.page(va, Access::Write)?;
        // SAFETY: aligned, mapped and kept by the lock. Programs only change it with plain or atomic stores.
        let v = unsafe {
            &*((phys_to_virt(phys) + va % PAGE_SIZE) as *const core::sync::atomic::AtomicU32)
        };
        Ok(f(v))
    }

    /// Physical address behind a program address, the same for all programs that share the page.
    pub fn physical(&self, va: usize) -> Result<u64> {
        let phys = self.inner.lock().page(va, Access::Read)?;
        Ok(phys + (va % PAGE_SIZE) as u64)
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
