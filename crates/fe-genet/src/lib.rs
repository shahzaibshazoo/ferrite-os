//! Driver for the Gigabit Ethernet controller of the BCM2711 (GENET v5) with
//! the external BCM54213PE PHY of the Raspberry Pi 4.
//!
//! [`Genet::new`] resets everything and starts auto-negotiation. The kernel
//! then calls the [`NetDevice`] methods. See the README for the setup.
#![no_std]

mod mac;
mod phy;
mod regs;
mod ring;

use core::fmt;
use core::mem::ManuallyDrop;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use fe_hal::{DmaBuf, Env, Level, LinkState, Mmio, Mutex, NetDevice, NetError, NetStats, RawMutex};
use mac::Mac;
use phy::{Mdio, Negotiated};
use regs::*;
use ring::{RxRing, TxRing};

pub use phy::PHY_ADDRESS;

/// Physical address of the registers.
pub const BASE: usize = 0xFD58_0000;
/// Size of the register window.
pub const SIZE: usize = 0x1_0000;
/// GIC interrupt of the default ring (SPI 157), level triggered, active high.
pub const IRQ_DEFAULT: u32 = 189;
/// GIC interrupt of the priority rings (SPI 158). The driver does not use them
/// and keeps this line masked in the device.
pub const IRQ_PRIORITY: u32 = 190;
/// Longest frame [`NetDevice::transmit`] takes, without the check sequence.
pub const MAX_FRAME: usize = 1518;

/// Bytes of one packet buffer.
const BUF_SIZE: usize = 2048;
/// Status block in front of every frame in a buffer.
const TSB_LEN: usize = 64;
/// Receive interrupt after this many frames, half of the ring ...
const RX_COALESCE_FRAMES: u32 = 128;
/// ... or this long after a frame, in units of 8.192 us (about 250 us). That
/// is at most about 4000 interrupts per second up to 500000 frames a second,
/// and about 12000 in a flood of minimum size frames at full line rate.
const RX_COALESCE_TIMEOUT: u32 = 30;
/// Transmit interrupt after this many sent frames. It is only unmasked while
/// the ring is full.
const TX_DONE_FRAMES: u32 = 64;
/// A transmit ring that does not move for this long is rebuilt.
const TX_STALL_US: u64 = 2_000_000;
/// Polls in a row with buffer overflows and no delivery before a rebuild.
const RX_WEDGE_POLLS: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GenetError {
    /// The revision register does not show a GENET v5.
    NotPresent {
        revision: u32,
    },
    /// The address is zero or a group address.
    BadMac,
    NoMemory,
    /// An MDIO transaction did not finish in time.
    Mdio,
    /// No PHY answers at address 1.
    NoPhy,
}

impl fmt::Display for GenetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GenetError::NotPresent { revision } => {
                write!(f, "no GENET v5, revision register reads {revision:#010x}")
            }
            GenetError::BadMac => f.write_str("unusable MAC address"),
            GenetError::NoMemory => f.write_str("out of DMA memory"),
            GenetError::Mdio => f.write_str("MDIO transaction timed out"),
            GenetError::NoPhy => f.write_str("the PHY does not answer"),
        }
    }
}

impl core::error::Error for GenetError {}

#[derive(Default)]
struct Counters {
    rx_packets: AtomicU64,
    tx_packets: AtomicU64,
    rx_bytes: AtomicU64,
    tx_bytes: AtomicU64,
    rx_errors: AtomicU64,
    tx_errors: AtomicU64,
}

/// What [`NetDevice::poll`] remembers between calls.
#[derive(Default)]
struct Watch {
    tx_cons: u16,
    tx_stalled_since: Option<u64>,
    rx_prod: u16,
    rx_wedged: u32,
}

const LINK_UP: u32 = 1;
const LINK_FULL: u32 = 2;
const LINK_TX_PAUSE: u32 = 4;
const LINK_RX_PAUSE: u32 = 8;

fn encode_link(link: Option<Negotiated>) -> u32 {
    let Some(l) = link else { return 0 };
    let mut v = LINK_UP | (l.mbps << 8);
    if l.full_duplex {
        v |= LINK_FULL;
    }
    if l.tx_pause {
        v |= LINK_TX_PAUSE;
    }
    if l.rx_pause {
        v |= LINK_RX_PAUSE;
    }
    v
}

fn decode_link(v: u32) -> Option<Negotiated> {
    (v & LINK_UP != 0).then_some(Negotiated {
        mbps: v >> 8,
        full_duplex: v & LINK_FULL != 0,
        tx_pause: v & LINK_TX_PAUSE != 0,
        rx_pause: v & LINK_RX_PAUSE != 0,
    })
}

/// The Ethernet controller. `L` is the lock the rings are guarded with, in the
/// kernel a spin lock that masks interrupts.
pub struct Genet<M: Mmio, L: RawMutex + Send + Sync> {
    regs: M,
    env: &'static dyn Env,
    mac: [u8; 6],
    phy_id: u32,
    // Freed by hand in `drop`, only once the DMA engines have stopped.
    rx_buffers: ManuallyDrop<DmaBuf>,
    tx_buffers: ManuallyDrop<DmaBuf>,
    rx: Mutex<L, RxRing>,
    tx: Mutex<L, TxRing>,
    link: AtomicU32,
    /// Held by the one thread inside `poll`: MDIO, link changes, rebuilds.
    polling: AtomicBool,
    watch: Mutex<L, Watch>,
    stats: Counters,
}

