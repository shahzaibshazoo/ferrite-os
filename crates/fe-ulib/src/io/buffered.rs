//! Buffering on top of any reader or writer.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use super::{BufRead, Read, Result, Seek, SeekFrom, Write};
use crate::Errno;
use crate::poll::{AsFd, RawFd};

const DEFAULT_CAPACITY: usize = 8 * 1024;
const LINE_CAPACITY: usize = 1024;

/// Reads in large pieces and hands out small ones. See `std::io::BufReader`.
pub struct BufReader<R> {
    inner: R,
    buf: Box<[u8]>,
    /// The unread part of the buffer is `pos..filled`.
    pos: usize,
    filled: usize,
}

impl<R: Read> BufReader<R> {
    /// A buffered reader with the usual buffer size.
    pub fn new(inner: R) -> Self {
        Self::with_capacity(DEFAULT_CAPACITY, inner)
    }

    /// A buffered reader with a buffer of at least one byte.
    pub fn with_capacity(capacity: usize, inner: R) -> Self {
        BufReader {
            inner,
            buf: vec![0; capacity.max(1)].into_boxed_slice(),
            pos: 0,
            filled: 0,
        }
    }
}

impl<R> BufReader<R> {
    /// The reader inside.
    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    /// The reader inside. Reading from it directly skips the buffered bytes.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// Give up the buffering. Buffered bytes are lost.
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// The bytes that have been read but not handed out.
    pub fn buffer(&self) -> &[u8] {
        &self.buf[self.pos..self.filled]
    }
}

impl<R: Read> Read for BufReader<R> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        // A large read with an empty buffer needs no detour.
        if self.pos == self.filled && out.len() >= self.buf.len() {
            return self.inner.read(out);
        }
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }

    fn read_to_end(&mut self, out: &mut Vec<u8>) -> Result<usize> {
        let buffered = self.filled - self.pos;
        out.try_reserve(buffered).map_err(|_| Errno::ENOMEM)?;
        out.extend_from_slice(self.buffer());
        self.pos = self.filled;
        Ok(buffered + self.inner.read_to_end(out)?)
    }
}

impl<R: Read> BufRead for BufReader<R> {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        if self.pos == self.filled {
            let n = self.inner.read(&mut self.buf)?;
            self.pos = 0;
            self.filled = n.min(self.buf.len());
        }
        Ok(&self.buf[self.pos..self.filled])
    }

    fn consume(&mut self, n: usize) {
        self.pos = self.pos.saturating_add(n).min(self.filled);
    }
}

impl<R: Read + Seek> Seek for BufReader<R> {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        let to = match to {
            // The reader inside is ahead of us by what is still buffered.
            SeekFrom::Current(n) => SeekFrom::Current(
                n.checked_sub((self.filled - self.pos) as i64)
                    .ok_or(Errno::EINVAL)?,
            ),
            other => other,
        };
        let new = self.inner.seek(to)?;
        self.pos = 0;
        self.filled = 0;
        Ok(new)
    }
}

impl<R: AsFd> AsFd for BufReader<R> {
    fn as_raw_fd(&self) -> RawFd {
        self.inner.as_raw_fd()
    }
}

impl<R> fmt::Debug for BufReader<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BufReader({} buffered)", self.filled - self.pos)
    }
}

/// Collects small writes into large ones. See `std::io::BufWriter`. Call
/// [`Write::flush`] before dropping it to learn about errors.
pub struct BufWriter<W: Write> {
    /// `None` only while `into_inner` takes it out.
    inner: Option<W>,
    buf: Vec<u8>,
    capacity: usize,
}

/// `into_inner` could not write the rest of the buffer.
pub struct IntoInnerError<W>(W, Errno);

impl<W> IntoInnerError<W> {
    /// What went wrong.
    pub fn error(&self) -> Errno {
        self.1
    }
    /// The buffered writer, with the unwritten bytes still in it.
    pub fn into_inner(self) -> W {
        self.0
    }
}

impl<W> fmt::Debug for IntoInnerError<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IntoInnerError({:?})", self.1)
    }
}

impl<W> fmt::Display for IntoInnerError<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.1, f)
    }
}

impl<W> core::error::Error for IntoInnerError<W> {}

impl<W> From<IntoInnerError<W>> for Errno {
    fn from(e: IntoInnerError<W>) -> Errno {
        e.1
    }
}

