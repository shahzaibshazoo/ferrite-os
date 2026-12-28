# fe-sd, SD card host

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-sd`

## Task

SDHCI controllers of the BCM2711: EMMC2 at 0xFE340000 (SPI 126, GIC 158) carries the SD card slot on the real board, and the older Arasan EMMC at 0xFE300000 (the same interrupt line, GIC 158) carries the card in QEMU raspi4b. On the real board the older one belongs to the wireless chip, so the driver must recognise that no card is there and give up quickly. Implements fe_hal::BlockDevice.
- Data by programmed I/O through the FIFO in 32 bit words with block interrupts, because the DMA of EMMC2 has an address offset on early chips. Optional ADMA2 behind a constructor flag only if you can do it properly.
- Host reset, clock setup from a given base clock (EMMC2 clock 100 MHz from the firmware, the caller passes it), 400 kHz during identification, then high speed 50 MHz with 4 bit bus at 3.3 V. No UHS modes. The rules for register writes on the Arasan controller (it needs a gap of a few SD clocks between writes, only 32 bit access works) apply to the old controller, handle them.
- Cards: SDSC, SDHC, SDXC, initialisation with CMD0, CMD8, ACMD41, CMD2, CMD3, CMD9, CMD7, ACMD6, CMD6 for high speed, SCR. eMMC is not needed. Capacity from CSD version 1 and 2, name and serial from CID. Multi block reads and writes with CMD23 when supported or automatic CMD12, busy handling with time limits, write protection switch and flags, flush.
- Error recovery: reset of command and data lines, retry at a lower speed, removed card returns Gone. Card detection by polling (the card detect line is not connected on the board, "broken-cd").
- One operation at a time through a sleeping hand-over (busy flag with Env::block_on), interrupt() for the kernel, which also works when interrupts are missing (falls back to polling with a warning once).
Tests with a model of the controller and a card backed by memory, including CRC errors, time-outs, a card that is pulled out, slow busy phases, and both register access rules.

## Notes for users of this module

Crate fe_sd: SdCard<M: Mmio, L: RawMutex+Send+Sync>.
- SdCard::new(mmio, env: &'static dyn Env, config) -> Result<Self, SdError>. Thread context, sleeps, polls only.
- Config::emmc2(base_hz), Config::arasan(base_hz). Fields: kind, base_clock_hz, max_clock_hz, write_protect_switch, use_interrupts.
- info() -> CardInfo, interrupt() -> bool, poll() -> bool (false = gone), is_gone(), plus BlockDevice.
- SdError: NoCard, Controller, NotReady, Unsupported, Locked, Io.

Setup: try EMMC2 (0xFE340000, firmware clock id 12), then Arasan (0xFE300000, clock id 1). Both use GIC 158 (SPI 126, level), so the handler must call interrupt() on every instance. An empty slot returns NoCard after about 30 ms.

No extra threads and no DMA memory. L must be a spin lock that masks interrupts (held up to about 10 us, also inside interrupt()).

Pitfalls:
- Register the interrupt handler before the first transfer. Otherwise, on real hardware, the driver logs one warning after two missed events and polls permanently.
- Call poll() about once a second. After Gone the object is dead: unmount, drop it and call new() again. Insertion is detected only that way.
- Do not set GPIO 48-53 to ALT0: QEMU would move the card off the Arasan controller.
- QEMU reports 700 MHz for clock id 12 and 50 MHz for id 1. Pass the mailbox values through.
- QEMU refuses a read-only SD drive, so do not configure one.

README: crates/fe-sd/README.md. Bare-metal QEMU harness (outside the repo): $FERRITE_BUILD/target/sd/tmp/qemu-harness.

## Known gaps

* ADMA2 is not implemented and there is no constructor flag for it (QEMU's capability register does not offer it, so it could not be tested)
* No UHS modes, erase/TRIM, SDUC, eMMC/MMC, SDIO or password unlock
* A card inserted later is found only when the kernel calls SdCard::new again
* A card pulled while a read waits is noticed only after the controller data timeout, about 3 s
* PIO only, so the CPU copies every word. QEMU throughput is not representative and real throughput is unmeasured

## Not checked on hardware

* Nothing has run on a real Raspberry Pi 4
* SD Association specifications were not fetched. Command, register and timing values from them come from my own knowledge, cross-checked against FreeBSD, EDK2, the BCM2835 datasheet and the QEMU models
* Write-pause lengths and the HS-bit-off rule on Arasan come from other drivers and cannot show up in QEMU
* Power-up delays of 2 + 2 + 5 ms are my own margins
* The Wi-Fi SDIO chip on the real Arasan controller is expected not to answer CMD55, giving NoCard
* The write protect pin of EMMC2 is ignored on the assumption that the micro SD slot has no switch
* Firmware is assumed to leave card and controller at 3.3 V signalling. A card left in 1.8 V would need a power cycle through the firmware GPIO, which the driver cannot do
* CMD23 paths ran only against my own model, because the QEMU card does not offer CMD23
* The interrupt path ran only in the model. QEMU completes before the driver sleeps, and GIC 158 was not set up in the harness
* Write protect switch and CSD write protect flags ran only in the model

## Remarks on the contract

* BlockDevice has no media-change notification, so the kernel has to use SdCard::poll (an inherent method) to learn about removal

## Remarks of the review

* Nothing has run on a real Raspberry Pi 4. Timing, real cards, CMD23 and write protection on hardware are untested, and the QEMU card offers neither CMD23 nor a read-only mode
* SD Association specifications were not read. Command and register meanings come from other drivers
* The power-up pauses of 2, 2 and 5 ms are the author's own margins. The expectation that the Wi-Fi chip on the Arasan block does not answer CMD55 is a guess
* The driver does not ask the firmware (mailbox) to switch on the controller clock or card power. The kernel must not assume that it does
* A card left in 1.8 V signalling by earlier software cannot be recovered without a power cycle through the firmware GPIO
* How EMMC2 reports card presence on the Pi 4 (card detect is not connected) and whether that affects the bus power bit is unverified
* The interrupt was checked in QEMU by the GIC pending bit only. Vector table, GIC enabling and a kernel block_on that really sleeps are still to be tested together with the kernel
* Reads that end with automatic CMD12 do not check the card status in the CMD12 answer (writes do). Left as it is, because the answer may not be in the register yet when a read completes
* A card pulled and put back before anyone notices is accepted again by its CID, although it may have been changed elsewhere
* A wrong base clock from the caller (for example MHz instead of Hz) is not detected and makes the register write pauses very long
* ADMA2 is not implemented and there is no constructor flag for it. No UHS, erase or TRIM
* Integrator: public interface unchanged. Calls on transfers over 256 blocks can now interleave. A kernel with a Wi-Fi driver on the Arasan block must not call SdCard::new on it on the board, because it resets the controller
