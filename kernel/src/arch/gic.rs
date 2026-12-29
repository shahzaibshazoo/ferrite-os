//! GIC-400 interrupt controller (GICv2). Register names from the ARM GICv2 architecture specification.

use crate::board::{self, InterruptController};
use crate::mm::phys_to_virt;
use fe_hal::{Mmio, RawMmio};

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

/// Interrupts 0 to 15 are software generated, 16 to 31 private to a core, the rest shared.
pub const MAX_IRQ: u32 = 256;
const PRIORITY: u32 = 0xA0A0_A0A0;

fn bases() -> (u64, u64) {
    match board::current().intc {
        InterruptController::GicV2 { gicd, gicc } => (gicd, gicc),
    }
}

fn dist() -> RawMmio {
    let (gicd, _) = bases();
    // SAFETY: the distributor is mapped as device memory in the linear map.
    unsafe { RawMmio::new(phys_to_virt(gicd)) }
}

fn cpu() -> RawMmio {
    let (_, gicc) = bases();
    // SAFETY: as above, for the interface of the core that reads it.
    unsafe { RawMmio::new(phys_to_virt(gicc)) }
}

/// Once, on the first core.
pub fn init_distributor() {
    let d = dist();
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

/// On every core.
pub fn init_cpu() {
    let d = dist();
    d.write32(GICD_ICENABLER, 0xFFFF_0000);
    d.write32(GICD_ICACTIVER, u32::MAX);
    d.write32(GICD_ISENABLER, 0x0000_FFFF);
    for i in (0..32).step_by(4) {
        d.write32(GICD_IPRIORITYR + i, PRIORITY);
    }
    let c = cpu();
    c.write32(GICC_PMR, 0xF0);
    c.write32(GICC_BPR, 0);
    c.write32(GICC_CTLR, 1);
}

/// Lets an interrupt through, shared ones only to the cores in `targets`.
pub fn enable(irq: u32, targets: u8) {
    let d = dist();
    if irq >= 32 {
        d.write8(GICD_ITARGETSR + irq as usize, targets);
    }
    d.write32(GICD_ISENABLER + (irq / 32 * 4) as usize, 1 << (irq % 32));
}

pub fn disable(irq: u32) {
    dist().write32(GICD_ICENABLER + (irq / 32 * 4) as usize, 1 << (irq % 32));
}

/// Takes the next pending interrupt. The raw value goes back to [`finish`].
pub fn acknowledge() -> Option<(u32, u32)> {
    let raw = cpu().read32(GICC_IAR);
    let irq = raw & 0x3FF;
    (irq < 1020).then_some((irq, raw))
}

pub fn finish(raw: u32) {
    cpu().write32(GICC_EOIR, raw);
}

/// Sends a software interrupt to the cores in `targets`.
pub fn send(number: u32, targets: u8) {
    super::dsb_st();
    dist().write32(GICD_SGIR, (targets as u32) << 16 | number);
}
