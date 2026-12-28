//! A software xHCI controller, written from the specification (revision 1.2b)
//! with its own register and field numbers. It walks the rings and contexts in
//! memory, takes its time like hardware and records everything a driver does
//! that a real controller would not forgive.

use crate::device::{Device, Fault, Kind};
use crate::env::TestEnv;
use fe_hal::Mmio;
use std::sync::{Arc, Mutex, MutexGuard};

pub const WINDOW: usize = 0x1000;
const OP: usize = 0x20;
const PORTS: usize = OP + 0x400;
const RUNTIME: usize = 0x600;
const DOORBELLS: usize = 0x800;
const XCAP: usize = 0xA00;
const SLOTS: usize = 16;

const HALT_US: u64 = 1_000;
const RESET_US: u64 = 2_000;
const PORT_RESET_US: u64 = 50_000;
const WARM_RESET_US: u64 = 100_000;
const TD_US: u64 = 50;

// PORTSC bits, table 5-27.
const CCS: u32 = 1 << 0;
const PED: u32 = 1 << 1;
const PR: u32 = 1 << 4;
const PP: u32 = 1 << 9;
const CSC: u32 = 1 << 17;
const WRC: u32 = 1 << 19;
const PRC: u32 = 1 << 21;
const PLC: u32 = 1 << 22;
const CHANGES: u32 = 0x7F << 17;

#[derive(Clone, Copy)]
pub struct Options {
    pub context64: bool,
    pub scratchpads: u32,
    pub port_power: bool,
    pub legacy: bool,
    pub usb2_ports: u8,
    pub usb3_ports: u8,
    /// Like QEMU: the USB 3 ports have the low numbers.
    pub usb3_first: bool,
    /// After a short packet a second event for the last TRB, as some 1.0
    /// controllers send.
    pub double_events: bool,
    /// The VL805 writes a wrong dequeue cycle state after Stop Endpoint.
    pub bad_cycle_writeback: bool,
}

impl Options {
    /// Like the VL805 of the Pi 4.
    pub fn board() -> Options {
        Options {
            context64: false,
            scratchpads: 31,
            port_power: true,
            legacy: true,
            usb2_ports: 1,
            usb3_ports: 4,
            usb3_first: false,
            double_events: true,
            bad_cycle_writeback: true,
        }
    }
    /// Like qemu-xhci.
    pub fn emulator() -> Options {
        Options {
            context64: false,
            scratchpads: 0,
            port_power: false,
            legacy: false,
            usb2_ports: 4,
            usb3_ports: 4,
            usb3_first: true,
            double_events: false,
            bad_cycle_writeback: false,
        }
    }
}

struct Port {
    usb3: bool,
    value: u32,
    device: Option<Device>,
    reset_done: Option<(u64, bool)>,
    event_sent: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Endpoint {
    /// 0 disabled, 1 running, 2 halted, 3 stopped, 4 error.
    pub state: u8,
    pub kind: u32,
    pub packet: u32,
    pub burst: u32,
    pub interval: u32,
    dequeue: u64,
    cycle: bool,
    bell: bool,
    ready_at: u64,
    /// Bytes moved of a TD that is under way, with the TRB it stands at.
    moving: Option<(u64, u32)>,
    /// TDs completed since the data toggle was last 0.
    pub toggle: u64,
}

#[derive(Clone, Copy, Default)]
pub struct Slot {
    pub enabled: bool,
    pub state: u8,
    pub port: u8,
    pub route: u32,
    pub words: [u32; 4],
    pub eps: [Endpoint; 32],
    setup: [u8; 8],
    reply: Option<usize>,
}

struct Trb {
    at: u64,
    param: u64,
    status: u32,
    control: u32,
}

impl Trb {
    fn kind(&self) -> u32 {
        (self.control >> 10) & 0x3F
    }
    fn len(&self) -> u32 {
        self.status & 0x1FFFF
    }
}

pub struct Controller {
    env: &'static TestEnv,
    opt: Options,
    cmd: u32,
    sts: u32,
    halt_at: Option<u64>,
    reset_until: Option<u64>,
    pub never_ready: bool,
    crcr: u64,
    crcr_low_written: bool,
    command_at: u64,
    command_cycle: bool,
    command_running: bool,
    command_bell: bool,
    hanging: Option<u64>,
    abort: bool,
    dcbaap: u64,
    config: u32,
    iman: u32,
    imod: u32,
    erstsz: u32,
    erstba: u64,
    erdp: u64,
    busy: bool,
    event_base: u64,
    event_size: u32,
    event_at: u32,
    event_cycle: bool,
    legacy: u32,
    legacy_control: u32,
    firmware_lets_go: Option<u64>,
    ports: Vec<Port>,
    pub slots: [Slot; SLOTS + 1],
    /// Interrupts never arrive.
    pub lose_interrupts: bool,
    /// Commands of this TRB type are never finished.
    pub hang_command: Option<u32>,
    /// Command abort does not work either.
    pub abort_broken: bool,
    /// Port resets never finish.
    pub hang_port_reset: bool,
    /// Every command, as TRB type.
    pub commands: Vec<u32>,
    pub dropped_events: u32,
    pub resets: u32,
}

impl Controller {
    pub fn new(env: &'static TestEnv, opt: Options) -> Controller {
        let mut ports = Vec::new();
        for i in 0..opt.usb2_ports + opt.usb3_ports {
            let usb3 = if opt.usb3_first {
                i < opt.usb3_ports
            } else {
                i >= opt.usb2_ports
            };
            ports.push(Port {
                usb3,
                value: if opt.port_power { 0 } else { PP },
                device: None,
                reset_done: None,
                event_sent: false,
            });
        }
        Controller {
            env,
            opt,
            cmd: 0,
            sts: 1,
            halt_at: None,
            reset_until: None,
            never_ready: false,
            crcr: 0,
            crcr_low_written: false,
            command_at: 0,
            command_cycle: false,
            command_running: false,
            command_bell: false,
            hanging: None,
            abort: false,
            dcbaap: 0,
            config: 0,
            iman: 0,
            imod: 4000,
            erstsz: 0,
            erstba: 0,
            erdp: 0,
            busy: false,
            event_base: 0,
            event_size: 0,
            event_at: 0,
            event_cycle: true,
            // Capability ID 1, next 4 words further, owned by the firmware.
            legacy: 0x0001_0401,
            legacy_control: 0x0000_E011,
            firmware_lets_go: None,
            ports,
            slots: [Slot::default(); SLOTS + 1],
            lose_interrupts: false,
            hang_command: None,
            abort_broken: false,
            hang_port_reset: false,
            commands: Vec::new(),
            dropped_events: 0,
            resets: 0,
        }
    }

