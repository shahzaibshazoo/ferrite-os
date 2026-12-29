# netd, the network daemon

* State on 29 December 2026: **implemented and tested on host and aarch64**
* Paths: `user/netd`
* Builds on: [ulib](ulib.md), [util](util.md), [net](net.md)

## Task

Background network daemon for Ferrite OS. It handles network interface discovery and link monitoring, static IPv4 and DHCPv4 configuration, atomic `/etc/resolv.conf` maintenance, SNTPv4 clock synchronisation, RFC 6762 and RFC 6763 multicast DNS and DNS-SD responses, and a local control socket.

## Architecture

The crate is `#![no_std]` and `#![forbid(unsafe_code)]`, using only `fe-ulib` and `fe-util`. It splits pure protocol logic from kernel syscalls behind a `NetSystem` trait so every state machine can be tested deterministically on the host while running directly against `fe-ulib` on `aarch64-unknown-none`.

* `src/config.rs`: parses and validates `/etc/ferrite.conf` via `fe_util::config` with bounded clamps, safe absolute path validation (rejecting `..` traversal), and hostname sanitisation (1 to 63 ASCII bytes, no trailing dot).
* `src/sys_if.rs`: system abstraction (`NetSystem`), production `RealSystem` backed by `fe-ulib`, admin credential lookup via `/etc/passwd` and `/etc/group` (authorising `uid == 0` or members of gid 27 `admin` strictly by numeric GID while rejecting blank/comment lines and empty usernames), and deterministic `MockSystem` for tests.
* `src/iface.rs`: interface discovery, link and address change detection, static and kernel-auto configuration via `fe_ulib::net::configure`, and atomic `/etc/resolv.conf` updates via `fe_ulib::fs::write_atomic_mode` (mode `0o644`).
* `src/dhcp.rs`: RFC 2131 DHCPv4 wire codec and lease state machine (`LinkDown`, `Init`, `Selecting`, `Requesting`, `Bound`, `Renewing`, `Rebinding`) with exponential backoff, jitter, T1 renewal, T2 rebind, strict Option 51 lease-time checks (`raw > 0` required on Offer and Ack), `server_id`/`yiaddr` verification during `Requesting` and `Renewing`, NAK handling, lease clearing on link flaps, and graceful `DHCPRELEASE`. On `ClearLease`, `netd` clears DHCP-learned NTP servers and resolver settings and deconfigures the stale kernel fixed IPv4 address using `mode = 0` (`build_auto_net_config`, per `fe-net`'s `NetConfig` contract where `mode = 1` rejects `0.0.0.0`).
* `src/sntp.rs`: RFC 4330 and RFC 5905 SNTPv4 client querying multiple configured and DHCP option 42 servers, caching DNS resolutions for 5 minutes with at most 1 uncached lookup per tick, capturing monotonic and realtime timestamps together immediately before sending each query, authenticating both normal replies and Kiss-o'-Death (`DENY`, `RSTR`, `RATE`) packets against the in-flight 64-bit originate nonce and peer address (for both configured and DHCP-learned servers), rejecting unsynchronised peers and excessive root distance, selecting the median offset when 3 or more servers answer (otherwise the lowest root distance), requiring multi-server consensus for post-sync jumps exceeding 1 hour, checking date plausibility and `set_realtime_ns` errors before marking synchronised or persisting `/var/lib/clock` (mode `0o644`), stepping large offsets, and gently stepping small drift within a bounded rate.
* `src/mdns.rs`: RFC 6762 and RFC 6763 multicast DNS and DNS-SD responder for `HOSTNAME.local` (`A` and negative `NSEC` for `AAAA`), `_ssh._tcp.local`, and `_rfb._tcp.local`. Supports probing, simultaneous probe tie-breaking, conflict renaming (`-2`, `-3`) with RFC 6762 section 8.1 cooldown (at least 5 seconds after 15 conflicts within 10 seconds), on-link source filtering (same subnet as primary IPv4/prefix or `169.254.0.0/16`), RFC 6762 section 6 1-second minimum multicast repeat interval per record, token-bucket rate limiting on unicast and legacy-unicast replies, known-answer suppression, strict DNS compression pointer checks rejecting pointers into the 12-byte header, legacy unicast replies (section 6.7) for `fe_ulib::net::lookup_host`, address and hostname change tracking, live detection of `sshd` and `remoted`, and goodbye packets (`TTL = 0`) on shutdown.
* `src/control.rs`: non-blocking local IPC control server on socket `netd` with bounded client count, listener backpressure (omitting the listener from `poll` and skipping `accept` at `max_clients`), per-non-admin-UID connection caps and reserved admin slots, `POLLIN`/`POLLOUT` gating when `close_after_write`, bounded per-client read and write buffers breaking at the first newline, idle eviction, strict command validation, and credential checks (read commands for all local users, mutating commands restricted to root and gid 27 `admin` members).
* `src/daemon.rs`: `poll`-driven event loop scheduling interface polling, DHCP timers, SNTP rounds, mDNS timers, control socket I/O, live UDP socket and control-limit reconciliation on both `SIGHUP` and IPC `reload`/mode transitions, and clean signal handling (`SIGTERM`, `SIGINT`, `SIGHUP`) with zero busy-spinning.
* `src/main.rs`: CLI entry point supporting `-c`/`--config`, `-s`/`--socket`, `-r`/`--resolv`, `--check`, `--once`, and `-v`/`--verbose`.

## Configuration (`/etc/ferrite.conf`)

Missing `/etc/ferrite.conf` falls back to built-in defaults (kernel automatic DHCP with link-local fallback, SNTP pool servers `0.pool.ntp.org`, `1.pool.ntp.org`, `2.pool.ntp.org`, mDNS enabled on port 5353, control socket `netd`).

Top-level keys:

* `hostname`: optional host name override (1 to 63 ASCII hostname characters, no trailing dot).

Section `[network]`:

* `mode`: `auto` (default, kernel DHCP with link-local fallback), `dhcp` (alias for `auto`), `dhcp-userspace` (userspace RFC 2131 client in `netd`), or `static`.
* `dhcp`: boolean fallback (`true` or `false`) when `mode` is omitted.
* `interface`: managed interface name (default `eth0`).
* `address`: static IPv4 address in CIDR form (for example `192.0.2.50/24`) or bare IPv4 paired with `prefix` or `netmask`.
* `prefix`: optional numeric CIDR prefix length (`1..=32`) when `address` omits `/prefix`.
* `netmask`: optional dotted IPv4 mask when `address` omits `/prefix`.
* `gateway`: optional default IPv4 gateway for static mode.
* `dns`: comma-separated or whitespace-separated list of up to 3 IPv4 nameservers. In `static` mode these are primary nameservers (falling back to interface DNS if unset); in `auto` and `dhcp-userspace` modes they are appended as fallback nameservers after kernel- or DHCP-learned DNS.
* `search` / `search_domain` / `domain`: optional DNS search domain written to `/etc/resolv.conf` (overrides DHCP option 15 when set).
* `write_resolv_conf`: boolean controlling whether `netd` manages `/etc/resolv.conf` (default `true`).
* `resolv_conf`: target resolver file path (default `/etc/resolv.conf`; must be an absolute path without `..` components).
* `poll_interval` / `poll_interval_secs`: interface and service poll period in seconds (clamped to `1..=60`, default `2`).

Section `[ntp]`:

* `enabled`: boolean (default `true`).
* `servers`: list of up to 8 NTP server hostnames or IPv4 addresses.
* `port`: UDP port (default `123`).
* `initial_retry` / `initial_retry_secs`: retry interval before first sync (clamped to `1..=300`, default `5`).
* `poll_interval` / `poll_interval_secs`: steady-state sync interval (clamped to `60..=86400`, default `3600`).
* `step_threshold_ms`: offset above which the clock is stepped directly (clamped to `100..=60000`, default `1000`).
* `max_slew_step_ms`: maximum gentle step per 2-second slew tick (clamped to `5..=500`, default `50`).
* `clock_file`: path where synchronised wall time is persisted (default `/var/lib/clock`; must be an absolute path without `..` components).

Section `[mdns]`:

* `enabled`: boolean (default `true`).
* `port`: UDP port (default `5353`).
* `host_ttl`: TTL for `A` and `NSEC` host records in seconds (clamped to `10..=3600`, default `120`).
* `service_ttl`: TTL for DNS-SD `PTR`, `SRV`, and `TXT` records in seconds (clamped to `60..=86400`, default `4500`).
* `announce_ssh`: advertise `_ssh._tcp.local` when `sshd` is active (default `true`).
* `ssh_port`: TCP port for SSH advertisement (default `22`).
* `announce_rfb`: advertise `_rfb._tcp.local` when `remoted` is active (default `true`).
* `rfb_port`: TCP port for remote desktop advertisement (default `5900`).

Section `[control]`:

* `enabled`: boolean (default `true`).
* `socket`: local IPC socket name (default `netd`).
* `max_clients`: simultaneous client cap (clamped to `1..=64`, default `16`).
* `idle_timeout` / `idle_timeout_secs`: idle disconnect timeout in seconds (clamped to `1..=300`, default `10`).

## Control socket protocol

The control socket uses the same line-oriented request and response convention as `init`: one command line (up to 512 bytes before the first newline, no control bytes) yields zero or more data lines followed by `ok`, or a single `error MESSAGE` line.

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

* `SIGHUP`: reloads `/etc/ferrite.conf`, reconciles UDP sockets and control-server limits, and handles entering or leaving `dhcp-userspace` cleanly. Invalid configuration is rejected and leaves the running state intact.
* `SIGTERM` and `SIGINT`: sends mDNS goodbye packets (`TTL = 0`), sends `DHCPRELEASE` if a userspace lease is active, persists `/var/lib/clock` if time is synchronised, and exits cleanly.

## Notes and open points

* `fe-ulib` exposes `SystemTime::set` rather than a kernel frequency-slew syscall (`adjtimex`), so offsets smaller than `step_threshold_ms` are corrected by bounded gentle steps (`max_slew_step_ms` every 2 seconds) above a 10 ms deadband.
* Host tests run unprivileged and verify the full daemon, DHCP, SNTP, mDNS, and IPC code paths using `MockSystem` plus real loopback UDP sockets (`127.0.0.1`) and real local IPC sockets. Real Pi 4 board verification against a physical Ethernet switch, live NTP servers, and external mDNS resolvers remains to be run during hardware bring-up.
* Wi-Fi (`brcmfmac` / WPA supplicant) is outside the current Ferrite OS kernel driver scope and is not managed by `netd` yet.
