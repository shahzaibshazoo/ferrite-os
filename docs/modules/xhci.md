# fe-xhci, USB 3 host controller

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-xhci`
* Builds on: [pcie](pcie.md)

## Task

Implements trait HostController from crates/fe-usb/src/host.rs on top of an Mmio window (BAR 0) and Env. The USB core is written at the same time by somebody else against the same trait. Report problems with that interface instead of changing it. Two controllers matter: VIA VL805 on the real board and qemu-xhci in the emulator, both with a legacy level triggered INTx interrupt (no MSI).
- eXtensible Host Controller Interface specification 1.2: ownership hand-over from firmware (extended capability), halt, reset with time limits, page size, slots, DCBAA, scratchpad buffers, command ring, one event ring with segment table, interrupter with moderation, port power, supported protocol capabilities (which ports are USB 2 and USB 3), 32 and 64 byte contexts, run.
- Slots and endpoints: enable slot, address device with the topology data (route string, root port, speed, transaction translator), evaluate context for the packet size of the control endpoint, configure endpoint for bulk, interrupt with the right interval calculation for each speed, SuperSpeed burst, hub flag with ports and think time, stop endpoint, reset endpoint, set dequeue pointer, disable slot.
- Transfers: control with setup, data and status stages, bulk with bounce buffers in DMA memory from a bounded pool (split into TRBs that do not cross 64 KiB, chain, short packets with the right residue also when a transfer has several TRBs), several transfers under way on different endpoints from different threads, interrupt endpoints that are kept filled. Time-outs stop the endpoint, take the transfer off the ring safely and leave the endpoint usable. Babble, transaction errors with a few retries, stall handling, and what the specification says about the dequeue pointer after each of them.
- Known behaviour of the VL805: it may read a few TRBs beyond the end of a ring segment, so the memory after every ring must be harmless and allocated. The dequeue pointer cycle state that it writes back after stopping an endpoint can be wrong, so keep your own. Check public errata lists and the quirk lists of other systems for more, and note the source.
- Interrupt handler: acknowledge status and interrupter, move the event ring, complete waiting transfers, notify waiters, no allocation. Level triggered lines need the acknowledge before the handler returns. Works also when an interrupt is lost: waits check the event ring themselves after a while.
- Memory ordering: Env::dma_wmb before the cycle bit is given to the controller and before the doorbell, dma_rmb after the cycle bit of an event has been seen. DMA memory is uncached, so avoid reading it back more than needed.
- wait_event as described in the trait. Port status and reset for USB 2 and USB 3 ports with the timing of the USB specifications, warm reset for ports that hang.
- Controller death (host system error, halted by itself) is found, reported as Gone and repaired by one restart attempt.
Tests with a software model of an xHCI controller in the test directory that really walks the rings in memory (commands, contexts, transfers against simple virtual devices, short packets, stalls, events with the producer cycle state, ring wrap-around with link TRBs). The model reads the register layout from the specification, not from your driver's constants, so that mistakes show up. The emulator's behaviour can be read in the QEMU project (hw/usb/hcd-xhci.c, GPL, only to confirm behaviour).

## Notes for users of this module

Create in thread context after fe_pcie::Pcie::new (which triggers the VL805 firmware load): `dev = pcie.find_class(CLASS_XHCI)`, `(phys, size) = dev.mem_bar(0)`, `irq = dev.irq` (175 on Pi 4). Map the BAR as device memory.

`Xhci::<RawMmio, SpinIrq>::new(env: &'static dyn Env, unsafe { RawMmio::new(virt) }, Config::new(size as usize)) -> Result<Self, XhciError>`. XhciError is NotPresent, BadRegisters, Unsupported, ResetTimeout, StartFailed or NoMemory. All are non-fatal for boot.

Wrap in Arc, register `handle_interrupt(&self) -> bool` (level high, shareable, false means not ours), then `UsbStack::<SpinIrq>::new(env, arc, sink)`. No driver threads. Also `info()`, `is_alive()`, `stop()` (call before reboot or power off). Config fields: window_len, max_slots (32), bounce_blocks (24 x 16 KiB), moderation (160, 40 us).

Pitfalls:
- dma_alloc must honour page and ring alignment (16 KiB used, 64 KiB at most). About 0.6 MiB at start, more per device.
- block_on/notify must really sleep and wake. The block_on condition takes driver locks. notify is never called with them held.
- env.log may be called from the interrupt handler.
- SpinLock must mask interrupts, since handle_interrupt takes it.
- port_status and clear_port_changes belong on one thread: clear acknowledges only what the last status saw.
- A lost interrupt costs up to 10 ms per wait.

QEMU: `-device qemu-xhci,id=xhci,bus=pcie.1,msi=off,msix=off`. Its ports 1-4 are USB 3, 5-8 USB 2.

Real-QEMU test: `FE_QEMU=$FERRITE_BUILD/bin/qemu-pi4 cargo test -p fe-xhci --test qemu -- --ignored`.

## Known gaps

* No isochronous endpoints (skipped during configure)
* No streams, so no UAS
* No MSI, only interrupter 0
* No suspend or link power management
* One transfer at a time per endpoint
* A dead controller is restarted at most once per 60 s, a second death within that time is final
* A bulk transfer that times out returns only Timeout, data already moved is not reported (the trait has no way to report it)
* Booted inside the kernel in QEMU (`raspi4b`) with `fe-pcie`, GIC IRQ 175, and `fe-usb` (`kernel/src/dev/usb/`, tested by `kernel/tools/test.sh usb`). Still untested on a real Raspberry Pi 4 VL805
* The QEMU test is ignored by default because it needs FE_QEMU and Linux
* fe-abi is listed in Cargo.toml but unused
* Specification and reference downloads remain in $FERRITE_BUILD/target/xhci/tmp/ref

## Not checked on hardware

* Nothing has run on a real VL805: firmware hand-over, reset and port power timing, scratchpad count (31 assumed likely), port layout (port 1 USB 2 with internal hub, 2-5 USB 3)
* All VL805 workarounds are applied from other systems' quirk lists and exercised only in the software model
* The up to 500 ms wait in new() for the VL805 to answer after its firmware load is a guess
* Recovery from real transaction errors, babble, stalls behind the internal hub and CLEAR_TT_BUFFER field encoding (model only)
* Warm reset of hung links, over current and power restore, command abort, controller death and restart, 64 byte contexts (model only, QEMU does not produce them)
* The QEMU test drives real qemu-xhci over qtest with its own minimal PCIe setup and Env. It does not go through fe-pcie, fe-usb or the kernel, and QEMU has no realistic timing
* DMA ordering and cache behaviour on the Cortex-A72 depend on the kernel's Env implementation

## Remarks on the contract

* EndpointConfig has no wBytesPerInterval from the SuperSpeed companion descriptor, so the max ESIT payload of SuperSpeed interrupt endpoints is taken as max_packet * (max_burst + 1), which can over-reserve bandwidth
* The controller is not told the interface class, so the VL805 SuperSpeed bulk OUT burst workaround applies to every such endpoint behind a hub, not only to mass storage (slower, but safe)
* clear_port_changes takes no mask. The driver acknowledges only the change bits seen by the last port_status, so both should be called from the same thread
* DeviceId is the slot number and is reused after detach or a controller restart. Callers must drop an id once they see Gone or call detach
* HostController has no shutdown method, the kernel has to call Xhci::stop on the concrete type