    fn now(&self) -> u64 {
        self.env.time()
    }

    fn running(&self) -> bool {
        self.sts & 1 == 0
    }

    fn context(&self) -> u64 {
        if self.opt.context64 { 64 } else { 32 }
    }

    // ----- what the tests do -----

    pub fn plug(&mut self, port: u8, device: Device) {
        let p = &mut self.ports[port as usize - 1];
        p.device = Some(device);
        if p.value & PP != 0 {
            connect(p);
        }
        self.port_events();
    }

    pub fn unplug(&mut self, port: u8) -> Option<Device> {
        let p = &mut self.ports[port as usize - 1];
        let device = p.device.take();
        p.value = (p.value & PP) | (p.value & CHANGES) | CSC | (5 << 5);
        p.reset_done = None;
        self.port_events();
        device
    }

    /// Sets the link state change bit.
    pub fn link_changed(&mut self, port: u8) {
        self.ports[port as usize - 1].value |= PLC;
        self.port_events();
    }

    /// A SuperSpeed link that fell into compliance mode.
    pub fn hang_link(&mut self, port: u8) {
        let p = &mut self.ports[port as usize - 1];
        p.value = (p.value & PP) | (10 << 5) | PLC;
        self.port_events();
    }

    pub fn over_current(&mut self, port: u8) {
        let p = &mut self.ports[port as usize - 1];
        p.value = (p.value & CHANGES) | (1 << 20);
        self.port_events();
    }

    pub fn port_powered(&self, port: u8) -> bool {
        self.ports[port as usize - 1].value & PP != 0
    }

    pub fn device(&mut self, port: u8, route: u32) -> &mut Device {
        let mut d = self.ports[port as usize - 1].device.as_mut().unwrap();
        for i in 0..5 {
            let hop = (route >> (4 * i)) & 0xF;
            if hop == 0 {
                break;
            }
            d = d.children.get_mut(&(hop as u8)).unwrap();
        }
        d
    }

    /// Host system error: the controller stops by itself.
    pub fn die(&mut self) {
        self.sts |= 1 << 2 | 1 | 1 << 3;
        self.cmd &= !1;
        self.iman |= 1;
    }

    pub fn halted(&self) -> bool {
        self.sts & 1 != 0
    }

    pub fn line(&self) -> bool {
        !self.lose_interrupts && self.iman & 3 == 3 && self.cmd & 4 != 0
    }

    // ----- time -----

    pub fn step(&mut self) {
        let now = self.now();
        if self.reset_until.is_some_and(|t| now >= t) && !self.never_ready {
            self.reset_until = None;
            self.cmd &= !2;
            self.sts &= !(1 << 11);
        }
        if self.halt_at.is_some_and(|t| now >= t) {
            self.halt_at = None;
            self.sts |= 1;
        }
        if self.firmware_lets_go.is_some_and(|t| now >= t) {
            self.firmware_lets_go = None;
            self.legacy &= !(1 << 16);
        }
        for i in 0..self.ports.len() {
            let p = &mut self.ports[i];
            if let Some((t, warm)) = p.reset_done
                && now >= t
            {
                p.reset_done = None;
                p.value &= !(PR | (0xF << 5));
                if p.device.is_some() {
                    p.value |= CCS | PED | PRC | if warm { WRC } else { 0 };
                    p.value = (p.value & !(0xF << 10)) | (speed_id(p.device.as_ref()) << 10);
                } else {
                    p.value |= PRC | if warm { WRC } else { 0 } | (5 << 5);
                }
            }
        }
        self.port_events();
        if !self.running() || self.halt_at.is_some() {
            return;
        }
        self.run_commands();
        for slot in 1..=SLOTS {
            for dci in 1..32 {
                let e = &self.slots[slot].eps[dci];
                if self.slots[slot].enabled && e.state == 1 && e.bell && now >= e.ready_at {
                    self.run_endpoint(slot, dci);
                }
            }
        }
    }

    /// Port Status Change Events come on the rising edge of "any change bit", 4.19.2.
    fn port_events(&mut self) {
        for i in 0..self.ports.len() {
            let changed = self.ports[i].value & CHANGES != 0;
            if changed && !self.ports[i].event_sent && self.running() {
                self.post(34, ((i + 1) as u64) << 24, 1 << 24, 0);
                self.sts |= 1 << 4;
            }
            self.ports[i].event_sent = changed;
        }
    }

    fn post(&mut self, kind: u32, param: u64, status: u32, extra: u32) {
        if self.event_size == 0 {
            return;
        }
        let next = (self.event_at + 1) % self.event_size;
        let read = ((self.erdp & !0xF).wrapping_sub(self.event_base) / 16) as u32;
        if next == read {
            self.dropped_events += 1;
            return;
        }
        let at = self.event_base + 16 * self.event_at as u64;
        self.env.write(at, &param.to_le_bytes(), "event");
        self.env.write32(at + 8, status, "event");
        let control = (kind << 10) | extra | self.event_cycle as u32;
        self.env.write32(at + 12, control, "event");
        self.event_at = next;
        if next == 0 {
            self.event_cycle = !self.event_cycle;
        }
        if !self.busy {
            self.busy = true;
            self.iman |= 1;
            self.sts |= 1 << 3;
        }
    }

