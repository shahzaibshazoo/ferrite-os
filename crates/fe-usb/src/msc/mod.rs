//! Mass storage: logical units, the block device and the thread that brings disks up.

pub mod bot;
pub mod scsi;

use crate::{DiskId, DiskInfo, Sink};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use bot::{Data, Fault, Reply, Transport};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use fe_hal::{BlockDevice, BlockError, Env, Level, Mutex, RawMutex};

/// Bytes moved by one command. High speed devices get what every one of them handles.
const CHUNK: usize = 64 * 1024;
const CHUNK_SUPERSPEED: usize = 128 * 1024;
const DATA_TIMEOUT_US: u64 = 30_000_000;
const FLUSH_TIMEOUT_US: u64 = 60_000_000;
/// Limit for one read, write or flush with all retries.
const OPERATION_LIMIT_US: u64 = 120_000_000;
const ATTEMPTS: u32 = 6;
const MEDIUM_ERROR_ATTEMPTS: u32 = 3;

/// How long a read or write waits for a unit that says it is not ready, such as a
/// disk that is spinning up.
const BUSY_LIMIT_US: u64 = 30_000_000;
/// How long a new unit may take to become ready before it counts as empty.
const READY_LIMIT_US: u64 = 30_000_000;
const READY_POLL_US: u64 = 200_000;
const MEDIA_POLL_US: u64 = 1_000_000;

/// State shared between the stack and the storage thread.
pub struct Shared<L: RawMutex> {
    env: &'static dyn Env,
    sink: Arc<dyn Sink>,
    incoming: Mutex<L, Vec<Arc<Unit<L>>>>,
    /// Bumped when the storage thread has something to look at.
    signal: AtomicU32,
}

impl<L: RawMutex> Shared<L> {
    pub fn new(env: &'static dyn Env, sink: Arc<dyn Sink>) -> Shared<L> {
        Shared {
            env,
            sink,
            incoming: Mutex::new(Vec::new()),
            signal: AtomicU32::new(0),
        }
    }

    fn key(&self) -> usize {
        &self.signal as *const _ as usize
    }

    pub fn wake(&self) {
        self.signal.fetch_add(1, Ordering::Release);
        self.env.notify(self.key());
    }

    pub fn add(&self, unit: Arc<Unit<L>>) {
        self.incoming.lock().push(unit);
        self.wake();
    }
}

/// What is known about a device, for its disks.
#[derive(Clone, Default)]
pub struct Identity {
    pub vendor: u16,
    pub product: u16,
    pub serial: String,
}

/// One logical unit.
pub struct Unit<L: RawMutex> {
    shared: Arc<Shared<L>>,
    transport: Arc<Transport<L>>,
    lun: u8,
    identity: Identity,
    chunk: usize,
    /// Changes when the medium does. A disk of an older generation is dead.
    medium: AtomicU32,
    /// Capacity of the announced medium in its own blocks, to recognise it after a reset.
    blocks: Mutex<L, (u64, u32)>,
    /// From INQUIRY. The medium of a fixed disk cannot change.
    removable: AtomicBool,
    /// The device refused SYNCHRONIZE CACHE as unknown.
    no_cache: AtomicBool,
    write_protected: AtomicBool,
    /// Residues from this device are wrong: it sent all data and still reported one.
    residue_lies: AtomicBool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Read,
    Write,
    Flush,
}

impl<L: RawMutex> Unit<L> {
    pub fn new(
        shared: Arc<Shared<L>>,
        transport: Arc<Transport<L>>,
        lun: u8,
        identity: Identity,
        superspeed: bool,
    ) -> Unit<L> {
        Unit {
            shared,
            transport,
            lun,
            identity,
            chunk: if superspeed { CHUNK_SUPERSPEED } else { CHUNK },
            medium: AtomicU32::new(0),
            blocks: Mutex::new((0, 512)),
            removable: AtomicBool::new(true),
            no_cache: AtomicBool::new(false),
            write_protected: AtomicBool::new(false),
            residue_lies: AtomicBool::new(false),
        }
    }

