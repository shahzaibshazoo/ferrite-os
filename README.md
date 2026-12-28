# Ferrite OS

An operating system for the Raspberry Pi 4, written from scratch in Rust and AArch64 assembly. No C, no C++, no Linux underneath.

It gets its own kernel, drivers, file systems, network, command line, SSH server and a themed graphical desktop. It is under
development and **not usable yet**. [HANDOVER.md](HANDOVER.md) says what is done, what is missing and how to continue.

## State

| Part | State |
|---|---|
| Kernel: memory, 4 cores, scheduler, processes, threads, signals, pipes, sockets, terminals | runs in the emulator, own tests pass |
| Files: ramdisk, tmpfs, FAT, ext2, partitions, SD card | runs in the emulator, checked with `fsck.vfat` and `e2fsck` |
| Network: Ethernet, DHCP, TCP, UDP | runs in the emulator |
| USB drivers | tested against the emulated controller, not connected to the kernel yet |
| Libraries: SSH, graphics, fonts, pictures, themes, terminal and more | written, tests pass |
| Shell and commands | started |
| First process, image builder, SSH server, desktop, applications | not written yet |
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
