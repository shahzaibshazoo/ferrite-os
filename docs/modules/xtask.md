# xtask, image builder, emulator runner and tests

* State: **Track 15 (build, image, flash, update, defaults) implemented, Track 15 (build, image, flash, update) and Track 16 (run, test) implemented**
* Paths: `xtask`, `assets`
* Builds on: [fat](fat.md), [ext2](ext2.md), [vfs](vfs.md), [users](users.md)

## Module split and ownership

Shared files owned by `iface-xtask` (read-only for Tracks 15 and 16):

* `xtask/src/lib.rs`: top-level `Subcommand` table, help text and CLI dispatcher
* `xtask/src/main.rs`: binary entry point delegating to `xtask::cli_main`
* `xtask/src/config.rs`: `XtaskError`, `DisplayResolution`, `SetupConf`, `ImageConfig`, size and field validators
* `xtask/src/paths.rs`: host, `/boot`, partition and romfs path constants and `WorkspacePaths`

Zero-overlap command modules:

* Track 15 (image, build and deployment): `xtask/src/build.rs`, `xtask/src/image.rs`, `xtask/src/flash.rs`, `xtask/src/update.rs`, `assets/`
* Track 16 (emulator and end to end tests): `xtask/src/run.rs`, `xtask/src/test.rs`

Each command module exposes `command()`, `parse_args()`, `execute()` and `run()`. Exit codes match `DESIGN.md` section 6: `0` for success or `--help` and `--version`, `1` for runtime, validation or unimplemented stub failures, and `2` for wrong CLI usage.

## Command table

| Command | Owner | Summary |
|---|---|---|
| `cargo xtask build` | Track 15 | Compile `kernel8.img`, user ELFs (validated for W^X and no Cortex-A72 crypto ops) and romfs `system.img` |
| `cargo xtask image` | Track 15 | Build sparse MBR `ferrite.img` with 256 MiB FAT32 `BOOT` and ext2 `ferrite-data`, plus optional `/boot/setup.conf` |
| `cargo xtask run` | Track 16 | Start `$FERRITE_QEMU` (`-M raspi4b`) with serial, user-net SSH forward, SD or USB disk and QMP control |
| `cargo xtask test` | Track 16 | Boot headless in QEMU and run named end to end boot, SSH, scp, persistence and screenshot tests |
| `cargo xtask flash DEVICE` | Track 15 | Safely write `ferrite.img` to a removable USB or MMC disk under 256 GB with serial confirmation and read-back |
| `cargo xtask update USER@HOST` | Track 15 | Upload `kernel8.img` and `system.img` over SFTP to `/tmp`, verify checksums, install to `/boot` via `sudo`, keep `.prev` backups and reboot |

## Exact image and romfs path contract

Host build outputs under `$CARGO_TARGET_DIR` (or `<repo>/target` when unset):

* `$CARGO_TARGET_DIR/kernel8.img`: flat kernel binary converted from `$CARGO_TARGET_DIR/aarch64-unknown-none-softfloat/release/kernel`
* `$CARGO_TARGET_DIR/system.img`: read-only romfs initial ramdisk packed with `fe-vfs::romfs::build`
* `$CARGO_TARGET_DIR/ferrite.img`: default MBR disk image (default size 1 GiB, minimum 320 MiB, sparse by default)
* `$CARGO_TARGET_DIR/tmp`: temporary working directory for staging, keys, logs and screenshots

MBR disk layout (`ferrite.img`, sector size 512 bytes, partition alignment `fe_fat::ALIGNMENT`):

* Partition 1: MBR type `0x0C` (FAT32 LBA), bootable, label `BOOT`, default size 256 MiB (minimum 64 MiB), mounted at `/boot`
* Partition 2: MBR type `0x83` (Linux), ext2, label `ferrite-data`, remaining space (minimum 64 MiB), mounted at `/data`

Files on the FAT32 boot partition (`/boot`):

* `/boot/start4.elf`, `/boot/fixup4.dat`, `/boot/bcm2711-rpi-4-b.dtb`, `/boot/LICENCE.broadcom` (copied from `third_party/firmware`)
* `/boot/config.txt` (includes `arm_64bit=1`, `kernel=kernel8.img`, `kernel_address=0x200000`, `initramfs system.img 0x02000000`, `enable_uart=1`, forced HDMI at `1280x720` or `1920x1080`, overscan off)
* `/boot/kernel8.img` and rollback backup `/boot/kernel8.img.prev`
* `/boot/system.img` and rollback backup `/boot/system.img.prev`
* `/boot/setup.conf` (optional first-boot provisioning file) and `/boot/setup.conf.done` (redacted post-boot record written by `init`)