    fn medium_changed(&self) {
        self.medium.fetch_add(1, Ordering::AcqRel);
        self.shared.wake();
    }

    /// Reads the capacity of the medium as blocks and block size.
    fn capacity(&self) -> Result<Result<(u64, u32), Reply>, Fault> {
        let mut d = [0u8; 8];
        let r = self.transport.command(
            self.lun,
            &scsi::READ_CAPACITY_10,
            Data::In(&mut d),
            DATA_TIMEOUT_US,
        )?;
        match r {
            Reply::Good { moved: Some(8), .. } => {}
            other => return Ok(Err(other)),
        }
        let last = u32::from_be_bytes([d[0], d[1], d[2], d[3]]);
        let size = u32::from_be_bytes([d[4], d[5], d[6], d[7]]);
        if last != u32::MAX {
            return Ok(Ok((last as u64 + 1, size)));
        }
        let mut d = [0u8; 32];
        let r = self.transport.command(
            self.lun,
            &scsi::READ_CAPACITY_16,
            Data::In(&mut d),
            DATA_TIMEOUT_US,
        )?;
        match r {
            Reply::Good { moved: Some(n), .. } if n >= 12 => {}
            other => return Ok(Err(other)),
        }
        let mut b = [0u8; 8];
        b.copy_from_slice(&d[..8]);
        let last = u64::from_be_bytes(b);
        let size = u32::from_be_bytes([d[8], d[9], d[10], d[11]]);
        Ok(Ok((last.saturating_add(1), size)))
    }