impl<M: Mmio, L: RawMutex + Send + Sync> Genet<M, L> {
    /// Resets the controller and the PHY, whatever state they are in, and
    /// starts auto-negotiation. Call from a thread, it sleeps. It takes up to
    /// about half a second and does not wait for the link.
    pub fn new(regs: M, env: &'static dyn Env, mac: [u8; 6]) -> Result<Self, GenetError> {
        if mac == [0; 6] || mac[0] & 1 != 0 {
            return Err(GenetError::BadMac);
        }
        let revision = regs.read32(SYS_REV_CTRL);
        if revision == u32::MAX || (revision >> REV_MAJOR_SHIFT) & 0xF != REV_MAJOR_V5 {
            return Err(GenetError::NotPresent { revision });
        }
        let hw = Mac { regs: &regs, env };
        hw.release_reset();
        hw.mask_interrupts();
        if !hw.stop() {
            env.log(
                Level::Warn,
                format_args!("genet: DMA of an earlier owner did not report stopped"),
            );
        }
        hw.reset();
        hw.mask_interrupts();
        hw.configure(mac);
        let phy_id = Mdio { regs: &regs, env }.init()?;

        let buffers = || DmaBuf::new(env, DESC_COUNT * BUF_SIZE, 64).ok_or(GenetError::NoMemory);
        let rx_buffers = buffers()?;
        let tx_buffers = buffers()?;
        let (rx_index, tx_index) = hw.start(&rx_buffers, &tx_buffers);

        let nic = Genet {
            regs,
            env,
            mac,
            phy_id,
            rx_buffers: ManuallyDrop::new(rx_buffers),
            tx_buffers: ManuallyDrop::new(tx_buffers),
            rx: Mutex::new(RxRing {
                prod: rx_index,
                cons: rx_index,
                stopped: false,
                broken: false,
                discards_seen: 0,
            }),
            tx: Mutex::new(TxRing {
                prod: tx_index,
                cons: tx_index,
                stopped: false,
                broken: false,
            }),
            link: AtomicU32::new(0),
            polling: AtomicBool::new(false),
            watch: Mutex::new(Watch::default()),
            stats: Counters::default(),
        };
        nic.regs.write32(INTRL0_MASK_CLEAR, IRQ_RXDMA_DONE);
        env.log(
            Level::Info,
            format_args!(
                "genet: version 5.{}, PHY {phy_id:#010x}",
                (revision >> 16) & 0xF
            ),
        );
        nic.update_link();
        Ok(nic)
    }

    /// Identifier read from the PHY registers 2 and 3.
    pub fn phy_id(&self) -> u32 {
        self.phy_id
    }

