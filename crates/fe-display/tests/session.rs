//! A client and a server talking over a real local socket and real shared
//! memory, through the laptop back end of `fe-ulib`.

use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use fe_display::keyboard::{Keyboard, Layout};
use fe_display::*;
use fe_ulib::abi::input::{BTN_LEFT, KEY_A};
use fe_ulib::io::{Read, Write};
use fe_ulib::net::LocalStream;
use fe_ulib::poll::{self, POLLERR, POLLHUP, POLLIN};
use fe_ulib::process::getuid;
use fe_ulib::shm::SharedMemory;
use fe_ulib::{Errno, Result};

const PATIENCE: Duration = Duration::from_secs(10);

/// A listener under a name that no other test or compositor uses, with its
/// socket below the target directory.
fn listener() -> (Listener, String) {
    let name = fresh_name();
    (Listener::bind(&name).unwrap(), name)
}

fn fresh_name() -> String {
    static DIRECTORY: Once = Once::new();
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    DIRECTORY.call_once(|| {
        let dir = format!("{}/rt", env!("CARGO_TARGET_TMPDIR"));
        // SAFETY: every test comes through here before it reads the
        // environment, and the `Once` holds the others back until it is set.
        unsafe { std::env::set_var("FERRITE_RUNTIME", dir) };
    });
    let n = NUMBER.fetch_add(1, Ordering::Relaxed);
    format!("d{}-{n}", std::process::id())
}

fn accept(listener: &Listener) -> ClientConn {
    let start = Instant::now();
    loop {
        if let Some(conn) = listener.accept().unwrap() {
            return conn;
        }
        assert!(start.elapsed() < PATIENCE, "nobody came");
        poll::wait_readable(listener, Some(Duration::from_millis(50))).unwrap();
    }
}

/// What a compositor's loop does for one client, until a request is there.
fn next(conn: &mut ClientConn, session: u32) -> Result<Request> {
    let start = Instant::now();
    loop {
        if let Some(request) = conn.next_request(session)? {
            return Ok(request);
        }
        conn.flush()?;
        assert!(start.elapsed() < PATIENCE, "no request came");
        let mut fds = [poll::pollfd(conn, conn.poll_events())];
        poll::poll(&mut fds, Some(Duration::from_millis(50))).unwrap();
        if fds[0].revents & (POLLIN | POLLHUP | POLLERR) != 0 {
            conn.read()?;
        }
    }
}

fn request(conn: &mut ClientConn) -> Request {
    next(conn, getuid()).unwrap()
}

/// Write out everything that is queued.
fn drain(conn: &mut ClientConn) {
    let start = Instant::now();
    while conn.queued_bytes() > 0 {
        assert!(start.elapsed() < PATIENCE, "the client does not read");
        poll::wait_writable(conn, Some(Duration::from_millis(50))).unwrap();
        conn.flush().unwrap();
    }
}

fn welcome() -> Event {
    Event::Welcome(Welcome {
        version: PROTOCOL_VERSION,
        screen: Size::new(1280, 720),
        appearance: Appearance::default(),
        keyboard: "us".into(),
    })
}

/// Accept a client and welcome it.
fn greet(listener: &Listener) -> ClientConn {
    let mut conn = accept(listener);
    assert!(matches!(request(&mut conn), Request::Hello { .. }));
    conn.send(&welcome()).unwrap();
    conn
}

fn event(conn: &mut Connection) -> Event {
    conn.next_event(Some(PATIENCE))
        .unwrap()
        .expect("no event came")
}

fn pattern(x: u32, y: u32) -> u32 {
    0xFF00_0000 | (y << 12) | x
}

