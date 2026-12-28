//! What smoltcp sees as the network card.
//!
//! One smoltcp interface carries both the Ethernet card and the loopback
//! traffic, so that a socket never has to be on two interfaces. Frames for one
//! of our own addresses are queued here and given back as input, everything
//! else goes to the card.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use fe_hal::{NetDevice, NetError};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

/// Largest frame without checksum trailer.
pub(crate) const FRAME_MAX: usize = 1514;
/// Room for anything a card may deliver.
const RX_ROOM: usize = 2048;
/// Above this many queued loopback frames no socket may send.
const LOOP_SOFT: usize = 512;
/// Above this many queued loopback frames further ones are dropped.
const LOOP_HARD: usize = 1024;
/// Frames kept while the transmit ring of the card is full.
const BACKLOG_SOFT: usize = 16;
const BACKLOG_HARD: usize = 64;
const SPARE: usize = 64;

pub(crate) const ETH_HEADER: usize = 14;
pub(crate) const ETHERTYPE_IPV4: u16 = 0x0800;
pub(crate) const ETHERTYPE_ARP: u16 = 0x0806;
pub(crate) const ARP_REQUEST: u16 = 1;
pub(crate) const ARP_REPLY: u16 = 2;

/// An ARP message for IPv4 over Ethernet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Arp {
    pub operation: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: Ipv4Addr,
    pub target_mac: [u8; 6],
    pub target_ip: Ipv4Addr,
}

fn ip_at(bytes: &[u8], at: usize) -> Ipv4Addr {
    Ipv4Addr::new(bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3])
}

impl Arp {
    /// Read the message of a whole Ethernet frame, or `None` if it is not one.
    pub fn parse(frame: &[u8]) -> Option<Arp> {
        let body = frame.get(ETH_HEADER..ETH_HEADER + 28)?;
        if body[..6] != [0, 1, 8, 0, 6, 4] {
            return None;
        }
        let mac = |at: usize| {
            let mut m = [0; 6];
            m.copy_from_slice(&body[at..at + 6]);
            m
        };
        Some(Arp {
            operation: u16::from_be_bytes([body[6], body[7]]),
            sender_mac: mac(8),
            sender_ip: ip_at(body, 14),
            target_mac: mac(18),
            target_ip: ip_at(body, 24),
        })
    }

    /// The message as a frame to `destination`, padded to the Ethernet minimum.
    pub fn frame(&self, destination: [u8; 6]) -> [u8; 60] {
        let mut f = [0; 60];
        f[..6].copy_from_slice(&destination);
        f[6..12].copy_from_slice(&self.sender_mac);
        f[12..14].copy_from_slice(&ETHERTYPE_ARP.to_be_bytes());
        f[14..20].copy_from_slice(&[0, 1, 8, 0, 6, 4]);
        f[20..22].copy_from_slice(&self.operation.to_be_bytes());
        f[22..28].copy_from_slice(&self.sender_mac);
        f[28..32].copy_from_slice(&self.sender_ip.octets());
        f[32..38].copy_from_slice(&self.target_mac);
        f[38..42].copy_from_slice(&self.target_ip.octets());
        f
    }
}

/// Counters of the loopback interface.
#[derive(Default, Clone, Copy)]
pub(crate) struct Counters {
    pub packets: u64,
    pub bytes: u64,
    pub dropped: u64,
}

pub(crate) struct Tx {
    device: Option<Arc<dyn NetDevice>>,
    pub mac: [u8; 6],
    /// Address of the card, if configured.
    pub address: Option<Ipv4Addr>,
    /// Directed broadcast address of that subnet.
    pub broadcast: Option<Ipv4Addr>,
    pub link_up: bool,
    /// Joined multicast groups with the number of sockets in each.
    pub groups: BTreeMap<Ipv4Addr, u32>,
    scratch: Vec<u8>,
    looped: VecDeque<Vec<u8>>,
    spare: Vec<Vec<u8>>,
    backlog: VecDeque<Vec<u8>>,
    pub loopback: Counters,
    /// Frames for the card that were thrown away.
    pub dropped: u64,
    /// A datagram has fragments left to send. smoltcp keeps only one such
    /// datagram, so no socket may send until they are out.
    pub fragmenting: bool,
}

