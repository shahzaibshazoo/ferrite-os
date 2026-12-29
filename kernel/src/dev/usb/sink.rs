//! Connects `fe-usb` events to `/dev/input`, `/dev/usb*` block devices and `/proc`.

use crate::dev::{block, input};
use crate::env::ENV;
use crate::net::inet;
use crate::sched;
use crate::sync::{RawSpin, SleepLock, SpinLock};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use fe_abi::input::InputEvent;
use fe_hal::BlockDevice;
use fe_lan7515::{Config as LanConfig, Lan7515};
use fe_usb::{
    DeviceInfo, DiskId, DiskInfo, InputCaps, InputId, InputInfo, Sink, UsbNetAdapter,
    host::{DeviceId, Speed},
};

/// Last device snapshot for `/proc/usb` and `/proc/bus/usb/devices`.
static DEVICES: SleepLock<Vec<DeviceInfo>> = SleepLock::new(Vec::new());

/// Routes USB class driver callbacks into kernel subsystems.
pub(crate) struct UsbSink {
    inputs: SpinLock<BTreeMap<InputId, InputInfo>>,
    disks: SpinLock<BTreeMap<DiskId, String>>,
    net_adapters: SpinLock<BTreeMap<DeviceId, alloc::sync::Arc<Lan7515<RawSpin>>>>,
}

impl UsbSink {
    pub(crate) fn new() -> UsbSink {
        UsbSink {
            inputs: SpinLock::new(BTreeMap::new()),
            disks: SpinLock::new(BTreeMap::new()),
            net_adapters: SpinLock::new(BTreeMap::new()),
        }
    }
}

fn input_kind(caps: InputCaps) -> &'static str {
    if caps.keyboard && (caps.relative || caps.absolute || caps.touch) {
        "keyboard and pointer"
    } else if caps.keyboard {
        "keyboard"
    } else if caps.touch {
        "touchscreen"
    } else if caps.absolute {
        "tablet"
    } else if caps.relative {
        "mouse"
    } else if caps.consumer {
        "media controller"
    } else {
        "input device"
    }
}

fn format_disk_description(info: &DiskInfo) -> String {
    let vendor = info.vendor.trim();
    let model = info.model.trim();
    match (vendor.is_empty(), model.is_empty()) {
        (false, false) => format!("a USB disk \"{vendor} {model}\""),
        (false, true) => format!("a USB disk \"{vendor}\""),
        (true, false) => format!("a USB disk \"{model}\""),
        (true, true) => String::from("a USB disk"),
    }
}

impl Sink for UsbSink {
    fn input_added(&self, id: InputId, info: &InputInfo) {
        let kind = input_kind(info.caps);
        if info.name.is_empty() {
            info!("usb: new {kind} {:04x}:{:04x}", info.vendor, info.product);
        } else {
            info!(
                "usb: new {kind} \"{}\" ({:04x}:{:04x})",
                info.name, info.vendor, info.product
            );
        }
        let cloned = info.clone();
        let replaced = self.inputs.lock().insert(id, cloned);
        drop(replaced);
    }

    fn input_events(&self, _id: InputId, events: &[InputEvent]) {
        input::report(events);
    }

    fn input_removed(&self, id: InputId) {
        let removed = self.inputs.lock().remove(&id);
        if let Some(info) = removed {
            let kind = input_kind(info.caps);
            if info.name.is_empty() {
                info!(
                    "usb: {kind} {:04x}:{:04x} removed",
                    info.vendor, info.product
                );
            } else {
                info!("usb: {kind} \"{}\" removed", info.name);
            }
        }
    }

    fn disk_added(&self, id: DiskId, disk: alloc::sync::Arc<dyn BlockDevice>, info: &DiskInfo) {
        let desc = format_disk_description(info);
        match block::add_disk("usb", disk, &desc) {
            Ok(name) => {
                let replaced = self.disks.lock().insert(id, name);
                drop(replaced);
            }
            Err(e) => {
                error!("usb: cannot add disk: {}", e.message());
            }
        }
    }

    fn disk_removed(&self, id: DiskId) {
        let removed = self.disks.lock().remove(&id);
        if let Some(name) = removed {
            block::remove_disk(&name);
        }
    }

    fn devices_changed(&self, devices: &[DeviceInfo]) {
        let next = devices.to_vec();
        let mut guard = DEVICES.lock();
        *guard = next;
    }

    fn net_adapter_added(&self, adapter: UsbNetAdapter) {
        if !fe_lan7515::is_supported(adapter.vendor, adapter.product) {
            return;
        }
        let mac = inet::board_mac();
        let cfg = LanConfig {
            dev: adapter.dev,
            bulk_in: adapter.bulk_in,
            bulk_out: adapter.bulk_out,
            mac,
        };
        match Lan7515::<RawSpin>::new(&ENV, adapter.host, cfg) {
            Ok(nic) => {
                let nic = alloc::sync::Arc::new(nic);
                self.net_adapters.lock().insert(adapter.dev, nic.clone());
                inet::attach_usb_net(nic.clone());
                let rx_nic = nic;
                if sched::spawn("[usb-net-rx]", sched::Class::Fair, move || {
                    while !rx_nic.is_detached() {
                        if rx_nic.poll_rx(100_000) > 0 {
                            inet::notify_rx();
                        } else {
                            sched::sleep_ns(1_000_000);
                        }
                    }
                })
                .is_err()
                {
                    warn!("usb: no memory for USB Ethernet RX thread");
                }
            }
            Err(e) => {
                warn!("usb: LAN7515 init failed: {e:?}");
            }
        }
    }

    fn net_adapter_removed(&self, dev: DeviceId) {
        if let Some(nic) = self.net_adapters.lock().remove(&dev) {
            nic.detach();
            inet::detach_usb_net();
        }
    }
}

/// Concise device table for `/proc/usb`.
pub fn proc_usb() -> String {
    let devices = DEVICES.lock();
    let mut out = String::new();
    let _ = fe_usb::write_device_list(&mut out, &devices);
    out
}

/// Device listing in `/proc/bus/usb/devices` format for `lsusb`.
pub fn proc_bus_usb_devices() -> String {
    let devices = DEVICES.lock();
    let mut out = String::new();
    for (idx, d) in devices.iter().enumerate() {
        let speed = match d.speed {
            Speed::Low => "1.5",
            Speed::Full => "12",
            Speed::High => "480",
            Speed::Super => "5000",
            Speed::SuperPlus => "10000",
        };
        let level = d.path.bytes().filter(|&b| b == b'.').count();
        let port = d
            .path
            .rsplit('.')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "T:  Bus=01 Lev={level:02} Prnt=00 Port={port:02} Cnt=01 Dev#={:>3} Spd={speed} MxCh= 0",
            idx + 1
        );
        let _ = writeln!(
            out,
            "P:  Vendor={:04x} ProdID={:04x} Rev= 0.00",
            d.vendor, d.product
        );
        if !d.manufacturer.is_empty() {
            let _ = writeln!(out, "S:  Manufacturer={}", d.manufacturer);
        }
        if !d.name.is_empty() {
            let _ = writeln!(out, "S:  Product={}", d.name);
        }
        if !d.serial.is_empty() {
            let _ = writeln!(out, "S:  SerialNumber={}", d.serial);
        }
        if !d.driver.is_empty() {
            let _ = writeln!(
                out,
                "I:  If#= 0 Cls={:02x} Sub={:02x} Prot={:02x} Driver={}",
                d.class, d.subclass, d.protocol, d.driver
            );
        }
    }
    out
}