#[test]
fn a_window_from_start_to_finish() {
    let (listener, name) = listener();
    let clipboard: String = "clipboard ".repeat(MAX_CLIPBOARD / 10);
    let sent = clipboard.clone();
    let client = thread::spawn(move || {
        let mut conn = Connection::connect_to(&name, "org.ferrite.test", PATIENCE).unwrap();
        assert_eq!(conn.welcome().screen, Size::new(1280, 720));
        assert_eq!(conn.welcome().keyboard, "us");

        let spec = WindowSpec::new(WindowKind::Normal, 300, 200, "Test");
        let window = conn.create_window(spec).unwrap();
        assert_ne!(window, conn.next_window_id());
        let mut buffer = WindowBuffer::new(window);
        let Event::Configure { width, height, .. } = event(&mut conn) else {
            panic!("no size");
        };
        buffer.resize(width, height).unwrap();
        assert_eq!(
            buffer.commit(&mut conn, &[]),
            Err(Errno::EINVAL),
            "nothing drawn"
        );

        let frame = buffer.frame().unwrap().unwrap();
        assert!(frame.fresh);
        assert_eq!((frame.width, frame.height), (300, 200));
        for (i, p) in frame.pixels.iter_mut().enumerate() {
            *p = pattern(i as u32 % 300, i as u32 / 300);
        }
        let first = buffer.commit(&mut conn, &[]).unwrap();
        // The buffer is the compositor's until it says so.
        assert!(buffer.is_pending());
        assert!(buffer.frame().unwrap().is_none());
        assert_eq!(buffer.commit(&mut conn, &[]), Err(Errno::EBUSY));
        let done = event(&mut conn);
        assert_eq!(
            done,
            Event::FrameDone {
                window,
                serial: first
            }
        );
        assert!(buffer.handle_event(&done));
        assert!(!buffer.handle_event(&done));

        // The second frame finds the first one still there.
        let frame = buffer.frame().unwrap().unwrap();
        assert!(!frame.fresh);
        assert_eq!(frame.pixels[301], pattern(1, 1));
        frame.pixels[0] = 0xFFFF_FFFF;
        let dirty = Rect {
            x: -5,
            y: 0,
            w: 6,
            h: 1,
        };
        buffer.commit(&mut conn, &[dirty]).unwrap();
        // A new size while the frame is pending waits for the next one.
        buffer.resize(500, 400).unwrap();
        assert!(buffer.frame().unwrap().is_none());
        assert!(buffer.handle_event(&event(&mut conn)));
        let frame = buffer.frame().unwrap().unwrap();
        assert!(frame.fresh);
        frame.pixels.fill(0xFF12_3456);
        buffer.commit(&mut conn, &[dirty]).unwrap();
        assert!(buffer.handle_event(&event(&mut conn)));

        assert_eq!(
            event(&mut conn),
            Event::Focus {
                window,
                focused: true
            }
        );
        assert!(matches!(
            event(&mut conn),
            Event::PointerMotion { x: 10, y: 20, .. }
        ));
        assert!(matches!(event(&mut conn), Event::Button { clicks: 1, .. }));
        let Event::Key { text, symbol, .. } = event(&mut conn) else {
            panic!("no key");
        };
        assert_eq!((text.as_str(), symbol), ("a", Some('a')));

        conn.send(&Request::SetClipboard { text: sent.clone() })
            .unwrap();
        conn.send(&Request::RequestClipboard).unwrap();
        let Event::Clipboard { text } = event(&mut conn) else {
            panic!("no clipboard");
        };
        assert_eq!(text, sent);

        assert!(matches!(event(&mut conn), Event::ScreenChanged { .. }));
        assert_eq!(conn.welcome().screen, Size::new(1920, 1080));
        assert!(matches!(event(&mut conn), Event::AppearanceChanged(_)));
        assert_eq!(conn.welcome().appearance.scale_percent, 150);
        assert_eq!(event(&mut conn), Event::CloseRequested { window });
        conn.send(&Request::Close { window }).unwrap();
    });

    let mut conn = accept(&listener);
    assert_eq!(conn.app_id(), "");
    assert!(!conn.may_manage(getuid() + 1) || getuid() == 0);
    assert_eq!(conn.peer_uid(), getuid());
    let Request::Hello { app_id, .. } = request(&mut conn) else {
        panic!("no greeting");
    };
    assert_eq!(app_id, "org.ferrite.test");
    assert_eq!(conn.app_id(), "org.ferrite.test");
    conn.send(&welcome()).unwrap();

    let Request::CreateWindow { window, spec } = request(&mut conn) else {
        panic!("no window");
    };
    assert_eq!(spec.title, "Test");
    let state = WindowState::default();
    let (width, height) = (spec.size.width, spec.size.height);
    conn.send(&Event::Configure {
        window,
        width,
        height,
        state,
    })
    .unwrap();

    let Request::Attach { buffer, .. } = request(&mut conn) else {
        panic!("no buffer");
    };
    let shown = ClientBuffer::open(&buffer).unwrap();
    let Request::Commit { serial, damage, .. } = request(&mut conn) else {
        panic!("no frame");
    };
    assert_eq!(
        damage,
        [Rect {
            x: 0,
            y: 0,
            w: 300,
            h: 200
        }]
    );
    assert_eq!(shown.row(0).unwrap()[299], pattern(299, 0));
    assert_eq!(shown.row(199).unwrap()[7], pattern(7, 199));
    assert!(shown.row(200).is_none());
    assert_eq!(shown.pixels().len(), 300 * 200);
    conn.send(&Event::FrameDone { window, serial }).unwrap();

    // No second attach for the same memory.
    let Request::Commit { serial, damage, .. } = request(&mut conn) else {
        panic!("no second frame");
    };
    assert_eq!(
        damage,
        [Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1
        }]
    );
    assert_eq!(shown.pixels()[0], 0xFFFF_FFFF);
    conn.send(&Event::FrameDone { window, serial }).unwrap();

    let Request::Attach { buffer, .. } = request(&mut conn) else {
        panic!("no new buffer");
    };
    assert_eq!((buffer.width, buffer.height), (500, 400));
    let larger = ClientBuffer::open(&buffer).unwrap();
    drop(shown);
    let Request::Commit { serial, damage, .. } = request(&mut conn) else {
        panic!("no third frame");
    };
    assert_eq!((damage[0].w, damage[0].h), (500, 400));
    assert!(larger.pixels().iter().all(|&p| p == 0xFF12_3456));
    conn.send(&Event::FrameDone { window, serial }).unwrap();

    conn.send(&Event::Focus {
        window,
        focused: true,
    })
    .unwrap();
    conn.send(&Event::PointerMotion {
        window,
        x: 10,
        y: 20,
    })
    .unwrap();
    let mut keyboard = Keyboard::new(Layout::Us);
    conn.send(&Event::Button {
        window,
        x: 10,
        y: 20,
        button: BTN_LEFT,
        pressed: true,
        clicks: 1,
        modifiers: keyboard.modifiers(),
    })
    .unwrap();
    let stroke = keyboard.handle(KEY_A, 1).unwrap();
    conn.send(&stroke.into_event(window)).unwrap();

    let Request::SetClipboard { text } = request(&mut conn) else {
        panic!("no clipboard");
    };
    assert_eq!(text, clipboard);
    assert_eq!(request(&mut conn), Request::RequestClipboard);
    conn.send(&Event::Clipboard { text }).unwrap();
    drain(&mut conn);
    conn.send(&Event::ScreenChanged {
        screen: Size::new(1920, 1080),
    })
    .unwrap();
    conn.send(&Event::AppearanceChanged(Appearance {
        scale_percent: 150,
        ..Appearance::default()
    }))
    .unwrap();
    conn.send(&Event::CloseRequested { window }).unwrap();
    assert_eq!(request(&mut conn), Request::Close { window });
    assert_eq!(next(&mut conn, getuid()), Err(Errno::ECONNRESET));
    // It stays dead.
    assert_eq!(conn.next_request(getuid()), Err(Errno::ECONNRESET));
    client.join().unwrap();
}

