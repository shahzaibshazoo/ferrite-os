//! Entry into the kernel from interrupts, faults and system calls.

use super::{irq_enable, irq_mask, isb, write_reg};
use crate::{irq, sched, user};
use core::fmt;

/// Everything a thread had in its registers when it entered the kernel.
/// The layout is known to vectors.s.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TrapFrame {
    pub x: [u64; 31],
    /// Stack pointer of user mode.
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
    pub esr: u64,
    pub far: u64,
}

const _: () = assert!(size_of::<TrapFrame>() == 288);

impl fmt::Display for TrapFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "pc {:016x} sp {:016x} pstate {:08x} esr {:08x} far {:016x}",
            self.pc, self.sp, self.pstate, self.esr, self.far
        )?;
        for (i, x) in self.x.iter().enumerate() {
            write!(
                f,
                "x{i:<2} {x:016x}{}",
                if i % 4 == 3 { "\n" } else { "  " }
            )?;
        }
        Ok(())
    }
}

/// Exception classes of ESR_EL1.
pub mod class {
    pub const UNKNOWN: u64 = 0x00;
    pub const ILLEGAL_STATE: u64 = 0x0E;
    pub const SVC64: u64 = 0x15;
    pub const SYSTEM_REGISTER: u64 = 0x18;
    pub const CODE_ABORT_USER: u64 = 0x20;
    pub const CODE_ABORT_KERNEL: u64 = 0x21;
    pub const PC_ALIGNMENT: u64 = 0x22;
    pub const DATA_ABORT_USER: u64 = 0x24;
    pub const DATA_ABORT_KERNEL: u64 = 0x25;
    pub const SP_ALIGNMENT: u64 = 0x26;
    pub const FLOATING_POINT: u64 = 0x2C;
    pub const BREAKPOINT: u64 = 0x3C;
}

unsafe extern "C" {
    static vectors: u8;
}

/// On every core, before interrupts are enabled.
pub fn init() {
    // SAFETY: `vectors` is an aligned table of handlers.
    unsafe {
        write_reg!("vbar_el1", &raw const vectors as u64);
        isb();
        // From now on asynchronous aborts are reported instead of staying pending.
        core::arch::asm!("msr daifclr, #4", options(nostack));
    }
}

#[unsafe(no_mangle)]
extern "C" fn trap_entry(frame: &mut TrapFrame, kind: u64) {
    match kind {
        // Interrupt in the kernel
        1 => {
            irq::dispatch(frame);
            sched::preempt_after_irq();
        }
        // System call or fault in a program
        4 => {
            irq_enable();
            if frame.esr >> 26 == class::SVC64 {
                user::system_call(frame);
            } else {
                user::fault(frame);
            }
            leave_to_user(frame);
        }
        // Interrupt in a program
        5 => {
            irq::dispatch(frame);
            leave_to_user(frame);
        }
        3 | 7 => {
            // An asynchronous abort says that some earlier access to a device or to memory failed.
            panic!("asynchronous abort\n{frame}")
        }
        0 => panic!("{}\n{frame}", describe(frame.esr)),
        _ => panic!("unexpected exception {kind}\n{frame}"),
    }
}

/// The last checks before a thread goes back to user mode. Returns with interrupts masked.
pub fn leave_to_user(frame: &mut TrapFrame) {
    loop {
        irq_mask();
        if sched::take_resched() {
            sched::yield_now();
        } else if sched::current().needs_attention() {
            irq_enable();
            user::handle_signals(frame);
        } else {
            return;
        }
    }
}

fn describe(esr: u64) -> &'static str {
    match esr >> 26 {
        class::UNKNOWN => "undefined instruction in the kernel",
        class::ILLEGAL_STATE => "illegal execution state in the kernel",
        class::CODE_ABORT_KERNEL => "instruction abort in the kernel",
        class::PC_ALIGNMENT | class::SP_ALIGNMENT => "alignment fault in the kernel",
        class::DATA_ABORT_KERNEL if esr & (1 << 6) != 0 => "bad write in the kernel",
        class::DATA_ABORT_KERNEL => "bad read in the kernel",
        class::BREAKPOINT => "breakpoint in the kernel",
        _ => "exception in the kernel",
    }
}
