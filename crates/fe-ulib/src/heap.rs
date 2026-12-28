//! The memory allocator of Ferrite programs.
//!
//! Small blocks come from free lists, one per size class, that are refilled
//! with chunks of pages. Each class has its own lock. Large blocks are mapped
//! directly and given back to the system when they are freed.
//!
//! The allocator takes its pages from a [`PageSource`], so it can be tested on
//! the laptop. On Ferrite it is the global allocator. Laptop programs use the
//! allocator of `std`.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::{self, NonNull};

use fe_abi::PAGE_SIZE;

use crate::sync::RawMutex;

/// Where the allocator gets its memory.
pub trait PageSource {
    /// Map `len` bytes of zero filled memory, `len` being a multiple of the
    /// page size. The result is page aligned, or null if there is no memory.
    fn map(&self, len: usize) -> *mut u8;

    /// Give back a mapping.
    ///
    /// # Safety
    /// `ptr` and `len` are exactly those of one earlier `map` call, and nothing
    /// uses the memory any more.
    unsafe fn unmap(&self, ptr: *mut u8, len: usize);
}

/// Block sizes of the small classes. Each step wastes at most a quarter.
const CLASSES: [usize; 40] = [
    16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896, 1024,
    1280, 1536, 1792, 2048, 2560, 3072, 3584, 4096, 5120, 6144, 7168, 8192, 10240, 12288, 14336,
    16384, 20480, 24576, 28672, 32768,
];

/// Pages fetched at once to refill a class. Must hold the largest class.
const CHUNK: usize = 64 * 1024;

/// The largest block served from a free list.
pub const SMALL_MAX: usize = 32 * 1024;

/// A free block holds the link to the next one.
struct Node {
    next: *mut Node,
}

/// The blocks of one size class that are ready to be handed out.
struct Blocks {
    /// Blocks that were freed, linked through their first bytes.
    freed: *mut Node,
    /// The part of the newest chunk that was never used. It is not touched
    /// before it is needed, so those pages take no memory.
    fresh: *mut u8,
    fresh_blocks: usize,
}

struct FreeList {
    lock: RawMutex,
    blocks: UnsafeCell<Blocks>,
}

/// How a request is served. The same layout always gives the same answer, which
/// is what lets `dealloc` find the block again without a header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Plan {
    /// A block of `CLASSES[n]` bytes.
    Small(usize),
    /// Its own mapping of this many bytes.
    Large(usize),
    /// Its own mapping with a header before the block, for alignments above
    /// the page size.
    Aligned(usize),
}

fn plan(layout: Layout) -> Option<Plan> {
    let size = layout.size().max(1);
    let align = layout.align();
    if align > PAGE_SIZE {
        // Room for the header and for moving up to the next aligned address.
        let len = size.checked_add(align)?.checked_add(PAGE_SIZE)?;
        return Some(Plan::Aligned(len.checked_next_multiple_of(PAGE_SIZE)?));
    }
    if size <= SMALL_MAX {
        // Blocks sit at multiples of their size inside page aligned chunks, so
        // a size that is a multiple of the alignment keeps every block aligned.
        let found = CLASSES
            .iter()
            .position(|&c| c >= size && c.is_multiple_of(align));
        if let Some(class) = found {
            return Some(Plan::Small(class));
        }
    }
    Some(Plan::Large(size.checked_next_multiple_of(PAGE_SIZE)?))
}

/// A thread safe allocator on top of a [`PageSource`].
///
/// It implements [`GlobalAlloc`], so it is used through `alloc`, `dealloc`,
/// `alloc_zeroed` and `realloc`. Pages of small classes stay with the class
/// once mapped, large blocks are unmapped when freed.
pub struct Heap<S> {
    lists: [FreeList; CLASSES.len()],
    source: S,
}

// SAFETY: every free list is only touched while its lock is held.
unsafe impl<S: Sync> Sync for Heap<S> {}
// SAFETY: the blocks on the lists belong to the heap, not to a thread.
unsafe impl<S: Send> Send for Heap<S> {}

