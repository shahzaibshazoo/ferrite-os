//! Finds the functions behind the root port and gives them bus numbers and
//! addresses. Everything read here comes from a device and is not trusted.

use alloc::vec::Vec;

use fe_hal::{Env, Level, Mmio};

use crate::config::{self, LINK_BUS};
use crate::regs;
use crate::{Bar, BarKind, Bdf, Capability, INTA_IRQ, PciDevice, PcieError, Window};

/// Highest bus number handed out. The window has no use for more.
const MAX_BUS: u8 = 31;
/// Bridges on one path, the root port included.
const MAX_DEPTH: u8 = 8;
/// Functions remembered in total.
const MAX_FUNCTIONS: usize = 64;
/// A capability list cannot be longer: 192 bytes of 4 byte entries.
const MAX_CAPABILITIES: usize = 48;
/// A function may answer late, but not later than this after reset
/// (PCI Express Base specification, 6.6.1).
const READY_AFTER_RESET_US: u64 = 1_000_000;
const READY_POLL_US: u64 = 10_000;
/// Recovery time from D3hot to D0 (PCI Power Management specification).
const D3_RECOVERY_US: u64 = 10_000;
const MIB: u64 = 1 << 20;
/// BARs are at least page aligned so that two never share a page.
const PAGE: u64 = 4096;

pub(crate) struct Scanner<'a, M: Mmio> {
    env: &'a dyn Env,
    mmio: &'a M,
    pub devices: Vec<PciDevice>,
    next_bus: u8,
    /// Until then a silent function is asked again.
    ready_deadline: u64,
}

impl<'a, M: Mmio> Scanner<'a, M> {
    pub fn new(env: &'a dyn Env, mmio: &'a M, ready_from: u64) -> Self {
        Scanner {
            env,
            mmio,
            devices: Vec::new(),
            next_bus: LINK_BUS,
            ready_deadline: ready_from.saturating_add(READY_AFTER_RESET_US),
        }
    }

    /// The vendor and device id, or `None` when nothing is there. `patient`
    /// also waits for a function that does not answer at all.
    fn probe(&self, at: Bdf, patient: bool) -> Option<u32> {
        loop {
            let id = config::read32(self.mmio, at, regs::CFG_ID);
            let vendor = id as u16;
            // 0x0001 is Configuration Request Retry Status made visible.
            let retry = vendor == 0x0001;
            let silent = vendor == 0xFFFF || vendor == 0;
            if !retry && !silent {
                return Some(id);
            }
            if (silent && !patient) || self.env.now_us() >= self.ready_deadline {
                if retry {
                    self.env.log(
                        Level::Warn,
                        format_args!("pcie: {at} is still not ready, ignored"),
                    );
                }
                return None;
            }
            self.env.sleep_us(READY_POLL_US);
        }
    }

