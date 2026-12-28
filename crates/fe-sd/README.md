# fe-sd

SD card driver for the SDHCI controllers of the BCM2711. It implements `fe_hal::BlockDevice`.

| controller | physical address | interrupt | card on the board | card in QEMU `raspi4b` |
|---|---|---|---|---|
| EMMC2 | 0xFE340000 | GIC 158 (SPI 126) | the card slot | none |
| Arasan EMMC | 0xFE300000 | GIC 158, shared | Wi-Fi chip, not an SD card | the `if=sd` drive |

## Setting it up

```rust
use fe_hal::RawMmio;
use fe_sd::{Config, SdCard};

// Clock rates come from the firmware mailbox, "get clock rate":
// clock id 12 is EMMC2 (100 MHz on the board), clock id 1 is EMMC.
// SAFETY: both windows are mapped as device memory and stay mapped.
let (emmc2, emmc) = unsafe {
    (
        RawMmio::new(KERNEL_PHYS + 0xFE34_0000),
        RawMmio::new(KERNEL_PHYS + 0xFE30_0000),
    )
};

// From a kernel thread: this sleeps.
let card = SdCard::<_, SpinLock>::new(emmc2, env, Config::emmc2(clock_rate(12)))
    .or_else(|_| SdCard::new(emmc, env, Config::arasan(clock_rate(1))));

if let Ok(card) = card {
    let card = Arc::new(card);
    let handler = card.clone();
    // Register before the first transfer. Enable GIC interrupt 158, level triggered.
    irq::register(158, move || {
        handler.interrupt();
    });
    // Register `card` as /dev/sd0, then about once a second from a thread:
    // if !card.poll() { remove /dev/sd0, then try `SdCard::new` again }
}
```

`KERNEL_PHYS`, `SpinLock`, `clock_rate` and `irq::register` stand for the kernel's own pieces. `env` is a `&'static dyn Env`.

Interrupt 158 is SPI 126 in the device tree, level triggered, and both controllers drive it. A kernel with a Wi-Fi driver on the Arasan block must not try that block with this crate on the board, because `new` resets the controller.

## What the kernel must provide

- `L` is a spin lock that masks interrupts. It is taken in `interrupt()` and held for at most about 10 us.
- `Env::sleep_us`, `block_on` and `notify`. No DMA memory is used, all data goes through the FIFO.
- `new`, `read_blocks`, `write_blocks`, `flush` and `poll` run in thread context.
- The kernel must leave GPIO 48 to 53 alone. In QEMU, switching them to ALT0 moves the card to another controller.

## Behaviour

- Cards: SDSC, SDHC and SDXC. 400 kHz while identifying, then 25 MHz, then 50 MHz high speed when the card agrees. 4 data lines when the card has them. 3.3 V only.
- Transfers of more than 256 blocks are split. Multiple blocks use CMD23 when the card lists it, otherwise the controller sends CMD12.
- A failed command is tried up to 4 times. A checksum error, or a second failure that the card did not report itself, halves the SD clock. The clock stays lowered when a retry then works or a checksum was wrong. If all tries fail without a wrong checksum, the old clock comes back, so one bad block does not slow the whole card.
- A card that no longer answers is started again. If nothing answers, or a different, locked or unusable card does, every call returns `Gone` for good, and the object stops touching the hardware. Make a new object for a new card.
- One command runs at a time, others sleep until it is done. A transfer of more than 256 blocks gives the controller back between its commands, so another call can run in between.
- A card that was pulled and put back before the driver noticed is taken up again. The driver cannot tell that another machine wrote to it in the meantime.
- Without interrupts the driver notices after two missed events (about 20 ms), logs one warning and polls from then on.
- `flush` waits until the card is no longer busy. The card's write cache is never switched on, so that is enough.
- A card is read only when its CSD says so, or when the controller has a write protect pin wired (`Config::write_protect_switch`, off for the micro SD slot).

## Board and QEMU

The same code runs on both. These differences show only on the board:

- Cards need time to power up, to read and to program. QEMU answers at once, so in QEMU the interrupt path is practically never taken.
- The Arasan block loses register writes that follow each other too closely. The driver pauses after every write. EMMC2 needs that only at 400 kHz.
- QEMU reports 700 MHz for clock id 12 and 50 MHz for clock id 1. Pass what the mailbox says.
- The QEMU card does not offer CMD23, real cards usually do.
- The driver does not ask the firmware to switch on a controller clock or the card supply. It expects the firmware to have left both on.

## Limits

- No DMA (no ADMA2 either), so the processor copies every word.
- No UHS modes, no erase or TRIM, no SDUC (above 2 TB), no eMMC or MMC, no SDIO, no password unlock.
- The card supply and the 1.8 V selector of the board are behind the firmware GPIO expander and are not touched. A card left in 1.8 V signalling by earlier software would need a power cycle.
- A card that is pulled while a read waits is noticed when the controller's data timeout fires, which can take about 3 s.

## What was checked

- `cargo test -p fe-sd`: unit tests for the card registers and a model of controller and card with its own clock, lost writes on quick access, bad checksums, silence, long busy times, removal and card swaps.
- QEMU 11.2 (release candidate 2) `raspi4b`, bare metal: empty EMMC2, then a 64 MB (SDSC) and a 4 GB (SDHC) card on the Arasan block, initialisation, reads, writes up to 600 blocks, the last blocks, flush and poll. The written blocks were compared with the image file.
- The interrupt in QEMU: the test program hid the data events until the GIC showed interrupt 158 as pending, then called `interrupt()`. The line fell every time. The program read the pending bit of the GIC and did not take a real exception, so vector table and GIC enabling are the kernel's to test.
- Register offsets and bits, the divider, the write pause and the card register layouts were compared with FreeBSD (`sdhci.h`, `sdhci.c`, `bcm2835_sdhci.c`), NetBSD (`sdmmcreg.h`), EDK2 (`ArasanMmcHostDxe.c`), the "BCM2835 ARM Peripherals" datasheet, the device tree of the board and the QEMU `sdhci.c` model.

## Not checked or guessed

- Nothing has run on a real board. Real timing, real cards and the Wi-Fi chip on the Arasan block are untested.
- The SD Association specifications were not read. Command and register meanings come from the drivers above.
- The pauses of 2 ms, 2 ms and 5 ms during power up are margins of our own.
- The Wi-Fi chip is expected not to answer CMD55, which gives `NoCard`.
- The write protect pin of EMMC2 is ignored on the assumption that the micro SD slot has no switch.
- The card is assumed to be at 3.3 V signalling when the kernel starts.
- CMD23 and write protection ran only against the model, because the QEMU card offers neither.
- ADMA2 is not implemented and `Config` has no switch for it.
