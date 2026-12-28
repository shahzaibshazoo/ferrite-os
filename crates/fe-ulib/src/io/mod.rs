//! Reading and writing. The traits and types follow `std::io`, with
//! [`Errno`] as the error.
//!
//! Where `std` reports an error kind that is not an error number, these are
//! used: the end of input in [`Read::read_exact`] and a write that takes
//! nothing in [`Write::write_all`] are `EIO`, text that is not UTF-8 is
//! `EINVAL`.

mod buffered;
pub(crate) mod stdio;
#[cfg(test)]
mod tests;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use crate::poll::{AsFd, OwnedFd, RawFd};
use crate::{Errno, back};

pub use buffered::{BufReader, BufWriter, IntoInnerError, LineWriter};
#[doc(hidden)]
pub use stdio::{_eprint, _eprintln, _print, _println};
pub use stdio::{Stderr, StderrLock, Stdin, StdinLock, Stdout, StdoutLock, stderr, stdin, stdout};

/// The error of every operation: the kernel's error number.
pub type Error = Errno;
/// A result with an [`Error`].
pub type Result<T> = core::result::Result<T, Errno>;

/// Bytes moved at once by [`copy`].
const COPY_BUFFER: usize = 64 * 1024;

/// Let `read` collect bytes and append them to `text` if they are UTF-8, also
/// when it then failed.
fn append_text(
    text: &mut String,
    read: impl FnOnce(&mut Vec<u8>) -> Result<usize>,
) -> Result<usize> {
    // An empty string lends its memory, so that reading lines into the same
    // one again and again does not allocate.
    let direct = text.is_empty();
    let mut bytes = if direct {
        core::mem::take(text).into_bytes()
    } else {
        Vec::new()
    };
    let result = read(&mut bytes);
    if direct {
        match String::from_utf8(bytes) {
            Ok(new) => *text = new,
            Err(_) => return result.and(Err(Errno::EINVAL)),
        }
    } else {
        match core::str::from_utf8(&bytes) {
            Ok(new) => text.push_str(new),
            Err(_) => return result.and(Err(Errno::EINVAL)),
        }
    }
    result
}

/// A source of bytes.
pub trait Read {
    /// Read at most `buf.len()` bytes. 0 means the end.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize>;

    /// Append everything up to the end to `buf`.
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize> {
        let start = buf.len();
        let reserved = buf.capacity();
        let mut step = 4 * 1024;
        loop {
            let filled = buf.len();
            // A caller who reserved exactly the right size must not pay for a
            // larger buffer only to learn that this is the end.
            if filled == reserved && reserved > start {
                let mut probe = [0; 32];
                match self.read(&mut probe) {
                    Ok(0) => return Ok(filled - start),
                    Ok(n) => {
                        let got = &probe[..n.min(probe.len())];
                        buf.try_reserve(got.len()).map_err(|_| Errno::ENOMEM)?;
                        buf.extend_from_slice(got);
                    }
                    Err(Errno::EINTR) => {}
                    Err(e) => return Err(e),
                }
                continue;
            }
            if filled == buf.capacity() {
                buf.try_reserve(step).map_err(|_| Errno::ENOMEM)?;
            }
            let want = (buf.capacity() - filled).min(step);
            buf.resize(filled + want, 0);
            match self.read(&mut buf[filled..]) {
                Ok(n) => {
                    buf.truncate(filled + n.min(want));
                    if n == 0 {
                        return Ok(buf.len() - start);
                    }
                    if n == step {
                        step = (step * 2).min(1024 * 1024);
                    }
                }
                Err(e) => {
                    buf.truncate(filled);
                    if e != Errno::EINTR {
                        return Err(e);
                    }
                }
            }
        }
    }

    /// Append everything up to the end to `buf`. Nothing is appended if the
    /// bytes are not UTF-8. After an error, what had arrived is in `buf`.
    fn read_to_string(&mut self, buf: &mut String) -> Result<usize> {
        append_text(buf, |bytes| self.read_to_end(bytes))
    }

