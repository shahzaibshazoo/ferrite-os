//! The parts that depend on the processor, a Cortex-A72 at EL1.

use core::arch::{asm, global_asm};

pub mod gic;
pub mod smp;
pub mod timer;
pub mod trap;

global_asm!(include_str!("boot.s"));
global_asm!(include_str!("vectors.s"));
global_asm!(include_str!("switch.s"));
global_asm!(include_str!("fp.s"));

pub const MAX_CPUS: usize = 4;
const CACHE_LINE: usize = 64;

/// Reads a system register by name.
macro_rules! read_reg {
    ($name:literal) => {{
        let value: u64;
        // SAFETY: reading this register has no side effect.
        #[allow(unused_unsafe)]
        unsafe {
            core::arch::asm!(concat!("mrs {}, ", $name), out(reg) value, options(nomem, nostack, preserves_flags))
        };
        value
    }};
}
pub(crate) use read_reg;

/// Writes a system register by name. The caller adds the `isb` where it matters.
macro_rules! write_reg {
    ($name:literal, $value:expr) => {{
        let value: u64 = $value;
        core::arch::asm!(concat!("msr ", $name, ", {}"), in(reg) value, options(nostack, preserves_flags))
    }};
}
pub(crate) use write_reg;

/// Number of the core this code runs on. Only stable while interrupts are masked.
#[inline]
pub fn cpu_id() -> usize {
    (read_reg!("mpidr_el1") & 3) as usize
}

/// Masks interrupts and returns the state before, for [`irq_restore`].
#[inline]
pub fn irq_mask() -> u64 {
    let daif = read_reg!("daif");
    // SAFETY: masking interrupts is always allowed. No `nomem`, so it also orders memory accesses for the compiler.
    unsafe { asm!("msr daifset, #2", options(nostack, preserves_flags)) };
    daif
}

#[inline]
pub fn irq_restore(daif: u64) {
    // SAFETY: the value came from `irq_mask`.
    unsafe { asm!("msr daif, {}", in(reg) daif, options(nostack, preserves_flags)) };
}

#[inline]
pub fn irq_enable() {
    // SAFETY: the vector table is installed before the first call.
    unsafe { asm!("msr daifclr, #2", options(nostack, preserves_flags)) };
}

/// Whether a saved state had interrupts enabled.
#[inline]
pub fn irqs_were_on(daif: u64) -> bool {
    daif & (1 << 7) == 0
}

#[inline]
pub fn irqs_on() -> bool {
    irqs_were_on(read_reg!("daif"))
}

/// Sleeps until an interrupt is pending, also when interrupts are masked.
#[inline]
pub fn wait_for_interrupt() {
    // SAFETY: only pauses the core.
    unsafe { asm!("dsb sy", "wfi", options(nostack, preserves_flags)) };
}

#[inline]
pub fn isb() {
    // SAFETY: a barrier.
    unsafe { asm!("isb", options(nostack, preserves_flags)) };
}

#[inline]
pub fn dsb_ish() {
    // SAFETY: a barrier.
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
}

/// Orders earlier writes to memory before later page-table descriptor stores across inner-shareable cores.
#[inline]
pub fn dsb_ishst() {
    // SAFETY: a barrier.
    unsafe { asm!("dsb ishst", options(nostack, preserves_flags)) };
}

/// Makes this core forget all address translations.
pub fn flush_own_tlb() {
    // SAFETY: translations are found again in the tables.
    unsafe {
        asm!(
            "dsb nshst",
            "tlbi vmalle1",
            "dsb nsh",
            "isb",
            options(nostack, preserves_flags)
        )
    };
}

/// Orders writes to memory before a following register write that starts a device.
#[inline]
pub fn dsb_st() {
    // SAFETY: a barrier.
    unsafe { asm!("dsb st", options(nostack, preserves_flags)) };
}

/// Orders an earlier register read before following reads of memory.
#[inline]
pub fn dsb_ld() {
    // SAFETY: a barrier.
    unsafe { asm!("dsb ld", options(nostack, preserves_flags)) };
}

#[inline]
pub fn send_event() {
    // SAFETY: only wakes cores from wfe.
    unsafe { asm!("dsb sy", "sev", options(nostack, preserves_flags)) };
}

