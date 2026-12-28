//! Virtual devices. The HID descriptors of the QEMU devices are the ones its emulator
//! sends (hw/usb/dev-hid.c, MIT licence). The stick follows the Bulk-Only and SCSI specs.

use crate::bus::{Answer, Function};
use fe_hal::BlockDevice;
use fe_hal::mock::RamDisk;
use fe_usb::host::{Setup, Speed};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub fn string_descriptor(s: &str) -> Vec<u8> {
    let mut d = vec![0, 3];
    for u in s.encode_utf16() {
        d.extend(u.to_le_bytes());
    }
    d[0] = d.len() as u8;
    d
}

fn device(speed: Speed, vendor: u16, product: u16) -> Vec<u8> {
    let (usb, mps) = match speed {
        Speed::Super | Speed::SuperPlus => (0x0300u16, 9),
        Speed::High => (0x0200, 64),
        _ => (0x0200, 8),
    };
    let (u, v, p) = (
        usb.to_le_bytes(),
        vendor.to_le_bytes(),
        product.to_le_bytes(),
    );
    vec![
        18, 1, u[0], u[1], 0, 0, 0, mps, v[0], v[1], p[0], p[1], 0, 1, 1, 2, 3, 1,
    ]
}

fn configuration(body: &[u8], interfaces: u8) -> Vec<u8> {
    let total = (9 + body.len()) as u16;
    let t = total.to_le_bytes();
    let mut c = vec![9, 2, t[0], t[1], interfaces, 1, 0, 0xA0, 50];
    c.extend_from_slice(body);
    c
}

#[rustfmt::skip]
pub const QEMU_MOUSE: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05,
    0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x03, 0x81, 0x01,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x03,
    0x81, 0x06, 0xc0, 0xc0,
];

#[rustfmt::skip]
pub const QEMU_TABLET: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05,
    0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x03, 0x81, 0x01,
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xff, 0x7f, 0x35, 0x00, 0x46, 0xff, 0x7f,
    0x75, 0x10, 0x95, 0x02, 0x81, 0x02, 0x05, 0x01, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x35, 0x00,
    0x45, 0x00, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, 0xc0, 0xc0,
];

#[rustfmt::skip]
pub const QEMU_KEYBOARD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x75, 0x01, 0x95, 0x08, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7,
    0x15, 0x00, 0x25, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01,
    0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x25, 0xff, 0x05, 0x07, 0x19, 0x00, 0x29, 0xff, 0x81, 0x00, 0xc0,
];

#[derive(Default)]
pub struct HidState {
    /// Reports waiting, per interface.
    pub queue: [VecDeque<Vec<u8>>; 3],
    /// Output reports received.
    pub lights: Vec<Vec<u8>>,
    pub protocol: Option<u16>,
    pub stall_next_report: bool,
}

#[derive(Clone)]
pub struct HidInterface {
    pub subclass: u8,
    pub protocol: u8,
    pub report_descriptor: Vec<u8>,
    pub packet: u16,
    /// The device refuses to hand out its report descriptor.
    pub no_descriptor: bool,
}

pub struct Hid {
    pub speed: Speed,
    pub name: &'static str,
    pub interfaces: Vec<HidInterface>,
    pub state: Arc<Mutex<HidState>>,
}

impl Hid {
    pub fn new(speed: Speed, name: &'static str, subclass: u8, protocol: u8, d: &[u8]) -> Hid {
        Hid {
            speed,
            name,
            interfaces: vec![HidInterface {
                subclass,
                protocol,
                report_descriptor: d.to_vec(),
                packet: 8,
                no_descriptor: false,
            }],
            state: Arc::default(),
        }
    }
    pub fn keyboard() -> Hid {
        Hid::new(Speed::Full, "QEMU USB Keyboard", 1, 1, QEMU_KEYBOARD)
    }
    pub fn mouse() -> Hid {
        Hid::new(Speed::Low, "Mouse", 1, 2, QEMU_MOUSE)
    }
    pub fn tablet() -> Hid {
        Hid::new(Speed::Full, "QEMU USB Tablet", 0, 0, QEMU_TABLET)
    }
}

