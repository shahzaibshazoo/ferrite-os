//! A kernel stand-in: a clock that moves when the driver waits, DMA memory with
//! "physical" addresses below one gigabyte, and a `block_on` that really only
//! looks again after a notify or at the deadline, like a sleeping kernel.

use std::collections::HashMap;
use std::fmt;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use fe_hal::{DmaRegion, Env, Level};

type Hook = Arc<dyn Fn() + Send + Sync>;

pub struct TestEnv {
    clock: AtomicU64,
    next_phys: AtomicU64,
    /// Physical start, host address, length.
    memory: Mutex<Vec<(u64, usize, usize)>>,
    pub live: AtomicUsize,
    notified: Mutex<HashMap<usize, u64>>,
    /// Stands for the interrupt controller: runs while something sleeps.
    hook: Mutex<Option<Hook>>,
    pub log: Mutex<Vec<String>>,
    /// Runs once at the next log message, to stand for another core.
    on_log: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl TestEnv {
    pub fn leak() -> &'static TestEnv {
        Self::leak_at(0x0100_0000)
    }

    /// DMA memory is handed out from `phys` upward.
    pub fn leak_at(phys: u64) -> &'static TestEnv {
        Box::leak(Box::new(TestEnv {
            clock: AtomicU64::new(0),
            next_phys: AtomicU64::new(phys),
            memory: Mutex::new(Vec::new()),
            live: AtomicUsize::new(0),
            notified: Mutex::new(HashMap::new()),
            hook: Mutex::new(None),
            log: Mutex::new(Vec::new()),
            on_log: Mutex::new(None),
        }))
    }

    pub fn time(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    pub fn advance(&self, us: u64) {
        self.clock.fetch_add(us, Ordering::SeqCst);
    }

    pub fn set_hook(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.hook.lock().unwrap() = Some(Arc::new(hook));
    }

    pub fn at_next_log(&self, f: impl FnOnce() + Send + 'static) {
        *self.on_log.lock().unwrap() = Some(Box::new(f));
    }

    /// Host pointer for `len` bytes of DMA memory at a physical address.
    pub fn host(&self, phys: u64, len: usize) -> *mut u8 {
        let memory = self.memory.lock().unwrap();
        for &(start, host, size) in memory.iter() {
            if phys >= start && phys + len as u64 <= start + size as u64 {
                return (host + (phys - start) as usize) as *mut u8;
            }
        }
        panic!("device access outside DMA memory: {phys:#x}+{len}");
    }

    fn generation(&self, key: usize) -> u64 {
        *self.notified.lock().unwrap().get(&key).unwrap_or(&0)
    }
}

impl Env for TestEnv {
    fn now_us(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::SeqCst)
    }
    fn delay_us(&self, us: u64) {
        self.advance(us);
    }
    fn sleep_us(&self, us: u64) {
        self.advance(us);
        std::thread::yield_now();
    }
    fn dma_alloc(&self, len: usize, align: usize) -> Option<DmaRegion> {
        let align = align.max(64);
        let layout = std::alloc::Layout::from_size_align(len.max(1), align).ok()?;
        // SAFETY: the layout has a size of at least one byte.
        let virt = NonNull::new(unsafe { std::alloc::alloc_zeroed(layout) })?;
        let step = (len.max(1) as u64).next_multiple_of(0x1000);
        let phys = self.next_phys.fetch_add(step, Ordering::SeqCst);
        self.memory
            .lock()
            .unwrap()
            .push((phys, virt.as_ptr() as usize, len));
        self.live.fetch_add(1, Ordering::SeqCst);
        Some(DmaRegion { virt, phys, len })
    }
    unsafe fn dma_free(&self, _region: DmaRegion) {
        // Kept mapped so that a model can still be checked. Only counted.
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
    fn dma_wmb(&self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    fn dma_rmb(&self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    fn log(&self, level: Level, args: fmt::Arguments<'_>) {
        self.log.lock().unwrap().push(format!("{level:?} {args}"));
        let hook = self.on_log.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
    }
    fn block_on(&self, key: usize, timeout_us: u64, done: &mut dyn FnMut() -> bool) -> bool {
        let start = self.time();
        let mut seen = self.generation(key);
        if done() {
            return true;
        }
        loop {
            if self.time().saturating_sub(start) >= timeout_us {
                return done();
            }
            self.advance(10);
            let hook = self.hook.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
            let now = self.generation(key);
            if now != seen {
                seen = now;
                if done() {
                    return true;
                }
            }
            std::thread::yield_now();
        }
    }
    fn notify(&self, key: usize) {
        *self.notified.lock().unwrap().entry(key).or_insert(0) += 1;
    }
}
