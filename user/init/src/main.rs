//! Ferrite OS pid 1 (`init`): mounts, first-boot setup, service supervision, and shutdown.

#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

mod boot;
mod control;
mod log;
mod mount;
mod service;
mod setup;
mod sys;

use alloc::string::String;
use alloc::vec::Vec;

use fe_ulib::env;
use fe_ulib::prelude::*;
use fe_ulib::process;
use fe_util::args::Command;

fe_ulib::entry!(main);

fn main() -> i32 {
    if process::id() != 1 {
        let args: Vec<String> = env::args().skip(1).collect();
        let command = Command::new("init")
            .about("First process (pid 1): mounts, first-boot setup, services, and shutdown.")
            .after_help("Must be started by the kernel as pid 1.");
        match command.parse(&args) {
            Ok(_) => {
                eprintln!("init: pid {}: must be run as pid 1", process::id());
                return 1;
            }
            Err(err) => {
                if err.exit_code() == 0 {
                    print!("{err}");
                } else {
                    eprint!("{err}");
                }
                return err.exit_code();
            }
        }
    }

    sys::RealSystem::install_signal_handlers();
    let mut sys = sys::RealSystem::live();
    let _ = boot::run_init(&mut sys, boot::BootOptions::live());
    0
}
