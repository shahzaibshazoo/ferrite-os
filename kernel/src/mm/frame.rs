//! Physical memory in blocks of 2^order pages, managed as a buddy system.

use super::{PAGE_SIZE, phys_to_virt, virt_to_phys};
use crate::arch::zero_page;
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicBool, Ordering};

/// Largest block: 4 MiB.
pub const MAX_ORDER: usize = 10;
const TAKEN: u8 = 0xFF;
/// Programs do not get the last pages, so that the kernel can still work when they use too much.
const RESERVE_PAGES: usize = 2048;

/// Links of a free block, stored in the block itself.
struct Node {
    next: *mut Node,
    prev: *mut Node,
}

pub struct Buddy {
    /// Physical address of frame 0, a multiple of the largest block.
    base: u64,
    frames: usize,
    /// One byte per frame: the order if a free block starts there, else `TAKEN`.
    state: *mut u8,
    heads: [*mut Node; MAX_ORDER + 1],
    free: usize,
    total: usize,
}

// SAFETY: the pointers lead to memory that only the allocator uses.
unsafe impl Send for Buddy {}

impl Buddy {
    pub const fn empty() -> Buddy {
        Buddy {
            base: 0,
            frames: 0,
            state: core::ptr::null_mut(),
            heads: [core::ptr::null_mut(); MAX_ORDER + 1],
            free: 0,
            total: 0,
        }
    }

    /// # Safety
    /// `state` points to `frames` bytes that belong to the allocator from now on.
    pub unsafe fn setup(&mut self, base: u64, state: *mut u8, frames: usize) {
        // SAFETY: promised by the caller.
        unsafe { state.write_bytes(TAKEN, frames) };
        self.base = base;
        self.state = state;
        self.frames = frames;
    }

    fn node(&self, index: usize) -> *mut Node {
        phys_to_virt(self.base + (index * PAGE_SIZE) as u64) as *mut Node
    }

    fn index_of(&self, node: *mut Node) -> usize {
        ((virt_to_phys(node as usize) - self.base) / PAGE_SIZE as u64) as usize
    }

    /// # Safety
    /// The block is free memory and in no list.
    unsafe fn push(&mut self, index: usize, order: usize) {
        let node = self.node(index);
        let head = self.heads[order];
        // SAFETY: free blocks are ours to write, and list links point to other free blocks.
        unsafe {
            node.write(Node {
                next: head,
                prev: core::ptr::null_mut(),
            });
            if !head.is_null() {
                (*head).prev = node;
            }
            *self.state.add(index) = order as u8;
        }
        self.heads[order] = node;
    }

    /// # Safety
    /// The block is in the list of this order.
    unsafe fn unlink(&mut self, index: usize, order: usize) {
        let node = self.node(index);
        // SAFETY: as promised, so its links are valid.
        unsafe {
            let Node { next, prev } = node.read();
            if prev.is_null() {
                self.heads[order] = next;
            } else {
                (*prev).next = next;
            }
            if !next.is_null() {
                (*next).prev = prev;
            }
            *self.state.add(index) = TAKEN;
        }
    }

    pub fn alloc(&mut self, order: usize) -> Option<u64> {
        let mut o = (order..=MAX_ORDER).find(|&o| !self.heads[o].is_null())?;
        let index = self.index_of(self.heads[o]);
        // SAFETY: the head of a list is a free block of that order. The halves that are split off stay free.
        unsafe {
            self.unlink(index, o);
            while o > order {
                o -= 1;
                self.push(index + (1 << o), o);
            }
        }
        self.free -= 1 << order;
        Some(self.base + (index * PAGE_SIZE) as u64)
    }

    /// # Safety
    /// The block came from `alloc` with the same order, or is new memory, and nobody uses it.
    pub unsafe fn free(&mut self, phys: u64, order: usize) {
        let mut index = ((phys - self.base) / PAGE_SIZE as u64) as usize;
        let mut order = order;
        assert!(index + (1 << order) <= self.frames && index.is_multiple_of(1 << order));
        self.free += 1 << order;
        // SAFETY: `state` covers all frames, and a buddy marked with this order is a free block in its list.
        unsafe {
            assert!(*self.state.add(index) == TAKEN, "page freed twice");
            while order < MAX_ORDER {
                let buddy = index ^ (1 << order);
                if buddy + (1 << order) > self.frames || *self.state.add(buddy) != order as u8 {
                    break;
                }
                self.unlink(buddy, order);
                index = index.min(buddy);
                order += 1;
            }
            self.push(index, order);
        }
    }

    /// # Safety
    /// The region is unused memory inside the range of this allocator.
    pub unsafe fn add(&mut self, start: u64, end: u64) {
        let mut at = start;
        while at < end {
            let index = ((at - self.base) / PAGE_SIZE as u64) as usize;
            let mut order = (index.trailing_zeros() as usize).min(MAX_ORDER);
            while at + ((PAGE_SIZE as u64) << order) > end {
                order -= 1;
            }
            // SAFETY: promised by the caller.
            unsafe { self.free(at, order) };
            self.total += 1 << order;
            at += (PAGE_SIZE as u64) << order;
        }
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.total, self.free)
    }
}

static MAIN: SpinLock<Buddy> = SpinLock::new(Buddy::empty());
/// A program did not get memory, and not much was freed since.
static SHORT: AtomicBool = AtomicBool::new(false);
/// This much must be free above the reserve before the shortage is over.
const RELIEF_PAGES: usize = 256;

/// # Safety
/// As for [`Buddy::setup`]. Called once.
pub unsafe fn init(state: *mut u8, frames: usize) {
    // SAFETY: passed on.
    unsafe { MAIN.lock().setup(0, state, frames) }
}

/// # Safety
/// The region is unused memory.
pub unsafe fn add_region(start: u64, end: u64) {
    // SAFETY: passed on.
    unsafe { MAIN.lock().add(start, end) }
}

/// A block of 2^order pages with undefined content, aligned to its size. Returns the physical address.
pub fn alloc(order: usize) -> Option<u64> {
    if order > MAX_ORDER {
        return None;
    }
    MAIN.lock().alloc(order)
}

/// Memory that the kernel needs because of a program, for example the stack of a new thread.
/// Fails before the kernel itself runs out.
pub fn alloc_for_program(order: usize) -> Option<u64> {
    let mut m = MAIN.lock();
    if order > MAX_ORDER || m.free < RESERVE_PAGES + (1 << order) {
        SHORT.store(true, Ordering::Relaxed);
        return None;
    }
    m.alloc(order)
}

/// One zero filled page for a program or its page table. Fails before the kernel itself runs out.
pub fn alloc_user() -> Option<u64> {
    let phys = alloc_for_program(0)?;
    zero_page(phys_to_virt(phys));
    Some(phys)
}

/// Whether programs get no more memory.
pub fn is_short() -> bool {
    SHORT.load(Ordering::Relaxed)
}

/// # Safety
/// The block came from one of the functions above and nobody uses it any more.
pub unsafe fn free(phys: u64, order: usize) {
    let mut m = MAIN.lock();
    // SAFETY: passed on.
    unsafe { m.free(phys, order) };
    if SHORT.load(Ordering::Relaxed) && m.free >= RESERVE_PAGES + RELIEF_PAGES {
        SHORT.store(false, Ordering::Relaxed);
    }
}

/// Total and free pages.
pub fn stats() -> (usize, usize) {
    MAIN.lock().counts()
}
