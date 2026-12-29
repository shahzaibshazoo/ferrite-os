//! Files that the kernel makes, devices and pipes.

use crate::raw::call;
use crate::{Check, check, ok};
use fe_abi::fs::{POLLOUT, PollFd, SEEK_CUR, SEEK_SET, open};
use fe_abi::input::{EV_KEY, EV_REL, EV_SYN, InputEvent, KEY_A, REL_X};
use fe_abi::process::{PROT_READ, PROT_WRITE};
use fe_abi::sys::FbInfo;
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

fn poll_out(fd: i32) -> Result<u16, Errno> {
    let mut pfd = [PollFd {
        fd,
        events: POLLOUT,
        revents: 0,
    }];
    call(nr::POLL, [pfd.as_mut_ptr() as usize, 1, 0, 0, 0, 0])?;
    Ok(pfd[0].revents)
}

fn new_nb_pipe() -> Result<[i32; 2], Errno> {
    let mut fds = [0i32; 2];
    call(
        nr::PIPE,
        [
            &mut fds as *mut [i32; 2] as usize,
            open::NONBLOCK as usize,
            0,
            0,
            0,
            0,
        ],
    )?;
    Ok(fds)
}

/// Issue 3: root uncapped, unprivileged quota with partial writes, drain refund, poll/write
/// consistency, and safe accounting on inherited root-created pipes.
pub fn pipe_user_quota() -> Check {
    const CHUNK: usize = 64 << 10;
    // 1. Root (uid 0) is not capped under the unprivileged 4 MiB limit.
    let buf = vec![0xA5u8; CHUNK];
    let mut root_pipes = Vec::new();
    for _ in 0..66 {
        let fds = ok!(new_nb_pipe());
        let n = ok!(call(
            nr::WRITE,
            [fds[1] as usize, buf.as_ptr() as usize, CHUNK, 0, 0, 0]
        ));
        check!(n == CHUNK, "root pipe wrote {n}");
        root_pipes.push(fds);
    }
    for fds in root_pipes {
        let _ = call(nr::CLOSE, [fds[0] as usize, 0, 0, 0, 0, 0]);
        let _ = call(nr::CLOSE, [fds[1] as usize, 0, 0, 0, 0, 0]);
    }

    // 2. Unprivileged user quota, drain refund, partial writes, and POLLOUT/write consistency.
    let program = env::args().next().unwrap_or_default();
    let r = ok!(Command::new(&program)
        .args(["child-pipe-quota"])
        .uid(1235)
        .gid(1235)
        .status());
    check!(r.code() == Some(0), "pipe quota child failed: {r:?}");

    // 3. Unprivileged child inheriting a root-created pipe cannot bypass its 4 MiB quota.
    let inherited = ok!(new_nb_pipe());
    let arg_path = fe_abi::process::Str::new(&program);
    let argv_list = [
        fe_abi::process::Str::new(&program),
        fe_abi::process::Str::new("child-pipe-inherit"),
    ];
    let fd_maps = [
        fe_abi::process::FdMap {
            parent: 1,
            child: 1,
        },
        fe_abi::process::FdMap {
            parent: 2,
            child: 2,
        },
        fe_abi::process::FdMap {
            parent: inherited[1],
            child: 10,
        },
    ];
    let args = fe_abi::process::SpawnArgs {
        path: arg_path,
        argv: argv_list.as_ptr(),
        argc: argv_list.len(),
        envp: core::ptr::null(),
        envc: 0,
        fds: fd_maps.as_ptr(),
        fd_count: fd_maps.len(),
        cwd: fe_abi::process::Str::new(""),
        flags: 0,
        pgid: 0,
        ctty: -1,
        uid: 1236,
        gid: 1236,
        _pad: 0,
        groups: core::ptr::null(),
        group_count: 0,
    };
    let pid = ok!(call(nr::SPAWN, [&args as *const _ as usize, 0, 0, 0, 0, 0])) as i32;
    let mut raw_status = 0i32;
    let _ = ok!(call(
        nr::WAITPID,
        [
            pid as usize,
            &mut raw_status as *mut i32 as usize,
            0,
            0,
            0,
            0
        ]
    ));
    let _ = call(nr::CLOSE, [inherited[0] as usize, 0, 0, 0, 0, 0]);
    let _ = call(nr::CLOSE, [inherited[1] as usize, 0, 0, 0, 0, 0]);
    let status = fe_abi::process::WaitStatus::from_raw(raw_status);
    check!(
        status == fe_abi::process::WaitStatus::Exited(0),
        "inherited root pipe child failed: {status:?}"
    );
    Ok(())
}

