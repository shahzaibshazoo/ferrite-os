//! A model of the two controllers and of an SD card.
//!
//! It works on its own clock: commands, data blocks, programming and resets all
//! take time. It loses register writes that come too quickly the way the Arasan
//! block does, accepts only 32 bit access, and the card only answers when it is
//! clocked, wired and addressed correctly.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use fe_hal::{DmaRegion, Env, Level, Mmio};
use fe_sd::{Config, HostKind};

pub const BASE_HZ: u32 = 100_000_000;

/// What one access to the bus costs.
const ACCESS_NS: u64 = 100;

const CC: u32 = 1 << 0;
const TC: u32 = 1 << 1;
const BWR: u32 = 1 << 4;
const BRR: u32 = 1 << 5;
const CTO: u32 = 1 << 16;
const CCRC: u32 = 1 << 17;
const DTO: u32 = 1 << 20;
const DCRC: u32 = 1 << 21;

// Card states as in the card status.
const IDLE: u32 = 0;
const READY: u32 = 1;
const IDENT: u32 = 2;
const STBY: u32 = 3;
const TRAN: u32 = 4;
const DATA: u32 = 5;
const RCV: u32 = 6;
const PRG: u32 = 7;

pub struct Card {
    /// Answers CMD8.
    pub version2: bool,
    pub high_capacity: bool,
    /// Says in the OCR that it takes byte addresses, whatever its CSD says.
    pub denies_block_addresses: bool,
    pub blocks: u64,
    pub store: BTreeMap<u64, [u8; 512]>,
    pub cmd23: bool,
    pub can_switch: bool,
    pub four_bit: bool,
    pub csd_protect: bool,
    pub locked: bool,
    pub serial: u32,
    /// Time from the first ACMD41 until the card reports ready. `u64::MAX` for never.
    pub power_up_ns: u64,
    /// Addresses handed out by CMD3, the last one repeats.
    pub addresses: Vec<u16>,

    pub state: u32,
    pub rca: u16,
    pub high_speed: bool,
    pub wide: bool,
    app: bool,
    errors: u32,
    ready_at: Option<u64>,
    busy_until: u64,
    block_count: u32,
    cursor: u64,
    /// Blocks left when CMD23 was used.
    remaining: Option<u32>,
    register: Vec<u8>,
}

enum Reply {
    Silent,
    Short(u32),
    Long(u128),
}

impl Card {
    pub fn new(blocks: u64) -> Card {
        Card {
            version2: true,
            high_capacity: true,
            denies_block_addresses: false,
            blocks,
            store: BTreeMap::new(),
            cmd23: true,
            can_switch: true,
            four_bit: true,
            csd_protect: false,
            locked: false,
            serial: 0x1234_ABCD,
            power_up_ns: 30_000_000,
            addresses: vec![0xB368],
            state: IDLE,
            rca: 0,
            high_speed: false,
            wide: false,
            app: false,
            errors: 0,
            ready_at: None,
            busy_until: 0,
            block_count: 0,
            cursor: 0,
            remaining: None,
            register: Vec::new(),
        }
    }

    /// A 2 GB class card of the first generation or later, byte addressed.
    pub fn standard(blocks: u64, version2: bool) -> Card {
        Card {
            high_capacity: false,
            version2,
            cmd23: false,
            ..Card::new(blocks)
        }
    }

    /// Forget everything a power cycle forgets.
    pub fn power_cycle(&mut self) {
        self.state = IDLE;
        self.rca = 0;
        self.high_speed = false;
        self.wide = false;
        self.app = false;
        self.errors = 0;
        self.ready_at = None;
        self.busy_until = 0;
        self.remaining = None;
    }

    fn cid(&self) -> u128 {
        let mut name = 0u128;
        for b in *b"SD32G" {
            name = (name << 8) | u128::from(b);
        }
        (0x1Bu128 << 120)
            | (u128::from(u16::from_be_bytes(*b"SM")) << 104)
            | (name << 64)
            | (0x30u128 << 56)
            | (u128::from(self.serial) << 24)
            | (((23 << 4) | 11) << 8)
            | 1
    }

