//! Card identification and the card registers.
//!
//! Command numbers, arguments and register layouts follow the SD Physical Layer
//! Simplified Specification (chapters 4 and 5). Card status bits are as in
//! FreeBSD `sys/dev/mmc/mmcreg.h`.

use core::sync::atomic::Ordering;

use fe_hal::{Level, Mmio, RawMutex, wait_until};

use crate::host::{DataPhase, Fault, Host, Response};
use crate::regs::{PRESENT, PRESENT_WRITE_ENABLED, TM_READ};
use crate::{CardInfo, CardKind, SdError};

const GO_IDLE_STATE: u8 = 0;
const ALL_SEND_CID: u8 = 2;
const SEND_RELATIVE_ADDR: u8 = 3;
const SWITCH_FUNC: u8 = 6;
const SELECT_CARD: u8 = 7;
const SEND_IF_COND: u8 = 8;
const SEND_CSD: u8 = 9;
pub(crate) const STOP_TRANSMISSION: u8 = 12;
const SEND_STATUS: u8 = 13;
const SET_BLOCKLEN: u8 = 16;
pub(crate) const READ_SINGLE_BLOCK: u8 = 17;
pub(crate) const READ_MULTIPLE_BLOCK: u8 = 18;
pub(crate) const SET_BLOCK_COUNT: u8 = 23;
pub(crate) const WRITE_BLOCK: u8 = 24;
pub(crate) const WRITE_MULTIPLE_BLOCK: u8 = 25;
const APP_CMD: u8 = 55;
const ACMD_SET_BUS_WIDTH: u8 = 6;
const ACMD_SEND_OP_COND: u8 = 41;
const ACMD_SEND_SCR: u8 = 51;

/// CMD8 argument: 2.7 to 3.6 V and the check pattern 0xAA.
const IF_COND: u32 = 0x1AA;
/// Voltage window 2.7 to 3.6 V in the OCR.
const OCR_VOLTAGES: u32 = 0x00FF_8000;
/// In ACMD41 the host can use block addresses, in the answer the card does.
const OCR_HIGH_CAPACITY: u32 = 1 << 30;
const OCR_POWERED_UP: u32 = 1 << 31;

/// Expected from the stop command of a transfer that ends on the last block.
pub(crate) const STATUS_OUT_OF_RANGE: u32 = 1 << 31;
pub(crate) const STATUS_WP_VIOLATION: u32 = 1 << 26;
const STATUS_LOCKED: u32 = 1 << 25;
const STATUS_READY_FOR_DATA: u32 = 1 << 8;
/// Error bits of the card status. ILLEGAL_COMMAND and COM_CRC_ERROR are left
/// out, they describe the command before, which already failed by itself.
pub(crate) const STATUS_ERRORS: u32 = 0xFD39_8008;
pub(crate) const STATE_STBY: u32 = 3;
const STATE_TRAN: u32 = 4;
pub(crate) const STATE_DATA: u32 = 5;
pub(crate) const STATE_RCV: u32 = 6;
const STATE_PRG: u32 = 7;
const STATE_DIS: u32 = 8;

/// The specification gives the card 1 s to finish powering up.
const POWER_UP_TIMEOUT_US: u64 = 1_000_000;
/// Writes may keep a card busy for up to 500 ms (SDXC), with a margin.
pub(crate) const BUSY_TIMEOUT_US: u64 = 3_000_000;

pub(crate) const DEFAULT_SPEED_HZ: u32 = 25_000_000;
pub(crate) const HIGH_SPEED_HZ: u32 = 50_000_000;

pub(crate) fn state_of(status: u32) -> u32 {
    (status >> 9) & 0xF
}

fn checked(status: u32) -> Result<u32, Fault> {
    if status & STATUS_ERRORS != 0 {
        Err(Fault::Status(status & STATUS_ERRORS))
    } else {
        Ok(status)
    }
}

/// A command with an R1 answer whose status is checked.
pub(crate) fn command_r1<M: Mmio, L: RawMutex>(
    host: &Host<M, L>,
    index: u8,
    argument: u32,
) -> Result<u32, Fault> {
    checked(host.command(index, argument, Response::R1, None)?[0])
}

