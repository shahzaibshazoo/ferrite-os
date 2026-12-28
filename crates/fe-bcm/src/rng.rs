//! The RNG200 random number generator. The kernel conditions the output.
//!
//! The BCM2711 documentation does not describe this block. Register layout and
//! reset order: NetBSD sys/dev/ic/rng200.c, FreeBSD bcm2835_rng.c. Start values
//! for the BCM2711 (threshold 0x40000, divider 3, enable mask 0x1FFF) and the
//! wait for more than 16 bits were confirmed against the Raspberry Pi Linux
//! driver iproc-rng200.c. Emulator: QEMU hw/misc/bcm2838_rng200.c.

use fe_hal::{Env, Level, Mmio, Mutex, RawMutex};

use crate::Error;

const CTRL: usize = 0x00;
const SOFT_RESET: usize = 0x04;
const RBG_SOFT_RESET: usize = 0x08;
const TOTAL_BIT_COUNT: usize = 0x0C;
const BIT_COUNT_THRESHOLD: usize = 0x10;
const INT_STATUS: usize = 0x18;
const FIFO_DATA: usize = 0x20;
const FIFO_COUNT: usize = 0x24;

/// 13 bits that switch the bit generator on.
const CTRL_RBG_MASK: u32 = 0x1FFF;
/// Sample clock divider in bits 13 to 20. 3 gives 1 MHz.
const CTRL_DIVIDER: u32 = 3 << 13;
const NIST_FAIL: u32 = 1 << 5;
const MASTER_FAIL_LOCKOUT: u32 = 1 << 31;
const FAILED: u32 = NIST_FAIL | MASTER_FAIL_LOCKOUT;
/// The first bits after a start are weak, this is how many the hardware is
/// told to treat as warm up.
const WARM_UP_BITS: u32 = 0x4_0000;
/// FIFO level for the interrupt, which is not used. Written as the hardware is
/// usually set up.
const FIFO_THRESHOLD: u32 = 2 << 8;
/// No output is read before this many bits were generated.
const START_BITS: u32 = 16;
const RESET_US: u64 = 10;
/// An empty FIFO with a bit counter that stands still this long is a stall.
const STALL_US: u64 = 100_000;
/// Time [`Rng::start`] gives the generator for its first word. The warm up
/// takes about a quarter of a second at 1 MHz.
const START_TIMEOUT_US: u64 = 1_000_000;
/// Resets tried within one call before the generator is given up.
const MAX_RESETS: u32 = 3;

/// What the generator offers. `generation` is the number of resets before the
/// look, so that a fault seen by two cores is only repaired once.
enum Poll {
    Word(u32),
    Empty { bits: u32, generation: u32 },
    Failed { generation: u32 },
}

/// `regs` starts at physical address 0xFE104000.
pub struct Rng<M: Mmio, L: RawMutex> {
    regs: M,
    env: &'static dyn Env,
    /// Resets so far. The lock also keeps the check of the FIFO count and the
    /// read of the data together.
    resets: Mutex<L, u32>,
}

impl<M: Mmio, L: RawMutex> Rng<M, L> {
    /// Does not touch the hardware, see [`Rng::start`].
    pub fn new(regs: M, env: &'static dyn Env) -> Rng<M, L> {
        Rng {
            regs,
            env,
            resets: Mutex::new(0),
        }
    }

    /// Resets and starts the generator and waits for the first word.
    pub fn start(&self) -> Result<(), Error> {
        self.restart(None);
        self.read_word(START_TIMEOUT_US).map(drop)
    }

    /// Switches the generator off.
    pub fn stop(&self) {
        let _guard = self.resets.lock();
        self.regs.modify32(CTRL, CTRL_RBG_MASK, 0);
    }

    /// How often the generator was reset, including by [`Rng::start`].
    pub fn resets(&self) -> u32 {
        *self.resets.lock()
    }

