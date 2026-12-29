# Settings

Open **Settings** from the application launcher to configure every aspect of the system across nine pages:

1. **Appearance**: Choose theme (`Core Light`, `Core Dark`, `Basalt`, `Paper`, `Moss`, `High Contrast`), accent colour, wallpaper, display scale (`100%` to `200%`), UI font size, and reduced motion.
2. **Display**: Inspect active monitor resolution and scaling options.
3. **Keyboard & Mouse**: Select keyboard layout (such as `us`, `gb`, `de`, `fr`) and adjust pointer speed.
4. **Network**: Switch between DHCP and Static IPv4, set DNS servers, and change hostname.
5. **Remote Access**: Inspect and toggle `sshd` and `remoted` (VNC over SSH).
6. **Users**: Create or remove accounts, change passwords, manage `admin` membership, and add or remove `~/.ssh/authorized_keys`.
7. **Date & Time**: Pick your IANA time zone (for example `UTC`, `Europe/London`, `America/New_York`), toggle 24-hour clock, and check SNTP sync.
8. **Storage & Services**: View mounted partitions, disk usage breakdown, and live `init` service status and logs.
9. **About**: View OS version, kernel build, hardware summary, and licences.

## Configuration Files

- User appearance preferences are stored in `~/.config/appearance.conf` (`theme`, `accent`, `wallpaper`, `scale`, `reduce_motion`, `font_size`, `clock_24h`).
- System-wide settings require administrator confirmation via `sudo` before being written to `/etc/`.
