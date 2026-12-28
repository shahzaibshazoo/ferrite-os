//! Register offsets and bits. Section numbers are those of the eXtensible Host
//! Controller Interface specification, revision 1.2b.

// Capability registers, 5.3.
/// CAPLENGTH in bits 7:0, HCIVERSION in bits 31:16.
pub const CAPLENGTH: usize = 0x00;
pub const HCSPARAMS1: usize = 0x04;
pub const HCSPARAMS2: usize = 0x08;
pub const HCCPARAMS1: usize = 0x10;
pub const DBOFF: usize = 0x14;
pub const RTSOFF: usize = 0x18;

pub const HCC1_AC64: u32 = 1 << 0;
pub const HCC1_CSZ: u32 = 1 << 2;
pub const HCC1_PPC: u32 = 1 << 3;

// Operational registers, offsets from CAPLENGTH, 5.4.
pub const USBCMD: usize = 0x00;
pub const USBSTS: usize = 0x04;
pub const PAGESIZE: usize = 0x08;
pub const CRCR: usize = 0x18;
pub const DCBAAP: usize = 0x30;
pub const CONFIG: usize = 0x38;
pub const PORTSC: usize = 0x400;
pub const PORT_STRIDE: usize = 0x10;

pub const CMD_RUN: u32 = 1 << 0;
pub const CMD_HCRST: u32 = 1 << 1;
pub const CMD_INTE: u32 = 1 << 2;

pub const STS_HCH: u32 = 1 << 0;
pub const STS_HSE: u32 = 1 << 2;
pub const STS_EINT: u32 = 1 << 3;
pub const STS_PCD: u32 = 1 << 4;
pub const STS_CNR: u32 = 1 << 11;
pub const STS_HCE: u32 = 1 << 12;

pub const CRCR_RCS: u32 = 1 << 0;
pub const CRCR_CA: u32 = 1 << 2;
pub const CRCR_CRR: u32 = 1 << 3;

// PORTSC, 5.4.8. Most bits are either "write 1 to clear" or "write 1 to act",
// so a register value must never be written back as it was read.
pub const PORT_CCS: u32 = 1 << 0;
pub const PORT_PED: u32 = 1 << 1;
pub const PORT_OCA: u32 = 1 << 3;
pub const PORT_PR: u32 = 1 << 4;
pub const PORT_PLS_SHIFT: u32 = 5;
pub const PORT_PP: u32 = 1 << 9;
pub const PORT_SPEED_SHIFT: u32 = 10;
pub const PORT_CSC: u32 = 1 << 17;
pub const PORT_PEC: u32 = 1 << 18;
pub const PORT_WRC: u32 = 1 << 19;
pub const PORT_OCC: u32 = 1 << 20;
pub const PORT_PRC: u32 = 1 << 21;
pub const PORT_PLC: u32 = 1 << 22;
pub const PORT_CEC: u32 = 1 << 23;
pub const PORT_WPR: u32 = 1 << 31;
pub const PORT_CHANGES: u32 =
    PORT_CSC | PORT_PEC | PORT_WRC | PORT_OCC | PORT_PRC | PORT_PLC | PORT_CEC;
/// Bits that keep their value when written back: power, indicator and wake enables.
pub const PORT_KEEP: u32 = PORT_PP | (3 << 14) | (7 << 25);

pub const PLS_INACTIVE: u32 = 6;
pub const PLS_COMPLIANCE: u32 = 10;

// Runtime registers, offsets from RTSOFF, 5.5. Only interrupter 0 is used, the only
// one that works with a level triggered INTx line.
pub const IMAN: usize = 0x20;
pub const IMOD: usize = 0x24;
pub const ERSTSZ: usize = 0x28;
pub const ERSTBA: usize = 0x30;
pub const ERDP: usize = 0x38;
pub const IMAN_IP: u32 = 1 << 0;
pub const IMAN_IE: u32 = 1 << 1;
pub const ERDP_EHB: u64 = 1 << 3;

// Extended capabilities, 7.
pub const XCAP_LEGACY: u32 = 1;
pub const XCAP_PROTOCOL: u32 = 2;
pub const LEGACY_BIOS_OWNED: u32 = 1 << 16;
pub const LEGACY_OS_OWNED: u32 = 1 << 24;
/// SMI enable bits of USBLEGCTLSTS, 7.1.2.
pub const LEGACY_SMI_ENABLES: u32 = (1 << 0) | (1 << 4) | (7 << 13);
/// SMI status bits of USBLEGCTLSTS that are cleared by writing 1.
pub const LEGACY_SMI_EVENTS: u32 = 7 << 29;
