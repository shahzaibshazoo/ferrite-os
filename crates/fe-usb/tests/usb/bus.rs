//! A software bus: root ports, hubs and devices that behave like the hardware.
//!
//! It keeps the state a real bus keeps (port status and change bits, data toggles on both
//! sides, halted endpoints, the default address) and notes every breach of a timing rule.

use crate::env::TestEnv;
use fe_hal::Env;
use fe_usb::host::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// How long a freshly plugged contact bounces.
const BOUNCE_US: u64 = 30_000;
const PORT_RESET_US: u64 = 15_000;

/// What a device does with one transfer.
pub enum Answer {
    Data(Vec<u8>),
    Stall,
    /// Transmission error.
    Error,
    /// Never answers.
    Silence,
}

pub trait Function: Send {
    fn speed(&self) -> Speed;
    fn device_descriptor(&self) -> Vec<u8>;
    fn configuration(&self, index: u8) -> Option<Vec<u8>>;
    fn string(&self, _index: u8) -> Option<Vec<u8>> {
        None
    }
    /// Class and interface requests, and anything else the bus does not handle.
    fn control(&mut self, _setup: Setup, _out: &[u8]) -> Answer {
        Answer::Stall
    }
    /// Called for every control request first. `Some` overrides the normal answer.
    fn intercept(&mut self, _setup: Setup) -> Option<Answer> {
        None
    }
    fn bulk_out(&mut self, _endpoint: u8, _data: &[u8]) -> Answer {
        Answer::Stall
    }
    fn bulk_in(&mut self, _endpoint: u8, _max: usize) -> Answer {
        Answer::Stall
    }
    fn interrupt_in(&mut self, _endpoint: u8) -> Option<Answer> {
        None
    }
    fn bus_reset(&mut self) {}
}

#[derive(Default)]
struct HubPort {
    child: Option<usize>,
    plugged_at: u64,
    powered: bool,
    powered_at: u64,
    reported: bool,
    enabled: bool,
    reset_until: Option<u64>,
    change: u16,
    over_current: bool,
}

pub struct HubSpec {
    pub ports: u8,
    pub speed: Speed,
    /// One transaction translator per port.
    pub multi_tt: bool,
    pub power_good_2ms: u8,
    pub vendor: u16,
    pub product: u16,
}

impl HubSpec {
    /// The USB 2.0 hub inside the VL805 of the Raspberry Pi 4.
    pub fn vl805() -> HubSpec {
        HubSpec {
            ports: 4,
            speed: Speed::High,
            multi_tt: false,
            power_good_2ms: 50,
            vendor: 0x2109,
            product: 0x3431,
        }
    }
    /// The hub QEMU emulates: full speed, 8 ports, 2 ms to power good.
    pub fn qemu() -> HubSpec {
        HubSpec {
            ports: 8,
            speed: Speed::Full,
            multi_tt: false,
            power_good_2ms: 1,
            vendor: 0x0409,
            product: 0x55AA,
        }
    }
}

struct HubState {
    spec: HubSpec,
    ports: Vec<HubPort>,
    hub_change: u16,
    depth: Option<u16>,
    tt_resets: u32,
    last_report: u64,
    status_broken: bool,
    /// Over current of the hub as a whole.
    over_current: bool,
}

enum Kind {
    Function(Box<dyn Function>),
    Hub(HubState),
}

struct Node {
    kind: Kind,
    /// Set once a reset of its port has finished, cleared by an address.
    default_since: Option<u64>,
    addressed: bool,
    configuration: u8,
    alternate: u8,
    halted: BTreeSet<u8>,
    toggle: BTreeSet<u8>,
}

#[derive(Default)]
struct RootPort {
    node: Option<usize>,
    plugged_at: u64,
    reported: bool,
    enabled: bool,
    changed: bool,
    over_current: bool,
}

struct Slot {
    node: usize,
    attached_at: u64,
    packet_set: bool,
    endpoints: Vec<EndpointConfig>,
    hub: Option<HubInfo>,
    place: Topology,
    halted: BTreeSet<u8>,
    toggle: BTreeSet<u8>,
    interrupts: BTreeMap<u8, usize>,
}

/// Where a test plugs something in.
#[derive(Clone, Copy, Debug)]
pub enum At {
    Root(u8),
    Hub(usize, u8),
}

#[derive(Default)]
struct State {
    nodes: Vec<Option<Node>>,
    roots: Vec<RootPort>,
    slots: BTreeMap<DeviceId, Slot>,
    violations: Vec<String>,
    attaches: usize,
    looked: u64,
}

