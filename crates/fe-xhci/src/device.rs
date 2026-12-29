//! Device slots and their endpoints, 4.3 and 4.6.

use crate::ctx::{self, EndpointFields, InputContext};
use crate::ring::Ring;
use crate::transfer::{Claim, index_of};
use crate::trb::{self, code};
use crate::{CMD_TIMEOUT_US, Endpoint, Slot, Xhci};
use alloc::boxed::Box;
use fe_hal::{DmaBuf, Level, Mmio, RawMutex};
use fe_usb::host::{
    DeviceId, EndpointConfig, EndpointKind, HubInfo, Speed, Topology, UsbError, UsbResult,
};

/// Time a device may take to answer on its new address, USB 2.0 9.2.6.3.
const SET_ADDRESS_RECOVERY_US: u64 = 2_000;
const HUB_FLAG: u32 = 1 << 26;
const MTT_FLAG: u32 = 1 << 25;

type Endpoints = [Option<Box<Endpoint>>; 31];

impl<M: Mmio, L: RawMutex + Send + Sync> Xhci<M, L> {
    fn new_endpoint(&self, address: u8, fields: EndpointFields) -> UsbResult<Box<Endpoint>> {
        let ring = Ring::new(self.env).ok_or(UsbError::NoResources)?;
        let epoch = {
            let mut st = self.state.lock();
            st.next_epoch += 1;
            st.next_epoch
        };
        Ok(Box::new(Endpoint {
            epoch,
            ring,
            address,
            fields,
            busy: false,
            halted: false,
            td: None,
            poll: None,
        }))
    }

    fn input_context(&self) -> UsbResult<InputContext> {
        InputContext::new(self.env, self.hw.context_size).ok_or(UsbError::NoResources)
    }

    /// Runs a command that reads an input context. The memory is only given back
    /// when the controller cannot be reading it any more.
    fn context_command(&self, input: InputContext, control: u32) -> UsbResult<()> {
        let result = self.command_ok(input.phys(), control);
        // Not one expression with the next line: the guard would still be held.
        let dead = self.state.lock().dead;
        if dead && !self.quiesce() {
            input.leak();
        }
        result.map(|_| ())
    }

    pub(crate) fn attach_device(&self, place: Topology) -> UsbResult<DeviceId> {
        let port = (place.root_port as usize)
            .checked_sub(1)
            .and_then(|i| self.hw.ports.get(i))
            .copied()
            .ok_or(UsbError::Invalid)?;
        if place.route > 0xF_FFFF {
            return Err(UsbError::Invalid);
        }
        let low = matches!(place.speed, Speed::Low | Speed::Full);
        let translator = place.translator.filter(|_| low);
        if let Some(t) = translator {
            let mut st = self.state.lock();
            // Only a high speed hub has a transaction translator.
            st.slot(t.hub)
                .filter(|h| h.speed == Speed::High)
                .ok_or(UsbError::Invalid)?;
        }
        let out =
            DmaBuf::new(self.env, 32 * self.hw.context_size, 4096).ok_or(UsbError::NoResources)?;
        let input = self.input_context()?;
        let packet = ctx::default_control_packet(place.speed);
        let control_endpoint = self.new_endpoint(
            0,
            EndpointFields {
                ep_type: ctx::EP_TYPE_CONTROL,
                max_packet: packet,
                max_burst: 0,
                interval: 0,
                average_trb: 8,
                max_esit: 0,
            },
        )?;
        let enable = trb::kind(trb::ENABLE_SLOT) | ((port.slot_type as u32) << 16);
        let id = self.command_ok(0, enable)?;
        if id == 0 || id > self.hw.max_slots {
            return Err(UsbError::Io);
        }
        // A detach of the device that had this number may still be finishing.
        let free = self.wait_for(CMD_TIMEOUT_US, |st| {
            st.slots[id as usize].is_none().then_some(())
        });
        if free.is_none() {
            return Err(UsbError::Io);
        }

        let speed_id = port.speed_id(place.speed);
        let mtt = translator.is_some_and(|t| t.per_port);
        let slot_words = [
            place.route | (speed_id << 20) | if mtt { MTT_FLAG } else { 0 } | (1 << 27),
            (place.root_port as u32) << 16,
            translator.map_or(0, |t| t.hub as u32 | ((t.port as u32) << 8)),
            0,
        ];
        input.flags(0, 0b11);
        input.slot(slot_words);
        input.endpoint(
            1,
            control_endpoint
                .fields
                .words(control_endpoint.ring.dequeue_value()),
        );
        let mut slot = Box::new(Slot {
            out,
            eps: Default::default(),
            speed: place.speed,
            route: place.route,
            translator,
            closing: false,
            reconfiguring: false,
        });
        slot.eps[0] = Some(control_endpoint);
        {
            let mut st = self.state.lock();
            if st.dead {
                return Err(UsbError::Gone);
            }
            self.mem
                .dcbaa
                .write::<u64>(id as usize * 8, slot.out.phys().to_le());
            self.env.dma_wmb();
            st.slots[id as usize] = Some(slot);
        }
        let address = trb::kind(trb::ADDRESS_DEVICE) | trb::slot_field(id);
        if let Err(e) = self.context_command(input, address) {
            self.env.log(
                Level::Warn,
                format_args!(
                    "xhci: port {} route {:#x}: device takes no address ({e:?})",
                    place.root_port, place.route
                ),
            );
            // The request went to address 0 through the translator.
            self.clear_tt_buffer(id, 0, 0, 0);
            self.detach_device(id);
            return Err(e);
        }
        self.env.sleep_us(SET_ADDRESS_RECOVERY_US);
        Ok(id)
    }

