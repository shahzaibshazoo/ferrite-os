//! Parsers for USB descriptors.
//!
//! Every byte here comes from a device and is treated as hostile: lengths may be wrong or
//! zero, chains may run past the end, endpoints may be missing or impossible.
//! Layouts: USB 2.0 specification chapter 9 and 11.23, USB 3.2 chapter 9 and 10.13.

use crate::host::{EndpointConfig, EndpointKind, Speed};
use alloc::string::String;
use alloc::vec::Vec;

pub const DT_DEVICE: u8 = 1;
pub const DT_CONFIGURATION: u8 = 2;
pub const DT_STRING: u8 = 3;
pub const DT_INTERFACE: u8 = 4;
pub const DT_ENDPOINT: u8 = 5;
pub const DT_HID: u8 = 0x21;
pub const DT_HID_REPORT: u8 = 0x22;
pub const DT_HUB: u8 = 0x29;
pub const DT_SS_HUB: u8 = 0x2A;
pub const DT_SS_COMPANION: u8 = 0x30;

pub const CLASS_HID: u8 = 0x03;
pub const CLASS_STORAGE: u8 = 0x08;
pub const CLASS_HUB: u8 = 0x09;

/// Interfaces and alternate settings kept of one configuration.
const MAX_INTERFACES: usize = 48;
/// Endpoints kept of one interface, the number the protocol allows.
const MAX_ENDPOINTS: usize = 30;
/// Characters kept of a string.
const MAX_STRING: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct DeviceDescriptor {
    pub usb: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub max_packet0: u8,
    pub vendor: u16,
    pub product: u16,
    pub release: u16,
    pub manufacturer_index: u8,
    pub product_index: u8,
    pub serial_index: u8,
    pub configurations: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Endpoint {
    pub address: u8,
    pub attributes: u8,
    pub max_packet: u16,
    pub interval: u8,
    pub max_burst: u8,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Interface {
    pub number: u8,
    pub alternate: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoints: Vec<Endpoint>,
    /// Length of the report descriptor, from the HID descriptor.
    pub hid_report_length: u16,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Configuration {
    pub value: u8,
    pub attributes: u8,
    /// `bMaxPower`, in units of 2 mA (8 mA for SuperSpeed).
    pub max_power: u8,
    pub interfaces: Vec<Interface>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HubDescriptor {
    pub ports: u8,
    pub characteristics: u16,
    /// Time from power on to stable power, in milliseconds.
    pub power_good_ms: u32,
}

fn le16(d: &[u8], at: usize) -> u16 {
    match d.get(at..at + 2) {
        Some(b) => u16::from_le_bytes([b[0], b[1]]),
        None => 0,
    }
}

pub fn parse_device(d: &[u8]) -> Option<DeviceDescriptor> {
    if d.len() < 18 || d[0] < 18 || d[1] != DT_DEVICE {
        return None;
    }
    Some(DeviceDescriptor {
        usb: le16(d, 2),
        class: d[4],
        subclass: d[5],
        protocol: d[6],
        max_packet0: d[7],
        vendor: le16(d, 8),
        product: le16(d, 10),
        release: le16(d, 12),
        manufacturer_index: d[14],
        product_index: d[15],
        serial_index: d[16],
        configurations: d[17],
    })
}

/// Parses a configuration descriptor with everything that follows it.
/// A broken descriptor in the chain ends the walk, what was read before stays.
pub fn parse_configuration(d: &[u8]) -> Option<Configuration> {
    if d.len() < 9 || d[0] < 9 || d[1] != DT_CONFIGURATION {
        return None;
    }
    let total = le16(d, 2) as usize;
    if total < 9 {
        return None;
    }
    let d = &d[..total.min(d.len())];
    let mut c = Configuration {
        value: d[5],
        attributes: d[7],
        max_power: d[8],
        interfaces: Vec::new(),
    };
    // False while the interface that the following descriptors belong to was not kept.
    let mut open = false;
    let mut at = d[0] as usize;
    while at + 2 <= d.len() {
        let len = d[at] as usize;
        let kind = d[at + 1];
        if len < 2 || at + len > d.len() {
            break;
        }
        let e = &d[at..at + len];
        at += len;
        match kind {
            DT_INTERFACE => {
                open = len >= 9 && c.interfaces.len() < MAX_INTERFACES;
                if open {
                    c.interfaces.push(Interface {
                        number: e[2],
                        alternate: e[3],
                        class: e[5],
                        subclass: e[6],
                        protocol: e[7],
                        endpoints: Vec::new(),
                        hid_report_length: 0,
                    });
                }
            }
            DT_ENDPOINT if open && len >= 7 => {
                let Some(i) = c.interfaces.last_mut() else {
                    continue;
                };
                let address = e[2];
                // Endpoint 0 and reserved bits are invalid, a repeated address is ignored.
                if address & 0x0F == 0
                    || address & 0x70 != 0
                    || i.endpoints.len() >= MAX_ENDPOINTS
                    || i.endpoints.iter().any(|x| x.address == address)
                {
                    continue;
                }
                i.endpoints.push(Endpoint {
                    address,
                    attributes: e[3],
                    max_packet: le16(e, 4),
                    interval: e[6],
                    max_burst: 0,
                });
            }
            DT_SS_COMPANION if open && len >= 6 => {
                if let Some(p) = c.interfaces.last_mut().and_then(|i| i.endpoints.last_mut()) {
                    p.max_burst = e[2].min(15);
                }
            }
            DT_HID if open && len >= 9 => {
                let Some(i) = c.interfaces.last_mut() else {
                    continue;
                };
                if i.class != CLASS_HID {
                    continue;
                }
                for entry in e[6..].as_chunks::<3>().0.iter().take(e[5] as usize) {
                    if entry[0] == DT_HID_REPORT {
                        i.hid_report_length = u16::from_le_bytes([entry[1], entry[2]]);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    Some(c)
}

/// What the controller needs to know about an endpoint, or `None` when it cannot work
/// at this speed. Packet size limits: USB 2.0 5.7.3 and 5.8.3, USB 3.2 9.6.6.
pub fn endpoint_config(e: &Endpoint, speed: Speed) -> Option<EndpointConfig> {
    let kind = match e.attributes & 3 {
        1 => EndpointKind::Isochronous,
        2 => EndpointKind::Bulk,
        3 => EndpointKind::Interrupt,
        _ => return None,
    };
    let size = e.max_packet & 0x7FF;
    let limit = match (speed, kind) {
        (Speed::Low, EndpointKind::Interrupt) => 8,
        (Speed::Low, _) => return None,
        (Speed::Full, EndpointKind::Isochronous) => 1023,
        (Speed::Full, _) => 64,
        (Speed::High, EndpointKind::Bulk) => 512,
        _ => 1024,
    };
    let size = size.min(limit);
    if size == 0 {
        return None;
    }
    let extra = ((e.max_packet >> 11) & 3) as u8;
    let periodic = kind != EndpointKind::Bulk;
    Some(EndpointConfig {
        address: e.address,
        kind,
        max_packet: size,
        extra_transactions: if speed == Speed::High && periodic && extra < 3 {
            extra
        } else {
            0
        },
        interval: e.interval,
        max_burst: if speed >= Speed::Super {
            e.max_burst
        } else {
            0
        },
    })
}

/// Text of a string descriptor, without control characters.
pub fn parse_string(d: &[u8]) -> String {
    let mut s = String::new();
    if d.len() < 2 || d[1] != DT_STRING {
        return s;
    }
    let end = (d[0] as usize).min(d.len()).max(2);
    let units = d[2..end]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b));
    for c in char::decode_utf16(units)
        .map(|c| c.unwrap_or('?'))
        .take_while(|&c| c != '\0')
        .filter(|c| !c.is_control())
        .take(MAX_STRING)
    {
        s.push(c);
    }
    while s.ends_with(' ') {
        s.pop();
    }
    s
}

pub fn parse_hub(d: &[u8], superspeed: bool) -> Option<HubDescriptor> {
    let kind = if superspeed { DT_SS_HUB } else { DT_HUB };
    if d.len() < 7 || d[0] < 7 || d[1] != kind || d[2] == 0 {
        return None;
    }
    Some(HubDescriptor {
        ports: d[2],
        characteristics: le16(d, 3),
        power_good_ms: d[5] as u32 * 2,
    })
}
