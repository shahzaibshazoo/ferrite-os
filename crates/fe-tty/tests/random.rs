//! Long random runs: nothing panics, the limits hold and no data is lost.

mod common;

use common::Rng;
use fe_abi::Errno;
use fe_abi::tty::{ECHO, Termios, WinSize};
use fe_tty::{ECHO_RESERVE, INPUT_MAX, OUTPUT_MAX, Pty, ReadOp, ReadStep};

/// Bytes that reach every branch of the line discipline.
fn chunk(rng: &mut Rng) -> Vec<u8> {
    const SPECIAL: &[u8] = &[
        3, 4, 8, 9, 10, 13, 17, 19, 21, 23, 26, 27, 28, 127, b'[', b']', 0, 0x80, 0xBF, 0xC3, 0xCC,
        0xE6, 0xF0, 0xFF, b' ', b'_', b'a',
    ];
    let len = match rng.below(20) {
        0 => rng.below(12_000),
        1 => rng.below(600),
        _ => 1 + rng.below(12),
    };
    let mostly = if rng.below(2) == 0 {
        None
    } else {
        Some(rng.next() as u8)
    };
    (0..len)
        .map(|_| match (rng.below(4), mostly) {
            (0, _) => rng.next() as u8,
            (1, _) => SPECIAL[rng.below(SPECIAL.len())],
            (_, Some(b)) => b,
            (_, None) => b'a' + rng.below(26) as u8,
        })
        .collect()
}

fn modes(rng: &mut Rng) -> Termios {
    let mut m = Termios {
        iflag: rng.below(4) as u32,
        oflag: rng.below(2) as u32,
        lflag: rng.below(32) as u32,
        ..Termios::default()
    };
    if rng.below(4) == 0 {
        for c in &mut m.cc {
            *c = rng.next() as u8;
        }
    }
    m.cc[fe_abi::tty::VMIN] = rng.below(6) as u8;
    m.cc[fe_abi::tty::VTIME] = rng.below(3) as u8;
    m
}

#[test]
fn any_order_of_operations_is_safe_and_bounded() {
    for seed in 1..=60 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed));
        let mut p = Pty::new().unwrap();
        let mut op = ReadOp::new(false);
        let mut now = 0;
        let mut buf = vec![0; 20_000];
        for _ in 0..1500 {
            let len = rng.below(buf.len());
            let len = if rng.below(2) == 0 { len % 16 } else { len };
            match rng.below(16) {
                0..=3 => {
                    let data = chunk(&mut rng);
                    if let Ok(o) = p.master_write(&data) {
                        assert!(o.value <= data.len());
                        for s in o.effects.signals() {
                            assert!(s.group > 0 && s.signo > 0);
                        }
                    }
                }
                4..=5 => {
                    let data = chunk(&mut rng);
                    if let Ok(o) = p.terminal_write(&data) {
                        assert!(o.value <= data.len() && (o.value > 0 || data.is_empty()));
                    }
                }
                6..=7 => {
                    if let Ok(o) = p.master_read(&mut buf[..len]) {
                        assert!(o.value <= len);
                    }
                }
                8..=10 => {
                    now += rng.next() % 300_000_000;
                    if rng.below(3) == 0 {
                        op = ReadOp::new(rng.below(2) == 0);
                    }
                    if let Ok(o) = p.terminal_read(&mut op, &mut buf[..len], now)
                        && let ReadStep::Done(n) = o.value
                    {
                        assert!(n <= len);
                    }
                }
                11 => {
                    let _ = p.set_termios(modes(&mut rng));
                }
                12 => {
                    let _ = p.terminal_read_interrupted(&mut buf[..len]);
                    let _ = p.set_winsize(WinSize {
                        rows: rng.next() as u16,
                        cols: rng.next() as u16,
                        xpixel: 0,
                        ypixel: 0,
                    });
                }
                13 => {
                    let _ = p.acquire(rng.below(3) as i32, rng.below(3) as i32);
                    p.set_foreground(rng.below(4) as i32 - 1);
                }
                14 => {
                    if rng.below(2) == 0 {
                        let _ = p.open_terminal();
                    } else {
                        let _ = p.close_terminal();
                    }
                }
                _ => {
                    if rng.below(200) == 0 {
                        let _ = p.close_master();
                    }
                }
            }
            assert!(p.tty().bytes_ready() <= INPUT_MAX, "seed {seed}");
            assert!(p.master_bytes_ready() <= OUTPUT_MAX + ECHO_RESERVE);
            let _ = (p.master_poll(), p.terminal_poll());
        }
    }
}

