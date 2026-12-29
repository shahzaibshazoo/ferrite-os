//! Random numbers for programs and the kernel.
//!
//! ChaCha20 with fast key erasure: every request first replaces the key, so nobody who reads kernel memory
//! later can compute old output. Entropy from the hardware generator is mixed in with SHA-256.
//! Construction: Bernstein, "Fast-key-erasure random-number generators", 2017.

use crate::arch::read_reg;
use crate::sync::{Sleep, SpinLock, WaitQueue};
use crate::user::calls::Call;
use chacha20::ChaCha20;
use chacha20::cipher::{KeyIvInit, StreamCipher};
use core::sync::atomic::{AtomicBool, Ordering};
use fe_abi::Result;
use sha2::{Digest, Sha256};

static KEY: SpinLock<[u8; 32]> = SpinLock::new([0; 32]);
static SEEDED: AtomicBool = AtomicBool::new(false);
static WAITING: WaitQueue = WaitQueue::new();

/// Output of one step, so that the lock is held only briefly.
const STEP: usize = 512;

/// Mixes data into the state. Bad data does no harm. `good` means that it holds at least 256 bits
/// nobody can guess, after which the output is fit for keys.
pub fn add_entropy(data: &[u8], good: bool) {
    // Compress arbitrarily large input outside the spin lock so interrupts stay enabled.
    let digest = Sha256::digest(data);
    {
        let mut key = KEY.lock();
        let new = Sha256::new()
            .chain_update(*key)
            .chain_update(read_reg!("cntpct_el0").to_le_bytes())
            .chain_update(digest)
            .finalize();
        key.copy_from_slice(&new);
    }
    if good {
        SEEDED.store(true, Ordering::Release);
        WAITING.wake_all();
    }
}

pub fn is_seeded() -> bool {
    SEEDED.load(Ordering::Acquire)
}

/// Fills a buffer. Before the first good seed the output only looks random.
pub fn fill(buf: &mut [u8]) {
    for part in buf.chunks_mut(STEP) {
        part.fill(0);
        let mut key = KEY.lock();
        // Each key is used once, so the nonce can stay the same.
        let mut stream = ChaCha20::new(&(*key).into(), &[0; 12].into());
        key.fill(0);
        stream.apply_keystream(&mut *key);
        drop(key);
        stream.apply_keystream(part);
    }
}

/// Waits until the generator has a seed, which takes less than a second after the start.
pub fn fill_seeded(buf: &mut [u8]) -> Result<()> {
    WAITING.wait_until(Sleep::INTERRUPTIBLE, is_seeded)?;
    fill(buf);
    Ok(())
}

/// GETRANDOM
pub fn system_call(c: &Call) -> Result<usize> {
    WAITING.wait_until(Sleep::INTERRUPTIBLE, is_seeded)?;
    let mut buf = [0; STEP];
    let mut done = 0;
    while done < c.args[1] {
        let n = (c.args[1] - done).min(STEP);
        fill(&mut buf[..n]);
        c.space().write(c.args[0] + done, &buf[..n])?;
        done += n;
    }
    Ok(done)
}