    /// Fill `buf` completely.
    fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            match self.read(buf) {
                Ok(0) => return Err(Errno::EIO),
                Ok(n) => buf = &mut buf[n..],
                Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Borrow the reader, to hand it to an adapter and keep using it.
    fn by_ref(&mut self) -> &mut Self
    where
        Self: Sized,
    {
        self
    }

    /// One byte at a time. Use a buffered reader for this.
    fn bytes(self) -> Bytes<Self>
    where
        Self: Sized,
    {
        Bytes { inner: self }
    }

    /// At most `limit` bytes of this reader.
    fn take(self, limit: u64) -> Take<Self>
    where
        Self: Sized,
    {
        Take { inner: self, limit }
    }

    /// This reader and then `next`.
    fn chain<R: Read>(self, next: R) -> Chain<Self, R>
    where
        Self: Sized,
    {
        Chain {
            first: self,
            second: next,
            done_first: false,
        }
    }
}

/// A sink of bytes.
pub trait Write {
    /// Write some of `buf` and say how much.
    fn write(&mut self, buf: &[u8]) -> Result<usize>;

    /// Push buffered bytes on.
    fn flush(&mut self) -> Result<()>;

    /// Write all of `buf`.
    fn write_all(&mut self, mut buf: &[u8]) -> Result<()> {
        while !buf.is_empty() {
            match self.write(buf) {
                Ok(0) => return Err(Errno::EIO),
                Ok(n) => buf = &buf[n.min(buf.len())..],
                Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The support of `write!` and `writeln!`.
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        struct Adapter<'a, W: ?Sized> {
            inner: &'a mut W,
            error: Option<Errno>,
        }
        impl<W: Write + ?Sized> fmt::Write for Adapter<'_, W> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                self.inner.write_all(s.as_bytes()).map_err(|e| {
                    self.error = Some(e);
                    fmt::Error
                })
            }
        }
        let mut adapter = Adapter {
            inner: self,
            error: None,
        };
        match fmt::write(&mut adapter, args) {
            Ok(()) => Ok(()),
            // Without a write error it was a `Display` that failed.
            Err(_) => Err(adapter.error.unwrap_or(Errno::EINVAL)),
        }
    }

    /// Borrow the writer, to hand it to an adapter and keep using it.
    fn by_ref(&mut self) -> &mut Self
    where
        Self: Sized,
    {
        self
    }
}

/// Where to move to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeekFrom {
    /// Bytes from the start.
    Start(u64),
    /// Bytes from the end, negative before it.
    End(i64),
    /// Bytes from here.
    Current(i64),
}

/// A position that can be moved.
pub trait Seek {
    /// Move and return the new position from the start.
    fn seek(&mut self, to: SeekFrom) -> Result<u64>;

    /// Back to the start.
    fn rewind(&mut self) -> Result<()> {
        self.seek(SeekFrom::Start(0)).map(drop)
    }

    /// The current position.
    fn stream_position(&mut self) -> Result<u64> {
        self.seek(SeekFrom::Current(0))
    }
}

/// A reader with its own buffer.
pub trait BufRead: Read {
    /// The buffered bytes, reading more if there are none. Empty at the end.
    fn fill_buf(&mut self) -> Result<&[u8]>;

    /// Mark `n` bytes of the buffer as used.
    fn consume(&mut self, n: usize);

    /// Append to `buf` up to and including the next `delimiter`, or up to the
    /// end. Returns the number of bytes, 0 at the end.
    fn read_until(&mut self, delimiter: u8, buf: &mut Vec<u8>) -> Result<usize> {
        let mut total = 0;
        loop {
            let (found, used) = {
                let available = match self.fill_buf() {
                    Ok(bytes) => bytes,
                    Err(Errno::EINTR) => continue,
                    Err(e) => return Err(e),
                };
                match available.iter().position(|&b| b == delimiter) {
                    Some(at) => {
                        buf.extend_from_slice(&available[..=at]);
                        (true, at + 1)
                    }
                    None => {
                        buf.extend_from_slice(available);
                        (false, available.len())
                    }
                }
            };
            self.consume(used);
            total += used;
            if found || used == 0 {
                return Ok(total);
            }
        }
    }

