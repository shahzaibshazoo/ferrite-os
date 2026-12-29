//! The command ring, 4.6. One command at a time.

use crate::regs::*;
use crate::trb::{Trb, code};
use crate::{CMD_TIMEOUT_US, State, Xhci};
use fe_hal::{Level, Mmio, RawMutex, wait_until};
use fe_usb::host::{UsbError, UsbResult};

impl<M: Mmio, L: RawMutex + Send + Sync> Xhci<M, L> {
    /// Waits until `check` returns something. It runs under the state lock, again
    /// after every notification and after every look at the event ring.
    pub(crate) fn wait_for<T>(
        &self,
        timeout_us: u64,
        mut check: impl FnMut(&mut State) -> Option<T>,
    ) -> Option<T> {
        let start = self.env.now_us();
        let mut out = None;
        loop {
            let waited = self.env.now_us().saturating_sub(start);
            let slice = timeout_us.saturating_sub(waited).min(crate::LOOK_EVERY_US);
            self.env.block_on(self.done_key(), slice, &mut || {
                if out.is_none() {
                    out = check(&mut self.state.lock());
                }
                out.is_some()
            });
            if out.is_some() {
                return out;
            }
            // Maybe the interrupt got lost.
            self.service(false);
            out = check(&mut self.state.lock());
            if out.is_some() || self.env.now_us().saturating_sub(start) >= timeout_us {
                return out;
            }
        }
    }

    pub(crate) fn lock_commands(&self) -> UsbResult<()> {
        self.wait_for(4 * CMD_TIMEOUT_US, |st| {
            if st.cmd.busy {
                return None;
            }
            st.cmd.busy = true;
            Some(())
        })
        .ok_or(UsbError::Timeout)
    }

    pub(crate) fn unlock_commands(&self) {
        let mut st = self.state.lock();
        st.cmd.busy = false;
        st.wake_done = true;
        self.unlock_and_notify(st);
    }

    /// Runs one command and returns its completion code and slot.
    pub(crate) fn command(&self, param: u64, control: u32) -> UsbResult<(u16, u8)> {
        self.lock_commands()?;
        let result = self.command_locked(param, control);
        self.unlock_commands();
        result
    }

    /// As `command`, and anything but success is an error.
    pub(crate) fn command_ok(&self, param: u64, control: u32) -> UsbResult<u8> {
        match self.command(param, control)? {
            (code::SUCCESS, slot) => Ok(slot),
            (c, _) => Err(match c {
                code::RESOURCE | code::BANDWIDTH | code::NO_SLOTS => UsbError::NoResources,
                code::PARAMETER | code::TRB_ERROR => UsbError::Invalid,
                _ => UsbError::Io,
            }),
        }
    }

    fn command_locked(&self, param: u64, control: u32) -> UsbResult<(u16, u8)> {
        {
            let mut st = self.state.lock();
            if st.dead {
                return Err(UsbError::Gone);
            }
            let mut at = [0];
            st.commands.push(
                self.env,
                &[Trb {
                    param,
                    status: 0,
                    control,
                }],
                &mut at,
            );
            st.cmd.pending = Some(at[0]);
            st.cmd.result = None;
            self.regs.write32(self.hw.doorbells, 0);
        }
        match self.wait_for(CMD_TIMEOUT_US, |st| st.cmd.result.take()) {
            Some((code::DEAD, _)) => Err(UsbError::Gone),
            Some(r) => Ok(r),
            None => {
                self.env.log(
                    Level::Warn,
                    format_args!("xhci: command {} hangs", (control >> 10) & 0x3F),
                );
                self.abort_command();
                Err(UsbError::Timeout)
            }
        }
    }

    /// Command abort, 4.6.1.2. A controller that cannot even do that is dead.
    fn abort_command(&self) {
        let op = self.hw.op;
        {
            let st = self.state.lock();
            if st.dead {
                return;
            }
            // Command Ring Running is set from the doorbell until a stop. While it
            // is set the pointer bits of this write are ignored. QEMU acts on the
            // abort when the upper half is written.
            if self.regs.read32(op + CRCR) & CRCR_CRR != 0 {
                let base = st.commands.dequeue_value();
                // Keep the 64-byte-aligned ring pointer and cycle bit alongside CRCR_CA
                // so a concurrent CRR clear cannot zero the CRCR low bits.
                let low = ((base as u32) & !0x3E) | CRCR_CA;
                self.regs.write32(op + CRCR, low);
                self.regs.write32(op + CRCR + 4, (base >> 32) as u32);
            }
        }
        let stopped = wait_until(self.env, CMD_TIMEOUT_US, || {
            self.regs.read32(op + CRCR) & CRCR_CRR == 0
        });
        self.service(false);
        let mut st = self.state.lock();
        if !stopped {
            st.log_death = Some(self.regs.read32(op + USBSTS));
            self.mark_dead(&mut st);
        } else if let Some(at) = st.cmd.pending.take() {
            // The controller goes on where it stopped. If that is still at this
            // command, it must do nothing.
            st.commands.make_no_op(self.env, at);
            st.cmd.result = None;
        }
        self.unlock_and_notify(st);
    }

    /// Makes sure that a dead controller no longer touches memory. False when
    /// that cannot be done, the memory must then never be used again.
    pub(crate) fn quiesce(&self) -> bool {
        let halted = wait_until(self.env, 100_000, || {
            let (dead, restarting) = {
                let st = self.state.lock();
                (st.dead, st.restarting)
            };
            if !dead {
                // Restarted, and a restart begins with a reset.
                return true;
            }
            let sts = self.regs.read32(self.hw.op + USBSTS);
            !restarting && sts != u32::MAX && sts & STS_HCH != 0
        });
        if halted {
            return true;
        }
        // Not while somebody else is resetting it.
        let restarting = self.state.lock().restarting;
        !restarting && crate::init::reset(self.env, &self.regs, &self.hw).is_ok()
    }
}
