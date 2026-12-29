//! Command-line control tool for the Ferrite OS display server.
//!
//! Drives a running compositor over the `fe-display` socket for scripting and
//! automated tests over SSH. Exit codes: 0 on success, 1 on runtime failure or
//! server error, 2 on invalid arguments.

#![no_std]
#![cfg_attr(target_os = "none", no_main)]

extern crate alloc;

use fe_abi::input::*;
use fe_display::keyboard::{Layout, Shortcut, ShortcutKey};
use fe_display::{
    BufferSpec, Connection, Event, Input, KeyAction, Request, WindowHandle, WindowInfo, socket_name,
};
use fe_image::{Image, PngCompression, encode_png};
use fe_theme::ThemeId;
use fe_ulib::prelude::*;
use fe_ulib::shm::SharedMemory;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, Result, env, eprintln, fs, println, thread};

const SYNC_TIMEOUT: Duration = Duration::from_secs(5);
const REQ_REQUEST_CLIPBOARD: u16 = 15;

enum Exit {
    Ok,
    Fail(String),
    Usage(String),
}

fn usage_text() -> &'static str {
    "Usage: uictl [--socket NAME] <command> [args...]\n\
     Commands:\n\
       shot FILE.png                Save screen capture as PNG\n\
       windows                      List open task windows\n\
       activate HANDLE|TITLE        Focus and raise a window\n\
       close HANDLE|TITLE           Request closing a window\n\
       move X Y                     Move pointer to screen position\n\
       click [X Y] [right|middle|double]\n\
                                    Click at position or current pointer\n\
       drag X1 Y1 X2 Y2 [STEPS]     Drag left button from (X1,Y1) to (X2,Y2)\n\
       key NAME                     Press shortcut or key name (e.g. Alt+F4, Super)\n\
       type TEXT                    Type UTF-8 text into focused window\n\
       wheel [DX] DY                Send scroll wheel delta\n\
       wait-window TITLE [SECONDS]  Wait for a window whose title matches TITLE\n\
       theme NAME                   Switch compositor theme\n\
       size                         Print screen WIDTHxHEIGHT"
}

fn run() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    match execute(&args) {
        Exit::Ok => 0,
        Exit::Fail(msg) => {
            if !msg.is_empty() {
                eprintln!("uictl: {msg}");
            }
            1
        }
        Exit::Usage(msg) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            2
        }
    }
}

fn execute(args: &[String]) -> Exit {
    if args.is_empty() {
        return Exit::Usage(usage_text().to_owned());
    }

    let mut idx = 0;
    let mut sock = socket_name();
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => {
                println!("{}", usage_text());
                return Exit::Ok;
            }
            "-V" | "--version" => {
                println!("uictl {}", env!("CARGO_PKG_VERSION"));
                return Exit::Ok;
            }
            "--socket" => {
                let Some(name) = args.get(idx + 1) else {
                    return Exit::Usage("uictl: --socket requires a name".to_owned());
                };
                sock = name.clone();
                idx += 2;
            }
            _ => break,
        }
    }

    let Some(cmd) = args.get(idx).map(String::as_str) else {
        return Exit::Usage(usage_text().to_owned());
    };
    let rest = &args[idx + 1..];

    // Parse and validate all pure command arguments before touching the socket.
    let parsed = match parse_command(cmd, rest) {
        Ok(p) => p,
        Err(msg) => return Exit::Usage(msg),
    };

    let mut conn = match Connection::connect_to(&sock, "org.ferrite.uictl", Duration::from_secs(5))
    {
        Ok(c) => c,
        Err(e) => return Exit::Fail(format!("cannot connect to '{sock}': {e}")),
    };

    match parsed {
        ParsedCmd::Size => {
            let s = conn.welcome().screen;
            println!("{}x{}", s.width, s.height);
            Exit::Ok
        }
        ParsedCmd::Shot(path) => cmd_shot(&mut conn, &path),
        ParsedCmd::Windows => cmd_windows(&mut conn),
        ParsedCmd::Activate(target) => cmd_window_action(&mut conn, &target, false),
        ParsedCmd::Close(target) => cmd_window_action(&mut conn, &target, true),
        ParsedCmd::Move(x, y) => cmd_move(&mut conn, x, y),
        ParsedCmd::Click { pos, button, count } => cmd_click(&mut conn, pos, button, count),
        ParsedCmd::Drag {
            x1,
            y1,
            x2,
            y2,
            steps,
        } => cmd_drag(&mut conn, x1, y1, x2, y2, steps),
        ParsedCmd::Key(key) => cmd_key(&mut conn, key),
        ParsedCmd::Type(text) => cmd_type(&mut conn, text),
        ParsedCmd::Wheel(dx, dy) => cmd_wheel(&mut conn, dx, dy),
        ParsedCmd::WaitWindow { needle, timeout_ms } => {
            cmd_wait_window(&mut conn, &needle, timeout_ms)
        }
        ParsedCmd::Theme(id) => cmd_theme(&mut conn, id),
    }
}

