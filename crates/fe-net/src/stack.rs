//! The state behind the lock and the work of one poll.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use fe_abi::Result;
use fe_abi::net::SockAddr;
use fe_hal::{Level, LinkState, NetDevice};
use smoltcp::iface::{Interface, PollResult, SocketSet};
use smoltcp::phy::ChecksumCapabilities;
use smoltcp::time::Instant;
use smoltcp::wire::{
    EthernetAddress, HardwareAddress, Icmpv4Packet, IpCidr, IpProtocol, Ipv4Packet, Ipv4Repr,
    TcpControl, TcpPacket, TcpRepr,
};

use crate::iface::Addressing;
use crate::port::{Arp, ETH_HEADER, ETHERTYPE_ARP, ETHERTYPE_IPV4, Port};
use crate::socket::{Kind, LOCALHOST, Owner, Table, sock_addr};
use crate::tcp::{Flow, Mode};
use crate::{Config, RandomSource, SocketId};

/// Frames taken from the card and from the loopback queue in one poll.
const WIRE_BUDGET: usize = 128;
const LOOP_BUDGET: usize = 256;
/// Rounds of transmission in one poll.
const SEND_ROUNDS: usize = 64;
/// Frames received between two rounds of transmission.
const BATCH: usize = 8;
/// The longest time between two polls.
const IDLE_US: u64 = 500_000;
/// How often smoltcp is told again about our own addresses. It forgets after
/// a minute.
const SEED_US: u64 = 30_000_000;
/// Used when the stack waits for the card to take frames.
const BUSY_US: u64 = 1_000;

/// What has to be told to the kernel once the lock is released.
#[derive(Default)]
pub(crate) struct Pending {
    pub ready: Vec<SocketId>,
    pub wake: bool,
    pub logs: Vec<(Level, String)>,
}

impl Pending {
    pub fn ready(&mut self, id: SocketId) {
        if !self.ready.contains(&id) {
            self.ready.push(id);
        }
    }
}

pub(crate) struct Core {
    /// Boxed because it is large and kernel stacks are small.
    pub iface: Box<Interface>,
    pub set: SocketSet<'static>,
    pub port: Port,
    pub table: Table,
    pub flows: BTreeMap<Flow, SocketId>,
    pub config: Config,
    pub addressing: Addressing,
    pub has_card: bool,
    random: RandomSource,
    pub memory: usize,
    /// Time of the last poll.
    pub now: u64,
    /// When to tell smoltcp about our own addresses again.
    pub seed_at: u64,
    pub pending: Pending,
}

/// What a received frame means for the socket table.
enum Note {
    Nothing,
    /// A segment of the connection in this direction.
    Segment(Flow),
    /// A connection request, a socket may have been made for it.
    Request(Flow),
    Datagram(u16),
    Icmp,
}

/// In a function of its own, so that the large value on the way to the heap is
/// off the stack before the rest of the construction.
#[inline(never)]
fn new_interface(config: smoltcp::iface::Config, port: &mut Port) -> Box<Interface> {
    Box::new(Interface::new(config, port, Instant::ZERO))
}

fn instant(now: u64) -> Instant {
    Instant::from_micros(i64::try_from(now).unwrap_or(i64::MAX))
}

impl Core {
    pub fn new(
        device: Option<Arc<dyn NetDevice>>,
        config: Config,
        mut random: RandomSource,
    ) -> Box<Core> {
        let mac = device.as_ref().map_or([2, 0, 0, 0, 0, 1], |d| d.mac());
        let has_card = device.is_some();
        let mut port = Port::new(device, mac);
        let mut iface_config =
            smoltcp::iface::Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        iface_config.random_seed = random();
        let mut iface = new_interface(iface_config, &mut port);
        iface.update_ip_addrs(|list| {
            let _ = list.push(IpCidr::new(LOCALHOST.into(), 8));
        });
        let seed = random();
        let mut core = Box::new(Core {
            iface,
            set: SocketSet::new(Vec::new()),
            port,
            table: Table::default(),
            flows: BTreeMap::new(),
            addressing: Addressing::new(mac, seed),
            config,
            has_card,
            random,
            memory: 0,
            now: 0,
            seed_at: 0,
            pending: Pending::default(),
        });
        let hostname = core.config.hostname.clone();
        if hostname.len() <= 63 {
            core.set_hostname(&hostname);
        }
        core.start_dhcp();
        core
    }

