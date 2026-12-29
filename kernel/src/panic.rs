//! The end of the line: report what happened and start again.

use crate::arch::{self, MAX_CPUS, cpu_id, gic, irq_mask, smp};
use crate::mm::phys_to_virt;
use crate::time::{delay_ns, now_ns};
use crate::{irq, log, sched, uart};
use core::fmt;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use fe_hal::{Mmio, RawMmio};

/// Core that panics plus one, 0 when all is well.
static PANICKING: AtomicUsize = AtomicUsize::new(0);
static STOPPED: AtomicU32 = AtomicU32::new(0);
static AGAIN: AtomicBool = AtomicBool::new(false);
/// How long the report stays on the screen before the machine starts again.
static SECONDS: AtomicU64 = AtomicU64::new(10);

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
    if let Err(other) = PANICKING.compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire) {
        if other == me {
            // The report itself failed. Perhaps the memory of the log cannot be written, so only the
            // serial port gets this.
            if !AGAIN.swap(true, Ordering::Relaxed) {
                uart::send_all(b"\npanic inside the panic handler\n");
            }
            reset();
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
        if !at.is_multiple_of(16) || at < stack.0.max(crate::mm::KERNEL_BASE) || at >= stack.1 - 16
        {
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

/// True if the calling core owns the active panic handler.
pub fn is_current_cpu_panicking() -> bool {
    let owner = PANICKING.load(Ordering::Acquire);
    if owner == 0 {
        return false;
    }
    let daif = irq_mask();
    let mine = owner == cpu_id() + 1;
    arch::irq_restore(daif);
    mine
}

/// Selftest verifying panic lock bypass only triggers on the panicking core.
pub(crate) fn selftest_panic_owner() {
    let daif = irq_mask();
    let me = cpu_id();
    let other = (me + 1) % MAX_CPUS;
    let before = is_current_cpu_panicking();
    PANICKING.store(other + 1, Ordering::Release);
    let on_other = is_current_cpu_panicking();
    PANICKING.store(me + 1, Ordering::Release);
    let on_me = is_current_cpu_panicking();
    PANICKING.store(0, Ordering::Release);
    let after = is_current_cpu_panicking();
    arch::irq_restore(daif);
    assert!(!before, "should not report panicking initially");
    assert!(!on_other, "non-panicking core must not bypass TX lock");
    assert!(on_me, "panicking core must report panicking");
    assert!(!after, "should not report panicking after clear");
}

/// Changes the time between a panic and the restart.
pub fn set_wait(seconds: u64) {
    SECONDS.store(seconds, Ordering::Relaxed);
}

fn restart() -> ! {
    // Time to read the message on a screen.
    let seconds = SECONDS.load(Ordering::Relaxed);
    log::write_panic(format_args!("restart in {seconds} seconds\n"));
    if seconds > 0 {
        let deadline = now_ns().saturating_add(seconds.saturating_mul(1_000_000_000));
        while now_ns() < deadline {
            // 4 short blinks on the green ACT LED (GPIO 42) signal a kernel panic.
            crate::dev::board::act_led_blink(4, |us| {
                let left = deadline.saturating_sub(now_ns());
                let step = us.saturating_mul(1000).min(left);
                if step > 0 {
                    delay_ns(step);
                }
            });
        }
    }
    reset()
}

/// Restarts the board through the watchdog, without asking anybody.
/// Register layout from the FreeBSD driver bcm2835_wdog.c.
pub fn reset() -> ! {
    const PASSWORD: u32 = 0x5A00_0000;
    // SAFETY: the power management block is mapped as device memory.
    let pm = unsafe { RawMmio::new(phys_to_virt(crate::board::current().watchdog_phys)) };
    pm.write32(0x24, PASSWORD | 10);
    pm.write32(
        0x1C,
        PASSWORD | (pm.read32(0x1C) & !0x30 & 0x00FF_FFFF) | 0x20,
    );
    loop {
        arch::wait_for_interrupt();
    }
}