    /// Append the next line with its newline to `buf`. Returns 0 at the end.
    /// A line that is not UTF-8 is used up and reported as `EINVAL`. After an
    /// error, such as a time limit, the part of the line that had arrived is
    /// in `buf`.
    fn read_line(&mut self, buf: &mut String) -> Result<usize> {
        append_text(buf, |bytes| self.read_until(b'\n', bytes))
    }

    /// The parts between delimiters, without the delimiter.
    fn split(self, delimiter: u8) -> Split<Self>
    where
        Self: Sized,
    {
        Split {
            inner: self,
            delimiter,
        }
    }

    /// The lines, without `\n` or `\r\n`.
    fn lines(self) -> Lines<Self>
    where
        Self: Sized,
    {
        Lines { inner: self }
    }
}

/// See [`Read::bytes`].
#[derive(Debug)]
pub struct Bytes<R> {
    inner: R,
}

impl<R: Read> Iterator for Bytes<R> {
    type Item = Result<u8>;
    fn next(&mut self) -> Option<Result<u8>> {
        let mut byte = 0;
        loop {
            return match self.inner.read(core::slice::from_mut(&mut byte)) {
                Ok(0) => None,
                Ok(_) => Some(Ok(byte)),
                Err(Errno::EINTR) => continue,
                Err(e) => Some(Err(e)),
            };
        }
    }
}

/// See [`Read::take`].
#[derive(Debug)]
pub struct Take<R> {
    inner: R,
    limit: u64,
}

impl<R> Take<R> {
    /// How many bytes may still be read.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// The reader inside.
    pub fn into_inner(self) -> R {
        self.inner
    }

    fn cap(&self, len: usize) -> usize {
        usize::try_from(self.limit).map_or(len, |limit| limit.min(len))
    }
}

impl<R: Read> Read for Take<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let max = self.cap(buf.len());
        if max == 0 {
            return Ok(0);
        }
        let n = self.inner.read(&mut buf[..max])?.min(max);
        self.limit -= n as u64;
        Ok(n)
    }
}

impl<R: BufRead> BufRead for Take<R> {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        if self.limit == 0 {
            return Ok(&[]);
        }
        let limit = self.limit;
        let buf = self.inner.fill_buf()?;
        let max = usize::try_from(limit).map_or(buf.len(), |l| l.min(buf.len()));
        Ok(&buf[..max])
    }
    fn consume(&mut self, n: usize) {
        let n = self.cap(n);
        self.limit -= n as u64;
        self.inner.consume(n);
    }
}

/// See [`Read::chain`].
#[derive(Debug)]
pub struct Chain<A, B> {
    first: A,
    second: B,
    done_first: bool,
}

impl<A: Read, B: Read> Read for Chain<A, B> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if !self.done_first {
            match self.first.read(buf)? {
                0 if !buf.is_empty() => self.done_first = true,
                n => return Ok(n),
            }
        }
        self.second.read(buf)
    }
}

impl<A: BufRead, B: BufRead> BufRead for Chain<A, B> {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        if !self.done_first {
            if !self.first.fill_buf()?.is_empty() {
                return self.first.fill_buf();
            }
            self.done_first = true;
        }
        self.second.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        if self.done_first {
            self.second.consume(n);
        } else {
            self.first.consume(n);
        }
    }
}

/// See [`BufRead::split`].
#[derive(Debug)]
pub struct Split<B> {
    inner: B,
    delimiter: u8,
}

impl<B: BufRead> Iterator for Split<B> {
    type Item = Result<Vec<u8>>;
    fn next(&mut self) -> Option<Result<Vec<u8>>> {
        let mut part = Vec::new();
        match self.inner.read_until(self.delimiter, &mut part) {
            Ok(0) => None,
            Ok(_) => {
                if part.last() == Some(&self.delimiter) {
                    part.pop();
                }
                Some(Ok(part))
            }
            Err(e) => Some(Err(e)),
        }
    }
}

/// See [`BufRead::lines`].
#[derive(Debug)]
pub struct Lines<B> {
    inner: B,
}

impl<B: BufRead> Iterator for Lines<B> {
    type Item = Result<String>;
    fn next(&mut self) -> Option<Result<String>> {
        let mut line = String::new();
        match self.inner.read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => {
                if line.ends_with('\n') {
                    line.pop();
                    if line.ends_with('\r') {
                        line.pop();
                    }
                }
                Some(Ok(line))
            }
            Err(e) => Some(Err(e)),
        }
    }
}

