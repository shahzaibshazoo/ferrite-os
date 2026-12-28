//! Checks the library on the machine it runs on. The host tests cannot run on
//! Ferrite, so this program does: run `selftest` there. It prints one line per
//! check and exits with 1 if any failed. It writes files below /tmp only, and
//! the screen check draws nothing.

#![no_std]
#![cfg_attr(not(test), no_main)]

use fe_ulib::display::{Framebuffer, InputDevice, InputEvent, Rect};
use fe_ulib::io::{self, Seek, SeekFrom};
use fe_ulib::net::{LocalListener, LocalStream, TcpListener, TcpStream, UdpSocket};
use fe_ulib::prelude::*;
use fe_ulib::process::{Command, Stdio};
use fe_ulib::sync::{Condvar, Mutex, OnceLock, RwLock, mpsc};
use fe_ulib::time::{Instant, SystemTime};
use fe_ulib::{Errno, Result, env, fs, poll, rand, shm, signal, sys, term, thread};

fe_ulib::entry!(main);

const DIR: &str = "/tmp/ulib-selftest";

type Check = fn(&str) -> Result<()>;

fn main() -> i32 {
    let mut args = env::args();
    let program = args.next().unwrap_or_default();
    if let Some(role) = args.next() {
        return child(&role);
    }
    let checks: [(&str, Check); 17] = [
        ("memory", memory),
        ("files", files),
        ("file details", details),
        ("threads", threads),
        ("locks", locks),
        ("pipes and poll", pipes),
        ("processes", processes),
        ("standard streams", streams),
        ("time", time),
        ("signals", signals),
        ("shared memory", shared),
        ("local sockets", local),
        ("loopback network", loopback),
        ("terminal", terminal),
        ("program on a terminal", session),
        ("system lists", system),
        ("screen and input", screen),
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

const LINE: &str = "abcdefghij klmnopqrst uvwxyz";

/// What the program does when a check starts it again.
fn child(role: &str) -> i32 {
    match role {
        "child" => {
            println!("{}", env::var("SELFTEST").unwrap_or_default());
            7
        }
        "panic" => {
            print!("kept");
            panic!("deliberate")
        }
        // Panic with output waiting for a reader that has gone.
        "panic-closed" => {
            let _ = io::stdin().read_to_end(&mut Vec::new());
            print!("never read");
            panic!("deliberate")
        }
        "shout" => {
            let threads: Vec<_> = (0..8)
                .map(|_| thread::spawn(|| (0..200).for_each(|_| println!("{LINE}"))))
                .collect();
            i32::from(threads.into_iter().any(|t| t.join().is_err()))
        }
        // Another thread is printing just as the program ends.
        "late" => {
            print!("late");
            let (holding, held) = mpsc::channel();
            thread::spawn(move || {
                let out = io::stdout();
                let _held = out.lock();
                let _ = holding.send(());
                thread::sleep(Duration::from_millis(100));
            });
            i32::from(held.recv().is_err())
        }
        "flood" => loop {
            println!("{LINE}");
        },
        "mirror" => {
            let mut all = Vec::new();
            let done = io::stdin().read_to_end(&mut all).is_ok()
                && io::stdout().write_all(&all).is_ok()
                && io::stderr().write_all(&all).is_ok();
            i32::from(!done)
        }
        "where" => {
            println!("{}", env::current_dir().unwrap_or_default());
            0
        }
        "sleep" => {
            thread::sleep(Duration::from_secs(60));
            0
        }
        "tty" => {
            let size = term::size(&io::stdin()).unwrap_or_default();
            let own = fs::File::open("/dev/tty").is_ok_and(|f| term::is_terminal(&f));
            println!("tty {}x{} {own}", size.cols, size.rows);
            0
        }
        _ => 2,
    }
}

/// A check that is not an error number. A failure says where it was.
#[track_caller]
fn require(ok: bool) -> Result<()> {
    if ok {
        return Ok(());
    }
    print!("line {}: ", core::panic::Location::caller().line());
    Err(Errno::EPROTO)
}

/// The laptop refuses some things that a program on Ferrite, running as root,
/// must be able to do.
fn refused_here(e: Errno) -> bool {
    !cfg!(target_os = "none")
        && matches!(
            e,
            Errno::ENODEV | Errno::EPERM | Errno::EACCES | Errno::EOPNOTSUPP
        )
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

fn details(_: &str) -> Result<()> {
    let a = format!("{DIR}/a");
    let b = format!("{DIR}/b");
    let c = format!("{DIR}/c");
    fs::write(&a, "abc")?;
    fs::hard_link(&a, &b)?;
    fs::rename(&b, &c)?;
    require(fs::metadata(&c)?.len() == 3 && !fs::exists(&b))?;
    require(fs::copy(&a, &b)? == 3 && fs::read(&b)? == b"abc")?;
    fs::set_permissions(&a, fs::Permissions::from_mode(0o640))?;
    require(fs::metadata(&a)?.permissions().mode() & 0o777 == 0o640)?;
    let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::set_times(&a, Some(then), Some(then))?;
    require(fs::metadata(&a)?.modified()? == then)?;
    let me = (fe_ulib::process::getuid(), fe_ulib::process::getgid());
    fs::chown(&a, Some(me.0), Some(me.1))?;
    let space = fs::statfs(DIR)?;
    require(space.total_bytes >= space.free_bytes && space.total_bytes > 0)?;
    require(fs::create_dir(DIR) == Err(Errno::EEXIST))?;
    require(fs::remove_dir(DIR) == Err(Errno::ENOTEMPTY))?;
    require(fs::read(&format!("{DIR}/none")) == Err(Errno::ENOENT))?;
    require(fs::read(&format!("{a}/x")) == Err(Errno::ENOTDIR))?;
    for path in [a, b, c] {
        fs::remove_file(&path)?;
    }
    Ok(())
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

fn locks(_: &str) -> Result<()> {
    let pair = Arc::new((Mutex::new(0u32), Condvar::new()));
    let lock = |m: &Mutex<u32>| *m.lock().unwrap_or_else(|e| e.into_inner());
    let guard = pair.0.lock().unwrap_or_else(|e| e.into_inner());
    let start = Instant::now();
    let (guard, waited) = pair
        .1
        .wait_timeout(guard, Duration::from_millis(30))
        .unwrap_or_else(|e| e.into_inner());
    require(waited.timed_out() && start.elapsed() >= Duration::from_millis(30))?;
    drop(guard);
    let other = pair.clone();
    let waiter = thread::Builder::new().spawn(move || {
        let mut value = other.0.lock().unwrap_or_else(|e| e.into_inner());
        while *value == 0 {
            value = other.1.wait(value).unwrap_or_else(|e| e.into_inner());
        }
        *value
    })?;
    thread::sleep(Duration::from_millis(10));
    *pair.0.lock().unwrap_or_else(|e| e.into_inner()) = 3;
    pair.1.notify_all();
    require(waiter.join().ok() == Some(3) && lock(&pair.0) == 3)?;

    let shared = Arc::new(RwLock::new(0u64));
    let writers: Vec<_> = (0..4)
        .map(|_| {
            let shared = shared.clone();
            thread::spawn(move || {
                for _ in 0..500 {
                    *shared.write().unwrap_or_else(|e| e.into_inner()) += 1;
                    let _ = *shared.read().unwrap_or_else(|e| e.into_inner());
                }
            })
        })
        .collect();
    for writer in writers {
        require(writer.join().is_ok())?;
    }
    require(*shared.read().unwrap_or_else(|e| e.into_inner()) == 2000)?;
    static ONCE: OnceLock<u32> = OnceLock::new();
    require(*ONCE.get_or_init(|| 4) == 4 && *ONCE.get_or_init(|| 5) == 4)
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
    require(out.status.code() == Some(101) && out.stdout == b"kept")?;
    require(String::from_utf8_lossy(&out.stderr).contains("deliberate"))?;
    let out = Command::new(program)
        .arg("where")
        .current_dir("/tmp")
        .output()?;
    require(out.stdout == b"/tmp\n")?;
    // More than a pipe holds in all three directions.
    let data = vec![b'm'; 300_000];
    let mut child = Command::new(program)
        .arg("mirror")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or(Errno::EBADF)?;
    let sent = data.clone();
    let feeder = thread::Builder::new().spawn(move || input.write_all(&sent))?;
    let out = child.wait_with_output()?;
    require(feeder.join().ok() == Some(Ok(())))?;
    require(out.status.success() && out.stdout == data && out.stderr == data)?;
    let mut sleeper = Command::new(program).arg("sleep").spawn()?;
    require(sleeper.try_wait()?.is_none())?;
    sleeper.kill()?;
    require(sleeper.wait()?.signal() == Some(signal::SIGKILL))?;
    let missing = Command::new("/no/such/program")
        .stdin(Stdio::null())
        .spawn();
    require(missing.err() == Some(Errno::ENOENT))
}

fn streams(program: &str) -> Result<()> {
    let out = Command::new(program).arg("shout").output()?;
    let text = String::from_utf8(out.stdout).map_err(|_| Errno::EINVAL)?;
    require(out.status.success() && text.lines().count() == 1600)?;
    require(text.lines().all(|line| line == LINE))?;
    let out = Command::new(program).arg("late").output()?;
    require(out.status.success() && out.stdout == b"late")?;
    let mut child = Command::new(program)
        .arg("flood")
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().ok_or(Errno::EBADF)?;
    out.read_exact(&mut [0; 4000])?;
    drop(out);
    require(child.wait()?.code() == Some(141))?;
    let mut child = Command::new(program)
        .arg("panic-closed")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    drop(child.stdout.take());
    drop(child.stdin.take());
    require(child.wait()?.code() == Some(101))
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
    require(LocalListener::bind("ulib-selftest").err() == Some(Errno::EADDRINUSE))?;
    // On Ferrite the refused server must not have knocked at the first one.
    if cfg!(target_os = "none") {
        listener.set_nonblocking(true)?;
        require(listener.accept().err() == Some(Errno::EAGAIN))?;
    }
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
    let outer = term::RawMode::enable(&pty.slave)?;
    let _raw = term::RawMode::enable(&pty.slave)?;
    // The terminal stays raw: one byte arrives without the end of a line.
    drop(outer);
    pty.master.write_all(b"z")?;
    require(poll::wait_readable(
        &pty.slave,
        Some(Duration::from_secs(2)),
    )?)?;
    let mut one = [0];
    pty.slave.read_exact(&mut one)?;
    require(one == *b"z" && term::is_terminal(&pty.slave))
}

/// What a terminal window and a login over the network do.
fn session(program: &str) -> Result<()> {
    let mut pty = term::Pty::open()?;
    let size = term::WinSize {
        cols: 91,
        rows: 33,
        ..term::WinSize::default()
    };
    term::set_size(&pty.slave, size)?;
    let mut child = Command::new(program)
        .arg("tty")
        .fd(0, &pty.slave)
        .fd(1, &pty.slave)
        .fd(2, &pty.slave)
        .new_session()
        .controlling_terminal(0)
        .spawn()?;
    let mut said = Vec::new();
    let mut byte = [0];
    while byte[0] != b'\n' {
        require(poll::wait_readable(
            &pty.master,
            Some(Duration::from_secs(5)),
        )?)?;
        pty.master.read_exact(&mut byte)?;
        said.push(byte[0]);
    }
    require(child.wait()?.success())?;
    require(said.starts_with(b"tty 91x33 true"))
}

fn system(_: &str) -> Result<()> {
    let info = sys::info()?;
    require(info.mem_total >= info.mem_free && info.mem_total > 0)?;
    let me = fe_ulib::process::id();
    require(sys::processes()?.iter().any(|p| p.pid as u32 == me))?;
    require(!sys::uname()?.sysname.is_empty())?;
    sys::hostname()?;
    match sys::kernel_log() {
        Ok(log) => require(!log.is_empty())?,
        Err(e) => require(refused_here(e))?,
    }
    require(!fe_ulib::net::interfaces()?.is_empty())?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    require(
        fe_ulib::net::socket_list()?
            .iter()
            .any(|s| s.local.port == port),
    )
}

fn screen(_: &str) -> Result<()> {
    match Framebuffer::open() {
        Ok(mut screen) => {
            let info = screen.info();
            let pixels = screen.map()?;
            require(pixels.len() as u64 * 4 == info.size)?;
            // Read and write back, so that nothing on the screen changes.
            pixels[0] = core::hint::black_box(pixels[0]);
            let all = Rect {
                x: 0,
                y: 0,
                w: info.width as i32,
                h: info.height as i32,
            };
            screen.flush(&[all])?;
            let again = screen.set_mode(info.width, info.height)?;
            require((again.width, again.height) == (info.width, info.height))?;
            require(screen.map()?.len() as u64 * 4 == again.size)?;
        }
        Err(e) => require(refused_here(e))?,
    }
    let listener = match InputDevice::open() {
        Ok(device) => device,
        Err(e) => return require(refused_here(e)),
    };
    listener.set_nonblocking(true)?;
    // A lone end of group, which changes nothing for whoever else listens.
    let mark = InputEvent {
        value: 0x5e1f,
        ..InputEvent::default()
    };
    InputDevice::open()?.inject(&[mark])?;
    let mut events = [InputEvent::default(); 8];
    let start = Instant::now();
    loop {
        match listener.read_events(&mut events) {
            Ok(n) => {
                if events[..n].iter().any(|e| e.value == mark.value) {
                    return Ok(());
                }
            }
            Err(Errno::EAGAIN) => thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(e),
        }
        require(start.elapsed() < Duration::from_secs(2))?;
    }
}
