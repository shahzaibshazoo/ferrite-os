//! Network daemon for Ferrite OS.
//!
//! Manages network interface discovery and link monitoring, static and DHCPv4
//! configuration, atomic `/etc/resolv.conf` maintenance, SNTPv4 clock
//! synchronisation, RFC 6762/6763 multicast DNS and DNS-SD responses and the
//! local control socket.
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod config;
mod control;
mod daemon;
mod dhcp;
mod iface;
mod mdns;
mod sntp;
mod sys_if;
#[cfg(test)]
mod tests;

use fe_ulib::prelude::*;
use fe_ulib::{Errno, env, fs};
use fe_util::args::Command;

use crate::config::{DEFAULT_CONFIG_PATH, NetdConfig, is_safe_path, is_valid_socket_name};

fe_ulib::entry!(main);

fn load_config(path: &str) -> Result<NetdConfig, i32> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(Errno::ENOENT) if path == DEFAULT_CONFIG_PATH => {
            return Ok(NetdConfig::default());
        }
        Err(e) => {
            eprintln!("netd: {path}: {e}");
            return Err(1);
        }
    };
    match NetdConfig::parse(&text) {
        Ok((cfg, warnings)) => {
            for w in warnings {
                eprintln!("netd: {path}: {w}");
            }
            Ok(cfg)
        }
        Err(err) => {
            eprintln!("netd: {path}: {err}");
            Err(1)
        }
    }
}

fn main() -> i32 {
    let cmd = Command::new("netd")
        .about("Network daemon: interface setup, resolver, SNTP clock sync and mDNS responder")
        .option(
            'c',
            "config",
            "PATH",
            "Configuration file path (default /etc/ferrite.conf)",
        )
        .option('s', "socket", "NAME", "Override local control socket name")
        .option(
            'r',
            "resolv",
            "PATH",
            "Override resolv.conf path (default /etc/resolv.conf)",
        )
        .flag(None, "check", "Validate configuration file and exit")
        .flag(None, "once", "Run one discovery and sync cycle and exit")
        .flag('v', "verbose", "Write extra status messages to stderr");

    let raw_args: Vec<String> = env::args().skip(1).collect();
    let matches = match cmd.parse(&raw_args) {
        Ok(m) => m,
        Err(err) => {
            let code = err.exit_code();
            if code == 0 {
                print!("{err}");
            } else {
                eprintln!("netd: {err}");
            }
            return code;
        }
    };

    let config_path = matches
        .value("config")
        .unwrap_or(DEFAULT_CONFIG_PATH)
        .to_string();
    let mut cfg = match load_config(&config_path) {
        Ok(c) => c,
        Err(code) => return code,
    };

    if let Some(sock) = matches.value("socket") {
        if !is_valid_socket_name(sock) {
            eprintln!("netd: socket: invalid local socket name");
            return 2;
        }
        cfg.control.socket_name = sock.to_string();
    }
    if let Some(resolv) = matches.value("resolv") {
        if !is_safe_path(resolv) {
            eprintln!("netd: resolv: path must be absolute");
            return 2;
        }
        cfg.network.resolv_conf_path = resolv.to_string();
    }

    if matches.flag("check") {
        return 0;
    }

    daemon::run(
        cfg,
        config_path,
        matches.flag("once"),
        matches.flag("verbose"),
    )
}
