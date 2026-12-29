//! Pseudo terminals: both ends, readiness, back pressure and hang up.

mod common;

use common::Rng;
use fe_abi::Errno;
use fe_abi::fs::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use fe_abi::process::{SIGCONT, SIGHUP, SIGINT, SIGQUIT, SIGTSTP, SIGWINCH};
use fe_abi::tty::{ECHO, IXON, ONLCR, Termios, VMIN, WinSize};
use fe_tty::{ECHO_RESERVE, INPUT_MAX, LINES_MAX, OUTPUT_MAX, Pty, ReadOp, ReadStep, Signal};

fn pty() -> Pty {
    let mut p = Pty::new().unwrap();
    p.open_terminal().unwrap();
    p
}

/// A terminal on which Ctrl-S and Ctrl-Q work.
fn flow_pty() -> Pty {
    let mut p = pty();
    let mut modes = p.termios();
    modes.iflag |= IXON;
    let _ = p.set_termios(modes);
    p
}

fn master_read(p: &mut Pty) -> Result<Vec<u8>, Errno> {
    let mut all = Vec::new();
    let mut buf = [0; 4096];
    loop {
        match p.master_read(&mut buf) {
            Ok(o) => all.extend_from_slice(&buf[..o.value]),
            Err(e) if all.is_empty() => return Err(e),
            Err(_) => return Ok(all),
        }
    }
}

fn terminal_read(p: &mut Pty) -> Result<Vec<u8>, Errno> {
    let mut buf = [0; 4096];
    let mut op = ReadOp::new(true);
    match p.terminal_read(&mut op, &mut buf, 0)?.value {
        ReadStep::Done(n) => Ok(buf[..n].to_vec()),
        ReadStep::Wait { .. } => panic!("a non blocking read waits"),
    }
}

fn send(p: &mut Pty, data: &[u8]) {
    assert_eq!(p.master_write(data).unwrap().value, data.len());
}

fn print(p: &mut Pty, data: &[u8]) {
    assert_eq!(p.terminal_write(data).unwrap().value, data.len());
}

fn signals(list: &[(i32, i32)]) -> Vec<Signal> {
    list.iter()
        .map(|&(group, signo)| Signal { group, signo })
        .collect()
}

#[test]
fn a_new_pty_is_quiet() {
    let mut p = Pty::new().unwrap();
    assert_eq!(master_read(&mut p), Err(Errno::EAGAIN), "not yet opened");
    assert_eq!(p.master_poll(), POLLOUT);
    p.open_terminal().unwrap();
    assert_eq!(p.terminal_poll(), POLLOUT);
    assert_eq!(p.master_poll(), POLLOUT);
    assert_eq!(master_read(&mut p), Err(Errno::EAGAIN));
    assert_eq!(terminal_read(&mut p), Err(Errno::EAGAIN));
    assert!(!p.is_hung_up() && !p.is_closed());
}

#[test]
fn a_session_of_typing_and_printing() {
    let mut p = pty();
    let out = p.terminal_write(b"$ ").unwrap();
    assert!(out.effects.master_readable);
    assert_eq!(p.master_poll(), POLLIN | POLLOUT);
    assert_eq!(p.master_bytes_ready(), 2);
    assert_eq!(master_read(&mut p).unwrap(), b"$ ");

    let out = p.master_write(b"date\r").unwrap();
    assert!(out.effects.terminal_readable && out.effects.master_readable);
    assert_eq!(p.terminal_poll(), POLLIN | POLLOUT);
    assert_eq!(terminal_read(&mut p).unwrap(), b"date\n");
    print(&mut p, b"Monday\n");
    assert_eq!(master_read(&mut p).unwrap(), b"date\r\nMonday\r\n");
}

#[test]
fn signal_characters() {
    let mut p = pty();
    p.acquire(10, 10).unwrap();
    p.set_foreground(12);
    for (byte, signo, shown) in [(3, SIGINT, "^C"), (28, SIGQUIT, "^\\"), (26, SIGTSTP, "^Z")] {
        send(&mut p, b"done\ntyped");
        master_read(&mut p).unwrap();
        let out = p.master_write(&[byte]).unwrap();
        assert_eq!(out.effects.signals(), signals(&[(12, signo)]));
        assert_eq!(master_read(&mut p).unwrap(), shown.as_bytes());
        // All input is thrown away, whole lines too.
        assert_eq!(terminal_read(&mut p), Err(Errno::EAGAIN));
        send(&mut p, b"next\n");
        assert_eq!(terminal_read(&mut p).unwrap(), b"next\n");
        master_read(&mut p).unwrap();
    }
}