Romfs layout inside `system.img` (mounted read-only with `allow_suid` at `/`):

* Empty mount-point directories: `/dev`, `/proc`, `/tmp`, `/run`, `/data`, `/etc`, `/home`, `/var`, `/boot`
* `/bin`: stripped AArch64 executables (mode `0755`), `/bin/accounts` owned by `0:0` with mode `04755` (set-user-id root), applet symlinks for `accounts`, `coreutils` and `sysutils`
* `/usr/share/fonts/plex/<original filename>`: all IBM Plex TTF files and `LICENSE.txt` from `third_party/fonts/plex`
* `/usr/share/doc`: project documentation and help pages
* `/usr/share/defaults/etc`: default `/etc` files (`ferrite.conf`, `profile`, `motd`, `hosts`) copied from `assets/defaults/etc`
* `/usr/share/defaults/etc/services`: default service definitions (`*.conf`) copied from `user/init/share/services`
* `/usr/share/defaults/home`: default home skeleton copied from `assets/defaults/home` (read by `fe-users`)
* `/usr/share/defaults/version`: single-line defaults version stamp tracked by `init` across upgrades
* `/usr/share/<program>`: any additional `user/<program>/share` directories (other than `user/init/share/services`)

## Exact `/boot/setup.conf` contract shared with `init`

Format: plain UTF-8 `key = value` lines with `#` comments parsed by `fe-util::config::Config`. Sections (`[...]`), unknown keys and duplicate keys are rejected.

| Key | Required | Default | Validation and semantics |
|---|---|---|---|
| `user` | Yes | None | Primary administrator username matching `[a-z][a-z0-9_-]{0,31}` and not a reserved system user or group name created by `fe_users::Database::init` (`root`, `admin`, `video`) |
| `password_hash` | One of `password_hash`, `password` or `ssh_key` | None | Argon2id PHC string `$argon2id$v=19$m=<mem>,t=<passes>,p=<lanes>$<salt>$<hash>` within `fe-users` bounds (`p` in `1..=4`, `m` in `8*p..=65536`, `t` in `1..=8`, unpadded base64 salt 8..=64 B and hash 16..=64 B) |
| `password` | Never written by `xtask` | None | Accepted only when `init` parses hand-authored files (8 chars to 512 bytes, no control chars, mutually exclusive with `password_hash`). `xtask` rejects writing plaintext passwords |
| `ssh_key` | One of `password_hash`, `password` or `ssh_key` | None | Single-line OpenSSH public key accepted by `fe-ssh` (`ssh-ed25519` with 32-byte key, `ecdsa-sha2-nistp256` with `nistp256` curve and 65-byte uncompressed `0x04` point, or `ssh-rsa` with odd exponent >= 3 and 2048 to 8192 bit modulus, max 4096 bytes) installed to `/home/<user>/.ssh/authorized_keys` (dir `0700`, file `0600`) |
| `hostname` | No | `ferrite` | RFC 1123 label, 1 to 63 ASCII letters, digits or hyphens, cannot start or end with `-`, written to `/etc/ferrite.conf` |
| `timezone` | No | `UTC` | Valid IANA zone accepted by `fe_util::tz::TimeZone::find`, written to `/etc/ferrite.conf` |
| `keyboard` | No | `us` | Layout matching `[a-z][a-z0-9_-]{0,31}`, written to `/etc/ferrite.conf` |
| `theme` | No | `core-light` | One of `core-light`, `core-dark`, `basalt`, `paper`, `moss`, `high-contrast` (normalized to lowercase hyphenated id), written to `/home/<user>/.config/appearance.conf` |

`ImageConfig` and `xtask image` password prompting contract:

* Whenever `--user` is supplied without `--password-hash`, `image::parse_args` sets `ImageConfig::prompt_password = true`, even when `--ssh-key` is also provided. That ensures the initial administrator account gets a password and `sudo` works on the board.
* To write a key-only `/boot/setup.conf` without prompting for a password, pass `--no-password` together with `--ssh-key` (`ImageConfig::prompt_password = false`). In that mode `sudo` cannot authenticate until a password is set.
* `--no-password` requires `--ssh-key` and is rejected when combined with `--password` or `--password-hash`.
* Reserved usernames created by `fe_users::Database::init` (`root`, `admin`, `video`) are rejected by `valid_username` and `SetupConf::validate`.