impl Function for Hid {
    fn speed(&self) -> Speed {
        self.speed
    }
    fn device_descriptor(&self) -> Vec<u8> {
        device(self.speed, 0x0627, 0x0001)
    }
    fn string(&self, index: u8) -> Option<Vec<u8>> {
        match index {
            0 => Some(vec![4, 3, 0x09, 0x04]),
            1 => Some(string_descriptor("QEMU")),
            2 => Some(string_descriptor(self.name)),
            3 => Some(string_descriptor("68284")),
            _ => None,
        }
    }
    fn configuration(&self, index: u8) -> Option<Vec<u8>> {
        if index != 0 {
            return None;
        }
        let mut body = Vec::new();
        for (n, i) in self.interfaces.iter().enumerate() {
            let len = (i.report_descriptor.len() as u16).to_le_bytes();
            let mps = i.packet.to_le_bytes();
            body.extend([9, 4, n as u8, 0, 1, 3, i.subclass, i.protocol, 0]);
            body.extend([9, 0x21, 0x11, 0x01, 0, 1, 0x22, len[0], len[1]]);
            body.extend([7, 5, 0x81 + n as u8, 3, mps[0], mps[1], 10]);
        }
        Some(configuration(&body, self.interfaces.len() as u8))
    }
    fn control(&mut self, setup: Setup, out: &[u8]) -> Answer {
        let interface = self.interfaces.get(setup.index as usize);
        let mut state = self.state.lock().unwrap();
        match (setup.request_type, setup.request) {
            (0x81, 6) if setup.value >> 8 == 0x22 => match interface {
                Some(i) if !i.no_descriptor => Answer::Data(i.report_descriptor.clone()),
                _ => Answer::Stall,
            },
            (0x21, 9) => {
                state.lights.push(out.to_vec());
                Answer::Data(vec![])
            }
            (0x21, 10) => Answer::Data(vec![]),
            (0x21, 11) => {
                state.protocol = Some(setup.value);
                Answer::Data(vec![])
            }
            _ => Answer::Stall,
        }
    }
    fn interrupt_in(&mut self, endpoint: u8) -> Option<Answer> {
        let mut state = self.state.lock().unwrap();
        if std::mem::take(&mut state.stall_next_report) {
            return Some(Answer::Stall);
        }
        state.queue[(endpoint & 0x0F) as usize - 1]
            .pop_front()
            .map(Answer::Data)
    }
}

pub fn report(state: &Arc<Mutex<HidState>>, interface: usize, data: &[u8]) {
    state.lock().unwrap().queue[interface].push_back(data.to_vec());
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    /// The command is refused at the transport level.
    StallCommand,
    /// The data stage is stalled and the command fails with a medium error.
    StallData,
    StallStatusOnce,
    StallStatusAlways,
    BadSignature,
    BadTag,
    ShortStatus,
    PhaseError,
    /// Half the data, with the matching residue.
    ShortData,
    /// No answer until the reset of the mass storage interface.
    Silence,
    /// No answer to anything until the port is reset.
    Dead,
    MediumError,
    UnitAttention,
    /// A status right in the data stage, without any data.
    StatusInDataStage,
    EmptyPacketFirst,
    WriteProtected,
    /// The medium may have changed.
    MediumChanged,
    /// The command fails and REQUEST SENSE fails as well.
    SenseLost,
}

pub struct Unit {
    pub disk: Arc<RamDisk>,
    pub block_size: u32,
    pub present: bool,
    pub removable: bool,
    pub write_protected: bool,
    /// Block number at which the disk memory starts, to fake a very large disk.
    pub base: u64,
    /// TEST UNIT READY answers "becoming ready" this many times.
    pub not_ready: u32,
    pub needs_start: bool,
    pub no_flush: bool,
    /// MODE SENSE ends in a phase error.
    pub mode_sense_breaks: bool,
    /// The next READ CAPACITY is refused with a unit attention.
    pub capacity_refused: bool,
    attention: Option<(u8, u8)>,
}

impl Unit {
    pub fn new(bytes: usize) -> Unit {
        Unit {
            disk: Arc::new(RamDisk::new(bytes)),
            block_size: 512,
            present: true,
            removable: false,
            write_protected: false,
            base: 0,
            not_ready: 0,
            needs_start: false,
            no_flush: false,
            mode_sense_breaks: false,
            capacity_refused: false,
            attention: None,
        }
    }
    fn blocks(&self) -> u64 {
        self.base + self.disk.block_count() * 512 / self.block_size as u64
    }
}

