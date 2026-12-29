//! Page tables: 4 KiB pages, three levels, 39 bit addresses.
//!
//! The kernel table is built once at boot and never changes. Each program has a table of its own.

use super::{PAGE_SIZE, frame, phys_to_virt, virt_to_phys};
use crate::arch::{dsb_ish, dsb_ishst, flush_own_tlb, install_kernel_table, isb, write_reg};
use crate::boot::Region;
use crate::sync::SpinLock;
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

const VALID: u64 = 1;
/// Together with VALID: a table on level 1 and 2, a page on level 3.
const TABLE: u64 = 2;
const DEVICE: u64 = 1 << 2;
const UNCACHED: u64 = 2 << 2;
const USER: u64 = 1 << 6;
const READ_ONLY: u64 = 1 << 7;
const SHARED: u64 = 3 << 8;
const ACCESSED: u64 = 1 << 10;
const NOT_GLOBAL: u64 = 1 << 11;
const NO_EXEC_KERNEL: u64 = 1 << 53;
const NO_EXEC_USER: u64 = 1 << 54;
/// Free for software: the page belongs to the address space and is freed with it.
const OWNED: u64 = 1 << 55;
const ADDRESS: u64 = 0x0000_FFFF_FFFF_F000;

pub const KERNEL_CODE: u64 = VALID | READ_ONLY | SHARED | ACCESSED | NO_EXEC_USER;
pub const KERNEL_CONST: u64 = KERNEL_CODE | NO_EXEC_KERNEL;
pub const KERNEL_DATA: u64 = VALID | SHARED | ACCESSED | NO_EXEC_USER | NO_EXEC_KERNEL;
/// Normal memory without caches, writes may be combined.
pub const KERNEL_UNCACHED: u64 = KERNEL_DATA | UNCACHED;
pub const KERNEL_DEVICE: u64 = KERNEL_DATA | DEVICE;

#[repr(C, align(4096))]
pub struct Table([AtomicU64; 512]);

impl Table {
    #[allow(clippy::declare_interior_mutable_const)]
    const EMPTY: Table = Table([const { AtomicU64::new(0) }; 512]);
}

/// Table of the upper half. The other cores load it in boot.s.
#[unsafe(no_mangle)]
static KERNEL_L1: Table = Table::EMPTY;
/// Lower half of kernel threads.
#[unsafe(no_mangle)]
static EMPTY_L1: Table = Table::EMPTY;

/// Lower tables of the kernel map. Enough for the kernel, the ramdisk and the holes of an 8 GiB board.
const POOL: usize = 40;
static TABLES: [Table; POOL] = [const { Table::EMPTY }; POOL];

/// Builds the kernel table.
pub struct KernelMap {
    used: usize,
}

impl KernelMap {
    pub fn new() -> KernelMap {
        KernelMap { used: 0 }
    }

    fn next_table(&mut self, entry: &AtomicU64) -> &'static Table {
        let old = entry.load(Ordering::Relaxed);
        if old & VALID != 0 {
            assert!(old & TABLE != 0, "kernel map: ranges overlap");
            // SAFETY: table entries of this map only point to entries of TABLES.
            return unsafe { &*(phys_to_virt(old & ADDRESS) as *const Table) };
        }
        let t = &TABLES[self.used];
        self.used += 1;
        entry.store(
            virt_to_phys(t as *const Table as usize) | VALID | TABLE,
            Ordering::Relaxed,
        );
        t
    }

    /// Maps a page aligned physical range with the largest blocks that fit. Ranges must not overlap.
    pub fn add(&mut self, r: Region, flags: u64) {
        let mut at = r.start;
        while at < r.end {
            let left = r.end - at;
            let l1 = &KERNEL_L1.0[(at >> 30) as usize & 511];
            if at.is_multiple_of(1 << 30) && left >= 1 << 30 && l1.load(Ordering::Relaxed) == 0 {
                l1.store(at | flags, Ordering::Relaxed);
                at += 1 << 30;
                continue;
            }
            let l2 = &self.next_table(l1).0[(at >> 21) as usize & 511];
            if at.is_multiple_of(2 << 20) && left >= 2 << 20 && l2.load(Ordering::Relaxed) == 0 {
                l2.store(at | flags, Ordering::Relaxed);
                at += 2 << 20;
                continue;
            }
            let l3 = &self.next_table(l2).0[(at >> 12) as usize & 511];
            assert!(
                l3.load(Ordering::Relaxed) == 0,
                "kernel map: ranges overlap"
            );
            l3.store(at | flags | TABLE, Ordering::Relaxed);
            at += PAGE_SIZE as u64;
        }
    }

    /// Replaces the boot table.
    pub fn activate(self) {
        dsb_ish();
        // SAFETY: the new table maps the kernel at the same addresses. Interrupts are masked during boot.
        unsafe { install_kernel_table(virt_to_phys(&raw const KERNEL_L1 as usize)) };
        leave_boot_table();
    }
}

