//! The data types of RFC 4251 section 5.

use alloc::vec::Vec;

use crate::Error;

/// Reads fields from the front of a message. Every read is bounds checked.
#[derive(Clone, Copy)]
pub(crate) struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data }
    }

    /// Everything that has not been read.
    pub fn rest(&self) -> &'a [u8] {
        self.data
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (head, tail) = self.data.split_at_checked(n).ok_or(Error::Malformed)?;
        self.data = tail;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        self.bytes(N)?.try_into().map_err(|_| Error::Malformed)
    }

    pub fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.array::<1>()?[0])
    }

    pub fn boolean(&mut self) -> Result<bool, Error> {
        Ok(self.u8()? != 0)
    }

    pub fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    /// A length followed by that many bytes.
    pub fn string(&mut self) -> Result<&'a [u8], Error> {
        let len = self.u32()? as usize;
        self.bytes(len)
    }

    /// A string that has to be valid UTF-8.
    pub fn utf8(&mut self) -> Result<&'a str, Error> {
        core::str::from_utf8(self.string()?).map_err(|_| Error::Malformed)
    }

    /// A non-negative integer, returned without leading zero bytes.
    pub fn mpint(&mut self) -> Result<&'a [u8], Error> {
        let raw = self.string()?;
        if raw.first().is_some_and(|b| b & 0x80 != 0) {
            return Err(Error::Malformed);
        }
        Ok(strip_zeros(raw))
    }

    /// Fails when bytes are left over.
    pub fn end(&self) -> Result<(), Error> {
        if self.data.is_empty() {
            Ok(())
        } else {
            Err(Error::Malformed)
        }
    }
}

pub(crate) fn strip_zeros(mut bytes: &[u8]) -> &[u8] {
    while let Some((0, rest)) = bytes.split_first() {
        bytes = rest;
    }
    bytes
}

/// Appends SSH data types to a buffer.
pub(crate) trait Put {
    fn put_u8(&mut self, value: u8);
    fn put_bool(&mut self, value: bool);
    fn put_u32(&mut self, value: u32);
    fn put_bytes(&mut self, value: &[u8]);
    fn put_string(&mut self, value: impl AsRef<[u8]>);
    /// `value` is a non-negative integer in big endian order.
    fn put_mpint(&mut self, value: &[u8]);
    fn put_name_list(&mut self, names: &[&str]);
}

impl Put for Vec<u8> {
    fn put_u8(&mut self, value: u8) {
        self.push(value);
    }

    fn put_bool(&mut self, value: bool) {
        self.push(u8::from(value));
    }

    fn put_u32(&mut self, value: u32) {
        self.extend_from_slice(&value.to_be_bytes());
    }

    fn put_bytes(&mut self, value: &[u8]) {
        self.extend_from_slice(value);
    }

    fn put_string(&mut self, value: impl AsRef<[u8]>) {
        let value = value.as_ref();
        // Nothing this crate builds comes near 4 GiB.
        self.put_u32(value.len() as u32);
        self.put_bytes(value);
    }

    fn put_mpint(&mut self, value: &[u8]) {
        let value = strip_zeros(value);
        let pad = value.first().is_some_and(|b| b & 0x80 != 0);
        self.put_u32((value.len() + usize::from(pad)) as u32);
        if pad {
            self.put_u8(0);
        }
        self.put_bytes(value);
    }

    fn put_name_list(&mut self, names: &[&str]) {
        self.put_string(names.join(","));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn mpint_examples_from_rfc4251() {
        for (value, encoded) in [
            (&[][..], &[0, 0, 0, 0][..]),
            (
                &[0x09, 0xa3, 0x78, 0xf9, 0xb2, 0xe3, 0x32, 0xa7],
                &[0, 0, 0, 8, 0x09, 0xa3, 0x78, 0xf9, 0xb2, 0xe3, 0x32, 0xa7],
            ),
            (&[0x80], &[0, 0, 0, 2, 0, 0x80]),
            (&[0, 0, 1], &[0, 0, 0, 1, 1]),
        ] {
            let mut out = Vec::new();
            out.put_mpint(value);
            assert_eq!(out, encoded);
            assert_eq!(Reader::new(&out).mpint().unwrap(), strip_zeros(value));
        }
    }

    #[test]
    fn negative_mpint_is_refused() {
        let data = [0, 0, 0, 1, 0xff];
        assert_eq!(Reader::new(&data).mpint(), Err(Error::Malformed));
    }

    #[test]
    fn short_reads_fail() {
        let data = vec![0, 0, 0, 5, 1, 2];
        assert!(Reader::new(&data).string().is_err());
        assert!(Reader::new(&data[..3]).u32().is_err());
        assert!(Reader::new(&[0xff, 0xff, 0xff, 0xff]).string().is_err());
    }
}
