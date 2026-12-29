# The real Raspberry Pi 4

**Nothing has run on a real board yet.** All results so far come from the emulator, which has no caches, no real timing and no real power-up.

## Before the first start

1. **The kernel needs USB first**, see [kernel-open.md](kernel-open.md), section 3. The firmware loads the kernel from the stick, but without USB the kernel itself cannot
   read the stick, so there is no account to log in with and no `/data`. The other way is a spare SD card, which the kernel can read already.
2. **Save what is on the USB stick first.** Copy the files to a computer, compare every copy by checksum, and only then erase the stick. Find drives by label and model,
   never by letter, because the letters change.
3. Remove the SD card from the Pi. It is tried before USB, and it holds the normal system of that Pi, which must stay as it is.
4. Connect the Pi and the laptop directly with an Ethernet cable. Set the laptop port to "shared" in NetworkManager, then the Pi gets an address from it.

There is no monitor and no USB keyboard for the test. So the first start has to bring up Ethernet and SSH, and the desktop is reached through `remoted`.

## The boot partition

FAT32 with `start4.elf`, `fixup4.dat` and `bcm2711-rpi-4-b.dtb` from `third_party/firmware`, the kernel as `kernel8.img`, `system.img`, and a `config.txt` with at least:

```
arm_64bit=1
kernel=kernel8.img
kernel_address=0x200000
initramfs system.img 0x02000000
enable_uart=1
```

The kernel works at 0x200000 and keeps its log at 0x01E00000 to 0x01E40000, so the ramdisk has to be above that. If it is not, the kernel stops and prints the line that is needed.
The second partition is ext2 with the label `ferrite-data` and becomes `/data`.

The boot partition also needs `setup.conf` with a user and a password hash or an SSH key, because there is no default account. [init](modules/init.md) reads it, [xtask](modules/xtask.md) writes it.

## If nothing happens

* The log of the start before survives a warm restart in `/proc/last_log`.
* The serial port is on pins 8 (transmit) and 10 (receive), 115200 baud.
* **Green ACT LED (GPIO 42):** turns solid ON once the kernel MMU and linear map are up (`kmain`), turns OFF when handing off to `/bin/init`, and blinks a 4-flash repeating code during the panic restart countdown (`panic=<seconds>` with `seconds > 0`). Implemented via `fe_bcm::ActivityLed`, not yet observed on a physical board.
* **HDMI boot and panic console:** when the firmware reports a connected monitor, kernel log lines render directly into the framebuffer using an 8x8 bitmap font until userspace maps the screen (`FB_MAP`) or writes `/dev/fb0`. On a kernel panic, rendering is forced in red text without taking any locks. Tested in QEMU against an in-memory buffer (`selftest: hdmi console renders glyphs into pixel buffer`), not yet observed on physical HDMI output.
* **UDP log broadcast (port 6666):** once the network stack initializes on a real board (non-zero serial number) or when `netlog` is on the kernel command line, `[netlog]` broadcasts kernel log chunks to `255.255.255.255:6666`.
* Planned, not written: saving the kernel log as a file on the boot partition.

## What only the board can show

Barriers and cache maintenance, the interrupt timer at 54 MHz, start of the other three cores through the firmware, PCIe training and the USB controller, the Ethernet PHY, the real SD controller (EMMC2), the
clock governor and temperatures, the random number generator, colour order of the screen, power off. Each driver page in [modules](modules) has the list "Not checked on hardware".

## Raspberry Pi 3 Model B+

The same `kernel8.img` and `system.img` support Raspberry Pi 3 Model B+ (`BCM2837B0`) through DTB board detection (`kernel/src/board/pi3bplus.rs`), the BCM2836 local and BCM2835 interrupt controller, `fe-dwc2` USB 2.0 host, and `fe-lan7515` USB Gigabit Ethernet.

* On a physical Pi 3 Model B+, add `start.elf`, `fixup.dat`, and `bcm2710-rpi-3-b-plus.dtb` to the FAT32 boot partition alongside `kernel8.img`, `system.img`, `config.txt`, and `setup.conf`.
* The green ACT LED on Pi 3 Model B+ is wired to GPIO 29 instead of GPIO 42.
* QEMU `raspi3b` passes all 33 kernel selftests and DWC2 USB hub, keyboard, tablet, and mass-storage checks, but does not emulate Microchip LAN7515 silicon. Live LAN7515 packet I/O must be verified on a real Pi 3 Model B+.
