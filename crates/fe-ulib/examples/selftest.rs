//! Checks the library on the machine it runs on. The host tests cannot run on
//! Ferrite, so this program does: run `selftest` there. It prints one line per
//! check and exits with 1 if any failed. It writes below /tmp only.

#![no_std]
#![cfg_attr(not(test), no_main)]

use fe_ulib::io::{self, Seek, SeekFrom};
use fe_ulib::net::{LocalListener, LocalStream, TcpListener, TcpStream, UdpSocket};
use fe_ulib::prelude::*;
use fe_ulib::process::{Command, Stdio};
use fe_ulib::sync::{Mutex, mpsc};
use fe_ulib::time::{Instant, SystemTime};
use fe_ulib::{Errno, Result, env, fs, poll, rand, shm, signal, sys, term, thread};

fe_ulib::entry!(main);

const DIR: &str = "/tmp/ulib-selftest";

type Check = fn(&str) -> Result<()>;

fn main() -> i32 {
    let mut args = env::args();
    let program = args.next().unwrap_or_default();
    match args.next().as_deref() {
        Some("child") => {
            println!("{}", env::var("SELFTEST").unwrap_or_default());
            return 7;
        }
        Some("panic") => panic!("deliberate"),
        _ => {}
    }
    let checks: [(&str, Check); 11] = [
        ("memory", memory),
        ("files", files),
        ("threads", threads),
        ("pipes and poll", pipes),
        ("processes", processes),
        ("time", time),
        ("signals", signals),
        ("shared memory", shared),
        ("local sockets", local),
        ("loopback network", loopback),
        ("terminal and system", terminal),
    ];
    let mut failed = 0;
    for (name, check) in checks {
        print!("{name}: ");
        // Seen even if the check hangs or crashes.
        let _ = io::stdout().flush();
        match check(&program) {
            Ok(()) => println!("ok"),
            Err(e) => {
                println!("FAILED: {e}");
                failed += 1;
            }
        }
    }
    let _ = fs::remove_dir_all(DIR);
    i32::from(failed > 0)
}

/// A check that is not an error number.
fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Errno::EPROTO) }
}

fn memory(_: &str) -> Result<()> {
    let mut all: Vec<Vec<u8>> = Vec::new();
    for i in 0..2000usize {
        all.push(vec![i as u8; 1 + i * 37 % 70_000]);
        if i % 3 != 0 {
            all.swap_remove(i % all.len());
        }
    }
    require(all.iter().all(|v| v.iter().all(|&b| b == v[0])))
}

fn files(_: &str) -> Result<()> {
    let _ = fs::remove_dir_all(DIR);
    fs::create_dir_all(&format!("{DIR}/sub"))?;
    let path = format!("{DIR}/sub/file");
    fs::write_atomic(&path, "0123456789")?;
    require(fs::read_to_string(&path)? == "0123456789")?;
    let mut file = fs::File::open(&path)?;
    file.seek(SeekFrom::End(-3))?;
    let mut end = String::new();
    file.read_to_string(&mut end)?;
    require(end == "789" && file.metadata()?.len() == 10)?;
    fs::symlink("sub/file", &format!("{DIR}/link"))?;
    require(fs::canonicalize(&format!("{DIR}/link"))? == path)?;
    let mut names = Vec::new();
    for i in 0..300 {
        fs::write(&format!("{DIR}/sub/n{i}"), "")?;
    }
    for entry in fs::read_dir(&format!("{DIR}/sub"))? {
        names.push(entry?.file_name());
    }
    require(names.len() == 301)?;
    fs::remove_dir_all(DIR)?;
    require(!fs::exists(DIR))?;
    fs::create_dir_all(DIR)
}

fn threads(_: &str) -> Result<()> {
    let total = Arc::new(Mutex::new(0u64));
    let (tx, rx) = mpsc::sync_channel(4);
    let mut handles = Vec::new();
    for id in 0..16u64 {
        let total = total.clone();
        let tx = tx.clone();
        handles.push(thread::Builder::new().spawn(move || {
            for _ in 0..1000 {
                *total.lock().unwrap_or_else(|e| e.into_inner()) += 1;
            }
            // The send fails only if the check has given up already.
            let _ = tx.send(id);
        })?);
    }
    drop(tx);
    let sum: u64 = rx.iter().sum();
    for handle in handles {
        require(handle.join().is_ok())?;
    }
    require(sum == 120 && *total.lock().unwrap_or_else(|e| e.into_inner()) == 16_000)?;
    // Many short threads show whether their stacks are given back.
    for i in 0..500u32 {
        require(thread::Builder::new().spawn(move || i)?.join().ok() == Some(i))?;
    }
    Ok(())
}