#[test]
fn a_signal_leaves_printed_output_alone() {
    let mut p = pty();
    p.acquire(10, 10).unwrap();
    print(&mut p, b"pending output\n");
    let _ = p.master_write(b"\x03").unwrap();
    assert_eq!(master_read(&mut p).unwrap(), b"pending output\r\n^C");
}

#[test]
fn a_signal_character_gets_through_a_full_queue_only_when_it_is_next() {
    let mut p = pty();
    p.acquire(10, 10).unwrap();
    let mut modes = Termios::default();
    modes.lflag &= !(ECHO | fe_abi::tty::ICANON);
    let _ = p.set_termios(modes);
    let data = vec![b'x'; INPUT_MAX + 10];
    assert_eq!(p.master_write(&data).unwrap().value, INPUT_MAX);
    assert_eq!(p.master_write(b"x").map(|o| o.value), Err(Errno::EAGAIN));
    assert_eq!(p.master_poll() & POLLOUT, 0);
    let out = p.master_write(b"\x03").unwrap();
    assert_eq!(out.effects.signals(), signals(&[(10, SIGINT)]));
    assert!(out.effects.master_writable);
    assert_eq!(p.master_poll() & POLLOUT, POLLOUT);
}

#[test]
fn many_lines_and_ends_of_file_are_bounded() {
    for byte in [b'\n', 4] {
        let mut p = pty();
        let data = vec![byte; LINES_MAX + 5];
        assert_eq!(p.master_write(&data).unwrap().value, LINES_MAX);
        assert_eq!(p.master_write(&data).map(|o| o.value), Err(Errno::EAGAIN));
        assert_eq!(p.master_poll() & POLLOUT, 0);
        master_read(&mut p).ok();
        terminal_read(&mut p).unwrap();
        assert_eq!(p.master_write(&data).unwrap().value, 1);
    }
}

#[test]
fn a_slow_master_holds_the_program_back() {
    let mut p = pty();
    let data: Vec<u8> = (0..100_000).map(|i| b'a' + (i % 26) as u8).collect();
    let mut rng = Rng(7);
    let mut sent = 0;
    let mut got = Vec::new();
    while got.len() < data.len() {
        while sent < data.len() {
            match p.terminal_write(&data[sent..]) {
                Ok(o) => sent += o.value,
                Err(Errno::EAGAIN) => break,
                Err(e) => panic!("{e}"),
            }
        }
        assert!(p.master_bytes_ready() <= OUTPUT_MAX);
        if sent < data.len() {
            assert_eq!(p.terminal_poll() & POLLOUT, 0);
        }
        let mut buf = [0; 700];
        let out = p.master_read(&mut buf[..1 + rng.below(699)]).unwrap();
        assert!(out.effects.terminal_writable);
        got.extend_from_slice(&buf[..out.value]);
    }
    assert_eq!(got, data);
    assert_eq!(p.terminal_poll() & POLLOUT, POLLOUT);
}

#[test]
fn echo_still_appears_while_output_is_full() {
    let mut p = pty();
    let fill = vec![b'.'; 2 * OUTPUT_MAX];
    assert_eq!(p.terminal_write(&fill).unwrap().value, OUTPUT_MAX);
    send(&mut p, b"hi\n");
    let screen = master_read(&mut p).unwrap();
    assert!(screen.ends_with(b".hi\r\n"));
    assert_eq!(terminal_read(&mut p).unwrap(), b"hi\n");

    // Endless typing with nobody reading the screen: the reserve runs out, the
    // input is still complete and the queue stays bounded.
    assert_eq!(p.terminal_write(&fill).unwrap().value, OUTPUT_MAX);
    let mut got = 0;
    for _ in 0..200 {
        send(&mut p, &[b'k'; 99]);
        send(&mut p, b"\n");
        got += terminal_read(&mut p).unwrap().len();
    }
    assert_eq!(got, 200 * 100);
    assert!(p.master_bytes_ready() <= OUTPUT_MAX + ECHO_RESERVE);
}

#[test]
fn newline_translation_off_needs_one_byte_of_room() {
    let mut p = pty();
    let mut modes = Termios::default();
    modes.oflag &= !ONLCR;
    let _ = p.set_termios(modes);
    let fill = vec![b'\n'; 2 * OUTPUT_MAX];
    assert_eq!(p.terminal_write(&fill).unwrap().value, OUTPUT_MAX);
}

