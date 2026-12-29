//! Interrupt controller abstraction: ARM GIC-400 (Pi 4) and BCM2836 Local + BCM2835 GPU IC (Pi 3B+).

use crate::arch::{cpu_id, timer};
use crate::board::{self, InterruptController};
use crate::mm::phys_to_virt;
use crate::profile;
use fe_hal::{Mmio, RawMmio};

// GIC-400 (GICv2) registers
const GICD_CTLR: usize = 0x000;
const GICD_TYPER: usize = 0x004;
const GICD_ISENABLER: usize = 0x100;
const GICD_ICENABLER: usize = 0x180;
const GICD_ICPENDR: usize = 0x280;
const GICD_ICACTIVER: usize = 0x380;
const GICD_IPRIORITYR: usize = 0x400;
const GICD_ITARGETSR: usize = 0x800;
const GICD_ICFGR: usize = 0xC00;
const GICD_SGIR: usize = 0xF00;

const GICC_CTLR: usize = 0x00;
const GICC_PMR: usize = 0x04;
const GICC_BPR: usize = 0x08;
const GICC_IAR: usize = 0x0C;
const GICC_EOIR: usize = 0x10;

// BCM2836 local peripherals (QA7_rev3.4, base 0x4000_0000)
const LOCAL_GPU_ROUTING: usize = 0x00C;
const LOCAL_TIMER_CTRL: usize = 0x040; // + 4 * core
const LOCAL_MBOX_CTRL: usize = 0x050; // + 4 * core
const LOCAL_IRQ_SOURCE: usize = 0x060; // + 4 * core
const LOCAL_MBOX0_SET: usize = 0x080; // + 0x10 * core
const LOCAL_MBOX0_RDCLR: usize = 0x0C0; // + 0x10 * core

const LOCAL_SRC_CNTPNS: u32 = 1 << 1;
const LOCAL_SRC_CNTV: u32 = 1 << 3;
const LOCAL_SRC_MBOX0: u32 = 1 << 4;
const LOCAL_SRC_GPU: u32 = 1 << 8;

// BCM2835 GPU interrupt controller (base 0x3F00_B200)
const IC_BASIC_PENDING: usize = 0x00;
const IC_PENDING_1: usize = 0x04;
const IC_PENDING_2: usize = 0x08;
const IC_ENABLE_1: usize = 0x10;
const IC_ENABLE_2: usize = 0x14;
const IC_ENABLE_BASIC: usize = 0x18;
const IC_DISABLE_1: usize = 0x1C;
const IC_DISABLE_2: usize = 0x20;
const IC_DISABLE_BASIC: usize = 0x24;

// Virtual IRQ offsets for BCM2836+BCM2835 (collision-free with 0..31 SGIs and ARM timers)
const BCM_BASIC_BASE: u32 = 64;
const BCM_GPU1_BASE: u32 = 96;
const BCM_GPU2_BASE: u32 = 128;

/// Interrupts 0 to 15 are software generated, 16 to 31 private to a core, the rest shared.
pub const MAX_IRQ: u32 = 256;
const PRIORITY: u32 = 0xA0A0_A0A0;

#[inline]
fn mmio(phys: u64) -> RawMmio {
    // SAFETY: interrupt controller bases are mapped as device memory in `mm::init`.
    unsafe { RawMmio::new(phys_to_virt(phys)) }
}