#[test]
fn privileged_requests_need_the_session_user() {
    if getuid() == 0 {
        eprintln!("not checked: root has all rights");
        return;
    }
    let (listener, name) = listener();
    let client = thread::spawn(move || {
        let mut conn = Connection::connect_to(&name, "org.ferrite.test", PATIENCE).unwrap();
        conn.send(&Request::WatchWindows).unwrap();
        let bar = WindowSpec::new(WindowKind::Bar, 100, 44, "");
        let window = conn.create_window(bar).unwrap();
        conn.send(&Request::Quit).unwrap();
        conn.send(&Request::Bell { window: None }).unwrap();
        for (refused, kind) in [
            (None, Request::WatchWindows.kind()),
            (Some(window), 2),
            (None, Request::Quit.kind()),
        ] {
            let Event::Error {
                window,
                code,
                request,
                ..
            } = event(&mut conn)
            else {
                panic!("not refused");
            };
            assert_eq!(
                (window, code, request),
                (refused, ErrorCode::PermissionDenied, kind)
            );
        }
        // The connection goes on, and the session user may.
        conn.send(&Request::WatchWindows).unwrap();
        assert!(matches!(event(&mut conn), Event::WindowList { .. }));
    });

    let other = getuid() + 1;
    let mut conn = accept(&listener);
    assert!(matches!(
        next(&mut conn, other).unwrap(),
        Request::Hello { .. }
    ));
    conn.send(&welcome()).unwrap();
    // The three privileged ones are answered and not handed out.
    assert_eq!(next(&mut conn, other), Ok(Request::Bell { window: None }));
    assert_eq!(next(&mut conn, getuid()), Ok(Request::WatchWindows));
    conn.send(&Event::WindowList {
        windows: Vec::new(),
    })
    .unwrap();
    client.join().unwrap();
}