    fn hw(&self) -> Mac<'_, M> {
        Mac {
            regs: &self.regs,
            env: self.env,
        }
    }

    fn link_up(&self) -> bool {
        self.link.load(Acquire) & LINK_UP != 0
    }

    /// Only from `new` and `poll`.
    fn update_link(&self) {
        let mdio = Mdio {
            regs: &self.regs,
            env: self.env,
        };
        let status = mdio.status(self.phy_id).unwrap_or_else(|e| {
            if self.link_up() {
                self.env.log(Level::Warn, format_args!("genet: {e}"));
            }
            None
        });
        let new = encode_link(status);
        if new == self.link.load(Relaxed) {
            return;
        }
        self.hw().set_link(status);
        self.link.store(new, Release);
        match status {
            Some(l) => self.env.log(
                Level::Info,
                format_args!(
                    "genet: link up, {} Mbit/s {} duplex",
                    l.mbps,
                    if l.full_duplex { "full" } else { "half" }
                ),
            ),
            None => self.env.log(Level::Info, format_args!("genet: link down")),
        }
    }

    /// True when a ring has to be rebuilt.
    fn check_rings(&self) -> bool {
        let link_up = self.link_up();
        let mut watch = self.watch.lock();

        let tx_stuck = {
            let mut tx = self.tx.lock();
            if tx.in_flight() != 0 {
                self.tx_reclaim(&mut tx);
            }
            if tx.in_flight() == 0 || !link_up || tx.cons != watch.tx_cons {
                watch.tx_cons = tx.cons;
                watch.tx_stalled_since = None;
            } else if watch.tx_stalled_since.is_none() {
                watch.tx_stalled_since = Some(self.env.now_us());
            }
            let stalled = watch
                .tx_stalled_since
                .is_some_and(|t| self.env.now_us().saturating_sub(t) >= TX_STALL_US);
            stalled || tx.broken
        };

        let mut rx = self.rx.lock();
        let overflowed = self.regs.read32(INTRL0_STAT) & IRQ_RBUF_OVERFLOW != 0;
        if overflowed {
            self.regs.write32(INTRL0_CLEAR, IRQ_RBUF_OVERFLOW);
        }
        self.rx_refresh(&mut rx);
        // Overflows while the ring is empty and nothing arrives: the path
        // between the receive buffer and the ring is stuck.
        if overflowed && link_up && rx.prod == rx.cons && rx.prod == watch.rx_prod {
            watch.rx_wedged += 1;
        } else {
            watch.rx_wedged = 0;
        }
        watch.rx_prod = rx.prod;
        tx_stuck || rx.broken || watch.rx_wedged >= RX_WEDGE_POLLS
    }

    /// Resets the MAC and both rings. The PHY is left alone. Frames in the
    /// rings are lost.
    fn rebuild(&self) {
        self.env.log(
            Level::Warn,
            format_args!("genet: rings stuck, resetting the controller"),
        );
        // With both flags set nobody else touches the rings, so the slow part
        // runs without a lock.
        self.tx.lock().stopped = true;
        self.rx.lock().stopped = true;

        let hw = self.hw();
        hw.mask_interrupts();
        if !hw.stop() {
            self.env.log(
                Level::Warn,
                format_args!("genet: DMA did not report stopped"),
            );
        }
        hw.reset();
        hw.mask_interrupts();
        hw.configure(self.mac);
        let (rx_index, tx_index) = hw.start(&self.rx_buffers, &self.tx_buffers);
        hw.set_link(decode_link(self.link.load(Relaxed)));

        {
            let mut tx = self.tx.lock();
            self.stats
                .tx_errors
                .fetch_add(tx.in_flight() as u64, Relaxed);
            *tx = TxRing {
                prod: tx_index,
                cons: tx_index,
                stopped: false,
                broken: false,
            };
        }
        let mut rx = self.rx.lock();
        self.stats
            .rx_errors
            .fetch_add(rx.prod.wrapping_sub(rx.cons) as u64, Relaxed);
        *rx = RxRing {
            prod: rx_index,
            cons: rx_index,
            stopped: false,
            broken: false,
            discards_seen: 0,
        };
        drop(rx);
        *self.watch.lock() = Watch {
            tx_cons: tx_index,
            rx_prod: rx_index,
            ..Watch::default()
        };
        // A sender may be waiting for an interrupt that the reset swallowed.
        self.regs.write32(INTRL0_SET, IRQ_TXDMA_DONE);
        self.regs
            .write32(INTRL0_MASK_CLEAR, IRQ_TXDMA_DONE | IRQ_RXDMA_DONE);
    }
}

impl<M: Mmio, L: RawMutex + Send + Sync> NetDevice for Genet<M, L> {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link(&self) -> LinkState {
        match decode_link(self.link.load(Acquire)) {
            Some(l) => LinkState {
                up: true,
                mbps: l.mbps,
                full_duplex: l.full_duplex,
            },
            None => LinkState::default(),
        }
    }

    /// Call until it returns `None` after every true [`NetDevice::interrupt`].
    fn receive(&self, buf: &mut [u8]) -> Option<usize> {
        // The trait promises at least 1536 bytes, a shorter buffer only loses
        // the frames that do not fit.
        if buf.len() < 6 {
            return None;
        }
        self.rx_next(buf)
    }

    fn transmit(&self, frame: &[u8]) -> Result<(), NetError> {
        self.tx_send(frame)
    }

    /// Takes no lock and only touches the interrupt controller of the device.
    fn interrupt(&self) -> bool {
        let pending = self.regs.read32(INTRL0_STAT) & !self.regs.read32(INTRL0_MASK_STATUS);
        if pending == 0 {
            return false;
        }
        // Masked until `receive` has emptied the ring, or until `transmit`
        // finds the ring full again.
        self.regs.write32(INTRL0_MASK_SET, pending);
        self.regs.write32(INTRL0_CLEAR, pending);
        true
    }

    fn poll(&self) {
        if self.polling.swap(true, Acquire) {
            return;
        }
        self.update_link();
        if self.check_rings() {
            self.rebuild();
        }
        self.polling.store(false, Release);
    }

    fn stats(&self) -> NetStats {
        NetStats {
            rx_packets: self.stats.rx_packets.load(Relaxed),
            tx_packets: self.stats.tx_packets.load(Relaxed),
            rx_bytes: self.stats.rx_bytes.load(Relaxed),
            tx_bytes: self.stats.tx_bytes.load(Relaxed),
            rx_errors: self.stats.rx_errors.load(Relaxed),
            tx_errors: self.stats.tx_errors.load(Relaxed),
        }
    }
}

impl<M: Mmio, L: RawMutex + Send + Sync> Drop for Genet<M, L> {
    fn drop(&mut self) {
        let hw = self.hw();
        hw.mask_interrupts();
        if hw.stop() {
            // SAFETY: the engines have stopped, nothing uses the buffers, and
            // they are not touched again.
            unsafe {
                ManuallyDrop::drop(&mut self.rx_buffers);
                ManuallyDrop::drop(&mut self.tx_buffers);
            }
        } else {
            self.env.log(
                Level::Error,
                format_args!("genet: DMA did not stop, its buffers are not freed"),
            );
        }
    }
}
