//! What can only be seen from outside a program: exit codes, output that is
//! still buffered when the program ends, broken pipes. This test is a program
//! written like any Ferrite program. It starts itself with `child:` arguments
//! and checks what each child did. It also runs the examples, which use the
//! `entry!(main)` form that a test target cannot have.

#![no_std]

use fe_ulib::io::{self, stdin, stdout};
use fe_ulib::net::LocalListener;
use fe_ulib::prelude::*;
use fe_ulib::process::{self, Command, Stdio};
use fe_ulib::sync::mpsc;
use fe_ulib::{env, fs, path, poll::AsFd, shm::SharedMemory, term, thread};

fe_ulib::entry!(start);

fn start() -> i32 {
    let mut args = env::args();
    let program = args.next().unwrap_or_default();
    match args.next().as_deref() {
        Some(mode) if mode.starts_with("child:") => child(&mode[6..]),
        _ => {
            parent(&program);
            examples(&program);
            println!("runtime: all checks passed");
            0
        }
    }
}

/// Prints something of its own while it is being printed.
struct Chatty;

impl core::fmt::Display for Chatty {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        print!("[inner]");
        f.write_str("outer")
    }
}

fn child(mode: &str) -> i32 {
    match mode {
        "return" => {
            for i in 0..5000 {
                println!("line {i}");
            }
            print!("no newline at the end");
            3
        }
        "exit" => {
            print!("kept by exit");
            process::exit(5)
        }
        "panic" => {
            println!("before the panic");
            panic!("deliberate failure")
        }
        "endless" => loop {
            println!("y");
        },
        "nested" => {
            let out = stdout();
            let _held = out.lock();
            println!("{} {Chatty}", "held:");
            0
        }
        "order" => {
            println!("first");
            let status = Command::new("echo").arg("second").status();
            println!("third");
            i32::from(!status.is_ok_and(|s| s.success()))
        }
        "reverse" => {
            let mut lines: Vec<String> = stdin().lines().filter_map(Result::ok).collect();
            lines.reverse();
            for line in lines {
                println!("{line}");
            }
            0
        }
        // Panic with output waiting for a reader that has gone.
        "panic-closed" => {
            let _ = stdin().read_to_end(&mut Vec::new());
            print!("never read");
            panic!("deliberate")
        }
        // Another thread is printing just as the program ends.
        "exit-while-printing" => {
            print!("not lost");
            let (holding, held) = mpsc::channel();
            thread::spawn(move || {
                let out = stdout();
                let _held = out.lock();
                let _ = holding.send(());
                thread::sleep(Duration::from_millis(100));
            });
            i32::from(held.recv().is_err())
        }
        // The same stream under its number instead of by inheritance.
        "order-by-number" => {
            println!("first");
            // Nothing else is shared with the child.
            let status = Command::new("echo")
                .arg("second")
                .fd(1, &stdout())
                .stderr(Stdio::null())
                .status();
            println!("third");
            i32::from(!status.is_ok_and(|s| s.success()))
        }
        "local-name" => {
            let Some(dir) = env::args().nth(2) else {
                return 2;
            };
            env::set_var("FERRITE_RUNTIME", &dir);
            let Ok(_listener) = LocalListener::bind("ulib-runtime") else {
                return 1;
            };
            i32::from(!fs::exists(&path::join(&dir, "ulib-runtime")))
        }
        "raw-then-exit" => {
            let Ok(_raw) = term::RawMode::enable(&0) else {
                return 1;
            };
            process::exit(0)
        }
        "shm-then-exit" => {
            let Ok(memory) = SharedMemory::create(64) else {
                return 1;
            };
            println!("{}", memory.id());
            process::exit(0)
        }
        other => {
            eprintln!("unknown mode {other}");
            2
        }
    }
}

fn run(program: &str, mode: &str) -> process::Output {
    Command::new(program)
        .arg(format!("child:{mode}"))
        .output()
        .expect("cannot start the test program again")
}

