//! A software model of the root complex, its registers and the functions
//! below it, written from the behaviour of the hardware and not from what the
//! driver does. It decodes the windows itself, enforces the reset timing and
//! records every access that would abort or hang the real board.

extern crate std;

use std::collections::BTreeMap;
use std::format;
use std::string::String;
use std::sync::{Arc, Mutex, MutexGuard};
use std::vec;
use std::vec::Vec;

use fe_hal::mock::MockEnv;
use fe_hal::{Env, Mmio};

use crate::Bdf;

const RGR1: usize = 0x9210;
const INDEX: usize = 0x9000;
const DATA: usize = 0x8000;
const STATUS: usize = 0x4068;
const HARD_DEBUG: usize = 0x4204;
const MISC: usize = 0x4008;
const IDDQ: u32 = 1 << 27;

/// One BAR as the silicon has it.
#[derive(Clone, Copy)]
struct BarDef {
    index: usize,
    size: u64,
    wide: bool,
    io: bool,
}

/// One PCI function.
#[derive(Clone)]
pub struct Func {
    cfg: Vec<u8>,
    writable: Vec<u8>,
    write_one_clears: Vec<u8>,
    power_on: Vec<u8>,
    bars: Vec<BarDef>,
    /// Functions on the secondary bus: device, function, what.
    pub children: Vec<(u8, u8, Func)>,
    /// Not ready for this long after PERST#.
    pub ready_after_us: u64,
    /// Never answers.
    pub silent: bool,
    conventional: bool,
    firmware_at: Option<u64>,
    firmware: Option<u32>,
}

impl Func {
    fn blank(vendor: u16, device: u16, class: u32, header: u8) -> Func {
        let mut f = Func {
            cfg: vec![0; 4096],
            writable: vec![0; 4096],
            write_one_clears: vec![0; 4096],
            power_on: Vec::new(),
            bars: Vec::new(),
            children: Vec::new(),
            ready_after_us: 0,
            silent: false,
            conventional: false,
            firmware_at: None,
            firmware: None,
        };
        f.set(0x00, 2, vendor.into());
        f.set(0x02, 2, device.into());
        f.set(0x08, 4, class << 8 | 1);
        f.set(0x0E, 1, header.into());
        f.allow(0x04, 2, 0x0547);
        f.write_one_clears[0x07] = 0xF9;
        f.allow(0x3C, 1, 0xFF);
        f
    }

    pub fn endpoint(vendor: u16, device: u16, class: u32) -> Func {
        let mut f = Func::blank(vendor, device, class, 0);
        f.allow(0x30, 4, 0xFFFF_F801);
        f
    }

    /// A type 1 function. `port` is the PCI Express port type, `None` for a
    /// conventional bridge.
    pub fn bridge(vendor: u16, device: u16, port: Option<u8>) -> Func {
        let mut f = Func::blank(vendor, device, 0x06_0400, 1);
        for offset in [0x18, 0x19, 0x1A, 0x1B] {
            f.allow(offset, 1, 0xFF);
        }
        f.allow(0x1C, 2, 0xF0F0);
        f.allow(0x20, 4, 0xFFF0_FFF0);
        f.allow(0x24, 4, 0xFFF0_FFF0);
        for offset in [0x28, 0x2C, 0x30] {
            f.allow(offset, 4, 0xFFFF_FFFF);
        }
        f.allow(0x38, 4, 0xFFFF_F801);
        f.allow(0x3E, 2, 0x005F);
        match port {
            Some(kind) => f.add_pcie(0x60, kind),
            None => f.conventional = true,
        }
        f
    }

    fn get(&self, offset: usize, width: usize) -> u32 {
        (0..width).fold(0, |v, i| v | u32::from(self.cfg[offset + i]) << (8 * i))
    }

    pub fn set(&mut self, offset: usize, width: usize, value: u32) {
        for i in 0..width {
            self.cfg[offset + i] = (value >> (8 * i)) as u8;
        }
    }

