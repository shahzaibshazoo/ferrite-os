//! HID interfaces on the bus: setup, report polling, key repeat and lock lights.

use super::*;
use crate::desc::{self, DeviceDescriptor, Interface};
use crate::hid::{self, Decoder, report};
use crate::{InputCaps, InputInfo};
use alloc::string::String;
use alloc::vec;
use fe_abi::input::{self as k, InputEvent};

// HID 1.11 section 7.
const GET_DESCRIPTOR: u8 = 6;
const SET_REPORT: u8 = 9;
const SET_IDLE: u8 = 10;
const SET_PROTOCOL: u8 = 11;
const REPORT_OUTPUT: u16 = 2;
const BOOT_SUBCLASS: u8 = 1;

/// Reports taken from one interface in one round, so that one device cannot hog the loop.
const BURST: usize = 16;
const ERROR_LIMIT: u8 = 10;

pub(super) struct HidPort {
    id: InputId,
    interface: u8,
    endpoint: u8,
    info: InputInfo,
    decoder: Decoder,
    buf: Vec<u8>,
    errors: u8,
    dead: bool,
    lights: Option<LedState>,
    /// What SET_PROTOCOL was sent with, for interfaces of the boot subclass.
    protocol: Option<u16>,
    /// Key that repeats and when it does so next.
    repeat: Option<(u16, u64)>,
}

impl HidPort {
    pub fn next_repeat(&self) -> Option<u64> {
        self.repeat.map(|r| r.1)
    }

    pub fn kinds(&self) -> impl Iterator<Item = &'static str> + use<> {
        let c: InputCaps = self.info.caps;
        [
            (c.keyboard, "keyboard"),
            (c.consumer, "media keys"),
            (c.relative, "mouse"),
            (c.touch, "touch"),
            (c.absolute && !c.touch, "pointer"),
        ]
        .into_iter()
        .filter_map(|(has, word)| has.then_some(word))
    }
}

