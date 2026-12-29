//! Binary entry point for the Ferrite OS graphical file manager (`files`).
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions, run_with_proxy};
use fe_ulib::{env, eprintln, println};

use files::config::{LaunchArgs, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH};
use files::{FilesApp, FilesAppOptions};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let args = match LaunchArgs::parse(&raw_args) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("files: {msg}");
            eprintln!("{}", LaunchArgs::usage());
            return 2;
        }
    };
    if args.show_help {
        println!("{}", LaunchArgs::usage());
        return 0;
    }

    let preview_opts = FilesAppOptions::from_env(args.initial_path.clone(), None);
    let win_w = preview_opts.config.window_width.max(MIN_WINDOW_WIDTH);
    let win_h = preview_opts.config.window_height.max(MIN_WINDOW_HEIGHT);
    let opts = WindowOptions {
        app_id: String::from("org.ferrite.files"),
        title: String::from("Files"),
        icon: String::from("folder"),
        size: Size::new(win_w, win_h),
        min_size: Size::new(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    match run_with_proxy(opts, |proxy| {
        FilesApp::new(FilesAppOptions::from_env(args.initial_path, Some(proxy)))
    }) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("files: {err}");
            1
        }
    }
}