    // ----- commands -----

    fn trb(&self, at: u64, what: &str) -> Trb {
        let mut b = [0; 16];
        self.env.read(at, &mut b, what);
        Trb {
            at,
            param: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            status: u32::from_le_bytes(b[8..12].try_into().unwrap()),
            control: u32::from_le_bytes(b[12..16].try_into().unwrap()),
        }
    }

    fn complete(&mut self, at: u64, code: u32, slot: u32) {
        self.post(33, at, code << 24, slot << 24);
    }

    fn run_commands(&mut self) {
        if self.abort && self.command_running && !self.abort_broken {
            self.abort = false;
            if let Some(at) = self.hanging.take() {
                self.complete(at, 25, 0);
                self.command_at = at + 16;
            }
            self.command_running = false;
            self.command_bell = false;
            self.complete(self.command_at, 24, 0);
            return;
        }
        if !self.command_bell || self.hanging.is_some() {
            return;
        }
        self.command_running = true;
        for _ in 0..600 {
            let t = self.trb(self.command_at, "command ring");
            if (t.control & 1 != 0) != self.command_cycle {
                self.command_bell = false;
                return;
            }
            if t.kind() == 6 {
                self.command_at = t.param & !0xF;
                self.command_cycle ^= t.control & 2 != 0;
                continue;
            }
            self.commands.push(t.kind());
            if self.hang_command == Some(t.kind()) {
                self.hanging = Some(t.at);
                return;
            }
            let (code, slot) = self.command(&t);
            self.complete(t.at, code, slot);
            self.command_at += 16;
        }
    }

    fn command(&mut self, t: &Trb) -> (u32, u32) {
        let slot = (t.control >> 24) as usize;
        let dci = ((t.control >> 16) & 0x1F) as usize;
        if t.kind() == 9 {
            let max = (self.config as usize & 0xFF).min(SLOTS);
            return match (1..=max).find(|s| !self.slots[*s].enabled) {
                Some(s) => {
                    self.slots[s] = Slot {
                        enabled: true,
                        ..Slot::default()
                    };
                    (1, s as u32)
                }
                None => (9, 0),
            };
        }
        if slot == 0 || slot > SLOTS || !self.slots[slot].enabled {
            return (11, slot as u32);
        }
        let code = match t.kind() {
            10 => {
                self.slots[slot] = Slot::default();
                1
            }
            11 => self.address_device(slot, t.param),
            12 => self.configure(slot, t.param),
            13 => self.evaluate(slot, t.param),
            14 => self.reset_endpoint(slot, dci, t.control & (1 << 9) != 0),
            15 => self.stop_endpoint(slot, dci),
            16 => self.set_dequeue(slot, dci, t.param),
            23 => 1,
            _ => 5,
        };
        (code, slot as u32)
    }

    fn output(&self, slot: usize) -> u64 {
        self.env
            .read64(self.dcbaap + 8 * slot as u64, "device context array")
    }

    fn input_words<const N: usize>(&self, input: u64, entry: u64) -> [u32; N] {
        let base = input + entry * self.context();
        std::array::from_fn(|i| self.env.read32(base + 4 * i as u64, "input context"))
    }

    fn write_slot(&mut self, slot: usize) {
        let base = self.output(slot);
        let mut words = self.slots[slot].words;
        words[3] = (slot as u32 + 10) | ((self.slots[slot].state as u32) << 27);
        for (i, w) in words.iter().enumerate() {
            self.env.write32(base + 4 * i as u64, *w, "slot context");
        }
    }

    fn write_endpoint(&mut self, slot: usize, dci: usize) {
        let base = self.output(slot) + dci as u64 * self.context();
        let e = self.slots[slot].eps[dci];
        let cycle = e.cycle ^ (self.opt.bad_cycle_writeback && e.state == 3);
        let words = [
            e.state as u32 | (e.interval << 16),
            (3 << 1) | (e.kind << 3) | (e.burst << 8) | (e.packet << 16),
            e.dequeue as u32 | cycle as u32,
            (e.dequeue >> 32) as u32,
        ];
        for (i, w) in words.iter().enumerate() {
            self.env
                .write32(base + 4 * i as u64, *w, "endpoint context");
        }
    }

    fn read_endpoint(&mut self, input: u64, dci: usize) -> Endpoint {
        let w: [u32; 5] = self.input_words(input, dci as u64 + 1);
        let kind = (w[1] >> 3) & 7;
        let e = Endpoint {
            state: 1,
            kind,
            packet: w[1] >> 16,
            burst: (w[1] >> 8) & 0xFF,
            interval: (w[0] >> 16) & 0xFF,
            dequeue: (w[2] as u64 | ((w[3] as u64) << 32)) & !0xF,
            cycle: w[2] & 1 != 0,
            ..Endpoint::default()
        };
        if (w[1] >> 1) & 3 != 3 {
            self.env.violate(format!("endpoint {dci}: CErr is not 3"));
        }
        if e.dequeue == 0 || e.packet == 0 || w[4] & 0xFFFF == 0 {
            self.env
                .violate(format!("endpoint {dci}: incomplete context {w:x?}"));
        }
        if (kind == 4) != (dci == 1) || (dci > 1 && (kind >= 4) != (dci & 1 == 1)) {
            self.env
                .violate(format!("endpoint {dci}: wrong type {kind}"));
        }
        e
    }

