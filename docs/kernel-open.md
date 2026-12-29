# Kernel: what is open

`kernel/KERNEL.md` explains how the kernel works. This page lists what is left to do in it.

## 1. Problems from the review that are not fixed

A review of the kernel core ran on 28 December 2026. The findings about start code, memory and scheduler are fixed and have tests.
The ones below were found last. Each was checked against the code of 29 December and is still there.
"Confirmed" means that a second review tried to disprove it and could not.

Add a test for each fix: a check in `user/ktest` with its name in a group of `kernel/tools/test.sh`, or a test in `kernel/src/selftest.rs`.

| # | Weight | Where | Problem | How to fix it |
|---|---|---|---|---|
| 1 | fixed (critical) | `crates/fe-vfs/src/tmpfs.rs`, `crates/fe-vfs/src/dirs.rs`, `kernel/src/file/tree.rs` | Files in `/tmp` took pages from the kernel reserve | Fixed: `UserPages::alloc` checks the reserve margin under a lock via `frame::alloc(0)` without setting `frame::is_short()`, `TmpFs::rename` checks `has_room()` even when `extra == 0`, `TmpFs::symlink` validates name/dir before budget/room checks, and `DirCache` bounds deep-tree cache growth with fallible string allocation. Note: `TmpFs` directory/inode `BTreeMap` nodes still use infallible `alloc::collections::BTreeMap` kernel heap allocations when room checks pass (bounded by the 64-page reserve margin and `max_bytes`). Tested by `custom_page_source_limits_and_frees_pages`, `rename_checks_page_room_even_without_extra_bytes`, `symlink_checks_name_and_dir_before_budget_and_room`, `dir_cache_bounds_deep_tree_allocations`, and selftest `tmpfs stops at the frame reserve` |
| 2 | fixed (major) | `crates/fe-vfs/src/tmpfs.rs` | Names, inodes and short link targets bypassed the size budget | Fixed: names, inodes and all symlink targets are charged to `max_bytes`, return ENOSPC, and allocate with `try_reserve_exact`. Tested by `names_inodes_and_short_symlinks_count_against_the_budget` and `rename_and_hard_links_respect_the_byte_budget` |
| 3 | fixed (major) | `kernel/src/file/pipe.rs`, `write` | Growing a pipe took from the kernel reserve and lacked a per-user limit | Fixed: serializes growth under `GROW_LOCK` against the 2048-page reserve, enforces a 4 MiB unprivileged quota (root uncapped, safe cross-UID charging), supports partial writes and blocking/EAGAIN consistent with POLLOUT, and shrinks/refunds pipes when drained empty. Tested by selftest `pipes respect the reserve and per-user limit` and ktest `pipe-quota` |
| 4 | fixed (major) | `kernel/src/user/info.rs`, `read_log` | Any user could read the kernel log | Fixed: `read_log` checks `c.need_root()?`. Tested by ktest `klog-rights` |
| 5 | fixed (major) | `kernel/src/user/table.rs`, `kernel/src/sched/thread.rs`, `kernel/src/user/exec.rs` | Process and thread limits were checked long before insertion | Fixed: `table::reserve` (`ProcessSlot`), `ThreadSlot::reserve`, and `sched::reserve_id` (`ReservedId`) reserve slots and PIDs/TIDs atomically with RAII rollback, and `sched::discard` breaks the Process-Thread cycle on spawn failure. Tested by selftests `process and thread slot limits hold under races`, `reserved ids survive wraparound without collision`, and `discarded spawn breaks cycle and frees frames` |
| 6 | fixed (major) | `kernel/src/file/calls.rs`, `kernel/src/dev/tty.rs`, `kernel/src/user/exec.rs` | `ioctl` accepted descriptors opened with neither READ nor WRITE | Fixed: `ioctl` checks `READ | WRITE`, mutating TTY ioctls require `open::WRITE` and `may_change()` (including `IOCTL_SET_WINSIZE`), and `SPAWN` `ctty` requires both `open::READ` and `open::WRITE`. Tested by ktests `ioctl-rights` and `ctty-rights` |
| 7 | fixed (minor) | `kernel/src/file/calls.rs`, `read_into` | Copy fault during read lost delivered byte count and left offset advanced | Fixed: restores `*at` on copy fault and returns `Ok(done)` when `done > 0`. Tested by selftest `file read and write pass on errors and roll back` and ktest `read-fault` |
| 8 | fixed (minor) | `kernel/src/file/calls.rs`, `open`, `kernel/src/file/mod.rs` | File was created or truncated before checking for a free descriptor | Fixed: `Descriptors::reserve` reserves a descriptor slot before `vfs().open`. Tested by ktest `open-emfile` |
| 9 | fixed (minor) | `kernel/src/file/calls.rs`, `read_into` and `write_from` | Any `size()` error fell back to stream mode at offset 0 | Fixed: only `Err(Errno::ESPIPE)` means stream and other errors propagate. Tested by selftest `file read and write pass on errors and roll back` |
| 10 | fixed (minor) | `kernel/src/random.rs`, `add_entropy` | Up to 64 KiB were hashed while interrupts were off under `KEY` spin lock | Fixed: hashes `data` with SHA-256 outside `KEY.lock()`, mixing only the 32-byte digest with `*key` and `cntpct_el0` inside the lock. Verified in QEMU by selftest `add_entropy hashes outside the key lock` and ktest `entropy-write` (not yet measured on real Pi 4 hardware) |
| 11 | fixed (minor) | `kernel/src/dev/screen.rs`, `kernel/src/mm/space.rs` | Programs with active mappings of the old frame buffer could keep writing after a mode change | Fixed: `MappingCount`/`MappingGuard` attached to each mapped `Area` (cloned on split, released after unmap and TLB flush or process exit) lets `set_mode` reject mode changes with EBUSY while any full or partial mapping remains. Verified in QEMU by ktest `fb-mode-busy` (live `FB_MAP`/`MUNMAP`/`FB_SETMODE` syscalls and process exit) and selftest `screen mode change rejects mapped buffers and firmware failures` (not yet tested on real Pi 4 HDMI display) |
| 12 | fixed (minor) | `kernel/src/dev/screen.rs`, `set_mode` and `open_mode` | Firmware failure during a mode change silently replaced the firmware screen with ordinary memory | Fixed: boot-time `open_mode` still falls back to ordinary memory when no monitor is present, while runtime `set_mode` pre-checks output-pointer writability before locking, validates non-zero page-aligned base, page-rounded size tail, and bus range, accepts any valid restored firmware buffer on EIO, and marks the display unmappable (`FirmwareLost`) if an unusable allocation invalidated the old base and restore fails. Verified in QEMU via selftest `screen mode change rejects mapped buffers and firmware failures` and ktest `fb-mode-busy` (real Pi 4 firmware failure responses not yet tested on a physical board) |
| 13 | fixed (minor) | `kernel/src/dev/board.rs`, `kernel/src/sched/mod.rs` | Clock governor summed `busy_ns` across all cores instead of using the busiest core | Fixed: atomically snapshots `(now_ns, [u64; MAX_CPUS])` under `SCHED` via `sched::cpu_busy_snapshot()` including read-only in-flight deltas for busy cores, computes the maximum per-core delta in permille with saturating arithmetic and `u128` scaling, and feeds that to `Governor::update`. Verified in QEMU by selftest `clock governor tracks busiest core instead of sum` (deterministic per-core and `Governor` checks, sub-tick remote busy accounting, and live QEMU scheduler load sampling; real Pi 4 DVFS clock scaling and thermal throttling not yet tested on hardware) |
| 14 | fixed (minor) | `kernel/src/user/shm.rs`, `create` | Shared memory ids used unseeded randomness | Fixed: reserves per-process object count and half-RAM page limit atomically via `ShmSlot` and uses `random::fill_seeded(&mut raw)?`. Tested by selftest `shared memory reserves limits atomically and waits for entropy` and ktest `shm-seeded` |
| 15 | fixed (minor) | `kernel/src/uart.rs`, `kernel/src/panic.rs` | Concurrent `try_send` calls across cores could race between `FR_TX_FULL` and `DR` write and drop characters on real PL011 hardware | Fixed: serializes `FR_TX_FULL` check, `DR` write, `dsb_st()`, and `Device-nGnRE` `FR` readback under leaf spin lock `TX`, while bypassing the lock only on the panicking core (`panic::is_current_cpu_panicking()`). Verified in QEMU by 4-core SMP mock 16-byte PL011 TX FIFO, readback-order, and panic-owner checks in selftest `uart try_send serializes FIFO check and write across cores` (real BCM2711 PL011 hardware not yet tested on a physical board) |