#[test]
fn ctrl_s_stops_and_ctrl_q_continues() {
    let mut p = flow_pty();
    print(&mut p, b"before");
    send(&mut p, b"\x13");
    assert!(p.tty().is_stopped());
    assert_eq!(
        p.terminal_write(b"during").map(|o| o.value),
        Err(Errno::EAGAIN)
    );
    assert_eq!(p.terminal_poll(), 0);
    send(&mut p, b"typed");
    // What was printed before is delivered, the echo waits.
    assert_eq!(master_read(&mut p).unwrap(), b"before");
    assert_eq!(master_read(&mut p), Err(Errno::EAGAIN));
    assert_eq!(p.master_poll() & POLLIN, 0);
    let out = p.master_write(b"\x11").unwrap();
    assert!(out.effects.terminal_writable && out.effects.master_readable);
    assert_eq!(master_read(&mut p).unwrap(), b"typed");
    print(&mut p, b"after");
    send(&mut p, b"\n");
    assert_eq!(terminal_read(&mut p).unwrap(), b"typed\n");
}

#[test]
fn stopped_output_also_continues_after_a_signal_or_when_ixon_goes() {
    let mut p = flow_pty();
    send(&mut p, b"\x13");
    let out = p.master_write(b"\x03").unwrap();
    assert!(out.effects.terminal_writable);
    assert!(!p.tty().is_stopped());

    send(&mut p, b"\x13a");
    let mut modes = p.termios();
    modes.iflag &= !IXON;
    let out = p.set_termios(modes);
    assert!(out.terminal_writable);
    assert!(!p.tty().is_stopped());
    assert!(master_read(&mut p).unwrap().ends_with(b"a"));
    // Without IXON the two characters are ordinary input.
    send(&mut p, b"\x13\x11\n");
    assert_eq!(terminal_read(&mut p).unwrap(), b"a\x13\x11\n");
}

#[test]
fn without_ixon_the_flow_characters_are_input() {
    let mut p = pty();
    send(&mut p, b"\x13\x11\n");
    assert!(!p.tty().is_stopped());
    assert_eq!(terminal_read(&mut p).unwrap(), b"\x13\x11\n");
}

#[test]
fn window_size_changes_ask_for_sigwinch() {
    let mut p = pty();
    let size = WinSize {
        rows: 40,
        cols: 120,
        xpixel: 0,
        ypixel: 0,
    };
    // Nobody in the foreground: nothing to tell.
    assert!(p.set_winsize(size).is_empty());
    assert_eq!(p.winsize(), size);
    p.acquire(5, 5).unwrap();
    p.set_foreground(9);
    assert!(p.set_winsize(size).is_empty(), "same size");
    let effects = p.set_winsize(WinSize { rows: 41, ..size });
    assert_eq!(effects.signals(), signals(&[(9, SIGWINCH)]));
}

#[test]
fn closing_the_terminal_lets_the_master_read_the_rest_then_eio() {
    let mut p = pty();
    print(&mut p, b"bye\n");
    let effects = p.close_terminal();
    assert!(effects.master_readable && effects.master_writable);
    assert!(effects.signals().is_empty());
    assert_eq!(p.master_poll(), POLLIN | POLLOUT | POLLHUP);
    assert_eq!(master_read(&mut p).unwrap(), b"bye\r\n");
    assert_eq!(p.master_poll(), POLLOUT | POLLHUP);
    assert_eq!(master_read(&mut p), Err(Errno::EIO));
    // Linux still accepts typing, and a new open finds it.
    send(&mut p, b"later\n");
    p.open_terminal().unwrap();
    assert_eq!(p.master_poll() & POLLHUP, 0);
    assert_eq!(terminal_read(&mut p).unwrap(), b"later\n");
}

#[test]
fn only_the_last_close_of_the_terminal_hangs_up() {
    let mut p = pty();
    p.open_terminal().unwrap();
    assert!(p.close_terminal().is_empty());
    assert_eq!(master_read(&mut p), Err(Errno::EAGAIN));
    let _ = p.close_terminal();
    assert_eq!(master_read(&mut p), Err(Errno::EIO));
    // One close too many changes nothing.
    assert!(p.close_terminal().is_empty());
    p.open_terminal().unwrap();
    assert_eq!(master_read(&mut p), Err(Errno::EAGAIN));
}

