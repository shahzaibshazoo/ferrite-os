//! Memory: rights, limits, and what happens when there is no more. The hungry checks run in programs
//! of their own, because one of them has to end.

use crate::raw::call;
use crate::{Check, check, ok};
use fe_abi::process::{PROT_READ, PROT_WRITE, SIGKILL, SIGSEGV};
use fe_abi::{Errno, nr};
use fe_ulib::prelude::*;
use fe_ulib::process::{Command, ExitStatus};
use fe_ulib::shm::SharedMemory;
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{env, sys, thread};

const PAGE: usize = 4096;
const RW: usize = (PROT_READ | PROT_WRITE) as usize;

fn map(len: usize) -> Result<usize, Errno> {
    call(nr::MMAP, [len, RW, 0, 0, 0, 0])
}

fn protect(at: usize, len: usize, prot: usize) -> Result<usize, Errno> {
    call(nr::MPROTECT, [at, len, prot, 0, 0, 0])
}

fn unmap(at: usize, len: usize) -> Result<usize, Errno> {
    call(nr::MUNMAP, [at, len, 0, 0, 0, 0])
}

fn store(at: usize, value: u64) {
    // SAFETY: only called for addresses that this program has mapped, or that are meant to crash it.
    unsafe { (at as *mut u64).write_volatile(value) };
}

fn load(at: usize) -> u64 {
    // SAFETY: as in `store`.
    unsafe { (at as *const u64).read_volatile() }
}

fn child(what: &str) -> Result<ExitStatus, Errno> {
    Command::new(&env::args().next().unwrap_or_default())
        .arg(what)
        .status()
}

fn free() -> u64 {
    sys::info().map_or(0, |i| i.mem_free)
}

pub fn rights() -> Check {
    let a = ok!(map(4 * PAGE));
    store(a + PAGE, 42);
    ok!(protect(a, 4 * PAGE, 0));
    ok!(protect(a, 4 * PAGE, RW));
    check!(
        load(a + PAGE) == 42,
        "the content is gone: {}",
        load(a + PAGE)
    );
    ok!(unmap(a, 4 * PAGE));
    check!(protect(a, PAGE, RW) == Err(Errno::ENOMEM));
    // Writing where that is not allowed ends the program, not the machine.
    let status = ok!(child("child-no-access"));
    check!(status.signal() == Some(SIGSEGV), "{status:?}");
    Ok(())
}

pub fn no_access_child() -> i32 {
    let Ok(a) = map(PAGE) else { return 1 };
    store(a, 1);
    if protect(a, PAGE, 0).is_err() {
        return 1;
    }
    store(a, 2);
    0
}

/// As many areas as the kernel allows, then everything at once.
pub fn areas() -> Check {
    let before = free();
    let status = ok!(child("child-areas"));
    check!(status.code() == Some(0), "{status:?}");
    thread::sleep(Duration::from_millis(50));
    let after = free();
    check!(
        after + (2 << 20) > before,
        "{before} bytes free before, {after} after"
    );
    Ok(())
}

pub fn areas_child() -> i32 {
    let pages = 40_000;
    let Ok(a) = map(pages * PAGE) else { return 1 };
    let mut done = 0;
    let end = loop {
        if done == pages {
            break Ok(0);
        }
        // Every second page gets other rights, so each becomes an area.
        let r = protect(a + done * PAGE, PAGE, PROT_READ as usize);
        if r.is_err() {
            break r;
        }
        done += 2;
    };
    // Not even the library gets memory for a message before this.
    let gone = unmap(a, pages * PAGE);
    println!("  {done} pages until {end:?}, then {gone:?}");
    if end != Err(Errno::ENOMEM) || gone.is_err() {
        return 1;
    }
    // There is room again.
    i32::from(map(PAGE).is_err())
}

