//! Broadcom Auxiliary Mini UART (`UART1` / `/dev/ttyS1`) for BCM2711 and BCM2837.
//!
//! Source: BCM2711 ARM Peripherals, chapter 2 "Auxiliaries: UART1 & SPI1, SPI2".

use crate::Error;
use fe_hal::Mmio;

// Registers relative to AUX base (`0xFE21_5000`; mini UART starts at offset 0x40).
const AUX_ENABLES: usize = 0x04;
const MU_IO: usize = 0x40;
const MU_IER: usize = 0x44;
const MU_IIR: usize = 0x48;
const MU_LCR: usize = 0x4C;
const MU_MCR: usize = 0x50;
const MU_LSR: usize = 0x54;
const MU_CNTL: usize = 0x60;
const MU_BAUD: usize = 0x68;

const LSR_DATA_READY: u32 = 1 << 0;
const LSR_TX_EMPTY: u32 = 1 << 5;

/// Broadcom Auxiliary Mini UART controller (expects MMIO base at AUX base `0xFE21_5000`,
/// i.e. `uart1_phys - 0x40`).
pub struct MiniUart<M: Mmio> {
    regs: M,
    system_clock_hz: u32,
    baud: u32,
    data_bits: u8,
}

impl<M: Mmio> MiniUart<M> {
    /// Creates the mini UART handle without touching hardware yet.
    pub fn new(regs: M, system_clock_hz: u32) -> Self {
        Self {
            regs,
            system_clock_hz: system_clock_hz.max(1_000_000),
            baud: 115_200,
            data_bits: 8,
        }
    }

    /// Enables the mini UART and sets baud rate (`300..=921_600`) and data bits (`7` or `8`).
    pub fn configure(&mut self, baud: u32, data_bits: u8) -> Result<(), Error> {
        if !(300..=921_600).contains(&baud) || (data_bits != 7 && data_bits != 8) {
            return Err(Error::InvalidArgument);
        }
        // Enable mini UART bit in AUX_ENABLES.
        self.regs.modify32(AUX_ENABLES, 1, 1);
        self.regs.write32(MU_CNTL, 0);
        self.regs.write32(MU_IER, 0);
        self.regs
            .write32(MU_LCR, if data_bits == 8 { 0b11 } else { 0b00 });
        self.regs.write32(MU_MCR, 0);
        self.regs.write32(MU_IIR, 0xC6); // clear TX and RX FIFOs
        // baudrate_reg = system_clock / (8 * baud) - 1
        let reg = (self.system_clock_hz / (8 * baud))
            .saturating_sub(1)
            .min(0xFFFF);
        self.regs.write32(MU_BAUD, reg);
        self.regs.write32(MU_CNTL, 0b11); // enable RX and TX
        self.baud = baud;
        self.data_bits = data_bits;
        Ok(())
    }

    pub fn enable_rx_irq(&self, enable: bool) {
        self.regs.write32(MU_IER, if enable { 1 } else { 0 });
    }

    pub fn try_send(&self, byte: u8) -> bool {
        if self.regs.read32(MU_LSR) & LSR_TX_EMPTY == 0 {
            return false;
        }
        self.regs.write32(MU_IO, u32::from(byte));
        true
    }

    pub fn try_recv(&self) -> Option<u8> {
        if self.regs.read32(MU_LSR) & LSR_DATA_READY == 0 {
            return None;
        }
        Some(self.regs.read32(MU_IO) as u8)
    }

    pub fn baud(&self) -> u32 {
        self.baud
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::sync::Mutex;

    struct MockAux {
        regs: Mutex<[u32; 32]>,
        rx: Mutex<Option<u8>>,
        tx: Mutex<Option<u8>>,
    }

    impl MockAux {
        fn new() -> Self {
            Self {
                regs: Mutex::new([0; 32]),
                rx: Mutex::new(None),
                tx: Mutex::new(None),
            }
        }
    }

    impl Mmio for &MockAux {
        fn read32(&self, offset: usize) -> u32 {
            match offset {
                MU_LSR => {
                    LSR_TX_EMPTY
                        | if self.rx.lock().unwrap().is_some() {
                            LSR_DATA_READY
                        } else {
                            0
                        }
                }
                MU_IO => u32::from(self.rx.lock().unwrap().take().unwrap_or(0)),
                _ => self.regs.lock().unwrap()[offset / 4],
            }
        }
        fn write32(&self, offset: usize, value: u32) {
            if offset == MU_IO {
                *self.tx.lock().unwrap() = Some(value as u8);
            } else {
                self.regs.lock().unwrap()[offset / 4] = value;
            }
        }
    }

    #[test]
    fn mini_uart_config_and_tx_rx() {
        let mock = MockAux::new();
        let mut uart = MiniUart::new(&mock, 500_000_000);
        uart.configure(115_200, 8).unwrap();
        // 500_000_000 / (8 * 115_200) - 1 = 541
        assert_eq!(mock.regs.lock().unwrap()[MU_BAUD / 4], 541);
        assert!(uart.try_send(b'K'));
        assert_eq!(*mock.tx.lock().unwrap(), Some(b'K'));
        assert_eq!(uart.try_recv(), None);
        *mock.rx.lock().unwrap() = Some(b'R');
        assert_eq!(uart.try_recv(), Some(b'R'));
        assert_eq!(uart.configure(10, 8), Err(Error::InvalidArgument));
    }
}
