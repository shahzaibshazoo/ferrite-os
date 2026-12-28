# The real Raspberry Pi 4

**Nothing has run on a real board yet.** All results so far come from the emulator, which has no caches, no real timing and no real power-up.

## Before the first start

1. **The kernel needs USB first**, see [kernel-open.md](kernel-open.md), section 3. The firmware loads the kernel from the stick, but without USB the kernel itself cannot
   read the stick, so there is no account to log in with and no `/data`. The other way is a spare SD card, which the kernel can read already.
2. **The USB stick for the test still holds personal files.** It is a Kingston DataTraveler of 28.9 GB with the label LATEXSTUDIO. Copy the documents and the zip archive
   of the application to a computer, compare every copy by checksum, and only then erase the stick. The unpacked copy of the application can be left out. This has not been
   done. Find drives by label and model, never by letter, because the letters change.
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
* Planned, not written: blink codes of the green light, the log on HDMI, the log as UDP broadcast on port 6666, the log as a file on the boot partition.

## What only the board can show

Barriers and cache maintenance, the interrupt timer at 54 MHz, start of the other three cores through the firmware, PCIe training and the USB controller, the Ethernet PHY, the real SD controller (EMMC2), the
clock governor and temperatures, the random number generator, colour order of the screen, power off. Each driver page in [modules](modules) has the list "Not checked on hardware".
