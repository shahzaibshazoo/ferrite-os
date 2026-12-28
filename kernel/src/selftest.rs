//! Tests of the kernel itself, run in the emulator with `selftest` on the command line.

use crate::arch::smp;
use crate::mm::paging::Prot;
use crate::mm::space::{Access, AddressSpace, Backing, SharedMemory};
use crate::mm::{PAGE_SIZE, dma, frame, heap};
use crate::sched::{self, Class, Thread};
use crate::sync::{PollSet, Sleep, SleepLock, SpinLock, WaitQueue};
use crate::time::now_ns;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use fe_abi::Errno;

const MS: u64 = 1_000_000;

pub fn run() {
    crate::panic::set_wait(0);
    let tests: [(&str, fn()); 16] = [
        ("frames are given out once and merge again", frames),
        ("the heap keeps contents apart", heap_contents),
        ("device memory is aligned and uncached", device_memory),
        ("sleeping threads wake up on time", sleep_time),
        ("spin locks exclude across cores", spin_exclusion),
        ("sleeping locks exclude across cores", sleep_exclusion),
        ("queues lose no wake-up", producer_consumer),
        ("waits end at the deadline and by interruption", wait_ends),
        ("busy threads share the cores fairly", fairness),
        ("a thread that was alone gets its share later", lead),
        ("short threads in a row get no more than others", chains),
        ("sleeps end early or on time in any order", mixed_sleeps),
        ("threads give everything back", thread_churn),
        ("address spaces map, protect and copy", address_space),
        ("content survives a time without access", no_access),
        ("changes of the same addresses do not mix", layout_races),
    ];
    let mut n = 0;
    // `selftest=lock` runs only the tests with this word in the name.
    let wanted = crate::boot_info().arg("selftest").unwrap_or("");
    for (name, f) in tests.into_iter().filter(|(name, _)| name.contains(wanted)) {
        let start = now_ns();
        f();
        n += 1;
        info!("selftest: ok {name} ({} ms)", (now_ns() - start) / MS);
    }
    info!("selftest: all {n} passed");
    crate::panic::reset();
}

/// Runs a closure in several threads and waits for all of them.
fn in_threads(count: usize, f: impl Fn(usize) + Send + Sync + 'static) {
    let f = Arc::new(f);
    let left = Arc::new((AtomicUsize::new(count), WaitQueue::new()));
    for i in 0..count {
        let (f, left) = (f.clone(), left.clone());
        sched::spawn("[test]", Class::Fair, move || {
            f(i);
            drop(f);
            left.0.fetch_sub(1, Ordering::SeqCst);
            left.1.wake_all();
        })
        .expect("memory for a thread");
    }
    let done = left.1.wait_until(Sleep::until(now_ns() + 30_000 * MS), || {
        left.0.load(Ordering::SeqCst) == 0
    });
    if done.is_err() {
        sched::dump();
        panic!("threads did not finish in 30 seconds");
    }
}

