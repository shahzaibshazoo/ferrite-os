//! Terminals: the serial console and pseudo terminals.
//!
//! `fe-tty` decides what a key press or an escape character means. Here are the locks, the waiting,
//! the signals and the nodes in /dev. The console is a pseudo terminal too, whose master end is held by
//! two kernel threads that move bytes to and from the serial port.

use super::serial;
use crate::file::{File, OpenFile, Terminal};
use crate::mm::space::AddressSpace;
use crate::sync::{Once, Sleep, SpinLock, WaitQueue};
use crate::time::{now_ns, realtime};
use crate::user::calls::Call;
use crate::user::{self, signal, table};
use crate::{dev, sched, uart};
use alloc::format;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::fs::{FileType, Stat, open};
use fe_abi::process::{SIGTTIN, SIGTTOU};
use fe_abi::tty::*;
use fe_abi::{Errno, Result};
use fe_tty::{Access, Caller, Effects, Outcome, Pty, ReadOp, ReadStep};
use fe_vfs::{Entry, Perm};

/// Bytes handled at a time with interrupts masked.
const PIECE: usize = 1024;
const MAX_TERMINALS: usize = 256;
const MAX_USER_TERMINALS: usize = 64;

/// One terminal with the queues of those who wait for it.
struct Line {
    /// N of /dev/pts/N, None for the console.
    number: Option<u32>,
    pty: SpinLock<Pty>,
    readers: WaitQueue,
    writers: WaitQueue,
    /// Both directions of the master end.
    master: WaitQueue,
    created: i64,
    owner: (u32, u32),
}

static CONSOLE: Once<Arc<Line>> = Once::new();
/// Numbers of pseudo terminals in use, storing the owner's real UID.
static NUMBERS: SpinLock<Vec<Option<u32>>> = SpinLock::new(Vec::new());

/// The program that runs now, as the line discipline sees it. None for kernel threads.
fn caller() -> Option<Caller> {
    let p = user::current()?;
    let group = table::group_of(p.pid)?;
    Some(Caller {
        session: table::session_of(p.pid)?.id,
        group,
        ignores_ttin: p.ignores(SIGTTIN),
        ignores_ttou: p.ignores(SIGTTOU),
        orphaned: table::is_orphaned(group),
    })
}

/// Why an attempt did not work.
enum Refusal {
    /// A program in the background. The signal goes to its group.
    Background(fe_tty::Signal),
    Error(Errno),
}

impl From<Errno> for Refusal {
    fn from(e: Errno) -> Refusal {
        Refusal::Error(e)
    }
}

impl Refusal {
    fn deliver(self) -> Errno {
        match self {
            Refusal::Background(s) => {
                signal::send_group(s.group, s.signo);
                Errno::EINTR
            }
            Refusal::Error(e) => e,
        }
    }
}

fn allow(access: Access) -> core::result::Result<(), Refusal> {
    match access {
        Access::Allowed => Ok(()),
        Access::Stop(s) => Err(Refusal::Background(s)),
        Access::Refused(e) => Err(Refusal::Error(e)),
    }
}

impl Line {
    fn new(number: Option<u32>, owner: (u32, u32)) -> Result<Arc<Line>> {
        Ok(Arc::new(Line {
            number,
            pty: SpinLock::new(Pty::new()?),
            readers: WaitQueue::new(),
            writers: WaitQueue::new(),
            master: WaitQueue::new(),
            created: realtime(),
            owner,
        }))
    }

    /// Called without the lock.
    fn apply(&self, effects: &Effects) {
        for s in effects.signals() {
            signal::send_group(s.group, s.signo);
        }
        if effects.terminal_readable {
            self.readers.wake_all();
        }
        if effects.terminal_writable {
            self.writers.wake_all();
        }
        if effects.master_readable || effects.master_writable {
            self.master.wake_all();
        }
    }

    /// Repeats an operation until it gives something else than EAGAIN.
    fn retry(
        &self,
        queue: &WaitQueue,
        how: Sleep,
        mut operation: impl FnMut(&mut Pty) -> core::result::Result<Outcome<usize>, Refusal>,
    ) -> Result<usize> {
        let done = queue.wait_io(how, || {
            // An own statement, the lock must not be held when the answer is looked at.
            let r = operation(&mut self.pty.lock());
            match r {
                Err(Refusal::Error(Errno::EAGAIN)) => None,
                r => Some(r),
            }
        })?;
        match done {
            Ok(o) => {
                self.apply(&o.effects);
                Ok(o.value)
            }
            Err(refusal) => Err(refusal.deliver()),
        }
    }

    fn open(self: &Arc<Self>) -> Result<Arc<dyn File>> {
        self.pty.lock().open_terminal()?;
        Ok(Arc::new(TerminalEnd(self.clone())))
    }