    fn allow(&mut self, offset: usize, width: usize, mask: u32) {
        for i in 0..width {
            self.writable[offset + i] = (mask >> (8 * i)) as u8;
        }
    }

    pub fn peek(&self, offset: usize, width: usize) -> u32 {
        self.get(offset, width)
    }

    /// Chains a capability in front of the list.
    pub fn add_capability(&mut self, offset: usize, id: u8) {
        let head = self.get(0x34, 1);
        self.set(offset, 1, id.into());
        self.set(offset + 1, 1, head);
        self.set(0x34, 1, offset as u32);
        self.set(0x06, 2, self.get(0x06, 2) | 0x10);
    }

    pub fn add_pcie(&mut self, offset: usize, port: u8) {
        self.add_capability(offset, 0x10);
        self.set(offset + 2, 2, 2 | u32::from(port) << 4);
        self.allow(offset + 0x10, 2, 0x01FB);
        self.allow(offset + 0x1C, 2, 0x001F);
    }

    /// The PM capability, with the function left in D3hot.
    pub fn add_power(&mut self, offset: usize) {
        self.add_capability(offset, 0x01);
        self.set(offset + 4, 2, 3);
        self.allow(offset + 4, 2, 0x0103);
    }

    pub fn add_msi(&mut self, offset: usize) {
        self.add_capability(offset, 0x05);
        self.set(offset + 2, 2, 0x0081);
        self.allow(offset + 2, 2, 0x0071);
    }

    pub fn add_msix(&mut self, offset: usize) {
        self.add_capability(offset, 0x11);
        self.set(offset + 2, 2, 0x8007);
        self.allow(offset + 2, 2, 0xC000);
    }

    pub fn pin(mut self, pin: u8) -> Func {
        self.set(0x3D, 1, pin.into());
        self
    }

    fn bar(mut self, index: usize, size: u64, wide: bool, flags: u32) -> Func {
        let offset = 0x10 + 4 * index;
        let io = flags & 1 != 0;
        let low_bits: u64 = if io { 3 } else { 0xF };
        let mask = !(size - 1) & !low_bits;
        self.set(offset, 4, flags);
        self.allow(offset, 4, mask as u32);
        if wide {
            self.allow(offset + 4, 4, (mask >> 32) as u32);
        }
        self.bars.push(BarDef {
            index,
            size,
            wide,
            io,
        });
        self
    }

    pub fn bar32(self, index: usize, size: u64) -> Func {
        self.bar(index, size, false, 0)
    }

    pub fn bar64(self, index: usize, size: u64) -> Func {
        self.bar(index, size, true, 0x4)
    }

    pub fn bar_io(self, index: usize, size: u64) -> Func {
        self.bar(index, size, false, 1)
    }

    /// A BAR register that does what no real device should.
    pub fn bar_raw(mut self, index: usize, flags: u32, writable: u32) -> Func {
        self.set(0x10 + 4 * index, 4, flags);
        self.allow(0x10 + 4 * index, 4, writable);
        self
    }

    pub fn with(mut self, device: u8, function: u8, child: Func) -> Func {
        self.children.push((device, function, child));
        self
    }

    pub fn finish(mut self) -> Func {
        self.power_on = self.cfg.clone();
        for (_, _, c) in &mut self.children {
            *c = c.clone().finish();
        }
        self
    }

    fn reset(&mut self) {
        self.cfg.clone_from(&self.power_on);
        self.firmware_at = None;
        for (_, _, c) in &mut self.children {
            c.reset();
        }
    }

    fn read(&mut self, offset: usize, width: usize, now: u64) -> u32 {
        if self.conventional && offset >= 256 {
            return ones(width);
        }
        if self.firmware.is_some() && offset == 0x50 {
            return match self.firmware_at {
                Some(at) if now >= at => self.firmware.unwrap_or(0),
                _ => 0,
            };
        }
        self.get(offset, width)
    }