    /// Walks one bus and everything below it. `swizzle` is the sum of the
    /// device numbers of the bridges above, for the INTx rotation.
    pub fn scan_bus(
        &mut self,
        bus: u8,
        slots: u8,
        depth: u8,
        swizzle: u8,
    ) -> Result<(), PcieError> {
        let mut found: Vec<(Bdf, u32, u8)> = Vec::new();
        for device in 0..slots {
            let first = Bdf::new(bus, device, 0);
            // The other end of the link must be there when the link is up.
            let Some(id) = self.probe(first, bus == LINK_BUS) else {
                continue;
            };
            let header = config::read8(self.mmio, first, regs::CFG_HEADER_TYPE);
            found.push((first, id, header));
            if header & 0x80 == 0 {
                continue;
            }
            for function in 1..8 {
                let at = Bdf::new(bus, device, function);
                if let Some(id) = self.probe(at, false) {
                    let header = config::read8(self.mmio, at, regs::CFG_HEADER_TYPE);
                    found.push((at, id, header));
                }
            }
        }
        if bus != 0 && !config::link_up(self.mmio) {
            return Err(PcieError::LinkDown);
        }
        // Old bus numbers could make two bridges claim the same cycle.
        for &(at, _, header) in &found {
            if header & 0x7F == 1 {
                config::write32(self.mmio, at, regs::CFG_BUS_NUMBERS, 0);
            }
        }
        for (at, id, header) in found {
            if self.devices.len() >= MAX_FUNCTIONS {
                self.env.log(
                    Level::Warn,
                    format_args!("pcie: too many functions, the rest is ignored"),
                );
                break;
            }
            let index = self.devices.len();
            let device = self.configure(at, id, header & 0x7F, swizzle);
            let port_type = self.port_type(&device);
            let bridge = device.is_bridge();
            self.devices.push(device);
            if !bridge {
                continue;
            }
            if depth >= MAX_DEPTH || self.next_bus > MAX_BUS {
                self.env.log(
                    Level::Warn,
                    format_args!("pcie: {at} bridge nested too deep, not followed"),
                );
                continue;
            }
            let secondary = self.next_bus;
            self.next_bus += 1;
            self.set_bus_numbers(at, secondary, MAX_BUS);
            // A port that leads to a link has only device 0 behind it.
            let single = bus == 0
                || matches!(
                    port_type,
                    Some(regs::EXP_TYPE_ROOT_PORT | regs::EXP_TYPE_DOWNSTREAM_PORT)
                );
            let count = if single { 1 } else { 32 };
            let turn = (swizzle + at.device % 4) % 4;
            self.scan_bus(secondary, count, depth + 1, turn)?;
            let subordinate = self.next_bus - 1;
            self.set_bus_numbers(at, secondary, subordinate);
            self.devices[index].secondary_bus = Some(secondary);
            self.devices[index].subordinate_bus = Some(subordinate);
        }
        Ok(())
    }

    fn set_bus_numbers(&self, at: Bdf, secondary: u8, subordinate: u8) {
        let numbers = u32::from(at.bus) | u32::from(secondary) << 8 | u32::from(subordinate) << 16;
        config::write32(self.mmio, at, regs::CFG_BUS_NUMBERS, numbers);
    }

    /// Device or port type from the PCI Express capability.
    fn port_type(&self, device: &PciDevice) -> Option<u8> {
        let cap = device.capability(regs::CAP_PCIE)?;
        let flags = config::read16(self.mmio, device.address, u16::from(cap) + regs::EXP_FLAGS);
        Some((flags >> 4) as u8 & 0xF)
    }

    /// Quiets one function, powers it up and reads what it needs.
    fn configure(&mut self, at: Bdf, id: u32, header_type: u8, swizzle: u8) -> PciDevice {
        let class = config::read32(self.mmio, at, regs::CFG_CLASS_REVISION);
        // No decoding and no bus mastering until addresses are assigned.
        config::write16(self.mmio, at, regs::CFG_COMMAND, 0);
        let capabilities = self.capabilities(at);
        let pin = config::read8(self.mmio, at, regs::CFG_INTERRUPT_PIN);
        let pin = if (1..=4).contains(&pin) { pin } else { 0 };
        let irq = (pin != 0).then(|| {
            let rotated = (pin - 1 + swizzle + at.device % 4) % 4;
            INTA_IRQ + u32::from(rotated)
        });
        let subsystem = if header_type == 0 {
            config::read32(self.mmio, at, regs::CFG_SUBSYSTEM)
        } else {
            0
        };
        let mut device = PciDevice {
            address: at,
            vendor_id: id as u16,
            device_id: (id >> 16) as u16,
            class: class >> 8,
            revision: class as u8,
            header_type,
            subsystem_vendor_id: subsystem as u16,
            subsystem_id: (subsystem >> 16) as u16,
            bars: Vec::new(),
            interrupt_pin: pin,
            irq,
            secondary_bus: None,
            subordinate_bus: None,
            bridge_window: None,
            enabled: false,
            capabilities,
            firmware_version: None,
        };
        self.power_up(&device);
        self.quiet(&device);
        // The root port's BARs are the inbound windows, set in the bring-up.
        if at.bus != 0 {
            let (count, rom) = match header_type {
                0 => (6, Some(regs::CFG_ROM)),
                1 => (2, Some(regs::CFG_BRIDGE_ROM)),
                _ => (0, None),
            };
            device.bars = self.size_bars(at, count);
            if let Some(rom) = rom {
                config::write32(self.mmio, at, rom, 0);
            }
        }
        device
    }