/// Once, on the first core.
pub fn init_distributor() {
    match board::current().intc {
        InterruptController::GicV2 { gicd, .. } => {
            let d = mmio(gicd);
            d.write32(GICD_CTLR, 0);
            let lines = (((d.read32(GICD_TYPER) & 0x1F) + 1) * 32).min(MAX_IRQ) as usize;
            for i in (32..lines).step_by(32) {
                d.write32(GICD_ICENABLER + i / 8, u32::MAX);
                d.write32(GICD_ICPENDR + i / 8, u32::MAX);
                d.write32(GICD_ICACTIVER + i / 8, u32::MAX);
            }
            for i in (32..lines).step_by(4) {
                d.write32(GICD_IPRIORITYR + i, PRIORITY);
                d.write32(GICD_ITARGETSR + i, 0x0101_0101);
            }
            for i in (32..lines).step_by(16) {
                // Level triggered, as all devices we use are.
                d.write32(GICD_ICFGR + i / 4, 0);
            }
            // The second bit only exists without the security extension, then it covers the other group.
            d.write32(GICD_CTLR, 3);
        }
        InterruptController::Bcm2836Local {
            local_base,
            ic_base,
        } => {
            let ic = mmio(ic_base);
            ic.write32(IC_DISABLE_1, u32::MAX);
            ic.write32(IC_DISABLE_2, u32::MAX);
            ic.write32(IC_DISABLE_BASIC, u32::MAX);
            // Route GPU IRQs and FIQs to core 0.
            mmio(local_base).write32(LOCAL_GPU_ROUTING, 0);
        }
    }
}

/// On every core.
pub fn init_cpu() {
    match board::current().intc {
        InterruptController::GicV2 { gicd, gicc } => {
            let d = mmio(gicd);
            d.write32(GICD_ICENABLER, 0xFFFF_0000);
            d.write32(GICD_ICACTIVER, u32::MAX);
            d.write32(GICD_ISENABLER, 0x0000_FFFF);
            for i in (0..32).step_by(4) {
                d.write32(GICD_IPRIORITYR + i, PRIORITY);
            }
            let c = mmio(gicc);
            c.write32(GICC_PMR, 0xF0);
            c.write32(GICC_BPR, 0);
            c.write32(GICC_CTLR, 1);
        }
        InterruptController::Bcm2836Local { local_base, .. } => {
            let c = cpu_id();
            let local = mmio(local_base);
            local.write32(LOCAL_MBOX0_RDCLR + c * 0x10, u32::MAX);
            local.write32(LOCAL_TIMER_CTRL + c * 4, 0);
            // Enable Mailbox 0 IRQ on this core for SGI IPIs.
            local.write32(LOCAL_MBOX_CTRL + c * 4, 1);
        }
    }
}

/// Lets an interrupt through, shared ones only to the cores in `targets`.
pub fn enable(irq: u32, targets: u8) {
    match board::current().intc {
        InterruptController::GicV2 { gicd, .. } => {
            let d = mmio(gicd);
            if irq >= 32 {
                d.write8(GICD_ITARGETSR + irq as usize, targets);
            }
            d.write32(GICD_ISENABLER + (irq / 32 * 4) as usize, 1 << (irq % 32));
        }
        InterruptController::Bcm2836Local {
            local_base,
            ic_base,
        } => {
            let c = cpu_id();
            match irq {
                0..16 => {
                    mmio(local_base).modify32(LOCAL_MBOX_CTRL + c * 4, 1, 1);
                }
                timer::TIMER_IRQ => {
                    mmio(local_base).modify32(
                        LOCAL_TIMER_CTRL + c * 4,
                        LOCAL_SRC_CNTV,
                        LOCAL_SRC_CNTV,
                    );
                }
                profile::IRQ => {
                    mmio(local_base).modify32(
                        LOCAL_TIMER_CTRL + c * 4,
                        LOCAL_SRC_CNTPNS,
                        LOCAL_SRC_CNTPNS,
                    );
                }
                BCM_BASIC_BASE..72 => {
                    mmio(ic_base).write32(IC_ENABLE_BASIC, 1 << (irq - BCM_BASIC_BASE));
                }
                BCM_GPU1_BASE..BCM_GPU2_BASE => {
                    mmio(ic_base).write32(IC_ENABLE_1, 1 << (irq - BCM_GPU1_BASE));
                }
                BCM_GPU2_BASE..160 => {
                    mmio(ic_base).write32(IC_ENABLE_2, 1 << (irq - BCM_GPU2_BASE));
                }
                _ => {}
            }
        }
    }
}

