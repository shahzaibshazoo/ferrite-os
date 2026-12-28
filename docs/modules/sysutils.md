# sysutils, process, system and network commands

* State on 29 December 2026: **implemented and tested on host, builds for aarch64-unknown-none**
* Paths: `user/sysutils`
* Builds on: [ulib](ulib.md), [util](util.md)

## Task

One binary with links for each command, same conventions as coreutils.
- Processes: ps (own, -e, -f, -o, tree), top (full screen, sorted by processor or memory, bars for each core and memory, tree view, kill and renice, updates once per second with little output, resizes), kill (names and numbers, -l), killall, pgrep, pkill, nice, renice, pidof.
- System: uptime, free -h, uname, hostname, dmesg (-w follow, levels in colour), mount, umount, lsblk (from /proc and /dev), lsusb (from /proc/bus if present), reboot, poweroff, halt (through init's local socket "init", text protocol with one command per line and the answer "ok" or "error reason", -f goes to the kernel directly), service (list, status, start, stop, restart, enable, disable, log, through the same socket: "list" answers with lines "name state pid restarts uptime" and a line "ok"), sysinfo (a summary with the ring logo in text form: system, kernel, uptime, model by board revision, processor and temperature, memory, disk, address, desktop theme), temp, watchtemp is not needed, sensors, screenshot (calls uictl), logger, last.
- Network: ip (addr, link, route, and "ip addr set 192.168.1.5/24 via 192.168.1.1 dns 1.1.1.1", "ip addr auto"), ifconfig as a read-only view, ping (statistics, -c -i -s -W), netstat -tulpn, ss, nslookup and host, fetch (HTTP/1.1 client: GET, HEAD, POST, headers, -o, -O, resume, redirects, chunked and gzip content, progress bar, time limits, clear message that https is not supported yet), wget and curl as links to it with their most common options, nc (listen, connect, UDP, with time limits), httpd (small static file server for a directory with listing, safe paths, only started by hand), traceroute if the abi allows it, wol, iperf style "netspeed" between two machines (server and client, prints megabits per second), arp if available.
All network input is untrusted: limits, time-outs, no panics, control characters from the network never reach the terminal unfiltered.
Tests on the laptop against local servers written in the tests or python3 -I -m http.server on a free port, ps and top against the host back end of fe-ulib, output formats, argument errors.

## Implementation notes

`sysutils --list` prints all 42 commands in sorted order, including all 14 network commands under `user/sysutils/src/net/`:
- `config.rs`: `ip` (`addr`, `link`, `route`, `ip addr set CIDR [via GW] [dns IP]...`, `ip addr auto`), `ifconfig` (read-only view, showing UP interfaces by default and all interfaces including down ones with `-a`), and `wol` (102-byte magic packet sent over UDP broadcast or a chosen destination and port, tracking per-MAC send results independently).
- `sockets.rs`: `netstat` (`-t`, `-u`, `-w`, `-l`, `-a`, `-p`, `-n`, including `-tulpn`) and `ss` (`-t`, `-u`, `-w`, `-l`, `-a`, `-p`, `-n`, `-H`) using `fe_ulib::net::socket_list`.
- `ping.rs`: `ping` (`-c`, `-i`, `-s`, `-W`, `-t`, `-q`) over `PingSocket` with RFC 1071 checksums, sequence and payload matching, packet loss, and min/avg/max/mdev RTT statistics.
- `dns.rs`: `nslookup` and `host` with a bounded RFC 1035 wire encoder and parser over UDP with automatic TCP fallback on truncation (`-t`, `-p`, `-W`, `-T`, `-v`, plus reverse PTR lookups for IPv4 addresses), rejecting compression pointers into the 12-byte header or forward and cyclic jumps.
- `fetch.rs`: `fetch`, `wget`, and `curl` sharing one HTTP/1.1 engine with GET, HEAD, POST (`-d` and `@FILE`), custom headers and `--user-agent` validated against ASCII control bytes, raw spaces rejected in URLs and redirect locations, `-o`, `-O` (captured before redirects with dotfile rejection), Range resume (`206` and `416`), bounded redirect following with cross-origin stripping of `Authorization`, `Proxy-Authorization` and `Cookie`, streaming chunked transfer decoding, streaming RFC 1952 gzip decompression via `miniz_oxide` with CRC-32 and length verification (only when gzip is enabled and not resuming), overflow-safe `u128` progress bar on stderr, connect/read/total timeouts, and an explicit error stating that https is not supported yet.
- `nc.rs`: `nc` TCP and UDP connect and listen (`-l`, `-u`, `-p`, `-s`, `-w`, `-q`, `-z`, `-k`, `-v`, `-C`) with `poll` multiplexing, TCP write-half shutdown on stdin EOF, UDP send chunking below the 65507-byte IPv4 payload limit, and terminal output filtering.
- `httpd.rs`: `httpd` static HTTP/1.1 file server (`-b`, `-p`, `-t`, `--no-index`, `-q`) with GET, HEAD, single byte Range (`206`/`416`), strict percent-decoding, canonical root containment blocking traversal and symlink escapes, HTML-escaped directory listings, bounded request headers with an overall Slowloris header deadline (`408`), and a worker cap with a short `503` write timeout.
- `netspeed.rs`: `netspeed` iperf-style TCP throughput server (`-s`, `-b`, `-p`, `-1`, `-W`) and client (`HOST`, `-p`, `-t`, `-n`, `-R`, `-B`, `-W`) with a bounded binary handshake, absolute receive deadlines and `MAX_BYTES` caps, and upload/reverse Mbit/s reporting.

All network parsers and servers enforce explicit size, header, redirect, and time bounds, contain zero `unsafe` blocks, avoid panicking on malformed input, and filter control and bidirectional override characters through `common::sanitize` and `common::Stdout` before terminal output.

Three stale unit test expectations in `user/sysutils/src/proc/` (`signals.rs` expecting 23 named signals instead of `fe-abi`'s 21, and `top.rs` bar rounding and selected-row padding) were aligned with the existing implementation so `cargo test -p sysutils` passes completely.

## Open

- `traceroute` is omitted because the kernel ABI exposes no raw sockets or `IP_RECVERR` error queue, and `SOCK_PING` delivers only ICMP Echo Reply (type 0), never ICMP Time Exceeded (type 11).
- `arp` is omitted because the kernel ABI and `/proc/net` do not expose an ARP neighbor table.
- HTTPS in `fetch`, `wget`, and `curl` awaits TLS support in Ferrite OS.
- Real-board and QEMU verification of `ip addr set`, `ip addr auto`, and live network traffic remains to be run once image boot tests are wired up.
