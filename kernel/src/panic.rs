//! The end of the line: report what happened and start again.

use crate::arch::{self, MAX_CPUS, cpu_id, gic, irq_mask, smp};
use crate::mm::phys_to_virt;
use crate::time::{delay_ns, now_ns};
use crate::{irq, log, sched};
use core::fmt;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use fe_hal::{Mmio, RawMmio};

/// Core that panics plus one, 0 when all is well.
static PANICKING: AtomicUsize = AtomicUsize::new(0);
static STOPPED: AtomicU32 = AtomicU32::new(0);
/// Set by the self test, so that a failure ends the emulator instead of starting again.
static HALT: AtomicBool = AtomicBool::new(false);

struct Writer;

impl fmt::Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        log::write_panic(format_args!("{s}"));
        Ok(())
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    use fmt::Write;
    irq_mask();
    let me = cpu_id() + 1;
    if let Err(other) =
        PANICKING.compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire)
    {
        if other == me {
            // The report itself failed.
            log::write_panic(format_args!("\npanic inside the panic handler\n"));
            restart();
        }
        stop_core();
    }
    stop_others(me - 1);
    log::flush_tail();
    let mut w = Writer;
    let t = sched::current();
    let _ = writeln!(
        w,
        "\nkernel panic on core {} in thread {} after {} ms",
        me - 1,
        t.id(),
        now_ns() / 1_000_000
    );
    let _ = writeln!(w, "{}", info.message());
    if let Some(l) = info.location() {
        let _ = writeln!(w, "at {}:{}", l.file(), l.line());
    }
    for cpu in 0..MAX_CPUS {
        if let Some(id) = sched::running_on(cpu) {
            let _ = writeln!(w, "core {cpu}: thread {id}");
        }
    }
    let _ = write!(w, "backtrace:");
    let fp: u64;
    // SAFETY: only copies the frame pointer.
    unsafe { core::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack)) };
    backtrace(fp, t.stack_range(), |pc| {
        let _ = write!(w, " {pc:x}");
    });
    let _ = writeln!(w);
    restart()
}

/// Follows the chain of frame pointers, which the kernel is compiled to keep.
pub fn backtrace(mut fp: u64, stack: (usize, usize), mut each: impl FnMut(u64)) {
    for _ in 0..32 {
        let at = fp as usize;
        if !at.is_multiple_of(16) || at < stack.0.max(crate::mm::KERNEL_BASE) || at >= stack.1 - 16 {
            break;
        }
        // SAFETY: inside the stack of the current thread.
        let [next, pc] = unsafe { (at as *const [u64; 2]).read_volatile() };
        if pc == 0 {
            break;
        }
        each(pc);
        if next <= fp {
            break;
        }
        fp = next;
    }
}

fn stop_others(me: usize) {
    let others = smp::online_mask() & !(1 << me);
    if others == 0 {
        return;
    }
    gic::send(irq::SGI_STOP, others);
    let start = now_ns();
    while STOPPED.load(Ordering::Acquire) & others as u32 != others as u32
        && now_ns() - start < 20_000_000
    {
        core::hint::spin_loop();
    }
}

/// Stops this core because another one panics.
pub fn stop_core() -> ! {
    irq_mask();
    STOPPED.fetch_or(1 << cpu_id(), Ordering::Release);
    loop {
        arch::wait_for_interrupt();
    }
}

/// A spin lock was held for ten seconds.
pub fn lock_stuck(address: usize) -> ! {
    panic!("spin lock at {address:x} is never released")
}

/// Keeps the machine stopped after a panic, for tests.
pub fn halt_on_panic() {
    HALT.store(true, Ordering::Relaxed);
}

fn restart() -> ! {
    if HALT.load(Ordering::Relaxed) {
        log::write_panic(format_args!("halted\n"));
        reset();
    }
    // Time to read the message on a screen.
    log::write_panic(format_args!("restart in 10 seconds\n"));
    for _ in 0..10 {
        delay_ns(1_000_000_000);
    }
    reset()
}

/// Restarts the board through the watchdog, without asking anybody.
/// Register layout from the FreeBSD driver bcm2835_wdog.c.
pub fn reset() -> ! {
    const PASSWORD: u32 = 0x5A00_0000;
    // SAFETY: the power management block is mapped as device memory.
    let pm = unsafe { RawMmio::new(phys_to_virt(0xFE10_0000)) };
    pm.write32(0x24, PASSWORD | 10);
    pm.write32(0x1C, PASSWORD | (pm.read32(0x1C) & !0x30 & 0x00FF_FFFF) | 0x20);
    loop {
        arch::wait_for_interrupt();
    }
}