fn empty_table() -> u64 {
    virt_to_phys(&raw const EMPTY_L1 as usize)
}

/// Leaves the table that the boot code used for the lower half. Its entries are valid for every address
/// space, so the core must forget them before the first program runs.
pub fn leave_boot_table() {
    use_empty_user_table();
    flush_own_tlb();
}

/// Leaves the lower half without any mapping, for kernel threads.
pub fn use_empty_user_table() {
    set_user_table(empty_table());
}

/// Loads a value from [`UserTable::ttbr`].
#[inline]
pub fn set_user_table(ttbr: u64) {
    // SAFETY: the value describes a valid table, and the kernel does not use lower half addresses.
    unsafe { write_reg!("ttbr0_el1", ttbr) };
    isb();
}

/// What a program may do with a page.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Prot {
    pub write: bool,
    pub exec: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Freed together with the mapping.
    Owned,
    /// Belongs to somebody else.
    Borrowed,
    /// Belongs to somebody else and is mapped without caches, for the frame buffer.
    BorrowedUncached,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mapping {
    pub phys: u64,
    pub owned: bool,
}

/// Address space ids. 0 belongs to the empty table.
struct Asids {
    used: [u64; 1024],
    next: usize,
}

static ASIDS: SpinLock<Asids> = SpinLock::new(Asids {
    used: [0; 1024],
    next: 1,
});

fn take_asid() -> Option<u16> {
    let mut a = ASIDS.lock();
    a.used[0] |= 1;
    for i in 0..1024 {
        let word = (a.next / 64 + i) % 1024;
        let free = !a.used[word];
        if free != 0 {
            let bit = free.trailing_zeros() as usize;
            a.used[word] |= 1 << bit;
            a.next = word * 64 + bit + 1;
            return Some((word * 64 + bit) as u16);
        }
    }
    None
}

/// Page table of a program.
pub struct UserTable {
    root: u64,
    asid: u16,
    /// Pages used by the table itself.
    pages: usize,
    /// Lowest and highest address, exclusive, that cores may remember a wrong entry for.
    stale: (usize, usize),
}

const NOTHING_STALE: (usize, usize) = (usize::MAX, 0);
/// Beyond this many pages all translations of the program are forgotten at once.
const FLUSH_PAGES: usize = 32;

fn entries(table: u64) -> &'static Table {
    // SAFETY: only called with addresses of live tables, which are pages in the linear map.
    unsafe { &*(phys_to_virt(table) as *const Table) }
}

/// Without access the page stays in the table, but programs cannot reach it.
fn rights(prot: Option<Prot>) -> u64 {
    match prot {
        None => READ_ONLY | NO_EXEC_USER,
        Some(p) => {
            USER | if p.write { 0 } else { READ_ONLY } | if p.exec { 0 } else { NO_EXEC_USER }
        }
    }
}

fn page_entry(phys: u64, prot: Option<Prot>, kind: Kind) -> u64 {
    let common = VALID | TABLE | SHARED | ACCESSED | NOT_GLOBAL | NO_EXEC_KERNEL;
    phys | common
        | rights(prot)
        | match kind {
            Kind::Owned => OWNED,
            Kind::Borrowed => 0,
            Kind::BorrowedUncached => UNCACHED,
        }
}

fn describe(entry: u64) -> Option<Mapping> {
    (entry & VALID != 0).then_some(Mapping {
        phys: entry & ADDRESS,
        owned: entry & OWNED != 0,
    })
}

impl UserTable {
    pub fn new() -> Option<UserTable> {
        let root = frame::alloc_user()?;
        match take_asid() {
            Some(asid) => Some(UserTable {
                root,
                asid,
                pages: 1,
                stale: NOTHING_STALE,
            }),
            None => {
                // SAFETY: allocated above and not used yet.
                unsafe { frame::free(root, 0) };
                None
            }
        }
    }

    /// Value for the translation table register.
    pub fn ttbr(&self) -> u64 {
        self.root | (self.asid as u64) << 48
    }

    pub fn pages(&self) -> usize {
        self.pages
    }