First-boot lifecycle in `user/init`:

1. Mount `/data` (ext2 label `ferrite-data`, or tmpfs fallback) and `/boot` (FAT32).
2. If `/boot/setup.conf` exists, parse and validate it, run `fe_users::Database::init`, create `user` in the `admin` group with `password_hash` (or hash `password` via `fe-users`) and optional `ssh_key`, write `hostname`, `timezone` and `keyboard` into `/etc/ferrite.conf`, and write `theme` into `/home/<user>/.config/appearance.conf`.
3. Write the redacted non-secret record (omitting `password_hash` and `password`) to `/boot/setup.conf.done`, sync `/boot`, and remove `/boot/setup.conf`.

## Proposed `DESIGN.md` addition

Do not edit `DESIGN.md` from a feature track. Lead may add the following paragraph to `DESIGN.md` section 3:

```markdown
Host build outputs live in `$CARGO_TARGET_DIR`: `kernel8.img`, `system.img`, and the default MBR disk image `ferrite.img` (partition 1: 256 MiB FAT32 LBA labelled `BOOT` mounted at `/boot`, partition 2: ext2 labelled `ferrite-data` mounted at `/data`). Inside `system.img`, defaults live at `/usr/share/defaults/etc` (with service definitions in `/usr/share/defaults/etc/services`), `/usr/share/defaults/home` (user home skeleton), and `/usr/share/defaults/version`. For unattended first boot, `xtask image` writes `/boot/setup.conf` as top-level `key = value` pairs with `user`, at least one of `password_hash` (argon2id PHC, never plaintext `password`) or `ssh_key`, and optional `hostname` (`ferrite`), `timezone` (`UTC`), `keyboard` (`us`), and `theme` (`core-light`). On first boot `init` applies `/boot/setup.conf`, strips `password_hash` and `password`, writes the non-secret fields to `/boot/setup.conf.done`, and removes `/boot/setup.conf`.
```

## Remaining implementation tasks

* Track 15 (`build.rs`, `image.rs`, `flash.rs`, `update.rs`, `assets/`): **implemented**
  * `assets/defaults`: populated default `/etc` (`ferrite.conf`, `profile`, `motd`, `hosts`) and `/home` (`.profile`, `.shrc`, `.config/appearance.conf`) templates packed into `/usr/share/defaults`
  * `build`: compiles kernel (`aarch64-unknown-none-softfloat`, release) and non-placeholder `user/*` crates excluding `ktest` (`aarch64-unknown-none`, release), converts kernel ELF to flat `kernel8.img` via a pure-Rust ELF64 reader, validates entry point and W^X, scans executable segments for AArch64 Cryptographic Extension encodings (AES, 64-bit PMULL, SHA1/SHA256/SHA512/SHA3, SM3/SM4), strips user ELFs, queries applet lists via `--list` (with 11-applet fallback for `accounts` until Track 4 adds `--list`), sets `/bin/accounts` uid 0 mode `04755`, and packs `system.img` with `fe-vfs::romfs::build`
  * `image`: creates sparse MBR disk images using `fe-fat` (256 MiB FAT32 `BOOT`) and `fe-ext2` (`ferrite-data`) with no external `mkfs`, writes commented `config.txt` matching `docs/real-board.md` and optional `/boot/setup.conf`, validates `--ssh-key` and required boot files before prompting without echo on `/dev/tty`, scrubs plaintext password buffers on drop, and hashes via `fe-users` (using host `accounts` when available or an atomically staged host helper using `fe_users::Zeroizing` linked to `libfe_users.rlib`), verified in `xtask/tests/image_build.rs` with `sfdisk -l`, `fsck.vfat -n`, `e2fsck -fn`, and `mdir`
  * `flash`: canonicalizes the target directly under `/dev` and verifies `rdev` against `/sys/block/<name>/dev`, allows only whole USB or MMC disks up to 256 GB (rejecting `mmcblk*boot*`, `mmcblk*rpmb`, non-empty `slaves`, active `/proc/swaps`, holders, and serial-less USB sticks without climbing to root hubs), canonicalizes mount sources, confirms by typing the serial number, opens with `O_EXCL` and re-verifies identity/mounts/swaps before writing byte 0, verifies byte-for-byte read-back, and supports `--dry-run`
  * `update`: computes local SHA-256 digests, creates a private remote `mktemp -d /tmp/ferrite-update.XXXXXX` staging directory, validates local SFTP paths, uploads `kernel8.img` and `system.img` over `sftp`, verifies remote SHA-256 digests both before and inside interactive `sudo` (with inherited terminal stdio), keeps `.prev` backups, stages `.new` files with `sync` and atomic `mv` into `/boot`, cleans up the staging directory, and runs `sudo reboot` only after install exits 0 unless `--no-reboot` is passed
  * Integration notes for lead / Track 4: once `accounts` fixes its borrow error and adds `--list`, `build` automatically switches from the 11-name fallback to `accounts --list`, and `image` can optionally depend on `fe-users` directly in `xtask/Cargo.toml` for in-process Argon2id hashing
