//! The event side: interrupts, the event ring and death of the controller.

use crate::regs::*;
use crate::trb::{self, Trb, code};
use crate::{State, Xhci};
use fe_hal::{Level, Mmio, RawMutex};

impl<M: Mmio, L: RawMutex + Send + Sync> Xhci<M, L> {
    /// Handles the interrupt line of the controller. Returns false when the
    /// controller did not ask for it, for lines that are shared.
    ///
    /// Short, never sleeps, never allocates. The line is level triggered, it is
    /// no longer asserted when this returns.
    pub fn handle_interrupt(&self) -> bool {
        self.service(true)
    }

    /// Takes in what the controller reported. Waiting threads call this too, so a
    /// lost interrupt only costs time.
    pub(crate) fn service(&self, from_interrupt: bool) -> bool {
        let op = self.hw.op;
        let rt = self.hw.runtime;
        let mut st = self.state.lock();
        if st.dead {
            return false;
        }
        let sts = self.regs.read32(op + USBSTS);
        let ours;
        if sts == u32::MAX || sts & (STS_HSE | STS_HCE | STS_HCH) != 0 {
            st.log_death = Some(sts);
            self.mark_dead(&mut st);
            ours = true;
        } else {
            let iman = self.regs.read32(rt + IMAN);
            ours = sts & STS_EINT != 0 || iman & IMAN_IP != 0;
            if from_interrupt && !ours {
                return false;
            }
            // Acknowledge first: the status bit, then the interrupter, 4.17.5.
            if sts & (STS_EINT | STS_PCD) != 0 {
                self.regs.write32(op + USBSTS, sts & (STS_EINT | STS_PCD));
            }
            if iman & IMAN_IP != 0 {
                self.regs.write32(rt + IMAN, IMAN_IP | IMAN_IE);
            }
            let mut handled = 0;
            // Bounded, a controller that reports without end cannot hold us here.
            while handled < 2 * crate::ring::RING_TRBS {
                let Some(event) = st.events.next(self.env) else {
                    break;
                };
                self.event(&mut st, event);
                handled += 1;
            }
            if handled > 0 || ours {
                // Also clears Event Handler Busy, without which no interrupt follows.
                let at = st.events.dequeue_phys();
                self.regs.write64(rt + ERDP, at | ERDP_EHB);
                // Read back, so the writes have arrived before the handler returns.
                self.regs.read32(rt + IMAN);
            }
        }
        self.unlock_and_notify(st);
        ours
    }

    fn event(&self, st: &mut State, e: Trb) {
        match e.kind() {
            trb::TRANSFER_EVENT => self.transfer_event(st, e),
            trb::COMMAND_COMPLETION => {
                if st.cmd.pending == Some(e.param & !0xF) {
                    st.cmd.pending = None;
                    st.cmd.result = Some(((e.status >> 24) as u16, (e.control >> 24) as u8));
                    st.wake_done = true;
                }
            }
            trb::PORT_STATUS_CHANGE => {
                let port = (e.param >> 24) as u8;
                if let Some(p) = port
                    .checked_sub(1)
                    .and_then(|i| st.ports.get_mut(i as usize))
                {
                    p.changed = true;
                    st.event_count += 1;
                    st.wake_event = true;
                }
            }
            trb::HOST_CONTROLLER_EVENT if (e.status >> 24) as u16 == code::EVENT_RING_FULL => {
                st.log_overflow = true;
            }
            _ => {}
        }
    }

    /// Wakes the waiting threads after the lock is gone, so the kernel may call
    /// their conditions from inside `notify` without a deadlock.
    pub(crate) fn unlock_and_notify(&self, mut st: fe_hal::MutexGuard<'_, L, State>) {
        let done = core::mem::take(&mut st.wake_done);
        let event = core::mem::take(&mut st.wake_event);
        let death = st.log_death.take();
        let overflow = core::mem::take(&mut st.log_overflow);
        drop(st);
        if done {
            self.env.notify(self.done_key());
        }
        if event {
            self.env.notify(self.event_key());
        }
        if let Some(sts) = death {
            self.env.log(
                Level::Error,
                format_args!("xhci: controller died, status {sts:#x}"),
            );
        }
        if overflow {
            self.env
                .log(Level::Warn, format_args!("xhci: event ring overflowed"));
        }
    }

    /// Stops the controller for good and ends everything that waits. Only writes
    /// registers, so it may run in the interrupt handler.
    pub(crate) fn mark_dead(&self, st: &mut State) {
        if st.dead {
            return;
        }
        st.dead = true;
        // Interrupt off and acknowledged, the line must not stay asserted.
        self.regs.write32(self.hw.runtime + IMAN, IMAN_IP);
        self.regs.write32(self.hw.op + USBCMD, 0);
        for slot in st.slots.iter_mut().flatten() {
            for ep in slot.eps.iter_mut().flatten() {
                if let Some(td) = ep.td.as_mut() {
                    td.done.get_or_insert((code::DEAD, 0));
                }
                if let Some(poll) = ep.poll.as_mut() {
                    poll.error.get_or_insert(code::DEAD);
                }
            }
        }
        st.cmd.pending = None;
        st.cmd.result = Some((code::DEAD, 0));
        for p in st.ports.iter_mut() {
            p.changed = true;
        }
        st.event_count += 1;
        st.wake_done = true;
        st.wake_event = true;
    }
}
