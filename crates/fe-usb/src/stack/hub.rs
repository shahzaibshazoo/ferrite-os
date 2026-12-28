//! The hub class. USB 2.0 chapter 11, USB 3.2 chapter 10.

use super::*;
use crate::desc::{self, Configuration};
use alloc::vec;

// Class requests, USB 2.0 table 11-15 and USB 3.2 table 10-7.
const GET_STATUS: u8 = 0;
const CLEAR_FEATURE: u8 = 1;
const SET_FEATURE: u8 = 3;
const GET_DESCRIPTOR: u8 = 6;
const RESET_TT: u8 = 9;
const SET_HUB_DEPTH: u8 = 12;

const TO_HUB: u8 = 0x20;
const FROM_HUB: u8 = 0xA0;
const TO_PORT: u8 = 0x23;
const FROM_PORT: u8 = 0xA3;

// Port features, USB 2.0 table 11-17 and USB 3.2 table 10-8.
const PORT_ENABLE: u16 = 1;
const PORT_RESET: u16 = 4;
const PORT_POWER: u16 = 8;
const C_PORT_CONNECTION: u16 = 16;
const C_PORT_RESET: u16 = 20;
const C_PORT_LINK_STATE: u16 = 25;
const C_PORT_CONFIG_ERROR: u16 = 26;
const BH_PORT_RESET: u16 = 28;
const C_BH_PORT_RESET: u16 = 29;

const STATUS_CONNECTION: u16 = 1;
const STATUS_ENABLE: u16 = 2;
const STATUS_OVER_CURRENT: u16 = 8;
const STATUS_POWER: u16 = 0x100;
const SS_STATUS_POWER: u16 = 0x200;
const STATUS_LOW_SPEED: u16 = 0x200;
const STATUS_HIGH_SPEED: u16 = 0x400;
const CHANGE_CONNECTION: u16 = 1;
const CHANGE_OVER_CURRENT: u16 = 8;
const CHANGE_RESET: u16 = 0x10;
const CHANGE_BH_RESET: u16 = 0x20;

/// Change bits and the features that clear them.
const CHANGES_USB2: [(u16, u16); 6] = [(1, 16), (2, 17), (4, 18), (8, 19), (0x10, 20), (0x20, 23)];
const CHANGES_USB3: [(u16, u16); 6] = [
    (1, 16),
    (8, 19),
    (0x10, 20),
    (0x20, 29),
    (0x40, 25),
    (0x80, 26),
];

// Link states of a SuperSpeed port, USB 3.2 table 10-11.
const LINK_U0: u16 = 0;
const LINK_INACTIVE: u16 = 6;
const LINK_COMPLIANCE: u16 = 10;

/// Hubs in one chain. The route of a device has room for five.
const MAX_HUB_DEPTH: u8 = 5;
/// The route holds 4 bits per port number.
const MAX_PORTS: u8 = 15;
const RESET_TIMEOUT_US: u64 = 800_000;
/// Ports are read now and then in case a report got lost.
const POLL_US: u64 = 2_000_000;
/// Used when the status endpoint does not work.
const BROKEN_POLL_US: u64 = 250_000;
const DEAF_LIMIT: u8 = 4;
/// Times a hub is set up again before it is given up.
pub(super) const RESTART_LIMIT: u8 = 3;
const DEAF_RETRY_US: u64 = 100_000;

/// What binding a hub leaves for its device entry.
pub(super) struct BoundHub {
    pub hub: Box<Hub>,
    pub endpoints: Vec<EndpointConfig>,
    pub alternate: Option<(u8, u8)>,
}

pub(super) struct Hub {
    superspeed: bool,
    pub ports: Vec<Port>,
    /// 0 for a hub at a root port.
    depth: u8,
    endpoint: u8,
    report_len: usize,
    per_port_translators: bool,
    power_good_us: u64,
    /// Ports are left alone until their power is stable.
    pub ready_at: u64,
    pub poll_at: u64,
    errors: u8,
    broken: bool,
    /// Polls in a row that the hub did not answer.
    deaf: u8,
}

fn link_state(status: u16) -> u16 {
    status >> 5 & 0xF
}

