# Ferrite OS design

This file is the contract between all modules. Read it before writing code. If something here is wrong or
missing, say so in your report instead of quietly doing it another way.

## 1. What we build

Ferrite is a complete operating system for the Raspberry Pi 4: its own kernel, drivers, file systems,
network services, command line, SSH server and a themed graphical desktop with applications.

Rules that always hold:

1. **Rust and AArch64 assembly only.** No C, no C++, no build scripts that call a C compiler, no `cc` crate,
   no crate that contains C. Third party crates must be pure Rust, `no_std` capable and well known. Already
   approved: smoltcp, the RustCrypto family, curve25519-dalek, ed25519-dalek, x25519-dalek, ml-kem, argon2,
   miniz_oxide, libm, bitflags, managed, heapless. Anything else needs a good reason in your report.
2. **The only closed parts are the boot files of the Raspberry Pi itself** (`start4.elf`, `fixup4.dat`). They run
   on the video processor before our kernel starts.
3. **It must work on the real board**, not only in the emulator. QEMU does not model caches, clocks, timing or
   power. Follow the hardware rules in section 4 even where QEMU does not care.
4. **No made up results.** A test that was not run is reported as not run. No stubs that pretend to work: a missing
   feature returns an error or is absent from the interface.
5. Never copy code from GPL projects. Read documentation and register descriptions, then write your own.

## 2. Layout and ownership

```
crates/fe-abi      system call numbers and shared structs          (contract, do not change)
crates/fe-hal      traits for drivers, file systems, test mocks    (contract, do not change)
crates/fe-*        libraries, each owned by one author
kernel/            the kernel binary, target aarch64-unknown-none-softfloat
user/*             programs, target aarch64-unknown-none, linked with user/user.ld
xtask/             host tool: builds images, runs QEMU, drives end to end tests
assets/            fonts and other data files that go into the system image
third_party/       fonts and boot firmware as downloaded, with their licences
```

You own only the files named in your task. Never edit another module, the root `Cargo.toml`, `.cargo/`, `env.sh`
or this file. If you need a change there, describe it in your report. Public interfaces that other modules use are
documented with `///` comments and a short `README.md` in the crate (what it is, a usage example, limits).

**Work that exists already.** If your paths contain code when you start, somebody was interrupted there.
Read all of it first, run its tests, keep what is good and continue from there. Do not start over, and do not trust
that something works only because it is there.

### Build and test

```
source env.sh <module>                                # sets toolchain paths and your own target directory
cargo test -p fe-xyz                                  # tests run on the laptop
cargo build --release -p fe-xyz --target aarch64-unknown-none            # user side libraries and programs
cargo build --release -p fe-xyz --target aarch64-unknown-none-softfloat  # everything the kernel uses
```

`HANDOVER.md` says how to set up a computer and how to run all checks. Do not run `cargo update`. The tests of one crate finish within about a
minute. Temporary files go to `$CARGO_TARGET_DIR/tmp`. When several people work in the same folder, only one of them uses git.

### Code style

Edition 2024, `cargo fmt` clean, no compiler warnings, `cargo clippy` without errors. Every `unsafe` block has a
`// SAFETY:` comment. No `unwrap` or `expect` on anything that depends on input, hardware or other processes. Panics
are for broken internal invariants only. Comments explain why, in plain short sentences. Text that users see is
plain English in sentence case, without emoji, without em dashes and without semicolons.

## 3. Boot and storage

The Pi firmware reads the FAT32 boot partition of a USB stick or SD card and loads into memory:

- `kernel8.img` at physical 0x200000, set with `kernel_address=0x200000` in `config.txt`. An image that was loaded at 0x80000 moves itself there
- `system.img`, the initial ramdisk: a read-only "romfs" with all programs, fonts and defaults. It must be at 0x02000000 or above
  (`initramfs system.img 0x02000000`), because the kernel keeps its log at 0x01E00000 to 0x01E40000
- the device tree, address in x0

```
/          romfs from system.img, read-only
/bin       programs. coreutils and sysutils are single binaries with symbolic links
/usr/share fonts (/usr/share/fonts/plex, original file names), help pages, default configuration (/usr/share/defaults)
/data      ext2 partition of the boot medium, or tmpfs when there is none
/etc /home /var   bind mounts of /data/etc, /data/home, /data/var
/boot      FAT32 boot partition
/tmp /run  tmpfs      /dev  devfs      /proc  procfs
```

