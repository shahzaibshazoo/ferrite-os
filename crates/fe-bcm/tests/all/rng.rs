use std::sync::{Arc, Mutex};

use fe_bcm::{Error, Rng};
use fe_hal::Mmio;
use fe_hal::mock::TestLock;

use crate::env::TestEnv;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Gives words only after as many bits as the threshold says, then for
    /// ever. The worst case for a driver.
    Board,
    /// QEMU: words only while the bit counter is below the threshold.
    Emulator,
}

#[derive(Default)]
struct Regs {
    ctrl: u32,
    threshold: u32,
    bits: u32,
    status: u32,
    in_reset: bool,
    fifo: u32,
    last: u64,
    given: u32,
    resets: u32,
    /// The bit generator does nothing.
    dead: bool,
    /// Bits are counted but no words come out.
    mute: bool,
    /// A health test fails after this many words.
    fail_after: Option<u32>,
    fail_for_ever: bool,
}

#[derive(Clone)]
struct Model {
    env: &'static TestEnv,
    kind: Kind,
    regs: Arc<Mutex<Regs>>,
}

impl Model {
    fn new(kind: Kind) -> (&'static TestEnv, Model, Rng<Model, TestLock>) {
        let env = TestEnv::leak();
        let model = Model {
            env,
            kind,
            regs: Arc::default(),
        };
        let rng = Rng::new(model.clone(), env);
        (env, model, rng)
    }

    /// One bit per microsecond, FIFO of 32 words.
    fn tick(&self, r: &mut Regs) {
        let now = self.env.time();
        let us = now.saturating_sub(r.last) as u32;
        r.last = now;
        if r.ctrl & 1 == 0 || r.dead || r.in_reset {
            return;
        }
        match self.kind {
            Kind::Board => {
                r.bits = r.bits.saturating_add(us);
                if r.bits >= r.threshold && !r.mute {
                    r.fifo = (r.fifo + us / 32).min(32);
                }
            }
            Kind::Emulator => {
                let words = (32 - r.fifo).min(us / 32 + 1);
                let bits = words * 32;
                if !r.mute && r.bits + bits < r.threshold {
                    r.bits += bits;
                    r.fifo += words;
                }
            }
        }
    }
}

impl Mmio for Model {
    fn read32(&self, offset: usize) -> u32 {
        let mut r = self.regs.lock().unwrap();
        self.tick(&mut r);
        match offset {
            0x00 => r.ctrl,
            0x04 | 0x08 => 0,
            0x0C => r.bits,
            0x10 => r.threshold,
            0x18 => {
                if r.fail_for_ever || r.fail_after.is_some_and(|n| r.given >= n) {
                    r.status |= 1 << 5;
                }
                r.status
            }
            0x20 => {
                assert!(r.fifo > 0, "read of an empty FIFO");
                r.fifo -= 1;
                r.given += 1;
                r.given.wrapping_mul(0x9E37_79B9)
            }
            0x24 => r.fifo,
            _ => panic!("read of RNG register {offset:#x}"),
        }
    }

    fn write32(&self, offset: usize, value: u32) {
        let mut r = self.regs.lock().unwrap();
        self.tick(&mut r);
        match offset {
            0x00 => {
                let was = r.ctrl & 1;
                r.ctrl = value;
                if was == 0 && value & 1 != 0 && self.kind == Kind::Emulator {
                    r.bits = 17;
                    r.fifo = 0;
                }
            }
            0x04 => {
                if value & 1 != 0 {
                    r.resets += 1;
                    r.ctrl = 0;
                    r.threshold = 0;
                    r.bits = 0;
                    r.status = 1 << 17;
                    r.fifo = 0;
                    r.given = 0;
                    r.fail_after = None;
                }
                r.in_reset = value & 1 != 0;
            }
            0x08 => {}
            0x10 => {
                r.threshold = value;
                if self.kind == Kind::Emulator {
                    r.bits = value.wrapping_add(1);
                }
            }
            0x18 => r.status &= !value,
            0x1C | 0x24 => {}
            _ => panic!("write of RNG register {offset:#x}"),
        }
    }
}

#[test]
fn starts_after_the_warm_up() {
    let (env, model, rng) = Model::new(Kind::Board);
    assert_eq!(rng.try_read_word(), None, "not started");
    rng.start().unwrap();
    assert!((262_144..400_000).contains(&env.time()), "{}", env.time());
    assert_eq!(rng.resets(), 1, "the warm up is not taken for a stall");
    assert_eq!(model.regs.lock().unwrap().ctrl, 3 << 13 | 0x1FFF);
    rng.stop();
    assert_eq!(model.regs.lock().unwrap().ctrl & 0x1FFF, 0);
}

#[test]
fn fills_buffers_of_any_length() {
    let (_, _, rng) = Model::new(Kind::Board);
    rng.start().unwrap();
    for len in [0, 1, 3, 4, 5, 1000] {
        let mut out = vec![0; len];
        rng.fill(&mut out, 100_000).unwrap();
        assert!(len < 4 || out.iter().any(|&b| b != 0));
    }
}

#[test]
fn the_emulator_keeps_going_past_its_limit() {
    let (_, model, rng) = Model::new(Kind::Emulator);
    rng.start().unwrap();
    // More than the 32 KiB that fit below the threshold.
    let mut out = vec![0; 100_000];
    rng.fill(&mut out, 500_000).unwrap();
    assert!(model.regs.lock().unwrap().resets >= 3);
}

#[test]
fn a_failed_health_test_resets_the_generator() {
    let (env, model, rng) = Model::new(Kind::Board);
    rng.start().unwrap();
    model.regs.lock().unwrap().fail_after = Some(3);
    let mut out = [0; 64];
    rng.fill(&mut out, 1_000_000).unwrap();
    assert_eq!(rng.resets(), 2);
    assert!(
        env.log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("Warn"))
    );

    model.regs.lock().unwrap().fail_for_ever = true;
    let mut out = [0xAA; 16];
    assert_eq!(rng.fill(&mut out, 10_000_000), Err(Error::Hardware));
    assert_eq!(out, [0; 16], "no partial output");
    assert_eq!(rng.try_read_word(), None);
}

#[test]
fn a_fault_seen_by_two_cores_is_repaired_once() {
    let (env, model, rng) = Model::new(Kind::Board);
    let rng = Arc::new(rng);
    rng.start().unwrap();
    let mut out = [0; 4];
    model.regs.lock().unwrap().fail_after = Some(0);
    // The other core repairs the fault between the look and the reset.
    let other = rng.clone();
    env.at_next_log(move || other.start().unwrap());
    rng.fill(&mut out, 1_000_000).unwrap();
    assert_eq!(rng.resets(), 2, "start and the other core, no third reset");
}

#[test]
fn a_generator_that_never_answers() {
    let (env, model, rng) = Model::new(Kind::Board);
    model.regs.lock().unwrap().dead = true;
    let before = env.time();
    assert_eq!(rng.start(), Err(Error::Hardware));
    assert!(env.time() - before < 1_000_000);

    model.regs.lock().unwrap().dead = false;
    model.regs.lock().unwrap().mute = true;
    let before = env.time();
    assert_eq!(rng.read_word(50_000), Err(Error::Timeout));
    assert!((50_000..100_000).contains(&(env.time() - before)));
}