impl<L: RawMutex + Send + Sync + 'static> UsbStack<L> {
    /// Sets a hub up. `Ok(None)` when it is nested too deeply to be used.
    pub(super) fn bind_hub(
        &mut self,
        id: DeviceId,
        loc: Loc,
        speed: Speed,
        device: &DeviceDescriptor,
        config: &Configuration,
    ) -> UsbResult<Option<BoundHub>> {
        let depth = match loc {
            Loc::Root(_) => 0,
            Loc::Hub(slot, _) => self
                .devices
                .get(slot)
                .and_then(|d| d.as_ref()?.hub.as_ref())
                .map_or(MAX_HUB_DEPTH, |h| h.depth + 1),
        };
        if depth >= MAX_HUB_DEPTH {
            self.log(
                Level::Warn,
                format_args!("usb: {}: hubs are nested too deeply", self.path(loc)),
            );
            return Ok(None);
        }
        let superspeed = speed >= Speed::Super;
        let hubs = || {
            config
                .interfaces
                .iter()
                .filter(|i| i.class == desc::CLASS_HUB)
        };
        // Protocol 2 marks the setting with one transaction translator per port.
        let multi =
            hubs().find(|i| speed == Speed::High && device.protocol == 2 && i.protocol == 2);
        let interface = multi
            .or_else(|| hubs().find(|i| i.alternate == 0))
            .ok_or(UsbError::Io)?;
        let endpoint = interface
            .endpoints
            .iter()
            .filter(|e| e.address & 0x80 != 0 && e.attributes & 3 == 3)
            .find_map(|e| desc::endpoint_config(e, speed))
            .ok_or(UsbError::Io)?;
        let mut per_port = multi.is_some();
        let endpoints = vec![endpoint];

        self.host.configure(id, &endpoints, None)?;
        self.command(id, 0x00, 9, config.value as u16, 0)?;

        let kind = if superspeed {
            desc::DT_SS_HUB
        } else {
            desc::DT_HUB
        };
        let mut buf = [0u8; 71];
        let n = self.control_in(
            id,
            FROM_HUB,
            GET_DESCRIPTOR,
            (kind as u16) << 8,
            0,
            &mut buf,
        )?;
        let hub = desc::parse_hub(&buf[..n], superspeed).ok_or(UsbError::Io)?;
        let ports = hub.ports.min(MAX_PORTS);
        let mut info = HubInfo {
            ports,
            think_time: if speed == Speed::High {
                (hub.characteristics >> 5 & 3) as u8
            } else {
                0
            },
            per_port_translators: per_port,
        };
        // The controller has to know that this is a hub. It gets the endpoints again,
        // followed by SET_CONFIGURATION so that both sides start with fresh toggles.
        self.host.configure(id, &endpoints, Some(info))?;
        self.command(id, 0x00, 9, config.value as u16, 0)?;
        let mut alternate = None;
        if per_port {
            let pair = (interface.number, interface.alternate);
            if interface.alternate != 0 {
                if self
                    .command(id, 0x01, 11, pair.1 as u16, pair.0 as u16)
                    .is_ok()
                {
                    alternate = Some(pair);
                } else {
                    per_port = false;
                    info.per_port_translators = false;
                    self.host.configure(id, &endpoints, Some(info))?;
                    self.command(id, 0x00, 9, config.value as u16, 0)?;
                }
            }
        }
        if superspeed {
            self.command(id, TO_HUB, SET_HUB_DEPTH, depth as u16, 0)?;
        }
        for p in 1..=ports {
            self.command(id, TO_PORT, SET_FEATURE, PORT_POWER, p as u16)?;
        }
        let report_len = (ports as usize + 8) / 8;
        let state = Hub {
            superspeed,
            ports: (0..ports).map(|_| Port::new()).collect(),
            depth,
            endpoint: endpoint.address,
            report_len: report_len.max(endpoint.max_packet as usize),
            per_port_translators: per_port,
            // Some hubs ask for less than devices need.
            power_good_us: hub.power_good_ms.max(100) as u64 * 1000,
            ready_at: 0,
            poll_at: 0,
            errors: 0,
            broken: false,
            deaf: 0,
        };
        Ok(Some(BoundHub {
            hub: Box::new(state),
            endpoints,
            alternate,
        }))
    }

    /// Starts to watch a hub that has its place in the device list.
    pub(super) fn start_hub(&mut self, slot: usize) {
        let now = self.env.now_us();
        let Some(Some(d)) = self.devices.get_mut(slot) else {
            return;
        };
        let id = d.id;
        let Some(h) = d.hub.as_mut() else { return };
        h.ready_at = now + h.power_good_us;
        h.poll_at = h.ready_at;
        h.broken = self
            .host
            .interrupt_start(id, h.endpoint, h.report_len)
            .is_err();
    }

    /// Where a device behind this hub port is, for the controller.
    pub(super) fn place_behind(&self, slot: usize, port: u8, speed: Speed) -> Option<Topology> {
        let d = self.devices.get(slot)?.as_ref()?;
        let h = d.hub.as_ref()?;
        let slow = speed <= Speed::Full;
        let translator = if slow && d.place.speed == Speed::High {
            Some(Translator {
                hub: d.id,
                port,
                per_port: h.per_port_translators,
            })
        } else if slow {
            d.place.translator
        } else {
            None
        };
        Some(Topology {
            root_port: d.place.root_port,
            route: d.place.route | (port as u32) << (4 * h.depth as u32),
            speed,
            translator,
        })
    }

    fn hub_of(&self, slot: usize) -> UsbResult<(DeviceId, &Hub)> {
        let d = self
            .devices
            .get(slot)
            .and_then(Option::as_ref)
            .ok_or(UsbError::Gone)?;
        Ok((d.id, d.hub.as_deref().ok_or(UsbError::Gone)?))
    }

    /// wPortStatus and wPortChange.
    fn port_words(&self, id: DeviceId, port: u8) -> UsbResult<(u16, u16)> {
        let mut b = [0u8; 4];
        if self.control_in(id, FROM_PORT, GET_STATUS, 0, port as u16, &mut b)? < 4 {
            return Err(UsbError::Io);
        }
        Ok((
            u16::from_le_bytes([b[0], b[1]]),
            u16::from_le_bytes([b[2], b[3]]),
        ))
    }

    /// Reads a port and acknowledges its changes.
    pub(super) fn hub_port_view(&self, slot: usize, port: u8) -> UsbResult<View> {
        let (id, h) = self.hub_of(slot)?;
        let (status, change) = self.port_words(id, port)?;
        let changes = if h.superspeed {
            CHANGES_USB3
        } else {
            CHANGES_USB2
        };
        for (bit, feature) in changes {
            if change & bit != 0 {
                // A hub that refuses this is still usable, the status is what counts.
                let _ = self.command(id, TO_PORT, CLEAR_FEATURE, feature, port as u16);
            }
        }
        let connected = status & STATUS_CONNECTION != 0;
        let power = if h.superspeed {
            SS_STATUS_POWER
        } else {
            STATUS_POWER
        };
        // The change bit is also set when the condition ends. It counts only when the
        // hub has switched the port off.
        let over_current = status & STATUS_OVER_CURRENT != 0
            || (change & CHANGE_OVER_CURRENT != 0 && status & power == 0);
        let mut enabled = status & STATUS_ENABLE != 0;
        if h.superspeed && matches!(link_state(status), LINK_INACTIVE | LINK_COMPLIANCE) {
            // Only a warm reset gets a port out of these states.
            enabled = false;
            if !connected {
                self.command(id, TO_PORT, SET_FEATURE, BH_PORT_RESET, port as u16)?;
            }
        }
        Ok(View {
            connected,
            enabled,
            over_current,
            changed: change & CHANGE_CONNECTION != 0,
        })
    }

    /// Resets the port in front of a device and returns the speed of the device.
    pub(super) fn reset_port(&mut self, loc: Loc) -> UsbResult<Speed> {
        let (slot, port) = match loc {
            Loc::Root(p) => {
                let speed = self.host.reset_port(p)?;
                self.host.clear_port_changes(p);
                return Ok(speed);
            }
            Loc::Hub(slot, port) => (slot, port),
        };
        let (id, h) = self.hub_of(slot)?;
        let superspeed = h.superspeed;
        let own_speed = self
            .devices
            .get(slot)
            .and_then(Option::as_ref)
            .map_or(Speed::Full, |d| d.place.speed);
        let index = port as u16;
        let (status, _) = self.port_words(id, port)?;
        if status & STATUS_CONNECTION == 0 {
            return Err(UsbError::Gone);
        }
        let warm = superspeed && matches!(link_state(status), LINK_INACTIVE | LINK_COMPLIANCE);
        let feature = if warm { BH_PORT_RESET } else { PORT_RESET };
        self.command(id, TO_PORT, SET_FEATURE, feature, index)?;
        // A hub drives reset for 10 to 20 ms (7.1.7.5).
        self.pause(10_000);
        let start = self.env.now_us();
        loop {
            let (status, change) = self.port_words(id, port)?;
            if change & CHANGE_RESET != 0 || (superspeed && change & CHANGE_BH_RESET != 0) {
                break;
            }
            if !superspeed && status & STATUS_CONNECTION == 0 {
                return Err(UsbError::Gone);
            }
            if self.env.now_us() - start > RESET_TIMEOUT_US {
                return Err(UsbError::Timeout);
            }
            self.pause(5_000);
        }
        self.command(id, TO_PORT, CLEAR_FEATURE, C_PORT_RESET, index)?;
        if superspeed {
            for f in [
                C_BH_PORT_RESET,
                C_PORT_LINK_STATE,
                C_PORT_CONFIG_ERROR,
                C_PORT_CONNECTION,
            ] {
                let _ = self.command(id, TO_PORT, CLEAR_FEATURE, f, index);
            }
            // Wait for link training to finish.
            for _ in 0..40 {
                if link_state(self.port_words(id, port)?.0) == LINK_U0 {
                    break;
                }
                self.pause(5_000);
            }
        }
        // Reset recovery is 10 ms, with margin.
        self.pause(20_000);
        let (status, _) = self.port_words(id, port)?;
        if status & STATUS_CONNECTION == 0 || status & STATUS_ENABLE == 0 {
            return Err(UsbError::Io);
        }
        Ok(if superspeed {
            own_speed
        } else if status & STATUS_LOW_SPEED != 0 {
            Speed::Low
        } else if status & STATUS_HIGH_SPEED != 0 {
            Speed::High
        } else {
            Speed::Full
        })
    }

    /// After a failed enumeration: keep the device off the default address, and clear a
    /// transaction translator that may be stuck.
    pub(super) fn quieten_port(&mut self, loc: Loc, attempts: u8) {
        let Loc::Hub(slot, port) = loc else { return };
        let Ok((id, h)) = self.hub_of(slot) else {
            return;
        };
        // Only low and full speed devices go through a translator. The speed bits are
        // valid while the port is enabled, so read them first.
        let slow = self
            .port_words(id, port)
            .is_ok_and(|(status, _)| status & STATUS_HIGH_SPEED == 0);
        if !h.superspeed {
            let _ = self.command(id, TO_PORT, CLEAR_FEATURE, PORT_ENABLE, port as u16);
        }
        let per_port = h.per_port_translators;
        let high = self
            .devices
            .get(slot)
            .and_then(Option::as_ref)
            .is_some_and(|d| d.place.speed == Speed::High);
        if high && slow && attempts >= 2 {
            let tt = if per_port { port as u16 } else { 1 };
            // Devices of other speeds are not affected when this is refused.
            let _ = self.command(id, TO_PORT, RESET_TT, 0, tt);
        }
    }

    pub(super) fn repower(&mut self, loc: Loc) {
        let Loc::Hub(slot, port) = loc else { return };
        let Ok((id, h)) = self.hub_of(slot) else {
            return;
        };
        let good = h.power_good_us;
        let _ = self.command(id, TO_PORT, SET_FEATURE, PORT_POWER, port as u16);
        let until = self.env.now_us() + good;
        if let Some(h) = self
            .devices
            .get_mut(slot)
            .and_then(|d| d.as_mut()?.hub.as_mut())
        {
            h.ready_at = until;
            h.poll_at = until;
        }
    }

    /// Reads the status change endpoints.
    pub(super) fn service_hub_reports(&mut self) -> bool {
        let mut busy = false;
        for slot in 0..self.devices.len() {
            let mut hub_changed = false;
            {
                let Some(d) = self.devices[slot].as_mut() else {
                    continue;
                };
                let id = d.id;
                let Some(h) = d.hub.as_mut() else { continue };
                if h.broken {
                    continue;
                }
                let mut buf = [0u8; 64];
                let len = h.report_len.min(buf.len());
                for _ in 0..8 {
                    match self.host.interrupt_read(id, h.endpoint, &mut buf[..len]) {
                        Ok(Some(n)) => {
                            busy = true;
                            h.errors = 0;
                            // Bit 0 is the hub itself, bit n is port n (11.12.4).
                            let bit = |i: usize| {
                                buf[..n.min(len)]
                                    .get(i / 8)
                                    .is_some_and(|b| b >> (i % 8) & 1 != 0)
                            };
                            hub_changed |= bit(0);
                            for (i, p) in h.ports.iter_mut().enumerate() {
                                p.pending |= bit(i + 1);
                            }
                        }
                        Ok(None) | Err(UsbError::Gone) => break,
                        Err(e) => {
                            h.errors += 1;
                            self.env.log(
                                Level::Debug,
                                format_args!("usb: {}: hub report failed ({e:?})", d.info.path),
                            );
                            // Sets the data toggle of the hub to 0, as reset_endpoint
                            // does in the controller.
                            let setup = Setup {
                                request_type: 0x02,
                                request: CLEAR_FEATURE,
                                value: 0,
                                index: h.endpoint as u16,
                            };
                            let _ =
                                self.host
                                    .control(id, setup, ControlData::None, CONTROL_TIMEOUT_US);
                            let restarted = h.errors <= 6
                                && self.host.reset_endpoint(id, h.endpoint).is_ok()
                                && self
                                    .host
                                    .interrupt_start(id, h.endpoint, h.report_len)
                                    .is_ok();
                            if !restarted {
                                h.broken = true;
                                h.poll_at = 0;
                                self.env.log(
                                    Level::Warn,
                                    format_args!(
                                        "usb: {}: hub status endpoint fails, polling instead",
                                        d.info.path
                                    ),
                                );
                            }
                            break;
                        }
                    }
                }
            }
            if hub_changed {
                self.hub_status_change(slot);
            }
        }
        busy
    }

    /// Local power and over current of the whole hub (11.24.2.6).
    fn hub_status_change(&mut self, slot: usize) {
        let Ok((id, h)) = self.hub_of(slot) else {
            return;
        };
        let ports = h.ports.len() as u8;
        let mut b = [0u8; 4];
        if !matches!(
            self.control_in(id, FROM_HUB, GET_STATUS, 0, 0, &mut b),
            Ok(4)
        ) {
            return;
        }
        let change = b[2];
        for feature in 0..2u16 {
            if change >> feature & 1 != 0 {
                let _ = self.command(id, TO_HUB, CLEAR_FEATURE, feature, 0);
            }
        }
        // The change bit is set when the condition starts and again when it ends.
        if change & 2 != 0 {
            let active = b[0] & 2 != 0;
            for p in 1..=ports {
                let loc = Loc::Hub(slot, p);
                let Some(state) = self.port_mut(loc).map(|p| p.state) else {
                    continue;
                };
                match state {
                    PortState::Failed => {}
                    PortState::Tripped(_) if active => {}
                    _ if active => self.trip(loc),
                    // The hub may have cut the power, also when the condition was
                    // over before we looked.
                    _ => self.repower(loc),
                }
            }
        }
    }

    fn hub_mut(&mut self, slot: usize) -> Option<&mut Hub> {
        self.devices.get_mut(slot)?.as_mut()?.hub.as_deref_mut()
    }

    /// A hub that stops answering and is still plugged in is set up again from scratch.
    /// One that was pulled out is found by the port it was on.
    fn hub_is_deaf(&mut self, slot: usize) {
        let Some(h) = self.hub_mut(slot) else { return };
        h.deaf = h.deaf.saturating_add(1);
        let now = self.env.now_us();
        if let Some(h) = self.hub_mut(slot)
            && h.deaf < DEAF_LIMIT
        {
            h.poll_at = now + DEAF_RETRY_US;
            return;
        }
        let Some(Some(d)) = self.devices.get(slot) else {
            return;
        };
        let loc = d.loc;
        let path = d.info.path.clone();
        self.remove(slot);
        self.set_state(loc, PortState::Empty);
        // It may have been pulled out before its port could say so.
        if !self.view(loc).is_some_and(|v| v.connected) {
            return;
        }
        let Some(port) = self.port_mut(loc) else {
            return;
        };
        port.restarts = port.restarts.saturating_add(1);
        if port.restarts > RESTART_LIMIT {
            port.state = PortState::Failed;
            self.log(
                Level::Error,
                format_args!("usb: {path}: hub does not answer, giving up"),
            );
        } else {
            port.state = PortState::Debounce(now);
            self.log(
                Level::Warn,
                format_args!("usb: {path}: hub does not answer, starting it again"),
            );
        }
    }

    pub(super) fn scan_hub_ports(&mut self) -> bool {
        let mut busy = false;
        for slot in 0..self.devices.len() {
            let now = self.env.now_us();
            let count = {
                let Some(h) = self.devices[slot].as_mut().and_then(|d| d.hub.as_mut()) else {
                    continue;
                };
                if h.ready_at > now {
                    continue;
                }
                if now >= h.poll_at {
                    h.poll_at = now + if h.broken { BROKEN_POLL_US } else { POLL_US };
                    h.ports.iter_mut().for_each(|p| p.pending = true);
                }
                h.ports.len() as u8
            };
            for port in 1..=count {
                let loc = Loc::Hub(slot, port);
                if !self
                    .port_mut(loc)
                    .is_some_and(|p| core::mem::take(&mut p.pending))
                {
                    continue;
                }
                match self.hub_port_view(slot, port) {
                    Ok(view) => {
                        if let Some(h) = self.hub_mut(slot) {
                            h.deaf = 0;
                        }
                        busy |= self.port_event(loc, view);
                    }
                    // Do not wait for a timeout on every other port as well.
                    Err(_) => {
                        self.hub_is_deaf(slot);
                        break;
                    }
                }
            }
        }
        busy
    }
}
