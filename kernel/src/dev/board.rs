//! The small parts of the board: firmware mailbox, random numbers, temperature, processor clock.

use crate::env::ENV;
use crate::mm::phys_to_virt;
use crate::sync::{Once, RawSpin};
use crate::time::now_ns;
use crate::{irq, random, sched};
use core::sync::atomic::{AtomicU32, Ordering};
use fe_abi::sys::SysInfo;
use fe_bcm::{
    BoardRevision, ClockId, CpuClock, Firmware, Governor, Mailbox, Rng, Thermal, Watchdog,
};
use fe_hal::{Env, Level, RawMmio};

/// Interrupt of the mailbox, SPI 33.
const MAILBOX_IRQ: u32 = 65;

struct Board {
    mailbox: Option<Mailbox<RawMmio>>,
    rng: Rng<RawMmio, RawSpin>,
    thermal: Thermal<RawMmio>,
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

/// In a thread, before anything that needs the firmware or random numbers.
pub fn init() {
    let firmware = match Mailbox::new(window(0xFE00_B880), &ENV) {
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
        rng: Rng::new(window(0xFE10_4000), &ENV),
        thermal: Thermal::new(window(0xFD5D_2000)),
        watchdog: Watchdog::new(window(0xFE10_0000)),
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
        irq::register(MAILBOX_IRQ, 0, || {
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
        let (mut set, mut busy, mut at) = (0, per_core_busy_ns(), now_ns());
        let mut round = 0u32;
        loop {
            ENV.sleep_us(100_000);
            let (now, current) = (now_ns(), per_core_busy_ns());
            // The busiest core decides, because one thread cannot use more than one.
            let load = busiest_core_load(&mut busy, current, now.saturating_sub(at));
            at = now;
            let wanted = governor.update(load, b.thermal.read_milli_c().ok());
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

/// Cumulative busy time of each core since boot, in nanoseconds.
fn per_core_busy_ns() -> [u64; crate::arch::MAX_CPUS] {
    core::array::from_fn(|cpu| sched::cpu_load(cpu).busy_ns)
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
    s.temp_milli_c = b.thermal.read_milli_c().unwrap_or(0);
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

    // Live QEMU scheduler integration: 1 busy thread for 100 ms should report high single-core load,
    // followed by 100 ms idle reporting low load.
    let mut live = per_core_busy_ns();
    let t0 = now_ns();
    let end = t0 + 100_000_000;
    while now_ns() < end {
        core::hint::spin_loop();
    }
    let busy_load = busiest_core_load(&mut live, per_core_busy_ns(), now_ns().saturating_sub(t0));
    assert!(
        (500..=1000).contains(&busy_load),
        "live single-core busy load out of range: {busy_load}"
    );
    let t1 = now_ns();
    sched::sleep_ns(100_000_000);
    let idle_load = busiest_core_load(&mut live, per_core_busy_ns(), now_ns().saturating_sub(t1));
    assert!(
        idle_load < 400,
        "live idle load unexpectedly high: {idle_load}"
    );
}
