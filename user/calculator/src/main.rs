//! Binary entry point for the Ferrite OS graphical calculator (`calculator`).
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use calculator::{CalcApp, CalcConfig, CalcMode};
use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions, run};
use fe_ulib::{env, eprintln, println};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut mode_override: Option<CalcMode> = None;

    for arg in &args {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("Usage: calculator [standard|scientific|programmer|units]");
                return 0;
            }
            other => {
                if let Some(m) = CalcMode::from_str_opt(other) {
                    mode_override = Some(m);
                } else {
                    eprintln!("calculator: {other}: unknown argument (try --help)");
                    return 2;
                }
            }
        }
    }

    let mut cfg = CalcConfig::load_default();
    if let Some(m) = mode_override {
        cfg.mode = m;
    }

    let win_w = (cfg.window_width as f32).max(480.0);
    let win_h = (cfg.window_height as f32).max(420.0);
    let opts = WindowOptions {
        app_id: String::from("org.ferrite.calculator"),
        title: String::from("Calculator"),
        icon: String::from("calculator"),
        size: Size::new(win_w, win_h),
        min_size: Size::new(480.0, 420.0),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    match run(CalcApp::new(cfg), opts) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("calculator: {err}");
            1
        }
    }
}
