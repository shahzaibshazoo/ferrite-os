//! Bytes on the socket: the header, strict reading and writing of values, and
//! putting messages back together from a stream.

use fe_ulib::io::Read;
use fe_ulib::prelude::*;
use fe_ulib::{Errno, Result};

use crate::Rect;

/// Bytes in front of every payload.
pub const HEADER_LEN: usize = 12;

/// The least a read from the socket asks for.
const CHUNK: usize = 16 * 1024;
/// The most one read asks for, so that one peer cannot keep the reader busy.
const CHUNK_MAX: usize = 64 * 1024;
/// With this much unread and a whole message waiting, reading pauses.
const HIGH_WATER: usize = 128 * 1024;
/// Buffers that grew beyond this are given back when empty.
const KEEP_CAPACITY: usize = 256 * 1024;

/// The decoded header of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub length: u32,
    pub kind: u16,
    pub window: u32,
}

impl Header {
    fn parse(bytes: &[u8]) -> Result<Header> {
        let mut r = Reader::new(bytes);
        let length = r.u32()?;
        let kind = r.u16()?;
        if r.u16()? != 0 {
            return Err(Errno::EPROTO);
        }
        let window = r.u32()?;
        Ok(Header {
            length,
            kind,
            window,
        })
    }
}

/// Split one whole message into its header and payload. Bytes that are not
/// exactly one message are refused.
pub(crate) fn split(message: &[u8]) -> Result<(Header, &[u8])> {
    let (head, payload) = message.split_at_checked(HEADER_LEN).ok_or(Errno::EPROTO)?;
    let header = Header::parse(head)?;
    if usize::try_from(header.length) != Ok(payload.len()) {
        return Err(Errno::EPROTO);
    }
    Ok((header, payload))
}

/// Append one message to `out`. `payload` writes the body. On an error `out`
/// is left as it was.
pub(crate) fn frame(
    out: &mut Vec<u8>,
    kind: u16,
    window: u32,
    max_payload: usize,
    payload: impl FnOnce(&mut Writer<'_>) -> Result<()>,
) -> Result<()> {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&[0; 2]);
    out.extend_from_slice(&window.to_le_bytes());
    let written = payload(&mut Writer { out }).and_then(|()| {
        let length = out.len() - start - HEADER_LEN;
        if length > max_payload {
            return Err(Errno::EMSGSIZE);
        }
        u32::try_from(length).map_err(|_| Errno::EMSGSIZE)
    });
    match written {
        Ok(length) => {
            out[start..start + 4].copy_from_slice(&length.to_le_bytes());
            Ok(())
        }
        Err(e) => {
            out.truncate(start);
            Err(e)
        }
    }
}

/// The longest start of `text` that fits into `max` bytes.
pub(crate) fn cut(text: &str, max: usize) -> &str {
    let mut n = text.len().min(max);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    &text[..n]
}

/// Writes the values of a payload.
pub(crate) struct Writer<'a> {
    out: &'a mut Vec<u8>,
}

impl Writer<'_> {
    pub fn u8(&mut self, v: u8) {
        self.out.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    /// A string that must not be changed: too long is an error.
    pub fn string(&mut self, s: &str, max: usize) -> Result<()> {
        if s.len() > max {
            return Err(Errno::EMSGSIZE);
        }
        self.u32(u32::try_from(s.len()).map_err(|_| Errno::EMSGSIZE)?);
        self.out.extend_from_slice(s.as_bytes());
        Ok(())
    }
    /// Text for people: too long is cut at a character boundary.
    pub fn text(&mut self, s: &str, max: usize) -> Result<()> {
        self.string(cut(s, max), max)
    }
    pub fn count(&mut self, n: usize, max: usize) -> Result<()> {
        if n > max {
            return Err(Errno::EMSGSIZE);
        }
        self.u32(u32::try_from(n).map_err(|_| Errno::EMSGSIZE)?);
        Ok(())
    }
    pub fn rects(&mut self, rects: &[Rect]) -> Result<()> {
        self.count(rects.len(), crate::MAX_RECTS)?;
        for r in rects {
            if r.w < 0
                || r.h < 0
                || r.x.checked_add(r.w).is_none()
                || r.y.checked_add(r.h).is_none()
            {
                return Err(Errno::EINVAL);
            }
            for v in [r.x, r.y, r.w, r.h] {
                self.i32(v);
            }
        }
        Ok(())
    }
}

