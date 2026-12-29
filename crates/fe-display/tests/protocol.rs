//! Every message survives encoding and decoding, and bad input is refused
//! without a panic.

use fe_display::*;
use fe_ulib::Errno;

fn text(n: usize) -> String {
    "é".repeat(n / 2) + &"x".repeat(n % 2)
}

fn appearance() -> Appearance {
    Appearance {
        theme: "core-dark".into(),
        accent: "copper".into(),
        scale_percent: 125,
        reduce_motion: true,
        wallpaper: "/usr/share/wallpapers/strata".into(),
        font_size: 13,
        clock_24h: false,
    }
}

fn modifiers() -> Modifiers {
    Modifiers {
        shift: true,
        altgr: true,
        num_lock: true,
        ..Modifiers::NONE
    }
}

fn info(window: u32) -> WindowInfo {
    WindowInfo {
        window,
        title: "Terminal ~".into(),
        app_id: "org.ferrite.terminal".into(),
        icon: "terminal".into(),
        state: WindowState {
            maximized: true,
            fullscreen: true,
            ..WindowState::default()
        },
        focused: true,
    }
}

fn notification() -> Notification {
    Notification {
        title: "Disk".into(),
        body: "The stick can be removed.".into(),
        icon: "disk".into(),
        urgency: Urgency::Critical,
    }
}

fn rects() -> Vec<Rect> {
    vec![
        Rect {
            x: -3,
            y: 4,
            w: 5,
            h: 0,
        },
        Rect {
            x: i32::MIN,
            y: i32::MAX - 1,
            w: i32::MAX,
            h: 1,
        },
    ]
}

fn buffer() -> BufferSpec {
    BufferSpec {
        shm: 0x0123_4567_89AB_CDEF,
        width: 640,
        height: 480,
        stride_pixels: 704,
    }
}

fn requests() -> Vec<Request> {
    let window = 7;
    let mut spec = WindowSpec::new(WindowKind::Normal, 640, 480, "Files");
    spec.icon = "folder".into();
    spec.min_size = Size::new(200, 0);
    spec.max_size = Size::new(0, MAX_SIDE);
    let mut all = vec![
        Request::Hello {
            version: PROTOCOL_VERSION,
            app_id: "org.ferrite.files".into(),
        },
        Request::Attach {
            window,
            buffer: buffer(),
        },
        Request::Commit {
            window,
            serial: u32::MAX,
            damage: rects(),
        },
        Request::Commit {
            window,
            serial: 0,
            damage: Vec::new(),
        },
        Request::SetTitle {
            window,
            title: "Downloads".into(),
        },
        Request::Resize {
            window,
            width: 1,
            height: MAX_SIDE,
        },
        Request::Move {
            window,
            x: -10,
            y: 20,
        },
        Request::StartMove { window },
        Request::Raise { window },
        Request::Close { window },
        Request::SetClipboard {
            text: "copied".into(),
        },
        Request::RequestClipboard,
        Request::Notify(notification()),
        Request::SetOpaqueRegion {
            window,
            rects: rects(),
        },
        Request::Bell { window: None },
        Request::Bell { window: Some(3) },
        Request::WatchWindows,
        Request::ActivateWindow { window },
        Request::MinimiseWindow { window },
        Request::CloseWindow { window },
        Request::CloseNotification { id: 9 },
        Request::SetAppearance(appearance()),
        Request::SetAppearance(Appearance::default()),
        Request::SetLocked { locked: true },
        Request::Capture(buffer()),
        Request::SetKeyboardLayout { name: "de".into() },
        Request::Quit,
    ];
    all.push(Request::CreateWindow { window, spec });
    for kind in [
        WindowKind::Dialog { parent: 1 },
        WindowKind::Popup {
            parent: 1,
            x: -4,
            y: 30,
        },
        WindowKind::Desktop,
        WindowKind::Bar,
        WindowKind::Overlay,
        WindowKind::LockScreen,
        WindowKind::Notification,
    ] {
        all.push(Request::CreateWindow {
            window,
            spec: WindowSpec::new(kind, 10, 10, ""),
        });
    }
    for &state in StateRequest::ALL {
        all.push(Request::SetState { window, state });
    }
    for &edge in ResizeEdge::ALL {
        all.push(Request::StartResize { window, edge });
    }
    for &shape in PointerShape::ALL {
        all.push(Request::SetPointer { window, shape });
    }
    for &edge in ScreenEdge::ALL {
        all.push(Request::SetReserved {
            window,
            edge,
            size: 44,
        });
    }
    for input in [
        Input::PointerMotion { x: 1, y: 2 },
        Input::PointerDelta { dx: -1, dy: -2 },
        Input::Button {
            button: 0x110,
            pressed: true,
        },
        Input::Wheel { dx: 0, dy: -120 },
        Input::Key {
            code: 30,
            action: KeyAction::Repeated,
        },
        Input::Text("Grüße\n".into()),
    ] {
        all.push(Request::Inject(input));
    }
    all
}