fn parent(program: &str) {
    let out = run(program, "return");
    assert_eq!(out.status.code(), Some(3));
    let text = String::from_utf8(out.stdout).expect("not text");
    assert_eq!(text.lines().count(), 5001, "buffered output was lost");
    assert!(text.starts_with("line 0\n") && text.ends_with("line 4999\nno newline at the end"));

    let out = run(program, "exit");
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(out.stdout, b"kept by exit");

    let out = run(program, "panic");
    assert_eq!(out.status.code(), Some(101));
    assert_eq!(out.stdout, b"before the panic\n");
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains("deliberate failure"), "{message}");

    // The reader takes a little and goes away, as `head` does.
    let mut endless = Command::new(program)
        .arg("child:endless")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("cannot start");
    let mut reader = endless.stdout.take().expect("no pipe");
    let mut start = [0; 4];
    io::Read::read_exact(&mut reader, &mut start).expect("no output");
    assert_eq!(&start, b"y\ny\n");
    drop(reader);
    let out = endless.wait_with_output().expect("cannot wait");
    assert_eq!(out.status.code(), Some(141), "{}", out.status);
    assert_eq!(out.stderr, b"", "a broken pipe must be quiet");

    let out = run(program, "nested");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"held: [inner]outer\n");

    let out = run(program, "order");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"first\nsecond\nthird\n");

    let mut child = Command::new(program)
        .arg("child:panic-closed")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("cannot run");
    drop(child.stdout.take());
    drop(child.stdin.take());
    let status = child.wait().expect("cannot wait");
    assert_eq!(status.code(), Some(101), "a panic stays a panic");

    let out = run(program, "exit-while-printing");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"not lost");

    let out = run(program, "order-by-number");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"first\nsecond\nthird\n");

    let dir = path::join(&env::temp_dir(), &format!("ulib-name-{}", process::id()));
    let status = Command::new(program)
        .args(["child:local-name", &dir])
        .status()
        .expect("cannot run");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        status.success(),
        "FERRITE_RUNTIME set by the program was ignored"
    );

    let mut reverse = Command::new(program)
        .arg("child:reverse")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("cannot start");
    io::Write::write_all(&mut reverse.stdin.take().expect("no pipe"), b"a\nb\nc")
        .expect("cannot write");
    let out = reverse.wait_with_output().expect("cannot wait");
    assert_eq!(out.stdout, b"c\nb\na\n");

    // Output that cannot be written is an error, not a success.
    if fs::exists("/dev/full") {
        let full = fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .expect("cannot open /dev/full");
        let out = Command::new(program)
            .arg("child:nested")
            .stdout(full)
            .stderr(Stdio::piped())
            .spawn()
            .and_then(process::Child::wait_with_output)
            .expect("cannot run");
        assert_eq!(out.status.code(), Some(1));
        let message = String::from_utf8_lossy(&out.stderr);
        assert!(message.contains("write error: no space left"), "{message}");
    }

    let pty = term::Pty::open().expect("no pseudo terminal");
    let before = term::attributes(&pty.slave).expect("no modes");
    let status = Command::new(program)
        .arg("child:raw-then-exit")
        .stdin(Stdio::Fd(pty.slave.as_raw_fd()))
        .status()
        .expect("cannot run");
    assert!(status.success());
    assert_eq!(term::attributes(&pty.slave), Ok(before), "left in raw mode");

    let out = run(program, "shm-then-exit");
    assert!(out.status.success());
    let id: u64 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("no id");
    assert!(SharedMemory::open(id).is_err(), "shared memory left behind");
}

/// Cargo puts examples into `examples` somewhere above the test program. Where
/// exactly depends on its version.
fn examples(program: &str) {
    for (name, expected) in [("hello", "hello\n"), ("selftest", "memory: ok\n")] {
        let relative = path::join("examples", name);
        let mut above = path::parent(program);
        let example = loop {
            let Some(dir) = above else { break None };
            let candidate = path::join(dir, &relative);
            if fs::exists(&candidate) {
                break Some(candidate);
            }
            above = path::parent(dir);
        };
        let Some(example) = example else {
            println!("runtime: example {name} is not built, not run");
            continue;
        };
        // Its socket names must not meet those of another run.
        let sockets = path::join(&env::temp_dir(), &format!("ulib-rt-{}", process::id()));
        let out = Command::new(&example)
            .env("FERRITE_RUNTIME", &sockets)
            .output()
            .expect("cannot run the example");
        let _ = fs::remove_dir_all(&sockets);
        let text = String::from_utf8_lossy(&out.stdout);
        let errors = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{name}: {text}{errors}");
        assert!(text.starts_with(expected), "{name}: {text}");
        println!("runtime: example {name} passed");
    }
}
