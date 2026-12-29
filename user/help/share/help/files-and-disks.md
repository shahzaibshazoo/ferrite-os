# Files & Disks

Ferrite OS separates the read-only system image from your writable personal data so updates stay clean and safe.

## Disk Layout

| Mount | Filesystem | Purpose |
| --- | --- | --- |
| `/` | Read-only system image | Kernel-mounted system binaries and shared assets |
| `/boot` | FAT32 (`BOOT`) | `kernel8.img`, `system.img`, `config.txt`, rollback `.prev` images |
| `/data` | ext2 (`ferrite-data`) | Writable persistent storage (`/home`, `/etc`, `/var`) |
| `/tmp` | Temporary memory filesystem | Scratch files cleared on reboot |

## Using the Files Application

Launch **Files** from the launcher to browse folders visually:

- **Sidebar**: Jump directly to Home, Documents, Downloads, Trash, or mounted disks.
- **Toolbar**: Navigate Back/Forward/Up, switch between List and Grid views, toggle hidden dotfiles, and filter the current folder.
- **File Actions**: Create folders, rename, copy, cut, paste, move to Trash, inspect properties, or open files in Text Editor, Image Viewer, or Terminal.

## Managing Disks from the Terminal

Inspect block devices, free space, and directory sizes:

```
lsblk
df -h
du -sh ~/*
```

Mount or unmount a removable USB drive as an administrator:

```
sudo mount /dev/sda1 /mnt
sudo umount /mnt
```

> Always run `sync` or `sudo umount` before unplugging a USB drive so cached writes reach the disk.
