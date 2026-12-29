# netd, the network daemon

* State on 29 December 2026: **implemented and tested on host and aarch64**
* Paths: `user/netd`
* Builds on: [ulib](ulib.md), [util](util.md), [net](net.md)

## Task

Background network daemon for Ferrite OS. It handles network interface discovery and link monitoring, static IPv4 and DHCPv4 configuration, atomic `/etc/resolv.conf` maintenance, SNTPv4 clock synchronisation, RFC 6762 and RFC 6763 multicast DNS and DNS-SD responses, and a local control socket.

## Architecture

The crate is `#![no_std]` and `#![forbid(unsafe_code)]`, using only `fe-ulib` and `fe-util`. It splits pure protocol logic from kernel syscalls behind a `NetSystem` trait so every state machine can be tested deterministically on the host while running directly against `fe-ulib` on `aarch64-unknown-none`.

* `src/config.rs`: parses and validates `/etc/ferrite.conf` via `fe_util::conf` with bounded clamps and hostname sanitisation.
* `src/sys_if.rs`: system abstraction (`NetSystem`), production `RealSystem` backed by `fe-ulib`, admin credential lookup via `/etc/passwd` and `/etc/group`, and deterministic `MockSystem` for tests.
* `src/iface.rs`: interface discovery, link and address change detection, static and kernel-auto configuration via `fe_ulib::net::configure`, and atomic `/etc/resolv.conf` updates via `fe_ulib::fs::write_atomic`.
* `src/dhcp.rs`: RFC 2131 DHCPv4 wire codec and lease state machine (`LinkDown`, `Init`, `Selecting`, `Requesting`, `Bound`, `Renewing`, `Rebinding`) with exponential backoff, jitter, T1 renewal, T2 rebind, NAK handling, and graceful `DHCPRELEASE`.
* `src/sntp.rs`: RFC 4330 and RFC 5905 SNTPv4 client querying multiple configured servers, rejecting spoofed nonces, Kiss-o'-Death packets, unsynchronised peers, and excessive root distance, selecting the lowest-delay sample, stepping large offsets, gently stepping small drift within a bounded rate, and persisting `/var/lib/clock`.
* `src/mdns.rs`: RFC 6762 and RFC 6763 multicast DNS and DNS-SD responder for `HOSTNAME.local` (`A` and negative `NSEC` for `AAAA`), `_ssh._tcp.local`, and `_rfb._tcp.local`. Supports probing, simultaneous probe tie-breaking, conflict renaming (`-2`, `-3`), known-answer suppression, legacy unicast replies (section 6.7) for `fe_ulib::net::lookup_host`, address and hostname change tracking, live detection of `sshd` and `remoted`, and goodbye packets (`TTL = 0`) on shutdown.
* `src/control.rs`: non-blocking local IPC control server on socket `netd` with bounded client count, bounded per-client read and write buffers, idle eviction, strict command validation, and credential checks (read commands for all local users, mutating commands restricted to root and members of group `admin`).
* `src/daemon.rs`: `poll`-driven event loop scheduling interface polling, DHCP timers, SNTP rounds, mDNS timers, control socket I/O, and clean signal handling (`SIGTERM`, `SIGINT`, `SIGHUP`) with zero busy-spinning.
* `src/main.rs`: CLI entry point supporting `-c`/`--config`, `-s`/`--socket`, `-r`/`--resolv`, `--check`, `--once`, and `-v`/`--verbose`.

## Configuration (`/etc/ferrite.conf`)

Missing `/etc/ferrite.conf` falls back to built-in defaults (kernel automatic DHCP with link-local fallback, SNTP pool servers `0.pool.ntp.org`, `1.pool.ntp.org`, `2.pool.ntp.org`, mDNS enabled on port 5353, control socket `netd`).

Top-level keys:

* `hostname`: optional host name override (1 to 63 ASCII hostname characters).

Section `[network]`:

