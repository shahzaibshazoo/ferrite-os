//! Register offsets and bits of the BCM2711 root complex and of PCI
//! configuration space.
//!
//! Broadcom publishes no register manual for this block. Offsets and bits come
//! from permissively licensed drivers, named here as:
//!
//! * EDK2: edk2-platforms, `Silicon/Broadcom/Bcm27xx`, `Bcm2711.h` and
//!   `Bcm2711PciHostBridgeLibConstructor.c` (BSD-2-Clause-Patent)
//! * NetBSD: `sys/arch/arm/broadcom/bcm2838_pcie.[ch]` (BSD-2-Clause)
//! * OpenBSD: `sys/dev/fdt/bcm2711_pcie.c` (ISC)
//! * FreeBSD: `sys/arm/broadcom/bcm2835/bcm2838_pci.c` (ISC)
//!
//! Standard registers are from the PCI Local Bus, PCI-to-PCI Bridge, PCI Power
//! Management and PCI Express Base specifications.

/// Root port configuration space: endian mode of the inbound windows (EDK2).
pub const RC_VENDOR_SPECIFIC_REG1: usize = 0x0188;
/// Endian mode of inbound window 2, zero is little endian (EDK2, mask 0xC).
pub const ENDIAN_MODE_BAR2: u32 = 0x3 << 2;
/// The class code the root port shows in its header (EDK2, NetBSD).
pub const RC_ID_VAL3: usize = 0x043c;
pub const CLASS_CODE_MASK: u32 = 0x00FF_FFFF;
pub const CLASS_PCI_BRIDGE: u32 = 0x06_0400;

/// (OpenBSD, NetBSD)
pub const MISC_CTRL: usize = 0x4008;
pub const MISC_RCB_64B_MODE: u32 = 1 << 7;
pub const MISC_RCB_MPS_MODE: u32 = 1 << 10;
pub const MISC_SCB_ACCESS_EN: u32 = 1 << 12;
/// Failed configuration reads return all ones instead of a bus error.
pub const MISC_CFG_READ_UR_MODE: u32 = 1 << 13;
/// Zero is 128 bytes on the BCM2711 (EDK2 `BURST_SIZE_128`, OpenBSD).
pub const MISC_MAX_BURST_SIZE: u32 = 0x3 << 20;
pub const MISC_SCB0_SIZE: u32 = 0x1F << 27;
pub const MISC_SCB0_SIZE_SHIFT: u32 = 27;

/// Outbound window 0: PCI address.
pub const WIN0_PCI_LO: usize = 0x400c;
pub const WIN0_PCI_HI: usize = 0x4010;
/// Outbound window 0: processor base in bits 15:4 and limit in bits 31:20,
/// both as address bits 31:20 (FreeBSD `encode_cpu_window_low`).
pub const WIN0_CPU_BASE_LIMIT: usize = 0x4070;
/// Processor address bits 39:32 of base and limit.
pub const WIN0_CPU_BASE_HI: usize = 0x4080;
pub const WIN0_CPU_LIMIT_HI: usize = 0x4084;

/// Inbound windows. Only number 2 reaches memory (EDK2).
pub const RC_BAR1_LO: usize = 0x402c;
pub const RC_BAR1_HI: usize = 0x4030;
pub const RC_BAR2_LO: usize = 0x4034;
pub const RC_BAR2_HI: usize = 0x4038;
pub const RC_BAR3_LO: usize = 0x403c;
pub const RC_BAR3_HI: usize = 0x4040;
/// Size field of an inbound window of `2^log2` bytes: `log2 - 15`
/// (EDK2: 4 GiB is 0x11, FreeBSD `REG_VALUE_DMA_WINDOW_LOW`).
pub const INBOUND_SIZE_4GIB: u32 = 32 - 15;

/// Bit 0 enables the MSI target address (OpenBSD, FreeBSD).
pub const MSI_BAR_CONFIG_LO: usize = 0x4044;

/// (NetBSD, EDK2)
pub const PCIE_STATUS: usize = 0x4068;
pub const STATUS_PHYLINKUP: u32 = 1 << 4;
pub const STATUS_DL_ACTIVE: u32 = 1 << 5;
pub const STATUS_RC_MODE: u32 = 1 << 7;
pub const REVISION: usize = 0x406c;