impl<R: Read + ?Sized> Read for &mut R {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        (**self).read(buf)
    }
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize> {
        (**self).read_to_end(buf)
    }
}

impl<R: Read + ?Sized> Read for Box<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        (**self).read(buf)
    }
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize> {
        (**self).read_to_end(buf)
    }
}

impl<W: Write + ?Sized> Write for &mut W {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        (**self).write(buf)
    }
    fn flush(&mut self) -> Result<()> {
        (**self).flush()
    }
    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        (**self).write_all(buf)
    }
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        (**self).write_fmt(args)
    }
}

impl<W: Write + ?Sized> Write for Box<W> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        (**self).write(buf)
    }
    fn flush(&mut self) -> Result<()> {
        (**self).flush()
    }
    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        (**self).write_all(buf)
    }
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        (**self).write_fmt(args)
    }
}

impl<S: Seek + ?Sized> Seek for &mut S {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        (**self).seek(to)
    }
}

impl<S: Seek + ?Sized> Seek for Box<S> {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        (**self).seek(to)
    }
}

impl<B: BufRead + ?Sized> BufRead for &mut B {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        (**self).fill_buf()
    }
    fn consume(&mut self, n: usize) {
        (**self).consume(n)
    }
}

impl<B: BufRead + ?Sized> BufRead for Box<B> {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        (**self).fill_buf()
    }
    fn consume(&mut self, n: usize) {
        (**self).consume(n)
    }
}

impl Read for &[u8] {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = buf.len().min(self.len());
        buf[..n].copy_from_slice(&self[..n]);
        *self = &self[n..];
        Ok(n)
    }
}

impl BufRead for &[u8] {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        Ok(self)
    }
    fn consume(&mut self, n: usize) {
        *self = &self[n.min(self.len())..];
    }
}

impl Write for Vec<u8> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.try_reserve(buf.len()).map_err(|_| Errno::ENOMEM)?;
        self.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Writing into a fixed buffer stops when it is full.
impl Write for &mut [u8] {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let n = buf.len().min(self.len());
        let (head, tail) = core::mem::take(self).split_at_mut(n);
        head.copy_from_slice(&buf[..n]);
        *self = tail;
        Ok(n)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// A position inside a buffer in memory, which makes it readable, writable and
/// seekable.
#[derive(Debug, Default, Clone)]
pub struct Cursor<T> {
    inner: T,
    position: u64,
}

impl<T> Cursor<T> {
    /// Start at the beginning of `inner`.
    pub fn new(inner: T) -> Cursor<T> {
        Cursor { inner, position: 0 }
    }
    /// The position, which may be past the end.
    pub fn position(&self) -> u64 {
        self.position
    }
    /// Move to `position`.
    pub fn set_position(&mut self, position: u64) {
        self.position = position;
    }
    /// The buffer.
    pub fn get_ref(&self) -> &T {
        &self.inner
    }
    /// The buffer.
    pub fn get_mut(&mut self) -> &mut T {
        &mut self.inner
    }
    /// Take the buffer back.
    pub fn into_inner(self) -> T {
        self.inner
    }
}

impl<T: AsRef<[u8]>> Cursor<T> {
    fn rest(&self) -> &[u8] {
        let all = self.inner.as_ref();
        let at = usize::try_from(self.position).map_or(all.len(), |p| p.min(all.len()));
        &all[at..]
    }
}

impl<T: AsRef<[u8]>> Read for Cursor<T> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = self.rest().read(buf)?;
        self.position += n as u64;
        Ok(n)
    }
}

impl<T: AsRef<[u8]>> BufRead for Cursor<T> {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        Ok(self.rest())
    }
    fn consume(&mut self, n: usize) {
        self.position += n as u64;
    }
}

