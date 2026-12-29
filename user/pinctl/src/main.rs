//! Multi-call entry point for `gpio`, `i2c`, `spi`, and `pwm`.
#![no_std]
#![cfg_attr(not(test), no_main)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use fe_pins::DeviceTransport;
use fe_ulib::{env, eprint, path, print, println};
use pinctl::{APPLET_NAMES, dispatch};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let argv: Vec<String> = env::args().collect();
    let invoked = argv
        .first()
        .and_then(|a| path::file_name(a))
        .unwrap_or("pinctl");

    let (cmd, rest): (&str, &[String]) = if invoked == "pinctl" {
        match argv.get(1).map(String::as_str) {
            Some("--list") => {
                for name in APPLET_NAMES {
                    println!("{name}");
                }
                return 0;
            }
            Some("--help") | Some("-h") | None => {
                println!("Usage: pinctl <gpio|i2c|spi|pwm> [args...]");
                println!("       pinctl --list");
                return 0;
            }
            Some(sub) => (sub, &argv[2..]),
        }
    } else {
        (invoked, &argv[1..])
    };

    let transport = DeviceTransport::new();
    let res = dispatch(cmd, rest, &transport);
    if !res.stdout.is_empty() {
        print!("{}", res.stdout);
    }
    if !res.stderr.is_empty() {
        eprint!("{}", res.stderr);
    }
    res.code
}
