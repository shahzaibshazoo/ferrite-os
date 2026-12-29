//! Programs: processes, their threads and how they end.
//!
//! What processes are to each other (parents, groups, sessions) is in `table`, signals are in
//! `signal`, loading is in `exec`, and `calls` takes the system calls apart.

pub mod calls;
mod exec;
mod futex;
pub mod info;
pub(crate) mod memory;
pub mod shm;
pub mod signal;
pub mod table;

pub use calls::system_call;
pub use exec::start_first;
pub use signal::{fault, handle_signals};
pub use table::id_in_use;

use crate::file::Descriptors;
use crate::file::tree::Node;
use crate::mm::space::AddressSpace;
use crate::sched::{self, Thread};
use crate::sync::{SpinLock, WaitQueue};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use fe_abi::process::WaitStatus;
use fe_abi::{Errno, Result};
use fe_vfs::Cred;

const MAX_PROCESS_THREADS: usize = 256;

/// Who a process acts for.
#[derive(Clone, Debug)]
pub struct Identity {
    /// Decides what the process may do. In a set-user-id program this is the owner of the file.
    pub cred: Cred,
    pub real_uid: u32,
    pub real_gid: u32,
}

impl Identity {
    pub fn root() -> Identity {
        Identity {
            cred: Cred::root(),
            real_uid: 0,
            real_gid: 0,
        }
    }

    pub fn is_root(&self) -> bool {
        self.cred.is_root()
    }
}

pub struct Process {
    pub pid: i32,
    pub name: String,
    /// Monotonic time of the start.
    pub started_ns: u64,
    pub files: Descriptors,
    /// Woken when a child has ended, stopped or continued.
    pub children: WaitQueue,
    space: Arc<AddressSpace>,
    identity: SpinLock<Arc<Identity>>,
    /// Working directory. Empty once the process has ended.
    directory: SpinLock<Option<Arc<Node>>>,
    threads: SpinLock<Vec<Arc<Thread>>>,
    signals: SpinLock<signal::Signals>,
    nice: AtomicI32,
    stopped: AtomicBool,
    ending: AtomicBool,
    status: SpinLock<Option<WaitStatus>>,
    /// Woken when the process continues or ends.
    resumed: WaitQueue,
    /// Processor time of threads that have ended.
    ended_ns: AtomicU64,
}

impl Process {
    #[allow(clippy::too_many_arguments)]
    fn new(
        pid: i32,
        name: String,
        space: Arc<AddressSpace>,
        files: Descriptors,
        identity: Identity,
        directory: Arc<Node>,
        ignored_signals: u32,
        nice: i32,
    ) -> Process {
        Process {
            pid,
            name,
            started_ns: crate::time::now_ns(),
            files,
            children: WaitQueue::new(),
            space,
            identity: SpinLock::new(Arc::new(identity)),
            directory: SpinLock::new(Some(directory)),
            threads: SpinLock::new(Vec::new()),
            signals: SpinLock::new(signal::Signals::new(ignored_signals)),
            nice: AtomicI32::new(nice),
            stopped: AtomicBool::new(false),
            ending: AtomicBool::new(false),
            status: SpinLock::new(None),
            resumed: WaitQueue::new(),
            ended_ns: AtomicU64::new(0),
        }
    }

    pub(crate) fn new_for_test(
        pid: i32,
        space: Arc<AddressSpace>,
        directory: Arc<Node>,
    ) -> Arc<Process> {
        Self::new_for_test_uid(pid, 0, space, directory)
    }

    pub(crate) fn new_for_test_uid(
        pid: i32,
        real_uid: u32,
        space: Arc<AddressSpace>,
        directory: Arc<Node>,
    ) -> Arc<Process> {
        let identity = if real_uid == 0 {
            Identity::root()
        } else {
            Identity {
                cred: Cred {
                    uid: real_uid,
                    gid: real_uid,
                    groups: alloc::vec::Vec::new(),
                },
                real_uid,
                real_gid: real_uid,
            }
        };
        Arc::new(Process::new(
            pid,
            String::from("test-proc"),
            space,
            Descriptors::new(),
            identity,
            directory,
            0,
            0,
        ))
    }