/// A client that writes what it likes.
struct Raw(LocalStream);

impl Raw {
    fn connect(name: &str) -> Raw {
        let stream = LocalStream::connect(name).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        Raw(stream)
    }

    fn request(&mut self, request: &Request) {
        let mut bytes = Vec::new();
        request.encode(&mut bytes).unwrap();
        self.0.write_all(&bytes).unwrap();
    }

    /// Everything the server still sends, as events.
    fn events(mut self) -> Vec<Event> {
        let mut bytes = Vec::new();
        self.0.read_to_end(&mut bytes).unwrap();
        let mut events = Vec::new();
        let mut rest = &bytes[..];
        while !rest.is_empty() {
            let length = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
            let (message, after) = rest.split_at(HEADER_LEN + length);
            events.push(Event::decode(message).unwrap());
            rest = after;
        }
        events
    }
}

fn hello(version: u32) -> Request {
    Request::Hello {
        version,
        app_id: "raw".into(),
    }
}

#[test]
fn a_client_that_misbehaves_is_told_and_dropped() {
    let (listener, name) = listener();
    let expect = |act: &dyn Fn(&mut Raw), greeted: bool, errno: Errno, code: ErrorCode| {
        let mut raw = Raw::connect(&name);
        let mut conn = accept(&listener);
        act(&mut raw);
        if greeted {
            assert!(matches!(request(&mut conn), Request::Hello { .. }));
        }
        assert_eq!(next(&mut conn, getuid()), Err(errno));
        assert_eq!(conn.send(&welcome()), Err(errno));
        drop(conn);
        let events = raw.events();
        assert!(
            matches!(events[..], [Event::Error { code: c, .. }] if c == code),
            "{events:?}"
        );
    };
    let version = ErrorCode::Version;
    let protocol = ErrorCode::Protocol;
    expect(
        &|raw| raw.request(&hello(99)),
        false,
        Errno::EPROTONOSUPPORT,
        version,
    );
    expect(
        &|raw| raw.request(&Request::RequestClipboard),
        false,
        Errno::EPROTO,
        protocol,
    );
    expect(
        &|raw| {
            raw.request(&hello(PROTOCOL_VERSION));
            raw.request(&hello(PROTOCOL_VERSION));
        },
        true,
        Errno::EPROTO,
        protocol,
    );
    // A header that claims 1 GiB is refused without waiting for it.
    expect(
        &|raw| {
            let mut header = [0; HEADER_LEN];
            header[..4].copy_from_slice(&(1u32 << 30).to_le_bytes());
            header[4] = 14;
            raw.0.write_all(&header).unwrap();
        },
        false,
        Errno::EPROTO,
        protocol,
    );
    expect(
        &|raw| raw.0.write_all(&[0xAB; 40]).unwrap(),
        false,
        Errno::EPROTO,
        protocol,
    );
}

#[test]
fn what_a_client_sent_before_leaving_still_counts() {
    let (listener, name) = listener();
    let mut raw = Raw::connect(&name);
    raw.request(&hello(PROTOCOL_VERSION));
    raw.request(&Request::SetClipboard {
        text: "from a short lived program".into(),
    });
    drop(raw);
    let mut conn = accept(&listener);
    assert!(matches!(request(&mut conn), Request::Hello { .. }));
    // Nobody is there to take it, which is not the sender's fault.
    conn.send(&welcome()).unwrap();
    assert!(matches!(request(&mut conn), Request::SetClipboard { .. }));
    assert_eq!(next(&mut conn, getuid()), Err(Errno::ECONNRESET));
}