    fn csd(&self) -> u128 {
        let classes: u128 = if self.can_switch { 0x5B5 } else { 0x1B5 };
        let mut csd = (0x32u128 << 96) | (classes << 84) | 1;
        if self.high_capacity {
            let size = self.blocks / 1024 - 1;
            csd |= (1u128 << 126) | (9 << 80) | (u128::from(size) << 48);
        } else {
            let size = self.blocks / 512 - 1;
            assert!(size < 4096 && self.blocks.is_multiple_of(512));
            csd |= (9u128 << 80) | (u128::from(size) << 62) | (7 << 47);
        }
        if self.csd_protect {
            csd |= 1 << 12;
        }
        csd
    }

    fn status(&mut self) -> u32 {
        let mut s = self.errors | (self.state << 9);
        if self.state != PRG && self.state != RCV {
            s |= 1 << 8;
        }
        if self.app {
            s |= 1 << 5;
        }
        if self.locked {
            s |= 1 << 25;
        }
        self.errors = 0;
        s
    }

    fn settle(&mut self, now: u64) {
        if self.state == PRG && now >= self.busy_until {
            self.state = TRAN;
        }
    }

    fn illegal(&mut self) -> Reply {
        self.errors |= 1 << 22;
        Reply::Silent
    }

    fn command(&mut self, index: u8, arg: u32, hz: u32, now: u64) -> Reply {
        self.settle(now);
        // Identification must happen at no more than 400 kHz.
        if matches!(self.state, IDLE | READY | IDENT) && hz > 400_000 {
            return Reply::Silent;
        }
        let app = std::mem::take(&mut self.app);
        let mine = (arg >> 16) as u16 == self.rca;
        let before = self.state;
        let r1 = |c: &mut Card| {
            let now_state = c.state;
            c.state = before;
            let s = c.status();
            c.state = now_state;
            Reply::Short(s)
        };
        match (app, index) {
            (_, 0) => {
                self.state = IDLE;
                self.rca = 0;
                self.high_speed = false;
                self.wide = false;
                self.errors = 0;
                self.ready_at = None;
                Reply::Silent
            }
            (_, 8) if self.state == IDLE => {
                if self.version2 {
                    Reply::Short(arg & 0xFFF)
                } else {
                    self.illegal()
                }
            }
            (_, 55) if mine => {
                self.app = true;
                r1(self)
            }
            (true, 41) if self.state == IDLE || self.state == READY => {
                let at = *self
                    .ready_at
                    .get_or_insert(now.saturating_add(self.power_up_ns));
                let mut ocr = 0x00FF_8000u32;
                // A high capacity card waits for a host that sends HCS.
                if now >= at && (!self.high_capacity || arg & (1 << 30) != 0) {
                    ocr |= 1 << 31;
                    if self.high_capacity && !self.denies_block_addresses {
                        ocr |= 1 << 30;
                    }
                    self.state = READY;
                }
                Reply::Short(ocr)
            }
            (false, 2) if self.state == READY => {
                self.state = IDENT;
                Reply::Long(self.cid())
            }
            (false, 3) if self.state == IDENT || self.state == STBY => {
                self.state = STBY;
                self.rca = if self.addresses.len() > 1 {
                    self.addresses.remove(0)
                } else {
                    self.addresses[0]
                };
                Reply::Short((u32::from(self.rca) << 16) | (before << 9))
            }
            (false, 9) if self.state == STBY && mine => Reply::Long(self.csd()),
            (false, 7) => {
                if mine && self.state == STBY {
                    self.state = TRAN;
                    r1(self)
                } else {
                    if !mine && self.state == TRAN {
                        self.state = STBY;
                    }
                    Reply::Silent
                }
            }
            (false, 13) if mine && self.state >= STBY => r1(self),
            (false, 16) if self.state == TRAN => {
                if arg != 512 {
                    self.errors |= 1 << 29;
                }
                r1(self)
            }
            (true, 6) if self.state == TRAN => {
                self.wide = arg == 2;
                r1(self)
            }
            (true, 51) if self.state == TRAN => {
                let mut scr = vec![0u8; 8];
                scr[0] = 0x02;
                scr[1] = if self.four_bit { 0x35 } else { 0x31 };
                scr[2] = 0x80;
                scr[3] = if self.cmd23 { 0x02 } else { 0 };
                self.send(scr);
                r1(self)
            }
            (false, 6) if self.state == TRAN && self.can_switch => {
                let mut s = vec![0u8; 64];
                s[1] = 100;
                s[13] = 0x03;
                if arg & 0xF == 1 {
                    s[16] = 1;
                    if arg & (1 << 31) != 0 {
                        self.high_speed = true;
                    }
                }
                self.send(s);
                r1(self)
            }
            (false, 23) if self.state == TRAN && self.cmd23 => {
                self.block_count = arg;
                r1(self)
            }
            (false, 17 | 18 | 24 | 25) if self.state == TRAN => {
                let address = u64::from(arg);
                let block = if self.high_capacity {
                    address
                } else {
                    address / 512
                };
                if block >= self.blocks || (!self.high_capacity && !address.is_multiple_of(512)) {
                    self.errors |= 1 << 31;
                    return r1(self);
                }
                self.cursor = block;
                let multi = index == 18 || index == 25;
                let count = std::mem::take(&mut self.block_count);
                self.remaining = if !multi {
                    Some(1)
                } else {
                    (count != 0).then_some(count)
                };
                self.state = if index < 24 { DATA } else { RCV };
                self.register.clear();
                r1(self)
            }
            (false, 12) if self.state == DATA => {
                self.state = TRAN;
                r1(self)
            }
            (false, 12) if self.state == RCV => {
                self.state = PRG;
                r1(self)
            }
            _ => self.illegal(),
        }
    }

