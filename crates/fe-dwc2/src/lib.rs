//! Synopsys DesignWare Hi-Speed USB 2.0 OTG Controller (DWC2) host-mode driver.
//!
//! Used on Raspberry Pi 3 Model B+ (BCM2837B0 at physical address `0x3F98_0000`,
//! GPU IRQ 9) behind [`fe_usb::host::HostController`].
//!
//! Supports DMA host channels, root port power/reset/speed detection, control,
//! bulk, interrupt IN transfers, and USB 2.0 split transactions (`HCSPLT`) for
//! Low/Full-speed devices behind High-speed hubs.
#![no_std]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};
use fe_hal::{DmaRegion, Env, Level, Mmio, Mutex, RawMutex};
use fe_usb::host::{
    ControlData, DeviceId, EndpointConfig, EndpointKind, HostController, HubInfo, PortStatus,
    Setup, Speed, Topology, Translator, UsbError, UsbResult,
};

// Core Global registers (0x000..0x104)
const GAHBCFG: usize = 0x008;
const GUSBCFG: usize = 0x00C;
const GRSTCTL: usize = 0x010;
const GINTSTS: usize = 0x014;
const GINTMSK: usize = 0x018;
const GRXFSIZ: usize = 0x024;
const GNPTXFSIZ: usize = 0x028;
const GSNPSID: usize = 0x040;
const GHWCFG2: usize = 0x048;
const HPTXFSIZ: usize = 0x100;

// Host Mode registers (0x400..0x700)
const HCFG: usize = 0x400;
const HFNUM: usize = 0x408;
const HAINT: usize = 0x414;
const HAINTMSK: usize = 0x418;
const HPRT: usize = 0x440;
const HC_BASE: usize = 0x500;
const HC_STRIDE: usize = 0x20;
const HCCHAR: usize = 0x00;
const HCSPLT: usize = 0x04;
const HCINT: usize = 0x08;
const HCINTMSK: usize = 0x0C;
const HCTSIZ: usize = 0x10;
const HCDMA: usize = 0x14;
const PCGCCTL: usize = 0xE00;

// GAHBCFG bits
const GAHBCFG_GLBLINTRMSK: u32 = 1 << 0;
const GAHBCFG_HBSTLEN_INCR4: u32 = 3 << 1;
const GAHBCFG_DMAEN: u32 = 1 << 5;

// GUSBCFG bits
const GUSBCFG_TRDT_MASK: u32 = 0xF << 10;
const GUSBCFG_TRDT_5: u32 = 5 << 10;
const GUSBCFG_FORCE_HOST: u32 = 1 << 29;
const GUSBCFG_FORCE_DEV: u32 = 1 << 30;

// GRSTCTL bits
const GRSTCTL_CSFTRST: u32 = 1 << 0;
const GRSTCTL_RXFFLSH: u32 = 1 << 4;
const GRSTCTL_TXFFLSH: u32 = 1 << 5;
const GRSTCTL_TXFNUM_ALL: u32 = 0x10 << 6;
const GRSTCTL_AHBIDLE: u32 = 1 << 31;

// GINTSTS / GINTMSK bits
const GINT_PRTINT: u32 = 1 << 24;
const GINT_HCHINT: u32 = 1 << 25;

// HPRT bits
const HPRT_CONNSTS: u32 = 1 << 0;
const HPRT_CONNDET: u32 = 1 << 1;
const HPRT_ENA: u32 = 1 << 2;
const HPRT_ENCHNG: u32 = 1 << 3;
const HPRT_OVRCURRACT: u32 = 1 << 4;
const HPRT_OVRCURRCHNG: u32 = 1 << 5;
const HPRT_RST: u32 = 1 << 8;
const HPRT_PWR: u32 = 1 << 12;
const HPRT_SPD_SHIFT: u32 = 17;
const HPRT_SPD_MASK: u32 = 3 << HPRT_SPD_SHIFT;
/// Write-1-to-clear bits in HPRT (including PRTENA which disables the port if written 1).
const HPRT_W1C_MASK: u32 = HPRT_CONNDET | HPRT_ENA | HPRT_ENCHNG | HPRT_OVRCURRCHNG;
const HPRT_CHANGE_MASK: u32 = HPRT_CONNDET | HPRT_ENCHNG | HPRT_OVRCURRCHNG;

// HCCHAR bits
const HCCHAR_EPDIR_IN: u32 = 1 << 15;
const HCCHAR_LSPDDEV: u32 = 1 << 17;
const HCCHAR_MC_ONE: u32 = 1 << 20;
const HCCHAR_ODDFRM: u32 = 1 << 29;
const HCCHAR_CHDIS: u32 = 1 << 30;
const HCCHAR_CHENA: u32 = 1 << 31;

// HCSPLT bits
const HCSPLT_XACTPOS_ALL: u32 = 3 << 14;
const HCSPLT_COMPSPLT: u32 = 1 << 16;
const HCSPLT_SPLTENA: u32 = 1 << 31;

// HCINT bits
const HCINT_XFERCOMP: u32 = 1 << 0;
const HCINT_CHHLTD: u32 = 1 << 1;
const HCINT_AHBERR: u32 = 1 << 2;
const HCINT_STALL: u32 = 1 << 3;
const HCINT_NAK: u32 = 1 << 4;
#[cfg(test)]
const HCINT_ACK: u32 = 1 << 5;
const HCINT_NYET: u32 = 1 << 6;
const HCINT_XACTERR: u32 = 1 << 7;
const HCINT_BBLERR: u32 = 1 << 8;
const HCINT_DATATGLERR: u32 = 1 << 10;

// PID encodings in HCTSIZ[30:29]
const PID_DATA0: u32 = 0;
const PID_DATA1: u32 = 2;
const PID_SETUP: u32 = 3;

// Endpoint types in HCCHAR[19:18]
const EPTYPE_CTRL: u32 = 0;
const EPTYPE_ISO: u32 = 1;
const EPTYPE_BULK: u32 = 2;
const EPTYPE_INTR: u32 = 3;

const MAX_DEVICES: usize = 32;
const DMA_BUF_LEN: usize = 16 * 1024;
const MAX_INTR_QUEUE: usize = 16;
const SET_ADDRESS: u8 = 5;

/// BCM2835/BCM2837 uncached VideoCore DMA bus alias.
pub const BCM2835_DMA_BUS_ALIAS: u32 = 0xC000_0000;

/// Initialization errors from [`Dwc2::new`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// Register `GSNPSID` did not contain the Synopsys OTG signature `0x4F54xxxx`.
    BadSignature(u32),
    /// Controller failed to leave reset or idle within the timeout.
    ResetTimeout,
    /// Could not allocate the DMA transfer buffer.
    NoDmaMemory,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadSignature(id) => write!(f, "unexpected DWC2 core id {id:#010x}"),
            Error::ResetTimeout => f.write_str("DWC2 core reset timed out"),
            Error::NoDmaMemory => f.write_str("no DMA memory for DWC2 transfer buffer"),
        }
    }
}

