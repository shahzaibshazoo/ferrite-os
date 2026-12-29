//! From a connected port to a device with its drivers. USB 2.0 chapter 9.

use super::*;
use crate::desc::{self, Configuration, Interface};
use crate::msc::{Identity, Unit};
use alloc::string::String;
use alloc::vec;

const GET_DESCRIPTOR: u8 = 6;
const SET_CONFIGURATION: u8 = 9;
const SET_INTERFACE: u8 = 11;

/// Longest configuration descriptor that is read.
const MAX_CONFIGURATION: usize = 8192;
const MAX_CONFIGURATIONS: u8 = 8;
const MAX_HID: usize = 8;
const MAX_STORAGE: usize = 2;

fn is_storage(i: &Interface) -> bool {
    // Bulk-only transport with a SCSI command set.
    i.class == desc::CLASS_STORAGE && i.protocol == 0x50 && matches!(i.subclass, 0..=6)
}

fn bulk_pair(i: &Interface, speed: Speed) -> Option<(EndpointConfig, EndpointConfig)> {
    let find = |dir: u8| {
        i.endpoints
            .iter()
            .filter(|e| e.address & 0x80 == dir && e.attributes & 3 == 2)
            .find_map(|e| desc::endpoint_config(e, speed))
    };
    Some((find(0x80)?, find(0)?))
}

struct HidPlan<'a> {
    interface: &'a Interface,
    endpoint: EndpointConfig,
}