/// A data command. The caller moves the data afterwards.
pub(crate) fn command_r1_data<M: Mmio, L: RawMutex>(
    host: &Host<M, L>,
    index: u8,
    argument: u32,
    data: DataPhase,
) -> Result<u32, Fault> {
    checked(host.command(index, argument, Response::R1, Some(data))?[0])
}

fn app_command<M: Mmio, L: RawMutex>(host: &Host<M, L>, rca: u16) -> Result<(), Fault> {
    command_r1(host, APP_CMD, u32::from(rca) << 16).map(drop)
}

pub(crate) fn send_status<M: Mmio, L: RawMutex>(host: &Host<M, L>, rca: u16) -> Result<u32, Fault> {
    let argument = u32::from(rca) << 16;
    Ok(host.command(SEND_STATUS, argument, Response::R1, None)?[0])
}

/// Poll the card until it left the programming state and can take data again.
pub(crate) fn wait_ready<M: Mmio, L: RawMutex>(host: &Host<M, L>, rca: u16) -> Result<(), Fault> {
    let mut result = Err(Fault::Timeout);
    wait_until(host.env, BUSY_TIMEOUT_US, || {
        match send_status(host, rca).and_then(checked) {
            Ok(s) if s & STATUS_READY_FOR_DATA != 0 && state_of(s) == STATE_TRAN => {
                result = Ok(());
                true
            }
            // A card in another state never gets to the transfer state by waiting.
            Ok(s) => !matches!(
                state_of(s),
                STATE_TRAN | STATE_DATA | STATE_RCV | STATE_PRG | STATE_DIS
            ),
            Err(e) => {
                result = Err(e);
                true
            }
        }
    });
    result
}

pub(crate) fn select<M: Mmio, L: RawMutex>(host: &Host<M, L>, rca: u16) -> Result<(), Fault> {
    let argument = u32::from(rca) << 16;
    checked(host.command(SELECT_CARD, argument, Response::R1Busy, None)?[0]).map(drop)
}

/// A 136 bit response without its CRC byte, at the bit positions the
/// specification uses. The controller keeps bits 127 to 8 in its response
/// registers (SD host specification 3.00, table of response bit definitions).
fn long_register(words: [u32; 4]) -> u128 {
    (u128::from(words[0]) << 8)
        | (u128::from(words[1]) << 40)
        | (u128::from(words[2]) << 72)
        | (u128::from(words[3]) << 104)
}

fn bits(register: u128, low: u32, width: u32) -> u64 {
    ((register >> low) & ((1u128 << width) - 1)) as u64
}

#[derive(Clone, Copy)]
pub(crate) struct Csd {
    pub blocks: u64,
    /// Card command classes, one bit each.
    pub classes: u16,
    pub protected: bool,
}

/// CSD register, versions 1.0 (standard capacity) and 2.0 (high and extended capacity).
pub(crate) fn parse_csd(csd: u128) -> Option<Csd> {
    let blocks = match bits(csd, 126, 2) {
        0 => {
            let read_bl_len = bits(csd, 80, 4) as u32;
            if !(9..=11).contains(&read_bl_len) {
                return None;
            }
            let c_size = bits(csd, 62, 12);
            let c_size_mult = bits(csd, 47, 3) as u32;
            (c_size + 1) << (c_size_mult + 2 + read_bl_len - 9)
        }
        1 => (bits(csd, 48, 22) + 1) * 1024,
        // Version 3.0 is SDUC, which needs 38 bit addresses.
        _ => return None,
    };
    Some(Csd {
        blocks,
        classes: bits(csd, 84, 12) as u16,
        // PERM_WRITE_PROTECT and TMP_WRITE_PROTECT.
        protected: bits(csd, 12, 2) != 0,
    })
}

#[derive(Clone, Copy)]
pub(crate) struct Scr {
    pub spec: u8,
    pub four_bit: bool,
    pub block_count_command: bool,
}

/// SCR register, the first byte received holds bits 63 to 56.
pub(crate) fn parse_scr(raw: [u8; 8]) -> Scr {
    Scr {
        spec: raw[0] & 0x0F,
        four_bit: raw[1] & 0x04 != 0,
        block_count_command: raw[3] & 0x02 != 0,
    }
}

