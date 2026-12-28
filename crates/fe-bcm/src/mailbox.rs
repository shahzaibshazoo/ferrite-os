//! The mailbox to the firmware on the video processor, property channel 8.
//!
//! Sources: raspberrypi/firmware wiki, pages "Mailboxes", "Accessing mailboxes"
//! and "Mailbox property interface". QEMU 11.2 hw/misc/bcm2835_mbox.c and
//! bcm2835_property.c for the behaviour of the emulator.

use core::mem::ManuallyDrop;
use core::sync::atomic::{AtomicBool, Ordering};

use fe_hal::{DmaBuf, Env, Level, Mmio, wait_until};

use crate::Error;

// Register offsets from 0xFE00B880 (firmware wiki, "Mailboxes").
// Mailbox 0 carries answers to the processor, mailbox 1 carries requests away.
const READ: usize = 0x00;
const STATUS: usize = 0x18;
const CONFIG: usize = 0x1C;
const WRITE: usize = 0x20;
const WRITE_STATUS: usize = 0x38;

const FULL: u32 = 1 << 31;
const EMPTY: u32 = 1 << 30;
/// Config register of mailbox 0: interrupt while there is data to read.
/// (FreeBSD bcm2835_mbox.c, QEMU ARM_MC_IHAVEDATAIRQEN.)
const IRQ_ON_DATA: u32 = 1;

const CHANNEL_PROPERTY: u32 = 8;
/// Uncached view of SDRAM as the video processor sees it (BCM2711 ARM
/// Peripherals 1.2.4, device tree "dma-ranges" of the soc node).
pub(crate) const BUS_ALIAS: u32 = 0xC000_0000;
/// Takes an address from the firmware back to a physical address.
pub(crate) const BUS_MASK: u32 = 0x3FFF_FFFF;

const BUFFER_BYTES: usize = 4096;
/// The FIFO holds 8 words. More reads than this in one go means a broken device.
const DRAIN_LIMIT: u32 = 16;

const CODE_OK: u32 = 0x8000_0000;
const CODE_ANSWERED: u32 = 0x8000_0000;

/// Time the firmware gets to answer one request.
pub const TIMEOUT_US: u64 = 1_000_000;
/// Time a thread waits for other callers before it gives up.
const LOCK_TIMEOUT_US: u64 = 4 * TIMEOUT_US;
/// Longest single sleep while waiting for the interrupt. A lost or wrongly
/// wired interrupt then costs a little time instead of the whole timeout.
const IRQ_SLICE_US: u64 = 10_000;

/// One property tag of a request.
pub struct Tag<'a> {
    /// Tag number.
    pub id: u32,
    /// The request on the way in, the answer on the way out. Its length is the
    /// size of the value buffer the firmware may fill.
    pub value: &'a mut [u32],
    /// Length of the answer in bytes, `None` when the firmware did not answer
    /// this tag. It can be larger than `value`, then the answer was cut.
    pub response: Option<u32>,
}

impl<'a> Tag<'a> {
    /// A tag with its value buffer.
    pub fn new(id: u32, value: &'a mut [u32]) -> Tag<'a> {
        Tag {
            id,
            value,
            response: None,
        }
    }

    /// Checks that the firmware answered with at least `bytes` bytes.
    pub fn require(&self, bytes: u32) -> Result<(), Error> {
        match self.response {
            None => Err(Error::Unsupported),
            // QEMU marks tags it does not know as answered with no data.
            Some(0) if bytes > 0 => Err(Error::Unsupported),
            Some(n) if n < bytes => Err(Error::BadResponse),
            Some(_) => Ok(()),
        }
    }
}

/// A request buffer and the state of the transaction that uses it.
struct Slot {
    /// Not dropped automatically: the firmware may still write to it.
    buf: ManuallyDrop<DmaBuf>,
    bus: u32,
    /// A caller owns this slot.
    locked: AtomicBool,
    /// A request was handed to the firmware and the buffer is not ours yet.
    pending: AtomicBool,
    /// The answer for this buffer was read from the FIFO.
    replied: AtomicBool,
}

impl Slot {
    fn new(env: &'static dyn Env) -> Result<Slot, Error> {
        let buf = DmaBuf::new(env, BUFFER_BYTES, 64).ok_or(Error::NoMemory)?;
        let phys = buf.phys();
        let fits = phys
            .checked_add(BUFFER_BYTES as u64)
            .is_some_and(|end| end <= u64::from(BUS_MASK) + 1);
        if !phys.is_multiple_of(16) || !fits || buf.len() < BUFFER_BYTES {
            return Err(Error::NoMemory);
        }
        Ok(Slot {
            buf: ManuallyDrop::new(buf),
            bus: phys as u32 | BUS_ALIAS,
            locked: AtomicBool::new(false),
            pending: AtomicBool::new(false),
            replied: AtomicBool::new(false),
        })
    }

    fn word(&self, offset: usize) -> u32 {
        self.buf.read::<u32>(offset)
    }