pub fn disable(irq: u32) {
    match board::current().intc {
        InterruptController::GicV2 { gicd, .. } => {
            mmio(gicd).write32(GICD_ICENABLER + (irq / 32 * 4) as usize, 1 << (irq % 32));
        }
        InterruptController::Bcm2836Local {
            local_base,
            ic_base,
        } => {
            let c = cpu_id();
            match irq {
                timer::TIMER_IRQ => {
                    mmio(local_base).modify32(LOCAL_TIMER_CTRL + c * 4, LOCAL_SRC_CNTV, 0);
                }
                profile::IRQ => {
                    mmio(local_base).modify32(LOCAL_TIMER_CTRL + c * 4, LOCAL_SRC_CNTPNS, 0);
                }
                BCM_BASIC_BASE..72 => {
                    mmio(ic_base).write32(IC_DISABLE_BASIC, 1 << (irq - BCM_BASIC_BASE));
                }
                BCM_GPU1_BASE..BCM_GPU2_BASE => {
                    mmio(ic_base).write32(IC_DISABLE_1, 1 << (irq - BCM_GPU1_BASE));
                }
                BCM_GPU2_BASE..160 => {
                    mmio(ic_base).write32(IC_DISABLE_2, 1 << (irq - BCM_GPU2_BASE));
                }
                _ => {}
            }
        }
    }
}

/// Takes the next pending interrupt. The raw value goes back to [`finish`].
pub fn acknowledge() -> Option<(u32, u32)> {
    match board::current().intc {
        InterruptController::GicV2 { gicc, .. } => {
            let raw = mmio(gicc).read32(GICC_IAR);
            let irq = raw & 0x3FF;
            (irq < 1020).then_some((irq, raw))
        }
        InterruptController::Bcm2836Local {
            local_base,
            ic_base,
        } => {
            let c = cpu_id();
            let local = mmio(local_base);
            let src = local.read32(LOCAL_IRQ_SOURCE + c * 4);
            if src & LOCAL_SRC_MBOX0 != 0 {
                let pending = local.read32(LOCAL_MBOX0_RDCLR + c * 0x10);
                if pending != 0 {
                    let sgi = pending.trailing_zeros();
                    local.write32(LOCAL_MBOX0_RDCLR + c * 0x10, 1 << sgi);
                    return Some((sgi, 0));
                }
            }
            if src & LOCAL_SRC_CNTV != 0 {
                return Some((timer::TIMER_IRQ, 0));
            }
            if src & LOCAL_SRC_CNTPNS != 0 {
                return Some((profile::IRQ, 0));
            }
            if src & LOCAL_SRC_GPU != 0 {
                let ic = mmio(ic_base);
                let basic = ic.read32(IC_BASIC_PENDING) & 0xFF;
                if basic != 0 {
                    return Some((BCM_BASIC_BASE + basic.trailing_zeros(), 0));
                }
                let p1 = ic.read32(IC_PENDING_1);
                if p1 != 0 {
                    return Some((BCM_GPU1_BASE + p1.trailing_zeros(), 0));
                }
                let p2 = ic.read32(IC_PENDING_2);
                if p2 != 0 {
                    return Some((BCM_GPU2_BASE + p2.trailing_zeros(), 0));
                }
            }
            None
        }
    }
}

pub fn finish(raw: u32) {
    if let InterruptController::GicV2 { gicc, .. } = board::current().intc {
        mmio(gicc).write32(GICC_EOIR, raw);
    }
}

/// Sends a software interrupt to the cores in `targets`.
pub fn send(number: u32, targets: u8) {
    super::dsb_st();
    match board::current().intc {
        InterruptController::GicV2 { gicd, .. } => {
            mmio(gicd).write32(GICD_SGIR, (targets as u32) << 16 | number);
        }
        InterruptController::Bcm2836Local { local_base, .. } => {
            let local = mmio(local_base);
            let bit = 1u32 << (number & 31);
            for core in 0..super::MAX_CPUS {
                if targets & (1 << core) != 0 {
                    local.write32(LOCAL_MBOX0_SET + core * 0x10, bit);
                }
            }
        }
    }
}
