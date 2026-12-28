//! Bulk-only transport. "USB Mass Storage Class Bulk-Only Transport" revision 1.0.

use super::scsi::{self, Sense};
use crate::host::{ControlData, DeviceId, HostController, Setup, UsbError, UsbResult};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use fe_hal::{Env, Level, Mutex, RawMutex};

const CBW_SIGNATURE: u32 = 0x4342_5355;
const CSW_SIGNATURE: u32 = 0x5342_5355;
const CBW_LEN: usize = 31;
const CSW_LEN: usize = 13;
/// Class requests, section 3.
const REQUEST_RESET: u8 = 0xFF;
const REQUEST_MAX_LUN: u8 = 0xFE;

const CBW_TIMEOUT_US: u64 = 10_000_000;
/// The status can take long after a write while the device moves blocks around.
const CSW_TIMEOUT_US: u64 = 30_000_000;
const CONTROL_TIMEOUT_US: u64 = 5_000_000;
/// How long a command sequence may wait for the one in front of it.
const GATE_TIMEOUT_US: u64 = 120_000_000;
/// How long a caller waits for the port reset done by the run loop.
const RESET_WAIT_US: u64 = 20_000_000;

pub enum Data<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

impl Data<'_> {
    fn len(&self) -> usize {
        match self {
            Data::None => 0,
            Data::In(b) => b.len(),
            Data::Out(b) => b.len(),
        }
    }
}

/// Result of a command that the device answered properly.
#[derive(Debug)]
pub enum Reply {
    /// The command passed. `moved` is `None` when the data stage was cut off by a stall.
    Good { moved: Option<usize>, residue: u32 },
    /// The command failed, with the reason from REQUEST SENSE. `complete` says whether
    /// all data moved all the same, which counts for a recovered error.
    Check { sense: Sense, complete: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    Gone,
    /// The transport broke. `recovered` says whether reset recovery worked.
    Transport {
        recovered: bool,
    },
}

struct Link {
    device: DeviceId,
    gone: bool,
    paused: bool,
    reset_wanted: bool,
    /// Counts finished port resets.
    generation: u32,
}

/// The pipes of one mass storage interface, shared by its logical units.
pub struct Transport<L: RawMutex> {
    pub env: &'static dyn Env,
    host: Arc<dyn HostController>,
    link: Mutex<L, Link>,
    /// Transfers that are inside the controller right now.
    active: AtomicU32,
    /// Held for one command with its data and status, or for a longer sequence.
    busy: AtomicBool,
    tag: AtomicU32,
    pub interface: u8,
    ep_in: u8,
    ep_out: u8,
}

/// The right to send commands. A plain spin lock cannot be used since transfers sleep.
pub struct Gate<'a, L: RawMutex>(&'a Transport<L>);

impl<L: RawMutex> Drop for Gate<'_, L> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
        self.0.env.notify(self.0.gate_key());
    }
}

impl<L: RawMutex> Transport<L> {
    pub fn new(
        env: &'static dyn Env,
        host: Arc<dyn HostController>,
        device: DeviceId,
        interface: u8,
        ep_in: u8,
        ep_out: u8,
    ) -> Transport<L> {
        Transport {
            env,
            host,
            link: Mutex::new(Link {
                device,
                gone: false,
                paused: false,
                reset_wanted: false,
                generation: 0,
            }),
            active: AtomicU32::new(0),
            busy: AtomicBool::new(false),
            tag: AtomicU32::new(1),
            interface,
            ep_in,
            ep_out,
        }
    }

    fn gate_key(&self) -> usize {
        &self.busy as *const _ as usize
    }
    fn idle_key(&self) -> usize {
        &self.active as *const _ as usize
    }
    fn reset_key(&self) -> usize {
        &self.tag as *const _ as usize
    }

    pub fn gone(&self) -> bool {
        self.link.lock().gone
    }

    fn try_take(&self) -> bool {
        self.busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    pub fn try_lock(&self) -> Option<Gate<'_, L>> {
        self.try_take().then(|| Gate(self))
    }

