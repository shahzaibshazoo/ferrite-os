//! The small parts of the board: firmware mailbox, random numbers, temperature, processor clock.

use crate::env::ENV;
use crate::mm::phys_to_virt;
use crate::sync::{Once, RawSpin};
use crate::time::now_ns;
use crate::{irq, random, sched};
use core::sync::atomic::{AtomicU32, Ordering};
use fe_abi::sys::SysInfo;
use fe_bcm::{
    ActivityLed, BoardRevision, ClockId, CpuClock, Firmware, Governor, Mailbox, Rng, Thermal,
    Watchdog,
};
use fe_hal::{Env, Level, RawMmio};

struct Board {
    mailbox: Option<Mailbox<RawMmio>>,
    rng: Rng<RawMmio, RawSpin>,
    thermal: Option<Thermal<RawMmio>>,
    watchdog: Watchdog<RawMmio, RawSpin>,
    revision: u32,
    serial: u64,
}

static BOARD: Once<Board> = Once::new();
static CLOCK_HZ: AtomicU32 = AtomicU32::new(0);
static THROTTLED: AtomicU32 = AtomicU32::new(0);

fn window(phys: u64) -> RawMmio {
    // SAFETY: all peripherals are in the linear map as device memory.
    unsafe { RawMmio::new(phys_to_virt(phys)) }
}

/// The interface to the boot firmware. Calls on it sleep. None when the firmware does not answer.
pub fn mailbox() -> Option<&'static Mailbox<RawMmio>> {
    BOARD.get()?.mailbox.as_ref()
}

pub fn watchdog() -> Option<&'static Watchdog<RawMmio, RawSpin>> {
    BOARD.get().map(|b| &b.watchdog)
}

/// True in QEMU, whose firmware reports no serial number.
pub fn is_emulated() -> bool {
    BOARD.get().is_some_and(|b| b.serial == 0)
}

/// Drives the green activity LED without taking any lock (no-op if board has no GPIO LED).
pub fn act_led_set(on: bool) {
    let desc = crate::board::current();
    if let Some(pin) = desc.act_led_pin {
        ActivityLed::with_pin(window(desc.gpio_phys), u32::from(pin)).set(on);
    }
}

/// Blinks the green activity LED `count` times (safe from panic context, no locks).
pub fn act_led_blink(count: u32, delay_us: impl FnMut(u64)) {
    let desc = crate::board::current();
    if let Some(pin) = desc.act_led_pin {
        ActivityLed::with_pin(window(desc.gpio_phys), u32::from(pin)).blink_code(count, delay_us);
    }
}

/// Reads SoC temperature in milli-Celsius, preferring direct MMIO sensor then firmware mailbox.
fn read_temp_milli_c(b: &Board) -> Option<i32> {
    if let Some(t) = &b.thermal
        && let Ok(mc) = t.read_milli_c()
    {
        return Some(mc);
    }
    b.mailbox.as_ref().and_then(|m| m.temperature().ok())
}

/// In a thread, before anything that needs the firmware or random numbers.
pub fn init() {
    let desc = crate::board::current();
    let firmware = match Mailbox::new(window(desc.mailbox_phys), &ENV) {
        Ok(m) => Some(m),
        Err(e) => {
            error!("board: no firmware mailbox: {e}");
            None
        }
    };
    let number = |r: Option<u64>| r.unwrap_or(0);
    BOARD.set(Board {
        revision: number(
            firmware
                .as_ref()
                .and_then(|m| m.board_revision().ok())
                .map(u64::from),
        ) as u32,
        serial: number(firmware.as_ref().and_then(|m| m.board_serial().ok())),
        mailbox: firmware,
        rng: Rng::with_kind(window(desc.rng_phys), &ENV, desc.rng_kind),
        thermal: desc.thermal_phys.map(|addr| Thermal::new(window(addr))),
        watchdog: Watchdog::new(window(desc.watchdog_phys)),
    });
    let Some(b) = BOARD.get() else { return };
    let revision = BoardRevision(b.revision);
    info!(
        "board: revision {:06x}, {}, serial {:016x}, last reset {:?}",
        b.revision,
        revision.model_name(),
        b.serial,
        b.watchdog.reset_reason()
    );
    if let Some(m) = &b.mailbox {
        irq::register(desc.mailbox_irq, 0, || {
            if let Some(m) = mailbox() {
                m.on_interrupt();
            }
        });
        m.enable_interrupt();
    }
    seed_random(b);
    start_governor(b);
}

