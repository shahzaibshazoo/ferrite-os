//! IPv4: the network card, the thread that drives the stack, and its sockets.

use super::Socket;
use crate::env::ENV;
use crate::file::File;
use crate::mm::phys_to_virt;
use crate::sync::{Once, RawSleep, RawSpin, Sleep, SleepLock, SpinLock, WaitQueue};
use crate::time::now_ns;
use crate::{boot_info, dev, irq, random, sched, user};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use fe_abi::fs::{FileType, POLLERR, POLLHUP, POLLIN, POLLOUT, Stat};
use fe_abi::net::*;
use fe_abi::{Errno, Result};
use fe_bcm::Firmware;
use fe_genet::Genet;
use fe_hal::{Env, Level, LinkState, NetDevice, NetError, NetStats, RawMmio};
use fe_net::{Config, NetEvents, NetStack, SocketId};

type Stack = NetStack<RawSleep>;

static STACK: Once<Stack> = Once::new();
static READY: WaitQueue = WaitQueue::new();

/// There is work for the network thread.
static WORK: AtomicBool = AtomicBool::new(false);
static WAKE: WaitQueue = WaitQueue::new();

/// Sockets of programs by number. An entry stays until the socket is dropped.
static SOCKETS: SpinLock<BTreeMap<u32, Weak<InetSocket>>> = SpinLock::new(BTreeMap::new());

/// The stack. Waits during the first second after the start, when the card is not ready yet.
fn stack() -> &'static Stack {
    loop {
        if let Some(s) = STACK.get() {
            return s;
        }
        let _ = READY.wait_until(Sleep::FOREVER, || STACK.get().is_some());
    }
}

fn wake_thread() {
    WORK.store(true, Ordering::SeqCst);
    WAKE.wake_all();
}

struct Events;

impl NetEvents for Events {
    fn ready(&self, socket: SocketId) {
        // An own statement, so that the list is not locked when the socket is dropped.
        let found = SOCKETS.lock().get(&socket.raw()).and_then(Weak::upgrade);
        if let Some(s) = found {
            s.refresh();
        }
    }

    fn wake(&self) {
        wake_thread();
    }

    fn log(&self, level: Level, message: fmt::Arguments<'_>) {
        ENV.log(level, message);
    }
}

pub struct InetSocket {
    id: SocketId,
    kind: u32,
    /// What `poll` returns, because the stack cannot be asked from there.
    state: AtomicU16,
    /// Held while the state is brought up to date, so that the newest answer is stored last.
    refreshing: SleepLock<()>,
    changed: WaitQueue,
    /// SO_RCVTIMEO in milliseconds, 0 for none.
    receive_ms: AtomicU64,
}

impl InetSocket {
    fn adopt(id: SocketId, kind: u32) -> Arc<InetSocket> {
        let s = Arc::new(InetSocket {
            id,
            kind,
            state: AtomicU16::new(0),
            refreshing: SleepLock::new(()),
            changed: WaitQueue::new(),
            receive_ms: AtomicU64::new(0),
        });
        SOCKETS.lock().insert(id.raw(), Arc::downgrade(&s));
        if let Some(p) = user::current() {
            let _ = stack().set_owner(id, p.pid);
        }
        s.refresh();
        s
    }

    /// Asks the stack what holds now and wakes the waiting threads when that is news.
    fn refresh(&self) {
        let news = {
            let _one = self.refreshing.lock();
            let now = stack().readiness(self.id);
            self.state.swap(now, Ordering::SeqCst) != now
        };
        if news {
            self.changed.wake_all();
        }
    }

    /// Repeats an operation until it gives something else than EAGAIN. Sleeps until one of `events` holds.
    fn retry<T>(
        &self,
        how: Sleep,
        events: u16,
        mut operation: impl FnMut() -> Result<T>,
    ) -> Result<T> {
        let events = events | POLLERR | POLLHUP;
        loop {
            let r = operation();
            self.refresh();
            match r {
                Err(Errno::EAGAIN) => self.changed.wait_io(how, || {
                    (self.state.load(Ordering::SeqCst) & events != 0).then_some(())
                })?,
                other => return other,
            }
        }
    }

