# Ferrite OS: a new operating system for the Raspberry Pi 4 in Rust

![Ferrite OS, an operating system for the Raspberry Pi 4 written in Rust and assembly](docs/images/ferrite-os-raspberry-pi-4-rust.png)

Ferrite OS is an operating system for the Raspberry Pi 4, written from scratch in **Rust** and **AArch64 (ARM64) assembly**.
It is not a Linux distribution. It has its own kernel, drivers, file systems and graphics, and no C or C++ code.

**It is in active development and not usable yet.** The kernel starts and passes its tests in the emulator. A login, the desktop and
the first test on a real board come next. [HANDOVER.md](HANDOVER.md) says what is done, what is missing and how to continue.

## What makes it different

* **Bare metal Rust.** Kernel, drivers, libraries and programs are one Rust workspace of about 190,000 lines, tests included.
* **Own drivers for the Raspberry Pi 4 (BCM2711).** Gigabit Ethernet, SD card, display, pins, PCIe and USB 3.
* **A complete kernel.** Four cores, processes, threads, signals, memory protection, pipes, sockets and terminals.
* **Own file systems.** FAT and ext2, checked with `fsck.vfat` and `e2fsck`.
* **Network.** TCP, UDP and DHCP, built around the Rust library [smoltcp](https://github.com/smoltcp-rs/smoltcp), with an own Ethernet driver.
* **Own look.** Six themes, a drawing library, font rendering, icons and wallpapers, all in Rust. The typeface is IBM Plex.
* **Planned:** an SSH server, a graphical desktop, control of the GPIO pins and running AI models on the board.

## Themes

![The six themes of Ferrite OS: Core Light, Core Dark, Basalt, Paper, Moss and High contrast](docs/images/ferrite-os-themes.png)

![Application icons of Ferrite OS](docs/images/ferrite-os-app-icons.png)

These are samples of the themes and icons, drawn by the graphics code of Ferrite itself. They are not screenshots, the desktop is
not written yet. `cargo run --release -p fe-theme --example pictures -- docs/images` draws all pictures on this page.

## The kernel starts

Shortened output of the kernel in the emulator:

```
Ferrite 0.1.0
board: Raspberry Pi 4 Model B
memory: 1984 MiB, 1948 MiB free, 32 MiB for devices
smp: 4 cores
random: ready
screen: 1280 x 720
genet: link up, 1000 Mbit/s full duplex
net: eth0 address 10.0.2.15/24 from DHCP
starting /bin/selftest
```

## State

| Part | State |
|---|---|
| Kernel: memory, 4 cores, scheduler, processes, threads, signals, pipes, sockets, terminals | runs in the emulator, own tests pass |
| Files: ramdisk, tmpfs, FAT, ext2, partitions, SD card | runs in the emulator, checked with `fsck.vfat` and `e2fsck` |
| Network: Ethernet, DHCP, TCP, UDP | runs in the emulator |
| USB drivers | tested against the emulated controller, not connected to the kernel yet |
| Libraries: SSH, graphics, fonts, pictures, themes, terminal and more | written, tests pass |
| First process, accounts, network commands | written, in review |
| Shell, commands, image builder | started |
| SSH server, desktop, applications | not written yet |
| Real Raspberry Pi 4 | not tested yet |

## Layout

| Path | Content |
|---|---|
| `HANDOVER.md` | state, next steps, test results |
| `DESIGN.md` | the contract between all modules |
| `docs/` | a page for each module, open kernel work, the real board, plans for pins and AI |
| `kernel/` | the kernel, with `KERNEL.md` as its guide |
| `crates/` | libraries: drivers, file systems, network, SSH, graphics, the standard library for programs |
| `user/` | programs |
| `xtask/` | will build images and run end to end tests |
| `third_party/` | boot firmware of the Raspberry Pi and the IBM Plex fonts, with their licences |

## Build and test

```
./setup.sh                 # Rust, libraries, emulator, everything in ~/ferrite_build
tools/check.sh             # all checks
source env.sh kernel
kernel/tools/mk.sh         # builds kernel8.img
kernel/tools/test.sh       # all tests of the kernel in the emulator
```

The only closed parts are `start4.elf` and `fixup4.dat`, the boot files that every Raspberry Pi 4 needs. They run on the video processor
before the kernel starts.