impl<L: RawMutex + Send + Sync + 'static> UsbStack<L> {
    /// Reads the report descriptor of an interface and picks the protocol.
    /// `Ok(None)` for interfaces without anything to report.
    pub(super) fn bind_hid(
        &mut self,
        id: DeviceId,
        interface: &Interface,
        endpoint: EndpointConfig,
        device: &DeviceDescriptor,
        name: &str,
    ) -> UsbResult<Option<HidPort>> {
        let index = interface.number as u16;
        let boot = interface.subclass == BOOT_SUBCLASS && matches!(interface.protocol, 1 | 2);
        let length = (interface.hid_report_length as usize).min(report::MAX_DESCRIPTOR);
        let mut parsed = None;
        if length > 0 {
            let mut buf = vec![0u8; length];
            let value = (desc::DT_HID_REPORT as u16) << 8;
            match self.control_in(id, 0x81, GET_DESCRIPTOR, value, index, &mut buf) {
                Ok(n) => {
                    parsed = report::parse(&buf[..n])
                        .ok()
                        .map(|d| (Decoder::new(&d), d.max_input_bytes()))
                        .filter(|(d, _)| d.is_useful());
                }
                Err(UsbError::Stall) => {}
                Err(UsbError::Gone) => return Err(UsbError::Gone),
                // Keyboards and mice still work in boot protocol.
                Err(_) if boot => {}
                Err(e) => return Err(e),
            }
        }
        let from_report = parsed.is_some();
        let (decoder, longest) = match parsed {
            Some(p) => p,
            None if boot => {
                let fixed = if interface.protocol == 1 {
                    hid::BOOT_KEYBOARD
                } else {
                    hid::BOOT_MOUSE
                };
                let d = report::parse(fixed).map_err(|_| UsbError::Invalid)?;
                (Decoder::new(&d), d.max_input_bytes())
            }
            None => return Ok(None),
        };
        // Devices start in report protocol, firmware may have changed that.
        let protocol = (interface.subclass == BOOT_SUBCLASS).then_some(u16::from(from_report));
        if let Some(p) = protocol {
            let r = self.command(id, 0x21, SET_PROTOCOL, p, index);
            // The boot report layout is only right once the device uses it.
            if !from_report {
                r?;
            }
        }
        // Report only on change. Mice may refuse this, which is fine.
        let _ = self.command(id, 0x21, SET_IDLE, 0, index);
        let size = longest.max(endpoint.max_packet as usize);
        let caps = decoder.caps();
        let name = if name.is_empty() {
            String::from(if caps.keyboard {
                "USB keyboard"
            } else {
                "USB input device"
            })
        } else {
            String::from(name)
        };
        Ok(Some(HidPort {
            id: 0,
            interface: interface.number,
            endpoint: endpoint.address,
            info: InputInfo {
                name,
                vendor: device.vendor,
                product: device.product,
                caps,
            },
            decoder,
            buf: vec![0; size],
            errors: 0,
            dead: false,
            lights: None,
            protocol,
            repeat: None,
        }))
    }

    /// Announces the input devices and starts to poll them.
    pub(super) fn start_inputs(&mut self, slot: usize) {
        let Some(Some(d)) = self.devices.get_mut(slot) else {
            return;
        };
        let id = d.id;
        for h in &mut d.hid {
            h.id = self.next_input;
            self.next_input = self.next_input.wrapping_add(1);
            self.sink.input_added(h.id, &h.info);
            h.dead = self
                .host
                .interrupt_start(id, h.endpoint, h.buf.len())
                .is_err();
            if h.dead {
                self.env.log(
                    Level::Warn,
                    format_args!("usb: {} cannot be read", h.info.name),
                );
            }
        }
    }

    /// After a port reset: the devices stay, they are set up and polled again.
    pub(super) fn restart_inputs(&mut self, slot: usize) {
        let Some(mut d) = self.devices.get_mut(slot).and_then(Option::take) else {
            return;
        };
        let id = d.id;
        let mut events = Vec::new();
        for h in &mut d.hid {
            // What was held during the reset may never be reported as released.
            events.clear();
            h.repeat = None;
            h.decoder.release_all(&mut events);
            self.deliver(h.id, &mut events);
            let index = h.interface as u16;
            if let Some(p) = h.protocol {
                let _ = self.command(id, 0x21, SET_PROTOCOL, p, index);
            }
            let _ = self.command(id, 0x21, SET_IDLE, 0, index);
            h.errors = 0;
            h.lights = None;
            h.dead = self
                .host
                .interrupt_start(id, h.endpoint, h.buf.len())
                .is_err();
        }
        self.devices[slot] = Some(d);
    }

    pub(super) fn drop_inputs(&mut self, ports: &mut [HidPort]) {
        let mut events = Vec::new();
        for h in ports {
            if h.id == 0 {
                continue;
            }
            events.clear();
            h.decoder.release_all(&mut events);
            self.deliver(h.id, &mut events);
            self.sink.input_removed(h.id);
        }
    }

    fn deliver(&self, id: InputId, events: &mut [InputEvent]) {
        if events.is_empty() {
            return;
        }
        let time_ns = self.env.now_us().saturating_mul(1000);
        events.iter_mut().for_each(|e| e.time_ns = time_ns);
        self.sink.input_events(id, events);
    }

    pub(super) fn service_input(&mut self) -> bool {
        let mut busy = false;
        let mut events = Vec::new();
        for slot in 0..self.devices.len() {
            let Some(mut d) = self.devices[slot].take() else {
                continue;
            };
            let device = d.id;
            for h in &mut d.hid {
                busy |= self.service_port(device, h, &mut events);
            }
            self.devices[slot] = Some(d);
        }
        busy
    }

    fn service_port(
        &mut self,
        device: DeviceId,
        h: &mut HidPort,
        events: &mut Vec<InputEvent>,
    ) -> bool {
        let mut busy = false;
        for _ in 0..BURST {
            if h.dead {
                break;
            }
            match self.host.interrupt_read(device, h.endpoint, &mut h.buf) {
                Ok(Some(n)) => {
                    busy = true;
                    h.errors = 0;
                    events.clear();
                    h.decoder.decode(&h.buf[..n.min(h.buf.len())], events);
                    self.note_keys(h, events);
                    self.deliver(h.id, events);
                }
                Ok(None) | Err(UsbError::Gone) => break,
                Err(e) => {
                    h.errors += 1;
                    self.log(
                        Level::Debug,
                        format_args!("usb: {}: report failed ({e:?})", h.info.name),
                    );
                    // CLEAR_FEATURE sets the data toggle of the device to 0, which has to
                    // match what reset_endpoint does in the controller.
                    let _ = self.command(device, 0x02, 1, 0, h.endpoint as u16);
                    let restarted = h.errors < ERROR_LIMIT
                        && self.host.reset_endpoint(device, h.endpoint).is_ok()
                        && self
                            .host
                            .interrupt_start(device, h.endpoint, h.buf.len())
                            .is_ok();
                    if !restarted {
                        h.dead = true;
                        self.log(
                            Level::Warn,
                            format_args!("usb: {} stopped sending reports", h.info.name),
                        );
                        events.clear();
                        h.repeat = None;
                        h.decoder.release_all(events);
                        self.deliver(h.id, events);
                    }
                    break;
                }
            }
        }
        let now = self.env.now_us();
        if let Some((code, at)) = h.repeat
            && now >= at
        {
            events.clear();
            events.push(InputEvent {
                time_ns: 0,
                kind: k::EV_KEY,
                code,
                value: 2,
            });
            events.push(InputEvent {
                time_ns: 0,
                kind: k::EV_SYN,
                code: 0,
                value: 0,
            });
            self.deliver(h.id, events);
            // After a stall of the loop the missed repeats are not made up for.
            h.repeat = Some((code, now + self.config.key_repeat_period_us.max(1000)));
        }
        let lights = self.leds.get();
        if h.lights != Some(lights) && !h.dead {
            h.lights = Some(lights);
            if let Some((report, data)) = h.decoder.led_report(lights) {
                let setup = Setup {
                    request_type: 0x21,
                    request: SET_REPORT,
                    value: REPORT_OUTPUT << 8 | report as u16,
                    index: h.interface as u16,
                };
                // A keyboard without working lights is still a keyboard.
                let _ =
                    self.host
                        .control(device, setup, ControlData::Out(&data), CONTROL_TIMEOUT_US);
            }
        }
        busy
    }

    /// Lock keys toggle their light, other keys start or stop repeating.
    fn note_keys(&mut self, h: &mut HidPort, events: &[InputEvent]) {
        for e in events.iter().filter(|e| e.kind == k::EV_KEY) {
            if e.value == 0 {
                if h.repeat.is_some_and(|r| r.0 == e.code) {
                    h.repeat = None;
                }
                continue;
            }
            match e.code {
                k::KEY_NUMLOCK => self.leds.toggle(1),
                k::KEY_CAPSLOCK => self.leds.toggle(2),
                k::KEY_SCROLLLOCK => self.leds.toggle(4),
                _ => {}
            }
            if hid::key_repeats(e.code) && self.config.key_repeat_delay_us > 0 {
                h.repeat = Some((e.code, self.env.now_us() + self.config.key_repeat_delay_us));
            }
        }
    }
}