    /// With `seen` set, does nothing if another caller has reset the generator
    /// since then: a second reset would start the warm up again.
    fn restart(&self, seen: Option<u32>) {
        let mut resets = self.resets.lock();
        if seen.is_some_and(|generation| generation != *resets) {
            return;
        }
        *resets = resets.saturating_add(1);
        let r = &self.regs;
        r.modify32(CTRL, CTRL_RBG_MASK, 0);
        r.write32(INT_STATUS, u32::MAX);
        r.modify32(RBG_SOFT_RESET, 1, 1);
        r.modify32(SOFT_RESET, 1, 1);
        r.modify32(SOFT_RESET, 1, 0);
        r.modify32(RBG_SOFT_RESET, 1, 0);
        self.env.delay_us(RESET_US);
        // The threshold has to be written before the enable bit: QEMU restarts
        // its bit counter from it.
        r.write32(BIT_COUNT_THRESHOLD, WARM_UP_BITS);
        r.write32(FIFO_COUNT, FIFO_THRESHOLD);
        r.write32(CTRL, CTRL_DIVIDER | CTRL_RBG_MASK);
    }

    fn poll(&self) -> Poll {
        let resets = self.resets.lock();
        let generation = *resets;
        if self.regs.read32(INT_STATUS) & FAILED != 0 {
            return Poll::Failed { generation };
        }
        let bits = self.regs.read32(TOTAL_BIT_COUNT);
        if bits <= START_BITS || self.regs.read32(FIFO_COUNT) & 0xFF == 0 {
            return Poll::Empty { bits, generation };
        }
        Poll::Word(self.regs.read32(FIFO_DATA))
    }

    /// A word if one is ready and the generator is healthy. Never waits, so it
    /// may be called from an interrupt handler.
    pub fn try_read_word(&self) -> Option<u32> {
        match self.poll() {
            Poll::Word(w) => Some(w),
            _ => None,
        }
    }

    /// Waits for one word. Sleeps, so only from thread context. A generator
    /// that fails its health tests or stands still is reset.
    pub fn read_word(&self, timeout_us: u64) -> Result<u32, Error> {
        let start = self.env.now_us();
        // Bit counter and the time it last moved.
        let mut moved = (u32::MAX, start);
        let mut resets = 0;
        loop {
            let now = self.env.now_us();
            // Why the generator needs a reset, if it does.
            let fault = match self.poll() {
                Poll::Word(w) => return Ok(w),
                Poll::Failed { generation } => {
                    Some((Level::Warn, "a health test failed", generation))
                }
                Poll::Empty { bits, generation } => {
                    if bits != moved.0 {
                        moved = (bits, now);
                    }
                    // QEMU stops after 32 KiB, so this is not worth a warning.
                    (now.saturating_sub(moved.1) >= STALL_US).then_some((
                        Level::Debug,
                        "no new bits",
                        generation,
                    ))
                }
            };
            let waited = now.saturating_sub(start);
            if let Some((level, why, generation)) = fault {
                if resets == MAX_RESETS {
                    self.env
                        .log(Level::Error, format_args!("rng: gave up, {why}"));
                    return Err(Error::Hardware);
                }
                resets += 1;
                self.env
                    .log(level, format_args!("rng: resetting the generator, {why}"));
                self.restart(Some(generation));
                moved = (u32::MAX, now);
            }
            if waited >= timeout_us {
                return Err(Error::Timeout);
            }
            if waited < 50 {
                self.env.delay_us(1);
            } else {
                self.env.sleep_us((waited / 4).clamp(20, 1000));
            }
        }
    }

    /// Fills the buffer. `timeout_us` is the limit for each word. On an error
    /// the buffer is cleared, so partial output is never used by mistake.
    pub fn fill(&self, out: &mut [u8], timeout_us: u64) -> Result<(), Error> {
        for i in (0..out.len()).step_by(4) {
            match self.read_word(timeout_us) {
                Ok(word) => {
                    let end = (i + 4).min(out.len());
                    out[i..end].copy_from_slice(&word.to_le_bytes()[..end - i]);
                }
                Err(e) => {
                    out.fill(0);
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}
