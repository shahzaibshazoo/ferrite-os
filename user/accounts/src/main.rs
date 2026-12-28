//! `login`, `passwd`, `sudo`, `su`, `useradd`, `userdel`, `usermod`, `groups`,
//! `id`, `whoami` and `checkpass` in one binary, chosen by the name it is
//! started with.
//!
//! The file is installed with the set-user-id bit, so every one of these names
//! starts with the rights of root. Arguments, environment, descriptors and
//! signal settings come from whoever started it and are not trusted. Programs
//! that do not need the rights give them up before anything else.
#![no_std]
#![cfg_attr(not(test), no_main)]
#![warn(missing_docs)]

mod auth;
mod checkpass;
mod context;
mod login;
mod manage;
mod passwd;
mod query;
mod run;
mod su;
mod sudo;
mod terminal;
mod ticket;

use fe_ulib::env;
use fe_ulib::fs::File;
use fe_ulib::path;
use fe_ulib::poll::{self, AsFd};
use fe_ulib::prelude::*;
use fe_ulib::process;
use fe_ulib::signal;

use crate::context::Context;

fe_ulib::entry!(main);

/// Make sure that 0, 1 and 2 are open. Whoever starts a program with one of
/// them closed hopes that the next file opened, perhaps a password file, gets
/// that number and receives the error messages.
fn open_standard_descriptors() {
    for fd in 0..3 {
        // Fails only for a number that is not open.
        if poll::set_nonblocking(&fd, false).is_ok() {
            continue;
        }
        let Ok(null) = File::options().read(true).write(true).open("/dev/null") else {
            process::exit(1);
        };
        if null.as_raw_fd() == fd {
            core::mem::forget(null);
        } else if process::dup2(&null, fd).is_err() {
            process::exit(1);
        }
    }
}

const PROGRAMS: &str =
    "login passwd sudo su useradd userdel usermod groups id whoami checkpass";

fn main() -> i32 {
    open_standard_descriptors();
    // With this ignored by the caller the system would collect children itself
    // and waiting for them would fail.
    if signal::default(fe_ulib::abi::process::SIGCHLD).is_err() {
        return 1;
    }
    let mut args: Vec<String> = env::args().collect();
    let called = args.first().map_or("", String::as_str);
    // A leading "-" is how a login shell is named.
    let mut name = path::file_name(called)
        .unwrap_or("")
        .trim_start_matches('-')
        .to_string();
    if name == "accounts" && args.len() > 1 {
        args.remove(0);
        name = args[0].clone();
    }
    let args = args.get(1..).unwrap_or_default();
    let context = Context::new();
    match name.as_str() {
        "login" => login::main(&context, args),
        "passwd" => passwd::main(&context, args),
        "sudo" => sudo::main(&context, args),
        "su" => su::main(&context, args),
        "checkpass" => checkpass::main(&context, args),
        "useradd" => manage::useradd(&context, args),
        "userdel" => manage::userdel(&context, args),
        "usermod" => manage::usermod(&context, args),
        other => {
            if !context::drop_privileges() {
                return 1;
            }
            match other {
                "groups" => query::groups(&context, args),
                "id" => query::id(&context, args),
                "whoami" => query::whoami(&context, args),
                _ => {
                    eprintln!("accounts: start it as one of: {PROGRAMS}");
                    2
                }
            }
        }
    }
}
