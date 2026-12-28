//! Simple USB devices behind the model controller.

use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Low,
    Full,
    High,
    Super,
}

/// What goes wrong with the next transfers of an endpoint.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    Stall,
    Babble,
    /// Transaction errors, this many tries fail.
    Errors(u32),
    /// Moves this many bytes and then answers nothing more.
    Silent(usize),
}

#[derive(Default)]
pub struct Pipe {
    pub fault: Option<Fault>,
    /// IN: messages waiting to be read, each ends with a short packet or fills
    /// the reader's buffer.
    pub input: VecDeque<Vec<u8>>,
    pub output: Vec<u8>,
    /// Halted in the device until CLEAR_FEATURE.
    pub halted: bool,
}

pub struct Device {
    pub kind: Kind,
    /// Endpoint address to pipe, 0 is the control endpoint.
    pub pipes: BTreeMap<u8, Pipe>,
    /// Devices on the ports of a hub.
    pub children: BTreeMap<u8, Device>,
    pub configuration: u8,
    /// Data of the last vendor OUT request.
    pub vendor: Vec<u8>,
    /// Every CLEAR_TT_BUFFER this hub got: value and index.
    pub tt_clears: Vec<(u16, u16)>,
    pub requests: Vec<[u8; 8]>,
}

impl Device {
    pub fn new(kind: Kind) -> Device {
        let mut pipes = BTreeMap::new();
        pipes.insert(0, Pipe::default());
        Device {
            kind,
            pipes,
            children: BTreeMap::new(),
            configuration: 0,
            vendor: Vec::new(),
            tt_clears: Vec::new(),
            requests: Vec::new(),
        }
    }

    pub fn pipe(&mut self, address: u8) -> &mut Pipe {
        self.pipes.entry(address).or_default()
    }

    /// Data of an IN request or `Err` for a stall.
    pub fn control(&mut self, setup: [u8; 8], out: &[u8]) -> Result<Vec<u8>, ()> {
        self.requests.push(setup);
        let kind = setup[0];
        let request = setup[1];
        let value = u16::from_le_bytes([setup[2], setup[3]]);
        let index = u16::from_le_bytes([setup[4], setup[5]]);
        let length = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let mut reply = match (kind, request) {
            (0x80, 6) if value >> 8 == 1 => {
                let packet = match self.kind {
                    Kind::Super => 9,
                    Kind::Low => 8,
                    _ => 64,
                };
                vec![
                    18, 1, 0, 2, 0, 0, 0, packet, 0x34, 0x12, 0x78, 0x56, 0, 1, 0, 0, 0, 1,
                ]
            }
            (0x80, 0) => vec![0, 0],
            (0x00, 9) => {
                self.configuration = value as u8;
                Vec::new()
            }
            (0x02, 1) => {
                let p = self.pipe(index as u8);
                p.halted = false;
                Vec::new()
            }
            (0x23, 8) => {
                self.tt_clears.push((value, index));
                Vec::new()
            }
            (0x40, 1) => {
                self.vendor = out.to_vec();
                Vec::new()
            }
            (0xC0, 2) => self.vendor.clone(),
            _ => return Err(()),
        };
        reply.truncate(length);
        Ok(reply)
    }
}