* Track 16 (`run.rs`, `test.rs`):
  * `run`: launch `$FERRITE_QEMU` (`-M raspi4b`) with serial stdio, `-nic user,hostfwd=tcp:127.0.0.1:PORT-:22`, SD or xHCI USB devices (see `docs/kernel-open.md` section 3), headless mode, QMP `screendump`, QMP `input-send-event` and timeout handling
  * `test`: run named headless end to end tests (serial login prompt, SSH login with generated key, command execution, scp checksum check, reboot persistence and screenshots) with per-test timeouts and a concise summary
* Track 15 (`build.rs`, `image.rs`, `flash.rs`, `update.rs`, `assets/`):
  * `build`: compile kernel and user programs in release mode, convert kernel ELF to `kernel8.img` with a small pure-Rust ELF reader, strip and validate user ELFs (entry point, no W^X segments, no Cortex-A72 crypto extension encodings), collect applet lists via `--list` (adding `--list` to `accounts`), and pack `system.img` with `fe-vfs::romfs::build`
  * `image`: create sparse MBR `ferrite.img` via `fe-fat` and `fe-ext2`, populate firmware, `config.txt`, `kernel8.img`, `system.img` and optional `/boot/setup.conf` (prompting without echo and hashing with argon2id whenever `ImageConfig::prompt_password` is true (default with `--user` unless `--password-hash` or `--ssh-key --no-password` is given)), and verify with `fsck.vfat -n`, `e2fsck -fn`, `sfdisk -l` and `mdir`
  * `flash`: inspect removable USB/MMC device model, serial, size and partitions, reject root/build disks and disks above 256 GB, require typing the serial number, write and verify by reading back, support `--dry-run`
  * `update`: upload `kernel8.img` and `system.img` over SFTP to `/tmp`, verify checksums, move into `/boot` via `sudo` keeping `.prev` backups, and reboot
* Track 16 (`run.rs`, `test.rs`, `tests/run_test.rs`): **implemented**:
  * `run`: resolves `$FERRITE_QEMU` / `$FERRITE_BUILD/bin/qemu-pi4`, builds `-M raspi4b` arguments with strictly loopback `-nic user,hostfwd=tcp:127.0.0.1:PORT-:22`, SD drive or exact `docs/kernel-open.md` section 3 xHCI USB devices (`--usb`), `--headless`, `--qmp`, `--timeout` hard watchdog reporting configured timeout seconds, clean shutdown after `--headless --screenshot` even with `--timeout`, QMP `screendump` (pure-Rust P6 PPM to PNG conversion when writing `.png` because the bundled QEMU binary has no libpng), QMP `input-send-event` (`--keys`, `--click X,Y`), and reusable `QemuSession` / `QmpClient` helpers with early-exit detection during QMP connect.
  * `test`: implements named tests (`boot`, `login`, `persist`, `ssh`, `screenshot`), `--list`, per-test `--timeout`, `--keep-artifacts`, pass/fail/skip summary table, temporary disk copies for all tests so the original image is never mutated, rejection of missing explicit `--image` paths, validation of test usernames and persistence marker tokens with `--` option terminators in `ssh`/`scp`, concurrent bounded stdout/stderr draining for timed child commands, panic checks during screenshot settle waits, prompt-based serial login waits with strict `pwd` and `uid=` checks, pure-Rust SHA-256 `scp` checksum verification, temporary FAT32 `/boot/setup.conf` SSH key provisioning on unconfigured disk copies with explicit config error when `FERRITE_TEST_SSH_KEY` is required on pre-configured images, and explicit failure when `sshd` or credentials are absent.
  * Remaining after Track 15 (`build`/`image`) and `init`/`sshd` merge: run live `cargo xtask test boot`, `login`, `persist`, `screenshot`, and `ssh` against built `kernel8.img`, `system.img`, and `ferrite.img`.