/// Reads the values of a payload. Every failure is `EPROTO`.
pub(crate) struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, rest) = self.data.split_at_checked(n).ok_or(Errno::EPROTO)?;
        self.data = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Errno::EPROTO)
    }
    pub fn u8(&mut self) -> Result<u8> {
        self.array::<1>().map(|b| b[0])
    }
    pub fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_le_bytes)
    }
    pub fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_le_bytes)
    }
    pub fn u64(&mut self) -> Result<u64> {
        self.array().map(u64::from_le_bytes)
    }
    pub fn i32(&mut self) -> Result<i32> {
        self.array().map(i32::from_le_bytes)
    }
    pub fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Errno::EPROTO),
        }
    }
    pub fn string(&mut self, max: usize) -> Result<String> {
        let n = usize::try_from(self.u32()?).map_err(|_| Errno::EPROTO)?;
        if n > max {
            return Err(Errno::EPROTO);
        }
        let bytes = self.take(n)?;
        core::str::from_utf8(bytes)
            .map(String::from)
            .map_err(|_| Errno::EPROTO)
    }
    /// The length of a list whose items take at least `item` bytes each. It is
    /// checked against what is there before anything is allocated.
    pub fn count(&mut self, max: usize, item: usize) -> Result<usize> {
        let n = usize::try_from(self.u32()?).map_err(|_| Errno::EPROTO)?;
        if n > max || n.checked_mul(item).is_none_or(|b| b > self.data.len()) {
            return Err(Errno::EPROTO);
        }
        Ok(n)
    }
    pub fn rects(&mut self) -> Result<Vec<Rect>> {
        let n = self.count(crate::MAX_RECTS, 16)?;
        let mut rects = Vec::with_capacity(n);
        for _ in 0..n {
            let r = Rect {
                x: self.i32()?,
                y: self.i32()?,
                w: self.i32()?,
                h: self.i32()?,
            };
            if r.w < 0
                || r.h < 0
                || r.x.checked_add(r.w).is_none()
                || r.y.checked_add(r.h).is_none()
            {
                return Err(Errno::EPROTO);
            }
            rects.push(r);
        }
        Ok(rects)
    }
    /// Nothing may be left.
    pub fn finish(self) -> Result<()> {
        if self.data.is_empty() {
            Ok(())
        } else {
            Err(Errno::EPROTO)
        }
    }
}

/// Collects the bytes of a stream and hands out whole messages.
pub(crate) struct Assembler {
    /// Space for reading. It is zeroed once when it grows, not for every read,
    /// so that a peer that sends single bytes does not make us work much.
    buf: Vec<u8>,
    /// Where the next message starts.
    start: usize,
    /// Where the bytes that have arrived stop.
    end: usize,
    /// The payload limit of a message type, `None` for unknown types.
    limit: fn(u16) -> Option<usize>,
}

