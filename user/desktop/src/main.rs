//! Ferrite desktop binary.
//!
//! Runs one of three compositor shell roles (`greeter`, `session`, or `lock`)
//! or resolves and opens a file through `desktop open <path>`.

#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use desktop::runtime::{
    open_with_handler, run_greeter_service, run_lock_service, run_session_service,
};
use fe_ulib::env;
use fe_ulib::prelude::*;
use fe_util::args::{ArgError, Command};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn build_command() -> Command {
    Command::new("desktop")
        .about("Wallpaper, panel, launcher, notifications, greeter and lock screen")
        .option(None, "socket", "PATH", "Compositor socket path")
        .option(None, "root", "DIR", "System root directory (default /)")
        .option(None, "home", "DIR", "User home directory")
        .positional("role", "One of greeter, session, lock, open", 0, 1)
        .positional("target", "File path when role is open", 0, 1)
}

fn main() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let cmd = build_command();
    let parsed = match cmd.parse(&raw_args) {
        Ok(m) => m,
        Err(err) => {
            match &err {
                ArgError::Help(_) | ArgError::Version(_) => println!("{err}"),
                ArgError::Usage { .. } => eprintln!("{err}"),
            }
            return err.exit_code();
        }
    };

    let role = parsed.positional(0).unwrap_or("session");
    let socket = parsed.value("socket");
    let root = parsed.value("root").unwrap_or("/");
    let home = parsed.value("home");

    let result = match role {
        "greeter" => run_greeter_service(root, socket),
        "session" => run_session_service(root, home, socket),
        "lock" => run_lock_service(root, home, socket),
        "open" => match parsed.positional(1) {
            Some(target) => {
                let home_owned = home
                    .map(ToString::to_string)
                    .or_else(|| env::var("HOME").ok());
                match open_with_handler(target, root, home_owned.as_deref()) {
                    Ok(_) => return 0,
                    Err(msg) => {
                        eprintln!("desktop open: {msg}");
                        return 1;
                    }
                }
            }
            None => {
                eprintln!("desktop open: missing file path");
                return 2;
            }
        },
        other => {
            eprintln!("desktop: unknown role '{other}' (expected greeter, session, lock, or open)");
            return 2;
        }
    };

    match result {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("desktop: {err}");
            1
        }
    }
}
