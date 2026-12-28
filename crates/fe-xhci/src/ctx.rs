//! Slot, endpoint and input contexts, 6.2.

use fe_hal::{DmaBuf, Env};
use fe_usb::host::{EndpointKind, Speed};

/// Entries of an input context: the control context, the slot and 31 endpoints.
const INPUT_ENTRIES: usize = 33;

/// Endpoint states in the output context, table 6-8.
pub const EP_DISABLED: u32 = 0;
pub const EP_RUNNING: u32 = 1;
pub const EP_HALTED: u32 = 2;

pub const EP_TYPE_CONTROL: u32 = 4;

/// An input context. `size` is 32 or 64 bytes per entry (HCCPARAMS1.CSZ).
pub struct InputContext {
    mem: DmaBuf,
    size: usize,
}

impl InputContext {
    pub fn new(env: &'static dyn Env, size: usize) -> Option<InputContext> {
        // It must not cross a page boundary, 6.2.5, and is smaller than 4 KiB.
        Some(InputContext {
            mem: DmaBuf::new(env, INPUT_ENTRIES * size, 4096)?,
            size,
        })
    }
    pub fn phys(&self) -> u64 {
        self.mem.phys()
    }
    pub fn flags(&self, drop: u32, add: u32) {
        self.mem.write::<u32>(0, drop.to_le());
        self.mem.write::<u32>(4, add.to_le());
    }
    pub fn slot(&self, words: [u32; 4]) {
        for (i, w) in words.iter().enumerate() {
            self.mem.write::<u32>(self.size + i * 4, w.to_le());
        }
    }
    pub fn endpoint(&self, dci: u8, words: [u32; 5]) {
        let base = self.size * (dci as usize + 1);
        for (i, w) in words.iter().enumerate() {
            self.mem.write::<u32>(base + i * 4, w.to_le());
        }
    }
    /// The controller got no answer in time: the memory is never given back.
    pub fn leak(self) {
        core::mem::forget(self.mem);
    }
}

/// The four words of the output slot context.
pub fn read_slot(out: &DmaBuf) -> [u32; 4] {
    core::array::from_fn(|i| u32::from_le(out.read::<u32>(i * 4)))
}

pub fn read_endpoint_state(out: &DmaBuf, size: usize, dci: u8) -> u32 {
    u32::from_le(out.read::<u32>(size * dci as usize)) & 7
}

#[derive(Clone, Copy)]
pub struct EndpointFields {
    pub ep_type: u32,
    pub max_packet: u16,
    pub max_burst: u8,
    pub interval: u8,
    pub average_trb: u16,
    pub max_esit: u32,
}

impl EndpointFields {
    /// The five words of an endpoint context, 6.2.3. CErr is 3: the controller
    /// tries a transaction three times before it reports an error.
    pub fn words(&self, dequeue: u64) -> [u32; 5] {
        [
            ((self.interval as u32) << 16) | ((self.max_esit >> 16) << 24),
            (3 << 1)
                | (self.ep_type << 3)
                | ((self.max_burst as u32) << 8)
                | ((self.max_packet as u32) << 16),
            dequeue as u32,
            (dequeue >> 32) as u32,
            self.average_trb as u32 | ((self.max_esit & 0xFFFF) << 16),
        ]
    }
}

pub fn endpoint_type(kind: EndpointKind, is_in: bool) -> u32 {
    let base = match kind {
        EndpointKind::Isochronous => 1,
        EndpointKind::Bulk => 2,
        EndpointKind::Interrupt => 3,
    };
    base + if is_in { 4 } else { 0 }
}

/// The interval field: a service interval of 125 microseconds times 2 to this
/// power, table 6-12. Low and full speed give `bInterval` in frames of 1 ms,
/// faster devices give the exponent plus 1.
pub fn interval(speed: Speed, kind: EndpointKind, b_interval: u8) -> u8 {
    match (kind, speed) {
        (EndpointKind::Bulk, _) => 0,
        (EndpointKind::Interrupt, Speed::Low | Speed::Full) => {
            let microframes = (b_interval.max(1) as u32) * 8;
            (microframes.ilog2() as u8).clamp(3, 10)
        }
        (EndpointKind::Isochronous, Speed::Full) => b_interval.clamp(1, 16) + 2,
        _ => b_interval.clamp(1, 16) - 1,
    }
}

/// Packet size of the control endpoint before the device descriptor is known.
pub fn default_control_packet(speed: Speed) -> u16 {
    match speed {
        Speed::Low | Speed::Full => 8,
        Speed::High => 64,
        Speed::Super | Speed::SuperPlus => 512,
    }
}