fn printable(byte: u8) -> u8 {
    if byte.is_ascii_graphic() || byte == b' ' {
        byte
    } else {
        b'?'
    }
}

fn info_from(cid: u128, kind: CardKind, blocks: u64) -> CardInfo {
    let mut product = [0; 5];
    for (i, b) in product.iter_mut().enumerate() {
        *b = printable(bits(cid, 96 - 8 * i as u32, 8) as u8);
    }
    let oem = [
        printable(bits(cid, 112, 8) as u8),
        printable(bits(cid, 104, 8) as u8),
    ];
    CardInfo {
        kind,
        blocks,
        manufacturer: bits(cid, 120, 8) as u8,
        oem,
        product,
        revision: bits(cid, 56, 8) as u8,
        serial: bits(cid, 24, 32) as u32,
        year: 2000 + bits(cid, 12, 8) as u16,
        month: bits(cid, 8, 4) as u8,
        bus_width: 1,
        clock_hz: 0,
        high_speed: false,
        block_count_command: false,
        write_protected: false,
    }
}

/// An initialised card in the transfer state.
#[derive(Clone, Copy)]
pub(crate) struct Card {
    pub rca: u16,
    /// Commands take block numbers. Standard capacity cards take byte addresses.
    pub block_addressed: bool,
    pub cid: u128,
    pub info: CardInfo,
}

fn io<T>(r: Result<T, Fault>) -> Result<T, SdError> {
    r.map_err(|f| match f {
        Fault::Stuck => SdError::Controller,
        _ => SdError::Io,
    })
}

/// Read a short register that the card sends as data (SCR, switch status).
fn read_register<M: Mmio, L: RawMutex>(
    host: &Host<M, L>,
    index: u8,
    argument: u32,
    buf: &mut [u8],
) -> Result<(), Fault> {
    let data = DataPhase {
        block_size: buf.len() as u16,
        blocks: 1,
        mode: TM_READ,
    };
    let result = (|| {
        command_r1_data(host, index, argument, data)?;
        host.read_data(buf, buf.len(), false)
    })();
    if result.is_err() {
        let _ = host.reset_lines();
    }
    result
}

/// CMD0, CMD8 and ACMD41. Returns the OCR.
fn power_up<M: Mmio, L: RawMutex>(host: &Host<M, L>) -> Result<u32, SdError> {
    io(host.command(GO_IDLE_STATE, 0, Response::None, None))?;
    host.env.sleep_us(1_000);
    // Only cards of version 2.00 and later answer CMD8.
    let version2 = match host.command(SEND_IF_COND, IF_COND, Response::R1, None) {
        Ok(r) if r[0] & 0xFFF == IF_COND => true,
        Ok(_) => return Err(SdError::Unsupported),
        Err(Fault::NoResponse) => false,
        Err(e) => return io(Err(e)),
    };
    let wanted = OCR_VOLTAGES | if version2 { OCR_HIGH_CAPACITY } else { 0 };
    let start = host.env.now_us();
    let mut first = true;
    loop {
        // A slot without an SD card shows up here. SDIO and MMC devices do not
        // answer these commands either.
        let answer = app_command(host, 0)
            .and_then(|()| host.command(ACMD_SEND_OP_COND, wanted, Response::R3, None));
        let ocr = match answer {
            Ok(r) => r[0],
            Err(Fault::NoResponse) if first => return Err(SdError::NoCard),
            Err(e) => return io(Err(e)),
        };
        first = false;
        if ocr & OCR_POWERED_UP != 0 {
            return Ok(ocr);
        }
        if host.env.now_us().saturating_sub(start) >= POWER_UP_TIMEOUT_US {
            return Err(SdError::NotReady);
        }
        host.env.sleep_us(10_000);
    }
}

