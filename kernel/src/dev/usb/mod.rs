//! USB host subsystem: BCM2711 PCIe root complex, xHCI controller, HID input and mass storage.

mod pcie;
mod sink;

use crate::env::ENV;
use crate::sync::{Once, RawSpin};
use crate::{irq, sched};
use alloc::sync::Arc;
use fe_usb::UsbStack;
use fe_xhci::{Config, Xhci};
use pcie::BarMmio;
use sink::UsbSink;

pub use pcie::proc_pci;
pub use sink::{proc_bus_usb_devices, proc_usb};

type Controller = Xhci<BarMmio, RawSpin>;

static XHCI: Once<Arc<Controller>> = Once::new();

fn run() {
    let Some(target) = pcie::bring_up() else {
        return;
    };
    info!(
        "usb: starting xHCI at {} ({:04x}:{:04x}, irq {})",
        target.address, target.vendor_id, target.device_id, target.irq
    );
    let xhci = match Controller::new(&ENV, target.bar, Config::new(target.bar_len)) {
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

    let sink = Arc::new(UsbSink::new());
    let mut stack = UsbStack::<RawSpin>::new(&ENV, xhci, sink);
    if let Some(mut disks) = stack.storage_worker() {
        if sched::spawn("[usb-disk]", sched::Class::Fair, move || {
            loop {
                disks.run_once(100_000);
            }
        })
        .is_err()
        {
            error!("usb: no memory for the storage thread");
        }
    }
    loop {
        stack.run_once(100_000);
    }
}

/// Starts PCIe and USB bringup in a thread of its own so boot never stalls on hardware delays.
pub fn init() {
    if sched::spawn("[usb]", sched::Class::Fair, run).is_err() {
        error!("usb: no memory for the USB thread");
    }
}

/// Halts the xHCI controller before reboot or power off.
pub fn stop() {
    if let Some(xhci) = XHCI.get() {
        xhci.stop();
    }
}
