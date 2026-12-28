//! A simulated Ethernet segment and a virtual clock that drives the stacks.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use fe_abi::net::{NetConfig, SOCK_DGRAM, SOCK_STREAM, SockAddr};
use fe_abi::{Errno, Result};
use fe_hal::mock::TestLock;
use fe_hal::{Level, LinkState, NetDevice, NetError, NetStats};
use fe_net::{Config, NetEvents, NetStack, SocketId};

/// What the wire does to frames.
#[derive(Clone, Copy)]
pub struct Faults {
    pub delay_us: u64,
    pub jitter_us: u64,
    /// Per mille.
    pub loss: u64,
    pub duplicate: u64,
    /// Per mille of transmit calls answered with `Busy`.
    pub busy: u64,
}

impl Faults {
    pub const NONE: Faults = Faults {
        delay_us: 0,
        jitter_us: 0,
        loss: 0,
        duplicate: 0,
        busy: 0,
    };
    pub const BAD: Faults = Faults {
        delay_us: 2_000,
        jitter_us: 3_000,
        loss: 20,
        duplicate: 20,
        busy: 30,
    };
}

pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Default)]
struct PortState {
    /// Frames on their way here, by arrival time and order of sending.
    inbox: BTreeMap<(u64, u64), Vec<u8>>,
    up: bool,
    stats: NetStats,
}

struct State {
    now: u64,
    sequence: u64,
    ports: Vec<PortState>,
    faults: Faults,
    random: Random,
    /// Every frame sent, when recording.
    record: Option<Vec<(usize, Vec<u8>)>>,
}

#[derive(Clone)]
pub struct Wire(Arc<Mutex<State>>);

impl Wire {
    pub fn new(faults: Faults) -> Wire {
        Wire(Arc::new(Mutex::new(State {
            now: 1,
            sequence: 0,
            ports: Vec::new(),
            faults,
            random: Random(1234),
            record: None,
        })))
    }

    pub fn port(&self) -> Arc<Port> {
        let mut s = self.0.lock().unwrap();
        s.ports.push(PortState {
            up: true,
            ..PortState::default()
        });
        Arc::new(Port {
            wire: self.clone(),
            index: s.ports.len() - 1,
        })
    }

    pub fn now(&self) -> u64 {
        self.0.lock().unwrap().now
    }

    pub fn set_now(&self, now: u64) {
        let mut s = self.0.lock().unwrap();
        s.now = s.now.max(now);
    }

    pub fn set_link(&self, port: usize, up: bool) {
        let mut s = self.0.lock().unwrap();
        s.ports[port].up = up;
        s.ports[port].inbox.clear();
    }

    pub fn record(&self) {
        self.0.lock().unwrap().record = Some(Vec::new());
    }

    pub fn recorded(&self) -> Vec<(usize, Vec<u8>)> {
        self.0.lock().unwrap().record.clone().unwrap_or_default()
    }

    /// Put a frame on its way to one port, as if somebody had sent it.
    pub fn inject(&self, to: usize, frame: Vec<u8>) {
        let mut s = self.0.lock().unwrap();
        s.sequence += 1;
        let key = (s.now, s.sequence);
        s.ports[to].inbox.insert(key, frame);
    }

    fn next_arrival(&self) -> Option<u64> {
        let s = self.0.lock().unwrap();
        s.ports
            .iter()
            .filter_map(|p| p.inbox.keys().next().map(|k| k.0))
            .min()
    }
}

pub struct Port {
    wire: Wire,
    pub index: usize,
}

impl Port {
    pub fn mac_of(index: usize) -> [u8; 6] {
        [2, 0x11, 0x22, 0x33, 0x44, index as u8 + 1]
    }
}

impl NetDevice for Port {
    fn mac(&self) -> [u8; 6] {
        Port::mac_of(self.index)
    }

    fn link(&self) -> LinkState {
        let up = self.wire.0.lock().unwrap().ports[self.index].up;
        LinkState {
            up,
            mbps: if up { 1000 } else { 0 },
            full_duplex: up,
        }
    }

    fn receive(&self, buffer: &mut [u8]) -> Option<usize> {
        assert!(buffer.len() >= 1536);
        let mut s = self.wire.0.lock().unwrap();
        let now = s.now;
        let port = &mut s.ports[self.index];
        let first = port.inbox.first_entry()?;
        if first.key().0 > now {
            return None;
        }
        let frame = first.remove();
        let n = frame.len().min(buffer.len());
        buffer[..n].copy_from_slice(&frame[..n]);
        port.stats.rx_packets += 1;
        port.stats.rx_bytes += n as u64;
        Some(n)
    }

