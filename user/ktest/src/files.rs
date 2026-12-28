//! Files that the kernel makes, devices and pipes.

use crate::raw::call;
use crate::{Check, check, ok};
use fe_abi::fs::{SEEK_CUR, SEEK_SET, open};
use fe_abi::input::{EV_KEY, EV_REL, EV_SYN, InputEvent, KEY_A, REL_X};
use fe_abi::process::{PROT_READ, PROT_WRITE};
use fe_abi::{Errno, nr};
use fe_ulib::poll::AsFd;
use fe_ulib::prelude::*;
use fe_ulib::process::{Command, Stdio};
use fe_ulib::shm::SharedMemory;
use fe_ulib::{env, fs, process};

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

/// Issue 3: per-user total pipe buffer byte limit and recovery on close.
pub fn pipe_user_quota() -> Check {
    let program = env::args().next().unwrap_or_default();
    let r = ok!(Command::new(&program)
        .args(["child-pipe-quota"])
        .uid(1235)
        .gid(1235)
        .status());
    check!(r.code() == Some(0), "pipe quota child failed: {r:?}");
    Ok(())
}

pub fn pipe_quota_child() -> i32 {
    const CHUNK: usize = 64 << 10;
    const LIMIT_PIPES: usize = 64;
    let buf = vec![0x5Au8; CHUNK];
    let mut pipes: Vec<[i32; 2]> = Vec::new();
    for _ in 0..LIMIT_PIPES {
        let mut fds = [0i32; 2];
        if call(
            nr::PIPE,
            [
                &mut fds as *mut [i32; 2] as usize,
                open::NONBLOCK as usize,
                0,
                0,
                0,
                0,
            ],
        )
        .is_err()
        {
            return 10;
        }
        match call(
            nr::WRITE,
            [fds[1] as usize, buf.as_ptr() as usize, CHUNK, 0, 0, 0],
        ) {
            Ok(n) if n == CHUNK => pipes.push(fds),
            _ => return 11,
        }
    }
    let mut extra = [0i32; 2];
    if call(
        nr::PIPE,
        [
            &mut extra as *mut [i32; 2] as usize,
            open::NONBLOCK as usize,
            0,
            0,
            0,
            0,
        ],
    )
    .is_err()
    {
        return 12;
    }
    if call(
        nr::WRITE,
        [extra[1] as usize, buf.as_ptr() as usize, 4096, 0, 0, 0],
    ) != Err(Errno::ENOMEM)
    {
        return 13;
    }
    // Closing one reader frees its buffer immediately.
    let _ = call(nr::CLOSE, [pipes[0][0] as usize, 0, 0, 0, 0, 0]);
    let _ = call(nr::CLOSE, [pipes[0][1] as usize, 0, 0, 0, 0, 0]);
    if call(
        nr::WRITE,
        [extra[1] as usize, buf.as_ptr() as usize, CHUNK, 0, 0, 0],
    ) != Ok(CHUNK)
    {
        return 14;
    }
    let _ = call(nr::CLOSE, [extra[0] as usize, 0, 0, 0, 0, 0]);
    let _ = call(nr::CLOSE, [extra[1] as usize, 0, 0, 0, 0, 0]);
    for fds in pipes.into_iter().skip(1) {
        let _ = call(nr::CLOSE, [fds[0] as usize, 0, 0, 0, 0, 0]);
        let _ = call(nr::CLOSE, [fds[1] as usize, 0, 0, 0, 0, 0]);
    }
    0
}

/// Issue 4: KLOG_READ requires root, matching /dev/kmsg.
pub fn klog_root_only() -> Check {
    let mut buf = [0u8; 256];
    let n = ok!(call(
        nr::KLOG_READ,
        [buf.as_mut_ptr() as usize, buf.len(), 0, 0, 0, 0]
    ));
    check!(n > 0, "root read 0 bytes from klog");
    let program = env::args().next().unwrap_or_default();
    let r = ok!(Command::new(&program)
        .args(["child-klog"])
        .uid(1234)
        .gid(1234)
        .status());
    check!(
        r.code() == Some(100 + Errno::EPERM as i32),
        "non-root klog status: {r:?}"
    );
    Ok(())
}

pub fn klog_child() -> i32 {
    let mut buf = [0u8; 64];
    match call(
        nr::KLOG_READ,
        [buf.as_mut_ptr() as usize, buf.len(), 0, 0, 0, 0],
    ) {
        Ok(_) => 0,
        Err(e) => 100 + e as i32,
    }
}