    pub(crate) fn set_packet_size(&self, dev: DeviceId, bytes: u16) -> UsbResult<()> {
        if !matches!(bytes, 8 | 16 | 32 | 64 | 512) {
            return Err(UsbError::Invalid);
        }
        let c = self.claim(dev, 1, CMD_TIMEOUT_US)?;
        let result = (|| {
            if bytes == c.max_packet {
                return Ok(());
            }
            let input = self.input_context()?;
            let words = {
                let mut st = self.state.lock();
                let ep = st
                    .slot(dev)
                    .and_then(|s| s.eps[0].as_mut())
                    .ok_or(UsbError::Gone)?;
                let mut fields = ep.fields;
                fields.max_packet = bytes;
                fields.words(ep.ring.dequeue_value())
            };
            input.flags(0, 0b10);
            input.endpoint(1, words);
            let evaluate = trb::kind(trb::EVALUATE_CONTEXT) | trb::slot_field(dev);
            self.context_command(input, evaluate)?;
            let mut st = self.state.lock();
            if let Some(ep) = st.slot(dev).and_then(|s| s.eps[0].as_mut()) {
                ep.fields.max_packet = bytes;
            }
            Ok(())
        })();
        self.unclaim(&c);
        result
    }

    /// Endpoint context fields for one endpoint of a configuration.
    fn fields_of(&self, e: &EndpointConfig, slot: (Speed, u32)) -> UsbResult<EndpointFields> {
        let (speed, route) = slot;
        if e.max_packet == 0 || e.max_packet > 1024 {
            return Err(UsbError::Invalid);
        }
        let is_in = e.address & 0x80 != 0;
        let super_speed = speed >= Speed::Super;
        let periodic = e.kind == EndpointKind::Interrupt;
        let mut burst = 0;
        if super_speed {
            burst = e.max_burst.min(15);
        } else if speed == Speed::High && periodic {
            burst = e.extra_transactions.min(2);
        }
        // VL805: SuperSpeed bulk OUT behind a hub must not burst (Raspberry Pi
        // kernel, XHCI_VLI_SS_BULK_OUT_BUG, used as a fact). It only costs speed
        // elsewhere, and only behind SuperSpeed hubs.
        if super_speed && !periodic && !is_in && route != 0 {
            burst = 0;
        }
        let max_esit = if periodic {
            e.max_packet as u32 * (burst as u32 + 1)
        } else {
            0
        };
        Ok(EndpointFields {
            ep_type: ctx::endpoint_type(e.kind, is_in),
            max_packet: e.max_packet,
            max_burst: burst,
            interval: ctx::interval(speed, e.kind, e.interval),
            // 4.14.1.1 suggests 1 KiB for interrupt and 3 KiB for bulk.
            average_trb: if periodic { 1024 } else { 3072 },
            max_esit,
        })
    }

    pub(crate) fn configure_device(
        &self,
        dev: DeviceId,
        endpoints: &[EndpointConfig],
        hub: Option<HubInfo>,
    ) -> UsbResult<()> {
        let place = self
            .wait_for(4 * CMD_TIMEOUT_US, |st| {
                let Some(slot) = st.slot(dev).filter(|s| !s.closing) else {
                    return Some(Err(UsbError::Gone));
                };
                if slot.reconfiguring {
                    return None;
                }
                slot.reconfiguring = true;
                Some(Ok((slot.speed, slot.route, slot.translator)))
            })
            .unwrap_or(Err(UsbError::Timeout))?;
        let result = self.configure_locked(dev, endpoints, hub, place);
        {
            let mut st = self.state.lock();
            if let Some(slot) = st.slot(dev) {
                slot.reconfiguring = false;
            }
            st.wake_done = true;
            self.unlock_and_notify(st);
        }
        result
    }