    fn send(&mut self, data: Vec<u8>) {
        self.register = data;
        self.state = DATA;
    }

    /// The next block on the data lines, `None` when the card sends nothing.
    fn read_block(&mut self) -> Option<Vec<u8>> {
        if self.state != DATA {
            return None;
        }
        if !self.register.is_empty() {
            self.state = TRAN;
            return Some(std::mem::take(&mut self.register));
        }
        if self.cursor >= self.blocks {
            return None;
        }
        let block = self
            .store
            .get(&self.cursor)
            .map_or(vec![0; 512], |b| b.to_vec());
        self.cursor += 1;
        self.step();
        Some(block)
    }

    fn write_block(&mut self, data: &[u8], now: u64, program_ns: u64) -> bool {
        if self.state != RCV || self.cursor >= self.blocks || data.len() != 512 {
            return false;
        }
        let mut b = [0; 512];
        b.copy_from_slice(data);
        self.store.insert(self.cursor, b);
        self.cursor += 1;
        self.busy_until = now.saturating_add(program_ns);
        self.step();
        true
    }

    fn step(&mut self) {
        if let Some(r) = &mut self.remaining {
            *r -= 1;
            if *r == 0 {
                self.remaining = None;
                self.state = if self.state == RCV { PRG } else { TRAN };
            }
        }
    }
}

#[derive(Default)]
pub struct Faults {
    /// Data blocks that arrive or leave with a bad checksum.
    pub crc_blocks: u32,
    /// Read commands after which no data comes.
    pub silent_reads: u32,
    /// Responses with a bad checksum.
    pub crc_responses: u32,
    /// Data is only clean up to this SD clock.
    pub max_clean_hz: Option<u32>,
    /// Pull the card after this many more data blocks.
    pub remove_after_blocks: Option<u32>,
    /// Reset bits never clear.
    pub dead_controller: bool,
    /// Commands never finish.
    pub deaf_controller: bool,
    /// CMD23 is announced but does nothing.
    pub broken_cmd23: bool,
    /// Error bits in the answer to the next automatic CMD12.
    pub stop_errors: u32,
    /// How many more automatic CMD12 after that one report the same.
    pub stop_error_repeats: u32,
    /// The SCR can not be read, for this many tries.
    pub scr_failures: u32,
}

struct Transfer {
    read: bool,
    size: usize,
    left: u32,
    auto_stop: bool,
    buffer: Vec<u8>,
    position: usize,
    ready: bool,
    next_at: u64,
    end_at: Option<u64>,
    fail_at: Option<(u64, u32)>,
}

struct State {
    ns: u64,
    kind: HostKind,
    version: u32,
    block: u32,
    argument: u32,
    command: u32,
    response: [u32; 4],
    host_control: u32,
    clock: u32,
    status: u32,
    status_enable: u32,
    signal_enable: u32,
    stable_at: u64,
    reset_done_at: u64,
    pending: Option<(u64, u32)>,
    transfer: Option<Transfer>,
    busy_until: Option<u64>,
    card: Option<Card>,
    /// The card that was pulled, to put it back later.
    pulled: Option<Card>,
    faults: Faults,
    write_protect: bool,
    last_write: Option<u64>,
    lost_writes: u64,
    accesses: u64,
    violations: Vec<String>,
    commands: Vec<(u8, u32)>,
    read_ns: u64,
    program_ns: u64,
}

