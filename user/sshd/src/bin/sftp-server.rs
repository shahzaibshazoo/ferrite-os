//! Standalone SFTP version 3 subsystem binary invoked by `sshd`.
#![no_std]
#![cfg_attr(not(test), no_main)]

use fe_ulib::env;
use fe_ulib::prelude::*;

fe_ulib::entry!(main);

fn main() -> i32 {
    if let Some(arg) = env::args().nth(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("Usage: sftp-server");
                println!("SFTP protocol version 3 subsystem for Ferrite sshd.");
                return 0;
            }
            other => {
                eprintln!("sftp-server: {other}: unknown argument");
                return 2;
            }
        }
    }
    sshd::sftp::run_stdio()
}
