//! First process (pid 1) of Ferrite OS: mounts, first boot setup and service supervision.
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

mod log;
mod mount;
mod sys;

use fe_ulib::prelude::*;

fe_ulib::entry!(main);

fn main() -> i32 {
    let mut system = sys::RealSystem::live();
    let mut init_log = log::InitLog::new(true);
    let _ = mount::mount_system(&mut system, mount::MountOptions::default(), &mut init_log);
    0
}
