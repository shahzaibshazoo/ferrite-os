//! Kernel log.
//!
//! The text lives in two banks at a fixed physical address. Each start uses the other bank, so the
//! log of the previous run can still be read after a crash, as long as the board kept its power.

#[macro_export]
macro_rules! error { ($($t:tt)*) => { $crate::log::write($crate::log::Level::Error, format_args!($($t)*)) } }
#[macro_export]
macro_rules! warn { ($($t:tt)*) => { $crate::log::write($crate::log::Level::Warn, format_args!($($t)*)) } }
#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::log::write($crate::log::Level::Info, format_args!($($t)*)) } }
#[macro_export]
macro_rules! debug { ($($t:tt)*) => { $crate::log::write($crate::log::Level::Debug, format_args!($($t)*)) } }

use crate::arch::clean_dcache;
use crate::mm::{LOG_REGION, phys_to_virt};
use crate::sync::{SpinLock, WaitQueue};
use crate::time::now_ns;
use crate::{sched, uart};
use alloc::vec::Vec;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use fe_hal::Level;

const MAGIC: u64 = 0x4652_4C4F_4731_0A0D;
const BANK: usize = (LOG_REGION.end - LOG_REGION.start) as usize / 2;
const HEADER: usize = 64;
const SIZE: usize = BANK - HEADER;

#[repr(C)]
struct Header {
    magic: u64,
    /// Number of this start. The bank with the higher number is the newer one.
    boot: u64,
    /// Bytes written since the start.
    written: u64,
    /// All three values combined, to recognise random memory.
    check: u64,
}

fn check(magic: u64, boot: u64, written: u64) -> u64 {
    !(magic ^ boot.rotate_left(21) ^ written.rotate_left(42))
}

fn bank_address(bank: usize) -> usize {
    phys_to_virt(LOG_REGION.start) + bank * BANK
}

fn header(bank: usize) -> Option<Header> {
    // SAFETY: the region is reserved for the log and always mapped.
    let h = unsafe { (bank_address(bank) as *const Header).read_volatile() };
    (h.magic == MAGIC && h.check == check(h.magic, h.boot, h.written)).then_some(h)
}

struct Log {
    bank: usize,
    boot: u64,
    written: u64,
}

static LOG: SpinLock<Log> = SpinLock::new(Log {
    bank: 0,
    boot: 0,
    written: 0,
});
/// Messages go to the serial port at once until the console thread runs.
static DIRECT: AtomicBool = AtomicBool::new(true);
static CHANGED: WaitQueue = WaitQueue::new();

pub fn init() {
    let old = [header(0), header(1)].map(|h| h.map(|h| h.boot));
    let mut l = LOG.lock();
    // Keep the newer of the two and write into the other.
    l.bank = if old[0] > old[1] { 1 } else { 0 };
    l.boot = old[0].max(old[1]).unwrap_or(0) + 1;
    l.written = 0;
    l.save_header();
}

impl Log {
    fn save_header(&self) {
        let h = Header {
            magic: MAGIC,
            boot: self.boot,
            written: self.written,
            check: check(MAGIC, self.boot, self.written),
        };
        let at = bank_address(self.bank);
        // SAFETY: the region is reserved for the log.
        unsafe { (at as *mut Header).write_volatile(h) };
        clean_dcache(at, HEADER);
    }

    fn text(&self) -> *mut u8 {
        (bank_address(self.bank) + HEADER) as *mut u8
    }
}

impl Write for Log {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            // SAFETY: the offset is below SIZE.
            unsafe { *self.text().add(self.written as usize % SIZE) = b };
            self.written += 1;
        }
        Ok(())
    }
}

/// Copies text from a position on. Older text than the bank holds is skipped. Returns the position
/// of the first byte copied and the number of bytes.
fn copy_from(l: &Log, from: u64, buf: &mut [u8]) -> (u64, usize) {
    let start = from
        .max(l.written.saturating_sub(SIZE as u64))
        .min(l.written);
    let n = ((l.written - start) as usize).min(buf.len());
    for (i, b) in buf[..n].iter_mut().enumerate() {
        // SAFETY: the offset is below SIZE.
        *b = unsafe { *l.text().add((start as usize + i) % SIZE) };
    }
    (start, n)
}

