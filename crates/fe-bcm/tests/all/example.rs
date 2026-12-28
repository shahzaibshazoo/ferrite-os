//! The set up example of the README, compiled so that it cannot go stale.
#![allow(dead_code)]

use fe_bcm::{
    ActivityLed, CpuClock, Display, Error, Firmware, FrameBuffer, Gpio, Mailbox, ModeRequest, Rng,
    Thermal, Watchdog,
};
use fe_hal::{Env, Level, RawMmio, RawMutex};

struct Blocks<L: RawMutex> {
    mailbox: Mailbox<RawMmio>,
    gpio: Gpio<RawMmio, L>,
    led: ActivityLed<RawMmio>,
    rng: Rng<RawMmio, L>,
    thermal: Thermal<RawMmio>,
    watchdog: Watchdog<RawMmio, L>,
}

fn bring_up<L: RawMutex>(
    env: &'static dyn Env,
    map_device: impl Fn(u64, usize) -> usize,
) -> Result<Blocks<L>, Error> {
    // SAFETY: `map_device` returns a device mapping of at least `len` bytes.
    let window = |phys, len| unsafe { RawMmio::new(map_device(phys, len)) };
    Ok(Blocks {
        mailbox: Mailbox::new(window(0xFE00_B880, 0x40), env)?,
        gpio: Gpio::new(window(0xFE20_0000, 0x1000)),
        led: ActivityLed::new(window(0xFE20_0000, 0x1000)),
        rng: Rng::new(window(0xFE10_4000, 0x28), env),
        thermal: Thermal::new(window(0xFD5D_2000, 0x1000)),
        watchdog: Watchdog::new(window(0xFE10_0000, 0x1000)),
    })
}

fn start<L: RawMutex>(env: &'static dyn Env, b: &Blocks<L>) -> Option<FrameBuffer> {
    let reason = b.watchdog.reset_reason();
    env.log(Level::Info, format_args!("reset reason {reason:?}"));

    // First register the handler for GIC interrupt 65 (level), which calls
    // `b.mailbox.on_interrupt()`, then:
    b.mailbox.enable_interrupt();

    // The firmware may have left the processor at its lowest clock.
    if let Err(e) = CpuClock::probe(&b.mailbox).and_then(|c| c.set_max(&b.mailbox)) {
        env.log(Level::Warn, format_args!("cpu clock: {e}"));
    }
    if let Err(e) = b.rng.start() {
        env.log(Level::Warn, format_args!("rng: {e}"));
    }

    let display = Display::new(&b.mailbox);
    let screen = display
        .native_size()
        .and_then(|size| display.set_mode(&ModeRequest::new(size.width, size.height)));
    match screen {
        // Map `fb.base`, `fb.size` bytes, uncached.
        Ok(fb) => Some(fb),
        Err(e) => {
            env.log(Level::Warn, format_args!("no frame buffer: {e}"));
            None
        }
    }
}

fn restart<L: RawMutex>(b: &Blocks<L>) -> ! {
    // Failure is not a reason to stay up.
    let _ = b.mailbox.notify_reboot();
    b.watchdog.restart();
    loop {
        core::hint::spin_loop();
    }
}

fn govern(
    env: &dyn Env,
    mailbox: &Mailbox<RawMmio>,
    thermal: &Thermal<RawMmio>,
    load_permille: impl Fn() -> u32,
) -> Result<(), Error> {
    let clock = CpuClock::probe(mailbox)?;
    let mut governor = fe_bcm::Governor::new(clock);
    let mut set = 0;
    loop {
        env.sleep_us(100_000);
        let wanted = governor.update(load_permille(), thermal.read_milli_c().ok());
        if wanted != set && clock.set(mailbox, wanted).is_ok() {
            set = wanted;
        }
    }
}

fn panic_blink(gpio_regs: RawMmio, delay_us: impl Fn(u64)) -> ! {
    let led = ActivityLed::new(gpio_regs);
    loop {
        led.blink_code(3, &delay_us);
    }
}
