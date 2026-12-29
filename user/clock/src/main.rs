//! Binary entry point for the Ferrite OS graphical clock (`clock`).
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use clock::{ClockApp, ClockConfig, ClockTab};
use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions, run};
use fe_ulib::{env, eprintln, println};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut tab_override: Option<ClockTab> = None;

    for arg in &args {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("Usage: clock [clock|stopwatch|timers|alarms|calendar]");
                return 0;
            }
            other => {
                if let Some(t) = ClockTab::from_str_opt(other) {
                    tab_override = Some(t);
                } else {
                    eprintln!("clock: {other}: unknown argument (try --help)");
                    return 2;
                }
            }
        }
    }

    let mut cfg = ClockConfig::load_default();
    if let Some(t) = tab_override {
        cfg.tab = t;
    }

    let win_w = (cfg.window_width as f32).max(560.0);
    let win_h = (cfg.window_height as f32).max(440.0);
    let opts = WindowOptions {
        app_id: String::from("org.ferrite.clock"),
        title: String::from("Clock"),
        icon: String::from("clock"),
        size: Size::new(win_w, win_h),
        min_size: Size::new(560.0, 440.0),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    match run(ClockApp::new(cfg), opts) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("clock: {err}");
            1
        }
    }
}