fn cmd_shot(conn: &mut Connection, path: &str) -> Exit {
    let screen = conn.welcome().screen;
    let count = screen.width as usize * screen.height as usize;
    let bytes = count * 4;
    let shm = match SharedMemory::create(bytes) {
        Ok(s) => s,
        Err(e) => return Exit::Fail(format!("shared memory allocation failed: {e}")),
    };
    let spec = BufferSpec {
        shm: shm.id(),
        width: screen.width,
        height: screen.height,
        stride_pixels: screen.width,
    };
    if let Err(e) = conn.send(&Request::Capture(spec)) {
        return Exit::Fail(format!("capture send failed: {e}"));
    }

    let deadline = Instant::now() + SYNC_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Exit::Fail("timed out waiting for capture".to_owned());
        }
        match conn.next_event(Some(left)) {
            Ok(Some(Event::ScreenDamage { .. })) => break,
            Ok(Some(Event::Error { message, code, .. })) => {
                return Exit::Fail(format!("capture refused ({code:?}): {message}"));
            }
            Ok(Some(_)) => {}
            Ok(None) => return Exit::Fail("timed out waiting for capture".to_owned()),
            Err(e) => return Exit::Fail(format!("capture failed: {e}")),
        }
    }

    let pixels = match shm.as_u32_slice().get(..count) {
        Some(slice) => slice.to_vec(),
        None => return Exit::Fail("capture buffer truncated".to_owned()),
    };
    let img = match Image::from_pixels(screen.width, screen.height, pixels) {
        Ok(img) => img,
        Err(e) => return Exit::Fail(format!("invalid image dimensions: {e}")),
    };
    let png = match encode_png(&img, PngCompression::Default) {
        Ok(b) => b,
        Err(e) => return Exit::Fail(format!("png encode failed: {e}")),
    };
    if let Err(e) = fs::write_atomic(path, &png) {
        return Exit::Fail(format!("failed to write '{path}': {e}"));
    }
    Exit::Ok
}

fn fetch_windows(conn: &mut Connection) -> core::result::Result<Vec<WindowInfo>, String> {
    conn.send(&Request::WatchWindows)
        .map_err(|e| format!("watch-windows send failed: {e}"))?;
    let deadline = Instant::now() + SYNC_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timed out waiting for window list".to_owned());
        }
        match conn.next_event(Some(left)) {
            Ok(Some(Event::WindowList { windows })) => return Ok(windows),
            Ok(Some(Event::Error { message, code, .. })) => {
                return Err(format!("server error ({code:?}): {message}"));
            }
            Ok(Some(_)) => {}
            Ok(None) => return Err("timed out waiting for window list".to_owned()),
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
}

fn cmd_windows(conn: &mut Connection) -> Exit {
    let list = match fetch_windows(conn) {
        Ok(w) => w,
        Err(msg) => return Exit::Fail(msg),
    };
    for w in list {
        let mut flags = Vec::new();
        if w.focused {
            flags.push("focused");
        }
        if w.state.maximized {
            flags.push("maximized");
        }
        if w.state.minimized {
            flags.push("minimized");
        }
        if w.state.fullscreen {
            flags.push("fullscreen");
        }
        let flag_str = if flags.is_empty() {
            "-".to_owned()
        } else {
            flags.join(",")
        };
        println!("{}\t{}\t{}\t{}", w.window, flag_str, w.app_id, w.title);
    }
    Exit::Ok
}

