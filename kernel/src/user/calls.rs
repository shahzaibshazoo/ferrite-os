//! System calls: from registers to functions.

use super::{Identity, Process, exec, futex, info, memory, shm, signal, table};
use crate::arch::trap::TrapFrame;
use crate::file::{OpenFile, calls as file};
use crate::mm::frame;
use crate::mm::space::AddressSpace;
use crate::sched::{self, Thread};
use crate::sync::Sleep;
use crate::{dev, net, random};
use alloc::string::String;
use alloc::sync::Arc;
use fe_abi::fs::PATH_MAX;
use fe_abi::process::{KEEP_ID, WaitStatus};
use fe_abi::{Errno, Result, encode, nr};

/// One system call of a program.
pub struct Call<'a> {
    pub process: &'a Arc<Process>,
    pub thread: &'static Thread,
    pub args: [usize; 6],
}

impl Call<'_> {
    /// Memory of the program, for copies in and out.
    pub fn space(&self) -> &AddressSpace {
        self.process.space()
    }

    /// Argument as a signed number, such as a descriptor or a process id.
    pub fn int(&self, i: usize) -> i32 {
        self.args[i] as i32
    }

    /// Path from two arguments, pointer and length.
    pub fn path(&self, i: usize) -> Result<String> {
        self.space()
            .read_string(self.args[i], self.args[i + 1], PATH_MAX)
    }

    /// Open file behind a descriptor.
    pub fn file(&self, i: usize) -> Result<Arc<OpenFile>> {
        self.process.files.get(self.int(i))
    }

    pub fn need_root(&self) -> Result<()> {
        if self.process.identity().is_root() {
            Ok(())
        } else {
            Err(Errno::EPERM)
        }
    }
}

/// Calls that give up after a time start again from the beginning only when the program asks for it.
fn can_restart(number: usize, args: &[usize; 6]) -> bool {
    match number {
        nr::SLEEP => false,
        nr::POLL => args[2] == usize::MAX,
        nr::FUTEX => args[3] == usize::MAX,
        _ => true,
    }
}

/// Calls that need no memory, or free some.
fn gives_back(number: usize) -> bool {
    use nr::*;
    matches!(
        number,
        EXIT | THREAD_EXIT
            | MUNMAP
            | SHM_CLOSE
            | CLOSE
            | KILL
            | GETPID
            | GETTID
            | YIELD
            | CLOCK_GET
    )
}

/// Entry from the trap handler, with interrupts enabled.
pub fn system_call(regs: &mut TrapFrame) {
    let thread = sched::current();
    let Some(process) = thread.process() else {
        panic!("system call without a program")
    };
    let number = regs.x[8] as usize;
    let mut args = [0; 6];
    for (a, x) in args.iter_mut().zip(regs.x) {
        *a = x as usize;
    }
    let call = Call {
        process,
        thread,
        args,
    };
    signal::forget_old_note(&call);
    if frame::is_short() && !gives_back(number) {
        memory::make_room(process);
    }
    let result = dispatch(number, &call);
    if result == Err(Errno::EINTR) {
        signal::forget_old_note(&call);
    }
    if result == Err(Errno::EINTR) && !thread.take_notified() && can_restart(number, &args) {
        // No signal for the program: it was stopped for a while or has to end. The registers still
        // hold the arguments, so going back to the instruction repeats the call.
        regs.pc -= 4;
        return;
    }
    regs.x[0] = encode(result) as u64;
}

