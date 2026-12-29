//! /dev/input: the events of all keyboards, mice and touch screens in one stream.
//! Every descriptor gets all events from the moment it was opened. Programs may add events,
//! which is how the remote desktop works.

use super::add;
use crate::file::File;
use crate::sync::{Sleep, SpinLock, WaitQueue};
use crate::time::now_ns;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::fs::{POLLIN, POLLOUT, Stat, open};
use fe_abi::input::{EV_ABS, EV_KEY, EV_REL, EV_SYN, InputEvent};
use fe_abi::sys::GID_VIDEO;
use fe_abi::{Errno, Result};
use fe_vfs::Perm;

const RECORD: usize = size_of::<InputEvent>();
/// Events kept for a reader that does not keep up.
const CAPACITY: usize = 2048;
/// From here on only keys and buttons are kept, so that none stays pressed for ever.
const MOVES: usize = CAPACITY / 2;

struct Reader {
    events: SpinLock<VecDeque<InputEvent>>,
    arrived: WaitQueue,
}

static READERS: SpinLock<Vec<Arc<Reader>>> = SpinLock::new(Vec::new());

/// Hands events to every reader. Events without a time get the current one.
pub fn report(events: &[InputEvent]) {
    let now = now_ns();
    // The locks of the readers are taken inside the lock of the list, never the other way round.
    let readers = READERS.lock();
    for r in readers.iter() {
        {
            let mut queue = r.events.lock();
            for e in events {
                let limit = if e.kind == EV_KEY { CAPACITY } else { MOVES };
                if queue.len() < limit {
                    let time_ns = if e.time_ns == 0 { now } else { e.time_ns };
                    queue.push_back(InputEvent { time_ns, ..*e });
                }
            }
        }
        r.arrived.wake_all();
    }
}

struct Input {
    reader: Option<Arc<Reader>>,
}

impl File for Input {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat::default())
    }

    /// Whole records only.
    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        let r = self.reader.as_ref().ok_or(Errno::EBADF)?;
        if buf.len() < RECORD {
            return Err(Errno::EINVAL);
        }
        r.arrived.wait_io(how, || {
            let mut queue = r.events.lock();
            let n = queue.len().min(buf.len() / RECORD);
            for (to, e) in buf
                .as_chunks_mut::<RECORD>()
                .0
                .iter_mut()
                .zip(queue.drain(..n))
            {
                to[0..8].copy_from_slice(&e.time_ns.to_le_bytes());
                to[8..10].copy_from_slice(&e.kind.to_le_bytes());
                to[10..12].copy_from_slice(&e.code.to_le_bytes());
                to[12..16].copy_from_slice(&e.value.to_le_bytes());
            }
            (n > 0).then_some(n * RECORD)
        })
    }

    fn write(&self, _at: &mut u64, buf: &[u8], _how: Sleep) -> Result<usize> {
        if buf.is_empty() || !buf.len().is_multiple_of(RECORD) {
            return Err(Errno::EINVAL);
        }
        let mut events = Vec::new();
        for r in buf.as_chunks::<RECORD>().0 {
            let kind = u16::from_le_bytes([r[8], r[9]]);
            if ![EV_SYN, EV_KEY, EV_REL, EV_ABS].contains(&kind) {
                return Err(Errno::EINVAL);
            }
            events.push(InputEvent {
                time_ns: 0,
                kind,
                code: u16::from_le_bytes([r[10], r[11]]),
                value: i32::from_le_bytes([r[12], r[13], r[14], r[15]]),
            });
        }
        report(&events);
        Ok(buf.len())
    }

    fn poll(&self) -> u16 {
        let waiting = self
            .reader
            .as_ref()
            .is_some_and(|r| !r.events.lock().is_empty());
        POLLOUT | if waiting { POLLIN } else { 0 }
    }

    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [self.reader.as_ref().map(|r| &r.arrived), None, None]
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if let Some(own) = &self.reader {
            READERS.lock().retain(|r| !Arc::ptr_eq(r, own));
        }
    }
}

pub fn init() -> Result<()> {
    let perm = Perm {
        mode: 0o660,
        uid: 0,
        gid: GID_VIDEO,
    };
    add("input", perm, |flags| {
        // Descriptors that only write do not collect events.
        let reader = (flags & open::READ != 0).then(|| {
            Arc::new(Reader {
                events: SpinLock::new(VecDeque::with_capacity(CAPACITY)),
                arrived: WaitQueue::new(),
            })
        });
        if let Some(r) = &reader {
            READERS.lock().push(r.clone());
        }
        Ok(Arc::new(Input { reader }))
    })
}