impl<S: PageSource> Heap<S> {
    /// An empty heap. Nothing is mapped until the first allocation.
    pub const fn new(source: S) -> Self {
        Heap {
            lists: [const {
                FreeList {
                    lock: RawMutex::new(),
                    blocks: UnsafeCell::new(Blocks {
                        freed: ptr::null_mut(),
                        fresh: ptr::null_mut(),
                        fresh_blocks: 0,
                    }),
                }
            }; CLASSES.len()],
            source,
        }
    }

    /// The page source, mostly of interest to tests.
    pub fn source(&self) -> &S {
        &self.source
    }

    fn alloc_small(&self, class: usize) -> *mut u8 {
        let list = &self.lists[class];
        let size = CLASSES[class];
        list.lock.lock();
        // SAFETY: the lock is held, so this is the only access to the class.
        // Every node on `freed` is a free block of this class, and `fresh`
        // has room for `fresh_blocks` more of them inside its chunk.
        let block = unsafe {
            let blocks = &mut *list.blocks.get();
            if !blocks.freed.is_null() {
                let node = blocks.freed;
                blocks.freed = (*node).next;
                node.cast::<u8>()
            } else {
                if blocks.fresh_blocks == 0 {
                    let chunk = self.source.map(CHUNK);
                    if !chunk.is_null() {
                        blocks.fresh = chunk;
                        blocks.fresh_blocks = CHUNK / size;
                    }
                }
                if blocks.fresh_blocks == 0 {
                    ptr::null_mut()
                } else {
                    let block = blocks.fresh;
                    blocks.fresh = block.add(size);
                    blocks.fresh_blocks -= 1;
                    block
                }
            }
        };
        // SAFETY: locked above by this thread.
        unsafe { list.lock.unlock() };
        block
    }

    /// # Safety
    /// `block` came from `alloc_small` with the same class and is not used again.
    unsafe fn free_small(&self, class: usize, block: *mut u8) {
        let list = &self.lists[class];
        list.lock.lock();
        // SAFETY: the lock is held, and the caller gave up the block, which is
        // at least 16 bytes long and 16 byte aligned.
        unsafe {
            let blocks = &mut *list.blocks.get();
            let node = block.cast::<Node>();
            node.write(Node { next: blocks.freed });
            blocks.freed = node;
            list.lock.unlock();
        }
    }

    fn alloc_aligned(&self, len: usize, align: usize) -> *mut u8 {
        let base = self.source.map(len);
        if base.is_null() {
            return base;
        }
        let header = 2 * size_of::<usize>();
        let first = base as usize + header;
        let skip = first.next_multiple_of(align) - base as usize;
        // SAFETY: `len` includes the alignment and a page on top of the size,
        // so the header and the block both lie inside the mapping.
        unsafe {
            let block = base.add(skip);
            block.sub(header).cast::<usize>().write(base as usize);
            block.sub(header / 2).cast::<usize>().write(len);
            block
        }
    }
}