    fn configure_locked(
        &self,
        dev: DeviceId,
        endpoints: &[EndpointConfig],
        hub: Option<HubInfo>,
        place: (Speed, u32, Option<fe_usb::host::Translator>),
    ) -> UsbResult<()> {
        let (speed, route, translator) = place;
        let mut new: Endpoints = Default::default();
        let mut add = 1;
        let mut last = 1;
        for e in endpoints {
            // Isochronous endpoints (audio, video) are not supported and left out.
            if e.kind == EndpointKind::Isochronous {
                continue;
            }
            let dci = index_of(e.address).ok_or(UsbError::Invalid)?;
            if add & (1 << dci) != 0 {
                return Err(UsbError::Invalid);
            }
            let fields = self.fields_of(e, (speed, route))?;
            new[dci as usize - 1] = Some(self.new_endpoint(e.address, fields)?);
            add |= 1 << dci;
            last = last.max(dci);
        }

        // Wait for any in-flight non-control endpoint claims to finish before
        // stopping or replacing their rings.
        self.wait_for(4 * CMD_TIMEOUT_US, |st| {
            if st.dead {
                return Some(Err(UsbError::Gone));
            }
            let Some(slot) = st.slot(dev).filter(|s| !s.closing) else {
                return Some(Err(UsbError::Gone));
            };
            let any_busy = slot.eps[1..]
                .iter()
                .any(|e| e.as_ref().is_some_and(|ep| ep.busy));
            (!any_busy).then_some(Ok(()))
        })
        .unwrap_or(Err(UsbError::Timeout))?;

        // Endpoints that are polled or busy have to stop before they are dropped.
        let mut drop_flags = 0;
        {
            let mut st = self.state.lock();
            let slot = st.slot(dev).ok_or(UsbError::Gone)?;
            for dci in 2..=31u8 {
                if slot.eps[dci as usize - 1].is_some() {
                    drop_flags |= 1 << dci;
                }
            }
        }
        let mut stopped_flags = 0u32;
        for dci in 2..=31u8 {
            if drop_flags & (1 << dci) != 0 {
                let stop =
                    trb::kind(trb::STOP_ENDPOINT) | trb::slot_field(dev) | trb::endpoint_field(dci);
                // A context state error only says that it had stopped already.
                if let Err(e) = self.command(0, stop) {
                    self.clear_stopped_polls(dev, stopped_flags);
                    return Err(e);
                }
                stopped_flags |= 1 << dci;
            }
        }

        let input = self.input_context()?;
        let mut words = {
            let mut st = self.state.lock();
            let slot = st.slot(dev).ok_or(UsbError::Gone)?;
            self.env.dma_rmb();
            ctx::read_slot(&slot.out)
        };
        // Route, speed, root port and translator stay, address and state are
        // the controller's.
        words[0] = (words[0] & 0x07FF_FFFF) | ((last as u32) << 27);
        words[1] &= 0x00FF_FFFF;
        words[2] &= 0x0000_FFFF;
        words[3] = 0;
        words[0] &= !HUB_FLAG;
        if let Some(h) = hub {
            words[0] |= HUB_FLAG;
            words[1] |= (h.ports as u32) << 24;
            if speed == Speed::High {
                words[2] |= (h.think_time.min(3) as u32) << 16;
                words[0] &= !MTT_FLAG;
                if h.per_port_translators {
                    words[0] |= MTT_FLAG;
                }
            }
        } else if translator.is_none() {
            words[0] &= !MTT_FLAG;
        }
        input.flags(drop_flags, add);
        input.slot(words);
        for dci in 2..=31u8 {
            if let Some(ep) = &new[dci as usize - 1] {
                input.endpoint(dci, ep.fields.words(ep.ring.dequeue_value()));
            }
        }
        let configure = trb::kind(trb::CONFIGURE_ENDPOINT) | trb::slot_field(dev);
        if let Err(e) = self.context_command(input, configure) {
            self.clear_stopped_polls(dev, stopped_flags);
            return Err(e);
        }

        // The controller has taken the new list, the old rings can go.
        {
            let mut st = self.state.lock();
            let slot = st.slot(dev).ok_or(UsbError::Gone)?;
            for i in 1..31 {
                core::mem::swap(&mut slot.eps[i], &mut new[i]);
            }
        }
        drop(new);
        Ok(())
    }

