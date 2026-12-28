//! Temperature, processor clock, governor, watchdog.

use std::sync::{Arc, Mutex};

use fe_bcm::{CpuClock, Error, Governor, ResetCause, Thermal, Watchdog};
use fe_hal::Mmio;
use fe_hal::mock::TestLock;

use crate::mailbox::{board, emulator};

struct Sensor(Mutex<Vec<u32>>);

impl Mmio for Sensor {
    fn read32(&self, offset: usize) -> u32 {
        assert_eq!(offset, 0x200);
        let mut v = self.0.lock().unwrap();
        if v.len() > 1 { v.remove(0) } else { v[0] }
    }
    fn write32(&self, _: usize, _: u32) {
        panic!("the sensor is read only");
    }
}

#[test]
fn temperature() {
    let read = |values: &[u32]| Thermal::new(Sensor(Mutex::new(values.to_vec()))).read_milli_c();
    let valid = 1 << 10 | 1 << 16;
    assert_eq!(read(&[valid | 790]), Ok(25_310));
    assert_eq!(read(&[valid | 700]), Ok(69_140));
    assert_eq!(read(&[790, valid | 750]), Ok(44_790));
    // One valid bit is enough, the board is not known to set both.
    assert_eq!(read(&[1 << 10 | 790]), Ok(25_310));
    assert_eq!(read(&[1 << 16 | 790]), Ok(25_310));
    assert_eq!(read(&[1 << 11 | 790]), Err(Error::Timeout));
    assert_eq!(read(&[0]), Err(Error::Timeout));
    assert_eq!(read(&[u32::MAX]), Err(Error::Timeout));
}

#[test]
fn processor_clock() {
    let (_, fw, mb) = board();
    let clock = CpuClock::probe(&mb).unwrap();
    assert_eq!((clock.min_hz, clock.max_hz), (600_000_000, 1_500_000_000));
    assert_eq!(clock.current(&mb), Ok(600_000_000));
    assert_eq!(clock.set_max(&mb), Ok(1_500_000_000));
    assert_eq!(fw.state().arm_hz, 1_500_000_000);
    assert_eq!(clock.set(&mb, 1), Ok(600_000_000));
    assert_eq!(clock.set_min(&mb.spin()), Ok(600_000_000));

    let (_, _, mb) = emulator();
    let clock = CpuClock::probe(&mb).unwrap();
    assert_eq!(clock.set_max(&mb), Ok(700_000_000));
}

#[test]
fn governor() {
    let clock = CpuClock {
        min_hz: 600_000_000,
        max_hz: 1_500_000_000,
    };
    let mut g = Governor::new(clock);
    assert_eq!(g.update(1000, Some(50_000)), clock.max_hz);
    // A short pause does not lower the clock.
    for _ in 0..4 {
        assert_eq!(g.update(0, Some(50_000)), clock.max_hz);
    }
    assert_eq!(g.update(0, Some(50_000)), clock.min_hz);
    // Between the thresholds nothing changes.
    assert_eq!(g.update(500, None), clock.min_hz);
    assert_eq!(g.update(900, None), clock.max_hz);
    // Hot: one step per sample, held between 75 and 80 degrees.
    assert_eq!(g.update(900, Some(81_000)), 1_400_000_000);
    assert_eq!(g.update(900, Some(81_000)), 1_300_000_000);
    assert_eq!(g.update(900, Some(78_000)), 1_300_000_000);
    assert_eq!(g.update(900, Some(74_000)), 1_400_000_000);
    assert_eq!(g.update(900, Some(90_000)), clock.min_hz);
    for _ in 0..20 {
        g.update(900, Some(40_000));
    }
    assert_eq!(g.update(900, Some(40_000)), clock.max_hz);
}

#[derive(Default)]
struct PmRegs {
    rstc: u32,
    rsts: u32,
    wdog: u32,
    armed_at: u64,
    now: u64,
}

/// The power manager: writes need the password, the armed watchdog counts
/// 65536 ticks per second.
#[derive(Clone)]
struct Pm(Arc<Mutex<PmRegs>>);