// SAFETY: blocks are distinct, live until freed, and aligned as `plan` says.
// Failure is reported with a null pointer and nothing panics.
unsafe impl<S: PageSource> GlobalAlloc for Heap<S> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match plan(layout) {
            Some(Plan::Small(class)) => self.alloc_small(class),
            Some(Plan::Large(len)) => self.source.map(len),
            Some(Plan::Aligned(len)) => self.alloc_aligned(len, layout.align()),
            None => ptr::null_mut(),
        }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if NonNull::new(block).is_none() {
            return;
        }
        match plan(layout) {
            // SAFETY: the caller passes a block and the layout it came with.
            Some(Plan::Small(class)) => unsafe { self.free_small(class, block) },
            // SAFETY: a large block is its whole mapping.
            Some(Plan::Large(len)) => unsafe { self.source.unmap(block, len) },
            Some(Plan::Aligned(_)) => {
                // SAFETY: `alloc_aligned` stored base and length before the block.
                unsafe {
                    let base = block.sub(2 * size_of::<usize>()).cast::<usize>().read();
                    let len = block.sub(size_of::<usize>()).cast::<usize>().read();
                    self.source.unmap(base as *mut u8, len);
                }
            }
            // No block was ever handed out for such a layout.
            None => {}
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the same contract as `alloc`.
        let block = unsafe { self.alloc(layout) };
        // New mappings are zero already. Small blocks may have been used before.
        if !block.is_null() && matches!(plan(layout), Some(Plan::Small(_))) {
            // SAFETY: the block has at least this many bytes.
            unsafe { ptr::write_bytes(block, 0, layout.size()) };
        }
        block
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
            return ptr::null_mut();
        };
        let old = plan(layout);
        let new = plan(new_layout);
        // The block already has the right size, and `dealloc` with the new
        // layout will come to the same answer.
        if old == new && matches!(old, Some(Plan::Small(_) | Plan::Large(_))) {
            return block;
        }
        // SAFETY: `new_layout` is valid, and on success both blocks are live and
        // distinct, so the copy stays inside them.
        unsafe {
            let moved = self.alloc(new_layout);
            if !moved.is_null() {
                ptr::copy_nonoverlapping(block, moved, layout.size().min(new_size));
                self.dealloc(block, layout);
            }
            moved
        }
    }
}

#[cfg(target_os = "none")]
struct Mappings;

#[cfg(target_os = "none")]
impl PageSource for Mappings {
    fn map(&self, len: usize) -> *mut u8 {
        crate::back::map(len).unwrap_or(ptr::null_mut())
    }
    unsafe fn unmap(&self, ptr: *mut u8, len: usize) {
        // Unmapping our own mapping only fails if the kernel is broken. The
        // memory is then lost, which is better than ending the program.
        // SAFETY: the caller's contract is that of `back::unmap`.
        let _ = unsafe { crate::back::unmap(ptr, len) };
    }
}