    fn write(&mut self, offset: usize, width: usize, value: u32) {
        if self.conventional && offset >= 256 {
            return;
        }
        for i in 0..width {
            let at = offset + i;
            let v = (value >> (8 * i)) as u8;
            let mask = self.writable[at];
            self.cfg[at] = (self.cfg[at] & !mask) | (v & mask);
            self.cfg[at] &= !(v & self.write_one_clears[at]);
        }
    }

    fn command(&self) -> u32 {
        self.get(0x04, 2)
    }

    fn buses(&self) -> (u8, u8) {
        (self.cfg[0x19], self.cfg[0x1A])
    }

    fn forwards(&self, pci: u64) -> bool {
        let base = u64::from(self.get(0x20, 2) & 0xFFF0) << 16;
        let limit = (u64::from(self.get(0x22, 2) & 0xFFF0) << 16) | 0xF_FFFF;
        self.command() & 2 != 0 && pci >= base && pci <= limit
    }

    fn is_bridge(&self) -> bool {
        self.cfg[0x0E] & 0x7F == 1
    }
}

fn ones(width: usize) -> u32 {
    u32::MAX >> (32 - 8 * width)
}

/// The VL805 as the Pi 4 has it: 4 KiB of 64 bit memory, no firmware until
/// the video processor has loaded it.
pub fn vl805() -> Func {
    let mut f = Func::endpoint(0x1106, 0x3483, 0x0C_0330)
        .bar64(0, 4096)
        .pin(1);
    f.add_pcie(0xC4, 0);
    f.add_msi(0x90);
    f.add_power(0x80);
    f.firmware = Some(0x0001_38A1);
    f
}

fn root_port() -> Func {
    let mut f = Func::bridge(0x14E4, 0x2711, None);
    f.conventional = false;
    // It calls itself something else until the class is rewritten.
    f.set(0x08, 4, 0x0280_0014);
    f.set(0x43C, 4, 0x0002_8000);
    f.allow(0x43C, 4, 0x00FF_FFFF);
    f.set(0x188, 4, 0x0000_000C);
    f.allow(0x188, 4, 0x3F);
    f.add_pcie(0xAC, 4);
    // Root capabilities: retry status can be made visible.
    f.set(0xAC + 0x1E, 2, 1);
    f.add_capability(0x48, 0x01);
    f.set(0x3D, 1, 1);
    f
}

pub struct State {
    env: &'static MockEnv,
    registers: BTreeMap<usize, u32>,
    pub root: Func,
    /// How long after PERST# the link trains, `None` when it never does.
    pub link_delay_us: Option<u64>,
    pub root_complex: bool,
    /// The emulator: registers start as all ones, resets do nothing, the
    /// window never moves.
    qemu: bool,
    /// The link dies after this many data window accesses.
    pub drop_after: Option<u32>,
    pub data_accesses: u32,
    perst_since: u64,
    released_at: Option<u64>,
    serdes_ready_at: u64,
    pub violations: Vec<String>,
    pub notified: Vec<Bdf>,
}

impl State {
    fn reg(&self, offset: usize) -> u32 {
        let default = if self.qemu { u32::MAX } else { 0 };
        *self.registers.get(&offset).unwrap_or(&default)
    }

    fn now(&self) -> u64 {
        self.env.now_us()
    }

    fn violation(&mut self, what: String) {
        if self.violations.len() < 32 {
            self.violations.push(what);
        }
    }

    /// Everything the bridge reset clears.
    fn bridge_reset(&mut self) {
        self.registers.retain(|&k, _| k == RGR1);
        self.registers.insert(HARD_DEBUG, IDDQ);
        self.registers.insert(MISC, 0x0030_0000);
        self.root.reset();
        self.released_at = None;
    }

    fn link_up(&self) -> bool {
        if self.drop_after.is_some_and(|n| self.data_accesses >= n) {
            return false;
        }
        let (Some(released), Some(delay)) = (self.released_at, self.link_delay_us) else {
            return false;
        };
        self.reg(RGR1) & 3 == 0
            && self.reg(HARD_DEBUG) & IDDQ == 0
            && self.now() >= released + delay
    }

