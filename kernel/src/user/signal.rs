//! Signals, stopping and faults.
//!
//! There are no handlers in programs. A signal ends or stops the process, is ignored, or is kept
//! until the program asks for it with SIGTAKE.

use super::{Identity, Process, calls::Call, end_thread, memory, table};
use crate::arch::trap::{TrapFrame, class};
use crate::mm::space::Access;
use crate::sched;
use crate::sync::Sleep;
use alloc::sync::Arc;
use core::sync::atomic::Ordering;
use fe_abi::process::*;
use fe_abi::{Errno, Result};

/// Bit n stands for signal n.
pub struct Signals {
    pending: u32,
    ignored: u32,
    noted: u32,
}

impl Signals {
    pub fn new(ignored: u32) -> Signals {
        Signals {
            pending: 0,
            ignored,
            noted: 0,
        }
    }
}

enum Action {
    Nothing,
    Note,
    Stop,
    End,
}

fn default_action(signal: i32) -> Action {
    match signal {
        SIGCHLD | SIGWINCH | SIGCONT => Action::Nothing,
        SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU => Action::Stop,
        _ => Action::End,
    }
}

impl Process {
    pub fn ignores(&self, signal: i32) -> bool {
        self.signals.lock().ignored & (1 << signal) != 0
    }

    /// Signals that a child ignores from the start.
    pub fn ignored_signals(&self) -> u32 {
        self.signals.lock().ignored
    }

    fn stop(&self, signal: i32) {
        if self.is_ending() || self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        for t in self.threads.lock().iter() {
            t.interrupt();
        }
        table::report(self.pid, WaitStatus::Stopped(signal));
    }

    fn resume(&self) {
        if self.stopped.swap(false, Ordering::SeqCst) {
            self.resumed.wake_all();
            table::report(self.pid, WaitStatus::Continued);
        }
    }
}

/// Delivers a signal without asking who sent it. Allowed in every thread, not in interrupt handlers.
pub fn send(p: &Arc<Process>, signal: i32) {
    if !(1..NSIG).contains(&signal) {
        return;
    }
    if signal == SIGCONT {
        p.resume();
    }
    let bit = 1 << signal;
    let action = {
        let mut s = p.signals.lock();
        if signal == SIGKILL || signal == SIGSTOP {
            default_action(signal)
        } else if s.ignored & bit != 0 {
            Action::Nothing
        } else if s.noted & bit != 0 {
            s.pending |= bit;
            Action::Note
        } else {
            default_action(signal)
        }
    };
    match action {
        Action::Nothing => {}
        Action::Note => {
            // Any thread may be the one that asks.
            for t in p.threads.lock().iter() {
                t.notify();
            }
        }
        // The first program runs the machine. It only gets signals that it asked for.
        _ if p.pid == 1 => {}
        Action::Stop => p.stop(signal),
        Action::End => p.begin_end(WaitStatus::Killed(signal)),
    }
}

/// Signal from a terminal or the kernel to a whole group.
pub fn send_group(group: i32, signal: i32) {
    for p in table::members(group) {
        send(&p, signal);
    }
}

fn may_signal(from: &Identity, from_pid: i32, to: &Process, signal: i32) -> bool {
    let target = to.identity();
    from.is_root()
        || from.cred.uid == target.real_uid
        || from.real_uid == target.real_uid
        || (signal == SIGCONT && {
            let session = |pid| table::session_of(pid).map(|s| s.id);
            session(from_pid) == session(to.pid)
        })
}

/// KILL
pub fn kill(c: &Call) -> Result<usize> {
    let (pid, signal) = (c.int(0), c.int(1));
    if !(0..NSIG).contains(&signal) {
        return Err(Errno::EINVAL);
    }
    let me = c.process;
    let targets = match pid {
        -1 => {
            let mut all = table::all();
            all.retain(|p| p.pid != 1 && p.pid != me.pid);
            all
        }
        0 => table::members(table::group_of(me.pid).ok_or(Errno::ESRCH)?),
        p if p > 0 => table::find(p).into_iter().collect(),
        p => table::members(p.checked_neg().ok_or(Errno::ESRCH)?),
    };
    if targets.is_empty() {
        return Err(Errno::ESRCH);
    }
    let identity = me.identity();
    let mut allowed = false;
    for p in &targets {
        if may_signal(&identity, me.pid, p, signal) {
            allowed = true;
            // Signal 0 only asks whether the process is there.
            send(p, signal);
        }
    }
    if allowed { Ok(0) } else { Err(Errno::EPERM) }
}

