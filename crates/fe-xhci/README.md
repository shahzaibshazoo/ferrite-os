# fe-xhci

USB 3 host controller driver (xHCI 1.0 to 1.2) for the VIA VL805 on the Raspberry Pi 4 and for `qemu-xhci`. It implements `fe_usb::host::HostController`. Hubs, keyboards, mice and disks are handled by `fe-usb` on top of it.

## What it does

* Takes the controller from the firmware, halts and resets it, gives it its slots, scratchpad pages, command ring and one event ring, and powers the ports.
* Root hub ports: status, reset, warm reset of hanging SuperSpeed links, power again after an over current.
* Devices: slots, addresses, hubs and transaction translators, control, bulk and interrupt endpoints. 32 and 64 byte contexts.
* Transfers through bounce buffers from a fixed pool. Time limits, stall, babble and transaction errors with retries, `CLEAR_TT_BUFFER` behind a translator.
* A controller that dies is reported (everything returns `Gone`) and restarted once. A second death within a minute is final.

## Set-up by the kernel

The PCIe driver comes first (`fe-pcie`, which also lets the firmware load the VL805). Then, in a thread:

```rust
// `pcie` is the fe_pcie::Pcie made before. SpinIrq is the kernel's spin lock
// that masks interrupts.
let dev = pcie.find_class(fe_pcie::CLASS_XHCI)?;
let (phys, size) = dev.mem_bar(0)?; // 0x6_0000_0000 on the Pi 4, 4 KiB on the VL805
let irq = dev.irq?; // 175 (INTA) on the Pi 4, level triggered, active high
let window = map_device_memory(phys, size);
// SAFETY: `window` maps the whole BAR as device memory and stays mapped.
let regs = unsafe { RawMmio::new(window) };
let xhci = Arc::new(Xhci::<RawMmio, SpinIrq>::new(env, regs, Config::new(size as usize))?);

let handler = xhci.clone();
request_irq(irq, Trigger::Level, move || handler.handle_interrupt());

let mut usb = UsbStack::<SpinIrq>::new(env, xhci.clone(), sink);
let storage = usb.storage_worker();
// One thread: loop { usb.run_once(1_000_000) }. One more for `storage`.
```

`map_device_memory`, `request_irq` and `Trigger` stand for whatever the kernel calls these.

* The driver needs no thread of its own and one interrupt. `handle_interrupt` returns false when the controller did not ask, so the line can be shared.
* `Xhci::new` sleeps (at least 20 ms, a few seconds when the hardware does not answer). An error means no USB, boot goes on.
* `Env::dma_alloc` must honour alignments up to 64 KiB. The driver takes about 0.6 MiB at start (24 bounce buffers of 16 KiB, rings, scratchpads) and 8 KiB per endpoint of every device.
* `Env::block_on` and `notify` should really sleep and wake. The condition passed to `block_on` takes the driver's lock. `notify` is never called with that lock held.
* `Env::log` can be called from the interrupt handler (only when the controller dies or its event ring overflows).
* A lost interrupt costs up to 10 ms per wait, waits look at the event ring themselves.
* `Xhci::stop` halts the controller before a shutdown or restart of the machine.

## QEMU and the board

The code is the same. No setting tells them apart.

| | Raspberry Pi 4 | QEMU 11.2 `raspi4b` |
|---|---|---|
| PCI ID | 1106:3483 | 1b36:000d |
| Ports | 1 is USB 2, 2 to 5 are USB 3 | 1 to 4 are USB 3, 5 to 8 are USB 2 |
| Low, full, high speed devices | behind a hub inside the VL805 (one translator) | directly on a root port |
| Scratchpad pages | 31 expected | none |
| Port power switching | expected | no |

QEMU options: `-device qemu-xhci,id=xhci,bus=pcie.1,msi=off,msix=off -device usb-kbd,bus=xhci.0`.

Workarounds for the VL805, always on because they do no harm elsewhere:

* Zero filled memory behind every ring, the controller reads ahead past the end.
* The driver keeps its own dequeue cycle state and never sets a dequeue pointer to a link TRB.
* Full speed transfers directly behind the internal hub are not started in microframe 0 (old firmware).
* No bursts on SuperSpeed bulk OUT endpoints behind a hub, and every TRB but the last of a transfer is a multiple of the packet size.

## Tests

* `cargo test -p fe-xhci` runs the driver against a software controller in `tests/xhci` that walks rings and contexts in memory, takes its time, fails on request and complains about misuse.
* `FE_QEMU=/path/to/qemu-system-aarch64 cargo test -p fe-xhci --test qemu -- --ignored` runs it against the real `qemu-xhci` through the qtest protocol, without a guest: enumeration, 80 MiB of disk traffic, keyboard reports, a mouse behind a hub, unplugging, and the level of the INTx line at the interrupt controller. It needs Linux and writes a 16 MiB image below the target directory.

## Limits

* Interrupter 0 with INTx only, no MSI.
* No isochronous endpoints (they are left out of a configuration), no streams, so no UAS.
* No suspend, no link power management.
* One transfer at a time per endpoint, at most 128 KiB per transfer descriptor. Longer bulk transfers are split.
* Interrupt reports up to 4096 bytes, 16 are kept per endpoint.
* At most 32 devices by default (`Config::max_slots`), 64 root ports, 256 scratchpad pages.

## Not verified

Nothing has run on a real VL805. In particular the following rests on documents and on other drivers only: the firmware hand-over, port power and reset timing, all VL805 workarounds, error recovery after real transaction errors and babble, `CLEAR_TT_BUFFER` behind the internal hub, warm reset, over current, the restart of a dead controller and 64 byte contexts.
