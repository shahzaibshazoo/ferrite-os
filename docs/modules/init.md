# init and netd, first process and background services

* State on 29 December 2026: **`user/init` implemented and tested on host and AArch64 target, `user/netd` not started**
* Paths: `user/init`, `user/netd`
* Builds on: [users](users.md)

## Implemented in `user/init`

### Boot mounts and storage (`user/init/src/mount.rs`)

- Probes `/dev/sd*` and `/dev/usb*` for an ext2 partition whose superblock (offset 1024, magic `0xEF53` at +56, volume label at +120..136) carries the label `ferrite-data`, waiting up to 20 seconds for USB storage to appear.
- Mounts the data partition on `/data` or falls back to `tmpfs` with a console warning and creates `/run/no-persistent-storage`.
- Creates `/data/etc`, `/data/etc/services`, `/data/home`, `/data/var`, `/data/var/log`, and `/data/var/lib`.
- Copies missing default files from `/usr/share/defaults/etc` into `/data/etc` without overwriting files modified by the user, recording `/usr/share/defaults/version` in `/data/var/lib/defaults-version` for upgrade tracking.
- Bind-mounts `/data/etc` to `/etc`, `/data/home` to `/home`, and `/data/var` to `/var`.
- Locates the FAT32 boot partition labelled `BOOT` and mounts it on `/boot`.
- Never remounts kernel-provided `/dev`, `/proc`, `/tmp`, or `/run`.

### First-boot provisioning, system settings, and clock (`user/init/src/setup.rs`)

- Restores the wall clock from `/var/lib/clock` when the kernel clock is behind and saves it back during clean shutdown.
- Initializes `/etc/passwd`, `/etc/group`, and `/etc/shadow` via `fe_users::Database::init`.
- Applies `/boot/setup.conf` according to the `DESIGN.md` contract: top-level `key = value` pairs with no sections, no unknown keys, and no duplicate keys, required `user` (`[a-z][a-z0-9_-]{0,31}`, not `root`), at least one of `password_hash` (argon2id PHC within `fe-users` limits), `password` (8 characters to 512 bytes, mutually exclusive with `password_hash`), or `ssh_key` (single-line OpenSSH public key up to 4096 bytes), and optional `hostname` (`ferrite`), `timezone` (`UTC`), `keyboard` (`us`), and `theme` (`core-light`, one of `core-light`, `core-dark`, `basalt`, `paper`, `moss`, `high-contrast`).
- Creates the administrator account, installs `password_hash` or hashed `password` in `/etc/shadow` (mode `0600`), installs `ssh_key` into `~/.ssh/authorized_keys` (modes `0700` and `0600`), writes `~/.config/appearance.conf`, and updates `/etc/ferrite.conf`.
- Strips `password_hash` and `password`, writes the non-secret fields to `/boot/setup.conf.done`, syncs storage, and removes `/boot/setup.conf`.
- Applies `hostname`, `timezone` (`TZ`), and `keyboard` (`FERRITE_KEYBOARD`) from `/etc/ferrite.conf`.

### Service supervisor and default services (`user/init/src/service.rs`, `user/init/src/log.rs`)

- Reads `/etc/services/*.conf` supporting `exec`, `user`, `restart` (`always`, `on-failure`, `never`), `after`, `enabled`, `tty`, `environment`, and optional `nice` (`-10..=10`).
- Starts enabled services in dependency order with parallel startup per wave and cyclic dependency protection. Missing or failing `compositor` never blocks the remaining services.
- Supervises crashes with growing backoff (`1s`, `2s`, `4s`, `8s`, `16s`, `30s`) up to 5 rapid crashes within 60 seconds before marking a service `failed`, resetting the counter after 60 seconds of healthy uptime.
- Captures stdout and stderr of non-tty services through non-blocking pipes into `/var/log/NAME.log` with rotation at 256 KiB to `/var/log/NAME.log.1`.
- Default service definitions live in `user/init/share/services/`: `compositor.conf`, `greeter.conf`, `netd.conf`, `sshd.conf`, `remoted.conf`, and `serial-login.conf`.

### Control socket and clean shutdown (`user/init/src/control.rs`, `user/init/src/boot.rs`)

- Listens on the local socket `init` using the exact line-oriented text protocol expected by `user/sysutils/src/system/control.rs`: `list`, `status NAME`, `start NAME`, `stop NAME`, `restart NAME`, `enable NAME`, `disable NAME`, `log NAME`, `poweroff`, `reboot`, and `halt`, terminated by `ok` or `error REASON`.
- Allows `list`, `status`, and `log` for all users and restricts mutating and power commands to `uid == 0` or members of the `admin` group via `fe_users::Database::is_admin`.
- Reaps all adopted orphan processes, handles `SIGTERM`, `SIGINT`, `SIGUSR1`, `SIGUSR2`, `SIGCHLD`, and `SIGPIPE`, never panics, and never exits as pid 1.
- Offers an emergency root shell (`/bin/sh`) on `/dev/console` only when no non-root user account exists or boot failed with no running services on tmpfs fallback.
- On shutdown, sends `SIGTERM` to all services, escalates to `SIGKILL` after 5 seconds, saves `/var/lib/clock`, calls `sync`, unmounts `/boot`, `/var`, `/home`, `/etc`, and `/data` in reverse order, syncs again, and invokes `sys::power`.

## Remaining work

- `user/netd`: SNTP client (several servers from `/etc/ferrite.conf`, sanity checks, step when off by more than one second and gentle adjustment afterwards, fast initial retry then hourly) and multicast DNS responder (`HOSTNAME.local`, `_ssh._tcp`, `_rfb._tcp`, conflict numbering, address change tracking, untrusted packet handling).
- End-to-end boot and shutdown verification inside QEMU `raspi4b` and on Raspberry Pi 4 hardware once full disk image assembly packages `/bin/init` and `/usr/share/defaults/etc/services`.
