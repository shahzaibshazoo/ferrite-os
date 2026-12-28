//! Ferrite OS pid 1 (`init`): mounts, first-boot setup, service supervision, and shutdown.

#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod log;
mod mount;
mod setup;
mod sys;

fe_ulib::entry!(main);

fn main() -> i32 {
    let mut sys = sys::RealSystem::live();
    let mut init_log = log::InitLog::new(true);
    let _mounts = mount::mount_system(&mut sys, mount::MountOptions::default(), &mut init_log);
    setup::restore_clock(&mut sys, &mut init_log);
    setup::ensure_user_database(&sys, &mut init_log);
    let _ = setup::apply_setup_conf(&mut sys, &mut init_log);
    let _ = setup::apply_system_settings(&mut sys, &mut init_log);
    0
}
