//! Terminals and job control.

use crate::raw::call;
use crate::{Check, check, ok};
use fe_abi::fs::{POLLHUP, POLLIN, POLLOUT};
use fe_abi::process::{SIGCONT, SIGHUP, SIGINT, SIGTTIN, SIGWINCH, WUNTRACED};
use fe_abi::tty::{IOCTL_GET_WINSIZE, IOCTL_SET_WINSIZE, Termios, WinSize};
use fe_abi::{Errno, nr};
use fe_ulib::poll::{self, pollfd};
use fe_ulib::prelude::*;
use fe_ulib::process::{self, Child, Command, Stdio};
use fe_ulib::term::{self, Pty, RawMode};
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{env, fs, signal, thread};

const SECOND: Duration = Duration::from_secs(1);

/// Reads from the master until the text ends with `end`.
fn shown(pty: &mut Pty, end: &str) -> Result<String, String> {
    let mut text = Vec::new();
    let start = Instant::now();
    while !text.ends_with(end.as_bytes()) {
        let left = (5 * SECOND).saturating_sub(start.elapsed());
        if !ok!(poll::wait_readable(&pty.master, Some(left))) {
            return Err(format!(
                "waited for {end:?}, got {:?}",
                String::from_utf8_lossy(&text)
            ));
        }
        let mut b = [0; 100];
        let n = ok!(pty.master.read(&mut b));
        text.extend_from_slice(&b[..n]);
    }
    Ok(String::from_utf8_lossy(&text).into_owned())
}

pub fn lines() -> Check {
    let mut pty = ok!(Pty::open());
    let name = ok!(pty.path());
    check!(name.starts_with("/dev/pts/") && fs::exists(&name), "{name}");
    check!(term::is_terminal(&pty.slave) && !term::is_terminal(&ok!(fs::File::open("/dev/null"))));
    // Typing with a correction. The program sees only the finished line.
    ok!(pty.master.write_all(b"helo\x7flo w"));
    check!(
        !ok!(poll::wait_readable(&pty.slave, Some(Duration::ZERO))),
        "half a line is readable"
    );
    ok!(pty.master.write_all(b"orld\r"));
    let mut buf = [0; 100];
    let n = ok!(pty.slave.read(&mut buf));
    check!(
        &buf[..n] == b"hello world\n",
        "{:?}",
        String::from_utf8_lossy(&buf[..n])
    );
    let echo = shown(&mut pty, "orld\r\n")?;
    check!(echo == "helo\x08 \x08lo world\r\n", "{echo:?}");
    // Output gets a carriage return.
    ok!(pty.slave.write_all(b"a\nb\n"));
    check!(shown(&mut pty, "b\r\n")? == "a\r\nb\r\n");
    // End of file.
    ok!(pty.master.write_all(&[4]));
    check!(pty.slave.read(&mut buf) == Ok(0));
    // Raw mode and back.
    {
        let _raw = ok!(RawMode::enable(&pty.slave));
        ok!(pty.master.write_all(b"\x03x"));
        ok!(pty.slave.read_exact(&mut buf[..2]));
        check!(&buf[..2] == b"\x03x");
    }
    check!(ok!(term::attributes(&pty.slave)) == Termios::default());
    let size = WinSize {
        rows: 50,
        cols: 132,
        xpixel: 0,
        ypixel: 0,
    };
    ok!(term::set_size(&pty.master, size));
    check!(ok!(term::size(&pty.slave)) == size);
    // A program that prints a lot waits for the reader, and nothing is lost.
    let mut out = ok!(pty.slave.try_clone());
    let writer = thread::spawn(move || {
        let line = [b'.'; 99];
        (0..2000).try_for_each(|_| out.write_all(&line).and_then(|()| out.write_all(b"\n")))
    });
    let mut left = 2000 * 101;
    let mut big = vec![0; 4096];
    while left > 0 {
        let n = ok!(pty.master.read(&mut big));
        check!(n <= left);
        left -= n;
    }
    ok!(ok!(writer.join().map_err(|_| "the writer panicked")));
    // The other end goes away.
    let Pty { mut master, slave } = pty;
    let mut p = [pollfd(&master, POLLIN | POLLOUT)];
    ok!(poll::poll(&mut p, Some(Duration::ZERO)));
    check!(p[0].revents == POLLOUT, "{:x}", p[0].revents);
    drop(slave);
    check!(master.read(&mut buf) == Err(Errno::EIO));
    ok!(poll::poll(&mut p, Some(Duration::ZERO)));
    check!(p[0].revents & POLLHUP != 0, "{:x}", p[0].revents);
    drop(master);
    check!(!fs::exists(&name), "{name} is still there");
    Ok(())
}