    /// Adds the time limit of the socket to a wait that has none.
    fn receive_wait(&self, how: Sleep) -> Sleep {
        let ms = self.receive_ms.load(Ordering::Relaxed);
        if ms == 0 || how.deadline != u64::MAX {
            return how;
        }
        Sleep {
            deadline: now_ns().saturating_add(ms.saturating_mul(1_000_000)),
            ..how
        }
    }
}

impl Drop for InetSocket {
    fn drop(&mut self) {
        SOCKETS.lock().remove(&self.id.raw());
        let _ = stack().close(self.id);
    }
}

fn may_use_port(a: &SockAddr) -> bool {
    !(1..1024).contains(&a.port) || user::current().is_none_or(|p| p.identity().is_root())
}

impl Socket for InetSocket {
    fn is_stream(&self) -> bool {
        self.kind == SOCK_STREAM
    }

    fn bind(&self, address: &SockAddr) -> Result<()> {
        if !may_use_port(address) {
            return Err(Errno::EACCES);
        }
        stack().bind(self.id, address)?;
        self.refresh();
        Ok(())
    }

    fn listen(&self, backlog: usize) -> Result<()> {
        stack().listen(self.id, backlog)?;
        self.refresh();
        Ok(())
    }

    fn accept(&self, how: Sleep) -> Result<(Arc<dyn File>, SockAddr)> {
        let (id, peer) = self.retry(self.receive_wait(how), POLLIN, || stack().accept(self.id))?;
        Ok((InetSocket::adopt(id, SOCK_STREAM), peer))
    }

    fn connect(&self, address: &SockAddr, how: Sleep) -> Result<()> {
        match stack().connect(self.id, address) {
            Err(Errno::EINPROGRESS) if how.deadline != Sleep::NOT.deadline => {}
            // The call was interrupted before and is repeated.
            Err(Errno::EALREADY) if how.deadline != Sleep::NOT.deadline => {}
            other => {
                self.refresh();
                return other;
            }
        }
        self.retry(how, POLLOUT, || stack().connect_status(self.id))
    }

    fn send(&self, buf: &[u8], to: Option<&SockAddr>, how: Sleep) -> Result<usize> {
        self.retry(how, POLLOUT, || stack().send_to(self.id, buf, to))
    }

    fn receive(&self, buf: &mut [u8], how: Sleep) -> Result<(usize, SockAddr)> {
        self.retry(self.receive_wait(how), POLLIN, || {
            stack().recv_from(self.id, buf)
        })
    }

    fn shutdown(&self, side: u32) -> Result<()> {
        stack().shutdown(self.id, side)?;
        self.refresh();
        Ok(())
    }

    fn local_address(&self) -> Result<SockAddr> {
        stack().local_address(self.id)
    }

    fn peer_address(&self) -> Result<SockAddr> {
        stack().peer_address(self.id)
    }

    fn set_option(&self, option: u32, value: usize) -> Result<()> {
        stack().set_option(self.id, option, value)?;
        if option == SO_RCVTIMEO {
            self.receive_ms
                .store((value as u64).min(u32::MAX as u64), Ordering::Relaxed);
        }
        Ok(())
    }

    fn option(&self, option: u32) -> Result<usize> {
        let value = stack().option(self.id, option)?;
        self.refresh();
        Ok(value)
    }
}

