//! SD card host driver for the two SDHCI controllers of the BCM2711.
//!
//! EMMC2 carries the card slot of the Raspberry Pi 4, the older Arasan EMMC
//! carries the card in QEMU `raspi4b`. Data moves through the FIFO by
//! programmed I/O, so the driver needs no DMA memory.
//!
//! See `README.md` for how the kernel sets it up.
#![no_std]

mod card;
mod host;
mod regs;

use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use fe_hal::{BlockDevice, BlockError, Env, Level, Mmio, Mutex, RawMutex};

use card::Card;
use host::{DataPhase, Fault, Host, Response};

const BLOCK: usize = 512;
/// Blocks moved by one command. The block count register holds 16 bits.
const BLOCKS_PER_COMMAND: usize = 256;
const ATTEMPTS: u32 = 4;
const SLOWEST_RETRY_HZ: u32 = 400_000;
/// Far longer than one command with all its retries.
const CLAIM_TIMEOUT_US: u64 = 120_000_000;

/// Which of the two controllers is behind the register window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HostKind {
    /// EMMC2 at bus address 0x7E34_0000, the card slot of the real board.
    Emmc2,
    /// The Arasan EMMC at bus address 0x7E30_0000. It loses register writes that
    /// come too quickly after each other.
    Arasan,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub kind: HostKind,
    /// Clock feeding the controller, as the firmware reports it.
    pub base_clock_hz: u32,
    /// Highest SD clock to use, at most 50 MHz.
    pub max_clock_hz: u32,
    /// The write protect pin of the controller is wired to the slot. A micro SD
    /// slot has no such switch.
    pub write_protect_switch: bool,
    /// Sleep during transfers and wait for [`SdCard::interrupt`].
    pub use_interrupts: bool,
}

impl Config {
    pub fn emmc2(base_clock_hz: u32) -> Config {
        Config {
            kind: HostKind::Emmc2,
            base_clock_hz,
            max_clock_hz: 50_000_000,
            write_protect_switch: false,
            use_interrupts: true,
        }
    }

    /// For the card that QEMU puts on the old controller.
    pub fn arasan(base_clock_hz: u32) -> Config {
        Config {
            kind: HostKind::Arasan,
            write_protect_switch: true,
            ..Config::emmc2(base_clock_hz)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SdError {
    /// Nothing answered as an SD card does.
    NoCard,
    /// The controller does not react.
    Controller,
    /// The card did not finish powering up.
    NotReady,
    /// A kind of card this driver cannot use.
    Unsupported,
    /// The card is locked with a password.
    Locked,
    /// Communication with the card failed.
    Io,
}

impl fmt::Display for SdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SdError::NoCard => "no card",
            SdError::Controller => "the controller does not respond",
            SdError::NotReady => "the card did not power up",
            SdError::Unsupported => "unsupported card",
            SdError::Locked => "the card is locked",
            SdError::Io => "communication with the card failed",
        })
    }
}

impl core::error::Error for SdError {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CardKind {
    /// Up to 2 GB, byte addressed.
    Sdsc,
    /// Up to 32 GB.
    Sdhc,
    /// Above 32 GB.
    Sdxc,
}

#[derive(Clone, Copy, Debug)]
pub struct CardInfo {
    pub kind: CardKind,
    /// Capacity in blocks of 512 bytes.
    pub blocks: u64,
    pub manufacturer: u8,
    pub oem: [u8; 2],
    /// Product name from the CID, printable ASCII.
    pub product: [u8; 5],
    /// Two BCD digits, major and minor.
    pub revision: u8,
    pub serial: u32,
    pub year: u16,
    pub month: u8,
    /// Data lines in use, 1 or 4.
    pub bus_width: u8,
    pub clock_hz: u32,
    pub high_speed: bool,
    /// The card takes CMD23, otherwise the controller sends CMD12.
    pub block_count_command: bool,
    pub write_protected: bool,
}

impl CardInfo {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.product)
            .unwrap_or("?")
            .trim_end()
    }
}

/// The buffer of one command and its direction.
enum Transfer<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

/// One card behind one controller.
///
/// Once the card is gone every call returns [`BlockError::Gone`] and the object
/// never touches the hardware again. Create a new one to use a new card.
pub struct SdCard<M: Mmio, L: RawMutex> {
    host: Host<M, L>,
    card: Mutex<L, Card>,
    /// One operation at a time.
    busy: AtomicBool,
    gone: AtomicBool,
    /// A restart failed, so it is unknown which card is in which state. Nothing
    /// is read or written before a restart has seen the same card again.
    stale: AtomicBool,
}