/// Threads that change the same addresses at the same time.
pub fn races() -> Check {
    let object = ok!(SharedMemory::create(16 * PAGE));
    let id = object.id();
    let a = ok!(map(1024 * PAGE));
    let end = Instant::now() + Duration::from_millis(800);
    let threads: Vec<_> = (0..4)
        .map(|n| {
            thread::spawn(move || {
                let mut x = 0x1234_5678u64 + n;
                let mut turns = 0u64;
                while Instant::now() < end {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let at = a + (x as usize % 1000) * PAGE;
                    let len = (1 + (x >> 20) as usize % 24) * PAGE;
                    let _ = match x >> 60 {
                        0..4 => unmap(at, len),
                        4..8 => protect(at, len, RW),
                        8..10 => protect(at, len, 0),
                        10..13 => call(nr::SHM_MAP, [id as usize, 0, 0, 0, 0, 0]),
                        // The kernel writes the name of the machine there, or says no.
                        _ => call(nr::UNAME, [at, 0, 0, 0, 0, 0]),
                    };
                    turns += 1;
                }
                turns
            })
        })
        .collect();
    let mut turns = 0u64;
    for t in threads {
        turns += ok!(t.join().map_err(|_| "a thread panicked"));
    }
    println!("  {turns} changes");
    // The object is still whole and only we and the maps of this test use it.
    check!(object.len() == 16 * PAGE);
    Ok(())
}

/// A program that takes all memory ends. Others do not notice more than a pause.
pub fn hungry() -> Check {
    let before = free();
    if before > 1 << 30 {
        println!("  skipped, start the kernel with mem=256 for this");
        return Ok(());
    }
    for what in ["child-hungry", "child-threads", "child-tables"] {
        let start = Instant::now();
        let status = ok!(child(what));
        println!("  {what}: {status:?} after {:?}", start.elapsed());
        // The one with the threads reaches the limit for areas first and ends by itself.
        let ended = status.code() == Some(0) && what == "child-threads";
        check!(
            ended || status.signal() == Some(SIGKILL),
            "{what}: {status:?}"
        );
        // This program still gets new memory.
        let a = ok!(map(1 << 20));
        (0..256).for_each(|i| store(a + i * PAGE, i as u64));
        check!((0..256).all(|i| load(a + i * PAGE) == i as u64));
        ok!(unmap(a, 1 << 20));
        thread::sleep(Duration::from_millis(100));
        let after = free();
        check!(
            after + (4 << 20) > before,
            "{what}: {before} bytes free before, {after} after"
        );
    }
    Ok(())
}

/// Fills all memory.
fn fill() {
    while let Ok(a) = map(16 << 20) {
        (0..4096).for_each(|i| store(a + i * PAGE, 1));
    }
}

pub fn hungry_child() -> i32 {
    fill();
    0
}

/// Fills the memory until about this much is left.
fn fill_until(rest: usize) {
    while free() as usize > rest
        && let Ok(a) = map(1 << 20)
    {
        (0..256).for_each(|i| store(a + i * PAGE, 1));
    }
}

/// Fills most of the memory, then makes the kernel need memory for it.
pub fn threads_child() -> i32 {
    let Ok(room) = map(64 << 20) else { return 1 };
    fill_until(40 << 20);
    let mut started = 0;
    loop {
        // Threads that sleep for ever, and more and more areas.
        let sleeper = thread::Builder::new()
            .stack_size(16 << 10)
            .spawn(|| thread::sleep(Duration::from_secs(1000)));
        started += usize::from(sleeper.is_ok());
        if sleeper.is_err() {
            break;
        }
    }
    println!("  {started} threads");
    for i in (0..16 << 10).step_by(2) {
        let _ = protect(room + i * PAGE, PAGE, PROT_READ as usize);
    }
    fill();
    0
}

/// Page tables are memory as well.
pub fn tables_child() -> i32 {
    let Ok(object) = SharedMemory::create(48 << 20) else {
        return 1;
    };
    fill_until(40 << 20);
    let mut count = 0;
    while call(nr::SHM_MAP, [object.id() as usize, 0, 0, 0, 0, 0]).is_ok() {
        count += 1;
    }
    println!("  mapped {count} times");
    fill();
    0
}
