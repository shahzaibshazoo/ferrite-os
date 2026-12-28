//! The kernel heap. Small objects come from slabs of equal objects, large ones directly from the frame allocator.

use super::{PAGE_SIZE, frame, phys_to_virt, virt_to_phys};
use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;

const SIZES: [usize; 14] = [
    16, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536, 2048,
];
const LARGEST: usize = 2048;

/// At the start of every slab. A slab is aligned to its size, so it can be found from any object in it.
#[repr(C, align(64))]
struct Slab {
    next: *mut Slab,
    prev: *mut Slab,
    /// Freed objects, linked through their first word.
    free: *mut *mut u8,
    /// Offset of the first object that was never used.
    fresh: u32,
    used: u32,
    listed: bool,
}

struct Class {
    /// Slabs with at least one free object.
    partial: *mut Slab,
    empty: usize,
    slabs: usize,
}

// SAFETY: the pointers lead to slabs that only the heap manages.
unsafe impl Send for Class {}

pub struct Heap {
    classes: [SpinLock<Class>; SIZES.len()],
}

#[global_allocator]
static HEAP: Heap = Heap {
    classes: [const {
        SpinLock::new(Class {
            partial: null_mut(),
            empty: 0,
            slabs: 0,
        })
    }; SIZES.len()],
};

/// Slabs of small objects are one page, those of larger objects four.
const fn slab_order(size: usize) -> usize {
    if size <= 256 { 0 } else { 2 }
}

/// Offset of the first object. Objects are aligned to the largest power of two that divides their size.
const fn first_object(size: usize) -> usize {
    let align = 1 << size.trailing_zeros();
    size_of::<Slab>().next_multiple_of(align)
}

fn class_for(layout: &Layout) -> Option<usize> {
    let need = layout.size().max(layout.align());
    if need > LARGEST {
        return None;
    }
    SIZES
        .iter()
        .position(|&s| s >= need && (1 << s.trailing_zeros()) >= layout.align())
}

fn order_for(layout: &Layout) -> usize {
    layout
        .size()
        .max(layout.align())
        .div_ceil(PAGE_SIZE)
        .next_power_of_two()
        .trailing_zeros() as usize
}

impl Class {
    /// # Safety
    /// The slab is in the list.
    unsafe fn unlink(&mut self, slab: *mut Slab) {
        // SAFETY: links of listed slabs are valid.
        unsafe {
            let (next, prev) = ((*slab).next, (*slab).prev);
            if prev.is_null() {
                self.partial = next;
            } else {
                (*prev).next = next;
            }
            if !next.is_null() {
                (*next).prev = prev;
            }
            (*slab).listed = false;
        }
    }

    /// # Safety
    /// The slab is valid and not in the list.
    unsafe fn link(&mut self, slab: *mut Slab) {
        // SAFETY: as promised.
        unsafe {
            (*slab).next = self.partial;
            (*slab).prev = null_mut();
            (*slab).listed = true;
            if !self.partial.is_null() {
                (*self.partial).prev = slab;
            }
        }
        self.partial = slab;
    }

    fn alloc(&mut self, size: usize) -> *mut u8 {
        let bytes = PAGE_SIZE << slab_order(size);
        let mut slab = self.partial;
        if slab.is_null() {
            let Some(phys) = frame::alloc(slab_order(size)) else {
                return null_mut();
            };
            slab = phys_to_virt(phys) as *mut Slab;
            // SAFETY: the block is new and ours.
            unsafe {
                slab.write(Slab {
                    next: null_mut(),
                    prev: null_mut(),
                    free: null_mut(),
                    fresh: first_object(size) as u32,
                    used: 0,
                    listed: false,
                });
                self.link(slab);
            }
            self.slabs += 1;
            self.empty += 1;
        }
        // SAFETY: a listed slab has a free object, either in its list or at `fresh`.
        unsafe {
            let s = &mut *slab;
            if s.used == 0 {
                self.empty -= 1;
            }
            let object = if s.free.is_null() {
                let o = (slab as *mut u8).add(s.fresh as usize);
                s.fresh += size as u32;
                o
            } else {
                let o = s.free;
                s.free = *o as *mut *mut u8;
                o as *mut u8
            };
            s.used += 1;
            if s.free.is_null() && s.fresh as usize + size > bytes {
                self.unlink(slab);
            }
            object
        }
    }

    /// # Safety
    /// The object came from `alloc` of this class.
    unsafe fn free(&mut self, object: *mut u8, size: usize) {
        let order = slab_order(size);
        let slab = (object as usize & !((PAGE_SIZE << order) - 1)) as *mut Slab;
        // SAFETY: the header is at the aligned start of the block, and the object is ours again.
        unsafe {
            let o = object as *mut *mut u8;
            *o = (*slab).free as *mut u8;
            (*slab).free = o;
            (*slab).used -= 1;
            if !(*slab).listed {
                self.link(slab);
            }
            if (*slab).used == 0 {
                // One empty slab stays, so that a single object does not cost a page each time.
                if self.empty > 0 {
                    self.unlink(slab);
                    self.slabs -= 1;
                    frame::free(virt_to_phys(slab as usize), order);
                } else {
                    self.empty += 1;
                }
            }
        }
    }
}

// SAFETY: every block is handed out once until it is freed, with the size and alignment asked for.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match class_for(&layout) {
            Some(c) => self.classes[c].lock().alloc(SIZES[c]),
            None => {
                frame::alloc(order_for(&layout)).map_or(null_mut(), |p| phys_to_virt(p) as *mut u8)
            }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller returns a block with the layout it was allocated with.
        unsafe {
            match class_for(&layout) {
                Some(c) => self.classes[c].lock().free(ptr, SIZES[c]),
                None => frame::free(virt_to_phys(ptr as usize), order_for(&layout)),
            }
        }
    }
}

/// Bytes in slabs, for statistics.
pub fn slab_bytes() -> usize {
    HEAP.classes
        .iter()
        .zip(SIZES)
        .map(|(c, s)| c.lock().slabs * (PAGE_SIZE << slab_order(s)))
        .sum()
}
