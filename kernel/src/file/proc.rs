//! /proc: the state of the system as text. Programs use system calls instead, this is for people.

use super::tree;
use crate::arch::MAX_CPUS;
use crate::mm::{PAGE_SIZE, dma, frame, heap, space};
use crate::sync::RawSleep;
use crate::user::{current, info, table};
use crate::{boot_info, irq, log};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::Write;
use fe_abi::process::{ProcInfo, ProcState};
use fe_abi::sys::text;
use fe_abi::{Errno, Result};
use fe_vfs::{Entry, NodeFs, Numbered, NumberedFile, Perm};

fn memory() -> String {
    let (total, free) = frame::stats();
    let (device, device_free) = dma::stats();
    let line = |name, bytes: usize| format!("{name:<14}{:>9} kB\n", bytes / 1024);
    [
        line("MemTotal:", total * PAGE_SIZE),
        line("MemFree:", free * PAGE_SIZE),
        line("Slab:", heap::slab_bytes()),
        line("Shared:", space::shared_bytes()),
        line("Device:", device * PAGE_SIZE),
        line("DeviceFree:", device_free * PAGE_SIZE),
    ]
    .concat()
}

fn uptime() -> String {
    let s = info::system_info();
    let idle: u64 = s.cpu_idle_ns.iter().sum();
    let part = |ns: u64| format!("{}.{:02}", ns / 1_000_000_000, ns / 10_000_000 % 100);
    format!("{} {}\n", part(s.uptime_ns), part(idle))
}

fn load() -> String {
    let s = info::system_info();
    let part = |v: u32| format!("{}.{:02}", v / 100, v % 100);
    let [a, b, c] = s.load.map(part);
    format!("{a} {b} {c} {}\n", s.threads)
}

fn processor() -> String {
    let s = info::system_info();
    let boot = boot_info();
    let mut t = String::new();
    let _ = writeln!(t, "Model:       {}", boot.model.as_str());
    let _ = writeln!(t, "Processor:   Cortex-A72, {} cores", s.cpus);
    let _ = writeln!(t, "Clock:       {} MHz", s.cpu_hz / 1_000_000);
    let _ = writeln!(
        t,
        "Temperature: {}.{} C",
        s.temp_milli_c / 1000,
        s.temp_milli_c % 1000 / 100
    );
    let _ = writeln!(t, "Revision:    {:06x}", s.board_revision);
    let _ = writeln!(t, "Serial:      {:016x}", s.board_serial);
    for (cpu, &busy_ns) in s.cpu_busy_ns.iter().enumerate().take(MAX_CPUS) {
        let _ = writeln!(t, "Core {cpu}:      busy {} ms", busy_ns / 1_000_000);
    }
    t
}

fn interrupts() -> String {
    irq::counts().fold(String::new(), |mut t, (line, n)| {
        let _ = writeln!(t, "{line:>4} {n}");
        t
    })
}

fn state(p: &ProcInfo) -> &'static str {
    match p.state {
        ProcState::Sleeping => "sleeping",
        ProcState::Running => "running",
        ProcState::Ready => "ready",
        ProcState::Stopped => "stopped",
        ProcState::Zombie => "ended",
    }
}

fn status(p: &ProcInfo) -> String {
    format!(
        "Name:    {}\nState:   {}\nPid:     {}\nParent:  {}\nGroup:   {}\nSession: {}\n\
         Uid:     {}\nGid:     {}\nThreads: {}\nNice:    {}\nMemory:  {} kB\nCpu:     {} ms\n",
        text(&p.name),
        state(p),
        p.pid,
        p.ppid,
        p.pgid,
        p.sid,
        p.uid,
        p.gid,
        p.threads,
        p.nice,
        p.mem_bytes / 1024,
        p.cpu_time_ns / 1_000_000
    )
}

struct Processes;

fn process(number: u64) -> Option<ProcInfo> {
    info::process_list()
        .into_iter()
        .find(|p| p.pid as u64 == number)
}

impl Numbered for Processes {
    fn numbers(&self) -> Vec<u64> {
        table::all().iter().map(|p| p.pid as u64).collect()
    }

    fn owner(&self, number: u64) -> Option<(u32, u32)> {
        let p = table::find(i32::try_from(number).ok()?)?;
        let i = p.identity();
        Some((i.cred.uid, i.cred.gid))
    }

    fn files(&self) -> &[NumberedFile] {
        &[
            NumberedFile {
                name: "status",
                mode: 0o444,
                link: false,
            },
            NumberedFile {
                name: "cwd",
                mode: 0o777,
                link: true,
            },
        ]
    }

    fn read(&self, number: u64, _name: &str) -> Result<Vec<u8>> {
        let p = process(number).ok_or(Errno::ESRCH)?;
        Ok(status(&p).into_bytes())
    }

    fn readlink(&self, number: u64, _name: &str) -> Result<String> {
        let p = i32::try_from(number)
            .ok()
            .and_then(table::find)
            .ok_or(Errno::ESRCH)?;
        let own = current().map(|c| c.identity());
        let allowed = own.is_none_or(|i| i.is_root() || i.cred.uid == p.identity().cred.uid);
        if !allowed {
            return Err(Errno::EACCES);
        }
        p.directory()?.path()
    }
}

pub fn fill(proc: &NodeFs<RawSleep>) -> Result<()> {
    let file = |name, make: fn() -> String| {
        proc.add(
            name,
            Perm::new(0o444),
            Entry::file(move || Ok(make().into_bytes())),
        )
    };
    file("cmdline", || format!("{}\n", boot_info().args.as_str()))?;
    file("cpuinfo", processor)?;
    file("interrupts", interrupts)?;
    file("loadavg", load)?;
    file("meminfo", memory)?;
    file("net_mem", crate::net::inet::memory)?;
    file("disks", crate::dev::block::statistics)?;
    file("pci", crate::dev::usb::proc_pci)?;
    file("usb", crate::dev::usb::proc_usb)?;
    proc.add("bus", Perm::new(0o555), Entry::Dir)?;
    proc.add("bus/usb", Perm::new(0o555), Entry::Dir)?;
    proc.add(
        "bus/usb/devices",
        Perm::new(0o444),
        Entry::file(|| Ok(crate::dev::usb::proc_bus_usb_devices().into_bytes())),
    )?;
    file("mounts", || tree::vfs().proc_mounts())?;
    file("uptime", uptime)?;
    file("version", || {
        String::from(concat!("Ferrite ", env!("CARGO_PKG_VERSION"), " aarch64\n"))
    })?;
    if boot_info().arg("profile").is_some() {
        proc.add(
            "profile",
            Perm::new(0o400),
            Entry::file(|| Ok(crate::profile::report().into_bytes())),
        )?;
    }
    // What the kernel said before the last restart. Only root, like the log device.
    proc.add(
        "last_log",
        Perm::new(0o400),
        Entry::file(|| Ok(log::previous().unwrap_or_default())),
    )?;
    proc.add(
        "self",
        Perm::new(0o777),
        Entry::link_with(|| Ok(current().map_or(String::from("0"), |p| format!("{}", p.pid)))),
    )?;
    proc.set_numbered("", Arc::new(Processes))
}