fn resolve_window(
    conn: &mut Connection,
    target: &str,
) -> core::result::Result<WindowHandle, String> {
    if let Ok(h) = target.parse::<u32>()
        && h != 0
    {
        return Ok(h);
    }
    let list = fetch_windows(conn)?;
    if let Some(exact) = list.iter().find(|w| w.title == target) {
        return Ok(exact.window);
    }
    let needle = target.to_lowercase();
    if let Some(sub) = list.iter().find(|w| {
        w.title.to_lowercase().contains(&needle) || w.app_id.to_lowercase().contains(&needle)
    }) {
        return Ok(sub.window);
    }
    Err(format!("no window matching '{target}'"))
}

fn cmd_window_action(conn: &mut Connection, target: &str, close: bool) -> Exit {
    let handle = match resolve_window(conn, target) {
        Ok(h) => h,
        Err(msg) => return Exit::Fail(msg),
    };
    let req = if close {
        Request::CloseWindow { window: handle }
    } else {
        Request::ActivateWindow { window: handle }
    };
    if let Err(e) = conn.send(&req) {
        return Exit::Fail(format!("request failed: {e}"));
    }
    sync_roundtrip(conn)
}

enum ParsedKey {
    Standalone(u16),
    Shortcut(Shortcut),
}

enum ParsedCmd {
    Size,
    Shot(String),
    Windows,
    Activate(String),
    Close(String),
    Move(i32, i32),
    Click {
        pos: Option<(i32, i32)>,
        button: u16,
        count: u32,
    },
    Drag {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        steps: i32,
    },
    Key(ParsedKey),
    Type(String),
    Wheel(i32, i32),
    WaitWindow {
        needle: String,
        timeout_ms: u64,
    },
    Theme(ThemeId),
}

