# fe-usb, USB core and class drivers

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-usb`

## Task

The controller driver fe-xhci is written at the same time by somebody else against src/host.rs (trait HostController). Use it exactly as documented there. Report problems with that interface instead of changing it.
- Core: UsbStack::new(env, host, sink) and a run loop that one kernel thread calls for ever (run_once(timeout_us) that returns, so that it can be tested). Finds devices on the root hub and behind hubs up to five levels deep, connection debounce of 100 ms, port reset, address, descriptors, choice of a configuration, class drivers, removal at any moment including in the middle of enumeration and with transfers under way. Several attempts with a new reset for devices that fail at first, then give up with one clear log line. USB 2 and USB 3 hubs with power switching, over-current, port change handling through the status interrupt endpoint, transaction translator data for slow devices behind fast hubs. The Raspberry Pi 4 has a USB 2 hub inside its VL805 controller, so every USB 2 device on it is behind a hub. That path has to be solid.
- All descriptors are hostile input: wrong lengths, zero lengths, endless chains, missing endpoints.
- HID: keyboards and mice in boot protocol as a fallback, and a report descriptor parser for everything else: keyboards with n-key rollover, consumer keys (volume, media, power), mice with wheel, horizontal wheel and extra buttons, absolute pointers such as tablets, touch screens and the emulator's tablet. Produces fe_abi::input::InputEvent values through the sink. Limits on nesting and sizes. Keyboard LEDs for caps lock and num lock. All keys are released when the device goes away.
- Mass storage, bulk only transport with the SCSI commands needed: INQUIRY, TEST UNIT READY with patience for slow sticks, REQUEST SENSE, READ CAPACITY 10 and 16, READ and WRITE 10 and 16, SYNCHRONIZE CACHE, MODE SENSE for write protection, START STOP UNIT, several logical units, card readers without a card. Implements fe_hal::BlockDevice (block sizes 512 and 4096, presented as 512), transfers up to 64 KiB or more per command, complete error recovery (stall, phase error, reset recovery, retry), returns Gone after removal. This is the boot disk of the system, so reliability comes before speed, but do not waste speed either.
- Sink trait for the kernel: input device added and removed with name, input events, disk added (Arc<dyn BlockDevice> with vendor, model, serial) and removed, list of devices for a "lsusb" text in /proc.
- Hub, HID and storage drivers must not block each other: say which threads you need. For example the run loop handles hubs and HID, disk transfers run in the thread of the caller.
Tests with a software bus: a HostController implementation in the tests with virtual devices (hub in a hub, keyboard, mouse, tablet with the descriptors that QEMU uses, a stick backed by RamDisk that injects stalls, short packets, phase errors, removal), descriptor fuzzing, and report descriptors of common real devices taken from public documentation.

## Notes for users of this module

Create: `let mut stack = UsbStack::<RawSpin>::new(&ENV, host, sink);` (host: Arc<dyn HostController>, sink: Arc<dyn Sink>), then `let mut disks = stack.storage_worker()` (Some once). Optional before the first run: `set_config(Config { key_repeat_delay_us, key_repeat_period_us })`. `stack.leds()` gives Arc<Leds> with get/set.

Threads: "[usb]" loops `stack.run_once(100_000)`, "[usb-disk]" loops `disks.run_once(100_000)`. Disk I/O runs in the caller's thread. No interrupts or DMA of its own. It relies on `HostController::wait_event` waking from the controller interrupt.

Sink: input_added(InputId, &InputInfo), input_events(id, &[InputEvent]) (ends with EV_SYN), input_removed(id), disk_added(DiskId, Arc<dyn BlockDevice>, &DiskInfo), disk_removed(id), devices_changed(&[DeviceInfo]). For /proc use `write_device_list(&mut dyn fmt::Write, &[DeviceInfo])`.

Pitfalls:
1. input_* and devices_changed run on [usb]. Never do disk I/O there, because a port reset needs that thread.
2. disk_added runs on [usb-disk]. Reading partitions inside it is fine.
3. Never call BlockDevice from interrupt context.
4. Disks appear asynchronously. Wait for disk_added with a limit (15 s suggested).
5. BlockDevice always presents 512-byte blocks and returns Gone after removal or medium change. A new medium is a new disk.
6. The driver emits key repeat (value 2). Disable it if the compositor repeats.
7. InputEvent time_ns is Env::now_us * 1000.

Board: PCIe bridge 0xFD500000, GIC 175 (INTA), 179 (bridge), 180 (MSI). These belong to fe-pcie and fe-xhci. QEMU needs `-device qemu-xhci,msi=off,msix=off` (untested).

## Known gaps

* CLEAR_TT_BUFFER is never sent (see contract issues)
* No suspend, remote wakeup, isochronous transfers or UAS
* No power budget check for bus powered hubs. Root port power cannot be switched
* Touch screens report one contact. Touch pads are used in mouse mode only. Game pads are ignored. No HID feature reports
* One storage thread brings up all disks, so a hung device delays bringing up or removing others (reads and writes of other disks are not affected)
* A hub port that cut power after repeated over current stays off until the hub is set up again
* No query for 'enumeration has settled'. The kernel waits for disk_added with a time limit

## Not checked on hardware

* Tested in the kernel on QEMU (`raspi4b` with `qemu-xhci`, `usb-kbd`, `usb-tablet`, `usb-storage`) on top of `fe-pcie` and `fe-xhci` via `kernel/tools/test.sh usb` (`usb-enum`, `usb-hid`, `usb-storage`, `usb-hotplug`). Nothing has run on a real Raspberry Pi 4 yet
* QEMU device behaviour was taken from the QEMU v10.0.0 USB sources fetched from GitHub, not 11.2. Ref/qemu has no USB device models
* The QEMU command line in the README is assumed, not tried (MSI is not emulated per docs_system_arm_raspi.rst)
* Timeouts and retry counts are judgement calls: control 1 s, data and status 30 s, one disk operation 120 s, not-ready patience 30 s, 4 enumeration attempts
* SuperSpeed hubs and warm reset are written from the specification and tested only against the simplified software bus
* Transaction translator handling behind the VL805 hub is only shown by the model
* Only the Microsoft sample touch screen, the HID 1.11 keyboard, the TinyUSB templates and the QEMU descriptors come from published sources. The n-key rollover and 12-bit mouse descriptors in the tests are hand written typical layouts
* Real sticks and card readers with firmware quirks (MODE SENSE, residues, SYNCHRONIZE CACHE, medium-changed reports) are untested. A spurious 'medium changed' on the boot stick would invalidate the mounted disk

## Remarks on the contract

* fe-xhci must accept reset_endpoint on endpoints that are NOT halted (BOT reset recovery and interrupt errors need toggle or sequence 0). A plain xHCI Reset Endpoint command fails there. It needs e.g. stop plus Configure Endpoint drop and add. If it returns an error the stack falls back to a port reset for storage
* host.rs gives no USB device address, so the core cannot send CLEAR_TT_BUFFER. The controller driver should send it after a failed control or bulk transfer behind a translator, or the interface should expose the address
* host.rs does not say whether interrupt_start may be called again on an endpoint. The stack calls it after reset_endpoint
* configure is called twice for a hub (the second time with HubInfo), each followed by SET_CONFIGURATION. The controller must accept that
* bulk_in, bulk_out and control must cancel the transfer before returning Timeout. Bulk_out must not append a zero length packet
* detach must end transfers running in other threads with Gone. The stack then waits up to 2 s for them
* HostController has no root port power control, so over current on a root port can only be waited out or given up

## Found in review and still open

* minor, crates/fe-usb/src/stack/input.rs service_port: A HID interrupt endpoint is declared dead after 10 errors in a row and stays dead until replug. A burst of interference could disable the only keyboard. Documented in the README.
* minor, crates/fe-usb/src/stack/mod.rs port_event: A device that enumerates and then has its hub port disabled again and again is re-enumerated without limit, with log lines and input add/remove each time. Documented.
* minor, crates/fe-usb/src/msc/bot.rs Transport::lock: The command gate is not fair. A very busy thread could starve another until its 120 s timeout. Unlikely on four cores. Documented.
* minor, crates/fe-usb/src/stack (run_once thread): Control transfers run in the keyboard and pointer thread, so a mute device delays input by up to 1 s per transfer while it is tried. Documented.

## Remarks of the review

* Nothing has run on a Raspberry Pi 4, inside QEMU, or on the real fe-xhci (crates/fe-xhci/src/lib.rs is still a 2 line stub).
* The USB 2.0, USB 3.2, Bulk-Only, SCSI and HID specifications were not fetched. Checks against them are from memory, backed by the FreeBSD and QEMU sources listed. HID usage to key code numbers were also checked from memory.
* fe-xhci must accept reset_endpoint on endpoints that are not halted and set toggle or sequence to 0 (a bare xHCI Reset Endpoint command fails there).
* fe-xhci must send CLEAR_TT_BUFFER after a failed or cancelled control or bulk transfer behind a translator. host.rs gives the core no USB address, so the core cannot.
* fe-xhci must also: cancel a transfer before returning Timeout, never append a zero length packet, accept configure twice for a hub and interrupt_start again after reset_endpoint, and make detach end running transfers with Gone.
* A removable stick (most USB sticks report removable) that sends a spurious 'medium changed' outside a reset still loses its handle, including a boot stick. This is deliberate to protect against card swaps, but untested on real sticks.
* SuperSpeed hubs, warm reset and transaction translators are shown only by the software bus. QEMU runs its HID devices at high speed, so only the board exercises low and full speed behind the VL805 hub.
* Timeouts and retry counts (control 1 s, data 30 s, operation 120 s, 4 enumeration attempts, 10 s over current window) are judgement calls.
* Not implemented: suspend and remote wakeup, isochronous, UAS, power budget check for bus powered hubs, root port power switching, multi touch, game pads, HID feature reports.
* The kernel setup example in the README was checked against the names in kernel/src but not compiled in the kernel.
* A stick without a readable serial number that is swapped for an identical one during a port reset would be taken for the same device (very narrow window).
