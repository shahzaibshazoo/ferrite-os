//! Transfer request blocks, 6.4.

pub const TRB_SIZE: usize = 16;

#[derive(Clone, Copy, Default)]
pub struct Trb {
    pub param: u64,
    pub status: u32,
    pub control: u32,
}

impl Trb {
    pub fn kind(&self) -> u32 {
        (self.control >> 10) & 0x3F
    }
}

/// TRB type field of the control word, table 6-91.
pub const fn kind(k: u32) -> u32 {
    k << 10
}

pub const NORMAL: u32 = 1;
pub const SETUP: u32 = 2;
pub const DATA: u32 = 3;
pub const STATUS: u32 = 4;
pub const LINK: u32 = 6;
pub const ENABLE_SLOT: u32 = 9;
pub const DISABLE_SLOT: u32 = 10;
pub const ADDRESS_DEVICE: u32 = 11;
pub const CONFIGURE_ENDPOINT: u32 = 12;
pub const EVALUATE_CONTEXT: u32 = 13;
pub const RESET_ENDPOINT: u32 = 14;
pub const STOP_ENDPOINT: u32 = 15;
pub const SET_TR_DEQUEUE: u32 = 16;
pub const NO_OP_COMMAND: u32 = 23;
pub const TRANSFER_EVENT: u32 = 32;
pub const COMMAND_COMPLETION: u32 = 33;
pub const PORT_STATUS_CHANGE: u32 = 34;
pub const HOST_CONTROLLER_EVENT: u32 = 37;

pub const CYCLE: u32 = 1 << 0;
/// Toggle cycle, in a link TRB.
pub const TOGGLE: u32 = 1 << 1;
pub const ISP: u32 = 1 << 2;
pub const CHAIN: u32 = 1 << 4;
pub const IOC: u32 = 1 << 5;
pub const IDT: u32 = 1 << 6;
/// Transfer state preserve of Reset Endpoint.
pub const TSP: u32 = 1 << 9;
pub const DIR_IN: u32 = 1 << 16;

pub const fn slot_field(slot: u8) -> u32 {
    (slot as u32) << 24
}
pub const fn endpoint_field(dci: u8) -> u32 {
    (dci as u32) << 16
}

/// Completion codes, table 6-90, widened so that the driver can add its own.
pub mod code {
    pub const SUCCESS: u16 = 1;
    pub const DATA_BUFFER: u16 = 2;
    pub const BABBLE: u16 = 3;
    pub const TRANSACTION: u16 = 4;
    pub const TRB_ERROR: u16 = 5;
    pub const STALL: u16 = 6;
    pub const RESOURCE: u16 = 7;
    pub const BANDWIDTH: u16 = 8;
    pub const NO_SLOTS: u16 = 9;
    pub const SLOT_NOT_ENABLED: u16 = 11;
    pub const SHORT_PACKET: u16 = 13;
    pub const PARAMETER: u16 = 17;
    pub const EVENT_RING_FULL: u16 = 21;
    pub const STOPPED: u16 = 26;
    pub const STOPPED_LENGTH_INVALID: u16 = 27;
    pub const STOPPED_SHORT: u16 = 28;
    pub const SPLIT_TRANSACTION: u16 = 36;
    /// Not from the controller: it died or was stopped.
    pub const DEAD: u16 = 0x100;

    pub fn is_stopped(c: u16) -> bool {
        matches!(c, STOPPED | STOPPED_LENGTH_INVALID | STOPPED_SHORT)
    }
    /// Codes 224 to 255 are vendor specific information and count as success, 4.11.
    pub fn is_ok(c: u16) -> bool {
        c == SUCCESS || c == SHORT_PACKET || (224..=255).contains(&c)
    }
}
