# Handover, 29 December 2026

Ferrite is meant to become a complete operating system for the Raspberry Pi 4, only in Rust and assembly, with its own kernel, desktop and SSH server.

**The kernel, the drivers and 23 of 24 libraries are written and pass their tests, the kernel in the emulator and the others on the laptop.
It is not a usable system yet:** the first process, the image builder, the SSH server, the desktop and the applications are missing.
Nothing has run on a real Raspberry Pi.

## 1. Continue on another computer

A 64 bit Linux with about 5 GB of free disk. The repository is private, so log in to GitHub first, for example with `gh auth login`.

```
git clone https://github.com/shahzaibshazoo/ferrite-os.git
cd ferrite-os
./setup.sh            # Rust, libraries, emulator. Prints the apt command if packages are missing
tools/check.sh        # runs every check
```

The setup takes about 7 minutes with 6 cores, most of it for building the emulator. Then read `DESIGN.md`, the contract between all modules. `kernel/KERNEL.md` explains the kernel. Most crates have a `README.md`,
for `fe-abi`, `fe-hal` and `fe-users` read the comments in `src/`.

## 2. What is done

| Part | State |
|---|---|
| Kernel | Four cores, scheduler, processes, threads, signals, memory with limits, pipes, terminals, local and IPv4 sockets, disks, `/proc`, `/dev`. 16 tests inside, 24 checks from programs |
| Drivers | Mailbox, display, pins, temperature, clock, random numbers, watchdog (`fe-bcm`), Ethernet (`fe-genet`), PCIe, USB 3 controller, USB devices, SD card |
| File systems | FAT, ext2, tmpfs, romfs (`fe-fat`, `fe-ext2`, `fe-vfs`) |
| Libraries | Standard library for programs (`fe-ulib`), TCP/IP, SSH protocol, terminal, drawing, fonts, pictures, themes, display protocol, accounts, text and time tools |
| Reviewed independently | `fe-ulib`, `fe-gfx`, `fe-font`, `fe-ssh`, `fe-vfs`, `fe-bcm`, `fe-genet`, `fe-usb`, `fe-sd`, `fe-pcie`, and the core of the kernel |

## 3. What is to be done, in this order

In numbers: of 39 modules 20 are written, 4 are started and 15 are not started. 10 of the 20 still need their review. A bit more than half of all work is left.

Every module has a page in [docs/modules](docs/modules) with its task, the notes of its author and its open points. The notes are from the
day the module was written. Where they say that something never ran, sections 2 and 4 here count.

1. **Kernel problems.** One critical (any user can bring the kernel down through `/tmp`), five major, nine minor. All with place and fix in [docs/kernel-open.md](docs/kernel-open.md).
2. **Finish four programs that do not compile yet.**
   * [accounts](docs/modules/users.md): all files are there, a few compile errors. The library `fe-users` below it passes its tests, but has no README and no final check.
   * [sh](docs/modules/sh.md): parser, expansion and arithmetic are written, but were never compiled. Missing are `lib.rs`, running commands
     (pipelines, redirections, subshells), jobs, traps, the built-in commands, the interactive part and the tests of the parser.
   * [coreutils](docs/modules/coreutils.md): 6 of 33 command files are there. `user/coreutils/src/cmd/mod.rs` lists all of them.
   * [sysutils](docs/modules/sysutils.md): process and system commands are there, the network commands are missing.
3. **[init and netd](docs/modules/init.md), then [xtask](docs/modules/xtask.md)**, which builds the image. Result: the first start to a login prompt in the emulator.
4. **[sshd](docs/modules/sshd.md).** Result: login from another computer, in the emulator.
5. **USB in the kernel**, the driver crates are ready. Steps in [docs/kernel-open.md](docs/kernel-open.md). Then the first test on the real board, which starts from a
   USB stick, see [docs/real-board.md](docs/real-board.md). With a spare SD card it is possible right after step 4.