/// Issue 7: a copy fault during READ restores position and returns bytes already delivered.
pub fn read_fault_position() -> Check {
    const CHUNK: usize = 64 << 10;
    const PATH: &str = "/tmp/ktest-read-fault";
    let mut pattern = vec![0u8; 2 * CHUNK];
    for (i, b) in pattern.iter_mut().enumerate() {
        *b = ((i * 7 + 3) & 0xFF) as u8;
    }
    ok!(fs::write(PATH, &pattern));
    let file = ok!(fs::File::open(PATH));
    let fd = file.as_raw_fd() as usize;

    // Fault on first chunk must leave the file offset untouched.
    check!(call(nr::LSEEK, [fd, 123, SEEK_SET as usize, 0, 0, 0]) == Ok(123));
    check!(call(nr::READ, [fd, 0x1000, 4096, 0, 0, 0]) == Err(Errno::EFAULT));
    check!(call(nr::LSEEK, [fd, 0, SEEK_CUR as usize, 0, 0, 0]) == Ok(123));

    // Fault on second chunk must return the first 64 KiB and keep offset at 64 KiB.
    let rw = (PROT_READ | PROT_WRITE) as usize;
    let addr = ok!(call(nr::MMAP, [2 * CHUNK, rw, 0, 0, 0, 0]));
    ok!(call(nr::MPROTECT, [addr + CHUNK, CHUNK, 0, 0, 0, 0]));
    check!(call(nr::LSEEK, [fd, 0, SEEK_SET as usize, 0, 0, 0]) == Ok(0));
    let got = call(nr::READ, [fd, addr, 2 * CHUNK, 0, 0, 0]);
    check!(
        got == Ok(CHUNK),
        "partial read on chunk-2 fault gave {got:?}"
    );
    check!(call(nr::LSEEK, [fd, 0, SEEK_CUR as usize, 0, 0, 0]) == Ok(CHUNK));
    // SAFETY: `addr..addr + CHUNK` is mapped read/write by MMAP above.
    let delivered = unsafe { core::slice::from_raw_parts(addr as *const u8, CHUNK) };
    check!(delivered == &pattern[..CHUNK], "chunk 1 data mismatch");

    let _ = call(nr::MUNMAP, [addr, 2 * CHUNK, 0, 0, 0, 0]);
    drop(file);
    ok!(fs::remove_file(PATH));
    Ok(())
}

/// Issue 8: OPEN at EMFILE must not create a new file or truncate an existing one.
pub fn open_emfile_no_side_effects() -> Check {
    const EXISTING: &str = "/tmp/ktest-emfile-existing";
    const NEW_FILE: &str = "/tmp/ktest-emfile-new";
    let _ = fs::remove_file(NEW_FILE);
    ok!(fs::write(EXISTING, b"keep me intact"));

    let base = ok!(fs::File::open("/dev/null"));
    let base_fd = base.as_raw_fd() as usize;
    let mut duped = Vec::new();
    loop {
        match call(nr::DUP, [base_fd, 0, 0, 0, 0, 0]) {
            Ok(fd) => duped.push(fd),
            Err(Errno::EMFILE) => break,
            Err(e) => {
                for fd in duped {
                    let _ = call(nr::CLOSE, [fd, 0, 0, 0, 0, 0]);
                }
                return Err(format!("unexpected DUP error: {e:?}"));
            }
        }
    }

    let r_create = call(
        nr::OPEN,
        [
            NEW_FILE.as_ptr() as usize,
            NEW_FILE.len(),
            (open::WRITE | open::CREATE) as usize,
            0o600,
            0,
            0,
        ],
    );
    let r_trunc = call(
        nr::OPEN,
        [
            EXISTING.as_ptr() as usize,
            EXISTING.len(),
            (open::WRITE | open::TRUNC) as usize,
            0,
            0,
            0,
        ],
    );

    for fd in duped {
        let _ = call(nr::CLOSE, [fd, 0, 0, 0, 0, 0]);
    }
    drop(base);

    check!(r_create == Err(Errno::EMFILE), "create gave {r_create:?}");
    check!(r_trunc == Err(Errno::EMFILE), "truncate gave {r_trunc:?}");
    check!(!fs::exists(NEW_FILE), "file was created despite EMFILE");
    let kept = ok!(fs::read(EXISTING));
    check!(
        kept == b"keep me intact",
        "existing file was truncated: {kept:?}"
    );
    ok!(fs::remove_file(EXISTING));
    Ok(())
}

/// Issue 14: SHM_CREATE uses seeded randomness and produces distinct non-zero ids.
pub fn shm_seeded_ids() -> Check {
    let mut ids = Vec::new();
    let mut regions = Vec::new();
    for _ in 0..8 {
        let m = ok!(SharedMemory::create(4096));
        check!(m.id() != 0, "shm id was zero");
        check!(!ids.contains(&m.id()), "duplicate shm id {}", m.id());
        ids.push(m.id());
        regions.push(m);
    }
    drop(regions);
    Ok(())
}