    fn target(&mut self, port: u8, route: u32) -> Option<&mut Device> {
        let p = self.ports.get_mut((port as usize).checked_sub(1)?)?;
        if p.value & (CCS | PED) != CCS | PED {
            return None;
        }
        let mut d = p.device.as_mut()?;
        for i in 0..5 {
            let hop = (route >> (4 * i)) & 0xF;
            if hop == 0 {
                break;
            }
            d = d.children.get_mut(&(hop as u8))?;
        }
        Some(d)
    }

    /// The slot and port of the high speed hub whose translator a slower device
    /// behind it is reached through.
    fn translator_of(&mut self, port: u8, route: u32) -> Option<(usize, u32)> {
        let mut found = None;
        let mut path = 0;
        for i in 0..5 {
            let hop = (route >> (4 * i)) & 0xF;
            if hop == 0 {
                break;
            }
            if self.target(port, path)?.kind == Kind::High {
                let hub = (1..=SLOTS).find(|s| {
                    let s = &self.slots[*s];
                    s.enabled && s.state >= 2 && s.port == port && s.route == path
                })?;
                found = Some((hub, hop));
            }
            path |= hop << (4 * i);
        }
        found
    }

    fn address_device(&mut self, slot: usize, input: u64) -> u32 {
        let [drop, add]: [u32; 2] = self.input_words(input, 0);
        if drop != 0 || add != 3 {
            self.env
                .violate(format!("address device: flags {drop:x} {add:x}"));
            return 5;
        }
        let w: [u32; 4] = self.input_words(input, 1);
        let route = w[0] & 0xFFFFF;
        let port = (w[1] >> 16) as u8;
        let Some(kind) = self.target(port, route).map(|d| d.kind) else {
            return 4;
        };
        let ep = self.read_endpoint(input, 1);
        let want = match kind {
            Kind::Low | Kind::Full => 8,
            Kind::High => 64,
            Kind::Super => 512,
        };
        if w[0] >> 27 != 1 || ep.packet != want {
            self.env.violate(format!(
                "address device: entries {} packet {}",
                w[0] >> 27,
                ep.packet
            ));
            return 17;
        }
        if (w[0] >> 20) & 0xF != speed_number(kind) {
            self.env.violate("address device: wrong speed".into());
        }
        let translator = if matches!(kind, Kind::Low | Kind::Full) {
            self.translator_of(port, route)
        } else {
            None
        };
        let expect = translator.map_or(0, |(hub, p)| hub as u32 | (p << 8));
        if w[2] & 0xFFFF != expect {
            self.env.violate(format!(
                "address device: translator {:x}, wanted {expect:x}",
                w[2] & 0xFFFF
            ));
        }
        let s = &mut self.slots[slot];
        s.state = 2;
        s.port = port;
        s.route = route;
        s.words = w;
        s.eps[1] = ep;
        self.write_slot(slot);
        self.write_endpoint(slot, 1);
        1
    }

    fn configure(&mut self, slot: usize, input: u64) -> u32 {
        if self.slots[slot].state < 2 {
            return 19;
        }
        let [drop, add]: [u32; 2] = self.input_words(input, 0);
        if drop & 3 != 0 || add & 3 != 1 {
            self.env
                .violate(format!("configure: flags {drop:x} {add:x}"));
            return 5;
        }
        for dci in 2..32 {
            let old = self.slots[slot].eps[dci];
            if drop & (1 << dci) != 0 {
                if old.moving.is_some() {
                    self.env
                        .violate(format!("configure: drops busy endpoint {dci}"));
                }
                self.slots[slot].eps[dci] = Endpoint::default();
            } else if add & (1 << dci) != 0 && old.state != 0 {
                self.env
                    .violate(format!("configure: adds enabled endpoint {dci}"));
            }
            if add & (1 << dci) != 0 {
                let e = self.read_endpoint(input, dci);
                self.slots[slot].eps[dci] = e;
            }
        }
        let w: [u32; 4] = self.input_words(input, 1);
        let highest = (1..32)
            .filter(|d| self.slots[slot].eps[*d].state != 0)
            .max()
            .unwrap_or(1);
        if w[0] >> 27 != highest as u32 {
            self.env.violate(format!(
                "configure: context entries {} with highest endpoint {highest}",
                w[0] >> 27
            ));
        }
        self.slots[slot].words = w;
        self.slots[slot].state = 3;
        self.write_slot(slot);
        for dci in 2..32 {
            self.write_endpoint(slot, dci);
        }
        1
    }

    fn evaluate(&mut self, slot: usize, input: u64) -> u32 {
        let [_, add]: [u32; 2] = self.input_words(input, 0);
        if add & 2 != 0 {
            let w: [u32; 5] = self.input_words(input, 2);
            self.slots[slot].eps[1].packet = w[1] >> 16;
            self.write_endpoint(slot, 1);
        }
        1
    }

    fn reset_endpoint(&mut self, slot: usize, dci: usize, preserve: bool) -> u32 {
        if self.slots[slot].eps[dci].state != 2 {
            return 19;
        }
        if preserve && self.slots[slot].words[2] & 0xFF != 0 {
            self.env
                .violate("soft retry behind a translator".to_string());
        }
        let e = &mut self.slots[slot].eps[dci];
        e.state = 3;
        e.bell = false;
        e.moving = None;
        if !preserve {
            e.toggle = 0;
        }
        self.write_endpoint(slot, dci);
        1
    }

    fn stop_endpoint(&mut self, slot: usize, dci: usize) -> u32 {
        let e = self.slots[slot].eps[dci];
        match e.state {
            0 => return 12,
            1 => {}
            _ => return 19,
        }
        if let Some((at, residue)) = e.moving {
            let extra = ((slot as u32) << 24) | ((dci as u32) << 16);
            self.post(32, at, (26 << 24) | residue, extra);
        }
        let e = &mut self.slots[slot].eps[dci];
        e.state = 3;
        e.bell = false;
        e.moving = None;
        self.write_endpoint(slot, dci);
        1
    }