/// Configuration for [`Dwc2::new`].
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// ORed onto the 32-bit DMA physical address written to `HCDMA`.
    /// Use [`BCM2835_DMA_BUS_ALIAS`] on Raspberry Pi 3 and `0` in host tests.
    pub dma_bus_alias: u32,
    /// Timeout for core reset and FIFO flush in microseconds.
    pub reset_timeout_us: u64,
    /// USB root port reset hold time in microseconds (USB 2.0 requires >= 50 ms).
    pub port_reset_us: u64,
    /// Post-reset and post-SET_ADDRESS recovery delay in microseconds.
    pub recovery_us: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dma_bus_alias: BCM2835_DMA_BUS_ALIAS,
            reset_timeout_us: 500_000,
            port_reset_us: 60_000,
            recovery_us: 10_000,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct EpState {
    config: EndpointConfig,
    toggle: u8,
}

struct IntrQueue {
    dev: DeviceId,
    endpoint: u8,
    report_len: usize,
    reports: VecDeque<Vec<u8>>,
}

struct DeviceSlot {
    address: u8,
    speed: Speed,
    control_mps: u16,
    translator: Option<Translator>,
    endpoints: Vec<EpState>,
}

struct DmaBuf {
    region: DmaRegion,
    env: &'static dyn Env,
}

impl DmaBuf {
    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `region` is exclusively owned by `DmaBuf` under the transfer mutex.
        unsafe { core::slice::from_raw_parts_mut(self.region.virt.as_ptr(), self.region.len) }
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: `region` is exclusively owned by `DmaBuf` under the transfer mutex.
        unsafe { core::slice::from_raw_parts(self.region.virt.as_ptr(), self.region.len) }
    }

    fn bus_addr(&self, alias: u32) -> u32 {
        (self.region.phys as u32) | alias
    }
}

impl Drop for DmaBuf {
    fn drop(&mut self) {
        // SAFETY: `region` came from `env.dma_alloc` and is never used after drop.
        unsafe { self.env.dma_free(self.region) };
    }
}

struct State {
    devices: [Option<DeviceSlot>; MAX_DEVICES],
    intr_queues: Vec<IntrQueue>,
    dma: DmaBuf,
}

/// Synopsys DWC2 USB 2.0 host controller.
pub struct Dwc2<M: Mmio, L: RawMutex> {
    regs: M,
    env: &'static dyn Env,
    config: Config,
    num_channels: u8,
    state: Mutex<L, State>,
    port_changed: AtomicBool,
    stopped: AtomicBool,
}

// SAFETY: `DmaRegion` inside `State` is synchronized by `Mutex<L, State>`, and `M: Mmio` + `Env` are `Send + Sync`.
unsafe impl<M: Mmio, L: RawMutex> Send for Dwc2<M, L> {}
unsafe impl<M: Mmio, L: RawMutex> Sync for Dwc2<M, L> {}

#[derive(Clone, Copy)]
struct XferSpec {
    dev_addr: u8,
    ep_num: u8,
    ep_type: u32,
    is_in: bool,
    mps: u16,
    speed: Speed,
    translator: Option<Translator>,
    pid: u32,
}

impl<M: Mmio, L: RawMutex> Dwc2<M, L> {
    /// Resets the DWC2 core, forces host mode, configures FIFOs and DMA, and powers the root port.
    pub fn new(env: &'static dyn Env, regs: M, config: Config) -> Result<Self, Error> {
        let snpsid = regs.read32(GSNPSID);
        if (snpsid >> 16) != 0x4F54 {
            return Err(Error::BadSignature(snpsid));
        }
        let hwcfg2 = regs.read32(GHWCFG2);
        let num_channels = ((((hwcfg2 >> 14) & 0xF) + 1).clamp(1, 16)) as u8;

        let region = env.dma_alloc(DMA_BUF_LEN, 64).ok_or(Error::NoDmaMemory)?;
        let dma = DmaBuf { region, env };

        let ctrl = Self {
            regs,
            env,
            config,
            num_channels,
            state: Mutex::new(State {
                devices: [const { None }; MAX_DEVICES],
                intr_queues: Vec::new(),
                dma,
            }),
            port_changed: AtomicBool::new(true),
            stopped: AtomicBool::new(false),
        };
        ctrl.init_hardware()?;
        env.log(
            Level::Info,
            format_args!(
                "dwc2: core {snpsid:#010x}, {} host channels ready",
                ctrl.num_channels
            ),
        );
        Ok(ctrl)
    }

    fn wait_key(&self) -> usize {
        self as *const Self as usize
    }

    fn init_hardware(&self) -> Result<(), Error> {
        // Wake PHY clock and mask interrupts during reset.
        self.regs.write32(PCGCCTL, 0);
        self.regs.write32(GAHBCFG, 0);
        self.regs.write32(GINTMSK, 0);

        // Wait for AHB idle then trigger core soft reset.
        self.wait_reg_bit(GRSTCTL, GRSTCTL_AHBIDLE, true)?;
        self.regs.write32(GRSTCTL, GRSTCTL_CSFTRST);
        self.wait_reg_bit(GRSTCTL, GRSTCTL_CSFTRST, false)?;
        self.wait_reg_bit(GRSTCTL, GRSTCTL_AHBIDLE, true)?;

        // Force host mode and configure turnaround time for 8-bit UTMI PHY.
        let mut usbcfg = self.regs.read32(GUSBCFG);
        usbcfg &= !(GUSBCFG_FORCE_DEV | GUSBCFG_TRDT_MASK);
        usbcfg |= GUSBCFG_FORCE_HOST | GUSBCFG_TRDT_5;
        self.regs.write32(GUSBCFG, usbcfg);
        self.env.sleep_us(25_000.min(self.config.reset_timeout_us));

        // Configure host clock (30/60 MHz for HS/FS/LS) and dynamic FIFO sizing.
        self.regs.write32(HCFG, 0);
        self.regs.write32(GRXFSIZ, 1024);
        self.regs.write32(GNPTXFSIZ, (1024 << 16) | 1024);
        self.regs.write32(HPTXFSIZ, (1024 << 16) | 2048);

        // Flush TX and RX FIFOs.
        self.regs
            .write32(GRSTCTL, GRSTCTL_TXFFLSH | GRSTCTL_TXFNUM_ALL);
        self.wait_reg_bit(GRSTCTL, GRSTCTL_TXFFLSH, false)?;
        self.regs.write32(GRSTCTL, GRSTCTL_RXFFLSH);
        self.wait_reg_bit(GRSTCTL, GRSTCTL_RXFFLSH, false)?;

        // Clear all channel interrupts.
        for ch in 0..usize::from(self.num_channels) {
            self.regs.write32(Self::hc(ch, HCINT), u32::MAX);
            self.regs.write32(Self::hc(ch, HCINTMSK), 0);
        }
        self.regs.write32(HAINTMSK, 0);
        self.regs.write32(GINTSTS, u32::MAX);

        // Enable DMA mode (INCR4 bursts) and global interrupts.
        self.regs.write32(
            GAHBCFG,
            GAHBCFG_DMAEN | GAHBCFG_HBSTLEN_INCR4 | GAHBCFG_GLBLINTRMSK,
        );
        self.regs.write32(GINTMSK, GINT_PRTINT | GINT_HCHINT);

        // Power the root port without accidentally clearing W1C bits (especially PRTENA).
        let hprt = (self.regs.read32(HPRT) & !HPRT_W1C_MASK) | HPRT_PWR;
        self.regs.write32(HPRT, hprt);
        Ok(())
    }