impl State {
    fn divided_hz(&self) -> u32 {
        let n = ((self.clock >> 8) & 0xFF) | (((self.clock >> 6) & 3) << 8);
        if n == 0 { BASE_HZ } else { BASE_HZ / (2 * n) }
    }

    fn sd_hz(&self) -> u32 {
        if self.clock & 0b101 == 0b101 && self.ns >= self.stable_at {
            self.divided_hz()
        } else {
            0
        }
    }

    fn raise(&mut self, bits: u32) {
        self.status |= bits & self.status_enable;
    }

    fn block_ns(&self, bytes: usize) -> u64 {
        let width = if self.host_control & 2 != 0 { 4 } else { 1 };
        (bytes as u64 * 8 / width + 20) * 1_000_000_000 / u64::from(self.sd_hz().max(1))
    }

    fn clean(&mut self) -> bool {
        let hz = self.sd_hz();
        let Some(card) = &self.card else { return true };
        let wide = self.host_control & 2 != 0;
        if wide != card.wide || (hz > 25_000_000 && !card.high_speed) {
            return false;
        }
        if self.faults.max_clean_hz.is_some_and(|m| hz > m) {
            return false;
        }
        if self.faults.crc_blocks > 0 {
            self.faults.crc_blocks -= 1;
            return false;
        }
        true
    }

