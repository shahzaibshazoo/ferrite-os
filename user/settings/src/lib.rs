//! Ferrite OS graphical system settings control centre (`settings`).
//!
//! Provides a nine-page control centre built on `fe-ui` plus the privileged
//! `--apply KEY VALUE` helper mode invoked through `sudo` for system-wide
//! configuration changes.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod apply;
pub mod config;
pub mod system;
pub mod worker;

pub use app::{SettingsApp, SettingsBackend, SettingsHooks};
pub use apply::{ApplyError, ApplyRequest, run_apply};
pub use config::{
    AppearanceState, InputPrefs, LaunchArgs, SettingsConfig, SettingsPage, default_appearance_path,
    default_input_path, default_settings_path,
};
pub use system::{
    AboutSnapshot, AuthKeyEntry, DateTimeSnapshot, NetInterfaceInfo, NetworkConfigState,
    RemoteAccessSnapshot, ServiceEntry, StorageMount, StorageUsageItem, SystemEnv, TimeZoneEntry,
    UserEntry,
};
