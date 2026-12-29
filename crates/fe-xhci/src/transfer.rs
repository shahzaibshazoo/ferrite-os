//! Control and bulk transfers, 3.2.9, 3.2.10, 4.11 and the error handling of 4.10.

use crate::ctx;
use crate::trb::{self, Trb, code};
use crate::{BLOCK, BLOCKS_PER_TD, Endpoint, MAX_TD, State, Td, Xhci};
use fe_hal::{DmaBuf, Level, Mmio, RawMutex};
use fe_usb::host::{ControlData, DeviceId, Setup, Speed, UsbError, UsbResult};

/// Tries after a transaction error before the transfer fails, 4.6.8.1.
const SOFT_RETRIES: u8 = 3;
const CLEAR_TT_TIMEOUT_US: u64 = 100_000;
const CLEAR_TT_BUFFER: u8 = 8;

/// Device context index of an endpoint address, 4.5.1. 1 is the control endpoint.
pub(crate) fn index_of(address: u8) -> Option<u8> {
    let number = address & 0x0F;
    if number == 0 || address & 0x70 != 0 {
        return None;
    }
    Some(number * 2 + (address >> 7))
}

/// An endpoint a thread has claimed for itself.
#[derive(Clone, Copy)]
pub(crate) struct Claim {
    pub slot: u8,
    pub dci: u8,
    pub epoch: u64,
    pub max_packet: u16,
    /// Reached through a transaction translator.
    pub translated: bool,
    /// Full speed directly behind a hub on a root port.
    first_tier_full_speed: bool,
}

pub(crate) enum Data<'a> {
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

/// Bounce buffers taken from the pool.
pub(crate) struct Blocks {
    buf: [Option<DmaBuf>; BLOCKS_PER_TD],
    n: usize,
}

impl Blocks {
    fn bytes(&self) -> usize {
        self.n * BLOCK
    }
    fn iter(&self) -> impl Iterator<Item = &DmaBuf> {
        self.buf.iter().flatten()
    }
    /// The controller may still write to them: they are never used again.
    fn leak(mut self) {
        for b in self.buf.iter_mut() {
            core::mem::forget(b.take());
        }
    }
    fn copy_in(&self, data: &[u8]) {
        for (b, part) in self.iter().zip(data.chunks(BLOCK)) {
            b.copy_in(0, part);
        }
    }
    fn copy_out(&self, data: &mut [u8]) {
        for (b, part) in self.iter().zip(data.chunks_mut(BLOCK)) {
            b.copy_out(0, part);
        }
    }
}

/// The Normal TRBs that cover `len` bytes of the blocks, chained, with TD size
/// (4.11.2.4) and interrupts set. Returns how many were written.
fn data_trbs(
    blocks: &Blocks,
    len: usize,
    packet: u16,
    is_in: bool,
    trbs: &mut [Trb],
    lens: &mut [u32],
) -> usize {
    let packet = packet.max(1) as usize;
    let packets = len.div_ceil(packet);
    let mut before = 0;
    let mut n = 0;
    for b in blocks.iter() {
        let part = (len - before).min(BLOCK);
        before += part;
        let last = before >= len;
        let left = if last {
            0
        } else {
            (packets - before / packet).min(31)
        };
        // Short packets must be reported from every TRB of an IN transfer.
        let mut control = trb::kind(trb::NORMAL) | if is_in { trb::ISP } else { 0 };
        if !last {
            control |= trb::CHAIN;
        }
        trbs[n] = Trb {
            param: b.phys(),
            status: part as u32 | ((left as u32) << 17),
            control,
        };
        lens[n] = part as u32;
        n += 1;
        if last {
            break;
        }
    }
    n
}

fn error_of(c: u16) -> UsbError {
    match c {
        code::STALL => UsbError::Stall,
        code::DEAD => UsbError::Gone,
        code::RESOURCE | code::BANDWIDTH | code::NO_SLOTS => UsbError::NoResources,
        c if code::is_stopped(c) => UsbError::Timeout,
        code::DATA_BUFFER | code::BABBLE | code::TRANSACTION | code::SPLIT_TRANSACTION => {
            UsbError::Io
        }
        _ => UsbError::Io,
    }
}

