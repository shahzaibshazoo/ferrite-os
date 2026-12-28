# fe-usb

The USB core and class drivers. It sits on top of a host controller driver (`host::HostController`,
implemented by `fe-xhci`) and has no registers, interrupts or DMA memory of its own.

* Core: root ports and hubs five levels deep, 100 ms debounce, reset, address, descriptors,
  configuration choice, removal at any moment, four attempts for a device that fails.
* Hubs: USB 2 and USB 3, port power, over current, status change endpoint with polling as
  a backup, single and multiple transaction translators.
* HID: a report descriptor parser with boot protocol as the fallback. Keyboards (n key
  rollover, key repeat, lock lights), consumer and system keys, mice (wheel, horizontal wheel,
  eight buttons), absolute pointers, pens and touch screens (one contact).
* Storage: bulk only transport with SCSI, several logical units, removable media, reset
  recovery and port reset, block sizes 512 and 4096 presented as 512.

## Setup

The controller comes from `fe-xhci`. On the Raspberry Pi 4 it is the VL805 behind the PCIe bridge.
These numbers belong to the PCIe and controller drivers and are listed here for reference
(device tree `pi4.dts`): bridge registers at `0xFD50_0000`, outbound window at CPU
`0x6_0000_0000` for PCI address `0xC000_0000`, GIC interrupts 175 (INTA of the slot), 179
(bridge) and 180 (MSI). This crate only needs `wait_event` of the controller to wake when its
interrupt fires.

```rust
use alloc::sync::Arc;
use crate::env::ENV;
use crate::sched::{self, Class};
use crate::sync::RawSpin;
use fe_usb::{Sink, UsbStack, host::HostController};

fn start_usb(host: Arc<dyn HostController>, sink: Arc<dyn Sink>) -> fe_abi::Result<()> {
    let mut stack = UsbStack::<RawSpin>::new(&ENV, host, sink);
    let mut disks = stack.storage_worker().ok_or(fe_abi::Errno::EBUSY)?;
    let leds = stack.leds(); // for setting lock lights from elsewhere
    sched::spawn("[usb]", Class::Fair, move || loop {
        stack.run_once(100_000);
    })?;
    sched::spawn("[usb-disk]", Class::Fair, move || loop {
        disks.run_once(100_000);
    })?;
    Ok(())
}
```

`/proc` text for a device list: keep the slice given to `Sink::devices_changed` and print it
with `fe_usb::write_device_list`.

## Threads

| work | thread |
|---|---|
| ports, hubs, keyboards, pointers | `[usb]`, `UsbStack::run_once` |
| bringing disks up, watching card readers | `[usb-disk]`, `StorageWorker::run_once` |
| reads, writes, flushes | the caller of `BlockDevice` |

Rules for the kernel:

* `input_added`, `input_events`, `input_removed` and `devices_changed` run on `[usb]`. They
  return quickly and never touch a USB disk: a disk may need a port reset, which only `[usb]`
  can do.
* `disk_added` and `disk_removed` run on `[usb-disk]`. Reading the partition table inside
  `disk_added` is fine.
* `BlockDevice` calls come from threads that may sleep, never from interrupt handlers.
* Disks appear some time after start. Code that needs one waits for `disk_added` with a
  time limit. Allow 15 s before going on without it.
* The driver produces key repeat events (value 2, after 500 ms, every 33 ms). Turn it off
  with `set_config` when the compositor repeats keys itself.

## What the controller driver has to do

These follow from how the stack uses `HostController`:

1. `reset_endpoint` is also called on endpoints that are **not halted** (storage reset
   recovery, errors on interrupt endpoints). It has to set the data toggle or sequence number
   to 0 there too. An xHCI Reset Endpoint command alone fails in that state.
2. `bulk_in`, `bulk_out` and `control` that return `Timeout` have cancelled the transfer.
3. `bulk_out` never adds a zero length packet.
4. For a hub, `configure` is called twice, the second time with `HubInfo`, each time followed
   by SET_CONFIGURATION.
5. `interrupt_start` is called again on an endpoint after `reset_endpoint`.
6. `detach` may be called while other threads are inside transfers of that device. It ends
   them, the stack waits at most 2 s before it goes on.
7. The stack cannot send CLEAR_TT_BUFFER to a hub, it does not know the USB address. The
   controller has to, after a failed control or bulk transfer behind a translator.

## QEMU and the board

The code is the same. What differs:

* On the board every low, full and high speed device sits behind the hub inside the VL805
  (2109:3431, four ports, one translator, 100 ms to power good). SuperSpeed devices are on
  root ports.
* In QEMU devices sit on root ports unless a `usb-hub` is added. That hub is full speed,
  has eight ports and reports changes only every 255 ms. QEMU 11.2 runs `usb-kbd` and
  `usb-tablet` at high speed and `usb-storage` at SuperSpeed, so low and full speed paths
  and transaction translators are only exercised on the board.
* QEMU pads short SCSI answers with zeros. Real devices send a short packet or stall.
* QEMU 11.2 accepts these devices on `raspi4b` (checked with `info usb`, no driver ran on
  them). PCIe MSI is not emulated:
  `-device qemu-xhci,msi=off,msix=off -device usb-kbd -device usb-tablet -drive if=none,id=s,format=raw,file=usb.img -device usb-storage,drive=s`

## Limits

* Never run on the board, in QEMU or on `fe-xhci`. Tested against a software bus only.
* No suspend, remote wakeup or isochronous transfers, no UAS (such sticks also offer bulk only).
* No power budget check for bus powered hubs. Root port power cannot be switched.
* Touch screens report one contact. Touch pads work as mice. Game pads are ignored.
* One thread brings up all disks, a device that hangs delays the next one. Reads and writes
  of other disks are not affected.
* A removable medium that reports "medium may have changed" is announced again as a new disk,
  and the old handle returns `Gone`. Most USB sticks call themselves removable, so this also
  applies to a boot stick. A fixed disk keeps its handle when its size is unchanged.
* The thread of `run_once` also does the control transfers. A device that does not answer
  delays keys and pointers by up to 1 s for each transfer while it is being tried.
* An input interface is given up after 10 report errors in a row, until it is plugged in again.
* A device that starts well and then loses its port again and again is set up every time,
  without a limit.
* Disk calls from several threads are served in no fixed order.
* A port given up after over current stays without power, if its hub switched it off, until
  the hub is set up again.
* A key repeats and lock lights toggle in the driver. The keyboard layout is the kernel's or
  the compositor's business.

## Tests

`cargo test -p fe-usb` runs a software bus with timing checks: hubs in hubs, keyboard, mouse
and tablet with the QEMU descriptors, a stick that stalls, sends wrong status, hangs and
vanishes, over current, fuzzed descriptors and a hub that answers with noise. The clock of
the tests runs ten times faster than the real one. `FE_MOCK_LOG=1` prints the driver log.
