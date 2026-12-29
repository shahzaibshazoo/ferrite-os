//! Binary entry point for the Ferrite OS local AI daemon (`aid`).
#![no_std]
#![cfg_attr(not(test), no_main)]

extern crate alloc;

use aid::{AidState, DEFAULT_MODELS_DIR, DEFAULT_PORT, LOCAL_SOCKET_NAME, handle_http_bytes};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use fe_ulib::io::{Read, Write};
use fe_ulib::net::{LocalListener, TcpListener};
use fe_ulib::{env, eprintln, println, thread};

#[cfg(not(test))]
fe_ulib::entry!(main);

fn serve_stream<S: Read + Write>(state: &AidState, mut stream: S) {
    let mut buf = vec![0u8; 65536];
    let n = match stream.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let resp = handle_http_bytes(state, &buf[..n]);
    let _ = stream.write_all(&resp);
}

fn main() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut port = DEFAULT_PORT;
    let mut models_dir = String::from(DEFAULT_MODELS_DIR);
    let mut model_path: Option<String> = None;
    let mut threads: usize = 2;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: aid [--port PORT] [--models-dir DIR] [--model FILE.gguf] [--threads N]"
                );
                return 0;
            }
            "--port" if i + 1 < args.len() => {
                port = match args[i + 1].parse() {
                    Ok(p) => p,
                    Err(_) => {
                        eprintln!("aid: invalid port '{}'", args[i + 1]);
                        return 2;
                    }
                };
                i += 2;
            }
            "--models-dir" if i + 1 < args.len() => {
                models_dir = args[i + 1].clone();
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model_path = Some(args[i + 1].clone());
                i += 2;
            }
            "--threads" if i + 1 < args.len() => {
                threads = args[i + 1].parse().unwrap_or(2);
                i += 2;
            }
            other => {
                eprintln!("aid: unknown option '{other}'");
                return 2;
            }
        }
    }

    let mut state = AidState::new(models_dir.clone(), threads);
    if let Some(mp) = model_path {
        if let Err(e) = state.load_gguf_file(&mp) {
            eprintln!("aid: {e}");
            return 1;
        }
    } else if let Some(first) = state.discover_models().into_iter().next() {
        let full = format!("{models_dir}/{first}");
        if let Err(e) = state.load_gguf_file(&full) {
            eprintln!("aid: warning: failed to auto-load {full}: {e}");
        }
    }

    let shared = Arc::new(state);
    // Optional local socket listener in background thread.
    let local_state = Arc::clone(&shared);
    if let Ok(local) = LocalListener::bind(LOCAL_SOCKET_NAME) {
        let _ = thread::spawn(move || {
            loop {
                if let Ok((stream, _)) = local.accept() {
                    serve_stream(&local_state, stream);
                }
            }
        });
    }

    // Loopback-only HTTP listener (127.0.0.1).
    let bind_addr = format!("127.0.0.1:{port}");
    let listener = match TcpListener::bind(bind_addr.as_str()) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("aid: bind {bind_addr}: {e}");
            return 1;
        }
    };
    println!(
        "aid: listening on {bind_addr} (model={})",
        shared.loaded_name.as_deref().unwrap_or("none")
    );
    loop {
        if let Ok((stream, _)) = listener.accept() {
            serve_stream(&shared, stream);
        }
    }
}