`system.img` contains the empty directories that others are mounted on: dev, proc, tmp, run, data, etc, home, var, boot. Wallpapers and icons are computed
by `fe-theme` and need no files.

Host build outputs live in `$CARGO_TARGET_DIR`: `kernel8.img`, `system.img`, and the default MBR disk image `ferrite.img` (partition 1: 256 MiB FAT32 LBA labelled `BOOT` mounted at `/boot`, partition 2: ext2 labelled `ferrite-data` mounted at `/data`). Inside `system.img`, defaults live at `/usr/share/defaults/etc` (with service definitions in `/usr/share/defaults/etc/services`), `/usr/share/defaults/home` (user home skeleton), and `/usr/share/defaults/version`. For unattended first boot, `xtask image` writes `/boot/setup.conf` as top-level `key = value` pairs with `user`, at least one of `password_hash` (argon2id PHC, never plaintext `password`) or `ssh_key`, and optional `hostname` (`ferrite`), `timezone` (`UTC`), `keyboard` (`us`), and `theme` (`core-light`, one of `core-light`, `core-dark`, `basalt`, `paper`, `moss`, `high-contrast`). On first boot `init` applies `/boot/setup.conf`, strips `password_hash` and `password`, writes the non-secret fields to `/boot/setup.conf.done`, and removes `/boot/setup.conf`.

Pid 1 is `/bin/init`. It mounts everything, fills `/data` on the first boot, then starts the services. The compositor and the SSH server get a negative nice
value, sessions of users get 0. When memory runs out, the kernel ends the program that uses most, and those with a negative nice value last.

Devices: `/dev/null zero full random urandom tty console ptmx pts/N kmsg input fb0`, disks as `/dev/sd0`, `/dev/usb0`
with partitions `/dev/usb0p1`.

## 4. Hardware rules (BCM2711)

- Peripherals at 0xFC000000 to 0xFF7FFFFF, GIC-400 at 0xFF841000 and 0xFF842000, PCIe window at 0x6_0000_0000 which
  maps to PCI address 0xC000_0000. `third_party/firmware/bcm2711-rpi-4-b.dtb` has every address and interrupt number.
  Readable form, with the package `device-tree-compiler`: `dtc -I dtb -O dts third_party/firmware/bcm2711-rpi-4-b.dtb`. SPI n in the device tree is GIC interrupt n + 32.
- **Bus masters do not see the CPU caches.** All memory a device reads or writes comes from `Env::dma_alloc`, which is
  uncached and below 1 GiB. Never hand a device the address of a normal buffer. Call `dma_wmb` before the register
  write that starts a transfer and `dma_rmb` after the register read that shows it finished.
- Every wait on hardware has a timeout and an error path. A missing or broken device never stops the boot.
- Respect reset and power-up times from the specifications, even though QEMU answers at once.
- The emulated board is QEMU 11.2 `raspi4b` with its real GENET, PCIe, EMMC, mailbox and RNG200 models. The model sources
  (`hw/arm/bcm2838*.c`, `hw/net/bcm2838_genet.c`, `hw/misc/bcm283*.c` of QEMU) are a description of behaviour, never a source to copy from. Handle both QEMU and hardware with the same code path
  where possible. In QEMU the SD card sits on the older EMMC controller at 0xFE300000, on the real board on EMMC2 at 0xFE340000.

## 5. Kernel

Virtual addresses are 39 bits. The kernel lives in the upper half and maps all physical memory at
`0xFFFF_FF80_0000_0000 + physical`. Each process has its own lower half and an address space id.
Four cores, preemptive priority scheduling, kernel threads and user threads. The kernel is built without
floating point, user threads get their full register set saved on a switch.

`kernel/KERNEL.md` describes the internal interfaces for kernel authors.

The kernel log is plain text, one message per line: `[    1.234567] usb: new keyboard`. Seconds since the start come first. Problems
have a word after the bracket: `[    1.234567] error: ...`, `warn: ...` or `debug: ...`. Other messages have none.

## 6. Programs

Programs use `fe-ulib`, a small standard library in the spirit of Rust's `std`:

```rust
#![no_std]
#![cfg_attr(not(test), no_main)]
use fe_ulib::prelude::*;
fe_ulib::entry!(main);
fn main() -> i32 {
    println!("hello");
    0
}
```

`fe-ulib` has two back ends with the same interface: system calls on `target_os = "none"`, and Rust's `std` on the laptop.
So every program also runs on the laptop with `cargo run`, which is how programs are developed and tested before the
kernel is ready. Code outside `fe-ulib` never calls the kernel directly.