    fn set_word(&self, offset: usize, value: u32) {
        self.buf.write::<u32>(offset, value)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // Leak a buffer the firmware may still write to.
        if !self.pending.load(Ordering::Acquire) || self.word(4) & CODE_ANSWERED != 0 {
            // SAFETY: dropped exactly once, here, and not used afterwards.
            unsafe { ManuallyDrop::drop(&mut self.buf) }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// Threads: sleep through [`Env::block_on`].
    Sleep,
    /// Early boot and panics: only spin.
    Spin,
}

/// Holds a slot until dropped.
struct Locked<'a> {
    slot: &'a Slot,
    env: &'static dyn Env,
    how: Wait,
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        self.slot.locked.store(false, Ordering::Release);
        if self.how == Wait::Sleep {
            self.env.notify(key(&self.slot.locked));
        }
    }
}

fn key(flag: &AtomicBool) -> usize {
    core::ptr::from_ref(flag).addr()
}

/// The property mailbox.
///
/// Calls through [`Firmware`](crate::Firmware) on this type sleep while they
/// wait, so they are for threads and never for interrupt handlers or code that
/// holds a spin lock. [`Mailbox::spin`] gives a view that only spins.
pub struct Mailbox<M: Mmio> {
    regs: M,
    env: &'static dyn Env,
    main: Slot,
    spin: Slot,
    interrupt: AtomicBool,
}

impl<M: Mmio> Mailbox<M> {
    /// `regs` starts at physical address 0xFE00B880.
    pub fn new(regs: M, env: &'static dyn Env) -> Result<Mailbox<M>, Error> {
        let mailbox = Mailbox {
            main: Slot::new(env)?,
            spin: Slot::new(env)?,
            regs,
            env,
            interrupt: AtomicBool::new(false),
        };
        mailbox.regs.write32(CONFIG, 0);
        mailbox.drain();
        Ok(mailbox)
    }

    /// The environment the mailbox was made with.
    pub fn env(&self) -> &'static dyn Env {
        self.env
    }