impl File for InetSocket {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat {
            mode: 0o600,
            nlink: 1,
            kind: FileType::Socket,
            ..Stat::default()
        })
    }

    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        self.receive(buf, how).map(|(n, _)| n)
    }

    fn write(&self, _at: &mut u64, buf: &[u8], how: Sleep) -> Result<usize> {
        self.send(buf, None, how)
    }

    fn poll(&self) -> u16 {
        self.state.load(Ordering::SeqCst)
    }

    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [Some(&self.changed), None, None]
    }

    fn socket(&self) -> Option<&dyn Socket> {
        Some(self)
    }
}

pub fn create(kind: u32) -> Result<Arc<dyn File>> {
    let id = stack().socket(kind)?;
    Ok(InetSocket::adopt(id, kind))
}

pub fn interfaces() -> Vec<NetIf> {
    stack().interfaces()
}

pub fn configure(config: &NetConfig) -> Result<()> {
    stack().configure(config)
}

pub fn sockets() -> Vec<SocketInfo> {
    stack().socket_list()
}

/// The name that the DHCP server learns.
pub fn set_host_name(name: &str) {
    if let Some(s) = STACK.get() {
        let _ = s.set_hostname(name);
    }
}

static BOARD_MAC: SpinLock<Option<[u8; 6]>> = SpinLock::new(None);
static USB_NET_SLOT: Once<Arc<HotplugNet>> = Once::new();

/// Dynamic Ethernet wrapper for boards whose NIC attaches over USB (Pi 3B+ LAN7515).
struct HotplugNet {
    mac: [u8; 6],
    inner: SpinLock<Option<Arc<dyn NetDevice>>>,
}

impl HotplugNet {
    fn new(mac: [u8; 6]) -> Self {
        Self {
            mac,
            inner: SpinLock::new(None),
        }
    }

    fn set(&self, dev: Option<Arc<dyn NetDevice>>) {
        let old = core::mem::replace(&mut *self.inner.lock(), dev);
        drop(old);
    }

    fn active(&self) -> Option<Arc<dyn NetDevice>> {
        self.inner.lock().clone()
    }
}

impl NetDevice for HotplugNet {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link(&self) -> LinkState {
        self.active().map_or_else(LinkState::default, |d| d.link())
    }

    fn receive(&self, buf: &mut [u8]) -> Option<usize> {
        self.active()?.receive(buf)
    }

    fn transmit(&self, frame: &[u8]) -> core::result::Result<(), NetError> {
        match self.active() {
            Some(d) => d.transmit(frame),
            None => Err(NetError::LinkDown),
        }
    }

    fn interrupt(&self) -> bool {
        self.active().is_some_and(|d| d.interrupt())
    }

    fn poll(&self) {
        if let Some(d) = self.active() {
            d.poll();
        }
    }

    fn stats(&self) -> NetStats {
        self.active().map_or_else(NetStats::default, |d| d.stats())
    }
}

/// Returns the stable Ethernet MAC address of the board (from DTB, firmware mailbox, or RNG).
pub fn board_mac() -> [u8; 6] {
    let mut guard = BOARD_MAC.lock();
    if let Some(m) = *guard {
        return m;
    }
    let mac = boot_info()
        .mac
        .or_else(|| dev::board::mailbox()?.mac_address().ok())
        // A made up address: private, not multicast.
        .unwrap_or_else(|| {
            let mut m = [0; 6];
            random::fill(&mut m);
            m[0] = m[0] & 0xFC | 2;
            m
        });
    *guard = Some(mac);
    mac
}

/// Attaches a discovered USB Ethernet device (such as LAN7515 on Raspberry Pi 3B+).
pub fn attach_usb_net(dev: Arc<dyn NetDevice>) {
    if let Some(slot) = USB_NET_SLOT.get() {
        slot.set(Some(dev));
        wake_thread();
        info!("net: USB Ethernet adapter attached");
    }
}

/// Detaches the active USB Ethernet device when unplugged or reset.
pub fn detach_usb_net() {
    if let Some(slot) = USB_NET_SLOT.get() {
        slot.set(None);
        wake_thread();
        info!("net: USB Ethernet adapter detached");
    }
}