    fn set_dequeue(&mut self, slot: usize, dci: usize, param: u64) -> u32 {
        if !matches!(self.slots[slot].eps[dci].state, 3 | 4) {
            return 19;
        }
        let at = param & !0xF;
        if self.trb(at, "set dequeue").kind() == 6 {
            self.env
                .violate("dequeue pointer on a link TRB".to_string());
        }
        let e = &mut self.slots[slot].eps[dci];
        e.state = 3;
        e.dequeue = at;
        e.cycle = param & 1 != 0;
        e.moving = None;
        self.write_endpoint(slot, dci);
        1
    }

    // ----- transfers -----

    /// The TD at the dequeue pointer and where the next one starts.
    fn fetch(&mut self, slot: usize, dci: usize) -> Option<(Vec<Trb>, u64, bool)> {
        let e = self.slots[slot].eps[dci];
        let (mut at, mut cycle) = (e.dequeue, e.cycle);
        let mut td: Vec<Trb> = Vec::new();
        for _ in 0..600 {
            let t = self.trb(at, "transfer ring");
            // The VL805 reads ahead of what it executes, also past the link.
            let mut ahead = [0; 64];
            self.env.read(at + 16, &mut ahead, "read ahead");
            if (t.control & 1 != 0) != cycle {
                if !td.is_empty() {
                    self.env.violate("part of a TD handed over".to_string());
                }
                return None;
            }
            if t.kind() == 6 {
                if !td.is_empty() && t.control & (1 << 4) == 0 {
                    self.env
                        .violate("link inside a TD without chain".to_string());
                }
                at = t.param & !0xF;
                cycle ^= t.control & 2 != 0;
                continue;
            }
            let chain = t.control & (1 << 4) != 0;
            at += 16;
            td.push(t);
            if !chain {
                return Some((td, at, cycle));
            }
        }
        self.env.violate("endless TD".to_string());
        None
    }

    fn event_for(&mut self, slot: usize, dci: usize, trb: u64, code: u32, residue: u32) {
        let extra = ((slot as u32) << 24) | ((dci as u32) << 16);
        self.post(32, trb, (code << 24) | residue, extra);
    }

    fn halt_endpoint(&mut self, slot: usize, dci: usize, trb: u64, code: u32, residue: u32) {
        self.event_for(slot, dci, trb, code, residue);
        let e = &mut self.slots[slot].eps[dci];
        e.state = 2;
        e.bell = false;
        self.write_endpoint(slot, dci);
    }

    /// Buffers of the data TRBs, checked, and their total length.
    fn check_data(&mut self, td: &[Trb], packet: u32) -> u32 {
        let total: u32 = td.iter().map(Trb::len).sum();
        let packets = total.div_ceil(packet);
        let mut sum = 0;
        for (i, t) in td.iter().enumerate() {
            sum += t.len();
            let want = if i + 1 == td.len() {
                0
            } else {
                (packets - sum / packet).min(31)
            };
            if (t.status >> 17) & 0x1F != want {
                self.env.violate(format!(
                    "TD size {} instead of {want}",
                    (t.status >> 17) & 0x1F
                ));
            }
            if (t.param & 0xFFFF) + t.len() as u64 > 0x10000 {
                self.env
                    .violate(format!("buffer crosses 64 KiB: {:#x}", t.param));
            }
            if i + 1 < td.len() && !t.len().is_multiple_of(packet) {
                self.env
                    .violate("TRB inside a TD with part of a packet".to_string());
            }
        }
        total
    }

    /// Moves `data` into the buffers of an IN TD or reads `len` bytes of an OUT TD.
    fn gather(&mut self, td: &[Trb], len: u32) -> Vec<u8> {
        let mut out = Vec::new();
        for t in td {
            let n = t.len().min(len - out.len() as u32) as usize;
            let mut b = vec![0; n];
            self.env.read(t.param, &mut b, "OUT buffer");
            out.extend_from_slice(&b);
        }
        out
    }

    fn scatter(&mut self, td: &[Trb], data: &[u8]) {
        let mut done = 0;
        for t in td {
            let n = (t.len() as usize).min(data.len() - done);
            self.env.write(t.param, &data[done..done + n], "IN buffer");
            done += n;
        }
    }

    /// The events of a TD that moved `moved` bytes without an error, 4.10.1.
    fn report(&mut self, slot: usize, dci: usize, td: &[Trb], moved: u32, short: bool) {
        let mut left = moved;
        for (i, t) in td.iter().enumerate() {
            let chunk = t.len().min(left);
            left -= chunk;
            let wants = t.control & (1 << 5) != 0;
            if short && chunk < t.len() {
                if wants || t.control & (1 << 2) != 0 {
                    self.event_for(slot, dci, t.at, 13, t.len() - chunk);
                }
                let last = td.last().unwrap();
                if self.opt.double_events && i + 1 < td.len() && last.control & (1 << 5) != 0 {
                    self.event_for(slot, dci, last.at, 13, last.len());
                }
                return;
            }
            if wants {
                self.event_for(slot, dci, t.at, 1, 0);
            }
        }
    }

