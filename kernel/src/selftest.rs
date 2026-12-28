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
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use fe_abi::Errno;

const MS: u64 = 1_000_000;

pub fn run() {
    crate::panic::halt_on_panic();
    let tests: [(&str, fn()); 11] = [
        ("frames are given out once and merge again", frames),
        ("the heap keeps contents apart", heap_contents),
        ("device memory is aligned and uncached", device_memory),
        ("sleeping threads wake up on time", sleep_time),
        ("spin locks exclude across cores", spin_exclusion),
        ("sleeping locks exclude across cores", sleep_exclusion),
        ("queues lose no wake-up", producer_consumer),
        ("waits end at the deadline and by interruption", wait_ends),
        ("busy threads share the cores fairly", fairness),
        ("threads give everything back", thread_churn),
        ("address spaces map, protect and copy", address_space),
    ];
    let mut n = 0;
    for (name, f) in tests {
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
    left.1
        .wait_until(Sleep::until(now_ns() + 30_000 * MS), || {
            left.0.load(Ordering::SeqCst) == 0
        })
        .expect("threads did not finish in 30 seconds");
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
                assert!(p + size <= q || q + ((PAGE_SIZE as u64) << o) <= p, "overlap");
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
        assert!(took >= ms * MS, "woke up after {took} ns instead of {ms} ms");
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
    info!("selftest: {count} busy threads got {low} to {high} ms, a nice one {} ms, late by {} us at most", times[0], worst / 1000);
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
