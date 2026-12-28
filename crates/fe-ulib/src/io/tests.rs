use super::*;
use crate::thread;
use alloc::string::ToString;
use alloc::vec::Vec;

/// Returns at most `step` bytes per read and reports `EINTR` every other call.
struct Stingy<'a> {
    data: &'a [u8],
    step: usize,
    interrupted: bool,
}

impl<'a> Stingy<'a> {
    fn new(data: &'a [u8], step: usize) -> Self {
        Stingy {
            data,
            step,
            interrupted: false,
        }
    }
}

impl Read for Stingy<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.interrupted = !self.interrupted;
        if self.interrupted {
            return Err(Errno::EINTR);
        }
        let n = self.step.min(buf.len()).min(self.data.len());
        buf[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

#[test]
fn whole_reads_survive_short_and_interrupted_reads() {
    let data = sample(100_000);
    for step in [1, 7, 4096, 100_000] {
        let mut out = Vec::new();
        assert_eq!(
            Stingy::new(&data, step).read_to_end(&mut out),
            Ok(data.len())
        );
        assert_eq!(out, data);
    }
    let mut exact = [0; 10];
    Stingy::new(&data, 3).read_exact(&mut exact).unwrap();
    assert_eq!(exact, data[..10]);
    assert_eq!(
        Stingy::new(&data[..5], 3).read_exact(&mut exact),
        Err(Errno::EIO)
    );
}

#[test]
fn an_exact_reservation_is_not_grown() {
    for len in [1, 31, 32, 33, 4096, 70_000] {
        let data = sample(len);
        let mut out = Vec::new();
        out.reserve_exact(len);
        let reserved = out.capacity();
        assert_eq!(Stingy::new(&data, 999).read_to_end(&mut out), Ok(len));
        assert_eq!((out.capacity(), &out), (reserved, &data), "length {len}");
    }
    // More than was reserved still arrives, behind what was there before.
    let data = sample(10_000);
    let mut out = Vec::with_capacity(100);
    out.extend_from_slice(b"before");
    assert_eq!(Stingy::new(&data, 7).read_to_end(&mut out), Ok(data.len()));
    assert_eq!((&out[..6], &out[6..]), (&b"before"[..], &data[..]));
}

#[test]
fn buffered_reading_at_odd_sizes() {
    let data = sample(5000);
    for capacity in [1, 2, 3, 7, 64, 4999, 5000, 5001] {
        for chunk in [1, 5, 63, 64, 65, 1000] {
            let mut r = BufReader::with_capacity(capacity, Stingy::new(&data, 13));
            let mut out = Vec::new();
            let mut buf = vec![0; chunk];
            loop {
                match r.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => out.extend_from_slice(&buf[..n]),
                    Err(Errno::EINTR) => {}
                    Err(e) => panic!("{e}"),
                }
            }
            assert_eq!(out, data, "capacity {capacity} chunk {chunk}");
        }
    }
}

#[test]
fn lines_across_buffer_borders() {
    let text = "first\nsecond line\r\n\nlast without newline";
    for capacity in 1..12 {
        let r = BufReader::with_capacity(capacity, Stingy::new(text.as_bytes(), 3));
        let lines: Result<Vec<String>> = r.lines().collect();
        assert_eq!(
            lines.unwrap(),
            ["first", "second line", "", "last without newline"]
        );
    }
    let parts: Vec<_> = BufRead::split(&b"a::b:"[..], b':')
        .map(Result::unwrap)
        .collect();
    assert_eq!(parts, [b"a".to_vec(), Vec::new(), b"b".to_vec()]);
}

#[test]
fn text_that_is_not_utf8_is_refused_and_not_appended() {
    let mut s = String::from("kept");
    assert_eq!(
        (&b"ok\xff\n"[..]).read_to_string(&mut s),
        Err(Errno::EINVAL)
    );
    let mut r = &b"bad\xff\ngood\n"[..];
    assert_eq!(r.read_line(&mut s), Err(Errno::EINVAL));
    assert_eq!(s, "kept");
    assert_eq!(r.read_line(&mut s), Ok(5));
    assert_eq!(s, "keptgood\n");
}

/// Takes a few bytes at a time and can be told to fail.
#[derive(Default)]
struct Sluggish {
    data: Vec<u8>,
    writes: usize,
    flushes: usize,
    room: Option<usize>,
}