/// Holds the controller until dropped.
struct Claim<'a> {
    env: &'static dyn Env,
    busy: &'a AtomicBool,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
        self.env.notify(core::ptr::from_ref(self.busy) as usize);
    }
}

impl<M: Mmio, L: RawMutex + Send + Sync> SdCard<M, L> {
    /// Reset the controller and initialise the card in it. This polls and never
    /// needs an interrupt. It may sleep, so call it from a thread.
    ///
    /// An empty slot gives [`SdError::NoCard`] after some tens of milliseconds.
    pub fn new(mmio: M, env: &'static dyn Env, config: Config) -> Result<SdCard<M, L>, SdError> {
        let host = Host::new(mmio, env, config);
        match card::bring_up(&host) {
            Ok(card) => {
                let i = card.info;
                env.log(
                    Level::Info,
                    format_args!(
                        "sd: {:?} card {} with {} MB, {} bit at {} kHz{}",
                        i.kind,
                        i.name(),
                        i.blocks / 2048,
                        i.bus_width,
                        i.clock_hz / 1000,
                        if i.write_protected {
                            ", write protected"
                        } else {
                            ""
                        }
                    ),
                );
                Ok(SdCard {
                    host,
                    card: Mutex::new(card),
                    busy: AtomicBool::new(false),
                    gone: AtomicBool::new(false),
                    stale: AtomicBool::new(false),
                })
            }
            Err(e) => {
                // Leave the controller quiet, the interrupt line is shared.
                let _ = host.reset(regs::RESET_ALL);
                Err(e)
            }
        }
    }

    /// What is known about the card.
    pub fn info(&self) -> CardInfo {
        let mut info = self.card.lock().info;
        if !self.is_gone() {
            info.clock_hz = self.host.clock_hz();
        }
        info
    }

