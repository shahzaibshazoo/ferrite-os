//! Serial port on the header pins 8 and 10, a PL011. 115200 baud, 8 data bits, no parity.
//! Register names from the ARM PrimeCell UART (PL011) reference manual.

use crate::board::{self, GpioPullMode};
use crate::mm::phys_to_virt;
use crate::sync::{Once, SleepLock, SpinLock};
use crate::time::{delay_ns, now_ns};
use crate::{irq, mm};
use core::sync::atomic::{AtomicBool, Ordering};
use fe_hal::{Mmio, RawMmio};

const BAUD: u64 = 115_200;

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
/// Leaf lock serialising the TX FIFO full check and data write across cores.
/// Never calls back into any other kernel subsystem.
static TX: SpinLock<()> = SpinLock::new(());

fn regs() -> RawMmio {
    // SAFETY: mapped as device memory.
    unsafe { RawMmio::new(phys_to_virt(board::current().uart0_phys)) }
}

pub fn init() {
    const { assert!(mm::PAGE_SIZE == 4096) };
    let desc = board::current();
    // SAFETY: mapped as device memory.
    let gpio = unsafe { RawMmio::new(phys_to_virt(desc.gpio_phys)) };
    // Pins 14 and 15 to function 0, the serial port. Pins 32 and 33 would connect it to the Bluetooth chip.
    gpio.modify32(0x04, 0o77 << 12, 0o44 << 12);
    gpio.modify32(0x0C, 0o77 << 6, 0);
    // Pull up the receive pin, so that an open pin does not look like input.
    match desc.gpio_pull_mode {
        GpioPullMode::Bcm2711 => {
            gpio.modify32(0xE4, 0xF << 28, 0x4 << 28);
        }
        GpioPullMode::Bcm2835 => {
            gpio.write32(0x94, 2); // Pull-up
            delay_ns(5_000);
            gpio.write32(0x98, 1 << 15);
            delay_ns(5_000);
            gpio.write32(0x94, 0);
            gpio.write32(0x98, 0);
        }
    }
    let r = regs();
    r.write32(CR, 0);
    wait_idle();
    r.write32(LCRH, 0);
    r.write32(ICR, 0x7FF);
    r.write32(IMSC, 0);
    // Compute PL011 divisor in 1/64ths: clock / (16 * BAUD) = (clock * 4) / BAUD.
    let div64 = (u64::from(desc.uart0_clock_hz) * 4 + BAUD / 2) / BAUD;
    r.write32(IBRD, (div64 >> 6) as u32);
    r.write32(FBRD, (div64 & 0x3F) as u32);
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

fn try_send_unlocked<M: Mmio>(r: &M, byte: u8) -> bool {
    if r.read32(FR) & FR_TX_FULL != 0 {
        return false;
    }
    r.write32(DR, byte as u32);
    crate::arch::dsb_st();
    true
}

fn try_send_mmio<M: Mmio>(r: &M, byte: u8, readback: bool) -> bool {
    let _tx = TX.lock();
    if !try_send_unlocked(r, byte) {
        return false;
    }
    if readback {
        // Under Device-nGnRE (early write acknowledgement), a same-peripheral read forces the
        // posted DR write to reach the PL011 before releasing TX to another core.
        let _ = r.read32(FR);
    }
    true
}

/// Sends a byte when there is room for it.
pub fn try_send(byte: u8) -> bool {
    try_send_mmio(&regs(), byte, true)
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
    let panicking = crate::panic::is_current_cpu_panicking();
    let start = now_ns();
    loop {
        let sent = if panicking {
            // Other cores are stopped in panic; do not take spin locks on the panic path.
            try_send_unlocked(&regs(), byte)
        } else {
            try_send(byte)
        };
        if sent {
            return;
        }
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
    irq::register(board::current().uart0_irq, 0, || {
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

/// Selftest modeling a 16-byte PL011 TX FIFO across 4 cores to verify concurrent `try_send`
/// never races on FR_TX_FULL and drops characters.
pub(crate) fn selftest_tx_lock() {
    use alloc::sync::Arc;
    use core::sync::atomic::AtomicUsize;

    struct MockPl011 {
        level: AtomicUsize,
        accepted: AtomicUsize,
        drops: AtomicUsize,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
        probes: AtomicUsize,
    }

    impl Mmio for MockPl011 {
        fn read32(&self, offset: usize) -> u32 {
            if offset == FR {
                let full = self.level.load(Ordering::Acquire) >= 16;
                if !full {
                    let active = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
                    self.max_in_flight.fetch_max(active, Ordering::Relaxed);
                    // Hold a brief bus-latency window on early writes so two unlocked cores overlap.
                    if self.probes.fetch_add(1, Ordering::Relaxed) < 25 {
                        let until = now_ns() + 120_000;
                        while now_ns() < until && self.in_flight.load(Ordering::Acquire) < 2 {
                            core::hint::spin_loop();
                        }
                    }
                }
                if full { FR_TX_FULL } else { 0 }
            } else {
                0
            }
        }

        fn write32(&self, offset: usize, _value: u32) {
            if offset != DR {
                return;
            }
            let mut cur = self.level.load(Ordering::Acquire);
            loop {
                if cur >= 16 {
                    self.drops.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                match self.level.compare_exchange_weak(
                    cur,
                    cur + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        self.accepted.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                    Err(actual) => cur = actual,
                }
            }
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
        }
    }

    let mock = Arc::new(MockPl011 {
        level: AtomicUsize::new(15),
        accepted: AtomicUsize::new(0),
        drops: AtomicUsize::new(0),
        in_flight: AtomicUsize::new(0),
        max_in_flight: AtomicUsize::new(0),
        probes: AtomicUsize::new(0),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let remaining = Arc::new(AtomicUsize::new(4));

    let m_drain = mock.clone();
    let s_drain = stop.clone();
    let drainer = crate::sched::spawn("[uart-drain]", crate::sched::Class::Fair, move || {
        while !s_drain.load(Ordering::Acquire) {
            let cur = m_drain.level.load(Ordering::Acquire);
            if cur >= 16 {
                let _ = m_drain.level.compare_exchange(
                    cur,
                    cur - 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            } else {
                core::hint::spin_loop();
            }
        }
    })
    .expect("spawn uart-drain");

    let mut writers = alloc::vec::Vec::new();
    for id in 0..4u8 {
        let m = mock.clone();
        let rem = remaining.clone();
        writers.push(
            crate::sched::spawn("[uart-tx]", crate::sched::Class::Fair, move || {
                let mut sent = 0usize;
                while sent < 500 {
                    if try_send_mmio(&*m, b'A' + id, false) {
                        sent += 1;
                    } else {
                        core::hint::spin_loop();
                    }
                }
                rem.fetch_sub(1, Ordering::Release);
            })
            .expect("spawn uart-tx"),
        );
    }

    let deadline = now_ns() + 10_000_000_000;
    while remaining.load(Ordering::Acquire) != 0 && now_ns() < deadline {
        crate::sched::sleep_ns(1_000_000);
    }
    stop.store(true, Ordering::Release);
    let join_deadline = now_ns() + 5_000_000_000;
    while !drainer.is_dead() && now_ns() < join_deadline {
        crate::sched::sleep_ns(1_000_000);
    }
    assert!(
        drainer.is_dead(),
        "uart-drain thread did not exit before deadline"
    );
    for w in writers {
        while !w.is_dead() && now_ns() < join_deadline {
            crate::sched::sleep_ns(1_000_000);
        }
        assert!(
            w.is_dead(),
            "uart-tx writer thread did not exit before deadline"
        );
    }

    assert_eq!(remaining.load(Ordering::Acquire), 0, "writers timed out");
    let drops = mock.drops.load(Ordering::Relaxed);
    let accepted = mock.accepted.load(Ordering::Relaxed);
    let max_active = mock.max_in_flight.load(Ordering::Relaxed);
    assert_eq!(
        max_active, 1,
        "concurrent FR+DR access observed ({max_active} writers in flight)"
    );
    assert_eq!(
        drops, 0,
        "lost {drops} characters due to concurrent TX FIFO overflow ({accepted} accepted)"
    );
    assert_eq!(accepted, 2000);

    // Verify Device-nGnRE readback issues FR -> DR -> FR on send and only FR when full.
    struct RecordingPl011 {
        full: bool,
        ops: SpinLock<alloc::vec::Vec<(bool, usize, u32)>>,
    }
    impl Mmio for RecordingPl011 {
        fn read32(&self, offset: usize) -> u32 {
            self.ops.lock().push((false, offset, 0));
            if offset == FR && self.full {
                FR_TX_FULL
            } else {
                0
            }
        }
        fn write32(&self, offset: usize, value: u32) {
            self.ops.lock().push((true, offset, value));
        }
    }
    let ready = RecordingPl011 {
        full: false,
        ops: SpinLock::new(alloc::vec::Vec::new()),
    };
    assert!(try_send_mmio(&ready, b'Z', true));
    assert_eq!(
        *ready.ops.lock(),
        alloc::vec![(false, FR, 0), (true, DR, b'Z' as u32), (false, FR, 0)]
    );
    let full = RecordingPl011 {
        full: true,
        ops: SpinLock::new(alloc::vec::Vec::new()),
    };
    assert!(!try_send_mmio(&full, b'Z', true));
    assert_eq!(*full.ops.lock(), alloc::vec![(false, FR, 0)]);

    crate::panic::selftest_panic_owner();
}
