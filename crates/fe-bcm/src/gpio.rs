//! General purpose pins and the activity LED.
//!
//! Source: BCM2711 ARM Peripherals, chapter 5 "General Purpose I/O".

use fe_hal::{Mmio, Mutex, RawMutex};

use crate::Error;

const GPFSEL0: usize = 0x00;
const GPSET0: usize = 0x1C;
const GPCLR0: usize = 0x28;
const GPLEV0: usize = 0x34;
const GPEDS0: usize = 0x40;
/// Detect enable registers: rising, falling, high, low, async rising, async
/// falling. Each is a pair.
const DETECT: [usize; 6] = [0x4C, 0x58, 0x64, 0x70, 0x7C, 0x88];
const PULL0: usize = 0xE4;

/// GPIO 0 to 57.
pub const PINS: u32 = 58;
/// The green activity LED of the Pi 4, on when high (device tree "leds/led-act").
pub const ACT_LED_PIN: u32 = 42;

const BLINK_US: u64 = 200_000;
const PAUSE_US: u64 = 1_500_000;
const MAX_BLINKS: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
/// What a pin is connected to. The values are those of the function select fields.
pub enum Function {
    Input = 0b000,
    Output = 0b001,
    Alt0 = 0b100,
    Alt1 = 0b101,
    Alt2 = 0b110,
    Alt3 = 0b111,
    Alt4 = 0b011,
    Alt5 = 0b010,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
/// Internal resistor of a pin.
pub enum Pull {
    None = 0,
    Up = 1,
    Down = 2,
}

fn check(pin: u32) -> Result<(), Error> {
    if pin < PINS {
        Ok(())
    } else {
        Err(Error::InvalidArgument)
    }
}

/// Offset in a pair of one bit per pin registers, and the bit.
fn bank(pin: u32) -> (usize, u32) {
    ((pin / 32) as usize * 4, 1 << (pin % 32))
}

/// Function select: 10 pins per register, 3 bits each.
fn set_function<M: Mmio>(regs: &M, pin: u32, function: Function) {
    let offset = GPFSEL0 + (pin / 10) as usize * 4;
    let shift = pin % 10 * 3;
    regs.modify32(offset, 0b111 << shift, (function as u32) << shift);
}

fn write_level<M: Mmio>(regs: &M, pin: u32, high: bool) {
    // Set and clear registers act only on the bits written as 1.
    let (offset, bit) = bank(pin);
    let base = if high { GPSET0 } else { GPCLR0 };
    regs.write32(base + offset, bit);
}

/// The pins. `regs` starts at physical address 0xFE200000.
pub struct Gpio<M: Mmio, L: RawMutex> {
    regs: M,
    /// Guards the read, change, write cycles on shared registers.
    lock: Mutex<L, ()>,
}

impl<M: Mmio, L: RawMutex> Gpio<M, L> {
    /// Does not touch the hardware.
    pub fn new(regs: M) -> Gpio<M, L> {
        Gpio {
            regs,
            lock: Mutex::new(()),
        }
    }

    /// Connects a pin.
    pub fn set_function(&self, pin: u32, function: Function) -> Result<(), Error> {
        check(pin)?;
        let _guard = self.lock.lock();
        set_function(&self.regs, pin, function);
        Ok(())
    }

    /// What the pin is connected to.
    pub fn function(&self, pin: u32) -> Result<Function, Error> {
        check(pin)?;
        let v = self.regs.read32(GPFSEL0 + (pin / 10) as usize * 4) >> (pin % 10 * 3);
        Ok(match v & 0b111 {
            0b000 => Function::Input,
            0b001 => Function::Output,
            0b100 => Function::Alt0,
            0b101 => Function::Alt1,
            0b110 => Function::Alt2,
            0b111 => Function::Alt3,
            0b011 => Function::Alt4,
            _ => Function::Alt5,
        })
    }

    /// Internal resistor, with the BCM2711 registers: 16 pins per register,
    /// 2 bits each.
    pub fn set_pull(&self, pin: u32, pull: Pull) -> Result<(), Error> {
        check(pin)?;
        let offset = PULL0 + (pin / 16) as usize * 4;
        let shift = pin % 16 * 2;
        let _guard = self.lock.lock();
        self.regs
            .modify32(offset, 0b11 << shift, (pull as u32) << shift);
        Ok(())
    }

    /// The resistor that is set.
    pub fn pull(&self, pin: u32) -> Result<Pull, Error> {
        check(pin)?;
        let v = self.regs.read32(PULL0 + (pin / 16) as usize * 4) >> (pin % 16 * 2);
        match v & 0b11 {
            0 => Ok(Pull::None),
            1 => Ok(Pull::Up),
            2 => Ok(Pull::Down),
            _ => Err(Error::BadResponse),
        }
    }

    /// Drives an output high or low.
    pub fn write(&self, pin: u32, high: bool) -> Result<(), Error> {
        check(pin)?;
        write_level(&self.regs, pin, high);
        Ok(())
    }

    /// Drives an output high.
    pub fn set(&self, pin: u32) -> Result<(), Error> {
        self.write(pin, true)
    }

    /// Drives an output low.
    pub fn clear(&self, pin: u32) -> Result<(), Error> {
        self.write(pin, false)
    }

    /// Level of the pin.
    pub fn read(&self, pin: u32) -> Result<bool, Error> {
        check(pin)?;
        let (offset, bit) = bank(pin);
        Ok(self.regs.read32(GPLEV0 + offset) & bit != 0)
    }

    /// Turns off all six kinds of event detection and clears a latched event.
    pub fn disable_edge_detect(&self, pin: u32) -> Result<(), Error> {
        check(pin)?;
        let (offset, bit) = bank(pin);
        let _guard = self.lock.lock();
        for reg in DETECT {
            self.regs.modify32(reg + offset, bit, 0);
        }
        self.regs.write32(GPEDS0 + offset, bit);
        Ok(())
    }
}

/// The activity LED. Uses no lock and no other state, so the panic handler can
/// make its own while other code holds the locks of [`Gpio`].
pub struct ActivityLed<M: Mmio> {
    regs: M,
}

impl<M: Mmio> ActivityLed<M> {
    /// Makes the pin an output. `regs` starts at physical address 0xFE200000.
    pub fn new(regs: M) -> ActivityLed<M> {
        set_function(&regs, ACT_LED_PIN, Function::Output);
        ActivityLed { regs }
    }

    /// On or off.
    pub fn set(&self, on: bool) {
        write_level(&self.regs, ACT_LED_PIN, on);
    }

    /// `count` short blinks and a pause, once. `delay_us` must work where this
    /// is called, in a panic it can be a loop on the counter.
    pub fn blink_code(&self, count: u32, mut delay_us: impl FnMut(u64)) {
        for _ in 0..count.min(MAX_BLINKS) {
            self.set(true);
            delay_us(BLINK_US);
            self.set(false);
            delay_us(BLINK_US);
        }
        delay_us(PAUSE_US);
    }
}
