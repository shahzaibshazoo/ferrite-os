//! Processor clock and a small governor.

use crate::Error;
use crate::firmware::{ClockId, Firmware};

/// Load in thousandths from which the full clock is wanted.
const BUSY_PERMILLE: u32 = 700;
/// Load below which the processor counts as idle.
const IDLE_PERMILLE: u32 = 250;
/// Idle samples in a row before the clock goes down.
const IDLE_SAMPLES: u32 = 5;
/// Above this the limit goes down step by step.
const HOT_MILLI_C: i32 = 80_000;
/// Below this the limit goes up again.
const COOL_MILLI_C: i32 = 75_000;
/// From here the clock drops to the minimum at once.
const CRITICAL_MILLI_C: i32 = 85_000;
const STEP_HZ: u32 = 100_000_000;

/// The limits of the processor clock. The firmware may leave the processor at
/// its minimum after boot, call [`CpuClock::set_max`] early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuClock {
    /// Lowest rate the firmware allows.
    pub min_hz: u32,
    /// Highest rate the firmware allows.
    pub max_hz: u32,
}

impl CpuClock {
    /// Asks the firmware for the limits.
    pub fn probe<F: Firmware + ?Sized>(fw: &F) -> Result<CpuClock, Error> {
        let min_hz = fw.min_clock_rate(ClockId::Arm)?;
        let max_hz = fw.max_clock_rate(ClockId::Arm)?;
        if min_hz > max_hz {
            return Err(Error::BadResponse);
        }
        Ok(CpuClock { min_hz, max_hz })
    }

    /// The rate set now.
    pub fn current<F: Firmware + ?Sized>(&self, fw: &F) -> Result<u32, Error> {
        fw.clock_rate(ClockId::Arm)
    }

    /// Sets a rate within the limits and returns what the firmware chose.
    pub fn set<F: Firmware + ?Sized>(&self, fw: &F, hz: u32) -> Result<u32, Error> {
        fw.set_clock_rate(
            ClockId::Arm,
            hz.clamp(self.min_hz, self.max_hz.max(self.min_hz)),
        )
    }

    /// Full speed.
    pub fn set_max<F: Firmware + ?Sized>(&self, fw: &F) -> Result<u32, Error> {
        self.set(fw, self.max_hz)
    }

    /// Lowest speed.
    pub fn set_min<F: Firmware + ?Sized>(&self, fw: &F) -> Result<u32, Error> {
        self.set(fw, self.min_hz)
    }
}

/// Picks a clock from load and temperature. Holds no device: feed it a few
/// times a second and set the clock when the answer changes.
#[derive(Clone, Copy, Debug)]
pub struct Governor {
    clock: CpuClock,
    /// What the load asks for.
    wanted: u32,
    /// What the temperature allows.
    limit: u32,
    idle: u32,
}

impl Governor {
    /// Starts at full speed.
    pub fn new(clock: CpuClock) -> Governor {
        let max = clock.max_hz.max(clock.min_hz);
        Governor {
            clock: CpuClock {
                min_hz: clock.min_hz,
                max_hz: max,
            },
            wanted: max,
            limit: max,
            idle: 0,
        }
    }

    /// `load_permille` is the busy share of the busiest core since the last
    /// call. `temp_milli_c` is `None` when unknown. Returns the wanted rate.
    pub fn update(&mut self, load_permille: u32, temp_milli_c: Option<i32>) -> u32 {
        let CpuClock { min_hz, max_hz } = self.clock;
        if let Some(t) = temp_milli_c {
            if t >= CRITICAL_MILLI_C {
                self.limit = min_hz;
            } else if t > HOT_MILLI_C {
                self.limit = self.limit.saturating_sub(STEP_HZ).max(min_hz);
            } else if t < COOL_MILLI_C {
                self.limit = self.limit.saturating_add(STEP_HZ).min(max_hz);
            }
        }
        if load_permille >= BUSY_PERMILLE {
            self.wanted = max_hz;
            self.idle = 0;
        } else if load_permille < IDLE_PERMILLE {
            self.idle = self.idle.saturating_add(1);
            if self.idle >= IDLE_SAMPLES {
                self.wanted = min_hz;
            }
        } else {
            self.idle = 0;
        }
        self.wanted.min(self.limit)
    }
}