* `mode`: `auto` (default, kernel DHCP with link-local fallback), `dhcp` (alias for `auto`), `dhcp-userspace` (userspace RFC 2131 client in `netd`), or `static`.
* `dhcp`: boolean fallback (`true` or `false`) when `mode` is omitted.
* `interface`: managed interface name (default `eth0`).
* `address`: static IPv4 address in CIDR form (for example `192.0.2.50/24`) or bare IPv4 paired with `netmask`.
* `netmask`: optional dotted IPv4 mask when `address` omits `/prefix`.
* `gateway`: optional default IPv4 gateway for static mode.
* `dns`: comma-separated or whitespace-separated list of up to 3 IPv4 nameservers (overrides DHCP DNS when set).
* `resolv_conf`: target resolver file path (default `/etc/resolv.conf`).
* `poll_interval_secs`: interface and service poll period in seconds (clamped to 1..=60, default 2).

Section `[ntp]`:

* `enabled`: boolean (default `true`).
* `servers`: list of up to 8 NTP server hostnames or IPv4 addresses.
* `port`: UDP port (default `123`).
* `initial_retry_secs`: retry interval before first sync (clamped to 5..=300, default `15`).
* `poll_interval_secs`: steady-state sync interval (clamped to 60..=86400, default `3600`).
* `step_threshold_ms`: offset above which the clock is stepped directly (clamped to 100..=60000, default `1000`).
* `max_slew_step_ms`: maximum gentle step per 2-second slew tick (clamped to 1..=500, default `50`).
* `clock_file`: path where synchronised wall time is persisted (default `/var/lib/clock`).

Section `[mdns]`:

* `enabled`: boolean (default `true`).
* `port`: UDP port (default `5353`).
* `host_ttl`: TTL for `A` and `NSEC` host records in seconds (clamped to 10..=4500, default `120`).
* `service_ttl`: TTL for DNS-SD `PTR`, `SRV`, and `TXT` records in seconds (clamped to 10..=4500, default `4500`).
* `announce_ssh`: advertise `_ssh._tcp.local` when `sshd` is active (default `true`).
* `ssh_port`: TCP port for SSH advertisement (default `22`).
* `announce_rfb`: advertise `_rfb._tcp.local` when `remoted` is active (default `true`).
* `rfb_port`: TCP port for remote desktop advertisement (default `5900`).

Section `[control]`:

* `socket`: local IPC socket name (default `netd`).
* `max_clients`: simultaneous client cap (clamped to 1..=64, default `16`).
* `idle_timeout`: idle disconnect timeout in seconds (clamped to 5..=300, default `30`).

## Control socket protocol

The control socket uses the same line-oriented request and response convention as `init`: one command line (up to 512 bytes, no control bytes) yields zero or more data lines followed by `ok`, or a single `error MESSAGE` line.

Read-only commands (permitted for all local users):

* `ping`
* `status`
* `interfaces`
* `dns`
* `time`
* `mdns`
* `dhcp`

Mutating commands (permitted only for `uid == 0` or members of group `admin`, gid 27):

* `reload`
* `sync-now`
* `mdns-announce`
* `set-auto [IFACE]`
* `set-static IFACE IP/PREFIX [via GATEWAY] [dns DNS1[,DNS2...]]`
* `set-hostname NAME`

## Signals and shutdown

* `SIGHUP`: reloads `/etc/ferrite.conf`. Invalid configuration is rejected and leaves the running state intact.
* `SIGTERM` and `SIGINT`: sends mDNS goodbye packets (`TTL = 0`), sends `DHCPRELEASE` if a userspace lease is active, persists `/var/lib/clock` if time is synchronised, and exits cleanly.

## Notes and open points

* `fe-ulib` exposes `SystemTime::set` rather than a kernel frequency-slew syscall (`adjtimex`), so offsets smaller than `step_threshold_ms` are corrected by bounded gentle steps (`max_slew_step_ms` every 2 seconds) above a 10 ms deadband.
* Host tests run unprivileged and verify the full daemon, DHCP, SNTP, mDNS, and IPC code paths using `MockSystem` plus real loopback UDP sockets (`127.0.0.1`) and real local IPC sockets. Real Pi 4 board verification against a physical Ethernet switch, live NTP servers, and external mDNS resolvers remains to be run during hardware bring-up.
* Wi-Fi (`brcmfmac` / WPA supplicant) is outside the current Ferrite OS kernel driver scope and is not managed by `netd` yet.
