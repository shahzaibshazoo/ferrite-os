//! SCSI command blocks and answers. SPC-4 and SBC-3.

use alloc::string::String;

pub const TEST_UNIT_READY: [u8; 6] = [0x00, 0, 0, 0, 0, 0];
pub const REQUEST_SENSE: [u8; 6] = [0x03, 0, 0, 0, SENSE_LEN as u8, 0];
pub const INQUIRY: [u8; 6] = [0x12, 0, 0, 0, INQUIRY_LEN as u8, 0];
/// All pages, header only: the write protect bit is in the header.
pub const MODE_SENSE_6: [u8; 6] = [0x1A, 0, 0x3F, 0, 4, 0];
pub const START_UNIT: [u8; 6] = [0x1B, 0, 0, 0, 1, 0];
pub const READ_CAPACITY_10: [u8; 10] = [0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0];
/// SERVICE ACTION IN with service action 0x10.
pub const READ_CAPACITY_16: [u8; 16] = [0x9E, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0];
/// Block 0 and a count of 0: the whole medium.
pub const SYNCHRONIZE_CACHE_10: [u8; 10] = [0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0];

pub const SENSE_LEN: usize = 18;
pub const INQUIRY_LEN: usize = 36;

/// Not a sense key of the standard: there was no sense data to read.
pub const KEY_UNKNOWN: u8 = 0xFF;
pub const KEY_NOT_READY: u8 = 2;
pub const KEY_MEDIUM_ERROR: u8 = 3;
pub const KEY_HARDWARE_ERROR: u8 = 4;
pub const KEY_ILLEGAL_REQUEST: u8 = 5;
pub const KEY_UNIT_ATTENTION: u8 = 6;
pub const KEY_DATA_PROTECT: u8 = 7;

pub const ASC_NOT_READY: u8 = 0x04;
pub const ASC_MEDIUM_CHANGED: u8 = 0x28;
pub const ASC_NO_MEDIUM: u8 = 0x3A;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sense {
    pub key: u8,
    pub asc: u8,
    pub ascq: u8,
}

/// Reads sense data in fixed (0x70, 0x71) or descriptor (0x72, 0x73) format.
///
/// Anything else gives [`KEY_UNKNOWN`]. It must not look like "no sense", which would
/// turn a failed write with all data moved into a success.
pub fn parse_sense(d: &[u8]) -> Sense {
    let at = |i: usize| d.get(i).copied().unwrap_or(0);
    let unknown = Sense {
        key: KEY_UNKNOWN,
        asc: 0,
        ascq: 0,
    };
    if d.len() < 3 {
        return unknown;
    }
    match at(0) & 0x7F {
        0x70 | 0x71 => Sense {
            key: at(2) & 0x0F,
            asc: at(12),
            ascq: at(13),
        },
        0x72 | 0x73 => Sense {
            key: at(1) & 0x0F,
            asc: at(2),
            ascq: at(3),
        },
        _ => unknown,
    }
}

/// Command block and its length for a transfer of `blocks` blocks at `lba`.
/// The 10 byte form is used where it can express the request.
pub fn read_write(write: bool, lba: u64, blocks: u32) -> ([u8; 16], usize) {
    let mut c = [0u8; 16];
    match u32::try_from(lba) {
        Ok(short) if blocks <= 0xFFFF && lba + blocks as u64 <= 1 << 32 => {
            c[0] = if write { 0x2A } else { 0x28 };
            c[2..6].copy_from_slice(&short.to_be_bytes());
            c[7..9].copy_from_slice(&(blocks as u16).to_be_bytes());
            (c, 10)
        }
        _ => {
            c[0] = if write { 0x8A } else { 0x88 };
            c[2..10].copy_from_slice(&lba.to_be_bytes());
            c[10..14].copy_from_slice(&blocks.to_be_bytes());
            (c, 16)
        }
    }
}

/// Printable text of an INQUIRY field.
pub fn text(d: &[u8]) -> String {
    let s: String = d
        .iter()
        .map(|&b| match b {
            0x20..=0x7E => b as char,
            _ => ' ',
        })
        .collect();
    String::from(s.trim())
}
