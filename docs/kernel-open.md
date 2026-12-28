# Kernel: what is open

`kernel/KERNEL.md` explains how the kernel works. This page lists what is left to do in it.

## 1. Problems from the review that are not fixed

A review of the kernel core ran on 28 December 2026. The findings about start code, memory and scheduler are fixed and have tests.
The ones below were found last. Each was checked against the code of 29 December and is still there.
"Confirmed" means that a second review tried to disprove it and could not.

Add a test for each fix: a check in `user/ktest` with its name in a group of `kernel/tools/test.sh`, or a test in `kernel/src/selftest.rs`.

| # | Weight | Where | Problem | How to fix it |
|---|---|---|---|---|
| 1 | critical, confirmed | `crates/fe-vfs/src/tmpfs.rs`, `new_page` | Files in `/tmp` take the last pages that the kernel keeps for itself. The next allocation in the kernel then panics. Any user can do this | Give `TmpFs` a source of pages that the kernel fills with `frame::alloc_user` |
| 2 | major, confirmed | `crates/fe-vfs/src/tmpfs.rs`, `symlink` and names | Names, inodes and link targets of up to 128 bytes in `/tmp` do not count against the size limit and are allocated without a check. About 1 GiB is possible | Charge them to the same budget, return ENOSPC, use `try_reserve` |
| 3 | major, partly fixed | `kernel/src/file/pipe.rs`, `write` | Growing a pipe no longer panics, but it still takes pages from the reserve of the kernel, and a user has no limit for all pipes together | Check the reserve when a pipe grows, add a limit per user |
| 4 | major | `kernel/src/user/info.rs`, `read_log` | Every user can read the kernel log, and a crash writes all registers of the crashed program into it | Ask for root, as `/dev/kmsg` does |
| 5 | major | `kernel/src/user/table.rs`, `has_room`, and `sched/thread.rs`, `new_user` | The limits for processes per user and for threads are checked long before the entry is made. Parallel starts went over 400 processes (402 and 403 measured) | Reserve the place first, give it back on failure |
| 6 | major | `kernel/src/file/calls.rs`, `ioctl`, and `crates/fe-vfs/src/vfs.rs`, `open` | An open with neither READ nor WRITE passes every permission check, and `ioctl` works on such a file. So any user can change the modes and the size of another user's terminal in `/dev/pts`. Found by reading, not tried | Ask for READ or WRITE in `ioctl` |
| 7 | minor, confirmed | `kernel/src/file/calls.rs`, `read_into` | When copying to the program fails, the position has already moved and the count of bytes delivered before is lost | Remember the position, put it back, return what was delivered |
| 8 | minor, confirmed | `kernel/src/file/calls.rs`, `open` | A file is created or emptied before it is known that a descriptor is free | Check for a free descriptor first |
| 9 | minor, confirmed | `kernel/src/file/calls.rs`, `read_into` and `write_from` | When `size` fails once because of a disk error, the file is treated as a stream and a write goes to offset 0 | Only ESPIPE means stream, pass on other errors |
| 10 | minor, confirmed | `kernel/src/random.rs`, `add_entropy` | Up to 64 KiB are hashed while interrupts are off, about 1 ms | Hash outside the lock |
| 11 | minor, confirmed | `kernel/src/dev/screen.rs`, `set_mode` | Programs that mapped the old frame buffer can still write to it after a change of the mode | Count the mappings, answer EBUSY while there are any |
| 12 | minor, confirmed | `kernel/src/dev/screen.rs`, `open_mode` | When the firmware fails during a change, the screen is silently replaced by ordinary memory | Return EIO and keep the old mode |
| 13 | minor, confirmed | `kernel/src/dev/board.rs`, `busy_ns` | The clock governor adds up the load of all cores instead of taking the busiest one | Keep the values per core |
| 14 | minor, confirmed | `kernel/src/user/shm.rs`, `create` | Numbers of shared memory can be guessed when the random generator of the board is broken | Use `random::fill_seeded` |
| 15 | minor, confirmed | `kernel/src/uart.rs`, `try_send` | Two cores that write at the same time can lose a character on the real board | Put check and write under a small lock |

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

1. **USB.** The crates `fe-pcie`, `fe-xhci` and `fe-usb` are finished, the kernel does not call them yet. `crates/fe-xhci/README.md` has the set-up in the right order.
   Events of keyboard and mouse go to `dev::input::report`, disks to `dev::block::add_disk("usb", ..)`. That returns the name, such as `usb0`, which `dev::block::remove_disk` needs when the disk is pulled out. A disk may need 15 s to appear. After a reset of PCIe the
   firmware has to load the USB controller again: `mailbox.notify_xhci_reset`. Only 32 bit accesses, and never touch a BAR before `link_up()` is true. Options of the emulator:
   `-device qemu-xhci,msi=off,msix=off,id=xhci,bus=pcie.1 -device usb-kbd,bus=xhci.0 -device usb-tablet,bus=xhci.0 -drive if=none,id=stick,format=raw,file=disk.img -device usb-storage,drive=stick,bus=xhci.0`. Not tried yet.
2. **`/dev/fb0`.** The system calls for the screen exist, the device node does not.
3. **Pins, buses and AI**, see [pins-and-ai.md](pins-and-ai.md).
4. The number "new page" of the test group `speed` means nothing at the moment.
5. A second review, for everything named under 1.
6. The compiler gives 9 warnings, mostly for functions that nothing uses yet. `DESIGN.md` allows none.