    fn read(&self, buf: &mut [u8], how: Sleep) -> Result<usize> {
        let mut op = ReadOp::new(how.deadline == Sleep::NOT.deadline);
        let mut time_limit = None;
        loop {
            let wait = Sleep {
                deadline: how.deadline.min(time_limit.unwrap_or(u64::MAX)),
                ..how
            };
            let mut new_limit = time_limit;
            let answer = self.readers.wait_for(wait, || {
                let who = caller();
                let mut pty = self.pty.lock();
                if let Some(who) = who
                    && let Err(refusal) = allow(pty.check_read(&who))
                {
                    return Some(Err(refusal));
                }
                match pty.terminal_read(&mut op, buf, now_ns()) {
                    Err(e) => Some(Err(e.into())),
                    Ok(o) => match o.value {
                        ReadStep::Done(n) => Some(Ok(Some((n, o.effects)))),
                        ReadStep::Wait { deadline } => {
                            new_limit = deadline;
                            // With another time limit the sleep has to start again.
                            (deadline != time_limit).then_some(Ok(None))
                        }
                    },
                }
            });
            match answer {
                Ok(Ok(Some((n, effects)))) => {
                    self.apply(&effects);
                    return Ok(n);
                }
                Ok(Ok(None)) => time_limit = new_limit,
                Ok(Err(refusal)) => return Err(refusal.deliver()),
                Err(Errno::ETIMEDOUT) if now_ns() < how.deadline => {}
                Err(Errno::ETIMEDOUT) => return Err(Errno::EAGAIN),
                Err(e) => {
                    // A signal. What has been collected so far is not lost.
                    let rest = self.pty.lock().terminal_read_interrupted(buf);
                    let Some(o) = rest else { return Err(e) };
                    self.apply(&o.effects);
                    return Ok(o.value);
                }
            }
        }
    }

    fn write(&self, buf: &[u8], how: Sleep) -> Result<usize> {
        let mut done = 0;
        while done < buf.len() {
            let piece = &buf[done..buf.len().min(done + PIECE)];
            let r = self.retry(&self.writers, how, |pty| {
                if let Some(who) = caller() {
                    allow(pty.check_write(&who))?;
                }
                Ok(pty.terminal_write(piece)?)
            });
            match r {
                Ok(n) => done += n,
                Err(e) if done == 0 => return Err(e),
                Err(_) => break,
            }
        }
        Ok(done)
    }

    /// Fails unless the program may change the terminal.
    fn may_change(&self, who: Option<Caller>) -> Result<()> {
        let Some(who) = who else { return Ok(()) };
        let access = self.pty.lock().check_change(&who);
        allow(access).map_err(Refusal::deliver)
    }

    fn ioctl(
        &self,
        request: usize,
        at: usize,
        space: &AddressSpace,
        is_master: bool,
        flags: u32,
    ) -> Result<usize> {
        // The program behind the master is no part of the session and may change everything.
        let who = if is_master { None } else { caller() };
        let need_write = || {
            if flags & open::WRITE == 0 {
                Err(Errno::EBADF)
            } else {
                Ok(())
            }
        };
        match request {
            IOCTL_GET_WINSIZE => {
                let size = self.pty.lock().winsize();
                space.put(at, &size)?;
            }
            IOCTL_SET_WINSIZE => {
                need_write()?;
                let size: WinSize = space.get(at)?;
                self.may_change(who)?;
                let effects = self.pty.lock().set_winsize(size);
                self.apply(&effects);
            }
            IOCTL_GET_TERMIOS => {
                let modes = self.pty.lock().termios();
                space.put(at, &modes)?;
            }
            IOCTL_SET_TERMIOS => {
                need_write()?;
                let modes: Termios = space.get(at)?;
                self.may_change(who)?;
                let effects = self.pty.lock().set_termios(modes);
                self.apply(&effects);
            }
            IOCTL_GET_FOREGROUND => {
                let group = self.pty.lock().foreground();
                space.put(at, &group)?;
            }
            IOCTL_SET_FOREGROUND => {
                need_write()?;
                let group: i32 = space.get(at)?;
                let session = self.pty.lock().tty().session();
                if session == 0 || who.is_none_or(|w| w.session != session) {
                    return Err(Errno::ENOTTY);
                }
                if !table::group_in_session(group, session) {
                    return Err(Errno::EPERM);
                }
                self.may_change(who)?;
                self.pty.lock().set_foreground(group);
                // Those who wait in the background look again whether they may read.
                self.readers.wake_all();
            }
            IOCTL_BYTES_READY => {
                let pty = self.pty.lock();
                let n = if is_master {
                    pty.master_bytes_ready()
                } else {
                    pty.tty().bytes_ready()
                };
                drop(pty);
                space.put(at, &(n as u32))?;
            }
            IOCTL_GET_PTS => space.put(at, &self.number.ok_or(Errno::ENOTTY)?)?,
            _ => return Err(Errno::ENOTTY),
        }
        Ok(0)
    }