/// Ask for high speed timing. A card that cannot is left at default speed.
fn switch_high_speed<M: Mmio, L: RawMutex>(host: &Host<M, L>) -> bool {
    let mut status = [0; 64];
    // Mode 0 asks, mode 1 (bit 31) switches. 0xF leaves a function group alone,
    // group 1 is the access mode and function 1 is high speed.
    if read_register(host, SWITCH_FUNC, 0x00FF_FFF1, &mut status).is_err() {
        return false;
    }
    // Byte 13 lists the functions of group 1.
    if status[13] & 0x02 == 0 {
        return false;
    }
    if read_register(host, SWITCH_FUNC, 0x80FF_FFF1, &mut status).is_err() {
        return false;
    }
    // Byte 16, low half: the function now in use for group 1.
    status[16] & 0x0F == 1
}

/// Start the controller and the card. A failed try is repeated once, after a
/// communication error at no more than default speed.
pub(crate) fn bring_up<M: Mmio, L: RawMutex>(host: &Host<M, L>) -> Result<Card, SdError> {
    let once = || {
        host.start().map_err(|_| SdError::Controller)?;
        identify(host)
    };
    match once() {
        Err(SdError::Io) => {
            host.limit_hz.fetch_min(DEFAULT_SPEED_HZ, Ordering::Relaxed);
            once()
        }
        Err(SdError::NoCard | SdError::NotReady) => once(),
        other => other,
    }
}

