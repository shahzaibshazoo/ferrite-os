//! The read-only image of the initial ramdisk, `system.img`.
//!
//! [`build`] makes an image on the development machine, [`Romfs`] reads one.
//!
//! # Format, version 1
//!
//! All numbers are little endian.
//!
//! ```text
//! header   64 bytes
//!            0  magic "FeRomfs\0"
//!            8  u32 version
//!           12  u32 number of inodes
//!           16  u32 number of directory entries
//!           20  u32 length of the string area
//!           24  u64 image size
//!           32  u64 offset of the first file data
//!           40  u32 CRC-32 of the metadata, this field counted as zero
//!           44  zero
//! inodes   40 bytes each, inode number 1 is the root directory
//!            0  u8 kind (1 file, 2 directory, 7 symbolic link), u8 zero, u16 mode
//!            4  u32 uid, u32 gid, u32 link count
//!           16  i64 modification time in nanoseconds since 1970
//!           24  u64 file: data offset. directory: first entry. link: string offset
//!           32  u64 file: size. directory: number of entries. link: length
//! entries  12 bytes each: u32 name offset, u16 name length, u16 zero, u32 inode
//! strings  names and link targets
//! data     every file starts on a 4 KiB boundary and is padded with zeros
//! ```
//!
//! The entries of one directory lie together, sorted by the bytes of the name,
//! and the directories take their ranges in the order of their inode numbers.
//!
//! The checksum covers header, inodes, entries and strings. File contents are
//! not checked.

mod read;
mod write;

pub use read::{Romfs, RomfsError};
pub use write::{BuildError, BuildErrorKind, Content, Entry, build};

const MAGIC: &[u8; 8] = b"FeRomfs\0";
const VERSION: u32 = 1;
const HEADER: usize = 64;
const INODE: usize = 40;
const DIRENT: usize = 12;
const ALIGN: usize = 4096;
/// Offset of the checksum in the header.
const CRC_AT: usize = 40;

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ (0xEDB8_8320 & (value & 1).wrapping_neg());
            bit += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
}

const CRC_TABLE: [u32; 256] = crc_table();

fn crc_update(crc: u32, data: &[u8]) -> u32 {
    data.iter().fold(crc, |crc, &b| {
        (crc >> 8) ^ CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize]
    })
}

/// CRC-32 of the metadata, which must reach at least to the end of the header.
fn checksum(metadata: &[u8]) -> u32 {
    let crc = crc_update(!0, &metadata[..CRC_AT]);
    let crc = crc_update(crc, &[0; 4]);
    !crc_update(crc, &metadata[CRC_AT + 4..])
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(!super::crc_update(!0, b"123456789"), 0xCBF4_3926);
    }
}
