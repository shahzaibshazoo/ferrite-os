# fe-pcie, the PCI Express root complex and device discovery

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-pcie`

## Task

Broadcom STB PCIe root complex at 0xFD500000 (size 0x9310). It has one lane, on the real board the VL805 xHCI controller is at bus 1, device 0. In QEMU the model is hw_arm_bcm2838_pcie.c with the root port "pcie.1", where an emulated qemu-xhci is plugged in.
- Bring-up for the BCM2711 from any previous state, including a running one that the boot firmware left behind: bridge and PERST# reset through register 0x9210, SerDes out of IDDQ through 0x4204, MISC_CTRL (SCB access, unsupported request mode, burst size 128 for BCM2711), inbound window: PCI address 0 maps to physical 0, 3 GiB usable, size field as the hardware expects, outbound window: processor 0x6_0000_0000 to PCI 0xC000_0000 with 1 GiB, endian mode, class code of the bridge, spread spectrum optional, interrupts off and cleared, MSI off, legacy interrupt INTA on SPI 143 (GIC 175). PERST# timing as the specification demands (100 ms after the link comes out of reset before the first configuration access, CRS handling), link-up check with time limit, report of speed and width. FreeBSD sys/arm/broadcom/bcm2835/bcm2838_pci.c, OpenBSD and NetBSD, and EDK2 Bcm2711PciHostBridgeLib are permissively licensed references.
- Configuration access: root port registers directly, everything behind it through the index register 0x9000 and the data window 0x8000. Never touch the data window without a link, on hardware that ends in an abort (SError) of the processor. Only device 0 may be addressed on the secondary bus.
- Discovery of the root port and the devices behind it, also a bridge below it if somebody plugs one into the emulator, bus numbers, bridge memory windows, assignment of 32 and 64 bit memory BARs from the window, capability list walk with limits, enabling memory space and bus master, INTx pin to interrupt number with the usual swizzle, power state D0, ASPM off.
- After the reset and before the xHCI driver starts, newer Raspberry Pi 4 boards need the firmware call NOTIFY_XHCI_RESET (mailbox tag 0x00030058 with bus << 20 | device << 15 | function << 12) for the VL805. The caller does that through a closure that you call at the right moment with the device address, with the delays that EDK2 and others use.
- Interface: Pcie::new(env, mmio, window) -> Result, devices() with vendor, device, class, BARs as physical processor addresses with sizes, GIC interrupt number, and safe configuration space access for drivers. A text list for "lspci".
Tests with a model of the root complex registers and configuration space with a bridge and devices, link that never comes up, hostile capability lists and BAR sizes that do not fit.

## Notes for users of this module

Create (thread context, sleeps at least 100 ms, call once before xHCI):
`Pcie::<RawMmio, SpinIrq>::new(env: &'static dyn Env, mmio, Window::BCM2711, notify: &mut dyn FnMut(Bdf) -> bool) -> Result<Pcie, PcieError>`
MMIO: phys 0xFD50_0000 (REGISTERS_PHYS), 0x9310 bytes, device memory.
Closure: `|at| firmware.notify_xhci_reset(at.bus, at.device, at.function).is_ok()` (fe_bcm::Firmware). Called only for 1106:3483 at 01:00.0, with no lock held.
PcieError: BadWindow, LinkDown, NotRootComplex, NoRootPort. All are non-fatal for boot.

Use: `devices() -> &[PciDevice]`, `find_class(CLASS_XHCI) -> Option<&PciDevice>`, `device(Bdf)`, `PciDevice::mem_bar(index) -> Option<(phys, size)>`, fields `irq: Option<u32>`, `vendor_id`, `device_id`, `enabled`, `firmware_version`; `capability(id)`. Also `link()`, `link_up()`, `lspci() -> String` (allocates).
Config: `config_read8/16/32(Bdf, u16)`, `config_write8/16/32(Bdf, u16, value)` -> Result<_, ConfigError>. Writes to bridges and to BARs or ROM are refused.

Pitfalls:
- The kernel must map BAR addresses (0x6_0000_0000 and up) as device memory.
- Devices are already memory and bus master enabled. DmaRegion::phys is the device address unchanged.
- INTx: GIC 175 (A) to 178 (D), level high, shareable. No controller interrupt handler or threads are needed.
- Touch no BAR register if link_up() is false (SError on the board).
- xHCI author: use 32 bit or narrower accesses. The default Mmio::write64 already splits.
- A BAR that does not fit leaves the whole function disabled and mem_bar() returns None.
- With QEMU and nothing on pcie.1, new() takes about 1 s extra.

## Known gaps

* No spread spectrum clocking (device tree has brcm,enable-ssc, the task marked it optional)
* No MSI, I/O space, prefetchable window, expansion ROMs, AER, hot plug, suspend or shutdown
* One outbound window. At most 64 functions, buses up to 31, 8 bridges in a row
* Tested in the kernel in QEMU (`raspi4b`) with `-device qemu-xhci,msi=off,msix=off,id=xhci,bus=pcie.1` (`kernel/src/dev/usb/pcie.rs`, `kernel/tools/test.sh usb`: root port `00:00.0`, xHCI at `01:00.0`, BAR0 in `0x6_0000_0000`, GIC IRQ 175). Bridging with `-device pcie-pci-bridge` and real Raspberry Pi 4 hardware remain untested
* The README kernel example is not compiled. SpinIrq, KERNEL_BASE, env and mailbox are placeholders

## Not checked on hardware

* Nothing has run on a real Raspberry Pi 4
* The driver was not run in QEMU 11.2. QEMU behaviour (registers all ones, link always up, fixed outbound window) is taken from reading hw_arm_bcm2838_pcie.c and is reproduced in the model
* CLKREQ# modes are all cleared (reference clock always on). This is my choice of the most tolerant mode. EDK2, NetBSD and FreeBSD set bit 1 of 0x4204 instead. If the board's link or VL805 misbehaves, try that first
* PERST# is asserted before the bridge reset and RCB bits 7 and 10 are set as OpenBSD does. EDK2 does not set the RCB bits
* Whether the BCM2711 root port advertises CRS software visibility. The driver enables it only if it does, and copes either way
* Whether the video processor accepts NOTIFY_XHCI_RESET at this exact point in the order, and how fast the VL805 version register fills (the driver polls up to 200 ms and only warns)
* That 16 and 8 bit configuration writes work through the data window on the board (Linux and FreeBSD use them)
* The advice to use only 32 bit accesses through the BAR window on the BCM2711 is from general knowledge, not from a checked source
* The model is my own reading of the hardware documentation and reference drivers, so shared misunderstandings would pass the tests

## Remarks of the review

* Nothing has run on a real Raspberry Pi 4. Reset timing, SerDes power up, inbound and outbound windows, CLKREQ mode and the VL805 firmware load are unverified on hardware (QEMU ignores the controller registers).
* All CLKREQ modes are off. If the link or the VL805 misbehaves on the board, try CLKREQ_DEBUG_ENABLE (bit 1 of 0x4204) first, as EDK2 and FreeBSD do.
* Unknown on the board: whether the firmware accepts NOTIFY_XHCI_RESET at this point, how soon VL805 register 0x50 fills, whether the root port offers retry status visibility, and 8/16 bit config writes through the data window.
* Integrator: FreeBSD's driver comments that DMA above 960 MiB (0x3C000000) corrupted data with its settings, although its window differs from ours. Env::dma_alloc only promises below 1 GiB, so keeping the DMA pool below 0x3C000000 is a cheap precaution.
* Integrator: call Pcie::new from a thread (it sleeps over 100 ms, about 1 s with an empty pcie.1 in QEMU), pass a closure that uses fe_bcm::Firmware::notify_xhci_reset, and have INTx handlers clear the source in the device before the GIC end of interrupt. The README has the complete example.
* Not implemented: spread spectrum clocking (the device tree sets brcm,enable-ssc, the task marked it optional), MSI, I/O space, prefetchable window, expansion ROMs, AER, hot plug, suspend.
* Guess that stays unchecked: the README advice to use only 32 bit accesses through the BAR window on the BCM2711.
