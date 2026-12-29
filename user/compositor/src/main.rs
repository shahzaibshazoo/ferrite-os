//! Ferrite OS display server executable.

#![no_std]
#![cfg_attr(target_os = "none", no_main)]

extern crate alloc;

use compositor::{CliOutcome, parse_args, run_server};
use fe_ulib::prelude::*;
use fe_ulib::{env, eprintln, println};

fn run() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    match parse_args(&args) {
        CliOutcome::Exit { code, message } => {
            if code == 0 {
                println!("{message}");
            } else {
                eprintln!("{message}");
            }
            code
        }
        CliOutcome::Run(config) => match run_server(config) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("compositor: {e}");
                1
            }
        },
    }
}

fe_ulib::entry!(run);
