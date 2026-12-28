//! Process, system and network commands of Ferrite OS.
//!
//! One program with many names. The name it was started with picks the command,
//! `sysutils NAME` does the same, and `sysutils --list` prints every name so
//! that the image builder can make the links.
#![no_std]
#![cfg_attr(not(test), no_main)]

mod common;
mod net;
mod proc;
mod system;

use fe_ulib::prelude::*;
use fe_ulib::{env, path};

fe_ulib::entry!(main);

/// A command: takes the arguments after its name and returns the exit code.
type Applet = fn(&[String]) -> i32;

/// Every command by name, in the order `--list` prints them.
const APPLETS: &[(&str, Applet)] = &[
    ("curl", net::fetch::curl),
    ("dmesg", system::dmesg::main),
    ("fetch", net::fetch::fetch),
    ("free", system::basic::free),
    ("halt", system::control::halt),
    ("host", net::dns::host),
    ("hostname", system::basic::hostname),
    ("httpd", net::httpd::main),
    ("ifconfig", net::config::ifconfig),
    ("ip", net::config::ip),
    ("kill", proc::signals::kill),
    ("killall", proc::signals::killall),
    ("last", system::misc::last),
    ("logger", system::misc::logger),
    ("lsblk", system::storage::lsblk),
    ("lsusb", system::storage::lsusb),
    ("mount", system::storage::mount),
    ("nc", net::nc::main),
    ("netspeed", net::netspeed::main),
    ("netstat", net::sockets::netstat),
    ("nice", proc::nice::nice),
    ("nslookup", net::dns::nslookup),
    ("pgrep", proc::signals::pgrep),
    ("pidof", proc::signals::pidof),
    ("ping", net::ping::main),
    ("pkill", proc::signals::pkill),
    ("poweroff", system::control::poweroff),
    ("ps", proc::ps::main),
    ("reboot", system::control::reboot),
    ("renice", proc::nice::renice),
    ("screenshot", system::misc::screenshot),
    ("sensors", system::info::sensors),
    ("service", system::control::service),
    ("ss", net::sockets::ss),
    ("sysinfo", system::info::sysinfo),
    ("temp", system::info::temp),
    ("top", proc::top::main),
    ("umount", system::storage::umount),
    ("uname", system::basic::uname),
    ("uptime", system::basic::uptime),
    ("wget", net::fetch::wget),
    ("wol", net::config::wol),
];

fn find(name: &str) -> Option<Applet> {
    APPLETS.iter().find(|(n, _)| *n == name).map(|&(_, f)| f)
}

fn main() -> i32 {
    let args: Vec<String> = env::args().collect();
    let called = args
        .first()
        .map_or("", |a| path::file_name(a).unwrap_or(""));
    if let Some(applet) = find(called) {
        return applet(&args[1..]);
    }
    match args.get(1).map(String::as_str) {
        Some("--list") => {
            for (name, _) in APPLETS {
                println!("{name}");
            }
            0
        }
        Some("--help") => {
            help();
            0
        }
        Some(name) => match find(name) {
            Some(applet) => applet(&args[2..]),
            None => {
                eprintln!("sysutils: {}: no such command", common::sanitize(name));
                2
            }
        },
        None => {
            help();
            2
        }
    }
}

fn help() {
    println!("Usage: sysutils COMMAND [ARGUMENT]...");
    println!("Process, system and network commands. Each command can also be started");
    println!("through a link with its name. Run 'COMMAND --help' for its options.");
    println!();
    let mut line = String::new();
    for (name, _) in APPLETS {
        if line.len() + name.len() + 1 > 76 {
            println!("  {line}");
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(name);
    }
    println!("  {line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applets_list_is_sorted_unique_and_complete() {
        for pair in APPLETS.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "APPLETS out of order or duplicate: {} >= {}",
                pair[0].0,
                pair[1].0
            );
        }
        let expected_net = [
            "curl", "fetch", "host", "httpd", "ifconfig", "ip", "nc", "netspeed", "netstat",
            "nslookup", "ping", "ss", "wget", "wol",
        ];
        for name in expected_net {
            assert!(find(name).is_some(), "missing network command {name}");
        }
    }
}