    fn clear_stopped_polls(&self, dev: DeviceId, stopped_flags: u32) {
        if stopped_flags == 0 {
            return;
        }
        let mut st = self.state.lock();
        if let Some(slot) = st.slot(dev) {
            for dci in 2..=31u8 {
                if stopped_flags & (1 << dci) != 0
                    && let Some(ep) = slot.eps[dci as usize - 1].as_deref_mut()
                {
                    ep.poll = None;
                }
            }
            st.wake_event = true;
        }
        self.unlock_and_notify(st);
    }

    pub(crate) fn detach_device(&self, dev: DeviceId) {
        let dead = {
            let mut st = self.state.lock();
            let dead = st.dead;
            let Some(slot) = st.slot(dev).filter(|s| !s.closing) else {
                return;
            };
            slot.closing = true;
            st.wake_done = true;
            self.unlock_and_notify(st);
            dead
        };
        // Disable Slot stops all endpoints, 4.6.4. Only after it may the memory
        // of running transfers be used for something else.
        let mut safe = true;
        if !dead {
            let disable = trb::kind(trb::DISABLE_SLOT) | trb::slot_field(dev);
            let gone = matches!(
                self.command(0, disable),
                Ok((code::SUCCESS | code::SLOT_NOT_ENABLED, _))
            );
            if !gone {
                self.env.log(
                    Level::Error,
                    format_args!("xhci: cannot disable slot {dev}"),
                );
                let mut st = self.state.lock();
                self.mark_dead(&mut st);
                self.unlock_and_notify(st);
            }
        }
        if self.state.lock().dead {
            safe = self.quiesce();
        }
        let slot = {
            let mut st = self.state.lock();
            // A restart may have thrown it away already.
            let slot = match st.slots.get_mut(dev as usize) {
                Some(s) if s.as_ref().is_some_and(|s| s.closing) => s.take(),
                _ => None,
            };
            if slot.is_some() {
                self.mem.dcbaa.write::<u64>(dev as usize * 8, 0);
                self.env.dma_wmb();
            }
            st.wake_done = true;
            self.unlock_and_notify(st);
            slot
        };
        if safe {
            drop(slot);
        } else {
            core::mem::forget(slot);
        }
    }

    /// Work of `reset_endpoint` with the endpoint claimed.
    pub(crate) fn clear_claimed(&self, c: &Claim) -> UsbResult<()> {
        let halted = {
            let mut st = self.state.lock();
            if st.dead {
                return Err(UsbError::Gone);
            }
            let size = self.hw.context_size;
            let slot = st.slot(c.slot).ok_or(UsbError::Gone)?;
            self.env.dma_rmb();
            ctx::read_endpoint_state(&slot.out, size, c.dci) == ctx::EP_HALTED
        };
        // Reset Endpoint sets the toggle to 0 but only works on a halted one.
        if !self.recover(c) {
            return Err(UsbError::Gone);
        }
        // Else the endpoint is dropped and added again, 4.6.8.
        if !halted && c.dci != 1 {
            let input = self.input_context()?;
            let (slot_words, endpoint) = {
                let mut st = self.state.lock();
                let slot = st.slot(c.slot).ok_or(UsbError::Gone)?;
                self.env.dma_rmb();
                let mut words = ctx::read_slot(&slot.out);
                words[3] = 0;
                let ep = slot.eps[c.dci as usize - 1]
                    .as_ref()
                    .ok_or(UsbError::Gone)?;
                (words, ep.fields.words(ep.ring.dequeue_value()))
            };
            input.flags(1 << c.dci, 1 | (1 << c.dci));
            input.slot(slot_words);
            input.endpoint(c.dci, endpoint);
            let configure = trb::kind(trb::CONFIGURE_ENDPOINT) | trb::slot_field(c.slot);
            self.context_command(input, configure)?;
        }
        let poll = {
            let mut st = self.state.lock();
            let ep = st
                .slot(c.slot)
                .and_then(|s| s.eps[c.dci as usize - 1].as_mut())
                .ok_or(UsbError::Gone)?;
            ep.halted = false;
            ep.td = None;
            ep.poll.take()
        };
        drop(poll);
        Ok(())
    }
}