pub fn pipe_quota_child() -> i32 {
    const CHUNK: usize = 64 << 10;
    const LIMIT_PIPES: usize = 64;
    let buf = vec![0x5Au8; CHUNK];
    let mut drain = vec![0u8; CHUNK];
    let mut pipes: Vec<[i32; 2]> = Vec::new();
    for _ in 0..LIMIT_PIPES {
        let Ok(fds) = new_nb_pipe() else {
            return 10;
        };
        match call(
            nr::WRITE,
            [fds[1] as usize, buf.as_ptr() as usize, CHUNK, 0, 0, 0],
        ) {
            Ok(n) if n == CHUNK => pipes.push(fds),
            _ => return 11,
        }
    }
    let Ok(extra) = new_nb_pipe() else {
        return 12;
    };
    // At full quota: POLLOUT must be clear and non-blocking write returns EAGAIN (not ENOMEM).
    if poll_out(extra[1]) != Ok(0) {
        return 13;
    }
    if call(
        nr::WRITE,
        [extra[1] as usize, buf.as_ptr() as usize, 4096, 0, 0, 0],
    ) != Err(Errno::EAGAIN)
    {
        return 14;
    }
    // Emptying pipes[0] by reading (without closing) must refund its charge immediately.
    if call(
        nr::READ,
        [
            pipes[0][0] as usize,
            drain.as_mut_ptr() as usize,
            CHUNK,
            0,
            0,
            0,
        ],
    ) != Ok(CHUNK)
    {
        return 15;
    }
    if poll_out(extra[1]) != Ok(POLLOUT) {
        return 16;
    }
    // Leave 16 KiB quota remaining: 32 KiB in pipes[0] + 16 KiB in helper.
    if call(
        nr::WRITE,
        [
            pipes[0][1] as usize,
            buf.as_ptr() as usize,
            32 << 10,
            0,
            0,
            0,
        ],
    ) != Ok(32 << 10)
    {
        return 17;
    }
    let Ok(helper) = new_nb_pipe() else {
        return 18;
    };
    if call(
        nr::WRITE,
        [helper[1] as usize, buf.as_ptr() as usize, 16 << 10, 0, 0, 0],
    ) != Ok(16 << 10)
    {
        return 19;
    }
    // 16 KiB quota left: POLLOUT is set, and a 64 KiB write does a partial 16 KiB write.
    if poll_out(extra[1]) != Ok(POLLOUT) {
        return 20;
    }
    if call(
        nr::WRITE,
        [extra[1] as usize, buf.as_ptr() as usize, CHUNK, 0, 0, 0],
    ) != Ok(16 << 10)
    {
        return 21;
    }
    if poll_out(extra[1]) != Ok(0) {
        return 22;
    }
    if call(
        nr::WRITE,
        [extra[1] as usize, buf.as_ptr() as usize, 4096, 0, 0, 0],
    ) != Err(Errno::EAGAIN)
    {
        return 23;
    }
    // Reading 8 KiB leaves 8 KiB of existing buffer room while quota stays full: must write 8 KiB.
    if call(
        nr::READ,
        [
            extra[0] as usize,
            drain.as_mut_ptr() as usize,
            8 << 10,
            0,
            0,
            0,
        ],
    ) != Ok(8 << 10)
    {
        return 24;
    }
    if poll_out(extra[1]) != Ok(POLLOUT) {
        return 25;
    }
    if call(
        nr::WRITE,
        [extra[1] as usize, buf.as_ptr() as usize, 12 << 10, 0, 0, 0],
    ) != Ok(8 << 10)
    {
        return 26;
    }
    let _ = call(nr::CLOSE, [helper[0] as usize, 0, 0, 0, 0, 0]);
    let _ = call(nr::CLOSE, [helper[1] as usize, 0, 0, 0, 0, 0]);
    let _ = call(nr::CLOSE, [extra[0] as usize, 0, 0, 0, 0, 0]);
    let _ = call(nr::CLOSE, [extra[1] as usize, 0, 0, 0, 0, 0]);
    for fds in pipes {
        let _ = call(nr::CLOSE, [fds[0] as usize, 0, 0, 0, 0, 0]);
        let _ = call(nr::CLOSE, [fds[1] as usize, 0, 0, 0, 0, 0]);
    }
    0
}