fn parse_command(cmd: &str, rest: &[String]) -> core::result::Result<ParsedCmd, String> {
    match cmd {
        "shot" => {
            if rest.len() != 1 {
                return Err("usage: uictl shot FILE.png".to_owned());
            }
            Ok(ParsedCmd::Shot(rest[0].clone()))
        }
        "windows" => {
            if !rest.is_empty() {
                return Err("usage: uictl windows".to_owned());
            }
            Ok(ParsedCmd::Windows)
        }
        "size" => {
            if !rest.is_empty() {
                return Err("usage: uictl size".to_owned());
            }
            Ok(ParsedCmd::Size)
        }
        "activate" => {
            if rest.len() != 1 {
                return Err("usage: uictl activate ARG".to_owned());
            }
            Ok(ParsedCmd::Activate(rest[0].clone()))
        }
        "close" => {
            if rest.len() != 1 {
                return Err("usage: uictl close ARG".to_owned());
            }
            Ok(ParsedCmd::Close(rest[0].clone()))
        }
        "move" => {
            if rest.len() != 2 {
                return Err("usage: uictl move X Y".to_owned());
            }
            let (Ok(x), Ok(y)) = (rest[0].parse::<i32>(), rest[1].parse::<i32>()) else {
                return Err("usage: uictl move X Y (integer pixel coordinates)".to_owned());
            };
            Ok(ParsedCmd::Move(x, y))
        }
        "click" => {
            let mut pos: Option<(i32, i32)> = None;
            let mut button: u16 = BTN_LEFT;
            let mut count: u32 = 1;
            let mut i = 0;
            if rest.len() >= 2
                && let (Ok(x), Ok(y)) = (rest[0].parse::<i32>(), rest[1].parse::<i32>())
            {
                pos = Some((x, y));
                i = 2;
            }
            while i < rest.len() {
                match rest[i].to_lowercase().as_str() {
                    "left" => button = BTN_LEFT,
                    "right" => button = BTN_RIGHT,
                    "middle" => button = BTN_MIDDLE,
                    "double" => count = 2,
                    "triple" => count = 3,
                    other => {
                        return Err(format!(
                            "uictl click: unknown option '{other}' (expected [X Y] [left|right|middle|double])"
                        ));
                    }
                }
                i += 1;
            }
            Ok(ParsedCmd::Click { pos, button, count })
        }
        "drag" => {
            if !(4..=5).contains(&rest.len()) {
                return Err("usage: uictl drag X1 Y1 X2 Y2 [STEPS]".to_owned());
            }
            let (Ok(x1), Ok(y1), Ok(x2), Ok(y2)) = (
                rest[0].parse::<i32>(),
                rest[1].parse::<i32>(),
                rest[2].parse::<i32>(),
                rest[3].parse::<i32>(),
            ) else {
                return Err("usage: uictl drag X1 Y1 X2 Y2 [STEPS]".to_owned());
            };
            let steps = if let Some(s) = rest.get(4) {
                match s.parse::<i32>() {
                    Ok(v) if (1..=200).contains(&v) => v,
                    _ => return Err("uictl drag: STEPS must be in 1..=200".to_owned()),
                }
            } else {
                10
            };
            Ok(ParsedCmd::Drag {
                x1,
                y1,
                x2,
                y2,
                steps,
            })
        }
        "key" => {
            if rest.len() != 1 {
                return Err("usage: uictl key ARG".to_owned());
            }
            let trimmed = rest[0].trim();
            let standalone = match trimmed.to_lowercase().as_str() {
                "super" | "meta" | "win" => Some(KEY_LEFTMETA),
                "ctrl" | "control" => Some(KEY_LEFTCTRL),
                "alt" => Some(KEY_LEFTALT),
                "shift" => Some(KEY_LEFTSHIFT),
                _ => None,
            };
            if let Some(code) = standalone {
                Ok(ParsedCmd::Key(ParsedKey::Standalone(code)))
            } else {
                let sc = Shortcut::parse(trimmed)
                    .map_err(|_| format!("uictl key: invalid key name '{trimmed}'"))?;
                Ok(ParsedCmd::Key(ParsedKey::Shortcut(sc)))
            }
        }
        "type" => {
            if rest.is_empty() {
                return Err("usage: uictl type TEXT".to_owned());
            }
            Ok(ParsedCmd::Type(rest.join(" ")))
        }
        "wheel" => {
            if !(1..=2).contains(&rest.len()) {
                return Err("usage: uictl wheel [DX] DY".to_owned());
            }
            let (dx, dy) = if rest.len() == 1 {
                match rest[0].parse::<i32>() {
                    Ok(v) => (0, v),
                    Err(_) => return Err("usage: uictl wheel [DX] DY".to_owned()),
                }
            } else {
                match (rest[0].parse::<i32>(), rest[1].parse::<i32>()) {
                    (Ok(x), Ok(y)) => (x, y),
                    _ => return Err("usage: uictl wheel [DX] DY".to_owned()),
                }
            };
            Ok(ParsedCmd::Wheel(dx, dy))
        }
        "wait-window" => {
            if !(1..=2).contains(&rest.len()) {
                return Err("usage: uictl wait-window TITLE [SECONDS]".to_owned());
            }
            let timeout_ms: u64 = if let Some(sec_str) = rest.get(1) {
                match sec_str.parse::<f64>() {
                    Ok(s) if s.is_finite() && (0.0..=3600.0).contains(&s) => (s * 1000.0) as u64,
                    _ => return Err(format!("uictl wait-window: invalid timeout '{sec_str}'")),
                }
            } else {
                10_000
            };
            Ok(ParsedCmd::WaitWindow {
                needle: rest[0].clone(),
                timeout_ms,
            })
        }
        "theme" => {
            if rest.len() != 1 {
                return Err("usage: uictl theme ARG".to_owned());
            }
            let Some(id) = ThemeId::from_name(&rest[0]) else {
                let names: Vec<&str> = ThemeId::ALL.iter().map(|t| t.id()).collect();
                return Err(format!(
                    "uictl theme: unknown theme '{}' (available: {})",
                    rest[0],
                    names.join(", ")
                ));
            };
            Ok(ParsedCmd::Theme(id))
        }
        other => Err(format!(
            "uictl: unknown command '{other}'\n{}",
            usage_text()
        )),
    }
}

fn cmd_move(conn: &mut Connection, x: i32, y: i32) -> Exit {
    if let Err(e) = conn.send(&Request::Inject(Input::PointerMotion { x, y })) {
        return Exit::Fail(format!("move failed: {e}"));
    }
    sync_roundtrip(conn)
}