## Task

The only build tool of the project, run on the laptop as "cargo xtask COMMAND". Plain Rust, no shell scripts, no other languages.
- build: compiles the kernel (target aarch64-unknown-none-softfloat) and all programs in user/* including extra binaries, but without the test program ktest and the placeholders that are not written yet (target aarch64-unknown-none) in release mode with as few cargo invocations as possible, turns the kernel ELF into the flat kernel8.img (own small ELF reader), strips the programs, checks each ELF (entry point, segments, no writable and executable segment) and fails when a program contains AES, SHA or other instructions the Cortex-A72 of the Pi 4 lacks (scan the instruction words of executable segments for the AArch64 cryptographic extension encodings, or use llvm-objdump from the Rust toolchain).
- Root file system: /bin with programs and their links. On the laptop "coreutils --list" and "sysutils --list" print the names, one per line. accounts has no such option yet, add it. /bin/accounts belongs to root and has the set-user-id bit. sudo, su, passwd and the others are links to it, so the bit cannot be set for each name. Fonts from third_party/fonts with licences, every user/*/share directory, defaults (etc/ferrite.conf, profile, motd, hosts and so on, write them under assets/defaults), /usr/share/doc. Proposal for the places, init and xtask have to agree: assets/defaults/etc and the services from user/init/share/services go to /usr/share/defaults/etc (services in etc/services), assets/defaults/home goes to /usr/share/defaults/home, where fe-users looks for it. Packed with the romfs writer of fe-vfs into system.img.
- image: a disk image for a USB stick or SD card with an MBR, a FAT32 boot partition of 256 MiB (firmware from third_party/firmware, config.txt with comments, kernel8.img, system.img, device tree) and an ext2 partition "ferrite-data" with the rest, created with fe-fat and fe-ext2, sparse where possible, default size 1 GiB. Options --user, --password (asked on the terminal without echo when missing), --ssh-key FILE, --hostname, --timezone, --theme write /boot/setup.conf with the argon2 hash, never the password. config.txt: the lines in docs/real-board.md, which are needed exactly like that (kernel_address=0x200000, initramfs system.img 0x02000000). The kernel connects the serial port to the header pins itself, no overlay is needed. HDMI forced on so that the desktop runs without a monitor, 1280 x 720 or 1920 x 1080 choice, overscan off. Check each option against the official Raspberry Pi documentation with a web search if you can.
- run: starts $FERRITE_BUILD/bin/qemu-pi4 with -M raspi4b, -kernel, -dtb, -initrd, -append, the serial port on the terminal, "-nic user,hostfwd=tcp:127.0.0.1:PORT-:22", and the disk image as SD card with "-drive if=sd,format=raw,file=FILE". When the kernel has USB, add the controller, keyboard, tablet and stick with the options in docs/kernel-open.md, section 3. --headless, --screenshot FILE after a delay through QMP screendump, --keys and --click through QMP input-send-event, --timeout.
- test: boots the image headless and checks the serial log for start-up markers, logs in over SSH with a generated test key, runs commands, copies files with scp and compares checksums, reboots and checks that the files are still there, takes screenshots. A table of named tests, run by name or all, with a time limit each and a clear summary. This module is finished when the start to a login prompt on the serial port passes from end to end. The tests over SSH follow with sshd.
- flash DEVICE: writes the image to a stick. Only whole USB or MMC disks, shows model, serial, size and current partitions, refuses the disk that holds the root file system or the build directory and anything larger than 256 GB, asks to type the serial number, verifies by reading back. --dry-run. Never run it on a real device yourself.
- update USER@HOST: copies kernel8.img and system.img over SFTP to /tmp of a running system, checks the hash, moves them to /boot with sudo (/boot belongs to root, and root cannot log in over SSH), keeps the previous version for a fallback, reboots.
Everything prints what it does in short lines. Tests with image files only: check with fsck.vfat -n, e2fsck -fn, sfdisk -l and mdir that the image is valid.