pub fn write(level: Level, args: fmt::Arguments<'_>) {
    let now = now_ns() / 1000;
    {
        let mut l = LOG.lock();
        let start = l.written;
        let word = match level {
            Level::Error => "error: ",
            Level::Warn => "warn: ",
            Level::Info => "",
            Level::Debug => "debug: ",
        };
        let _ = write!(l, "[{:5}.{:06}] {word}", now / 1_000_000, now % 1_000_000);
        let _ = l.write_fmt(args);
        let _ = l.write_str("\n");
        let first = start as usize % SIZE;
        let len = (l.written - start) as usize;
        clean_dcache(l.text() as usize + first, len.min(SIZE - first));
        if first + len > SIZE {
            clean_dcache(l.text() as usize, (first + len - SIZE).min(SIZE));
        }
        l.save_header();
        if DIRECT.load(Ordering::Relaxed) {
            send_direct(&l, start, false);
        }
    }
    CHANGED.wake_all();
}

fn send_direct(l: &Log, mut from: u64, panic: bool) {
    let mut buf = [0u8; 128];
    loop {
        let (at, n) = copy_from(l, from, &mut buf);
        if n == 0 {
            break;
        }
        uart::send_all(&buf[..n]);
        crate::dev::screen::console_write(&buf[..n], panic);
        from = at + n as u64;
    }
}

/// Text from a position on, for programs. Returns the bytes and the position after them.
pub fn read(from: u64, buf: &mut [u8]) -> (usize, u64) {
    let (at, n) = copy_from(&LOG.lock(), from, buf);
    (n, at + n as u64)
}

/// Position of the oldest text that is still there.
pub fn start() -> u64 {
    LOG.lock().written.saturating_sub(SIZE as u64)
}

pub fn end() -> u64 {
    LOG.lock().written
}

/// Woken after every message.
pub fn queue() -> &'static WaitQueue {
    &CHANGED
}

/// Log of the run before this one, if it can still be read.
pub fn previous() -> Option<Vec<u8>> {
    let l = LOG.lock();
    let other = 1 - l.bank;
    let h = header(other).filter(|h| h.boot + 1 == l.boot)?;
    let old = Log {
        bank: other,
        boot: h.boot,
        written: h.written,
    };
    let mut text = alloc::vec![0; SIZE.min(h.written as usize)];
    let (_, n) = copy_from(&old, 0, &mut text);
    text.truncate(n);
    // Memory that lost its power may have flipped bits.
    text.iter_mut()
        .filter(|b| !b.is_ascii() || (**b < 32 && **b != b'\n'))
        .for_each(|b| *b = b'?');
    Some(text)
}

/// What the console thread has sent so far.
static SENT: AtomicU64 = AtomicU64::new(0);

/// Sends the log to the serial port from a thread of its own, because the port is slow.
pub fn start_console_thread() {
    let started = sched::spawn("[console]", sched::Class::Fair, || {
        let mut at = {
            let l = LOG.lock();
            SENT.store(l.written, Ordering::Relaxed);
            DIRECT.store(false, Ordering::Release);
            l.written
        };
        let mut buf = [0u8; 256];
        loop {
            let _ = CHANGED.wait_until(crate::sync::Sleep::FOREVER, || end() > at);
            // Only whole lines, so that nothing gets between the parts of one.
            let _port = uart::PORT.lock();
            loop {
                let (n, next) = read(at, &mut buf);
                if n > 0 {
                    crate::dev::screen::console_write(&buf[..n], false);
                }
                for &b in &buf[..n] {
                    if b == b'\n' {
                        uart::send_patiently(b'\r');
                    }
                    uart::send_patiently(b);
                }
                at = next;
                if n == 0 || buf[n - 1] == b'\n' {
                    break;
                }
            }
            SENT.store(at, Ordering::Relaxed);
        }
    });
    if started.is_err() {
        warn!("log: no console thread");
    }
}

/// Writes a message without any lock. Only for a core that panics after the others have stopped.
pub fn write_panic(args: fmt::Arguments<'_>) {
    // SAFETY: the other cores are stopped, and this core does not return to code that holds the lock.
    let l = unsafe { &mut *LOG.data_ptr() };
    let start = l.written;
    let _ = l.write_fmt(args);
    l.save_header();
    clean_dcache(l.text() as usize, SIZE);
    send_direct(l, start, true);
}

/// Sends what the console thread has not sent yet.
pub fn flush_tail() {
    if DIRECT.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: as in `write_panic`.
    let l = unsafe { &*LOG.data_ptr() };
    send_direct(l, SENT.load(Ordering::Relaxed), true);
}
