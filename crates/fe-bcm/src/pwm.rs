//! Broadcom hardware PWM0 controller and clock manager setup for BCM2711 and BCM2837.
//!
//! Source: BCM2711 ARM Peripherals, chapter 8 "Pulse Width Modulator".

use crate::Error;
use fe_hal::Mmio;

const CTL: usize = 0x00;
const RNG1: usize = 0x10;
const DAT1: usize = 0x14;
const RNG2: usize = 0x20;
const DAT2: usize = 0x24;

// Clock Manager PWM registers relative to CM base (`0xFE10_1000`).
const CM_PWMCTL: usize = 0xA0;
const CM_PWMDIV: usize = 0xA4;
const CM_PASSWORD: u32 = 0x5A00_0000;
const CM_BUSY: u32 = 1 << 7;
const CM_KILL: u32 = 1 << 5;
const CM_ENAB: u32 = 1 << 4;
const CM_SRC_OSC: u32 = 1;

const CTL_PWEN1: u32 = 1 << 0;
const CTL_MSEN1: u32 = 1 << 7;
const CTL_PWEN2: u32 = 1 << 8;
const CTL_MSEN2: u32 = 1 << 15;

/// Nominal PWM clock after oscillator divider (1 MHz -> 1 us resolution, 1000 ns per tick).
const PWM_TICK_NS: u64 = 1_000;

/// Active state of one hardware PWM0 channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PwmChannelState {
    pub enabled: bool,
    pub period_ns: u64,
    pub duty_ns: u64,
}

/// Hardware PWM0 block (channels 0 and 1).
pub struct Pwm0<M: Mmio, C: Mmio> {
    pwm: M,
    cm: C,
    osc_hz: u32,
    clock_ready: bool,
    channels: [PwmChannelState; 2],
}

impl<M: Mmio, C: Mmio> Pwm0<M, C> {
    /// `osc_hz` is 54 MHz on BCM2711 (Pi 4) and 19.2 MHz on BCM2837 (Pi 3B+).
    pub fn new(pwm: M, cm: C, osc_hz: u32) -> Self {
        Self {
            pwm,
            cm,
            osc_hz: osc_hz.max(1_000_000),
            clock_ready: false,
            channels: [PwmChannelState::default(); 2],
        }
    }

    /// Reads the cached configuration of channel `0` or `1`.
    pub fn status(&self, channel: u32) -> Result<PwmChannelState, Error> {
        self.channels
            .get(channel as usize)
            .copied()
            .ok_or(Error::InvalidArgument)
    }

    fn ensure_clock(&mut self) {
        if self.clock_ready {
            return;
        }
        // Stop PWM clock before changing divider.
        self.cm.write32(CM_PWMCTL, CM_PASSWORD | CM_KILL);
        for _ in 0..10_000 {
            if self.cm.read32(CM_PWMCTL) & CM_BUSY == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        // Divide oscillator down to 1 MHz (1000 ns per tick).
        let div_int = (self.osc_hz / 1_000_000).clamp(1, 4095);
        self.cm.write32(CM_PWMDIV, CM_PASSWORD | (div_int << 12));
        self.cm
            .write32(CM_PWMCTL, CM_PASSWORD | CM_ENAB | CM_SRC_OSC);
        self.clock_ready = true;
    }

    /// Configures PWM0 channel `0` or `1` in mark-space mode.
    pub fn configure(
        &mut self,
        channel: u32,
        enabled: bool,
        period_ns: u64,
        duty_ns: u64,
    ) -> Result<(), Error> {
        if channel >= 2 {
            return Err(Error::InvalidArgument);
        }
        if enabled && (!(1_000..=1_000_000_000).contains(&period_ns) || duty_ns > period_ns) {
            return Err(Error::InvalidArgument);
        }
        self.ensure_clock();

        let range = (period_ns / PWM_TICK_NS).clamp(1, u32::MAX as u64) as u32;
        let data = (duty_ns / PWM_TICK_NS).min(u64::from(range)) as u32;

        let mut ctl = self.pwm.read32(CTL);
        if channel == 0 {
            self.pwm.write32(RNG1, range);
            self.pwm.write32(DAT1, data);
            if enabled {
                ctl |= CTL_PWEN1 | CTL_MSEN1;
            } else {
                ctl &= !CTL_PWEN1;
            }
        } else {
            self.pwm.write32(RNG2, range);
            self.pwm.write32(DAT2, data);
            if enabled {
                ctl |= CTL_PWEN2 | CTL_MSEN2;
            } else {
                ctl &= !CTL_PWEN2;
            }
        }
        self.pwm.write32(CTL, ctl);
        self.channels[channel as usize] = PwmChannelState {
            enabled,
            period_ns,
            duty_ns,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::sync::Mutex;

    struct RegBank(Mutex<[u32; 64]>);
    impl RegBank {
        fn new() -> Self {
            Self(Mutex::new([0; 64]))
        }
    }
    impl Mmio for RegBank {
        fn read32(&self, offset: usize) -> u32 {
            self.0.lock().unwrap()[offset / 4]
        }
        fn write32(&self, offset: usize, value: u32) {
            self.0.lock().unwrap()[offset / 4] = value;
        }
    }
    impl Mmio for &RegBank {
        fn read32(&self, offset: usize) -> u32 {
            self.0.lock().unwrap()[offset / 4]
        }
        fn write32(&self, offset: usize, value: u32) {
            self.0.lock().unwrap()[offset / 4] = value;
        }
    }

    #[test]
    fn pwm_configures_clock_and_channels() {
        let pwm_regs = RegBank::new();
        let cm_regs = RegBank::new();
        let mut pwm = Pwm0::new(&pwm_regs, &cm_regs, 54_000_000);
        pwm.configure(0, true, 20_000_000, 1_500_000).unwrap();
        assert_eq!(pwm_regs.read32(RNG1), 20_000);
        assert_eq!(pwm_regs.read32(DAT1), 1_500);
        assert_eq!(
            pwm_regs.read32(CTL) & (CTL_PWEN1 | CTL_MSEN1),
            CTL_PWEN1 | CTL_MSEN1
        );
        assert_eq!(cm_regs.read32(CM_PWMDIV), CM_PASSWORD | (54 << 12));
        assert_eq!(
            pwm.status(0).unwrap(),
            PwmChannelState {
                enabled: true,
                period_ns: 20_000_000,
                duty_ns: 1_500_000
            }
        );
        assert_eq!(
            pwm.configure(0, true, 10_000, 20_000),
            Err(Error::InvalidArgument)
        );
        assert_eq!(
            pwm.configure(2, true, 10_000, 5_000),
            Err(Error::InvalidArgument)
        );
    }
}
