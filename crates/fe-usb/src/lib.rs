//! USB core and class drivers: hubs, keyboards, mice, touch devices and mass storage.
//!
//! The kernel creates one [`UsbStack`] on top of a [`host::HostController`] and runs two threads:
//!
//! * one calls [`UsbStack::run_once`] for ever. It handles ports, hubs, keyboards and pointers.
//! * one calls [`StorageWorker::run_once`] for ever. It brings disks up and watches card readers.
//!
//! Disk reads and writes run in the thread of the caller of [`fe_hal::BlockDevice`].
//! Nothing here touches hardware registers or DMA memory, that is the job of the controller driver.
#![no_std]

extern crate alloc;

pub mod desc;
pub mod hid;
pub mod host;
mod msc;
mod stack;

use alloc::string::String;
use alloc::sync::Arc;
use core::fmt;
use fe_abi::input::InputEvent;
use fe_hal::BlockDevice;

pub use msc::StorageWorker;
pub use stack::{Config, Leds, UsbStack};

/// Names an input device for the life of the stack. Never reused.
pub type InputId = u32;
/// Names a disk for the life of the stack. Never reused.
pub type DiskId = u32;

/// What an input device can produce.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct InputCaps {
    /// Has keys of a keyboard or keypad.
    pub keyboard: bool,
    /// Has consumer or system keys such as volume, media or power.
    pub consumer: bool,
    /// Reports relative movement (`EV_REL`).
    pub relative: bool,
    /// Reports positions scaled to `0..=ABS_MAX` (`EV_ABS`).
    pub absolute: bool,
    /// A touch screen or pen: contact is `BTN_TOUCH`.
    pub touch: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct InputInfo {
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub caps: InputCaps,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DiskInfo {
    /// From the SCSI INQUIRY answer.
    pub vendor: String,
    pub model: String,
    pub revision: String,
    /// The serial number string of the USB device, empty when it has none.
    pub serial: String,
    pub usb_vendor: u16,
    pub usb_product: u16,
    pub lun: u8,
    pub removable: bool,
    pub read_only: bool,
    /// Size in blocks of 512 bytes.
    pub blocks: u64,
    /// Block size of the medium, 512 or 4096. The block device always uses 512.
    pub physical_block_size: u32,
}

/// One entry of the device list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeviceInfo {
    /// Port numbers from the root hub to the device, such as `1.2.4`.
    pub path: String,
    pub speed: host::Speed,
    pub vendor: u16,
    pub product: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub manufacturer: String,
    pub name: String,
    pub serial: String,
    /// Drivers bound to it, such as `hub` or `keyboard,storage`. Empty when there is none.
    pub driver: String,
}

/// Where the stack delivers what it finds. Implemented by the kernel.
///
/// The input and device list methods are called from the thread that runs
/// [`UsbStack::run_once`] and must return quickly. The disk methods are called from the
/// storage thread with no lock held, so `disk_added` may read from the disk.
/// Bulk endpoints of a discovered USB Ethernet adapter (such as Microchip LAN7515/LAN78xx).
#[derive(Clone)]
pub struct UsbNetAdapter {
    pub host: Arc<dyn host::HostController>,
    pub dev: host::DeviceId,
    pub vendor: u16,
    pub product: u16,
    pub bulk_in: u8,
    pub bulk_out: u8,
}

pub trait Sink: Send + Sync {
    fn input_added(&self, id: InputId, info: &InputInfo);
    /// The events of one report, ended by `EV_SYN`.
    fn input_events(&self, id: InputId, events: &[InputEvent]);
    /// All keys and buttons have been released before this call.
    fn input_removed(&self, id: InputId);
    fn disk_added(&self, id: DiskId, disk: Arc<dyn BlockDevice>, info: &DiskInfo);
    /// Calls on the disk return `BlockError::Gone` from now on.
    fn disk_removed(&self, id: DiskId);
    /// The list of devices changed. For a `lsusb` text in `/proc`, see [`write_device_list`].
    fn devices_changed(&self, devices: &[DeviceInfo]);
    /// Called when a supported USB Ethernet adapter is enumerated.
    fn net_adapter_added(&self, _adapter: UsbNetAdapter) {}
    /// Called when a previously added USB Ethernet adapter is removed.
    fn net_adapter_removed(&self, _dev: host::DeviceId) {}
}

/// Writes one line per device.
pub fn write_device_list(out: &mut dyn fmt::Write, devices: &[DeviceInfo]) -> fmt::Result {
    for d in devices {
        let speed = match d.speed {
            host::Speed::Low => "1.5M",
            host::Speed::Full => "12M",
            host::Speed::High => "480M",
            host::Speed::Super => "5G",
            host::Speed::SuperPlus => "10G",
        };
        write!(
            out,
            "{:<12} {:04x}:{:04x} {:>4}  class {:02x}  ",
            d.path, d.vendor, d.product, speed, d.class
        )?;
        if !d.manufacturer.is_empty() {
            write!(out, "{} ", d.manufacturer)?;
        }
        write!(out, "{}", d.name)?;
        if !d.driver.is_empty() {
            write!(out, "  [{}]", d.driver)?;
        }
        out.write_char('\n')?;
    }
    Ok(())
}