impl Tx {
    pub fn is_local(&self, ip: Ipv4Addr) -> bool {
        ip.is_loopback() || self.address == Some(ip)
    }

    fn copy(&mut self, frame: &[u8]) -> Vec<u8> {
        let mut v = self.spare.pop().unwrap_or_default();
        v.clear();
        v.extend_from_slice(frame);
        v
    }

    fn recycle(&mut self, v: Vec<u8>) {
        if self.spare.len() < SPARE {
            self.spare.push(v);
        }
    }

    /// Queue a frame as input of this machine.
    pub fn loop_back(&mut self, frame: &[u8]) {
        if self.looped.len() >= LOOP_HARD {
            self.loopback.dropped += 1;
            return;
        }
        self.loopback.packets += 1;
        self.loopback.bytes += frame.len() as u64;
        let v = self.copy(frame);
        self.looped.push_back(v);
    }

    /// Make smoltcp learn that one of our addresses is at our own card. It
    /// would otherwise ask with ARP, and it asks for at most one address a
    /// second.
    pub fn seed_neighbor(&mut self, ip: Ipv4Addr) {
        let reply = Arp {
            operation: ARP_REPLY,
            sender_mac: self.mac,
            sender_ip: ip,
            target_mac: self.mac,
            target_ip: ip,
        };
        let v = self.copy(&reply.frame(self.mac));
        self.looped.push_back(v);
    }

    /// Give a frame to the card, or keep it while the card is busy.
    pub fn send_wire(&mut self, frame: &[u8]) {
        let Some(device) = &self.device else {
            self.dropped += 1;
            return;
        };
        if !self.link_up {
            self.dropped += 1;
            return;
        }
        if self.backlog.is_empty() {
            match device.transmit(frame) {
                Ok(()) => return,
                Err(NetError::Busy) => {}
                Err(NetError::TooLong | NetError::LinkDown) => {
                    self.dropped += 1;
                    return;
                }
            }
        }
        if self.backlog.len() >= BACKLOG_HARD {
            self.dropped += 1;
            return;
        }
        let v = self.copy(frame);
        self.backlog.push_back(v);
    }

    /// Try again to send what the card could not take.
    pub fn flush(&mut self) {
        while let Some(frame) = self.backlog.pop_front() {
            let Some(device) = &self.device else { return };
            match device.transmit(&frame) {
                Ok(()) => self.recycle(frame),
                Err(NetError::Busy) => {
                    self.backlog.push_front(frame);
                    return;
                }
                Err(NetError::TooLong | NetError::LinkDown) => {
                    self.dropped += 1;
                    self.recycle(frame);
                }
            }
        }
    }

    pub fn has_backlog(&self) -> bool {
        !self.backlog.is_empty()
    }

    pub fn loop_queued(&self) -> usize {
        self.looped.len()
    }

    /// Decide where a frame that smoltcp produced goes.
    fn route(&mut self, frame: &[u8]) {
        if frame.len() < ETH_HEADER {
            return;
        }
        match u16::from_be_bytes([frame[12], frame[13]]) {
            ETHERTYPE_ARP => {
                let Some(arp) = Arp::parse(frame) else { return };
                if self.is_local(arp.target_ip) {
                    if arp.operation == ARP_REQUEST {
                        // Answer for ourselves.
                        let reply = Arp {
                            operation: ARP_REPLY,
                            sender_mac: self.mac,
                            sender_ip: arp.target_ip,
                            target_mac: self.mac,
                            target_ip: arp.sender_ip,
                        };
                        let reply = reply.frame(self.mac);
                        self.loop_back(&reply);
                    } else {
                        self.loop_back(frame);
                    }
                    return;
                }
                if arp.sender_ip.is_loopback() {
                    return;
                }
            }
            ETHERTYPE_IPV4 if frame.len() >= ETH_HEADER + 20 => {
                // The "more fragments" flag.
                self.fragmenting |= frame[ETH_HEADER + 6] & 0x20 != 0;
                let source = ip_at(frame, ETH_HEADER + 12);
                let destination = ip_at(frame, ETH_HEADER + 16);
                if self.is_local(destination) {
                    self.loop_back(frame);
                    return;
                }
                if source.is_loopback() {
                    return;
                }
                // Local sockets hear their own machine's multicast and
                // broadcast datagrams, except for DHCP.
                let everyone = destination.is_broadcast() || self.broadcast == Some(destination);
                if frame[ETH_HEADER + 9] == 17
                    && (everyone || self.groups.contains_key(&destination))
                    && !source.is_unspecified()
                {
                    self.loop_back(frame);
                }
            }
            _ => {}
        }
        self.send_wire(frame);
    }
}