#[test]
fn a_flood_does_not_pile_up() {
    let (listener, name) = listener();
    let flood = thread::spawn(move || {
        let mut raw = Raw::connect(&name);
        raw.request(&hello(PROTOCOL_VERSION));
        let mut bells = Vec::new();
        for _ in 0..200_000 {
            Request::Bell { window: None }.encode(&mut bells).unwrap();
        }
        // Blocks while the server does not take it, and ends when the server
        // gives up the connection.
        raw.0.write_all(&bells)
    });
    let mut conn = accept(&listener);
    assert!(matches!(request(&mut conn), Request::Hello { .. }));
    // Read without taking requests out: it stops at the high water mark.
    let started = Instant::now();
    while conn.poll_events() & POLLIN != 0 {
        assert!(started.elapsed() < PATIENCE, "still asks for more");
        conn.read().unwrap();
        thread::yield_now();
    }
    // More calls take nothing further in.
    for _ in 0..100 {
        conn.read().unwrap();
    }
    assert!(conn.has_request());
    let mut taken = 0;
    while conn.next_request(getuid()).unwrap().is_some() {
        taken += 1;
    }
    // 128 KiB and the last read, at 12 bytes each.
    assert!(taken < (192 * 1024) / 12, "{taken}");
    assert_eq!(conn.poll_events() & POLLIN, POLLIN);
    while taken < 200_000 {
        assert_eq!(request(&mut conn), Request::Bell { window: None });
        taken += 1;
    }
    flood.join().unwrap().unwrap();
}

#[test]
fn a_client_that_does_not_read_is_given_up() {
    let (listener, name) = listener();
    let mut raw = Raw::connect(&name);
    raw.request(&hello(PROTOCOL_VERSION));
    let mut conn = greet(&listener);
    // Pointer positions replace each other, they never fill the queue.
    for x in 0..200_000 {
        conn.send(&Event::PointerMotion { window: 1, x, y: 0 })
            .unwrap();
    }
    assert!(conn.queued_bytes() < 64, "{}", conn.queued_bytes());
    assert_ne!(conn.poll_events() & fe_ulib::poll::POLLOUT, 0);

    let large = Event::Clipboard {
        text: "x".repeat(MAX_CLIPBOARD),
    };
    let mut accepted = 0;
    let end = loop {
        match conn.send(&large) {
            Ok(()) => accepted += 1,
            Err(e) => break e,
        }
        assert!(conn.queued_bytes() <= MAX_QUEUED_BYTES);
        assert!(accepted < 100, "no limit");
    };
    assert_eq!(end, Errno::ENOBUFS);
    assert!(accepted >= 3);
    assert_eq!(conn.queued_bytes(), 0);
    assert_eq!(next(&mut conn, getuid()), Err(Errno::ENOBUFS));
    drop(raw);
}

#[test]
fn a_client_that_stalls_is_given_up() {
    let (listener, name) = listener();
    let mut raw = Raw::connect(&name);
    raw.request(&hello(PROTOCOL_VERSION));
    let mut conn = greet(&listener);
    assert_eq!(conn.stalled_for(), Duration::ZERO);
    conn.set_stall_limit(Duration::from_millis(100));
    conn.send(&Event::Clipboard {
        text: "x".repeat(MAX_CLIPBOARD),
    })
    .unwrap();
    assert!(conn.queued_bytes() > 0, "the socket took everything");
    thread::sleep(Duration::from_millis(150));
    assert!(conn.stalled_for() >= Duration::from_millis(150));
    assert_eq!(conn.flush(), Err(Errno::ETIMEDOUT));
    drop(raw);
}