    pub fn take_pending(&mut self) -> Pending {
        core::mem::take(&mut self.pending)
    }

    pub fn log(&mut self, level: Level, message: String) {
        if self.pending.logs.len() < 32 {
            self.pending.logs.push((level, message));
        }
    }

    pub fn random(&mut self) -> u64 {
        (self.random)()
    }

    pub fn join_group(&mut self, group: Ipv4Addr) -> Result<()> {
        if let Some(count) = self.port.tx.groups.get_mut(&group) {
            *count += 1;
            return Ok(());
        }
        self.iface
            .join_multicast_group(group)
            .map_err(|_| fe_abi::Errno::ENOBUFS)?;
        self.port.tx.groups.insert(group, 1);
        Ok(())
    }

    pub fn leave_group(&mut self, group: Ipv4Addr) {
        let Some(count) = self.port.tx.groups.get_mut(&group) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            self.port.tx.groups.remove(&group);
            // Only fails when the group was not joined.
            let _ = self.iface.leave_multicast_group(group);
            self.pending.wake = true;
        }
    }

    pub fn send_to(&mut self, id: SocketId, data: &[u8], to: Option<&SockAddr>) -> Result<usize> {
        match self.user(id)?.kind {
            Kind::Tcp(_) => self.send_tcp(id, data),
            Kind::Datagram(_) => self.send_datagram(id, data, to),
        }
    }

    pub fn recv_from(&mut self, id: SocketId, out: &mut [u8]) -> Result<(usize, SockAddr)> {
        match &self.user(id)?.kind {
            Kind::Tcp(t) => {
                let remote = t.remote.map(sock_addr).unwrap_or_default();
                self.recv_tcp(id, out).map(|n| (n, remote))
            }
            Kind::Datagram(_) => self.recv_datagram(id, out),
        }
    }

    /// Look at the frame about to be given to smoltcp. `None` drops it.
    fn inspect(&mut self, wire: bool) -> Option<Note> {
        let frame = self.port.frame();
        if frame.len() < ETH_HEADER {
            return None;
        }
        let mac = self.port.tx.mac;
        // Our own frames coming back would only confuse.
        if wire && frame[6..12] == mac {
            return None;
        }
        match u16::from_be_bytes([frame[12], frame[13]]) {
            ETHERTYPE_ARP => {
                let arp = Arp::parse(frame)?;
                if wire {
                    self.link_local_arp(&arp);
                    self.answer_probe(&arp);
                    // Nobody outside may speak for our addresses, or traffic of
                    // the machine to itself would go astray.
                    if self.port.tx.is_local(arp.sender_ip) {
                        return None;
                    }
                }
                Some(Note::Nothing)
            }
            ETHERTYPE_IPV4 => {
                let packet = Ipv4Packet::new_checked(&frame[ETH_HEADER..]).ok()?;
                let (source, destination) = (packet.src_addr(), packet.dst_addr());
                if wire
                    && (source.is_loopback()
                        || destination.is_loopback()
                        || self.port.tx.address == Some(source))
                {
                    return None;
                }
                if packet.more_frags() || packet.frag_offset() != 0 {
                    // Drop fragmented TCP so it cannot bypass admission and backlog checks.
                    return (packet.next_header() != IpProtocol::Tcp).then_some(Note::Nothing);
                }
                let checksums = ChecksumCapabilities::default();
                let Ok(ip) = Ipv4Repr::parse(&packet, &checksums) else {
                    return None;
                };
                let payload = packet.payload();
                let local = self.port.tx.is_local(destination)
                    && frame[..6] == mac
                    && !source.is_unspecified()
                    && !source.is_broadcast()
                    && !source.is_multicast();
                match ip.next_header {
                    IpProtocol::Tcp => {
                        if !local {
                            return None;
                        }
                        let segment = TcpPacket::new_checked(payload).ok()?;
                        let repr = TcpRepr::parse(
                            &segment,
                            &source.into(),
                            &destination.into(),
                            &checksums,
                        )
                        .ok()?;
                        let flow = Flow {
                            local: (destination, repr.dst_port),
                            remote: (source, repr.src_port),
                        };
                        if repr.control == TcpControl::Syn && repr.ack_number.is_none() {
                            return self.on_syn(flow).then_some(Note::Request(flow));
                        }
                        if repr.control != TcpControl::Rst
                            && repr.ack_number.is_some()
                            && self.accept_queue_full(flow)
                        {
                            return None;
                        }
                        Some(Note::Segment(flow))
                    }
                    IpProtocol::Udp => {
                        let port = payload.get(2..4)?;
                        Some(Note::Datagram(u16::from_be_bytes([port[0], port[1]])))
                    }
                    IpProtocol::Icmp => {
                        if local
                            && payload.starts_with(&[3, 3])
                            && Icmpv4Packet::new_checked(payload)
                                .is_ok_and(|icmp| icmp.verify_checksum())
                        {
                            let start = payload[..payload.len().min(96)].to_vec();
                            self.unreachable(&start);
                        }
                        Some(Note::Icmp)
                    }
                    _ => Some(Note::Nothing),
                }
            }
            _ => None,
        }
    }

    /// Whether this acknowledgement would finish a handshake for which the
    /// listener has no room. Dropped, the other side tries again.
    fn accept_queue_full(&self, flow: Flow) -> bool {
        let Some(sock) = self.flows.get(&flow).and_then(|&id| self.table.get(id)) else {
            return false;
        };
        let (Owner::Pending(listener), Kind::Tcp(t)) = (sock.owner, &sock.kind) else {
            return false;
        };
        t.seen == smoltcp::socket::tcp::State::SynReceived
            && matches!(
                self.table.get(listener).map(|s| &s.kind),
                Some(Kind::Tcp(l)) if matches!(&l.mode, Mode::Listen(l) if l.ready.len() >= l.backlog)
            )
    }

    /// Pass "port unreachable" on to the connected datagram socket it is about.
    fn unreachable(&mut self, icmp: &[u8]) {
        // Type 3 code 3, then the header of our packet and its first bytes.
        if icmp.len() < 8 + 20 + 8 || icmp[0] != 3 || icmp[1] != 3 {
            return;
        }
        let original = &icmp[8..];
        let header = usize::from(original[0] & 0x0F) * 4;
        if header < 20 || original[9] != u8::from(IpProtocol::Udp) {
            return;
        }
        let Some(udp) = original.get(header..header + 4) else {
            return;
        };
        let source = Ipv4Addr::new(original[12], original[13], original[14], original[15]);
        let destination = Ipv4Addr::new(original[16], original[17], original[18], original[19]);
        if self.port.tx.is_local(source) {
            let local_port = u16::from_be_bytes([udp[0], udp[1]]);
            let remote_port = u16::from_be_bytes([udp[2], udp[3]]);
            self.port_unreachable(local_port, (destination, remote_port));
        }
    }

    /// Remove the socket made for a connection request that smoltcp did not
    /// take, for example because it was addressed wrongly.
    fn forget_untouched(&mut self, id: SocketId) {
        let untouched = self.table.get(id).is_some_and(|s| {
            matches!(s.owner, Owner::Pending(_))
                && matches!(&s.kind, Kind::Tcp(t) if t.seen == smoltcp::socket::tcp::State::Listen)
        });
        if untouched {
            self.destroy_connection(id);
        }
    }

    /// Process the frame the port holds.
    fn ingress(&mut self, wire: bool) {
        let Some(note) = self.inspect(wire) else {
            self.port.discard();
            return;
        };
        self.iface
            .poll_ingress_single(instant(self.now), &mut self.port, &mut self.set);
        self.port.discard();
        match note {
            Note::Nothing => {}
            Note::Segment(flow) => {
                if let Some(&id) = self.flows.get(&flow) {
                    if let Some(sock) = self.table.get_mut(id)
                        && let Kind::Tcp(t) = &mut sock.kind
                    {
                        t.heard = true;
                    }
                    self.observe(id);
                    self.check(id);
                }
            }
            Note::Request(flow) => {
                if let Some(&id) = self.flows.get(&flow) {
                    self.observe(id);
                    self.forget_untouched(id);
                }
            }
            Note::Datagram(port) => {
                let ids: Vec<SocketId> = self
                    .table
                    .iter()
                    .filter(|(_, s)| {
                        matches!(&s.kind, Kind::Datagram(d) if !d.ping && d.local.1 == port)
                    })
                    .map(|(id, _)| id)
                    .collect();
                for id in ids {
                    self.datagram_timers(id);
                }
            }
            Note::Icmp => {
                let ids: Vec<SocketId> = self
                    .table
                    .iter()
                    .filter(|(_, s)| matches!(&s.kind, Kind::Datagram(d) if d.ping))
                    .map(|(id, _)| id)
                    .collect();
                for id in ids {
                    self.datagram_timers(id);
                }
            }
        }
    }

    /// One poll. Returns when the next one is due.
    pub fn run(&mut self, now: u64, link: Option<LinkState>) -> u64 {
        self.now = self.now.max(now);
        let time = instant(self.now);
        if let Some(link) = link {
            self.link_changed(link);
        }
        self.port.tx.flush();
        self.iface.poll_maintenance(time);
        if self.now >= self.seed_at {
            self.seed_at = self.now.saturating_add(SEED_US);
            self.port.tx.seed_neighbor(LOCALHOST);
            if let Some(ip) = self.port.tx.address {
                self.port.tx.seed_neighbor(ip);
            }
        }

        let mut wire = WIRE_BUDGET;
        let mut looped = LOOP_BUDGET;
        let mut rounds = SEND_ROUNDS;
        let mut wire_empty = !self.has_card;
        let sent_last = loop {
            let mut progress = false;
            for _ in 0..BATCH {
                if wire_empty || wire == 0 {
                    break;
                }
                if !self.port.receive_wire() {
                    wire_empty = true;
                    break;
                }
                wire -= 1;
                progress = true;
                self.ingress(true);
            }
            for _ in 0..BATCH {
                if looped == 0 || !self.port.receive_loop() {
                    break;
                }
                looped -= 1;
                progress = true;
                self.ingress(false);
            }
            let mut sent = false;
            if rounds > 0 {
                rounds -= 1;
                self.port.tx.flush();
                // Lets smoltcp send the next fragment, which comes first.
                self.port.tx.fragmenting = false;
                let result = self.iface.poll_egress(time, &mut self.port, &mut self.set);
                sent = result == PollResult::SocketStateChanged || self.port.tx.fragmenting;
            }
            if !progress && !sent {
                break false;
            }
            if rounds == 0 && (looped == 0 || self.port.tx.loop_queued() == 0) {
                break sent;
            }
        };

        let mut next = self.now.saturating_add(IDLE_US);
        let mut at_most = |t: Option<u64>| {
            if let Some(t) = t {
                next = next.min(t);
            }
        };
        self.pending.wake = false;
        for id in self.table.ids() {
            let t = match self.table.get(id).map(|s| &s.kind) {
                Some(Kind::Tcp(_)) => self.tcp_timers(id),
                Some(Kind::Datagram(_)) => self.datagram_timers(id),
                None => None,
            };
            at_most(t);
        }
        at_most(self.configure_tick());
        if let Some(t) = self.iface.poll_at(time, &self.set) {
            // What is due already but was not done waits for the card.
            let t = u64::try_from(t.total_micros()).unwrap_or(0);
            at_most(Some(t.max(self.now.saturating_add(BUSY_US))));
        }
        if self.port.tx.has_backlog() {
            at_most(Some(self.now.saturating_add(BUSY_US)));
        }
        let more = sent_last || self.pending.wake || self.port.tx.loop_queued() > 0 || !wire_empty;
        // The caller is the thread that would be woken.
        self.pending.wake = false;
        if more { self.now } else { next }
    }
}