    fn transmit(&self, frame: &[u8]) -> std::result::Result<(), NetError> {
        let mut s = self.wire.0.lock().unwrap();
        assert!(frame.len() <= 1514, "oversized frame of {}", frame.len());
        assert!(frame.len() >= 14);
        if !s.ports[self.index].up {
            return Err(NetError::LinkDown);
        }
        let faults = s.faults;
        if s.random.below(1000) < faults.busy {
            return Err(NetError::Busy);
        }
        s.ports[self.index].stats.tx_packets += 1;
        s.ports[self.index].stats.tx_bytes += frame.len() as u64;
        if let Some(record) = &mut s.record {
            record.push((self.index, frame.to_vec()));
        }
        for other in 0..s.ports.len() {
            if other == self.index || !s.ports[other].up {
                continue;
            }
            if s.random.below(1000) < faults.loss {
                continue;
            }
            let copies = 1 + u64::from(s.random.below(1000) < faults.duplicate);
            for _ in 0..copies {
                // Jitter larger than the time between frames reorders them.
                let jitter = match faults.jitter_us {
                    0 => 0,
                    j => s.random.below(j),
                };
                s.sequence += 1;
                let key = (s.now + faults.delay_us + jitter, s.sequence);
                s.ports[other].inbox.insert(key, frame.to_vec());
            }
        }
        Ok(())
    }

    fn interrupt(&self) -> bool {
        true
    }

    fn stats(&self) -> NetStats {
        self.wire.0.lock().unwrap().ports[self.index].stats
    }
}

#[derive(Default)]
pub struct Events {
    pub ready: Mutex<HashSet<SocketId>>,
    pub woken: AtomicBool,
    pub logs: Mutex<Vec<String>>,
}

impl NetEvents for Events {
    fn ready(&self, socket: SocketId) {
        self.ready.lock().unwrap().insert(socket);
    }

    fn wake(&self) {
        self.woken.store(true, Ordering::SeqCst);
    }

    fn log(&self, level: Level, message: fmt::Arguments<'_>) {
        self.logs
            .lock()
            .unwrap()
            .push(format!("{level:?} {message}"));
    }
}

impl Events {
    /// Whether the socket was reported since the last call.
    pub fn take(&self, socket: SocketId) -> bool {
        self.ready.lock().unwrap().remove(&socket)
    }
}

pub type Stack = NetStack<TestLock>;

#[derive(Clone)]
pub struct Host {
    pub stack: Arc<Stack>,
    pub events: Arc<Events>,
    /// Index of the port on the wire.
    pub port: usize,
}

pub fn random_source(seed: u64) -> fe_net::RandomSource {
    let mut r = Random(seed);
    Box::new(move || r.next())
}

pub struct Net {
    pub wire: Wire,
    pub hosts: Vec<Host>,
}

impl Net {
    pub fn new(faults: Faults) -> Net {
        Net {
            wire: Wire::new(faults),
            hosts: Vec::new(),
        }
    }

    pub fn add_with(&mut self, config: Config) -> Host {
        let port = self.wire.port();
        let events = Arc::new(Events::default());
        let index = port.index;
        let stack = Arc::new(Stack::new(
            port,
            config,
            random_source(index as u64 * 7919 + 5),
            events.clone(),
        ));
        let host = Host {
            stack,
            events,
            port: index,
        };
        self.hosts.push(host.clone());
        host
    }

    pub fn add(&mut self) -> Host {
        let config = Config {
            hostname: format!("host{}", self.hosts.len()),
            ..Config::default()
        };
        self.add_with(config)
    }

    /// A host with the address 10.0.0.`last`/24.
    pub fn add_fixed(&mut self, last: u8) -> Host {
        let host = self.add();
        fix(&host, last);
        host
    }

    /// Two hosts, 10.0.0.1 and 10.0.0.2.
    pub fn pair(faults: Faults) -> (Net, Host, Host) {
        let mut net = Net::new(faults);
        let a = net.add_fixed(1);
        let b = net.add_fixed(2);
        net.run(1_000);
        (net, a, b)
    }

    /// Let virtual time pass, calling `done` after every round of polls, until
    /// it returns true or `limit_us` has passed. Returns what it said last.
    pub fn until(&mut self, limit_us: u64, mut done: impl FnMut() -> bool) -> bool {
        let end = self.wire.now() + limit_us;
        let mut spins = 0u32;
        loop {
            let now = self.wire.now();
            let mut next = u64::MAX;
            for h in &self.hosts {
                next = next.min(h.stack.poll(now));
            }
            if done() {
                return true;
            }
            if now >= end {
                return false;
            }
            for h in &self.hosts {
                if h.events.woken.swap(false, Ordering::SeqCst) {
                    next = now;
                }
            }
            if let Some(arrival) = self.wire.next_arrival() {
                next = next.min(arrival);
            }
            // Work that is due at once still takes a little time.
            spins = if next <= now { spins + 1 } else { 0 };
            let step = if spins > 50 { 100 } else { 1 };
            self.wire.set_now(next.max(now + step).min(end));
        }
    }

