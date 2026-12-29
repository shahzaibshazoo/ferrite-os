//! USB host subsystem: BCM2711 PCIe+xHCI (Pi 4) and BCM2837 DWC2 (Pi 3B+),
//! HID input, mass storage, and USB Ethernet (LAN7515).

mod pcie;
mod sink;

use crate::dev::board;
use crate::env::ENV;
use crate::mm::phys_to_virt;
use crate::sync::{Once, RawSpin};
use crate::{irq, sched};
use alloc::sync::Arc;
use fe_bcm::{Firmware, PowerDevice};
use fe_dwc2::{Config as Dwc2Config, Dwc2};
use fe_hal::RawMmio;
use fe_usb::UsbStack;
use fe_usb::host::HostController;
use fe_xhci::{Config as XhciConfig, Xhci};
use pcie::BarMmio;
use sink::UsbSink;

pub use pcie::proc_pci;
pub use sink::{proc_bus_usb_devices, proc_usb};

type XhciController = Xhci<BarMmio, RawSpin>;
type Dwc2Controller = Dwc2<RawMmio, RawSpin>;

static XHCI: Once<Arc<XhciController>> = Once::new();
static DWC2: Once<Arc<Dwc2Controller>> = Once::new();

fn run_stack(host: Arc<dyn HostController>) {
    let sink = Arc::new(UsbSink::new());
    let mut stack = UsbStack::<RawSpin>::new(&ENV, host, sink);
    if let Some(mut disks) = stack.storage_worker()
        && sched::spawn("[usb-disk]", sched::Class::Fair, move || {
            loop {
                disks.run_once(100_000);
            }
        })
        .is_err()
    {
        error!("usb: no memory for the storage thread");
    }
    loop {
        stack.run_once(100_000);
    }
}

fn run_dwc2(base: u64, irq_num: u32) {
    if let Some(m) = board::mailbox() {
        let _ = m.set_power(PowerDevice::UsbHcd, true);
    }
    info!("usb: starting DWC2 host controller at {base:#x} (irq {irq_num})");
    // SAFETY: `base` is verified inside `board::current().device_regions` mapped in `mm::init`.
    let regs = unsafe { RawMmio::new(phys_to_virt(base)) };
    let dwc2 = match Dwc2Controller::new(&ENV, regs, Dwc2Config::default()) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            error!("usb: DWC2 start failed: {e}");
            return;
        }
    };
    DWC2.set(dwc2.clone());

    let handler = dwc2.clone();
    irq::register(irq_num, 0, move || {
        let _ = handler.handle_interrupt();
    });

    run_stack(dwc2);
}

fn run() {
    let desc = crate::board::current();
    if let Some((dwc2_phys, dwc2_irq)) = desc.dwc2_phys.zip(desc.dwc2_irq) {
        run_dwc2(dwc2_phys, dwc2_irq);
        return;
    }

    let Some(target) = pcie::bring_up() else {
        return;
    };
    info!(
        "usb: starting xHCI at {} ({:04x}:{:04x}, irq {})",
        target.address, target.vendor_id, target.device_id, target.irq
    );
    let xhci = match XhciController::new(&ENV, target.bar, XhciConfig::new(target.bar_len)) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            error!("usb: xHCI start failed: {e}");
            return;
        }
    };
    XHCI.set(xhci.clone());

    let handler = xhci.clone();
    irq::register(target.irq, 0, move || {
        let _ = handler.handle_interrupt();
    });

    run_stack(xhci);
}

/// Starts USB host bringup in a thread of its own so boot never stalls on hardware delays.
pub fn init() {
    if sched::spawn("[usb]", sched::Class::Fair, run).is_err() {
        error!("usb: no memory for the USB thread");
    }
}

/// Halts the active USB host controller before reboot or power off.
pub fn stop() {
    if let Some(xhci) = XHCI.get() {
        xhci.stop();
    }
    if let Some(dwc2) = DWC2.get() {
        dwc2.stop();
    }
}