#[test]
fn events_keep_their_order_when_positions_are_merged() {
    let (listener, name) = listener();
    let client = thread::spawn(move || {
        let mut conn = Connection::connect_to(&name, "org.ferrite.test", PATIENCE).unwrap();
        // Let the server fill the socket first.
        thread::sleep(Duration::from_millis(300));
        assert!(matches!(event(&mut conn), Event::Clipboard { .. }));
        let mut seen = Vec::new();
        loop {
            match event(&mut conn) {
                Event::CloseRequested { .. } => return seen,
                e => seen.push(e),
            }
        }
    });
    let mut conn = greet(&listener);
    drain(&mut conn);
    conn.send(&Event::Clipboard {
        text: "x".repeat(MAX_CLIPBOARD),
    })
    .unwrap();
    assert!(conn.queued_bytes() > 0);
    let motion = |window, x| Event::PointerMotion { window, x, y: 0 };
    let leave = Event::PointerLeave { window: 1 };
    let configure = |width| Event::Configure {
        window: 1,
        width,
        height: 1,
        state: WindowState::default(),
    };
    for e in [
        motion(1, 1),
        motion(1, 2),
        leave.clone(),
        motion(1, 3),
        motion(2, 4),
        motion(2, 5),
        configure(10),
        configure(20),
        motion(2, 6),
        Event::CloseRequested { window: 1 },
    ] {
        conn.send(&e).unwrap();
    }
    drain(&mut conn);
    let seen = client.join().unwrap();
    assert_eq!(
        seen,
        [
            motion(1, 2),
            leave,
            motion(1, 3),
            motion(2, 5),
            configure(20),
            motion(2, 6),
        ]
    );
}

#[test]
fn a_refused_attach_still_waits_for_the_commit() {
    let (listener, name) = listener();
    let client = thread::spawn(move || {
        let mut conn = Connection::connect_to(&name, "org.ferrite.test", PATIENCE).unwrap();
        let mut buffer = WindowBuffer::new(1);
        buffer.resize(8, 8).unwrap();
        buffer.frame().unwrap().unwrap();
        buffer.commit(&mut conn, &[]).unwrap();
        // The error about the memory is not the answer to the commit.
        assert!(!buffer.handle_event(&event(&mut conn)));
        assert!(buffer.is_pending());
        assert!(buffer.handle_event(&event(&mut conn)));
        assert!(buffer.frame().unwrap().unwrap().fresh);
        buffer.commit(&mut conn, &[]).unwrap();
    });
    let mut conn = greet(&listener);
    let attach = request(&mut conn);
    let Request::Commit { window, serial, .. } = request(&mut conn) else {
        panic!("no frame");
    };
    conn.send_error(Some(1), ErrorCode::BadBuffer, attach.kind(), "cannot map")
        .unwrap();
    conn.send(&Event::FrameDone { window, serial }).unwrap();
    assert_eq!(request(&mut conn), attach);
    client.join().unwrap();
}

#[test]
fn merging_positions_does_not_hide_a_stall() {
    let (listener, name) = listener();
    let mut raw = Raw::connect(&name);
    raw.request(&hello(PROTOCOL_VERSION));
    let mut conn = greet(&listener);
    conn.set_stall_limit(Duration::from_millis(100));
    // Fill the socket with positions until one has to wait, alone in the
    // queue. The following ones replace it.
    let motion = Event::PointerMotion {
        window: 1,
        x: 1,
        y: 1,
    };
    while conn.queued_bytes() == 0 {
        conn.send(&motion).unwrap();
    }
    let started = Instant::now();
    let end = loop {
        if let Err(e) = conn.send(&motion) {
            break e;
        }
        assert!(started.elapsed() < Duration::from_secs(2), "never given up");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(end, Errno::ETIMEDOUT);
    drop(raw);
}

#[test]
fn a_refused_frame_frees_the_buffer() {
    let (listener, name) = listener();
    let client = thread::spawn(move || {
        let mut conn = Connection::connect_to(&name, "org.ferrite.test", PATIENCE).unwrap();
        let mut buffer = WindowBuffer::new(1);
        buffer.resize(8, 8).unwrap();
        buffer.frame().unwrap().unwrap();
        buffer.commit(&mut conn, &[]).unwrap();
        let error = event(&mut conn);
        // An error about another window is none of its business.
        assert!(!WindowBuffer::new(2).handle_event(&error));
        assert!(buffer.handle_event(&error));
        assert!(buffer.frame().unwrap().unwrap().fresh);
        buffer.commit(&mut conn, &[]).unwrap();
    });
    let mut conn = greet(&listener);
    let attach = request(&mut conn);
    let commit = request(&mut conn);
    conn.send_error(Some(1), ErrorCode::BadBuffer, commit.kind(), "cannot map")
        .unwrap();
    // The memory is announced again.
    assert_eq!(request(&mut conn), attach);
    assert!(matches!(request(&mut conn), Request::Commit { .. }));
    client.join().unwrap();
}

#[test]
fn connecting_waits_for_the_compositor() {
    let name = fresh_name();
    let started = Instant::now();
    assert_eq!(
        Connection::connect_to(&name, "a", Duration::from_millis(100)).err(),
        Some(Errno::ECONNREFUSED)
    );
    assert!(started.elapsed() >= Duration::from_millis(100));

    let server_name = name.clone();
    let server = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        let listener = Listener::bind(&server_name).unwrap();
        let mut conn = greet(&listener);
        assert_eq!(next(&mut conn, getuid()), Err(Errno::ECONNRESET));
    });
    let conn = Connection::connect_to(&name, "a", PATIENCE).unwrap();
    drop(conn);
    server.join().unwrap();
}

