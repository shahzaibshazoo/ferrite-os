//! A software model of the GENET, its PHY and the cable, behind `Mmio`.
//!
//! It is written from the behaviour of the hardware, with its own copy of the
//! register numbers, so that a wrong offset in the driver does not go unseen:
//! registers reset to their hardware values, MDIO and the PHY take time, wrong
//! RGMII delays lose every frame although the link is up, DMA is only allowed
//! into live `dma_alloc` memory, and some indices cannot be written. The
//! `qemu` switch turns on the shortcuts of QEMU's `bcm2838-genet`.

#![allow(dead_code)]

use fe_hal::mock::{MockEnv, TestLock};
use fe_hal::{DmaRegion, Env, Level, Mmio, NetDevice};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};

pub type Nic = fe_genet::Genet<Bus, TestLock>;
pub const MAC: [u8; 6] = [0xDC, 0xA6, 0x32, 0x12, 0x34, 0x56];

const SYS_REV: usize = 0x000;
const SYS_PORT: usize = 0x004;
const SYS_RBUF_FLUSH: usize = 0x008;
const OOB: usize = 0x08C;
const INT_STAT: usize = 0x200;
const INT_SET: usize = 0x204;
const INT_CLEAR: usize = 0x208;
const INT_MASK_STATUS: usize = 0x20C;
const INT_MASK_SET: usize = 0x210;
const INT_MASK_CLEAR: usize = 0x214;
const INT1_MASK_SET: usize = 0x250;
const RBUF_CTRL: usize = 0x300;
const TBUF_CTRL: usize = 0x600;
const UMAC_CMD: usize = 0x808;
const UMAC_MAC0: usize = 0x80C;
const UMAC_MAC1: usize = 0x810;
const MDIO: usize = 0xE14;
const MDIO_CFG: usize = 0xE18;
const RDMA: usize = 0x2000;
const TDMA: usize = 0x4000;
const RING: usize = 0x1000;
const RING_CFG: usize = 0x1040;
const DMA_CTRL: usize = 0x1044;
const DMA_STATUS: usize = 0x1048;

const IRQ_OVERFLOW: u32 = 1 << 9;
const IRQ_RX: u32 = 1 << 13;
const IRQ_TX: u32 = 1 << 16;

pub const SOP_EOP: u32 = 0x6000;

/// DMA control bit 20: the engine swaps the bytes of the status block.
const TSB_SWAP: u32 = 1 << 20;
/// BMCR power down.
const PDOWN: u16 = 1 << 11;
/// IDDQ low power and software reset bits of the TOP_MISC register.
pub const IDDQ_BITS: u16 = (1 << 3) | (1 << 0);
/// Expansion register 6 of block 0x0D.
const EXP_IDDQ: u16 = 0x0D06;

/// An `Env` that hands out bus addresses below 1 GiB and remembers which
/// memory is live, so that the model can check every DMA access.
pub struct TestEnv {
    inner: &'static MockEnv,
    regions: Mutex<Vec<Allocation>>,
    pub allocations_left: Mutex<usize>,
    pub log: Mutex<Vec<String>>,
}

struct Allocation {
    phys: u64,
    virt: usize,
    len: usize,
    live: bool,
}

impl TestEnv {
    pub fn leak() -> &'static TestEnv {
        Box::leak(Box::new(TestEnv {
            inner: MockEnv::leak(),
            regions: Mutex::new(Vec::new()),
            allocations_left: Mutex::new(usize::MAX),
            log: Mutex::new(Vec::new()),
        }))
    }

    pub fn live_dma(&self) -> usize {
        self.regions
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.live)
            .count()
    }

    fn translate(&self, phys: u64, len: usize) -> Option<*mut u8> {
        let regions = self.regions.lock().unwrap();
        regions
            .iter()
            .find(|r| r.live && phys >= r.phys && phys + len as u64 <= r.phys + r.len as u64)
            .map(|r| (r.virt + (phys - r.phys) as usize) as *mut u8)
    }

    pub fn logged(&self, needle: &str) -> bool {
        self.log.lock().unwrap().iter().any(|l| l.contains(needle))
    }
}