    /// One read, write or cache flush with error recovery. The caller holds the gate.
    fn transfer(
        &self,
        direction: Direction,
        command: &[u8],
        data: &mut Data<'_>,
        deadline: u64,
    ) -> Result<(), BlockError> {
        let env = self.transport.env;
        let length = match data {
            Data::None => 0,
            Data::In(b) => b.len(),
            Data::Out(b) => b.len(),
        };
        let timeout = if direction == Direction::Flush {
            FLUSH_TIMEOUT_US
        } else {
            DATA_TIMEOUT_US
        };
        let mut attempts = 0;
        let mut broken = 0;
        let mut just_reset = false;
        let mut short_reads = 0;
        let mut busy_until = None;
        loop {
            if attempts >= ATTEMPTS || (attempts > 0 && env.now_us() >= deadline) {
                return Err(BlockError::Io);
            }
            attempts += 1;
            let view = match data {
                Data::None => Data::None,
                Data::In(b) => Data::In(b),
                Data::Out(b) => Data::Out(b),
            };
            match self.transport.command(self.lun, command, view, timeout) {
                Ok(Reply::Good { moved, residue }) => {
                    let all = moved == Some(length) || direction == Direction::Flush;
                    let trusted = residue == 0 || self.residue_lies.load(Ordering::Relaxed);
                    if all && trusted {
                        return Ok(());
                    }
                    // All bytes of a read arrived twice with a passing status and a
                    // residue that says otherwise: the residue is what is wrong.
                    if all && direction == Direction::Read {
                        short_reads += 1;
                        if short_reads >= 2 {
                            self.residue_lies.store(true, Ordering::Relaxed);
                            env.log(
                                Level::Warn,
                                format_args!("usb: storage reports wrong residues, ignored"),
                            );
                            return Ok(());
                        }
                    }
                }
                Ok(Reply::Check { sense: s, complete }) => match s.key {
                    // No sense or a recovered error: fine when all data moved, else again.
                    0 | 1 => {
                        if complete {
                            return Ok(());
                        }
                    }
                    scsi::KEY_NOT_READY if s.asc == scsi::ASC_NO_MEDIUM => {
                        self.medium_changed();
                        return Err(BlockError::Gone);
                    }
                    scsi::KEY_NOT_READY => {
                        let now = env.now_us();
                        if now >= *busy_until.get_or_insert(now + BUSY_LIMIT_US) {
                            return Err(BlockError::Io);
                        }
                        if s.asc == scsi::ASC_NOT_READY && s.ascq == 2 {
                            let _ = self.transport.command(
                                self.lun,
                                &scsi::START_UNIT,
                                Data::None,
                                DATA_TIMEOUT_US,
                            );
                        }
                        env.sleep_us(READY_POLL_US);
                        // Waiting is not a failed attempt.
                        attempts -= 1;
                    }
                    scsi::KEY_UNIT_ATTENTION if s.asc == scsi::ASC_MEDIUM_CHANGED => {
                        // Some devices report this after a reset. Trust the medium only
                        // if it cannot be taken out or we caused the reset, and its
                        // size is the same. Losing the disk loses the mounted system.
                        let fixed = !self.removable.load(Ordering::Relaxed);
                        let same = (just_reset || fixed)
                            && match self.capacity() {
                                Ok(Ok(c)) => c == *self.blocks.lock(),
                                // Another report may be queued, try again.
                                _ => fixed,
                            };
                        if !same {
                            self.medium_changed();
                            return Err(BlockError::Gone);
                        }
                    }
                    scsi::KEY_UNIT_ATTENTION => {}
                    scsi::KEY_MEDIUM_ERROR | scsi::KEY_HARDWARE_ERROR => {
                        if attempts >= MEDIUM_ERROR_ATTEMPTS {
                            return Err(BlockError::Io);
                        }
                    }
                    scsi::KEY_ILLEGAL_REQUEST => {
                        if direction == Direction::Flush {
                            self.no_cache.store(true, Ordering::Relaxed);
                            return Ok(());
                        }
                        return Err(BlockError::Io);
                    }
                    scsi::KEY_DATA_PROTECT => {
                        self.write_protected.store(true, Ordering::Relaxed);
                        return Err(BlockError::ReadOnly);
                    }
                    _ => {}
                },
                Err(Fault::Gone) => return Err(BlockError::Gone),
                Err(Fault::Transport { recovered }) => {
                    broken += 1;
                    // Reset recovery did not help, so reset the port.
                    if !recovered || broken >= 2 {
                        match self.transport.request_reset() {
                            Ok(()) => just_reset = true,
                            Err(Fault::Gone) => return Err(BlockError::Gone),
                            Err(_) => return Err(BlockError::Io),
                        }
                        broken = 0;
                    }
                }
            }
        }
    }
}

/// The block device of one medium.
struct Disk<L: RawMutex> {
    unit: Arc<Unit<L>>,
    medium: u32,
    /// Size in blocks of 512 bytes.
    blocks: u64,
    /// Block size of the medium.
    physical: u32,
}

impl<L: RawMutex> Disk<L> {
    fn check_alive(&self) -> Result<(), BlockError> {
        if self.unit.transport.gone() || self.unit.medium.load(Ordering::Acquire) != self.medium {
            Err(BlockError::Gone)
        } else {
            Ok(())
        }
    }

    fn check_range(&self, lba: u64, bytes: usize) -> Result<(), BlockError> {
        self.check_alive()?;
        if !bytes.is_multiple_of(512) {
            return Err(BlockError::OutOfRange);
        }
        match lba.checked_add(bytes as u64 / 512) {
            Some(end) if end <= self.blocks => Ok(()),
            _ => Err(BlockError::OutOfRange),
        }
    }

