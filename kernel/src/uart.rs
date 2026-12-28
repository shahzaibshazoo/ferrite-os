//! Serial port on the header pins 8 and 10, a PL011. 115200 baud, 8 data bits, no parity.
//! Register names from the ARM PrimeCell UART (PL011) reference manual.

use crate::mm::phys_to_virt;
use crate::sync::{Once, SleepLock};
use crate::time::{delay_ns, now_ns};
use crate::{irq, mm};
use core::sync::atomic::{AtomicBool, Ordering};
use fe_hal::{Mmio, RawMmio};

const UART0: u64 = 0xFE20_1000;
const GPIO: u64 = 0xFE20_0000;
/// SPI 121
const IRQ: u32 = 153;

const DR: usize = 0x00;
const FR: usize = 0x18;
const IBRD: usize = 0x24;
const FBRD: usize = 0x28;
const LCRH: usize = 0x2C;
const CR: usize = 0x30;
const IFLS: usize = 0x34;
const IMSC: usize = 0x38;
const ICR: usize = 0x44;

const FR_BUSY: u32 = 1 << 3;
const FR_RX_EMPTY: u32 = 1 << 4;
const FR_TX_FULL: u32 = 1 << 5;
const INT_RX: u32 = 1 << 4 | 1 << 6;

static BROKEN: AtomicBool = AtomicBool::new(false);

fn regs() -> RawMmio {
    // SAFETY: mapped as device memory.
    unsafe { RawMmio::new(phys_to_virt(UART0)) }
}

pub fn init() {
    const { assert!(mm::PAGE_SIZE == 4096) };
    // SAFETY: mapped as device memory.
    let gpio = unsafe { RawMmio::new(phys_to_virt(GPIO)) };
    // Pins 14 and 15 to function 0, the serial port. Pins 32 and 33 would connect it to the Bluetooth chip.
    gpio.modify32(0x04, 0o77 << 12, 0o44 << 12);
    gpio.modify32(0x0C, 0o77 << 6, 0);
    // Pull up the receive pin, so that an open pin does not look like input.
    gpio.modify32(0xE4, 0xF << 28, 0x4 << 28);
    let r = regs();
    r.write32(CR, 0);
    wait_idle();
    r.write32(LCRH, 0);
    r.write32(ICR, 0x7FF);
    r.write32(IMSC, 0);
    // The boot firmware sets the clock of this port to 48 MHz: 48e6 / (16 * 115200) = 26 + 3/64.
    r.write32(IBRD, 26);
    r.write32(FBRD, 3);
    // 8 bits, FIFOs on
    r.write32(LCRH, 0x70);
    r.write32(IFLS, 0);
    r.write32(CR, 1 | 1 << 8 | 1 << 9);
}

fn wait_idle() {
    let start = now_ns();
    while regs().read32(FR) & FR_BUSY != 0 && now_ns() - start < 5_000_000 {
        core::hint::spin_loop();
    }
}

/// Sends a byte when there is room for it.
pub fn try_send(byte: u8) -> bool {
    let r = regs();
    if r.read32(FR) & FR_TX_FULL != 0 {
        return false;
    }
    r.write32(DR, byte as u32);
    true
}

/// Sends everything and waits as long as it takes. For early boot and panics.
pub fn send_all(bytes: &[u8]) {
    for &b in bytes {
        if b == b'\n' {
            send_one(b'\r');
        }
        send_one(b);
    }
}

fn send_one(byte: u8) {
    if BROKEN.load(Ordering::Relaxed) {
        return;
    }
    let start = now_ns();
    while !try_send(byte) {
        delay_ns(1000);
        if now_ns() - start > 20_000_000 {
            // Nothing can stop a transmitter this long. The port does not work, so go on without it.
            BROKEN.store(true, Ordering::Relaxed);
            return;
        }
    }
}

/// Held while a thread sends one line or one piece, so that lines do not mix.
pub static PORT: SleepLock<()> = SleepLock::new(());

/// Sends one byte and lets other threads run while the port is busy.
pub fn send_patiently(byte: u8) {
    while !BROKEN.load(Ordering::Relaxed) && !try_send(byte) {
        // The queue in the port holds 16 bytes and needs 1.4 ms for them.
        crate::sched::sleep_ns(500_000);
    }
}

static RECEIVER: Once<fn(u8)> = Once::new();

/// Passes received bytes to a function, which runs in the interrupt handler.
pub fn start_receiving(receiver: fn(u8)) {
    if !RECEIVER.set(receiver) {
        return;
    }
    irq::register(IRQ, 0, || {
        let r = regs();
        r.write32(ICR, 0x7FF);
        // The limit keeps a broken line from holding the core for ever.
        for _ in 0..64 {
            if r.read32(FR) & FR_RX_EMPTY != 0 {
                break;
            }
            let v = r.read32(DR);
            // Bits 8 to 11 report framing errors, breaks and overruns.
            if v & 0x700 == 0
                && let Some(f) = RECEIVER.get()
            {
                f(v as u8);
            }
        }
    });
    regs().write32(IMSC, INT_RX);
}