Not reviewed yet: whether the kernel keeps all promises of `crates/fe-abi`, and everything that was written after the copy for the review
was made (terminals, IPv4 sockets, disks, the memory policy, the new scheduler queues).

## 2. A test that times out on a busy computer

The test "sleeping locks exclude across cores" takes about 0.35 s on a quiet laptop and passes. When other work kept the laptop busy, it
ran into its limit of 30 s in five of six runs. In the sixth it passed after 24 s. So it is slow then, it does not hang.

* The kernel of commit `67eef34`, from before the review fixes, fails in the same way. So those fixes are not the cause.
* In one run that failed there were about 5000 switches in 32 s. Two of the twelve threads were done, the others had used 9 to 11 s each.
* Likely cause, not proven: spin locks serve the cores strictly in order. When the laptop takes the emulated core away whose turn it is, all others
  spin until it comes back. Real cores are never taken away like this.
* To prove it: run with `profile=1000`, see `kernel/tools/profile.py`. Then decide between a short spin before sleeping in `sync/sleep.rs` and a longer limit in the test.

Try it with `kernel/tools/run.sh "selftest=lock panic=0 mem=384" 60`. `selftest=<word>` runs only the tests with that word in the name.

## 3. Still to write

1. **USB.** Wired in `kernel/src/dev/usb/` (`pcie.rs`, `sink.rs`, `mod.rs`) using `fe-pcie`, `fe-xhci` and `fe-usb`.
   PCIe bring-up calls `mailbox.notify_xhci_reset` for the VL805, restricts BAR MMIO to 32-bit accesses guarded by `pcie.link_up()`, keeps the DMA pool below 960 MiB (`0x3C00_0000`), stops xHCI on shutdown, and exposes `/proc/pci`, `/proc/usb`, and `/proc/bus/usb/devices`.
   HID keyboard and pointer events feed `dev::input::report` (`/dev/input`) and mass storage mounts via `dev::block::add_disk("usb", ..)` / `remove_disk` (`/dev/usb0`, `/dev/usb0p1`, `/dev/usb0p2`).
   Tested in QEMU (`raspi4b` with `qemu-xhci`, `usb-kbd`, `usb-tablet`, `usb-storage`) by `kernel/tools/test.sh usb` (`usb-enum`, `usb-hid`, `usb-storage`, `usb-hotplug`, plus `fsck.vfat` and `e2fsck`). Still untested on a real Raspberry Pi 4 (VL805 firmware load, CLKREQ# mode, internal USB 2 hub, Cortex-A72 DMA coherency).
2. **`/dev/fb0`.** The system calls for the screen exist, the device node does not.
3. **Pins, buses and AI**, see [pins-and-ai.md](pins-and-ai.md).
4. The number "new page" of the test group `speed` means nothing at the moment.
5. A second review, for everything named under 1.
6. The compiler gives 9 warnings, mostly for functions that nothing uses yet. `DESIGN.md` allows none.