#[cfg(target_os = "none")]
#[global_allocator]
static GLOBAL: Heap<Mappings> = Heap::new(Mappings);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use std::vec::Vec;

    /// Hands out pages from the system allocator and remembers them.
    #[derive(Default)]
    struct Pages {
        live: Mutex<BTreeMap<usize, usize>>,
        maps: Mutex<usize>,
        refuse: Mutex<bool>,
    }

    impl PageSource for Pages {
        fn map(&self, len: usize) -> *mut u8 {
            assert!(len > 0 && len.is_multiple_of(PAGE_SIZE), "bad length {len}");
            if *self.refuse.lock().unwrap() {
                return ptr::null_mut();
            }
            let layout = Layout::from_size_align(len, PAGE_SIZE).unwrap();
            // SAFETY: the layout has a size above zero.
            let p = unsafe { std::alloc::alloc_zeroed(layout) };
            self.live.lock().unwrap().insert(p as usize, len);
            *self.maps.lock().unwrap() += 1;
            p
        }
        unsafe fn unmap(&self, ptr: *mut u8, len: usize) {
            let found = self.live.lock().unwrap().remove(&(ptr as usize));
            assert_eq!(found, Some(len), "unmap of something that was not mapped");
            let layout = Layout::from_size_align(len, PAGE_SIZE).unwrap();
            // SAFETY: allocated in `map` with this layout.
            unsafe { std::alloc::dealloc(ptr, layout) };
        }
    }

    impl Drop for Pages {
        fn drop(&mut self) {
            for (&p, &len) in self.live.lock().unwrap().iter() {
                let layout = Layout::from_size_align(len, PAGE_SIZE).unwrap();
                // SAFETY: still live, allocated in `map` with this layout.
                unsafe { std::alloc::dealloc(p as *mut u8, layout) };
            }
        }
    }

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }

    #[test]
    fn classes_are_sorted_and_fit_a_chunk() {
        assert!(CLASSES.windows(2).all(|w| w[0] < w[1]));
        assert!(CLASSES.iter().all(|c| c.is_multiple_of(16)));
        assert_eq!(*CLASSES.last().unwrap(), SMALL_MAX);
        const { assert!(SMALL_MAX <= CHUNK) };
    }

    #[test]
    fn plans_respect_size_and_alignment() {
        for size in [1, 15, 16, 17, 100, 4095, 4096, 4097, 32768] {
            for shift in 0..=12 {
                let l = layout(size, 1 << shift);
                match plan(l).unwrap() {
                    Plan::Small(c) => {
                        assert!(CLASSES[c] >= size && CLASSES[c].is_multiple_of(1 << shift))
                    }
                    Plan::Large(len) => assert!(len >= size),
                    Plan::Aligned(_) => panic!("alignment {shift} needs no header"),
                }
            }
        }
        assert_eq!(plan(layout(32769, 8)), Some(Plan::Large(36864)));
    }

    #[test]
    fn mixed_blocks_never_overlap_and_keep_their_bytes() {
        let heap = Heap::new(Pages::default());
        let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
        // A small deterministic generator, so a failure can be repeated.
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize
        };
        for step in 0..4000 {
            if live.len() < 120 && !next().is_multiple_of(3) {
                let size = match next() % 10 {
                    0 => 33_000 + next() % 100_000,
                    1 => 1000 + next() % 30_000,
                    _ => 1 + next() % 300,
                };
                let align = match next() % 20 {
                    0 => 4096,
                    1 => 16384,
                    n => 1 << (n % 7),
                };
                let l = layout(size, align);
                // SAFETY: the size is above zero.
                let p = unsafe { heap.alloc(l) };
                assert!(!p.is_null() && (p as usize).is_multiple_of(align));
                let tag = step as u8;
                // SAFETY: a fresh block of this size.
                unsafe { ptr::write_bytes(p, tag, size) };
                live.push((p, l, tag));
            } else if !live.is_empty() {
                let (p, l, tag) = live.swap_remove(next() % live.len());
                // SAFETY: still live, checked and then freed once.
                unsafe {
                    let bytes = core::slice::from_raw_parts(p, l.size());
                    assert!(bytes.iter().all(|&b| b == tag), "block was overwritten");
                    heap.dealloc(p, l);
                }
            }
        }
        for (p, l, _) in live {
            // SAFETY: still live, freed once.
            unsafe { heap.dealloc(p, l) };
        }
        // Only the chunks of the small classes remain.
        assert!(
            heap.source()
                .live
                .lock()
                .unwrap()
                .values()
                .all(|&l| l == CHUNK)
        );
    }

    #[test]
    fn freed_small_blocks_are_used_again() {
        let heap = Heap::new(Pages::default());
        let l = layout(40, 8);
        // SAFETY: valid layout, each block freed once.
        unsafe {
            for _ in 0..10_000 {
                let p = heap.alloc(l);
                assert!(!p.is_null());
                heap.dealloc(p, l);
            }
        }
        assert_eq!(*heap.source().maps.lock().unwrap(), 1);
    }

    #[test]
    fn a_new_chunk_is_not_written_to_before_it_is_used() {
        let heap = Heap::new(Pages::default());
        let l = layout(16, 8);
        // SAFETY: valid layout. The chunk is read while its blocks are free,
        // which only a test that owns the page source may do.
        unsafe {
            let first = heap.alloc(l);
            let chunk = core::slice::from_raw_parts(first, CHUNK);
            assert!(chunk.iter().all(|&b| b == 0), "the free space was touched");
            // Every block of the chunk can be had before another is mapped.
            let mut all = std::vec![first];
            all.extend((1..CHUNK / 16).map(|_| heap.alloc(l)));
            assert_eq!(*heap.source().maps.lock().unwrap(), 1);
            assert_eq!(all.last().copied(), Some(first.add(CHUNK - 16)));
            let extra = heap.alloc(l);
            assert_eq!(*heap.source().maps.lock().unwrap(), 2);
            all.push(extra);
            for p in all {
                heap.dealloc(p, l);
            }
        }
    }

    #[test]
    fn large_blocks_go_back_at_once() {
        let heap = Heap::new(Pages::default());
        let l = layout(1 << 20, 8);
        // SAFETY: valid layout, freed once.
        unsafe {
            let p = heap.alloc(l);
            assert_eq!(heap.source().live.lock().unwrap().len(), 1);
            heap.dealloc(p, l);
        }
        assert!(heap.source().live.lock().unwrap().is_empty());
    }

    #[test]
    fn zeroed_blocks_are_zero_even_when_reused() {
        let heap = Heap::new(Pages::default());
        let l = layout(64, 8);
        // SAFETY: valid layout, blocks read and freed once.
        unsafe {
            let p = heap.alloc(l);
            ptr::write_bytes(p, 0xAA, 64);
            heap.dealloc(p, l);
            let q = heap.alloc_zeroed(l);
            assert_eq!(p, q, "the test needs the block to be reused");
            assert!(core::slice::from_raw_parts(q, 64).iter().all(|&b| b == 0));
            heap.dealloc(q, l);
        }
    }

    #[test]
    fn realloc_keeps_the_contents_across_kinds_of_block() {
        let heap = Heap::new(Pages::default());
        let mut l = layout(10, 8);
        // SAFETY: `l` always describes the current block.
        unsafe {
            let mut p = heap.alloc(l);
            for i in 0..10 {
                p.add(i).write(i as u8);
            }
            for size in [16, 17, 5000, 40_000, 40_100, 500_000, 20, 1] {
                p = heap.realloc(p, l, size);
                assert!(!p.is_null());
                l = layout(size, 8);
                let keep = size.min(10);
                for i in 0..keep {
                    assert_eq!(p.add(i).read(), i as u8, "size {size}");
                }
                for i in keep..size.min(10) {
                    p.add(i).write(i as u8);
                }
                if size == 1 {
                    break;
                }
            }
            heap.dealloc(p, l);
        }
    }

    #[test]
    fn running_out_of_memory_gives_null_and_keeps_the_old_block() {
        let heap = Heap::new(Pages::default());
        let l = layout(100, 8);
        // SAFETY: the block stays valid when realloc fails.
        unsafe {
            let p = heap.alloc(l);
            p.write(7);
            *heap.source().refuse.lock().unwrap() = true;
            assert!(heap.alloc(layout(100_000, 8)).is_null());
            assert!(heap.realloc(p, l, 100_000).is_null());
            assert_eq!(p.read(), 7);
            heap.dealloc(p, l);
        }
        // SAFETY: the size is above zero.
        assert!(unsafe { heap.alloc(layout(isize::MAX as usize - 8192, 8192)) }.is_null());
    }

    #[test]
    fn many_threads_at_once() {
        let heap = Arc::new(Heap::new(Pages::default()));
        let threads: Vec<_> = (0..8u8)
            .map(|id| {
                let heap = heap.clone();
                std::thread::spawn(move || {
                    let mut held = Vec::new();
                    for i in 0..3000usize {
                        let l = layout(1 + (i * 7) % 200, 8);
                        // SAFETY: the size is above zero.
                        let p = unsafe { heap.alloc(l) };
                        assert!(!p.is_null());
                        // SAFETY: a fresh block of this size.
                        unsafe { ptr::write_bytes(p, id, l.size()) };
                        held.push((p, l));
                        if i % 3 != 0 {
                            let (p, l) = held.swap_remove(i % held.len());
                            // SAFETY: live until here, only this thread uses it.
                            unsafe {
                                let s = core::slice::from_raw_parts(p, l.size());
                                assert!(s.iter().all(|&b| b == id));
                                heap.dealloc(p, l);
                            }
                        }
                    }
                    for (p, l) in held {
                        // SAFETY: freed once.
                        unsafe { heap.dealloc(p, l) };
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
    }
}
