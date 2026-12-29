//! Ferrite OS graphical drawing application (`paint`) binary entry point.

#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use fe_ui::{WindowOptions, run_with_proxy};
use fe_ulib::{env, eprintln};
use paint::{LaunchArgs, PaintApp, PaintConfig, default_config_path};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let launch = LaunchArgs::parse(args.iter());

    let cfg = default_config_path()
        .as_deref()
        .map(PaintConfig::load_from)
        .unwrap_or_default();

    let options = WindowOptions::new("org.ferrite.paint", "Paint")
        .icon("paint")
        .size(cfg.window_width, cfg.window_height)
        .min_size(640.0, 420.0);

    match run_with_proxy(options, |proxy| PaintApp::new_with_proxy(proxy, launch)) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("paint: {err}");
            1
        }
    }
}
