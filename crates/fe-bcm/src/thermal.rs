//! Temperature sensor in the AVS monitor.
//!
//! Sources: device tree "thermal-zones" (coefficients 410040 and -487) and
//! node "avs-monitor@7d5d2000". Status register and code: OpenBSD
//! bcm2711_tmon.c, which looks at valid bit 10 only. The Raspberry Pi Linux
//! driver bcm2711_thermal.c (confirmed only) takes a reading when bit 10 or
//! bit 16 is set. QEMU hw/misc/bcm2838_thermal.c sets both.

use fe_hal::Mmio;

use crate::Error;

const STATUS: usize = 0x200;
/// Either of the two marks a reading as good. Asking for both could leave the
/// board without a temperature.
const VALID: u32 = (1 << 10) | (1 << 16);
const CODE: u32 = 0x3FF;
const OFFSET_MILLI_C: i32 = 410_040;
const SLOPE_MILLI_C: i32 = 487;
const TRIES: u32 = 100;

/// `regs` starts at physical address 0xFD5D2000.
pub struct Thermal<M: Mmio> {
    regs: M,
}

impl<M: Mmio> Thermal<M> {
    /// Does not touch the hardware.
    pub fn new(regs: M) -> Thermal<M> {
        Thermal { regs }
    }

    /// Thousandths of a degree Celsius. Does not wait, so it is safe anywhere.
    pub fn read_milli_c(&self) -> Result<i32, Error> {
        for _ in 0..TRIES {
            let status = self.regs.read32(STATUS);
            // All ones is what a missing device reads as.
            if status != u32::MAX && status & VALID != 0 {
                return Ok(OFFSET_MILLI_C - SLOPE_MILLI_C * (status & CODE) as i32);
            }
        }
        Err(Error::Timeout)
    }
}