fn dispatch(number: usize, c: &Call) -> Result<usize> {
    let done = |()| 0;
    match number {
        nr::EXIT => {
            c.process.begin_end(WaitStatus::Exited(c.args[0] as u8));
            Ok(0)
        }
        nr::SPAWN => exec::spawn(c),
        nr::WAITPID => wait(c),
        nr::KILL => signal::kill(c),
        nr::GETPID => Ok(c.process.pid as usize),
        nr::GETPPID => Ok(table::parent_of(c.process.pid) as usize),
        nr::SETPGID => table::set_group(c.process.pid, c.int(0), c.int(1)).map(done),
        nr::GETPGID => {
            let pid = if c.int(0) == 0 {
                c.process.pid
            } else {
                c.int(0)
            };
            table::group_of(pid).map(|g| g as usize).ok_or(Errno::ESRCH)
        }
        nr::SETSID => table::new_session(c.process.pid).map(|s| s as usize),
        nr::GETUID => {
            let i = c.process.identity();
            Ok(i.cred.uid as usize | (i.cred.gid as usize) << 32)
        }
        nr::GETRUID => {
            let i = c.process.identity();
            Ok(i.real_uid as usize | (i.real_gid as usize) << 32)
        }
        nr::SETUID => set_ids(c),
        nr::YIELD => {
            sched::yield_now();
            Ok(0)
        }
        nr::SLEEP => sleep(c),
        nr::THREAD_CREATE => exec::thread_create(c),
        nr::THREAD_EXIT => {
            if c.args[0] != 0
                && let Ok(key) = c.space().physical(c.args[0])
            {
                let _ = c
                    .space()
                    .with_u32(c.args[0], |v| {
                        v.store(0, core::sync::atomic::Ordering::SeqCst)
                    })
                    .map(|()| futex::wake(key, usize::MAX));
            }
            c.thread.leave();
            Ok(0)
        }
        nr::GETTID => Ok(c.thread.id() as usize),
        nr::FUTEX => futex::futex(c),
        nr::SIGACTION => signal::set_action(c),
        nr::SIGTAKE => signal::take(c),
        nr::SETPRIORITY => set_priority(c),
        nr::SET_SCHED => set_sched(c),
        nr::SET_GROUPS => set_groups(c),

        nr::MMAP => memory::map(c),
        nr::MUNMAP => memory::unmap(c),
        nr::MPROTECT => memory::protect(c),
        nr::SHM_CREATE => shm::create(c),
        nr::SHM_MAP => shm::map(c),
        nr::SHM_CLOSE => shm::close(c),

        nr::OPEN => file::open(c),
        nr::CLOSE => c.process.files.remove(c.int(0)).map(|f| {
            drop(f);
            0
        }),
        nr::READ => file::read(c),
        nr::WRITE => file::write(c),
        nr::PREAD => file::read_at(c),
        nr::PWRITE => file::write_at(c),
        nr::LSEEK => file::seek(c),
        nr::STAT => file::stat(c),
        nr::FSTAT => file::stat_open(c),
        nr::READDIR => file::read_dir(c),
        nr::MKDIR => file::make_dir(c),
        nr::UNLINK => file::unlink(c),
        nr::RMDIR => file::remove_dir(c),
        nr::RENAME => file::rename(c),
        nr::FTRUNCATE => file::truncate(c),
        nr::CHMOD => file::change_mode(c),
        nr::CHOWN => file::change_owner(c),
        nr::SYMLINK => file::symlink(c),
        nr::READLINK => file::read_link(c),
        nr::LINK => file::link(c),
        nr::UTIMENS => file::set_times(c),
        nr::FSYNC => file::sync_open(c),
        nr::SYNC => file::sync_all(c),
        nr::STATFS => file::file_system_info(c),
        nr::DUP => file::duplicate(c),
        nr::DUP2 => file::duplicate_to(c),
        nr::PIPE => file::pipe(c),
        nr::FDFLAGS => file::descriptor_flags(c),
        nr::CHDIR => file::change_dir(c),
        nr::GETCWD => file::current_dir(c),
        nr::IOCTL => file::ioctl(c),
        nr::POLL => file::poll(c),
        nr::MOUNT => file::mount(c),
        nr::UMOUNT => file::unmount(c),
        nr::OPENPTY => dev::tty::open_pair(c),

        nr::SOCKET => net::calls::socket(c),
        nr::BIND => net::calls::bind(c),
        nr::LISTEN => net::calls::listen(c),
        nr::ACCEPT => net::calls::accept(c),
        nr::CONNECT => net::calls::connect(c),
        nr::SENDTO => net::calls::send(c),
        nr::RECVFROM => net::calls::receive(c),
        nr::SHUTDOWN => net::calls::shutdown(c),
        nr::GETSOCKNAME => net::calls::local_address(c),
        nr::GETPEERNAME => net::calls::peer_address(c),
        nr::SETSOCKOPT => net::calls::set_option(c),
        nr::GETSOCKOPT => net::calls::get_option(c),
        nr::NETIF_LIST => net::calls::interfaces(c),
        nr::NETIF_CONFIG => net::calls::configure(c),
        nr::SOCKET_LIST => net::calls::list(c),

        nr::CLOCK_GET => info::clock_get(c),
        nr::CLOCK_SET => info::clock_set(c),
        nr::GETRANDOM => random::system_call(c),
        nr::SYSINFO => info::system(c),
        nr::PROC_LIST => info::processes(c),
        nr::KLOG_READ => info::read_log(c),
        nr::POWER => dev::power::system_call(c),
        nr::UNAME => info::names(c),
        nr::SETHOSTNAME => info::set_host_name(c),

        nr::FB_INFO => dev::screen::info(c),
        nr::FB_MAP => dev::screen::map(c),
        nr::FB_SETMODE => dev::screen::set_mode(c),
        nr::FB_FLUSH => dev::screen::flush(c),
        _ => Err(Errno::ENOSYS),
    }
}