impl Write for Sluggish {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.writes += 1;
        let mut n = buf.len().min(5);
        if let Some(room) = self.room {
            n = n.min(room - self.data.len());
            if n == 0 {
                return Err(Errno::ENOSPC);
            }
        }
        self.data.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

#[test]
fn buffered_writing_keeps_order_and_content() {
    let data = sample(3000);
    for capacity in [0, 1, 4, 64, 3000, 8192] {
        let mut w = BufWriter::with_capacity(capacity, Sluggish::default());
        for chunk in data.chunks(37) {
            w.write_all(chunk).unwrap();
        }
        let inner = w.into_inner().unwrap();
        assert_eq!(inner.data, data, "capacity {capacity}");
    }
}

#[test]
fn buffered_writer_flushes_on_drop_and_keeps_what_failed() {
    let mut target = Sluggish::default();
    {
        let mut w = BufWriter::new(&mut target);
        let word = "two";
        write!(w, "{}-{word}", 1).unwrap();
        assert_eq!(w.get_ref().writes, 0);
    }
    assert_eq!(target.data, b"1-two");

    let mut full = Sluggish {
        room: Some(8),
        ..Sluggish::default()
    };
    let mut w = BufWriter::new(&mut full);
    w.write_all(b"0123456789").unwrap();
    assert_eq!(w.flush(), Err(Errno::ENOSPC));
    assert_eq!(w.buffer(), b"89");
    w.get_mut().room = None;
    w.flush().unwrap();
    drop(w);
    assert_eq!(full.data, b"0123456789");
}

#[test]
fn line_writer_flushes_up_to_the_last_newline() {
    let mut w = LineWriter::new(Sluggish::default());
    w.write_all(b"abc").unwrap();
    assert_eq!(w.get_ref().data, b"");
    w.write_all(b"def\ngh\nij").unwrap();
    assert_eq!(w.get_ref().data, b"abcdef\ngh\n");
    w.flush().unwrap();
    assert_eq!(w.get_ref().data, b"abcdef\ngh\nij");
}

#[test]
fn cursor_reads_writes_and_seeks() {
    let mut c = Cursor::new(Vec::new());
    c.write_all(b"hello world").unwrap();
    assert_eq!(c.seek(SeekFrom::End(-5)), Ok(6));
    let mut s = String::new();
    c.read_to_string(&mut s).unwrap();
    assert_eq!(s, "world");
    c.set_position(14);
    assert_eq!(c.read(&mut [0; 4]), Ok(0));
    c.write_all(b"!").unwrap();
    assert_eq!(c.get_ref(), b"hello world\0\0\0!");
    assert_eq!(c.seek(SeekFrom::Current(-100)), Err(Errno::EINVAL));

    let mut fixed = [0u8; 4];
    let mut c = Cursor::new(&mut fixed[..]);
    assert_eq!(c.write_all(b"abcdef"), Err(Errno::EIO));
    assert_eq!(&fixed, b"abcd");
}

#[test]
fn adapters_limit_and_join() {
    let mut s = String::new();
    (&b"abcdef"[..])
        .take(4)
        .chain(&b"XY"[..])
        .read_to_string(&mut s)
        .unwrap();
    assert_eq!(s, "abcdXY");
    let lines: Vec<_> = (&b"12\n34\n"[..])
        .take(4)
        .lines()
        .map(Result::unwrap)
        .collect();
    assert_eq!(lines, ["12", "3"]);
    let bytes: Result<Vec<u8>> = (&b"xy"[..]).bytes().collect();
    assert_eq!(bytes.unwrap(), b"xy");
}

#[test]
fn pipes_carry_data_between_threads() {
    let (mut reader, mut writer) = pipe().unwrap();
    let data = sample(300_000);
    let sent = data.clone();
    let t = thread::spawn(move || writer.write_all(&sent));
    let mut got = Vec::new();
    assert_eq!(reader.read_to_end(&mut got), Ok(data.len()));
    assert_eq!(got, data);
    t.join().unwrap().unwrap();
}

#[test]
fn writing_to_a_pipe_without_reader_is_an_error() {
    // The test harness ignores SIGPIPE, like a Ferrite program does.
    let (reader, mut writer) = pipe().unwrap();
    drop(reader);
    assert_eq!(writer.write_all(b"x"), Err(Errno::EPIPE));
}

#[test]
fn copy_moves_everything() {
    let data = sample(200_000);
    let mut out = Vec::new();
    assert_eq!(
        copy(&mut Stingy::new(&data, 1234), &mut out),
        Ok(data.len() as u64)
    );
    assert_eq!(out, data);
    assert_eq!(
        read_to_string(&b"text"[..]).map(|s| s.to_string()),
        Ok("text".into())
    );
}

/// Hands out its pieces one by one. An empty piece is a time limit running out.
struct Pieces(Vec<&'static [u8]>);

impl Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.0.is_empty() {
            return Ok(0);
        }
        let piece = self.0.remove(0);
        if piece.is_empty() {
            return Err(Errno::EAGAIN);
        }
        buf[..piece.len()].copy_from_slice(piece);
        Ok(piece.len())
    }
}

#[test]
fn a_line_that_is_cut_off_by_an_error_is_not_lost() {
    let mut reader = BufReader::new(Pieces([&b"hel"[..], b"", b"lo\nx"].into()));
    let mut line = String::from("> ");
    assert_eq!(reader.read_line(&mut line), Err(Errno::EAGAIN));
    assert_eq!(line, "> hel");
    assert_eq!(reader.read_line(&mut line), Ok(3));
    assert_eq!(line, "> hello\n");

    // Half a character is not text. What was there before stays.
    let mut reader = BufReader::new(Pieces([&b"\xc3"[..], b"", b"\xa9\n"].into()));
    let mut line = String::from("kept");
    assert_eq!(reader.read_line(&mut line), Err(Errno::EAGAIN));
    assert_eq!(line, "kept");

    let mut reader = BufReader::new(Pieces([&b"\xff\n"[..], b"ok\n"].into()));
    assert_eq!(reader.read_line(&mut line), Err(Errno::EINVAL));
    assert_eq!(line, "kept");
    assert_eq!(reader.read_line(&mut line), Ok(3));
    assert_eq!(line, "keptok\n");

    // The same for reading to the end.
    let mut text = String::from("a");
    let mut reader = Pieces([&b"bc"[..], b""].into());
    assert_eq!(reader.read_to_string(&mut text), Err(Errno::EAGAIN));
    assert_eq!(text, "abc");
    let mut reader = Pieces([&b"\xff"[..]].into());
    assert_eq!(reader.read_to_string(&mut text), Err(Errno::EINVAL));
    assert_eq!(text, "abc");
}
