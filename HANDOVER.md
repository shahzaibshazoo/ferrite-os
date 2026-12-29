# Handover, 29 December 2026

Ferrite is an operating system for the Raspberry Pi 4 (BCM2711) and Raspberry Pi 3 Model B+ (BCM2837B0) written from scratch in pure Rust and AArch64 assembly, with its own kernel, shell, utilities, init, network daemon, SSH server, compositor, desktop, remote desktop server, hardware pin and bus stack, local AI inference stack, and 14 graphical applications.

**Current milestone in QEMU:** Ferrite builds all 28 workspace libraries, the kernel (`1,765,376` bytes), and all 30 AArch64 userland and desktop binaries into a `24.99 MB` `system.img` (`24,993,792` bytes, 140 applet links). In QEMU `raspi4b`, it boots to `ferrite login:`, logs in with password authentication, persists files across reboots on ext2, accepts SSH connections (`SSH-2.0-FerriteSSH_1.0`) with command execution and `scp`, captures live 1280x720 framebuffer screenshots, enforces non-root `gpio` supplementary group access on `/dev/gpio` (0 to 27) while blocking GPIO 28 and above, and runs the supervised `aid` service over loopback. In QEMU `raspi3b` with a BCM2837B0 device tree, the same `kernel8.img` boots all 4 cores, passes all 33 kernel selftests, initializes DWC2 USB host (`0x3f980000`, IRQ 105), enumerates a hub with keyboard, tablet, and USB mass storage, and passes FAT32 and ext2 storage read/write checks verified clean by `fsck.vfat` and `e2fsck`.
Nothing has run on a real Raspberry Pi 4 or Raspberry Pi 3 Model B+ yet.

## 1. Try Ferrite in QEMU right now

A 64 bit Linux host with about 5 GB of free disk. Run `./setup.sh` once after cloning.

```sh
git clone https://github.com/shahzaibshazoo/ferrite-os.git
cd ferrite-os
./setup.sh            # Rust, libraries, QEMU 11.2. Prints the apt command if packages are missing
. ./env.sh main
```

Build the kernel and system ramdisk, create a 1 GiB disk image with your user and SSH public key, and boot to the serial login prompt in QEMU:

```sh
cargo xtask build
cargo xtask image -o ferrite.img --user alice --password --ssh-key ~/.ssh/id_ed25519.pub
cargo xtask run --image ferrite.img --headless
```

Wait for `ferrite login:` on the serial console, then sign in with the username and password you chose.
With the emulator running, connect from another terminal on the same machine over loopback port 2222:

```sh
ssh -i ~/.ssh/id_ed25519 -p 2222 alice@127.0.0.1
```

Once signed in, the initial administrator account belongs to both `admin` (27) and `gpio` (45):

```sh
id
gpio status
service status aid
ai status
```

To run the automated five-test QEMU suite (`boot`, `login`, `persist`, `ssh`, `screenshot`) against a test image:

```sh
FERRITE_TEST_USER=testuser FERRITE_TEST_PASSWORD=<password> FERRITE_TEST_SSH_KEY=/path/to/key \
  cargo xtask test --image /path/to/test.img boot login persist ssh screenshot
```

## 2. What is done on main (Tracks 1 to 46)