    fn write_reg(&mut self, offset: usize, value: u32) {
        if self.qemu {
            self.registers.insert(offset, value);
            return;
        }
        let old = self.reg(offset);
        let now = self.now();
        self.registers.insert(offset, value);
        if offset == RGR1 {
            if value & 2 != 0 && old & 2 == 0 {
                self.bridge_reset();
            }
            if value & 1 != 0 && old & 1 == 0 {
                self.perst_since = now;
                self.released_at = None;
                for (_, _, c) in &mut self.root.children {
                    c.reset();
                }
            }
            if value & 1 == 0 && old & 1 != 0 {
                if value & 2 != 0 {
                    self.violation("PERST# released with the bridge in reset".into());
                }
                if self.reg(HARD_DEBUG) & IDDQ != 0 || now < self.serdes_ready_at {
                    self.violation("PERST# released without a stable reference clock".into());
                }
                if now < self.perst_since + 100 {
                    self.violation("PERST# was shorter than 100 us".into());
                }
                self.released_at = Some(now);
            }
        }
        if offset == HARD_DEBUG && old & IDDQ != 0 && value & IDDQ == 0 {
            self.serdes_ready_at = now + 100;
        }
    }

    /// The function a configuration cycle for `at` reaches, with the rules of
    /// the link applied.
    fn function(&mut self, at: Bdf) -> Option<&mut Func> {
        let (secondary, subordinate) = self.root.buses();
        if secondary == 0 || at.bus < secondary || at.bus > subordinate {
            return None;
        }
        if at.bus == secondary && at.device != 0 {
            self.violation(format!("device {} addressed on the link", at.device));
            return None;
        }
        let ready_base = self.released_at.unwrap_or(0);
        let now = self.now();
        let mut conflicts = 0;
        let found = route(
            &mut self.root.children,
            secondary,
            at,
            now.saturating_sub(ready_base),
            &mut conflicts,
        );
        if conflicts != 0 {
            // Borrow rules: report without touching the found function.
            self.violations
                .push(format!("two bridges claim bus {}", at.bus));
        }
        found
    }

    fn data_access(&mut self, offset: usize, width: usize, write: Option<u32>) -> u32 {
        // The access that reaches the limit is the last one that works.
        let up = self.link_up();
        self.data_accesses += 1;
        let index = self.reg(INDEX);
        let at = Bdf::new(
            (index >> 20) as u8,
            ((index >> 15) & 31) as u8,
            ((index >> 12) & 7) as u8,
        );
        if !self.qemu {
            if !up {
                self.violation(format!("SError: data window without link for {at}"));
                return ones(width);
            }
            let released = self.released_at.unwrap_or(0);
            let delay = self.link_delay_us.unwrap_or(0);
            let earliest = released + if delay > 100_000 { delay } else { 0 } + 100_000;
            if self.now() < earliest {
                self.violation(format!("configuration access to {at} too soon after reset"));
            }
        }
        if at.bus == 0 {
            self.violation("bus 0 addressed through the data window".into());
            return ones(width);
        }
        let now = self.now();
        let released = self.released_at.unwrap_or(0);
        // Retry status shows only for the vendor id and only if enabled.
        let visible = self.root.get(0xAC + 0x1C, 2) & 0x10 != 0;
        let Some(f) = self.function(at) else {
            return ones(width);
        };
        if f.silent {
            return ones(width);
        }
        if now < released.saturating_add(f.ready_after_us) {
            return if offset == 0 && width == 4 && visible {
                0xFFFF_0001
            } else {
                ones(width)
            };
        }
        match write {
            Some(value) => {
                f.write(offset, width, value);
                0
            }
            None => f.read(offset, width, now),
        }
    }