    fn capabilities(&self, at: Bdf) -> Vec<Capability> {
        let mut list: Vec<Capability> = Vec::new();
        let status = config::read16(self.mmio, at, regs::CFG_STATUS);
        if status == u16::MAX || status & regs::STATUS_CAP_LIST == 0 {
            return list;
        }
        let mut offset = config::read8(self.mmio, at, regs::CFG_CAP_PTR) & 0xFC;
        // Entries live behind the header. A loop ends at a repeated offset.
        while offset >= 0x40
            && list.len() < MAX_CAPABILITIES
            && !list.iter().any(|c| c.offset == offset)
        {
            let entry = config::read16(self.mmio, at, u16::from(offset));
            let id = entry as u8;
            if id == 0xFF {
                break;
            }
            list.push(Capability { id, offset });
            offset = (entry >> 8) as u8 & 0xFC;
        }
        list
    }

    /// Puts the function into D0.
    fn power_up(&self, device: &PciDevice) {
        let Some(cap) = device.capability_of_len(regs::CAP_POWER, 8) else {
            return;
        };
        let at = device.address;
        let control = cap + 4;
        let value = config::read16(self.mmio, at, control);
        if value == u16::MAX || value & 3 == 0 {
            return;
        }
        // Bit 15 (PME status) is cleared by writing one, so write zero.
        config::write16(self.mmio, at, control, value & !0x8003);
        self.env.sleep_us(D3_RECOVERY_US);
    }

    /// MSI, MSI-X and ASPM off. On the root port also the software visible
    /// retry status, so that a slow device is waited for with a time limit.
    fn quiet(&self, device: &PciDevice) {
        let at = device.address;
        let clear = |offset: u16, bits: u16| {
            let value = config::read16(self.mmio, at, offset);
            if value != u16::MAX && value & bits != 0 {
                config::write16(self.mmio, at, offset, value & !bits);
            }
        };
        if let Some(cap) = device.capability_of_len(regs::CAP_MSI, 4) {
            clear(cap + 2, 1);
        }
        if let Some(cap) = device.capability_of_len(regs::CAP_MSIX, 4) {
            clear(cap + 2, 0x8000);
        }
        if let Some(cap) = device.capability_of_len(regs::CAP_PCIE, 0x14) {
            clear(cap + regs::EXP_LINK_CONTROL, regs::LINK_CONTROL_ASPM);
        }
        if at.bus == 0
            && let Some(cap) = device.capability_of_len(regs::CAP_PCIE, 0x20)
        {
            let capabilities = config::read16(self.mmio, at, cap + regs::EXP_ROOT_CAPABILITIES);
            if capabilities != u16::MAX && capabilities & regs::ROOT_CAP_CRS_VISIBILITY != 0 {
                let control = config::read16(self.mmio, at, cap + regs::EXP_ROOT_CONTROL);
                config::write16(
                    self.mmio,
                    at,
                    cap + regs::EXP_ROOT_CONTROL,
                    control | regs::ROOT_CONTROL_CRS_VISIBILITY,
                );
            }
        }
    }

