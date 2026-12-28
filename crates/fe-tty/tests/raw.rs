//! Raw mode: bytes go straight through, `VMIN` and `VTIME` decide when a read
//! ends, and the modes can change while input waits.

mod common;

use common::*;
use fe_abi::Errno;
use fe_abi::fs::POLLIN;
use fe_abi::tty::{ECHO, ICANON, ISIG, Termios, VMIN, VTIME};
use fe_tty::{INPUT_MAX, ReadOp, ReadStep, Tty};

const T: u64 = 100_000_000;

fn raw(min: u8, time: u8) -> Tty {
    let mut t = tty();
    let mut modes = Termios::raw();
    modes.cc[VMIN] = min;
    modes.cc[VTIME] = time;
    let _ = t.set_termios(modes);
    t
}

fn step(t: &mut Tty, op: &mut ReadOp, len: usize, now: u64) -> (ReadStep, Vec<u8>) {
    let mut buf = vec![0; len];
    let step = t.read(op, &mut buf, now).unwrap().value;
    let got = match step {
        ReadStep::Done(n) => buf[..n].to_vec(),
        ReadStep::Wait { .. } => Vec::new(),
    };
    (step, got)
}

const FOREVER: ReadStep = ReadStep::Wait { deadline: None };

fn until(deadline: u64) -> ReadStep {
    ReadStep::Wait {
        deadline: Some(deadline),
    }
}

#[test]
fn every_byte_goes_through_unchanged() {
    let mut t = raw(1, 0);
    let all: Vec<u8> = (0..=255).collect();
    let out = t.input(&all);
    assert_eq!(out.value, 256);
    assert!(out.effects.terminal_readable);
    assert!(out.effects.signals().is_empty());
    assert_eq!(screen(&mut t), b"");
    assert_eq!(read_up_to(&mut t, 300).unwrap(), all);
    let _ = t.write(&all).unwrap();
    assert_eq!(screen(&mut t), all);
}

#[test]
fn minimum_without_time_waits_for_that_many_bytes() {
    let mut t = raw(3, 0);
    let mut op = ReadOp::new(false);
    assert_eq!(step(&mut t, &mut op, 10, 0).0, FOREVER);
    type_in(&mut t, b"ab");
    assert_eq!(t.poll() & POLLIN, 0, "poll counts VMIN");
    assert_eq!(step(&mut t, &mut op, 10, 0).0, FOREVER);
    type_in(&mut t, b"cd");
    assert_eq!(t.poll() & POLLIN, POLLIN);
    assert_eq!(step(&mut t, &mut op, 10, 0).1, b"abcd");
}

#[test]
fn a_small_buffer_lowers_the_minimum() {
    let mut t = raw(100, 0);
    type_in(&mut t, b"abc");
    let mut op = ReadOp::new(false);
    assert_eq!(step(&mut t, &mut op, 2, 0).1, b"ab");
}

#[test]
fn time_without_minimum_is_a_timeout_for_the_first_byte() {
    let mut t = raw(0, 5);
    let mut op = ReadOp::new(false);
    assert_eq!(step(&mut t, &mut op, 10, 1000).0, until(1000 + 5 * T));
    // A later call keeps the same deadline.
    assert_eq!(step(&mut t, &mut op, 10, 2 * T).0, until(1000 + 5 * T));
    assert_eq!(step(&mut t, &mut op, 10, 1000 + 5 * T).0, ReadStep::Done(0));

    let mut op = ReadOp::new(false);
    assert_eq!(step(&mut t, &mut op, 10, 0).0, until(5 * T));
    type_in(&mut t, b"x");
    assert_eq!(step(&mut t, &mut op, 10, T).1, b"x");
}

#[test]
fn neither_minimum_nor_time_never_waits() {
    let mut t = raw(0, 0);
    let mut op = ReadOp::new(false);
    assert_eq!(step(&mut t, &mut op, 10, 0).0, ReadStep::Done(0));
    assert_eq!(t.poll() & POLLIN, 0);
    type_in(&mut t, b"hi");
    assert_eq!(t.poll() & POLLIN, POLLIN);
    assert_eq!(step(&mut t, &mut op, 10, 0).1, b"hi");
}

#[test]
fn the_timer_between_bytes_starts_with_the_first_and_restarts_with_each() {
    let mut t = raw(5, 2);
    let mut op = ReadOp::new(false);
    // Nothing yet: no timer.
    assert_eq!(step(&mut t, &mut op, 10, 0).0, FOREVER);
    assert_eq!(step(&mut t, &mut op, 10, 100 * T).0, FOREVER);
    type_in(&mut t, b"a");
    assert_eq!(step(&mut t, &mut op, 10, 100 * T).0, until(102 * T));
    // Woken for no reason: the deadline stays.
    assert_eq!(step(&mut t, &mut op, 10, 101 * T).0, until(102 * T));
    type_in(&mut t, b"b");
    assert_eq!(step(&mut t, &mut op, 10, 101 * T).0, until(103 * T));
    assert_eq!(step(&mut t, &mut op, 10, 103 * T).1, b"ab");
    // With the minimum reached there is no wait at all.
    let mut op = ReadOp::new(false);
    type_in(&mut t, b"12345");
    assert_eq!(step(&mut t, &mut op, 10, 0).1, b"12345");
    // With short VTIME the terminal is readable from the first byte.
    type_in(&mut t, b"z");
    assert_eq!(t.poll() & POLLIN, POLLIN);
}

