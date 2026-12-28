//! Watchdog, restart and halt in the power manager.
//!
//! The BCM2711 documentation does not describe this block. Register offsets,
//! password and time unit: FreeBSD bcm2835_wdog.c and NetBSD
//! bcm2835_pmwdog.c. The partition number in RSTS that the firmware reads, and
//! partition 63 for halt: NetBSD BCM2835_PM_RSTS_PART, confirmed against the
//! Linux bcm2835_wdt driver. Emulator: QEMU hw/misc/bcm2835_powermgt.c.

use core::sync::atomic::{AtomicBool, Ordering};

use fe_hal::{Mmio, Mutex, RawMutex};

use crate::Error;

const RSTC: usize = 0x1C;
const RSTS: usize = 0x20;
const WDOG: usize = 0x24;

/// Every write needs this in the top byte.
const PASSWORD: u32 = 0x5A00_0000;
const RSTC_WRITE_CONFIG_MASK: u32 = 0x30;
const RSTC_FULL_RESET: u32 = 0x20;
/// Value of RSTC that disarms the watchdog.
const RSTC_DISARM: u32 = 0x102;
/// 20 bits of time in steps of 1/65536 second.
const TIME_MASK: u32 = 0x000F_FFFF;
const TICKS_PER_SECOND: u64 = 65_536;
/// Partition 63 spread over bits 0, 2, 4, 6, 8 and 10: the firmware halts.
const PARTITION_HALT: u32 = 0x555;
/// Bits of RSTS above the flags and the partition, kept as they are.
const RSTS_KEEP: u32 = 0x00FF_F000;
/// About 150 microseconds, for a restart.
const RESTART_TICKS: u32 = 10;
/// Tries for the lock before a restart goes ahead without it.
const LOCK_TRIES: u32 = 10_000;

// Flags in RSTS (BCM2835 register names PM_RSTS_HAD*).
const HAD_POWER_ON: u32 = 1 << 12;
// Only the "full reset" flags of each source are looked at: the others share
// bits with the partition number.
const HAD_SOFTWARE_FULL: u32 = 1 << 9;
const HAD_WATCHDOG_FULL: u32 = 1 << 5;
const HAD_DEBUGGER_FULL: u32 = 1 << 1;

/// Longest time-out the hardware can count.
pub const MAX_TIMEOUT_MS: u32 = 15_999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Why the board started, as far as the power manager remembers.
pub enum ResetCause {
    PowerOn,
    /// The watchdog ran out. A restart through [`Watchdog::restart`] looks the
    /// same, the hardware cannot tell them apart.
    Watchdog,
    Software,
    Debugger,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Answer of [`Watchdog::reset_reason`].
pub struct ResetReason {
    pub cause: ResetCause,
    /// The register as read, for the log.
    pub raw: u32,
}

/// `regs` starts at physical address 0xFE100000.
pub struct Watchdog<M: Mmio, L: RawMutex> {
    regs: M,
    /// Time-out in ticks while armed, 0 while stopped.
    armed: Mutex<L, u32>,
    /// A restart or halt is under way. Nothing may push it away any more.
    resetting: AtomicBool,
}

impl<M: Mmio, L: RawMutex> Watchdog<M, L> {
    /// Does not touch the hardware: a watchdog that the boot loader armed
    /// keeps running until [`Watchdog::start`] or [`Watchdog::stop`].
    pub fn new(regs: M) -> Watchdog<M, L> {
        Watchdog {
            regs,
            armed: Mutex::new(0),
            resetting: AtomicBool::new(false),
        }
    }

    fn load(&self, ticks: u32) {
        self.regs.write32(WDOG, PASSWORD | (ticks & TIME_MASK));
        let rstc = self.regs.read32(RSTC) & !(RSTC_WRITE_CONFIG_MASK | 0xFF00_0000);
        self.regs.write32(RSTC, PASSWORD | rstc | RSTC_FULL_RESET);
    }

    /// Arms the watchdog. The board resets unless [`Watchdog::feed`] comes
    /// within the time-out, at most [`MAX_TIMEOUT_MS`]. `Busy` after
    /// [`Watchdog::restart`] or [`Watchdog::power_off`].
    pub fn start(&self, timeout_ms: u32) -> Result<(), Error> {
        if timeout_ms == 0 || timeout_ms > MAX_TIMEOUT_MS {
            return Err(Error::InvalidArgument);
        }
        let ticks = (u64::from(timeout_ms) * TICKS_PER_SECOND / 1000) as u32;
        let mut armed = self.armed.lock();
        if self.resetting.load(Ordering::SeqCst) {
            return Err(Error::Busy);
        }
        *armed = ticks.max(1);
        self.load(*armed);
        Ok(())
    }

    /// Starts the time-out again. Does nothing while stopped.
    pub fn feed(&self) {
        let armed = self.armed.lock();
        if *armed != 0 && !self.resetting.load(Ordering::SeqCst) {
            self.load(*armed);
        }
    }

    /// Disarms the watchdog. Does not call off a restart or halt.
    pub fn stop(&self) {
        let mut armed = self.armed.lock();
        if self.resetting.load(Ordering::SeqCst) {
            return;
        }
        *armed = 0;
        self.regs.write32(RSTC, PASSWORD | RSTC_DISARM);
    }

    /// Time left on the counter.
    pub fn remaining_ms(&self) -> u32 {
        let ticks = self.regs.read32(WDOG) & TIME_MASK;
        (u64::from(ticks) * 1000 / TICKS_PER_SECOND) as u32
    }

    /// Never waits for ever for a lock: this must work from a panic.
    fn reset_to(&self, partition: u32) {
        self.resetting.store(true, Ordering::SeqCst);
        // A feed on another core may be in the middle of its register writes,
        // it has to finish first or it would push the reset away.
        let mut guard = self.armed.try_lock();
        for _ in 0..LOCK_TRIES {
            if guard.is_some() {
                break;
            }
            core::hint::spin_loop();
            guard = self.armed.try_lock();
        }
        if let Some(armed) = guard.as_mut() {
            **armed = 0;
        }
        let rsts = self.regs.read32(RSTS) & RSTS_KEEP;
        self.regs.write32(RSTS, PASSWORD | rsts | partition);
        self.load(RESTART_TICKS);
    }

    /// Restarts the board. The reset comes within a millisecond, the caller
    /// waits for it in a loop.
    pub fn restart(&self) {
        self.reset_to(0);
    }

    /// Resets into the firmware with the request to halt. The caller waits.
    pub fn power_off(&self) {
        self.reset_to(PARTITION_HALT);
    }

    /// Why the board started. Read it before [`Watchdog::restart`].
    pub fn reset_reason(&self) -> ResetReason {
        let raw = self.regs.read32(RSTS);
        // The power-on flag stays set over later resets, so it comes last.
        let cause = if raw & HAD_WATCHDOG_FULL != 0 {
            ResetCause::Watchdog
        } else if raw & HAD_SOFTWARE_FULL != 0 {
            ResetCause::Software
        } else if raw & HAD_DEBUGGER_FULL != 0 {
            ResetCause::Debugger
        } else if raw & HAD_POWER_ON != 0 {
            ResetCause::PowerOn
        } else {
            ResetCause::Unknown
        };
        ResetReason { cause, raw }
    }

    /// Clears the flags, so that the next start reports its own cause.
    pub fn clear_reset_reason(&self) {
        let rsts = self.regs.read32(RSTS) & RSTS_KEEP & !HAD_POWER_ON;
        self.regs.write32(RSTS, PASSWORD | rsts);
    }
}