Conventions: exit code 0 for success, 1 for failure, 2 for wrong usage. Errors go to standard error as `name: subject: reason`.
Every program understands `--help`. Configuration files are plain `key = value` lines with `#` comments, in `/etc` for the machine and in
`~/.config` for a user. `/etc/ferrite.conf` holds hostname, timezone, keyboard, services. The user's appearance settings are in
`~/.config/appearance.conf` with the keys `theme`, `accent`, `wallpaper`, `scale`, `reduce_motion`, `font_size`, `clock_24h`.

## 7. Security model

Users and groups as on Unix, file permissions are enforced by the kernel. Accounts live in `/etc/passwd`, `/etc/group` and
`/etc/shadow` (mode 600) with argon2id hashes. **There is no default password.** The first boot asks for a user name and password on
the screen, or reads them from the image that `xtask` built. SSH password login works only for accounts that have a password, root login over
SSH is off. All cryptography comes from the approved crates, never write your own primitives. Compare secrets in constant time. Everything that
arrives from the network, a USB device, a disk or another process is untrusted: check lengths and offsets, use checked arithmetic, never panic
on bad input, and bound memory use.

## 8. Graphics

`compositor` owns the frame buffer and the input devices. It draws window frames, shadows and the pointer, and combines
the windows. Coordinates in the protocol (`fe-display`) are screen pixels. Clients connect to the local socket `display`, draw into shared memory with `fe-ui` and send which area changed.
The compositor copies the area, shows it and answers `FrameDone`. A client waits for that before it draws again.
`desktop` is an ordinary client with extra rights: wallpaper, bar, launcher, notifications, login and lock screen.
`remoted` serves the screen over the RFB (VNC) protocol, by default only on 127.0.0.1 so that it is reached through an SSH tunnel.

Pixels are 0xAARRGGBB with premultiplied alpha. Coordinates in `fe-ui` are logical pixels, the scale (1.0 to 2.0) is applied when drawing.
The default screen is 1280 x 720 in the emulator and the native mode on the board. Everything must also look right at 1920 x 1080 and at 1024 x 600.
There is no GPU, so drawing is done by the CPU: redraw only what changed, and avoid full screen effects while something moves.

### Visual language

The name comes from ferrite core memory: small dark rings threaded on enamelled copper wire. The look takes from that: cool, precise, technical,
quiet. Surfaces are flat. Lines are one pixel and crisp. Shadows appear only under things that float. Colour is used for meaning and
for the one element that matters most, not as decoration. No gradients on controls, no glass blur, no glow, no emoji, no clip art.

Typeface: IBM Plex Sans for the interface (Regular, Medium, SemiBold), IBM Plex Mono for code and terminals (Regular, SemiBold). Sizes in
logical pixels: 11 caption, 13 body, 15 emphasised body and dialog titles, 20 section title, 28 page title. Sentence case everywhere.

Spacing uses steps of 4. Controls are 30 high, list rows 32, title bars 34, the bar at the bottom 44. Corner radius 6 for controls, 10 for windows and
cards, full for switches. Focus is always visible as a 2 pixel accent ring with 2 pixels distance.

| role | Core Light | Core Dark |
|---|---|---|
| desktop | #D5DBE1 | #0D1014 |
| surface (window body) | #F7F9FB | #171B21 |
| surface2 (sidebar, bar) | #ECF0F4 | #1E232B |
| surface3 (input, hover) | #E0E6EC | #29303A |
| line | #CCD4DC | #333C48 |
| line strong | #A9B4BF | #4A5665 |
| text | #14181D | #EEF2F6 |
| text2 | #4D5966 | #A9B5C2 |
| text3 (placeholder, disabled) | #78848F | #6F7C8A |
| accent (enamel green) | #0B7358 | #3CC79A |
| on accent | #FFFFFF | #06130E |
| accent soft | #D6ECE4 | #15362C |
| copper (second colour, badges and highlights) | #B4532A | #E08A5E |
| ok, warn, danger, info | #1F7A3D #9A6200 #B4232A #1F5FA8 | #5CC97E #E3B341 #F0716B #6FA8F0 |

More themes: Basalt (dark, blue grey), Paper (light, neutral white), Moss (dark green), High contrast. Accents: Enamel, Copper, Cobalt, Plum, Amber, Steel.
Text and its background always reach a contrast of 4.5 to 1, large text and icons 3 to 1. `text3` is exempt.