impl Assembler {
    pub fn new(limit: fn(u16) -> Option<usize>) -> Assembler {
        Assembler {
            buf: Vec::new(),
            start: 0,
            end: 0,
            limit,
        }
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.start..self.end]
    }

    /// The length of the next message with its header, once the header is
    /// there. A header that cannot be right is refused at once, so that a
    /// peer cannot make us buffer what we would not accept.
    fn next_length(&self) -> Result<Option<usize>> {
        let Some(head) = self.unread().get(..HEADER_LEN) else {
            return Ok(None);
        };
        let header = Header::parse(head)?;
        let max = (self.limit)(header.kind).ok_or(Errno::EPROTO)?;
        let length = usize::try_from(header.length).map_err(|_| Errno::EPROTO)?;
        if length > max {
            return Err(Errno::EPROTO);
        }
        Ok(Some(HEADER_LEN + length))
    }

    /// Whether [`Assembler::next_message`] has something to say.
    pub fn has_message(&self) -> bool {
        match self.next_length() {
            Ok(Some(n)) => self.unread().len() >= n,
            Ok(None) => false,
            Err(_) => true,
        }
    }

    pub fn next_message(&mut self) -> Result<Option<&[u8]>> {
        match self.next_length()? {
            Some(n) if self.unread().len() >= n => {
                let at = self.start;
                self.start += n;
                Ok(Some(&self.buf[at..at + n]))
            }
            _ => Ok(None),
        }
    }

    /// False while enough is waiting to be taken out.
    pub fn wants_bytes(&self) -> bool {
        self.unread().len() < HIGH_WATER || !self.has_message()
    }

    /// Read once from `source`. Returns how much came, 0 at the end.
    pub fn read_from(&mut self, source: &mut impl Read) -> Result<usize> {
        if self.start == self.end {
            (self.start, self.end) = (0, 0);
            if self.buf.len() > KEEP_CAPACITY {
                self.buf.truncate(CHUNK_MAX);
                self.buf.shrink_to_fit();
            }
        } else if self.start >= CHUNK {
            self.buf.copy_within(self.start..self.end, 0);
            (self.start, self.end) = (0, self.end - self.start);
        }
        let have = self.unread().len();
        let want = match self.next_length() {
            Ok(Some(n)) => n.saturating_sub(have).clamp(CHUNK, CHUNK_MAX),
            _ => CHUNK,
        };
        if self.buf.len() < self.end + want {
            self.buf.resize(self.end + want, 0);
        }
        let got = source.read(&mut self.buf[self.end..self.end + want])?;
        // A source that claims more than it was offered is not believed.
        self.end += got.min(want);
        Ok(got.min(want))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives out its bytes in pieces of one size.
    struct Pieces<'a>(&'a [u8], usize);

    impl Read for Pieces<'_> {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
            let n = self.0.len().min(self.1).min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    fn limit(kind: u16) -> Option<usize> {
        match kind {
            1 => Some(8),
            2 => Some(200_000),
            _ => None,
        }
    }

    fn message(kind: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        frame(&mut out, kind, 3, 1 << 20, |w| {
            payload.iter().for_each(|&b| w.u8(b));
            Ok(())
        })
        .unwrap();
        out
    }

    #[test]
    fn header_is_little_endian() {
        assert_eq!(
            message(0x0102, &[9, 8]),
            [2, 0, 0, 0, 2, 1, 0, 0, 3, 0, 0, 0, 9, 8]
        );
    }

    #[test]
    fn messages_come_out_whole_whatever_the_pieces_are() {
        let big: Vec<u8> = (0..150_000u32).map(|i| i as u8).collect();
        let mut stream = message(1, b"abc");
        stream.extend(message(2, &big));
        stream.extend(message(1, b""));
        for piece in [1, 7, 12, 13, 5000, 1 << 20] {
            let mut source = Pieces(&stream, piece);
            let mut a = Assembler::new(limit);
            let mut got = Vec::new();
            loop {
                while let Some(m) = a.next_message().unwrap() {
                    got.push(split(m).unwrap().1.to_vec());
                }
                if a.read_from(&mut source).unwrap() == 0 {
                    break;
                }
            }
            assert_eq!(got.len(), 3, "pieces of {piece}");
            assert_eq!(got[0], b"abc");
            assert_eq!(got[1], big);
            assert!(got[2].is_empty());
        }
    }

    #[test]
    fn a_bad_header_is_refused_before_the_payload_arrives() {
        let mut unknown = message(3, b"");
        unknown.truncate(HEADER_LEN);
        let mut long = message(1, &[0; 9]);
        long.truncate(HEADER_LEN);
        let mut reserved = message(1, b"");
        reserved[6] = 1;
        for bad in [unknown, long, reserved] {
            let mut a = Assembler::new(limit);
            a.read_from(&mut Pieces(&bad, 100)).unwrap();
            assert!(a.has_message());
            assert_eq!(a.next_message().err(), Some(Errno::EPROTO));
        }
    }

    #[test]
    fn split_wants_exactly_one_message() {
        let m = message(1, b"ab");
        assert!(split(&m).is_ok());
        assert!(split(&m[..m.len() - 1]).is_err());
        assert!(split(&m[..5]).is_err());
        let mut two = m.clone();
        two.push(0);
        assert!(split(&two).is_err());
    }

    #[test]
    fn a_failed_payload_leaves_nothing_behind() {
        let mut out = vec![1, 2, 3];
        let r = frame(&mut out, 1, 0, 100, |w| {
            w.u32(5);
            w.string("toolong", 3)
        });
        assert_eq!(r, Err(Errno::EMSGSIZE));
        assert_eq!(out, [1, 2, 3]);
        let r = frame(&mut out, 1, 0, 3, |w| {
            w.u32(5);
            Ok(())
        });
        assert_eq!(r, Err(Errno::EMSGSIZE));
        assert_eq!(out, [1, 2, 3]);
    }

    #[test]
    fn list_counts_are_checked_against_the_data() {
        let mut data = 1000u32.to_le_bytes().to_vec();
        data.extend([0; 16]);
        assert!(Reader::new(&data).count(10_000, 16).is_err());
        assert!(Reader::new(&data).count(10, 1).is_err());
        assert!(Reader::new(&u32::MAX.to_le_bytes()).rects().is_err());
    }

    #[test]
    fn text_is_cut_between_characters() {
        assert_eq!(cut("aé", 2), "a");
        assert_eq!(cut("aé", 3), "aé");
        assert_eq!(cut("", 0), "");
    }
}
