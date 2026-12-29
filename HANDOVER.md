# Handover, 29 December 2026

Ferrite is an operating system for the Raspberry Pi 4 written from scratch in pure Rust and AArch64 assembly, with its own kernel, shell, utilities, init, network daemon, SSH server, and desktop stack.

**Current milestone in QEMU:** Ferrite builds a bootable Raspberry Pi 4 image, boots in QEMU `raspi4b` to `ferrite login:`, logs in with password authentication, persists files across reboots on ext2, accepts SSH connections (`SSH-2.0-FerriteSSH_1.0`) with command execution and `scp`, and captures headless framebuffer screenshots.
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
| Kernel (Tracks 1, 2) | Core and hardware issues 1 to 15 fixed, 111 `fe-vfs` tests, 42 `fe-bcm` tests, 8 of 8 QEMU kernel suites pass |
| Userland core (Tracks 4 to 11, 13, 14, 17) | `accounts` + `fe-users` (88 tests), `sh` (93 tests), `coreutils` (155 tests), `sysutils` (97 tests), `init` (41 tests), `netd` (47 tests), `sshd` + `sftp-server` (62 tests) |
| Image and test tooling (Tracks 15, 16) | `xtask` (`build`, `image`, `flash`, `update`, `run`, `test`), 71 tests pass, Cortex-A72 ELF crypto scanner enforces pure-software crypto |
| Libraries (23 of 24) | `fe-ulib`, `fe-gfx`, `fe-font`, `fe-ssh`, `fe-vfs`, `fe-bcm`, `fe-genet`, `fe-usb`, `fe-sd`, `fe-pcie`, `fe-xhci`, `fe-ext2`, `fe-fat`, `fe-net`, `fe-tty`, `fe-term`, `fe-image`, `fe-theme`, `fe-display`, `fe-users`, `fe-util`, `fe-abi`, `fe-hal` |
| Live QEMU `raspi4b` end-to-end | 5 of 5 pass: `boot` (4.24s), `login` (5.36s), `persist` (13.17s), `ssh` (7.48s, exec + scp sha256), `screenshot` (1.49s, 1280x720 PNG) |
| Real Raspberry Pi 4 | **not tested** |

## 3. What is in review or remaining

| Area | State |
|---|---|
| Kernel USB stack (Track 3) | Authored and pushed on `t03-kernel-usb`, awaiting review and merge |
| UI toolkit `fe-ui` (Tracks 18, 19) | Authored and pushed on `t18-fe-ui-core` and `t19-fe-ui-widgets`, awaiting review and merge |
| Desktop stack (Tracks 20, 32, 21) | `compositor`, `desktop`, and pure-Rust VNC/RFB `remoted` |
| Terminal editor and GUI apps (Tracks 12, 33 to 39) | `edit`, `terminal`, `files`, `textedit`, `viewer`, `paint`, `settings`, `monitor`, `clock`, `calculator`, `games`, `help` |
| Kernel newer half and crate reviews (Tracks 40, 22 to 31) | Code review of remaining 10 crates and newer kernel files |
| Pins, buses, AI engine, board abstraction, Pi 3B+ (Tracks 41 to 46) | After desktop and contract signoff, see `docs/pins-and-ai.md` |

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
