//! Binary entry point for the Ferrite OS graphical Settings control centre
//! (`settings [PAGE]`) and its privileged helper mode (`settings --apply KEY VALUE`).

#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use fe_abi::tty::ECHO;
use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions, run_with_proxy};
use fe_ulib::io::{Read, Write};
use fe_ulib::term::{self, Termios};
use fe_ulib::{env, eprintln, io, println};

use settings::config::{
    LaunchArgs, MIN_WINDOW_H, MIN_WINDOW_W, SettingsConfig, SettingsPage, default_settings_path,
    zero_bytes, zero_vec,
};
use settings::{ApplyRequest, SettingsApp, run_apply};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let launch = LaunchArgs::parse(&raw_args);

    if launch.show_help {
        print_usage();
        return 0;
    }
    if launch.show_version {
        println!("settings 0.1.0 (Ferrite OS)");
        return 0;
    }
    if let Some(ref err) = launch.cli_error {
        eprintln!("settings: {err}");
        print_usage();
        return 2;
    }
    if let Some(ref unknown) = launch.unknown_page {
        eprintln!("settings: unknown page '{unknown}'.");
        eprintln!(
            "Available pages: appearance, network, remote, users, time, input, storage, services, about"
        );
        return 2;
    }

    if let Some((key, value)) = launch.apply {
        return run_privileged_helper(&key, &value);
    }

    let cfg = default_settings_path()
        .as_deref()
        .map(SettingsConfig::load_from)
        .unwrap_or_default();
    let win_w = cfg.window_width.max(MIN_WINDOW_W);
    let win_h = cfg.window_height.max(MIN_WINDOW_H);
    let initial_page = launch.page;

    let opts = WindowOptions {
        app_id: String::from("org.ferrite.settings"),
        title: String::from("Settings"),
        icon: String::from("settings"),
        size: Size::new(win_w, win_h),
        min_size: Size::new(MIN_WINDOW_W, MIN_WINDOW_H),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    match run_with_proxy(opts, move |proxy| {
        SettingsApp::new(initial_page, Some(proxy))
    }) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("settings: {err}");
            1
        }
    }
}

/// Restores terminal attributes (including `ECHO`) when dropped.
struct EchoGuard {
    saved: Termios,
}

impl EchoGuard {
    fn disable_on_stdin() -> Option<EchoGuard> {
        let stdin = io::stdin();
        let saved = term::attributes(&stdin).ok()?;
        let mut no_echo = saved;
        no_echo.lflag &= !ECHO;
        term::set_attributes(&stdin, &no_echo).ok()?;
        Some(EchoGuard { saved })
    }
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        let stdin = io::stdin();
        let _ = term::set_attributes(&stdin, &self.saved);
    }
}

fn run_privileged_helper(key: &str, value: &str) -> i32 {
    let needs_secret = matches!(key, "user.add" | "user.passwd");
    let mut secret = if needs_secret {
        let _echo_guard = EchoGuard::disable_on_stdin();
        let mut out = io::stdout();
        let _ = out.write_all(b"FERRITE_SECRET_PROMPT\n");
        let _ = out.flush();
        match read_secret_line() {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                eprintln!("settings --apply: {e}");
                return 1;
            }
        }
    } else {
        None
    };

    let mut req = ApplyRequest::new(key, value);
    req.secret = secret.take();

    let result = run_apply(&req);
    drop(req);
    match result {
        Ok(msg) => {
            println!("{msg}");
            0
        }
        Err(err) => {
            eprintln!("settings --apply: {}", err.message);
            1
        }
    }
}

fn read_secret_line() -> Result<Vec<u8>, &'static str> {
    let mut stdin = io::stdin();
    let mut line = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    loop {
        match stdin.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if byte[0] == 0 {
                    zero_bytes(&mut byte);
                    zero_vec(&mut line);
                    return Err("Secret input cannot contain NUL bytes.");
                }
                if byte[0] != b'\r' {
                    if line.len() >= 1024 {
                        zero_bytes(&mut byte);
                        zero_vec(&mut line);
                        return Err("Secret input is too long.");
                    }
                    line.push(byte[0]);
                }
            }
            Err(fe_abi::errno::Errno::EINTR) => continue,
            Err(_) => {
                zero_bytes(&mut byte);
                zero_vec(&mut line);
                return Err("Could not read secret input from standard input.");
            }
        }
    }
    zero_bytes(&mut byte);
    Ok(line)
}

fn print_usage() {
    println!("Usage: settings [PAGE]");
    println!("       settings --apply KEY VALUE");
    println!();
    println!("Pages:");
    for page in SettingsPage::ALL {
        println!("  {:12} {}", page.id(), page.title());
    }
}