/// Wakes the network stack thread after new USB Ethernet RX frames are queued.
pub fn notify_rx() {
    wake_thread();
}

fn open_card() -> Option<Arc<dyn NetDevice>> {
    let mac = board_mac();
    let desc = crate::board::current();
    if let Some(genet_phys) = desc.genet_phys {
        // SAFETY: all peripherals are in the linear map as device memory.
        let regs = unsafe { RawMmio::new(phys_to_virt(genet_phys)) };
        return match Genet::<RawMmio, RawSpin>::new(regs, &ENV, mac) {
            Ok(card) => Some(Arc::new(card)),
            Err(e) => {
                error!("net: the Ethernet port does not work: {e}");
                None
            }
        };
    }
    if desc.dwc2_phys.is_some() {
        let slot = Arc::new(HotplugNet::new(mac));
        USB_NET_SLOT.set(slot.clone());
        return Some(slot);
    }
    None
}

fn run() {
    let card = open_card();
    let config = Config {
        hostname: user::info::host_name(),
        ..Config::default()
    };
    // The numbers of connections must not be predictable.
    let mut first = [0; 1];
    let _ = random::fill_seeded(&mut first);
    let source = Box::new(|| {
        let mut b = [0; 8];
        random::fill(&mut b);
        u64::from_le_bytes(b)
    });
    let has_card = card.is_some();
    let s = match card {
        Some(c) => Stack::new(c, config, source, Arc::new(Events)),
        None => Stack::loopback_only(config, source, Arc::new(Events)),
    };
    STACK.set(s);
    READY.wake_all();
    if !dev::board::is_emulated() || boot_info().has_flag("netlog") {
        start_netlog();
    }
    let s = stack();
    if has_card && let Some(genet_irq) = crate::board::current().genet_irq {
        irq::register(genet_irq, 1, || {
            if STACK.get().is_some_and(Stack::interrupt) {
                wake_thread();
            }
        });
    }
    loop {
        let now = now_ns() / 1000;
        let next = s.poll(now);
        if next <= now {
            sched::yield_now();
            continue;
        }
        let how = Sleep::until(next.saturating_mul(1000));
        let _ = WAKE.wait_until(how, || WORK.swap(false, Ordering::SeqCst));
    }
}

/// Broadcasts kernel log lines over UDP port 6666 on real boards or when `netlog` is set.
fn start_netlog() {
    const NETLOG_PORT: u16 = 6666;
    if sched::spawn("[netlog]", sched::Class::Fair, || {
        let Ok(id) = stack().socket(SOCK_DGRAM) else {
            return;
        };
        if stack().set_option(id, SO_BROADCAST, 1).is_err() {
            let _ = stack().close(id);
            return;
        }
        let target = SockAddr::inet([255, 255, 255, 255], NETLOG_PORT);
        let mut at = crate::log::start();
        let mut buf = [0u8; 1024];
        loop {
            let _ = crate::log::queue().wait_until(Sleep::FOREVER, || crate::log::end() > at);
            let (n, next) = crate::log::read(at, &mut buf);
            if n == 0 {
                at = next;
                continue;
            }
            match stack().send_to(id, &buf[..n], Some(&target)) {
                Ok(_) => at = next,
                Err(_) => {
                    // Interface not configured yet or TX queue full; back off briefly.
                    sched::sleep_ns(250_000_000);
                }
            }
        }
    })
    .is_err()
    {
        warn!("net: no memory for the netlog thread");
    }
}

/// Starts the network in a thread of its own, because the card needs half a second.
pub fn init() {
    if sched::spawn("[net]", sched::Class::Fair, run).is_err() {
        error!("net: no memory for the network thread");
    }
}

/// Text for /proc: how much the sockets use.
pub fn memory() -> String {
    alloc::format!("{}\n", STACK.get().map_or(0, Stack::memory_used))
}
