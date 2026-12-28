# Ferrite OS

An operating system for the Raspberry Pi 4, written from scratch in Rust and AArch64 assembly. No C, no C++, no Linux underneath.

It has its own kernel, drivers, file systems, network stack glue, command line, SSH server and a themed graphical desktop.
Everything is under active development. The list below says what has been tested and where.

## State

| part | state |
|---|---|
| kernel: memory, 4 cores, scheduler, processes, threads, signals, pipes, local sockets | runs in the emulator, own test suite passes |
| files: ramdisk, tmpfs, FAT32, ext2, partitions, SD card | runs in the emulator, checked with `fsck.vfat` and `e2fsck` |
| network: Ethernet, DHCP, TCP, UDP | runs in the emulator |
| terminals, USB, desktop, SSH server, applications | being written and connected |
| real Raspberry Pi 4 | not tested yet |

## Layout

| path | content |
|---|---|
| `DESIGN.md` | the contract between all modules, read this first |
| `kernel/` | the kernel, with `KERNEL.md` as its guide |
| `crates/` | libraries: drivers, file systems, network, SSH, graphics, the standard library for programs |
| `user/` | programs |
| `xtask/` | builds images, runs the emulator, end to end tests |
| `third_party/` | boot firmware of the Raspberry Pi and the IBM Plex fonts, with their licences |

## Build

`env.sh` sets the paths of the toolchain and a separate target directory per task. Adapt `FERRITE_BUILD` to your machine.

```
source env.sh kernel
kernel/tools/mk.sh                 # builds kernel8.img
kernel/tools/run.sh selftest 60    # runs the tests inside the kernel in the emulator
```

The only closed parts are `start4.elf` and `fixup4.dat`, the boot files that every Raspberry Pi 4 needs. They run on the video processor
before the kernel starts.
