//! Tests of the whole stack against a software bus.

mod bus;
mod env;
mod hostile;
mod input;
mod models;
mod reports;
mod storage;
mod topology;

use bus::Bus;
use env::{TestEnv, TestSink};
use fe_hal::mock::TestLock;
use fe_usb::{Leds, UsbStack};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A stack with its two threads, as the kernel runs them.
pub struct Rig {
    pub env: &'static TestEnv,
    pub bus: Arc<Bus>,
    pub sink: Arc<TestSink>,
    pub leds: Arc<Leds>,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Rig {
    pub fn new() -> Rig {
        let env = TestEnv::leak();
        let bus = Bus::new(env, 2);
        let sink = Arc::new(TestSink::default());
        let mut stack = UsbStack::<TestLock>::new(env, bus.clone(), sink.clone());
        let mut worker = stack.storage_worker().unwrap();
        assert!(stack.storage_worker().is_none());
        let leds = stack.leds();
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let run = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                stack.run_once(20_000);
            }
        });
        let s = stop.clone();
        let store = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                worker.run_once(20_000);
            }
        });
        Rig {
            env,
            bus,
            sink,
            leds,
            stop,
            threads: vec![run, store],
        }
    }

    pub fn wait(&self, what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            for t in &self.threads {
                assert!(
                    !t.is_finished(),
                    "a stack thread died while waiting for {what}"
                );
            }
            if start.elapsed() > Duration::from_secs(20) {
                for (level, line) in self.env.log.lock().unwrap().iter() {
                    eprintln!("[{level:?}] {line}");
                }
                panic!(
                    "waited in vain for {what}, breaches: {:?}",
                    self.bus.violations()
                );
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Lets the stack run for a while, in virtual milliseconds.
    pub fn run_for(&self, ms: u64) {
        fe_hal::Env::sleep_us(self.env, ms * 1000);
    }

    pub fn inputs(&self) -> usize {
        self.sink.0.lock().unwrap().inputs.len()
    }
    pub fn disks(&self) -> usize {
        self.sink.0.lock().unwrap().disks.len()
    }
    pub fn devices(&self) -> usize {
        self.sink.0.lock().unwrap().devices.len()
    }

    pub fn check(&self) {
        let v = self.bus.violations();
        assert!(v.is_empty(), "breaches of the bus rules: {v:#?}");
        for t in &self.threads {
            assert!(!t.is_finished(), "a stack thread died");
        }
    }
}

impl Default for Rig {
    fn default() -> Rig {
        Rig::new()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let r = t.join();
            if !std::thread::panicking() {
                r.expect("a stack thread panicked");
            }
        }
    }
}