impl Pm {
    fn new() -> Pm {
        Pm(Arc::new(Mutex::new(PmRegs {
            rstc: 0x102,
            rsts: 0x1000,
            ..PmRegs::default()
        })))
    }

    /// Passes time. Returns what happened: a reset or a halt.
    fn pass(&self, ms: u64) -> Option<&'static str> {
        let mut r = self.0.lock().unwrap();
        r.now += ms * 65_536 / 1000;
        if r.rstc & 0x30 != 0x20 || r.now - r.armed_at < u64::from(r.wdog) {
            return None;
        }
        let halt = r.rsts & 0x555 == 0x555;
        r.rsts |= 0x20;
        r.rstc = 0x102;
        Some(if halt { "halt" } else { "reset" })
    }
}

impl Mmio for Pm {
    fn read32(&self, offset: usize) -> u32 {
        let r = self.0.lock().unwrap();
        match offset {
            0x1C => r.rstc,
            0x20 => r.rsts,
            0x24 => {
                if r.rstc & 0x30 == 0x20 {
                    u64::from(r.wdog).saturating_sub(r.now - r.armed_at) as u32
                } else {
                    r.wdog
                }
            }
            _ => panic!("read of PM register {offset:#x}"),
        }
    }
    fn write32(&self, offset: usize, value: u32) {
        assert_eq!(value >> 24, 0x5A, "password");
        let value = value & 0x00FF_FFFF;
        let mut r = self.0.lock().unwrap();
        match offset {
            0x1C => r.rstc = value,
            0x20 => r.rsts = value,
            0x24 => r.wdog = value & 0xF_FFFF,
            _ => panic!("write of PM register {offset:#x}"),
        }
        r.armed_at = r.now;
    }
}

#[test]
fn watchdog() {
    let pm = Pm::new();
    let dog: Watchdog<Pm, TestLock> = Watchdog::new(pm.clone());
    assert_eq!(dog.reset_reason().cause, ResetCause::PowerOn);
    assert_eq!(pm.pass(60_000), None);
    dog.feed();
    assert_eq!(pm.pass(60_000), None, "feeding does not arm");

    assert_eq!(dog.start(0), Err(Error::InvalidArgument));
    assert_eq!(dog.start(16_000), Err(Error::InvalidArgument));
    dog.start(10_000).unwrap();
    for _ in 0..10 {
        assert_eq!(pm.pass(9_000), None);
        assert!((900..=1_000).contains(&dog.remaining_ms()));
        dog.feed();
    }
    dog.stop();
    assert_eq!(pm.pass(60_000), None);

    dog.start(15_999).unwrap();
    assert_eq!(pm.pass(16_000), Some("reset"));
    let reason = dog.reset_reason();
    assert_eq!(reason.cause, ResetCause::Watchdog);
    assert_eq!(reason.raw, 0x1020);
    dog.clear_reset_reason();
    assert_eq!(dog.reset_reason().cause, ResetCause::Unknown);
}

#[test]
fn restart_and_halt() {
    for (halt, expected) in [(false, "reset"), (true, "halt")] {
        let pm = Pm::new();
        let dog: Watchdog<Pm, TestLock> = Watchdog::new(pm.clone());
        // Flags left over from an earlier reset must not spoil the partition.
        pm.0.lock().unwrap().rsts = 0x1000 | 0x20 | 0x2;
        dog.start(5_000).unwrap();
        if halt {
            dog.power_off();
        } else {
            dog.restart();
        }
        // Late calls from another core change nothing.
        dog.feed();
        dog.stop();
        assert_eq!(dog.start(10_000), Err(Error::Busy));
        dog.feed();
        assert_eq!(pm.pass(1), Some(expected));
        let rsts = pm.0.lock().unwrap().rsts;
        assert_eq!(rsts & 0x555, if halt { 0x555 } else { 0 });
        assert_eq!(rsts & 0xFFF, if halt { 0x575 } else { 0x20 });
    }
}