/// With the modes that pass everything, what goes in at one end comes out at the
/// other, in order, however the calls are interleaved.
#[test]
fn raw_data_is_neither_lost_nor_changed_in_both_directions() {
    for seed in 1..=20 {
        let mut rng = Rng(0xD1B5_4A32_D192_ED03_u64.wrapping_mul(seed));
        let mut p = Pty::new().unwrap();
        p.open_terminal().unwrap();
        let _ = p.set_termios(Termios::raw());
        let (mut typed, mut read, mut printed, mut shown) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut buf = vec![0; 9000];
        for _ in 0..600 {
            let len = 1 + rng.below(buf.len() - 1);
            match rng.below(4) {
                0 => {
                    let data = chunk(&mut rng);
                    if let Ok(o) = p.master_write(&data) {
                        typed.extend_from_slice(&data[..o.value]);
                    }
                }
                1 => {
                    let data = chunk(&mut rng);
                    if let Ok(o) = p.terminal_write(&data) {
                        printed.extend_from_slice(&data[..o.value]);
                    }
                }
                2 => {
                    if let Ok(o) = p.master_read(&mut buf[..len]) {
                        shown.extend_from_slice(&buf[..o.value]);
                    }
                }
                _ => {
                    let mut op = ReadOp::new(true);
                    match p.terminal_read(&mut op, &mut buf[..len], 0) {
                        Ok(o) => {
                            if let ReadStep::Done(n) = o.value {
                                read.extend_from_slice(&buf[..n]);
                            }
                        }
                        Err(e) => assert_eq!(e, Errno::EAGAIN),
                    }
                }
            }
        }
        loop {
            let mut op = ReadOp::new(true);
            match p.terminal_read(&mut op, &mut buf, 0).map(|o| o.value) {
                Ok(ReadStep::Done(n)) if n > 0 => read.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        while let Ok(o) = p.master_read(&mut buf) {
            shown.extend_from_slice(&buf[..o.value]);
        }
        assert_eq!(read, typed, "seed {seed}");
        assert_eq!(shown, printed, "seed {seed}");
    }
}

/// In canonical mode without echo, every typed line is read back, whatever the
/// sizes of the writes and the reads.
#[test]
fn typed_lines_arrive_whole_and_in_order() {
    let mut rng = Rng(0xC0FF_EE11);
    let mut p = Pty::new().unwrap();
    p.open_terminal().unwrap();
    let mut m = Termios::default();
    m.lflag &= !ECHO;
    let _ = p.set_termios(m);

    let lines: Vec<Vec<u8>> = (0..3000)
        .map(|_| {
            let len = if rng.below(50) == 0 {
                rng.below(4000)
            } else {
                rng.below(40)
            };
            let mut line: Vec<u8> = (0..len).map(|_| b' ' + rng.below(95) as u8).collect();
            line.push(b'\n');
            line
        })
        .collect();
    let typed: Vec<u8> = lines.concat();
    let mut sent = 0;
    let mut got: Vec<Vec<u8>> = Vec::new();
    let mut part = Vec::new();
    let mut buf = [0; 5000];
    let mut most_waiting = 0;
    while got.len() < lines.len() {
        if sent < typed.len() {
            let end = typed.len().min(sent + 1 + rng.below(3000));
            match p.master_write(&typed[sent..end]) {
                Ok(o) => sent += o.value,
                Err(e) => assert_eq!(e, Errno::EAGAIN),
            }
        }
        most_waiting = most_waiting.max(p.tty().bytes_ready());
        if rng.below(3) != 0 {
            continue;
        }
        let mut op = ReadOp::new(true);
        let size = 1 + rng.below(buf.len() - 1);
        if let Ok(o) = p.terminal_read(&mut op, &mut buf[..size], 0)
            && let ReadStep::Done(n) = o.value
        {
            part.extend_from_slice(&buf[..n]);
            if part.last() == Some(&b'\n') {
                got.push(std::mem::take(&mut part));
            }
        }
    }
    assert_eq!(got, lines);
    assert!(most_waiting <= INPUT_MAX);
}
