//! TCP/IP for the Ferrite kernel: sockets, the loopback interface, DHCP and
//! link local addresses on top of smoltcp.
//!
//! A [`NetStack`] owns one Ethernet card and the loopback path. It has no
//! threads and never sleeps. The kernel drives it like this:
//!
//! * The interrupt handler of the card calls [`NetStack::interrupt`] and wakes
//!   the network thread when that returns true.
//! * The network thread calls [`NetStack::poll`] with the current time, sleeps
//!   until the returned time or until woken, and calls it again. It must also
//!   be woken by [`NetEvents::wake`].
//! * System calls use the socket functions. None of them blocks. What cannot
//!   finish returns `EAGAIN`, and the kernel waits until [`NetEvents::ready`]
//!   names the socket and then tries again.
//!
//! Traffic to 127.0.0.0/8 and to the address of the card never reaches the
//! wire. All of 127.0.0.0/8 behaves as 127.0.0.1.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod iface;
mod linklocal;
mod port;
mod socket;
mod stack;
mod tcp;
mod udp;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use fe_abi::net::{NetConfig, NetIf, SockAddr, SocketInfo};
use fe_abi::{Errno, Result};
use fe_hal::{Level, Mutex, NetDevice, RawMutex};

use stack::Core;

/// Largest payload of one UDP datagram or ping message that can be sent, in up
/// to three IP fragments. Received datagrams may be up to 65507 bytes.
pub const MAX_DATAGRAM: usize = 4068;

/// How often the link is checked and [`NetDevice::poll`] is called.
const DEVICE_POLL_US: u64 = 500_000;

/// Names one socket of a stack. Ids are not reused right away, a closed id
/// gives `EBADF`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct SocketId(u32);

impl SocketId {
    /// The number behind the id, for kernel file tables.
    pub const fn raw(self) -> u32 {
        self.0
    }
    /// The id for a number from [`SocketId::raw`].
    pub const fn from_raw(raw: u32) -> SocketId {
        SocketId(raw)
    }
}

/// What the stack tells the kernel. All functions are called without the stack
/// lock held, so they may call back into the stack.
pub trait NetEvents: Send + Sync {
    /// The readiness of this socket may have changed. Wake whoever waits for
    /// it and let them check [`NetStack::readiness`] or try again.
    fn ready(&self, socket: SocketId);
    /// There is new work: call [`NetStack::poll`] soon.
    fn wake(&self) {}
    /// One line for the kernel log.
    fn log(&self, _level: Level, _message: fmt::Arguments<'_>) {}
}

/// Where random numbers come from. It seeds sequence numbers and chooses
/// ports, so it should be the hardware generator or a generator seeded by it.
pub type RandomSource = Box<dyn FnMut() -> u64 + Send>;

/// Settings chosen when the stack is made.
#[derive(Clone, Debug)]
pub struct Config {
    /// Sent to the DHCP server. Empty sends none.
    pub hostname: String,
    /// Upper bound for all socket buffers together, in bytes. A TCP connection
    /// uses up to 256 KiB.
    pub max_memory: usize,
    /// Upper bound for sockets that programs hold.
    pub max_sockets: usize,
    /// How long a connection attempt may take, in microseconds.
    pub connect_timeout_us: u64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            hostname: String::from("ferrite"),
            max_memory: 64 * 1024 * 1024,
            max_sockets: 1024,
            connect_timeout_us: 30_000_000,
        }
    }
}

/// The network stack. See the crate documentation for how to drive it.
pub struct NetStack<L: RawMutex> {
    core: Mutex<L, Box<Core>>,
    device: Option<Arc<dyn NetDevice>>,
    events: Arc<dyn NetEvents>,
    interrupted: AtomicBool,
    device_polled: AtomicU64,
}

impl<L: RawMutex> NetStack<L> {
    /// A stack for one Ethernet card. Automatic configuration (DHCP, then link
    /// local) starts when [`NetStack::poll`] first sees the link up.
    pub fn new(
        device: Arc<dyn NetDevice>,
        config: Config,
        random: RandomSource,
        events: Arc<dyn NetEvents>,
    ) -> NetStack<L> {
        Self::build(Some(device), config, random, events)
    }