    fn gate(&self) -> Result<bot::Gate<'_, L>, BlockError> {
        let g = self.unit.transport.lock().map_err(|f| match f {
            Fault::Gone => BlockError::Gone,
            Fault::Transport { .. } => BlockError::Io,
        })?;
        self.check_alive()?;
        Ok(g)
    }

    fn deadline(&self) -> u64 {
        self.unit
            .transport
            .env
            .now_us()
            .saturating_add(OPERATION_LIMIT_US)
    }

    /// Whole blocks of the medium, `block` counted in its own size.
    fn read_whole(&self, mut block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        for part in buf.chunks_mut(self.unit.chunk) {
            let n = part.len() as u32 / self.physical;
            let (c, len) = scsi::read_write(false, block, n);
            self.unit.transfer(
                Direction::Read,
                &c[..len],
                &mut Data::In(part),
                self.deadline(),
            )?;
            block += n as u64;
        }
        Ok(())
    }

    fn write_whole(&self, mut block: u64, buf: &[u8]) -> Result<(), BlockError> {
        for part in buf.chunks(self.unit.chunk) {
            let n = part.len() as u32 / self.physical;
            let (c, len) = scsi::read_write(true, block, n);
            self.unit.transfer(
                Direction::Write,
                &c[..len],
                &mut Data::Out(part),
                self.deadline(),
            )?;
            block += n as u64;
        }
        Ok(())
    }

    /// Splits a range into a partial first block, whole blocks and a partial last block.
    /// Each item is the block number, the offset in that block and the length in bytes.
    fn split(&self, lba: u64, bytes: usize) -> [(u64, usize, usize); 3] {
        let size = self.physical as usize;
        let start = lba * 512;
        let offset = (start % size as u64) as usize;
        let block = start / size as u64;
        let head = if offset == 0 {
            0
        } else {
            (size - offset).min(bytes)
        };
        let middle = (bytes - head) / size * size;
        let tail = bytes - head - middle;
        let after_head = block + u64::from(head > 0);
        [
            (block, offset, head),
            (after_head, 0, middle),
            (after_head + (middle / size) as u64, 0, tail),
        ]
    }
}

impl<L: RawMutex + Send + Sync + 'static> BlockDevice for Disk<L> {
    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.check_range(lba, buf.len())?;
        if buf.is_empty() {
            return Ok(());
        }
        let _gate = self.gate()?;
        let [head, middle, tail] = self.split(lba, buf.len());
        let (first, rest) = buf.split_at_mut(head.2);
        let (body, last) = rest.split_at_mut(middle.2);
        let mut bounce = Vec::new();
        for (part, out) in [(head, first), (tail, last)] {
            if !out.is_empty() {
                bounce.resize(self.physical as usize, 0);
                self.read_whole(part.0, &mut bounce)?;
                out.copy_from_slice(&bounce[part.1..part.1 + part.2]);
            }
        }
        self.read_whole(middle.0, body)
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.check_range(lba, buf.len())?;
        if self.read_only() {
            return Err(BlockError::ReadOnly);
        }
        if buf.is_empty() {
            return Ok(());
        }
        let _gate = self.gate()?;
        let [head, middle, tail] = self.split(lba, buf.len());
        let (first, rest) = buf.split_at(head.2);
        let (body, last) = rest.split_at(middle.2);
        let mut bounce = Vec::new();
        // A partial block is read, changed and written back while the gate is held.
        let mut patch = |part: (u64, usize, usize), new: &[u8]| {
            if new.is_empty() {
                return Ok(());
            }
            bounce.resize(self.physical as usize, 0);
            self.read_whole(part.0, &mut bounce)?;
            bounce[part.1..part.1 + part.2].copy_from_slice(new);
            self.write_whole(part.0, &bounce)
        };
        patch(head, first)?;
        self.write_whole(middle.0, body)?;
        patch(tail, last)
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.check_alive()?;
        if self.unit.no_cache.load(Ordering::Relaxed) || self.read_only() {
            return Ok(());
        }
        let _gate = self.gate()?;
        self.unit.transfer(
            Direction::Flush,
            &scsi::SYNCHRONIZE_CACHE_10,
            &mut Data::None,
            self.deadline(),
        )
    }

    fn read_only(&self) -> bool {
        self.unit.write_protected.load(Ordering::Relaxed)
    }
}