    fn stat(&self) -> Stat {
        Stat {
            kind: FileType::CharDev,
            mode: 0o600,
            uid: self.owner.0,
            gid: self.owner.1,
            nlink: 1,
            mtime: self.created,
            ctime: self.created,
            atime: self.created,
            ..Stat::default()
        }
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        if let Some(n) = self.number
            && let Some(used) = NUMBERS.lock().get_mut(n as usize)
        {
            *used = None;
        }
    }
}

impl Terminal for Line {
    fn acquire(&self, session: i32, group: i32) -> Result<()> {
        self.pty.lock().acquire(session, group)
    }
    fn release(&self, session: i32) {
        self.pty.lock().release(session);
    }
    fn foreground(&self) -> i32 {
        self.pty.lock().foreground()
    }
    fn set_foreground(&self, group: i32) {
        self.pty.lock().set_foreground(group);
        self.readers.wake_all();
    }
    fn open_controlling(&self) -> Result<Arc<dyn File>> {
        Err(Errno::ENXIO)
    }
    fn may_set_foreground(&self, session: i32, group: i32) -> Result<()> {
        let who = caller();
        let tty_session = self.pty.lock().tty().session();
        if tty_session == 0 || tty_session != session || who.is_none_or(|w| w.session != session) {
            return Err(Errno::ENOTTY);
        }
        if !table::group_in_session(group, session) {
            return Err(Errno::EPERM);
        }
        self.may_change(who)
    }
}

/// Controlling-terminal handle stored in a `Session` without pinning an open slave description.
struct ControllingLine(Arc<Line>);

impl Terminal for ControllingLine {
    fn acquire(&self, session: i32, group: i32) -> Result<()> {
        self.0.acquire(session, group)
    }
    fn release(&self, session: i32) {
        self.0.release(session);
    }
    fn foreground(&self) -> i32 {
        self.0.foreground()
    }
    fn set_foreground(&self, group: i32) {
        self.0.set_foreground(group);
    }
    fn open_controlling(&self) -> Result<Arc<dyn File>> {
        self.0.open()
    }
    fn may_set_foreground(&self, session: i32, group: i32) -> Result<()> {
        self.0.may_set_foreground(session, group)
    }
}

/// Where programs run. One object for each open, its descriptors may be shared.
struct TerminalEnd(Arc<Line>);

impl Drop for TerminalEnd {
    fn drop(&mut self) {
        let effects = self.0.pty.lock().close_terminal();
        self.0.apply(&effects);
    }
}

impl File for TerminalEnd {
    fn stat(&self) -> Result<Stat> {
        Ok(self.0.stat())
    }
    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        self.0.read(buf, how)
    }
    fn write(&self, _at: &mut u64, buf: &[u8], how: Sleep) -> Result<usize> {
        self.0.write(buf, how)
    }
    fn ioctl(
        &self,
        request: usize,
        argument: usize,
        space: &AddressSpace,
        flags: u32,
    ) -> Result<usize> {
        self.0.ioctl(request, argument, space, false, flags)
    }
    fn poll(&self) -> u16 {
        self.0.pty.lock().terminal_poll()
    }
    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [Some(&self.0.readers), Some(&self.0.writers), None]
    }
    fn controlling_terminal(&self) -> Option<Arc<dyn Terminal>> {
        Some(Arc::new(ControllingLine(self.0.clone())))
    }
}

/// The side of the terminal window or of the remote login.
struct MasterEnd(Arc<Line>);

impl Drop for MasterEnd {
    fn drop(&mut self) {
        if let Some(n) = self.0.number {
            dev::remove(&format!("pts/{n}"));
        }
        let effects = self.0.pty.lock().close_master();
        self.0.apply(&effects);
    }
}

impl File for MasterEnd {
    fn stat(&self) -> Result<Stat> {
        Ok(self.0.stat())
    }
    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        let n = buf.len().min(4 * PIECE);
        self.0.retry(&self.0.master, how, |pty| {
            Ok(pty.master_read(&mut buf[..n])?)
        })
    }
    fn write(&self, _at: &mut u64, buf: &[u8], how: Sleep) -> Result<usize> {
        let piece = &buf[..buf.len().min(PIECE)];
        self.0
            .retry(&self.0.master, how, |pty| Ok(pty.master_write(piece)?))
    }
    fn ioctl(
        &self,
        request: usize,
        argument: usize,
        space: &AddressSpace,
        flags: u32,
    ) -> Result<usize> {
        self.0.ioctl(request, argument, space, true, flags)
    }
    fn poll(&self) -> u16 {
        self.0.pty.lock().master_poll()
    }
    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [Some(&self.0.master), None, None]
    }
}