    /// The card was removed or replaced.
    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Acquire)
    }

    /// Call from the handler of GIC interrupt 158. Returns true when the
    /// interrupt came from this controller and has been dealt with.
    pub fn interrupt(&self) -> bool {
        !self.is_gone() && self.host.interrupt()
    }

    /// Check that the card still answers, about once a second from a thread. The
    /// slot has no card detect line. Returns false once the card is gone. Does
    /// nothing while an operation runs.
    pub fn poll(&self) -> bool {
        if self.is_gone() {
            return false;
        }
        if self.busy.swap(true, Ordering::Acquire) {
            return true;
        }
        let _claim = Claim {
            env: self.host.env,
            busy: &self.busy,
        };
        if self.is_gone() {
            return false;
        }
        let card = *self.card.lock();
        if self.stale.load(Ordering::Relaxed) || card::send_status(&self.host, card.rca).is_err() {
            let _ = self.recover();
        }
        !self.is_gone()
    }

    fn claim(&self) -> Result<Claim<'_>, BlockError> {
        let mut mine = false;
        let got = self.host.env.block_on(
            core::ptr::from_ref(&self.busy) as usize,
            CLAIM_TIMEOUT_US,
            &mut || {
                mine = mine || !self.busy.swap(true, Ordering::Acquire);
                mine
            },
        );
        if !got {
            return Err(BlockError::Io);
        }
        let claim = Claim {
            env: self.host.env,
            busy: &self.busy,
        };
        // The card may have gone while this thread waited.
        if self.is_gone() {
            return Err(BlockError::Gone);
        }
        Ok(claim)
    }

    fn lose_card(&self) -> BlockError {
        self.gone.store(true, Ordering::Release);
        self.host
            .env
            .log(Level::Warn, format_args!("sd: the card was removed"));
        let _ = self.host.reset(regs::RESET_ALL);
        BlockError::Gone
    }

    /// Bring controller and card back to the transfer state after an error.
    fn recover(&self) -> Result<(), BlockError> {
        let card = *self.card.lock();
        if !self.stale.load(Ordering::Relaxed) && self.settle(card.rca) {
            return Ok(());
        }
        // The card lost its state or was pulled. Start over and see who is there.
        self.stale.store(true, Ordering::Relaxed);
        match card::bring_up(&self.host) {
            Ok(new) if new.cid == card.cid && new.info.blocks == card.info.blocks => {
                *self.card.lock() = new;
                self.stale.store(false, Ordering::Relaxed);
                Ok(())
            }
            // The card that was here is neither locked nor of an unknown kind,
            // so one that is has taken its place.
            Ok(_) | Err(SdError::NoCard | SdError::Locked | SdError::Unsupported) => {
                Err(self.lose_card())
            }
            Err(_) => Err(BlockError::Io),
        }
    }

    /// Recovery that keeps the card as it is. Returns false when that is not enough.
    fn settle(&self, rca: u16) -> bool {
        let host = &self.host;
        if host.reset_lines().is_err() {
            return false;
        }
        let Ok(status) = card::send_status(host, rca) else {
            return false;
        };
        match card::state_of(status) {
            // Still sending or receiving: stop it. The result shows below.
            card::STATE_DATA | card::STATE_RCV => {
                let _ = host.command(card::STOP_TRANSMISSION, 0, Response::R1Busy, None);
            }
            card::STATE_STBY => {
                let _ = card::select(host, rca);
            }
            _ => {}
        }
        match card::wait_ready(host, rca) {
            Ok(()) => true,
            // The first status may still report the error that brought us here.
            Err(Fault::Status(_)) => card::wait_ready(host, rca).is_ok(),
            Err(_) => false,
        }
    }

    /// One read or write command with its data, without retries.
    fn attempt(
        &self,
        card: &Card,
        lba: u64,
        transfer: &mut Transfer<'_>,
        use_cmd23: bool,
    ) -> Result<(), Fault> {
        let host = &self.host;
        let (len, write) = match transfer {
            Transfer::Read(b) => (b.len(), false),
            Transfer::Write(b) => (b.len(), true),
        };
        let blocks = (len / BLOCK) as u16;
        let address = if card.block_addressed {
            lba
        } else {
            lba * BLOCK as u64
        };
        let Ok(address) = u32::try_from(address) else {
            return Err(Fault::Status(0));
        };
        let multi = blocks > 1;
        let mut mode = if write { 0 } else { regs::TM_READ };
        if multi {
            mode |= regs::TM_MULTI | regs::TM_BLOCK_COUNT;
            if use_cmd23 {
                card::command_r1(host, card::SET_BLOCK_COUNT, u32::from(blocks))?;
            } else {
                mode |= regs::TM_AUTO_CMD12;
            }
        }
        let index = match (write, multi) {
            (false, false) => card::READ_SINGLE_BLOCK,
            (false, true) => card::READ_MULTIPLE_BLOCK,
            (true, false) => card::WRITE_BLOCK,
            (true, true) => card::WRITE_MULTIPLE_BLOCK,
        };
        let data = DataPhase {
            block_size: BLOCK as u16,
            blocks,
            mode,
        };
        card::command_r1_data(host, index, address, data)?;
        match transfer {
            Transfer::Read(buf) => {
                host.read_data(buf, BLOCK, true)?;
                // A multiple read that ends on the last block may leave
                // OUT_OF_RANGE behind. Read the status once to clear it.
                if multi && lba + u64::from(blocks) == card.info.blocks {
                    card::send_status(host, card.rca)?;
                }
                Ok(())
            }
            Transfer::Write(buf) => {
                host.write_data(buf, BLOCK, true)?;
                // The answer to the automatic CMD12 is the only report of some
                // write errors. The controller keeps it in the top response word.
                if multi && !use_cmd23 {
                    let mut errors = host.read(regs::RESPONSE + 12) & card::STATUS_ERRORS;
                    if lba + u64::from(blocks) == card.info.blocks {
                        errors &= !card::STATUS_OUT_OF_RANGE;
                    }
                    if errors != 0 {
                        return Err(Fault::Status(errors));
                    }
                }
                // The card programs its flash now. Errors of that show up here.
                card::wait_ready(host, card.rca)
            }
        }
    }

    /// One command with error recovery, retries and falling back to a lower speed.
    fn transfer(&self, lba: u64, mut transfer: Transfer<'_>) -> Result<(), BlockError> {
        if self.stale.load(Ordering::Relaxed) {
            self.recover()?;
        }
        let limit_before = self.host.limit_hz.load(Ordering::Relaxed);
        let mut bad_checksum = false;
        for attempt in 1..=ATTEMPTS {
            let card = *self.card.lock();
            // A card with a faulty CMD23 still works with CMD12.
            let use_cmd23 = card.info.block_count_command && attempt < 3;
            let Err(fault) = self.attempt(&card, lba, &mut transfer, use_cmd23) else {
                if card.info.block_count_command && !use_cmd23 {
                    self.card.lock().info.block_count_command = false;
                }
                return Ok(());
            };
            self.host.env.log(
                Level::Warn,
                format_args!("sd: {fault:?} at block {lba}, attempt {attempt}"),
            );
            // Bad checksums point at the wiring, so may a second time out. An error
            // that the card itself reports has nothing to do with the clock.
            let checksum = matches!(fault, Fault::DataCrc | Fault::CommandCrc);
            bad_checksum |= checksum;
            let slower = checksum || (attempt >= 2 && !matches!(fault, Fault::Status(_)));
            let now = self.host.clock_hz();
            let mut recovered = self.recover();
            if recovered == Err(BlockError::Io) {
                recovered = self.recover();
            }
            // Nothing more is sent unless the same card is ready again.
            recovered?;
            if matches!(fault, Fault::Status(s) if s & card::STATUS_WP_VIOLATION != 0) {
                return Err(BlockError::ReadOnly);
            }
            if slower && now != 0 {
                let limit = (now / 2).max(SLOWEST_RETRY_HZ);
                self.host.limit_hz.store(limit, Ordering::Relaxed);
                let high_speed = self.card.lock().info.high_speed;
                if self.host.set_clock(limit, high_speed).is_err() {
                    return Err(BlockError::Io);
                }
            }
        }
        // No speed helped and no checksum was ever wrong: most likely a bad spot
        // on the card. Do not leave the whole card slow because of it.
        if !bad_checksum {
            self.restore_speed(limit_before);
        }
        Err(BlockError::Io)
    }

    /// Go back to the clock limit from before the retries.
    fn restore_speed(&self, limit_hz: u32) {
        if self.host.limit_hz.swap(limit_hz, Ordering::Relaxed) == limit_hz {
            return;
        }
        let high_speed = self.card.lock().info.high_speed;
        let full = if high_speed {
            card::HIGH_SPEED_HZ
        } else {
            card::DEFAULT_SPEED_HZ
        };
        // A failure shows up at the next command, which then recovers.
        let _ = self.host.set_clock(full, high_speed);
    }

    fn check_range(&self, lba: u64, len: usize) -> Result<(), BlockError> {
        if self.is_gone() {
            return Err(BlockError::Gone);
        }
        let blocks = self.card.lock().info.blocks;
        let count = (len / BLOCK) as u64;
        match lba.checked_add(count) {
            Some(end) if len.is_multiple_of(BLOCK) && end <= blocks => Ok(()),
            _ => Err(BlockError::OutOfRange),
        }
    }
}