#[test]
fn closing_the_terminal_while_stopped_releases_the_echo() {
    let mut p = flow_pty();
    send(&mut p, b"\x13abc");
    let _ = p.close_terminal();
    assert_eq!(master_read(&mut p).unwrap(), b"abc");
}

#[test]
fn closing_the_master_hangs_up_the_terminal() {
    let mut p = pty();
    p.acquire(20, 20).unwrap();
    p.set_foreground(33);
    send(&mut p, b"first\nsecond\npart");
    let effects = p.close_master();
    assert_eq!(
        effects.signals(),
        signals(&[(33, SIGHUP), (33, SIGCONT), (20, SIGHUP), (20, SIGCONT)])
    );
    assert!(effects.terminal_readable && effects.terminal_writable);
    assert!(p.is_hung_up() && !p.is_closed());
    assert!(p.close_master().is_empty());

    assert_eq!(p.terminal_poll(), POLLIN | POLLOUT | POLLERR | POLLHUP);
    assert_eq!(p.terminal_write(b"x").map(|o| o.value), Err(Errno::EIO));
    assert_eq!(p.open_terminal(), Err(Errno::EIO));
    assert_eq!(p.acquire(20, 20), Err(Errno::EIO));
    // Entered lines can still be read, the unfinished one is gone.
    assert_eq!(terminal_read(&mut p).unwrap(), b"first\n");
    assert_eq!(terminal_read(&mut p).unwrap(), b"second\n");
    assert_eq!(terminal_read(&mut p).unwrap(), b"");
    assert_eq!(terminal_read(&mut p).unwrap(), b"");

    let _ = p.close_terminal();
    assert!(p.is_closed());
}

#[test]
fn a_leader_in_the_foreground_is_told_once() {
    let mut p = pty();
    p.acquire(20, 20).unwrap();
    let effects = p.close_master();
    assert_eq!(effects.signals(), signals(&[(20, SIGHUP), (20, SIGCONT)]));
}

#[test]
fn raw_data_survives_the_close_of_the_master() {
    let mut p = pty();
    let mut modes = Termios::raw();
    modes.cc[VMIN] = 100;
    let _ = p.set_termios(modes);
    send(&mut p, b"tail");
    let mut op = ReadOp::new(false);
    let mut buf = [0; 100];
    let step = p.terminal_read(&mut op, &mut buf, 0).unwrap().value;
    assert_eq!(step, ReadStep::Wait { deadline: None });
    let _ = p.close_master();
    // The waiting read ends with what there is, then reports the end.
    let step = p.terminal_read(&mut op, &mut buf, 1).unwrap().value;
    assert_eq!(step, ReadStep::Done(4));
    let step = p.terminal_read(&mut op, &mut buf, 2).unwrap().value;
    assert_eq!(step, ReadStep::Done(0));
}

#[test]
fn resume_flushes_held_echo_units_atomically_in_order() {
    let mut p = pty();
    let mut modes = p.termios();
    modes.iflag |= IXON;
    let _ = p.set_termios(modes);

    // Fill output so only 1 byte remains in the echo reserve.
    let fill = vec![b'x'; OUTPUT_MAX];
    assert_eq!(p.terminal_write(&fill).unwrap().value, OUTPUT_MAX);
    // Stop output, then type a newline (needs 2 bytes with ONLCR) followed by 'a' (1 byte).
    send(&mut p, &[0x13]);
    // Fill output up to OUTPUT_MAX + ECHO_RESERVE - 1 via resume-free path? Instead
    // pause, queue ECHO_RESERVE - 1 single-byte echoes, then a newline, then 'z'.
    let pad = vec![b'a'; ECHO_RESERVE - 1];
    send(&mut p, &pad);
    // Resume flushes all pad bytes cleanly (ECHO_RESERVE - 1 bytes), leaving 1 byte free.
    send(&mut p, &[0x11]);
    // Pause again and type newline (2 bytes under ONLCR) then 'z' (1 byte).
    send(&mut p, &[0x13, b'\n', b'z', 0x11]);
    let mut all = Vec::new();
    let mut buf = [0u8; 8192];
    while let Ok(out) = p.master_read(&mut buf) {
        if out.value == 0 {
            break;
        }
        all.extend_from_slice(&buf[..out.value]);
    }
    // Newline could not fit in the single remaining reserve byte, so 'z' must not
    // jump ahead of it.
    assert_eq!(all.len(), OUTPUT_MAX + ECHO_RESERVE - 1);
    assert!(!all.ends_with(b"z"));
}
