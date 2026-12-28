//! What arrives at the serial port.

use crate::sync::{Sleep, SpinLock, WaitQueue};
use crate::uart;
use alloc::collections::VecDeque;

const CAPACITY: usize = 4096;

static RECEIVED: SpinLock<VecDeque<u8>> = SpinLock::new(VecDeque::new());
static ARRIVED: WaitQueue = WaitQueue::new();

/// Starts to collect what arrives.
pub fn init() {
    RECEIVED.lock().reserve(CAPACITY);
    uart::start_receiving(|byte| {
        {
            let mut r = RECEIVED.lock();
            if r.len() == CAPACITY {
                return;
            }
            r.push_back(byte);
        }
        ARRIVED.wake_one();
    });
}

/// Waits for input and returns the number of bytes taken.
pub fn receive(buf: &mut [u8]) -> usize {
    ARRIVED
        .wait_for(Sleep::FOREVER, || {
            let mut r = RECEIVED.lock();
            let n = r.len().min(buf.len());
            for (to, from) in buf.iter_mut().zip(r.drain(..n)) {
                *to = from;
            }
            (n > 0).then_some(n)
        })
        .unwrap_or(0)
}
