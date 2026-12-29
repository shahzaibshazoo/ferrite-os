# About Ferrite OS & System Limits

Ferrite OS is an independent operating system built from scratch in pure Rust and AArch64 assembly for the Raspberry Pi 4 (BCM2711).

## Core Architecture

- **Kernel**: Preemptive AArch64 kernel with virtual memory, SMP scheduling, ext2 and FAT32 filesystems, GENET Gigabit Ethernet, xHCI USB, and HDMI framebuffer output.
- **User Space**: Minimal PID 1 `init`, `sh` shell, `coreutils`, `sysutils`, `accounts`, `netd`, `sshd`/`sftp-server`, `remoted` (VNC), `compositor`, `desktop`, and built-in `fe-ui` applications.
- **No external C runtime**: Written without C/C++ libraries or third-party runtime dependencies.

## Known Limits in This Version

Please keep these intentional boundaries in mind for the current release:

- **No Wi-Fi**: Only wired Gigabit Ethernet (`eth0`) is supported.
- **No Bluetooth**: Use wired USB keyboards and mice (or SSH / VNC).
- **No Sound**: Audio output and microphone input are not implemented in this version.
- **No HTTPS in CLI fetchers**: `curl`, `wget`, and `fetch` speak plain HTTP only. Use `ssh`, `sftp`, or `scp` whenever traffic needs encryption.
- **Software rendering**: Graphics and compositing use CPU software rendering designed for crisp 2D UI, not 3D GPU acceleration.

## Getting More Help

- Run `COMMAND --help` in Terminal for exact flags on any built-in command.
- Replay the five-page **Welcome Tour** from the top bar of this window at any time.
