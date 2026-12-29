//! All processes and what they are to each other.
//!
//! One spin lock covers everything here. Signals are sent after it is released.

use super::{Process, signal};
use crate::file::Terminal;
use crate::sync::{Sleep, SpinLock};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::process::{SIGCHLD, SIGCONT, SIGHUP, WNOHANG, WUNTRACED, WaitStatus};
use fe_abi::{Errno, Result};

pub(crate) const MAX_PROCESSES: usize = 1024;
pub(crate) const MAX_USER_PROCESSES: usize = 400;

/// Processes that share a controlling terminal.
pub struct Session {
    pub id: i32,
    terminal: SpinLock<Option<Arc<dyn Terminal>>>,
}

impl Session {
    pub fn new(id: i32) -> Arc<Session> {
        Arc::new(Session {
            id,
            terminal: SpinLock::new(None),
        })
    }

    pub fn terminal(&self) -> Option<Arc<dyn Terminal>> {
        self.terminal.lock().clone()
    }

    pub fn set_terminal(&self, tty: Option<Arc<dyn Terminal>>) {
        let old = core::mem::replace(&mut *self.terminal.lock(), tty);
        drop(old);
    }
}

struct Record {
    process: Arc<Process>,
    parent: i32,
    group: i32,
    session: Arc<Session>,
    /// Set when the process has ended. The record stays until the parent asks.
    end: Option<WaitStatus>,
    /// Stopped or continued, not reported yet.
    news: Option<WaitStatus>,
}

struct ProcessTable {
    records: BTreeMap<i32, Record>,
    reserved_total: usize,
    /// Reserved places per non-root real user id, sorted by uid.
    reserved_user: Vec<(u32, usize)>,
}

impl ProcessTable {
    const fn new() -> ProcessTable {
        ProcessTable {
            records: BTreeMap::new(),
            reserved_total: 0,
            reserved_user: Vec::new(),
        }
    }

    fn unreserve(&mut self, uid: u32) {
        self.reserved_total -= 1;
        if uid != 0
            && let Ok(i) = self.reserved_user.binary_search_by_key(&uid, |&(u, _)| u)
        {
            self.reserved_user[i].1 -= 1;
            if self.reserved_user[i].1 == 0 {
                self.reserved_user.remove(i);
            }
        }
    }
}

static TABLE: SpinLock<ProcessTable> = SpinLock::new(ProcessTable::new());

/// A reserved place in the process table, returned on drop unless [`ProcessSlot::insert`] consumes it.
pub struct ProcessSlot {
    uid: u32,
    active: bool,
}

impl ProcessSlot {
    pub(super) fn insert(
        mut self,
        process: Arc<Process>,
        parent: i32,
        group: i32,
        session: Arc<Session>,
    ) {
        let record = Record {
            parent,
            group,
            session,
            end: None,
            news: None,
            process,
        };
        let mut t = TABLE.lock();
        self.active = false;
        t.unreserve(self.uid);
        t.records.insert(record.process.pid, record);
    }
}

impl Drop for ProcessSlot {
    fn drop(&mut self) {
        if self.active {
            TABLE.lock().unreserve(self.uid);
        }
    }
}

/// Numbers of groups and sessions are not reused as process ids either.
pub fn id_in_use(id: i32) -> bool {
    let t = TABLE.lock();
    t.records.contains_key(&id)
        || t.records
            .values()
            .any(|r| r.group == id || r.session.id == id)
}

/// Reserves a place for one more process of this user before creation begins.
pub fn reserve(uid: u32) -> Result<ProcessSlot> {
    let mut t = TABLE.lock();
    if t.records.len() + t.reserved_total >= MAX_PROCESSES {
        return Err(Errno::EAGAIN);
    }
    if uid != 0 {
        let existing = t
            .records
            .values()
            .filter(|r| r.process.identity().real_uid == uid)
            .count();
        let pos = t.reserved_user.binary_search_by_key(&uid, |&(u, _)| u);
        let pending = pos.map_or(0, |i| t.reserved_user[i].1);
        if existing + pending >= MAX_USER_PROCESSES {
            return Err(Errno::EAGAIN);
        }
        match pos {
            Ok(i) => t.reserved_user[i].1 += 1,
            Err(i) => {
                t.reserved_user.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
                t.reserved_user.insert(i, (uid, 1));
            }
        }
    }
    t.reserved_total += 1;
    Ok(ProcessSlot { uid, active: true })
}

