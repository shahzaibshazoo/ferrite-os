//! The packed records that `READDIR` returns.

use fe_abi::fs::{DirentHeader, FileType};
use fe_abi::{Errno, Result};

/// One record, borrowed from the buffer it was read into.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Record<'a> {
    pub ino: u64,
    pub kind: Option<FileType>,
    pub name: &'a str,
    /// Where the next record starts.
    pub next: usize,
}

/// Read the record at `at`. Damaged records give EIO rather than a loop or a
/// read outside the buffer.
pub(crate) fn record(buf: &[u8], at: usize) -> Result<Record<'_>> {
    const HEADER: usize = size_of::<DirentHeader>();
    let rest = buf.get(at..).ok_or(Errno::EIO)?;
    let header = rest.get(..HEADER).ok_or(Errno::EIO)?;
    let mut ino = [0; 8];
    ino.copy_from_slice(&header[..8]);
    let rec_len = usize::from(u16::from_ne_bytes([header[8], header[9]]));
    let name_len = usize::from(u16::from_ne_bytes([header[10], header[11]]));
    if rec_len < HEADER || !rec_len.is_multiple_of(8) || rec_len > rest.len() {
        return Err(Errno::EIO);
    }
    let name = rest[..rec_len]
        .get(HEADER..HEADER + name_len)
        .ok_or(Errno::EIO)?;
    let name = core::str::from_utf8(name).map_err(|_| Errno::EIO)?;
    if name.is_empty() || name.contains(['/', '\0']) {
        return Err(Errno::EIO);
    }
    Ok(Record {
        ino: u64::from_ne_bytes(ino),
        kind: FileType::from_raw(header[12]),
        name,
        next: at + rec_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn pack(buf: &mut Vec<u8>, ino: u64, kind: u8, name: &str) {
        let rec_len = (16 + name.len()).next_multiple_of(8);
        let start = buf.len();
        buf.extend_from_slice(&ino.to_ne_bytes());
        buf.extend_from_slice(&(rec_len as u16).to_ne_bytes());
        buf.extend_from_slice(&(name.len() as u16).to_ne_bytes());
        buf.extend_from_slice(&[kind, 0, 0, 0]);
        buf.extend_from_slice(name.as_bytes());
        buf.resize(start + rec_len, 0);
    }

    #[test]
    fn reads_records_one_after_the_other() {
        let mut buf = Vec::new();
        pack(&mut buf, 7, 2, "dir");
        pack(&mut buf, 9, 1, "a long file name.txt");
        let first = record(&buf, 0).unwrap();
        assert_eq!(
            (first.ino, first.kind, first.name),
            (7, Some(FileType::Dir), "dir")
        );
        let second = record(&buf, first.next).unwrap();
        assert_eq!((second.ino, second.name), (9, "a long file name.txt"));
        assert_eq!(second.next, buf.len());
    }

    #[test]
    fn damaged_records_are_errors() {
        let mut good = Vec::new();
        pack(&mut good, 1, 1, "x");
        for cut in 0..good.len() {
            assert_eq!(record(&good[..cut], 0), Err(Errno::EIO), "cut at {cut}");
        }
        let change = |at: usize, value: u16| {
            let mut bad = good.clone();
            bad[at..at + 2].copy_from_slice(&value.to_ne_bytes());
            record(&bad, 0).map(|r| r.next)
        };
        assert_eq!(change(8, 0), Err(Errno::EIO), "zero length would loop");
        assert_eq!(change(8, 20), Err(Errno::EIO), "not a multiple of 8");
        assert_eq!(change(8, 4096), Err(Errno::EIO), "past the buffer");
        assert_eq!(change(10, 9), Err(Errno::EIO), "name past the record");
        assert_eq!(change(10, 0), Err(Errno::EIO), "empty name");
        let mut slash = good.clone();
        slash[16] = b'/';
        assert_eq!(record(&slash, 0), Err(Errno::EIO));
        assert_eq!(record(&good, 1000), Err(Errno::EIO));
    }
}