    /// A stack without a card, for a machine whose network driver failed.
    /// Only the loopback addresses work.
    pub fn loopback_only(
        config: Config,
        random: RandomSource,
        events: Arc<dyn NetEvents>,
    ) -> NetStack<L> {
        Self::build(None, config, random, events)
    }

    fn build(
        device: Option<Arc<dyn NetDevice>>,
        config: Config,
        random: RandomSource,
        events: Arc<dyn NetEvents>,
    ) -> NetStack<L> {
        NetStack {
            core: Mutex::new(Core::new(device.clone(), config, random)),
            device,
            events,
            interrupted: AtomicBool::new(false),
            device_polled: AtomicU64::new(0),
        }
    }

    /// Run `f` on the locked state, then deliver what it has to say.
    fn with<R>(&self, f: impl FnOnce(&mut Core) -> R) -> R {
        let (result, mut pending) = {
            let mut core = self.core.lock();
            let result = f(&mut core);
            (result, core.take_pending())
        };
        for (level, message) in pending.logs.drain(..) {
            self.events.log(level, format_args!("{message}"));
        }
        for &id in &pending.ready {
            self.events.ready(id);
        }
        if pending.wake {
            self.events.wake();
        }
        result
    }

    /// Call from the interrupt handler of the card. It takes no lock. True
    /// means the network thread should call [`NetStack::poll`].
    pub fn interrupt(&self) -> bool {
        let wanted = self.device.as_ref().is_some_and(|d| d.interrupt());
        if wanted {
            self.interrupted.store(true, Ordering::Release);
        }
        wanted
    }

    /// Do the pending work: receive, transmit, timers and configuration.
    /// `now` is in microseconds from a clock that never goes back.
    ///
    /// Returns the time at which it wants to run again. A time that is not
    /// after `now` means there is more work: let other threads run and call
    /// again. Each call does a bounded amount of work, so a flood of packets
    /// cannot keep the processor.
    ///
    /// This also calls [`NetDevice::poll`], the kernel must not do that itself.
    pub fn poll(&self, now: u64) -> u64 {
        if let Some(device) = &self.device {
            let last = self.device_polled.load(Ordering::Relaxed);
            if last == 0 || now.saturating_sub(last) >= DEVICE_POLL_US {
                self.device_polled.store(now.max(1), Ordering::Relaxed);
                device.poll();
            }
        }
        self.interrupted.store(false, Ordering::Release);
        let link = self.device.as_ref().map(|d| d.link());
        let next = self.with(|core| core.run(now, link));
        if self.interrupted.load(Ordering::Acquire) {
            now
        } else {
            next
        }
    }

    /// A new socket of kind `SOCK_STREAM`, `SOCK_DGRAM` or `SOCK_PING`.
    pub fn socket(&self, kind: u32) -> Result<SocketId> {
        self.with(|core| core.create(kind))
    }

    /// Remember which process a socket belongs to, for [`NetStack::socket_list`].
    pub fn set_owner(&self, socket: SocketId, pid: i32) -> Result<()> {
        self.with(|core| core.user_mut(socket).map(|s| s.pid = pid))
    }

    /// Give a socket its local address. Port 0 picks a free one.
    pub fn bind(&self, socket: SocketId, address: &SockAddr) -> Result<()> {
        self.with(|core| core.bind(socket, address))
    }

    /// Accept connections. Up to `backlog` (1 to 128) finished connections
    /// wait for [`NetStack::accept`], further attempts are ignored so that the
    /// other side tries again.
    pub fn listen(&self, socket: SocketId, backlog: usize) -> Result<()> {
        self.with(|core| core.listen(socket, backlog))
    }

    /// Take the next finished connection and the address of its other end.
    /// `EAGAIN` when there is none.
    pub fn accept(&self, listener: SocketId) -> Result<(SocketId, SockAddr)> {
        self.with(|core| core.accept(listener))
    }

    /// Connect a stream socket, or set the default destination of a datagram
    /// socket.
    ///
    /// A stream connection starts with `EINPROGRESS`. Calling again while it
    /// runs gives `EALREADY`, after success `EISCONN`, and after a failure the
    /// error, after which a new attempt is possible. A waiting caller uses
    /// [`NetStack::connect_status`].
    pub fn connect(&self, socket: SocketId, address: &SockAddr) -> Result<()> {
        self.with(|core| core.connect(socket, address))
    }

