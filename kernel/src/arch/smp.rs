//! Starting the other three cores.

use super::{MAX_CPUS, clean_dcache, flush_dcache, secondary_start, send_event};
use crate::mm::{self, frame, phys_to_virt, virt_to_phys};
use crate::{irq, sched, time};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The boot firmware keeps the other cores in a loop that waits for an address here,
/// one entry per core ("cpu-release-addr" in the device tree).
const SPIN_TABLE: u64 = 0xD8;

/// Stack of each core, read by the assembly part.
#[unsafe(no_mangle)]
static SECONDARY_STACKS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

static ONLINE: AtomicU32 = AtomicU32::new(1);

pub fn online_count() -> usize {
    ONLINE.load(Ordering::Acquire).count_ones() as usize
}

/// Bit mask of the cores that run.
pub fn online_mask() -> u8 {
    ONLINE.load(Ordering::Acquire) as u8
}

pub fn start_others() {
    let entry = virt_to_phys(secondary_start as *const () as usize);
    for (cpu, slot_stack) in SECONDARY_STACKS.iter().enumerate().take(MAX_CPUS).skip(1) {
        let Some(stack) = frame::alloc(sched::STACK_ORDER) else {
            error!("smp: no memory for the stack of core {cpu}");
            return;
        };
        let top = phys_to_virt(stack) + (mm::PAGE_SIZE << sched::STACK_ORDER);
        slot_stack.store(top as u64, Ordering::Release);
        clean_dcache(
            &raw const SECONDARY_STACKS as usize,
            size_of_val(&SECONDARY_STACKS),
        );
        let slot = phys_to_virt(SPIN_TABLE + 8 * cpu as u64) as *mut u64;
        // SAFETY: the table is in the first page of memory, which nothing else uses.
        unsafe { slot.write_volatile(entry) };
        flush_dcache(slot as usize, 8);
        send_event();
        let start = time::now_ns();
        while online_mask() & (1 << cpu) == 0 {
            if time::now_ns() - start > 500_000_000 {
                warn!("smp: core {cpu} does not start");
                break;
            }
            core::hint::spin_loop();
        }
    }
    info!("smp: {} cores", online_count());
}

#[unsafe(no_mangle)]
extern "C" fn secondary_main(cpu: usize) -> ! {
    sched::adopt_boot_thread(cpu);
    super::trap::init();
    mm::paging::leave_boot_table();
    irq::init_cpu();
    sched::cpu_online(cpu);
    ONLINE.fetch_or(1 << cpu, Ordering::Release);
    sched::idle()
}