fn seed_random(b: &'static Board) {
    random::add_entropy(crate::boot_info().serial.as_str().as_bytes(), false);
    if let Err(e) = b.rng.start() {
        error!("random: generator does not start: {e}");
    }
    let started = sched::spawn("[random]", sched::Class::Fair, || {
        loop {
            let mut seed = [0; 64];
            match b.rng.fill(&mut seed, 2_000_000) {
                Ok(()) => {
                    let first = !random::is_seeded();
                    random::add_entropy(&seed, true);
                    if first {
                        info!("random: ready");
                    }
                    sched::sleep_ns(300_000_000_000);
                }
                Err(e) => {
                    error!("random: generator failed: {e}");
                    sched::sleep_ns(5_000_000_000);
                }
            }
        }
    });
    if started.is_err() {
        error!("random: no memory for the thread");
    }
}

/// Runs the cores fast under load and slowly otherwise, and slower when they get hot.
fn start_governor(b: &'static Board) {
    let Some(m) = &b.mailbox else { return };
    let clock = match CpuClock::probe(m) {
        Ok(c) => c,
        Err(e) => {
            warn!("board: processor clock: {e}");
            return;
        }
    };
    let started = sched::spawn("[governor]", sched::Class::Fair, move || {
        let mut governor = Governor::new(clock);
        let (mut at, mut busy) = sched::cpu_busy_snapshot();
        let mut set = 0;
        let mut round = 0u32;
        loop {
            ENV.sleep_us(100_000);
            let (now, current) = sched::cpu_busy_snapshot();
            // The busiest core decides, because one thread cannot use more than one.
            let load = busiest_core_load(&mut busy, current, now.saturating_sub(at));
            at = now;
            let wanted = governor.update(load, read_temp_milli_c(b));
            if wanted != set && clock.set(m, wanted).is_ok() {
                set = wanted;
                CLOCK_HZ.store(
                    m.clock_rate(ClockId::Arm).unwrap_or(wanted),
                    Ordering::Relaxed,
                );
            }
            if round.is_multiple_of(50) {
                if let Ok(t) = m.throttled(false) {
                    let old = THROTTLED.swap(t.0, Ordering::Relaxed);
                    if t.under_voltage() && old & 1 == 0 {
                        ENV.log(
                            Level::Warn,
                            format_args!("board: supply voltage is too low"),
                        );
                    }
                }
                crate::user::info::update_load();
            }
            round = round.wrapping_add(1);
        }
    });
    if started.is_err() {
        error!("board: no memory for the governor");
    }
}

/// Busiest core's load in permille (0..=1000) over `elapsed_ns`, updating `prev` to `curr`.
fn busiest_core_load(
    prev: &mut [u64; crate::arch::MAX_CPUS],
    curr: [u64; crate::arch::MAX_CPUS],
    elapsed_ns: u64,
) -> u32 {
    let spent = elapsed_ns.max(1);
    let busiest = prev
        .iter()
        .zip(curr.iter())
        .map(|(&before, &after)| after.saturating_sub(before))
        .max()
        .unwrap_or(0);
    *prev = curr;
    ((u128::from(busiest) * 1000) / u128::from(spent)).min(1000) as u32
}

/// The fields of the system information that come from the board.
pub fn fill(s: &mut SysInfo) {
    let Some(b) = BOARD.get() else { return };
    s.cpu_hz = CLOCK_HZ.load(Ordering::Relaxed) as u64;
    s.temp_milli_c = read_temp_milli_c(b).unwrap_or(0);
    s.board_revision = b.revision;
    s.board_serial = b.serial;
    s.throttled = THROTTLED.load(Ordering::Relaxed);
    s.flags = is_emulated() as u32;
}

