//! BCM2711 PCI Express root complex and device discovery.
//!
//! [`Pcie::new`] resets the controller, trains the link, finds the functions
//! behind the root port and gives them addresses. Drivers then read
//! [`Pcie::devices`] for their registers and interrupt, and reach
//! configuration space through the `config_*` methods.
#![no_std]

extern crate alloc;

mod bringup;
mod config;
mod regs;
mod scan;

#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write as _};

use fe_hal::{Env, Level, Mmio, Mutex, RawMutex, wait_until};

/// Physical address of the controller's registers.
pub const REGISTERS_PHYS: u64 = 0xFD50_0000;
/// Size of the register block (device tree node `pcie@7d500000`).
pub const REGISTERS_SIZE: usize = 0x9310;
/// GIC interrupt of INTA (SPI 143). INTB to INTD follow. Level triggered,
/// active high.
pub const INTA_IRQ: u32 = 175;
/// Class code of an xHCI USB controller.
pub const CLASS_XHCI: u32 = 0x0C_0330;

/// Time the VL805 needs after the firmware call (Linux and FreeBSD wait up to
/// a millisecond).
const FIRMWARE_START_US: u64 = 1000;
/// How long the version register may stay empty after that.
const FIRMWARE_TIMEOUT_US: u64 = 200_000;

/// Where PCI memory space appears to the processor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Window {
    /// Processor physical address.
    pub cpu_base: u64,
    /// PCI address the window starts at.
    pub pci_base: u32,
    pub size: u32,
}

impl Window {
    /// The window of the Raspberry Pi 4 (device tree `ranges`).
    pub const BCM2711: Window = Window {
        cpu_base: 0x6_0000_0000,
        pci_base: 0xC000_0000,
        size: 0x4000_0000,
    };

    /// Whole MiB, above the 3 GiB of memory that devices see at PCI address
    /// 0, inside 32 bit PCI space and inside the 40 bits of the registers.
    fn valid(&self) -> bool {
        const MIB: u64 = 1 << 20;
        let size = u64::from(self.size);
        size != 0
            && size.is_multiple_of(MIB)
            && u64::from(self.pci_base).is_multiple_of(MIB)
            && self.cpu_base.is_multiple_of(MIB)
            && self.pci_base >= 0xC000_0000
            && u64::from(self.pci_base) + size <= 1 << 32
            && self
                .cpu_base
                .checked_add(size)
                .is_some_and(|end| end <= 1 << 40)
    }
}

/// Bus, device and function of a PCI function.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Bdf {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

impl Bdf {
    pub const fn new(bus: u8, device: u8, function: u8) -> Bdf {
        Bdf {
            bus,
            device,
            function,
        }
    }

    /// `bus << 20 | device << 15 | function << 12`, the form that the index
    /// register and the firmware call take.
    pub const fn ecam_offset(self) -> u32 {
        (self.bus as u32) << 20 | (self.device as u32) << 15 | (self.function as u32) << 12
    }
}

impl fmt::Display for Bdf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.bus, self.device, self.function)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarKind {
    Memory32,
    Memory64,
    /// I/O space. The controller has no I/O window, so never usable.
    Io,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bar {
    /// Register number, 0 to 5.
    pub index: u8,
    pub kind: BarKind,
    pub prefetchable: bool,
    /// A power of two, or 0 when the register made no sense.
    pub size: u64,
    pub pci_addr: Option<u64>,
    /// Processor physical address to map as device memory.
    pub cpu_addr: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Capability {
    pub id: u8,
    /// Offset in configuration space, 0x40 to 0xFC.
    pub offset: u8,
}

/// One function, bridges included.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PciDevice {
    pub address: Bdf,
    pub vendor_id: u16,
    pub device_id: u16,
    /// Base class, subclass and programming interface in 24 bits.
    pub class: u32,
    pub revision: u8,
    /// 0 for an endpoint, 1 for a bridge.
    pub header_type: u8,
    pub subsystem_vendor_id: u16,
    pub subsystem_id: u16,
    pub bars: Vec<Bar>,
    /// 1 for INTA to 4 for INTD, 0 when the function has none.
    pub interrupt_pin: u8,
    /// GIC interrupt number of the pin.
    pub irq: Option<u32>,
    pub secondary_bus: Option<u8>,
    pub subordinate_bus: Option<u8>,
    /// PCI address and size of what a bridge forwards downwards.
    pub bridge_window: Option<(u64, u64)>,
    /// Memory space and bus mastering were turned on.
    pub enabled: bool,
    pub capabilities: Vec<Capability>,
    /// Version of the VL805 firmware, `None` for other devices or when it did
    /// not start.
    pub firmware_version: Option<u32>,
}

impl PciDevice {
    pub fn is_bridge(&self) -> bool {
        self.header_type == 1
    }

