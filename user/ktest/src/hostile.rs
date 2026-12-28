//! Arguments that no honest program uses. The kernel answers with an error and lives on.

use crate::raw::call;
use crate::{Check, check, ok};
use fe_abi::{Errno, nr};
use fe_ulib::poll::AsFd;
use fe_ulib::prelude::*;
use fe_ulib::{fs, process};

/// Calls that would end or change this process or the machine when they succeed.
const DANGEROUS: &[usize] = &[
    nr::EXIT,
    nr::THREAD_EXIT,
    nr::POWER,
    nr::KILL,
    nr::SETUID,
    nr::SETSID,
    nr::SETPGID,
    nr::MUNMAP,
    nr::MPROTECT,
    nr::CLOSE,
    nr::DUP2,
    nr::SIGACTION,
    nr::CLOCK_SET,
    nr::THREAD_CREATE,
    nr::SETPRIORITY,
    nr::FB_SETMODE,
];

/// Addresses in no program, in the kernel, at the edges and not aligned.
const BAD: [usize; 8] = [
    0,
    1,
    0xFFF,
    0x7F_FFFF_FFF8,
    0x80_0000_0000,
    0xFFFF_FF80_0020_0000,
    0xFFFF_FFFF_FFFF_F000,
    usize::MAX,
];

/// Calls that can wait for ever with such arguments.
const WAITING: &[usize] = &[
    nr::WAITPID,
    nr::SLEEP,
    nr::FUTEX,
    nr::POLL,
    nr::ACCEPT,
    nr::READ,
    nr::RECVFROM,
    nr::CONNECT,
];

/// Whether the kernel still works for this process. Descriptors that the calls left behind are closed.
fn alive() -> bool {
    for fd in 3..1024 {
        let _ = call(nr::CLOSE, [fd, 0, 0, 0, 0, 0]);
    }
    fs::read_to_string("/proc/self/status").is_ok_and(|s| s.contains(&format!("{}", process::id())))
}

/// Every call with bad addresses in every place. Nothing may succeed in writing to them.
pub fn pointers() -> Check {
    for number in 0..200 {
        if DANGEROUS.contains(&number) || WAITING.contains(&number) {
            continue;
        }
        for bad in BAD {
            for len in [0, 1, 4096, usize::MAX] {
                let _ = call(number, [bad, len, bad, len, bad, len]);
                let _ = call(number, [3, bad, len, bad, len, bad]);
            }
        }
    }
    // Data that is there, and no place to put it.
    let zero = ok!(fs::File::open("/dev/zero"));
    let fd = zero.as_raw_fd() as usize;
    for bad in BAD {
        for len in [1, 4096, 1 << 20, usize::MAX] {
            let r = call(nr::READ, [fd, bad, len, 0, 0, 0]);
            check!(
                r == Err(Errno::EFAULT),
                "read of {len} bytes to {bad:x} gave {r:?}"
            );
        }
    }
    drop(zero);
    check!(alive());
    Ok(())
}

/// Numbers without order: a cheap generator, the same on every run.
pub fn numbers() -> Check {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let interesting = [
        0,
        1,
        2,
        3,
        4,
        0x1000,
        0x40_0000,
        0x7FFF_FFFF,
        u64::MAX,
        u64::MAX - 1,
    ];
    for round in 0..20_000 {
        let number = (next() % 200) as usize;
        // Mappings would pile up, writing would fill the screen with rubbish.
        let skipped = [nr::MMAP, nr::WRITE];
        if [DANGEROUS, WAITING, &skipped]
            .iter()
            .any(|l| l.contains(&number))
        {
            continue;
        }
        let mut args = [0usize; 6];
        for a in &mut args {
            *a = match next() % 3 {
                0 => interesting[(next() % 10) as usize] as usize,
                1 => (next() % 64) as usize,
                // Never an address of this program's own memory.
                _ => next() as usize | 1 << 47,
            };
        }
        let _ = call(number, args);
        if round % 5000 == 0 {
            check!(alive(), "after {round} calls");
        }
    }
    check!(alive());
    Ok(())
}
