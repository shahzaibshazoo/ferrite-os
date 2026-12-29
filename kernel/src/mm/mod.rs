//! Memory: physical frames, the kernel heap, page tables, DMA memory and address spaces of programs.

use crate::boot::{BootInfo, Region};

pub mod dma;
pub mod frame;
pub mod heap;
pub mod paging;
pub mod space;

pub const PAGE_SIZE: usize = 4096;
/// All physical memory and all devices are mapped here, address 0 first.
pub const KERNEL_BASE: usize = 0xFFFF_FF80_0000_0000;
const GIB: u64 = 1 << 30;
/// Keep DMA buffers below 960 MiB on BCM2711 for PCIe/VL805 inbound safety.
const DMA_LIMIT: u64 = 0x3C00_0000;

#[inline]
pub const fn phys_to_virt(phys: u64) -> usize {
    KERNEL_BASE + phys as usize
}

#[inline]
pub const fn virt_to_phys(virt: usize) -> u64 {
    (virt - KERNEL_BASE) as u64
}

pub const fn page_up(x: usize) -> usize {
    (x + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}

unsafe extern "C" {
    static __kernel_start: u8;
    static __text_end: u8;
    static __rodata_end: u8;
    static __kernel_end: u8;
}

/// Kernel log and panic message of the previous run. It lies at a fixed place outside of
/// everything the boot firmware loads, so it survives a restart that keeps the power on.
pub const LOG_REGION: Region = Region {
    start: 0x01E0_0000,
    end: 0x01E4_0000,
};

/// Whether something that the boot firmware has loaded is clear of the kernel and its log.
pub fn is_outside_kernel(r: Region) -> bool {
    let kernel = Region {
        start: virt_to_phys(&raw const __kernel_start as usize),
        end: virt_to_phys(&raw const __kernel_end as usize),
    };
    [kernel, LOG_REGION]
        .iter()
        .all(|x| r.end <= x.start || r.start >= x.end)
}

/// A list of regions that must not be handed out, small enough for the boot stack.
struct Reserved {
    list: [Region; 24],
    len: usize,
}

impl Reserved {
    fn add(&mut self, start: u64, end: u64) {
        let r = Region {
            start: start & !(PAGE_SIZE as u64 - 1),
            end: page_up(end as usize) as u64,
        };
        if r.start < r.end {
            assert!(self.len < self.list.len(), "too many reserved regions");
            self.list[self.len] = r;
            self.len += 1;
            self.list[..self.len].sort_unstable_by_key(|r| r.start);
        }
    }

    fn overlaps(&self, r: Region) -> bool {
        self.list[..self.len]
            .iter()
            .any(|x| x.start < r.end && r.start < x.end)
    }

    /// Calls `each` for the parts of `r` that are not reserved.
    fn free_parts(&self, r: Region, mut each: impl FnMut(Region)) {
        let mut at = r.start;
        for x in &self.list[..self.len] {
            if x.end <= at || x.start >= r.end {
                continue;
            }
            if x.start > at {
                each(Region {
                    start: at,
                    end: x.start,
                });
            }
            at = at.max(x.end);
        }
        if at < r.end {
            each(Region {
                start: at,
                end: r.end,
            });
        }
    }

    /// Finds room in memory below `limit`, as high as possible, and reserves it.
    fn take(&mut self, ram: &[Region], len: u64, align: u64, limit: u64) -> Option<Region> {
        let mut best: Option<Region> = None;
        for r in ram {
            let mut end = r.end.min(limit) & !(align - 1);
            while end >= r.start + len {
                let c = Region {
                    start: end - len,
                    end,
                };
                if !self.overlaps(c) {
                    if best.is_none_or(|b| c.start > b.start) {
                        best = Some(c);
                    }
                    break;
                }
                end -= align;
            }
        }
        let b = best?;
        self.add(b.start, b.end);
        Some(b)
    }
}

/// Sets up everything. Only memory below 1 GiB is mapped when this is called.
pub fn init(boot: &BootInfo) {
    // The linker script defines these symbols, only their addresses are used.
    let kernel = virt_to_phys(&raw const __kernel_start as usize);
    let text_end = virt_to_phys(&raw const __text_end as usize);
    let rodata_end = virt_to_phys(&raw const __rodata_end as usize);
    let kernel_end = virt_to_phys(&raw const __kernel_end as usize);
    let ram = boot.memory();
    let total: u64 = ram.iter().map(|r| r.end - r.start).sum();
    let top = ram.iter().map(|r| r.end).max().unwrap_or(0);
    let mut reserved = Reserved {
        list: [Region { start: 0, end: 0 }; 24],
        len: 0,
    };
    // Start code of the firmware, with the table that holds the other cores.
    reserved.add(0, 0x1_0000);
    reserved.add(kernel, kernel_end);
    reserved.add(LOG_REGION.start, LOG_REGION.end);
    if let Some(r) = boot.initrd {
        reserved.add(r.start, r.end);
    }
    for r in boot.reserved() {
        reserved.add(r.start, r.end);
    }
    let frames = (top / PAGE_SIZE as u64) as usize;
    let block = (PAGE_SIZE << frame::MAX_ORDER) as u64;
    let pool_len = if total >= 2 * GIB - (128 << 20) {
        32 << 20
    } else {
        16 << 20
    };
    let pool = reserved
        .take(ram, pool_len, block, DMA_LIMIT)
        .expect("no room for device memory");
    let state = reserved
        .take(ram, page_up(frames) as u64, PAGE_SIZE as u64, GIB)
        .expect("no room for the frame table");

    let mut map = paging::KernelMap::new();
    for r in ram {
        // Cut the memory wherever the permissions change.
        let mut special = Reserved {
            list: [Region { start: 0, end: 0 }; 24],
            len: 0,
        };
        special.add(kernel, rodata_end);
        special.add(pool.start, pool.end);
        if let Some(i) = boot.initrd {
            special.add(i.start, i.end);
        }
        special.free_parts(*r, |p| map.add(p, paging::KERNEL_DATA));
    }
    map.add(
        Region {
            start: kernel,
            end: text_end,
        },
        paging::KERNEL_CODE,
    );
    map.add(
        Region {
            start: text_end,
            end: rodata_end,
        },
        paging::KERNEL_CONST,
    );
    map.add(pool, paging::KERNEL_UNCACHED);
    if let Some(i) = boot.initrd {
        map.add(
            Region {
                start: i.start & !(PAGE_SIZE as u64 - 1),
                end: page_up(i.end as usize) as u64,
            },
            paging::KERNEL_CONST,
        );
    }
    // Between the end of our memory and 1 GiB lies the memory of the video processor with the frame buffer.
    let low_end = ram
        .iter()
        .filter(|r| r.end <= GIB)
        .map(|r| r.end)
        .max()
        .unwrap_or(GIB);
    let vc_limit = crate::board::current()
        .device_regions
        .iter()
        .filter(|r| r.start < GIB)
        .map(|r| r.start)
        .min()
        .unwrap_or(GIB);
    if low_end < vc_limit {
        map.add(
            Region {
                start: low_end,
                end: vc_limit,
            },
            paging::KERNEL_UNCACHED,
        );
    }
    for &r in crate::board::current().device_regions {
        map.add(r, paging::KERNEL_DEVICE);
    }
    map.activate();

    // SAFETY: the region was reserved for this and is mapped now.
    unsafe { frame::init(phys_to_virt(state.start) as *mut u8, frames) };
    for r in ram {
        reserved.free_parts(*r, |p| {
            // SAFETY: memory that belongs to nobody, handed over once.
            unsafe { frame::add_region(p.start, p.end) }
        });
    }
    // SAFETY: the pool was reserved for this and is mapped uncached.
    unsafe { dma::init(pool) };
    let (_, free) = frame::stats();
    info!(
        "memory: {} MiB, {} MiB free, {} MiB for devices",
        total >> 20,
        (free * PAGE_SIZE) >> 20,
        pool_len >> 20
    );
}
