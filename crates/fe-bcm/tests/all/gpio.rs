use std::sync::{Arc, Mutex};

use fe_bcm::{ActivityLed, Error, Function, Gpio, Pull};
use fe_hal::Mmio;
use fe_hal::mock::TestLock;

/// The GPIO registers of the BCM2711 with their reset values (the pull values
/// as in QEMU hw/gpio/bcm2838_gpio.c).
#[derive(Clone)]
struct Pins(Arc<Mutex<Regs>>);

struct Regs {
    words: [u32; 61],
    level: u64,
    /// Level changes of the pins, in order.
    changes: Vec<(u32, bool)>,
}

impl Pins {
    fn new() -> Pins {
        let mut words = [0; 61];
        words[0xE4 / 4] = 0xAAA9_5555;
        words[0xE8 / 4] = 0xA0AA_AAAA;
        words[0xEC / 4] = 0x50AA_A95A;
        words[0xF0 / 4] = 0x0005_5555;
        Pins(Arc::new(Mutex::new(Regs {
            words,
            level: 0,
            changes: Vec::new(),
        })))
    }
}

impl Mmio for Pins {
    fn read32(&self, offset: usize) -> u32 {
        let r = self.0.lock().unwrap();
        match offset {
            0x1C | 0x20 | 0x28 | 0x2C => 0,
            0x34 => r.level as u32,
            0x38 => (r.level >> 32) as u32,
            _ => r.words[offset / 4],
        }
    }
    fn write32(&self, offset: usize, value: u32) {
        let mut r = self.0.lock().unwrap();
        let (bits, high) = match offset {
            0x1C => (u64::from(value), true),
            0x20 => (u64::from(value) << 32, true),
            0x28 => (u64::from(value), false),
            0x2C => (u64::from(value) << 32, false),
            // Writing 1 clears an event.
            0x40 | 0x44 => {
                r.words[offset / 4] &= !value;
                return;
            }
            _ => {
                r.words[offset / 4] = value;
                return;
            }
        };
        for pin in 0..58 {
            if bits & (1 << pin) != 0 {
                r.level = (r.level & !(1 << pin)) | (u64::from(high) << pin);
                r.changes.push((pin, high));
            }
        }
    }
}

#[test]
fn functions_pulls_and_levels_in_every_register() {
    let pins = Pins::new();
    let gpio: Gpio<Pins, TestLock> = Gpio::new(pins.clone());
    for (pin, function) in [
        (0, Function::Alt0),
        (9, Function::Output),
        (10, Function::Alt5),
        (31, Function::Alt4),
        (42, Function::Output),
        (57, Function::Alt3),
    ] {
        gpio.set_function(pin, function).unwrap();
        assert_eq!(gpio.function(pin), Ok(function));
    }
    // Neighbours are untouched.
    assert_eq!(gpio.function(8), Ok(Function::Input));
    assert_eq!(pins.read32(0x10), 1 << 6);
    assert_eq!(pins.read32(0x14), 0b111 << 21);

    assert_eq!(gpio.pull(14), Ok(Pull::Down));
    for pin in [0, 15, 16, 32, 48, 57] {
        for pull in [Pull::Up, Pull::None, Pull::Down] {
            gpio.set_pull(pin, pull).unwrap();
            assert_eq!(gpio.pull(pin), Ok(pull));
        }
    }
    assert_eq!(pins.read32(0xF0) >> 20, 0);

    for pin in [0, 31, 32, 57] {
        gpio.set(pin).unwrap();
        assert_eq!(gpio.read(pin), Ok(true));
        gpio.clear(pin).unwrap();
        assert_eq!(gpio.read(pin), Ok(false));
    }
    assert_eq!(gpio.set(58), Err(Error::InvalidArgument));
    assert_eq!(gpio.read(64), Err(Error::InvalidArgument));
    assert_eq!(
        gpio.set_function(u32::MAX, Function::Input),
        Err(Error::InvalidArgument)
    );
}

#[test]
fn edge_detection_goes_off() {
    let pins = Pins::new();
    for reg in [0x50, 0x5C, 0x68, 0x74, 0x80, 0x8C] {
        pins.write32(reg, 0xFFFF_FFFF);
    }
    pins.0.lock().unwrap().words[0x44 / 4] = 0b11 << 10;
    let gpio: Gpio<Pins, TestLock> = Gpio::new(pins.clone());
    gpio.disable_edge_detect(42).unwrap();
    for reg in [0x50, 0x5C, 0x68, 0x74, 0x80, 0x8C] {
        assert_eq!(pins.read32(reg), !(1 << 10), "{reg:#x}");
        assert_eq!(pins.read32(reg - 4), 0);
    }
    assert_eq!(pins.read32(0x44), 1 << 11);
}

#[test]
fn the_led_blinks_the_code() {
    let pins = Pins::new();
    let led = ActivityLed::new(pins.clone());
    assert_eq!((pins.read32(0x10) >> 6) & 7, 1, "pin 42 is an output");
    let mut waits = Vec::new();
    led.blink_code(3, |us| waits.push(us));
    let changes = pins.0.lock().unwrap().changes.clone();
    assert_eq!(
        changes,
        [true, false, true, false, true, false].map(|on| (42, on))
    );
    assert_eq!(waits.len(), 7);
    assert!(waits[6] > 4 * waits[0], "a pause ends the code");
    let mut total = 0;
    led.blink_code(u32::MAX, |us| total += us);
    assert!(total < 10_000_000);
}