impl<L: RawMutex + Send + Sync + 'static> UsbStack<L> {
    pub(super) fn enumerate(&mut self, loc: Loc) {
        match self.try_enumerate(loc) {
            Ok(slot) => {
                if let Some(p) = self.port_mut(loc) {
                    p.state = PortState::Bound(slot);
                    p.attempts = 0;
                }
                self.changed = true;
                self.start(slot);
            }
            Err(e) => {
                // A device that was pulled out is no failure.
                let view = self.view(loc);
                if !view.is_some_and(|v| v.connected) {
                    self.set_state(loc, PortState::Empty);
                    return;
                }
                // One that was plugged in again has to settle first.
                let replugged = matches!(loc, Loc::Hub(..)) && view.is_some_and(|v| v.changed);
                let now = self.env.now_us();
                let path = self.path(loc);
                let Some(port) = self.port_mut(loc) else {
                    return;
                };
                port.attempts += 1;
                let attempts = port.attempts;
                port.state = if attempts >= ATTEMPTS {
                    PortState::Failed
                } else if replugged {
                    PortState::Debounce(now)
                } else {
                    PortState::Retry(now + RETRY_STEP_US * attempts as u64)
                };
                self.quieten_port(loc, attempts);
                if attempts >= ATTEMPTS {
                    self.log(
                        Level::Error,
                        format_args!(
                            "usb: port {path}: device could not be started ({e:?}), giving up"
                        ),
                    );
                }
            }
        }
    }

    fn try_enumerate(&mut self, loc: Loc) -> UsbResult<usize> {
        if self.devices.iter().flatten().count() >= MAX_DEVICES {
            return Err(UsbError::NoResources);
        }
        let speed = self.reset_port(loc)?;
        let place = match loc {
            Loc::Root(p) => Topology {
                root_port: p,
                route: 0,
                speed,
                translator: None,
            },
            Loc::Hub(slot, p) => self.place_behind(slot, p, speed).ok_or(UsbError::Gone)?,
        };
        let id = self.host.attach(place)?;
        match self.set_up(loc, id, place) {
            Ok(device) => {
                let slot = match self.devices.iter().position(Option::is_none) {
                    Some(i) => i,
                    None => {
                        self.devices.push(None);
                        self.devices.len() - 1
                    }
                };
                self.devices[slot] = Some(device);
                Ok(slot)
            }
            Err(e) => {
                self.host.detach(id);
                Err(e)
            }
        }
    }

    fn get_descriptor(
        &self,
        id: DeviceId,
        kind: u8,
        index: u8,
        language: u16,
        buf: &mut [u8],
    ) -> UsbResult<usize> {
        let value = (kind as u16) << 8 | index as u16;
        self.control_in(id, 0x80, GET_DESCRIPTOR, value, language, buf)
    }

    /// The first steps after [`HostController::attach`]: packet size of the control
    /// endpoint, then the device descriptor.
    pub(super) fn read_device_descriptor(
        &mut self,
        id: DeviceId,
        speed: Speed,
    ) -> UsbResult<DeviceDescriptor> {
        // The specification allows 2 ms after SET_ADDRESS, some devices need more.
        self.pause(10_000);
        let mut d = [0u8; 18];
        if self.get_descriptor(id, desc::DT_DEVICE, 0, 0, &mut d[..8])? < 8
            || d[1] != desc::DT_DEVICE
        {
            return Err(UsbError::Io);
        }
        let packet = match (speed, d[7]) {
            (Speed::Low, _) => 8,
            (Speed::High, _) => 64,
            (Speed::Super | Speed::SuperPlus, _) => 512,
            (Speed::Full, n @ (8 | 16 | 32 | 64)) => n as u16,
            _ => return Err(UsbError::Io),
        };
        self.host.set_control_packet_size(id, packet)?;
        let n = self.get_descriptor(id, desc::DT_DEVICE, 0, 0, &mut d)?;
        desc::parse_device(&d[..n]).ok_or(UsbError::Io)
    }

    fn read_configuration(&self, id: DeviceId, index: u8) -> UsbResult<Configuration> {
        let mut head = [0u8; 9];
        if self.get_descriptor(id, desc::DT_CONFIGURATION, index, 0, &mut head)? < 9 {
            return Err(UsbError::Io);
        }
        let total = u16::from_le_bytes([head[2], head[3]]) as usize;
        let mut buf = vec![0u8; total.clamp(9, MAX_CONFIGURATION)];
        let n = self.get_descriptor(id, desc::DT_CONFIGURATION, index, 0, &mut buf)?;
        desc::parse_configuration(&buf[..n]).ok_or(UsbError::Io)
    }

    /// Takes the configuration with the most interfaces that have a driver.
    fn choose_configuration(&self, id: DeviceId, count: u8) -> UsbResult<Configuration> {
        let mut best: Option<(usize, Configuration)> = None;
        for index in 0..count.min(MAX_CONFIGURATIONS) {
            let c = match self.read_configuration(id, index) {
                Ok(c) => c,
                Err(e) if best.is_none() => return Err(e),
                Err(_) => break,
            };
            let score = c
                .interfaces
                .iter()
                .filter(|i| {
                    i.class == desc::CLASS_HUB || i.class == desc::CLASS_HID || is_storage(i)
                })
                .count();
            if best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, c));
            }
        }
        best.map(|b| b.1).ok_or(UsbError::Io)
    }

    /// A string, or nothing: devices often get these wrong and no device depends on them.
    fn string(&self, id: DeviceId, index: u8, language: u16) -> String {
        let mut b = [0u8; 255];
        if index == 0 {
            return String::new();
        }
        match self.get_descriptor(id, desc::DT_STRING, index, language, &mut b) {
            Ok(n) => desc::parse_string(&b[..n]),
            Err(_) => String::new(),
        }
    }

    fn set_up(&mut self, loc: Loc, id: DeviceId, place: Topology) -> UsbResult<Box<Device<L>>> {
        let speed = place.speed;
        let dd = self.read_device_descriptor(id, speed)?;
        let config = self.choose_configuration(id, dd.configurations)?;

        let mut language = [0u8; 4];
        let language = match self.get_descriptor(id, desc::DT_STRING, 0, 0, &mut language) {
            Ok(4) => u16::from_le_bytes([language[2], language[3]]),
            _ => 0x0409,
        };
        let info = DeviceInfo {
            path: self.path(loc),
            speed,
            vendor: dd.vendor,
            product: dd.product,
            class: dd.class,
            subclass: dd.subclass,
            protocol: dd.protocol,
            manufacturer: self.string(id, dd.manufacturer_index, language),
            name: self.string(id, dd.product_index, language),
            serial: self.string(id, dd.serial_index, language),
            driver: String::new(),
        };
        let mut device = Box::new(Device {
            id,
            loc,
            place,
            info,
            descriptor: dd,
            language,
            configuration: config.value,
            endpoints: Vec::new(),
            alternates: Vec::new(),
            hub: None,
            hid: Vec::new(),
            storage: Vec::new(),
            net_adapter: None,
        });
        if device.info.class == 0 {
            device.info.class = config.interfaces.first().map_or(0, |i| i.class);
        }

        let is_hub = dd.class == desc::CLASS_HUB
            || config.interfaces.iter().any(|i| i.class == desc::CLASS_HUB);
        if is_hub {
            if let Some(bound) = self.bind_hub(id, loc, speed, &dd, &config)? {
                device.hub = Some(bound.hub);
                device.endpoints = bound.endpoints;
                device.alternates.extend(bound.alternate);
                device.info.driver = String::from("hub");
            }
            return Ok(device);
        }

        // Decide what to drive, so that the controller gets all endpoints at once.
        let mut hid: Vec<HidPlan<'_>> = Vec::new();
        let mut storage = Vec::new();
        let mut net_adapter: Option<(u8, u8)> = None;
        let is_lan7515 =
            dd.vendor == 0x0424 && matches!(dd.product, 0x7800 | 0x7801 | 0x7850 | 0x7500);
        let mut used: Vec<u8> = Vec::new();
        let mut endpoints = Vec::new();
        for i in &config.interfaces {
            if used.contains(&i.number) {
                continue;
            }
            if is_lan7515
                && net_adapter.is_none()
                && let Some((input, output)) = bulk_pair(i, speed)
                && !endpoints.iter().any(|e: &EndpointConfig| {
                    e.address == input.address || e.address == output.address
                })
            {
                endpoints.extend([input, output]);
                net_adapter = Some((input.address, output.address));
                used.push(i.number);
                if i.alternate != 0 {
                    device.alternates.push((i.number, i.alternate));
                }
                continue;
            }
            if is_storage(i) && storage.len() < MAX_STORAGE {
                let Some((input, output)) = bulk_pair(i, speed) else {
                    continue;
                };
                if endpoints.iter().any(|e: &EndpointConfig| {
                    e.address == input.address || e.address == output.address
                }) {
                    continue;
                }
                endpoints.extend([input, output]);
                storage.push((i.number, input.address, output.address));
            } else if i.class == desc::CLASS_HID && i.alternate == 0 && hid.len() < MAX_HID {
                let Some(endpoint) = i
                    .endpoints
                    .iter()
                    .filter(|e| e.address & 0x80 != 0 && e.attributes & 3 == 3)
                    .find_map(|e| desc::endpoint_config(e, speed))
                else {
                    continue;
                };
                if endpoints.iter().any(|e| e.address == endpoint.address) {
                    continue;
                }
                endpoints.push(endpoint);
                hid.push(HidPlan {
                    interface: i,
                    endpoint,
                });
            } else {
                continue;
            }
            used.push(i.number);
            if i.alternate != 0 {
                device.alternates.push((i.number, i.alternate));
            }
        }

        self.host.configure(id, &endpoints, None)?;
        self.command(id, 0x00, SET_CONFIGURATION, config.value as u16, 0)?;
        self.pause(10_000);
        for &(number, alternate) in &device.alternates {
            self.command(id, 0x01, SET_INTERFACE, alternate as u16, number as u16)?;
        }
        device.endpoints = endpoints;
        device.net_adapter = net_adapter;

        let name = device.info.name.clone();
        let mut failed = None;
        for plan in hid {
            match self.bind_hid(id, plan.interface, plan.endpoint, &dd, &name) {
                Ok(port) => device.hid.extend(port),
                Err(UsbError::Gone) => return Err(UsbError::Gone),
                Err(e) => failed = Some(e),
            }
        }
        if let Some(e) = failed {
            // Try the whole device again only when nothing of it works.
            if device.hid.is_empty() && storage.is_empty() {
                return Err(e);
            }
            self.log(
                Level::Warn,
                format_args!(
                    "usb: {}: an input interface does not work",
                    device.info.path
                ),
            );
        }
        for (number, input, output) in storage {
            device.storage.push(Arc::new(Transport::new(
                self.env,
                self.host.clone(),
                id,
                number,
                input,
                output,
            )));
        }
        Ok(device)
    }

    /// Starts the drivers of a device that now has its place.
    fn start(&mut self, slot: usize) {
        self.start_hub(slot);
        self.start_inputs(slot);
        let Some(Some(d)) = self.devices.get(slot) else {
            return;
        };
        let identity = Identity {
            vendor: d.descriptor.vendor,
            product: d.descriptor.product,
            serial: d.info.serial.clone(),
        };
        let superspeed = d.place.speed >= Speed::Super;
        for t in &d.storage {
            for lun in 0..=t.max_lun() {
                self.storage.add(Arc::new(Unit::new(
                    self.storage.clone(),
                    t.clone(),
                    lun,
                    identity.clone(),
                    superspeed,
                )));
            }
        }
        if let Some((bulk_in, bulk_out)) = d.net_adapter {
            self.sink.net_adapter_added(crate::UsbNetAdapter {
                host: self.host.clone(),
                dev: d.id,
                vendor: d.descriptor.vendor,
                product: d.descriptor.product,
                bulk_in,
                bulk_out,
            });
        }
        let storage = !d.storage.is_empty();
        let has_net = d.net_adapter.is_some();
        if let Some(Some(d)) = self.devices.get_mut(slot) {
            let mut driver = core::mem::take(&mut d.info.driver);
            let mut add = |word: &str| {
                if !driver.split(',').any(|w| w == word) {
                    if !driver.is_empty() {
                        driver.push(',');
                    }
                    driver.push_str(word);
                }
            };
            for h in &d.hid {
                for word in h.kinds() {
                    add(word);
                }
            }
            if storage {
                add("storage");
            }
            if has_net {
                add("lan7515");
            }
            d.info.driver = driver;
            let i = &d.info;
            self.env.log(
                Level::Info,
                format_args!(
                    "usb: {}: {:04x}:{:04x} \"{}\" ({:?} speed) {}",
                    i.path, i.vendor, i.product, i.name, i.speed, i.driver
                ),
            );
        }
    }

    /// Resets the port of a storage device that stopped working and sets the same device
    /// up again, so that its disks stay.
    pub(super) fn serve_reset_requests(&mut self) -> bool {
        let wanted = self.devices.iter().position(|d| {
            d.as_ref()
                .is_some_and(|d| d.storage.iter().any(|t| t.reset_wanted()))
        });
        let Some(slot) = wanted else { return false };
        let Some(mut d) = self.devices[slot].take() else {
            return false;
        };
        self.log(
            Level::Warn,
            format_args!("usb: {}: resetting the device", d.info.path),
        );
        for t in &d.storage {
            t.pause();
        }
        self.host.detach(d.id);
        d.id = 0;
        for t in &d.storage {
            t.wait_idle();
        }
        for _ in 0..3 {
            match self.attach_again(&d) {
                Ok(id) => {
                    d.id = id;
                    for t in &d.storage {
                        t.resume(id);
                    }
                    self.devices[slot] = Some(d);
                    self.restart_inputs(slot);
                    return true;
                }
                Err(_) => {
                    if !self.view(d.loc).is_some_and(|v| v.connected) {
                        break;
                    }
                    self.pause(RETRY_STEP_US);
                }
            }
        }
        // Start over as with a new device.
        let loc = d.loc;
        self.devices[slot] = Some(d);
        self.remove(slot);
        self.set_state(loc, PortState::Empty);
        true
    }

    fn attach_again(&mut self, d: &Device<L>) -> UsbResult<DeviceId> {
        if self.reset_port(d.loc)? != d.place.speed {
            return Err(UsbError::Io);
        }
        let id = self.host.attach(d.place)?;
        let mut again = || {
            let dd = self.read_device_descriptor(id, d.place.speed)?;
            let serial = if dd.serial_index == 0 {
                String::new()
            } else {
                self.string(id, dd.serial_index, d.language)
            };
            // A stick that was swapped for another one must not be written to.
            if dd != d.descriptor || serial != d.info.serial {
                return Err(UsbError::Gone);
            }
            self.host.configure(id, &d.endpoints, None)?;
            self.command(id, 0x00, SET_CONFIGURATION, d.configuration as u16, 0)?;
            self.pause(10_000);
            for &(number, alternate) in &d.alternates {
                self.command(id, 0x01, SET_INTERFACE, alternate as u16, number as u16)?;
            }
            Ok(id)
        };
        let r = again();
        if r.is_err() {
            self.host.detach(id);
        }
        r
    }
}
