//! An `Env` whose DMA memory has addresses of its own, below 1 GiB, so that the
//! model can tell when the controller touches memory it must not touch.

use fe_hal::{DmaRegion, Env, Level};
use std::collections::BTreeMap;
use std::fmt;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

struct Area {
    ptr: usize,
    len: usize,
    alive: bool,
}

#[derive(Default)]
struct Areas {
    map: BTreeMap<u64, Area>,
    next: u64,
}

type Hook = Arc<dyn Fn() + Send + Sync>;

pub struct TestEnv {
    clock: AtomicU64,
    areas: Mutex<Areas>,
    /// Lets the device model move on.
    pub step: Mutex<Option<Hook>>,
    /// Delivers a pending interrupt.
    pub interrupt: Mutex<Option<Hook>>,
    pub violations: Mutex<Vec<String>>,
    verbose: AtomicBool,
}

impl TestEnv {
    pub fn leak() -> &'static TestEnv {
        Box::leak(Box::new(TestEnv {
            clock: AtomicU64::new(1),
            areas: Mutex::new(Areas {
                map: BTreeMap::new(),
                next: 0x1000_0000,
            }),
            step: Mutex::new(None),
            interrupt: Mutex::new(None),
            violations: Mutex::new(Vec::new()),
            verbose: AtomicBool::new(std::env::var_os("FE_MOCK_LOG").is_some()),
        }))
    }

    pub fn time(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    pub fn violate(&self, what: String) {
        if self.verbose.load(Ordering::Relaxed) {
            eprintln!("VIOLATION {what}");
        }
        let mut v = self.violations.lock().unwrap();
        if v.len() < 50 {
            v.push(what);
        }
    }

    pub fn live_areas(&self) -> usize {
        self.areas
            .lock()
            .unwrap()
            .map
            .values()
            .filter(|a| a.alive)
            .count()
    }

    /// Host pointer for a device access, `None` when it is not allowed.
    fn find(&self, phys: u64, len: usize, what: &str) -> Option<usize> {
        let areas = self.areas.lock().unwrap();
        let hit = areas
            .map
            .range(..=phys)
            .next_back()
            .filter(|(base, a)| phys + len as u64 <= **base + a.len as u64);
        match hit {
            Some((base, a)) if a.alive => Some(a.ptr + (phys - base) as usize),
            Some(_) => {
                drop(areas);
                self.violate(format!("{what}: freed memory at {phys:#x}+{len}"));
                None
            }
            None => {
                drop(areas);
                self.violate(format!("{what}: not allocated {phys:#x}+{len}"));
                None
            }
        }
    }

    pub fn read(&self, phys: u64, buf: &mut [u8], what: &str) -> bool {
        match self.find(phys, buf.len(), what) {
            Some(p) => {
                for (i, b) in buf.iter_mut().enumerate() {
                    // SAFETY: inside a live allocation, `find` checked it.
                    *b = unsafe { ((p + i) as *const u8).read_volatile() };
                }
                true
            }
            None => {
                buf.fill(0);
                false
            }
        }
    }

    pub fn write(&self, phys: u64, data: &[u8], what: &str) {
        if let Some(p) = self.find(phys, data.len(), what) {
            for (i, b) in data.iter().enumerate() {
                // SAFETY: inside a live allocation, `find` checked it.
                unsafe { ((p + i) as *mut u8).write_volatile(*b) };
            }
        }
    }

    pub fn read32(&self, phys: u64, what: &str) -> u32 {
        let mut b = [0; 4];
        self.read(phys, &mut b, what);
        u32::from_le_bytes(b)
    }

    pub fn read64(&self, phys: u64, what: &str) -> u64 {
        let mut b = [0; 8];
        self.read(phys, &mut b, what);
        u64::from_le_bytes(b)
    }

    pub fn write32(&self, phys: u64, v: u32, what: &str) {
        self.write(phys, &v.to_le_bytes(), what);
    }

    fn advance(&self, us: u64, interrupts: bool) {
        self.clock.fetch_add(us, Ordering::SeqCst);
        let step = self.step.lock().unwrap().clone();
        if let Some(f) = step {
            f();
        }
        if interrupts {
            let irq = self.interrupt.lock().unwrap().clone();
            if let Some(f) = irq {
                f();
            }
        }
    }
}

impl Env for TestEnv {
    fn now_us(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::SeqCst)
    }
    fn delay_us(&self, us: u64) {
        self.advance(us, false);
    }
    fn sleep_us(&self, us: u64) {
        self.advance(us, true);
        std::thread::yield_now();
    }
    fn dma_alloc(&self, len: usize, align: usize) -> Option<DmaRegion> {
        let align = align.max(64);
        let layout = std::alloc::Layout::from_size_align(len.max(1), align).ok()?;
        // SAFETY: the layout has a size of at least one byte.
        let ptr = NonNull::new(unsafe { std::alloc::alloc_zeroed(layout) })?;
        let mut areas = self.areas.lock().unwrap();
        let phys = areas.next.next_multiple_of(align as u64);
        // A gap behind every allocation catches what runs over its end.
        areas.next = phys + len as u64 + 64;
        assert!(areas.next < 0x4000_0000, "test ran out of DMA addresses");
        areas.map.insert(
            phys,
            Area {
                ptr: ptr.as_ptr() as usize,
                len,
                alive: true,
            },
        );
        Some(DmaRegion {
            virt: ptr,
            phys,
            len,
        })
    }
    unsafe fn dma_free(&self, region: DmaRegion) {
        // Kept mapped, so that a late access is reported and does no harm.
        match self.areas.lock().unwrap().map.get_mut(&region.phys) {
            Some(a) if a.alive => a.alive = false,
            _ => self.violate(format!("freed twice {:#x}", region.phys)),
        }
    }
    fn dma_wmb(&self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    fn dma_rmb(&self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    fn log(&self, level: Level, args: fmt::Arguments<'_>) {
        if self.verbose.load(Ordering::Relaxed) {
            eprintln!("[{}] [{level:?}] {args}", self.time());
        }
    }
}