pub struct Bus {
    env: &'static TestEnv,
    state: Mutex<State>,
}

impl State {
    fn violate(&mut self, what: impl Into<String>) {
        self.violations.push(what.into());
    }

    fn alive(&self, node: usize) -> bool {
        self.nodes[node].is_some()
    }

    fn hub(&mut self, node: usize) -> Option<&mut HubState> {
        match &mut self.nodes.get_mut(node)?.as_mut()?.kind {
            Kind::Hub(h) => Some(h),
            Kind::Function(_) => None,
        }
    }

    fn speed(&self, node: usize) -> Speed {
        match &self.nodes[node].as_ref().unwrap().kind {
            Kind::Hub(h) => h.spec.speed,
            Kind::Function(f) => f.speed(),
        }
    }

    /// What the reset of a port does to the device behind it.
    fn bus_reset(&mut self, node: usize, now: u64) {
        let Some(n) = self.nodes[node].as_mut() else {
            return;
        };
        n.default_since = Some(now);
        n.addressed = false;
        n.configuration = 0;
        n.alternate = 0;
        n.halted.clear();
        n.toggle.clear();
        let mut below = Vec::new();
        match &mut n.kind {
            Kind::Function(f) => f.bus_reset(),
            Kind::Hub(h) => {
                h.depth = None;
                h.hub_change = 0;
                for p in &mut h.ports {
                    p.powered = false;
                    p.enabled = false;
                    p.reported = false;
                    p.change = 0;
                    p.reset_until = None;
                    below.extend(p.child);
                }
            }
        }
        for child in below {
            if let Some(c) = self.nodes[child].as_mut() {
                c.default_since = None;
                c.addressed = false;
            }
        }
    }

    /// Brings port bits up to date with the time.
    fn tick(&mut self, now: u64) {
        let contact = |child: Option<usize>, since: u64, nodes: &[Option<Node>]| {
            let present = child.is_some_and(|c| nodes[c].is_some());
            present && (now >= since + BOUNCE_US || (now.saturating_sub(since) / 4_000) % 2 == 0)
        };
        // A real port latches the change bit for every bounce of the contact, also
        // between two looks.
        let bounced = |since: u64, looked: u64| looked < since + BOUNCE_US;
        let looked = self.looked;
        self.looked = now;
        for i in 0..self.roots.len() {
            if self.roots[i].node.is_some() && bounced(self.roots[i].plugged_at, looked) {
                self.roots[i].changed = true;
            }
            let c = contact(self.roots[i].node, self.roots[i].plugged_at, &self.nodes);
            let r = &mut self.roots[i];
            if c != r.reported {
                r.reported = c;
                r.changed = true;
                r.enabled = false;
            }
        }
        for n in 0..self.nodes.len() {
            let Some(Node {
                kind: Kind::Hub(h), ..
            }) = self.nodes[n].as_ref()
            else {
                continue;
            };
            let good = h.spec.power_good_2ms as u64 * 2000;
            let states: Vec<bool> = h
                .ports
                .iter()
                .map(|p| {
                    p.powered
                        && now >= p.powered_at + good
                        && contact(p.child, p.plugged_at.max(p.powered_at), &self.nodes)
                })
                .collect();
            let mut reset = Vec::new();
            let h = self.hub(n).unwrap();
            for (p, connected) in h.ports.iter_mut().zip(states) {
                if p.powered && p.child.is_some() && bounced(p.plugged_at.max(p.powered_at), looked)
                {
                    p.change |= 1;
                }
                if connected != p.reported {
                    p.reported = connected;
                    p.change |= 1;
                    if !connected {
                        p.enabled = false;
                        p.reset_until = None;
                    }
                }
                if p.reset_until.is_some_and(|t| now >= t) {
                    p.reset_until = None;
                    p.enabled = true;
                    p.change |= 0x10;
                    reset.extend(p.child);
                }
            }
            for child in reset {
                self.bus_reset(child, now);
            }
        }
    }

    fn node_at(&self, place: Topology) -> Option<(usize, Vec<(usize, u8)>)> {
        let mut node = self
            .roots
            .get((place.root_port as usize).checked_sub(1)?)?
            .node?;
        let mut path = Vec::new();
        let mut route = place.route;
        while route != 0 {
            let port = (route & 0xF) as u8;
            route >>= 4;
            let Some(Node {
                kind: Kind::Hub(h), ..
            }) = self.nodes[node].as_ref()
            else {
                return None;
            };
            let p = h.ports.get((port as usize).checked_sub(1)?)?;
            path.push((node, port));
            node = p.child?;
        }
        self.alive(node).then_some((node, path))
    }