    /// Asks each BAR for its size. Decoding is off. The registers are left 0.
    fn size_bars(&self, at: Bdf, count: u8) -> Vec<Bar> {
        let ask = |index: u8| {
            let register = regs::CFG_BAR0 + 4 * u16::from(index);
            config::write32(self.mmio, at, register, u32::MAX);
            let answer = config::read32(self.mmio, at, register);
            config::write32(self.mmio, at, register, 0);
            answer
        };
        let mut bars = Vec::new();
        let mut index = 0;
        while index < count {
            let low = ask(index);
            let bar = |kind, prefetchable, size| Bar {
                index,
                kind,
                prefetchable,
                size,
                pci_addr: None,
                cpu_addr: None,
            };
            if low == 0 {
                index += 1;
            } else if low == u32::MAX {
                // No register reads like this. It may be a memory BAR.
                bars.push(bar(BarKind::Memory32, false, 0));
                index += 1;
            } else if low & 1 != 0 {
                let mut mask = low & !3;
                if mask >> 16 == 0 {
                    mask |= 0xFFFF_0000;
                }
                let size = if low & 2 != 0 {
                    0
                } else {
                    size_from_mask(mask.into())
                };
                bars.push(bar(BarKind::Io, false, size));
                index += 1;
            } else {
                let prefetchable = low & 8 != 0;
                match (low >> 1) & 3 {
                    0 => {
                        let size = memory_size((low & !0xF).into());
                        bars.push(bar(BarKind::Memory32, prefetchable, size));
                        index += 1;
                    }
                    2 if index + 1 < count => {
                        let high = ask(index + 1);
                        let mask = u64::from(high) << 32 | u64::from(low & !0xF);
                        if mask != 0 {
                            let size = memory_size(mask);
                            bars.push(bar(BarKind::Memory64, prefetchable, size));
                        }
                        index += 2;
                    }
                    // Reserved type, or a 64 bit BAR without its upper half.
                    _ => {
                        bars.push(bar(BarKind::Memory32, prefetchable, 0));
                        index += 1;
                    }
                }
            }
        }
        for bad in bars.iter().filter(|b| b.size == 0) {
            self.env.log(
                Level::Warn,
                format_args!("pcie: {at} bar {} is broken", bad.index),
            );
        }
        bars
    }
}

/// The size a BAR asks for, 0 when the address bits make no sense.
fn size_from_mask(mask: u64) -> u64 {
    if mask == 0 {
        return 0;
    }
    let low = mask.trailing_zeros();
    let ones = mask >> low;
    // The writable bits have to be one block.
    if ones & ones.wrapping_add(1) != 0 {
        0
    } else {
        1 << low
    }
}

/// The same for a memory BAR. Addresses are handed out below 4 GiB, so a BAR
/// smaller than that must take all address bits up to bit 31. Otherwise it
/// would decode a shortened address.
fn memory_size(mask: u64) -> u64 {
    let size = size_from_mask(mask);
    if size < 1 << 32 && mask & (1 << 31) == 0 {
        0
    } else {
        size
    }
}

/// Places the BARs of `bus` and of all buses below it between `cursor` and
/// `end`. What does not fit stays without an address. `end` is MiB aligned.
pub(crate) fn assign(
    devices: &mut [PciDevice],
    bus: u8,
    cursor: &mut u64,
    end: u64,
    window: &Window,
) {
    let mut wanted: Vec<(u64, usize, usize)> = Vec::new();
    for (d, device) in devices.iter().enumerate() {
        if device.address.bus != bus {
            continue;
        }
        for (b, bar) in device.bars.iter().enumerate() {
            if bar.kind != BarKind::Io && bar.size != 0 {
                wanted.push((bar.size, d, b));
            }
        }
    }
    // Small ones first, so that one huge BAR cannot starve the others.
    wanted.sort_by_key(|w| w.0);
    for (size, d, b) in wanted {
        let step = size.max(PAGE);
        let Some(base) = cursor.checked_next_multiple_of(step) else {
            continue;
        };
        let Some(next) = base.checked_add(step).filter(|&n| n <= end) else {
            continue;
        };
        let bar = &mut devices[d].bars[b];
        bar.pci_addr = Some(base);
        bar.cpu_addr = Some(window.cpu_base + (base - u64::from(window.pci_base)));
        *cursor = next;
    }
    for d in 0..devices.len() {
        if devices[d].address.bus != bus {
            continue;
        }
        // A bridge that cannot be turned on forwards nothing, so what is
        // below it gets no address.
        let Some(secondary) = devices[d].secondary_bus.filter(|_| !devices[d].homeless()) else {
            continue;
        };
        // Bridge windows are whole MiB.
        let base = cursor.next_multiple_of(MIB).min(end);
        let mut inner = base;
        assign(devices, secondary, &mut inner, end, window);
        if inner > base {
            let limit = inner.next_multiple_of(MIB);
            devices[d].bridge_window = Some((base, limit - base));
            *cursor = limit;
        }
    }
}

