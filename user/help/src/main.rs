//! Entry point for the Ferrite OS Welcome Tour and Help Browser (`help`).
#![cfg_attr(target_os = "none", no_std, no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use fe_ui::{WindowOptions, run};
use fe_ulib::env;
use fe_ulib::{eprintln, println};

use help::{HelpApp, HelpConfig, HelpMode};

fn print_usage() {
    println!("Usage: help [OPTIONS] [TOPIC]");
    println!("Ferrite OS Welcome Tour and Help Browser.");
    println!();
    println!("Options:");
    println!("  --welcome, --tour        Start in the five-page first-login Welcome Tour");
    println!("  --browser                Start directly in the Help Browser");
    println!("  --docs-dir PATH          Load additional or updated Markdown pages from PATH");
    println!("  -h, --help               Show this help text");
    println!();
    println!("Examples:");
    println!("  help --welcome");
    println!("  help ssh");
    println!("  help keyboard-shortcuts");
}

fn run_main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut explicit_mode: Option<HelpMode> = None;
    let mut docs_dir: Option<(String, bool)> = None;
    let mut topic: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                return 0;
            }
            "--welcome" | "--tour" | "welcome" | "tour" => {
                explicit_mode = Some(HelpMode::Tour);
            }
            "--browser" => {
                explicit_mode = Some(HelpMode::Browser);
            }
            "--docs-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("help: --docs-dir requires a directory path");
                    return 2;
                }
                docs_dir = Some((args[i].clone(), true));
            }
            arg if arg.starts_with('-') => {
                eprintln!("help: unknown option '{arg}' (run 'help --help' for usage)");
                return 2;
            }
            arg => {
                topic = Some(String::from(arg));
                explicit_mode = Some(HelpMode::Browser);
            }
        }
        i += 1;
    }

    if docs_dir.is_none() {
        if let Ok(env_dir) = env::var("FERRITE_HELP_DIR")
            && !env_dir.is_empty()
        {
            docs_dir = Some((env_dir, true));
        } else {
            docs_dir = Some((String::from("/usr/share/help"), false));
        }
    }

    let config = HelpConfig::load_default();
    let mode = explicit_mode.unwrap_or(HelpMode::Browser);
    let title = match mode {
        HelpMode::Tour => "Welcome to Ferrite OS",
        HelpMode::Browser => "Help",
    };

    let opts = WindowOptions::new("help", title)
        .size(config.window_width as f32, config.window_height as f32)
        .min_size(760.0, 560.0)
        .icon("help");

    let docs_ref = docs_dir.as_ref().map(|(p, warn)| (p.as_str(), *warn));
    let app = HelpApp::new(config, mode, topic.as_deref(), docs_ref, true, true);
    match run(app, opts) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("help: failed to start window: {err:?}");
            1
        }
    }
}

#[cfg(target_os = "none")]
fe_ulib::entry!(run_main);

#[cfg(not(target_os = "none"))]
fn main() {
    std::process::exit(run_main());
}