fn events() -> Vec<Event> {
    let window = 5;
    let mut all = vec![
        Event::Welcome(Welcome {
            version: PROTOCOL_VERSION,
            screen: Size::new(1280, 720),
            appearance: appearance(),
            keyboard: "us".into(),
        }),
        Event::Configure {
            window,
            width: 800,
            height: 600,
            state: WindowState {
                minimized: true,
                resizing: true,
                ..WindowState::default()
            },
        },
        Event::FrameDone { window, serial: 12 },
        Event::Focus {
            window,
            focused: true,
        },
        Event::PointerEnter {
            window,
            x: -1,
            y: 0,
        },
        Event::PointerMotion {
            window,
            x: 100,
            y: 200,
        },
        Event::PointerLeave { window },
        Event::Button {
            window,
            x: 3,
            y: 4,
            button: 0x111,
            pressed: true,
            clicks: 2,
            modifiers: modifiers(),
        },
        Event::Wheel {
            window,
            x: 3,
            y: 4,
            dx: -15,
            dy: 120,
            modifiers: Modifiers::NONE,
        },
        Event::Key {
            window,
            code: 16,
            action: KeyAction::Pressed,
            modifiers: modifiers(),
            symbol: Some('q'),
            text: "@".into(),
        },
        Event::Key {
            window,
            code: 0,
            action: KeyAction::Released,
            modifiers: Modifiers::NONE,
            symbol: None,
            text: String::new(),
        },
        Event::CloseRequested { window },
        Event::PopupDismissed { window },
        Event::AppearanceChanged(appearance()),
        Event::ScreenChanged {
            screen: Size::new(1920, 1080),
        },
        Event::KeyboardChanged {
            layout: "tr".into(),
        },
        Event::Clipboard {
            text: "pasted ✓".into(),
        },
        Event::Clipboard {
            text: String::new(),
        },
        Event::WindowList {
            windows: vec![info(1), info(2)],
        },
        Event::WindowList {
            windows: Vec::new(),
        },
        Event::WindowChanged(info(3)),
        Event::WindowRemoved { window },
        Event::NotificationPosted {
            id: 4,
            app_id: "org.ferrite.files".into(),
            notification: notification(),
        },
        Event::NotificationClosed { id: 4 },
        Event::LockedChanged { locked: false },
        Event::ScreenDamage { rects: rects() },
        Event::Error {
            window: None,
            code: ErrorCode::Version,
            request: 1,
            message: "no".into(),
        },
    ];
    for &code in ErrorCode::ALL {
        all.push(Event::Error {
            window: Some(2),
            code,
            request: 4,
            message: String::new(),
        });
    }
    all
}

fn encoded_request(r: &Request) -> Vec<u8> {
    let mut out = Vec::new();
    r.encode(&mut out).unwrap_or_else(|e| panic!("{r:?}: {e}"));
    out
}