    fn wait_reg_bit(&self, reg: usize, bit: u32, set: bool) -> Result<(), Error> {
        let start = self.env.now_us();
        loop {
            let v = self.regs.read32(reg);
            if ((v & bit) != 0) == set {
                return Ok(());
            }
            if self.env.now_us().saturating_sub(start) >= self.config.reset_timeout_us {
                return Err(Error::ResetTimeout);
            }
            self.env.delay_us(10);
        }
    }

    #[inline]
    fn hc(ch: usize, reg: usize) -> usize {
        HC_BASE + ch * HC_STRIDE + reg
    }

    #[cfg(test)]
    fn dma_base_ptr(&self) -> usize {
        self.state.lock().dma.region.virt.as_ptr() as usize
    }

    /// Number of hardware host channels reported by `GHWCFG2`.
    pub fn channel_count(&self) -> u8 {
        self.num_channels
    }

    /// Interrupt service routine. Acknowledges DWC2 interrupt sources and wakes waiters.
    pub fn handle_interrupt(&self) -> bool {
        let sts = self.regs.read32(GINTSTS);
        let msk = self.regs.read32(GINTMSK);
        let active = sts & msk;
        if active == 0 {
            return false;
        }
        if active & GINT_PRTINT != 0 {
            self.port_changed.store(true, Ordering::Release);
            // PRTINT is level-triggered from HPRT change bits; mask until clear_port_changes().
            self.regs.modify32(GINTMSK, GINT_PRTINT, 0);
        }
        if active & GINT_HCHINT != 0 {
            let haint = self.regs.read32(HAINT);
            for ch in 0..usize::from(self.num_channels) {
                if haint & (1 << ch) != 0 {
                    // Disable further channel interrupts on halted channel; transfer runner clears HCINT.
                    self.regs.write32(Self::hc(ch, HCINTMSK), 0);
                }
            }
        }
        // Clear write-1-to-clear status bits (PRTINT/HCHINT are RO status mirrors).
        let w1c = active & !(GINT_PRTINT | GINT_HCHINT);
        if w1c != 0 {
            self.regs.write32(GINTSTS, w1c);
        }
        self.env.notify(self.wait_key());
        true
    }

