//! Ferrite OS SSH server (`sshd`) and SFTP version 3 subsystem (`sftp-server`).
//!
//! Built on `fe-ssh` for the SSH 2 transport, authentication and channel state
//! machine, `fe-users` for accounts and password verification, and `fe-ulib`
//! for all operating system interactions on both Ferrite (`aarch64-unknown-none`)
//! and Linux hosts.
#![no_std]
#![warn(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod auth;
pub mod config;
pub mod hostkey;
pub mod listener;
pub mod pty;
pub mod session;
pub mod sftp;