enum Stage {
    Inquiry,
    /// Waiting for TEST UNIT READY to pass, until the deadline.
    Starting {
        deadline: u64,
    },
    Capacity,
    Announced {
        id: DiskId,
        medium: u32,
    },
    Empty,
    Unused,
}

struct Entry<L: RawMutex> {
    unit: Arc<Unit<L>>,
    stage: Stage,
    next: u64,
    failures: u8,
    vendor: String,
    model: String,
    revision: String,
    removable: bool,
    /// MODE SENSE broke the transport, it is not asked again.
    skip_mode_sense: bool,
}

/// Brings disks up and watches removable media. Give it a thread of its own and call
/// [`StorageWorker::run_once`] for ever: a slow disk then never delays input devices.
pub struct StorageWorker<L: RawMutex> {
    shared: Arc<Shared<L>>,
    units: Vec<Entry<L>>,
    seen: u32,
    next_disk: DiskId,
}

impl<L: RawMutex + Send + Sync + 'static> StorageWorker<L> {
    pub(crate) fn new(shared: Arc<Shared<L>>) -> StorageWorker<L> {
        StorageWorker {
            shared,
            units: Vec::new(),
            seen: 0,
            next_disk: 1,
        }
    }

    /// Does what is due, or sleeps until there is work or `timeout_us` has passed.
    pub fn run_once(&mut self, timeout_us: u64) {
        let env = self.shared.env;
        self.seen = self.shared.signal.load(Ordering::Acquire);
        // Taken out first: the lock must not be held while the list is worked on.
        let incoming = core::mem::take(&mut *self.shared.incoming.lock());
        for unit in incoming {
            self.units.push(Entry {
                unit,
                stage: Stage::Inquiry,
                next: 0,
                failures: 0,
                vendor: String::new(),
                model: String::new(),
                revision: String::new(),
                removable: false,
                skip_mode_sense: false,
            });
        }
        let mut worked = false;
        let mut i = 0;
        while i < self.units.len() {
            let gone = self.units[i].unit.transport.gone();
            let stale = matches!(self.units[i].stage, Stage::Announced { medium, .. }
                if medium != self.units[i].unit.medium.load(Ordering::Acquire));
            if (gone || stale)
                && let Stage::Announced { id, .. } = self.units[i].stage
            {
                self.shared.sink.disk_removed(id);
                self.units[i].stage = Stage::Empty;
                self.units[i].next = env.now_us() + MEDIA_POLL_US;
                worked = true;
            }
            if gone {
                self.units.remove(i);
                worked = true;
                continue;
            }
            if self.units[i].next <= env.now_us() {
                worked |= self.step(i);
            }
            i += 1;
        }
        if worked {
            return;
        }
        let now = env.now_us();
        let due = self.units.iter().map(|u| u.next).min().unwrap_or(u64::MAX);
        let wait = due.saturating_sub(now).min(timeout_us);
        if wait > 0 {
            let shared = &self.shared;
            let seen = self.seen;
            env.block_on(shared.key(), wait, &mut || {
                shared.signal.load(Ordering::Acquire) != seen
            });
        }
    }

    /// Advances one unit by one command. Returns true when something happened that
    /// should be followed up at once.
    fn step(&mut self, index: usize) -> bool {
        let env = self.shared.env;
        let e = &mut self.units[index];
        let unit = e.unit.clone();
        let t = &unit.transport;
        if matches!(e.stage, Stage::Unused)
            || (matches!(e.stage, Stage::Announced { .. }) && !e.removable)
        {
            e.next = u64::MAX;
            return false;
        }
        // Somebody is reading or writing: that is proof enough of life, look again later.
        let Some(_gate) = t.try_lock() else {
            e.next = env.now_us() + READY_POLL_US;
            return false;
        };
        let now = env.now_us();
        let result = match e.stage {
            Stage::Inquiry => {
                let mut d = [0u8; scsi::INQUIRY_LEN];
                t.command(unit.lun, &scsi::INQUIRY, Data::In(&mut d), DATA_TIMEOUT_US)
                    .map(|r| match r {
                        Reply::Good { moved: Some(n), .. } if n >= 8 => {
                            // Qualifier 3: no unit here. Types 0 and 0x0E are disks.
                            let kind = d[0] & 0x1F;
                            if d[0] >> 5 == 3 || (kind != 0 && kind != 0x0E) {
                                env.log(
                                    Level::Info,
                                    format_args!(
                                        "usb: storage unit {} of type {kind} is not a disk",
                                        unit.lun
                                    ),
                                );
                                e.stage = Stage::Unused;
                            } else {
                                e.removable = d[1] & 0x80 != 0;
                                e.vendor = scsi::text(&d[8..16]);
                                e.model = scsi::text(&d[16..32]);
                                e.revision = scsi::text(&d[32..36]);
                                e.stage = Stage::Starting {
                                    deadline: now + READY_LIMIT_US,
                                };
                            }
                            e.failures = 0;
                            e.next = now;
                        }
                        _ => {
                            e.failures += 1;
                            e.next = now + READY_POLL_US;
                            if e.failures >= 5 {
                                env.log(
                                    Level::Error,
                                    format_args!("usb: storage device does not answer INQUIRY"),
                                );
                                e.stage = Stage::Unused;
                            }
                        }
                    })
            }
            Stage::Starting { deadline } => t
                .command(
                    unit.lun,
                    &scsi::TEST_UNIT_READY,
                    Data::None,
                    DATA_TIMEOUT_US,
                )
                .and_then(|r| {
                    let s = match r {
                        Reply::Good { .. } => {
                            e.stage = Stage::Capacity;
                            e.failures = 0;
                            e.next = now;
                            return Ok(());
                        }
                        Reply::Check { sense, .. } => sense,
                    };
                    e.next = now + READY_POLL_US;
                    match (s.key, s.asc) {
                        (scsi::KEY_NOT_READY, scsi::ASC_NO_MEDIUM) => e.stage = Stage::Empty,
                        // 04/02: the unit waits for a start command.
                        (scsi::KEY_NOT_READY, scsi::ASC_NOT_READY) if s.ascq == 2 => {
                            t.command(unit.lun, &scsi::START_UNIT, Data::None, DATA_TIMEOUT_US)?;
                        }
                        (scsi::KEY_UNIT_ATTENTION, _) => e.next = now + 10_000,
                        _ => {}
                    }
                    if now >= deadline && !matches!(e.stage, Stage::Empty) {
                        env.log(Level::Warn, format_args!("usb: disk does not become ready"));
                        e.stage = Stage::Empty;
                    }
                    Ok(())
                }),
            Stage::Capacity => unit.capacity().and_then(|r| match r {
                Ok((blocks, size)) => {
                    let total = blocks.checked_mul(size as u64);
                    if blocks == 0 || !matches!(size, 512 | 4096) || total.is_none() {
                        env.log(
                            Level::Warn,
                            format_args!(
                                "usb: disk with {blocks} blocks of {size} bytes is not usable"
                            ),
                        );
                        e.stage = Stage::Unused;
                        return Ok(());
                    }
                    // Devices without mode pages fail this, some badly. They are then
                    // taken to be writable, a write still reports the protection.
                    let mut protected = false;
                    if !e.skip_mode_sense {
                        let mut mode = [0u8; 4];
                        e.skip_mode_sense = true;
                        let r = t.command(
                            unit.lun,
                            &scsi::MODE_SENSE_6,
                            Data::In(&mut mode),
                            DATA_TIMEOUT_US,
                        )?;
                        e.skip_mode_sense = false;
                        protected = matches!(r, Reply::Good { moved: Some(n), .. } if n >= 3)
                            && mode[2] & 0x80 != 0;
                    }
                    unit.write_protected.store(protected, Ordering::Relaxed);
                    unit.no_cache.store(false, Ordering::Relaxed);
                    unit.removable.store(e.removable, Ordering::Relaxed);
                    *unit.blocks.lock() = (blocks, size);
                    let medium = unit.medium.load(Ordering::Acquire);
                    let id = self.next_disk;
                    self.next_disk = self.next_disk.wrapping_add(1);
                    let disk = Arc::new(Disk {
                        unit: unit.clone(),
                        medium,
                        blocks: blocks * (size as u64 / 512),
                        physical: size,
                    });
                    let info = DiskInfo {
                        vendor: e.vendor.clone(),
                        model: e.model.clone(),
                        revision: e.revision.clone(),
                        serial: unit.identity.serial.clone(),
                        usb_vendor: unit.identity.vendor,
                        usb_product: unit.identity.product,
                        lun: unit.lun,
                        removable: e.removable,
                        read_only: protected,
                        blocks: disk.blocks,
                        physical_block_size: size,
                    };
                    e.stage = Stage::Announced { id, medium };
                    e.next = now + MEDIA_POLL_US;
                    e.failures = 0;
                    // The kernel may read the partition table from inside this call.
                    drop(_gate);
                    self.shared.sink.disk_added(id, disk, &info);
                    Ok(())
                }
                Err(reply) => {
                    e.failures += 1;
                    e.next = now + READY_POLL_US;
                    let no_medium = matches!(reply, Reply::Check { sense, .. }
                        if sense.asc == scsi::ASC_NO_MEDIUM);
                    if no_medium || e.failures >= 8 {
                        e.stage = Stage::Empty;
                        e.failures = 0;
                    }
                    Ok(())
                }
            }),
            Stage::Announced { .. } => t
                .command(
                    unit.lun,
                    &scsi::TEST_UNIT_READY,
                    Data::None,
                    DATA_TIMEOUT_US,
                )
                .map(|r| {
                    e.failures = 0;
                    e.next = now + MEDIA_POLL_US;
                    if let Reply::Check { sense: s, .. } = r
                        && ((s.key == scsi::KEY_NOT_READY && s.asc == scsi::ASC_NO_MEDIUM)
                            || (s.key == scsi::KEY_UNIT_ATTENTION
                                && s.asc == scsi::ASC_MEDIUM_CHANGED))
                    {
                        unit.medium_changed();
                        e.next = now;
                    }
                }),
            Stage::Empty => t
                .command(
                    unit.lun,
                    &scsi::TEST_UNIT_READY,
                    Data::None,
                    DATA_TIMEOUT_US,
                )
                .map(|r| {
                    e.failures = 0;
                    e.next = now + MEDIA_POLL_US;
                    match r {
                        Reply::Good { .. } => {
                            e.stage = Stage::Capacity;
                            e.failures = 0;
                            e.next = now;
                        }
                        Reply::Check { sense, .. } if sense.key == scsi::KEY_UNIT_ATTENTION => {
                            e.next = now + 100_000;
                        }
                        Reply::Check { .. } => {}
                    }
                }),
            Stage::Unused => return false,
        };
        match result {
            Ok(()) => e.next <= now,
            Err(Fault::Gone) => true,
            Err(Fault::Transport { recovered }) => {
                e.failures = e.failures.saturating_add(1);
                e.next = now + READY_POLL_US;
                if matches!(e.stage, Stage::Announced { .. }) {
                    // Reads and writes report their own errors, the disk stays.
                    e.next = now + MEDIA_POLL_US * 5;
                } else if e.failures >= 8 {
                    env.log(Level::Error, format_args!("usb: storage device gives up"));
                    e.stage = Stage::Unused;
                } else if !recovered || e.failures.is_multiple_of(3) {
                    // The gate is not needed while the run loop resets the port.
                    if t.request_reset().is_err() {
                        e.next = now + MEDIA_POLL_US;
                    }
                }
                false
            }
        }
    }
}
