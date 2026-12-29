//! Ferrite OS graphical system monitor (`monitor`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod config;
pub mod metrics;
pub mod sampler;

pub use app::{MonitorApp, PendingSignal};
pub use config::{MonitorConfig, MonitorTab, SortColumn};
pub use metrics::{
    ConnectionRow, DiskSummary, MonitorHistory, NetIfSummary, ProcessRow, RawProcess, RawSample,
    build_process_rows, format_bytes, format_cpu_time, format_rate_kbs, format_uptime,
    parse_ferrite_proc_disks, parse_linux_diskstats, parse_passwd_users,
};
pub use sampler::{LiveBackend, SampleWorker, SystemBackend};