fn pipes(_: &str) -> Result<()> {
    let (mut reader, mut writer) = io::pipe()?;
    require(!poll::wait_readable(
        &reader,
        Some(Duration::from_millis(20)),
    )?)?;
    let sender = thread::Builder::new().spawn(move || writer.write_all(&[5; 200_000]))?;
    let mut got = Vec::new();
    reader.read_to_end(&mut got)?;
    require(sender.join().ok() == Some(Ok(())))?;
    require(got.len() == 200_000 && got.iter().all(|&b| b == 5))?;
    let (reader, mut writer) = io::pipe()?;
    drop(reader);
    require(writer.write_all(b"x") == Err(Errno::EPIPE))
}

fn processes(program: &str) -> Result<()> {
    let out = Command::new(program)
        .arg("child")
        .env("SELFTEST", "passed on")
        .output()?;
    require(out.status.code() == Some(7) && out.stdout == b"passed on\n")?;
    let out = Command::new(program).arg("panic").output()?;
    require(out.status.code() == Some(101) && !out.stderr.is_empty())?;
    let missing = Command::new("/no/such/program")
        .stdin(Stdio::null())
        .spawn();
    require(missing.err() == Some(Errno::ENOENT))
}

fn time(_: &str) -> Result<()> {
    let start = Instant::now();
    thread::sleep(Duration::from_millis(50));
    let slept = start.elapsed();
    require(slept >= Duration::from_millis(50) && slept < Duration::from_secs(2))?;
    require(SystemTime::now() > SystemTime::UNIX_EPOCH)?;
    require(rand::u64() != rand::u64())
}

fn signals(_: &str) -> Result<()> {
    signal::notify(signal::SIGUSR1)?;
    fe_ulib::process::kill(fe_ulib::process::id() as i32, signal::SIGUSR1)?;
    let start = Instant::now();
    loop {
        if signal::take() == Some(signal::SIGUSR1) {
            break;
        }
        require(start.elapsed() < Duration::from_secs(2))?;
        thread::yield_now();
    }
    signal::default(signal::SIGUSR1)
}

fn shared(_: &str) -> Result<()> {
    let mut a = shm::SharedMemory::create(100_000)?;
    let b = shm::SharedMemory::open(a.id())?;
    a.as_mut_slice()[99_999] = 9;
    require(b.as_slice()[99_999] == 9)
}

fn local(_: &str) -> Result<()> {
    let listener = LocalListener::bind("ulib-selftest")?;
    let mut client = LocalStream::connect("ulib-selftest")?;
    let (mut server, _) = listener.accept()?;
    require(server.peer_uid()? == fe_ulib::process::getuid())?;
    client.write_all(b"hi")?;
    let mut two = [0; 2];
    server.read_exact(&mut two)?;
    require(&two == b"hi")?;
    server.set_read_timeout(Some(Duration::from_millis(20)))?;
    require(server.read(&mut two) == Err(Errno::EAGAIN))
}

fn loopback(_: &str) -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut client = TcpStream::connect_timeout(&listener.local_addr()?, Duration::from_secs(5))?;
    let (mut server, _) = listener.accept()?;
    client.write_all(b"over tcp")?;
    let mut got = [0; 8];
    server.read_exact(&mut got)?;
    require(&got == b"over tcp")?;
    let a = UdpSocket::bind("127.0.0.1:0")?;
    let b = UdpSocket::bind("127.0.0.1:0")?;
    b.set_read_timeout(Some(Duration::from_secs(5)))?;
    a.send_to(b"over udp", b.local_addr()?)?;
    require(b.recv_from(&mut got)? == (8, a.local_addr()?))
}

fn terminal(_: &str) -> Result<()> {
    let mut pty = term::Pty::open()?;
    {
        let _raw = term::RawMode::enable(&pty.slave)?;
        pty.master.write_all(b"z")?;
        let mut one = [0];
        pty.slave.read_exact(&mut one)?;
        require(one == *b"z")?;
    }
    require(sys::info()?.mem_total > 0 && !sys::processes()?.is_empty())?;
    require(!sys::uname()?.sysname.is_empty())
}
