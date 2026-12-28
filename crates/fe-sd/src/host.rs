//! The controller: register access, reset, clock, commands, data and interrupts.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use fe_hal::{Env, Level, Mmio, Mutex, RawMutex, wait_until};

use crate::regs::*;
use crate::{Config, HostKind};

/// SD host specification: a reset finishes within 100 ms.
const RESET_TIMEOUT_US: u64 = 100_000;
/// SD host controller specification: the internal clock is stable within 150 ms.
const CLOCK_TIMEOUT_US: u64 = 150_000;
/// A command and its response take under 1 ms even at 400 kHz. The controller
/// reports a missing response itself, this only catches a dead controller.
const COMMAND_TIMEOUT_US: u64 = 100_000;
const INHIBIT_TIMEOUT_US: u64 = 1_000_000;
/// Longer than the longest controller data timeout (2^27 clocks, 2.7 s at 50 MHz),
/// so that the controller normally reports the error first.
pub(crate) const DATA_TIMEOUT_US: u64 = 3_000_000;

/// How long one sleep waits for an interrupt before looking at the status again.
const IRQ_SLICE_US: u64 = 10_000;
/// Events that were only seen after a whole slice without any interrupt.
const IRQ_MISSES_BEFORE_POLLING: u32 = 2;
/// Blocks usually arrive within a few microseconds, sleeping for them costs more.
const SPIN_US: u32 = 30;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Fault {
    /// The card did not answer a command.
    NoResponse,
    CommandCrc,
    DataTimeout,
    DataCrc,
    AutoCommand,
    /// Error bits in the card status.
    Status(u32),
    /// The expected event never came.
    Timeout,
    /// The controller itself does not react.
    Stuck,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Response {
    None,
    /// Also R6 and R7, they look the same to the controller.
    R1,
    R1Busy,
    /// 136 bits, CID and CSD.
    R2,
    /// OCR, sent without a valid CRC.
    R3,
}

impl Response {
    fn flags(self) -> u32 {
        match self {
            Response::None => 0,
            Response::R1 => RSP_48 | RSP_CHECK_CRC | RSP_CHECK_INDEX,
            Response::R1Busy => RSP_48_BUSY | RSP_CHECK_CRC | RSP_CHECK_INDEX,
            Response::R2 => RSP_136 | RSP_CHECK_CRC,
            Response::R3 => RSP_48,
        }
    }
}

/// What a data command moves. `mode` holds transfer mode bits.
#[derive(Clone, Copy)]
pub(crate) struct DataPhase {
    pub block_size: u16,
    pub blocks: u16,
    pub mode: u32,
}

pub(crate) struct Host<M, L> {
    mmio: M,
    pub(crate) env: &'static dyn Env,
    pub(crate) config: Config,
    /// Keeps a register write and the pause after it together, also against the
    /// interrupt handler on another core.
    write_lock: Mutex<L, ()>,
    /// SD clock as programmed, 0 while it is unknown or being changed.
    sd_hz: AtomicU32,
    /// Highest SD clock still trusted, lowered after transfer errors.
    pub(crate) limit_hz: AtomicU32,
    version3: AtomicBool,
    interrupts: AtomicU64,
    misses: AtomicU32,
    polling: AtomicBool,
}

impl<M: Mmio, L: RawMutex> Host<M, L> {
    pub(crate) fn new(mmio: M, env: &'static dyn Env, config: Config) -> Host<M, L> {
        Host {
            mmio,
            env,
            config,
            write_lock: Mutex::new(()),
            sd_hz: AtomicU32::new(0),
            limit_hz: AtomicU32::new(config.max_clock_hz.clamp(400_000, 50_000_000)),
            version3: AtomicBool::new(false),
            interrupts: AtomicU64::new(0),
            misses: AtomicU32::new(0),
            polling: AtomicBool::new(!config.use_interrupts),
        }
    }

    pub(crate) fn clock_hz(&self) -> u32 {
        self.sd_hz.load(Ordering::Relaxed)
    }

    pub(crate) fn read(&self, reg: usize) -> u32 {
        self.mmio.read32(reg)
    }

    /// Pause needed after a register write.
    ///
    /// The Arasan block can lose a write that follows another one within two SD
    /// clocks, a clock domain crossing problem (FreeBSD `bcm2835_sdhci.c`, `WR4`,
    /// and the stall after each write in EDK2 `ArasanMmcHostDxe`). Other systems
    /// also pause for four SD clocks at identification speed on the BCM2711
    /// (confirmed in the Linux iproc glue). Before any clock is set up they
    /// use 10 us, and so does this.
    fn write_gap_us(&self) -> u64 {
        let hz = u64::from(self.sd_hz.load(Ordering::Relaxed));
        match self.config.kind {
            _ if hz == 0 => 10,
            _ if hz <= 400_000 => 4_000_000u64.div_ceil(hz),
            HostKind::Arasan => 2_000_000u64.div_ceil(hz) + 1,
            HostKind::Emmc2 => 0,
        }
    }

    pub(crate) fn write(&self, reg: usize, value: u32) {
        let _guard = self.write_lock.lock();
        self.write_locked(reg, value);
    }

    /// The caller holds `write_lock`.
    fn write_locked(&self, reg: usize, value: u32) {
        self.mmio.write32(reg, value);
        let gap = self.write_gap_us();
        if gap > 0 {
            self.env.delay_us(gap);
        }
    }

    /// Reset the whole controller or one of the two lines and wait until it is done.
    pub(crate) fn reset(&self, what: u32) -> Result<(), Fault> {
        let keep = if what == RESET_ALL {
            self.sd_hz.store(0, Ordering::Relaxed);
            0
        } else {
            self.read(CLOCK_CONTROL) & !RESET_MASK
        };
        self.write(CLOCK_CONTROL, keep | what);
        if wait_until(self.env, RESET_TIMEOUT_US, || {
            self.read(CLOCK_CONTROL) & what == 0
        }) {
            Ok(())
        } else {
            Err(Fault::Stuck)
        }
    }

    /// Reset command and data lines after an error and forget old status bits.
    pub(crate) fn reset_lines(&self) -> Result<(), Fault> {
        self.write(INT_SIGNAL_ENABLE, 0);
        let cmd = self.reset(RESET_CMD);
        let dat = self.reset(RESET_DAT);
        self.write(INT_STATUS, INT_USED);
        cmd.and(dat)
    }

    /// Bring the controller from any state to a powered bus at 400 kHz, 1 bit.
    pub(crate) fn start(&self) -> Result<(), Fault> {
        self.reset(RESET_ALL)?;
        self.write(INT_SIGNAL_ENABLE, 0);
        self.write(INT_STATUS_ENABLE, INT_USED);
        self.write(INT_STATUS, INT_USED);
        let version = (self.read(VERSION) >> 16) & 0xFF;
        // 0 is version 1.00, 2 is version 3.00.
        self.version3.store(version >= 2, Ordering::Relaxed);
        // The card supply of the Pi 4 is switched by the firmware, this only drives
        // the bus power bit that EMMC2 wants to see. The Arasan block ignores it.
        self.write(HOST_CONTROL, 0);
        self.env.sleep_us(2_000);
        self.write(HOST_CONTROL, HOST_POWER_3V3);
        self.env.sleep_us(2_000);
        self.set_clock(400_000, false)?;
        // SD physical layer, power up: at least 1 ms and 74 clocks before the first command.
        self.env.sleep_us(5_000);
        Ok(())
    }

    /// Divider field and resulting clock. Version 3 divides by any even number up
    /// to 2046, older versions only by powers of two up to 256.
    fn divider(base: u32, target: u32, version3: bool) -> (u32, u32) {
        let n = if target >= base {
            0
        } else if version3 {
            base.div_ceil(target.saturating_mul(2)).min(1023)
        } else {
            let mut n = 1;
            while n < 128 && base / (2 * n) > target {
                n *= 2;
            }
            n
        };
        let actual = if n == 0 { base } else { base / (2 * n) };
        (((n & 0xFF) << 8) | (((n >> 8) & 3) << 6), actual)
    }

    /// Change the SD clock and the bus timing. The clock to the card is stopped
    /// meanwhile, as the SD host controller specification asks.
    pub(crate) fn set_clock(&self, target: u32, high_speed: bool) -> Result<u32, Fault> {
        let base = self.config.base_clock_hz;
        if base == 0 {
            return Err(Fault::Stuck);
        }
        let target = target.min(self.limit_hz.load(Ordering::Relaxed)).max(1);
        let (field, actual) = Self::divider(base, target, self.version3.load(Ordering::Relaxed));
        self.sd_hz.store(0, Ordering::Relaxed);
        self.write(CLOCK_CONTROL, CLOCK_DATA_TIMEOUT_MAX);
        // The Arasan block stays with normal timing also at 50 MHz. FreeBSD
        // (DONT_SET_HISPD_BIT) and Linux (NO_HISPD_BIT) both do this.
        let hs = if high_speed && self.config.kind == HostKind::Emmc2 {
            HOST_HIGH_SPEED
        } else {
            0
        };
        let host = self.read(HOST_CONTROL) & !HOST_HIGH_SPEED;
        self.write(HOST_CONTROL, host | hs);
        let control = CLOCK_DATA_TIMEOUT_MAX | field | CLOCK_INTERNAL_ENABLE;
        self.write(CLOCK_CONTROL, control);
        if !wait_until(self.env, CLOCK_TIMEOUT_US, || {
            self.read(CLOCK_CONTROL) & CLOCK_STABLE != 0
        }) {
            return Err(Fault::Stuck);
        }
        self.sd_hz.store(actual, Ordering::Relaxed);
        self.write(CLOCK_CONTROL, control | CLOCK_SD_ENABLE);
        Ok(actual)
    }

    pub(crate) fn set_wide_bus(&self) {
        let host = self.read(HOST_CONTROL);
        self.write(HOST_CONTROL, host | HOST_4BIT);
    }

    /// Send one command and collect its response. With `data` the transfer is
    /// set up too, the caller then moves the blocks.
    pub(crate) fn command(
        &self,
        index: u8,
        argument: u32,
        response: Response,
        data: Option<DataPhase>,
    ) -> Result<[u32; 4], Fault> {
        const STOP: u8 = 12;
        let busy = response == Response::R1Busy;
        let mut inhibit = PRESENT_CMD_INHIBIT;
        if data.is_some() || (busy && index != STOP) {
            inhibit |= PRESENT_DAT_INHIBIT;
        }
        if !wait_until(self.env, INHIBIT_TIMEOUT_US, || {
            self.read(PRESENT) & inhibit == 0
        }) {
            let _ = self.reset_lines();
            return Err(Fault::Stuck);
        }
        self.write(INT_STATUS, INT_USED);
        self.write(ARGUMENT, argument);
        let mut word = (u32::from(index) << CMD_INDEX_SHIFT) | response.flags();
        if index == STOP {
            word |= CMD_ABORT;
        }
        if let Some(d) = data {
            self.write(BLOCK, u32::from(d.block_size) | (u32::from(d.blocks) << 16));
            word |= CMD_HAS_DATA | d.mode;
        }
        self.write(COMMAND, word);

        let mut status = 0;
        let seen = wait_until(self.env, COMMAND_TIMEOUT_US, || {
            status = self.read(INT_STATUS);
            status & (INT_COMMAND_DONE | INT_CMD_ERRORS) != 0
        });
        let fault = if !seen {
            Some(Fault::Timeout)
        } else if status & INT_CMD_ERRORS == INT_CMD_TIMEOUT {
            Some(Fault::NoResponse)
        } else if status & INT_CMD_ERRORS != 0 {
            Some(Fault::CommandCrc)
        } else {
            None
        };
        if let Some(fault) = fault {
            let _ = self.reset_lines();
            return Err(fault);
        }
        self.write(INT_STATUS, INT_COMMAND_DONE);

        let mut words = [0; 4];
        let count = match response {
            Response::None => 0,
            Response::R2 => 4,
            _ => 1,
        };
        for (i, w) in words.iter_mut().take(count).enumerate() {
            *w = self.read(RESPONSE + 4 * i);
        }
        if busy && let Err(fault) = self.wait_transfer_done(false) {
            let _ = self.reset_lines();
            return Err(fault);
        }
        Ok(words)
    }

    /// Wait for one status bit of the data phase.
    fn wait_data_event(&self, want: u32, interrupts: bool) -> Result<(), Fault> {
        let mut status = 0;
        let mut ready = || {
            status = self.read(INT_STATUS);
            status & (want | INT_ALL_ERRORS) != 0
        };
        let seen = if interrupts {
            self.wait_interrupt(want | (INT_USED & INT_ALL_ERRORS), &mut ready)
        } else {
            wait_until(self.env, DATA_TIMEOUT_US, ready)
        };
        if !seen {
            return Err(Fault::Timeout);
        }
        let errors = status & INT_ALL_ERRORS;
        // SD host controller specification: when transfer complete and
        // data timeout are both set, the transfer did complete.
        if want == INT_TRANSFER_DONE && status & want != 0 && errors == INT_DATA_TIMEOUT {
            return Ok(());
        }
        if errors & (INT_DATA_CRC | INT_DATA_END_BIT) != 0 {
            Err(Fault::DataCrc)
        } else if errors & INT_DATA_TIMEOUT != 0 {
            Err(Fault::DataTimeout)
        } else if errors & INT_AUTO_CMD != 0 {
            Err(Fault::AutoCommand)
        } else if errors != 0 {
            Err(Fault::CommandCrc)
        } else {
            Ok(())
        }
    }

    fn wait_transfer_done(&self, interrupts: bool) -> Result<(), Fault> {
        self.wait_data_event(INT_TRANSFER_DONE, interrupts)?;
        self.write(INT_STATUS, INT_TRANSFER_DONE | INT_DATA_TIMEOUT);
        Ok(())
    }

    /// Read the blocks of the current command. `buf` holds whole blocks of `block` bytes.
    pub(crate) fn read_data(
        &self,
        buf: &mut [u8],
        block: usize,
        interrupts: bool,
    ) -> Result<(), Fault> {
        for chunk in buf.chunks_exact_mut(block) {
            self.wait_data_event(INT_READ_READY, interrupts)?;
            // Acknowledge first, the next block may set the bit again while this one is read.
            self.write(INT_STATUS, INT_READ_READY);
            for word in chunk.as_chunks_mut::<4>().0 {
                // The data port does not need the write pause and takes back to back access.
                *word = self.mmio.read32(DATA).to_le_bytes();
            }
        }
        self.wait_transfer_done(interrupts)
    }

    /// Write the blocks of the current command.
    pub(crate) fn write_data(
        &self,
        buf: &[u8],
        block: usize,
        interrupts: bool,
    ) -> Result<(), Fault> {
        for chunk in buf.chunks_exact(block) {
            self.wait_data_event(INT_WRITE_READY, interrupts)?;
            self.write(INT_STATUS, INT_WRITE_READY);
            for word in chunk.as_chunks::<4>().0 {
                self.mmio.write32(DATA, u32::from_le_bytes(*word));
            }
            let gap = self.write_gap_us();
            if gap > 0 {
                self.env.delay_us(gap);
            }
        }
        self.wait_transfer_done(interrupts)
    }

    fn irq_key(&self) -> usize {
        core::ptr::from_ref(&self.interrupts) as usize
    }

    /// Sleep until `ready`, woken by the interrupt enabled for `bits`. When events
    /// keep arriving without an interrupt, the driver polls from then on.
    fn wait_interrupt(&self, bits: u32, ready: &mut dyn FnMut() -> bool) -> bool {
        if !self.polling.load(Ordering::Relaxed) {
            for _ in 0..SPIN_US {
                if ready() {
                    return true;
                }
                self.env.delay_us(1);
            }
        }
        let start = self.env.now_us();
        loop {
            let waited = self.env.now_us().saturating_sub(start);
            if waited >= DATA_TIMEOUT_US {
                return ready();
            }
            let left = DATA_TIMEOUT_US - waited;
            if self.polling.load(Ordering::Relaxed) {
                return wait_until(self.env, left, ready);
            }
            let slice = left.min(IRQ_SLICE_US);
            let seen = self.interrupts.load(Ordering::Acquire);
            let asleep = self.env.now_us();
            self.write(INT_SIGNAL_ENABLE, bits);
            let done = self.env.block_on(self.irq_key(), slice, ready);
            self.write(INT_SIGNAL_ENABLE, 0);
            if self.interrupts.load(Ordering::Acquire) != seen {
                self.misses.store(0, Ordering::Relaxed);
            } else if done && self.env.now_us().saturating_sub(asleep) >= slice {
                let misses = self.misses.fetch_add(1, Ordering::Relaxed) + 1;
                if misses >= IRQ_MISSES_BEFORE_POLLING
                    && !self.polling.swap(true, Ordering::Relaxed)
                {
                    self.env.log(
                        Level::Warn,
                        format_args!("sd: no interrupts arrive, polling instead"),
                    );
                }
            }
            if done {
                return true;
            }
        }
    }

    /// The interrupt handler. The line is shared by both controllers, so this only
    /// claims an interrupt that this driver asked for. Status bits are left for
    /// the waiting thread, masking the signal is enough to drop the line.
    pub(crate) fn interrupt(&self) -> bool {
        {
            // Look and mask in one step. Otherwise a handler on another core could
            // decide on an old event and then mask the signals of the next wait.
            let _guard = self.write_lock.lock();
            let enabled = self.read(INT_SIGNAL_ENABLE);
            if enabled == 0 || self.read(INT_STATUS) & enabled == 0 {
                return false;
            }
            self.write_locked(INT_SIGNAL_ENABLE, 0);
            // The write is posted. Reading back makes it arrive before the kernel
            // ends the interrupt, so that the line does not fire a second time.
            let _ = self.read(INT_SIGNAL_ENABLE);
        }
        self.interrupts.fetch_add(1, Ordering::Release);
        self.env.notify(self.irq_key());
        true
    }
}
