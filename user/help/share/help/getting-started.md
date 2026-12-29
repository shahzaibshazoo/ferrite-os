# Getting Started

Welcome to Ferrite OS. Ferrite OS is a standalone operating system written in Rust and AArch64 assembly for Raspberry Pi 4.

## First Login

When the board finishes booting, the graphical login screen appears. Sign in with the user account created during first-boot setup (either through the setup wizard or `/boot/setup.conf`).

> Tip: Press the **Super** key at any time to open the application launcher and search for apps or settings by name.

## Exploring the Desktop

- **Top panel**: Shows the launcher button, open window switcher, system status indicators, and the clock.
- **Applications**: Open [Desktop & Windows](desktop.md) to learn window snapping, or launch **Terminal**, **Files**, **Text Editor**, **Settings**, **System Monitor**, **Calculator**, **Clock**, **Image Viewer**, **Paint**, or **Games**.
- **Welcome Tour**: Switch to **Welcome Tour** in the top bar of this window to replay the five-page visual tour at any time.

## Your First Commands

Open **Terminal** from the launcher and try a few quick checks:

```
uname -a
sysinfo
ip addr
df -h
```

## Where to Go Next

- Learn window management in [Desktop & Windows](desktop.md) and [Keyboard Shortcuts](keyboard-shortcuts.md).
- Browse storage layout in [Files & Disks](files-and-disks.md).
- Set up remote access in [SSH & File Transfer](ssh-and-transfer.md) and [Remote Desktop](remote-desktop.md).
- Review hardware support in [About & System Limits](about-and-limits.md).