    pub fn run(&mut self, duration_us: u64) {
        self.until(duration_us, || false);
    }
}

pub fn fix(host: &Host, last: u8) {
    let mut config = NetConfig {
        mode: 1,
        ip: [10, 0, 0, last],
        prefix: 24,
        ..NetConfig::default()
    };
    config.name[..4].copy_from_slice(b"eth0");
    host.stack.configure(&config).unwrap();
}

pub fn ip(last: u8, port: u16) -> SockAddr {
    SockAddr::inet([10, 0, 0, last], port)
}

pub fn local(port: u16) -> SockAddr {
    SockAddr::inet([127, 0, 0, 1], port)
}

pub const SECOND: u64 = 1_000_000;

pub fn listener(host: &Host, port: u16, backlog: usize) -> SocketId {
    let s = host.stack.socket(SOCK_STREAM).unwrap();
    host.stack.bind(s, &SockAddr::inet([0; 4], port)).unwrap();
    host.stack.listen(s, backlog).unwrap();
    s
}

pub fn client(host: &Host, to: SockAddr) -> SocketId {
    let s = host.stack.socket(SOCK_STREAM).unwrap();
    assert_eq!(host.stack.connect(s, &to), Err(Errno::EINPROGRESS));
    s
}

pub fn udp(host: &Host, port: u16) -> SocketId {
    let s = host.stack.socket(SOCK_DGRAM).unwrap();
    host.stack.bind(s, &SockAddr::inet([0; 4], port)).unwrap();
    s
}

/// A connection between a client on `a` and a server on `b`.
pub fn connection(net: &mut Net, a: &Host, b: &Host, to: SockAddr) -> (SocketId, SocketId) {
    let listen = listener(b, to.port, 4);
    let c = client(a, to);
    let mut server = None;
    assert!(net.until(20 * SECOND, || {
        if server.is_none() {
            server = b.stack.accept(listen).ok().map(|(s, _)| s);
        }
        server.is_some() && a.stack.connect_status(c).is_ok()
    }));
    b.stack.close(listen).unwrap();
    (c, server.unwrap())
}

/// Read everything that is there now.
pub fn drain(host: &Host, s: SocketId) -> (Vec<u8>, Result<usize>) {
    let mut data = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        match host.stack.recv(s, &mut buffer) {
            Ok(0) => return (data, Ok(0)),
            Ok(n) => data.extend_from_slice(&buffer[..n]),
            Err(e) => return (data, Err(e)),
        }
    }
}

/// Bytes that do not repeat in a way that would hide lost or swapped parts.
pub fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut r = Random(seed);
    let mut v = Vec::with_capacity(len + 8);
    while v.len() < len {
        v.extend_from_slice(&r.next().to_le_bytes());
    }
    v.truncate(len);
    v
}

/// One direction of a transfer.
pub struct Flow<'a> {
    from: &'a Host,
    out: SocketId,
    to: &'a Host,
    into: SocketId,
    data: Vec<u8>,
    sent: usize,
    received: Vec<u8>,
    closed: bool,
    pub finished: bool,
}

impl<'a> Flow<'a> {
    pub fn new(
        from: &'a Host,
        out: SocketId,
        to: &'a Host,
        into: SocketId,
        data: Vec<u8>,
    ) -> Flow<'a> {
        Flow {
            from,
            out,
            to,
            into,
            data,
            sent: 0,
            received: Vec::new(),
            closed: false,
            finished: false,
        }
    }

    /// Move what can be moved. True once all has arrived, unchanged, followed
    /// by the end of the stream.
    pub fn step(&mut self) -> bool {
        while self.sent < self.data.len() {
            match self.from.stack.send(self.out, &self.data[self.sent..]) {
                Ok(n) => self.sent += n,
                Err(Errno::EAGAIN) => break,
                Err(e) => panic!("send: {e:?}"),
            }
        }
        if self.sent == self.data.len() && !self.closed {
            self.from
                .stack
                .shutdown(self.out, fe_abi::net::SHUT_WR)
                .unwrap();
            self.closed = true;
        }
        if !self.finished {
            let mut buffer = [0; 65536];
            loop {
                match self.to.stack.recv(self.into, &mut buffer) {
                    Ok(0) => {
                        assert_eq!(self.received.len(), self.data.len());
                        assert!(self.received == self.data, "data changed on the way");
                        self.finished = true;
                        break;
                    }
                    Ok(n) => self.received.extend_from_slice(&buffer[..n]),
                    Err(Errno::EAGAIN) => break,
                    Err(e) => panic!("recv: {e:?}"),
                }
            }
        }
        self.finished
    }

    pub fn progress(&self) -> (usize, usize) {
        (self.sent, self.received.len())
    }
}