fn cmd_click(conn: &mut Connection, pos: Option<(i32, i32)>, button: u16, count: u32) -> Exit {
    if let Some((x, y)) = pos
        && let Err(e) = conn.send(&Request::Inject(Input::PointerMotion { x, y }))
    {
        return Exit::Fail(format!("click move failed: {e}"));
    }
    for _ in 0..count {
        if let Err(e) = conn.send(&Request::Inject(Input::Button {
            button,
            pressed: true,
        })) {
            return Exit::Fail(format!("click press failed: {e}"));
        }
        if let Err(e) = conn.send(&Request::Inject(Input::Button {
            button,
            pressed: false,
        })) {
            return Exit::Fail(format!("click release failed: {e}"));
        }
    }
    sync_roundtrip(conn)
}

fn cmd_drag(conn: &mut Connection, x1: i32, y1: i32, x2: i32, y2: i32, steps: i32) -> Exit {
    if let Err(e) = conn.send(&Request::Inject(Input::PointerMotion { x: x1, y: y1 })) {
        return Exit::Fail(format!("drag start move failed: {e}"));
    }
    if let Err(e) = conn.send(&Request::Inject(Input::Button {
        button: BTN_LEFT,
        pressed: true,
    })) {
        return Exit::Fail(format!("drag press failed: {e}"));
    }
    for step in 1..=steps {
        let x = (i64::from(x1)
            + (i64::from(x2) - i64::from(x1)) * i64::from(step) / i64::from(steps))
            as i32;
        let y = (i64::from(y1)
            + (i64::from(y2) - i64::from(y1)) * i64::from(step) / i64::from(steps))
            as i32;
        if let Err(e) = conn.send(&Request::Inject(Input::PointerMotion { x, y })) {
            return Exit::Fail(format!("drag motion failed: {e}"));
        }
        thread::sleep(Duration::from_millis(5));
    }
    if let Err(e) = conn.send(&Request::Inject(Input::Button {
        button: BTN_LEFT,
        pressed: false,
    })) {
        return Exit::Fail(format!("drag release failed: {e}"));
    }
    sync_roundtrip(conn)
}

fn cmd_key(conn: &mut Connection, key: ParsedKey) -> Exit {
    let shortcut = match key {
        ParsedKey::Standalone(code) => {
            if let Err(e) = send_key_tap(conn, code) {
                return Exit::Fail(format!("key inject failed: {e}"));
            }
            return sync_roundtrip(conn);
        }
        ParsedKey::Shortcut(sc) => sc,
    };

    let layout = Layout::from_name(&conn.welcome().keyboard).unwrap_or_default();
    let mut mods: Vec<u16> = Vec::new();
    if shortcut.ctrl {
        mods.push(KEY_LEFTCTRL);
    }
    if shortcut.alt {
        mods.push(KEY_LEFTALT);
    }
    if shortcut.meta {
        mods.push(KEY_LEFTMETA);
    }
    if shortcut.shift {
        mods.push(KEY_LEFTSHIFT);
    }

    let key_code = match shortcut.key {
        ShortcutKey::Code(c) => c,
        ShortcutKey::Char(ch) => match layout.find_char(ch) {
            Some(chord) => {
                if chord.shift && !mods.contains(&KEY_LEFTSHIFT) {
                    mods.push(KEY_LEFTSHIFT);
                }
                if chord.altgr && !mods.contains(&KEY_RIGHTALT) {
                    mods.push(KEY_RIGHTALT);
                }
                chord.code
            }
            None => {
                return Exit::Usage(format!(
                    "uictl key: character '{ch}' not in layout '{}'",
                    layout.name()
                ));
            }
        },
    };

    for &m in &mods {
        if let Err(e) = conn.send(&Request::Inject(Input::Key {
            code: m,
            action: KeyAction::Pressed,
        })) {
            return Exit::Fail(format!("key press failed: {e}"));
        }
    }
    if let Err(e) = send_key_tap(conn, key_code) {
        return Exit::Fail(format!("key press failed: {e}"));
    }
    for &m in mods.iter().rev() {
        if let Err(e) = conn.send(&Request::Inject(Input::Key {
            code: m,
            action: KeyAction::Released,
        })) {
            return Exit::Fail(format!("key release failed: {e}"));
        }
    }
    sync_roundtrip(conn)
}

fn send_key_tap(conn: &mut Connection, code: u16) -> Result<()> {
    conn.send(&Request::Inject(Input::Key {
        code,
        action: KeyAction::Pressed,
    }))?;
    conn.send(&Request::Inject(Input::Key {
        code,
        action: KeyAction::Released,
    }))
}

