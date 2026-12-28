# fe-pcie

Driver for the PCI Express root complex of the BCM2711 (Raspberry Pi 4) and
discovery of the functions behind it. One lane, Gen 2. On the board the only
device is the VL805 USB 3 controller at bus 1, device 0.

## What it does

* Takes the controller from any state (power on, in reset, or left running by
  the boot firmware) through bridge reset, PERST#, SerDes power up, the inbound
  and outbound windows and link training. MSI off, controller interrupts masked.
* Finds the root port, the devices behind it and bridges or switches below it,
  numbers the buses, assigns 32 and 64 bit memory BARs, sets bridge windows,
  power state D0, ASPM off, MSI and MSI-X off.
* Enables memory space and bus mastering and computes the INTx interrupt.
* Calls back for the VL805 firmware load before any driver starts.

## Setup in the kernel

```rust
use fe_bcm::Firmware; // for notify_xhci_reset
use fe_hal::RawMmio;
use fe_pcie::{CLASS_XHCI, Pcie, REGISTERS_PHYS, Window};

// REGISTERS_PHYS = 0xFD50_0000, REGISTERS_SIZE = 0x9310, mapped as device memory.
// `env`, `mailbox` (fe_bcm::Mailbox), `SpinIrq` and KERNEL_BASE are the kernel's.
// SAFETY: the whole register block is mapped as device memory at this address.
let regs = unsafe { RawMmio::new(KERNEL_BASE + REGISTERS_PHYS as usize) };

// From a thread. Sleeps for at least 100 ms.
let pcie = Pcie::<RawMmio, SpinIrq>::new(env, regs, Window::BCM2711, &mut |at| {
    mailbox.notify_xhci_reset(at.bus, at.device, at.function).is_ok()
})?;

if let Some(usb) = pcie.find_class(CLASS_XHCI)
    && let Some((phys, size)) = usb.mem_bar(0)
    && let Some(irq) = usb.irq
{
    // Map `phys` (0x6_0000_0000 on the Pi 4), `size` bytes, as device memory.
    // Connect `irq` (175 on the Pi 4) in the GIC as level triggered, active high.
}
```

`Window::BCM2711` is processor address `0x6_0000_0000` to PCI address
`0xC000_0000`, 1 GiB. Devices see physical memory at the same PCI address (the
inbound window starts at 0), so a `DmaRegion::phys` value is used as it is.

The controller's own interrupts (GIC 179 and 180) are not used. INTA to INTD
are GIC 175 to 178 and need nothing enabled here.

## Drivers

* `pcie.config_read32(address, offset)` and friends reach configuration space.
  Only discovered functions can be addressed. Writes go to endpoints only and
  not to their BARs.
* Do not access registers behind a BAR when `pcie.link_up()` is false. On the
  board that ends in an SError.
* Use 32 bit accesses (or smaller) through the BAR window. The default
  `Mmio::write64` of `fe-hal` already does two 32 bit accesses.
* INTx is level triggered and can be shared, between functions and across
  bridges. A handler has to clear the source in the device before the end of
  interrupt in the GIC, or the interrupt comes again at once. Functions are
  handed over with INTx allowed. After the reset on the board none of them
  raises it until a driver tells it to.
* The `config_*` methods may be called from several cores. The firmware call
  uses the configuration window too. `new` makes it before any driver runs. A
  kernel that sends it again later has to keep configuration access quiet
  meanwhile.

`pcie.lspci()` returns the text list.

## Board and emulator

The code path is the same. What differs is what the other side does.

| | Raspberry Pi 4 | QEMU 11.2 `raspi4b` |
|---|---|---|
| registers after start | reset values | all ones |
| link status | real | always up, also with nothing plugged in |
| reset and settle times | required | no effect |
| outbound window | what the driver programs | fixed at the Pi 4 values |
| inbound window | what the driver programs | not modelled |
| device | VL805, 1106:3483 | `-device qemu-xhci,bus=pcie.1`, 1b36:000d |
| link status text | 5.0 GT/s x1 expected | 2.5 GT/s x1 |
| firmware call | made | not made, the device is not a VL805 |

With nothing plugged into the emulator, start takes about one second longer,
because a link that is up promises a device and the driver waits for it.

### What ran in the emulator

A small bare metal program (not part of this crate) called `new` twice in a row
with the driver as it is here, then ran an xHCI No Op command through the BAR it
was given. The command and its event went through device DMA, and the interrupt
line that became pending in the GIC was the one in `PciDevice::irq`. This
passed with `qemu-xhci` on `pcie.1`, with two functions in one slot, with
devices behind `pcie-pci-bridge`, and behind a `pci-bridge` below that one.
Across these runs all four lines, INTA to INTD, came up as computed. An empty
`pcie.1` and a virtio network card with an NVMe disk were discovered and listed.
A PCIe switch (`x3130-upstream`) cannot be plugged into `raspi4b`, it needs MSI.

## Limits

* One outbound window. No I/O space, no prefetchable window (prefetchable BARs
  are placed in the normal window), no expansion ROMs.
* A bridge whose own BAR does not fit stays off, with everything behind it.
* At most 64 functions, 31 buses and 8 bridges in a row. No hot plug.
* A function with a memory BAR that does not fit is left disabled as a whole.
* No MSI, no spread spectrum clocking, no error reporting (AER), no suspend.
* All CLKREQ# modes are off, the reference clock always runs. EDK2, NetBSD and
  FreeBSD instead set `CLKREQ_DEBUG_ENABLE` (bit 1 of register 0x4204).
* There is no official register documentation. Offsets come from EDK2, NetBSD,
  OpenBSD and FreeBSD and are named in `src/regs.rs`.

## Not verified, or a choice that may need changing

* The driver has not run on a real Raspberry Pi 4.
* If the link or the VL805 misbehaves there, try `CLKREQ_DEBUG_ENABLE` first.
* Whether the firmware accepts `NOTIFY_XHCI_RESET` at this point of the start,
  and how soon the VL805 version register fills afterwards.
* Whether the root port of the BCM2711 offers to show retry status. The driver
  works with and without.
* 8 and 16 bit configuration writes through the data window on the board. Other
  drivers use them.
* The advice to use only 32 bit accesses through the BAR window is general
  knowledge about this chip, not checked against a source.

## Tests

`cargo test -p fe-pcie` runs the driver against a model of the controller and
its devices (`src/model.rs`) that decodes windows and bus numbers on its own,
checks reset timing and records every access that would abort on the board. The
model was written from the same reference drivers as the code, so a shared
misunderstanding would pass.