6. **Desktop:** [fe-ui](docs/modules/ui.md), [compositor](docs/modules/compositor.md), [desktop](docs/modules/desktop.md), [remoted](docs/modules/remoted.md).
7. **Programs:** [edit](docs/modules/edit.md), [terminal](docs/modules/terminal.md), [files](docs/modules/files.md), [textedit](docs/modules/textedit.md),
   [viewer and paint](docs/modules/viewer.md), [settings](docs/modules/settings.md), [monitor, clock and calculator](docs/modules/monitor.md), [games and help](docs/modules/games.md).
8. **Pins, buses and AI models.** Wanted by the owner, only a proposal so far: [docs/pins-and-ai.md](docs/pins-and-ai.md).
9. **Reviews that were cut off:** [ext2](docs/modules/ext2.md), [util](docs/modules/util.md), [image](docs/modules/image.md), [net](docs/modules/net.md), [term](docs/modules/term.md),
   [fat](docs/modules/fat.md), [tty](docs/modules/tty.md), [theme](docs/modules/theme.md), [display](docs/modules/display.md), [xhci](docs/modules/xhci.md), and the newer half of the kernel.

Two small changes in `.cargo/config.toml` are worth trying early. Both were measured by the authors and are not applied:

* `-C link-arg=-zmax-page-size=4096` makes a small program 41 KB instead of 103 KB.
* `-strict-align` in the target features cuts the instructions for drawing, a plain fill from 2.26 to 0.54 million. The kernel already allows unaligned access.

## 4. Tests

`tools/check.sh` runs everything. One part at a time: `format`, `lint`, `builds`, `tests`, `kernel`, or the name of a package such as `fe-ulib`.
`kernel/tools/test.sh <group>` runs one group of kernel tests, the groups are listed at the top of the script.

Results of 28 and 29 December on the laptop, on the code of this commit:

| Check | Result |
|---|---|
| Tests of the 23 libraries | 1396 passed, 0 failed, 6 skipped (4 are examples in comments, the other two run separately and passed) |
| USB controller driver against the emulated controller | passed: disk, keyboard, mouse behind a hub, unplugging |
| Tests inside the kernel | 16 of 16 on a quiet laptop |
| Checks from programs: basics, memory, terminals, network, FAT, ext2 | 11, 4, 3, 4, 1 and 1, all passed |
| Disks afterwards with `fsck.vfat` and `e2fsck` | clean |
| Standard library on the kernel | passed |
| Builds for the board, lint, format | passed, except the four unfinished programs |
| Clean Ubuntu 24.04 with a fresh clone: `setup.sh`, then all kernel tests | passed |
| Start to a login, SSH from outside, desktop | **not possible yet** |
| Real Raspberry Pi 4 | **not tested** |

* The kernel test "sleeping locks exclude across cores" runs into its time limit when the computer is busy. It is explained in [docs/kernel-open.md](docs/kernel-open.md).
* `empty_refinement_scans_stay_cheap` in `fe-image` has a limit of 4 s and can fail for the same reason. It passes alone.

## 5. Rules of the owner

1. Only Rust and AArch64 assembly. No C or C++, also not inside a dependency. `DESIGN.md` has the list of approved crates.
2. It must work on a real Raspberry Pi 4, with screens, themes, applications and SSH.
3. It should be the best system for work with pins and with AI models on this board.
4. This repository stays private.
5. No names of AI tools in commits, code or documents.
6. Texts are short and plain. No emoji, no em dashes, no semicolons in prose.
7. **Do not erase the USB stick for the board test before the files on it are saved and compared.** See [docs/real-board.md](docs/real-board.md).

## 6. Good to know

* `env.sh <name>` sets the paths. Different names have separate build folders, so several people or jobs can build at the same time.
* A `local.env` next to it holds the settings of one computer. It is not in the repository.
* The emulator must be QEMU 11.2 or later. Older versions have no Ethernet and no PCIe for this board.
* The only closed parts are `start4.elf` and `fixup4.dat`, which every Raspberry Pi 4 needs to start.