    fn count_block(&mut self) {
        if let Some(n) = &mut self.faults.remove_after_blocks {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.faults.remove_after_blocks = None;
                self.pulled = self.card.take();
            }
        }
    }

    /// Let everything happen that is due.
    fn tick(&mut self) {
        let now = self.ns;
        if let Some(card) = &mut self.card {
            card.settle(now);
        }
        if let Some((at, bits)) = self.pending
            && now >= at
        {
            self.pending = None;
            self.raise(bits);
            if bits == CC {
                self.after_command(now);
            }
        }
        if self.busy_until.is_some_and(|at| now >= at) {
            self.busy_until = None;
            self.raise(TC);
        }
        let Some(mut t) = self.transfer.take() else {
            return;
        };
        if let Some((at, bits)) = t.fail_at {
            if now >= at {
                t.fail_at = None;
                self.raise(bits);
            }
        } else if !t.ready && t.end_at.is_none() && t.left > 0 && now >= t.next_at {
            self.next_block(&mut t, now);
        }
        match t.end_at {
            Some(at) if now >= at => {
                self.raise(TC);
                if t.auto_stop {
                    let hz = self.sd_hz();
                    let errors = if self.faults.stop_error_repeats > 0 {
                        self.faults.stop_error_repeats -= 1;
                        self.faults.stop_errors
                    } else {
                        std::mem::take(&mut self.faults.stop_errors)
                    };
                    if let Some(card) = &mut self.card {
                        card.errors |= errors;
                    }
                    if let Some(card) = &mut self.card
                        && let Reply::Short(status) = card.command(12, 0, hz, now)
                    {
                        self.response[3] = status;
                        self.commands.push((12, 0));
                    }
                }
            }
            _ => self.transfer = Some(t),
        }
    }

    fn next_block(&mut self, t: &mut Transfer, now: u64) {
        if t.read {
            // A pulled card leaves the lines high, so nothing arrives.
            let data = self.card.as_mut().and_then(Card::read_block);
            let Some(data) = data else {
                t.fail_at = Some((now + 100_000_000, DTO));
                return;
            };
            if data.len() != t.size {
                self.violations.push("block size does not match".into());
            }
            if !self.clean() {
                t.fail_at = Some((now, DCRC));
                return;
            }
            t.buffer = data;
            t.buffer.resize(t.size, 0xFF);
            t.position = 0;
            t.ready = true;
            self.raise(BRR);
        } else {
            t.buffer.clear();
            t.ready = true;
            self.raise(BWR);
        }
    }

    fn after_command(&mut self, now: u64) {
        if (self.command >> 16) & 3 == 3 && self.command & (1 << 21) == 0 {
            // Busy response: transfer complete follows when the card lets go.
            let busy = self.card.as_ref().map_or(now, |c| c.busy_until);
            self.busy_until = Some(busy.max(now + 2_000));
        }
        if self.command & (1 << 21) == 0 {
            return;
        }
        let read = self.command & (1 << 4) != 0;
        let multi = self.command & (1 << 5) != 0;
        let counted = self.command & (1 << 1) != 0;
        let blocks = self.block >> 16;
        if multi != counted {
            self.violations.push("block count enable is wrong".into());
        }
        let status = self.response[0];
        let refused = status & 0xFD39_8008 != 0;
        let mut t = Transfer {
            read,
            size: (self.block & 0xFFF) as usize,
            left: if multi { blocks } else { 1 },
            auto_stop: self.command & (3 << 2) == 1 << 2,
            buffer: Vec::new(),
            position: 0,
            ready: false,
            next_at: now + if read { self.read_ns } else { 1_000 },
            end_at: None,
            fail_at: None,
        };
        if self.command >> 24 == 51 && self.faults.scr_failures > 0 {
            self.faults.scr_failures -= 1;
            t.fail_at = Some((now + 1_000_000, DTO));
        }
        if self.faults.silent_reads > 0 && read {
            self.faults.silent_reads -= 1;
            t.fail_at = Some((now + 100_000_000, DTO));
        }
        // A refused command moves no data, the controller would wait for ever.
        if refused {
            t.next_at = u64::MAX;
        }
        self.transfer = Some(t);
    }

    fn issue(&mut self) {
        let now = self.ns;
        let index = (self.command >> 24) as u8 & 0x3F;
        let has_data = self.command & (1 << 21) != 0;
        let busy = (self.command >> 16) & 3 == 3;
        if self.pending.is_some() || (self.transfer.is_some() && has_data) {
            self.violations
                .push(format!("command {index} while inhibited"));
            return;
        }
        if busy && self.busy_until.is_some() && index != 12 {
            self.violations.push(format!("command {index} while busy"));
        }
        let hz = self.sd_hz();
        if hz == 0 {
            self.violations
                .push(format!("command {index} without clock"));
            return;
        }
        self.commands.push((index, self.argument));
        if self.faults.deaf_controller {
            self.pending = Some((u64::MAX, CC));
            return;
        }
        let period = 1_000_000_000 / u64::from(hz);
        // Bus power has to be on for the slot of EMMC2.
        let powered = self.kind == HostKind::Arasan || self.host_control & (1 << 8) != 0;
        let argument = self.argument;
        let broken_cmd23 = self.faults.broken_cmd23 && index == 23;
        let reply = match &mut self.card {
            Some(card) if powered => {
                let count = card.block_count;
                let r = card.command(index, argument, hz, now);
                if broken_cmd23 {
                    card.block_count = count;
                }
                r
            }
            _ => Reply::Silent,
        };
        let kind = (self.command >> 16) & 3;
        let time = now + period * if kind == 1 { 200 } else { 104 };
        if kind == 0 {
            self.pending = Some((now + period * 56, CC));
            return;
        }
        match reply {
            Reply::Silent => self.pending = Some((now + period * 112, CTO)),
            _ if self.faults.crc_responses > 0 => {
                self.faults.crc_responses -= 1;
                self.pending = Some((time, CCRC));
            }
            Reply::Short(value) => {
                if kind == 1 {
                    self.violations.push("long response expected".into());
                }
                self.response[0] = value;
                self.pending = Some((time, CC));
            }
            Reply::Long(register) => {
                if kind != 1 {
                    self.violations.push("short response expected".into());
                }
                let held = register >> 8;
                for (i, w) in self.response.iter_mut().enumerate() {
                    *w = (held >> (32 * i)) as u32;
                }
                self.pending = Some((time, CC));
            }
        }
    }

    fn present(&self) -> u32 {
        let mut p = 0x01F0_0000;
        if self.pending.is_some() {
            p |= 1;
        }
        if self.transfer.is_some() || self.busy_until.is_some() {
            p |= 2 | 4;
        }
        if let Some(t) = &self.transfer
            && t.ready
        {
            p |= if t.read { 1 << 11 } else { 1 << 10 };
        }
        if self.card.is_some() {
            p |= 1 << 16;
        }
        if !self.write_protect {
            p |= 1 << 19;
        }
        p
    }

    fn read(&mut self, offset: usize) -> u32 {
        match offset {
            0x04 => self.block,
            0x08 => self.argument,
            0x0C => self.command,
            0x10..=0x1C => self.response[(offset - 0x10) / 4],
            0x20 => self.data_read(),
            0x24 => self.present(),
            0x28 => self.host_control,
            0x2C => {
                let mut v = self.clock;
                if v & 1 != 0 && self.ns >= self.stable_at {
                    v |= 2;
                }
                if !self.faults.dead_controller && self.ns >= self.reset_done_at {
                    self.clock &= !(7 << 24);
                    v &= !(7 << 24);
                }
                v
            }
            0x30 => {
                let errors = self.status & 0xFFFF_0000 != 0;
                self.status | if errors { 1 << 15 } else { 0 }
            }
            0x34 => self.status_enable,
            0x38 => self.signal_enable,
            0xFC => self.version << 16,
            _ => {
                self.violations.push(format!("read of {offset:#x}"));
                0
            }
        }
    }

    fn data_read(&mut self) -> u32 {
        let now = self.ns;
        let gap = self.block_ns(512);
        let Some(t) = self.transfer.as_mut().filter(|t| t.ready && t.read) else {
            self.violations
                .push("data read with nothing to read".into());
            return 0xDEAD_BEEF;
        };
        let mut word = [0; 4];
        word.copy_from_slice(&t.buffer[t.position..t.position + 4]);
        t.position += 4;
        if t.position >= t.size {
            t.ready = false;
            t.left -= 1;
            if t.left == 0 {
                t.end_at = Some(now + 1_000);
            } else {
                t.next_at = now + gap;
            }
            self.count_block();
        }
        u32::from_le_bytes(word)
    }

    fn data_write(&mut self, value: u32) {
        let now = self.ns;
        let clean_needed = self
            .transfer
            .as_ref()
            .is_some_and(|t| t.ready && !t.read && t.buffer.len() + 4 >= t.size);
        let Some(mut t) = self.transfer.take() else {
            self.violations.push("data write without transfer".into());
            return;
        };
        if !t.ready || t.read {
            self.violations.push("data write when not ready".into());
            self.transfer = Some(t);
            return;
        }
        t.buffer.extend_from_slice(&value.to_le_bytes());
        if clean_needed {
            t.ready = false;
            let gap = self.block_ns(t.size);
            let program = self.program_ns;
            if !self.clean() {
                t.fail_at = Some((now + gap, DCRC));
            } else if let Some(card) = &mut self.card {
                if card.write_block(&t.buffer, now + gap, program) {
                    t.left -= 1;
                    let free = card.busy_until;
                    if t.left == 0 {
                        t.end_at = Some(free);
                    } else {
                        t.next_at = now + gap;
                    }
                } else {
                    t.fail_at = Some((now + 100_000_000, DTO));
                }
            } else {
                // No checksum status comes back.
                t.fail_at = Some((now + gap, DCRC));
            }
            self.count_block();
        }
        self.transfer = Some(t);
    }

    fn write(&mut self, offset: usize, value: u32) {
        if offset == 0x20 {
            self.data_write(value);
            return;
        }
        // The clock domain crossing problem: two SD clocks on the Arasan block,
        // and the slow identification clock on EMMC2.
        let hz = self.divided_hz();
        let running = self.clock & 1 != 0;
        let needed = match self.kind {
            HostKind::Arasan if running => 2_000_000_000 / u64::from(hz),
            HostKind::Arasan => 2_000,
            HostKind::Emmc2 if running && hz <= 400_000 => 2_000_000_000 / u64::from(hz),
            HostKind::Emmc2 => 0,
        };
        if self.last_write.is_some_and(|at| self.ns - at < needed) {
            self.lost_writes += 1;
            return;
        }
        self.last_write = Some(self.ns);
        match offset {
            0x04 => {
                if self.transfer.is_some() {
                    self.violations.push("block register during data".into());
                } else {
                    self.block = value;
                }
            }
            0x08 => self.argument = value,
            0x0C => {
                self.command = value;
                self.issue();
            }
            0x28 => self.host_control = value,
            0x2C => self.write_clock(value),
            0x30 => self.status &= !value,
            0x34 => {
                self.status_enable = value;
                self.status &= value;
            }
            0x38 => self.signal_enable = value,
            _ => self.violations.push(format!("write of {offset:#x}")),
        }
    }

    fn write_clock(&mut self, value: u32) {
        let now = self.ns;
        let divider_changed = (value ^ self.clock) & 0xFFC0 != 0;
        if divider_changed && self.clock & 4 != 0 && value & 4 != 0 {
            self.violations
                .push("divider changed with the clock on".into());
        }
        if value & 1 != 0 && (self.clock & 1 == 0 || divider_changed) {
            self.stable_at = now + 100_000;
        }
        self.clock = value;
        if value & (7 << 24) != 0 {
            self.reset_done_at = now + 10_000;
        }
        if value & (1 << 24) != 0 {
            self.clock = value & (7 << 24);
            self.host_control = 0;
            self.status = 0;
            self.status_enable = 0;
            self.signal_enable = 0;
            self.block = 0;
            self.pending = None;
            self.transfer = None;
            self.busy_until = None;
        }
        if value & (1 << 25) != 0 {
            self.pending = None;
            self.status &= !CC;
        }
        if value & (1 << 26) != 0 {
            self.transfer = None;
            self.busy_until = None;
            self.status &= !(TC | BRR | BWR);
        }
    }
}

