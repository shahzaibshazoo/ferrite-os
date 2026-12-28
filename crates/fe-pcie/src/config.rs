//! Raw configuration cycles. The callers hold the lock or have the only
//! reference to the controller.

use fe_hal::Mmio;

use crate::Bdf;
use crate::regs;

/// The bus directly below the root port.
pub(crate) const LINK_BUS: u8 = 1;

pub(crate) fn link_up<M: Mmio>(mmio: &M) -> bool {
    let want = regs::STATUS_PHYLINKUP | regs::STATUS_DL_ACTIVE;
    mmio.read32(regs::PCIE_STATUS) & want == want
}

/// Point the data window at a function and return the register base to use.
///
/// `None` means the function must not be addressed. A data window access
/// without a link ends in an SError on the real board, so the link is checked
/// every time. On the root bus and on the link there is only device 0.
fn select<M: Mmio>(mmio: &M, at: Bdf) -> Option<usize> {
    if at.device > 31 || at.function > 7 {
        return None;
    }
    if at.bus == 0 {
        // The root port's own registers sit at the start of the block.
        return (at.device == 0 && at.function == 0).then_some(0);
    }
    if (at.bus == LINK_BUS && at.device != 0) || !link_up(mmio) {
        return None;
    }
    mmio.write32(regs::EXT_CFG_INDEX, at.ecam_offset());
    Some(regs::EXT_CFG_DATA)
}

/// All ones when the function cannot be reached, like an absent device.
pub(crate) fn read32<M: Mmio>(mmio: &M, at: Bdf, offset: u16) -> u32 {
    select(mmio, at).map_or(u32::MAX, |b| mmio.read32(b + usize::from(offset & 0xFFC)))
}

pub(crate) fn read16<M: Mmio>(mmio: &M, at: Bdf, offset: u16) -> u16 {
    select(mmio, at).map_or(u16::MAX, |b| mmio.read16(b + usize::from(offset & 0xFFE)))
}

pub(crate) fn read8<M: Mmio>(mmio: &M, at: Bdf, offset: u16) -> u8 {
    select(mmio, at).map_or(u8::MAX, |b| mmio.read8(b + usize::from(offset & 0xFFF)))
}

pub(crate) fn write32<M: Mmio>(mmio: &M, at: Bdf, offset: u16, value: u32) {
    if let Some(b) = select(mmio, at) {
        mmio.write32(b + usize::from(offset & 0xFFC), value);
    }
}

pub(crate) fn write16<M: Mmio>(mmio: &M, at: Bdf, offset: u16, value: u16) {
    if let Some(b) = select(mmio, at) {
        mmio.write16(b + usize::from(offset & 0xFFE), value);
    }
}

pub(crate) fn write8<M: Mmio>(mmio: &M, at: Bdf, offset: u16, value: u8) {
    if let Some(b) = select(mmio, at) {
        mmio.write8(b + usize::from(offset & 0xFFF), value);
    }
}