    /// The same mailbox for code that cannot sleep: early boot and the panic
    /// handler. It has a buffer of its own, so it works even while a thread is
    /// in the middle of a request.
    pub fn spin(&self) -> Spin<'_, M> {
        Spin(self)
    }

    /// Call after the handler for GIC interrupt 65 is installed. The handler
    /// must call [`Mailbox::on_interrupt`].
    pub fn enable_interrupt(&self) {
        self.drain();
        self.regs.write32(CONFIG, IRQ_ON_DATA);
        self.interrupt.store(true, Ordering::Release);
    }

    /// Back to polling.
    pub fn disable_interrupt(&self) {
        self.interrupt.store(false, Ordering::Release);
        self.regs.write32(CONFIG, 0);
    }

    /// Interrupt handler. Takes the answers out of the FIFO, which also
    /// lowers the interrupt line, and wakes the waiting thread.
    pub fn on_interrupt(&self) {
        if !self.drain() {
            // A FIFO that never empties would raise the interrupt for ever.
            self.disable_interrupt();
            self.env.log(
                Level::Error,
                format_args!("mailbox: interrupt turned off, the FIFO does not empty"),
            );
        }
        self.env.notify(key(&self.main.replied));
    }

    /// Reads all waiting answers. Returns false when the FIFO stays full of
    /// data. Safe to run on several cores at once: each word is popped once,
    /// and a read of an empty FIFO cannot complete a request because the
    /// buffer is checked as well.
    fn drain(&self) -> bool {
        for _ in 0..DRAIN_LIMIT {
            if self.regs.read32(STATUS) & EMPTY != 0 {
                return true;
            }
            let value = self.regs.read32(READ);
            for slot in [&self.main, &self.spin] {
                if value == slot.bus | CHANNEL_PROPERTY {
                    slot.replied.store(true, Ordering::Release);
                }
            }
        }
        self.regs.read32(STATUS) & EMPTY != 0
    }

    fn wait(
        &self,
        how: Wait,
        wait_key: usize,
        timeout_us: u64,
        done: &mut dyn FnMut() -> bool,
    ) -> bool {
        let start = self.env.now_us();
        match how {
            Wait::Spin => {
                // The count is a second limit in case the clock does not run yet.
                for _ in 0..=timeout_us {
                    if done() {
                        return true;
                    }
                    if self.env.now_us().saturating_sub(start) >= timeout_us {
                        break;
                    }
                    self.env.delay_us(1);
                }
                done()
            }
            Wait::Sleep => loop {
                let waited = self.env.now_us().saturating_sub(start);
                let left = timeout_us.saturating_sub(waited);
                if left == 0 {
                    return done();
                }
                if self.interrupt.load(Ordering::Acquire) {
                    if self
                        .env
                        .block_on(wait_key, left.min(IRQ_SLICE_US), &mut *done)
                    {
                        return true;
                    }
                } else {
                    return wait_until(self.env, left, &mut *done);
                }
            },
        }
    }

    fn lock<'a>(&self, slot: &'a Slot, how: Wait) -> Result<Locked<'a>, Error> {
        let mut got = false;
        let mut take = || {
            if !got {
                got = slot
                    .locked
                    .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok();
            }
            got
        };
        match how {
            // Not tied to the reply interrupt: the holder notifies on release.
            Wait::Sleep => self
                .env
                .block_on(key(&slot.locked), LOCK_TIMEOUT_US, &mut take),
            Wait::Spin => self.wait(how, key(&slot.locked), TIMEOUT_US, &mut take),
        };
        // `got` and not the result of the wait: a slot that was taken must be
        // released whatever the wait reports.
        if got {
            Ok(Locked {
                slot,
                env: self.env,
                how,
            })
        } else {
            Err(Error::Busy)
        }
    }

    /// Waits until the firmware is done with the buffer. With `late` set, a
    /// written answer code is enough, the FIFO word may have been lost.
    fn wait_answer(&self, slot: &Slot, how: Wait, late: bool) -> bool {
        let wait_key = key(&self.main.replied);
        self.wait(how, wait_key, TIMEOUT_US, &mut || {
            self.drain();
            let replied = slot.replied.load(Ordering::Acquire);
            if !replied && !late {
                return false;
            }
            self.env.dma_rmb();
            slot.word(4) & CODE_ANSWERED != 0
        })
    }

    fn transact(&self, slot: &Slot, how: Wait, tags: &mut [Tag<'_>]) -> Result<(), Error> {
        // Size of the whole message: header, tags, end tag, padded to 16.
        let mut total = 12usize;
        for tag in tags.iter() {
            total = tag
                .value
                .len()
                .checked_mul(4)
                .and_then(|n| n.checked_add(12))
                .and_then(|n| total.checked_add(n))
                .filter(|&n| n <= BUFFER_BYTES)
                .ok_or(Error::NoMemory)?;
        }
        let total = total.next_multiple_of(16);
        if total > BUFFER_BYTES {
            return Err(Error::NoMemory);
        }
        let _lock = self.lock(slot, how)?;

        // An earlier request timed out: the firmware may still write to the
        // buffer, so it must not be touched before the answer is there.
        if slot.pending.load(Ordering::Acquire) {
            if !self.wait_answer(slot, how, true) {
                return Err(Error::Timeout);
            }
            slot.pending.store(false, Ordering::Release);
        }
        let mut room = || self.regs.read32(WRITE_STATUS) & FULL == 0;
        if !self.wait(how, key(&self.main.replied), TIMEOUT_US, &mut room) {
            return Err(Error::Timeout);
        }
        self.drain();

        for offset in (0..total).step_by(4) {
            slot.set_word(offset, 0);
        }
        slot.set_word(0, total as u32);
        let mut offset = 8;
        for tag in tags.iter_mut() {
            tag.response = None;
            slot.set_word(offset, tag.id);
            slot.set_word(offset + 4, (tag.value.len() * 4) as u32);
            for (i, &v) in tag.value.iter().enumerate() {
                slot.set_word(offset + 12 + i * 4, v);
            }
            offset += 12 + tag.value.len() * 4;
        }

        slot.replied.store(false, Ordering::Release);
        slot.pending.store(true, Ordering::Release);
        self.env.dma_wmb();
        self.regs.write32(WRITE, slot.bus | CHANNEL_PROPERTY);

        if !self.wait_answer(slot, how, false) {
            if slot.replied.load(Ordering::Acquire) {
                // Answered without touching the buffer. The buffer is ours again.
                slot.pending.store(false, Ordering::Release);
                return Err(Error::BadResponse);
            }
            return Err(Error::Timeout);
        }
        slot.pending.store(false, Ordering::Release);
        self.env.dma_rmb();

        let code = slot.word(4);
        if code != CODE_OK {
            return Err(Error::Rejected(code));
        }
        // Walk with our own sizes, never with sizes from the answer.
        let mut offset = 8;
        for tag in tags.iter_mut() {
            if slot.word(offset) != tag.id {
                return Err(Error::BadResponse);
            }
            let status = slot.word(offset + 8);
            if status & CODE_ANSWERED != 0 {
                tag.response = Some(status & !CODE_ANSWERED);
            }
            // Copied even without the answer bit: the firmware leaves it
            // clear for some GPIO tags that did work.
            for (i, v) in tag.value.iter_mut().enumerate() {
                *v = slot.word(offset + 12 + i * 4);
            }
            offset += 12 + tag.value.len() * 4;
        }
        Ok(())
    }

    /// Sends the tags in one message and waits for the answer, sleeping.
    pub(crate) fn call(&self, tags: &mut [Tag<'_>]) -> Result<(), Error> {
        self.transact(&self.main, Wait::Sleep, tags)
    }
}

impl<M: Mmio> Drop for Mailbox<M> {
    fn drop(&mut self) {
        self.disable_interrupt();
    }
}

/// View of a [`Mailbox`] that never sleeps and takes no lock that a sleeping
/// thread could hold. For early boot and panics.
pub struct Spin<'a, M: Mmio>(&'a Mailbox<M>);

impl<M: Mmio> Spin<'_, M> {
    pub(crate) fn call(&self, tags: &mut [Tag<'_>]) -> Result<(), Error> {
        self.0.transact(&self.0.spin, Wait::Spin, tags)
    }

    pub(crate) fn env(&self) -> &'static dyn Env {
        self.0.env
    }
}