fn encoded_event(e: &Event) -> Vec<u8> {
    let mut out = Vec::new();
    e.encode(&mut out).unwrap_or_else(|x| panic!("{e:?}: {x}"));
    out
}

fn kind_of(message: &[u8]) -> u16 {
    u16::from_le_bytes([message[4], message[5]])
}

#[test]
fn every_request_round_trips() {
    let mut kinds = Vec::new();
    for r in requests() {
        let bytes = encoded_request(&r);
        assert_eq!(kind_of(&bytes), r.kind());
        assert_eq!(Request::decode(&bytes).as_ref(), Ok(&r), "{r:?}");
        kinds.push(r.kind());
    }
    kinds.sort();
    kinds.dedup();
    // A request that is added without a sample here shows up as a gap.
    assert_eq!(kinds, (1..=30).collect::<Vec<u16>>());
    assert_eq!(Request::decode(&with_kind(31)), Err(Errno::EPROTO));
    assert_eq!(Request::decode(&with_kind(0)), Err(Errno::EPROTO));
}

#[test]
fn every_event_round_trips() {
    let mut kinds = Vec::new();
    for e in events() {
        let bytes = encoded_event(&e);
        assert_eq!(Event::decode(&bytes).as_ref(), Ok(&e), "{e:?}");
        kinds.push(kind_of(&bytes));
    }
    kinds.sort();
    kinds.dedup();
    assert_eq!(kinds, (0x8001..=0x8018).collect::<Vec<u16>>());
    assert_eq!(Event::decode(&with_kind(0x8019)), Err(Errno::EPROTO));
    // A request is not an event and the other way round.
    let quit = encoded_request(&Request::Quit);
    assert_eq!(Event::decode(&quit), Err(Errno::EPROTO));
    let done = encoded_event(&events()[2]);
    assert_eq!(Request::decode(&done), Err(Errno::EPROTO));
}

fn with_kind(kind: u16) -> Vec<u8> {
    let mut m = vec![0; HEADER_LEN];
    m[4..6].copy_from_slice(&kind.to_le_bytes());
    m
}

/// Set the length field to match the bytes, so that the payload checks are
/// reached and not only the length check.
fn fix_length(message: &mut [u8]) {
    let n = (message.len() - HEADER_LEN) as u32;
    message[..4].copy_from_slice(&n.to_le_bytes());
}

fn all_messages() -> Vec<(bool, Vec<u8>)> {
    let requests = requests()
        .iter()
        .map(|r| (true, encoded_request(r)))
        .collect();
    let events: Vec<_> = events().iter().map(|e| (false, encoded_event(e))).collect();
    [requests, events].concat()
}

/// Decode, and if that works encode again: the bytes must come back, which
/// shows that nothing is ignored or read in two ways.
fn check(is_request: bool, message: &[u8]) -> bool {
    let mut again = Vec::new();
    if is_request {
        let Ok(r) = Request::decode(message) else {
            return false;
        };
        r.encode(&mut again)
            .unwrap_or_else(|e| panic!("{r:?}: {e}"));
    } else {
        let Ok(ev) = Event::decode(message) else {
            return false;
        };
        ev.encode(&mut again)
            .unwrap_or_else(|e| panic!("{ev:?}: {e}"));
    }
    assert_eq!(again, message);
    true
}