impl Env for TestEnv {
    fn now_us(&self) -> u64 {
        self.inner.now_us()
    }
    fn delay_us(&self, us: u64) {
        self.inner.delay_us(us)
    }
    fn sleep_us(&self, us: u64) {
        self.inner.sleep_us(us)
    }
    fn dma_alloc(&self, len: usize, align: usize) -> Option<DmaRegion> {
        {
            let mut left = self.allocations_left.lock().unwrap();
            *left = left.checked_sub(1)?;
        }
        let real = self.inner.dma_alloc(len, align)?;
        let mut regions = self.regions.lock().unwrap();
        let phys = 0x1000_0000 + 0x0100_0000 * regions.len() as u64;
        regions.push(Allocation {
            phys,
            virt: real.virt.as_ptr() as usize,
            len,
            live: true,
        });
        Some(DmaRegion {
            virt: real.virt,
            phys,
            len,
        })
    }
    unsafe fn dma_free(&self, region: DmaRegion) {
        for r in self.regions.lock().unwrap().iter_mut() {
            if r.phys == region.phys {
                assert!(r.live, "freed twice");
                r.live = false;
            }
        }
    }
    fn dma_wmb(&self) {
        self.inner.dma_wmb()
    }
    fn dma_rmb(&self) {
        self.inner.dma_rmb()
    }
    fn log(&self, level: Level, args: fmt::Arguments<'_>) {
        self.log.lock().unwrap().push(format!("{level:?} {args}"));
    }
}

/// What is at the other end of the cable.
#[derive(Clone, Copy)]
pub struct Partner {
    /// Clause 28 link partner ability register.
    pub lpa: u16,
    /// 1000BASE-T status bits 10 and 11.
    pub stat1000: u16,
    /// The cable only carries this much (the PHY downshifts).
    pub cable_mbps: u32,
}

