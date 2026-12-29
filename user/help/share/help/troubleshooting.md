# Troubleshooting

Plain steps to diagnose and recover from the three most common issues.

## No Network

1. **Check the cable and link**: Make sure an Ethernet cable is firmly seated (Wi-Fi is not supported in this version). Run `ip addr` to see whether `eth0` has carrier and an IPv4 address.
2. **Check `netd`**: Run `service netd status`. If stopped or stuck, validate the config and restart it:

```
sudo netd --check
sudo service netd restart
```

3. **Check routing and DNS**: Run `ip route` and `cat /etc/resolv.conf`. Test your router IP first (`ping -c 3 192.168.1.1`) before testing a hostname (`host example.com`).

## No Picture on HDMI

1. **Use HDMI0**: On Raspberry Pi 4, plug the micro-HDMI cable into **HDMI0** (the port closest to the USB-C power connector).
2. **Power cycle with the monitor already on**: Turn the display on and select the HDMI input before powering the Pi so EDID resolution detection succeeds.
3. **Connect over SSH or VNC**: Even without an HDMI display, `sshd` starts automatically on Ethernet. Sign in via `ssh alex@ferrite.local`, inspect `dmesg`, or view the desktop over VNC (`vncviewer -via alex@ferrite.local localhost:0`).

## Forgotten Password

1. **If you still have SSH key login or another `admin` account**: Sign in and reset the password directly:

```
sudo passwd alex
```

2. **If no working login remains**: Power off the Pi, mount the FAT32 `BOOT` partition on another computer, and place a fresh `/boot/setup.conf` containing your username and a new Argon2id `password_hash` (or a new `ssh_key`). On the next boot, `init` applies the credentials, strips secrets, and renames the file to `/boot/setup.conf.done`.