/// A simple source of varied numbers, good enough to mix up a test.
fn random(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn frames() {
    let mut seed = 0x1234_5678_9ABC_DEF1;
    let mut held: Vec<(u64, usize)> = Vec::with_capacity(300);
    let (_, before) = frame::stats();
    for round in 0..20_000 {
        if held.len() < 300 && !random(&mut seed).is_multiple_of(3) {
            let order = (random(&mut seed) % 6) as usize;
            let p = frame::alloc(order).expect("a frame");
            let size = (PAGE_SIZE << order) as u64;
            assert!(p.is_multiple_of(size));
            for &(q, o) in &held {
                assert!(
                    p + size <= q || q + ((PAGE_SIZE as u64) << o) <= p,
                    "overlap"
                );
            }
            held.push((p, order));
        } else if !held.is_empty() {
            let i = random(&mut seed) as usize % held.len();
            let (p, order) = held.swap_remove(i);
            // SAFETY: allocated above.
            unsafe { frame::free(p, order) };
        }
        if round % 5000 == 0 {
            sched::yield_now();
        }
    }
    for (p, order) in held.drain(..) {
        // SAFETY: allocated above.
        unsafe { frame::free(p, order) };
    }
    let (_, after) = frame::stats();
    assert_eq!(before, after);
}

fn heap_contents() {
    in_threads(8, |t| {
        let mut seed = 0x9E37_79B9_7F4A_7C15 ^ (t as u64 + 1);
        let mut held: Vec<Vec<u8>> = Vec::new();
        for _ in 0..4000 {
            if held.len() < 64 && !random(&mut seed).is_multiple_of(3) {
                let base = 1usize << (random(&mut seed) % 13);
                let len = base + random(&mut seed) as usize % base;
                let tag = random(&mut seed) as u8;
                let mut v = alloc::vec![tag; len];
                v[0] = len as u8;
                held.push(v);
            } else if let Some(v) = held.pop() {
                assert_eq!(v[0], v.len() as u8);
                assert!(v[1..].windows(2).all(|w| w[0] == w[1]), "overwritten");
            }
        }
    });
    assert!(heap::slab_bytes() > 0);
}

fn device_memory() {
    let (_, before) = dma::stats();
    let mut all = Vec::new();
    for shift in 0..12 {
        let align = 64 << shift;
        let r = dma::alloc(100 + shift * 1000, align).expect("device memory");
        assert!(r.phys.is_multiple_of(align as u64) && r.phys < 1 << 30);
        // SAFETY: the region is ours.
        let bytes = unsafe { core::slice::from_raw_parts_mut(r.virt.as_ptr(), r.len) };
        assert!(bytes.iter().all(|&b| b == 0));
        bytes.fill(0xA5);
        all.push(r);
    }
    for r in all {
        // SAFETY: allocated above.
        unsafe { dma::free(r) };
    }
    assert_eq!(dma::stats().1, before);
}

fn sleep_time() {
    for ms in [1, 5, 20] {
        let start = now_ns();
        sched::sleep_ns(ms * MS);
        let took = now_ns() - start;
        assert!(
            took >= ms * MS,
            "woke up after {took} ns instead of {ms} ms"
        );
        assert!(took < (ms + 50) * MS, "slept {took} ns instead of {ms} ms");
    }
    // Many deadlines at once, in mixed order.
    in_threads(40, |i| {
        let ns = ((i * 7) % 40) as u64 * MS;
        let start = now_ns();
        sched::sleep_ns(ns);
        assert!(now_ns() - start >= ns);
    });
}

fn spin_exclusion() {
    let pair = Arc::new(SpinLock::new((0u64, 0u64)));
    let p = pair.clone();
    in_threads(8, move |_| {
        for _ in 0..20_000 {
            let mut g = p.lock();
            assert_eq!(g.0, g.1);
            g.0 += 1;
            core::hint::spin_loop();
            g.1 += 1;
        }
    });
    assert_eq!(*pair.lock(), (160_000, 160_000));
}

fn sleep_exclusion() {
    let value = Arc::new(SleepLock::new(0u64));
    let v = value.clone();
    in_threads(12, move |i| {
        for n in 0..500 {
            let mut g = v.lock();
            let seen = *g;
            if (n + i) % 50 == 0 {
                // Others pile up behind the lock now.
                sched::sleep_ns(MS / 10);
            } else if n % 10 == 0 {
                sched::yield_now();
            }
            *g = seen + 1;
        }
    });
    assert_eq!(*value.lock(), 6000);
}

fn producer_consumer() {
    struct Channel {
        items: SpinLock<VecDeque<u64>>,
        filled: WaitQueue,
        drained: WaitQueue,
        sum: AtomicU64,
    }
    let c = Arc::new(Channel {
        items: SpinLock::new(VecDeque::new()),
        filled: WaitQueue::new(),
        drained: WaitQueue::new(),
        sum: AtomicU64::new(0),
    });
    let ch = c.clone();
    in_threads(8, move |i| {
        for n in 1..=5000u64 {
            if i < 4 {
                let _ = ch.drained.wait_until(Sleep::FOREVER, || {
                    let mut q = ch.items.lock();
                    let room = q.len() < 5;
                    if room {
                        q.push_back(n);
                    }
                    room
                });
                ch.filled.wake_one();
            } else {
                let got = if n % 2 == 0 {
                    ch.filled
                        .wait_for(Sleep::FOREVER, || ch.items.lock().pop_front())
                } else {
                    let mut got = None;
                    let mut set = PollSet::new([&ch.filled, &ch.drained].into_iter());
                    set.wait_until(Sleep::FOREVER, || {
                        got = ch.items.lock().pop_front();
                        got.is_some()
                    })
                    .map(|_| got.unwrap_or(0))
                };
                ch.sum.fetch_add(got.unwrap_or(0), Ordering::Relaxed);
                ch.drained.wake_one();
            }
        }
    });
    assert_eq!(c.sum.load(Ordering::Relaxed), 4 * 5000 * 5001 / 2);
}

fn wait_ends() {
    let q = WaitQueue::new();
    let start = now_ns();
    let r = q.wait_until(Sleep::until(start + 10 * MS), || false);
    assert_eq!(r, Err(Errno::ETIMEDOUT));
    assert!(now_ns() - start >= 10 * MS);
    let sleeper: Arc<SpinLock<Option<Arc<Thread>>>> = Arc::new(SpinLock::new(None));
    let result = Arc::new(SpinLock::new(None));
    let r = result.clone();
    let t = sched::spawn("[sleeper]", Class::Fair, move || {
        let q = WaitQueue::new();
        *r.lock() = Some(q.wait_until(Sleep::INTERRUPTIBLE, || false));
    })
    .expect("memory for a thread");
    *sleeper.lock() = Some(t.clone());
    sched::sleep_ns(5 * MS);
    assert!(result.lock().is_none());
    t.interrupt();
    sched::sleep_ns(5 * MS);
    assert_eq!(*result.lock(), Some(Err(Errno::EINTR)));
}

fn fairness() {
    let cores = smp::online_count();
    let count = cores * 3;
    let end = now_ns() + 600 * MS;
    let threads: Vec<_> = (0..count)
        .map(|i| {
            let t = sched::spawn("[busy]", Class::Fair, move || {
                while now_ns() < end {
                    core::hint::spin_loop();
                }
            })
            .expect("memory for a thread");
            if i == 0 {
                sched::set_nice(&t, 10);
            }
            t
        })
        .collect();
    // This thread must get its turn although all cores are busy.
    let mut worst = 0;
    while now_ns() < end {
        let start = now_ns();
        sched::sleep_ns(10 * MS);
        worst = worst.max(now_ns() - start - 10 * MS);
    }
    sched::sleep_ns(50 * MS);
    let times: Vec<u64> = threads
        .iter()
        .map(|t| t.cpu_ns.load(Ordering::Relaxed) / MS)
        .collect();
    let (low, high) = (
        times[1..].iter().min().copied().unwrap_or(0),
        times[1..].iter().max().copied().unwrap_or(0),
    );
    info!(
        "selftest: {count} busy threads got {low} to {high} ms, a nice one {} ms, late by {} us at most",
        times[0],
        worst / 1000
    );
    assert!(low * 2 > high, "unfair: {times:?}");
    assert!(times[0] * 3 < low, "nice has no effect: {times:?}");
}

fn thread_churn() {
    let before = frame::stats().1;
    for _ in 0..20 {
        in_threads(20, |_| sched::yield_now());
    }
    sched::sleep_ns(50 * MS);
    let after = frame::stats().1;
    assert!(after + 64 >= before, "{before} pages before, {after} after");
}

fn address_space() {
    let before = frame::stats().1;
    let rw = Some(Prot {
        write: true,
        exec: false,
    });
    {
        let s = AddressSpace::new().expect("an address space");
        let a = s
            .map(None, 1 << 20, rw, Backing::Anonymous)
            .expect("memory");
        let mut buf = [1u8; 100];
        s.read(a + 5000, &mut buf).expect("zero filled");
        assert_eq!(buf, [0; 100]);
        let text: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
        s.write(a + 4000, &text).expect("write");
        assert_eq!(s.read_vec(a + 4000, 10_000, 10_000), Ok(text));
        assert_eq!(s.write(a + (1 << 20) - 1, &[1, 2]), Err(Errno::EFAULT));
        assert_eq!(s.read(usize::MAX - 10, &mut buf), Err(Errno::EFAULT));
        // A hole in the middle, then a new area that fits into it.
        s.unmap(a + 0x10000, 0x10000).expect("unmap");
        assert_eq!(s.fault(a + 0x10000, Access::Read), Err(Errno::EFAULT));
        assert_eq!(s.fault(a + 0x20000, Access::Write), Ok(()));
        s.map(Some(a + 0x10000), 0x10000, rw, Backing::Anonymous)
            .expect("the hole is free again");
        assert_eq!(
            s.map(Some(a), 4096, rw, Backing::Anonymous),
            Err(Errno::EEXIST)
        );
        s.protect(a, 8192, Some(Prot::default())).expect("protect");
        assert_eq!(s.write(a + 4000, &[1]), Err(Errno::EFAULT));
        assert_eq!(s.read(a + 4000, &mut buf[..1]), Ok(()));
        // Two spaces see the same shared memory.
        let shared = SharedMemory::new(20_000).expect("shared memory");
        assert_eq!(shared.len(), 20_000);
        let other = AddressSpace::new().expect("an address space");
        let x = s
            .map(None, 20_000, rw, Backing::Shared(shared.clone()))
            .expect("map");
        let y = other
            .map(None, 20_000, rw, Backing::Shared(shared))
            .expect("map");
        s.write(x + 12_345, b"ferrite").expect("write");
        let mut seen = [0; 7];
        other.read(y + 12_345, &mut seen).expect("read");
        assert_eq!(&seen, b"ferrite");
        assert_eq!(s.physical(x + 12_345), other.physical(y + 12_345));
        assert_ne!(s.ttbr(), other.ttbr());
    }
    let after = frame::stats().1;
    assert!(after + 8 >= before, "{before} pages before, {after} after");
}

/// Keeps a core busy for a time.
fn burn(ns: u64) {
    let end = now_ns() + ns;
    while now_ns() < end {
        core::hint::spin_loop();
    }
}

/// Busy threads that run until the flag is set.
fn hogs(count: usize, nice: i32, stop: &Arc<AtomicBool>) -> Vec<Arc<Thread>> {
    (0..count)
        .map(|_| {
            let stop = stop.clone();
            let t = sched::spawn("[hog]", Class::Fair, move || {
                while !stop.load(Ordering::Relaxed) {
                    core::hint::spin_loop();
                }
            })
            .expect("memory for a thread");
            sched::set_nice(&t, nice);
            t
        })
        .collect()
}

fn run_time(threads: &[Arc<Thread>]) -> u64 {
    threads
        .iter()
        .map(|t| t.cpu_ns.load(Ordering::Relaxed))
        .sum::<u64>()
        / MS
}

fn lead() {
    let stop = Arc::new(AtomicBool::new(false));
    let nice = hogs(1, 10, &stop);
    let normal = hogs(1, 0, &stop);
    sched::sleep_ns(800 * MS);
    let alone = run_time(&nice);
    let more = hogs(6, 0, &stop);
    sched::sleep_ns(1000 * MS);
    let together = run_time(&nice) - alone;
    let others = run_time(&normal) + run_time(&more);
    stop.store(true, Ordering::Relaxed);
    sched::sleep_ns(20 * MS);
    info!("selftest: nice thread {alone} ms alone, then {together} ms, the others {others} ms");
    assert!(together >= 15, "starved: {together} ms in a second");
}

/// Each thread works a little, starts the next one and ends.
fn link(work: u64, stop: Arc<AtomicBool>, made: Arc<AtomicUsize>) {
    burn(work);
    if stop.load(Ordering::Relaxed) {
        return;
    }
    made.fetch_add(1, Ordering::Relaxed);
    let next = made.clone();
    let _ = sched::spawn("[link]", Class::Fair, move || link(work, stop, next));
}

fn chains() {
    let stop = Arc::new(AtomicBool::new(false));
    let made = Arc::new(AtomicUsize::new(0));
    let cores = smp::online_count();
    let long = hogs(cores, 0, &stop);
    for _ in 0..cores {
        let (stop, made) = (stop.clone(), made.clone());
        sched::spawn("[link]", Class::Fair, move || link(MS / 5, stop, made))
            .expect("memory for a thread");
    }
    sched::sleep_ns(1000 * MS);
    let got = run_time(&long);
    let made = made.load(Ordering::Relaxed);
    stop.store(true, Ordering::Relaxed);
    sched::sleep_ns(50 * MS);
    let all = cores as u64 * 1000;
    info!("selftest: long threads got {got} of {all} ms next to {made} short ones");
    assert!(got * 3 > all, "short threads take over: {got} of {all} ms");
}

fn mixed_sleeps() {
    let q = Arc::new(WaitQueue::new());
    let early = Arc::new(AtomicUsize::new(0));
    let (waker, count) = (q.clone(), early.clone());
    in_threads(121, move |i| {
        if i == 120 {
            for _ in 0..60 {
                sched::sleep_ns(MS);
                waker.wake_one();
            }
            return;
        }
        let mut seed = 0x51F0_9A77 + i as u64;
        for _ in 0..5 {
            let ns = random(&mut seed) % (30 * MS);
            let start = now_ns();
            let mut looks = 0;
            let r = q.wait_until(Sleep::until(start + ns), || {
                looks += 1;
                looks > 1 && now_ns() < start + ns
            });
            if r.is_ok() {
                count.fetch_add(1, Ordering::Relaxed);
            } else {
                assert!(now_ns() >= start + ns);
                assert!(now_ns() < start + ns + 200 * MS, "much too late");
            }
        }
    });
    assert!(early.load(Ordering::Relaxed) > 0);
}

fn no_access() {
    let rw = Some(Prot {
        write: true,
        exec: false,
    });
    let s = AddressSpace::new().expect("an address space");
    let shared = SharedMemory::new(8192).expect("shared memory");
    for backing in [Backing::Anonymous, Backing::Shared(shared)] {
        let a = s.map(None, 8192, rw, backing).expect("memory");
        s.write(a + 4090, b"still here").expect("write");
        let mut buf = [0; 10];
        s.protect(a, 8192, None).expect("protect");
        assert_eq!(s.read(a + 4090, &mut buf), Err(Errno::EFAULT));
        assert_eq!(s.fault(a, Access::Read), Err(Errno::EFAULT));
        s.protect(a, 8192, rw).expect("protect");
        s.read(a + 4090, &mut buf).expect("read");
        assert_eq!(&buf, b"still here");
        s.write(a, b"and usable").expect("write");
    }
}

/// Several threads map, protect and unmap overlapping ranges. Nothing may be lost or stay behind.
fn layout_races() {
    let before = frame::stats().1;
    let s = AddressSpace::new().expect("an address space");
    let rw = Some(Prot {
        write: true,
        exec: false,
    });
    let base = s
        .map(None, 4 << 20, rw, Backing::Anonymous)
        .expect("memory");
    let shared = SharedMemory::new(16 * PAGE_SIZE).expect("shared memory");
    let end = now_ns() + 700 * MS;
    let (space, object) = (s.clone(), shared.clone());
    in_threads(6, move |i| {
        let mut seed = 0xACE1_0000 + i as u64;
        while now_ns() < end {
            let at = base + (random(&mut seed) as usize % 960) * PAGE_SIZE;
            let len = (1 + random(&mut seed) as usize % 64) * PAGE_SIZE;
            match random(&mut seed) % 6 {
                0 => {
                    let _ = space.unmap(at, len);
                }
                1 => {
                    let _ = space.protect(at, len, rw);
                }
                2 => {
                    let _ = space.protect(at, len, None);
                }
                3 => {
                    let _ = space.map(Some(at), len, rw, Backing::Anonymous);
                }
                4 => {
                    let backing = Backing::Shared(object.clone());
                    let _ = space.map(Some(at), 16 * PAGE_SIZE, rw, backing);
                }
                _ => {
                    let _ = space.write(at, &[i as u8; 5000]);
                }
            }
        }
    });
    s.clear();
    assert_eq!(s.shared_bytes(), 0);
    assert_eq!(Arc::strong_count(&shared), 1, "an area keeps the object");
    drop((s, shared));
    sched::sleep_ns(20 * MS);
    let after = frame::stats().1;
    assert!(after + 16 >= before, "{before} pages before, {after} after");
}