/// SIGACTION
pub fn set_action(c: &Call) -> Result<usize> {
    let signal = c.int(0);
    if !(1..NSIG).contains(&signal) || signal == SIGKILL || signal == SIGSTOP {
        return Err(Errno::EINVAL);
    }
    let bit = 1 << signal;
    let mut s = c.process.signals.lock();
    let old = if s.ignored & bit != 0 {
        SIG_IGNORE
    } else if s.noted & bit != 0 {
        SIG_NOTIFY
    } else {
        SIG_DEFAULT
    };
    let (ignored, noted) = match c.args[1] {
        SIG_DEFAULT => (false, false),
        SIG_IGNORE => (true, false),
        SIG_NOTIFY => (false, true),
        _ => return Err(Errno::EINVAL),
    };
    s.ignored = if ignored {
        s.ignored | bit
    } else {
        s.ignored & !bit
    };
    s.noted = if noted { s.noted | bit } else { s.noted & !bit };
    if !noted {
        s.pending &= !bit;
    }
    Ok(old)
}

/// SIGTAKE
pub fn take(c: &Call) -> Result<usize> {
    let mut s = c.process.signals.lock();
    let mut signal = 0;
    if s.pending != 0 {
        signal = s.pending.trailing_zeros();
        s.pending &= !(1 << signal);
    }
    if s.pending == 0 {
        // Everything is known now, so the next blocking call has nothing to report.
        c.thread.take_notified();
    }
    Ok(signal as usize)
}

/// Every thread is told about a signal, but one of them collects it. Forgets the note of this thread
/// when nothing is left to collect, so that its calls are not interrupted for nothing.
pub fn forget_old_note(c: &Call) {
    if c.thread.is_notified() {
        // `send` sets the signal under this lock and tells the threads afterwards, so no news gets lost.
        let s = c.process.signals.lock();
        if s.pending == 0 {
            c.thread.take_notified();
        }
    }
}

/// Called before a thread returns to the program, when something has changed.
pub fn handle_signals(_frame: &mut TrapFrame) {
    let t = sched::current();
    t.clear_attention();
    let Some(p) = t.process() else { return };
    if p.is_ending() || t.is_leaving() {
        end_thread();
    }
    if p.is_stopped() {
        // Comes back here afterwards, because the process may have ended meanwhile.
        t.interrupt();
        let _ = p
            .resumed
            .wait_until(Sleep::FOREVER, || !p.is_stopped() || p.is_ending());
    }
}

/// A program did something the processor does not allow, or touched a page for the first time.
pub fn fault(frame: &mut TrapFrame) {
    let t = sched::current();
    let Some(p) = t.process() else {
        panic!("fault without a program\n{frame}")
    };
    let kind = frame.esr >> 26;
    let (signal, what) = match kind {
        class::CODE_ABORT_USER | class::DATA_ABORT_USER => {
            let access = if kind == class::CODE_ABORT_USER {
                Access::Execute
            } else if frame.esr & (1 << 6) != 0 && frame.esr & (1 << 8) == 0 {
                Access::Write
            } else {
                Access::Read
            };
            // Translation, access flag and permission faults can be a page that has to appear.
            if matches!(frame.esr & 0x3F, 0x04..=0x0F) {
                match p.space.fault(frame.far as usize, access) {
                    Ok(()) => return,
                    // The program runs into the same fault again and gets its page then, unless it is
                    // the one that has to end.
                    Err(Errno::ENOMEM) if memory::make_room(p) || p.is_ending() => return,
                    Err(Errno::ENOMEM) => (SIGKILL, "out of memory"),
                    Err(_) => (
                        SIGSEGV,
                        match access {
                            Access::Read => "bad read",
                            Access::Write => "bad write",
                            Access::Execute => "bad jump",
                        },
                    ),
                }
            } else {
                (SIGBUS, "bus error")
            }
        }
        class::PC_ALIGNMENT | class::SP_ALIGNMENT => (SIGBUS, "alignment error"),
        class::FLOATING_POINT => (SIGFPE, "floating point error"),
        class::BREAKPOINT => (SIGABRT, "aborted"),
        _ => (SIGILL, "illegal instruction"),
    };
    info!(
        "{} ({}): {what} at {:x}, address {:x}",
        p.name, p.pid, frame.pc, frame.far
    );
    debug!("{} ({}) registers\n{frame}", p.name, p.pid);
    if p.pid == 1 {
        panic!("the first program crashed");
    }
    // Not something a program can ignore or note, it would run into the same fault again.
    p.begin_end(WaitStatus::Killed(signal));
}