    fn access(&mut self, offset: usize, width: usize, write: Option<u32>) -> u32 {
        if !offset.is_multiple_of(width) {
            self.violation(format!("unaligned access at {offset:#x}"));
        }
        if offset >= crate::REGISTERS_SIZE {
            self.violation(format!("access outside the block at {offset:#x}"));
            return ones(width);
        }
        if !self.qemu && self.reg(RGR1) & 2 != 0 && offset != RGR1 {
            self.violation(format!("access at {offset:#x} with the bridge in reset"));
            return ones(width);
        }
        if (DATA..DATA + 0x1000).contains(&offset) {
            return self.data_access(offset - DATA, width, write);
        }
        if offset < 0x1000 {
            if offset == 0xBE && write.is_none() {
                // Link status: 5 GT/s, one lane.
                return if self.link_up() || self.qemu {
                    0x0012
                } else {
                    0
                };
            }
            return match write {
                Some(value) => {
                    self.root.write(offset, width, value);
                    if offset == 0x43C && width == 4 {
                        let class = self.root.get(0x43C, 3);
                        let revision = self.root.get(0x08, 1);
                        self.root.set(0x08, 4, class << 8 | revision);
                    }
                    0
                }
                None => self.root.get(offset, width),
            };
        }
        let word = offset & !3;
        let shift = (offset & 3) * 8;
        let mask = ones(width) << shift;
        match write {
            Some(value) => {
                let new = (self.reg(word) & !mask) | ((value << shift) & mask);
                self.write_reg(word, new);
                0
            }
            None if word == STATUS && !self.qemu => {
                let mut v = 0;
                if self.link_up() {
                    v |= 0x30;
                }
                if self.root_complex {
                    v |= 0x80;
                }
                (v & mask) >> shift
            }
            None => (self.reg(word) & mask) >> shift,
        }
    }

    /// Where a processor access to `cpu` ends up, the way the hardware decodes
    /// it: outbound window, bridge windows, BARs.
    fn route_memory(&self, cpu: u64) -> Option<(Bdf, usize, u64)> {
        let pci = if self.qemu {
            cpu.checked_sub(0x6_0000_0000)
                .filter(|&o| o < 0x4000_0000)?
                + 0xC000_0000
        } else {
            let base_limit = self.reg(0x4070);
            let base = (u64::from(self.reg(0x4080) & 0xFF) << 32)
                | (u64::from((base_limit >> 4) & 0xFFF) << 20);
            let limit = (u64::from(self.reg(0x4084) & 0xFF) << 32)
                | (u64::from(base_limit >> 20) << 20)
                | 0xF_FFFF;
            if cpu < base || cpu > limit {
                return None;
            }
            (u64::from(self.reg(0x4010)) << 32 | u64::from(self.reg(0x400c))) + (cpu - base)
        };
        if !self.root.forwards(pci) {
            return None;
        }
        let mut hits = Vec::new();
        decode(&self.root.children, self.root.buses().0, pci, &mut hits);
        assert!(hits.len() <= 1, "two BARs decode {pci:#x}: {hits:?}");
        hits.pop()
    }

    /// The chain of functions from below the root port to `at`, with device
    /// numbers.
    fn path(&self, at: Bdf) -> Option<Vec<(u8, &Func)>> {
        fn walk(list: &[(u8, u8, Func)], bus: u8, at: Bdf) -> Option<Vec<(u8, &Func)>> {
            for (device, function, f) in list {
                if bus == at.bus && *device == at.device && *function == at.function {
                    return Some(vec![(*device, f)]);
                }
                let (secondary, subordinate) = f.buses();
                if f.is_bridge()
                    && secondary != 0
                    && (secondary..=subordinate).contains(&at.bus)
                    && let Some(mut rest) = walk(&f.children, secondary, at)
                {
                    rest.insert(0, (*device, f));
                    return Some(rest);
                }
            }
            None
        }
        walk(&self.root.children, self.root.buses().0, at)
    }

