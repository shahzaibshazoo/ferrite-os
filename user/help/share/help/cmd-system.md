# Commands: Processes & System

Process control, service supervision, hardware inspection, and power management commands from `sysutils` and `coreutils`.

## Processes & Signals

| Command | Summary |
| --- | --- |
| `ps` | Snapshot running processes, PIDs, users, and CPU time |
| `top` | Live interactive terminal process monitor |
| `pgrep` / `pidof` | Find process IDs by command name |
| `kill` / `killall` / `pkill` | Send `SIGTERM`, `SIGKILL`, or other signals to processes |
| `nice` / `renice` | Launch a process with adjusted priority or change its priority |

## System Info, Hardware, and Logs

| Command | Summary |
| --- | --- |
| `uname` | Print kernel name, version, and machine architecture |
| `uptime` | Show running time and load averages |
| `free` | Display total, used, and free physical memory |
| `sysinfo` | Compact overview of CPU, memory, kernel, and uptime |
| `sensors` / `temp` | Read Raspberry Pi 4 SoC temperature and throttle flags |
| `hostname` | Print or set the machine hostname |
| `dmesg` | Inspect the kernel ring buffer messages |
| `last` / `logger` | View login history or write a message to the system log |
| `screenshot` | Save a PNG image of the current graphical desktop |

## Storage, Services, and Power

| Command | Summary |
| --- | --- |
| `lsblk` / `lsusb` | List block devices or connected USB peripherals |
| `mount` / `umount` | Attach or detach filesystems (requires `sudo`) |
| `df` / `du` | Report filesystem free space and directory usage |
| `service` | Query, start, stop, or restart `init`-managed services |
| `reboot` / `poweroff` / `halt` | Cleanly restart or shut down the system (requires `sudo`) |

Example service inspection:

```
service list
service sshd status
sudo service sshd restart
```