impl<W: Write> BufWriter<W> {
    /// A buffered writer with the usual buffer size.
    pub fn new(inner: W) -> Self {
        Self::with_capacity(DEFAULT_CAPACITY, inner)
    }

    /// A buffered writer that holds up to `capacity` bytes.
    pub fn with_capacity(capacity: usize, inner: W) -> Self {
        BufWriter {
            inner: Some(inner),
            buf: Vec::with_capacity(capacity),
            capacity,
        }
    }

    /// The writer inside.
    pub fn get_ref(&self) -> &W {
        match &self.inner {
            Some(w) => w,
            None => unreachable!("BufWriter used after into_inner"),
        }
    }

    /// The writer inside. Writing to it directly gets ahead of the buffer.
    pub fn get_mut(&mut self) -> &mut W {
        match &mut self.inner {
            Some(w) => w,
            None => unreachable!("BufWriter used after into_inner"),
        }
    }

    /// The bytes not yet written.
    pub fn buffer(&self) -> &[u8] {
        &self.buf
    }

    /// Write the buffer out. What could not be written stays in it.
    fn drain(&mut self) -> Result<()> {
        let Some(inner) = self.inner.as_mut() else {
            return Ok(());
        };
        let mut done = 0;
        let result = loop {
            if done == self.buf.len() {
                break Ok(());
            }
            match inner.write(&self.buf[done..]) {
                Ok(0) => break Err(Errno::EIO),
                Ok(n) => done = done.saturating_add(n).min(self.buf.len()),
                Err(Errno::EINTR) => {}
                Err(e) => break Err(e),
            }
        };
        self.buf.drain(..done);
        result
    }

    /// Flush and return the writer inside.
    pub fn into_inner(mut self) -> core::result::Result<W, IntoInnerError<BufWriter<W>>> {
        if let Err(e) = self.drain() {
            return Err(IntoInnerError(self, e));
        }
        match self.inner.take() {
            Some(w) => Ok(w),
            None => unreachable!("BufWriter used after into_inner"),
        }
    }
}

impl<W: Write> Write for BufWriter<W> {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        if data.len() > self.capacity.saturating_sub(self.buf.len()) {
            self.drain()?;
        }
        if data.len() >= self.capacity {
            self.get_mut().write(data)
        } else {
            self.buf.extend_from_slice(data);
            Ok(data.len())
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.drain()?;
        self.get_mut().flush()
    }
}

impl<W: Write + Seek> Seek for BufWriter<W> {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        self.drain()?;
        self.get_mut().seek(to)
    }
}

impl<W: Write> Drop for BufWriter<W> {
    fn drop(&mut self) {
        // A drop cannot report anything. Callers who care flush first.
        let _ = self.drain();
    }
}

impl<W: Write> fmt::Debug for BufWriter<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BufWriter({} buffered)", self.buf.len())
    }
}

/// Buffers until a line is complete. See `std::io::LineWriter`.
#[derive(Debug)]
pub struct LineWriter<W: Write> {
    inner: BufWriter<W>,
}

impl<W: Write> LineWriter<W> {
    /// A line buffered writer.
    pub fn new(inner: W) -> Self {
        Self::with_capacity(LINE_CAPACITY, inner)
    }

    /// A line buffered writer that holds up to `capacity` bytes of a line.
    pub fn with_capacity(capacity: usize, inner: W) -> Self {
        LineWriter {
            inner: BufWriter::with_capacity(capacity, inner),
        }
    }

    /// The writer inside.
    pub fn get_ref(&self) -> &W {
        self.inner.get_ref()
    }

    /// The writer inside.
    pub fn get_mut(&mut self) -> &mut W {
        self.inner.get_mut()
    }

    /// Flush and return the writer inside.
    pub fn into_inner(self) -> core::result::Result<W, IntoInnerError<BufWriter<W>>> {
        self.inner.into_inner()
    }
}

impl<W: Write> Write for LineWriter<W> {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        match data.iter().rposition(|&b| b == b'\n') {
            None => self.inner.write(data),
            Some(last) => {
                let (lines, rest) = data.split_at(last + 1);
                self.inner.write_all(lines)?;
                self.inner.flush()?;
                self.inner.write_all(rest)?;
                Ok(data.len())
            }
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.inner.flush()
    }
}
