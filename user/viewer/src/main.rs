//! Binary entry point for the Ferrite OS graphical image viewer (`viewer`).
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions, run_with_proxy};
use fe_ulib::{env, eprintln, println};
use viewer::{LaunchArgs, ViewerApp, ViewerConfig};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn parse_args(args: &[String]) -> LaunchArgs {
    let mut out = LaunchArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--fullscreen" | "-f" => out.fullscreen = true,
            "--slideshow" | "-s" => out.slideshow = true,
            "--help" | "-h" => {
                out.show_help = true;
            }
            other if !other.starts_with('-') && out.initial_path.is_none() => {
                out.initial_path = Some(String::from(other));
            }
            _ => {}
        }
        i += 1;
    }
    out
}

fn main() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let launch = parse_args(&raw_args);
    if launch.show_help {
        println!("Usage: viewer [--fullscreen] [--slideshow] [IMAGE_PATH]");
        return 0;
    }

    let cfg = ViewerConfig::load_default();
    let win_w = (cfg.window_width as f32).max(640.0);
    let win_h = (cfg.window_height as f32).max(420.0);
    let opts = WindowOptions {
        app_id: String::from("org.ferrite.viewer"),
        title: String::from("Image Viewer"),
        icon: String::from("image"),
        size: Size::new(win_w, win_h),
        min_size: Size::new(640.0, 420.0),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    match run_with_proxy(opts, move |proxy| {
        ViewerApp::new_with_proxy(cfg, launch, None, Some(proxy))
    }) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("viewer: {err}");
            1
        }
    }
}