#[test]
fn non_blocking_reads() {
    for (min, time, empty) in [
        (0, 0, Ok(ReadStep::Done(0))),
        (0, 3, Err(Errno::EAGAIN)),
        (3, 0, Err(Errno::EAGAIN)),
        (3, 3, Err(Errno::EAGAIN)),
    ] {
        let mut t = raw(min, time);
        let mut op = ReadOp::new(true);
        let mut buf = [0; 8];
        assert_eq!(t.read(&mut op, &mut buf, 0).map(|o| o.value), empty);
        // What is there is returned, even when it is less than VMIN.
        type_in(&mut t, b"ab");
        assert_eq!(step(&mut t, &mut op, 8, 0).1, b"ab", "{min} {time}");
    }
}

#[test]
fn a_signal_during_a_wait_returns_what_has_arrived() {
    let mut t = raw(5, 0);
    let mut buf = [0; 16];
    assert_eq!(t.read_interrupted(&mut buf), None);
    type_in(&mut t, b"abc");
    assert_eq!(t.read_interrupted(&mut buf).unwrap().value, 3);
    assert_eq!(&buf[..3], b"abc");
    assert_eq!(t.bytes_ready(), 0);
    // A canonical line stays until it is complete.
    let mut t = tty();
    type_in(&mut t, b"abc");
    assert_eq!(t.read_interrupted(&mut buf), None);
}

#[test]
fn switching_to_raw_mode_hands_over_the_typed_line() {
    let mut t = tty();
    type_in(&mut t, b"one\ntwo");
    let effects = t.set_termios(Termios::raw());
    assert!(effects.terminal_readable);
    assert_eq!(t.bytes_ready(), 7);
    assert_eq!(reads(&mut t), [b"one\ntwo".to_vec()]);
}

#[test]
fn switching_to_canonical_mode_makes_one_line_of_what_waits() {
    let mut t = raw(1, 0);
    type_in(&mut t, b"one\ntwo");
    let _ = t.set_termios(Termios::default());
    assert_eq!(read_up_to(&mut t, 100).unwrap(), b"one\ntwo");
    assert_eq!(read_up_to(&mut t, 100), None);
    // With nothing waiting there is no line and no end of file.
    let _ = t.set_termios(Termios::raw());
    let _ = t.set_termios(Termios::default());
    assert_eq!(read_up_to(&mut t, 100), None);
}

#[test]
fn back_and_forth_loses_nothing() {
    let mut t = tty();
    type_in(&mut t, b"a\nb\n\x04c");
    let _ = t.set_termios(Termios::raw());
    type_in(&mut t, b"d");
    let _ = t.set_termios(Termios::default());
    type_in(&mut t, b"e\n");
    // The end of file mark is not data and disappears in raw mode.
    assert_eq!(reads(&mut t), [b"a\nb\ncd".to_vec(), b"e\n".to_vec()]);
}

#[test]
fn changing_other_modes_leaves_the_line_alone() {
    let mut t = tty();
    type_in(&mut t, b"ab\x04cd");
    let mut modes = t.termios();
    modes.lflag &= !(ECHO | ISIG);
    let _ = t.set_termios(modes);
    type_in(&mut t, b"\x7fe\n");
    assert_eq!(reads(&mut t), [b"ab".to_vec(), b"ce\n".to_vec()]);
}

#[test]
fn raw_mode_with_echo() {
    let mut t = tty_with(|m| m.lflag &= !ICANON);
    type_in(&mut t, b"a\x7f\x01\r\t\x04\n");
    // As recorded from Linux: a sent line feed shows as ^J.
    assert_eq!(screen(&mut t), b"a^?^A\r\n\t^D^J");
    assert_eq!(reads(&mut t), [b"a\x7f\x01\n\t\x04\n".to_vec()]);
}

#[test]
fn a_full_queue_holds_the_writer_back_and_loses_nothing() {
    let mut t = raw(1, 0);
    let data: Vec<u8> = (0..3 * INPUT_MAX).map(|i| (i % 251) as u8).collect();
    let mut sent = 0;
    let mut got = Vec::new();
    while got.len() < data.len() {
        let out = t.input(&data[sent..]);
        sent += out.value;
        if sent < data.len() {
            assert!(!t.input_room());
            assert_eq!(t.input(&data[sent..]).value, 0);
        }
        let mut op = ReadOp::new(true);
        let mut buf = [0; 3000];
        let out = t.read(&mut op, &mut buf, 0).unwrap();
        assert!(out.effects.master_writable);
        let ReadStep::Done(n) = out.value else {
            panic!("waits with data")
        };
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, data);
}
