//! Producer rings (commands and transfers) and the event ring, 4.9.

use crate::trb::{self, TRB_SIZE, Trb};
use fe_hal::{DmaBuf, Env};

/// TRBs of a ring, the last one is the link back to the start.
pub const RING_TRBS: usize = 256;
const RING_BYTES: usize = RING_TRBS * TRB_SIZE;

fn write_trb(mem: &DmaBuf, index: usize, param: u64, status: u32, control: u32) {
    let at = index * TRB_SIZE;
    mem.write::<u64>(at, u64::to_le(param));
    mem.write::<u32>(at + 8, u32::to_le(status));
    mem.write::<u32>(at + 12, u32::to_le(control));
}

fn zero(mem: &DmaBuf) {
    for at in (0..mem.len() / 8 * 8).step_by(8) {
        mem.write::<u64>(at, 0);
    }
}

/// A ring of one segment that the driver fills.
///
/// The memory is twice the size of the ring. The VIA VL805 reads up to four TRBs
/// past the end of a segment although the link TRB sends it back (Linux commit
/// "usb: xhci: Enable the TRB overfetch quirk on VIA VL805", used here only as a
/// fact), so what follows a ring is allocated and zero.
///
/// The next free position is never the link TRB. The VL805 must not be given a
/// dequeue pointer that points at a link TRB (raspberrypi/linux commit be18ca1).
pub struct Ring {
    mem: DmaBuf,
    index: usize,
    cycle: bool,
}

impl Ring {
    pub fn new(env: &'static dyn Env) -> Option<Ring> {
        Some(Ring {
            mem: DmaBuf::new(env, RING_BYTES * 2, RING_BYTES * 2)?,
            index: 0,
            cycle: true,
        })
    }

    /// Empties the ring. Only while the controller does not use it.
    pub fn reset(&mut self) {
        zero(&self.mem);
        self.index = 0;
        self.cycle = true;
    }

    /// Dequeue pointer and cycle state that skip everything queued so far. The
    /// driver keeps its own cycle state because the VL805 writes back a wrong one
    /// after stopping an endpoint.
    pub fn dequeue_value(&self) -> u64 {
        (self.mem.phys() + (self.index * TRB_SIZE) as u64) | self.cycle as u64
    }

    /// Turns a command that is still queued into a No Op command, 6.4.3.1.
    pub fn make_no_op(&mut self, env: &dyn Env, phys: u64) {
        let offset = phys.wrapping_sub(self.mem.phys()) as usize;
        if offset < (RING_TRBS - 1) * TRB_SIZE && offset.is_multiple_of(TRB_SIZE) {
            let cycle = u32::from_le(self.mem.read::<u32>(offset + 12)) & trb::CYCLE;
            let control = trb::kind(trb::NO_OP_COMMAND) | cycle;
            write_trb(&self.mem, offset / TRB_SIZE, 0, 0, control);
            env.dma_wmb();
        }
    }

    /// Queues the TRBs and hands them to the controller in one step: the first one
    /// gets its cycle bit after all others are in memory. `at` receives the address
    /// of every TRB.
    pub fn push(&mut self, env: &dyn Env, trbs: &[Trb], at: &mut [u64]) {
        let first = self.index;
        let mut first_control = 0;
        for (n, t) in trbs.iter().enumerate() {
            let i = self.index;
            if let Some(a) = at.get_mut(n) {
                *a = self.mem.phys() + (i * TRB_SIZE) as u64;
            }
            let mut control = (t.control & !trb::CYCLE) | self.cycle as u32;
            if n == 0 {
                first_control = control;
                control ^= trb::CYCLE;
            }
            write_trb(&self.mem, i, t.param, t.status, control);
            self.index += 1;
            if self.index == RING_TRBS - 1 {
                // The link carries the chain bit when it lies inside a TD, 6.4.4.1.
                let link = trb::kind(trb::LINK)
                    | trb::TOGGLE
                    | (t.control & trb::CHAIN)
                    | self.cycle as u32;
                write_trb(&self.mem, self.index, self.mem.phys(), 0, link);
                self.index = 0;
                self.cycle = !self.cycle;
            }
        }
        if !trbs.is_empty() {
            env.dma_wmb();
            self.mem
                .write::<u32>(first * TRB_SIZE + 12, u32::to_le(first_control));
            env.dma_wmb();
        }
    }
}

/// The ring the controller fills, one segment described by one table entry.
pub struct EventRing {
    mem: DmaBuf,
    index: usize,
    cycle: bool,
}

impl EventRing {
    pub fn new(env: &'static dyn Env) -> Option<EventRing> {
        Some(EventRing {
            mem: DmaBuf::new(env, RING_BYTES, RING_BYTES)?,
            index: 0,
            cycle: true,
        })
    }

    pub fn reset(&mut self) {
        zero(&self.mem);
        self.index = 0;
        self.cycle = true;
    }

    pub fn phys(&self) -> u64 {
        self.mem.phys()
    }

    pub fn dequeue_phys(&self) -> u64 {
        self.mem.phys() + (self.index * TRB_SIZE) as u64
    }

    pub fn next(&mut self, env: &dyn Env) -> Option<Trb> {
        let at = self.index * TRB_SIZE;
        let control = u32::from_le(self.mem.read::<u32>(at + 12));
        if (control & trb::CYCLE != 0) != self.cycle {
            return None;
        }
        // The rest of the event is read after its cycle bit.
        env.dma_rmb();
        let event = Trb {
            param: u64::from_le(self.mem.read::<u64>(at)),
            status: u32::from_le(self.mem.read::<u32>(at + 8)),
            control,
        };
        self.index += 1;
        if self.index == RING_TRBS {
            self.index = 0;
            self.cycle = !self.cycle;
        }
        Some(event)
    }
}
