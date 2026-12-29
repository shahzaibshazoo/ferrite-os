//! Broadcom Serial Controller (BSC / I2C master) for BCM2711 and BCM2837.
//!
//! Source: BCM2711 ARM Peripherals, chapter 3 "BSC".

use crate::Error;
use fe_hal::Mmio;

const C: usize = 0x00;
const S: usize = 0x04;
const DLEN: usize = 0x08;
const A: usize = 0x0C;
const FIFO: usize = 0x10;
const DIV: usize = 0x14;
const DEL: usize = 0x18;
const CLKT: usize = 0x1C;

const C_I2CEN: u32 = 1 << 15;
const C_ST: u32 = 1 << 7;
const C_CLEAR: u32 = 0b11 << 4;
const C_READ: u32 = 1;

const S_CLKT: u32 = 1 << 9;
const S_ERR: u32 = 1 << 8;
const S_RXD: u32 = 1 << 5;
const S_TXD: u32 = 1 << 4;
const S_DONE: u32 = 1 << 1;

const MAX_POLL_STEPS: u32 = 2_000_000;

/// Broadcom BSC I2C master controller (e.g. BSC1 at `0xFE80_4000` on Pi 4).
pub struct BscI2c<M: Mmio> {
    regs: M,
    core_clock_hz: u32,
    speed_hz: u32,
}

impl<M: Mmio> BscI2c<M> {
    /// Creates a new BSC I2C master with default 100 kHz bus speed.
    pub fn new(regs: M, core_clock_hz: u32) -> Self {
        let mut bus = Self {
            regs,
            core_clock_hz: core_clock_hz.max(1_000_000),
            speed_hz: 100_000,
        };
        let _ = bus.set_speed(100_000);
        bus
    }

    /// Current target bus speed in Hz.
    pub fn speed_hz(&self) -> u32 {
        self.speed_hz
    }

    /// Programs the BSC clock divider for `hz` in `10_000..=400_000`.
    pub fn set_speed(&mut self, hz: u32) -> Result<(), Error> {
        if !(10_000..=400_000).contains(&hz) {
            return Err(Error::InvalidArgument);
        }
        let div = (self.core_clock_hz / hz).clamp(2, 0xFFFE) & !1;
        self.regs.write32(DIV, div);
        // Set safe data delay (1/4 clock period) and generous clock-stretch timeout.
        let fedl = (div / 16).max(1);
        let redl = (div / 4).max(1);
        self.regs.write32(DEL, (fedl << 16) | redl);
        self.regs.write32(CLKT, 0x0040);
        self.speed_hz = hz;
        Ok(())
    }

    fn clear_status(&self) {
        self.regs.write32(S, S_CLKT | S_ERR | S_DONE);
    }

    fn check_errors(&self) -> Result<(), Error> {
        let st = self.regs.read32(S);
        if st & S_CLKT != 0 {
            self.clear_status();
            return Err(Error::Timeout);
        }
        if st & S_ERR != 0 {
            self.clear_status();
            return Err(Error::NotPresent);
        }
        Ok(())
    }

