//! Ferrite OS graphical clock, world clocks, stopwatch, timers, alarms, and calendar.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod config;
pub mod model;
pub mod world;

pub use app::{ClockApp, ClockSource};
pub use config::{ClockConfig, ClockTab};
pub use model::{
    AlarmItem, CalendarCell, CalendarRow, LapEntry, StopwatchState, TimerItem, build_calendar_rows,
    format_duration_hms, format_stopwatch_ms,
};
pub use world::{WorldClockRow, detect_local_timezone, format_zone_city, search_timezones};