    pub fn space(&self) -> &Arc<AddressSpace> {
        &self.space
    }

    pub fn identity(&self) -> Arc<Identity> {
        self.identity.lock().clone()
    }

    pub fn set_identity(&self, identity: Identity) {
        let old = core::mem::replace(&mut *self.identity.lock(), Arc::new(identity));
        drop(old);
    }

    pub fn directory(&self) -> Result<Arc<Node>> {
        self.directory.lock().clone().ok_or(Errno::ENOENT)
    }

    pub fn set_directory(&self, node: Arc<Node>) {
        // The old directory is released without the lock, because that may have to write to a disk.
        let old = self.directory.lock().replace(node);
        drop(old);
    }

    pub fn nice(&self) -> i32 {
        self.nice.load(Ordering::Relaxed)
    }

    fn set_nice(&self, nice: i32) {
        self.nice.store(nice, Ordering::Relaxed);
        for t in self.threads.lock().iter() {
            sched::set_nice(t, nice);
        }
    }

    pub fn is_ending(&self) -> bool {
        self.ending.load(Ordering::SeqCst)
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Calls `each` for every thread and returns their number. `each` must not sleep.
    pub fn with_threads(&self, each: impl FnMut(&Arc<Thread>)) -> usize {
        let l = self.threads.lock();
        l.iter().for_each(each);
        l.len()
    }

    /// Processor time of all threads.
    pub fn cpu_ns(&self) -> u64 {
        self.ended_ns.load(Ordering::Relaxed)
            + self
                .threads
                .lock()
                .iter()
                .map(|t| t.cpu_ns.load(Ordering::Relaxed))
                .sum::<u64>()
    }

    pub(crate) fn add_thread(&self, t: &Arc<Thread>) -> Result<()> {
        let mut l = self.threads.lock();
        // `begin_end` sets the flag before it goes through the list, so no thread is missed.
        if self.is_ending() {
            return Err(Errno::ESRCH);
        }
        if l.len() >= MAX_PROCESS_THREADS {
            return Err(Errno::EAGAIN);
        }
        l.push(t.clone());
        Ok(())
    }

    /// Removes a thread from the process list without starting process teardown.
    pub(crate) fn remove_thread(&self, id: i32) -> Option<Arc<Thread>> {
        let mut l = self.threads.lock();
        let at = l.iter().position(|x| x.id() == id)?;
        Some(l.swap_remove(at))
    }

    /// Every thread ends on its way back to the program. The first reason counts.
    pub fn begin_end(&self, status: WaitStatus) {
        {
            let mut s = self.status.lock();
            if s.is_none() {
                *s = Some(status);
            }
        }
        self.ending.store(true, Ordering::SeqCst);
        for t in self.threads.lock().iter() {
            t.interrupt();
        }
        self.resumed.wake_all();
    }

    /// Runs in the last thread, which may sleep here.
    fn finish(&self) {
        let status = self.status.lock().unwrap_or(WaitStatus::Exited(0));
        self.files.clear();
        let directory = self.directory.lock().take();
        drop(directory);
        shm::forget_all(self.pid);
        self.space.clear();
        table::finish(self.pid, status);
    }
}

/// The process of the running thread, None in kernel threads.
pub fn current() -> Option<&'static Arc<Process>> {
    sched::current().process()
}

/// Ends the running thread, and the process with its last thread.
/// Nothing further up the stack is dropped, so this is only called at the edge to user mode.
fn end_thread() -> ! {
    {
        let t = sched::current();
        if let Some(p) = t.process() {
            let (gone, last) = {
                let mut l = p.threads.lock();
                let at = l.iter().position(|x| x.id() == t.id());
                (at.map(|i| l.swap_remove(i)), l.is_empty())
            };
            p.ended_ns
                .fetch_add(t.cpu_ns.load(Ordering::Relaxed), Ordering::Relaxed);
            if gone.is_some() && last {
                p.finish();
            }
        }
    }
    sched::exit_thread()
}