impl<M: Mmio, L: RawMutex + Send + Sync> Xhci<M, L> {
    fn endpoint<'a>(&self, st: &'a mut State, c: &Claim) -> Option<&'a mut Endpoint> {
        st.slot(c.slot)?
            .eps
            .get_mut(c.dci as usize - 1)?
            .as_deref_mut()
            .filter(|e| e.epoch == c.epoch)
    }

    /// Waits until no other thread works with the endpoint and takes it.
    pub(crate) fn claim(&self, dev: DeviceId, dci: u8, timeout_us: u64) -> UsbResult<Claim> {
        self.wait_for(timeout_us, |st| {
            if st.dead {
                return Some(Err(UsbError::Gone));
            }
            let Some(slot) = st.slot(dev).filter(|s| !s.closing) else {
                return Some(Err(UsbError::Gone));
            };
            if slot.reconfiguring && dci != 1 {
                return None;
            }
            let translated = slot.translator.is_some();
            let first_tier_full_speed =
                slot.speed == Speed::Full && slot.route != 0 && slot.route & 0xFFFF0 == 0;
            let Some(ep) = slot.eps.get_mut(dci as usize - 1).and_then(|e| e.as_mut()) else {
                return Some(Err(UsbError::Invalid));
            };
            if ep.busy {
                return None;
            }
            ep.busy = true;
            Some(Ok(Claim {
                slot: dev,
                dci,
                epoch: ep.epoch,
                max_packet: ep.fields.max_packet,
                translated,
                first_tier_full_speed,
            }))
        })
        .unwrap_or(Err(UsbError::Timeout))
    }

    pub(crate) fn unclaim(&self, c: &Claim) {
        let mut st = self.state.lock();
        if let Some(ep) = self.endpoint(&mut st, c) {
            ep.busy = false;
            ep.td = None;
        }
        st.wake_done = true;
        self.unlock_and_notify(st);
    }

    /// Takes `min` to `max` blocks at once. All at once, so that two threads never
    /// wait for each other's blocks.
    fn take_blocks(&self, min: usize, max: usize, timeout_us: u64) -> UsbResult<Blocks> {
        let max = max.clamp(min, BLOCKS_PER_TD);
        self.wait_for(timeout_us, |st| {
            if st.dead {
                return Some(Err(UsbError::Gone));
            }
            let mut pool = self.pool.lock();
            if pool.len() < min {
                return None;
            }
            let mut blocks = Blocks {
                buf: Default::default(),
                n: 0,
            };
            while blocks.n < max {
                let Some(b) = pool.pop() else { break };
                blocks.buf[blocks.n] = Some(b);
                blocks.n += 1;
            }
            Some(Ok(blocks))
        })
        .unwrap_or(Err(UsbError::Timeout))
    }

    fn give_blocks(&self, mut blocks: Blocks) {
        {
            let mut pool = self.pool.lock();
            // Within the capacity the pool started with, nothing is allocated.
            for b in blocks.buf.iter_mut() {
                if let Some(b) = b.take() {
                    pool.push(b);
                }
            }
        }
        let mut st = self.state.lock();
        st.wake_done = true;
        self.unlock_and_notify(st);
    }

    pub(crate) fn ring_doorbell(&self, c: &Claim) {
        self.regs
            .write32(self.hw.doorbells + 4 * c.slot as usize, c.dci as u32);
    }

    /// Runs one TD to its end. The flag says whether the memory of the TD is free
    /// again, false only when a broken controller could not be stopped.
    fn run_td(
        &self,
        c: &Claim,
        trbs: &[Trb],
        lens: &[u32],
        control: bool,
        deadline: u64,
    ) -> (UsbResult<usize>, bool) {
        if c.first_tier_full_speed {
            // VL805 firmware before 0138C0: a full speed transaction queued late
            // in microframe 7 can make the hub inside report babble. Raspberry Pi
            // kernel (xhci_vl805_hub_tt_quirk, used as a fact): do not start in
            // microframe 0 of MFINDEX.
            for _ in 0..20 {
                if self.regs.read32(self.hw.runtime) & 7 != 0 {
                    break;
                }
                self.env.delay_us(10);
            }
        }
        {
            let mut st = self.state.lock();
            if st.dead {
                return (Err(UsbError::Gone), true);
            }
            let Some(ep) = self.endpoint(&mut st, c) else {
                return (Err(UsbError::Gone), true);
            };
            if ep.halted {
                return (Err(UsbError::Stall), true);
            }
            let mut td = Td {
                at: [0; MAX_TD],
                len: [0; MAX_TD],
                n: trbs.len(),
                control,
                short: None,
                done: None,
            };
            td.len[..lens.len()].copy_from_slice(lens);
            ep.ring.push(self.env, trbs, &mut td.at);
            ep.td = Some(td);
            self.ring_doorbell(c);
        }
        let mut retries = 0;
        loop {
            let left = deadline.saturating_sub(self.env.now_us());
            let done = self.wait_for(left, |st| match self.endpoint(st, c) {
                None => Some(None),
                Some(ep) => ep.td.as_ref().and_then(|t| t.done).map(Some),
            });
            let (result, bytes) = match done {
                None => return self.cancel(c),
                // Detached or configured anew: the controller has let go of the TD.
                Some(None) => return (Err(UsbError::Gone), true),
                Some(Some(d)) => d,
            };
            // A soft retry goes on where the error happened, with the same data
            // toggle. Not behind a translator, 4.6.8.1.
            if result == code::TRANSACTION && !c.translated && retries < SOFT_RETRIES {
                retries += 1;
                {
                    let mut st = self.state.lock();
                    if let Some(t) = self.endpoint(&mut st, c).and_then(|e| e.td.as_mut()) {
                        t.done = None;
                    }
                }
                let reset = trb::kind(trb::RESET_ENDPOINT)
                    | trb::TSP
                    | trb::slot_field(c.slot)
                    | trb::endpoint_field(c.dci);
                if matches!(self.command(0, reset), Ok((code::SUCCESS, _))) {
                    self.ring_doorbell(c);
                    continue;
                }
            }
            return self.finish(c, result, bytes);
        }
    }

    fn finish(&self, c: &Claim, result: u16, bytes: usize) -> (UsbResult<usize>, bool) {
        if code::is_ok(result) {
            return (Ok(bytes), true);
        }
        if result == code::DEAD {
            return (Err(UsbError::Gone), self.quiesce());
        }
        let safe = if result == code::STALL && c.dci != 1 {
            // Stays halted until `reset_endpoint`. The controller has stopped.
            let mut st = self.state.lock();
            if let Some(ep) = self.endpoint(&mut st, c) {
                ep.halted = true;
            }
            true
        } else {
            // The control endpoint recovers by itself, and so does any endpoint
            // after an error that is not a stall.
            self.recover(c)
        };
        self.env.log(
            Level::Debug,
            format_args!(
                "xhci: slot {} endpoint {}: completion code {result}",
                c.slot, c.dci
            ),
        );
        self.clear_translator(c);
        (Err(self.unless_dead(error_of(result))), safe)
    }

    /// Whatever went wrong, on a dead controller the answer is "gone".
    fn unless_dead(&self, e: UsbError) -> UsbError {
        if self.state.lock().dead {
            UsbError::Gone
        } else {
            e
        }
    }

    /// Takes a TD that took too long off the ring, 4.6.9 and 4.6.10.
    fn cancel(&self, c: &Claim) -> (UsbResult<usize>, bool) {
        let safe = self.recover(c);
        let done = {
            let mut st = self.state.lock();
            self.endpoint(&mut st, c)
                .and_then(|e| e.td.as_ref())
                .and_then(|t| t.done)
        };
        // It may have ended while the endpoint was being stopped.
        let result = match done {
            Some((r, bytes)) if code::is_ok(r) => return (Ok(bytes), safe),
            Some((r, _)) => Err(error_of(r)),
            None => Err(UsbError::Timeout),
        };
        self.clear_translator(c);
        (result.map_err(|e| self.unless_dead(e)), safe)
    }

    /// State of the endpoint in the output context and the value that moves its
    /// dequeue pointer behind everything queued. `None` when it is gone.
    fn endpoint_state(&self, c: &Claim) -> Option<(u32, u64)> {
        let mut st = self.state.lock();
        let dequeue = self.endpoint(&mut st, c)?.ring.dequeue_value();
        let size = self.hw.context_size;
        let slot = st.slot(c.slot)?;
        self.env.dma_rmb();
        let state = ctx::read_endpoint_state(&slot.out, size, c.dci);
        Some((state, dequeue))
    }

    /// Brings the endpoint to the stopped state with its dequeue pointer behind
    /// everything queued. True when the controller no longer uses any of it.
    ///
    /// The output context may still show an old state right after a doorbell
    /// (4.8.3), so only "halted" is believed: Stop Endpoint is sent to anything
    /// else and Set TR Dequeue Pointer tells whether it really stopped.
    pub(crate) fn recover(&self, c: &Claim) -> bool {
        let target = trb::slot_field(c.slot) | trb::endpoint_field(c.dci);
        for attempt in 0..5 {
            if attempt > 0 {
                self.env.sleep_us(1_000);
            }
            if self.state.lock().dead {
                break;
            }
            let Some((state, _)) = self.endpoint_state(c) else {
                return true;
            };
            if state == ctx::EP_DISABLED {
                return true;
            }
            let first = if state == ctx::EP_HALTED {
                trb::RESET_ENDPOINT
            } else {
                trb::STOP_ENDPOINT
            };
            match self.command(0, trb::kind(first) | target) {
                Ok((code::SLOT_NOT_ENABLED, _)) => return true,
                // A context state error means it was stopped already.
                Ok(_) => {}
                Err(_) => break,
            }
            let Some((state, dequeue)) = self.endpoint_state(c) else {
                return true;
            };
            if state == ctx::EP_HALTED {
                continue;
            }
            match self.command(dequeue, trb::kind(trb::SET_TR_DEQUEUE) | target) {
                Ok((code::SUCCESS | code::SLOT_NOT_ENABLED, _)) => return true,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        // The controller does not do what it is told. Nothing it has can be trusted.
        let dead = self.state.lock().dead;
        if !dead {
            self.env.log(
                Level::Error,
                format_args!("xhci: cannot stop endpoint {} of slot {}", c.dci, c.slot),
            );
            let mut st = self.state.lock();
            self.mark_dead(&mut st);
            self.unlock_and_notify(st);
        }
        self.quiesce()
    }

    /// After a failed control or bulk transfer through a transaction translator
    /// its buffer in the hub has to be cleared, USB 2.0 11.17.5.
    fn clear_translator(&self, c: &Claim) {
        if !c.translated {
            return;
        }
        let (kind, endpoint, address) = {
            let mut st = self.state.lock();
            let Some(address) = st.slot(c.slot).map(|s| ctx::read_slot(&s.out)[3] as u8) else {
                return;
            };
            let Some(ep) = self.endpoint(&mut st, c) else {
                return;
            };
            match ep.fields.ep_type & 3 {
                // Control: the low bits of 4.
                0 => (0, 0, address),
                2 => (2, ep.address, address),
                _ => return,
            }
        };
        self.clear_tt_buffer(c.slot, endpoint, kind, address);
    }

    /// CLEAR_TT_BUFFER, USB 2.0 11.24.2.3. The control endpoint is cleared for
    /// both directions.
    pub(crate) fn clear_tt_buffer(&self, slot: u8, endpoint: u8, kind: u16, address: u8) {
        let found = {
            let mut st = self.state.lock();
            st.slot(slot).and_then(|s| s.translator)
        };
        let Some(tt) = found else { return };
        let port = if tt.per_port { tt.port } else { 1 };
        let value = (endpoint & 0x0F) as u16 | ((address as u16) << 4) | (kind << 11);
        let directions: &[u16] = if kind == 0 {
            &[0, 0x8000]
        } else {
            &[if endpoint & 0x80 != 0 { 0x8000 } else { 0 }]
        };
        for d in directions {
            let setup = Setup {
                request_type: 0x23,
                request: CLEAR_TT_BUFFER,
                value: value | d,
                index: port as u16,
            };
            let r = self.control_transfer(tt.hub, setup, ControlData::None, CLEAR_TT_TIMEOUT_US);
            if let Err(e) = r {
                self.env.log(
                    Level::Debug,
                    format_args!("xhci: CLEAR_TT_BUFFER failed ({e:?})"),
                );
            }
        }
    }

    pub(crate) fn control_transfer(
        &self,
        dev: DeviceId,
        setup: Setup,
        data: ControlData<'_>,
        timeout_us: u64,
    ) -> UsbResult<usize> {
        let (len, is_in) = match &data {
            ControlData::None => (0, false),
            ControlData::In(b) => (b.len(), true),
            ControlData::Out(b) => (b.len(), false),
        };
        let says_in = setup.request_type & 0x80 != 0;
        if len > u16::MAX as usize || (len > 0 && is_in != says_in) {
            return Err(UsbError::Invalid);
        }
        let deadline = self.env.now_us().saturating_add(timeout_us);
        let c = self.claim(dev, 1, timeout_us)?;
        let result = self.control_claimed(&c, setup, data, len, is_in, deadline);
        self.unclaim(&c);
        result
    }

    fn control_claimed(
        &self,
        c: &Claim,
        setup: Setup,
        data: ControlData<'_>,
        len: usize,
        is_in: bool,
        deadline: u64,
    ) -> UsbResult<usize> {
        let need = len.div_ceil(BLOCK);
        let left = deadline.saturating_sub(self.env.now_us());
        let blocks = self.take_blocks(need, need, left)?;
        if let ControlData::Out(b) = &data {
            blocks.copy_in(b);
        }
        let mut trbs = [Trb::default(); MAX_TD];
        let mut lens = [0; MAX_TD];
        // TRT: 2 OUT data, 3 IN data, 6.4.1.2.1.
        let transfer_type: u32 = match (len, is_in) {
            (0, _) => 0,
            (_, false) => 2,
            (_, true) => 3,
        };
        trbs[0] = Trb {
            param: setup.request_type as u64
                | ((setup.request as u64) << 8)
                | ((setup.value as u64) << 16)
                | ((setup.index as u64) << 32)
                | ((len as u64) << 48),
            status: 8,
            control: trb::kind(trb::SETUP) | trb::IDT | (transfer_type << 16),
        };
        let mut n = 1;
        if len > 0 {
            let count = data_trbs(
                &blocks,
                len,
                c.max_packet,
                is_in,
                &mut trbs[1..],
                &mut lens[1..],
            );
            // The first TRB of the data stage has its own type and the direction.
            trbs[1].control = (trbs[1].control & !trb::kind(0x3F))
                | trb::kind(trb::DATA)
                | if is_in { trb::DIR_IN } else { 0 };
            n += count;
        }
        // The status stage goes the other way than the data, IN without data.
        trbs[n] = Trb {
            param: 0,
            status: 0,
            control: trb::kind(trb::STATUS)
                | trb::IOC
                | if len > 0 && is_in { 0 } else { trb::DIR_IN },
        };
        n += 1;
        let (result, safe) = self.run_td(c, &trbs[..n], &lens[..n], true, deadline);
        if safe {
            if let (Ok(moved), ControlData::In(b)) = (&result, data) {
                let moved = (*moved).min(b.len());
                blocks.copy_out(&mut b[..moved]);
            }
            self.give_blocks(blocks);
        } else {
            blocks.leak();
        }
        result.map(|moved| moved.min(len))
    }

    pub(crate) fn bulk(
        &self,
        dev: DeviceId,
        address: u8,
        data: Data<'_>,
        timeout_us: u64,
    ) -> UsbResult<usize> {
        let dci = index_of(address).ok_or(UsbError::Invalid)?;
        if (address & 0x80 != 0) != matches!(data, Data::In(_)) {
            return Err(UsbError::Invalid);
        }
        let deadline = self.env.now_us().saturating_add(timeout_us);
        let c = self.claim(dev, dci, timeout_us)?;
        let result = self.bulk_claimed(&c, data, deadline);
        self.unclaim(&c);
        result
    }

    fn bulk_claimed(&self, c: &Claim, mut data: Data<'_>, deadline: u64) -> UsbResult<usize> {
        {
            let mut st = self.state.lock();
            let ep = self.endpoint(&mut st, c).ok_or(UsbError::Gone)?;
            if ep.poll.is_some() {
                return Err(UsbError::Invalid);
            }
            if ep.halted {
                return Err(UsbError::Stall);
            }
        }
        let total = match &data {
            Data::In(b) => b.len(),
            Data::Out(b) => b.len(),
        };
        let is_in = matches!(data, Data::In(_));
        if is_in && total == 0 {
            return Ok(0);
        }
        let mut done = 0;
        loop {
            let left = deadline.saturating_sub(self.env.now_us());
            if left == 0 && done > 0 {
                return Err(UsbError::Timeout);
            }
            let want = (total - done).div_ceil(BLOCK).max(1);
            let blocks = self.take_blocks(1, want, left)?;
            // Whole blocks unless it is the end, so only the last packet is short.
            // The VL805 corrupts data of a SuperSpeed OUT endpoint behind a hub
            // when a TRB inside a TD is not a multiple of the packet size.
            let chunk = (total - done).min(blocks.bytes());
            if let Data::Out(b) = &data {
                blocks.copy_in(&b[done..done + chunk]);
            }
            let mut trbs = [Trb::default(); BLOCKS_PER_TD];
            let mut lens = [0; BLOCKS_PER_TD];
            let n = data_trbs(&blocks, chunk, c.max_packet, is_in, &mut trbs, &mut lens);
            trbs[n - 1].control |= trb::IOC;
            let (result, safe) = self.run_td(c, &trbs[..n], &lens[..n], false, deadline);
            if !safe {
                blocks.leak();
                return Err(UsbError::Gone);
            }
            if let (Ok(moved), Data::In(b)) = (&result, &mut data) {
                let moved = (*moved).min(chunk);
                blocks.copy_out(&mut b[done..done + moved]);
            }
            self.give_blocks(blocks);
            let moved = result?.min(chunk);
            done += moved;
            if moved < chunk || done >= total {
                return Ok(done);
            }
        }
    }

    /// A transfer event, 6.4.2.1. Runs under the lock, also in the interrupt handler.
    pub(crate) fn transfer_event(&self, st: &mut State, e: Trb) {
        let slot = (e.control >> 24) as u8;
        let dci = ((e.control >> 16) & 0x1F) as u8;
        let result = (e.status >> 24) as u16;
        let residue = e.status & 0x00FF_FFFF;
        let at = e.param & !0xF;
        if dci == 0 {
            return;
        }
        let Some(ep) = st
            .slot(slot)
            .and_then(|s| s.eps.get_mut(dci as usize - 1))
            .and_then(|e| e.as_deref_mut())
        else {
            return;
        };
        if ep.poll.is_some() {
            if self.report(ep, slot, dci, at, result, residue) {
                st.event_count += 1;
                st.wake_event = true;
            }
            return;
        }
        let Some(td) = ep.td.as_mut().filter(|t| t.done.is_none()) else {
            return;
        };
        // Events that point at nothing of this TD are left overs and ignored.
        let n = td.n.min(MAX_TD);
        let Some(i) = td.at[..n].iter().position(|a| *a == at) else {
            return;
        };
        let len = td.len[i];
        let before: usize = td.len[..i].iter().map(|l| *l as usize).sum();
        let bytes = before + (len - residue.min(len)) as usize;
        if code::is_ok(result) {
            let last = i + 1 == n;
            let short = result == code::SHORT_PACKET || residue != 0;
            if td.control {
                if last {
                    let all: usize = td.len[..n].iter().map(|l| *l as usize).sum();
                    td.done = Some((code::SUCCESS, td.short.unwrap_or(all)));
                } else if short {
                    // The status stage still follows.
                    td.short.get_or_insert(bytes);
                    return;
                }
            } else if last || short {
                // Controllers such as qemu-xhci emit only one event on a non-control
                // short packet; any late second event from VL805 is filtered out by
                // td.done.is_some() and TRB address matching.
                td.done = Some((result, bytes));
            }
        } else {
            td.done = Some((result, if code::is_stopped(result) { 0 } else { bytes }));
        }
        st.wake_done |= td.done.is_some();
    }
}