/// Writes cached data back to memory and drops the lines.
pub fn flush_dcache(start: usize, len: usize) {
    let mut line = start & !(CACHE_LINE - 1);
    while line < start + len {
        // SAFETY: the caller passes mapped memory. Cleaning and invalidating never loses data.
        unsafe { asm!("dc civac, {}", in(reg) line, options(nostack, preserves_flags)) };
        line += CACHE_LINE;
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

/// Writes back and empties all data caches of this core and the shared level 2 cache.
/// Works on the cache structure instead of addresses, which is only reliable while no other core
/// uses its caches. For early boot. See the ARMv8-A Architecture Reference Manual, D7.5.
pub fn flush_all_dcache() {
    let levels = read_reg!("clidr_el1");
    // SAFETY: cleaning and invalidating never loses data.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
        for level in 0..7u64 {
            if (levels >> (3 * level)) & 7 < 2 {
                continue;
            }
            write_reg!("csselr_el1", level << 1);
            isb();
            let size = read_reg!("ccsidr_el1");
            let line_shift = (size & 7) + 4;
            let ways = ((size >> 3) & 0x3FF) as u32;
            let sets = (size >> 13) & 0x7FFF;
            // The way number sits at the top of the lower 32 bits.
            let way_shift = ways.leading_zeros().min(31);
            for way in 0..=ways as u64 {
                for set in 0..=sets {
                    let v = (way << way_shift) & 0xFFFF_FFFF | set << line_shift | level << 1;
                    asm!("dc cisw, {}", in(reg) v, options(nostack, preserves_flags));
                }
            }
        }
        write_reg!("csselr_el1", 0);
        asm!("dsb sy", "isb", options(nostack, preserves_flags));
    }
}

/// Writes cached data back to memory, so that it survives a reset of the processor.
pub fn clean_dcache(start: usize, len: usize) {
    let mut line = start & !(CACHE_LINE - 1);
    while line < start + len {
        // SAFETY: as in `flush_dcache`.
        unsafe { asm!("dc cvac, {}", in(reg) line, options(nostack, preserves_flags)) };
        line += CACHE_LINE;
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

/// Makes freshly written instructions visible to instruction fetches on all cores.
pub fn sync_icache(start: usize, len: usize) {
    let first = start & !(CACHE_LINE - 1);
    let mut line = first;
    while line < start + len {
        // SAFETY: as in `flush_dcache`.
        unsafe { asm!("dc cvau, {}", in(reg) line, options(nostack, preserves_flags)) };
        line += CACHE_LINE;
    }
    dsb_ish();
    line = first;
    while line < start + len {
        // SAFETY: dropping instruction cache lines is always allowed.
        unsafe { asm!("ic ivau, {}", in(reg) line, options(nostack, preserves_flags)) };
        line += CACHE_LINE;
    }
    dsb_ish();
    isb();
}

/// Zeroes one page, one cache line at a time.
pub fn zero_page(virt: usize) {
    debug_assert!(virt.is_multiple_of(4096));
    let mut line = virt;
    while line < virt + 4096 {
        // SAFETY: the caller owns this page of cacheable memory. The block size of DC ZVA on the A72 is 64 bytes.
        unsafe { asm!("dc zva, {}", in(reg) line, options(nostack, preserves_flags)) };
        line += CACHE_LINE;
    }
}

/// Registers that survive a function call, kept while a thread does not run.
#[repr(C)]
#[derive(Debug)]
pub struct Context {
    /// x19 to x30
    pub regs: [u64; 12],
    pub sp: u64,
}

impl Context {
    pub const ZERO: Context = Context {
        regs: [0; 12],
        sp: 0,
    };
}

/// Floating point registers of a user thread.
#[repr(C, align(16))]
pub struct FpState {
    q: [u128; 32],
    fpsr: u64,
    fpcr: u64,
}

impl FpState {
    pub const ZERO: FpState = FpState {
        q: [0; 32],
        fpsr: 0,
        fpcr: 0,
    };
}

unsafe extern "C" {
    pub fn cpu_switch(prev: *mut Context, next: *const Context);
    pub fn thread_start();
    pub fn fp_save(state: *mut FpState);
    pub fn fp_restore(state: *const FpState);
    pub fn enter_user(frame: *const trap::TrapFrame) -> !;
    pub fn install_kernel_table(l1_phys: u64);
    pub fn secondary_start();
}