pub(crate) fn selftest_governor_load() {
    let interval = 100_000_000u64;
    let clock = CpuClock {
        min_hz: 600_000_000,
        max_hz: 1_500_000_000,
    };
    let mut gov = Governor::new(clock);

    // 4 cores at 20 ms each in 100 ms -> busiest core is 200 permille (not summed 800).
    let mut prev = [100_000_000u64; crate::arch::MAX_CPUS];
    let mut wanted = clock.max_hz;
    for step in 1..=5u64 {
        let curr = prev.map(|v| v + 20_000_000);
        let load = busiest_core_load(&mut prev, curr, interval);
        assert_eq!(load, 200, "step {step}: expected 200 permille, got {load}");
        wanted = gov.update(load, Some(50_000));
    }
    assert_eq!(
        wanted, clock.min_hz,
        "five 20%-per-core intervals should let governor scale down to min_hz"
    );

    // 4 cores at 25 ms each -> 250 permille (not summed 1000).
    let curr = prev.map(|v| v + 25_000_000);
    assert_eq!(busiest_core_load(&mut prev, curr, interval), 250);

    // Asymmetric load: one core at 80 ms, others idle -> 800 permille -> scales back to max_hz.
    let mut asym = prev;
    asym[2] += 80_000_000;
    let load = busiest_core_load(&mut prev, asym, interval);
    assert_eq!(load, 800);
    assert_eq!(gov.update(load, Some(50_000)), clock.max_hz);

    // Skewed loads across all 4 cores pick the single busiest core (core 1 = 60 ms -> 600).
    let deltas = [10_000_000u64, 60_000_000, 5_000_000, 30_000_000];
    let skewed = core::array::from_fn(|i| prev[i] + deltas[i]);
    assert_eq!(busiest_core_load(&mut prev, skewed, interval), 600);

    // Edge cases: counter regression saturates to 0, zero elapsed clamps to 1000, large u64 no overflow.
    let regressed = prev.map(|v| v.saturating_sub(1_000));
    assert_eq!(busiest_core_load(&mut prev, regressed, interval), 0);
    let mut huge = [0u64; crate::arch::MAX_CPUS];
    let huge_next = [u64::MAX / 2, 0, 0, 0];
    assert_eq!(busiest_core_load(&mut huge, huge_next, u64::MAX / 2), 1000);
    let mut zero_t = [0u64; crate::arch::MAX_CPUS];
    assert_eq!(busiest_core_load(&mut zero_t, [10, 0, 0, 0], 0), 1000);

    // Atomic sub-tick snapshot check: a remote spinning core's in-flight busy time must be
    // visible within sub-tick (500 us < 4 ms TICK) windows and bounded by elapsed time.
    {
        use alloc::sync::Arc;
        use core::sync::atomic::AtomicBool;
        let started = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, sp) = (started.clone(), stop.clone());
        let worker = sched::spawn("[gov-busy]", sched::Class::Fair, move || {
            st.store(true, Ordering::Release);
            while !sp.load(Ordering::Acquire) {
                core::hint::spin_loop();
            }
        })
        .expect("spawn gov-busy");
        let wait_dl = now_ns() + 2_000_000_000;
        while !started.load(Ordering::Acquire) && now_ns() < wait_dl {
            sched::sleep_ns(1_000_000);
        }
        assert!(started.load(Ordering::Acquire), "gov-busy did not start");
        let mut misses = 0usize;
        for _ in 0..5 {
            let (t0, b0) = sched::cpu_busy_snapshot();
            crate::time::delay_ns(500_000);
            let (t1, b1) = sched::cpu_busy_snapshot();
            let dt = t1.saturating_sub(t0);
            assert!(dt > 0, "snapshot clock did not advance");
            let mut sum = 0u64;
            for cpu in 0..crate::arch::MAX_CPUS {
                assert!(
                    b1[cpu] >= b0[cpu],
                    "core {cpu} busy snapshot regressed: {} -> {}",
                    b0[cpu],
                    b1[cpu]
                );
                let delta = b1[cpu] - b0[cpu];
                assert!(
                    delta <= dt,
                    "core {cpu} busy delta {delta} exceeded elapsed {dt}"
                );
                sum = sum.saturating_add(delta);
            }
            if sum <= dt {
                misses += 1;
            }
        }
        stop.store(true, Ordering::Release);
        let join_dl = now_ns() + 5_000_000_000;
        while !worker.is_dead() && now_ns() < join_dl {
            sched::sleep_ns(1_000_000);
        }
        assert!(worker.is_dead(), "gov-busy thread did not exit");
        assert_eq!(
            misses, 0,
            "remote spinning core missed in-flight busy accounting in {misses}/5 sub-tick samples"
        );
    }

    // Live QEMU scheduler integration: 1 busy thread for 100 ms should report substantial
    // single-core load (tolerant of core migration across 4 cores), followed by idle load
    // substantially below busy load (allowing up to 3 windows against host jitter / background tasks).
    let (t0, mut live) = sched::cpu_busy_snapshot();
    let end = t0 + 100_000_000;
    while now_ns() < end {
        core::hint::spin_loop();
    }
    let (t1, snap1) = sched::cpu_busy_snapshot();
    let busy_elapsed = t1.saturating_sub(t0).max(1);
    let total_busy: u64 = live
        .iter()
        .zip(snap1.iter())
        .map(|(&before, &after)| after.saturating_sub(before))
        .sum();
    let busy_load = busiest_core_load(&mut live, snap1, busy_elapsed);
    assert!(
        (250..=1000).contains(&busy_load) && total_busy >= busy_elapsed / 2,
        "live single-core busy load out of range: busy_load={busy_load}, total_busy={total_busy}, elapsed={busy_elapsed}"
    );
    let mut prev_t = t1;
    let mut min_idle = u32::MAX;
    for _ in 0..3 {
        sched::sleep_ns(100_000_000);
        let (now, snap) = sched::cpu_busy_snapshot();
        let idle_load = busiest_core_load(&mut live, snap, now.saturating_sub(prev_t));
        prev_t = now;
        min_idle = min_idle.min(idle_load);
        if min_idle < 400 && min_idle < busy_load {
            break;
        }
    }
    assert!(
        min_idle < 400 && min_idle < busy_load,
        "live idle load unexpectedly high: min_idle={min_idle}, busy_load={busy_load}"
    );
}