    /// The physical address a DMA of `at` to `pci` lands on.
    fn dma_target(&self, at: Bdf, pci: u64) -> Option<u64> {
        let path = self.path(at)?;
        if self.root.command() & 4 == 0 || path.iter().any(|(_, f)| f.command() & 4 == 0) {
            return None;
        }
        if self.qemu {
            return Some(pci);
        }
        let misc = self.reg(MISC);
        let low = self.reg(0x4034);
        let code = low & 0x1F;
        if misc & 1 << 12 == 0 || misc >> 27 != code || !(1..=20).contains(&code) {
            return None;
        }
        if self.reg(0x402c) & 0x1F != 0 || self.reg(0x403c) & 0x1F != 0 {
            return None;
        }
        let size = 1u64 << (code + 15);
        let base = u64::from(self.reg(0x4038)) << 32 | u64::from(low & !0x1F);
        (base.is_multiple_of(size) && (base..base + size).contains(&pci)).then(|| pci - base)
    }

    /// The interrupt the GIC sees for `at`, by the bridge swizzle rule.
    fn gic_interrupt(&self, at: Bdf) -> Option<u32> {
        let path = self.path(at)?;
        let mut pin = u32::from(path.last()?.1.cfg[0x3D]);
        if !(1..=4).contains(&pin) {
            return None;
        }
        for (device, _) in path.iter().rev() {
            pin = (pin - 1 + u32::from(*device)) % 4 + 1;
        }
        Some(175 + pin - 1)
    }
}

fn route<'a>(
    list: &'a mut [(u8, u8, Func)],
    bus: u8,
    at: Bdf,
    since_reset: u64,
    conflicts: &mut u32,
) -> Option<&'a mut Func> {
    if at.bus == bus {
        return list
            .iter_mut()
            .find(|(d, f, _)| *d == at.device && *f == at.function)
            .map(|(_, _, f)| f);
    }
    let claims = |f: &Func| {
        let (secondary, subordinate) = f.buses();
        f.is_bridge() && secondary != 0 && (secondary..=subordinate).contains(&at.bus)
    };
    if list.iter().filter(|(_, _, f)| claims(f)).count() > 1 {
        *conflicts += 1;
    }
    let (_, _, bridge) = list.iter_mut().find(|(_, _, f)| claims(f))?;
    if bridge.silent || since_reset < bridge.ready_after_us {
        return None;
    }
    let secondary = bridge.buses().0;
    route(&mut bridge.children, secondary, at, since_reset, conflicts)
}

fn decode(list: &[(u8, u8, Func)], bus: u8, pci: u64, hits: &mut Vec<(Bdf, usize, u64)>) {
    for (device, function, f) in list {
        if f.command() & 2 != 0 {
            for bar in f.bars.iter().filter(|b| !b.io) {
                let offset = 0x10 + 4 * bar.index;
                let mut base = u64::from(f.get(offset, 4) & !0xF);
                if bar.wide {
                    base |= u64::from(f.get(offset + 4, 4)) << 32;
                }
                if pci >= base && pci - base < bar.size {
                    hits.push((Bdf::new(bus, *device, *function), bar.index, pci - base));
                }
            }
        }
        if f.is_bridge() && f.forwards(pci) {
            decode(&f.children, f.buses().0, pci, hits);
        }
    }
}

/// Handle to the model. Clones share it.
#[derive(Clone)]
pub struct Model(Arc<Mutex<State>>);

impl Model {
    fn build(env: &'static MockEnv, link: Vec<(u8, Func)>, qemu: bool) -> Model {
        let mut root = root_port();
        for (function, f) in link {
            root.children.push((0, function, f));
        }
        let mut state = State {
            env,
            registers: BTreeMap::new(),
            root: root.finish(),
            link_delay_us: Some(20_000),
            root_complex: true,
            qemu,
            drop_after: None,
            data_accesses: 0,
            perst_since: 0,
            released_at: None,
            serdes_ready_at: 0,
            violations: Vec::new(),
            notified: Vec::new(),
        };
        if qemu {
            // The emulator's root port is already a bridge.
            state.root.set(0x08, 4, 0x0604_0014);
        } else {
            // Power on: bridge in reset, PERST# asserted.
            state.registers.insert(RGR1, 3);
            state.bridge_reset();
        }
        Model(Arc::new(Mutex::new(state)))
    }