/// Writes the assigned addresses of one function.
pub(crate) fn write_bars<M: Mmio>(mmio: &M, device: &PciDevice) {
    for bar in &device.bars {
        let Some(address) = bar.pci_addr else {
            continue;
        };
        let register = regs::CFG_BAR0 + 4 * u16::from(bar.index);
        config::write32(mmio, device.address, register, address as u32);
        if bar.kind == BarKind::Memory64 {
            config::write32(mmio, device.address, register + 4, (address >> 32) as u32);
        }
    }
}

/// Programs the forwarding windows of a bridge and lets it forward. A bridge
/// whose own BAR got no address stays off: with memory decoding on it would
/// claim PCI address 0, which devices use to reach memory.
pub(crate) fn enable_bridge<M: Mmio>(env: &dyn Env, mmio: &M, device: &mut PciDevice) {
    let at = device.address;
    if leave_off_if_homeless(env, device) {
        return;
    }
    // A base above the limit closes a window.
    let (base, limit) = match device.bridge_window {
        Some((base, size)) => (
            ((base >> 16) & 0xFFF0) as u16,
            (((base + size - 1) >> 16) & 0xFFF0) as u16,
        ),
        None => (0xFFF0, 0),
    };
    config::write16(mmio, at, regs::CFG_MEM_BASE, base);
    config::write16(mmio, at, regs::CFG_MEM_LIMIT, limit);
    // No prefetchable and no I/O window.
    config::write32(mmio, at, regs::CFG_PREF_BASE_LIMIT, 0x0000_FFF0);
    config::write32(mmio, at, regs::CFG_PREF_BASE_HI, 0);
    config::write32(mmio, at, regs::CFG_PREF_LIMIT_HI, 0);
    config::write16(mmio, at, regs::CFG_IO_BASE_LIMIT, 0x00F0);
    config::write32(mmio, at, regs::CFG_IO_HI, 0);
    // Above all: no secondary bus reset.
    config::write16(mmio, at, regs::CFG_BRIDGE_CONTROL, 0);
    config::write16(
        mmio,
        at,
        regs::CFG_COMMAND,
        regs::COMMAND_MEMORY | regs::COMMAND_BUS_MASTER,
    );
    device.enabled = true;
}

/// Turns on memory space and bus mastering of an endpoint. A function with a
/// memory BAR that got no address stays off: it would decode address 0.
pub(crate) fn enable_endpoint<M: Mmio>(env: &dyn Env, mmio: &M, device: &mut PciDevice) {
    if device.header_type != 0 || leave_off_if_homeless(env, device) {
        return;
    }
    config::write16(
        mmio,
        device.address,
        regs::CFG_COMMAND,
        regs::COMMAND_MEMORY | regs::COMMAND_BUS_MASTER,
    );
    device.enabled = true;
}

/// True when a memory BAR of the function got no address. None of its BARs is
/// handed out then, and the caller does not turn it on.
fn leave_off_if_homeless(env: &dyn Env, device: &mut PciDevice) -> bool {
    if !device.homeless() {
        return false;
    }
    env.log(
        Level::Warn,
        format_args!(
            "pcie: {} left off, a memory bar does not fit",
            device.address
        ),
    );
    for bar in &mut device.bars {
        bar.pci_addr = None;
        bar.cpu_addr = None;
    }
    true
}