    /// Halts active host channels and removes port power before reboot or shutdown.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.regs.write32(GINTMSK, 0);
        self.regs.write32(GAHBCFG, 0);
        for ch in 0..usize::from(self.num_channels) {
            let c = self.regs.read32(Self::hc(ch, HCCHAR));
            if c & HCCHAR_CHENA != 0 {
                self.regs.write32(Self::hc(ch, HCCHAR), c | HCCHAR_CHDIS);
            }
            self.regs.write32(Self::hc(ch, HCINTMSK), 0);
            self.regs.write32(Self::hc(ch, HCINT), u32::MAX);
        }
        let hprt = self.regs.read32(HPRT) & !(HPRT_W1C_MASK | HPRT_PWR);
        self.regs.write32(HPRT, hprt);
        self.env.notify(self.wait_key());
    }

    fn decode_speed(hprt: u32) -> Option<Speed> {
        if hprt & HPRT_CONNSTS == 0 {
            return None;
        }
        match (hprt & HPRT_SPD_MASK) >> HPRT_SPD_SHIFT {
            0 => Some(Speed::High),
            1 => Some(Speed::Full),
            2 => Some(Speed::Low),
            _ => None,
        }
    }

    /// Runs a single DMA USB packet phase on channel 0, handling split transactions when required.
    fn run_phase(
        &self,
        dma: &mut DmaBuf,
        spec: XferSpec,
        data_len: usize,
        timeout_us: u64,
        fail_on_nak: bool,
    ) -> UsbResult<(usize, u32)> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(UsbError::Gone);
        }
        let mps = usize::from(spec.mps.max(8));
        if data_len > DMA_BUF_LEN {
            return Err(UsbError::Invalid);
        }
        let start = self.env.now_us();
        let pkt_cnt = if data_len == 0 {
            1u32
        } else {
            data_len.div_ceil(mps) as u32
        };
        let mut cur_pid = spec.pid;
        let use_split = spec.translator.is_some() && matches!(spec.speed, Speed::Low | Speed::Full);

        loop {
            if self.stopped.load(Ordering::Acquire) {
                return Err(UsbError::Gone);
            }
            if !use_split {
                let hcint = self.execute_channel(
                    0,
                    dma,
                    spec,
                    data_len as u32,
                    pkt_cnt,
                    cur_pid,
                    0,
                    timeout_us.saturating_sub(self.env.now_us().saturating_sub(start)),
                )?;
                let hctsiz_after = self.regs.read32(Self::hc(0, HCTSIZ));
                cur_pid = (hctsiz_after >> 29) & 3;
                if hcint & HCINT_STALL != 0 {
                    return Err(UsbError::Stall);
                }
                if hcint & (HCINT_AHBERR | HCINT_XACTERR | HCINT_BBLERR | HCINT_DATATGLERR) != 0 {
                    return Err(UsbError::Io);
                }
                if hcint & HCINT_XFERCOMP != 0 {
                    let rem = (hctsiz_after & 0x7_FFFF) as usize;
                    let transferred = if spec.is_in {
                        data_len.saturating_sub(rem)
                    } else {
                        data_len
                    };
                    return Ok((transferred, cur_pid));
                }
                if hcint & HCINT_NAK != 0 {
                    if fail_on_nak {
                        return Err(UsbError::Timeout);
                    }
                    if self.env.now_us().saturating_sub(start) >= timeout_us {
                        return Err(UsbError::Timeout);
                    }
                    self.env.sleep_us(500);
                    continue;
                }
                if self.env.now_us().saturating_sub(start) >= timeout_us {
                    return Err(UsbError::Timeout);
                }
                self.env.delay_us(50);
            } else {
                // Split transaction (SSPLIT followed by CSPLIT) for LS/FS behind HS hub.
                let tr = spec.translator.ok_or(UsbError::Invalid)?;
                let base_splt = u32::from(tr.port & 0x7F)
                    | (u32::from(tr.hub & 0x7F) << 7)
                    | HCSPLT_XACTPOS_ALL
                    | HCSPLT_SPLTENA;

                let rem_us = timeout_us.saturating_sub(self.env.now_us().saturating_sub(start));
                let s_int = self.execute_channel(
                    0,
                    dma,
                    spec,
                    data_len as u32,
                    pkt_cnt,
                    cur_pid,
                    base_splt,
                    rem_us,
                )?;
                if s_int & HCINT_STALL != 0 {
                    return Err(UsbError::Stall);
                }
                if s_int & (HCINT_AHBERR | HCINT_XACTERR | HCINT_BBLERR) != 0 {
                    return Err(UsbError::Io);
                }
                if s_int & HCINT_NAK != 0 {
                    if fail_on_nak {
                        return Err(UsbError::Timeout);
                    }
                    if self.env.now_us().saturating_sub(start) >= timeout_us {
                        return Err(UsbError::Timeout);
                    }
                    self.env.sleep_us(500);
                    continue;
                }

                // Complete-Split loop until transfer completes or NYET times out.
                loop {
                    let rem_us = timeout_us.saturating_sub(self.env.now_us().saturating_sub(start));
                    let c_int = self.execute_channel(
                        0,
                        dma,
                        spec,
                        data_len as u32,
                        pkt_cnt,
                        cur_pid,
                        base_splt | HCSPLT_COMPSPLT,
                        rem_us,
                    )?;
                    let hctsiz_after = self.regs.read32(Self::hc(0, HCTSIZ));
                    cur_pid = (hctsiz_after >> 29) & 3;
                    if c_int & HCINT_STALL != 0 {
                        return Err(UsbError::Stall);
                    }
                    if c_int & (HCINT_AHBERR | HCINT_XACTERR | HCINT_BBLERR | HCINT_DATATGLERR) != 0
                    {
                        return Err(UsbError::Io);
                    }
                    if c_int & HCINT_XFERCOMP != 0 {
                        let rem = (hctsiz_after & 0x7_FFFF) as usize;
                        let transferred = if spec.is_in {
                            data_len.saturating_sub(rem)
                        } else {
                            data_len
                        };
                        return Ok((transferred, cur_pid));
                    }
                    if c_int & HCINT_NYET != 0 {
                        if self.env.now_us().saturating_sub(start) >= timeout_us {
                            return Err(UsbError::Timeout);
                        }
                        self.env.delay_us(125);
                        continue;
                    }
                    if c_int & HCINT_NAK != 0 {
                        if fail_on_nak {
                            return Err(UsbError::Timeout);
                        }
                        break;
                    }
                    if self.env.now_us().saturating_sub(start) >= timeout_us {
                        return Err(UsbError::Timeout);
                    }
                    break;
                }
                if self.env.now_us().saturating_sub(start) >= timeout_us {
                    return Err(UsbError::Timeout);
                }
                self.env.sleep_us(500);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_channel(
        &self,
        ch: usize,
        dma: &DmaBuf,
        spec: XferSpec,
        xfer_size: u32,
        pkt_cnt: u32,
        pid: u32,
        hcsplt: u32,
        timeout_us: u64,
    ) -> UsbResult<u32> {
        let start = self.env.now_us();
        self.regs.write32(Self::hc(ch, HCINT), u32::MAX);
        self.regs
            .write32(Self::hc(ch, HCINTMSK), HCINT_CHHLTD | HCINT_XFERCOMP);
        self.regs.modify32(HAINTMSK, 1 << ch, 1 << ch);

        let hctsiz = (xfer_size & 0x7_FFFF) | ((pkt_cnt & 0x3FF) << 19) | ((pid & 3) << 29);
        self.regs.write32(Self::hc(ch, HCTSIZ), hctsiz);
        self.regs.write32(Self::hc(ch, HCSPLT), hcsplt);
        self.regs
            .write32(Self::hc(ch, HCDMA), dma.bus_addr(self.config.dma_bus_alias));

        let mut hcchar = u32::from(spec.mps & 0x7FF)
            | (u32::from(spec.ep_num & 0xF) << 11)
            | ((spec.ep_type & 3) << 18)
            | HCCHAR_MC_ONE
            | (u32::from(spec.dev_addr & 0x7F) << 22)
            | HCCHAR_CHENA;
        if spec.is_in {
            hcchar |= HCCHAR_EPDIR_IN;
        }
        if spec.speed == Speed::Low {
            hcchar |= HCCHAR_LSPDDEV;
        }
        if spec.ep_type == EPTYPE_INTR || spec.ep_type == EPTYPE_ISO {
            let next_odd = (self.regs.read32(HFNUM) & 1) == 0;
            if next_odd {
                hcchar |= HCCHAR_ODDFRM;
            }
        }

        self.env.dma_wmb();
        self.regs.write32(Self::hc(ch, HCCHAR), hcchar);

        let done_mask = HCINT_CHHLTD | HCINT_XFERCOMP | HCINT_STALL | HCINT_AHBERR;
        loop {
            let hcint = self.regs.read32(Self::hc(ch, HCINT));
            if hcint & done_mask != 0 {
                self.regs.write32(Self::hc(ch, HCINT), hcint);
                self.regs.write32(Self::hc(ch, HCINTMSK), 0);
                self.env.dma_rmb();
                return Ok(hcint);
            }
            if self.env.now_us().saturating_sub(start) >= timeout_us.max(1) {
                // Halt the channel before returning timeout.
                let cur = self.regs.read32(Self::hc(ch, HCCHAR));
                self.regs
                    .write32(Self::hc(ch, HCCHAR), cur | HCCHAR_CHDIS | HCCHAR_CHENA);
                self.regs.write32(Self::hc(ch, HCINTMSK), 0);
                self.regs.write32(Self::hc(ch, HCINT), u32::MAX);
                return Err(UsbError::Timeout);
            }
            self.env.delay_us(10);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn control_raw(
        &self,
        dma: &mut DmaBuf,
        dev_addr: u8,
        speed: Speed,
        mps: u16,
        translator: Option<Translator>,
        setup: Setup,
        data: ControlData<'_>,
        timeout_us: u64,
    ) -> UsbResult<usize> {
        let data_len = match &data {
            ControlData::None => 0usize,
            ControlData::In(b) => b.len(),
            ControlData::Out(b) => b.len(),
        };
        if data_len > DMA_BUF_LEN {
            return Err(UsbError::Invalid);
        }
        let mut pkt = [0u8; 8];
        pkt[0] = setup.request_type;
        pkt[1] = setup.request;
        pkt[2..4].copy_from_slice(&setup.value.to_le_bytes());
        pkt[4..6].copy_from_slice(&setup.index.to_le_bytes());
        pkt[6..8].copy_from_slice(&(data_len as u16).to_le_bytes());

        // 1. SETUP stage (PID = SETUP)
        dma.as_mut_slice()[..8].copy_from_slice(&pkt);
        let setup_spec = XferSpec {
            dev_addr,
            ep_num: 0,
            ep_type: EPTYPE_CTRL,
            is_in: false,
            mps,
            speed,
            translator,
            pid: PID_SETUP,
        };
        self.run_phase(dma, setup_spec, 8, timeout_us, false)?;

        // 2. Optional DATA stage (starts at DATA1)
        let mut transferred = 0usize;
        let data_in = (setup.request_type & 0x80) != 0;
        match data {
            ControlData::None => {}
            ControlData::In(buf) => {
                let spec = XferSpec {
                    is_in: true,
                    pid: PID_DATA1,
                    ..setup_spec
                };
                let (n, _) = self.run_phase(dma, spec, buf.len(), timeout_us, false)?;
                let copy = n.min(buf.len());
                buf[..copy].copy_from_slice(&dma.as_slice()[..copy]);
                transferred = copy;
            }
            ControlData::Out(buf) => {
                dma.as_mut_slice()[..buf.len()].copy_from_slice(buf);
                let spec = XferSpec {
                    is_in: false,
                    pid: PID_DATA1,
                    ..setup_spec
                };
                let (n, _) = self.run_phase(dma, spec, buf.len(), timeout_us, false)?;
                transferred = n;
            }
        }

        // 3. STATUS stage (opposite direction of DATA, or IN when no data; always DATA1, 0 bytes)
        let status_in = match data_len {
            0 => true,
            _ => !data_in,
        };
        let status_spec = XferSpec {
            is_in: status_in,
            pid: PID_DATA1,
            ..setup_spec
        };
        self.run_phase(dma, status_spec, 0, timeout_us, false)?;
        Ok(transferred)
    }

    fn slot_index(dev: DeviceId) -> UsbResult<usize> {
        let idx = usize::from(dev).checked_sub(1).ok_or(UsbError::Invalid)?;
        if idx >= MAX_DEVICES {
            return Err(UsbError::Invalid);
        }
        Ok(idx)
    }

    fn poll_interrupt_endpoints(&self) {
        let mut st = self.state.lock();
        let count = st.intr_queues.len();
        for i in 0..count {
            let (dev, ep_addr, report_len) = {
                let q = &st.intr_queues[i];
                (q.dev, q.endpoint, q.report_len)
            };
            let Ok(idx) = Self::slot_index(dev) else {
                continue;
            };
            let Some((addr, speed, translator, mps, toggle)) =
                st.devices[idx].as_ref().and_then(|d| {
                    d.endpoints
                        .iter()
                        .find(|e| e.config.address == ep_addr)
                        .map(|e| {
                            (
                                d.address,
                                d.speed,
                                d.translator,
                                e.config.max_packet,
                                e.toggle,
                            )
                        })
                })
            else {
                continue;
            };
            let spec = XferSpec {
                dev_addr: addr,
                ep_num: ep_addr & 0x0F,
                ep_type: EPTYPE_INTR,
                is_in: true,
                mps,
                speed,
                translator,
                pid: if toggle == 0 { PID_DATA0 } else { PID_DATA1 },
            };
            let len = report_len.min(DMA_BUF_LEN);
            if let Ok((n, next_pid)) = self.run_phase(&mut st.dma, spec, len, 5_000, true) {
                if let Some(d) = &mut st.devices[idx]
                    && let Some(e) = d.endpoints.iter_mut().find(|e| e.config.address == ep_addr)
                {
                    e.toggle = u8::from(next_pid == PID_DATA1);
                }
                let report = st.dma.as_slice()[..n].to_vec();
                let q = &mut st.intr_queues[i];
                if q.reports.len() >= MAX_INTR_QUEUE {
                    q.reports.pop_front();
                }
                q.reports.push_back(report);
            }
        }
    }
}

impl<M: Mmio, L: RawMutex> HostController for Dwc2<M, L> {
    fn port_count(&self) -> u8 {
        1
    }

    fn port_status(&self, port: u8) -> PortStatus {
        if port != 1 {
            return PortStatus::default();
        }
        let hprt = self.regs.read32(HPRT);
        PortStatus {
            connected: hprt & HPRT_CONNSTS != 0,
            enabled: hprt & HPRT_ENA != 0,
            over_current: hprt & HPRT_OVRCURRACT != 0,
            speed: Self::decode_speed(hprt),
            changed: (hprt & HPRT_CHANGE_MASK != 0) || self.port_changed.load(Ordering::Acquire),
        }
    }

    fn reset_port(&self, port: u8) -> UsbResult<Speed> {
        if port != 1 {
            return Err(UsbError::Invalid);
        }
        if self.stopped.load(Ordering::Acquire) {
            return Err(UsbError::Gone);
        }
        let base = (self.regs.read32(HPRT) & !HPRT_W1C_MASK) | HPRT_PWR;
        self.regs.write32(HPRT, base | HPRT_RST);
        self.env.sleep_us(self.config.port_reset_us);
        let clear_rst = (self.regs.read32(HPRT) & !(HPRT_W1C_MASK | HPRT_RST)) | HPRT_PWR;
        self.regs.write32(HPRT, clear_rst);
        self.env.sleep_us(self.config.recovery_us);

        let start = self.env.now_us();
        loop {
            let hprt = self.regs.read32(HPRT);
            if hprt & HPRT_CONNSTS == 0 {
                return Err(UsbError::Gone);
            }
            if hprt & HPRT_ENA != 0 {
                return Self::decode_speed(hprt).ok_or(UsbError::Io);
            }
            if self.env.now_us().saturating_sub(start) >= 100_000 {
                return Err(UsbError::Timeout);
            }
            self.env.sleep_us(1_000);
        }
    }

    fn clear_port_changes(&self, port: u8) {
        if port != 1 {
            return;
        }
        self.port_changed.store(false, Ordering::Release);
        let cur = self.regs.read32(HPRT);
        let keep = cur & !HPRT_W1C_MASK;
        let ack = cur & HPRT_CHANGE_MASK;
        self.regs.write32(HPRT, keep | ack);
        self.regs.modify32(GINTMSK, GINT_PRTINT, GINT_PRTINT);
    }

    fn attach(&self, place: Topology) -> UsbResult<DeviceId> {
        let mut st = self.state.lock();
        let slot = st
            .devices
            .iter()
            .position(Option::is_none)
            .ok_or(UsbError::NoResources)?;
        let dev_id = (slot + 1) as DeviceId;
        let initial_mps = match place.speed {
            Speed::Low => 8,
            Speed::Full => 8,
            Speed::High | Speed::Super | Speed::SuperPlus => 64,
        };
        let setup = Setup {
            request_type: 0x00,
            request: SET_ADDRESS,
            value: u16::from(dev_id),
            index: 0,
        };
        self.control_raw(
            &mut st.dma,
            0,
            place.speed,
            initial_mps,
            place.translator,
            setup,
            ControlData::None,
            500_000,
        )?;
        self.env
            .sleep_us(2_000.min(self.config.recovery_us.max(100)));
        st.devices[slot] = Some(DeviceSlot {
            address: dev_id,
            speed: place.speed,
            control_mps: initial_mps,
            translator: place.translator,
            endpoints: Vec::new(),
        });
        Ok(dev_id)
    }

    fn set_control_packet_size(&self, dev: DeviceId, bytes: u16) -> UsbResult<()> {
        let idx = Self::slot_index(dev)?;
        let mut st = self.state.lock();
        let d = st.devices[idx].as_mut().ok_or(UsbError::Gone)?;
        d.control_mps = bytes.clamp(8, 64);
        Ok(())
    }

    fn configure(
        &self,
        dev: DeviceId,
        endpoints: &[EndpointConfig],
        _hub: Option<HubInfo>,
    ) -> UsbResult<()> {
        let idx = Self::slot_index(dev)?;
        let mut st = self.state.lock();
        let d = st.devices[idx].as_mut().ok_or(UsbError::Gone)?;
        d.endpoints = endpoints
            .iter()
            .copied()
            .map(|config| EpState { config, toggle: 0 })
            .collect();
        Ok(())
    }

    fn detach(&self, dev: DeviceId) {
        if let Ok(idx) = Self::slot_index(dev) {
            let mut st = self.state.lock();
            st.devices[idx] = None;
            st.intr_queues.retain(|q| q.dev != dev);
        }
    }

    fn control(
        &self,
        dev: DeviceId,
        setup: Setup,
        data: ControlData<'_>,
        timeout_us: u64,
    ) -> UsbResult<usize> {
        let idx = Self::slot_index(dev)?;
        let mut st = self.state.lock();
        let (addr, speed, mps, translator) = {
            let d = st.devices[idx].as_ref().ok_or(UsbError::Gone)?;
            (d.address, d.speed, d.control_mps, d.translator)
        };
        self.control_raw(
            &mut st.dma,
            addr,
            speed,
            mps,
            translator,
            setup,
            data,
            timeout_us,
        )
    }

    fn bulk_in(
        &self,
        dev: DeviceId,
        endpoint: u8,
        buf: &mut [u8],
        timeout_us: u64,
    ) -> UsbResult<usize> {
        let idx = Self::slot_index(dev)?;
        let ep_addr = endpoint | 0x80;
        let mut st = self.state.lock();
        let (addr, speed, translator, mps, mut toggle) = {
            let d = st.devices[idx].as_ref().ok_or(UsbError::Gone)?;
            let ep = d
                .endpoints
                .iter()
                .find(|e| e.config.address == ep_addr && e.config.kind == EndpointKind::Bulk)
                .ok_or(UsbError::Invalid)?;
            (
                d.address,
                d.speed,
                d.translator,
                ep.config.max_packet,
                ep.toggle,
            )
        };
        let mut total = 0usize;
        let start = self.env.now_us();
        while total < buf.len() {
            let chunk = (buf.len() - total).min(DMA_BUF_LEN);
            let rem_us = timeout_us.saturating_sub(self.env.now_us().saturating_sub(start));
            let spec = XferSpec {
                dev_addr: addr,
                ep_num: ep_addr & 0x0F,
                ep_type: EPTYPE_BULK,
                is_in: true,
                mps,
                speed,
                translator,
                pid: if toggle == 0 { PID_DATA0 } else { PID_DATA1 },
            };
            let (n, next_pid) = self.run_phase(&mut st.dma, spec, chunk, rem_us.max(1), false)?;
            toggle = u8::from(next_pid == PID_DATA1);
            let copy = n.min(chunk);
            buf[total..total + copy].copy_from_slice(&st.dma.as_slice()[..copy]);
            total += copy;
            if copy < chunk {
                break;
            }
        }
        if let Some(d) = &mut st.devices[idx]
            && let Some(ep) = d.endpoints.iter_mut().find(|e| e.config.address == ep_addr)
        {
            ep.toggle = toggle;
        }
        Ok(total)
    }

    fn bulk_out(
        &self,
        dev: DeviceId,
        endpoint: u8,
        data: &[u8],
        timeout_us: u64,
    ) -> UsbResult<usize> {
        let idx = Self::slot_index(dev)?;
        let ep_addr = endpoint & 0x0F;
        let mut st = self.state.lock();
        let (addr, speed, translator, mps, mut toggle) = {
            let d = st.devices[idx].as_ref().ok_or(UsbError::Gone)?;
            let ep = d
                .endpoints
                .iter()
                .find(|e| e.config.address == ep_addr && e.config.kind == EndpointKind::Bulk)
                .ok_or(UsbError::Invalid)?;
            (
                d.address,
                d.speed,
                d.translator,
                ep.config.max_packet,
                ep.toggle,
            )
        };
        let mut total = 0usize;
        let start = self.env.now_us();
        if data.is_empty() {
            let spec = XferSpec {
                dev_addr: addr,
                ep_num: ep_addr,
                ep_type: EPTYPE_BULK,
                is_in: false,
                mps,
                speed,
                translator,
                pid: if toggle == 0 { PID_DATA0 } else { PID_DATA1 },
            };
            let (_, next_pid) = self.run_phase(&mut st.dma, spec, 0, timeout_us.max(1), false)?;
            toggle = u8::from(next_pid == PID_DATA1);
        } else {
            while total < data.len() {
                let chunk = (data.len() - total).min(DMA_BUF_LEN);
                st.dma.as_mut_slice()[..chunk].copy_from_slice(&data[total..total + chunk]);
                let rem_us = timeout_us.saturating_sub(self.env.now_us().saturating_sub(start));
                let spec = XferSpec {
                    dev_addr: addr,
                    ep_num: ep_addr,
                    ep_type: EPTYPE_BULK,
                    is_in: false,
                    mps,
                    speed,
                    translator,
                    pid: if toggle == 0 { PID_DATA0 } else { PID_DATA1 },
                };
                let (n, next_pid) =
                    self.run_phase(&mut st.dma, spec, chunk, rem_us.max(1), false)?;
                toggle = u8::from(next_pid == PID_DATA1);
                total += n.min(chunk);
            }
        }
        if let Some(d) = &mut st.devices[idx]
            && let Some(ep) = d.endpoints.iter_mut().find(|e| e.config.address == ep_addr)
        {
            ep.toggle = toggle;
        }
        Ok(total)
    }

    fn interrupt_start(&self, dev: DeviceId, endpoint: u8, report_len: usize) -> UsbResult<()> {
        let idx = Self::slot_index(dev)?;
        let ep_addr = endpoint | 0x80;
        let mut st = self.state.lock();
        let d = st.devices[idx].as_ref().ok_or(UsbError::Gone)?;
        if !d
            .endpoints
            .iter()
            .any(|e| e.config.address == ep_addr && e.config.kind == EndpointKind::Interrupt)
        {
            return Err(UsbError::Invalid);
        }
        if let Some(q) = st
            .intr_queues
            .iter_mut()
            .find(|q| q.dev == dev && q.endpoint == ep_addr)
        {
            q.report_len = report_len;
            return Ok(());
        }
        st.intr_queues.push(IntrQueue {
            dev,
            endpoint: ep_addr,
            report_len,
            reports: VecDeque::new(),
        });
        Ok(())
    }

    fn interrupt_read(
        &self,
        dev: DeviceId,
        endpoint: u8,
        buf: &mut [u8],
    ) -> UsbResult<Option<usize>> {
        let ep_addr = endpoint | 0x80;
        let mut st = self.state.lock();
        let q = st
            .intr_queues
            .iter_mut()
            .find(|q| q.dev == dev && q.endpoint == ep_addr)
            .ok_or(UsbError::Invalid)?;
        let Some(report) = q.reports.pop_front() else {
            return Ok(None);
        };
        let n = report.len().min(buf.len());
        buf[..n].copy_from_slice(&report[..n]);
        Ok(Some(n))
    }

    fn reset_endpoint(&self, dev: DeviceId, endpoint: u8) -> UsbResult<()> {
        let idx = Self::slot_index(dev)?;
        let mut st = self.state.lock();
        let d = st.devices[idx].as_mut().ok_or(UsbError::Gone)?;
        let ep = d
            .endpoints
            .iter_mut()
            .find(|e| e.config.address == endpoint)
            .ok_or(UsbError::Invalid)?;
        ep.toggle = 0;
        Ok(())
    }

    fn wait_event(&self, timeout_us: u64) {
        self.poll_interrupt_endpoints();
        let has_ready = {
            let st = self.state.lock();
            self.port_changed.load(Ordering::Acquire)
                || st.intr_queues.iter().any(|q| !q.reports.is_empty())
        };
        if has_ready {
            return;
        }
        let slice = timeout_us.min(10_000);
        if slice > 0 {
            self.env.block_on(self.wait_key(), slice, &mut || {
                self.port_changed.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire)
            });
        }
        self.poll_interrupt_endpoints();
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use alloc::vec;
    use fe_hal::mock::{MockEnv, TestLock};
    use std::sync::Mutex as StdMutex;
    use std::vec::Vec;

    struct RecordedXfer {
        hcchar: u32,
        hcsplt: u32,
        hctsiz: u32,
        data_out: Vec<u8>,
    }

    struct MockDwc2State {
        snpsid: u32,
        hprt: u32,
        gintsts: u32,
        gintmsk: u32,
        grstctl: u32,
        haint: u32,
        hcchar: [u32; 8],
        hcsplt: [u32; 8],
        hcint: [u32; 8],
        hcintmsk: [u32; 8],
        hctsiz: [u32; 8],
        hcdma: [u32; 8],
        dma_base: usize,
        in_queue: VecDeque<Result<Vec<u8>, u32>>,
        recorded: Vec<RecordedXfer>,
    }

    struct MockDwc2(StdMutex<MockDwc2State>);

    impl MockDwc2 {
        fn new(speed_bits: u32) -> Self {
            Self(StdMutex::new(MockDwc2State {
                snpsid: 0x4F54_280A,
                hprt: HPRT_CONNSTS | HPRT_CONNDET | (speed_bits << HPRT_SPD_SHIFT),
                gintsts: 0,
                gintmsk: 0,
                grstctl: GRSTCTL_AHBIDLE,
                haint: 0,
                hcchar: [0; 8],
                hcsplt: [0; 8],
                hcint: [0; 8],
                hcintmsk: [0; 8],
                hctsiz: [0; 8],
                hcdma: [0; 8],
                dma_base: 0,
                in_queue: VecDeque::new(),
                recorded: Vec::new(),
            }))
        }
    }

    impl Mmio for MockDwc2 {
        fn read32(&self, offset: usize) -> u32 {
            let st = self.0.lock().unwrap();
            match offset {
                GSNPSID => st.snpsid,
                GHWCFG2 => 7 << 14, // 8 channels
                GRSTCTL => st.grstctl,
                GINTSTS => st.gintsts,
                GINTMSK => st.gintmsk,
                HPRT => st.hprt,
                HAINT => st.haint,
                HFNUM => 2,
                o if o >= HC_BASE && o < HC_BASE + 8 * HC_STRIDE => {
                    let ch = (o - HC_BASE) / HC_STRIDE;
                    match (o - HC_BASE) % HC_STRIDE {
                        HCCHAR => st.hcchar[ch],
                        HCSPLT => st.hcsplt[ch],
                        HCINT => st.hcint[ch],
                        HCINTMSK => st.hcintmsk[ch],
                        HCTSIZ => st.hctsiz[ch],
                        HCDMA => st.hcdma[ch],
                        _ => 0,
                    }
                }
                _ => 0,
            }
        }

        fn write32(&self, offset: usize, value: u32) {
            let mut st = self.0.lock().unwrap();
            match offset {
                GRSTCTL => {
                    // Reset and flush complete immediately in the mock.
                    st.grstctl = GRSTCTL_AHBIDLE;
                }
                GINTSTS => st.gintsts &= !value,
                GINTMSK => st.gintmsk = value,
                HPRT => {
                    // Clear W1C bits that were written as 1.
                    let w1c = value & HPRT_W1C_MASK;
                    st.hprt &= !w1c;
                    // Update writable bits (PRTPWR and PRTRST).
                    if value & HPRT_PWR != 0 {
                        st.hprt |= HPRT_PWR;
                    } else {
                        st.hprt &= !HPRT_PWR;
                    }
                    let was_rst = st.hprt & HPRT_RST != 0;
                    if value & HPRT_RST != 0 {
                        st.hprt |= HPRT_RST;
                    } else {
                        st.hprt &= !HPRT_RST;
                        if was_rst && (st.hprt & HPRT_CONNSTS != 0) {
                            st.hprt |= HPRT_ENA | HPRT_ENCHNG;
                        }
                    }
                }
                o if o >= HC_BASE && o < HC_BASE + 8 * HC_STRIDE => {
                    let ch = (o - HC_BASE) / HC_STRIDE;
                    match (o - HC_BASE) % HC_STRIDE {
                        HCCHAR => {
                            st.hcchar[ch] = value;
                            if value & HCCHAR_CHENA != 0 && value & HCCHAR_CHDIS == 0 {
                                let is_in = value & HCCHAR_EPDIR_IN != 0;
                                let req_len = (st.hctsiz[ch] & 0x7_FFFF) as usize;
                                let pid = (st.hctsiz[ch] >> 29) & 3;
                                let next_pid = if pid == PID_DATA0 {
                                    PID_DATA1
                                } else {
                                    PID_DATA0
                                };
                                assert_eq!(st.hcdma[ch], st.dma_base as u32);
                                let ptr = st.dma_base as *mut u8;
                                let mut out_copy = Vec::new();
                                if !is_in && req_len > 0 {
                                    // SAFETY: mock DMA address is the real host allocation pointer (alias == 0).
                                    let slice =
                                        unsafe { core::slice::from_raw_parts(ptr, req_len) };
                                    out_copy.extend_from_slice(slice);
                                }
                                let splt_val = st.hcsplt[ch];
                                let tsiz_val = st.hctsiz[ch];
                                st.recorded.push(RecordedXfer {
                                    hcchar: value,
                                    hcsplt: splt_val,
                                    hctsiz: tsiz_val,
                                    data_out: out_copy,
                                });

                                // If SSPLIT (SPLTENA && !COMPSPLT), acknowledge SSPLIT immediately.
                                let splt = st.hcsplt[ch];
                                if (splt & HCSPLT_SPLTENA != 0) && (splt & HCSPLT_COMPSPLT == 0) {
                                    st.hcint[ch] = HCINT_CHHLTD | HCINT_ACK;
                                    return;
                                }

                                if let Some(resp) = if is_in && req_len > 0 {
                                    st.in_queue.pop_front()
                                } else {
                                    None
                                } {
                                    match resp {
                                        Ok(bytes) => {
                                            let n = bytes.len().min(req_len);
                                            if n > 0 {
                                                // SAFETY: valid host buffer from MockEnv::dma_alloc.
                                                let dst = unsafe {
                                                    core::slice::from_raw_parts_mut(ptr, req_len)
                                                };
                                                dst[..n].copy_from_slice(&bytes[..n]);
                                            }
                                            let rem = (req_len - n) as u32;
                                            st.hctsiz[ch] = rem | (next_pid << 29);
                                            st.hcint[ch] = HCINT_CHHLTD | HCINT_XFERCOMP;
                                        }
                                        Err(err_bits) => {
                                            st.hcint[ch] = HCINT_CHHLTD | err_bits;
                                        }
                                    }
                                } else {
                                    st.hctsiz[ch] = next_pid << 29;
                                    st.hcint[ch] = HCINT_CHHLTD | HCINT_XFERCOMP;
                                }
                            }
                        }
                        HCSPLT => st.hcsplt[ch] = value,
                        HCINT => st.hcint[ch] &= !value,
                        HCINTMSK => st.hcintmsk[ch] = value,
                        HCTSIZ => st.hctsiz[ch] = value,
                        HCDMA => st.hcdma[ch] = value,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn test_config() -> Config {
        Config {
            dma_bus_alias: 0,
            reset_timeout_us: 100_000,
            port_reset_us: 10,
            recovery_us: 10,
        }
    }

    #[test]
    fn dwc2_init_port_reset_preserves_prtena() {
        let env = MockEnv::leak();
        let ctrl = Dwc2::<_, TestLock>::new(env, MockDwc2::new(0), test_config()).unwrap();
        assert_eq!(ctrl.port_count(), 1);
        assert_eq!(ctrl.channel_count(), 8);
        let st = ctrl.port_status(1);
        assert!(st.connected);
        assert!(!st.enabled);
        assert!(st.changed);

        let speed = ctrl.reset_port(1).unwrap();
        assert_eq!(speed, Speed::High);
        assert!(ctrl.port_status(1).enabled);

        // Clearing port changes must NOT clear PRTENA!
        ctrl.clear_port_changes(1);
        let st2 = ctrl.port_status(1);
        assert!(st2.enabled);
        assert!(!st2.changed);
    }

    #[test]
    fn dwc2_attach_control_bulk_and_stall_recovery() {
        let env = MockEnv::leak();
        let mock = MockDwc2::new(0);
        let ctrl = Dwc2::<_, TestLock>::new(env, mock, test_config()).unwrap();
        ctrl.regs.0.lock().unwrap().dma_base = ctrl.dma_base_ptr();
        let _ = ctrl.reset_port(1).unwrap();

        let dev = ctrl
            .attach(Topology {
                root_port: 1,
                route: 0,
                speed: Speed::High,
                translator: None,
            })
            .unwrap();
        assert_eq!(dev, 1);

        // Queue a mock GET_DESCRIPTOR response.
        ctrl.regs
            .0
            .lock()
            .unwrap()
            .in_queue
            .push_back(Ok(vec![18, 1, 0, 2, 0, 0, 0, 64]));
        let mut desc = [0u8; 8];
        let n = ctrl
            .control(
                dev,
                Setup {
                    request_type: 0x80,
                    request: 6,
                    value: 0x0100,
                    index: 0,
                },
                ControlData::In(&mut desc),
                100_000,
            )
            .unwrap();
        assert_eq!(n, 8);
        assert_eq!(desc[7], 64);

        // Configure bulk IN (0x81) and OUT (0x02) + interrupt IN (0x83).
        ctrl.configure(
            dev,
            &[
                EndpointConfig {
                    address: 0x81,
                    kind: EndpointKind::Bulk,
                    max_packet: 512,
                    extra_transactions: 0,
                    interval: 0,
                    max_burst: 0,
                },
                EndpointConfig {
                    address: 0x02,
                    kind: EndpointKind::Bulk,
                    max_packet: 512,
                    extra_transactions: 0,
                    interval: 0,
                    max_burst: 0,
                },
                EndpointConfig {
                    address: 0x83,
                    kind: EndpointKind::Interrupt,
                    max_packet: 8,
                    extra_transactions: 0,
                    interval: 4,
                    max_burst: 0,
                },
            ],
            None,
        )
        .unwrap();

        assert_eq!(
            ctrl.bulk_out(dev, 0x02, b"hello-lan7515", 100_000).unwrap(),
            13
        );
        {
            let rec = &ctrl.regs.0.lock().unwrap().recorded;
            // First transfer is SET_ADDRESS(1) SETUP packet on dev 0.
            assert_eq!(rec[0].data_out, vec![0x00, SET_ADDRESS, 1, 0, 0, 0, 0, 0]);
            assert_eq!((rec[0].hctsiz >> 29) & 3, PID_SETUP);
            assert_eq!((rec[0].hcchar >> 22) & 0x7F, 0);
            // Last transfer is bulk OUT payload on dev 1.
            let last = rec.last().unwrap();
            assert_eq!(last.data_out, b"hello-lan7515");
            assert_eq!((last.hcchar >> 22) & 0x7F, 1);
        }

        // Short packet on bulk IN
        ctrl.regs
            .0
            .lock()
            .unwrap()
            .in_queue
            .push_back(Ok(b"pong".to_vec()));
        let mut rx = [0u8; 64];
        let got = ctrl.bulk_in(dev, 0x81, &mut rx, 100_000).unwrap();
        assert_eq!(&rx[..got], b"pong");

        // STALL followed by reset_endpoint
        ctrl.regs
            .0
            .lock()
            .unwrap()
            .in_queue
            .push_back(Err(HCINT_STALL));
        assert_eq!(
            ctrl.bulk_in(dev, 0x81, &mut rx, 100_000),
            Err(UsbError::Stall)
        );
        ctrl.reset_endpoint(dev, 0x81).unwrap();

        // Interrupt IN report polling
        ctrl.interrupt_start(dev, 0x83, 8).unwrap();
        ctrl.regs
            .0
            .lock()
            .unwrap()
            .in_queue
            .push_back(Ok(vec![0, 0, 4, 0, 0, 0, 0, 0]));
        ctrl.wait_event(10);
        let mut rep = [0u8; 8];
        assert_eq!(ctrl.interrupt_read(dev, 0x83, &mut rep).unwrap(), Some(8));
        assert_eq!(rep[2], 4);
    }

    #[test]
    fn dwc2_programs_hcsplt_for_split_transactions() {
        let env = MockEnv::leak();
        let ctrl = Dwc2::<_, TestLock>::new(env, MockDwc2::new(0), test_config()).unwrap();
        ctrl.regs.0.lock().unwrap().dma_base = ctrl.dma_base_ptr();
        let _ = ctrl.reset_port(1).unwrap();

        let dev = ctrl
            .attach(Topology {
                root_port: 1,
                route: 2,
                speed: Speed::Full,
                translator: Some(Translator {
                    hub: 1,
                    port: 2,
                    per_port: true,
                }),
            })
            .unwrap();
        assert_eq!(dev, 1);
        let rec = &ctrl.regs.0.lock().unwrap().recorded;
        // SET_ADDRESS has SSPLIT + CSPLIT for SETUP and STATUS stages (4 channel runs).
        assert!(rec.len() >= 4);
        assert!(
            rec.iter()
                .any(|x| x.hcsplt & HCSPLT_SPLTENA != 0 && x.hcsplt & HCSPLT_COMPSPLT == 0)
        );
        assert!(
            rec.iter()
                .any(|x| x.hcsplt & (HCSPLT_SPLTENA | HCSPLT_COMPSPLT)
                    == (HCSPLT_SPLTENA | HCSPLT_COMPSPLT))
        );
        // Hub address 1, port 2 encoded in HCSPLT.
        let expected_addr = 2u32 | (1u32 << 7);
        assert_eq!(rec[0].hcsplt & 0x3FFF, expected_addr);
    }

    #[test]
    fn dwc2_rejects_bad_signature() {
        let env = MockEnv::leak();
        let mock = MockDwc2::new(0);
        mock.0.lock().unwrap().snpsid = 0xDEAD_BEEF;
        assert_eq!(
            Dwc2::<_, TestLock>::new(env, mock, test_config()).err(),
            Some(Error::BadSignature(0xDEAD_BEEF))
        );
    }
}
