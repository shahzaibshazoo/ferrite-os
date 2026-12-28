//! Register offsets and bits of the SD Host Controller Standard Specification 3.00,
//! register map. The same layout is described for the Arasan block in "BCM2835 ARM
//! Peripherals", chapter 5, and in FreeBSD `sys/dev/sdhci/sdhci.h`.
//!
//! All offsets are of whole 32 bit words. The Arasan block ignores the low two
//! address bits ("BCM2835 ARM Peripherals", chapter 5, "Registers"), and the
//! BCM2711 glue of other systems uses 32 bit access for EMMC2 as well, so the
//! driver never does narrower accesses.

/// Block size in bits 0 to 11, block count in bits 16 to 31.
pub const BLOCK: usize = 0x04;
pub const ARGUMENT: usize = 0x08;
/// Transfer mode in the low half, command in the high half. The write issues the command.
pub const COMMAND: usize = 0x0C;
pub const RESPONSE: usize = 0x10;
pub const DATA: usize = 0x20;
pub const PRESENT: usize = 0x24;
/// Host control 1, power control, block gap control, wake up control.
pub const HOST_CONTROL: usize = 0x28;
/// Clock control, data timeout, software reset.
pub const CLOCK_CONTROL: usize = 0x2C;
pub const INT_STATUS: usize = 0x30;
pub const INT_STATUS_ENABLE: usize = 0x34;
pub const INT_SIGNAL_ENABLE: usize = 0x38;
/// Slot interrupt status in the low half, host controller version in the high half.
pub const VERSION: usize = 0xFC;

// Transfer mode.
pub const TM_BLOCK_COUNT: u32 = 1 << 1;
pub const TM_AUTO_CMD12: u32 = 1 << 2;
pub const TM_READ: u32 = 1 << 4;
pub const TM_MULTI: u32 = 1 << 5;

// Command register, already shifted into the high half.
pub const RSP_136: u32 = 1 << 16;
pub const RSP_48: u32 = 2 << 16;
pub const RSP_48_BUSY: u32 = 3 << 16;
pub const RSP_CHECK_CRC: u32 = 1 << 19;
pub const RSP_CHECK_INDEX: u32 = 1 << 20;
pub const CMD_HAS_DATA: u32 = 1 << 21;
pub const CMD_ABORT: u32 = 3 << 22;
pub const CMD_INDEX_SHIFT: u32 = 24;

// Present state.
pub const PRESENT_CMD_INHIBIT: u32 = 1 << 0;
pub const PRESENT_DAT_INHIBIT: u32 = 1 << 1;
/// Level of the write protect pin, 1 means writing is allowed.
pub const PRESENT_WRITE_ENABLED: u32 = 1 << 19;

// Host control.
pub const HOST_4BIT: u32 = 1 << 1;
pub const HOST_HIGH_SPEED: u32 = 1 << 2;
/// Bus power on at 3.3 V, in the power control byte.
pub const HOST_POWER_3V3: u32 = 0x0F << 8;

// Clock control word.
pub const CLOCK_INTERNAL_ENABLE: u32 = 1 << 0;
pub const CLOCK_STABLE: u32 = 1 << 1;
pub const CLOCK_SD_ENABLE: u32 = 1 << 2;
/// Longest data timeout, TMCLK * 2^27.
pub const CLOCK_DATA_TIMEOUT_MAX: u32 = 0x0E << 16;
pub const RESET_ALL: u32 = 1 << 24;
pub const RESET_CMD: u32 = 1 << 25;
pub const RESET_DAT: u32 = 1 << 26;
pub const RESET_MASK: u32 = RESET_ALL | RESET_CMD | RESET_DAT;

// Interrupt status, normal in the low half, error in the high half.
pub const INT_COMMAND_DONE: u32 = 1 << 0;
pub const INT_TRANSFER_DONE: u32 = 1 << 1;
pub const INT_WRITE_READY: u32 = 1 << 4;
pub const INT_READ_READY: u32 = 1 << 5;
pub const INT_CMD_TIMEOUT: u32 = 1 << 16;
pub const INT_CMD_CRC: u32 = 1 << 17;
pub const INT_CMD_END_BIT: u32 = 1 << 18;
pub const INT_CMD_INDEX: u32 = 1 << 19;
pub const INT_DATA_TIMEOUT: u32 = 1 << 20;
pub const INT_DATA_CRC: u32 = 1 << 21;
pub const INT_DATA_END_BIT: u32 = 1 << 22;
pub const INT_AUTO_CMD: u32 = 1 << 24;

pub const INT_CMD_ERRORS: u32 = INT_CMD_TIMEOUT | INT_CMD_CRC | INT_CMD_END_BIT | INT_CMD_INDEX;
pub const INT_ALL_ERRORS: u32 = 0xFFFF_0000;
/// Every status bit the driver asks the controller to record.
pub const INT_USED: u32 = INT_COMMAND_DONE
    | INT_TRANSFER_DONE
    | INT_WRITE_READY
    | INT_READ_READY
    | INT_CMD_ERRORS
    | INT_DATA_TIMEOUT
    | INT_DATA_CRC
    | INT_DATA_END_BIT
    | INT_AUTO_CMD;
