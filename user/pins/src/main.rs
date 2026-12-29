//! Binary entry point for the Ferrite OS 40-pin hardware monitor (`pins`).
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions, run};
use fe_ulib::{env, eprintln, println};
use pins::{PinsApp, PinsTab};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut tab = PinsTab::Header;

    for arg in &args {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("Usage: pins [header|i2c|pwm]");
                return 0;
            }
            other => {
                if let Some(t) = PinsTab::from_str_opt(other) {
                    tab = t;
                } else {
                    eprintln!("pins: {other}: unknown argument (try --help)");
                    return 2;
                }
            }
        }
    }

    let opts = WindowOptions {
        app_id: String::from("org.ferrite.pins"),
        title: String::from("Pins & Buses"),
        icon: String::from("monitor"),
        size: Size::new(820.0, 560.0),
        min_size: Size::new(680.0, 480.0),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    match run(PinsApp::new(tab), opts) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("pins: {err}");
            1
        }
    }
}
