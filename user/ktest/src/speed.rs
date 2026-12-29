//! How long the basic things take. Prints numbers and only fails when something is absurdly slow.

use crate::raw::call;
use crate::{Check, check, ok};
use fe_abi::nr;
use fe_abi::process::{PROT_READ, PROT_WRITE};
use fe_ulib::prelude::*;
use fe_ulib::sync::Mutex;
use fe_ulib::time::Instant;
use fe_ulib::{io, thread};

fn report(what: &str, rounds: u32, start: Instant) -> u64 {
    let ns = start.elapsed().as_nanos() as u64 / u64::from(rounds);
    println!("  {what}: {}.{} us", ns / 1000, ns % 1000 / 100);
    ns
}

pub fn all() -> Check {
    println!();
    let start = Instant::now();
    for _ in 0..100_000 {
        let _ = call(nr::GETTID, [0; 6]);
    }
    report("system call", 100_000, start);

    let start = Instant::now();
    for _ in 0..2000 {
        thread::yield_now();
    }
    report("yield without others", 2000, start);

    // One byte there and back between two threads.
    let (mut r1, mut w1) = ok!(io::pipe());
    let (mut r2, mut w2) = ok!(io::pipe());
    let other = ok!(thread::Builder::new().spawn(move || {
        let mut b = [0];
        while r1.read(&mut b) == Ok(1) && w2.write_all(&b).is_ok() {}
    }));
    let start = Instant::now();
    let mut b = [1];
    for _ in 0..2000 {
        ok!(w1.write_all(&b));
        ok!(r2.read_exact(&mut b));
    }
    let round = report("pipe round trip", 2000, start);
    drop(w1);
    let _ = other.join();

    let start = Instant::now();
    for _ in 0..200 {
        let t = ok!(thread::Builder::new().spawn(|| ()));
        let _ = t.join();
    }
    report("thread start and join", 200, start);

    for threads in [1u32, 2, 4, 16] {
        let total = Arc::new(Mutex::new(0u64));
        let start = Instant::now();
        let list: Vec<_> = (0..threads)
            .map(|_| {
                let total = total.clone();
                thread::spawn(move || {
                    for _ in 0..1000 {
                        *total.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                    }
                })
            })
            .collect();
        for t in list {
            let _ = t.join();
        }
        report(&format!("mutex, {threads} threads"), 1000 * threads, start);
    }

    let start = Instant::now();
    for _ in 0..20 {
        // Fresh 1 MiB anonymous mapping per round so every 4 KiB page actually faults in.
        let len = 1usize << 20;
        let addr = ok!(call(
            nr::MMAP,
            [len, (PROT_READ | PROT_WRITE) as usize, 0, 0, 0, 0]
        ));
        let ptr = addr as *mut u8;
        for page in 0..256 {
            // SAFETY: `addr..addr+len` is mapped read/write.
            unsafe { core::ptr::write_volatile(ptr.add(page * 4096), 1) };
        }
        // SAFETY: page 200 is inside the mapping.
        check!(unsafe { core::ptr::read_volatile(ptr.add(200 * 4096)) } == 1);
        ok!(call(nr::MUNMAP, [addr, len, 0, 0, 0, 0]));
    }
    report("new page", 20 * 256, start);

    let mut zero = ok!(fe_ulib::fs::File::open("/dev/zero"));
    let mut buf = vec![0; 1 << 20];
    let start = Instant::now();
    for _ in 0..16 {
        ok!(zero.read_exact(&mut buf));
    }
    let mb = 16_000 / start.elapsed().as_millis().max(1);
    println!("  copy to a program: {mb} MiB/s");
    check!(round < 3_000_000, "a round trip takes {round} ns");
    Ok(())
}
