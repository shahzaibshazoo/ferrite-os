//! BCM2711 PCIe root complex bringup and guarded 32 bit BAR access.

use crate::arch::gic;
use crate::dev::board;
use crate::env::ENV;
use crate::mm::phys_to_virt;
use crate::sync::{Once, RawSpin};
use alloc::string::String;
use alloc::sync::Arc;
use fe_bcm::Firmware;
use fe_hal::{Mmio, RawMmio};
use fe_pcie::{Bdf, CLASS_XHCI, Pcie, Window};

type RootComplex = Pcie<RawMmio, RawSpin>;

static PCIE: Once<Arc<RootComplex>> = Once::new();

/// Guarded BAR window that only issues 32 bit accesses while the PCIe link is up.
///
/// Touching a BAR while the link is down causes an SError on the BCM2711, and
/// keeping every access 32 bit (with `Mmio::read64` and `write64` split into
/// two 32 bit accesses) matches the BCM2711 PCIe window rules.
pub(crate) struct BarMmio {
    regs: RawMmio,
    pcie: Arc<RootComplex>,
}

impl Mmio for BarMmio {
    fn read32(&self, offset: usize) -> u32 {
        if !self.pcie.link_up() {
            return u32::MAX;
        }
        self.regs.read32(offset)
    }

    fn write32(&self, offset: usize, value: u32) {
        if self.pcie.link_up() {
            self.regs.write32(offset, value);
        }
    }
}

/// Validated xHCI PCI function ready for controller bringup.
pub(crate) struct XhciTarget {
    pub bar: BarMmio,
    pub bar_len: usize,
    pub irq: u32,
    pub address: Bdf,
    pub vendor_id: u16,
    pub device_id: u16,
}

fn bar_inside_window(window: Window, phys: u64, size: u64) -> bool {
    let start = window.cpu_base;
    let end = start + u64::from(window.size);
    size > 0 && phys >= start && phys.checked_add(size).is_some_and(|bar_end| bar_end <= end)
}

/// Brings up the PCIe root complex and finds the xHCI controller behind it.
pub(crate) fn bring_up() -> Option<XhciTarget> {
    let desc = crate::board::current();
    let (regs_phys, window) = desc.pcie_phys.zip(desc.pcie_window)?;
    // SAFETY: `regs_phys` is covered by `board::current().device_regions` mapped in `mm::init`.
    let regs = unsafe { RawMmio::new(phys_to_virt(regs_phys)) };
    let pcie = match RootComplex::new(&ENV, regs, window, &mut |at| {
        board::mailbox()
            .is_some_and(|m| m.notify_xhci_reset(at.bus, at.device, at.function).is_ok())
    }) {
        Ok(p) => Arc::new(p),
        Err(e) => {
            warn!("usb: PCIe bringup failed: {e}");
            return None;
        }
    };
    PCIE.set(pcie.clone());

    let Some(dev) = pcie.find_class(CLASS_XHCI) else {
        debug!("usb: no xHCI controller on PCIe");
        return None;
    };
    if !dev.enabled {
        warn!("usb: xHCI function {} is disabled", dev.address);
        return None;
    }
    let Some((phys, size)) = dev.mem_bar(0) else {
        warn!("usb: xHCI function {} has no memory BAR 0", dev.address);
        return None;
    };
    if !bar_inside_window(window, phys, size) {
        warn!("usb: xHCI BAR 0 ({phys:#x}, size {size:#x}) is outside the mapped PCIe window");
        return None;
    }
    let Ok(bar_len) = usize::try_from(size) else {
        warn!("usb: xHCI BAR 0 size {size:#x} is too large");
        return None;
    };
    let Some(irq) = dev.irq else {
        warn!("usb: xHCI function {} has no interrupt line", dev.address);
        return None;
    };
    if irq >= gic::MAX_IRQ {
        warn!("usb: xHCI interrupt {irq} is out of range");
        return None;
    }
    if !pcie.link_up() {
        warn!("usb: PCIe link dropped before xHCI bringup");
        return None;
    }

    let address = dev.address;
    let vendor_id = dev.vendor_id;
    let device_id = dev.device_id;
    // SAFETY: `bar_inside_window` verified `phys..phys + size` lies inside the device-mapped PCIe outbound window `0x6_0000_0000..0x6_4000_0000`.
    let bar = BarMmio {
        regs: unsafe { RawMmio::new(phys_to_virt(phys)) },
        pcie,
    };
    Some(XhciTarget {
        bar,
        bar_len,
        irq,
        address,
        vendor_id,
        device_id,
    })
}

/// Text for `/proc/pci`.
pub fn proc_pci() -> String {
    PCIE.get().map_or_else(String::new, |p| p.lspci())
}