impl Partner {
    pub const GIGABIT: Partner = Partner {
        lpa: 0x4DE1,
        stat1000: 0x0800,
        cable_mbps: 1000,
    };
    pub const FAST: Partner = Partner {
        lpa: 0x41E1,
        stat1000: 0,
        cable_mbps: 1000,
    };
    pub const TEN_HALF: Partner = Partner {
        lpa: 0x0021,
        stat1000: 0,
        cable_mbps: 1000,
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PhyFault {
    None,
    /// Nobody drives MDIO: reads fail.
    Absent,
    /// The MDIO state machine never finishes.
    Hang,
}

pub struct Phy {
    pub fault: PhyFault,
    pub bmcr: u16,
    pub advertise: u16,
    pub ctrl1000: u16,
    /// Miscellaneous control shadow, data bits 3 to 14.
    pub aux_misc: u16,
    aux_select: u16,
    pub clk_ctrl: u16,
    shadow_select: u16,
    mmd_ctrl: u16,
    mmd_address: u16,
    pub mmd: HashMap<(u16, u16), u16>,
    pub partner: Option<Partner>,
    reset_until: u64,
    negotiated_at: Option<u64>,
    lost_since_read: bool,
    pub resets: u32,
    exp_select: u16,
    /// Power control of the whole PHY. A reset through BMCR leaves it.
    pub iddq: u16,
}

impl Phy {
    fn new(partner: Option<Partner>) -> Phy {
        Phy {
            fault: PhyFault::None,
            bmcr: 0x1140,
            advertise: 0x01E1,
            ctrl1000: 0x0200,
            // Deliberately the wrong delays: no receive skew, transmit delay on.
            aux_misc: 0x0080,
            aux_select: 0,
            clk_ctrl: 0x0200,
            shadow_select: 0,
            mmd_ctrl: 0,
            mmd_address: 0,
            mmd: HashMap::from([((7, 0x3C), 0x0006), ((7, 0x803D), 0xC000)]),
            partner,
            reset_until: 0,
            negotiated_at: Some(0),
            lost_since_read: false,
            resets: 0,
            exp_select: 0,
            iddq: 0,
        }
    }

    fn link(&self, now: u64) -> bool {
        self.partner.is_some()
            && self.bmcr & PDOWN == 0
            && self.iddq & IDDQ_BITS == 0
            && now >= self.reset_until
            && self.negotiated_at.is_some_and(|t| now >= t)
            && self.mode().is_some()
    }

    /// Speed and duplex the PHY runs at.
    pub fn mode(&self) -> Option<(u32, bool)> {
        let p = self.partner?;
        let common = self.advertise & p.lpa;
        if p.cable_mbps >= 1000 {
            if self.ctrl1000 & 0x200 != 0 && p.stat1000 & 0x800 != 0 {
                return Some((1000, true));
            }
            if self.ctrl1000 & 0x100 != 0 && p.stat1000 & 0x400 != 0 {
                return Some((1000, false));
            }
        }
        [
            (0x100, 100, true),
            (0x080, 100, false),
            (0x040, 10, true),
            (0x020, 10, false),
        ]
        .into_iter()
        .find(|&(bit, ..)| common & bit != 0)
        .map(|(_, speed, full)| (speed, full))
    }

    /// Negotiation takes about two and a half seconds after a restart.
    fn renegotiate(&mut self, now: u64, qemu: bool) {
        self.negotiated_at = Some(if qemu { 0 } else { now + 2_500_000 });
    }

    fn read(&mut self, reg: u16, now: u64, qemu: bool) -> u16 {
        if now < self.reset_until {
            return if reg == 0 { 0x8000 } else { 0xFFFF };
        }
        match reg {
            0 => self.bmcr,
            1 => {
                let up = self.link(now);
                let latched = !qemu && std::mem::take(&mut self.lost_since_read);
                let mut v = 0x7949;
                if up && !latched {
                    v |= 0x0024;
                }
                v
            }
            2 => 0x600D,
            3 => 0x84A2,
            4 => self.advertise,
            5 => match self.partner {
                Some(p) if self.link(now) => {
                    if qemu {
                        0x4C00
                    } else {
                        p.lpa
                    }
                }
                _ => 0,
            },
            9 => self.ctrl1000,
            10 => match self.partner {
                Some(p) if self.link(now) => p.stat1000,
                _ => 0,
            },
            13 => self.mmd_ctrl,
            14 => {
                // In QEMU register 14 is plain storage, so it reads back what
                // was written last: the address, while nothing else was.
                if self.mmd_ctrl & 0xC000 == 0 || qemu {
                    self.mmd_address
                } else {
                    *self
                        .mmd
                        .get(&(self.mmd_ctrl & 0x1F, self.mmd_address))
                        .unwrap_or(&0)
                }
            }
            0x18 => {
                if qemu {
                    self.aux_select
                } else {
                    (self.aux_misc & 0x7FF8) | (self.aux_select & 7)
                }
            }
            0x19 => {
                if qemu || !self.link(now) {
                    return 0;
                }
                let code = match self.mode() {
                    Some((1000, true)) => 7,
                    Some((1000, false)) => 6,
                    Some((100, true)) => 5,
                    Some((100, false)) => 3,
                    Some((10, true)) => 2,
                    Some((10, false)) => 1,
                    _ => 0,
                };
                0x8004 | (code << 8)
            }
            0x15 => {
                if self.exp_select == EXP_IDDQ {
                    self.iddq
                } else {
                    0
                }
            }
            0x17 => self.exp_select,
            0x1C => {
                if qemu {
                    self.shadow_select
                } else if self.shadow_select & 0x7C00 == 0x0C00 {
                    0x0C00 | self.clk_ctrl
                } else {
                    self.shadow_select & 0x7C00
                }
            }
            _ => 0,
        }
    }

    fn write(&mut self, reg: u16, value: u16, now: u64, qemu: bool) {
        // A PHY in reset ignores writes, a powered down one all but BMCR and
        // the expansion registers.
        if now < self.reset_until {
            return;
        }
        if self.bmcr & PDOWN != 0 && !matches!(reg, 0 | 0x15 | 0x17) {
            return;
        }
        match reg {
            0 => {
                if value & 0x8000 != 0 {
                    self.resets += 1;
                    if qemu {
                        // QEMU stores the bit and keeps it.
                        self.bmcr = value;
                        return;
                    }
                    self.bmcr = 0x1140;
                    self.advertise = 0x01E1;
                    self.ctrl1000 = 0x0200;
                    self.clk_ctrl = 0x0200;
                    self.aux_misc = 0x0080;
                    self.reset_until = now + 1_000;
                    self.lost_since_read = true;
                    self.renegotiate(now, qemu);
                } else {
                    self.bmcr = value & !0x0200;
                    if value & 0x0200 != 0 {
                        self.lost_since_read = true;
                        self.renegotiate(now, qemu);
                    }
                }
            }
            4 => self.advertise = value,
            0x15 => {
                if self.exp_select == EXP_IDDQ {
                    self.iddq = value;
                }
            }
            0x17 => self.exp_select = value,
            9 => self.ctrl1000 = value,
            13 => self.mmd_ctrl = value,
            14 => {
                if self.mmd_ctrl & 0xC000 == 0 {
                    self.mmd_address = value;
                } else {
                    self.mmd
                        .insert((self.mmd_ctrl & 0x1F, self.mmd_address), value);
                }
            }
            0x18 => {
                if value & 7 == 7 && value & 0x8000 != 0 {
                    self.aux_misc = value & 0x7FF8;
                }
                self.aux_select = value;
            }
            0x1C => {
                if value & 0x8000 != 0 && value & 0x7C00 == 0x0C00 {
                    self.clk_ctrl = value & 0x3FF;
                }
                self.shadow_select = value;
            }
            _ => {}
        }
    }
}

#[derive(Default)]
pub struct Counts {
    pub reads: u64,
    pub writes: u64,
    pub descriptor_reads: u64,
    pub descriptor_writes: u64,
}

/// What happens to a frame that is put on the wire towards us.
#[derive(Clone)]
pub struct WireFrame {
    pub data: Vec<u8>,
    /// Replaces the status bits (default: start and end of packet).
    pub flags: u32,
    /// Replaces the length the hardware reports.
    pub length: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    BeforeWrite(usize, u32),
    AfterWrite(usize, u32),
}

#[derive(Default)]
struct Dma {
    /// Frames since the last "done" interrupt.
    done: u32,
    timer: Option<u64>,
    stopping_at: u64,
}

pub struct State {
    pub regs: HashMap<usize, u32>,
    pub phy: Phy,
    pub qemu: bool,
    /// Receive producer and transmit consumer index cannot be written.
    pub sticky_indices: bool,
    /// Raise the receive interrupt for every frame, without coalescing.
    pub immediate_rx_irq: bool,
    /// The transmit engine takes no more frames.
    pub tx_hang: bool,
    /// Frames are dropped between the receive buffer and the ring.
    pub rx_wedged: bool,
    pub dma_never_stops: bool,
    /// Frames of an earlier owner that still sit in the receive buffer.
    pub rx_fifo: VecDeque<Vec<u8>>,
    /// A wedge that only a flush of the receive buffer clears.
    pub wedge_needs_flush: bool,
    pub sent: Vec<Vec<u8>>,
    /// Frames the MAC sent that the wrong settings garbled.
    pub tx_garbled: u64,
    pub rx_garbled: u64,
    /// DMA into memory nobody owns.
    pub stray_dma: u64,
    pub counts: Counts,
    pub mac_resets: u32,
    pub hooks: Vec<(Trigger, WireFrame)>,
    mdio_done_at: Option<u64>,
    rx: Dma,
    tx: Dma,
    tx_busy_until: u64,
    tx_queue_times: VecDeque<u64>,
}

pub struct Model {
    pub env: &'static TestEnv,
    state: Mutex<State>,
}

/// The register window the driver sees.
#[derive(Clone)]
pub struct Bus(pub Arc<Model>);

impl State {
    fn get(&self, offset: usize) -> u32 {
        self.regs.get(&offset).copied().unwrap_or(0)
    }

    fn set(&mut self, offset: usize, value: u32) {
        self.regs.insert(offset, value);
    }

    fn reset_umac(&mut self) {
        // The MDIO setup is taken to survive the reset, the hardware says
        // nothing about it and this is the case that needs the driver to act.
        self.regs
            .retain(|&k, _| k == MDIO_CFG || !(0x800..0x1000).contains(&k));
        self.mac_resets += 1;
        if self.qemu {
            // A cold reset of the whole device, the PHY included.
            self.regs.retain(|&k, _| k == SYS_REV);
            self.set(RDMA + DMA_STATUS, 0x3FFFF);
            self.set(TDMA + DMA_STATUS, 0x3FFFF);
            self.set(INT_MASK_STATUS, 0);
            let partner = self.phy.partner;
            let resets = self.phy.resets;
            self.phy = Phy::new(partner);
            self.phy.resets = resets;
        }
    }

    fn dma_on(&self, base: usize) -> bool {
        let ctrl = self.get(base + DMA_CTRL);
        ctrl & 1 != 0 && ctrl & (1 << 17) != 0 && self.get(base + RING_CFG) & (1 << 16) != 0
    }

    /// The speeds of MAC and PHY agree and the RGMII block is in order.
    fn rgmii_ok(&self, now: u64) -> bool {
        if self.qemu {
            return true;
        }
        let Some((mbps, _)) = self.phy.mode() else {
            return false;
        };
        let speed = (self.get(UMAC_CMD) >> 2) & 3;
        let want = match mbps {
            1000 => 2,
            100 => 1,
            _ => 0,
        };
        let oob = self.get(OOB);
        self.phy.link(now)
            && speed == want
            && self.get(SYS_PORT) == 3
            && oob & (1 << 6) != 0
            && oob & (1 << 4) != 0
            && oob & (1 << 5) == 0
    }

    /// Exactly one side delays each clock.
    fn rx_delay_ok(&self) -> bool {
        self.qemu || self.phy.aux_misc & 0x0100 != 0
    }

    fn tx_delay_ok(&self) -> bool {
        let mac = self.get(OOB) & (1 << 16) == 0;
        let phy = self.phy.clk_ctrl & (1 << 9) != 0;
        self.qemu || (mac ^ phy)
    }

    fn mdio_finish(&mut self, now: u64) {
        let cmd = self.get(MDIO);
        let reg = ((cmd >> 16) & 0x1F) as u16;
        let address = (cmd >> 21) & 0x1F;
        let mut result = cmd & !(1 << 29);
        // In clause 45 mode a clause 22 frame reaches nobody.
        let clause22 = self.qemu || self.get(MDIO_CFG) & 1 != 0;
        let present = self.phy.fault != PhyFault::Absent && clause22 && (self.qemu || address == 1);
        if cmd & (1 << 27) != 0 {
            if present {
                let v = self.phy.read(reg, now, self.qemu);
                result = (result & !0xFFFF) | v as u32;
            } else {
                result |= 0xFFFF | (1 << 28);
            }
        } else if cmd & (1 << 26) != 0 && present {
            self.phy.write(reg, cmd as u16, now, self.qemu);
        }
        self.set(MDIO, result);
        self.mdio_done_at = None;
    }

    fn deliver(&mut self, env: &TestEnv, now: u64, frame: &WireFrame) {
        let cmd = self.get(UMAC_CMD);
        if !self.qemu {
            if !self.phy.link(now) || cmd & 2 == 0 {
                return;
            }
            if !self.rgmii_ok(now) || !self.rx_delay_ok() {
                self.rx_garbled += 1;
                return;
            }
            // The address filter of a MAC that is not promiscuous.
            let d = &frame.data;
            if cmd & (1 << 4) == 0 && d.len() >= 6 && d[..6] != self.mac_address() && d[0] != 0xFF {
                return;
            }
        }
        if !self.dma_on(RDMA) || self.get(0xFC00) & 1 != 0 {
            return;
        }
        if self.rx_wedged {
            self.set(INT_STAT, self.get(INT_STAT) | IRQ_OVERFLOW);
            return;
        }
        self.ring_store(env, now, frame);
    }

    /// From the receive buffer into the ring.
    fn ring_store(&mut self, env: &TestEnv, now: u64, frame: &WireFrame) {
        let ring = RDMA + RING;
        let size = self.get(ring + 0x10) >> 16;
        let buf_len = (self.get(ring + 0x10) & 0xFFFF) as usize;
        let prod = self.get(ring + 0x08);
        let cons = self.get(ring + 0x0C);
        if (prod as u16).wrapping_sub(cons as u16) as u32 >= size {
            let discards = (prod >> 16).saturating_add(1).min(0xFFFF);
            self.set(ring + 0x08, (discards << 16) | (prod & 0xFFFF));
            self.set(INT_STAT, self.get(INT_STAT) | IRQ_OVERFLOW);
            return;
        }
        let rbuf = self.get(RBUF_CTRL);
        let start = if rbuf & 1 != 0 { 64 } else { 0 } + if rbuf & 2 != 0 { 2 } else { 0 };
        let length = frame.length.unwrap_or((start + frame.data.len()) as u32);
        let word = self.get(ring) as usize;
        let slot = word / 3;
        let desc = RDMA + slot * 12;
        let phys = self.get(desc + 4) as u64 | ((self.get(desc + 8) as u64) << 32);
        let status = (length << 16) | frame.flags;
        let mut bytes = vec![0xA5; start];
        if rbuf & 1 != 0 {
            bytes[..64].fill(0);
            let word = if self.get(RDMA + DMA_CTRL) & TSB_SWAP != 0 {
                status.to_be_bytes()
            } else {
                status.to_le_bytes()
            };
            bytes[..4].copy_from_slice(&word);
        }
        bytes.extend_from_slice(&frame.data);
        bytes.truncate(buf_len);
        match env.translate(phys, bytes.len()) {
            // SAFETY: inside a live allocation of the test environment.
            Some(p) => unsafe { p.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) },
            None => self.stray_dma += 1,
        }
        self.set(desc, status);
        let end = self.get(ring + 0x1C) as usize;
        let next = if word + 3 > end {
            self.get(ring + 0x14)
        } else {
            word as u32 + 3
        };
        self.set(ring, next);
        self.set(
            ring + 0x08,
            (prod & 0xFFFF_0000) | ((prod as u16).wrapping_add(1) as u32),
        );
        // Interrupt coalescing.
        let threshold = self.get(ring + 0x24);
        let timeout = self.get(RDMA + 0x10AC) & 0xFFFF;
        self.rx.done += 1;
        if self.qemu || self.immediate_rx_irq || (threshold != 0 && self.rx.done >= threshold) {
            self.rx.done = 0;
            self.rx.timer = None;
            self.set(INT_STAT, self.get(INT_STAT) | IRQ_RX);
        } else if timeout != 0 && self.rx.timer.is_none() {
            self.rx.timer = Some(now + (timeout as u64 * 8192).div_ceil(1000));
        }
    }

    fn mac_address(&self) -> [u8; 6] {
        let a = self.get(UMAC_MAC0).to_be_bytes();
        let b = self.get(UMAC_MAC1).to_be_bytes();
        [a[0], a[1], a[2], a[3], b[2], b[3]]
    }

    fn transmit_one(&mut self, env: &TestEnv, now: u64) {
        let ring = TDMA + RING;
        let word = self.get(ring) as usize;
        let desc = TDMA + word / 3 * 12;
        let status = self.get(desc);
        let phys = self.get(desc + 4) as u64 | ((self.get(desc + 8) as u64) << 32);
        let len = ((status >> 16) & 0xFFF) as usize;
        let mut data = vec![0; len];
        match env.translate(phys, len) {
            // SAFETY: inside a live allocation of the test environment.
            Some(p) => unsafe { p.copy_to_nonoverlapping(data.as_mut_ptr(), len) },
            None => self.stray_dma += 1,
        }
        if self.get(TBUF_CTRL) & 1 != 0 {
            data.drain(..64.min(data.len()));
        }
        let complete = status & SOP_EOP == SOP_EOP && status & (1 << 6) != 0;
        let on_wire =
            self.qemu || (self.get(UMAC_CMD) & 1 != 0 && self.rgmii_ok(now) && self.tx_delay_ok());
        if complete && on_wire {
            self.sent.push(data);
        } else if self.phy.link(now) {
            self.tx_garbled += 1;
        }
        let end = self.get(ring + 0x1C) as usize;
        let next = if word + 3 > end {
            self.get(ring + 0x14)
        } else {
            word as u32 + 3
        };
        self.set(ring, next);
        let cons = (self.get(ring + 0x08) as u16).wrapping_add(1);
        self.set(ring + 0x08, cons as u32);
        self.tx.done += 1;
        let threshold = self.get(ring + 0x24);
        if self.qemu || (threshold != 0 && self.tx.done >= threshold) {
            self.tx.done = 0;
            self.set(INT_STAT, self.get(INT_STAT) | IRQ_TX);
        }
    }

    /// Lets everything happen that is due by now.
    fn advance(&mut self, env: &TestEnv, now: u64) {
        if self.mdio_done_at.is_some_and(|t| now >= t) {
            self.mdio_finish(now);
        }
        // A transaction that hung finishes once the PHY lets go again.
        if self.mdio_done_at.is_none()
            && self.get(MDIO) & (1 << 29) != 0
            && self.phy.fault != PhyFault::Hang
        {
            self.mdio_finish(now);
        }
        for base in [RDMA, TDMA] {
            let stopping = if base == RDMA {
                self.rx.stopping_at
            } else {
                self.tx.stopping_at
            };
            if stopping != 0 && now >= stopping && !self.dma_never_stops {
                self.set(base + DMA_STATUS, self.get(base + DMA_STATUS) | 1);
            }
        }
        while self.dma_on(RDMA)
            && let Some(data) = self.rx_fifo.pop_front()
        {
            let frame = WireFrame {
                data,
                flags: SOP_EOP,
                length: None,
            };
            self.ring_store(env, now, &frame);
        }
        if self.rx.timer.is_some_and(|t| now >= t) {
            self.rx.timer = None;
            self.rx.done = 0;
            self.set(INT_STAT, self.get(INT_STAT) | IRQ_RX);
        }
        // One frame after the other at the speed of the wire.
        while !self.tx_hang && self.dma_on(TDMA) {
            let ring = TDMA + RING;
            let queued = (self.get(ring + 0x0C) as u16).wrapping_sub(self.get(ring + 0x08) as u16);
            if queued == 0 {
                self.tx_queue_times.clear();
                break;
            }
            let desc = TDMA + self.get(ring) as usize / 3 * 12;
            let bits = (((self.get(desc) >> 16) & 0xFFF).saturating_sub(64) as u64 + 24) * 8;
            let mbps = self.phy.mode().map_or(1000, |m| m.0) as u64;
            let time = if self.qemu { 0 } else { bits.div_ceil(mbps) };
            let queued_at = *self.tx_queue_times.front().unwrap_or(&now);
            let done_at = self.tx_busy_until.max(queued_at) + time;
            if done_at > now {
                break;
            }
            self.tx_busy_until = done_at;
            self.tx_queue_times.pop_front();
            self.transmit_one(env, now);
        }
    }

    fn write(&mut self, env: &TestEnv, now: u64, offset: usize, value: u32) {
        match offset {
            INT_SET => self.set(INT_STAT, self.get(INT_STAT) | value),
            INT_CLEAR => self.set(INT_STAT, self.get(INT_STAT) & !value),
            INT_MASK_SET => self.set(INT_MASK_STATUS, self.get(INT_MASK_STATUS) | value),
            INT_MASK_CLEAR => self.set(INT_MASK_STATUS, self.get(INT_MASK_STATUS) & !value),
            INT_STAT | INT_MASK_STATUS => {}
            SYS_REV => {}
            SYS_RBUF_FLUSH => {
                if value & 2 != 0 && self.get(SYS_RBUF_FLUSH) & 2 == 0 && !self.qemu {
                    self.reset_umac();
                }
                if value & 1 != 0 {
                    self.rx_fifo.clear();
                    if self.wedge_needs_flush {
                        self.rx_wedged = false;
                    }
                }
                self.set(offset, value);
            }
            UMAC_CMD => {
                if value & (1 << 13) != 0 {
                    self.reset_umac();
                    let kept = if self.qemu { value & !(1 << 13) } else { value };
                    self.set(offset, kept);
                } else if self.get(SYS_RBUF_FLUSH) & 2 == 0 {
                    self.set(offset, value);
                }
            }
            MDIO => {
                self.set(offset, value);
                if value & (1 << 29) != 0 {
                    if self.qemu {
                        self.mdio_finish(now);
                    } else if self.phy.fault != PhyFault::Hang {
                        self.mdio_done_at = Some(now + 26);
                    }
                }
            }
            _ if offset == RDMA + DMA_CTRL || offset == TDMA + DMA_CTRL => {
                let base = offset - DMA_CTRL;
                self.set(offset, value);
                let stopping = if value & 1 == 0 {
                    now + if self.qemu { 0 } else { 30 }
                } else {
                    0
                };
                if value & 1 != 0 || self.dma_never_stops {
                    self.set(base + DMA_STATUS, self.get(base + DMA_STATUS) & !1);
                } else if self.qemu {
                    self.set(base + DMA_STATUS, !value & 0x3FFFF);
                }
                if base == RDMA {
                    self.rx.stopping_at = stopping;
                } else {
                    self.tx.stopping_at = stopping;
                }
            }
            _ if offset == RDMA + RING + 0x08 && self.sticky_indices => {
                // Only the discard counter can be cleared.
                self.set(offset, self.get(offset) & 0xFFFF);
            }
            _ if offset == TDMA + RING + 0x08 && self.sticky_indices => {}
            _ if offset == TDMA + RING + 0x0C => {
                let old = self.get(offset) as u16;
                for _ in 0..(value as u16).wrapping_sub(old).min(256) {
                    self.tx_queue_times.push_back(now);
                }
                self.set(offset, value);
                self.advance(env, now);
            }
            _ => self.set(offset, value),
        }
    }
}

impl Model {
    pub fn new(partner: Option<Partner>) -> Arc<Model> {
        let mut state = State {
            regs: HashMap::new(),
            phy: Phy::new(partner),
            qemu: false,
            sticky_indices: false,
            immediate_rx_irq: false,
            tx_hang: false,
            rx_wedged: false,
            dma_never_stops: false,
            rx_fifo: VecDeque::new(),
            wedge_needs_flush: false,
            sent: Vec::new(),
            tx_garbled: 0,
            rx_garbled: 0,
            stray_dma: 0,
            counts: Counts::default(),
            mac_resets: 0,
            hooks: Vec::new(),
            mdio_done_at: None,
            rx: Dma::default(),
            tx: Dma::default(),
            tx_busy_until: 0,
            tx_queue_times: VecDeque::new(),
        };
        state.set(SYS_REV, 0x0600_0000);
        state.set(MDIO_CFG, 1);
        state.set(INT_MASK_STATUS, u32::MAX);
        state.set(RDMA + DMA_STATUS, 0x3FFFF);
        state.set(TDMA + DMA_STATUS, 0x3FFFF);
        Arc::new(Model {
            env: TestEnv::leak(),
            state: Mutex::new(state),
        })
    }

