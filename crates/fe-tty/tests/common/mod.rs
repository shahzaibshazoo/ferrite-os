//! Helpers that drive a terminal the way a person and a program do.
#![allow(dead_code)]

use fe_abi::tty::Termios;
use fe_tty::{ReadOp, ReadStep, Tty};

pub fn tty() -> Tty {
    Tty::new().unwrap()
}

/// A terminal whose modes differ from the default ones.
pub fn tty_with(change: impl FnOnce(&mut Termios)) -> Tty {
    let mut t = tty();
    let mut modes = t.termios();
    change(&mut modes);
    let _ = t.set_termios(modes);
    t
}

/// Types all of `data` and fails if the terminal does not take it.
pub fn type_in(t: &mut Tty, data: &[u8]) {
    assert_eq!(t.input(data).value, data.len(), "input not accepted");
}

/// Everything the screen would get now.
pub fn screen(t: &mut Tty) -> Vec<u8> {
    let mut all = Vec::new();
    let mut buf = [0; 977];
    loop {
        let n = t.output(&mut buf).value;
        if n == 0 {
            return all;
        }
        all.extend_from_slice(&buf[..n]);
    }
}

/// One non blocking read. `None` when a program would have to wait.
pub fn read_up_to(t: &mut Tty, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0; len];
    let mut op = ReadOp::new(true);
    match t.read(&mut op, &mut buf, 0) {
        Ok(out) => match out.value {
            ReadStep::Done(n) => Some(buf[..n].to_vec()),
            ReadStep::Wait { .. } => panic!("a non blocking read waits"),
        },
        Err(fe_abi::Errno::EAGAIN) => None,
        Err(e) => panic!("read failed: {e}"),
    }
}

/// All reads that succeed without waiting. An end of file shows as an empty one.
pub fn reads(t: &mut Tty) -> Vec<Vec<u8>> {
    let mut all = Vec::new();
    while let Some(r) = read_up_to(t, 65536) {
        all.push(r);
        assert!(all.len() < 10_000, "reads never end");
    }
    all
}

/// A small random number generator, so that failures can be repeated.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}
