//! Ferrite OS SSH server (`sshd`).
#![no_std]
#![cfg_attr(not(test), no_main)]

use fe_ulib::env;
use fe_ulib::fs::{self, File};
use fe_ulib::io::PipeWriter;
use fe_ulib::net::TcpStream;
use fe_ulib::poll::{self, AsFd, OwnedFd};
use fe_ulib::prelude::*;
use fe_ulib::process;

use sshd::config::{RuntimeOptions, SshdConfig};
use sshd::hostkey;
use sshd::listener;
use sshd::session::{self, SessionContext};

fe_ulib::entry!(main);

fn open_standard_descriptors() {
    for fd in 0..3 {
        if poll::set_nonblocking(&fd, false).is_ok() {
            continue;
        }
        let Ok(null) = File::options().read(true).write(true).open("/dev/null") else {
            process::exit(1);
        };
        if null.as_raw_fd() == fd {
            core::mem::forget(null);
        }
    }
}

fn print_usage() {
    println!("Usage: sshd [OPTIONS]");
    println!("Ferrite OS SSH 2 server with SFTP support.");
    println!();
    println!("Options:");
    println!("  -f, --config PATH       Configuration file (default /etc/sshd.conf)");
    println!("  -t, --test              Check configuration and exit");
    println!("  -p, --port PORT         Override listening TCP port (0 picks a free port)");
    println!("      --listen ADDR       Override listening IPv4 address");
    println!("      --host-key PATH     Override Ed25519 host private key path");
    println!("      --sftp-server PATH  Override sftp-server executable path");
    #[cfg(not(target_os = "none"))]
    {
        println!("      --root DIR          Override account and log root directory");
        println!("      --port-file PATH    Write bound port number to PATH after listening");
        println!("      --no-switch-user    Skip setuid/setgid for host tests");
        println!("      --no-auth-delay     Disable auth failure sleep delays for tests");
    }
    println!("  -h, --help              Show this help text");
}

fn resolve_self_exe() -> String {
    let raw = env::args()
        .next()
        .unwrap_or_else(|| String::from("/bin/sshd"));
    if raw.contains('/') {
        fs::canonicalize(&raw).unwrap_or(raw)
    } else {
        process::find_program(&raw, env::var("PATH").ok().as_deref()).unwrap_or(raw)
    }
}

fn main() -> i32 {
    open_standard_descriptors();

    let opts = match RuntimeOptions::parse(env::args().skip(1)) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("sshd: {err}");
            return 2;
        }
    };
    if opts.show_help {
        print_usage();
        return 0;
    }

    let mut cfg = match SshdConfig::load(&opts.config_path, opts.config_explicit) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("sshd: {}: {err}", opts.config_path);
            return 1;
        }
    };
    if let Err(err) = opts.apply_to(&mut cfg) {
        eprintln!("sshd: config: {err}");
        return 1;
    }

    if opts.test_only {
        return 0;
    }

    let self_exe = resolve_self_exe();

    if opts.session_mode {
        let Some(sock_fd) = opts.session_fd else {
            eprintln!("sshd: --session requires --fd");
            return 2;
        };
        if opts.auth_fd == Some(sock_fd) {
            eprintln!("sshd: --fd and --auth-fd must be distinct descriptors");
            return 2;
        }
        let host_key_path = listener::resolve_root_path(&opts.root_dir, &cfg.host_key);
        let host_key = match hostkey::load_existing(&host_key_path) {
            Ok(key) => key,
            Err(err) => {
                eprintln!("sshd: {host_key_path}: {err}");
                return 1;
            }
        };

        // SAFETY: `sock_fd` was passed explicitly by the parent listener via
        // `Command::fd` and is owned exclusively by this session process.
        let stream = TcpStream::from(unsafe { OwnedFd::from_raw_fd(sock_fd) });
        let auth_pipe = opts.auth_fd.map(|fd| {
            // SAFETY: `fd` was passed explicitly by the parent listener via
            // `Command::fd` and is owned exclusively by this session process.
            PipeWriter::from(unsafe { OwnedFd::from_raw_fd(fd) })
        });

        let ctx = SessionContext {
            config: cfg,
            host_key,
            root_dir: opts.root_dir,
            no_switch_user: opts.no_switch_user,
            no_auth_delay: opts.no_auth_delay,
            self_exe: Some(self_exe),
        };
        return session::run_session(stream, auth_pipe, ctx);
    }

    listener::run_listener(cfg, opts, self_exe)
}
