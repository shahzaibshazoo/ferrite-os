# xtask, image builder, emulator runner and tests

* State: **interface and CLI dispatcher complete, command implementations pending (Tracks 15 and 16)**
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
| `user` | Yes | None | Primary administrator username matching `[a-z][a-z0-9_-]{0,31}` and not `root` |
| `password_hash` | One of `password_hash`, `password` or `ssh_key` | None | Argon2id PHC string `$argon2id$v=19$m=<mem>,t=<passes>,p=<lanes>$<salt>$<hash>` within `fe-users` bounds (`p` in `1..=4`, `m` in `8*p..=65536`, `t` in `1..=8`, unpadded base64 salt 8..=64 B and hash 16..=64 B) |
| `password` | Never written by `xtask` | None | Accepted only when `init` parses hand-authored files (8 chars to 512 bytes, no control chars, mutually exclusive with `password_hash`). `xtask` rejects writing plaintext passwords |
| `ssh_key` | One of `password_hash`, `password` or `ssh_key` | None | Single-line OpenSSH public key (`ssh-ed25519`, `ssh-rsa`, `ecdsa-sha2-nistp*`, `sk-*`, max 4096 bytes) installed to `/home/<user>/.ssh/authorized_keys` (dir `0700`, file `0600`) |
| `hostname` | No | `ferrite` | RFC 1123 label, 1 to 63 ASCII letters, digits or hyphens, cannot start or end with `-`, written to `/etc/ferrite.conf` |
| `timezone` | No | `UTC` | Valid IANA zone accepted by `fe_util::tz::TimeZone::find`, written to `/etc/ferrite.conf` |
| `keyboard` | No | `us` | Layout matching `[a-z][a-z0-9_-]{0,31}`, written to `/etc/ferrite.conf` |
| `theme` | No | `core-light` | One of `core-light`, `core-dark`, `basalt`, `paper`, `moss`, `high-contrast` (normalized to lowercase hyphenated id), written to `/home/<user>/.config/appearance.conf` |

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

* Track 15 (`build.rs`, `image.rs`, `flash.rs`, `update.rs`, `assets/`):
  * `build`: compile kernel and user programs in release mode, convert kernel ELF to `kernel8.img` with a small pure-Rust ELF reader, strip and validate user ELFs (entry point, no W^X segments, no Cortex-A72 crypto extension encodings), collect applet lists via `--list` (adding `--list` to `accounts`), and pack `system.img` with `fe-vfs::romfs::build`
  * `image`: create sparse MBR `ferrite.img` via `fe-fat` and `fe-ext2`, populate firmware, `config.txt`, `kernel8.img`, `system.img` and optional `/boot/setup.conf` (prompting without echo and hashing with argon2id when `--password` is needed), and verify with `fsck.vfat -n`, `e2fsck -fn`, `sfdisk -l` and `mdir`
  * `flash`: inspect removable USB/MMC device model, serial, size and partitions, reject root/build disks and disks above 256 GB, require typing the serial number, write and verify by reading back, support `--dry-run`
  * `update`: upload `kernel8.img` and `system.img` over SFTP to `/tmp`, verify checksums, move into `/boot` via `sudo` keeping `.prev` backups, and reboot
* Track 16 (`run.rs`, `test.rs`):
  * `run`: launch `$FERRITE_QEMU` (`-M raspi4b`) with serial stdio, `-nic user,hostfwd=tcp:127.0.0.1:PORT-:22`, SD or xHCI USB devices (see `docs/kernel-open.md` section 3), headless mode, QMP `screendump`, QMP `input-send-event` and timeout handling
  * `test`: run named headless end to end tests (serial login prompt, SSH login with generated key, command execution, scp checksum check, reboot persistence and screenshots) with per-test timeouts and a concise summary
