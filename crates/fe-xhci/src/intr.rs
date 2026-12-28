//! Interrupt IN endpoints that are kept filled.

use crate::transfer::{Claim, index_of};
use crate::trb::{self, Trb, code};
use crate::{CMD_TIMEOUT_US, Endpoint, Xhci};
use alloc::boxed::Box;
use alloc::vec;
use fe_hal::{DmaBuf, Mmio, RawMutex};
use fe_usb::host::{DeviceId, UsbError, UsbResult};

/// TDs waiting on the ring.
const IN_FLIGHT: usize = 8;
/// Reports kept until somebody reads them.
const QUEUE: usize = 16;
const MAX_REPORT: usize = 4096;

/// Everything is allocated when polling starts, the interrupt handler only copies.
pub(crate) struct Poll {
    buf: DmaBuf,
    stride: usize,
    /// Most bytes handed to the reader.
    len: usize,
    /// Bytes each TD asks for.
    xfer: u32,
    /// Address of the TRB that fills each buffer.
    at: [u64; IN_FLIGHT],
    queue: Box<[u8]>,
    lens: [u16; QUEUE],
    head: usize,
    count: usize,
    pub error: Option<u16>,
}

impl Poll {
    fn trb(&self, buffer: usize) -> Trb {
        Trb {
            param: self.buf.phys() + (buffer * self.stride) as u64,
            status: self.xfer,
            control: trb::kind(trb::NORMAL) | trb::IOC | trb::ISP,
        }
    }
}

impl<M: Mmio, L: RawMutex + Send + Sync> Xhci<M, L> {
    pub(crate) fn start_polling(
        &self,
        dev: DeviceId,
        address: u8,
        report_len: usize,
    ) -> UsbResult<()> {
        let dci = index_of(address).ok_or(UsbError::Invalid)?;
        if address & 0x80 == 0 || report_len == 0 || report_len > MAX_REPORT {
            return Err(UsbError::Invalid);
        }
        let c = self.claim(dev, dci, CMD_TIMEOUT_US)?;
        let result = self.start_claimed(&c, report_len);
        self.unclaim(&c);
        result
    }

    fn start_claimed(&self, c: &Claim, report_len: usize) -> UsbResult<()> {
        let (packet, polling) = {
            let mut st = self.state.lock();
            let slot = st.slot(c.slot).ok_or(UsbError::Gone)?;
            let ep = slot.eps[c.dci as usize - 1]
                .as_ref()
                .ok_or(UsbError::Gone)?;
            // Interrupt IN only.
            if ep.fields.ep_type != 7 {
                return Err(UsbError::Invalid);
            }
            if ep.halted {
                return Err(UsbError::Stall);
            }
            if let Some(p) = &ep.poll
                && p.len == report_len
                && p.error.is_none()
            {
                return Ok(());
            }
            (
                ep.fields.max_packet as usize * (ep.fields.max_burst as usize + 1),
                ep.poll.is_some(),
            )
        };
        if polling {
            self.stop_polling(c)?;
        }
        // A device may send a whole packet even when its reports are shorter.
        let xfer = report_len.max(packet).min(MAX_REPORT);
        let stride = xfer.next_multiple_of(64);
        let total = stride * IN_FLIGHT;
        // Aligned to its own size up to 64 KiB, so no TRB crosses that boundary.
        let buf = DmaBuf::new(self.env, total, total.next_power_of_two())
            .ok_or(UsbError::NoResources)?;
        let mut poll = Box::new(Poll {
            buf,
            stride,
            len: report_len,
            xfer: xfer as u32,
            at: [0; IN_FLIGHT],
            queue: vec![0; report_len * QUEUE].into_boxed_slice(),
            lens: [0; QUEUE],
            head: 0,
            count: 0,
            error: None,
        });
        let mut st = self.state.lock();
        if st.dead {
            return Err(UsbError::Gone);
        }
        let ep = st
            .slot(c.slot)
            .and_then(|s| s.eps[c.dci as usize - 1].as_mut())
            .filter(|e| e.epoch == c.epoch)
            .ok_or(UsbError::Gone)?;
        for i in 0..IN_FLIGHT {
            let t = poll.trb(i);
            let mut at = [0];
            ep.ring.push(self.env, &[t], &mut at);
            poll.at[i] = at[0];
        }
        ep.poll = Some(poll);
        self.ring_doorbell(c);
        Ok(())
    }