#[test]
fn cut_and_padded_messages_are_refused() {
    for (is_request, message) in all_messages() {
        for end in 0..message.len() {
            let mut cut = message[..end].to_vec();
            assert!(!check(is_request, &cut), "{end} of {message:?}");
            if end >= HEADER_LEN {
                fix_length(&mut cut);
                assert!(!check(is_request, &cut), "{end} of {message:?}");
            }
        }
        let mut long = message.clone();
        long.push(0);
        assert!(!check(is_request, &long));
        fix_length(&mut long);
        assert!(!check(is_request, &long), "{message:?}");
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn damaged_messages_never_panic() {
    let samples = all_messages();
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut accepted = 0;
    for _ in 0..200_000 {
        let (is_request, sample) = &samples[random.below(samples.len())];
        let mut m = sample.clone();
        for _ in 0..1 + random.below(4) {
            let at = random.below(m.len());
            match random.below(5) {
                0 => m[at] ^= 1 << random.below(8),
                1 => m[at] = random.next() as u8,
                // Extreme numbers where a length or a count may sit.
                2 => {
                    let end = m.len().min(at + 4);
                    m[at..end].fill(0xFF);
                }
                3 => {
                    m.truncate(at.max(HEADER_LEN));
                }
                _ => m.extend((0..random.below(20)).map(|_| random.next() as u8)),
            }
        }
        if random.below(4) != 0 {
            fix_length(&mut m);
        }
        accepted += u32::from(check(*is_request, &m));
    }
    // The mutations reach past the outer checks often enough to matter.
    assert!(accepted > 1000, "{accepted}");
}

#[test]
fn noise_never_panics() {
    let mut random = Random(1);
    let kinds: Vec<u16> = (1..=30).chain(0x8001..=0x8018).collect();
    for _ in 0..100_000 {
        let length = random.below(100);
        let mut m: Vec<u8> = (0..HEADER_LEN + length)
            .map(|_| random.next() as u8)
            .collect();
        let kind = kinds[random.below(kinds.len())];
        if random.below(10) != 0 {
            m[4..6].copy_from_slice(&kind.to_le_bytes());
            m[6..8].fill(0);
            fix_length(&mut m);
        }
        check(kind < 0x8000, &m);
    }
}

#[test]
fn limits_hold_on_both_sides() {
    // What is too long for the other side is not sent.
    let mut out = Vec::new();
    let big = Request::SetClipboard {
        text: text(MAX_CLIPBOARD + 1),
    };
    assert_eq!(big.encode(&mut out), Err(Errno::EMSGSIZE));
    assert!(out.is_empty());
    let exact = Request::SetClipboard {
        text: text(MAX_CLIPBOARD),
    };
    assert_eq!(Request::decode(&encoded_request(&exact)), Ok(exact));

    for bad in [
        Request::Hello {
            version: 1,
            app_id: String::new(),
        },
        Request::Hello {
            version: 1,
            app_id: "a\nb".into(),
        },
        Request::Raise { window: 0 },
        Request::Bell { window: Some(0) },
        Request::Resize {
            window: 1,
            width: 0,
            height: 5,
        },
        Request::Resize {
            window: 1,
            width: 5,
            height: MAX_SIDE + 1,
        },
        Request::Attach {
            window: 1,
            buffer: BufferSpec {
                stride_pixels: 639,
                ..buffer()
            },
        },
        Request::Commit {
            window: 1,
            serial: 1,
            damage: vec![Rect {
                x: 0,
                y: 0,
                w: -1,
                h: 1,
            }],
        },
        Request::Commit {
            window: 1,
            serial: 1,
            damage: vec![Rect {
                x: i32::MAX,
                y: 0,
                w: 1,
                h: 1,
            }],
        },
        Request::Commit {
            window: 1,
            serial: 1,
            damage: vec![Rect {
                x: 0,
                y: i32::MAX,
                w: 1,
                h: 1,
            }],
        },
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec {
                min_size: Size::new(400, 100),
                max_size: Size::new(200, 300),
                ..WindowSpec::new(WindowKind::Normal, 300, 200, "bad bounds")
            },
        },
        Request::CreateWindow {
            window: 7,
            spec: WindowSpec::new(WindowKind::Dialog { parent: 7 }, 200, 100, "self"),
        },
        Request::CreateWindow {
            window: 8,
            spec: WindowSpec::new(
                WindowKind::Popup {
                    parent: 8,
                    x: 0,
                    y: 0,
                },
                100,
                50,
                "self popup",
            ),
        },
        Request::SetAppearance(Appearance {
            scale_percent: 201,
            ..Appearance::default()
        }),
        Request::CreateWindow {
            window: 1,
            spec: WindowSpec::new(WindowKind::Dialog { parent: 0 }, 1, 1, ""),
        },
    ] {
        assert_eq!(bad.encode(&mut out), Err(Errno::EINVAL), "{bad:?}");
        assert!(out.is_empty());
    }
    let rect = Rect::default();
    let many = Request::Commit {
        window: 1,
        serial: 1,
        damage: vec![rect; MAX_RECTS + 1],
    };
    assert_eq!(many.encode(&mut out), Err(Errno::EMSGSIZE));
    let list = Event::WindowList {
        windows: vec![info(1); MAX_WINDOWS + 1],
    };
    assert_eq!(list.encode(&mut out), Err(Errno::EMSGSIZE));
}

#[test]
fn the_largest_window_list_fits() {
    let largest = WindowInfo {
        title: text(MAX_TITLE),
        app_id: text(MAX_APP_ID),
        icon: text(MAX_ICON),
        ..info(1)
    };
    let list = Event::WindowList {
        windows: vec![largest; MAX_WINDOWS],
    };
    assert_eq!(Event::decode(&encoded_event(&list)), Ok(list));
}

#[test]
fn long_texts_for_people_are_cut() {
    let r = Request::SetTitle {
        window: 1,
        title: text(MAX_TITLE + 100),
    };
    let Ok(Request::SetTitle { title, .. }) = Request::decode(&encoded_request(&r)) else {
        panic!("not a title");
    };
    assert_eq!(title, text(MAX_TITLE));
    let r = Request::Notify(Notification::new(&text(2000), &text(9000)));
    let Ok(Request::Notify(n)) = Request::decode(&encoded_request(&r)) else {
        panic!("not a notification");
    };
    assert_eq!((n.title.len(), n.body.len()), (MAX_TITLE, MAX_BODY));
}

#[test]
fn bytes_that_are_not_utf_8_are_refused() {
    let mut m = encoded_request(&Request::SetClipboard { text: "ab".into() });
    let n = m.len();
    m[n - 1] = 0xFF;
    assert_eq!(Request::decode(&m), Err(Errno::EPROTO));
}

#[test]
fn typed_text_arrives_in_pieces_with_enter_and_tab() {
    let long = "ü".repeat(MAX_KEY_TEXT);
    let text = format!("ab\n\u{7}c\t{long}\r");
    let events = Event::typed_text(3, &text, Modifiers::NONE);
    let mut got = Vec::new();
    for e in &events {
        // Each of them can be sent.
        assert_eq!(Event::decode(&encoded_event(e)).as_ref(), Ok(e));
        let Event::Key {
            window: 3,
            code,
            action,
            text,
            ..
        } = e
        else {
            panic!("{e:?}");
        };
        got.push((*code, *action, text.clone()));
    }
    let typed = |t: &str| (0, KeyAction::Pressed, t.to_owned());
    let down = |code| (code, KeyAction::Pressed, String::new());
    let up = |code| (code, KeyAction::Released, String::new());
    let half = "ü".repeat(MAX_KEY_TEXT / 2);
    assert_eq!(
        got,
        [
            typed("ab"),
            down(28),
            up(28),
            typed("c"),
            down(15),
            up(15),
            typed(&half),
            typed(&half),
        ]
    );
    assert!(Event::typed_text(3, "", Modifiers::NONE).is_empty());
}

#[test]
fn rights_are_asked_for_where_they_must_be() {
    let privileged: Vec<u16> = requests()
        .iter()
        .filter(|r| r.needs_rights())
        .map(Request::kind)
        .collect();
    // Windows of the desktop kinds, reserved space, and everything from the
    // window list on.
    let mut distinct = privileged.clone();
    distinct.sort();
    distinct.dedup();
    let mut expected = vec![2, 18];
    expected.extend(20..=30);
    assert_eq!(distinct, expected);
    assert_eq!(privileged.iter().filter(|&&k| k == 2).count(), 5);
}