    fn entry(&self, va: usize) -> Option<&'static AtomicU64> {
        let mut table = self.root;
        for shift in [30, 21] {
            let e = entries(table).0[(va >> shift) & 511].load(Ordering::Relaxed);
            if e & VALID == 0 {
                return None;
            }
            table = e & ADDRESS;
        }
        Some(&entries(table).0[(va >> 12) & 511])
    }

    fn entry_or_create(&mut self, va: usize) -> Option<&'static AtomicU64> {
        let mut table = self.root;
        for shift in [30, 21] {
            let e = &entries(table).0[(va >> shift) & 511];
            let old = e.load(Ordering::Relaxed);
            table = if old & VALID == 0 {
                let new = frame::alloc_user()?;
                self.pages += 1;
                // The table must read as empty before the hardware can find it.
                dsb_ish();
                e.store(new | VALID | TABLE, Ordering::Release);
                new
            } else {
                old & ADDRESS
            };
        }
        Some(&entries(table).0[(va >> 12) & 511])
    }

    /// Maps one page that was not mapped before. Returns false without memory for tables.
    /// Call [`UserTable::publish`] after the last page.
    #[must_use]
    pub fn map(&mut self, va: usize, phys: u64, prot: Option<Prot>, kind: Kind) -> bool {
        let Some(e) = self.entry_or_create(va) else {
            return false;
        };
        debug_assert!(e.load(Ordering::Relaxed) & VALID == 0);
        // Another core may find the entry at once. It must not see what the page contained before.
        dsb_ishst();
        e.store(page_entry(phys, prot, kind), Ordering::Relaxed);
        true
    }

    /// Makes new mappings visible to all cores.
    pub fn publish(&self) {
        dsb_ish();
        isb();
    }

    pub fn lookup(&self, va: usize) -> Option<Mapping> {
        describe(self.entry(va)?.load(Ordering::Relaxed))
    }

    /// Removes a page. The caller frees it after [`UserTable::flush`] when it is owned.
    pub fn unmap(&mut self, va: usize) -> Option<Mapping> {
        let old = describe(self.entry(va)?.swap(0, Ordering::Relaxed))?;
        self.changed(va);
        Some(old)
    }

    fn changed(&mut self, va: usize) {
        self.stale = (self.stale.0.min(va), self.stale.1.max(va + PAGE_SIZE));
    }

    /// Changes the rights of a page that exists.
    pub fn protect(&mut self, va: usize, prot: Option<Prot>) {
        if let Some(e) = self.entry(va) {
            let old = e.load(Ordering::Relaxed);
            if old & VALID != 0 {
                let new = old & !(USER | READ_ONLY | NO_EXEC_USER) | rights(prot);
                e.store(new, Ordering::Relaxed);
                self.changed(va);
            }
        }
    }

    /// Whether the 2 MiB around the address have a table at all. Lets callers skip empty ranges.
    pub fn has_table(&self, va: usize) -> bool {
        self.entry(va).is_some()
    }

    /// Makes all cores forget the old translations of pages that were removed or changed.
    pub fn flush(&mut self) {
        let (start, end) = core::mem::replace(&mut self.stale, NOTHING_STALE);
        if start >= end {
            return;
        }
        let asid = (self.asid as u64) << 48;
        // SAFETY: invalidating translations is always allowed.
        unsafe {
            asm!("dsb ishst", options(nostack, preserves_flags));
            if end - start > FLUSH_PAGES * PAGE_SIZE {
                asm!("tlbi aside1is, {}", in(reg) asid, options(nostack, preserves_flags));
            } else {
                for va in (start..end).step_by(PAGE_SIZE) {
                    asm!("tlbi vae1is, {}", in(reg) asid | (va >> 12) as u64, options(nostack, preserves_flags));
                }
            }
        }
        dsb_ish();
        isb();
    }
}

impl Drop for UserTable {
    /// Frees the tables. The caller has unmapped all pages and no core uses the table.
    fn drop(&mut self) {
        // SAFETY: invalidating translations is always allowed.
        unsafe {
            asm!("dsb ishst", "tlbi aside1is, {}", "dsb ish", in(reg) (self.asid as u64) << 48, options(nostack, preserves_flags))
        };
        for l1 in &entries(self.root).0 {
            let e = l1.load(Ordering::Relaxed);
            if e & VALID == 0 {
                continue;
            }
            for l2 in &entries(e & ADDRESS).0 {
                let e = l2.load(Ordering::Relaxed);
                if e & VALID != 0 {
                    // SAFETY: the table belongs to this address space and nobody walks it any more.
                    unsafe { frame::free(e & ADDRESS, 0) };
                }
            }
            // SAFETY: as above.
            unsafe { frame::free(e & ADDRESS, 0) };
        }
        // SAFETY: as above.
        unsafe { frame::free(self.root, 0) };
        let mut a = ASIDS.lock();
        a.used[self.asid as usize / 64] &= !(1 << (self.asid % 64));
    }
}
