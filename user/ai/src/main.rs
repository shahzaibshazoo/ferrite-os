//! Binary entry point for `ai`.
#![no_std]
#![cfg_attr(not(test), no_main)]

extern crate alloc;

use ai::run_cli;
use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::{env, eprint, print};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let res = run_cli(&args);
    if !res.stdout.is_empty() {
        print!("{}", res.stdout);
    }
    if !res.stderr.is_empty() {
        eprint!("{}", res.stderr);
    }
    res.code
}