/// A new pseudo terminal with its node in /dev/pts. Returns the master end.
fn new_pair() -> Result<Arc<MasterEnd>> {
    let owner = user::current().map_or((0, 0), |p| {
        let i = p.identity();
        (i.real_uid, i.real_gid)
    });
    let number = {
        let mut used = NUMBERS.lock();
        if owner.0 != 0 {
            let owned = used.iter().filter(|u| **u == Some(owner.0)).count();
            if owned >= MAX_USER_TERMINALS {
                return Err(Errno::ENOSPC);
            }
        }
        let i = used.iter().position(Option::is_none).unwrap_or(used.len());
        if i == MAX_TERMINALS {
            return Err(Errno::ENOSPC);
        }
        if i == used.len() {
            used.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            used.push(Some(owner.0));
        } else {
            used[i] = Some(owner.0);
        }
        i as u32
    };
    // From here on the number is given back when the line is dropped.
    let line = Line::new(Some(number), owner).inspect_err(|_| {
        NUMBERS.lock()[number as usize] = None;
    })?;
    let master = Arc::new(MasterEnd(line.clone()));
    let end = Arc::downgrade(&line);
    dev::add(
        &format!("pts/{number}"),
        Perm::owned(0o600, owner.0, owner.1),
        move |_| end.upgrade().ok_or(Errno::EIO)?.open(),
    )?;
    Ok(master)
}

/// OPENPTY
pub fn open_pair(c: &Call) -> Result<usize> {
    let master = new_pair()?;
    let terminal = master.0.open()?;
    let both = open::READ | open::WRITE;
    crate::file::calls::add_pair(
        c,
        c.args[0],
        OpenFile::new(master, both),
        OpenFile::new(terminal, both),
        false,
    )
}

/// What the first program gets as input, output and error output.
pub fn console() -> Result<Arc<OpenFile>> {
    let line = CONSOLE.get().ok_or(Errno::ENXIO)?;
    Ok(OpenFile::new(line.open()?, open::READ | open::WRITE))
}

/// Waits until the serial port has sent what programs wrote to the console, at most two seconds.
pub fn drain() {
    if let Some(line) = CONSOLE.get() {
        let how = Sleep::until(now_ns() + 2_000_000_000);
        let _ = line
            .writers
            .wait_until(how, || line.pty.lock().master_bytes_ready() == 0);
        let _port = uart::PORT.lock();
    }
}

/// Moves output of the console to the serial port.
fn send_output(line: &Line) {
    let mut buf = [0; 128];
    loop {
        let _ = line.master.wait_until(Sleep::FOREVER, || {
            let pty = line.pty.lock();
            pty.master_bytes_ready() > 0 && !pty.tty().is_stopped()
        });
        // Taken first, so that `drain` can tell when the last bytes have left.
        let effects = {
            let _port = uart::PORT.lock();
            let r = line.pty.lock().master_read(&mut buf);
            if let Ok(o) = r {
                buf[..o.value].iter().for_each(|&b| uart::send_patiently(b));
                Some(o.effects)
            } else {
                None
            }
        };
        if let Some(effects) = effects {
            line.apply(&effects);
        }
    }
}

/// Moves what arrives at the serial port to the console.
fn take_input(line: &Line) {
    let mut buf = [0; 64];
    loop {
        let n = serial::receive(&mut buf);
        let mut rest = &buf[..n];
        while !rest.is_empty() {
            let r = line.pty.lock().master_write(rest);
            let taken = match r {
                Ok(o) => {
                    line.apply(&o.effects);
                    o.value
                }
                Err(_) => 0,
            };
            // Nobody reads and the buffer is full: this byte is lost, a Ctrl-C behind it is not.
            rest = &rest[taken.max(1)..];
        }
    }
}

pub fn init() -> Result<()> {
    dev::tree().add("pts", Perm::new(0o755), Entry::Dir)?;
    dev::add("ptmx", Perm::new(0o666), |_| Ok(new_pair()?))?;
    dev::add("console", Perm::new(0o600), |_| {
        CONSOLE.get().ok_or(Errno::ENXIO)?.open()
    })?;
    // The terminal that the program belongs to, whatever its number is.
    dev::add("tty", Perm::new(0o666), |_| {
        let tty = user::current()
            .and_then(|p| table::session_of(p.pid)?.terminal())
            .ok_or(Errno::ENXIO)?;
        tty.open_controlling()
    })?;
    let line = Line::new(None, (0, 0))?;
    CONSOLE.set(line.clone());
    serial::init();
    let input = line.clone();
    sched::spawn("[serial-in]", sched::Class::Fair, move || {
        take_input(&input)
    })?;
    sched::spawn("[serial-out]", sched::Class::Fair, move || {
        send_output(&line)
    })?;
    Ok(())
}