    /// Stops the endpoint and takes its TDs off the ring.
    fn stop_polling(&self, c: &Claim) -> UsbResult<()> {
        if !self.recover(c) {
            return Err(UsbError::Gone);
        }
        let old = {
            let mut st = self.state.lock();
            st.slot(c.slot)
                .and_then(|s| s.eps[c.dci as usize - 1].as_mut())
                .and_then(|e| e.poll.take())
        };
        drop(old);
        Ok(())
    }

    /// A transfer event of a polled endpoint. Runs under the lock. True when a
    /// reader has something new to see.
    pub(crate) fn report(
        &self,
        ep: &mut Endpoint,
        slot: u8,
        dci: u8,
        at: u64,
        result: u16,
        residue: u32,
    ) -> bool {
        let Some(poll) = ep.poll.as_mut() else {
            return false;
        };
        if code::is_stopped(result) || poll.error.is_some() {
            return false;
        }
        let found = poll.at.iter().position(|a| *a == at);
        if !code::is_ok(result) {
            // Nothing is queued again. The stack resets the endpoint and starts over.
            poll.error = Some(result);
            ep.halted |= result == code::STALL;
            return true;
        }
        let Some(i) = found else { return false };
        let n = (poll.xfer - residue.min(poll.xfer)) as usize;
        let n = n.min(poll.len);
        if poll.count == QUEUE {
            poll.head = (poll.head + 1) % QUEUE;
            poll.count -= 1;
        }
        let tail = (poll.head + poll.count) % QUEUE;
        let from = tail * poll.len;
        self.env.dma_rmb();
        poll.buf
            .copy_out(i * poll.stride, &mut poll.queue[from..from + n]);
        poll.lens[tail] = n as u16;
        poll.count += 1;
        let t = poll.trb(i);
        let mut next = [0];
        ep.ring.push(self.env, &[t], &mut next);
        poll.at[i] = next[0];
        self.regs
            .write32(self.hw.doorbells + 4 * slot as usize, dci as u32);
        true
    }

    pub(crate) fn read_report(
        &self,
        dev: DeviceId,
        address: u8,
        buf: &mut [u8],
    ) -> UsbResult<Option<usize>> {
        let dci = index_of(address).ok_or(UsbError::Invalid)?;
        let mut st = self.state.lock();
        let dead = st.dead;
        let slot = st.slot(dev).filter(|s| !s.closing).ok_or(UsbError::Gone)?;
        let ep = slot.eps[dci as usize - 1]
            .as_mut()
            .ok_or(UsbError::Invalid)?;
        let Some(poll) = ep.poll.as_mut() else {
            return Err(if dead {
                UsbError::Gone
            } else {
                UsbError::Invalid
            });
        };
        if poll.count > 0 {
            let n = (poll.lens[poll.head] as usize).min(buf.len());
            let from = poll.head * poll.len;
            buf[..n].copy_from_slice(&poll.queue[from..from + n]);
            poll.head = (poll.head + 1) % QUEUE;
            poll.count -= 1;
            return Ok(Some(n));
        }
        match poll.error {
            _ if dead => Err(UsbError::Gone),
            Some(code::STALL) => Err(UsbError::Stall),
            Some(code::DEAD) => Err(UsbError::Gone),
            Some(_) => Err(UsbError::Io),
            None => Ok(None),
        }
    }

    /// `reset_endpoint` of the host controller trait: the endpoint is usable again
    /// and its data toggle or sequence number is 0.
    pub(crate) fn clear_endpoint(&self, dev: DeviceId, address: u8) -> UsbResult<()> {
        // Address 0 is the control endpoint, which needs no toggle.
        let dci = if address & 0x7F == 0 {
            1
        } else {
            index_of(address).ok_or(UsbError::Invalid)?
        };
        let c = self.claim(dev, dci, CMD_TIMEOUT_US)?;
        let result = self.clear_claimed(&c);
        self.unclaim(&c);
        result
    }
}