Logo: a thick ring seen at an angle with one wire passing through it diagonally. Wallpapers are computed, not photographs: Core plane (a woven lattice of rings and
wires, cropped large), Field lines (dipole field), Domains (labyrinth of magnetic domains), Strata (calm bands). Each exists in a light and a dark version.

Icons are drawn from paths on a 24 pixel grid with 1.75 pixel strokes and round ends. Application icons are rounded squares in one flat colour with a simple light glyph.

Motion is short and purposeful, 120 to 160 ms, ease out, and off when `reduce_motion` is set. Nothing moves without a reason.

## 9. Evidence

Your report lists the exact commands you ran and what they printed at the end, the interface other modules need to know, and everything that is
missing or uncertain. Visual work is checked by looking: render to PNG in a test or example, open the image, and fix what looks wrong before you report.

## 10. Pins, buses and realtime scheduling

Hardware I/O on the 40-pin Raspberry Pi header is exposed through character devices in `/dev` owned by `root:gpio` (`GID_GPIO = 45`, mode `0660`). Only GPIO 0 to 27 (the 40-pin header) are exposed to userspace. GPIO 28 to 57 remain reserved for board peripherals (Ethernet, audio, ACT LED, SD routing, boot flash, camera and display). Any userspace request for a pin number >= 28 returns `EINVAL`.

| Device | Controller | Header pins | Access |
|---|---|---|---|
| `/dev/gpio` | BCM GPIO 0 to 27 | 40-pin header | `IOCTL_GPIO_*`, `read` and `poll` for `GpioEvent` |
| `/dev/i2c1` | BCM BSC1 master | GPIO 2 (SDA1), GPIO 3 (SCL1) | `IOCTL_I2C_SET_SPEED`, `IOCTL_I2C_TRANSFER` |
| `/dev/spi0` | BCM SPI0 master | GPIO 7..11 (CE1, CE0, MISO, MOSI, SCLK) | `IOCTL_SPI_CONFIG`, `IOCTL_SPI_TRANSFER` |
| `/dev/pwm0` | BCM PWM0 (ch 0, 1) | GPIO 12/18 (ch 0), GPIO 13/19 (ch 1) | `IOCTL_PWM_CONFIG`, `IOCTL_PWM_STATUS` |
| `/dev/ttyS1` | BCM AUX mini UART | GPIO 14 (TXD1), GPIO 15 (RXD1) | `read`, `write`, `poll`, `IOCTL_SERIAL_CONFIG` |

Every header pin has at most one owner at a time, bound to an open `/dev/gpio` descriptor. Claiming an already-owned pin fails with `EBUSY`. Closing the descriptor automatically disables edge detection on its claimed pins, returns them to input mode, and releases ownership.

System call `SET_SCHED` (`101`) allows processes running as `root` or in group `gpio` to place a thread into `SCHED_REALTIME` with a bounded CPU budget (`budget_us` in `100..=50_000`, `period_us` in `1_000..=1_000_000`, `budget_us * 100 <= period_us * 80`). When a realtime user thread consumes its budget within the current period, the scheduler demotes it to `SCHED_FAIR` until the next period starts so user code cannot starve the kernel or interactive sessions.

System call `SET_GROUPS` (`102`) allows `root` to set up to `MAX_GROUPS` (`32`) supplementary group IDs on a process, and `SpawnArgs` carries optional `groups` and `group_count` fields so login, SSH, and desktop sessions pass group memberships such as `gpio` (`45`) and `video` (`44`) to the kernel.

## 11. Local AI engine, daemon, CLI and desktop assistant

Local machine learning inference runs in pure Rust (`crates/fe-ai`, `#![no_std]` with `alloc`) with zero C or C++ code. On AArch64 targets, inner dot products use base ARMv8.0-A NEON (`vfmaq_f32` and `vaddvq_f32`) with no `aes`, `sha2`, `dotprod`, or `fp16` instructions so the same binary runs on both Cortex-A72 (Raspberry Pi 4) and Cortex-A53 (Raspberry Pi 3 Model B+).

| Component | Path | Role |
|---|---|---|
| `fe-ai` | `crates/fe-ai` | `F32`/`F16`/`Q8_0`/`Q4_0` tensors, NEON + multi-thread matmul, GGUF v2/v3 parser, BPE tokenizer, Llama-family transformer with KV cache, sampling, chat templates, lightweight CNN image classifier |
| `aid` | `user/aid` | Background daemon serving `/run/aid.sock` and `127.0.0.1:11434` (`/health`, `/v1/models`, `/v1/completions`, `/v1/chat/completions`, `/v1/classify`) |
| `ai` | `user/ai` | Command-line client (`ai status`, `ai models`, `ai inspect`, `ai ask`, `ai chat`, `ai classify`) supporting both `aid` and direct offline `--model` execution |
| `assistant` | `user/assistant` | Desktop `fe-ui` chat and model-status assistant (`/usr/share/applications/assistant.conf`) |