fn cmd_type(conn: &mut Connection, text: String) -> Exit {
    if let Err(e) = conn.send(&Request::Inject(Input::Text(text))) {
        return Exit::Fail(format!("type failed: {e}"));
    }
    sync_roundtrip(conn)
}

fn cmd_wheel(conn: &mut Connection, dx: i32, dy: i32) -> Exit {
    if let Err(e) = conn.send(&Request::Inject(Input::Wheel { dx, dy })) {
        return Exit::Fail(format!("wheel failed: {e}"));
    }
    sync_roundtrip(conn)
}

fn cmd_wait_window(conn: &mut Connection, needle: &str, timeout_ms: u64) -> Exit {
    if let Err(e) = conn.send(&Request::WatchWindows) {
        return Exit::Fail(format!("watch-windows failed: {e}"));
    }

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let matches = |info: &WindowInfo| {
        info.title == needle || info.title.contains(needle) || info.app_id == needle
    };

    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match conn.next_event(Some(left)) {
            Ok(Some(Event::WindowList { windows })) => {
                if let Some(w) = windows.iter().find(|w| matches(w)) {
                    println!("{}", w.window);
                    return Exit::Ok;
                }
            }
            Ok(Some(Event::WindowChanged(info))) => {
                if matches(&info) {
                    println!("{}", info.window);
                    return Exit::Ok;
                }
            }
            Ok(Some(Event::Error { message, code, .. })) => {
                return Exit::Fail(format!("server error ({code:?}): {message}"));
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                return Exit::Fail(format!("timed out waiting for window '{needle}'"));
            }
            Err(Errno::EINTR) => {}
            Err(e) => return Exit::Fail(format!("wait-window failed: {e}")),
        }
        if Instant::now() >= deadline {
            return Exit::Fail(format!("timed out waiting for window '{needle}'"));
        }
    }
}

fn cmd_theme(conn: &mut Connection, id: ThemeId) -> Exit {
    let mut app = conn.welcome().appearance.clone();
    app.theme = id.id().to_owned();
    if let Err(e) = conn.send(&Request::SetAppearance(app)) {
        return Exit::Fail(format!("set-appearance failed: {e}"));
    }
    let deadline = Instant::now() + SYNC_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Exit::Fail("timed out waiting for theme update".to_owned());
        }
        match conn.next_event(Some(left)) {
            Ok(Some(Event::AppearanceChanged(_))) => return Exit::Ok,
            Ok(Some(Event::Error { message, code, .. })) => {
                return Exit::Fail(format!("theme change refused ({code:?}): {message}"));
            }
            Ok(Some(_)) => {}
            Ok(None) => return Exit::Fail("timed out waiting for theme update".to_owned()),
            Err(e) => return Exit::Fail(format!("theme change failed: {e}")),
        }
    }
}

/// Performs a round-trip sync with the compositor so preceding one-way requests
/// have been processed and any server-side error is surfaced via exit code 1.
fn sync_roundtrip(conn: &mut Connection) -> Exit {
    if let Err(e) = conn.send(&Request::RequestClipboard) {
        return Exit::Fail(format!("sync failed: {e}"));
    }
    let deadline = Instant::now() + SYNC_TIMEOUT;
    let mut err_seen: Option<String> = None;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Exit::Fail(
                err_seen.unwrap_or_else(|| "timed out waiting for compositor".to_owned()),
            );
        }
        match conn.next_event(Some(left)) {
            Ok(Some(Event::Error {
                message,
                code,
                request,
                ..
            })) => {
                let msg = format!("server error ({code:?}): {message}");
                if request == REQ_REQUEST_CLIPBOARD {
                    return Exit::Fail(err_seen.unwrap_or(msg));
                }
                err_seen = Some(msg);
            }
            Ok(Some(Event::Clipboard { .. })) => {
                return match err_seen {
                    Some(msg) => Exit::Fail(msg),
                    None => Exit::Ok,
                };
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                return Exit::Fail(
                    err_seen.unwrap_or_else(|| "timed out waiting for compositor".to_owned()),
                );
            }
            Err(e) => return Exit::Fail(format!("sync failed: {e}")),
        }
    }
}

fe_ulib::entry!(run);
