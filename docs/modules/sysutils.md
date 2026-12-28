# sysutils, process, system and network commands

* State on 29 December 2026: **started, not finished**
* Paths: `user/sysutils`
* Builds on: [ulib](ulib.md), [util](util.md)

## Task

One binary with links for each command, same conventions as coreutils.
- Processes: ps (own, -e, -f, -o, tree), top (full screen, sorted by processor or memory, bars for each core and memory, tree view, kill and renice, updates once per second with little output, resizes), kill (names and numbers, -l), killall, pgrep, pkill, nice, renice, pidof.
- System: uptime, free -h, uname, hostname, dmesg (-w follow, levels in colour), mount, umount, lsblk (from /proc and /dev), lsusb (from /proc/bus if present), reboot, poweroff, halt (through init's local socket "init", text protocol with one command per line and the answer "ok" or "error reason", -f goes to the kernel directly), service (list, status, start, stop, restart, enable, disable, log, through the same socket: "list" answers with lines "name state pid restarts uptime" and a line "ok"), sysinfo (a summary with the ring logo in text form: system, kernel, uptime, model by board revision, processor and temperature, memory, disk, address, desktop theme), temp, watchtemp is not needed, sensors, screenshot (calls uictl), logger, last.
- Network: ip (addr, link, route, and "ip addr set 192.168.1.5/24 via 192.168.1.1 dns 1.1.1.1", "ip addr auto"), ifconfig as a read-only view, ping (statistics, -c -i -s -W), netstat -tulpn, ss, nslookup and host, fetch (HTTP/1.1 client: GET, HEAD, POST, headers, -o, -O, resume, redirects, chunked and gzip content, progress bar, time limits, clear message that https is not supported yet), wget and curl as links to it with their most common options, nc (listen, connect, UDP, with time limits), httpd (small static file server for a directory with listing, safe paths, only started by hand), traceroute if the abi allows it, wol, iperf style "netspeed" between two machines (server and client, prints megabits per second), arp if available.
All network input is untrusted: limits, time-outs, no panics, control characters from the network never reach the terminal unfiltered.
Tests on the laptop against local servers written in the tests or python3 -I -m http.server on a free port, ps and top against the host back end of fe-ulib, output formats, argument errors.