    /// Executes a write, read, or write-then-read transaction with a 7-bit address (`0x03..=0x77`).
    pub fn transfer(&self, addr: u16, tx: &[u8], rx: &mut [u8]) -> Result<(), Error> {
        if !(0x03..=0x77).contains(&addr) || (tx.is_empty() && rx.is_empty()) {
            return Err(Error::InvalidArgument);
        }
        if tx.len() > 0xFFFF || rx.len() > 0xFFFF {
            return Err(Error::InvalidArgument);
        }

        self.regs.write32(A, u32::from(addr));

        if !tx.is_empty() {
            self.regs.write32(C, C_I2CEN | C_CLEAR);
            self.clear_status();
            self.regs.write32(DLEN, tx.len() as u32);
            self.regs.write32(C, C_I2CEN | C_ST);

            let mut idx = 0usize;
            let mut steps = 0u32;
            while idx < tx.len() {
                self.check_errors()?;
                if self.regs.read32(S) & S_TXD != 0 {
                    self.regs.write32(FIFO, u32::from(tx[idx]));
                    idx += 1;
                    steps = 0;
                } else {
                    steps += 1;
                    if steps > MAX_POLL_STEPS {
                        return Err(Error::Timeout);
                    }
                    core::hint::spin_loop();
                }
            }
            self.wait_done()?;
        }

        if !rx.is_empty() {
            self.regs.write32(C, C_I2CEN | C_CLEAR);
            self.clear_status();
            self.regs.write32(DLEN, rx.len() as u32);
            self.regs.write32(C, C_I2CEN | C_ST | C_READ);

            let mut idx = 0usize;
            let mut steps = 0u32;
            while idx < rx.len() {
                self.check_errors()?;
                if self.regs.read32(S) & S_RXD != 0 {
                    rx[idx] = self.regs.read32(FIFO) as u8;
                    idx += 1;
                    steps = 0;
                } else {
                    steps += 1;
                    if steps > MAX_POLL_STEPS {
                        return Err(Error::Timeout);
                    }
                    core::hint::spin_loop();
                }
            }
            self.wait_done()?;
        }

        Ok(())
    }

    fn wait_done(&self) -> Result<(), Error> {
        for _ in 0..MAX_POLL_STEPS {
            self.check_errors()?;
            if self.regs.read32(S) & S_DONE != 0 {
                self.clear_status();
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(Error::Timeout)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use alloc::vec::Vec;
    use std::sync::Mutex;

    struct MockBsc {
        regs: Mutex<[u32; 8]>,
        tx_log: Mutex<Vec<u8>>,
        rx_queue: Mutex<Vec<u8>>,
        nack: bool,
    }

    impl MockBsc {
        fn new(rx: &[u8], nack: bool) -> Self {
            Self {
                regs: Mutex::new([0; 8]),
                tx_log: Mutex::new(Vec::new()),
                rx_queue: Mutex::new(rx.iter().rev().copied().collect()),
                nack,
            }
        }
    }

    impl Mmio for &MockBsc {
        fn read32(&self, offset: usize) -> u32 {
            match offset {
                S => {
                    if self.nack {
                        return S_ERR;
                    }
                    let mut st = S_TXD | S_DONE;
                    if !self.rx_queue.lock().unwrap().is_empty() {
                        st |= S_RXD;
                    }
                    st
                }
                FIFO => u32::from(self.rx_queue.lock().unwrap().pop().unwrap_or(0)),
                _ => self.regs.lock().unwrap()[offset / 4],
            }
        }

        fn write32(&self, offset: usize, value: u32) {
            if offset == FIFO {
                self.tx_log.lock().unwrap().push(value as u8);
            } else {
                self.regs.lock().unwrap()[offset / 4] = value;
            }
        }
    }

    #[test]
    fn i2c_write_read_and_validation() {
        let mock = MockBsc::new(&[0xAB, 0xCD], false);
        let mut bus = BscI2c::new(&mock, 150_000_000);
        bus.set_speed(400_000).unwrap();
        assert_eq!(bus.speed_hz(), 400_000);
        assert_eq!(bus.set_speed(1_000), Err(Error::InvalidArgument));

        let mut rx = [0u8; 2];
        bus.transfer(0x48, &[0x01, 0x02], &mut rx).unwrap();
        assert_eq!(*mock.tx_log.lock().unwrap(), alloc::vec![0x01, 0x02]);
        assert_eq!(rx, [0xAB, 0xCD]);
        assert_eq!(mock.regs.lock().unwrap()[A / 4], 0x48);

        assert_eq!(
            bus.transfer(0x00, &[1], &mut []),
            Err(Error::InvalidArgument)
        );
        assert_eq!(
            bus.transfer(0x78, &[1], &mut []),
            Err(Error::InvalidArgument)
        );

        let nack_mock = MockBsc::new(&[], true);
        let nack_bus = BscI2c::new(&nack_mock, 150_000_000);
        assert_eq!(
            nack_bus.transfer(0x50, &[0x00], &mut []),
            Err(Error::NotPresent)
        );
    }
}