    fn run_endpoint(&mut self, slot: usize, dci: usize) {
        for _ in 0..64 {
            let e = self.slots[slot].eps[dci];
            if e.state != 1 || !e.bell {
                return;
            }
            let Some((td, next, cycle)) = self.fetch(slot, dci) else {
                self.slots[slot].eps[dci].bell = false;
                return;
            };
            let (port, route) = (self.slots[slot].port, self.slots[slot].route);
            if self.target(port, route).is_none() {
                self.halt_endpoint(slot, dci, td[0].at, 4, td[0].len());
                return;
            }
            let done = if dci == 1 {
                self.run_control(slot, &td)
            } else {
                self.run_data(slot, dci, &td)
            };
            if !done {
                self.slots[slot].eps[dci].ready_at = self.now() + TD_US;
                return;
            }
            let e = &mut self.slots[slot].eps[dci];
            if e.state != 1 {
                return;
            }
            e.dequeue = next;
            e.cycle = cycle;
            e.moving = None;
            e.toggle += 1;
        }
    }

    /// One stage of a control transfer. True when the TD is finished.
    fn run_control(&mut self, slot: usize, td: &[Trb]) -> bool {
        let (port, route) = (self.slots[slot].port, self.slots[slot].route);
        let packet = self.slots[slot].eps[1].packet;
        let first = &td[0];
        let pipe = self.target(port, route).unwrap().pipe(0);
        match pipe.fault {
            Some(Fault::Silent(_)) => {
                self.slots[slot].eps[1].moving = Some((first.at, first.len()));
                return false;
            }
            Some(Fault::Errors(n)) if first.kind() != 2 => {
                pipe.fault = (n > 1).then_some(Fault::Errors(n - 1));
                self.halt_endpoint(slot, 1, first.at, 4, first.len());
                return true;
            }
            _ => {}
        }
        match first.kind() {
            2 => {
                let setup = first.param.to_le_bytes();
                let length = u16::from_le_bytes([setup[6], setup[7]]);
                let trt = (first.control >> 16) & 3;
                let want = match (length, setup[0] & 0x80) {
                    (0, _) => 0,
                    (_, 0) => 2,
                    _ => 3,
                };
                if first.len() != 8 || first.control & (1 << 6) == 0 || trt != want {
                    self.env.violate("bad setup stage".to_string());
                }
                self.slots[slot].setup = setup;
                self.slots[slot].reply = None;
                true
            }
            3 => {
                let setup = self.slots[slot].setup;
                let is_in = first.control & (1 << 16) != 0;
                if is_in != (setup[0] & 0x80 != 0) {
                    self.env.violate("data stage direction".to_string());
                }
                let total = self.check_data(td, packet);
                if total != u16::from_le_bytes([setup[6], setup[7]]) as u32 {
                    self.env.violate("data stage length".to_string());
                }
                let out = if is_in {
                    Vec::new()
                } else {
                    self.gather(td, total)
                };
                let answer = self.target(port, route).unwrap().control(setup, &out);
                match answer {
                    Err(()) => self.halt_endpoint(slot, 1, first.at, 6, first.len()),
                    Ok(data) => {
                        let moved = if is_in {
                            self.scatter(td, &data);
                            data.len() as u32
                        } else {
                            total
                        };
                        self.slots[slot].reply = Some(moved as usize);
                        self.report(slot, 1, td, moved, moved < total);
                    }
                }
                true
            }
            4 => {
                let setup = self.slots[slot].setup;
                let has_data = u16::from_le_bytes([setup[6], setup[7]]) != 0;
                let is_in = first.control & (1 << 16) != 0;
                if is_in != !(has_data && setup[0] & 0x80 != 0) {
                    self.env.violate("status stage direction".to_string());
                }
                if !has_data
                    && self
                        .target(port, route)
                        .unwrap()
                        .control(setup, &[])
                        .is_err()
                {
                    self.halt_endpoint(slot, 1, first.at, 6, 0);
                } else {
                    self.report(slot, 1, td, 0, false);
                }
                true
            }
            k => {
                self.env
                    .violate(format!("TRB type {k} on the control ring"));
                true
            }
        }
    }

    /// A bulk or interrupt TD. False while the device answers "not yet".
    fn run_data(&mut self, slot: usize, dci: usize, td: &[Trb]) -> bool {
        let (port, route) = (self.slots[slot].port, self.slots[slot].route);
        let e = self.slots[slot].eps[dci];
        let is_in = dci & 1 == 1;
        let address = (dci as u8 / 2) | if is_in { 0x80 } else { 0 };
        if td.iter().any(|t| t.kind() != 1) {
            self.env
                .violate("data TD of other than Normal TRBs".to_string());
        }
        let total = self.check_data(td, e.packet);
        let (at, len) = (td[0].at, td[0].len());
        let pipe = self.target(port, route).unwrap().pipe(address);
        if pipe.halted {
            self.halt_endpoint(slot, dci, at, 6, len);
            return true;
        }
        match pipe.fault {
            Some(Fault::Stall) => {
                pipe.fault = None;
                pipe.halted = true;
                self.halt_endpoint(slot, dci, at, 6, len);
                return true;
            }
            Some(Fault::Babble) => {
                pipe.fault = None;
                self.halt_endpoint(slot, dci, at, 3, len);
                return true;
            }
            Some(Fault::Errors(n)) => {
                pipe.fault = (n > 1).then_some(Fault::Errors(n - 1));
                self.halt_endpoint(slot, dci, at, 4, len);
                return true;
            }
            Some(Fault::Silent(k)) => {
                if e.moving.is_none() {
                    let k = (k as u32).min(total);
                    if is_in {
                        let data: Vec<u8> = pipe.input.pop_front().unwrap_or_default();
                        let n = data.len().min(k as usize);
                        self.scatter(td, &data[..n]);
                    } else {
                        let data = self.gather(td, k);
                        self.target(port, route)
                            .unwrap()
                            .pipe(address)
                            .output
                            .extend(data);
                    }
                    let mut before = 0;
                    for t in td {
                        if k < before + t.len() || t.at == td[td.len() - 1].at {
                            self.slots[slot].eps[dci].moving =
                                Some((t.at, before + t.len() - k.min(before + t.len())));
                            break;
                        }
                        before += t.len();
                    }
                }
                return false;
            }
            None => {}
        }
        if is_in {
            let Some(mut data) = pipe.input.pop_front() else {
                return false;
            };
            let mut short = false;
            if data.len() as u32 > total {
                if !total.is_multiple_of(e.packet) {
                    self.halt_endpoint(slot, dci, at, 3, len);
                    return true;
                }
                let rest = data.split_off(total as usize);
                pipe.input.push_front(rest);
            } else {
                short = (data.len() as u32) < total;
            }
            self.scatter(td, &data);
            self.report(slot, dci, td, data.len() as u32, short);
        } else {
            let data = self.gather(td, total);
            self.target(port, route)
                .unwrap()
                .pipe(address)
                .output
                .extend(data);
            self.report(slot, dci, td, total, false);
        }
        true
    }

