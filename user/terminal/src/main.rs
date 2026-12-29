//! Terminal emulator binary for Ferrite OS.
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions};
use fe_ulib::env;
use fe_ulib::prelude::*;
use terminal::{LaunchArgs, SystemLinkOpener, TerminalApp, TerminalAppOptions, TerminalConfig};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let launch = match LaunchArgs::parse(&raw_args) {
        Ok(args) => args,
        Err(msg) => {
            eprintln!("terminal: {msg}");
            eprintln!("{}", LaunchArgs::usage());
            return 2;
        }
    };
    if launch.show_help {
        println!("{}", LaunchArgs::usage());
        return 0;
    }

    let config_path = TerminalConfig::default_path();
    let mut config = match config_path.as_deref() {
        Some(path) => TerminalConfig::load_file(path),
        None => TerminalConfig::default(),
    };
    if let Some(scheme) = launch.scheme {
        config.scheme = scheme;
    }
    if let Some(sz) = launch.font_size {
        config.font_size = sz;
    }
    config.sanitize();

    let title = launch
        .title
        .clone()
        .unwrap_or_else(|| String::from("Terminal"));
    let options = WindowOptions {
        app_id: String::from("org.ferrite.terminal"),
        title,
        icon: String::from("terminal"),
        size: Size::new(config.window_width, config.window_height),
        min_size: Size::new(
            terminal::config::MIN_WINDOW_WIDTH,
            terminal::config::MIN_WINDOW_HEIGHT,
        ),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    let result = fe_ui::run_with_proxy(options, move |proxy| {
        TerminalApp::new(TerminalAppOptions {
            config,
            config_path,
            launch,
            proxy: Some(proxy),
            link_opener: Box::new(SystemLinkOpener::default()),
            use_mock_sessions: false,
        })
    });

    match result {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("terminal: {err}");
            1
        }
    }
}
