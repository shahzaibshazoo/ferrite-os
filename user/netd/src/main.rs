//! Network daemon for Ferrite OS: interface management, DHCPv4, resolver
//! configuration, SNTP clock synchronisation, mDNS responder and local control
//! IPC.
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod config;
mod dhcp;
mod iface;
mod mdns;
mod sntp;
mod sys_if;

fe_ulib::entry!(main);

fn main() -> i32 {
    let _ = config::NetdConfig::default();
    let _ = sys_if::RealSystem::new();
    0
}
