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
    let tests: [(&str, fn()); 33] = [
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
        ("tmpfs stops at the frame reserve", tmpfs_frame_reserve),
        ("pipes respect the reserve and per-user limit", pipe_limits),
        (
            "process and thread slot limits hold under races",
            slot_limits,
        ),
        (
            "file read and write pass on errors and roll back",
            file_read_write_errors,
        ),
        (
            "reserved ids survive wraparound without collision",
            pid_reservation_no_collision,
        ),
        (
            "discarded spawn breaks cycle and frees frames",
            discard_frees_failed_spawn,
        ),
        (
            "shared memory reserves limits atomically and waits for entropy",
            shm_limits_and_unseeded,
        ),
        (
            "add_entropy hashes outside the key lock",
            entropy_hashes_outside_lock,
        ),
        (
            "screen mode change rejects mapped buffers and firmware failures",
            screen_mode_change,
        ),
        (
            "clock governor tracks busiest core instead of sum",
            governor_load,
        ),
        (
            "uart try_send serializes FIFO check and write across cores",
            uart_tx_lock,
        ),
        (
            "poll set deduplicates queues and wakes cleanly",
            poll_set_dedup,
        ),
        (
            "per-user quotas bound areas, shm and threads",
            per_user_quotas,
        ),
        (
            "oom victim prefers unprivileged swarms over root",
            oom_victim_priority,
        ),
        (
            "hdmi console renders glyphs into pixel buffer",
            hdmi_console_render,
        ),
        (
            "board descriptor covers all peripherals and regions",
            board_desc,
        ),
        (
            "pins enforce 0..27 ownership, edges and bounded realtime",
            pins_and_rt,
        ),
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

struct FrameHold(Vec<(u64, usize)>);

impl Drop for FrameHold {
    fn drop(&mut self) {
        for &(phys, order) in &self.0 {
            // SAFETY: every block came from frame::alloc with this order and is unused.
            unsafe { frame::free(phys, order) };
        }
    }
}

/// Temporarily holds free frames down to `target_free` pages without touching the kernel reserve.
fn drain_frames_to(target_free: usize) -> FrameHold {
    let mut held = Vec::with_capacity(1024);
    let mut order = frame::MAX_ORDER;
    loop {
        let free = frame::stats().1;
        if free <= target_free {
            break;
        }
        let step = 1usize << order;
        if free - target_free >= step
            && let Some(phys) = frame::alloc(order)
        {
            held.push((phys, order));
            continue;
        }
        if order == 0 {
            break;
        }
        order -= 1;
    }
    FrameHold(held)
}

/// Issue 1: TmpFs stops before the 2048-page reserve without setting the global OOM shortage flag.
fn tmpfs_frame_reserve() {
    use fe_hal::fs::NewNode;

    const RESERVE: usize = 2048;
    const MARGIN: usize = 64;
    let fs = crate::file::tree::memory_fs(0o1777);
    let root = fs.root();
    let now = crate::time::realtime();
    let info = NewNode {
        mode: 0o600,
        uid: 1000,
        gid: 1000,
        now,
    };
    let file = fs.create(root, "big", info).expect("create file");
    let buf = alloc::vec![0x5Au8; 4 * PAGE_SIZE];
    assert!(!frame::is_short(), "shortage flag already set before test");
    {
        // Fill `/tmp` from just above the tmpfs reserve threshold until it refuses.
        let _hold = drain_frames_to(RESERVE + MARGIN + 16);
        let mut off = 0u64;
        let mut hit_limit = false;
        for _ in 0..32 {
            match fs.write(file, off, &buf, now) {
                Ok(n) => off += n as u64,
                Err(Errno::ENOSPC | Errno::ENOMEM) => {
                    hit_limit = true;
                    break;
                }
                Err(e) => panic!("unexpected tmpfs error: {e:?}"),
            }
        }
        assert!(hit_limit, "tmpfs never stopped near reserve");
        assert!(off > 0, "tmpfs refused before writing available pages");
        assert!(
            !frame::is_short(),
            "filling tmpfs tripped the global OOM shortage flag"
        );
        assert!(
            frame::stats().1 >= RESERVE + MARGIN,
            "tmpfs crossed its reserve margin: {} pages left",
            frame::stats().1
        );
    }
    fs.truncate(file, 0, now).expect("truncate");
    {
        let _hold = drain_frames_to(RESERVE);
        let res = fs.write(file, 0, &buf, now);
        assert!(
            matches!(res, Err(Errno::ENOSPC | Errno::ENOMEM)),
            "tmpfs wrote into reserve: {res:?}"
        );
        let meta = fs.create(root, "meta", info);
        assert!(
            matches!(meta, Err(Errno::ENOSPC | Errno::ENOMEM)),
            "tmpfs created metadata into reserve: {meta:?}"
        );
        assert!(
            !frame::is_short(),
            "tmpfs reserve refusal tripped the global OOM shortage flag"
        );
        assert!(
            frame::stats().1 >= RESERVE,
            "tmpfs drained reserve: {} pages left",
            frame::stats().1
        );
    }
    let n = fs.write(file, 0, &buf, now).expect("write after relief");
    assert_eq!(n, buf.len());
    fs.unlink(root, "big", now).expect("unlink");
    drop(fs);
}

/// Issue 3: Pipe growth respects the 2048-page reserve under concurrency, enforces per-user quota
/// consistently with POLLOUT, refunds emptied pipes, and does not cap root.
fn pipe_limits() {
    use crate::file::pipe::{MAX_USER_BYTES, Pipe, user_bytes};

    const RESERVE: usize = 2048;
    let chunk = alloc::vec![0xA5u8; 64 << 10];
    {
        // At exact reserve, even a small write fails with ENOMEM without touching the reserve.
        let p = Pipe::new_for(None);
        let _hold = drain_frames_to(RESERVE);
        assert_eq!(p.write(&chunk[..4096], Sleep::NOT), Err(Errno::ENOMEM));
        assert!(
            frame::stats().1 >= RESERVE,
            "pipe drained reserve: {} pages left",
            frame::stats().1
        );
    }
    {
        // 4 concurrent pipe writers near the 2048-page reserve must never cross below RESERVE.
        // Allocate all threads, pipes, and shared buffer before draining frames so only pipe
        // buffer growth competes for the remaining 20 pages above RESERVE.
        let shared_buf = Arc::new(alloc::vec![0x5Au8; 64 << 10]);
        let test_pipes: Vec<Arc<Pipe>> = (0..16).map(|_| Pipe::new_for(None)).collect();
        let ready = Arc::new((AtomicUsize::new(0), WaitQueue::new()));
        let go = Arc::new((AtomicBool::new(false), WaitQueue::new()));
        let finished = Arc::new((AtomicUsize::new(0), WaitQueue::new()));
        let min_seen = Arc::new(AtomicUsize::new(usize::MAX));
        let wrote_total = Arc::new(AtomicUsize::new(0));
        let nomem_count = Arc::new(AtomicUsize::new(0));
        for i in 0..4 {
            let group: [Arc<Pipe>; 4] = [
                test_pipes[i * 4].clone(),
                test_pipes[i * 4 + 1].clone(),
                test_pipes[i * 4 + 2].clone(),
                test_pipes[i * 4 + 3].clone(),
            ];
            let (buf, ready, go, finished, ms, wt, nm) = (
                shared_buf.clone(),
                ready.clone(),
                go.clone(),
                finished.clone(),
                min_seen.clone(),
                wrote_total.clone(),
                nomem_count.clone(),
            );
            sched::spawn("[pipe-race]", Class::Fair, move || {
                ready.0.fetch_add(1, Ordering::SeqCst);
                ready.1.wake_all();
                let _ =
                    go.1.wait_until(Sleep::FOREVER, || go.0.load(Ordering::Acquire));
                for p in &group {
                    match p.write(&buf, Sleep::NOT) {
                        Ok(n) => {
                            wt.fetch_add(n, Ordering::Relaxed);
                        }
                        Err(Errno::ENOMEM) => {
                            nm.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => panic!("unexpected concurrent pipe write error: {e:?}"),
                    }
                    ms.fetch_min(frame::stats().1, Ordering::Relaxed);
                }
                finished.0.fetch_add(1, Ordering::SeqCst);
                finished.1.wake_all();
            })
            .expect("spawn pipe-race");
        }
        ready
            .1
            .wait_until(Sleep::until(now_ns() + 10_000 * MS), || {
                ready.0.load(Ordering::SeqCst) == 4
            })
            .expect("pipe-race threads ready");
        {
            let _hold = drain_frames_to(RESERVE + 20);
            go.0.store(true, Ordering::Release);
            go.1.wake_all();
            finished
                .1
                .wait_until(Sleep::until(now_ns() + 10_000 * MS), || {
                    finished.0.load(Ordering::SeqCst) == 4
                })
                .expect("pipe-race threads finished");
            let lowest = min_seen.load(Ordering::Relaxed);
            assert!(
                lowest >= RESERVE,
                "concurrent pipe writers crossed reserve: lowest {lowest} < {RESERVE}"
            );
            assert!(
                frame::stats().1 >= RESERVE,
                "pipe reserve broken after concurrent writes: {}",
                frame::stats().1
            );
            assert!(
                nomem_count.load(Ordering::Relaxed) > 0,
                "expected ENOMEM once reserve was reached"
            );
            assert!(
                wrote_total.load(Ordering::Relaxed) <= 20 * PAGE_SIZE,
                "wrote more bytes than free pages above reserve"
            );
        }
        drop(test_pipes);
    }

    // Root (uid 0) is not capped under the unprivileged 4 MiB limit.
    {
        let mut root_pipes = Vec::with_capacity(66);
        for _ in 0..66 {
            let p = Pipe::new_for(Some(0));
            assert_eq!(p.write(&chunk, Sleep::NOT), Ok(chunk.len()));
            root_pipes.push(p);
        }
        assert_eq!(user_bytes(0), 0);
        drop(root_pipes);
    }

    // Per-user quota: POLLOUT/write consistency, empty-drain refund, partial writes, and blocking wakeup.
    let uid = 4242u32;
    assert_eq!(user_bytes(uid), 0);
    let max_pipes = MAX_USER_BYTES / chunk.len();
    let mut pipes = Vec::with_capacity(max_pipes + 2);
    for _ in 0..max_pipes {
        let p = Pipe::new_for(Some(uid));
        assert_eq!(p.write(&chunk, Sleep::NOT), Ok(chunk.len()));
        pipes.push(p);
    }
    assert_eq!(user_bytes(uid), MAX_USER_BYTES);

    // At full quota, a new pipe is NOT writable (no POLLOUT) and non-blocking write returns EAGAIN.
    let extra = Pipe::new_for(Some(uid));
    assert_eq!(extra.writable(), (false, true));
    assert_eq!(extra.write(&chunk[..4096], Sleep::NOT), Err(Errno::EAGAIN));

    // Draining a pipe empty via read (without closing) frees its buffer and refunds its charge.
    let mut drain_buf = alloc::vec![0u8; chunk.len()];
    assert_eq!(pipes[0].read(&mut drain_buf, Sleep::NOT), Ok(chunk.len()));
    assert_eq!(user_bytes(uid), MAX_USER_BYTES - chunk.len());
    assert_eq!(extra.writable(), (true, true));

    // Leave 16 KiB of remaining quota (32 KiB in pipes[0] + 16 KiB in helper) and verify partial write.
    assert_eq!(pipes[0].write(&chunk[..32 << 10], Sleep::NOT), Ok(32 << 10));
    let helper = Pipe::new_for(Some(uid));
    assert_eq!(helper.write(&chunk[..16 << 10], Sleep::NOT), Ok(16 << 10));
    assert_eq!(user_bytes(uid), MAX_USER_BYTES - (16 << 10));
    assert_eq!(extra.writable(), (true, true));
    assert_eq!(extra.write(&chunk, Sleep::NOT), Ok(16 << 10));
    assert_eq!(user_bytes(uid), MAX_USER_BYTES);
    assert_eq!(extra.writable(), (false, true));
    assert_eq!(extra.write(&chunk[..4096], Sleep::NOT), Err(Errno::EAGAIN));

    // Reading 8 KiB from `extra` leaves 8 KiB of existing buffer room while quota stays at 4 MiB.
    assert_eq!(
        extra.read(&mut drain_buf[..8 << 10], Sleep::NOT),
        Ok(8 << 10)
    );
    assert_eq!(user_bytes(uid), MAX_USER_BYTES);
    assert_eq!(extra.writable(), (true, true));
    assert_eq!(extra.write(&chunk[..12 << 10], Sleep::NOT), Ok(8 << 10));
    assert_eq!(extra.writable(), (false, true));

    // Blocking writer at full quota wakes up and succeeds once another pipe drains empty.
    let blocked_pipe = Pipe::new_for(Some(uid));
    let bp = blocked_pipe.clone();
    let done = Arc::new((AtomicBool::new(false), SpinLock::new(None)));
    let d = done.clone();
    let _writer = sched::spawn("[pipe-wait]", Class::Fair, move || {
        let buf = alloc::vec![0x33u8; 4096];
        let r = bp.write(&buf, Sleep::INTERRUPTIBLE);
        *d.1.lock() = Some(r);
        d.0.store(true, Ordering::Release);
    })
    .expect("spawn pipe-wait");
    sched::sleep_ns(20 * MS);
    assert!(
        !done.0.load(Ordering::Acquire),
        "blocking pipe write did not wait at full quota"
    );
    assert_eq!(pipes[1].read(&mut drain_buf, Sleep::NOT), Ok(chunk.len()));
    let deadline = now_ns() + 2_000 * MS;
    while !done.0.load(Ordering::Acquire) && now_ns() < deadline {
        sched::sleep_ns(5 * MS);
    }
    assert!(
        done.0.load(Ordering::Acquire),
        "blocking pipe write did not wake"
    );
    assert_eq!(*done.1.lock(), Some(Ok(4096)));

    // Closing a reader also frees its buffer immediately.
    pipes[2].close_reader();
    drop((blocked_pipe, helper, extra, pipes));
    assert_eq!(user_bytes(uid), 0);
}

/// Issue 5: Process and thread slot reservations cannot be exceeded by parallel callers.
fn slot_limits() {
    use crate::user::table::{self, MAX_PROCESSES, MAX_USER_PROCESSES, ProcessSlot};

    // Per-user process limit under concurrency.
    let uid = 7777u32;
    let held: Arc<SpinLock<Vec<ProcessSlot>>> = Arc::new(SpinLock::new(Vec::new()));
    let h = held.clone();
    in_threads(8, move |_| {
        let mut local = Vec::new();
        for _ in 0..100 {
            if let Ok(slot) = table::reserve(uid) {
                local.push(slot);
            }
        }
        h.lock().extend(local);
    });
    assert_eq!(held.lock().len(), MAX_USER_PROCESSES);
    assert!(matches!(table::reserve(uid), Err(Errno::EAGAIN)));
    // Another user still has room.
    let other = table::reserve(uid + 1).expect("other uid slot");
    drop(other);
    held.lock().clear();
    // Dropping returns all slots.
    let again = table::reserve(uid).expect("slot after release");
    drop(again);

    // Total process limit.
    let existing = table::count();
    let mut total = Vec::with_capacity(MAX_PROCESSES);
    while let Ok(slot) = table::reserve(0) {
        total.push(slot);
        assert!(total.len() <= MAX_PROCESSES - existing);
    }
    assert_eq!(total.len(), MAX_PROCESSES - existing);
    drop(total);

    // Thread limit under concurrency.
    let thr_held: Arc<SpinLock<Vec<sched::ThreadSlot>>> = Arc::new(SpinLock::new(Vec::new()));
    let th = thr_held.clone();
    in_threads(8, move |_| {
        let mut local = Vec::new();
        while let Ok(slot) = sched::ThreadSlot::reserve(sched::MAX_THREADS) {
            local.push(slot);
            if local.len() >= 600 {
                break;
            }
        }
        th.lock().extend(local);
    });
    let mut live = 0usize;
    sched::for_each(|_| live += 1);
    let got = thr_held.lock().len();
    assert!(
        live + got <= sched::MAX_THREADS,
        "thread limit exceeded: {live} live + {got} reserved > {}",
        sched::MAX_THREADS
    );
    // Fill any remaining slots up to MAX_THREADS and confirm EAGAIN.
    while let Ok(slot) = sched::ThreadSlot::reserve(sched::MAX_THREADS) {
        thr_held.lock().push(slot);
    }
    assert!(matches!(
        sched::ThreadSlot::reserve(sched::MAX_THREADS),
        Err(Errno::EAGAIN)
    ));
    thr_held.lock().clear();
    let ok = sched::ThreadSlot::reserve(sched::MAX_THREADS).expect("thread slot after release");
    drop(ok);
}

/// Issues 7, 9, and 14: non-ESPIPE size() errors propagate, read fault restores offset, and RNG is seeded.
fn file_read_write_errors() {
    use crate::file::{File, OpenFile, calls};
    use fe_abi::fs::{Stat, open};

    struct BrokenDisk;
    impl File for BrokenDisk {
        fn stat(&self) -> fe_abi::Result<Stat> {
            Ok(Stat::default())
        }
        fn size(&self) -> fe_abi::Result<u64> {
            Err(Errno::EIO)
        }
        fn read(&self, _at: &mut u64, _buf: &mut [u8], _how: Sleep) -> fe_abi::Result<usize> {
            panic!("read must not fall back to stream on EIO");
        }
        fn write(&self, _at: &mut u64, _buf: &[u8], _how: Sleep) -> fe_abi::Result<usize> {
            panic!("write must not fall back to stream on EIO");
        }
    }

    struct MemFile(usize);
    impl File for MemFile {
        fn stat(&self) -> fe_abi::Result<Stat> {
            Ok(Stat::default())
        }
        fn size(&self) -> fe_abi::Result<u64> {
            Ok(self.0 as u64)
        }
        fn read(&self, at: &mut u64, buf: &mut [u8], _how: Sleep) -> fe_abi::Result<usize> {
            let start = (*at as usize).min(self.0);
            let n = buf.len().min(self.0 - start);
            for (i, b) in buf[..n].iter_mut().enumerate() {
                *b = ((start + i) & 0xFF) as u8;
            }
            *at += n as u64;
            Ok(n)
        }
    }

    // Issue 9: EIO from size() must not fall back to stream offset 0.
    let broken = OpenFile::new(Arc::new(BrokenDisk), open::READ | open::WRITE);
    assert_eq!(
        calls::read_with(&broken, None, 16, |_, _| Ok(())),
        Err(Errno::EIO)
    );
    assert_eq!(
        calls::write_with(&broken, None, 16, |_, _| Ok(())),
        Err(Errno::EIO)
    );

    // Issue 7: fault on chunk 1 restores offset; fault on chunk 2 returns chunk 1 and keeps chunk 1 offset.
    let mem = OpenFile::new(Arc::new(MemFile(128 << 10)), open::READ);
    assert_eq!(
        calls::read_with(&mem, None, 128 << 10, |_, _| Err(Errno::EFAULT)),
        Err(Errno::EFAULT)
    );
    let mut first = [0u8; 4];
    assert_eq!(
        calls::read_with(&mem, None, 4, |_, data| {
            first.copy_from_slice(data);
            Ok(())
        }),
        Ok(4)
    );
    assert_eq!(first, [0, 1, 2, 3]);

    // Second chunk fails after first 64 KiB chunk succeeds.
    let mut chunks = 0usize;
    let res = calls::read_with(&mem, None, 128 << 10, |done, _| {
        chunks += 1;
        if done > 0 { Err(Errno::EFAULT) } else { Ok(()) }
    });
    assert_eq!(res, Ok(64 << 10));
    assert_eq!(chunks, 2);
    // Next read must start at 4 + 65536 (the failed chunk was put back).
    let mut next = [0u8; 1];
    assert_eq!(
        calls::read_with(&mem, None, 1, |_, data| {
            next[0] = data[0];
            Ok(())
        }),
        Ok(1)
    );
    assert_eq!(next[0], 4);

    // Issue 14: fill_seeded blocks while unseeded (unlike unseeded fill) and wakes on interrupt.
    if crate::random::is_seeded() {
        let mut raw = [0u8; 8];
        assert_eq!(crate::random::fill_seeded(&mut raw), Ok(()));
    } else {
        let done = Arc::new((AtomicBool::new(false), SpinLock::new(None)));
        let d = done.clone();
        let t = sched::spawn("[seed-test]", Class::Fair, move || {
            let mut raw = [0u8; 8];
            let r = crate::random::fill_seeded(&mut raw);
            *d.1.lock() = Some(r);
            d.0.store(true, Ordering::Release);
        })
        .expect("spawn seed-test");
        sched::sleep_ns(30 * MS);
        assert!(
            !done.0.load(Ordering::Acquire),
            "fill_seeded returned while RNG was unseeded"
        );
        t.interrupt();
        let deadline = now_ns() + 2_000 * MS;
        while !done.0.load(Ordering::Acquire) && now_ns() < deadline {
            sched::sleep_ns(10 * MS);
        }
        assert!(done.0.load(Ordering::Acquire), "fill_seeded did not wake");
        assert_eq!(*done.1.lock(), Some(Err(Errno::EINTR)));
    }
}

/// Security #1: In-flight PID/TID reservations survive wraparound and concurrent callers without collision.
fn pid_reservation_no_collision() {
    let saved = sched::swap_next_id((1 << 22) - 1);
    let r1 = sched::reserve_id().expect("reserve near wrap");
    let r2 = sched::reserve_id().expect("reserve after wrap");
    assert_ne!(r1.id(), r2.id());
    // Force next_id directly back onto the in-flight reserved id and confirm it is skipped.
    sched::swap_next_id(r1.id());
    let r3 = sched::reserve_id().expect("reserve must skip in-flight id");
    assert_ne!(r3.id(), r1.id());
    assert_ne!(r3.id(), r2.id());
    // Force next_id directly onto a live thread's id and confirm it is skipped.
    let live_id = sched::current().id();
    if live_id > 0 {
        sched::swap_next_id(live_id);
        let r_live = sched::reserve_id().expect("reserve must skip live thread id");
        assert_ne!(r_live.id(), live_id);
        drop(r_live);
    }
    // Dropping a reservation releases its id for reuse.
    let freed_id = r1.id();
    drop(r1);
    sched::swap_next_id(freed_id);
    let reused = sched::reserve_id().expect("dropped id reusable");
    assert_eq!(reused.id(), freed_id);
    drop((reused, r2, r3));

    // Concurrent reservations wrapping around MAX_ID must all be strictly unique.
    sched::swap_next_id((1 << 22) - 4);
    let held: Arc<SpinLock<Vec<sched::ReservedId>>> = Arc::new(SpinLock::new(Vec::new()));
    let h = held.clone();
    in_threads(8, move |_| {
        let mut local = Vec::with_capacity(32);
        for _ in 0..32 {
            local.push(sched::reserve_id().expect("concurrent reserve"));
        }
        h.lock().extend(local);
    });
    let mut ids: Vec<i32> = held.lock().iter().map(|r| r.id()).collect();
    assert_eq!(ids.len(), 256);
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 256, "duplicate ids handed out across wraparound");
    held.lock().clear();
    sched::swap_next_id(saved);
}

/// Security #3: Discarding an unstarted user thread breaks the Process <-> Thread Arc cycle and frees frames.
fn discard_frees_failed_spawn() {
    use crate::arch::trap::TrapFrame;
    use crate::sync::RawSleep;
    use crate::user::Process;
    use fe_vfs::{MountOptions, Vfs};

    let vfs = Vfs::<RawSleep>::new(
        crate::file::tree::memory_fs(0o755),
        MountOptions::new("test"),
        crate::time::realtime,
    )
    .expect("test vfs");
    let root = Arc::new(vfs.root_dir().expect("root dir"));
    let rw = Some(Prot {
        write: true,
        exec: false,
    });
    let fill = alloc::vec![0xCCu8; 16 * PAGE_SIZE];
    // Warm up slabs with one discarded iteration before taking baseline frames.
    let run_once = || {
        let space = AddressSpace::new().expect("space");
        let base = space
            .map(None, 16 * PAGE_SIZE, rw, Backing::Anonymous)
            .expect("map");
        space.write(base, &fill).expect("fault pages");
        let pid = sched::reserve_id().expect("reserve id");
        let process = Process::new_for_test(pid.id(), space, root.clone());
        let thread = sched::new_user(
            process.clone(),
            pid,
            "failed-spawn",
            TrapFrame::default(),
            0,
            0,
        )
        .expect("new_user");
        process.add_thread(&thread).expect("add_thread");
        let weak_proc = Arc::downgrade(&process);
        let weak_thread = Arc::downgrade(&thread);
        sched::discard(thread);
        drop(process);
        assert!(
            weak_thread.upgrade().is_none(),
            "discarded thread remained alive"
        );
        assert!(
            weak_proc.upgrade().is_none(),
            "discarded process remained alive in Arc cycle"
        );
    };
    run_once();
    let before = frame::stats().1;
    for _ in 0..48 {
        run_once();
    }
    let after = frame::stats().1;
    assert!(
        after + 16 >= before,
        "failed spawns leaked frames: {before} before, {after} after"
    );
}

/// Security #6 & Functional #5: SHM reserves count/page limits atomically and create_for blocks when unseeded.
fn shm_limits_and_unseeded() {
    use crate::user::shm::{self, MAX_PER_PROCESS, ShmSlot};

    // Per-process object limit under concurrency.
    let pid = 8888i32;
    let held: Arc<SpinLock<Vec<ShmSlot>>> = Arc::new(SpinLock::new(Vec::new()));
    let h = held.clone();
    in_threads(8, move |_| {
        let mut local = Vec::new();
        for _ in 0..64 {
            if let Ok(slot) = ShmSlot::reserve(pid, PAGE_SIZE) {
                local.push(slot);
            }
        }
        h.lock().extend(local);
    });
    assert_eq!(held.lock().len(), MAX_PER_PROCESS);
    assert_eq!(ShmSlot::reserve(pid, PAGE_SIZE).err(), Some(Errno::EMFILE));
    held.lock().clear();
    let ok = ShmSlot::reserve(pid, PAGE_SIZE).expect("slot after drop");
    drop(ok);

    // Half-RAM page limit under concurrency across distinct PIDs.
    let half_pages = frame::stats().0 / 2;
    let chunk_pages = (half_pages / 6).max(1);
    let chunk_bytes = chunk_pages * PAGE_SIZE;
    let page_held: Arc<SpinLock<Vec<ShmSlot>>> = Arc::new(SpinLock::new(Vec::new()));
    let ph = page_held.clone();
    in_threads(8, move |i| {
        let mut local = Vec::new();
        for _ in 0..4 {
            if let Ok(slot) = ShmSlot::reserve(9000 + i as i32, chunk_bytes) {
                local.push(slot);
            }
        }
        ph.lock().extend(local);
    });
    let got = page_held.lock().len();
    assert!(
        got * chunk_pages <= half_pages,
        "shm reserved {} pages > half RAM {}",
        got * chunk_pages,
        half_pages
    );
    assert!(got > 0, "shm refused all reservations");
    assert_eq!(
        ShmSlot::reserve(9999, chunk_bytes).err(),
        Some(Errno::ENOMEM)
    );
    page_held.lock().clear();

    // Direct shm::create_for must block while RNG is unseeded (fails if fill_seeded reverts to fill).
    assert!(
        !crate::random::is_seeded(),
        "expected unseeded RNG during selftest"
    );
    let done = Arc::new((AtomicBool::new(false), SpinLock::new(None)));
    let d = done.clone();
    let t = sched::spawn("[shm-seed]", Class::Fair, move || {
        let r = shm::create_for(9998, PAGE_SIZE);
        *d.1.lock() = Some(r);
        d.0.store(true, Ordering::Release);
    })
    .expect("spawn shm-seed");
    sched::sleep_ns(30 * MS);
    assert!(
        !done.0.load(Ordering::Acquire),
        "shm::create_for returned while RNG was unseeded"
    );
    t.interrupt();
    let deadline = now_ns() + 2_000 * MS;
    while !done.0.load(Ordering::Acquire) && now_ns() < deadline {
        sched::sleep_ns(10 * MS);
    }
    assert!(
        done.0.load(Ordering::Acquire),
        "shm::create_for did not wake"
    );
    assert_eq!(*done.1.lock(), Some(Err(Errno::EINTR)));
}

fn entropy_hashes_outside_lock() {
    let buf = alloc::vec![0x5Au8; 512 * 1024];
    let t0 = now_ns();
    crate::random::add_entropy(&buf, false);
    let single_ns = (now_ns() - t0).max(1);

    let active = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let fills = Arc::new(AtomicUsize::new(0));
    let max_wait = Arc::new(AtomicU64::new(0));

    let (a, d, f, m) = (
        active.clone(),
        done.clone(),
        fills.clone(),
        max_wait.clone(),
    );
    let reader = sched::spawn("[rng-fill]", Class::Fair, move || {
        let mut out = [0u8; 32];
        while !a.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
        while !d.load(Ordering::Acquire) {
            let start = now_ns();
            crate::random::fill(&mut out);
            let dt = now_ns().saturating_sub(start);
            m.fetch_max(dt, Ordering::Relaxed);
            f.fetch_add(1, Ordering::Relaxed);
        }
    })
    .expect("spawn rng-fill");

    active.store(true, Ordering::Release);
    for _ in 0..4 {
        crate::random::add_entropy(&buf, false);
    }
    done.store(true, Ordering::Release);

    let deadline = now_ns() + 5_000 * MS;
    while !reader.is_dead() && now_ns() < deadline {
        sched::sleep_ns(5 * MS);
    }
    assert!(
        reader.is_dead(),
        "rng-fill reader thread did not exit before deadline"
    );

    let got_fills = fills.load(Ordering::Relaxed);
    let worst = max_wait.load(Ordering::Relaxed);
    let mut a = [0u8; 32];
    let mut b = [0u8; 32];
    crate::random::fill(&mut a);
    crate::random::fill(&mut b);
    assert_ne!(a, [0u8; 32]);
    assert_ne!(a, b);
    info!(
        "selftest: entropy single {} us, worst fill {} us, {got_fills} fills during 4x512 KiB",
        single_ns / 1000,
        worst / 1000
    );
    // When hashing happened inside KEY.lock(), only ~1 fill could sneak in between calls (<= 8).
    // With hashing outside KEY.lock(), thousands of fills run concurrently across cores.
    assert!(
        got_fills >= 100,
        "only {got_fills} fills ran during 4x512 KiB add_entropy (key lock held while hashing)"
    );
}

fn screen_mode_change() {
    crate::dev::screen::selftest_mode_change();
}

fn governor_load() {
    crate::dev::board::selftest_governor_load();
}

fn uart_tx_lock() {
    crate::uart::selftest_tx_lock();
}

fn poll_set_dedup() {
    let q1 = Arc::new(WaitQueue::new());
    let q2 = Arc::new(WaitQueue::new());
    let mut set =
        PollSet::try_new([&*q1, &*q2, &*q1, &*q2, &*q1].into_iter()).expect("PollSet::try_new");
    assert_eq!(set.len(), 2, "duplicate queues must be deduplicated");
    let flag = Arc::new(AtomicBool::new(false));
    let (q2_w, flag_w) = (q2.clone(), flag.clone());
    let _ = sched::spawn("[poll-wake]", Class::Fair, move || {
        sched::sleep_ns(10 * MS);
        flag_w.store(true, Ordering::Release);
        q2_w.wake_all();
    })
    .expect("spawn poll-wake");
    set.wait_until(Sleep::until(now_ns() + 2_000 * MS), || {
        flag.load(Ordering::Acquire)
    })
    .expect("poll set wake");
}

fn per_user_quotas() {
    // 1. Per-UID mapped area cap across multiple address spaces.
    let uid = 42424u32;
    let s1 = AddressSpace::new_for(uid).expect("space 1");
    let s2 = AddressSpace::new_for(uid).expect("space 2");
    let s3 = AddressSpace::new_for(uid).expect("space 3");
    let prot = Some(Prot {
        write: true,
        exec: false,
    });
    for _ in 0..4096 {
        s1.map(None, PAGE_SIZE, prot, Backing::Anonymous)
            .expect("map s1");
    }
    for _ in 0..4096 {
        s2.map(None, PAGE_SIZE, prot, Backing::Anonymous)
            .expect("map s2");
    }
    assert_eq!(
        s3.map(None, PAGE_SIZE, prot, Backing::Anonymous),
        Err(Errno::ENOMEM),
        "non-root user exceeded MAX_USER_AREAS across spaces"
    );
    drop(s1);
    drop(s2);
    // Dropping releases the user quota cleanly.
    s3.map(None, PAGE_SIZE, prot, Backing::Anonymous)
        .expect("map after release");
    drop(s3);

    // 2. Per-UID SHM cap across multiple PIDs.
    let mut slots = Vec::new();
    for i in 0..crate::user::shm::MAX_PER_USER {
        let pid = 70_000 + (i as i32 / 128);
        slots.push(crate::user::shm::ShmSlot::reserve_for(pid, uid, PAGE_SIZE).expect("shm slot"));
    }
    assert_eq!(
        crate::user::shm::ShmSlot::reserve_for(79_999, uid, PAGE_SIZE).err(),
        Some(Errno::EMFILE),
        "non-root user exceeded MAX_PER_USER shm objects"
    );
    drop(slots);

    // 3. Per-UID thread slot cap.
    let mut tslots = Vec::new();
    for _ in 0..crate::sched::MAX_USER_THREADS {
        tslots.push(
            crate::sched::ThreadSlot::reserve_for(Some(uid), crate::sched::MAX_THREADS)
                .expect("thread slot"),
        );
    }
    assert_eq!(
        crate::sched::ThreadSlot::reserve_for(Some(uid), crate::sched::MAX_THREADS,).err(),
        Some(Errno::EAGAIN),
        "non-root user exceeded MAX_USER_THREADS"
    );
    drop(tslots);
    // Released cleanly.
    let _ok = crate::sched::ThreadSlot::reserve_for(Some(uid), crate::sched::MAX_THREADS)
        .expect("thread slot after release");
}

fn oom_victim_priority() {
    use crate::sync::RawSleep;
    use fe_vfs::{MountOptions, Vfs};
    let vfs = Vfs::<RawSleep>::new(
        crate::file::tree::memory_fs(0o755),
        MountOptions::new("oom-test"),
        crate::time::realtime,
    )
    .expect("oom test vfs");
    let dir = Arc::new(vfs.root_dir().expect("root dir"));
    let prot = Some(Prot {
        write: true,
        exec: false,
    });
    let init_sp = AddressSpace::new().expect("init space");
    let root_sp = AddressSpace::new().expect("root space");
    let user_sp = AddressSpace::new_for(1000).expect("user space");
    // Give root process significantly more memory than the unprivileged process.
    let r_va = root_sp
        .map(None, 64 * PAGE_SIZE, prot, Backing::Anonymous)
        .expect("root map");
    let zeros = alloc::vec![1u8; 64 * PAGE_SIZE];
    root_sp.write(r_va, &zeros).expect("root touch");
    let u_va = user_sp
        .map(None, 2 * PAGE_SIZE, prot, Backing::Anonymous)
        .expect("user map");
    user_sp
        .write(u_va, &[2u8; 2 * PAGE_SIZE])
        .expect("user touch");

    let p_init = crate::user::Process::new_for_test_uid(1, 0, init_sp, dir.clone());
    let p_root = crate::user::Process::new_for_test_uid(10, 0, root_sp, dir.clone());
    let p_user = crate::user::Process::new_for_test_uid(20, 1000, user_sp, dir);
    let victim =
        crate::user::memory::choose_victim(&[p_init.clone(), p_root.clone(), p_user.clone()])
            .expect("victim");
    assert_eq!(
        victim.pid, 20,
        "OOM killer must prefer unprivileged user over root"
    );
    // Without unprivileged processes, root (non-PID-1) is picked, never PID 1.
    let victim2 = crate::user::memory::choose_victim(&[p_init, p_root]).expect("victim2");
    assert_eq!(victim2.pid, 10, "OOM killer must never pick PID 1");
}

fn hdmi_console_render() {
    let width = 128u32;
    let height = 32u32;
    let stride = width * 4;
    let mut pixels = alloc::vec![0u8; (stride * height) as usize];
    let fg = 0x00FF_FFFFu32;
    let bg = 0x0010_1418u32;
    let fb = crate::dev::screen::ConsoleSurface {
        base: pixels.as_mut_ptr(),
        width,
        height,
        stride,
        fg,
        bg,
    };
    let mut col = 0u32;
    let mut row = 0u32;
    crate::dev::screen::render_text_to_fb(&fb, &mut col, &mut row, b"Ferrite\nOK");
    assert_eq!(row, 1);
    assert_eq!(col, 2);
    // Verify foreground pixels were rendered on both row 0 ('F') and row 1 ('O').
    let has_fg_in_band = |y0: u32, y1: u32| -> bool {
        for y in y0..y1 {
            for x in 0..width {
                let off = (y * stride + x * 4) as usize;
                let px = u32::from_le_bytes([
                    pixels[off],
                    pixels[off + 1],
                    pixels[off + 2],
                    pixels[off + 3],
                ]);
                if px == fg {
                    return true;
                }
            }
        }
        false
    };
    assert!(has_fg_in_band(0, 8), "row 0 should contain glyph pixels");
    assert!(has_fg_in_band(8, 16), "row 1 should contain glyph pixels");
}

fn board_desc() {
    crate::board::selftest_board_desc();
}

fn pins_and_rt() {
    crate::dev::pins::selftest_pins_and_rt();
}