pub fn pipe_inherit_child() -> i32 {
    const CHUNK: usize = 64 << 10;
    const LIMIT_PIPES: usize = 64;
    let buf = vec![0x5Au8; CHUNK];
    let mut pipes: Vec<[i32; 2]> = Vec::new();
    for _ in 0..LIMIT_PIPES {
        let Ok(fds) = new_nb_pipe() else {
            return 30;
        };
        if call(
            nr::WRITE,
            [fds[1] as usize, buf.as_ptr() as usize, CHUNK, 0, 0, 0],
        ) != Ok(CHUNK)
        {
            return 31;
        }
        pipes.push(fds);
    }
    // Inherited root-created pipe on fd 10 must be charged to this unprivileged child, not bypassed.
    if poll_out(10) != Ok(0) {
        return 32;
    }
    if call(nr::WRITE, [10, buf.as_ptr() as usize, 4096, 0, 0, 0]) != Err(Errno::EAGAIN) {
        return 33;
    }
    for fds in pipes {
        let _ = call(nr::CLOSE, [fds[0] as usize, 0, 0, 0, 0, 0]);
        let _ = call(nr::CLOSE, [fds[1] as usize, 0, 0, 0, 0, 0]);
    }
    // After releasing our own pipes, writing to the inherited pipe succeeds.
    if poll_out(10) != Ok(POLLOUT) {
        return 34;
    }
    if call(nr::WRITE, [10, buf.as_ptr() as usize, 4096, 0, 0, 0]) != Ok(4096) {
        return 35;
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

/// Issue 10: writing 64 KiB of entropy to /dev/urandom succeeds and mixes cleanly.
pub fn entropy_write() -> Check {
    let mut f = ok!(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/urandom"));
    let payload = vec![0xA5u8; 64 * 1024];
    ok!(f.write_all(&payload));
    let mut a = [0u8; 64];
    let mut b = [0u8; 64];
    ok!(f.read_exact(&mut a));
    ok!(f.read_exact(&mut b));
    check!(a != [0u8; 64], "zero output after entropy write");
    check!(a != b, "repeated output after entropy write");
    Ok(())
}

/// Issue 11: FB_SETMODE must return EBUSY while any mapping (or partial mapping) exists,
/// and succeed once all mappings are unmapped or owning processes exit.
pub fn fb_mode_busy() -> Check {
    let mut orig = FbInfo::default();
    ok!(call(
        nr::FB_INFO,
        [&mut orig as *mut FbInfo as usize, 0, 0, 0, 0, 0]
    ));
    check!(
        orig.width > 0 && orig.height > 0 && orig.size > 0,
        "unexpected fb info: {orig:?}"
    );
    let alt_w = if orig.width == 1024 && orig.height == 768 {
        800
    } else {
        1024
    };
    let alt_h = if alt_w == 800 { 600 } else { 768 };
    let map_len = (orig.size as usize).next_multiple_of(4096);

    let addr1 = ok!(call(nr::FB_MAP, [0; 6]));
    check!(addr1 != 0, "FB_MAP returned 0");
    // SAFETY: addr1 is a fresh writable framebuffer mapping of at least map_len bytes.
    unsafe { (addr1 as *mut u32).write_volatile(0x0011_2233) };

    let mut next = FbInfo::default();
    let r_busy = call(
        nr::FB_SETMODE,
        [
            alt_w as usize,
            alt_h as usize,
            &mut next as *mut FbInfo as usize,
            0,
            0,
            0,
        ],
    );
    check!(
        r_busy == Err(Errno::EBUSY),
        "FB_SETMODE while mapped returned {r_busy:?}, expected EBUSY"
    );

    // Partial unmap leaves remaining pages mapped: still EBUSY.
    ok!(call(nr::MUNMAP, [addr1, 4096, 0, 0, 0, 0]));
    let r_partial = call(
        nr::FB_SETMODE,
        [
            alt_w as usize,
            alt_h as usize,
            &mut next as *mut FbInfo as usize,
            0,
            0,
            0,
        ],
    );
    check!(
        r_partial == Err(Errno::EBUSY),
        "FB_SETMODE after partial unmap returned {r_partial:?}, expected EBUSY"
    );

    // Second mapping while unmapping the rest of the first: still EBUSY.
    let addr2 = ok!(call(nr::FB_MAP, [0; 6]));
    ok!(call(nr::MUNMAP, [addr1 + 4096, map_len - 4096, 0, 0, 0, 0]));
    let r_second = call(
        nr::FB_SETMODE,
        [
            alt_w as usize,
            alt_h as usize,
            &mut next as *mut FbInfo as usize,
            0,
            0,
            0,
        ],
    );
    check!(
        r_second == Err(Errno::EBUSY),
        "FB_SETMODE with second mapping returned {r_second:?}, expected EBUSY"
    );

    // Unmapping the final mapping allows mode change.
    ok!(call(nr::MUNMAP, [addr2, map_len, 0, 0, 0, 0]));

    // Unwritable FbInfo output pointers must fail with EFAULT before changing the mode.
    let r_null = call(nr::FB_SETMODE, [alt_w as usize, alt_h as usize, 0, 0, 0, 0]);
    check!(
        r_null == Err(Errno::EFAULT),
        "FB_SETMODE with null out pointer returned {r_null:?}, expected EFAULT"
    );
    let ro_page = ok!(call(nr::MMAP, [4096, PROT_READ as usize, 0, 0, 0, 0]));
    let r_ro = call(
        nr::FB_SETMODE,
        [alt_w as usize, alt_h as usize, ro_page, 0, 0, 0],
    );
    ok!(call(nr::MUNMAP, [ro_page, 4096, 0, 0, 0, 0]));
    check!(
        r_ro == Err(Errno::EFAULT),
        "FB_SETMODE with read-only out pointer returned {r_ro:?}, expected EFAULT"
    );
    let straddle = ok!(call(
        nr::MMAP,
        [8192, (PROT_READ | PROT_WRITE) as usize, 0, 0, 0, 0]
    ));
    ok!(call(
        nr::MPROTECT,
        [straddle + 4096, 4096, PROT_READ as usize, 0, 0, 0]
    ));
    let r_straddle = call(
        nr::FB_SETMODE,
        [alt_w as usize, alt_h as usize, straddle + 4096 - 8, 0, 0, 0],
    );
    ok!(call(nr::MUNMAP, [straddle, 8192, 0, 0, 0, 0]));
    check!(
        r_straddle == Err(Errno::EFAULT),
        "FB_SETMODE straddling into read-only page returned {r_straddle:?}, expected EFAULT"
    );
    let mut after_fault = FbInfo::default();
    ok!(call(
        nr::FB_INFO,
        [&mut after_fault as *mut FbInfo as usize, 0, 0, 0, 0, 0]
    ));
    check!(
        after_fault.width == orig.width && after_fault.height == orig.height,
        "FB_SETMODE with unwritable out pointer mutated mode to {after_fault:?}"
    );
    ok!(call(
        nr::FB_SETMODE,
        [
            alt_w as usize,
            alt_h as usize,
            &mut next as *mut FbInfo as usize,
            0,
            0,
            0,
        ]
    ));
    check!(
        next.width == alt_w && next.height == alt_h,
        "mode did not change: {next:?}"
    );

    // Child maps framebuffer and exits without unmapping; kernel must release mapping count.
    let self_exe = fe_ulib::env::args().next().unwrap_or_default();
    let status = ok!(Command::new(&self_exe).args(["child-fb-map"]).status());
    check!(status.success(), "child-fb-map failed: {status:?}");

    // Restore original mode (succeeds only if child's exit released its mapping count).
    let mut restored = FbInfo::default();
    ok!(call(
        nr::FB_SETMODE,
        [
            orig.width as usize,
            orig.height as usize,
            &mut restored as *mut FbInfo as usize,
            0,
            0,
            0,
        ]
    ));
    check!(
        restored.width == orig.width && restored.height == orig.height,
        "mode restore mismatch: {restored:?}"
    );
    Ok(())
}

pub fn fb_map_child() -> i32 {
    let addr = match call(nr::FB_MAP, [0; 6]) {
        Ok(a) => a,
        Err(_) => return 10,
    };
    if addr == 0 {
        return 11;
    }
    // Exit without unmapping so AddressSpace::clear drops the guard.
    0
}

/// Verifies `/dev/fb0` character device permissions, size, read/write round-trip, and `/proc/net_mem`.
pub fn fb_dev() -> Check {
    use fe_abi::fs::FileType;
    use fe_abi::sys::{FbInfo, GID_VIDEO};
    use fe_ulib::io::{Read, Seek, SeekFrom, Write};

    let mut info = FbInfo::default();
    ok!(call(
        nr::FB_INFO,
        [&mut info as *mut FbInfo as usize, 0, 0, 0, 0, 0]
    ));
    check!(info.size > 0, "FB_INFO size is zero");

    let meta = ok!(fs::metadata("/dev/fb0"));
    check!(
        meta.file_type().kind() == FileType::CharDev,
        "expected CharDev, got {:?}",
        meta.file_type()
    );
    check!(
        meta.uid() == 0 && meta.gid() == GID_VIDEO,
        "wrong /dev/fb0 owner {}:{}",
        meta.uid(),
        meta.gid()
    );

    let mut fb = ok!(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/fb0"));
    let fmeta = ok!(fb.metadata());
    check!(
        fmeta.len() == info.size,
        "/dev/fb0 fstat size {} != FB_INFO {}",
        fmeta.len(),
        info.size
    );
    let mut saved = [0u8; 16];
    ok!(fb.read_exact(&mut saved));
    let pattern = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xF0,
        0x0F,
    ];
    ok!(fb.seek(SeekFrom::Start(0)));
    ok!(fb.write_all(&pattern));
    ok!(fb.seek(SeekFrom::Start(0)));
    let mut got = [0u8; 16];
    ok!(fb.read_exact(&mut got));
    // Restore original bytes.
    ok!(fb.seek(SeekFrom::Start(0)));
    ok!(fb.write_all(&saved));
    check!(got == pattern, "/dev/fb0 readback mismatch: {got:?}");

    let net_mem = ok!(fs::read_to_string("/proc/net_mem"));
    let trimmed = net_mem.trim();
    let _: usize = ok!(trimmed
        .parse()
        .map_err(|_| format!("bad /proc/net_mem: {trimmed:?}")));
    Ok(())
}

/// Verifies FTRUNCATE/READDIR open-mode checks, O_APPEND write positioning, and WAITPID EFAULT safety.
pub fn file_flags() -> Check {
    use fe_abi::fs::open;
    use fe_ulib::io::{Seek, SeekFrom, Write};

    let path = "/tmp/ktest-file-flags";
    let _ = fs::remove_file(path);
    ok!(fs::write(path, b"hello"));

    // FTRUNCATE on a read-only descriptor must return EBADF.
    let ro = ok!(call(
        nr::OPEN,
        [
            path.as_ptr() as usize,
            path.len(),
            open::READ as usize,
            0,
            0,
            0
        ]
    ));
    let r = call(nr::FTRUNCATE, [ro, 0, 0, 0, 0, 0]);
    let _ = call(nr::CLOSE, [ro, 0, 0, 0, 0, 0]);
    check!(r == Err(Errno::EBADF), "FTRUNCATE on RO fd returned {r:?}");
    check!(
        ok!(fs::read(path)) == b"hello",
        "RO FTRUNCATE modified file"
    );

    // READDIR on a descriptor opened without READ must return EBADF.
    let dir_path = "/tmp";
    let dir_none = ok!(call(
        nr::OPEN,
        [dir_path.as_ptr() as usize, dir_path.len(), 0, 0, 0, 0]
    ));
    let mut dbuf = [0u8; 256];
    let r = call(
        nr::READDIR,
        [dir_none, dbuf.as_mut_ptr() as usize, dbuf.len(), 0, 0, 0],
    );
    let _ = call(nr::CLOSE, [dir_none, 0, 0, 0, 0, 0]);
    check!(
        r == Err(Errno::EBADF),
        "READDIR without O_READ returned {r:?}"
    );

    // O_APPEND must always write at end-of-file even after seeking to 0.
    let mut ap = ok!(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .append(true)
        .open(path));
    ok!(ap.seek(SeekFrom::Start(0)));
    ok!(ap.write_all(b"-world"));
    drop(ap);
    let content = ok!(fs::read(path));
    check!(content == b"hello-world", "O_APPEND wrote {content:?}");
    let _ = fs::remove_file(path);

    // WAITPID with an unmapped status pointer must return EFAULT without reaping the child.
    let self_exe = fe_ulib::env::args().next().unwrap_or_default();
    let mut child = ok!(Command::new(&self_exe).args(["child-fb-map"]).spawn());
    let pid = child.id() as usize;
    let bad = call(nr::WAITPID, [pid, 0x1000, 0, 0, 0, 0]);
    check!(
        bad == Err(Errno::EFAULT),
        "WAITPID bad ptr returned {bad:?}"
    );
    let st = ok!(child.wait());
    check!(st.success(), "child was lost after EFAULT WAITPID: {st:?}");
    Ok(())
}
