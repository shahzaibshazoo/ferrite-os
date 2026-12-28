# fe-bcm

Drivers for the small blocks of the BCM2711 (Raspberry Pi 4). Each is a type of
its own that takes its registers as an `fe_hal::Mmio`.

| Type | What it does | Physical address |
|------|--------------|------------------|
| `Mailbox`, `Spin` | Firmware property interface, channel 8 | 0xFE00B880 |
| `Firmware` (trait) | Typed calls: revision, serial, MAC, memory split, clocks, voltage, temperature, power, firmware GPIO, EDID, notify reboot and xHCI reset | through the mailbox |
| `Display` | Frame buffer of any size at 32 bpp, page flip, blanking | through the mailbox |
| `Edid` | Parser for the data of a screen | none |
| `Gpio`, `ActivityLed` | Function select, pulls, levels, blink codes on GPIO 42 | 0xFE200000 |
| `Rng` | RNG200 with health checks and reset | 0xFE104000 |
| `Thermal` | Processor temperature | 0xFD5D2000 |
| `CpuClock`, `Governor` | Processor clock limits and a load and heat policy | through the mailbox |
| `Watchdog` | Watchdog, restart, halt, reset reason | 0xFE100000 |

Pixels are words `0xAARRGGBB` in little endian memory. The screen ignores alpha.
The UART is not part of this crate.

## Kernel set up

The only interrupt used is the mailbox interrupt, GIC INTID 65 (SPI 33, level
triggered). It is optional, without it the mailbox polls. No block needs a
thread of its own. The governor is meant to be fed by a timer thread about ten
times a second.

`map_device` maps a physical range as device memory and returns the virtual
address of the first byte. `L` is the spin lock of the kernel that masks
interrupts.

```rust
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

fn panic_blink(gpio_regs: RawMmio, delay_us: impl Fn(u64)) -> ! {
    let led = ActivityLed::new(gpio_regs);
    loop {
        led.blink_code(3, &delay_us);
    }
}
```

The governor, from a thread:

```rust
// With `Firmware` and `Governor` in scope.
let clock = CpuClock::probe(&mailbox)?;
let mut governor = Governor::new(clock);
let mut set = 0;
loop {
    env.sleep_us(100_000);
    let wanted = governor.update(load_permille(), thermal.read_milli_c().ok());
    if wanted != set && clock.set(&mailbox, wanted).is_ok() {
        set = wanted;
    }
}
```

## Rules for callers

* Calls on `Mailbox` sleep. Never make them in an interrupt handler or while
  holding a spin lock. Early boot and the panic handler use `mailbox.spin()`,
  which has its own buffer and only spins.
* A mailbox request that timed out keeps its buffer until the firmware answers.
  Until then later calls of the same kind fail with `Timeout`.
* `Display::edid`, `native_size` and `set_mode` with automatic channel order use
  the heap. A panic handler should draw into the buffer that already exists.
* `set_mode` makes the old buffer invalid. Unmap it and map the new one.
* `FrameBuffer::buffers` says whether `flip` works. `red_blue_swapped` says
  whether the drawing code has to swap red and blue.
* `Error::NotPresent` from `Display` means there is no screen. Draw into normal
  memory then.
* A large screen may not fit into the firmware memory twice. `set_mode` then
  gives one buffer. The kernel may prefer to cap the size at 1920 by 1080.
* `ActivityLed` takes no lock, so that it works in a panic. Creating it changes
  the function register that GPIO 40 to 49 share, so create it early.
* The boot loader may have armed the watchdog. Call `start` or `stop` on it
  early in the boot.
* After `restart` or `power_off` the watchdog cannot be stopped, fed or started
  again (`start` answers `Busy`), so that no other core can call the reset off.
* `try_read_word` never resets a failed generator. A thread has to call
  `read_word`, `fill` or `start` for that.
* The red power LED hangs on the firmware GPIO expander (`FwGpio::PwrLed`,
  active low).
* Call `notify_xhci_reset(1, 0, 0)` after PCIe has been reset and set up, or the
  USB controller of boards without its own flash has no firmware.

## QEMU 11.2 (raspi4b) and the board