#[derive(Default, Clone, Copy)]
struct Status {
    tag: u32,
    residue: u32,
    status: u8,
}

enum Stage {
    Command,
    In(Vec<u8>, Status),
    InStall(Status),
    Out {
        want: usize,
        got: Vec<u8>,
        lun: usize,
        command: [u8; 16],
        status: Status,
    },
    Status(Status),
}

pub struct StickState {
    pub units: Vec<Unit>,
    /// Applied to the next read or write commands, one each.
    pub faults: VecDeque<Fault>,
    /// Residues are always reported as if nothing had been moved.
    pub lying_residue: bool,
    pub serial: &'static str,
    pub class_resets: u32,
    pub port_resets: u32,
    pub flushes: u32,
    /// Operation codes seen.
    pub commands: Vec<u8>,
    /// Lengths in blocks of the reads and writes.
    pub lengths: Vec<u32>,
    stage: Stage,
    sense: (u8, u8, u8),
    wedged: bool,
    silent: bool,
    dead: bool,
    fault: Option<Fault>,
    sense_lost: bool,
}

impl StickState {
    /// The medium of a unit was taken out or put in.
    pub fn set_medium(&mut self, lun: usize, disk: Option<Arc<RamDisk>>) {
        let u = &mut self.units[lun];
        match disk {
            Some(d) => {
                u.disk = d;
                u.present = true;
                u.attention = Some((0x28, 0));
            }
            None => u.present = false,
        }
    }
}

pub struct Stick {
    pub speed: Speed,
    pub state: Arc<Mutex<StickState>>,
    /// Get Max LUN is refused.
    pub no_max_lun: bool,
    /// The only language the strings are there in.
    pub language: u16,
}

impl Stick {
    pub fn new(speed: Speed, units: Vec<Unit>) -> Stick {
        Stick {
            speed,
            no_max_lun: false,
            language: 0x0409,
            state: Arc::new(Mutex::new(StickState {
                units,
                faults: VecDeque::new(),
                lying_residue: false,
                serial: "0123456789AB",
                class_resets: 0,
                port_resets: 0,
                flushes: 0,
                commands: Vec::new(),
                lengths: Vec::new(),
                stage: Stage::Command,
                sense: (0, 0, 0),
                wedged: false,
                silent: false,
                dead: false,
                fault: None,
                sense_lost: false,
            })),
        }
    }

    fn disk_io(u: &Unit, command: &[u8; 16]) -> Option<(u64, u32)> {
        let (lba, n) = match command[0] {
            0x28 | 0x2A => (
                u32::from_be_bytes(command[2..6].try_into().unwrap()) as u64,
                u16::from_be_bytes(command[7..9].try_into().unwrap()) as u32,
            ),
            _ => (
                u64::from_be_bytes(command[2..10].try_into().unwrap()),
                u32::from_be_bytes(command[10..14].try_into().unwrap()),
            ),
        };
        (lba >= u.base && lba + n as u64 <= u.blocks()).then(|| (lba - u.base, n))
    }