    pub fn qemu() -> Arc<Model> {
        let m = Model::new(Some(Partner::GIGABIT));
        m.with(|s| {
            s.qemu = true;
            s.set(INT_MASK_STATUS, 0);
        });
        m
    }

    /// The state boot firmware may leave behind: block held in reset, both DMA
    /// engines running into memory of the previous owner, interrupts open and
    /// indices somewhere in the middle.
    pub fn leave_dirty(&self, rx_index: u16, tx_index: u16) {
        self.with(|s| {
            s.set(SYS_RBUF_FLUSH, 2);
            s.set(INT_MASK_STATUS, 0);
            s.set(INT_STAT, 0x0001_2030);
            for base in [RDMA, TDMA] {
                s.set(base + DMA_CTRL, 1 | (1 << 17) | (1 << 1));
                s.set(base + RING_CFG, (1 << 16) | 1);
                s.set(base + DMA_STATUS, 0);
                for slot in 0..256 {
                    s.set(base + slot * 12 + 4, 0x0030_0000);
                }
            }
            s.set(RDMA + RING + 0x08, rx_index as u32);
            s.set(RDMA + RING + 0x0C, rx_index.wrapping_sub(3) as u32);
            s.set(TDMA + RING + 0x08, tx_index as u32);
            s.set(TDMA + RING + 0x0C, tx_index as u32);
            s.set(UMAC_CMD, 0x3);
            s.set(0xFC00, 1);
            s.set(0xFC04, 0xFFFF);
        });
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn tick(&self) {
        let now = self.env.now_us();
        self.with(|s| s.advance(self.env, now));
    }

    pub fn reg(&self, offset: usize) -> u32 {
        self.with(|s| s.get(offset))
    }

    /// The first interrupt line, as the GIC sees it.
    pub fn irq(&self) -> bool {
        self.tick();
        self.with(|s| s.get(INT_STAT) & !s.get(INT_MASK_STATUS) != 0)
    }

    pub fn wire(&self, frame: WireFrame) {
        let now = self.env.now_us();
        self.with(|s| {
            s.advance(self.env, now);
            s.deliver(self.env, now, &frame);
        });
    }

    pub fn inject(&self, data: &[u8]) {
        self.wire(WireFrame {
            data: data.to_vec(),
            flags: SOP_EOP,
            length: None,
        });
    }

    /// Free receive descriptors.
    pub fn rx_free(&self) -> u32 {
        self.with(|s| {
            let ring = RDMA + RING;
            256 - (s.get(ring + 8) as u16).wrapping_sub(s.get(ring + 0x0C) as u16) as u32
        })
    }

    pub fn sent(&self) -> Vec<Vec<u8>> {
        self.tick();
        self.with(|s| std::mem::take(&mut s.sent))
    }

    fn hooked(&self, state: &mut State, now: u64, trigger: Trigger) {
        let mut i = 0;
        while i < state.hooks.len() {
            let fits = match (state.hooks[i].0, trigger) {
                (Trigger::BeforeWrite(a, m), Trigger::BeforeWrite(b, v))
                | (Trigger::AfterWrite(a, m), Trigger::AfterWrite(b, v)) => a == b && m & v != 0,
                _ => false,
            };
            if fits {
                let (_, frame) = state.hooks.remove(i);
                state.deliver(self.env, now, &frame);
            } else {
                i += 1;
            }
        }
    }
}

impl Mmio for Bus {
    fn read32(&self, offset: usize) -> u32 {
        assert!(offset < 0x1_0000 && offset % 4 == 0, "read at {offset:#x}");
        let model = &self.0;
        let now = model.env.now_us();
        model.with(|s| {
            s.advance(model.env, now);
            s.counts.reads += 1;
            if (RDMA..RDMA + 0xC00).contains(&offset) || (TDMA..TDMA + 0xC00).contains(&offset) {
                s.counts.descriptor_reads += 1;
            }
            s.get(offset)
        })
    }