/// A process that has not ended.
pub fn find(pid: i32) -> Option<Arc<Process>> {
    let t = TABLE.lock();
    t.records
        .get(&pid)
        .filter(|r| r.end.is_none())
        .map(|r| r.process.clone())
}

pub fn parent_of(pid: i32) -> i32 {
    TABLE.lock().records.get(&pid).map_or(0, |r| r.parent)
}

pub fn group_of(pid: i32) -> Option<i32> {
    TABLE.lock().records.get(&pid).map(|r| r.group)
}

pub fn session_of(pid: i32) -> Option<Arc<Session>> {
    TABLE.lock().records.get(&pid).map(|r| r.session.clone())
}

/// Processes of a group that have not ended.
pub fn members(group: i32) -> Vec<Arc<Process>> {
    select(|r| r.group == group)
}

pub fn all() -> Vec<Arc<Process>> {
    select(|_| true)
}

fn select(which: impl Fn(&Record) -> bool) -> Vec<Arc<Process>> {
    let t = TABLE.lock();
    t.records
        .values()
        .filter(|r| r.end.is_none() && which(r))
        .map(|r| r.process.clone())
        .collect()
}

/// Whether the group exists in this session.
pub fn group_in_session(group: i32, session: i32) -> bool {
    let t = TABLE.lock();
    t.records
        .values()
        .any(|r| r.group == group && r.session.id == session && r.end.is_none())
}

/// Nobody outside the group, but in the same session, looks after it. Such a group is not stopped by
/// its terminal, because nobody would continue it.
pub fn is_orphaned(group: i32) -> bool {
    let t = TABLE.lock();
    !t.records.values().any(|r| {
        r.group == group
            && r.end.is_none()
            && t.records
                .get(&r.parent)
                .is_some_and(|p| p.group != group && p.session.id == r.session.id)
    })
}

/// Moves the caller or one of its children to a group.
pub fn set_group(caller: i32, pid: i32, group: i32) -> Result<()> {
    let mut t = TABLE.lock();
    let pid = if pid == 0 { caller } else { pid };
    let group = if group == 0 { pid } else { group };
    let caller_rec = t.records.get(&caller).ok_or(Errno::ESRCH)?;
    let session = caller_rec.session.id;
    let caller_id = caller_rec.process.identity();
    let r = t.records.get(&pid).ok_or(Errno::ESRCH)?;
    if pid != caller && r.parent != caller {
        return Err(Errno::ESRCH);
    }
    if pid != caller && !caller_id.is_root() {
        let child_id = r.process.identity();
        if child_id.cred.uid != caller_id.cred.uid || child_id.real_uid != caller_id.real_uid {
            return Err(Errno::EPERM);
        }
    }
    if r.session.id != session || r.session.id == pid || group < 0 {
        return Err(Errno::EPERM);
    }
    let exists = t
        .records
        .values()
        .any(|r| r.group == group && r.session.id == session);
    if group != pid && !exists {
        return Err(Errno::EPERM);
    }
    if let Some(r) = t.records.get_mut(&pid) {
        r.group = group;
    }
    Ok(())
}

/// The caller becomes the leader of a new session without a terminal.
pub fn new_session(pid: i32) -> Result<i32> {
    let mut t = TABLE.lock();
    if t.records.values().any(|r| r.group == pid) {
        return Err(Errno::EPERM);
    }
    let old = {
        let r = t.records.get_mut(&pid).ok_or(Errno::ESRCH)?;
        r.group = pid;
        core::mem::replace(&mut r.session, Session::new(pid))
    };
    drop(t);
    drop(old);
    Ok(pid)
}

/// Tells the parent that a process has stopped or continued.
pub(super) fn report(pid: i32, news: WaitStatus) {
    let parent = {
        let mut t = TABLE.lock();
        let Some(r) = t.records.get_mut(&pid) else {
            return;
        };
        r.news = Some(news);
        let parent = r.parent;
        t.records.get(&parent).map(|r| r.process.clone())
    };
    if let Some(p) = parent {
        signal::send(&p, SIGCHLD);
        p.children.wake_all();
    }
}