    pub fn lock(&self) -> Result<Gate<'_, L>, Fault> {
        let mut taken = false;
        self.env
            .block_on(self.gate_key(), GATE_TIMEOUT_US, &mut || {
                if !taken {
                    taken = self.try_take();
                }
                taken || self.gone()
            });
        if !taken {
            return Err(if self.gone() {
                Fault::Gone
            } else {
                Fault::Transport { recovered: true }
            });
        }
        let gate = Gate(self);
        if self.gone() {
            return Err(Fault::Gone);
        }
        Ok(gate)
    }

    // Called by the run loop.

    /// No transfer starts after this. The controller ends the running ones when the
    /// device is detached.
    pub fn kill(&self) {
        self.link.lock().gone = true;
        self.env.notify(self.gate_key());
        self.env.notify(self.reset_key());
    }

    /// Waits until no thread is inside the controller with the old device number, so that
    /// the number can be given to another device safely.
    pub fn wait_idle(&self) {
        let ok = self.env.block_on(self.idle_key(), 2_000_000, &mut || {
            self.active.load(Ordering::Acquire) == 0
        });
        if !ok {
            self.env.log(
                Level::Error,
                format_args!("usb: a disk transfer did not end after detach"),
            );
        }
    }

    pub fn reset_wanted(&self) -> bool {
        let l = self.link.lock();
        l.reset_wanted && !l.gone
    }

    pub fn pause(&self) {
        self.link.lock().paused = true;
    }

    /// The device was reset and set up again under a new number.
    pub fn resume(&self, device: DeviceId) {
        {
            let mut l = self.link.lock();
            l.device = device;
            l.paused = false;
            l.reset_wanted = false;
            l.generation = l.generation.wrapping_add(1);
        }
        self.env.notify(self.reset_key());
    }

    /// Asks the run loop to reset the port and waits for it.
    pub fn request_reset(&self) -> Result<(), Fault> {
        let before = {
            let mut l = self.link.lock();
            if l.gone {
                return Err(Fault::Gone);
            }
            l.reset_wanted = true;
            l.generation
        };
        self.env.block_on(self.reset_key(), RESET_WAIT_US, &mut || {
            let l = self.link.lock();
            l.gone || l.generation != before
        });
        let l = self.link.lock();
        if l.gone {
            Err(Fault::Gone)
        } else if l.generation != before {
            Ok(())
        } else {
            Err(Fault::Transport { recovered: false })
        }
    }

    /// Runs one transfer while the device is known to be there.
    fn with_device<T>(&self, f: impl FnOnce(DeviceId) -> UsbResult<T>) -> UsbResult<T> {
        let device = {
            let l = self.link.lock();
            if l.gone || l.paused {
                return Err(UsbError::Gone);
            }
            self.active.fetch_add(1, Ordering::AcqRel);
            l.device
        };
        let r = f(device);
        self.active.fetch_sub(1, Ordering::AcqRel);
        self.env.notify(self.idle_key());
        r
    }

    fn control(&self, setup: Setup, data: ControlData<'_>) -> UsbResult<usize> {
        self.with_device(|d| self.host.control(d, setup, data, CONTROL_TIMEOUT_US))
    }

    fn bulk_in(&self, buf: &mut [u8], timeout: u64) -> UsbResult<usize> {
        let len = buf.len();
        self.with_device(|d| self.host.bulk_in(d, self.ep_in, buf, timeout))
            .map(|n| n.min(len))
    }

    fn bulk_out(&self, data: &[u8], timeout: u64) -> UsbResult<usize> {
        self.with_device(|d| self.host.bulk_out(d, self.ep_out, data, timeout))
            .map(|n| n.min(data.len()))
    }

    /// Number of the highest logical unit. Devices with one unit may refuse the request.
    pub fn max_lun(&self) -> u8 {
        let mut b = [0u8; 1];
        let setup = Setup {
            request_type: 0xA1,
            request: REQUEST_MAX_LUN,
            value: 0,
            index: self.interface as u16,
        };
        match self.control(setup, ControlData::In(&mut b)) {
            Ok(1) => b[0].min(15),
            _ => 0,
        }
    }

    fn clear_halt(&self, endpoint: u8) -> UsbResult<()> {
        // CLEAR_FEATURE(ENDPOINT_HALT), USB 2.0 9.4.1.
        let setup = Setup {
            request_type: 0x02,
            request: 1,
            value: 0,
            index: endpoint as u16,
        };
        self.control(setup, ControlData::None)?;
        self.with_device(|d| self.host.reset_endpoint(d, endpoint))
    }

    /// Reset recovery, section 5.3.4: class reset, then clear both bulk endpoints.
    fn recover(&self) -> Fault {
        let setup = Setup {
            request_type: 0x21,
            request: REQUEST_RESET,
            value: 0,
            index: self.interface as u16,
        };
        let ok = self.control(setup, ControlData::None).is_ok()
            && self.clear_halt(self.ep_in).is_ok()
            && self.clear_halt(self.ep_out).is_ok();
        if self.gone() {
            Fault::Gone
        } else {
            Fault::Transport { recovered: ok }
        }
    }

    fn broken(&self, why: &str) -> Fault {
        if self.gone() {
            return Fault::Gone;
        }
        self.env.log(
            Level::Warn,
            format_args!("usb: storage transport error ({why}), resetting"),
        );
        self.recover()
    }

    /// Sends one command and reads its status. The caller holds the gate.
    fn exchange(
        &self,
        lun: u8,
        command: &[u8],
        data: &mut Data<'_>,
        timeout: u64,
    ) -> Result<(u8, u32, Option<usize>), Fault> {
        let tag = self.tag.fetch_add(1, Ordering::Relaxed);
        let length = data.len();
        let mut cbw = [0u8; CBW_LEN];
        cbw[0..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        cbw[4..8].copy_from_slice(&tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(length as u32).to_le_bytes());
        cbw[12] = if matches!(data, Data::In(_)) { 0x80 } else { 0 };
        cbw[13] = lun;
        let n = command.len().min(16);
        cbw[14] = n as u8;
        cbw[15..15 + n].copy_from_slice(&command[..n]);

        // 5.3.1: a stall of the command calls for reset recovery, like any other error.
        match self.bulk_out(&cbw, CBW_TIMEOUT_US) {
            Ok(CBW_LEN) => {}
            Err(UsbError::Gone) => return Err(self.broken("command")),
            _ => return Err(self.broken("command not accepted")),
        }

        let mut csw = [0u8; CSW_LEN];
        let mut have_csw = None;
        let mut moved = Some(0);
        if length > 0 {
            let r = match data {
                Data::In(buf) => {
                    let r = self.bulk_in(buf, timeout);
                    // Some devices skip the data stage and send the status in its place.
                    if r == Ok(CSW_LEN)
                        && length > CSW_LEN
                        && buf[0..4] == CSW_SIGNATURE.to_le_bytes()
                        && buf[4..8] == tag.to_le_bytes()
                    {
                        csw.copy_from_slice(&buf[..CSW_LEN]);
                        have_csw = Some(CSW_LEN);
                        Ok(0)
                    } else {
                        r
                    }
                }
                Data::Out(buf) => self.bulk_out(buf, timeout),
                Data::None => Ok(0),
            };
            match r {
                Ok(n) => moved = Some(n),
                // 6.7.2 and 6.7.3: clear the pipe, then read the status.
                Err(UsbError::Stall) => {
                    let pipe = if matches!(data, Data::In(_)) {
                        self.ep_in
                    } else {
                        self.ep_out
                    };
                    if self.clear_halt(pipe).is_err() {
                        return Err(self.broken("data stall not cleared"));
                    }
                    moved = None;
                }
                Err(_) => return Err(self.broken("data")),
            }
        }

        let got = match have_csw {
            Some(n) => n,
            None => {
                let mut r = self.bulk_in(&mut csw, CSW_TIMEOUT_US);
                // Figure 2: one retry after a stall. A zero length packet that ends the
                // data stage can also arrive first.
                if r == Err(UsbError::Stall) && self.clear_halt(self.ep_in).is_ok() || r == Ok(0) {
                    r = self.bulk_in(&mut csw, CSW_TIMEOUT_US);
                }
                match r {
                    Ok(n) => n,
                    Err(_) => return Err(self.broken("no status")),
                }
            }
        };
        // 6.3.1: valid means 13 bytes, the signature and our tag.
        if got != CSW_LEN
            || csw[0..4] != CSW_SIGNATURE.to_le_bytes()
            || csw[4..8] != tag.to_le_bytes()
        {
            return Err(self.broken("invalid status"));
        }
        let residue = u32::from_le_bytes([csw[8], csw[9], csw[10], csw[11]]);
        match csw[12] {
            0 | 1 => Ok((csw[12], residue.min(length as u32), moved)),
            2 => Err(self.broken("phase error")),
            _ => Err(self.broken("unknown status")),
        }
    }

    /// One command, with REQUEST SENSE when it fails. The caller holds the gate.
    pub fn command(
        &self,
        lun: u8,
        command: &[u8],
        mut data: Data<'_>,
        timeout: u64,
    ) -> Result<Reply, Fault> {
        let length = data.len();
        let (status, residue, moved) = self.exchange(lun, command, &mut data, timeout)?;
        let complete = moved == Some(length) && residue == 0;
        if status == 0 {
            return Ok(Reply::Good { moved, residue });
        }
        let mut sense = [0u8; scsi::SENSE_LEN];
        let (status, _, moved) = self.exchange(
            lun,
            &scsi::REQUEST_SENSE,
            &mut Data::In(&mut sense),
            CSW_TIMEOUT_US,
        )?;
        let n = match (status, moved) {
            (0, Some(n)) => n.min(sense.len()),
            _ => 0,
        };
        Ok(Reply::Check {
            sense: scsi::parse_sense(&sense[..n]),
            complete,
        })
    }
}
