//! What programs can learn about the machine and about each other.

use super::calls::Call;
use super::table;
use crate::arch::{MAX_CPUS, smp};
use crate::mm::space::shared_bytes;
use crate::mm::{PAGE_SIZE, frame, heap};
use crate::sync::SpinLock;
use crate::{dev, irq, log, sched, time};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use fe_abi::process::{ProcInfo, ProcState};
use fe_abi::sys::{CLOCK_MONOTONIC, CLOCK_PROCESS, CLOCK_REALTIME, SysInfo, Utsname, set_text};
use fe_abi::{Errno, Result};

static HOST_NAME: SpinLock<String> = SpinLock::new(String::new());
/// Averages over 1, 5 and 15 minutes in 1/2048.
static LOAD: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

pub fn host_name() -> String {
    let name = HOST_NAME.lock().clone();
    if name.is_empty() {
        String::from("ferrite")
    } else {
        name
    }
}

/// CLOCK_GET
pub fn clock_get(c: &Call) -> Result<usize> {
    match c.args[0] {
        CLOCK_MONOTONIC => Ok(time::now_ns() as usize),
        CLOCK_REALTIME => Ok(time::realtime() as usize),
        CLOCK_PROCESS => Ok(c.process.cpu_ns() as usize),
        _ => Err(Errno::EINVAL),
    }
}

/// CLOCK_SET
pub fn clock_set(c: &Call) -> Result<usize> {
    c.need_root()?;
    let ns = i64::try_from(c.args[0]).map_err(|_| Errno::EINVAL)?;
    time::set_realtime(ns);
    Ok(0)
}

/// Called every 5 seconds. exp(-5/60), exp(-5/300) and exp(-5/900) in 1/2048, as load averages are defined on Unix.
pub fn update_load() {
    let running = (0..MAX_CPUS)
        .filter(|&cpu| sched::running_on(cpu).is_some_and(|id| id != 0))
        .count();
    // This thread itself does not count.
    let active = (sched::ready_count() + running).saturating_sub(1) as u32 * 2048;
    for (l, keep) in LOAD.iter().zip([1884, 2014, 2037]) {
        let old = l.load(Ordering::Relaxed) as u64;
        let new = (old * keep + active as u64 * (2048 - keep)) / 2048;
        l.store(new as u32, Ordering::Relaxed);
    }
}

pub fn load() -> [u32; 3] {
    [0, 1, 2].map(|i: usize| (LOAD[i].load(Ordering::Relaxed) as u64 * 100 / 2048) as u32)
}

pub fn system_info() -> SysInfo {
    let (total, free) = frame::stats();
    let mut s = SysInfo {
        uptime_ns: time::now_ns(),
        mem_total: (total * PAGE_SIZE) as u64,
        mem_free: (free * PAGE_SIZE) as u64,
        cpus: smp::online_count() as u32,
        processes: table::count() as u32,
        load: load(),
        ..SysInfo::default()
    };
    let owned: usize = table::all().iter().map(|p| p.space().owned_bytes()).sum();
    s.mem_kernel = (s.mem_total - s.mem_free)
        .saturating_sub((owned + shared_bytes()) as u64)
        .max(heap::slab_bytes() as u64);
    sched::for_each(|_| s.threads += 1);
    for cpu in 0..MAX_CPUS {
        let l = sched::cpu_load(cpu);
        s.cpu_busy_ns[cpu] = l.busy_ns;
        s.cpu_idle_ns[cpu] = s.uptime_ns.saturating_sub(l.busy_ns);
        s.context_switches += l.switches;
    }
    s.interrupts = irq::counts().map(|(_, n)| n).sum();
    dev::board::fill(&mut s);
    s
}

/// SYSINFO
pub fn system(c: &Call) -> Result<usize> {
    c.space().put(c.args[0], &system_info()).map(|()| 0)
}

/// Processes first, then the threads of the kernel.
pub fn process_list() -> Vec<ProcInfo> {
    let mut list = Vec::new();
    for r in table::list() {
        let p = &r.process;
        let i = p.identity();
        let (mut running, mut cpu) = (false, 0);
        let threads = p.with_threads(|t| {
            running |= t.is_running();
            cpu = t.cpu.load(Ordering::Relaxed);
        });
        let mut e = ProcInfo {
            pid: p.pid,
            ppid: r.parent,
            pgid: r.group,
            sid: r.session,
            uid: i.cred.uid,
            gid: i.cred.gid,
            threads: threads as u32,
            nice: p.nice(),
            cpu_time_ns: p.cpu_ns(),
            start_ns: p.started_ns,
            mem_bytes: p.space().owned_bytes() as u64,
            state: if r.ended {
                ProcState::Zombie
            } else if p.is_stopped() {
                ProcState::Stopped
            } else if running {
                ProcState::Running
            } else {
                ProcState::Sleeping
            },
            cpu,
            ..ProcInfo::default()
        };
        set_text(&mut e.name, &p.name);
        list.push(e);
    }
    sched::for_each(|t| {
        if t.process().is_none() {
            let mut e = ProcInfo {
                pid: t.id(),
                threads: 1,
                nice: 0,
                cpu_time_ns: t.cpu_ns.load(Ordering::Relaxed),
                state: if t.is_running() {
                    ProcState::Running
                } else {
                    ProcState::Sleeping
                },
                cpu: t.cpu.load(Ordering::Relaxed),
                ..ProcInfo::default()
            };
            set_text(&mut e.name, &t.name());
            list.push(e);
        }
    });
    list
}

/// Copies as many records as fit and returns their number.
pub fn put_list<T: Copy>(c: &Call, list: &[T]) -> Result<usize> {
    let n = list.len().min(c.args[1]);
    for (i, e) in list[..n].iter().enumerate() {
        let at = c.args[0]
            .checked_add(i * size_of::<T>())
            .ok_or(Errno::EFAULT)?;
        c.space().put(at, e)?;
    }
    Ok(n)
}

/// PROC_LIST
pub fn processes(c: &Call) -> Result<usize> {
    put_list(c, &process_list())
}

/// KLOG_READ. The offset counts from the oldest text that is still there.
pub fn read_log(c: &Call) -> Result<usize> {
    c.need_root()?;
    let mut buf = alloc::vec![0; c.args[1].min(64 << 10)];
    let (n, _) = log::read(log::start().saturating_add(c.args[2] as u64), &mut buf);
    c.space().write(c.args[0], &buf[..n])?;
    Ok(n)
}

/// UNAME
pub fn names(c: &Call) -> Result<usize> {
    let mut u = Utsname {
        sysname: [0; 32],
        hostname: [0; 64],
        release: [0; 32],
        version: [0; 64],
        machine: [0; 32],
    };
    set_text(&mut u.sysname, "Ferrite");
    set_text(&mut u.hostname, &host_name());
    set_text(&mut u.release, env!("CARGO_PKG_VERSION"));
    set_text(
        &mut u.version,
        concat!("Ferrite ", env!("CARGO_PKG_VERSION")),
    );
    set_text(&mut u.machine, "aarch64");
    c.space().put(c.args[0], &u).map(|()| 0)
}

/// SETHOSTNAME
pub fn set_host_name(c: &Call) -> Result<usize> {
    c.need_root()?;
    let name = c.space().read_string(c.args[0], c.args[1], 63)?;
    let ok = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'.';
    if name.is_empty() || !name.bytes().all(ok) || name.starts_with(['-', '.']) {
        return Err(Errno::EINVAL);
    }
    crate::net::inet::set_host_name(&name);
    let old = core::mem::replace(&mut *HOST_NAME.lock(), name);
    drop(old);
    Ok(0)
}
