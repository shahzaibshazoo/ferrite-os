use super::*;
use crate::thread;
use crate::time::Instant;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;

fn unpoisoned<T>(r: LockResult<T>) -> T {
    r.unwrap_or_else(|e| e.into_inner())
}

#[test]
fn mutex_keeps_counts_under_contention() {
    let total = Arc::new(Mutex::new((0u64, 0u64)));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let total = total.clone();
            thread::spawn(move || {
                for _ in 0..5000 {
                    let mut t = unpoisoned(total.lock());
                    // Two fields that only stay equal if nobody gets between.
                    t.0 += 1;
                    core::hint::spin_loop();
                    t.1 += 1;
                    assert_eq!(t.0, t.1);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(*unpoisoned(total.lock()), (40_000, 40_000));
}

#[test]
fn try_lock_reports_a_held_lock() {
    let m = Mutex::new(1);
    let guard = unpoisoned(m.lock());
    assert!(matches!(m.try_lock(), Err(TryLockError::WouldBlock)));
    drop(guard);
    assert!(m.try_lock().is_ok());
}

#[test]
fn condvar_wakes_and_times_out() {
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let start = Instant::now();
    let guard = unpoisoned(pair.0.lock());
    let (guard, result) = unpoisoned(pair.1.wait_timeout(guard, Duration::from_millis(30)));
    assert!(result.timed_out() && start.elapsed() >= Duration::from_millis(30));
    drop(guard);

    let other = pair.clone();
    let t = thread::spawn(move || {
        thread::sleep(Duration::from_millis(10));
        *unpoisoned(other.0.lock()) = true;
        other.1.notify_all();
    });
    let guard = unpoisoned(pair.0.lock());
    let (guard, result) = unpoisoned(pair.1.wait_timeout_while(
        guard,
        Duration::from_secs(10),
        |ready| !*ready,
    ));
    assert!(*guard && !result.timed_out());
    drop(guard);
    t.join().unwrap();

    let guard = unpoisoned(pair.0.lock());
    let (_, result) = unpoisoned(pair.1.wait_timeout_while(
        guard,
        Duration::from_millis(20),
        |_| true,
    ));
    assert!(result.timed_out());
}

#[test]
fn ping_pong_between_two_threads_loses_no_wakeup() {
    let pair = Arc::new((Mutex::new(0u32), Condvar::new()));
    let run = |parity: u32, pair: Arc<(Mutex<u32>, Condvar)>| {
        thread::spawn(move || {
            let mut n = unpoisoned(pair.0.lock());
            while *n < 2000 {
                if *n % 2 == parity {
                    *n += 1;
                    pair.1.notify_one();
                } else {
                    n = unpoisoned(pair.1.wait(n));
                }
            }
            pair.1.notify_one();
        })
    };
    let a = run(0, pair.clone());
    let b = run(1, pair.clone());
    a.join().unwrap();
    b.join().unwrap();
    assert_eq!(*unpoisoned(pair.0.lock()), 2000);
}

#[test]
fn rwlock_readers_share_and_writers_are_alone() {
    let lock = Arc::new(RwLock::new(Vec::<u32>::new()));
    {
        let a = unpoisoned(lock.read());
        let b = unpoisoned(lock.read());
        assert!(a.is_empty() && b.is_empty());
        assert!(lock.try_write().is_err());
    }
    {
        let _w = unpoisoned(lock.write());
        assert!(lock.try_read().is_err() && lock.try_write().is_err());
    }
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let lock = lock.clone();
            thread::spawn(move || {
                for _ in 0..200 {
                    if i < 2 {
                        let mut v = unpoisoned(lock.write());
                        let n = v.len() as u32;
                        v.push(n);
                    } else {
                        let v = unpoisoned(lock.read());
                        assert!(v.iter().enumerate().all(|(i, &x)| i as u32 == x));
                    }
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(unpoisoned(lock.read()).len(), 400);
}

#[test]
fn once_values_are_computed_once() {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static VALUE: LazyLock<usize> = LazyLock::new(|| {
        thread::sleep(Duration::from_millis(10));
        CALLS.fetch_add(1, Ordering::SeqCst) + 41
    });
    let threads: Vec<_> = (0..8).map(|_| thread::spawn(|| *VALUE)).collect();
    for t in threads {
        assert_eq!(t.join().unwrap(), 41);
    }
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);

    let mut cell = OnceLock::new();
    assert_eq!(cell.get(), None);
    assert_eq!(cell.set(alloc::string::String::from("a")), Ok(()));
    assert_eq!(cell.set("b".into()), Err("b".into()));
    assert_eq!(cell.get_or_init(|| "c".into()), "a");
    assert_eq!(cell.take().as_deref(), Some("a"));
    assert_eq!(cell.get(), None);
}

#[test]
fn once_can_be_retried_after_a_panic_on_the_laptop() {
    let once = Once::new();
    let failed = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| {
        once.call_once(|| panic!("first try"));
    }));
    assert!(failed.is_err() && !once.is_completed());
    once.call_once(|| {});
    assert!(once.is_completed());
}

#[test]
fn channel_delivers_in_order_and_notices_hangups() {
    let (tx, rx) = mpsc::channel();
    let threads: Vec<_> = (0..4u32)
        .map(|id| {
            let tx = tx.clone();
            thread::spawn(move || {
                for i in 0..500u32 {
                    tx.send((id, i)).unwrap();
                }
            })
        })
        .collect();
    drop(tx);
    let mut next = [0u32; 4];
    for (id, i) in rx.iter() {
        assert_eq!(next[id as usize], i);
        next[id as usize] += 1;
    }
    assert_eq!(next, [500; 4]);
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    for t in threads {
        t.join().unwrap();
    }

    let (tx, rx) = mpsc::channel::<u8>();
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    assert_eq!(
        rx.recv_timeout(Duration::from_millis(5)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    drop(rx);
    assert_eq!(tx.send(3).unwrap_err().0, 3);
}

#[test]
fn bounded_channel_makes_the_sender_wait() {
    let (tx, rx) = mpsc::sync_channel(2);
    tx.send(1).unwrap();
    tx.try_send(2).unwrap();
    assert!(matches!(tx.try_send(3), Err(mpsc::TrySendError::Full(3))));
    let sent = Arc::new(AtomicUsize::new(0));
    let seen = sent.clone();
    let t = thread::spawn(move || {
        tx.send(3).unwrap();
        seen.store(1, Ordering::SeqCst);
    });
    thread::sleep(Duration::from_millis(20));
    assert_eq!(sent.load(Ordering::SeqCst), 0, "sent into a full channel");
    assert_eq!(rx.recv(), Ok(1));
    t.join().unwrap();
    assert_eq!(rx.iter().collect::<Vec<_>>(), [2, 3]);
}

#[test]
fn channel_without_room_hands_over() {
    let (tx, rx) = mpsc::sync_channel(0);
    assert!(matches!(tx.try_send(0), Err(mpsc::TrySendError::Full(0))));
    let sent = Arc::new(AtomicUsize::new(0));
    let seen = sent.clone();
    let t = thread::spawn(move || {
        tx.send(1).unwrap();
        seen.store(1, Ordering::SeqCst);
        // The receiver goes away while this one waits: it comes back.
        assert_eq!(tx.send(2).unwrap_err().0, 2);
    });
    thread::sleep(Duration::from_millis(20));
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    assert_eq!(rx.recv(), Ok(1));
    thread::sleep(Duration::from_millis(20));
    drop(rx);
    t.join().unwrap();
}