pub struct Sim {
    state: Mutex<State>,
}

impl Sim {
    pub fn new(kind: HostKind, card: Option<Card>) -> Arc<Sim> {
        Arc::new(Sim {
            state: Mutex::new(State {
                ns: 0,
                kind,
                version: 2,
                block: 0,
                argument: 0,
                command: 0,
                response: [0; 4],
                host_control: 0,
                clock: 0,
                status: 0,
                status_enable: 0,
                signal_enable: 0,
                stable_at: 0,
                reset_done_at: 0,
                pending: None,
                transfer: None,
                busy_until: None,
                card,
                pulled: None,
                faults: Faults::default(),
                write_protect: false,
                last_write: None,
                lost_writes: 0,
                accesses: 0,
                violations: Vec::new(),
                commands: Vec::new(),
                read_ns: 100_000,
                program_ns: 500_000,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn advance(&self, ns: u64) {
        let mut s = self.lock();
        s.ns += ns;
        s.tick();
    }

    fn now_ns(&self) -> u64 {
        self.lock().ns
    }

    fn irq_line(&self) -> bool {
        let s = self.lock();
        s.status & s.signal_enable != 0
    }

    pub fn faults(&self, f: impl FnOnce(&mut Faults)) {
        f(&mut self.lock().faults);
    }

    pub fn card<R>(&self, f: impl FnOnce(&mut Card) -> R) -> R {
        f(self.lock().card.as_mut().expect("card in the slot"))
    }

    pub fn timing(&self, read_ns: u64, program_ns: u64) {
        let mut s = self.lock();
        s.read_ns = read_ns;
        s.program_ns = program_ns;
    }

    /// Host controller version, 1 for 2.00 and 2 for 3.00.
    pub fn version(&self, v: u32) {
        self.lock().version = v;
    }

    pub fn write_protect(&self) {
        self.lock().write_protect = true;
    }

    pub fn remove(&self) {
        let mut s = self.lock();
        s.pulled = s.card.take();
    }

    pub fn insert(&self, card: Card) {
        self.lock().card = Some(card);
    }

    pub fn reinsert(&self) {
        let mut s = self.lock();
        let mut card = s.pulled.take().expect("a pulled card");
        card.power_cycle();
        s.card = Some(card);
    }

    pub fn sd_hz(&self) -> u32 {
        self.lock().sd_hz()
    }

    pub fn high_speed_bit(&self) -> bool {
        self.lock().host_control & 4 != 0
    }

    pub fn lost_writes(&self) -> u64 {
        self.lock().lost_writes
    }

    pub fn accesses(&self) -> u64 {
        self.lock().accesses
    }

    pub fn commands(&self) -> Vec<(u8, u32)> {
        self.lock().commands.clone()
    }

    pub fn clear_commands(&self) {
        self.lock().commands.clear();
    }

    pub fn count(&self, index: u8) -> usize {
        self.lock().commands.iter().filter(|c| c.0 == index).count()
    }

    #[track_caller]
    pub fn assert_well_behaved(&self) {
        let s = self.lock();
        assert_eq!(s.violations, Vec::<String>::new());
        assert_eq!(s.lost_writes, 0, "register writes were lost");
    }
}

/// The register window of one controller.
pub struct Window(pub Arc<Sim>);

impl Mmio for Window {
    fn read32(&self, offset: usize) -> u32 {
        assert!(offset.is_multiple_of(4), "unaligned read of {offset:#x}");
        let mut s = self.0.lock();
        s.ns += ACCESS_NS;
        s.accesses += 1;
        s.tick();
        s.read(offset)
    }
    fn write32(&self, offset: usize, value: u32) {
        assert!(offset.is_multiple_of(4), "unaligned write of {offset:#x}");
        let mut s = self.0.lock();
        s.ns += ACCESS_NS;
        s.accesses += 1;
        s.tick();
        s.write(offset, value);
    }
    fn read8(&self, offset: usize) -> u8 {
        panic!("8 bit read of {offset:#x}");
    }
    fn read16(&self, offset: usize) -> u16 {
        panic!("16 bit read of {offset:#x}");
    }
    fn write8(&self, offset: usize, _: u8) {
        panic!("8 bit write of {offset:#x}");
    }
    fn write16(&self, offset: usize, _: u16) {
        panic!("16 bit write of {offset:#x}");
    }
}

type Handler = Box<dyn Fn() -> bool + Send + Sync>;

/// A kernel that really sleeps: a waiting thread only looks again after a
/// notify or when its time is up.
pub struct Kernel {
    sim: Arc<Sim>,
    pub irq_wired: AtomicBool,
    handler: Mutex<Option<Handler>>,
    notified: AtomicU64,
    pub handled: AtomicU64,
    /// How often a thread asked to sleep.
    pub sleeps: AtomicU64,
    log: Mutex<Vec<(Level, String)>>,
}

impl Kernel {
    pub fn leak(sim: &Arc<Sim>) -> &'static Kernel {
        Box::leak(Box::new(Kernel {
            sim: sim.clone(),
            irq_wired: AtomicBool::new(true),
            handler: Mutex::new(None),
            notified: AtomicU64::new(0),
            handled: AtomicU64::new(0),
            sleeps: AtomicU64::new(0),
            log: Mutex::new(Vec::new()),
        }))
    }

    pub fn on_interrupt(&self, handler: impl Fn() -> bool + Send + Sync + 'static) {
        *self.handler.lock().unwrap() = Some(Box::new(handler));
    }

    pub fn messages(&self, level: Level) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.0 == level)
            .map(|m| m.1.clone())
            .collect()
    }

    fn deliver(&self) {
        if self.irq_wired.load(Ordering::SeqCst)
            && self.sim.irq_line()
            && let Some(h) = self.handler.lock().unwrap().as_ref()
        {
            if h() {
                self.handled.fetch_add(1, Ordering::SeqCst);
            }
            assert!(!self.sim.irq_line(), "the interrupt line stays up");
        }
    }
}

impl Env for Kernel {
    fn now_us(&self) -> u64 {
        self.sim.now_ns() / 1000
    }
    fn delay_us(&self, us: u64) {
        self.sim.advance(us * 1000);
    }
    fn sleep_us(&self, us: u64) {
        self.sim.advance(us * 1000);
        std::thread::yield_now();
    }
    fn dma_alloc(&self, _: usize, _: usize) -> Option<DmaRegion> {
        None
    }
    unsafe fn dma_free(&self, _: DmaRegion) {}
    fn dma_wmb(&self) {}
    fn dma_rmb(&self) {}
    fn log(&self, level: Level, args: fmt::Arguments<'_>) {
        if std::env::var_os("FE_MOCK_LOG").is_some() {
            eprintln!("[{level:?}] {args}");
        }
        self.log.lock().unwrap().push((level, args.to_string()));
    }
    fn block_on(&self, _key: usize, timeout_us: u64, done: &mut dyn FnMut() -> bool) -> bool {
        self.sleeps.fetch_add(1, Ordering::SeqCst);
        let mut seen = self.notified.load(Ordering::SeqCst);
        if done() {
            return true;
        }
        let end = self.now_us() + timeout_us;
        loop {
            self.sim.advance(2_000);
            self.deliver();
            std::thread::yield_now();
            let now = self.notified.load(Ordering::SeqCst);
            if now != seen {
                seen = now;
                if done() {
                    return true;
                }
            }
            if self.now_us() >= end {
                return done();
            }
        }
    }
    fn notify(&self, _key: usize) {
        self.notified.fetch_add(1, Ordering::SeqCst);
    }
}

pub fn config(kind: HostKind) -> Config {
    match kind {
        HostKind::Emmc2 => Config::emmc2(BASE_HZ),
        HostKind::Arasan => Config::arasan(BASE_HZ),
    }
}
