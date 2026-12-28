# init and netd, first process and background services

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/init`, `user/netd`
* Builds on: [users](users.md)

## Task

- user/init is pid 1. Mount table as in DESIGN.md section 3: finds the partition labelled "ferrite-data" (ext2) on any disk, waits up to 10 seconds for USB storage, checks the kernel's list of block devices in /proc/partitions, mounts /data or falls back to tmpfs with a clear warning in the log and a notification flag in /run/no-persistent-storage, creates the directories, copies missing files from /usr/share/defaults to /data (never overwrites changed files, records the version for later upgrades), bind mounts /etc, /home and /var, mounts /boot, /tmp, /run with the right modes, sets hostname, keyboard, time zone and the clock (last known time from /var/lib/clock when the clock is not set).
- First boot data: if /boot/setup.conf exists (hostname, user, password_hash or password, ssh_key, timezone, keyboard, theme) create the account from it, then remove the secret from the file and rename it.
- Services from /etc/services/*.conf (exec, user, restart always, on-failure or never, after, enabled, tty, environment): dependency order, parallel start, restart with growing delay and a limit, output to /var/log/NAME.log with rotation at 256 KiB, states. Default files for compositor, greeter (desktop greeter), sshd, netd, remoted, and a login on the serial console, in user/init/share/services. Without compositor the rest still works.
- Control over the local socket "init" with the text protocol: list, status NAME, start, stop, restart, enable, disable, poweroff, reboot, halt. Changes only for root or members of the admin group, listing for everybody.
- Shutdown: tell the services, SIGTERM, up to 5 seconds, SIGKILL, save the clock, sync, unmount, power call. Reaps all orphaned processes. Never exits, never panics: on an internal error it logs and carries on, and offers a root shell on the console only if no account exists or the boot failed completely.
- user/netd: SNTP client (several servers from /etc/ferrite.conf, sanity checks, sets the clock when it is off by more than a second and slews or steps gently afterwards, retries quickly at first and then every hour), and a multicast DNS responder that answers for HOSTNAME.local with the current address, announces itself and _ssh._tcp and _rfb._tcp when the services run, handles conflicts by adding a number, follows address changes. Untrusted packets.
Tests on the laptop: with a fake system layer or a temporary root for mounts, service supervision with real short programs, control protocol, parsing, NTP and DNS packets against recorded and hostile data, the responder against avahi-resolve if a daemon is running (do not start or stop system services).