impl<T: AsRef<[u8]>> Seek for Cursor<T> {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        let (base, offset) = match to {
            SeekFrom::Start(n) => {
                self.position = n;
                return Ok(n);
            }
            SeekFrom::End(n) => (self.inner.as_ref().len() as u64, n),
            SeekFrom::Current(n) => (self.position, n),
        };
        self.position = base.checked_add_signed(offset).ok_or(Errno::EINVAL)?;
        Ok(self.position)
    }
}

/// Write into a vector at a position, growing it as needed.
fn write_into_vec(vec: &mut Vec<u8>, position: &mut u64, buf: &[u8]) -> Result<usize> {
    let at = usize::try_from(*position).map_err(|_| Errno::EFBIG)?;
    let end = at.checked_add(buf.len()).ok_or(Errno::EFBIG)?;
    if end > vec.len() {
        vec.try_reserve(end - vec.len())
            .map_err(|_| Errno::ENOMEM)?;
        vec.resize(end, 0);
    }
    vec[at..end].copy_from_slice(buf);
    *position = end as u64;
    Ok(buf.len())
}

impl Write for Cursor<Vec<u8>> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        write_into_vec(&mut self.inner, &mut self.position, buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl Write for Cursor<&mut Vec<u8>> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        write_into_vec(self.inner, &mut self.position, buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl Write for Cursor<&mut [u8]> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let len = self.inner.len();
        let at = usize::try_from(self.position).map_or(len, |p| p.min(len));
        let n = buf.len().min(len - at);
        self.inner[at..at + n].copy_from_slice(&buf[..n]);
        self.position += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// A reader with nothing in it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Empty;

/// A reader with nothing in it.
pub fn empty() -> Empty {
    Empty
}

impl Read for Empty {
    fn read(&mut self, _buf: &mut [u8]) -> Result<usize> {
        Ok(0)
    }
}

impl BufRead for Empty {
    fn fill_buf(&mut self) -> Result<&[u8]> {
        Ok(&[])
    }
    fn consume(&mut self, _n: usize) {}
}

/// A writer that throws everything away.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sink;

/// A writer that throws everything away.
pub fn sink() -> Sink {
    Sink
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Move everything from `reader` to `writer` and return the number of bytes.
/// The writer is not flushed.
pub fn copy<R: Read + ?Sized, W: Write + ?Sized>(reader: &mut R, writer: &mut W) -> Result<u64> {
    let mut buf = vec![0; COPY_BUFFER];
    let mut total = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => {
                writer.write_all(&buf[..n.min(COPY_BUFFER)])?;
                total += n as u64;
            }
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
}

/// Everything a reader has, as text.
pub fn read_to_string<R: Read>(mut reader: R) -> Result<String> {
    let mut text = String::new();
    reader.read_to_string(&mut text)?;
    Ok(text)
}

/// The reading end of a [`pipe`].
#[derive(Debug)]
pub struct PipeReader(OwnedFd);

/// The writing end of a [`pipe`].
#[derive(Debug)]
pub struct PipeWriter(OwnedFd);

/// A pipe: what is written to the writer comes out of the reader.
pub fn pipe() -> Result<(PipeReader, PipeWriter)> {
    let (read, write) = back::pipe(0)?;
    Ok((
        PipeReader(OwnedFd::new(read)),
        PipeWriter(OwnedFd::new(write)),
    ))
}

macro_rules! descriptor_end {
    ($name:ident) => {
        impl $name {
            /// A second handle for the same end.
            pub fn try_clone(&self) -> Result<$name> {
                self.0.try_clone().map($name)
            }
        }
        impl AsFd for $name {
            fn as_raw_fd(&self) -> RawFd {
                self.0.as_raw_fd()
            }
        }
        impl From<$name> for OwnedFd {
            fn from(end: $name) -> OwnedFd {
                end.0
            }
        }
        impl From<OwnedFd> for $name {
            fn from(fd: OwnedFd) -> $name {
                $name(fd)
            }
        }
    };
}
descriptor_end!(PipeReader);
descriptor_end!(PipeWriter);

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        back::read(self.0.as_raw_fd(), buf)
    }
}

impl Read for &PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        back::read(self.0.as_raw_fd(), buf)
    }
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        back::write(self.0.as_raw_fd(), buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl Write for &PipeWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        back::write(self.0.as_raw_fd(), buf)
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