| Topic | QEMU | Board |
|-------|------|-------|
| Unknown tag | Answered with length 0 | Left unanswered. Both give `Unsupported` |
| EDID, voltage, power domains, firmware GPIO | `Unsupported` | Available |
| Clocks | Fixed values, processor 700 MHz, a set rate is not applied | Real limits |
| EMMC2 clock (id 12) | Reports 700 MHz, which is not true of any controller there | Real rate |
| Serial number | 0 | Set |
| Screen | Always there, 640 by 480 until changed | From the monitor |
| Pixel order | Red and blue swapped unless order 0 is sent, which the driver does | Set by `framebuffer_swap`, read from the command line |
| Virtual height | At most 2560 lines | Limited by firmware memory |
| RNG | Stops after 32 KiB, the driver resets it, which costs 100 ms each time | Runs on |
| Watchdog | Counter does not count down when read, reset reason is lost at reset | Counts down, reason is kept |
| Temperature | Constant near 25 degrees | Measured |

## Tests

`cargo test -p fe-bcm` runs the drivers against software models of the mailbox
and its firmware, the GPIO block, the RNG, the temperature sensor and the power
manager. The models have delays, lost and late answers, broken answers, a
firmware and a generator that never answer, health test failures and hostile
EDID data.

## Limits

* One screen, display 0. No hardware cursor, palette or gamma.
* `flip` does not wait for the vertical blank.
* EDID: base block and up to three extensions. From CTA-861 extensions only the
  common video codes and detailed timings are read. No DisplayID.
* One mailbox message holds at most 4096 bytes. A command line over 2048 bytes
  is an error.
* No GPIO interrupts.
* The RNG output is raw. The kernel has to condition it.
* A restart and a watchdog that ran out give the same reset reason.
* `restart` and `power_off` clear the old reset flags in bits 0 to 11 of the
  reset status register, because QEMU halts only when those bits hold exactly
  the halt pattern.
* The bit counter of the generator stops at its highest value, after a bit more
  than an hour at 1 MHz. From then on a FIFO that stays empty for 100 ms within
  one call is taken for a stall and the generator is reset.

## Not verified on hardware

Nothing here has run on a board. These points rest on documentation or on other
drivers and have the most room to be wrong:

* Channel order. The automatic choice relies on the firmware writing
  `bcm2708_fb.fbswap` into its command line. If colours are swapped, pass
  `ChannelOrder::Rgb` or `ChannelOrder::Bgr`.
* What the firmware reports when no monitor is attached, and whether blanking
  turns the output off.
* The flag bits of the reset status register, taken from community register
  lists for the BCM2835, and whether the firmware of the Pi 4 leaves them for
  the kernel to read.
* RNG timing. A warm up of about 0.26 s follows from a 1 MHz sample clock. That
  the bit counter runs during the warm up rests on a note in the EDK2 driver.
  The bit of the master failure flag is 31 in other drivers and 30 in QEMU.
* Halt through partition 63.
* The answer format of the firmware GPIO calls on real firmware. It follows the
  FreeBSD driver.
* Which of the two valid bits of the temperature sensor the board sets.
* What the firmware answers when two screen buffers do not fit. Any refusal
  leads to a second attempt with one.

## Sources compared

* raspberrypi/firmware wiki, "Mailbox property interface": buffer layout, tag
  numbers and sizes, clock numbers, frame buffer rules.
* FreeBSD `bcm2835_mbox.c`, `bcm2835_firmware.h`, `raspberrypi_gpio.c`,
  `bcm2838_xhci.c`, `bcm2835_rng.c`, `bcm2835_wdog.c`.
* NetBSD `vcprop.h`, `rng200.c`, `rng200reg.h`, `bcm2835_pmwdog.c`.
* OpenBSD `bcm2835_mbox.c`, `bcm2711_tmon.c`, `bcm2835_dog.c`.
* EDK2 `Bcm2838RngDxe.c`, `Bcm2838Rng.h`.
* QEMU: mailbox, property, frame buffer, power manager, RNG200 and thermal
  models. Device tree of the Pi 4 for addresses and interrupt 65.
* Raspberry Pi Linux, to confirm values only: `bcm2711_thermal.c`,
  `iproc-rng200.c`, `bcm2835_wdt.c`, `bcm2708_fb.c`.

* FreeBSD `bcm2835_gpio.c`: function select values, register offsets, BCM2711
  pull registers.
* NetBSD `edidreg.h` and `edid.c`: established, standard and detailed timings.
  Raspberry Pi Linux `drm_edid.c` (confirm only): the 20 video codes.