    /// Runs a command. `Ok` carries the data to send, `Err` the sense.
    fn execute(
        s: &mut StickState,
        lun: usize,
        command: &[u8; 16],
    ) -> Result<Vec<u8>, (u8, u8, u8)> {
        let op = command[0];
        if op == 0x03 && std::mem::take(&mut s.sense_lost) {
            return Err((0, 0, 0));
        }
        let u = &mut s.units[lun];
        if op == 0x03 {
            let (k, a, q) = std::mem::take(&mut s.sense);
            let mut d = vec![0u8; 18];
            d[0] = 0x70;
            d[2] = k;
            d[7] = 10;
            d[12] = a;
            d[13] = q;
            return Ok(d);
        }
        if op == 0x12 {
            let mut d = vec![0u8; 36];
            d[1] = if u.removable { 0x80 } else { 0 };
            d[2] = 6;
            d[4] = 31;
            d[8..16].copy_from_slice(b"Ferrite ");
            d[16..32].copy_from_slice(b"Test stick      ");
            d[32..36].copy_from_slice(b"1.00");
            return Ok(d);
        }
        if let Some((a, q)) = u.attention.take() {
            return Err((6, a, q));
        }
        if !u.present {
            return Err((2, 0x3A, 0));
        }
        match op {
            0x00 => {
                if u.needs_start {
                    Err((2, 4, 2))
                } else if u.not_ready > 0 {
                    u.not_ready -= 1;
                    Err((2, 4, 1))
                } else {
                    Ok(vec![])
                }
            }
            0x1B => {
                u.needs_start = false;
                Ok(vec![])
            }
            0x1A => Ok(vec![3, 0, if u.write_protected { 0x80 } else { 0 }, 0]),
            0x25 if std::mem::take(&mut u.capacity_refused) => Err((6, 0x29, 0)),
            0x25 => {
                let last = u32::try_from(u.blocks() - 1).unwrap_or(u32::MAX);
                let mut d = last.to_be_bytes().to_vec();
                d.extend(u.block_size.to_be_bytes());
                Ok(d)
            }
            0x9E => {
                let mut d = (u.blocks() - 1).to_be_bytes().to_vec();
                d.extend(u.block_size.to_be_bytes());
                d.resize(32, 0);
                Ok(d)
            }
            0x35 => {
                if u.no_flush {
                    Err((5, 0x20, 0))
                } else {
                    s.flushes += 1;
                    Ok(vec![])
                }
            }
            0x28 | 0x88 => {
                let (lba, n) = Self::disk_io(u, command).ok_or((5, 0x21, 0))?;
                s.lengths.push(n);
                let per = u.block_size as u64 / 512;
                let mut d = vec![0; n as usize * u.block_size as usize];
                u.disk
                    .read_blocks(lba * per, &mut d)
                    .map_err(|_| (3, 0x11, 0))?;
                Ok(d)
            }
            _ => Err((5, 0x20, 0)),
        }
    }

    fn fail(s: &mut StickState, sense: (u8, u8, u8), mut status: Status, input: bool) {
        s.sense = sense;
        status.status = 1;
        s.stage = if input && status.residue > 0 {
            Stage::InStall(status)
        } else {
            Stage::Status(status)
        };
    }

    fn command_block(s: &mut StickState, data: &[u8]) -> Answer {
        if data.len() != 31 || data[..4] != *b"USBC" {
            s.wedged = true;
            return Answer::Stall;
        }
        let tag = u32::from_le_bytes(data[4..8].try_into().unwrap());
        let length = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        let input = data[12] & 0x80 != 0;
        let lun = data[13] as usize;
        let mut command = [0u8; 16];
        command.copy_from_slice(&data[15..31]);
        if lun >= s.units.len() {
            s.wedged = true;
            return Answer::Stall;
        }
        s.commands.push(command[0]);
        let io = matches!(command[0], 0x28 | 0x2A | 0x88 | 0x8A);
        s.fault = if io {
            s.faults.pop_front()
        } else if command[0] == 0x1A && s.units[lun].mode_sense_breaks {
            Some(Fault::PhaseError)
        } else {
            None
        };
        let status = Status {
            tag,
            residue: length as u32,
            status: 0,
        };
        match s.fault {
            Some(Fault::StallCommand) => {
                s.wedged = true;
                return Answer::Stall;
            }
            Some(Fault::Silence) => s.silent = true,
            Some(Fault::Dead) => s.dead = true,
            _ => {}
        }
        let forced = match s.fault {
            Some(Fault::StallData) => Some((3, 0x11, 0)),
            Some(Fault::MediumError) => Some((3, 0x0C, 0)),
            Some(Fault::UnitAttention) => Some((6, 0x29, 0)),
            Some(Fault::WriteProtected) => Some((7, 0x27, 0)),
            Some(Fault::MediumChanged) => Some((6, 0x28, 0)),
            Some(Fault::SenseLost) => {
                s.sense_lost = true;
                Some((0, 0, 0))
            }
            _ => None,
        };
        if let Some(sense) = forced {
            if input {
                Self::fail(s, sense, status, true);
            } else {
                s.sense = sense;
                s.stage = Stage::Out {
                    want: length,
                    got: Vec::new(),
                    lun,
                    command,
                    status: Status {
                        status: 1,
                        // All data is taken before the command fails.
                        residue: if s.sense_lost { 0 } else { length as u32 },
                        ..status
                    },
                };
            }
            return Answer::Data(vec![]);
        }
        if !input && length > 0 {
            s.stage = Stage::Out {
                want: length,
                got: Vec::new(),
                lun,
                command,
                status,
            };
            return Answer::Data(vec![]);
        }
        match Self::execute(s, lun, &command) {
            Ok(mut d) => {
                d.truncate(length);
                let mut status = status;
                if s.fault == Some(Fault::ShortData) {
                    d.truncate(d.len() / 2);
                }
                status.residue = (length - d.len()) as u32;
                if s.fault == Some(Fault::PhaseError) {
                    status.status = 2;
                }
                if s.lying_residue && io {
                    status.residue = length as u32;
                }
                s.stage = if length == 0 {
                    Stage::Status(status)
                } else if s.fault == Some(Fault::StatusInDataStage) {
                    status.residue = length as u32;
                    Stage::Status(status)
                } else {
                    Stage::In(d, status)
                };
            }
            Err(sense) => Self::fail(s, sense, status, input),
        }
        Answer::Data(vec![])
    }

