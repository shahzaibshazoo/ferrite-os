//! Binary entry point for the Ferrite OS graphical system monitor (`monitor`).
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions, run};
use fe_ulib::{env, eprintln, println};
use monitor::{MonitorApp, MonitorConfig, MonitorTab};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut tab_override: Option<MonitorTab> = None;

    for arg in &args {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("Usage: monitor [overview|processes|network]");
                return 0;
            }
            other => {
                if let Some(t) = MonitorTab::from_str_opt(other) {
                    tab_override = Some(t);
                } else {
                    eprintln!("monitor: {other}: unknown argument (try --help)");
                    return 2;
                }
            }
        }
    }

    let mut cfg = MonitorConfig::load_default();
    if let Some(t) = tab_override {
        cfg.tab = t;
    }

    let win_w = (cfg.window_width as f32).max(640.0);
    let win_h = (cfg.window_height as f32).max(460.0);
    let opts = WindowOptions {
        app_id: String::from("org.ferrite.monitor"),
        title: String::from("System Monitor"),
        icon: String::from("monitor"),
        size: Size::new(win_w, win_h),
        min_size: Size::new(640.0, 460.0),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    match run(MonitorApp::new(cfg), opts) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("monitor: {err}");
            1
        }
    }
}
