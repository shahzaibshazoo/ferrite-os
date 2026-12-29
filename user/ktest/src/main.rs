//! Checks of the kernel from the side of a program. Run it as root, without arguments for everything or
//! with the names of the checks. Prints one line per check, the exit code is 1 when one failed.
//!
//! Most checks use `fe-ulib`. The hostile ones call the kernel directly with arguments that the library
//! would never pass on.

#![cfg_attr(target_os = "none", no_std, no_main)]

mod disks;
mod files;
mod hostile;
mod inet;
mod memory;
mod raw;
mod sockets;
mod speed;
mod terminals;
mod usb;

use fe_ulib::prelude::*;
use fe_ulib::{env, io, time::Instant};

fe_ulib::entry!(main);

/// What went wrong, with the place.
pub type Check = Result<(), String>;

/// Ends a check with a message unless the condition holds.
#[macro_export]
macro_rules! check {
    ($cond:expr) => {
        if !$cond {
            return Err(fe_ulib::prelude::format!("line {}: {}", line!(), stringify!($cond)));
        }
    };
    ($cond:expr, $($why:tt)+) => {
        if !$cond {
            return Err(fe_ulib::prelude::format!("line {}: {}", line!(), fe_ulib::prelude::format!($($why)+)));
        }
    };
}

/// The value, or a message with the error and the place.
#[macro_export]
macro_rules! ok {
    ($result:expr) => {
        match $result {
            Ok(v) => v,
            Err(e) => {
                return Err(fe_ulib::prelude::format!(
                    "line {}: {}: {e}",
                    line!(),
                    stringify!($result)
                ))
            }
        }
    };
}

const CHECKS: &[(&str, fn() -> Check)] = &[
    ("proc", files::proc),
    ("devices", files::devices),
    ("input", files::input),
    ("pipe-limits", files::pipe_limits),
    ("pipe-quota", files::pipe_user_quota),
    ("klog-rights", files::klog_root_only),
    ("read-fault", files::read_fault_position),
    ("open-emfile", files::open_emfile_no_side_effects),
    ("shm-seeded", files::shm_seeded_ids),
    ("entropy-write", files::entropy_write),
    ("fb-mode-busy", files::fb_mode_busy),
    ("fb-dev", files::fb_dev),
    ("file-flags", files::file_flags),
    ("dgram-msgsize", sockets::dgram_msgsize),
    ("local-stream", sockets::stream),
    ("local-poll", sockets::poll),
    ("local-close", sockets::close),
    ("local-names", sockets::names),
    ("local-load", sockets::load),
    ("rights", memory::rights),
    ("areas", memory::areas),
    ("memory-races", memory::races),
    ("hungry", memory::hungry),
    ("terminal", terminals::lines),
    ("jobs", terminals::jobs),
    ("hang-up", terminals::hang_up),
    ("ioctl-rights", terminals::ioctl_rights),
    ("ctty-rights", terminals::ctty_and_ro_ioctl),
    ("pty-eof", terminals::pty_eof),
    ("tcp", inet::tcp),
    ("net-errors", inet::errors),
    ("net-load", inet::load),
    ("udp", inet::udp),
    ("disk-fat", disks::fat),
    ("disk-ext2", disks::ext2),
    ("usb-enum", usb::enumeration),
    ("usb-hid", usb::hid),
    ("usb-storage", usb::storage),
    ("usb-hotplug", usb::hotplug),
    ("bad-pointers", hostile::pointers),
    ("bad-numbers", hostile::numbers),
    ("speed", speed::all),
];

fn main() -> i32 {
    let mut args = env::args();
    let program = args.next().unwrap_or_default();
    let wanted: Vec<String> = args.collect();
    if let Some(child) = wanted.first().and_then(|a| a.strip_prefix("child-")) {
        return match child {
            "bind" => sockets::bind_child(wanted.get(1).map_or("", |s| s)),
            "port" => inet::port_child(),
            "job" => terminals::job_child(),
            "reader" => terminals::reader_child(),
            "signals" => terminals::signal_child(),
            "no-access" => memory::no_access_child(),
            "areas" => memory::areas_child(),
            "hungry" => memory::hungry_child(),
            "threads" => memory::threads_child(),
            "tables" => memory::tables_child(),
            "pipe-quota" => files::pipe_quota_child(),
            "pipe-inherit" => files::pipe_inherit_child(),
            "klog" => files::klog_child(),
            "fb-map" => files::fb_map_child(),
            "ioctl" => terminals::ioctl_child(wanted.get(1).map_or("", |s| s)),
            "ctty" => terminals::ctty_child(wanted.get(1).map_or("", |s| s)),
            "winsize-leader" => terminals::winsize_leader_child(),
            "winsize-bg" => terminals::winsize_bg_child(),
            "pty-eof" => terminals::pty_eof_child(),
            _ => 2,
        };
    }
    let _ = program;
    let _ = fe_ulib::fs::read("/proc/profile");
    let (mut run, mut failed) = (0, 0);
    for (name, check) in CHECKS {
        if !wanted.is_empty() && !wanted.iter().any(|w| w == name) {
            continue;
        }
        print!("{name}: ");
        // Seen even if the check hangs or crashes.
        let _ = io::stdout().flush();
        let start = Instant::now();
        let result = check();
        let ms = start.elapsed().as_millis();
        // Present when the kernel was started with profile=1000. Reading starts the next profile.
        if let Ok(profile) = fe_ulib::fs::read_to_string("/proc/profile") {
            println!("[profile of {name}]\n{profile}[end of profile]");
        }
        run += 1;
        match result {
            Ok(()) => println!("ok ({ms} ms)"),
            Err(e) => {
                println!("FAILED after {ms} ms, {e}");
                failed += 1;
            }
        }
    }
    println!("ktest: {} of {run} checks passed", run - failed);
    i32::from(failed > 0)
}