    /// How a stream connection attempt stands: `Ok` when connected, `EAGAIN`
    /// while it runs, otherwise why it failed (which clears the error).
    pub fn connect_status(&self, socket: SocketId) -> Result<()> {
        self.with(|core| core.connect_status(socket))
    }

    /// Send on a connected socket. A stream may take only part of `data`.
    pub fn send(&self, socket: SocketId, data: &[u8]) -> Result<usize> {
        self.with(|core| core.send_to(socket, data, None))
    }

    /// Send to an address. Stream sockets ignore the address. A datagram goes
    /// out as a whole or not at all.
    pub fn send_to(&self, socket: SocketId, data: &[u8], to: Option<&SockAddr>) -> Result<usize> {
        self.with(|core| core.send_to(socket, data, to))
    }

    /// Receive. `Ok(0)` on a stream means the other side has finished.
    pub fn recv(&self, socket: SocketId, buffer: &mut [u8]) -> Result<usize> {
        self.with(|core| core.recv_from(socket, buffer).map(|(n, _)| n))
    }

    /// Receive and learn the sender. A datagram longer than `buffer` is cut
    /// off and the rest is lost. Ping sockets give whole echo replies with port
    /// 0.
    pub fn recv_from(&self, socket: SocketId, buffer: &mut [u8]) -> Result<(usize, SockAddr)> {
        self.with(|core| core.recv_from(socket, buffer))
    }

    /// End one or both directions: `SHUT_RD`, `SHUT_WR` or `SHUT_RDWR`.
    pub fn shutdown(&self, socket: SocketId, how: u32) -> Result<()> {
        self.with(|core| core.shutdown(socket, how))
    }

    /// Give a socket up. The id is invalid from now on. Data already accepted
    /// by [`NetStack::send`] is still delivered in the background. A stream
    /// with unread input is reset instead, so that the other side learns that
    /// its data was lost.
    pub fn close(&self, socket: SocketId) -> Result<()> {
        self.with(|core| core.close(socket))
    }

    /// Set one of the `SO_*` options of `fe_abi::net`.
    pub fn set_option(&self, socket: SocketId, option: u32, value: usize) -> Result<()> {
        self.with(|core| core.set_option(socket, option, value))
    }

    /// Read an option. `SO_ERROR` clears the pending error. `SO_RCVTIMEO` is
    /// only stored here, the kernel enforces it.
    pub fn option(&self, socket: SocketId, option: u32) -> Result<usize> {
        self.with(|core| core.option(socket, option))
    }

    /// The `POLL*` bits of `fe_abi::fs` that hold now. An unknown id gives
    /// `POLLNVAL`.
    pub fn readiness(&self, socket: SocketId) -> u16 {
        self.with(|core| core.readiness(socket))
    }

    /// The address this socket uses on this side.
    pub fn local_address(&self, socket: SocketId) -> Result<SockAddr> {
        self.with(|core| core.local_address(socket))
    }

    /// The address of the other end, `ENOTCONN` when there is none.
    pub fn peer_address(&self, socket: SocketId) -> Result<SockAddr> {
        self.with(|core| core.peer_address(socket))
    }

    /// The loopback interface `lo` and, with a card, `eth0`.
    pub fn interfaces(&self) -> Vec<NetIf> {
        let stats = self.device.as_ref().map(|d| d.stats());
        self.with(|core| core.interfaces(stats))
    }

    /// Switch `eth0` between automatic configuration and a fixed address. The
    /// caller checks that the user may do this.
    pub fn configure(&self, config: &NetConfig) -> Result<()> {
        self.with(|core| core.configure(config))
    }

    /// Change the name sent to the DHCP server.
    pub fn set_hostname(&self, hostname: &str) -> Result<()> {
        if hostname.len() > 63 {
            return Err(Errno::ENAMETOOLONG);
        }
        self.with(|core| core.set_hostname(hostname));
        Ok(())
    }

    /// Every socket, including connections that are still closing (pid 0).
    pub fn socket_list(&self) -> Vec<SocketInfo> {
        self.with(|core| core.socket_list())
    }

    /// Bytes of socket buffers in use, at most [`Config::max_memory`].
    pub fn memory_used(&self) -> usize {
        self.with(|core| core.memory_used())
    }
}