    // ----- registers -----

    fn read(&mut self, offset: usize) -> u32 {
        let ports = self.ports.len() as u32;
        match offset {
            0x00 => OP as u32 | (0x0100 << 16),
            0x04 => SLOTS as u32 | (1 << 8) | (ports << 24),
            0x08 => {
                let n = self.opt.scratchpads;
                ((n & 0x1F) << 27) | (((n >> 5) & 0x1F) << 21)
            }
            0x10 => {
                let first = if self.opt.legacy { XCAP } else { XCAP + 0x10 };
                1 | ((self.opt.context64 as u32) << 2)
                    | ((self.opt.port_power as u32) << 3)
                    | ((first as u32 / 4) << 16)
            }
            0x14 => DOORBELLS as u32,
            0x18 => RUNTIME as u32,
            o if o == OP => self.cmd,
            o if o == OP + 0x04 => self.sts,
            o if o == OP + 0x08 => 1,
            o if o == OP + 0x18 => (self.command_running as u32) << 3,
            o if o == OP + 0x38 => self.config,
            o if o >= PORTS && o < PORTS + 16 * self.ports.len() => {
                if (o - PORTS) % 16 == 0 {
                    self.ports[(o - PORTS) / 16].value
                } else {
                    0
                }
            }
            o if o == RUNTIME => ((self.now() / 125) & 0x3FFF) as u32,
            o if o == RUNTIME + 0x20 => self.iman,
            o if o == RUNTIME + 0x24 => self.imod,
            o if o == XCAP => self.legacy,
            o if o == XCAP + 0x04 => self.legacy_control,
            o if (XCAP + 0x10..XCAP + 0x30).contains(&o) => {
                let second = o >= XCAP + 0x20;
                // USB 3 is the second entry, or the first for the emulator.
                let usb3 = second != self.opt.usb3_first;
                let first_port = match (usb3, self.opt.usb3_first) {
                    (true, true) | (false, false) => 1,
                    (true, false) => 1 + self.opt.usb2_ports as u32,
                    (false, true) => 1 + self.opt.usb3_ports as u32,
                };
                let count = if usb3 {
                    self.opt.usb3_ports
                } else {
                    self.opt.usb2_ports
                } as u32;
                match o & 0xF {
                    0 => 2 | if second { 0 } else { 4 << 8 } | if usb3 { 3 << 24 } else { 2 << 24 },
                    4 => u32::from_le_bytes(*b"USB "),
                    8 => first_port | (count << 8),
                    _ => 0,
                }
            }
            _ => 0,
        }
    }

    fn write(&mut self, offset: usize, v: u32) {
        let now = self.now();
        let not_ready = self.sts & (1 << 11) != 0;
        if not_ready && (OP..XCAP).contains(&offset) && offset != OP + 0x04 {
            self.env
                .violate(format!("write to {offset:#x} while not ready"));
            return;
        }
        match offset {
            o if o == OP => {
                if v & 2 != 0 {
                    if !self.halted() {
                        self.env.violate("reset while running".to_string());
                    }
                    self.reset(now);
                    return;
                }
                let was = self.cmd;
                self.cmd = v;
                if was & 1 == 0 && v & 1 != 0 {
                    self.sts &= !1;
                    self.halt_at = None;
                } else if was & 1 != 0 && v & 1 == 0 {
                    self.halt_at = Some(now + HALT_US);
                }
            }
            o if o == OP + 0x04 => self.sts &= !(v & 0x41C),
            o if o == OP + 0x18 => {
                if self.command_running {
                    self.abort |= v & 6 != 0;
                } else {
                    self.crcr = v as u64;
                    self.crcr_low_written = true;
                }
            }
            o if o == OP + 0x1C => {
                if !self.command_running && std::mem::take(&mut self.crcr_low_written) {
                    self.crcr = (self.crcr & 0xFFFF_FFFF) | ((v as u64) << 32);
                    self.command_at = self.crcr & !0x3F;
                    self.command_cycle = self.crcr & 1 != 0;
                }
            }
            o if o == OP + 0x30 => self.dcbaap = (self.dcbaap & !0xFFFF_FFFF) | v as u64,
            o if o == OP + 0x34 => self.dcbaap = (self.dcbaap & 0xFFFF_FFFF) | ((v as u64) << 32),
            o if o == OP + 0x38 => self.config = v,
            o if o >= PORTS && o < PORTS + 16 * self.ports.len() => {
                if (o - PORTS) % 16 == 0 {
                    self.write_port((o - PORTS) / 16, v);
                }
            }
            o if o == RUNTIME + 0x20 => {
                let pending = self.iman & 1 & !v;
                self.iman = (v & 2) | pending;
            }
            o if o == RUNTIME + 0x24 => self.imod = v,
            o if o == RUNTIME + 0x28 => self.erstsz = v,
            o if o == RUNTIME + 0x30 => self.erstba = (self.erstba & !0xFFFF_FFFF) | v as u64,
            o if o == RUNTIME + 0x34 => {
                self.erstba = (self.erstba & 0xFFFF_FFFF) | ((v as u64) << 32);
                if self.erstsz != 1 {
                    self.env.violate("event ring table size".to_string());
                }
                self.event_base = self.env.read64(self.erstba, "segment table");
                self.event_size = self.env.read32(self.erstba + 8, "segment table") & 0xFFFF;
                if !(16..=4096).contains(&self.event_size) {
                    self.env.violate("event ring segment size".to_string());
                    self.event_size = 16;
                }
                self.event_at = 0;
                self.event_cycle = true;
            }
            o if o == RUNTIME + 0x38 => {
                self.erdp = (self.erdp & !0xFFFF_FFFF) | (v & !8) as u64;
                if v & 8 != 0 {
                    self.busy = false;
                    let read = ((self.erdp & !0xF).wrapping_sub(self.event_base) / 16) as u32;
                    if self.event_size != 0 && read != self.event_at {
                        self.busy = true;
                        self.iman |= 1;
                        self.sts |= 1 << 3;
                    }
                }
            }
            o if o == RUNTIME + 0x3C => self.erdp = (self.erdp & 0xFFFF_FFFF) | ((v as u64) << 32),
            o if (DOORBELLS..DOORBELLS + 4 * (SLOTS + 1)).contains(&o) => {
                let slot = (o - DOORBELLS) / 4;
                if !self.running() {
                    return;
                }
                if slot == 0 {
                    self.command_bell = true;
                } else if self.slots[slot].enabled {
                    let dci = (v & 0xFF) as usize & 31;
                    let e = &mut self.slots[slot].eps[dci];
                    if e.state == 1 || e.state == 3 {
                        e.state = 1;
                        e.bell = true;
                        e.ready_at = now + TD_US;
                        // The output context may lag behind, 4.8.3: not written.
                    }
                }
            }
            o if o == XCAP => {
                // The firmware gives up the controller a little later.
                if v & (1 << 24) != 0 && self.legacy & (1 << 16) != 0 {
                    self.firmware_lets_go = Some(now + 20_000);
                }
                self.legacy = (self.legacy & (1 << 16)) | (v & !(1 << 16));
            }
            o if o == XCAP + 0x04 => self.legacy_control = v & 0xE011,
            _ => self
                .env
                .violate(format!("write to unknown register {offset:#x}")),
        }
    }

