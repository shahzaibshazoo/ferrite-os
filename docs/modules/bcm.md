# fe-bcm, the small blocks of the BCM2711: firmware mailbox, display, GPIO, LED, random numbers, temperature, clocks, watchdog

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-bcm`

## Task

Several small drivers in one crate, each a type of its own that takes its registers as an Mmio.
- Mailbox (0xFE00B880): property interface on channel 8 with one 16 byte aligned request buffer in DMA memory, several tags per message, response and length checks, time limit, safe use from several threads (it needs a sleeping wait, so take care which lock you use: keep the shared state small and do not hold a spin lock while waiting, for example with a busy flag and Env::block_on). Addresses given to the firmware are bus addresses (physical | 0xC0000000), addresses it returns are masked with 0x3FFFFFFF. A synchronous variant that only spins, for early boot and panics.
  Typed calls: board revision, model name from the revision code, serial number, MAC address, ARM and video memory split, clock rates get, set, min, max (ARM, core, UART, EMMC2), voltage and throttling state, temperature and limit, power domains, firmware GPIO expander (names and numbers: BT_ON 128, WL_ON 129, PWR_LED 130, GLOBAL_RESET 131, VDD_SD_IO_SEL 132, CAM_GPIO 133, SD_PWR_ON 134), EDID blocks, number of displays, NOTIFY_REBOOT (0x00030048) and NOTIFY_XHCI_RESET (0x00030058, needed because the VL805 USB controller of newer boards has no flash of its own and loses its firmware when PCIe is reset).
- Display: create a frame buffer of a size with 32 bits per pixel (0xAARRGGBB in memory as little endian words), pitch, base address, native size of the monitor from EDID or from the firmware, switching the size later, virtual height for two buffers and page flip when the firmware supports it, blanking. When there is no monitor the firmware may give nothing or a tiny size: report that clearly, the kernel then uses a buffer in normal memory. fe_abi::sys::FbInfo describes what programs see.
- EDID parser: preferred timing, name, physical size, list of common modes. Hostile data is possible.
- Gpio (0xFE200000): function select, pull with the BCM2711 registers (0xE4 to 0xF0), set, clear, read, edge detection off. Led: activity LED on GPIO 42 (active high), and a blink code function that works in a panic with only a delay function: n short blinks, pause.
- Rng (iProc RNG200 at 0xFE104000): enable, health check handling and reset on failure, read words with a time limit. Conditioning is done by the kernel.
- Thermal (0xFD5D2200): millidegrees = 410040 - 487 * code, valid bits.
- Cpu clock: on the real board the firmware may leave the processor at its minimum frequency, so provide set to maximum and minimum with the limits reported by the firmware, and a small governor type (input: load per mille and temperature, output: wanted frequency) with hysteresis, that lowers the clock above 80 degrees.
- Pm watchdog (0xFE100000): start with time-out, feed, stop, restart, and power off (halt) through the partition bits in RSTS as the firmware expects, plus reading the reason of the last reset.
- Uart0 is not part of this crate, the kernel has its own small PL011 driver.
Model the mailbox firmware in the tests with a table of tags that behaves like QEMU's hw_misc_bcm2835_property.c and hw_misc_bcm2835_mbox.c, plus error answers.

## Notes for users of this module

Each type takes an Mmio (RawMmio on a device mapping):
- `Mailbox::new(regs@0xFE00B880, env: &'static dyn Env) -> Result<Mailbox<M>, Error>`
- `Gpio::<M,L>::new`, `ActivityLed::new` (both 0xFE200000), `led.blink_code(n, |us| ..)`
- `Rng::<M,L>::new(0xFE104000, env)`: `start()`, `fill(&mut [u8], timeout_us)`, `try_read_word()`
- `Thermal::new(0xFD5D2000).read_milli_c()`
- `Watchdog::<M,L>::new(0xFE100000)`: `start(ms<=15999)`, `feed`, `stop`, `restart`, `power_off`, `reset_reason`

Interrupt: GIC INTID 65, level, optional. Register a handler calling `mailbox.on_interrupt()`, then `enable_interrupt()`. No driver threads.

`use fe_bcm::Firmware` for calls on `mailbox` (sleeps) or `mailbox.spin()` (spins): `board_revision`, `board_serial`, `mac_address`, `arm_memory`, `clock_rate(ClockId)`, `temperature`, `expander_set(FwGpio, bool)`, `notify_reboot`, `notify_xhci_reset(1,0,0)` after PCIe reset, `exchange(&mut [Tag])`.

`Display::new(&mailbox)`: `native_size()`, `set_mode(&ModeRequest::new(w,h)) -> FrameBuffer{base,size,width,height,pitch,buffers,red_blue_swapped}`, `flip(&fb,i)`, `blank`, `release`, `edid`. `fb.info() -> FbInfo`. `Error::NotPresent` means no screen: draw into normal memory.

`CpuClock::probe(&mailbox)?.set_max(&mailbox)`. `Governor::new(clock).update(load_permille, Option<temp>) -> hz`, about 10 times a second.

Pitfalls:
- Never call sleeping mailbox methods in interrupts or under spin locks. Use `spin()` before the scheduler and in panics.
- `edid`, `native_size` and automatic-order `set_mode` allocate, so panic code should draw into the existing buffer.
- Map the frame buffer uncached. A new mode invalidates the old mapping.
- DMA memory must be below 1 GiB.
- Restart: `notify_reboot()`, `restart()`, then loop.
- Create the LED early (unlocked read-modify-write of the GPIO 40-49 select register).
The README has a compiled setup example.

## Known gaps

* Kernel does not use the crate yet, so no integration or QEMU run was possible
* One screen only. No cursor, palette, gamma or vertical blank wait
* EDID: base block plus at most three extensions, only common CTA video codes and detailed timings, no DisplayID
* No GPIO interrupts or PWM
* RNG output is raw, the kernel must condition it
* In QEMU the RNG stops every 32 KiB and each restart costs 100 ms
* A requested restart and a watchdog expiry give the same reset reason

## Not checked on hardware

* Nothing ran on a board or in QEMU. QEMU behaviour comes from reading its model sources
* Automatic channel order relies on bcm2708_fb.fbswap being in the firmware command line. Override with ChannelOrder::Rgb or Bgr if colours are swapped
* What real firmware returns with no monitor, and whether blanking turns the output off
* RSTS reset-cause flag bits (watchdog bit 5, software bit 9, power-on bit 12) come from BCM2835 community register lists recalled from memory
* RNG warm-up of about 0.26 s assumes a 1 MHz sample clock and a bit counter that advances during warm-up. Master fail bit is 31 in other drivers but 30 in QEMU
* Halt through partition 63 on the Pi 4
* Firmware GPIO expander, voltage and power domain answer formats on real firmware
* Mailbox interrupt delivery on the board (a lost interrupt only costs 10 ms slices)
* Watchdog armed by the boot loader is assumed to keep running until start or stop

## Remarks on the contract

* fe_hal::mock::MockEnv returns host pointers as physical addresses, which breaks drivers that enforce the below 1 GiB rule. The tests use their own Env
* DmaRegion docs say bus and physical addresses are the same, but the firmware mailbox needs the 0xC0000000 alias (the driver adds it itself)
* Env::log is not documented as allowed in interrupt handlers. Mailbox::on_interrupt logs once if the FIFO never empties

## Remarks of the review

* Nothing has run in QEMU or on a board. The kernel does not use the crate yet.
* Interface behaviour change: Watchdog::start now returns Err(Busy) after restart() or power_off(). Signatures are unchanged.
* Unverified on hardware: channel order from bcm2708_fb.fbswap, firmware answers with no monitor, effect of blanking, RSTS reset flags and whether the Pi 4 firmware keeps them, halt through partition 63, RNG warm-up time, which thermal valid bit is set, firmware GPIO, voltage and power domain answers, mailbox interrupt delivery.
* Expander GPIO read: the driver returns the value as the firmware gives it, while FreeBSD raspberrypi_gpio.c inverts it on get. Check on the board before relying on a read level.
* FrameBuffer::base is documented as page aligned. 4096 is requested from the firmware but only 4-byte alignment is checked, so the kernel's mapping code should handle or assert the offset.
* restart() and power_off() clear the old reset flags in RSTS bits 0 to 11 (Linux keeps the odd ones), because QEMU halts only on an exact 0x555 match. Left as is.
* Narrow mailbox case left as is: two cores may both read the FIFO and one gets a stale word. The buffer's response code guards completion, but if a stale word coincided with firmware slower than 1 s the buffer would be treated as free too early.
* The RNG bit counter saturates after about 71 minutes at 1 MHz. From then a FIFO empty for 100 ms within one call triggers a reset.
* If the firmware command line cannot be read (over 2048 bytes), automatic channel order sends pixel order 0.
* Not implemented: second screen, cursor, palette, vertical blank wait, GPIO interrupts, PWM, DisplayID.