    fn slot_of(&self, node: usize) -> Option<DeviceId> {
        self.slots.iter().find(|s| s.1.node == node).map(|s| *s.0)
    }

    fn enabled_at(&self, at: (usize, u8)) -> bool {
        match self.nodes[at.0].as_ref() {
            Some(Node {
                kind: Kind::Hub(h), ..
            }) => h.ports[at.1 as usize - 1].enabled,
            _ => false,
        }
    }
}

impl Bus {
    pub fn new(env: &'static TestEnv, root_ports: u8) -> Arc<Bus> {
        let s = State {
            roots: (0..root_ports).map(|_| RootPort::default()).collect(),
            ..State::default()
        };
        Arc::new(Bus {
            env,
            state: Mutex::new(s),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        let mut s = self.state.lock().unwrap();
        s.tick(self.env.now_us());
        s
    }

    fn add(&self, at: At, kind: Kind) -> usize {
        let now = self.env.now_us();
        let mut s = self.lock();
        let node = s.nodes.len();
        s.nodes.push(Some(Node {
            kind,
            default_since: None,
            addressed: false,
            configuration: 0,
            alternate: 0,
            halted: BTreeSet::new(),
            toggle: BTreeSet::new(),
        }));
        match at {
            At::Root(p) => {
                let r = &mut s.roots[p as usize - 1];
                assert!(r.node.is_none(), "port in use");
                r.node = Some(node);
                r.plugged_at = now;
            }
            At::Hub(h, p) => {
                let port = &mut s.hub(h).expect("not a hub").ports[p as usize - 1];
                assert!(port.child.is_none(), "port in use");
                port.child = Some(node);
                port.plugged_at = now;
            }
        }
        node
    }

    pub fn plug(&self, at: At, f: impl Function + 'static) -> usize {
        self.add(at, Kind::Function(Box::new(f)))
    }

    pub fn plug_hub(&self, at: At, spec: HubSpec) -> usize {
        let ports = (0..spec.ports).map(|_| HubPort::default()).collect();
        self.add(
            at,
            Kind::Hub(HubState {
                spec,
                ports,
                hub_change: 0,
                depth: None,
                tt_resets: 0,
                last_report: 0,
                status_broken: false,
                over_current: false,
            }),
        )
    }

    /// Pulls a device out, with everything behind it.
    pub fn unplug(&self, at: At) {
        let mut s = self.lock();
        let node = match at {
            At::Root(p) => s.roots[p as usize - 1].node.take(),
            At::Hub(h, p) => s.hub(h).and_then(|h| h.ports[p as usize - 1].child.take()),
        };
        if let Some(n) = node {
            Self::drop_node(&mut s, n);
        }
    }

    fn drop_node(s: &mut State, node: usize) {
        let Some(n) = s.nodes[node].take() else {
            return;
        };
        if let Kind::Hub(h) = n.kind {
            for p in h.ports {
                if let Some(c) = p.child {
                    Self::drop_node(s, c);
                }
            }
        }
    }

    /// Over current of the whole hub starts or ends. The hub cuts power when it starts.
    pub fn hub_over_current(&self, hub: usize, active: bool) {
        let mut s = self.lock();
        let h = s.hub(hub).expect("not a hub");
        h.over_current = active;
        h.hub_change |= 2;
        if active {
            for p in &mut h.ports {
                p.powered = false;
                p.enabled = false;
            }
        }
    }

    /// The status change endpoint of a hub fails from now on.
    pub fn break_hub_status(&self, hub: usize) {
        self.lock().hub(hub).expect("not a hub").status_broken = true;
    }

    pub fn over_current(&self, at: At, on: bool) {
        let mut s = self.lock();
        match at {
            At::Root(p) => {
                let r = &mut s.roots[p as usize - 1];
                r.over_current = on;
                r.changed = true;
            }
            At::Hub(h, p) => {
                let port = &mut s.hub(h).unwrap().ports[p as usize - 1];
                port.over_current = on;
                port.change |= 8;
                if on {
                    port.powered = false;
                    port.enabled = false;
                }
            }
        }
    }

    pub fn violations(&self) -> Vec<String> {
        self.lock().violations.clone()
    }
    pub fn slots_in_use(&self) -> usize {
        self.lock().slots.len()
    }
    pub fn attaches(&self) -> usize {
        self.lock().attaches
    }
    pub fn tt_resets(&self, hub: usize) -> u32 {
        self.lock().hub(hub).map_or(0, |h| h.tt_resets)
    }
    pub fn hub_depth(&self, hub: usize) -> Option<u16> {
        self.lock().hub(hub).and_then(|h| h.depth)
    }
    /// The controller information the stack gave for the device in a node.
    pub fn hub_info(&self, node: usize) -> Option<HubInfo> {
        let s = self.lock();
        s.slot_of(node).and_then(|d| s.slots[&d].hub)
    }
    pub fn place(&self, node: usize) -> Option<Topology> {
        let s = self.lock();
        s.slot_of(node).map(|d| s.slots[&d].place)
    }

    fn hub_descriptor(h: &HubState) -> Vec<u8> {
        let characteristics: u16 = 0x00E0;
        let [lo, hi] = characteristics.to_le_bytes();
        if h.spec.speed >= Speed::Super {
            vec![
                12,
                0x2A,
                h.spec.ports,
                lo,
                hi,
                h.spec.power_good_2ms,
                100,
                0,
                0,
                0,
                0,
                0,
            ]
        } else {
            vec![
                9,
                0x29,
                h.spec.ports,
                lo,
                hi,
                h.spec.power_good_2ms,
                100,
                0,
                0xFF,
            ]
        }
    }

    fn hub_config(h: &HubState) -> Vec<u8> {
        let mps = (h.spec.ports as usize + 8) / 8;
        let mut body = vec![];
        let protocol = if h.spec.multi_tt { 1 } else { 0 };
        body.extend([9, 4, 0, 0, 1, 9, 0, protocol, 0]);
        body.extend([7, 5, 0x81, 3, mps as u8, 0, 12]);
        if h.spec.multi_tt {
            body.extend([9, 4, 0, 1, 1, 9, 0, 2, 0]);
            body.extend([7, 5, 0x81, 3, mps as u8, 0, 12]);
        }
        let total = (9 + body.len()) as u16;
        let mut c = vec![9, 2, total as u8, (total >> 8) as u8, 1, 1, 0, 0xE0, 50];
        c.extend(body);
        c
    }

    fn hub_device(h: &HubState) -> Vec<u8> {
        let ss = h.spec.speed >= Speed::Super;
        let protocol = match h.spec.speed {
            Speed::High if h.spec.multi_tt => 2,
            Speed::High => 1,
            Speed::Super | Speed::SuperPlus => 3,
            _ => 0,
        };
        let v = h.spec.vendor.to_le_bytes();
        let p = h.spec.product.to_le_bytes();
        let mps = if ss {
            9
        } else if h.spec.speed == Speed::High {
            64
        } else {
            8
        };
        vec![
            18,
            1,
            0x10,
            if ss { 3 } else { 2 },
            9,
            0,
            protocol,
            mps,
            v[0],
            v[1],
            p[0],
            p[1],
            0,
            1,
            0,
            0,
            0,
            1,
        ]
    }

    fn hub_request(s: &mut State, node: usize, setup: Setup, now: u64) -> Answer {
        let Some(n) = s.nodes[node].as_mut() else {
            return Answer::Error;
        };
        if n.configuration == 0 {
            s.violate("hub class request before SET_CONFIGURATION");
            return Answer::Stall;
        }
        let Some(h) = s.hub(node) else {
            return Answer::Stall;
        };
        let ss = h.spec.speed >= Speed::Super;
        let port = (setup.index as usize).wrapping_sub(1);
        let mut breach = None;
        let answer = match (setup.request_type, setup.request) {
            (0xA0, 6) => Answer::Data(Self::hub_descriptor(h)),
            (0xA0, 0) => Answer::Data(vec![u8::from(h.over_current) * 2, 0, h.hub_change as u8, 0]),
            (0x20, 1) => {
                h.hub_change &= !(1 << setup.value);
                Answer::Data(vec![])
            }
            (0x20, 12) if ss => {
                h.depth = Some(setup.value);
                Answer::Data(vec![])
            }
            (0x23, 9) => {
                h.tt_resets += 1;
                Answer::Data(vec![])
            }
            (0xA3, 0) if port < h.ports.len() => {
                let p = &h.ports[port];
                let child = p.child.filter(|_| p.reported);
                let mut status = 0u16;
                if p.reported {
                    status |= 1;
                }
                if p.enabled {
                    status |= 2;
                }
                if p.over_current {
                    status |= 8;
                }
                if p.reset_until.is_some() {
                    status |= 0x10;
                }
                if p.powered {
                    status |= if ss { 0x200 } else { 0x100 };
                }
                if ss {
                    // Link state U0 when enabled, Rx.Detect without a device.
                    status |= if p.enabled {
                        0
                    } else if p.reported {
                        7 << 5
                    } else {
                        5 << 5
                    };
                }
                let change = p.change;
                if !ss && let Some(c) = child {
                    match s.speed(c) {
                        Speed::Low => status |= 0x200,
                        Speed::High => status |= 0x400,
                        _ => {}
                    }
                }
                let [a, b] = status.to_le_bytes();
                let [c, d] = change.to_le_bytes();
                Answer::Data(vec![a, b, c, d])
            }
            (0x23, 3) if port < h.ports.len() => {
                if ss && h.depth.is_none() {
                    breach = Some("port feature before SET_HUB_DEPTH");
                }
                let p = &mut h.ports[port];
                match setup.value {
                    8 => {
                        if !p.powered {
                            p.powered = true;
                            p.powered_at = now;
                        }
                    }
                    4 | 28 => {
                        let stable = p.plugged_at.max(p.powered_at) + BOUNCE_US;
                        if now < stable + 100_000 && !p.enabled && p.reported {
                            breach = Some("port reset before the debounce time");
                        }
                        p.enabled = false;
                        p.reset_until = Some(now + PORT_RESET_US);
                    }
                    _ => {}
                }
                Answer::Data(vec![])
            }
            (0x23, 1) if port < h.ports.len() => {
                let p = &mut h.ports[port];
                match setup.value {
                    1 => p.enabled = false,
                    16 => p.change &= !1,
                    17 => p.change &= !2,
                    19 => p.change &= !8,
                    20 => p.change &= !0x10,
                    23 => p.change &= !0x20,
                    25 => p.change &= !0x40,
                    26 => p.change &= !0x80,
                    29 => p.change &= !0x20,
                    _ => {}
                }
                Answer::Data(vec![])
            }
            _ => Answer::Stall,
        };
        if let Some(b) = breach {
            s.violate(b);
        }
        answer
    }

    fn control_answer(s: &mut State, node: usize, setup: Setup, out: &[u8], now: u64) -> Answer {
        let Some(n) = s.nodes[node].as_mut() else {
            return Answer::Error;
        };
        if let Kind::Function(f) = &mut n.kind
            && let Some(a) = f.intercept(setup)
        {
            return a;
        }
        match (setup.request_type, setup.request) {
            (0x80, 6) => {
                let (kind, index) = ((setup.value >> 8) as u8, setup.value as u8);
                let d = match &n.kind {
                    Kind::Function(f) => match kind {
                        1 => Some(f.device_descriptor()),
                        2 => f.configuration(index),
                        3 => f.string(index),
                        _ => None,
                    },
                    Kind::Hub(h) => match kind {
                        1 => Some(Self::hub_device(h)),
                        2 => Some(Self::hub_config(h)),
                        _ => None,
                    },
                };
                d.map_or(Answer::Stall, Answer::Data)
            }
            (0x80, 0) => Answer::Data(vec![0, 0]),
            (0x00, 9) => {
                n.configuration = setup.value as u8;
                n.halted.clear();
                n.toggle.clear();
                Answer::Data(vec![])
            }
            (0x01, 11) => {
                n.alternate = setup.value as u8;
                Answer::Data(vec![])
            }
            (0x02, 1) => {
                n.halted.remove(&(setup.index as u8));
                n.toggle.remove(&(setup.index as u8));
                Answer::Data(vec![])
            }
            (t, _) if t & 0x60 == 0x20 && matches!(n.kind, Kind::Hub(_)) => {
                Self::hub_request(s, node, setup, now)
            }
            _ => match &mut n.kind {
                Kind::Function(f) => f.control(setup, out),
                Kind::Hub(_) => Answer::Stall,
            },
        }
    }

    /// Waits for a transfer that the device never completes.
    fn silence(&self, dev: DeviceId, timeout_us: u64) -> UsbError {
        let end = self.env.now_us() + timeout_us;
        while self.env.now_us() < end {
            if !self.lock().slots.contains_key(&dev) {
                return UsbError::Gone;
            }
            self.env.sleep_us(1_000);
        }
        UsbError::Timeout
    }

    /// The checks every bulk and interrupt transfer has to pass.
    fn endpoint(s: &mut State, dev: DeviceId, endpoint: u8) -> UsbResult<usize> {
        let slot = s.slots.get(&dev).ok_or(UsbError::Gone)?;
        let node = slot.node;
        if !s.alive(node) {
            return Err(UsbError::Io);
        }
        let slot = &s.slots[&dev];
        if !slot.endpoints.iter().any(|e| e.address == endpoint) {
            s.violate(format!("endpoint {endpoint:#x} was not configured"));
            return Err(UsbError::Invalid);
        }
        if s.nodes[node].as_ref().unwrap().configuration == 0 {
            s.violate("transfer before SET_CONFIGURATION");
            return Err(UsbError::Io);
        }
        if s.slots[&dev].halted.contains(&endpoint) {
            return Err(UsbError::Stall);
        }
        let device_halted = s.nodes[node].as_ref().unwrap().halted.contains(&endpoint);
        if device_halted {
            s.slots.get_mut(&dev).unwrap().halted.insert(endpoint);
            return Err(UsbError::Stall);
        }
        let host = s.slots[&dev].toggle.contains(&endpoint);
        let device = s.nodes[node].as_ref().unwrap().toggle.contains(&endpoint);
        if host != device {
            s.violate(format!("data toggle of endpoint {endpoint:#x} out of step"));
            return Err(UsbError::Timeout);
        }
        Ok(node)
    }

    fn done(s: &mut State, dev: DeviceId, node: usize, endpoint: u8) {
        if let Some(slot) = s.slots.get_mut(&dev)
            && !slot.toggle.remove(&endpoint)
        {
            slot.toggle.insert(endpoint);
        }
        if let Some(n) = s.nodes[node].as_mut()
            && !n.toggle.remove(&endpoint)
        {
            n.toggle.insert(endpoint);
        }
    }

    fn stall(s: &mut State, dev: DeviceId, node: usize, endpoint: u8) -> UsbError {
        if let Some(n) = s.nodes[node].as_mut() {
            n.halted.insert(endpoint);
        }
        if let Some(slot) = s.slots.get_mut(&dev) {
            slot.halted.insert(endpoint);
        }
        UsbError::Stall
    }
}

impl HostController for Bus {
    fn port_count(&self) -> u8 {
        self.lock().roots.len() as u8
    }

    fn port_status(&self, port: u8) -> PortStatus {
        let s = self.lock();
        let r = &s.roots[port as usize - 1];
        PortStatus {
            connected: r.reported,
            enabled: r.enabled,
            over_current: r.over_current,
            speed: r.node.filter(|_| r.reported).map(|n| s.speed(n)),
            changed: r.changed,
        }
    }

    fn reset_port(&self, port: u8) -> UsbResult<Speed> {
        {
            let now = self.env.now_us();
            let mut s = self.lock();
            let r = &s.roots[port as usize - 1];
            if !r.reported {
                return Err(UsbError::Gone);
            }
            if !r.enabled && now < r.plugged_at + BOUNCE_US + 100_000 {
                s.violate("root port reset before the debounce time");
            }
        }
        // Reset and recovery, as the controller driver does them.
        self.env.sleep_us(60_000);
        let now = self.env.now_us();
        let mut s = self.lock();
        let r = &s.roots[port as usize - 1];
        let Some(node) = r.node.filter(|_| r.reported) else {
            return Err(UsbError::Gone);
        };
        s.bus_reset(node, now - 10_000);
        let r = &mut s.roots[port as usize - 1];
        r.enabled = true;
        r.changed = true;
        Ok(s.speed(node))
    }

    fn clear_port_changes(&self, port: u8) {
        self.lock().roots[port as usize - 1].changed = false;
    }

    fn attach(&self, place: Topology) -> UsbResult<DeviceId> {
        let now = self.env.now_us();
        let mut s = self.lock();
        let (node, path) = s.node_at(place).ok_or(UsbError::Io)?;
        for &(hub, port) in &path {
            if s.slot_of(hub).is_none() || !s.enabled_at((hub, port)) {
                s.violate("attach behind a port that is not enabled");
                return Err(UsbError::Io);
            }
        }
        match s.nodes[node].as_ref().unwrap().default_since {
            Some(t) if !s.nodes[node].as_ref().unwrap().addressed => {
                if now < t + 10_000 {
                    s.violate("attach before the reset recovery time");
                }
            }
            _ => {
                s.violate("attach without a reset");
                return Err(UsbError::Io);
            }
        }
        // No second device may listen on the default address.
        for other in 0..s.nodes.len() {
            let Some(n) = s.nodes[other].as_ref() else {
                continue;
            };
            if other == node || n.addressed || n.default_since.is_none() {
                continue;
            }
            let enabled = s.nodes.iter().flatten().any(|h| match &h.kind {
                Kind::Hub(h) => h.ports.iter().any(|p| p.child == Some(other) && p.enabled),
                Kind::Function(_) => false,
            });
            if enabled {
                s.violate("two devices at address zero");
            }
        }
        let speed = s.speed(node);
        if place.speed != speed {
            s.violate(format!(
                "speed {:?} given for a {speed:?} device",
                place.speed
            ));
        }
        // The translator is in the nearest high speed hub above a slow device.
        let want = (speed <= Speed::Full)
            .then(|| {
                path.iter()
                    .rev()
                    .find(|(hub, _)| s.speed(*hub) == Speed::High)
            })
            .flatten()
            .map(|&(hub, port)| (s.slot_of(hub).unwrap_or(0), port));
        if place.translator.map(|t| (t.hub, t.port)) != want {
            s.violate(format!(
                "translator {:?} given, {want:?} expected",
                place.translator
            ));
        }
        let id = (1..=255)
            .find(|i| !s.slots.contains_key(i))
            .ok_or(UsbError::NoResources)?;
        s.nodes[node].as_mut().unwrap().addressed = true;
        s.slots.insert(
            id,
            Slot {
                node,
                attached_at: now,
                packet_set: false,
                endpoints: Vec::new(),
                hub: None,
                place,
                halted: BTreeSet::new(),
                toggle: BTreeSet::new(),
                interrupts: BTreeMap::new(),
            },
        );
        s.attaches += 1;
        Ok(id)
    }

    fn set_control_packet_size(&self, dev: DeviceId, bytes: u16) -> UsbResult<()> {
        let mut s = self.lock();
        let slot = s.slots.get_mut(&dev).ok_or(UsbError::Gone)?;
        slot.packet_set = true;
        if !matches!(bytes, 8 | 16 | 32 | 64 | 512) {
            s.violate("impossible control packet size");
        }
        Ok(())
    }

    fn configure(
        &self,
        dev: DeviceId,
        endpoints: &[EndpointConfig],
        hub: Option<HubInfo>,
    ) -> UsbResult<()> {
        let mut s = self.lock();
        let slot = s.slots.get_mut(&dev).ok_or(UsbError::Gone)?;
        slot.endpoints = endpoints.to_vec();
        slot.hub = hub.or(slot.hub);
        slot.halted.clear();
        slot.toggle.clear();
        slot.interrupts.clear();
        Ok(())
    }

    fn detach(&self, dev: DeviceId) {
        let mut s = self.lock();
        if s.slots.remove(&dev).is_none() {
            s.violate("detach of an unknown device");
        }
    }

    fn control(
        &self,
        dev: DeviceId,
        setup: Setup,
        data: ControlData<'_>,
        timeout_us: u64,
    ) -> UsbResult<usize> {
        let now = self.env.now_us();
        let answer = {
            let mut s = self.lock();
            let slot = s.slots.get(&dev).ok_or(UsbError::Gone)?;
            let (node, attached, packet_set) = (slot.node, slot.attached_at, slot.packet_set);
            if now < attached + 2_000 {
                s.violate("request within 2 ms of the address");
            }
            let wanted = match &data {
                ControlData::In(b) => b.len(),
                _ => 0,
            };
            if !packet_set && wanted > 8 {
                s.violate("long request before the packet size was set");
            }
            let out = match &data {
                ControlData::Out(o) => o.to_vec(),
                _ => Vec::new(),
            };
            Self::control_answer(&mut s, node, setup, &out, now)
        };
        match answer {
            Answer::Data(d) => match data {
                ControlData::In(buf) => {
                    let n = d.len().min(buf.len());
                    buf[..n].copy_from_slice(&d[..n]);
                    Ok(n)
                }
                ControlData::Out(o) => Ok(o.len()),
                ControlData::None => Ok(0),
            },
            Answer::Stall => Err(UsbError::Stall),
            Answer::Error => Err(UsbError::Io),
            Answer::Silence => Err(self.silence(dev, timeout_us)),
        }
    }

    fn bulk_in(
        &self,
        dev: DeviceId,
        endpoint: u8,
        buf: &mut [u8],
        timeout_us: u64,
    ) -> UsbResult<usize> {
        {
            let mut s = self.lock();
            let node = Self::endpoint(&mut s, dev, endpoint)?;
            let Some(Kind::Function(f)) = s.nodes[node].as_mut().map(|n| &mut n.kind) else {
                return Err(UsbError::Io);
            };
            match f.bulk_in(endpoint, buf.len()) {
                Answer::Data(d) => {
                    if d.len() > buf.len() {
                        return Err(UsbError::Io);
                    }
                    buf[..d.len()].copy_from_slice(&d);
                    Self::done(&mut s, dev, node, endpoint);
                    return Ok(d.len());
                }
                Answer::Stall => return Err(Self::stall(&mut s, dev, node, endpoint)),
                Answer::Error => return Err(UsbError::Io),
                Answer::Silence => {}
            }
        }
        Err(self.silence(dev, timeout_us))
    }

    fn bulk_out(
        &self,
        dev: DeviceId,
        endpoint: u8,
        data: &[u8],
        timeout_us: u64,
    ) -> UsbResult<usize> {
        {
            let mut s = self.lock();
            let node = Self::endpoint(&mut s, dev, endpoint)?;
            let Some(Kind::Function(f)) = s.nodes[node].as_mut().map(|n| &mut n.kind) else {
                return Err(UsbError::Io);
            };
            match f.bulk_out(endpoint, data) {
                Answer::Data(_) => {
                    Self::done(&mut s, dev, node, endpoint);
                    return Ok(data.len());
                }
                Answer::Stall => return Err(Self::stall(&mut s, dev, node, endpoint)),
                Answer::Error => return Err(UsbError::Io),
                Answer::Silence => {}
            }
        }
        Err(self.silence(dev, timeout_us))
    }

    fn interrupt_start(&self, dev: DeviceId, endpoint: u8, report_len: usize) -> UsbResult<()> {
        let mut s = self.lock();
        let slot = s.slots.get_mut(&dev).ok_or(UsbError::Gone)?;
        slot.interrupts.insert(endpoint, report_len);
        Ok(())
    }

    fn interrupt_read(
        &self,
        dev: DeviceId,
        endpoint: u8,
        buf: &mut [u8],
    ) -> UsbResult<Option<usize>> {
        let now = self.env.now_us();
        let mut s = self.lock();
        let slot = s.slots.get(&dev).ok_or(UsbError::Gone)?;
        let Some(&len) = slot.interrupts.get(&endpoint) else {
            s.violate("read of an interrupt endpoint that was not started");
            return Err(UsbError::Invalid);
        };
        let node = Self::endpoint(&mut s, dev, endpoint)?;
        let report = match &mut s.nodes[node].as_mut().unwrap().kind {
            Kind::Function(f) => f.interrupt_in(endpoint),
            Kind::Hub(h) => {
                let mut bits = u32::from(h.hub_change != 0);
                for (i, p) in h.ports.iter().enumerate() {
                    if p.change != 0 {
                        bits |= 1 << (i + 1);
                    }
                }
                if h.status_broken {
                    Some(Answer::Stall)
                } else if bits != 0 && now >= h.last_report + 8_000 {
                    h.last_report = now;
                    let n = (h.ports.len() + 8) / 8;
                    Some(Answer::Data(bits.to_le_bytes()[..n].to_vec()))
                } else {
                    None
                }
            }
        };
        match report {
            None | Some(Answer::Silence) => Ok(None),
            Some(Answer::Data(d)) => {
                Self::done(&mut s, dev, node, endpoint);
                if d.len() > len {
                    s.violate("report longer than the buffer that was asked for");
                }
                let n = d.len().min(buf.len());
                buf[..n].copy_from_slice(&d[..n]);
                Ok(Some(n))
            }
            Some(Answer::Stall) => Err(Self::stall(&mut s, dev, node, endpoint)),
            Some(Answer::Error) => Err(UsbError::Io),
        }
    }

    fn reset_endpoint(&self, dev: DeviceId, endpoint: u8) -> UsbResult<()> {
        let mut s = self.lock();
        let slot = s.slots.get_mut(&dev).ok_or(UsbError::Gone)?;
        slot.halted.remove(&endpoint);
        slot.toggle.remove(&endpoint);
        Ok(())
    }

    fn wait_event(&self, timeout_us: u64) {
        self.env.sleep_us(timeout_us.min(2_000));
    }
}
