# Updating & Flashing

Ferrite OS separates `/boot` (kernel and system image) from `/data` (your files and `/etc`), so updating the OS preserves your accounts, settings, and documents.

## Updating a Running Board Over SSH

From your development computer inside the Ferrite OS repository, build the new images and run:

```
cargo xtask update alex@ferrite.local
```

What `xtask update` does:

1. Uploads the new `kernel8.img` and `system.img` to a private staging folder via SFTP.
2. Saves the currently installed `/boot/kernel8.img` and `/boot/system.img` as `kernel8.prev` and `system.prev`.
3. Atomically replaces the boot files using `sudo` and reboots (pass `--no-reboot` to stay running).

## Rolling Back an Update

If a new image fails to boot, insert the SD card or USB drive into another computer, open the `BOOT` partition (FAT32), and rename `kernel8.prev` back to `kernel8.img` and `system.prev` back to `system.img`.

## Writing a Fresh Disk Image

To write `ferrite.img` to a removable SD card or USB stick, always run `--dry-run` first to double-check the target device:

```
cargo xtask flash --dry-run /dev/sdX
cargo xtask flash /dev/sdX
```

`xtask flash` refuses internal system disks and performs a full read-back verification after writing.
