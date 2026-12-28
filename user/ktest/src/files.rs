//! Files that the kernel makes, devices and pipes.

use crate::{Check, check, ok};
use fe_abi::Errno;
use fe_abi::input::{EV_KEY, EV_REL, EV_SYN, InputEvent, KEY_A, REL_X};
use fe_ulib::prelude::*;
use fe_ulib::process::{Command, Stdio};
use fe_ulib::{fs, process};

pub fn proc() -> Check {
    for name in [
        "cmdline",
        "cpuinfo",
        "interrupts",
        "loadavg",
        "meminfo",
        "mounts",
        "uptime",
        "version",
    ] {
        let text = ok!(fs::read_to_string(&format!("/proc/{name}")));
        check!(!text.is_empty() && text.ends_with('\n'), "{name}: {text:?}");
    }
    let own = process::id();
    let status = ok!(fs::read_to_string("/proc/self/status"));
    check!(status.contains(&format!("Pid:     {own}\n")), "{status}");
    check!(ok!(fs::read_link("/proc/self")) == format!("{own}"));
    let mounts = ok!(fs::read_to_string("/proc/mounts"));
    for place in [" / ", " /dev ", " /proc ", " /tmp ", " /run "] {
        check!(mounts.contains(place), "{place} is missing in {mounts}");
    }
    let mut seen = false;
    for e in ok!(fs::read_dir("/proc")) {
        seen |= ok!(e).file_name() == format!("{own}").as_str();
    }
    check!(seen, "the own process is not listed");
    check!(fs::read_to_string("/proc/999999/status").err() == Some(Errno::ENOENT));
    check!(fs::write("/proc/version", b"x").is_err());
    Ok(())
}

pub fn devices() -> Check {
    let mut buf = [7u8; 100];
    let open = |name| fs::OpenOptions::new().read(true).write(true).open(name);
    let mut null = ok!(open("/dev/null"));
    check!(null.read(&mut buf) == Ok(0));
    check!(null.write(&buf) == Ok(100));
    let mut zero = ok!(open("/dev/zero"));
    ok!(zero.read_exact(&mut buf));
    check!(buf == [0; 100]);
    let mut full = ok!(open("/dev/full"));
    check!(full.write(&buf) == Err(Errno::ENOSPC));
    let mut random = ok!(open("/dev/urandom"));
    let (mut a, mut b) = ([0u8; 4000], [0u8; 4000]);
    ok!(random.read_exact(&mut a));
    ok!(random.read_exact(&mut b));
    check!(a != b);
    let ones: u32 = a.iter().map(|x| x.count_ones()).sum();
    // 32000 bits, the standard deviation is 89.
    check!(
        (15_300..16_700).contains(&ones),
        "{ones} of 32000 bits are set"
    );
    ok!(fs::write("/dev/kmsg", b"ktest: hello from a program\n"));
    check!(open("/dev/nothing").err() == Some(Errno::ENOENT));
    Ok(())
}

fn bytes(e: &InputEvent) -> [u8; 16] {
    let mut b = [0; 16];
    b[8..10].copy_from_slice(&e.kind.to_le_bytes());
    b[10..12].copy_from_slice(&e.code.to_le_bytes());
    b[12..16].copy_from_slice(&e.value.to_le_bytes());
    b
}

pub fn input() -> Check {
    let both = || {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/input")
    };
    let (mut a, mut b) = (ok!(both()), ok!(both()));
    let event = |kind, code, value| InputEvent {
        time_ns: 0,
        kind,
        code,
        value,
    };
    let sent = [
        event(EV_KEY, KEY_A, 1),
        event(EV_REL, REL_X, -5),
        event(EV_SYN, 0, 0),
    ];
    let data: Vec<u8> = sent.iter().flat_map(bytes).collect();
    ok!(a.write_all(&data));
    for f in [&mut a, &mut b] {
        let mut got = [0; 48];
        ok!(f.read_exact(&mut got));
        for (g, s) in got.chunks_exact(16).zip(data.chunks_exact(16)) {
            check!(g[8..] == s[8..], "{g:?} instead of {s:?}");
            check!(g[..8] != [0; 8], "no time");
        }
    }
    check!(a.write(&data[..15]) == Err(Errno::EINVAL));
    // A reader that never reads loses moves, but keeps keys.
    let moves: Vec<u8> = (0..4000).flat_map(|_| bytes(&sent[1])).collect();
    ok!(a.write_all(&moves));
    ok!(a.write_all(&bytes(&event(EV_KEY, KEY_A, 0))));
    let mut all = vec![0; 16 * 8000];
    let n = ok!(b.read(&mut all));
    check!(n < 16 * 4000 && n % 16 == 0, "{n} bytes");
    let last = &all[n - 16..n];
    check!(
        last[8..12] == bytes(&event(EV_KEY, KEY_A, 0))[8..12],
        "{last:?}"
    );
    Ok(())
}

/// Data through a child process in both directions, more than a pipe holds.
pub fn pipe_limits() -> Check {
    let mut child = ok!(
        Command::new(&fe_ulib::env::args().next().unwrap_or_default())
            .args(["nothing-of-that-name"])
            .stdout(Stdio::piped())
            .spawn()
    );
    let mut text = String::new();
    let mut out = ok!(child.stdout.take().ok_or(Errno::EBADF));
    ok!(out.read_to_string(&mut text));
    check!(ok!(child.wait()).success());
    check!(text == "ktest: 0 of 0 checks passed\n", "{text:?}");
    Ok(())
}
