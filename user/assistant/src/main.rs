//! Binary entry point for the Ferrite OS local AI desktop assistant (`assistant`).
#![no_std]
#![cfg_attr(not(test), no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use assistant::{AidHttpBackend, AssistantApp, AssistantBackend, LocalModelBackend};
use fe_ai::transformer::TransformerModel;
use fe_display::WindowKind;
use fe_ui::{Size, WindowOptions, run};
use fe_ulib::{env, eprintln, fs, println};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut host = String::from("127.0.0.1:11434");
    let mut model_path: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: assistant [--host 127.0.0.1:11434] [--model FILE.gguf]");
                return 0;
            }
            "--host" if i + 1 < args.len() => {
                host = args[i + 1].clone();
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model_path = Some(args[i + 1].clone());
                i += 2;
            }
            other => {
                eprintln!("assistant: unknown option '{other}'");
                return 2;
            }
        }
    }

    let backend: Box<dyn AssistantBackend> = if let Some(mp) = model_path {
        let bytes = match fs::read(&mp) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("assistant: read {mp}: {e}");
                return 1;
            }
        };
        let model = match TransformerModel::from_gguf_bytes(&bytes) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("assistant: load {mp}: {e}");
                return 1;
            }
        };
        let name = String::from(mp.rsplit('/').next().unwrap_or(&mp));
        Box::new(LocalModelBackend {
            name,
            model,
            threads: 2,
        })
    } else {
        Box::new(AidHttpBackend::new(host))
    };

    let opts = WindowOptions {
        app_id: String::from("org.ferrite.assistant"),
        title: String::from("AI Assistant"),
        icon: String::from("terminal"),
        size: Size::new(720.0, 520.0),
        min_size: Size::new(560.0, 420.0),
        max_size: Size::new(0.0, 0.0),
        kind: WindowKind::Normal,
        theme: None,
        scale: None,
    };

    match run(AssistantApp::new(backend), opts) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("assistant: {err}");
            1
        }
    }
}
