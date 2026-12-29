# Handover, 29 December 2026

Ferrite is an operating system for the Raspberry Pi 4 written from scratch in pure Rust and AArch64 assembly, with its own kernel, shell, utilities, init, network daemon, SSH server, compositor, desktop, remote desktop server, and 12 graphical applications.

**Current milestone in QEMU:** Ferrite builds all 24 workspace libraries, the kernel, and all 25 AArch64 userland and desktop binaries into a 22.8 MB `system.img` (136 applet links), boots in QEMU `raspi4b` to `ferrite login:`, logs in with password authentication, persists files across reboots on ext2, accepts SSH connections (`SSH-2.0-FerriteSSH_1.0`) with command execution and `scp`, and captures live 1280x720 framebuffer screenshots.
Nothing has run on a real Raspberry Pi yet.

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

To run the automated five-test QEMU suite (`boot`, `login`, `persist`, `ssh`, `screenshot`) against a test image:

```sh
FERRITE_TEST_USER=testuser FERRITE_TEST_PASSWORD=<password> FERRITE_TEST_SSH_KEY=/path/to/key \
  cargo xtask test --image /path/to/test.img boot login persist ssh screenshot
```

## 2. What is done on main

| Part | State |
|---|---|
| Kernel (Tracks 1 to 3, 40) | Hardened memory, VFS, devices, USB stack, `/dev/fb0`, `/proc/net_mem`, HDMI boot/panic console, ACT LED stages, UDP 6666 board log broadcast, zero clippy warnings, all 10 QEMU kernel test groups pass (31 of 31 kernel selftests) |
| Libraries (all 24 crates, Tracks 18, 19, 22 to 31) | `fe-abi`, `fe-hal`, `fe-bcm`, `fe-display`, `fe-ext2`, `fe-fat`, `fe-font`, `fe-genet`, `fe-gfx`, `fe-image`, `fe-net`, `fe-pcie`, `fe-sd`, `fe-ssh`, `fe-term`, `fe-theme`, `fe-tty`, `fe-ui`, `fe-ulib`, `fe-usb`, `fe-users`, `fe-util`, `fe-vfs`, `fe-xhci` |
| Core userland (Tracks 4 to 14, 17) | `accounts`, `sh`, `coreutils`, `sysutils`, `init`, `netd`, `sshd`, `sftp-server`, `edit` |
| Desktop stack and GUI apps (Tracks 20, 21, 32 to 39) | `compositor`, `uictl`, `desktop`, `open`, `remoted`, `terminal`, `files`, `textedit`, `viewer`, `paint`, `settings`, `monitor`, `clock`, `calculator`, `games`, `help` (with `/usr/share/applications`, `/usr/share/handlers.conf`, `/usr/share/help`) |
| Image and test tooling (Tracks 15, 16) | `xtask` (`build`, `image`, `flash`, `update`, `run`, `test`), Cortex-A72 ELF crypto scanner enforces pure-software crypto |
| Live QEMU `raspi4b` end-to-end | 5 of 5 pass: `boot` (3.78s), `login` (4.95s), `persist` (12.77s), `ssh` (7.49s, exec + scp sha256), `screenshot` (1.47s, 1280x720 PNG) |
| Real Raspberry Pi 4 | **not tested** |

## 3. What is remaining

| Area | State |
|---|---|
| Board abstraction (Track 45) | Next: move Pi 4 hardware addresses into `kernel/src/board/` |
| Pins and buses (Tracks 41, 42) | Contract in `DESIGN.md` and `fe-abi`, kernel drivers (`/dev/gpio` 0 to 27, I2C, SPI, PWM, UART, `gpio` group, user realtime class), `fe-pins`, CLI commands, desktop header app |
| Pure-Rust AI engine and apps (Tracks 43, 44) | `fe-ai` (tensors, NEON Cortex-A72 quantized matmul, GGUF, tokenizer, sampling, chat templates, image classifier), `aid`, `ai`, desktop assistant |
| Raspberry Pi 3 Model B+ (Track 46) | Board file, DWC2 USB host controller, LAN7515 USB Ethernet |

## 4. Tests

`tools/check.sh` runs format, lint, aarch64 builds, host tests, and kernel suites. One part at a time: `format`, `lint`, `builds`, `tests`, `kernel`, or a package name such as `fe-ulib`.
`kernel/tools/test.sh <group>` runs one group of kernel tests.

* The kernel test "sleeping locks exclude across cores" can hit its time limit on a heavily loaded host. See `docs/kernel-open.md`.
* `empty_refinement_scans_stay_cheap` in `fe-image` has a 4 s limit and can fail under heavy host load. It passes alone.

## 5. Rules of the owner

1. Only Rust and AArch64 assembly. No C or C++, also not inside a dependency. `DESIGN.md` has the list of approved crates.
2. It must work on a real Raspberry Pi 4, with screens, themes, applications and SSH.
3. It should be the best system for work with pins and with AI models on this board.
4. This repository is public. No passwords, keys, addresses or personal data in it.
5. Texts are short and plain. No emoji, no em dashes, no semicolons in prose.
6. **Erase no USB stick and no SD card before the files on it are saved and compared.** See `docs/real-board.md`.

## 6. Good to know

* `env.sh <name>` sets the paths. Different names have separate build folders, so several jobs can build at the same time.
* A `local.env` next to it holds the settings of one computer. It is not in the repository.
* The emulator must be QEMU 11.2 or later. Older versions have no Ethernet and no PCIe for this board.
* The only closed parts are `start4.elf` and `fixup4.dat`, which every Raspberry Pi 4 needs to start.