    fn status_bytes(s: &mut StickState, status: Status) -> Vec<u8> {
        let mut d = b"USBS".to_vec();
        d.extend(status.tag.to_le_bytes());
        d.extend(status.residue.to_le_bytes());
        d.push(status.status);
        match s.fault {
            Some(Fault::BadSignature) => d[0] = 0,
            Some(Fault::BadTag) => d[4] ^= 0xFF,
            Some(Fault::ShortStatus) => d.truncate(9),
            Some(Fault::PhaseError) => s.wedged = true,
            _ => {}
        }
        d
    }
}

impl Function for Stick {
    fn speed(&self) -> Speed {
        self.speed
    }
    fn device_descriptor(&self) -> Vec<u8> {
        device(self.speed, 0x0781, 0x5581)
    }
    fn intercept(&mut self, setup: Setup) -> Option<Answer> {
        let string = setup.request_type == 0x80 && setup.request == 6 && setup.value >> 8 == 3;
        (string && setup.value as u8 != 0 && setup.index != self.language).then_some(Answer::Stall)
    }
    fn string(&self, index: u8) -> Option<Vec<u8>> {
        match index {
            0 => {
                let l = self.language.to_le_bytes();
                Some(vec![4, 3, l[0], l[1]])
            }
            1 => Some(string_descriptor("Ferrite")),
            2 => Some(string_descriptor("Test stick")),
            3 => Some(string_descriptor(self.state.lock().unwrap().serial)),
            _ => None,
        }
    }
    fn configuration(&self, index: u8) -> Option<Vec<u8>> {
        if index != 0 {
            return None;
        }
        let mps: u16 = match self.speed {
            Speed::Super | Speed::SuperPlus => 1024,
            Speed::High => 512,
            _ => 64,
        };
        let m = mps.to_le_bytes();
        let ss = self.speed >= Speed::Super;
        let mut body = vec![9, 4, 0, 0, 2, 8, 6, 0x50, 0];
        for address in [0x81u8, 0x02] {
            body.extend([7, 5, address, 2, m[0], m[1], 0]);
            if ss {
                body.extend([6, 0x30, 15, 0, 0, 0]);
            }
        }
        Some(configuration(&body, 1))
    }
    fn control(&mut self, setup: Setup, _out: &[u8]) -> Answer {
        let mut s = self.state.lock().unwrap();
        match (setup.request_type, setup.request) {
            (0xA1, 0xFE) if !self.no_max_lun => Answer::Data(vec![s.units.len() as u8 - 1]),
            (0x21, 0xFF) => {
                s.class_resets += 1;
                s.stage = Stage::Command;
                s.wedged = false;
                s.silent = false;
                s.fault = None;
                if s.dead {
                    return Answer::Error;
                }
                Answer::Data(vec![])
            }
            _ => Answer::Stall,
        }
    }
    fn bulk_out(&mut self, endpoint: u8, data: &[u8]) -> Answer {
        assert_eq!(endpoint, 0x02);
        let mut guard = self.state.lock().unwrap();
        let s = &mut *guard;
        if s.dead {
            return Answer::Silence;
        }
        if s.wedged {
            return Answer::Stall;
        }
        match std::mem::replace(&mut s.stage, Stage::Command) {
            Stage::Command => Self::command_block(s, data),
            Stage::Out {
                want,
                mut got,
                lun,
                command,
                mut status,
            } => {
                if s.silent {
                    return Answer::Silence;
                }
                got.extend_from_slice(data);
                if got.len() < want {
                    s.stage = Stage::Out {
                        want,
                        got,
                        lun,
                        command,
                        status,
                    };
                    return Answer::Data(vec![]);
                }
                if status.status == 0 {
                    let u = &mut s.units[lun];
                    let io = Self::disk_io(u, &command);
                    match io {
                        Some((lba, n)) if u.present && !u.write_protected => {
                            let per = u.block_size as u64 / 512;
                            assert_eq!(got.len(), n as usize * u.block_size as usize);
                            let take = if s.fault == Some(Fault::ShortData) {
                                got.len() / 2
                            } else {
                                got.len()
                            };
                            u.disk
                                .write_blocks(lba * per, &got[..take / 512 * 512])
                                .unwrap();
                            status.residue = (want - take) as u32;
                            s.lengths.push(n);
                        }
                        _ => {
                            status.status = 1;
                            s.sense = (7, 0x27, 0);
                        }
                    }
                    if s.fault == Some(Fault::PhaseError) {
                        status.status = 2;
                    }
                    if s.lying_residue {
                        status.residue = want as u32;
                    }
                }
                s.stage = Stage::Status(status);
                Answer::Data(vec![])
            }
            other => {
                s.stage = other;
                s.wedged = true;
                Answer::Stall
            }
        }
    }
    fn bulk_in(&mut self, endpoint: u8, max: usize) -> Answer {
        assert_eq!(endpoint, 0x81);
        let mut guard = self.state.lock().unwrap();
        let s = &mut *guard;
        if s.dead || s.silent {
            return Answer::Silence;
        }
        if s.wedged && s.fault != Some(Fault::PhaseError) {
            return Answer::Stall;
        }
        match std::mem::replace(&mut s.stage, Stage::Command) {
            Stage::In(d, status) => {
                s.stage = Stage::Status(status);
                assert!(d.len() <= max, "device would babble");
                Answer::Data(d)
            }
            Stage::InStall(status) => {
                s.stage = Stage::Status(status);
                Answer::Stall
            }
            Stage::Status(status) => match s.fault {
                Some(Fault::StallStatusOnce) => {
                    s.fault = None;
                    s.stage = Stage::Status(status);
                    Answer::Stall
                }
                Some(Fault::StallStatusAlways) => {
                    s.stage = Stage::Status(status);
                    s.wedged = true;
                    Answer::Stall
                }
                Some(Fault::EmptyPacketFirst) => {
                    s.fault = None;
                    s.stage = Stage::Status(status);
                    Answer::Data(vec![])
                }
                _ => Answer::Data(Self::status_bytes(s, status)),
            },
            other => {
                s.stage = other;
                Answer::Silence
            }
        }
    }
    fn bus_reset(&mut self) {
        let mut s = self.state.lock().unwrap();
        s.port_resets += 1;
        s.stage = Stage::Command;
        s.wedged = false;
        s.silent = false;
        s.dead = false;
        s.fault = None;
    }
}

