//! Broadcom SPI0 master controller for BCM2711 and BCM2837.
//!
//! Source: BCM2711 ARM Peripherals, chapter 9 "SPI".

use crate::Error;
use fe_hal::Mmio;

const CS: usize = 0x00;
const FIFO: usize = 0x04;
const CLK: usize = 0x08;

const CS_RXD: u32 = 1 << 17;
const CS_TXD: u32 = 1 << 18;
const CS_DONE: u32 = 1 << 16;
const CS_TA: u32 = 1 << 7;
const CS_CLEAR_TX: u32 = 1 << 4;
const CS_CLEAR_RX: u32 = 1 << 5;
const CS_CPOL: u32 = 1 << 3;
const CS_CPHA: u32 = 1 << 2;

const MAX_POLL_STEPS: u32 = 2_000_000;

/// Broadcom SPI0 master configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spi0Config {
    pub speed_hz: u32,
    /// SPI mode `0..=3` (bit 0 = CPHA, bit 1 = CPOL).
    pub mode: u8,
    /// Chip select `0` (CE0) or `1` (CE1).
    pub cs: u8,
}

impl Default for Spi0Config {
    fn default() -> Self {
        Self {
            speed_hz: 1_000_000,
            mode: 0,
            cs: 0,
        }
    }
}

/// Broadcom SPI0 controller (at `0xFE20_4000` on Pi 4).
pub struct Spi0<M: Mmio> {
    regs: M,
    core_clock_hz: u32,
    cfg: Spi0Config,
}

impl<M: Mmio> Spi0<M> {
    pub fn new(regs: M, core_clock_hz: u32) -> Self {
        let mut spi = Self {
            regs,
            core_clock_hz: core_clock_hz.max(1_000_000),
            cfg: Spi0Config::default(),
        };
        let _ = spi.configure(Spi0Config::default());
        spi
    }

    pub fn config(&self) -> Spi0Config {
        self.cfg
    }

    pub fn configure(&mut self, cfg: Spi0Config) -> Result<(), Error> {
        if !(10_000..=32_000_000).contains(&cfg.speed_hz) || cfg.mode > 3 || cfg.cs > 1 {
            return Err(Error::InvalidArgument);
        }
        let div = (self.core_clock_hz / cfg.speed_hz).clamp(2, 0xFFFE) & !1;
        self.regs.write32(CLK, div);
        self.cfg = cfg;
        Ok(())
    }

    /// Synchronous full-duplex transfer. `tx` and `rx` (when provided) transfer `len` bytes.
    pub fn transfer(
        &self,
        tx: Option<&[u8]>,
        mut rx: Option<&mut [u8]>,
        len: usize,
    ) -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        if let Some(t) = tx
            && t.len() < len
        {
            return Err(Error::InvalidArgument);
        }
        if let Some(r) = rx.as_deref()
            && r.len() < len
        {
            return Err(Error::InvalidArgument);
        }

        let mut base_cs = u32::from(self.cfg.cs & 3);
        if self.cfg.mode & 1 != 0 {
            base_cs |= CS_CPHA;
        }
        if self.cfg.mode & 2 != 0 {
            base_cs |= CS_CPOL;
        }

        self.regs.write32(CS, base_cs | CS_CLEAR_TX | CS_CLEAR_RX);
        self.regs.write32(CS, base_cs | CS_TA);

        let mut sent = 0usize;
        let mut recvd = 0usize;
        let mut steps = 0u32;

        while recvd < len {
            let mut progressed = false;
            if sent < len && (self.regs.read32(CS) & CS_TXD != 0) {
                let b = tx.map_or(0, |t| t[sent]);
                self.regs.write32(FIFO, u32::from(b));
                sent += 1;
                progressed = true;
            }
            if self.regs.read32(CS) & CS_RXD != 0 {
                let b = self.regs.read32(FIFO) as u8;
                if let Some(r) = rx.as_deref_mut() {
                    r[recvd] = b;
                }
                recvd += 1;
                progressed = true;
            }
            if progressed {
                steps = 0;
            } else {
                steps += 1;
                if steps > MAX_POLL_STEPS {
                    self.regs.write32(CS, base_cs);
                    return Err(Error::Timeout);
                }
                core::hint::spin_loop();
            }
        }

        for _ in 0..MAX_POLL_STEPS {
            if self.regs.read32(CS) & CS_DONE != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        self.regs.write32(CS, base_cs);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use alloc::collections::VecDeque;
    use std::sync::Mutex;

    struct LoopbackSpi {
        clk: Mutex<u32>,
        cs: Mutex<u32>,
        fifo: Mutex<VecDeque<u8>>,
    }

    impl LoopbackSpi {
        fn new() -> Self {
            Self {
                clk: Mutex::new(0),
                cs: Mutex::new(0),
                fifo: Mutex::new(VecDeque::new()),
            }
        }
    }

    impl Mmio for &LoopbackSpi {
        fn read32(&self, offset: usize) -> u32 {
            match offset {
                CS => {
                    let mut v = *self.cs.lock().unwrap() | CS_TXD | CS_DONE;
                    if !self.fifo.lock().unwrap().is_empty() {
                        v |= CS_RXD;
                    }
                    v
                }
                FIFO => u32::from(self.fifo.lock().unwrap().pop_front().unwrap_or(0)),
                CLK => *self.clk.lock().unwrap(),
                _ => 0,
            }
        }

        fn write32(&self, offset: usize, value: u32) {
            match offset {
                CS => *self.cs.lock().unwrap() = value,
                FIFO => self.fifo.lock().unwrap().push_back((value as u8) ^ 0x55),
                CLK => *self.clk.lock().unwrap() = value,
                _ => {}
            }
        }
    }

    #[test]
    fn spi0_loopback_transfer_and_config() {
        let mock = LoopbackSpi::new();
        let mut spi = Spi0::new(&mock, 250_000_000);
        spi.configure(Spi0Config {
            speed_hz: 10_000_000,
            mode: 3,
            cs: 1,
        })
        .unwrap();
        assert_eq!(*mock.clk.lock().unwrap(), 24);
        assert_eq!(
            spi.configure(Spi0Config {
                speed_hz: 10_000_000,
                mode: 4,
                cs: 0,
            }),
            Err(Error::InvalidArgument)
        );

        let tx = [0x10, 0x20, 0x30];
        let mut rx = [0u8; 3];
        spi.transfer(Some(&tx), Some(&mut rx), 3).unwrap();
        assert_eq!(rx, [0x10 ^ 0x55, 0x20 ^ 0x55, 0x30 ^ 0x55]);
    }
}