| Part | State |
|---|---|
| Kernel and board abstraction (Tracks 1 to 3, 40, 45, 46) | Board descriptors for Pi 4 (`BCM2711`, GICv2, PCIe xHCI, GENET) and Pi 3 Model B+ (`BCM2837B0`, BCM2836 local + BCM2835 IRQ controller, DWC2 USB, LAN7515 USB Ethernet), DTB board detection, supplementary groups (`SET_GROUPS = 102` and `SpawnArgs`), bounded user realtime class (`SET_SCHED = 101`), HDMI boot/panic console, ACT LED stages, UDP 6666 board log broadcast, zero strict clippy warnings, all 9 QEMU `raspi4b` kernel test groups pass (33 of 33 selftests) and QEMU `raspi3b` passes 33 of 33 selftests plus DWC2 USB hub, input, and storage tests |
| Libraries (all 28 workspace crates) | `fe-abi`, `fe-ai`, `fe-bcm`, `fe-display`, `fe-dwc2`, `fe-ext2`, `fe-fat`, `fe-font`, `fe-genet`, `fe-gfx`, `fe-hal`, `fe-image`, `fe-lan7515`, `fe-net`, `fe-pcie`, `fe-pins`, `fe-sd`, `fe-ssh`, `fe-term`, `fe-theme`, `fe-tty`, `fe-ui`, `fe-ulib`, `fe-usb`, `fe-users`, `fe-util`, `fe-vfs`, `fe-xhci` |
| Core userland (Tracks 4 to 14, 17) | `accounts`, `sh`, `coreutils`, `sysutils`, `init` (manages `compositor`, `greeter`, `netd`, `sshd`, `remoted`, `aid`, `serial-login`), `netd`, `sshd`, `sftp-server`, `edit` |
| Desktop stack and GUI apps (Tracks 20, 21, 32 to 39) | `compositor`, `uictl`, `desktop`, `open`, `remoted`, `terminal`, `files`, `textedit`, `viewer`, `paint`, `settings`, `monitor`, `clock`, `calculator`, `games`, `help` |
| Pins and buses (Tracks 41, 42) | Kernel drivers (`/dev/gpio` 0 to 27 only, `/dev/i2c1`, `/dev/spi0`, `/dev/pwm0`, `/dev/ttyS1`, `0660 root:gpio`), `fe-pins`, `pinctl` multi-call CLI (`gpio`, `i2c`, `spi`, `pwm`), `pins` 40-pin header desktop app |
| Pure-Rust AI stack (Tracks 43, 44) | `fe-ai` (F32, F16, Q8_0, Q4_0, base ARMv8.0-A NEON matmul, GGUF v2/v3, BPE tokenizer, Llama-family transformer with KV cache, sampling, chat templates, CNN image classifier), `aid` daemon (`127.0.0.1:11434` and `/run/aid.sock`), `ai` CLI, `assistant` desktop app |
| Image and test tooling (Tracks 15, 16) | `xtask` (`build`, `image`, `flash`, `update`, `run`, `test`), Cortex-A72 ELF crypto scanner enforces pure-software crypto and ARMv8.0-A portability across Pi 4 and Pi 3B+ |
| Live QEMU `raspi4b` end-to-end | 5 of 5 pass: `boot` (3.35s), `login` (4.10s), `persist` (9.63s), `ssh` (6.75s, exec + scp sha256), `screenshot` (1.43s, 1280x720 PNG), plus live non-root SSH checks for `gpio status`, `gpio write`/`read` on GPIO 17, GPIO 28 rejection, `service status aid`, and `ai status`/`models` |
| Real Raspberry Pi 4 and Pi 3 Model B+ | **not tested on physical hardware** (requires physical boards and explicit owner approval) |

## 3. Physical hardware verification still needed

* Flash and boot `ferrite.img` on a real Raspberry Pi 4 (only after backing up and checksum-verifying any target USB stick or SD card, see `docs/real-board.md`).
* Verify real BCM2711 cache maintenance, 54 MHz timer, SMP wakeup, PCIe xHCI, GENET Ethernet PHY, EMMC2 SD, HDMI color order, GPIO electrical levels, and real Cortex-A72 GGUF tokens/sec benchmarks.
* For a physical Raspberry Pi 3 Model B+, place `start.elf`, `fixup.dat`, and `bcm2710-rpi-3-b-plus.dtb` alongside `kernel8.img` and `system.img` on the FAT32 boot partition, then verify real DWC2 USB host and Microchip LAN7515 USB Gigabit Ethernet (QEMU `raspi3b` does not emulate LAN7515 silicon, so `fe-lan7515` is verified by host mock-USB unit tests and AArch64 compilation only).

## 4. Tests

`tools/check.sh` runs format, lint, aarch64 builds, host tests, and kernel suites. One part at a time: `format`, `lint`, `builds`, `tests`, `kernel`, or a package name such as `fe-ulib`.
`kernel/tools/test.sh <group>` runs one group of kernel tests.

* The kernel test "sleeping locks exclude across cores" can hit its time limit on a heavily loaded host. See `docs/kernel-open.md`.
* `empty_refinement_scans_stay_cheap` in `fe-image` has a 4 s limit and can fail under heavy host load. It passes alone.
* `process::tests::stopped_children_are_reported_when_asked_for` in `fe-ulib` can time out under restricted host sandbox conditions. All AArch64 checks and the QEMU `library` test pass.

## 5. Rules of the owner

1. Only Rust and AArch64 assembly. No C or C++, also not inside a dependency. `DESIGN.md` has the list of approved crates.
2. It must work on a real Raspberry Pi 4 and Raspberry Pi 3 Model B+, with screens, themes, applications and SSH.
3. It should be the best system for work with pins and with AI models on these boards.
4. This repository is public. No passwords, keys, addresses or personal data in it.
5. Texts are short and plain. No emoji, no em dashes, no semicolons in prose.
6. **Erase no USB stick and no SD card before the files on it are saved and compared.** See `docs/real-board.md`.

## 6. Good to know

* `env.sh <name>` sets the paths. Different names have separate build folders, so several jobs can build at the same time.
* A `local.env` next to it holds the settings of one computer. It is not in the repository.
* The emulator must be QEMU 11.2 or later. Older versions have no Ethernet and no PCIe for this board.
* The only closed parts are `start4.elf` and `fixup4.dat` (and `start.elf`/`fixup.dat` on Pi 3B+), which every Raspberry Pi needs to start.