/// (NetBSD, OpenBSD)
pub const HARD_DEBUG: usize = 0x4204;
pub const HARD_DEBUG_CLKREQ_DEBUG_ENABLE: u32 = 1 << 1;
pub const HARD_DEBUG_REFCLK_OVRD_ENABLE: u32 = 1 << 16;
pub const HARD_DEBUG_REFCLK_OVRD_OUT: u32 = 1 << 20;
pub const HARD_DEBUG_L1SS_ENABLE: u32 = 1 << 21;
pub const HARD_DEBUG_SERDES_IDDQ: u32 = 1 << 27;

/// Interrupt controller of the root complex itself (EDK2, NetBSD). INTx does
/// not pass through it, it goes straight to the GIC.
pub const INTR2_CPU_CLR: usize = 0x4308;
pub const INTR2_CPU_MASK_SET: usize = 0x4310;
/// Interrupt controller for MSI (NetBSD, FreeBSD).
pub const MSI_INTR2_CLR: usize = 0x4508;
pub const MSI_INTR2_MASK_SET: usize = 0x4510;

/// 4 KiB window into the configuration space selected by `EXT_CFG_INDEX`.
pub const EXT_CFG_DATA: usize = 0x8000;
pub const EXT_CFG_INDEX: usize = 0x9000;

/// Resets (EDK2, NetBSD, OpenBSD).
pub const RGR1_SW_INIT_1: usize = 0x9210;
pub const SW_INIT_PERST: u32 = 1 << 0;
pub const SW_INIT_BRIDGE: u32 = 1 << 1;

// Configuration space header.
pub const CFG_ID: u16 = 0x00;
pub const CFG_COMMAND: u16 = 0x04;
pub const CFG_STATUS: u16 = 0x06;
pub const CFG_CLASS_REVISION: u16 = 0x08;
pub const CFG_HEADER_TYPE: u16 = 0x0E;
pub const CFG_BAR0: u16 = 0x10;
pub const CFG_BUS_NUMBERS: u16 = 0x18;
pub const CFG_IO_BASE_LIMIT: u16 = 0x1C;
pub const CFG_MEM_BASE: u16 = 0x20;
pub const CFG_MEM_LIMIT: u16 = 0x22;
pub const CFG_PREF_BASE_LIMIT: u16 = 0x24;
pub const CFG_PREF_BASE_HI: u16 = 0x28;
pub const CFG_PREF_LIMIT_HI: u16 = 0x2C;
pub const CFG_SUBSYSTEM: u16 = 0x2C;
pub const CFG_IO_HI: u16 = 0x30;
pub const CFG_ROM: u16 = 0x30;
pub const CFG_CAP_PTR: u16 = 0x34;
pub const CFG_BRIDGE_ROM: u16 = 0x38;
pub const CFG_INTERRUPT_PIN: u16 = 0x3D;
pub const CFG_BRIDGE_CONTROL: u16 = 0x3E;

pub const COMMAND_MEMORY: u16 = 1 << 1;
pub const COMMAND_BUS_MASTER: u16 = 1 << 2;
pub const STATUS_CAP_LIST: u16 = 1 << 4;

pub const CAP_POWER: u8 = 0x01;
pub const CAP_MSI: u8 = 0x05;
pub const CAP_PCIE: u8 = 0x10;
pub const CAP_MSIX: u8 = 0x11;

// Offsets inside the PCI Express capability.
pub const EXP_FLAGS: u16 = 0x02;
pub const EXP_LINK_CONTROL: u16 = 0x10;
pub const EXP_LINK_STATUS: u16 = 0x12;
pub const EXP_ROOT_CONTROL: u16 = 0x1C;
pub const EXP_ROOT_CAPABILITIES: u16 = 0x1E;
pub const EXP_TYPE_ROOT_PORT: u8 = 4;
pub const EXP_TYPE_DOWNSTREAM_PORT: u8 = 6;
pub const LINK_CONTROL_ASPM: u16 = 0x3;
/// CRS software visibility, the same bit in capabilities (bit 0) and control (bit 4).
pub const ROOT_CAP_CRS_VISIBILITY: u16 = 1 << 0;
pub const ROOT_CONTROL_CRS_VISIBILITY: u16 = 1 << 4;

/// VIA VL805, the USB 3 controller of the Raspberry Pi 4.
pub const VENDOR_VIA: u16 = 0x1106;
pub const DEVICE_VL805: u16 = 0x3483;
/// Firmware version, zero until the controller has its firmware
/// (FreeBSD `bcm2838_xhci.c`, `VL805_FIRMWARE_REG`).
pub const VL805_FIRMWARE_VERSION: u16 = 0x50;