    /// Whether a memory BAR got no address. Decoding must stay off then.
    fn homeless(&self) -> bool {
        self.bars
            .iter()
            .any(|b| b.kind != BarKind::Io && b.pci_addr.is_none())
    }

    /// Processor address and size of the memory BAR at register `index`.
    pub fn mem_bar(&self, index: u8) -> Option<(u64, u64)> {
        self.bars
            .iter()
            .find(|b| b.index == index && b.kind != BarKind::Io)
            .and_then(|b| Some((b.cpu_addr?, b.size)))
    }

    /// Offset of the first capability with this id.
    pub fn capability(&self, id: u8) -> Option<u8> {
        self.capabilities
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.offset)
    }

    /// The same, only if `len` bytes of it fit below 0x100.
    fn capability_of_len(&self, id: u8, len: u16) -> Option<u16> {
        self.capability(id)
            .map(u16::from)
            .filter(|&c| c + len <= 0x100)
    }
}

/// What the link trained to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Link {
    /// PCI Express generation, 1 to 4. 0 when unknown.
    pub generation: u8,
    /// Number of lanes.
    pub width: u8,
}

impl Link {
    pub fn speed(&self) -> &'static str {
        match self.generation {
            1 => "2.5 GT/s",
            2 => "5.0 GT/s",
            3 => "8.0 GT/s",
            4 => "16.0 GT/s",
            _ => "unknown speed",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PcieError {
    /// The window cannot be programmed.
    BadWindow,
    /// The link did not come up, or it was lost during discovery.
    LinkDown,
    /// The controller is strapped as an endpoint.
    NotRootComplex,
    /// The registers do not answer like a root port.
    NoRootPort,
}

impl fmt::Display for PcieError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PcieError::BadWindow => "the memory window is not usable",
            PcieError::LinkDown => "no link",
            PcieError::NotRootComplex => "the controller is not a root complex",
            PcieError::NoRootPort => "no root port",
        })
    }
}

impl core::error::Error for PcieError {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfigError {
    /// Discovery found no such function.
    NoDevice,
    /// Outside the 4 KiB of configuration space, or not aligned.
    BadOffset,
    /// The register belongs to this driver.
    ReadOnly,
    LinkDown,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ConfigError::NoDevice => "no such function",
            ConfigError::BadOffset => "bad configuration offset",
            ConfigError::ReadOnly => "register may not be written",
            ConfigError::LinkDown => "no link",
        })
    }
}

impl core::error::Error for ConfigError {}

/// The root complex and what hangs below it.
pub struct Pcie<M: Mmio, L: RawMutex> {
    mmio: M,
    devices: Vec<PciDevice>,
    link: Link,
    /// The index register and the data window are one shared resource.
    access: Mutex<L, ()>,
}

