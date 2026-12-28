//! Queues of threads. They hold plain pointers: a listed thread is kept alive by the registry.
//! Everything here is called with the scheduler lock held.

use super::data;
use super::thread::{MAX_THREADS, Thread};
use core::ptr::null;

/// In order of arrival.
pub struct List {
    head: *const Thread,
    tail: *const Thread,
}

impl List {
    pub const fn new() -> List {
        List {
            head: null(),
            tail: null(),
        }
    }

    pub fn first(&self) -> *const Thread {
        self.head
    }

    /// # Safety
    /// The thread is alive and in no list.
    pub unsafe fn push(&mut self, t: *const Thread) {
        // SAFETY: promised by the caller.
        unsafe {
            let d = data(&t);
            d.next = null();
            d.prev = self.tail;
            if self.tail.is_null() {
                self.head = t;
            } else {
                data(&self.tail).next = t;
            }
        }
        self.tail = t;
    }

    /// # Safety
    /// The thread is in this list.
    pub unsafe fn remove(&mut self, t: *const Thread) {
        // SAFETY: promised by the caller, so its neighbours are alive too.
        unsafe {
            let d = data(&t);
            if d.prev.is_null() {
                self.head = d.next;
            } else {
                data(&d.prev).next = d.next;
            }
            if d.next.is_null() {
                self.tail = d.prev;
            } else {
                data(&d.next).prev = d.prev;
            }
            d.next = null();
            d.prev = null();
        }
    }
}

/// Room for all threads of programs and those of the kernel.
pub const CAPACITY: usize = MAX_THREADS + 256;

#[derive(Clone, Copy)]
pub struct Entry {
    pub key: u64,
    pub thread: *const Thread,
}

/// Lowest key first, as a binary heap. Every thread knows its place, so it can leave from the middle.
/// A thread is in one such queue at most.
pub struct Sorted {
    entries: [Entry; CAPACITY],
    len: usize,
}

impl Sorted {
    pub const fn new() -> Sorted {
        Sorted {
            entries: [Entry {
                key: 0,
                thread: null(),
            }; CAPACITY],
            len: 0,
        }
    }

    pub fn first(&self) -> Option<Entry> {
        self.top().first().copied()
    }

    /// The lowest entry and some that follow soon.
    pub fn top(&self) -> &[Entry] {
        &self.entries[..self.len.min(15)]
    }

    fn put(&mut self, at: usize, e: Entry) {
        self.entries[at] = e;
        // SAFETY: listed threads are alive.
        unsafe { data(&e.thread).place = at };
    }

    /// Finds the place for an entry between `at` and the first one.
    fn rise(&mut self, mut at: usize, e: Entry) {
        while at > 0 {
            let above = (at - 1) / 2;
            if self.entries[above].key <= e.key {
                break;
            }
            self.put(at, self.entries[above]);
            at = above;
        }
        self.put(at, e);
    }

    /// Finds the place for an entry between `at` and the last ones.
    fn sink(&mut self, mut at: usize, e: Entry) {
        loop {
            let mut below = 2 * at + 1;
            if below >= self.len {
                break;
            }
            if below + 1 < self.len && self.entries[below + 1].key < self.entries[below].key {
                below += 1;
            }
            if e.key <= self.entries[below].key {
                break;
            }
            self.put(at, self.entries[below]);
            at = below;
        }
        self.put(at, e);
    }

    /// # Safety
    /// The thread is alive and in no queue.
    pub unsafe fn push(&mut self, thread: *const Thread, key: u64) {
        let at = self.len;
        assert!(at < CAPACITY, "more threads than the scheduler can hold");
        self.len += 1;
        self.rise(at, Entry { key, thread });
    }

    /// # Safety
    /// The thread is in this queue.
    pub unsafe fn remove(&mut self, t: *const Thread) {
        // SAFETY: promised by the caller.
        let at = unsafe { data(&t).place };
        assert!(at < self.len && self.entries[at].thread == t);
        self.len -= 1;
        let last = self.entries[self.len];
        if at == self.len {
            return;
        }
        if at > 0 && last.key < self.entries[(at - 1) / 2].key {
            self.rise(at, last);
        } else {
            self.sink(at, last);
        }
    }
}