    fn write32(&self, offset: usize, value: u32) {
        assert!(offset < 0x1_0000 && offset % 4 == 0, "write at {offset:#x}");
        let model = &self.0;
        let now = model.env.now_us();
        model.with(|s| {
            s.advance(model.env, now);
            s.counts.writes += 1;
            if (RDMA..RDMA + 0xC00).contains(&offset) || (TDMA..TDMA + 0xC00).contains(&offset) {
                s.counts.descriptor_writes += 1;
            }
            model.hooked(s, now, Trigger::BeforeWrite(offset, value));
            s.write(model.env, now, offset, value);
            model.hooked(s, now, Trigger::AfterWrite(offset, value));
        });
    }
}

/// A frame to our address with a recognisable payload.
pub fn frame(seq: u32, len: usize) -> Vec<u8> {
    let mut f = vec![0; len];
    f[..6].copy_from_slice(&MAC);
    f[6..12].copy_from_slice(&[2, 0, 0, 0, 0, 1]);
    f[12..14].copy_from_slice(&[0x08, 0x00]);
    for (i, b) in f.iter_mut().enumerate().skip(14) {
        *b = (seq as usize).wrapping_add(i * 7) as u8;
    }
    if len >= 18 {
        f[14..18].copy_from_slice(&seq.to_be_bytes());
    }
    f
}

pub fn open(model: &Arc<Model>) -> Result<Nic, fe_genet::GenetError> {
    Nic::new(Bus(model.clone()), model.env, MAC)
}

/// Time passes and the kernel polls twice a second.
pub fn run(model: &Model, nic: &Nic, us: u64) {
    for _ in 0..us.div_ceil(500_000) {
        model.env.delay_us(500_000);
        model.tick();
        nic.poll();
    }
}

/// A controller with the link negotiated.
pub fn up(partner: Partner) -> (Arc<Model>, Nic) {
    let model = Model::new(Some(partner));
    let nic = open(&model).expect("init");
    run(&model, &nic, 3_500_000);
    assert!(nic.link().up, "{:?}", model.env.log.lock().unwrap());
    (model, nic)
}

/// The network thread after an interrupt.
pub fn drain(nic: &Nic) -> Vec<Vec<u8>> {
    let mut buf = [0; 1536];
    let mut all = Vec::new();
    while let Some(n) = nic.receive(&mut buf) {
        all.push(buf[..n].to_vec());
    }
    all
}