impl<M: Mmio, L: RawMutex> Pcie<M, L> {
    /// Resets the controller and everything behind it, then discovers and
    /// configures the functions.
    ///
    /// `mmio` covers [`REGISTERS_SIZE`] bytes at [`REGISTERS_PHYS`]. Call it
    /// from a thread: it sleeps for at least 100 milliseconds. No other code
    /// may touch the controller meanwhile.
    ///
    /// `notify_xhci_reset` is called once when the VL805 is at bus 1, device 0,
    /// before its driver may start. It has to send the firmware's
    /// NOTIFY_XHCI_RESET property (tag 0x00030058) with
    /// [`Bdf::ecam_offset`] as value, and return whether that worked. The
    /// firmware itself uses the configuration window during the call.
    pub fn new(
        env: &'static dyn Env,
        mmio: M,
        window: Window,
        notify_xhci_reset: &mut dyn FnMut(Bdf) -> bool,
    ) -> Result<Pcie<M, L>, PcieError> {
        if !window.valid() {
            return Err(PcieError::BadWindow);
        }
        let ready_from = bringup::bring_up(env, &mmio, &window)?;

        let mut scanner = scan::Scanner::new(env, &mmio, ready_from);
        scanner.scan_bus(0, 1, 0, 0)?;
        let mut devices = scanner.devices;
        if !devices
            .first()
            .is_some_and(|d| d.is_bridge() && d.secondary_bus == Some(config::LINK_BUS))
        {
            return Err(PcieError::NoRootPort);
        }

        let mut cursor = u64::from(window.pci_base);
        let end = cursor + u64::from(window.size);
        scan::assign(&mut devices, 0, &mut cursor, end, &window);
        for device in &mut devices {
            scan::write_bars(&mmio, device);
            // Parents come before children in the list.
            if device.is_bridge() && device.secondary_bus.is_some() {
                scan::enable_bridge(env, &mmio, device);
            }
        }

        let vl805 = devices.iter_mut().find(|d| {
            d.address == Bdf::new(1, 0, 0)
                && d.vendor_id == regs::VENDOR_VIA
                && d.device_id == regs::DEVICE_VL805
        });
        if let Some(vl805) = vl805 {
            load_firmware(env, &mmio, vl805, notify_xhci_reset);
        }

        for device in &mut devices {
            // Again, in case loading the firmware reset the function.
            scan::write_bars(&mmio, device);
            scan::enable_endpoint(env, &mmio, device);
        }
        if !config::link_up(&mmio) {
            return Err(PcieError::LinkDown);
        }

        let link = link_status(&mmio, &devices[0]);
        env.log(
            Level::Info,
            format_args!("pcie: link up, {} x{}", link.speed(), link.width),
        );
        for d in &devices {
            env.log(
                Level::Info,
                format_args!(
                    "pcie: {} {:04x}:{:04x} class {:06x}",
                    d.address, d.vendor_id, d.device_id, d.class
                ),
            );
        }
        Ok(Pcie {
            mmio,
            devices,
            link,
            access: Mutex::new(()),
        })
    }

    /// All functions, the root port first, every bridge before what is below it.
    pub fn devices(&self) -> &[PciDevice] {
        &self.devices
    }

    pub fn device(&self, at: Bdf) -> Option<&PciDevice> {
        self.devices.iter().find(|d| d.address == at)
    }

    /// The first function with this 24 bit class code, for example [`CLASS_XHCI`].
    pub fn find_class(&self, class: u32) -> Option<&PciDevice> {
        self.devices.iter().find(|d| d.class == class)
    }

    /// Speed and width as trained at start.
    pub fn link(&self) -> Link {
        self.link
    }

    /// Whether the link is up right now. Without it the registers behind BARs
    /// must not be touched.
    pub fn link_up(&self) -> bool {
        config::link_up(&self.mmio)
    }

    fn check(&self, at: Bdf, offset: u16, width: u16) -> Result<&PciDevice, ConfigError> {
        if !offset.is_multiple_of(width) || offset > 4096 - width {
            return Err(ConfigError::BadOffset);
        }
        self.device(at).ok_or(ConfigError::NoDevice)
    }

    fn read<T>(
        &self,
        at: Bdf,
        offset: u16,
        width: u16,
        cycle: fn(&M, Bdf, u16) -> T,
    ) -> Result<T, ConfigError> {
        self.check(at, offset, width)?;
        let _guard = self.access.lock();
        if at.bus != 0 && !config::link_up(&self.mmio) {
            return Err(ConfigError::LinkDown);
        }
        Ok(cycle(&self.mmio, at, offset))
    }

    fn write<T>(
        &self,
        at: Bdf,
        offset: u16,
        width: u16,
        value: T,
        cycle: fn(&M, Bdf, u16, T),
    ) -> Result<(), ConfigError> {
        let device = self.check(at, offset, width)?;
        // Moving a BAR or a bridge would break the addresses handed out.
        let overlaps = |start: u16, end: u16| offset < end && offset + width > start;
        if device.header_type != 0 || overlaps(0x10, 0x28) || overlaps(0x30, 0x34) {
            return Err(ConfigError::ReadOnly);
        }
        let _guard = self.access.lock();
        if !config::link_up(&self.mmio) {
            return Err(ConfigError::LinkDown);
        }
        cycle(&self.mmio, at, offset, value);
        Ok(())
    }

    pub fn config_read8(&self, at: Bdf, offset: u16) -> Result<u8, ConfigError> {
        self.read(at, offset, 1, config::read8)
    }

    pub fn config_read16(&self, at: Bdf, offset: u16) -> Result<u16, ConfigError> {
        self.read(at, offset, 2, config::read16)
    }

    pub fn config_read32(&self, at: Bdf, offset: u16) -> Result<u32, ConfigError> {
        self.read(at, offset, 4, config::read32)
    }