impl<M: Mmio, L: RawMutex + Send + Sync> BlockDevice for SdCard<M, L> {
    fn block_count(&self) -> u64 {
        self.card.lock().info.blocks
    }

    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(lba, buf.len())?;
        for (i, chunk) in buf.chunks_mut(BLOCKS_PER_COMMAND * BLOCK).enumerate() {
            // One claim for each command, so that nobody waits for a whole long
            // transfer and gives up.
            let _claim = self.claim()?;
            let at = lba + (i * BLOCKS_PER_COMMAND) as u64;
            self.transfer(at, Transfer::Read(chunk))?;
        }
        Ok(())
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.check_range(lba, buf.len())?;
        if self.read_only() {
            return Err(BlockError::ReadOnly);
        }
        for (i, chunk) in buf.chunks(BLOCKS_PER_COMMAND * BLOCK).enumerate() {
            let _claim = self.claim()?;
            let at = lba + (i * BLOCKS_PER_COMMAND) as u64;
            self.transfer(at, Transfer::Write(chunk))?;
        }
        Ok(())
    }

    /// The card keeps its write cache switched off unless a host asks for it, and
    /// this driver does not. Waiting until it stops being busy is therefore enough.
    fn flush(&self) -> Result<(), BlockError> {
        if self.is_gone() {
            return Err(BlockError::Gone);
        }
        let _claim = self.claim()?;
        if self.stale.load(Ordering::Relaxed) {
            self.recover()?;
        }
        let rca = self.card.lock().rca;
        if card::wait_ready(&self.host, rca).is_ok() {
            return Ok(());
        }
        self.recover()?;
        let rca = self.card.lock().rca;
        card::wait_ready(&self.host, rca).map_err(|_| BlockError::Io)
    }

    fn read_only(&self) -> bool {
        self.card.lock().info.write_protected
    }
}