    fn write_port(&mut self, i: usize, v: u32) {
        let now = self.now();
        let power_switch = self.opt.port_power;
        let hang = self.hang_port_reset;
        let p = &mut self.ports[i];
        p.value &= !(v & CHANGES);
        if power_switch {
            if v & PP == 0 && p.value & PP != 0 {
                p.value &= CHANGES;
            } else if v & PP != 0 && p.value & PP == 0 {
                p.value |= PP;
                if p.device.is_some() {
                    connect(p);
                }
            }
        }
        if v & PED != 0 && p.value & PED != 0 {
            p.value &= !PED;
            self.env
                .violate(format!("port {} disabled by writing PED", i + 1));
        }
        let p = &mut self.ports[i];
        let warm = v & (1 << 31) != 0;
        if (v & PR != 0 || (warm && p.usb3)) && p.value & PP != 0 {
            p.value = (p.value | PR) & !PED;
            p.reset_done =
                (!hang).then_some((now + if warm { WARM_RESET_US } else { PORT_RESET_US }, warm));
        }
        self.port_events();
    }

    /// Host Controller Reset.
    fn reset(&mut self, now: u64) {
        self.resets += 1;
        self.cmd = 2;
        self.sts = 1 | (1 << 11);
        self.reset_until = Some(now + RESET_US);
        self.halt_at = None;
        self.crcr = 0;
        self.crcr_low_written = false;
        self.command_running = false;
        self.command_bell = false;
        self.hanging = None;
        self.abort = false;
        self.dcbaap = 0;
        self.config = 0;
        self.iman = 0;
        self.erstsz = 0;
        self.erstba = 0;
        self.erdp = 0;
        self.busy = false;
        self.event_size = 0;
        self.slots = [Slot::default(); SLOTS + 1];
        let switched = self.opt.port_power;
        for p in &mut self.ports {
            p.value = if switched { 0 } else { PP };
            p.reset_done = None;
            if p.device.is_some() && !switched {
                connect(p);
            }
            p.event_sent = p.value & CHANGES != 0;
        }
    }
}

fn speed_number(kind: Kind) -> u32 {
    match kind {
        Kind::Full => 1,
        Kind::Low => 2,
        Kind::High => 3,
        Kind::Super => 4,
    }
}

fn speed_id(device: Option<&Device>) -> u32 {
    device.map_or(0, |d| speed_number(d.kind))
}

fn connect(p: &mut Port) {
    let speed = speed_id(p.device.as_ref());
    p.value = (p.value & (PP | CHANGES)) | CCS | CSC | (speed << 10);
    if p.usb3 {
        // SuperSpeed links train by themselves.
        p.value |= PED;
    } else {
        p.value |= 7 << 5;
    }
}

/// The controller shared between the driver's registers, the clock and the test.
#[derive(Clone)]
pub struct Model(pub Arc<Mutex<Controller>>);

impl Model {
    pub fn lock(&self) -> MutexGuard<'_, Controller> {
        // A failed assertion in one thread must not hide behind poisoned locks.
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Mmio for Model {
    fn read32(&self, offset: usize) -> u32 {
        assert!(offset < WINDOW && offset.is_multiple_of(4));
        let mut c = self.lock();
        c.step();
        c.read(offset)
    }
    fn write32(&self, offset: usize, value: u32) {
        assert!(offset < WINDOW && offset.is_multiple_of(4));
        let mut c = self.lock();
        c.step();
        c.write(offset, value);
        c.step();
    }
}