All network listeners in `aid` bind strictly to `127.0.0.1` (default port `11434`) and local Unix socket `/run/aid.sock`. Requests for missing models return HTTP 404 or 503 with an explicit error message rather than synthetic responses.

## 12. Second board: Raspberry Pi 3 Model B+ (BCM2837B0)

Board selection reads the flattened device tree root `compatible` and `model` properties at boot (`kernel/src/board/mod.rs`). Matching `3-model-b-plus`, `3-model-b`, `bcm2837`, or `Pi 3` selects `BoardId::Pi3BPlus` (`kernel/src/board/pi3bplus.rs`); matching `bcm2711`, `4-model-b`, or `Pi 4` (or an absent device tree) selects `BoardId::Pi4`.

### Peripheral map (ARM physical addresses)

| Block | BCM2837B0 physical address | Notes |
|---|---|---|
| Peripheral block | `0x3F00_0000..0x4000_0000` | Mapped `KERNEL_DEVICE` (early boot L2 + kernel map) |
| BCM2836 local peripherals | `0x4000_0000..0x4000_1000` | Core timers, mailboxes, GPU IRQ routing |
| BCM2835 GPU interrupt controller | `0x3F00_B200` | Basic IRQs 0..7, GPU IRQs 0..63 |
| VideoCore mailbox | `0x3F00_B880` | Basic IRQ 1 -> virtual IRQ 65 |
| Watchdog / PM | `0x3F10_0000` | Reset and power off |
| Clock manager | `0x3F10_1000` | PWM clock control |
| Hardware RNG (BCM2835 legacy) | `0x3F10_4000` | `RngKind::Bcm2835` |
| GPIO | `0x3F20_0000` | `PullMode::Bcm2835` (`GPPUD`/`GPPUDCLK`), ACT LED GPIO 29, header GPIO 0..27 |
| PL011 UART0 | `0x3F20_1000` | GPU IRQ 57 -> virtual IRQ 153 |
| AUX mini UART (`/dev/ttyS1`) | `0x3F21_5040` | GPU IRQ 29 -> virtual IRQ 125 |
| SPI0 / PWM0 / I2C1 | `0x3F20_4000` / `0x3F20_C000` / `0x3F80_4000` | GPU IRQs 54 / none / 53 -> virtual IRQs 150 / 149 |
| Arasan EMMC (SD card) | `0x3F30_0000` | GPU IRQ 62 -> virtual IRQ 158 |
| Synopsys DWC2 USB 2.0 host | `0x3F98_0000` | GPU IRQ 9 -> virtual IRQ 105, bus DMA alias `0xC000_0000` |

### Interrupt numbering on BCM2836 + BCM2835

| Virtual IRQ range | Source |
|---|---|
| `0..15` | Inter-core IPIs via BCM2836 Core Mailbox 0 (`SGI_RESCHEDULE = 0`, `SGI_STOP = 1`) |
| `27` | Per-core ARM virtual timer (`CNTVIRQ`) |
| `30` | Per-core ARM non-secure physical timer (`CNTPNSIRQ`, profiler) |
| `64..71` | BCM2835 Basic IRQs `0..7` (offset 64; mailbox = 65) |
| `96..127` | BCM2835 GPU IRQs `0..31` (offset 96; DWC2 USB = 105, AUX = 125) |
| `128..159` | BCM2835 GPU IRQs `32..63` (offset 96; GPIO = 145..148, I2C1 = 149, SPI0 = 150, UART0 = 153, SD = 158) |

### USB and Ethernet driver crates

| Crate | Path | Trait | Role |
|---|---|---|---|
| `fe-dwc2` | `crates/fe-dwc2` | `fe_usb::host::HostController` | Synopsys DWC2 USB 2.0 host controller (control, bulk, interrupt, split transactions, DMA) |
| `fe-lan7515` | `crates/fe-lan7515` | `fe_hal::net::NetDevice` | Microchip LAN7515/LAN78xx USB Gigabit Ethernet (`0424:7800`, `7801`, `7850`, `7500`) |