#[test]
fn a_silent_or_foreign_server_is_an_error() {
    let (listener, name) = listener();
    // Accepted by the kernel, never answered.
    let started = Instant::now();
    assert_eq!(
        Connection::connect_to(&name, "a", Duration::from_millis(10)).err(),
        Some(Errno::ETIMEDOUT)
    );
    assert!(started.elapsed() < PATIENCE);
    drop(accept(&listener));

    let client = thread::spawn(move || Connection::connect_to(&name, "a", PATIENCE).err());
    let mut conn = accept(&listener);
    request(&mut conn);
    conn.send_error(None, ErrorCode::Version, 1, "too old")
        .unwrap();
    assert_eq!(client.join().unwrap(), Some(Errno::EPROTONOSUPPORT));
}

#[test]
fn the_compositor_going_away_is_seen() {
    let (listener, name) = listener();
    let client = thread::spawn(move || {
        let mut conn = Connection::connect_to(&name, "a", PATIENCE).unwrap();
        // Nothing to report within the time, and nothing at once either.
        assert_eq!(conn.next_event(Some(Duration::ZERO)), Ok(None));
        let started = Instant::now();
        assert_eq!(conn.next_event(Some(Duration::from_millis(50))), Ok(None));
        assert!(started.elapsed() >= Duration::from_millis(50));
        conn.send(&Request::RequestClipboard).unwrap();
        // The last event arrives before the end does.
        assert_eq!(event(&mut conn), Event::Clipboard { text: "bye".into() });
        assert_eq!(conn.next_event(Some(PATIENCE)), Err(Errno::ECONNRESET));
        assert_eq!(conn.next_event(None), Err(Errno::ECONNRESET));
        let gone = conn.send(&Request::RequestClipboard);
        assert_eq!(gone, Err(Errno::EPIPE));
        assert_eq!(conn.send(&Request::RequestClipboard), gone);
    });
    let mut conn = greet(&listener);
    assert_eq!(request(&mut conn), Request::RequestClipboard);
    conn.send(&Event::Clipboard { text: "bye".into() }).unwrap();
    drop(conn);
    client.join().unwrap();
}

#[test]
fn a_capture_buffer_is_written_by_the_server() {
    let mut screen = SharedMemory::create(64 * 32 * 4).unwrap();
    let spec = BufferSpec {
        shm: screen.id(),
        width: 60,
        height: 32,
        stride_pixels: 64,
    };
    let mut theirs = ClientBuffer::open(&spec).unwrap();
    theirs.pixels_mut()[64 + 5] = 0xFFAA_BBCC;
    assert_eq!(screen.as_u32_mut_slice()[69], 0xFFAA_BBCC);
    assert_eq!(theirs.row(1).unwrap().len(), 60);
    assert_eq!(theirs.row(1).unwrap()[5], 0xFFAA_BBCC);

    // A buffer that claims more than the memory holds is refused.
    let too_tall = BufferSpec { height: 33, ..spec };
    // Far more than any rounding up to whole pages could cover.
    let far_too_tall = BufferSpec {
        height: 4000,
        ..spec
    };
    assert_eq!(ClientBuffer::open(&far_too_tall).err(), Some(Errno::EINVAL));
    assert_eq!(ClientBuffer::open(&too_tall).err(), Some(Errno::EINVAL));
    let unknown = BufferSpec { shm: 1, ..spec };
    assert_eq!(ClientBuffer::open(&unknown).err(), Some(Errno::ENOENT));
    let narrow = BufferSpec {
        stride_pixels: 59,
        ..spec
    };
    assert_eq!(ClientBuffer::open(&narrow).err(), Some(Errno::EINVAL));
}