/// The process has given everything back and only its status is left.
pub(super) fn finish(pid: i32, status: WaitStatus) {
    let (parent, init, session) = {
        let mut t = TABLE.lock();
        let mut orphans = false;
        for r in t.records.values_mut().filter(|r| r.parent == pid) {
            r.parent = 1;
            orphans |= r.end.is_some();
        }
        let Some(r) = t.records.get_mut(&pid) else {
            return;
        };
        r.end = Some(status);
        r.news = None;
        let parent = r.parent;
        let session = (r.session.id == pid).then(|| r.session.clone());
        let process = |id: i32| t.records.get(&id).map(|r| r.process.clone());
        (
            process(parent),
            orphans.then(|| process(1)).flatten(),
            session,
        )
    };
    if let Some(s) = session {
        hang_up(&s);
    }
    if let Some(p) = parent {
        if p.ignores(SIGCHLD) {
            // The parent has said that it will never ask.
            let gone = TABLE.lock().records.remove(&pid);
            drop(gone);
        } else {
            signal::send(&p, SIGCHLD);
        }
        p.children.wake_all();
    }
    if let Some(p) = init {
        signal::send(&p, SIGCHLD);
        p.children.wake_all();
    }
    if pid == 1 {
        crate::dev::tty::drain();
        panic!("the first program has ended: {status:?}");
    }
}

/// The leader of a session has ended: its terminal is free. What runs in the foreground hears about it,
/// and so does everything that is stopped, because nobody is left to continue it.
fn hang_up(session: &Session) {
    let front = session.terminal().map(|tty| {
        let front = tty.foreground();
        tty.release(session.id);
        front
    });
    session.set_terminal(None);
    for p in select(|r| r.session.id == session.id) {
        if p.is_stopped() || (front.is_some() && group_of(p.pid) == front) {
            signal::send(&p, SIGHUP);
            signal::send(&p, SIGCONT);
        }
    }
}

/// Finds a child with news. `which` as in `WAITPID`.
pub(super) fn wait(me: &Process, which: i32, flags: u32) -> Result<Option<(i32, WaitStatus)>> {
    if flags & !(WNOHANG | WUNTRACED) != 0 {
        return Err(Errno::EINVAL);
    }
    let own_group = group_of(me.pid).unwrap_or(0);
    let look = || -> Option<Result<(i32, WaitStatus)>> {
        let mut t = TABLE.lock();
        let mut any = false;
        let mut ended = None;
        for (&pid, r) in t.records.iter_mut() {
            let fits = match which {
                -1 => true,
                0 => r.group == own_group,
                w if w > 0 => pid == w,
                w => r.group == w.wrapping_neg(),
            };
            if r.parent != me.pid || !fits {
                continue;
            }
            any = true;
            if let Some(status) = r.end {
                ended = Some((pid, status));
                break;
            }
            if flags & WUNTRACED != 0
                && let Some(news) = r.news.take()
            {
                return Some(Ok((pid, news)));
            }
        }
        if let Some((pid, status)) = ended {
            let record = t.records.remove(&pid);
            drop(t);
            drop(record);
            return Some(Ok((pid, status)));
        }
        (!any).then_some(Err(Errno::ECHILD))
    };
    if flags & WNOHANG != 0 {
        return look().transpose();
    }
    me.children.wait_for(Sleep::INTERRUPTIBLE, look)?.map(Some)
}

/// What the process list shows about relations.
pub struct Relations {
    pub process: Arc<Process>,
    pub parent: i32,
    pub group: i32,
    pub session: i32,
    pub ended: bool,
}

/// All processes including those that have ended and wait for their parent.
pub fn list() -> Vec<Relations> {
    let t = TABLE.lock();
    t.records
        .values()
        .map(|r| Relations {
            process: r.process.clone(),
            parent: r.parent,
            group: r.group,
            session: r.session.id,
            ended: r.end.is_some(),
        })
        .collect()
}

pub fn count() -> usize {
    TABLE.lock().records.len()
}