/// Starts this program again as the leader of a session on the terminal.
fn leader(pty: &Pty, what: &str) -> Result<Child, Errno> {
    let end = || pty.slave.try_clone().map(Stdio::from);
    Command::new(&env::args().next().unwrap_or_default())
        .arg(what)
        .stdin(end()?)
        .stdout(end()?)
        .stderr(end()?)
        .new_session()
        .controlling_terminal(0)
        .spawn()
}

/// Runs in the terminal. Starts a child in its own group, first in the background, then in front.
pub fn job_child() -> i32 {
    let run = || -> Check {
        let me = process::id() as i32;
        let mut tty = ok!(fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty"));
        check!(ok!(term::foreground(&tty)) == me);
        let program = env::args().next().unwrap_or_default();
        let mut child = ok!(Command::new(&program)
            .arg("child-reader")
            .process_group(0)
            .spawn());
        let pid = child.id() as i32;
        // It tries to read in the background and is stopped.
        let news = ok!(process::waitpid(pid, WUNTRACED));
        let stopped = news.and_then(|(_, s)| s.stopped_signal());
        check!(stopped == Some(SIGTTIN), "{news:?}");
        // Changing the foreground group from the leader, then it may go on.
        ok!(term::set_foreground(&tty, pid));
        ok!(process::kill(pid, SIGCONT));
        let status = ok!(child.wait());
        check!(status.signal() == Some(SIGINT), "{status:?}");
        // Back in front. This needs SIGTTOU to be ignored, as every shell does.
        ok!(signal::ignore(fe_abi::process::SIGTTOU));
        ok!(term::set_foreground(&tty, me));
        ok!(tty.write_all(b"done\n"));
        Ok(())
    };
    match run() {
        Ok(()) => 0,
        Err(e) => {
            println!("job child: {e}");
            1
        }
    }
}

/// Prints what it reads. Ends by Ctrl-C.
pub fn reader_child() -> i32 {
    let mut line = String::new();
    loop {
        line.clear();
        match io_line(&mut line) {
            Ok(0) => return 0,
            Ok(_) => print!("got {line}"),
            Err(Errno::EINTR) => {}
            Err(e) => {
                println!("reader: {e}");
                return 1;
            }
        }
    }
}

fn io_line(line: &mut String) -> Result<usize, Errno> {
    let mut b = [0; 200];
    let n = fe_ulib::io::stdin().read(&mut b)?;
    line.push_str(&String::from_utf8_lossy(&b[..n]));
    Ok(n)
}

pub fn jobs() -> Check {
    let mut pty = ok!(Pty::open());
    let mut child = ok!(leader(&pty, "child-job"));
    // Only answered once the reader is in front.
    ok!(pty.master.write_all(b"ping\r"));
    let text = shown(&mut pty, "got ping\r\n")?;
    check!(text.contains("ping\r\n"), "{text:?}");
    ok!(pty.master.write_all(b"\x03"));
    let text = shown(&mut pty, "done\r\n")?;
    check!(text.contains("^C"), "{text:?}");
    let status = ok!(child.wait());
    check!(status.code() == Some(0), "{status:?}");
    Ok(())
}

/// Waits for signals and says their numbers.
pub fn signal_child() -> i32 {
    for s in [SIGWINCH, SIGHUP] {
        if signal::notify(s).is_err() {
            return 1;
        }
    }
    let Ok(mut log) = fs::File::create("/tmp/ktest-signals") else {
        return 1;
    };
    println!("ready");
    loop {
        thread::sleep_interruptible(10 * SECOND).unwrap_or(());
        while let Some(s) = signal::take() {
            let _ = log.write_all(format!("{s}\n").as_bytes());
            if s == SIGHUP {
                return 7;
            }
        }
    }
}

pub fn hang_up() -> Check {
    let mut pty = ok!(Pty::open());
    let mut child = ok!(leader(&pty, "child-signals"));
    shown(&mut pty, "ready\r\n")?;
    ok!(term::set_size(
        &pty.master,
        WinSize {
            rows: 10,
            ..WinSize::default()
        }
    ));
    thread::sleep(Duration::from_millis(100));
    // The window is closed: everything that ran in it hears about it.
    drop(pty);
    let status = ok!(child.wait());
    check!(status.code() == Some(7), "{status:?}");
    let seen = ok!(fs::read_to_string("/tmp/ktest-signals"));
    check!(seen == format!("{SIGWINCH}\n{SIGHUP}\n"), "{seen:?}");
    ok!(fs::remove_file("/tmp/ktest-signals"));
    // Without a terminal of its own a program cannot open /dev/tty.
    let own = fs::File::open("/dev/tty").err();
    check!(own == Some(Errno::ENXIO), "{own:?}");
    Ok(())
}

/// Issue 6: IOCTL requires READ or WRITE on the descriptor, blocking flag-0 opens of /dev/pts.
pub fn ioctl_rights() -> Check {
    let pty = ok!(Pty::open());
    let path = ok!(pty.path());
    // Even as owner/root, opening with flags = 0 (neither READ nor WRITE) must fail IOCTL with EBADF.
    let fd = ok!(call(
        nr::OPEN,
        [path.as_ptr() as usize, path.len(), 0, 0, 0, 0]
    ));
    let mut ws = WinSize::default();
    let r_get = call(
        nr::IOCTL,
        [
            fd,
            IOCTL_GET_WINSIZE,
            &mut ws as *mut WinSize as usize,
            0,
            0,
            0,
        ],
    );
    let r_set = call(
        nr::IOCTL,
        [
            fd,
            IOCTL_SET_WINSIZE,
            &ws as *const WinSize as usize,
            0,
            0,
            0,
        ],
    );
    let _ = call(nr::CLOSE, [fd, 0, 0, 0, 0, 0]);
    check!(
        r_get == Err(Errno::EBADF),
        "flag-0 GET_WINSIZE gave {r_get:?}"
    );
    check!(
        r_set == Err(Errno::EBADF),
        "flag-0 SET_WINSIZE gave {r_set:?}"
    );

    // Another user can open mode-0600 /dev/pts/N with flags = 0, but IOCTL must fail with EBADF.
    let program = env::args().next().unwrap_or_default();
    let r = ok!(Command::new(&program)
        .args(["child-ioctl", &path])
        .uid(1234)
        .gid(1234)
        .status());
    check!(r.code() == Some(0), "non-root ioctl child failed: {r:?}");

    // A descriptor opened with READ|WRITE still works.
    let _ = ok!(term::size(&pty.slave));
    Ok(())
}

pub fn ioctl_child(path: &str) -> i32 {
    let Ok(fd) = call(nr::OPEN, [path.as_ptr() as usize, path.len(), 0, 0, 0, 0]) else {
        return 10;
    };
    let mut ws = WinSize {
        rows: 99,
        cols: 99,
        xpixel: 0,
        ypixel: 0,
    };
    let r_get = call(
        nr::IOCTL,
        [
            fd,
            IOCTL_GET_WINSIZE,
            &mut ws as *mut WinSize as usize,
            0,
            0,
            0,
        ],
    );
    let r_set = call(
        nr::IOCTL,
        [
            fd,
            IOCTL_SET_WINSIZE,
            &ws as *const WinSize as usize,
            0,
            0,
            0,
        ],
    );
    let _ = call(nr::CLOSE, [fd, 0, 0, 0, 0, 0]);
    if r_get != Err(Errno::EBADF) {
        return 11;
    }
    if r_set != Err(Errno::EBADF) {
        return 12;
    }
    0
}