/// Take the card from any state to the transfer state at full speed.
/// The controller must have been started.
fn identify<M: Mmio, L: RawMutex>(host: &Host<M, L>) -> Result<Card, SdError> {
    let ocr = power_up(host)?;
    let block_addressed = ocr & OCR_HIGH_CAPACITY != 0;
    let cid = long_register(io(host.command(ALL_SEND_CID, 0, Response::R2, None))?);
    let mut rca = 0;
    // A card may publish address 0, which means "no card" in CMD7, so ask again.
    for _ in 0..3 {
        let r6 = io(host.command(SEND_RELATIVE_ADDR, 0, Response::R1, None))?[0];
        // Bit 13 of R6 is the general ERROR flag of the card status.
        if r6 & 0x2000 != 0 {
            return Err(SdError::Io);
        }
        rca = (r6 >> 16) as u16;
        if rca != 0 {
            break;
        }
    }
    if rca == 0 {
        return Err(SdError::Io);
    }
    let argument = u32::from(rca) << 16;
    let raw = long_register(io(host.command(SEND_CSD, argument, Response::R2, None))?);
    let csd = parse_csd(raw).ok_or(SdError::Unsupported)?;
    // Commands carry 32 bits. A card that takes byte addresses and claims more
    // than that can reach is lying about one of the two.
    if !block_addressed && csd.blocks > (1 << 32) / 512 {
        return Err(SdError::Unsupported);
    }

    io(host.set_clock(DEFAULT_SPEED_HZ, false))?;
    let status = io(host.command(SELECT_CARD, argument, Response::R1Busy, None))?[0];
    if status & STATUS_LOCKED != 0 {
        return Err(SdError::Locked);
    }
    io(checked(status))?;

    let mut raw_scr = [0; 8];
    io(app_command(host, rca))?;
    io(read_register(host, ACMD_SEND_SCR, 0, &mut raw_scr))?;
    let scr = parse_scr(raw_scr);

    let mut bus_width = 1;
    if scr.four_bit {
        io(app_command(host, rca))?;
        io(command_r1(host, ACMD_SET_BUS_WIDTH, 2))?;
        host.set_wide_bus();
        bus_width = 4;
    }
    if !block_addressed {
        io(command_r1(host, SET_BLOCKLEN, 512))?;
    }

    // CMD6 exists from version 1.10 and belongs to command class 10.
    let can_switch = scr.spec >= 1 && csd.classes & (1 << 10) != 0;
    let mut high_speed = false;
    if can_switch && host.limit_hz.load(Ordering::Relaxed) > DEFAULT_SPEED_HZ {
        high_speed = switch_high_speed(host);
        // The new timing is active 8 clocks after the status block.
        host.env.sleep_us(1_000);
    }
    if high_speed {
        io(host.set_clock(HIGH_SPEED_HZ, true))?;
    }
    // Some cards drop out of the transfer state after these commands
    // (noted in FreeBSD `mmc.c`), select them again.
    if state_of(io(send_status(host, rca))?) == STATE_STBY {
        io(select(host, rca))?;
    }
    io(wait_ready(host, rca))?;

    let kind = if !block_addressed {
        CardKind::Sdsc
    } else if csd.blocks <= 32 * 1024 * 1024 * 1024 / 512 {
        CardKind::Sdhc
    } else {
        CardKind::Sdxc
    };
    let mut info = info_from(cid, kind, csd.blocks);
    info.bus_width = bus_width;
    info.clock_hz = host.clock_hz();
    info.high_speed = high_speed;
    info.block_count_command = scr.block_count_command;
    let switch =
        host.config.write_protect_switch && host.read(PRESENT) & PRESENT_WRITE_ENABLED == 0;
    // Command class 4 is block write.
    info.write_protected = switch || csd.protected || csd.classes & (1 << 4) == 0;
    host.env.log(
        Level::Debug,
        format_args!(
            "sd: card selected, {} blocks, {bus_width} bit, {} Hz",
            csd.blocks, info.clock_hz
        ),
    );
    Ok(Card {
        rca,
        block_addressed,
        cid,
        info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(register: &mut u128, low: u32, width: u32, value: u64) {
        assert!(value < (1u64 << width));
        *register |= u128::from(value) << low;
    }

    #[test]
    fn response_words_land_on_specification_bits() {
        let r = long_register([0x3322_1100, 0x7766_5544, 0xBBAA_9988, 0x00EE_DDCC]);
        assert_eq!(r, 0xEEDD_CCBB_AA99_8877_6655_4433_2211_0000);
    }

    #[test]
    fn standard_capacity_csd() {
        let mut csd = 0;
        put(&mut csd, 84, 12, 0x5B5);
        put(&mut csd, 80, 4, 10);
        put(&mut csd, 62, 12, 3751);
        put(&mut csd, 47, 3, 7);
        let c = parse_csd(csd).unwrap();
        // 3752 * 512 * 1024 bytes, a 2 GB card with 1024 byte read blocks.
        assert_eq!(c.blocks, 3752 * 512 * 2);
        assert!(!c.protected);
        put(&mut csd, 12, 1, 1);
        assert!(parse_csd(csd).unwrap().protected);
    }

    #[test]
    fn high_capacity_csd() {
        let mut csd = 0;
        put(&mut csd, 126, 2, 1);
        put(&mut csd, 48, 22, 30_435);
        assert_eq!(parse_csd(csd).unwrap().blocks, 30_436 * 1024);
        put(&mut csd, 13, 1, 1);
        assert!(parse_csd(csd).unwrap().protected);
    }

    #[test]
    fn unknown_csd_is_refused() {
        let mut csd = 0;
        put(&mut csd, 126, 2, 2);
        assert!(parse_csd(csd).is_none());
        // Version 1 with a block length outside 512 to 2048.
        assert!(parse_csd(0).is_none());
    }

    #[test]
    fn scr_and_cid_fields() {
        let scr = parse_scr([0x02, 0x35, 0x80, 0x02, 0, 0, 0, 0]);
        assert_eq!(scr.spec, 2);
        assert!(scr.four_bit && scr.block_count_command);
        let mut cid = 0;
        put(&mut cid, 120, 8, 0x1B);
        put(&mut cid, 104, 16, 0x534D);
        put(&mut cid, 64, 40, 0x45_42_31_51_54);
        put(&mut cid, 56, 8, 0x10);
        put(&mut cid, 24, 32, 0xCAFE_F00D);
        put(&mut cid, 8, 12, (18 << 4) | 7);
        let i = info_from(cid, CardKind::Sdhc, 1);
        assert_eq!(i.manufacturer, 0x1B);
        assert_eq!(&i.oem, b"SM");
        assert_eq!(i.name(), "EB1QT");
        assert_eq!((i.serial, i.year, i.month), (0xCAFE_F00D, 2018, 7));
    }

    #[test]
    fn status_error_mask_matches_the_bits() {
        let listed = [31, 30, 29, 28, 27, 26, 24, 21, 20, 19, 16, 15, 3];
        assert_eq!(STATUS_ERRORS, listed.iter().fold(0, |m, b| m | (1u32 << b)));
    }
}