/// Devices that misbehave.
pub struct Broken {
    inner: Option<Box<dyn Function>>,
    /// Device descriptor requests that still fail.
    failures: u32,
    hung: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl Broken {
    /// Answers nothing at all.
    pub fn silent() -> Broken {
        Broken {
            inner: None,
            failures: 0,
            hung: None,
        }
    }
    pub fn flaky(inner: impl Function + 'static, failures: u32) -> Broken {
        Broken {
            inner: Some(Box::new(inner)),
            failures,
            hung: None,
        }
    }
    /// A hub with no ports in use that can be made to hang. A reset cures it.
    pub fn hub(hung: Arc<std::sync::atomic::AtomicBool>) -> Broken {
        Broken {
            inner: None,
            failures: 0,
            hung: Some(hung),
        }
    }
    fn is_hung(&self) -> bool {
        self.hung
            .as_ref()
            .is_some_and(|h| h.load(std::sync::atomic::Ordering::Relaxed))
    }
}

impl Function for Broken {
    fn speed(&self) -> Speed {
        self.inner.as_ref().map_or(Speed::High, |i| i.speed())
    }
    fn device_descriptor(&self) -> Vec<u8> {
        match &self.inner {
            Some(i) => i.device_descriptor(),
            None => vec![18, 1, 0, 2, 9, 0, 1, 64, 0x34, 0x12, 1, 0, 0, 1, 0, 0, 0, 1],
        }
    }
    fn string(&self, index: u8) -> Option<Vec<u8>> {
        self.inner.as_ref().and_then(|i| i.string(index))
    }
    fn configuration(&self, index: u8) -> Option<Vec<u8>> {
        match &self.inner {
            Some(i) => i.configuration(index),
            None => Some(configuration(
                &[9, 4, 0, 0, 1, 9, 0, 0, 0, 7, 5, 0x81, 3, 1, 0, 12],
                1,
            )),
        }
    }
    fn intercept(&mut self, setup: Setup) -> Option<Answer> {
        if self.hung.is_some() {
            if self.is_hung() {
                return Some(Answer::Silence);
            }
            return match (setup.request_type, setup.request) {
                (0xA0, 6) => Some(Answer::Data(vec![9, 0x29, 2, 0, 0, 50, 0, 0, 0xFF])),
                (0xA3, 0) => Some(Answer::Data(vec![0, 1, 0, 0])),
                (0x23, _) => Some(Answer::Data(vec![])),
                _ => None,
            };
        }
        if self.inner.is_none() {
            return Some(Answer::Silence);
        }
        if self.failures > 0 && setup.request == 6 && setup.value >> 8 == 1 {
            self.failures -= 1;
            return Some(Answer::Error);
        }
        None
    }
    fn control(&mut self, setup: Setup, out: &[u8]) -> Answer {
        match &mut self.inner {
            Some(i) => i.control(setup, out),
            None => Answer::Stall,
        }
    }
    fn interrupt_in(&mut self, endpoint: u8) -> Option<Answer> {
        self.inner.as_mut().and_then(|i| i.interrupt_in(endpoint))
    }
    fn bus_reset(&mut self) {
        if let Some(h) = &self.hung {
            h.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// A stick with a keyboard on the same device, as some security keys and card readers are.
pub struct Composite {
    pub stick: Stick,
    pub hid: Hid,
}

impl Composite {
    pub fn new() -> Composite {
        let mut hid = Hid::keyboard();
        hid.speed = Speed::High;
        // Its interface number is 1.
        hid.interfaces.insert(0, hid.interfaces[0].clone());
        Composite {
            stick: Stick::new(Speed::High, vec![Unit::new(1 << 20)]),
            hid,
        }
    }
}

impl Function for Composite {
    fn speed(&self) -> Speed {
        Speed::High
    }
    fn device_descriptor(&self) -> Vec<u8> {
        self.stick.device_descriptor()
    }
    fn string(&self, index: u8) -> Option<Vec<u8>> {
        self.stick.string(index)
    }
    fn configuration(&self, index: u8) -> Option<Vec<u8>> {
        if index != 0 {
            return None;
        }
        let mut body = self.stick.configuration(0)?.split_off(9);
        let len = (QEMU_KEYBOARD.len() as u16).to_le_bytes();
        body.extend([9, 4, 1, 0, 1, 3, 1, 1, 0]);
        body.extend([9, 0x21, 0x11, 0x01, 0, 1, 0x22, len[0], len[1]]);
        body.extend([7, 5, 0x83, 3, 8, 0, 10]);
        Some(configuration(&body, 2))
    }
    fn control(&mut self, setup: Setup, out: &[u8]) -> Answer {
        if setup.index == 1 {
            self.hid.control(setup, out)
        } else {
            self.stick.control(setup, out)
        }
    }
    fn bulk_in(&mut self, endpoint: u8, max: usize) -> Answer {
        self.stick.bulk_in(endpoint, max)
    }
    fn bulk_out(&mut self, endpoint: u8, data: &[u8]) -> Answer {
        self.stick.bulk_out(endpoint, data)
    }
    fn interrupt_in(&mut self, endpoint: u8) -> Option<Answer> {
        self.hid.interrupt_in(endpoint)
    }
    fn bus_reset(&mut self) {
        self.hid.state.lock().unwrap().protocol = None;
        self.stick.bus_reset();
    }
}