    /// The real board from power on, with these functions at device 0.
    pub fn new(env: &'static MockEnv, link: Vec<(u8, Func)>) -> Model {
        Model::build(env, link, false)
    }

    pub fn with_device(env: &'static MockEnv, device: Func) -> Model {
        Model::new(env, vec![(0, device)])
    }

    pub fn qemu(env: &'static MockEnv, link: Vec<(u8, Func)>) -> Model {
        Model::build(env, link, true)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the boot firmware leaves behind: a running link, other windows,
    /// other bus numbers, decoding on and interrupts unmasked.
    pub fn leave_running(&self) {
        let mut s = self.state();
        s.registers.clear();
        for (offset, value) in [
            (RGR1, 0),
            (HARD_DEBUG, 0x0020_0002),
            (MISC, 0x8830_3000),
            (0x400c, 0xF800_0000),
            (0x4070, 0x3FF0_0000),
            (0x4080, 6),
            (0x4084, 6),
            (0x402c, 0x0000_000F),
            (0x4034, 0x0000_000F),
            (0x403c, 0x0000_000F),
            (0x4044, 0xFFFF_FFFD),
        ] {
            s.registers.insert(offset, value);
        }
        s.released_at = Some(0);
        s.root.set(0x04, 2, 0x0007);
        s.root.set(0x18, 4, 0x0040_0504);
        for (_, _, f) in &mut s.root.children {
            f.set(0x04, 2, 0x0006);
            f.set(0x10, 4, 0xF800_0004);
        }
    }

    pub fn violations(&self) -> Vec<String> {
        self.state().violations.clone()
    }

    pub fn register(&self, offset: usize) -> u32 {
        self.state().reg(offset)
    }

    /// The video processor's side of NOTIFY_XHCI_RESET.
    pub fn notify(&self, at: Bdf) {
        let mut s = self.state();
        s.notified.push(at);
        let ready = s.now() + 300;
        match s.function(at) {
            Some(f) if f.firmware.is_some() => f.firmware_at = Some(ready),
            _ => s.violation(format!("firmware call for {at}, which is no VL805")),
        }
    }

    pub fn route_memory(&self, cpu: u64) -> Option<(Bdf, usize, u64)> {
        self.state().route_memory(cpu)
    }

    pub fn dma_target(&self, at: Bdf, pci: u64) -> Option<u64> {
        self.state().dma_target(at, pci)
    }

    pub fn gic_interrupt(&self, at: Bdf) -> Option<u32> {
        self.state().gic_interrupt(at)
    }

    /// Reads the configuration space of the function at `at` behind the back
    /// of the driver.
    pub fn peek(&self, at: Bdf, offset: usize, width: usize) -> u32 {
        let s = self.state();
        if at.bus == 0 {
            return s.root.peek(offset, width);
        }
        s.path(at)
            .and_then(|p| p.last().map(|(_, f)| f.peek(offset, width)))
            .unwrap_or(u32::MAX)
    }
}

impl Mmio for Model {
    fn read32(&self, offset: usize) -> u32 {
        self.state().access(offset, 4, None)
    }
    fn write32(&self, offset: usize, value: u32) {
        self.state().access(offset, 4, Some(value));
    }
    fn read16(&self, offset: usize) -> u16 {
        self.state().access(offset, 2, None) as u16
    }
    fn write16(&self, offset: usize, value: u16) {
        self.state().access(offset, 2, Some(value.into()));
    }
    fn read8(&self, offset: usize) -> u8 {
        self.state().access(offset, 1, None) as u8
    }
    fn write8(&self, offset: usize, value: u8) {
        self.state().access(offset, 1, Some(value.into()));
    }
}