    /// Writes to endpoints only, and not to their BARs.
    pub fn config_write8(&self, at: Bdf, offset: u16, value: u8) -> Result<(), ConfigError> {
        self.write(at, offset, 1, value, config::write8)
    }

    pub fn config_write16(&self, at: Bdf, offset: u16, value: u16) -> Result<(), ConfigError> {
        self.write(at, offset, 2, value, config::write16)
    }

    pub fn config_write32(&self, at: Bdf, offset: u16, value: u32) -> Result<(), ConfigError> {
        self.write(at, offset, 4, value, config::write32)
    }

    /// The text of `lspci`. Allocates, so not for interrupt handlers.
    pub fn lspci(&self) -> String {
        let mut out = String::new();
        // Writing to a String cannot fail.
        let _ = self.write_list(&mut out);
        out
    }

    fn write_list(&self, out: &mut String) -> fmt::Result {
        writeln!(out, "link {} x{}", self.link.speed(), self.link.width)?;
        for d in &self.devices {
            writeln!(
                out,
                "{} {} [{:06x}]: {:04x}:{:04x} rev {:02x}",
                d.address,
                class_name(d.class),
                d.class,
                d.vendor_id,
                d.device_id,
                d.revision
            )?;
            if let (Some(first), Some(last)) = (d.secondary_bus, d.subordinate_bus) {
                writeln!(out, "    buses {first:02x} to {last:02x}")?;
            }
            if let Some((base, size)) = d.bridge_window {
                writeln!(out, "    forwards PCI {base:x} to {:x}", base + (size - 1))?;
            }
            for bar in &d.bars {
                let kind = match bar.kind {
                    BarKind::Memory32 => "32 bit memory",
                    BarKind::Memory64 => "64 bit memory",
                    BarKind::Io => "I/O",
                };
                write!(out, "    bar {}: {kind}, size {:x}", bar.index, bar.size)?;
                match bar.cpu_addr {
                    Some(address) => writeln!(out, " at {address:x}")?,
                    None => writeln!(out, ", not assigned")?,
                }
            }
            if let Some(irq) = d.irq {
                let pin = char::from(b'A' + (d.interrupt_pin - 1));
                writeln!(out, "    interrupt {irq} (INT{pin})")?;
            }
            if let Some(version) = d.firmware_version {
                writeln!(out, "    firmware {version:08x}")?;
            }
        }
        Ok(())
    }
}

/// Asks the firmware to load the VL805 and waits for it to start.
fn load_firmware<M: Mmio>(
    env: &dyn Env,
    mmio: &M,
    device: &mut PciDevice,
    notify: &mut dyn FnMut(Bdf) -> bool,
) {
    let at = device.address;
    if !notify(at) {
        env.log(
            Level::Warn,
            format_args!("pcie: the firmware did not take the USB controller reset"),
        );
    }
    env.sleep_us(FIRMWARE_START_US);
    let mut version = 0;
    let started = wait_until(env, FIRMWARE_TIMEOUT_US, || {
        version = config::read32(mmio, at, regs::VL805_FIRMWARE_VERSION);
        version != 0 && version != u32::MAX
    });
    if started {
        device.firmware_version = Some(version);
        env.log(
            Level::Info,
            format_args!("pcie: USB controller firmware {version:08x}"),
        );
    } else {
        env.log(
            Level::Warn,
            format_args!("pcie: the USB controller has no firmware"),
        );
    }
}

fn link_status<M: Mmio>(mmio: &M, root: &PciDevice) -> Link {
    let status = root
        .capability_of_len(regs::CAP_PCIE, 0x14)
        .map_or(0, |cap| {
            config::read16(mmio, root.address, cap + regs::EXP_LINK_STATUS)
        });
    Link {
        generation: (status & 0xF) as u8,
        width: ((status >> 4) & 0x3F) as u8,
    }
}

fn class_name(class: u32) -> &'static str {
    match class >> 8 {
        0x0100 => "SCSI controller",
        0x0106 => "SATA controller",
        0x0108 => "NVMe controller",
        0x0200 => "Ethernet controller",
        0x0280 => "Network controller",
        0x0300 => "Display controller",
        0x0403 => "Audio device",
        0x0600 => "Host bridge",
        0x0604 => "PCI bridge",
        0x0C03 if class == CLASS_XHCI => "USB controller (xHCI)",
        0x0C03 => "USB controller",
        _ => "Device",
    }
}