/// The frame being processed by smoltcp.
enum Current {
    None,
    /// Received from the card, this many bytes of the receive buffer.
    Wire(usize),
    /// Taken from the loopback queue.
    Loop(Vec<u8>),
}

pub(crate) struct Port {
    rx: Vec<u8>,
    current: Current,
    pub tx: Tx,
}

impl Port {
    pub fn new(device: Option<Arc<dyn NetDevice>>, mac: [u8; 6]) -> Port {
        Port {
            rx: vec![0; RX_ROOM],
            current: Current::None,
            tx: Tx {
                device,
                mac,
                address: None,
                broadcast: None,
                link_up: false,
                groups: BTreeMap::new(),
                scratch: vec![0; FRAME_MAX],
                looped: VecDeque::new(),
                spare: Vec::new(),
                backlog: VecDeque::new(),
                loopback: Counters::default(),
                dropped: 0,
                fragmenting: false,
            },
        }
    }

    /// Take the next frame from the card. False when it has none.
    pub fn receive_wire(&mut self) -> bool {
        self.discard();
        let Some(device) = &self.tx.device else {
            return false;
        };
        match device.receive(&mut self.rx) {
            Some(n) => {
                self.current = Current::Wire(n.min(self.rx.len()));
                true
            }
            None => false,
        }
    }

    /// Take the next frame from the loopback queue. False when it is empty.
    pub fn receive_loop(&mut self) -> bool {
        self.discard();
        match self.tx.looped.pop_front() {
            Some(v) => {
                self.current = Current::Loop(v);
                true
            }
            None => false,
        }
    }

    /// The frame taken last.
    pub fn frame(&self) -> &[u8] {
        match &self.current {
            Current::None => &[],
            Current::Wire(n) => &self.rx[..*n],
            Current::Loop(v) => v,
        }
    }

    /// Forget the frame taken last.
    pub fn discard(&mut self) {
        if let Current::Loop(v) = core::mem::replace(&mut self.current, Current::None) {
            self.tx.recycle(v);
        }
    }
}

pub(crate) struct Input<'a>(&'a [u8]);

impl RxToken for Input<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.0)
    }
}

pub(crate) struct Output<'a>(&'a mut Tx);

impl TxToken for Output<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut scratch = core::mem::take(&mut self.0.scratch);
        if scratch.len() < len {
            // Never happens with the MTU below, but must not panic.
            scratch.resize(len, 0);
        }
        scratch[..len].fill(0);
        let result = f(&mut scratch[..len]);
        self.0.route(&scratch[..len]);
        self.0.scratch = scratch;
        result
    }
}

impl Device for Port {
    type RxToken<'a> = Input<'a>;
    type TxToken<'a> = Output<'a>;

    fn receive(&mut self, _now: Instant) -> Option<(Input<'_>, Output<'_>)> {
        let frame: &[u8] = match &self.current {
            Current::None => return None,
            Current::Wire(n) => &self.rx[..*n],
            Current::Loop(v) => v,
        };
        Some((Input(frame), Output(&mut self.tx)))
    }

    fn transmit(&mut self, _now: Instant) -> Option<Output<'_>> {
        let room = !self.tx.fragmenting
            && self.tx.looped.len() < LOOP_SOFT
            && self.tx.backlog.len() < BACKLOG_SOFT;
        room.then_some(Output(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = FRAME_MAX;
        caps
    }
}