fn wait(c: &Call) -> Result<usize> {
    if c.args[1] != 0 {
        c.space().check_write(c.args[1], size_of::<i32>())?;
    }
    let Some((pid, status)) = table::wait(c.process, c.int(0), c.args[2] as u32)? else {
        return Ok(0);
    };
    if c.args[1] != 0 {
        c.space().put(c.args[1], &status.to_raw())?;
    }
    Ok(pid as usize)
}

fn sleep(c: &Call) -> Result<usize> {
    let how = Sleep::for_user(c.args[0] as u64);
    let nobody = crate::sync::WaitQueue::new();
    match nobody.wait_until(how, || false) {
        Err(Errno::ETIMEDOUT) => Ok(0),
        r => r.map(|()| 0),
    }
}

fn set_ids(c: &Call) -> Result<usize> {
    let old = c.process.identity();
    let pick = |arg: usize, keep: u32| {
        let v = arg as u32;
        if v == KEEP_ID { keep } else { v }
    };
    let uid = pick(c.args[0], old.cred.uid);
    let gid = pick(c.args[1], old.cred.gid);
    // A set-user-id program may also go back to the user who started it.
    let own = (uid == old.cred.uid || uid == old.real_uid)
        && (gid == old.cred.gid || gid == old.real_gid);
    if !old.is_root() && !own {
        return Err(Errno::EPERM);
    }
    c.process.set_identity(Identity {
        cred: fe_vfs::Cred {
            uid,
            gid,
            groups: old.cred.groups.clone(),
        },
        real_uid: uid,
        real_gid: gid,
    });
    Ok(0)
}

fn set_groups(c: &Call) -> Result<usize> {
    let old = c.process.identity();
    if !old.is_root() {
        return Err(Errno::EPERM);
    }
    let count = c.args[1];
    if count > fe_abi::process::MAX_GROUPS {
        return Err(Errno::EINVAL);
    }
    let mut groups = alloc::vec::Vec::with_capacity(count);
    if count > 0 {
        let raw = c
            .space()
            .read_vec(c.args[0], count * 4, fe_abi::process::MAX_GROUPS * 4)?;
        for chunk in raw.as_chunks::<4>().0 {
            groups.push(u32::from_le_bytes(*chunk));
        }
    }
    c.process.set_identity(Identity {
        cred: fe_vfs::Cred {
            uid: old.cred.uid,
            gid: old.cred.gid,
            groups,
        },
        real_uid: old.real_uid,
        real_gid: old.real_gid,
    });
    Ok(0)
}

fn set_priority(c: &Call) -> Result<usize> {
    let pid = if c.int(0) == 0 {
        c.process.pid
    } else {
        c.int(0)
    };
    let nice = c.int(1);
    if !(-10..=10).contains(&nice) {
        return Err(Errno::EINVAL);
    }
    let target = table::find(pid).ok_or(Errno::ESRCH)?;
    let me = c.process.identity();
    if !me.is_root() && (me.cred.uid != target.identity().real_uid || nice < target.nice()) {
        return Err(Errno::EPERM);
    }
    target.set_nice(nice);
    Ok(0)
}

fn set_sched(c: &Call) -> Result<usize> {
    use fe_abi::process::{
        RT_MAX_BANDWIDTH_PCT, RT_MAX_BUDGET_US, RT_MAX_PERIOD_US, RT_MIN_BUDGET_US,
        RT_MIN_PERIOD_US, SCHED_FAIR, SCHED_REALTIME,
    };
    use fe_abi::sys::GID_GPIO;

    let tid = c.int(0);
    let class = c.args[1] as u32;
    let budget_us = c.args[2] as u32;
    let period_us = c.args[3] as u32;

    let target = if tid == 0 || tid == c.thread.id() {
        None
    } else {
        let mut found = None;
        c.process.with_threads(|t| {
            if t.id() == tid {
                found = Some(t.clone());
            }
        });
        Some(found.ok_or(Errno::ESRCH)?)
    };
    let thread_ref: &crate::sched::Thread = match &target {
        Some(t) => t,
        None => c.thread,
    };

    match class {
        SCHED_FAIR => {
            crate::sched::set_user_sched(thread_ref, false, 0, 0);
            Ok(0)
        }
        SCHED_REALTIME => {
            let me = c.process.identity();
            if !me.is_root() && !me.cred.in_group(GID_GPIO) {
                return Err(Errno::EPERM);
            }
            if !(RT_MIN_BUDGET_US..=RT_MAX_BUDGET_US).contains(&budget_us)
                || !(RT_MIN_PERIOD_US..=RT_MAX_PERIOD_US).contains(&period_us)
                || u64::from(budget_us) * 100
                    > u64::from(period_us) * u64::from(RT_MAX_BANDWIDTH_PCT)
            {
                return Err(Errno::EINVAL);
            }
            crate::sched::set_user_sched(
                thread_ref,
                true,
                u64::from(budget_us) * 1000,
                u64::from(period_us) * 1000,
            );
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}
