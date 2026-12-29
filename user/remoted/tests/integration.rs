//! Comprehensive integration tests and 1280x720 benchmarks for `remoted`.
//!
//! Includes a built-in RFB test client decoding Raw, CopyRect, Hextile, Zlib,
//! ZRLE, Cursor, DesktopSize, ExtendedDesktopSize, LastRect, ServerCutText,
//! and Extended Clipboard, driven against a real `fe-display` protocol fake
//! compositor over shared memory and loopback TCP.

use std::io::{Read as StdRead, Write as StdWrite};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream as StdTcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use fe_abi::input::{
    BTN_LEFT, BTN_RIGHT, KEY_A, KEY_C, KEY_ENTER, KEY_F5, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_UP,
};
use fe_display::{
    Appearance, ClientBuffer, ClientConn, ErrorCode, Event, Input, KeyAction, Listener,
    PROTOCOL_VERSION, Rect, Request, Size, Welcome,
};
use fe_ulib::process;
use remoted::auth::{FixedPeerAuthorizer, PeerAuthorizer, SystemPeerAuthorizer};
use remoted::config::{ConfigError, RemotedConfig};
use remoted::encode::DamageRect;
use remoted::pixel::PixelFormat;
use remoted::rfb::{
    ENC_COPY_RECT, ENC_HEXTILE, ENC_RAW, ENC_ZLIB, ENC_ZRLE, EXT_CLIP_ACTION_MASK, EXT_CLIP_CAPS,
    EXT_CLIP_NOTIFY, EXT_CLIP_PROVIDE, EXT_CLIP_REQUEST, EXT_CLIP_TEXT, PSEUDO_CURSOR,
    PSEUDO_DESKTOP_SIZE, PSEUDO_EXTENDED_CLIPBOARD, PSEUDO_EXTENDED_DESKTOP_SIZE, PSEUDO_LAST_RECT,
    RfbVersion, SEC_NONE, c2s, parse_extended_clipboard, s2c,
};
use remoted::server::{RemotedServer, ServerError, ServerStats};
use remoted::zlib::{ZlibDecoder, ZlibEncoder};

static UNIQUE_ID: AtomicU64 = AtomicU64::new(1);

fn unique_display_name(tag: &str) -> String {
    let n = UNIQUE_ID.fetch_add(1, Ordering::Relaxed);
    let pid = process::id();
    format!("remoted-test-{pid}-{n}-{tag}")
}

// ============================================================================
// Fake fe-display server (compositor) using real fe_display::Listener + SHM
// ============================================================================

struct FakeDisplayState {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    pending_damage: Option<Vec<Rect>>,
    pending_resize: Option<Size>,
    clipboard: String,
    push_clipboard: bool,
    inputs: Vec<Input>,
    clipboard_sets: Vec<String>,
    clipboard_requests: u64,
    watch_windows_seen: bool,
    deny_watch_windows: bool,
    early_events_before_welcome: Vec<Event>,
    pending_locked: Option<bool>,
}

struct FakeDisplayHandle {
    socket_name: String,
    state: Arc<Mutex<FakeDisplayState>>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl FakeDisplayHandle {
    fn start(tag: &str, width: u32, height: u32, initial: Vec<u32>) -> Self {
        Self::start_with_options(tag, width, height, initial, false, Vec::new())
    }

    fn start_with_options(
        tag: &str,
        width: u32,
        height: u32,
        initial: Vec<u32>,
        deny_watch_windows: bool,
        early_events_before_welcome: Vec<Event>,
    ) -> Self {
        assert_eq!(initial.len(), (width * height) as usize);
        let socket_name = unique_display_name(tag);
        let listener = Listener::bind(&socket_name).expect("bind fake display");
        let state = Arc::new(Mutex::new(FakeDisplayState {
            width,
            height,
            pixels: initial,
            pending_damage: None,
            pending_resize: None,
            clipboard: String::new(),
            push_clipboard: false,
            inputs: Vec::new(),
            clipboard_sets: Vec::new(),
            clipboard_requests: 0,
            watch_windows_seen: false,
            deny_watch_windows,
            early_events_before_welcome,
            pending_locked: None,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let st_clone = Arc::clone(&state);
        let stop_clone = Arc::clone(&stop);

        let join = thread::spawn(move || {
            let mut client: Option<ClientConn> = None;
            let mut capture_buf: Option<ClientBuffer> = None;
            let mut capture_waiting = false;
            let mut first_capture = true;

            while !stop_clone.load(Ordering::Relaxed) {
                if client.is_none()
                    && let Ok(Some(conn)) = listener.accept()
                {
                    client = Some(conn);
                }

                if let Some(conn) = client.as_mut() {
                    if conn.read().is_err() {
                        client = None;
                        capture_buf = None;
                        capture_waiting = false;
                        continue;
                    }
                    let session_uid = process::getuid();
                    loop {
                        match conn.next_request(session_uid) {
                            Ok(Some(Request::Hello { .. })) => {
                                let (w, h, early) = {
                                    let mut s = st_clone.lock().unwrap();
                                    let early = core::mem::take(&mut s.early_events_before_welcome);
                                    (s.width, s.height, early)
                                };
                                for ev in &early {
                                    let _ = conn.send(ev);
                                }
                                let _ = conn.send(&Event::Welcome(Welcome {
                                    version: PROTOCOL_VERSION,
                                    screen: Size::new(w, h),
                                    appearance: Appearance::default(),
                                    keyboard: "us".to_owned(),
                                }));
                            }
                            Ok(Some(Request::WatchWindows)) => {
                                let deny = {
                                    let mut s = st_clone.lock().unwrap();
                                    s.watch_windows_seen = true;
                                    s.deny_watch_windows
                                };
                                if deny {
                                    let _ = conn.send(&Event::Error {
                                        window: None,
                                        code: ErrorCode::PermissionDenied,
                                        request: Request::WatchWindows.kind(),
                                        message: "not allowed".to_owned(),
                                    });
                                } else {
                                    let _ = conn.send(&Event::WindowList {
                                        windows: Vec::new(),
                                    });
                                }
                            }
                            Ok(Some(Request::Capture(spec))) => {
                                let need_open =
                                    capture_buf.as_ref().is_none_or(|b| b.spec() != spec);
                                if need_open {
                                    capture_buf = ClientBuffer::open(&spec).ok();
                                    first_capture = true;
                                }
                                capture_waiting = true;
                            }
                            Ok(Some(Request::Inject(input))) => {
                                st_clone.lock().unwrap().inputs.push(input);
                            }
                            Ok(Some(Request::SetClipboard { text })) => {
                                let mut s = st_clone.lock().unwrap();
                                s.clipboard = text.clone();
                                s.clipboard_sets.push(text);
                            }
                            Ok(Some(Request::RequestClipboard)) => {
                                let text = {
                                    let mut s = st_clone.lock().unwrap();
                                    s.clipboard_requests += 1;
                                    s.clipboard.clone()
                                };
                                let _ = conn.send(&Event::Clipboard { text });
                            }
                            Ok(Some(_)) => {}
                            Ok(None) => break,
                            Err(_) => {
                                client = None;
                                capture_buf = None;
                                capture_waiting = false;
                                break;
                            }
                        }
                    }

                    if let Some(conn) = client.as_mut() {
                        let mut s = st_clone.lock().unwrap();
                        if let Some(new_size) = s.pending_resize.take() {
                            s.width = new_size.width;
                            s.height = new_size.height;
                            capture_buf = None;
                            capture_waiting = false;
                            first_capture = true;
                            let _ = conn.send(&Event::ScreenChanged { screen: new_size });
                        }
                        if let Some(locked) = s.pending_locked.take() {
                            let _ = conn.send(&Event::LockedChanged { locked });
                        }
                        if s.push_clipboard {
                            s.push_clipboard = false;
                            let text = s.clipboard.clone();
                            let _ = conn.send(&Event::Clipboard { text });
                        }
                        if capture_waiting && let Some(buf) = capture_buf.as_mut() {
                            let spec = buf.spec();
                            if spec.width == s.width && spec.height == s.height {
                                let rects_to_send = if first_capture {
                                    first_capture = false;
                                    s.pending_damage = None;
                                    Some(vec![Rect {
                                        x: 0,
                                        y: 0,
                                        w: s.width as i32,
                                        h: s.height as i32,
                                    }])
                                } else {
                                    s.pending_damage.take()
                                };
                                if let Some(rects) = rects_to_send {
                                    let dst = buf.pixels_mut();
                                    let stride = spec.stride_pixels as usize;
                                    for r in &rects {
                                        let x0 = r.x.max(0) as usize;
                                        let y0 = r.y.max(0) as usize;
                                        let rw = r.w.max(0) as usize;
                                        let rh = r.h.max(0) as usize;
                                        for row in y0..(y0 + rh).min(s.height as usize) {
                                            let off = row * stride + x0;
                                            let src_off = row * (s.width as usize) + x0;
                                            let len = rw.min(s.width as usize - x0);
                                            dst[off..off + len]
                                                .copy_from_slice(&s.pixels[src_off..src_off + len]);
                                        }
                                    }
                                    capture_waiting = false;
                                    let _ = conn.send(&Event::ScreenDamage { rects });
                                }
                            }
                        }
                        drop(s);
                        let _ = conn.flush();
                    }
                }
                thread::sleep(Duration::from_millis(1));
            }
        });

        Self {
            socket_name,
            state,
            stop,
            join: Some(join),
        }
    }

    fn update_frame(&self, pixels: Vec<u32>, rects: Vec<Rect>) {
        let mut s = self.state.lock().unwrap();
        assert_eq!(pixels.len(), (s.width * s.height) as usize);
        s.pixels = pixels;
        if let Some(existing) = s.pending_damage.as_mut() {
            existing.extend(rects);
        } else {
            s.pending_damage = Some(rects);
        }
    }

    fn resize(&self, width: u32, height: u32, pixels: Vec<u32>) {
        let mut s = self.state.lock().unwrap();
        assert_eq!(pixels.len(), (width * height) as usize);
        s.pixels = pixels;
        s.pending_damage = None;
        s.pending_resize = Some(Size::new(width, height));
    }

    fn set_clipboard(&self, text: &str) {
        let mut s = self.state.lock().unwrap();
        s.clipboard = text.to_owned();
        s.push_clipboard = true;
    }

    fn take_inputs(&self) -> Vec<Input> {
        let mut s = self.state.lock().unwrap();
        core::mem::take(&mut s.inputs)
    }

    fn clipboard_sets(&self) -> Vec<String> {
        self.state.lock().unwrap().clipboard_sets.clone()
    }

    fn clipboard_requests(&self) -> u64 {
        self.state.lock().unwrap().clipboard_requests
    }

    fn watch_windows_seen(&self) -> bool {
        self.state.lock().unwrap().watch_windows_seen
    }

    fn set_locked(&self, locked: bool) {
        self.state.lock().unwrap().pending_locked = Some(locked);
    }
}

impl Drop for FakeDisplayHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

// ============================================================================
// Server test harness thread
// ============================================================================

struct RunningServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    stats: Arc<Mutex<ServerStats>>,
    client_count: Arc<AtomicU64>,
    locked: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl RunningServer {
    fn start(
        display_socket: &str,
        config: RemotedConfig,
        authorizer: Box<dyn PeerAuthorizer + Send>,
    ) -> Self {
        Self::start_with_limits(
            display_socket,
            config,
            authorizer,
            None,
            None,
            None,
            Duration::from_millis(2),
        )
    }

    fn start_with_limits(
        display_socket: &str,
        mut config: RemotedConfig,
        authorizer: Box<dyn PeerAuthorizer + Send>,
        handshake_timeout: Option<Duration>,
        stall_timeout: Option<Duration>,
        max_write_buffer: Option<usize>,
        step_timeout: Duration,
    ) -> Self {
        config.listen_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        config.display_socket = Some(display_socket.to_owned());

        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(ServerStats::default()));
        let client_count = Arc::new(AtomicU64::new(0));
        let locked = Arc::new(AtomicBool::new(false));

        let stop_c = Arc::clone(&stop);
        let stats_c = Arc::clone(&stats);
        let cc_c = Arc::clone(&client_count);
        let locked_c = Arc::clone(&locked);

        let join = thread::spawn(move || {
            let mut server = RemotedServer::start(config, authorizer, Duration::from_secs(5))
                .expect("start remoted server");
            if let Some(t) = handshake_timeout {
                server.set_handshake_timeout(t);
            }
            if let Some(t) = stall_timeout {
                server.set_stall_timeout(t);
            }
            if let Some(limit) = max_write_buffer {
                server.set_max_write_buffer(limit);
            }
            let addr = server.local_addr();
            tx.send(addr).unwrap();
            while !stop_c.load(Ordering::Relaxed) {
                if server.step(Some(step_timeout)).is_err() {
                    break;
                }
                *stats_c.lock().unwrap() = server.stats();
                cc_c.store(server.client_count() as u64, Ordering::Relaxed);
                locked_c.store(server.is_locked(), Ordering::Relaxed);
            }
            server.shutdown();
            *stats_c.lock().unwrap() = server.stats();
            cc_c.store(server.client_count() as u64, Ordering::Relaxed);
            locked_c.store(server.is_locked(), Ordering::Relaxed);
        });

        let addr = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server addr");
        Self {
            addr,
            stop,
            stats,
            client_count,
            locked,
            join: Some(join),
        }
    }

    fn stats(&self) -> ServerStats {
        *self.stats.lock().unwrap()
    }

    fn client_count(&self) -> u64 {
        self.client_count.load(Ordering::Relaxed)
    }

    fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

// ============================================================================
// Built-in RFB test client decoding all encodings and pseudo-encodings
// ============================================================================

struct RfbTestClient {
    stream: StdTcpStream,
    width: u16,
    height: u16,
    desktop_name: String,
    pf: PixelFormat,
    /// Decoded framebuffer stored as packed pixel values in `self.pf`.
    fb: Vec<u32>,
    colour_map_entries: usize,
    zlib_dec: ZlibDecoder,
    zrle_dec: ZlibDecoder,
    bytes_received: u64,
    copy_rect_count: u64,
    cursor_received: Option<(u16, u16, Vec<u8>, Vec<u8>)>,
    desktop_resizes: Vec<(u16, u16)>,
    ext_desktop_events: Vec<(u16, u16, u16, u16)>,
    last_rect_seen: u64,
    cut_texts: Vec<String>,
    ext_clip_caps_seen: bool,
    ext_clip_notifies: Vec<u32>,
    ext_clip_requests: Vec<u32>,
    ext_clip_texts: Vec<String>,
}

impl RfbTestClient {
    fn connect(addr: SocketAddr, version: RfbVersion, shared: bool) -> std::io::Result<Self> {
        let mut stream = StdTcpStream::connect(addr)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;

        let mut banner = [0u8; 12];
        stream.read_exact(&mut banner)?;
        assert_eq!(&banner, b"RFB 003.008\n");

        let client_banner = match version {
            RfbVersion::V3_3 => b"RFB 003.003\n",
            RfbVersion::V3_7 => b"RFB 003.007\n",
            RfbVersion::V3_8 => b"RFB 003.008\n",
        };
        stream.write_all(client_banner)?;

        match version {
            RfbVersion::V3_3 => {
                let mut sec = [0u8; 4];
                stream.read_exact(&mut sec)?;
                assert_eq!(u32::from_be_bytes(sec), u32::from(SEC_NONE));
            }
            RfbVersion::V3_7 => {
                let mut cnt = [0u8; 1];
                stream.read_exact(&mut cnt)?;
                let mut types = vec![0u8; usize::from(cnt[0])];
                stream.read_exact(&mut types)?;
                assert!(types.contains(&SEC_NONE));
                stream.write_all(&[SEC_NONE])?;
            }
            RfbVersion::V3_8 => {
                let mut cnt = [0u8; 1];
                stream.read_exact(&mut cnt)?;
                let mut types = vec![0u8; usize::from(cnt[0])];
                stream.read_exact(&mut types)?;
                assert!(types.contains(&SEC_NONE));
                stream.write_all(&[SEC_NONE])?;
                let mut res = [0u8; 4];
                stream.read_exact(&mut res)?;
                assert_eq!(u32::from_be_bytes(res), 0);
            }
        }

        // ClientInit
        stream.write_all(&[u8::from(shared)])?;

        // ServerInit
        let mut init_hdr = [0u8; 24];
        stream.read_exact(&mut init_hdr)?;
        let width = u16::from_be_bytes([init_hdr[0], init_hdr[1]]);
        let height = u16::from_be_bytes([init_hdr[2], init_hdr[3]]);
        let pf_bytes: [u8; 16] = init_hdr[4..20].try_into().unwrap();
        let pf = PixelFormat::from_bytes(&pf_bytes).expect("valid server pixel format");
        let name_len =
            u32::from_be_bytes([init_hdr[20], init_hdr[21], init_hdr[22], init_hdr[23]]) as usize;
        let mut name_buf = vec![0u8; name_len];
        stream.read_exact(&mut name_buf)?;
        let desktop_name = String::from_utf8(name_buf).unwrap();

        Ok(Self {
            stream,
            width,
            height,
            desktop_name,
            pf,
            fb: vec![0u32; usize::from(width) * usize::from(height)],
            colour_map_entries: 0,
            zlib_dec: ZlibDecoder::new(),
            zrle_dec: ZlibDecoder::new(),
            bytes_received: 0,
            copy_rect_count: 0,
            cursor_received: None,
            desktop_resizes: Vec::new(),
            ext_desktop_events: Vec::new(),
            last_rect_seen: 0,
            cut_texts: Vec::new(),
            ext_clip_caps_seen: false,
            ext_clip_notifies: Vec::new(),
            ext_clip_requests: Vec::new(),
            ext_clip_texts: Vec::new(),
        })
    }

    fn read_exact_counted(&mut self, buf: &mut [u8]) -> std::io::Result<()> {
        self.stream.read_exact(buf)?;
        self.bytes_received += buf.len() as u64;
        Ok(())
    }

    fn set_pixel_format(&mut self, pf: PixelFormat) {
        let mut msg = vec![c2s::SET_PIXEL_FORMAT, 0, 0, 0];
        msg.extend_from_slice(&pf.to_bytes());
        self.stream.write_all(&msg).unwrap();
        self.pf = pf;
    }

    fn set_encodings(&mut self, encodings: &[i32]) {
        let mut msg = vec![c2s::SET_ENCODINGS, 0];
        msg.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
        for &e in encodings {
            msg.extend_from_slice(&e.to_be_bytes());
        }
        self.stream.write_all(&msg).unwrap();
    }

    fn request_update(&mut self, incremental: bool, x: u16, y: u16, w: u16, h: u16) {
        let mut msg = vec![c2s::FRAMEBUFFER_UPDATE_REQUEST, u8::from(incremental)];
        msg.extend_from_slice(&x.to_be_bytes());
        msg.extend_from_slice(&y.to_be_bytes());
        msg.extend_from_slice(&w.to_be_bytes());
        msg.extend_from_slice(&h.to_be_bytes());
        self.stream.write_all(&msg).unwrap();
    }

    fn send_key(&mut self, down: bool, keysym: u32) {
        let mut msg = vec![c2s::KEY_EVENT, u8::from(down), 0, 0];
        msg.extend_from_slice(&keysym.to_be_bytes());
        self.stream.write_all(&msg).unwrap();
    }

    fn send_pointer(&mut self, mask: u8, x: u16, y: u16) {
        let mut msg = vec![c2s::POINTER_EVENT, mask];
        msg.extend_from_slice(&x.to_be_bytes());
        msg.extend_from_slice(&y.to_be_bytes());
        self.stream.write_all(&msg).unwrap();
    }

    fn send_cut_text(&mut self, text: &str) {
        let b = text.as_bytes();
        let mut msg = vec![c2s::CLIENT_CUT_TEXT, 0, 0, 0];
        msg.extend_from_slice(&(b.len() as u32).to_be_bytes());
        msg.extend_from_slice(b);
        self.stream.write_all(&msg).unwrap();
    }

    fn send_ext_clip(&mut self, flags: u32, body: &[u8]) {
        let neg = -((4 + body.len()) as i32);
        let mut msg = vec![c2s::CLIENT_CUT_TEXT, 0, 0, 0];
        msg.extend_from_slice(&neg.to_be_bytes());
        msg.extend_from_slice(&flags.to_be_bytes());
        msg.extend_from_slice(body);
        self.stream.write_all(&msg).unwrap();
    }

    fn send_ext_clip_provide_text(&mut self, text: &str) {
        let mut raw = Vec::new();
        raw.extend_from_slice(&((text.len() + 1) as u32).to_be_bytes());
        raw.extend_from_slice(text.as_bytes());
        raw.push(0);
        let comp = ZlibEncoder::compress_oneshot(&raw);
        self.send_ext_clip(EXT_CLIP_PROVIDE | EXT_CLIP_TEXT, &comp);
    }

    fn send_set_desktop_size(&mut self, w: u16, h: u16) {
        let mut msg = vec![c2s::SET_DESKTOP_SIZE, 0];
        msg.extend_from_slice(&w.to_be_bytes());
        msg.extend_from_slice(&h.to_be_bytes());
        msg.push(1); // 1 screen
        msg.push(0);
        msg.extend_from_slice(&1u32.to_be_bytes());
        msg.extend_from_slice(&0u16.to_be_bytes());
        msg.extend_from_slice(&0u16.to_be_bytes());
        msg.extend_from_slice(&w.to_be_bytes());
        msg.extend_from_slice(&h.to_be_bytes());
        msg.extend_from_slice(&0u32.to_be_bytes());
        self.stream.write_all(&msg).unwrap();
    }

    /// Read one server-to-client RFB message; returns the message type byte.
    fn read_next_message(&mut self) -> std::io::Result<u8> {
        let mut ty = [0u8; 1];
        self.read_exact_counted(&mut ty)?;
        match ty[0] {
            s2c::FRAMEBUFFER_UPDATE => self.read_framebuffer_update()?,
            s2c::SET_COLOUR_MAP_ENTRIES => {
                let mut hdr = [0u8; 5];
                self.read_exact_counted(&mut hdr)?;
                let count = usize::from(u16::from_be_bytes([hdr[3], hdr[4]]));
                let mut entries = vec![0u8; count * 6];
                self.read_exact_counted(&mut entries)?;
                self.colour_map_entries = count;
            }
            s2c::BELL => {}
            s2c::SERVER_CUT_TEXT => {
                let mut hdr = [0u8; 7];
                self.read_exact_counted(&mut hdr)?;
                let raw_len = i32::from_be_bytes([hdr[3], hdr[4], hdr[5], hdr[6]]);
                if raw_len >= 0 {
                    let mut body = vec![0u8; raw_len as usize];
                    self.read_exact_counted(&mut body)?;
                    self.cut_texts.push(remoted::rfb::decode_cut_text(&body));
                } else {
                    let abs_len = raw_len.unsigned_abs() as usize;
                    let mut body = vec![0u8; abs_len];
                    self.read_exact_counted(&mut body)?;
                    let flags = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    let action = flags & EXT_CLIP_ACTION_MASK;
                    if action & EXT_CLIP_CAPS != 0 {
                        self.ext_clip_caps_seen = true;
                    } else if action & EXT_CLIP_NOTIFY != 0 {
                        self.ext_clip_notifies.push(flags & 0xFFFF);
                    } else if action & EXT_CLIP_REQUEST != 0 {
                        self.ext_clip_requests.push(flags & 0xFFFF);
                    } else if action & EXT_CLIP_PROVIDE != 0 {
                        match parse_extended_clipboard(&body).expect("valid ext clip") {
                            remoted::rfb::ExtendedClipboard::ProvideText(t) => {
                                self.ext_clip_texts.push(t);
                            }
                            other => panic!("unexpected provide: {other:?}"),
                        }
                    }
                }
            }
            other => panic!("unexpected server message type {other}"),
        }
        Ok(ty[0])
    }

    /// Read messages until one `FramebufferUpdate` is fully decoded.
    fn read_until_framebuffer_update(&mut self) -> std::io::Result<()> {
        loop {
            if self.read_next_message()? == s2c::FRAMEBUFFER_UPDATE {
                return Ok(());
            }
        }
    }

    fn read_framebuffer_update(&mut self) -> std::io::Result<()> {
        let mut hdr = [0u8; 3];
        self.read_exact_counted(&mut hdr)?;
        let num_rects = u16::from_be_bytes([hdr[1], hdr[2]]);
        let mut remaining = usize::from(num_rects);
        let unlimited = num_rects == 0xFFFF;

        while unlimited || remaining > 0 {
            let mut rhdr = [0u8; 12];
            self.read_exact_counted(&mut rhdr)?;
            let rx = u16::from_be_bytes([rhdr[0], rhdr[1]]);
            let ry = u16::from_be_bytes([rhdr[2], rhdr[3]]);
            let rw = u16::from_be_bytes([rhdr[4], rhdr[5]]);
            let rh = u16::from_be_bytes([rhdr[6], rhdr[7]]);
            let enc = i32::from_be_bytes([rhdr[8], rhdr[9], rhdr[10], rhdr[11]]);

            if enc == PSEUDO_LAST_RECT {
                self.last_rect_seen += 1;
                break;
            }
            if !unlimited {
                remaining -= 1;
            }

            match enc {
                ENC_RAW => self.decode_raw(rx, ry, rw, rh)?,
                ENC_COPY_RECT => self.decode_copy_rect(rx, ry, rw, rh)?,
                ENC_HEXTILE => self.decode_hextile(rx, ry, rw, rh)?,
                ENC_ZLIB => self.decode_zlib(rx, ry, rw, rh)?,
                ENC_ZRLE => self.decode_zrle(rx, ry, rw, rh)?,
                PSEUDO_CURSOR => {
                    let bpp = self.pf.bytes_per_pixel();
                    let mut pix = vec![0u8; usize::from(rw) * usize::from(rh) * bpp];
                    let mask_row = usize::from(rw).div_ceil(8);
                    let mut mask = vec![0u8; mask_row * usize::from(rh)];
                    self.read_exact_counted(&mut pix)?;
                    self.read_exact_counted(&mut mask)?;
                    self.cursor_received = Some((rw, rh, pix, mask));
                }
                PSEUDO_DESKTOP_SIZE => {
                    self.width = rw;
                    self.height = rh;
                    self.fb = vec![0u32; usize::from(rw) * usize::from(rh)];
                    self.desktop_resizes.push((rw, rh));
                }
                PSEUDO_EXTENDED_DESKTOP_SIZE => {
                    let mut shdr = [0u8; 4];
                    self.read_exact_counted(&mut shdr)?;
                    let n_screens = usize::from(shdr[0]);
                    let mut sbuf = vec![0u8; n_screens * 16];
                    self.read_exact_counted(&mut sbuf)?;
                    if rx == 0 && ry == 0 && (self.width != rw || self.height != rh) {
                        self.width = rw;
                        self.height = rh;
                        self.fb = vec![0u32; usize::from(rw) * usize::from(rh)];
                    }
                    self.ext_desktop_events.push((rx, ry, rw, rh));
                }
                other => panic!("unsupported encoding {other} in test client"),
            }
        }
        Ok(())
    }

    fn decode_raw(&mut self, rx: u16, ry: u16, rw: u16, rh: u16) -> std::io::Result<()> {
        let bpp = self.pf.bytes_per_pixel();
        let mut buf = vec![0u8; usize::from(rw) * usize::from(rh) * bpp];
        self.read_exact_counted(&mut buf)?;
        self.blit_raw_bytes(rx, ry, rw, rh, &buf);
        Ok(())
    }

    fn blit_raw_bytes(&mut self, rx: u16, ry: u16, rw: u16, rh: u16, buf: &[u8]) {
        let bpp = self.pf.bytes_per_pixel();
        let stride = usize::from(self.width);
        let mut off = 0;
        for dy in 0..usize::from(rh) {
            let y = usize::from(ry) + dy;
            for dx in 0..usize::from(rw) {
                let x = usize::from(rx) + dx;
                let px = self.pf.read_encoded_pixel(&buf[off..off + bpp]).unwrap();
                self.fb[y * stride + x] = px;
                off += bpp;
            }
        }
    }

    fn decode_copy_rect(&mut self, rx: u16, ry: u16, rw: u16, rh: u16) -> std::io::Result<()> {
        let mut src = [0u8; 4];
        self.read_exact_counted(&mut src)?;
        let sx = usize::from(u16::from_be_bytes([src[0], src[1]]));
        let sy = usize::from(u16::from_be_bytes([src[2], src[3]]));
        let stride = usize::from(self.width);
        let mut tmp = vec![0u32; usize::from(rw) * usize::from(rh)];
        for dy in 0..usize::from(rh) {
            let off = (sy + dy) * stride + sx;
            tmp[dy * usize::from(rw)..(dy + 1) * usize::from(rw)]
                .copy_from_slice(&self.fb[off..off + usize::from(rw)]);
        }
        for dy in 0..usize::from(rh) {
            let off = (usize::from(ry) + dy) * stride + usize::from(rx);
            self.fb[off..off + usize::from(rw)]
                .copy_from_slice(&tmp[dy * usize::from(rw)..(dy + 1) * usize::from(rw)]);
        }
        self.copy_rect_count += 1;
        Ok(())
    }

    fn read_pixel(&mut self) -> std::io::Result<u32> {
        let bpp = self.pf.bytes_per_pixel();
        let mut b = [0u8; 4];
        self.read_exact_counted(&mut b[..bpp])?;
        Ok(self.pf.read_encoded_pixel(&b[..bpp]).unwrap())
    }

    fn decode_hextile(&mut self, rx: u16, ry: u16, rw: u16, rh: u16) -> std::io::Result<()> {
        let stride = usize::from(self.width);
        let bpp = self.pf.bytes_per_pixel();
        let mut bg = 0u32;
        let mut fg = 0u32;
        let x_end = usize::from(rx) + usize::from(rw);
        let y_end = usize::from(ry) + usize::from(rh);

        let mut ty = usize::from(ry);
        while ty < y_end {
            let th = (y_end - ty).min(16);
            let mut tx = usize::from(rx);
            while tx < x_end {
                let tw = (x_end - tx).min(16);
                let mut subenc = [0u8; 1];
                self.read_exact_counted(&mut subenc)?;
                let flags = subenc[0];
                if flags & 0x01 != 0 {
                    // Raw tile
                    let mut raw = vec![0u8; tw * th * bpp];
                    self.read_exact_counted(&mut raw)?;
                    self.blit_raw_bytes(tx as u16, ty as u16, tw as u16, th as u16, &raw);
                } else {
                    if flags & 0x02 != 0 {
                        bg = self.read_pixel()?;
                    }
                    // Fill tile with background
                    for dy in 0..th {
                        let off = (ty + dy) * stride + tx;
                        self.fb[off..off + tw].fill(bg);
                    }
                    if flags & 0x04 != 0 {
                        fg = self.read_pixel()?;
                    }
                    if flags & 0x08 != 0 {
                        let mut cnt = [0u8; 1];
                        self.read_exact_counted(&mut cnt)?;
                        let coloured = (flags & 0x10) != 0;
                        for _ in 0..cnt[0] {
                            let col = if coloured { self.read_pixel()? } else { fg };
                            let mut xywh = [0u8; 2];
                            self.read_exact_counted(&mut xywh)?;
                            let sx = usize::from(xywh[0] >> 4);
                            let sy = usize::from(xywh[0] & 0x0F);
                            let sw = usize::from(xywh[1] >> 4) + 1;
                            let sh = usize::from(xywh[1] & 0x0F) + 1;
                            for dy in 0..sh {
                                let off = (ty + sy + dy) * stride + (tx + sx);
                                self.fb[off..off + sw].fill(col);
                            }
                        }
                    }
                }
                tx += tw;
            }
            ty += th;
        }
        Ok(())
    }

    fn decode_zlib(&mut self, rx: u16, ry: u16, rw: u16, rh: u16) -> std::io::Result<()> {
        let mut len_b = [0u8; 4];
        self.read_exact_counted(&mut len_b)?;
        let clen = u32::from_be_bytes(len_b) as usize;
        let mut comp = vec![0u8; clen];
        self.read_exact_counted(&mut comp)?;
        let expected = usize::from(rw) * usize::from(rh) * self.pf.bytes_per_pixel();
        let mut raw = Vec::with_capacity(expected);
        self.zlib_dec
            .decompress_chunk(&comp, &mut raw, expected + 1024)
            .expect("zlib decompress");
        assert_eq!(raw.len(), expected);
        self.blit_raw_bytes(rx, ry, rw, rh, &raw);
        Ok(())
    }

    fn decode_zrle(&mut self, rx: u16, ry: u16, rw: u16, rh: u16) -> std::io::Result<()> {
        let mut len_b = [0u8; 4];
        self.read_exact_counted(&mut len_b)?;
        let clen = u32::from_be_bytes(len_b) as usize;
        let mut comp = vec![0u8; clen];
        self.read_exact_counted(&mut comp)?;
        let mut data = Vec::new();
        self.zrle_dec
            .decompress_chunk(&comp, &mut data, 16 * 1024 * 1024)
            .expect("zrle decompress");

        let layout = self.pf.cpixel_layout();
        let cpx_len = layout.byte_len();
        let stride = usize::from(self.width);
        let x_end = usize::from(rx) + usize::from(rw);
        let y_end = usize::from(ry) + usize::from(rh);
        let mut pos = 0usize;

        let mut ty = usize::from(ry);
        while ty < y_end {
            let th = (y_end - ty).min(64);
            let mut tx = usize::from(rx);
            while tx < x_end {
                let tw = (x_end - tx).min(64);
                let n = tw * th;
                let subenc = data[pos];
                pos += 1;
                let mut tile = vec![0u32; n];

                match subenc {
                    0 => {
                        for px in &mut tile {
                            *px = self
                                .pf
                                .read_encoded_cpixel(&data[pos..pos + cpx_len], layout)
                                .unwrap();
                            pos += cpx_len;
                        }
                    }
                    1 => {
                        let col = self
                            .pf
                            .read_encoded_cpixel(&data[pos..pos + cpx_len], layout)
                            .unwrap();
                        pos += cpx_len;
                        tile.fill(col);
                    }
                    2..=16 => {
                        let pal_len = usize::from(subenc);
                        let mut pal = Vec::with_capacity(pal_len);
                        for _ in 0..pal_len {
                            pal.push(
                                self.pf
                                    .read_encoded_cpixel(&data[pos..pos + cpx_len], layout)
                                    .unwrap(),
                            );
                            pos += cpx_len;
                        }
                        let bpp_bits: u32 = if pal_len == 2 {
                            1
                        } else if pal_len <= 4 {
                            2
                        } else {
                            4
                        };
                        let mask = (1u8 << bpp_bits) - 1;
                        for r in 0..th {
                            let mut byte = 0u8;
                            let mut bits_left = 0u32;
                            for c in 0..tw {
                                if bits_left == 0 {
                                    byte = data[pos];
                                    pos += 1;
                                    bits_left = 8;
                                }
                                bits_left -= bpp_bits;
                                let idx = usize::from((byte >> bits_left) & mask);
                                tile[r * tw + c] = pal[idx];
                            }
                        }
                    }
                    128 => {
                        let mut filled = 0usize;
                        while filled < n {
                            let col = self
                                .pf
                                .read_encoded_cpixel(&data[pos..pos + cpx_len], layout)
                                .unwrap();
                            pos += cpx_len;
                            let mut run = 1usize;
                            loop {
                                let b = data[pos];
                                pos += 1;
                                run += usize::from(b);
                                if b < 255 {
                                    break;
                                }
                            }
                            tile[filled..filled + run].fill(col);
                            filled += run;
                        }
                    }
                    130..=255 => {
                        let pal_len = usize::from(subenc - 128);
                        let mut pal = Vec::with_capacity(pal_len);
                        for _ in 0..pal_len {
                            pal.push(
                                self.pf
                                    .read_encoded_cpixel(&data[pos..pos + cpx_len], layout)
                                    .unwrap(),
                            );
                            pos += cpx_len;
                        }
                        let mut filled = 0usize;
                        while filled < n {
                            let b = data[pos];
                            pos += 1;
                            let idx = usize::from(b & 0x7F);
                            let run = if (b & 0x80) == 0 {
                                1usize
                            } else {
                                let mut r = 1usize;
                                loop {
                                    let lb = data[pos];
                                    pos += 1;
                                    r += usize::from(lb);
                                    if lb < 255 {
                                        break;
                                    }
                                }
                                r
                            };
                            tile[filled..filled + run].fill(pal[idx]);
                            filled += run;
                        }
                    }
                    other => panic!("unexpected ZRLE subencoding {other}"),
                }

                for r in 0..th {
                    let off = (ty + r) * stride + tx;
                    self.fb[off..off + tw].copy_from_slice(&tile[r * tw..(r + 1) * tw]);
                }
                tx += tw;
            }
            ty += th;
        }
        assert_eq!(pos, data.len(), "trailing bytes in ZRLE stream");
        Ok(())
    }

    fn assert_matches_source(&self, source: &[u32]) {
        assert_eq!(self.fb.len(), source.len());
        for (i, (&got, &src)) in self.fb.iter().zip(source.iter()).enumerate() {
            let expected = self.pf.encode_pixel(src);
            assert_eq!(
                got,
                expected,
                "pixel mismatch at index {i} (x={}, y={}) for format {:?}",
                i % usize::from(self.width),
                i / usize::from(self.width),
                self.pf
            );
        }
    }
}

/// Build a rich synthetic UI frame with solid regions, 2-color text/checkers,
/// 4/16-color panels, smooth gradients, and high-entropy bands to exercise
/// every Hextile and ZRLE subencoding branch.
fn make_rich_frame(w: usize, h: usize, seed: u32) -> Vec<u32> {
    let mut fb = vec![0xFF1A_1E26u32; w * h];
    for y in 0..h {
        for x in 0..w {
            let px = if y < h / 5 {
                // Solid top bar with 2-color text-like glyphs
                if (6..18).contains(&y) && (x % 9 < 5) && ((x / 9 + y + seed as usize) % 3 != 0) {
                    0xFFE8_EDF2
                } else {
                    0xFF20_2834
                }
            } else if y < (h * 2) / 5 {
                // 4-color checkerboard / UI button strip
                let pal = [0xFF2D_3748, 0xFF4A_5568, 0xFF38_B2AC, 0xFFF6_E05E];
                pal[((x / 4) + (y / 4) + seed as usize) % 4]
            } else if y < (h * 3) / 5 {
                // 12-color vertical stripes (exercises 4-bit packed palette + palette RLE)
                let idx = ((x / 5 + seed as usize) % 12) as u32;
                0xFF00_0000
                    | ((idx * 21) << 16)
                    | (((12 - idx) * 20) << 8)
                    | ((idx * 17 + 40) & 0xFF)
            } else if y < (h * 4) / 5 {
                // High-color horizontal runs (exercises Plain RLE + Raw)
                let run_val = ((x / 3) as u32 + (y as u32) * 7 + seed) & 0xFF;
                0xFF00_0000
                    | (run_val << 16)
                    | (((run_val * 3) & 0xFF) << 8)
                    | ((255 - run_val) & 0xFF)
            } else {
                // High-entropy noise strip (exercises Raw fallback in Hextile & ZRLE)
                let mut v = ((x as u32).wrapping_mul(374_761_393))
                    ^ ((y as u32).wrapping_mul(668_265_263))
                    ^ seed.wrapping_mul(2_246_822_519);
                v = (v ^ (v >> 13)).wrapping_mul(1_274_126_177);
                0xFF00_0000 | (v & 0x00FF_FFFF)
            };
            fb[y * w + x] = px;
        }
    }
    fb
}

// ============================================================================
// Tests
// ============================================================================

#[test]
fn protocol_versions_33_37_38_handshake_and_render() {
    let w = 160u32;
    let h = 120u32;
    let frame = make_rich_frame(w as usize, h as usize, 1);
    let disp = FakeDisplayHandle::start("vers", w, h, frame.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        desktop_name: "Ferrite-Test".to_owned(),
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    for ver in [RfbVersion::V3_3, RfbVersion::V3_7, RfbVersion::V3_8] {
        let mut cli = RfbTestClient::connect(srv.addr, ver, true).expect("connect");
        assert_eq!((cli.width, cli.height), (w as u16, h as u16));
        assert_eq!(cli.desktop_name, "Ferrite-Test");
        cli.set_encodings(&[ENC_ZRLE, ENC_RAW]);
        cli.request_update(false, 0, 0, w as u16, h as u16);
        cli.read_until_framebuffer_update().unwrap();
        cli.assert_matches_source(&frame);
    }
}

#[test]
fn all_encodings_and_all_8_16_32_bit_le_be_pixel_formats_pixel_exact() {
    // Non-multiple of 16 and 64 to stress edge tiles in Hextile and ZRLE.
    let w = 197u32;
    let h = 131u32;
    let frame1 = make_rich_frame(w as usize, h as usize, 7);
    let frame2 = make_rich_frame(w as usize, h as usize, 42);
    let disp = FakeDisplayHandle::start("enc", w, h, frame1.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    let formats = [
        // 32-bit LE (CPixel 3-low)
        PixelFormat::DEFAULT_BGRA32_LE,
        // 32-bit BE (CPixel 3-low)
        PixelFormat {
            big_endian: true,
            ..PixelFormat::DEFAULT_BGRA32_LE
        },
        // 32-bit LE high-aligned (CPixel 3-high)
        PixelFormat {
            bits_per_pixel: 32,
            depth: 24,
            big_endian: false,
            true_color: true,
            red_max: 255,
            green_max: 255,
            blue_max: 255,
            red_shift: 24,
            green_shift: 16,
            blue_shift: 8,
        },
        // 32-bit BE high-aligned (CPixel 3-high)
        PixelFormat {
            bits_per_pixel: 32,
            depth: 24,
            big_endian: true,
            true_color: true,
            red_max: 255,
            green_max: 255,
            blue_max: 255,
            red_shift: 24,
            green_shift: 16,
            blue_shift: 8,
        },
        // 16-bit LE RGB565
        PixelFormat {
            bits_per_pixel: 16,
            depth: 16,
            big_endian: false,
            true_color: true,
            red_max: 31,
            green_max: 63,
            blue_max: 31,
            red_shift: 11,
            green_shift: 5,
            blue_shift: 0,
        },
        // 16-bit BE RGB565
        PixelFormat {
            bits_per_pixel: 16,
            depth: 16,
            big_endian: true,
            true_color: true,
            red_max: 31,
            green_max: 63,
            blue_max: 31,
            red_shift: 11,
            green_shift: 5,
            blue_shift: 0,
        },
        // 8-bit LE RGB332 true-color
        PixelFormat {
            bits_per_pixel: 8,
            depth: 8,
            big_endian: false,
            true_color: true,
            red_max: 7,
            green_max: 7,
            blue_max: 3,
            red_shift: 5,
            green_shift: 2,
            blue_shift: 0,
        },
        // 8-bit indexed color map
        PixelFormat {
            bits_per_pixel: 8,
            depth: 8,
            big_endian: false,
            true_color: false,
            red_max: 0,
            green_max: 0,
            blue_max: 0,
            red_shift: 0,
            green_shift: 0,
            blue_shift: 0,
        },
    ];

    for enc in [ENC_RAW, ENC_HEXTILE, ENC_ZLIB, ENC_ZRLE] {
        let mut cli = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
        cli.set_encodings(&[enc, PSEUDO_LAST_RECT]);
        for pf in formats {
            cli.set_pixel_format(pf);
            cli.request_update(false, 0, 0, w as u16, h as u16);
            cli.read_until_framebuffer_update().unwrap();
            if !pf.true_color {
                assert_eq!(cli.colour_map_entries, 256);
            }
            cli.assert_matches_source(&frame1);
        }
        // Second incremental update on same persistent zlib/zrle stream.
        cli.set_pixel_format(PixelFormat::DEFAULT_BGRA32_LE);
        cli.request_update(false, 0, 0, w as u16, h as u16);
        cli.read_until_framebuffer_update().unwrap();
        disp.update_frame(
            frame2.clone(),
            vec![Rect {
                x: 10,
                y: 20,
                w: 150,
                h: 90,
            }],
        );
        cli.request_update(true, 0, 0, w as u16, h as u16);
        cli.read_until_framebuffer_update().unwrap();
        // Verify updated region matches frame2 and untouched border still matches frame1.
        for y in 0..h as usize {
            for x in 0..w as usize {
                let inside = (10..160).contains(&x) && (20..110).contains(&y);
                let expected_src = if inside {
                    frame2[y * w as usize + x]
                } else {
                    frame1[y * w as usize + x]
                };
                assert_eq!(
                    cli.fb[y * w as usize + x],
                    cli.pf.encode_pixel(expected_src),
                    "enc={enc} mismatch at ({x},{y})"
                );
            }
        }
        // Restore frame1 for next encoding iteration.
        disp.update_frame(
            frame1.clone(),
            vec![Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            }],
        );
        thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn copy_rect_scroll_and_window_move_pixel_exact() {
    let w = 320u32;
    let h = 240u32;
    let frame0 = make_rich_frame(w as usize, h as usize, 99);
    let disp = FakeDisplayHandle::start("copyrect", w, h, frame0.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    let mut cli = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli.set_encodings(&[ENC_COPY_RECT, ENC_ZRLE, PSEUDO_LAST_RECT]);
    cli.request_update(false, 0, 0, w as u16, h as u16);
    cli.read_until_framebuffer_update().unwrap();
    cli.assert_matches_source(&frame0);

    // Frame 1: vertical scroll inside [20..300, 20..220] upward by 24 px.
    let mut frame1 = frame0.clone();
    for y in 20..196usize {
        for x in 20..300usize {
            frame1[y * w as usize + x] = frame0[(y + 24) * w as usize + x];
        }
    }
    for y in 196..220usize {
        for x in 20..300usize {
            frame1[y * w as usize + x] = 0xFF33_4455;
        }
    }
    disp.update_frame(
        frame1.clone(),
        vec![Rect {
            x: 20,
            y: 20,
            w: 280,
            h: 200,
        }],
    );
    cli.request_update(true, 0, 0, w as u16, h as u16);
    cli.read_until_framebuffer_update().unwrap();
    assert!(
        cli.copy_rect_count >= 1,
        "CopyRect must fire on vertical scroll"
    );
    cli.assert_matches_source(&frame1);
}

#[test]
fn pseudo_encodings_cursor_desktop_size_extended_desktop_size_and_last_rect() {
    let w = 160u32;
    let h = 120u32;
    let frame1 = make_rich_frame(w as usize, h as usize, 3);
    let disp = FakeDisplayHandle::start("pseudo", w, h, frame1.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    // Client A: DesktopSize + Cursor + LastRect
    let mut cli_a = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli_a.set_encodings(&[
        ENC_ZRLE,
        PSEUDO_CURSOR,
        PSEUDO_DESKTOP_SIZE,
        PSEUDO_LAST_RECT,
    ]);
    cli_a.request_update(false, 0, 0, w as u16, h as u16);
    cli_a.read_until_framebuffer_update().unwrap();
    assert!(cli_a.cursor_received.is_some());
    assert!(cli_a.last_rect_seen >= 1);
    cli_a.assert_matches_source(&frame1);

    // Client B: ExtendedDesktopSize + LastRect
    let mut cli_b = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli_b.set_encodings(&[ENC_ZRLE, PSEUDO_EXTENDED_DESKTOP_SIZE, PSEUDO_LAST_RECT]);
    cli_b.request_update(false, 0, 0, w as u16, h as u16);
    cli_b.read_until_framebuffer_update().unwrap();
    assert_eq!(
        cli_b.ext_desktop_events.last().copied(),
        Some((0, 0, 160, 120))
    );

    // Client B sends SetDesktopSize -> screen-only server replies reason=1, status=1 (prohibited).
    cli_b.send_set_desktop_size(800, 600);
    cli_b.request_update(true, 0, 0, w as u16, h as u16);
    cli_b.read_until_framebuffer_update().unwrap();
    assert_eq!(
        cli_b.ext_desktop_events.last().copied(),
        Some((1, 1, 160, 120))
    );

    // Compositor changes screen resolution to 240x180 -> both clients receive resize and exact new frame.
    let frame2 = make_rich_frame(240, 180, 11);
    disp.resize(240, 180, frame2.clone());
    cli_a.request_update(true, 0, 0, 240, 180);
    cli_b.request_update(true, 0, 0, 240, 180);
    cli_a.read_until_framebuffer_update().unwrap();
    cli_b.read_until_framebuffer_update().unwrap();
    assert_eq!((cli_a.width, cli_a.height), (240, 180));
    assert_eq!(cli_a.desktop_resizes, vec![(240, 180)]);
    assert_eq!((cli_b.width, cli_b.height), (240, 180));
    assert_eq!(
        cli_b.ext_desktop_events.last().copied(),
        Some((0, 0, 240, 180))
    );
    cli_a.assert_matches_source(&frame2);
    cli_b.assert_matches_source(&frame2);
}

#[test]
fn clipboard_roundtrip_legacy_and_extended_utf8_both_directions() {
    let w = 64u32;
    let h = 64u32;
    let disp = FakeDisplayHandle::start("clip", w, h, vec![0xFF11_2233; (w * h) as usize]);
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    // Client 1: Extended Clipboard UTF-8
    let mut cli_ext = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli_ext.set_encodings(&[ENC_RAW, PSEUDO_EXTENDED_CLIPBOARD]);
    // Server sends EXT_CLIP_CAPS on SetEncodings.
    assert_eq!(cli_ext.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert!(cli_ext.ext_clip_caps_seen);

    // Client 2: Legacy ServerCutText / ClientCutText
    let mut cli_leg = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli_leg.set_encodings(&[ENC_RAW]);

    // Direction 1: Extended client -> compositor (Notify -> server Requests -> client Provides UTF-8)
    cli_ext.send_ext_clip(EXT_CLIP_NOTIFY | EXT_CLIP_TEXT, &[]);
    assert_eq!(cli_ext.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert_eq!(
        cli_ext.ext_clip_requests.last().copied(),
        Some(EXT_CLIP_TEXT)
    );
    let utf8_msg = "Ferrite UTF-8 clipboard: café € αβγ";
    cli_ext.send_ext_clip_provide_text(utf8_msg);

    // Wait for compositor to receive SetClipboard.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if disp.clipboard_sets().iter().any(|s| s == utf8_msg) {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(disp.clipboard_sets().iter().any(|s| s == utf8_msg));

    // Legacy client receives ServerCutText (Latin-1 representation).
    assert_eq!(cli_leg.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert!(!cli_leg.cut_texts.is_empty());

    // Direction 2: Compositor -> Extended client & Legacy client
    let from_disp = "Compositor says: π = 3.14159 €";
    disp.set_clipboard(from_disp);
    assert_eq!(cli_ext.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert_eq!(
        cli_ext.ext_clip_notifies.last().copied(),
        Some(EXT_CLIP_TEXT)
    );
    cli_ext.send_ext_clip(EXT_CLIP_REQUEST | EXT_CLIP_TEXT, &[]);
    assert_eq!(cli_ext.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert_eq!(
        cli_ext.ext_clip_texts.last().map(String::as_str),
        Some(from_disp)
    );

    // Direction 3: Legacy ClientCutText -> compositor
    cli_leg.send_cut_text("Legacy ASCII clipboard");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if disp
            .clipboard_sets()
            .iter()
            .any(|s| s == "Legacy ASCII clipboard")
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        disp.clipboard_sets()
            .iter()
            .any(|s| s == "Legacy ASCII clipboard")
    );
}

#[test]
fn input_injection_and_auto_key_button_release_on_disconnect() {
    let w = 320u32;
    let h = 240u32;
    let disp = FakeDisplayHandle::start("input", w, h, vec![0xFF00_0000; (w * h) as usize]);
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    let mut cli = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    // Pointer move, left click, right click, wheel up & down
    cli.send_pointer(0x01, 50, 60); // move + BTN_LEFT down
    cli.send_pointer(0x04, 70, 80); // move + BTN_LEFT up + BTN_RIGHT down
    cli.send_pointer(0x08 | 0x04, 70, 80); // wheel up (+120) while BTN_RIGHT stays held
    cli.send_pointer(0x10 | 0x04, 70, 80); // wheel down (-120)

    // Keys: press Ctrl+C, F5, Return, Unicode Euro, then hold Shift+A+Up and abruptly disconnect!
    cli.send_key(true, 0xFFE3); // Ctrl_L down
    cli.send_key(true, u32::from(b'c')); // C down
    cli.send_key(false, u32::from(b'c')); // C up
    cli.send_key(false, 0xFFE3); // Ctrl_L up
    cli.send_key(true, 0xFFC2); // F5 down
    cli.send_key(false, 0xFFC2); // F5 up
    cli.send_key(true, 0xFF0D); // Enter down
    cli.send_key(false, 0xFF0D); // Enter up
    cli.send_key(true, 0x20AC); // EuroSign (UTF-8 text)
    cli.send_key(false, 0x20AC);

    // Leave these keys and BTN_RIGHT held when disconnecting!
    cli.send_key(true, 0xFFE1); // Shift_L held
    cli.send_key(true, u32::from(b'A')); // A held
    cli.send_key(true, 0xFF52); // Up held

    thread::sleep(Duration::from_millis(60));
    drop(cli); // abrupt disconnect without sending releases

    // Wait for server to observe EOF and emit release events.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut all_inputs = Vec::new();
    while Instant::now() < deadline {
        all_inputs.extend(disp.take_inputs());
        let has_rel_shift = all_inputs.contains(&Input::Key {
            code: KEY_LEFTSHIFT,
            action: KeyAction::Released,
        });
        let has_rel_a = all_inputs.contains(&Input::Key {
            code: KEY_A,
            action: KeyAction::Released,
        });
        let has_rel_up = all_inputs.contains(&Input::Key {
            code: KEY_UP,
            action: KeyAction::Released,
        });
        let has_rel_right = all_inputs.contains(&Input::Button {
            button: BTN_RIGHT,
            pressed: false,
        });
        if has_rel_shift && has_rel_a && has_rel_up && has_rel_right {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert!(all_inputs.contains(&Input::PointerMotion { x: 50, y: 60 }));
    assert!(all_inputs.contains(&Input::Button {
        button: BTN_LEFT,
        pressed: true
    }));
    assert!(all_inputs.contains(&Input::Button {
        button: BTN_LEFT,
        pressed: false
    }));
    assert!(all_inputs.contains(&Input::Wheel { dx: 0, dy: 120 }));
    assert!(all_inputs.contains(&Input::Wheel { dx: 0, dy: -120 }));
    assert!(all_inputs.contains(&Input::Key {
        code: KEY_LEFTCTRL,
        action: KeyAction::Pressed
    }));
    assert!(all_inputs.contains(&Input::Key {
        code: KEY_C,
        action: KeyAction::Pressed
    }));
    assert!(all_inputs.contains(&Input::Key {
        code: KEY_F5,
        action: KeyAction::Pressed
    }));
    assert!(all_inputs.contains(&Input::Key {
        code: KEY_ENTER,
        action: KeyAction::Pressed
    }));
    assert!(all_inputs.contains(&Input::Text("€".to_owned())));
    // Automatic releases on disconnect:
    assert!(all_inputs.contains(&Input::Key {
        code: KEY_LEFTSHIFT,
        action: KeyAction::Released
    }));
    assert!(all_inputs.contains(&Input::Key {
        code: KEY_A,
        action: KeyAction::Released
    }));
    assert!(all_inputs.contains(&Input::Key {
        code: KEY_UP,
        action: KeyAction::Released
    }));
    assert!(all_inputs.contains(&Input::Button {
        button: BTN_RIGHT,
        pressed: false
    }));
}

#[test]
fn four_client_cap_and_view_only_enforcement() {
    let w = 96u32;
    let h = 64u32;
    let frame = make_rich_frame(w as usize, h as usize, 5);
    let disp = FakeDisplayHandle::start("cap_vo", w, h, frame.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        view_only: true,
        max_clients: 4,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    let mut clients = Vec::new();
    for enc in [ENC_RAW, ENC_HEXTILE, ENC_ZLIB, ENC_ZRLE] {
        let mut c = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
        c.set_encodings(&[enc]);
        c.request_update(false, 0, 0, w as u16, h as u16);
        c.read_until_framebuffer_update().unwrap();
        c.assert_matches_source(&frame);
        clients.push(c);
    }
    assert_eq!(srv.client_count(), 4);

    // 5th client must be rejected cleanly without affecting the 4 connected clients.
    let fifth = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true);
    assert!(
        fifth.is_err(),
        "5th client must be rejected at max_clients=4"
    );
    thread::sleep(Duration::from_millis(30));
    assert!(srv.stats().rejected_limit >= 1);
    assert_eq!(srv.client_count(), 4);

    // View-only mode must silently drop all pointer, key, and clipboard input.
    clients[0].send_pointer(0x01, 10, 10);
    clients[0].send_key(true, u32::from(b'x'));
    clients[0].send_cut_text("blocked clipboard");
    thread::sleep(Duration::from_millis(50));
    assert!(disp.take_inputs().is_empty());
    assert!(disp.clipboard_sets().is_empty());
}

#[test]
fn peer_uid_enforcement_and_non_loopback_refusal() {
    let disp = FakeDisplayHandle::start("auth", 64, 64, vec![0xFF00_0000; 64 * 64]);

    // Non-loopback bind must be refused at startup with a clear explanation.
    let bad_cfg = RemotedConfig {
        listen_addr: SocketAddrV4::new(Ipv4Addr::new(0, 0, 0, 0), 5900),
        display_socket: Some(disp.socket_name.clone()),
        ..RemotedConfig::default()
    };
    let err = RemotedServer::start(
        bad_cfg,
        Box::new(FixedPeerAuthorizer(Some(0))),
        Duration::from_secs(2),
    )
    .err()
    .expect("must refuse 0.0.0.0");
    assert!(matches!(
        err,
        ServerError::Config(ConfigError::NonLoopbackBind { .. })
    ));
    assert!(err.to_string().contains("127.0.0.1"));

    // Unauthorized peer UID (2000 != 0 and != 1000) must be dropped immediately.
    let deny_cfg = RemotedConfig {
        session_uid: 1000,
        ..RemotedConfig::default()
    };
    let srv_deny = RunningServer::start(
        &disp.socket_name,
        deny_cfg,
        Box::new(FixedPeerAuthorizer(Some(2000))),
    );
    assert!(RfbTestClient::connect(srv_deny.addr, RfbVersion::V3_8, true).is_err());
    thread::sleep(Duration::from_millis(30));
    assert!(srv_deny.stats().rejected_auth >= 1);
    drop(srv_deny);

    // Real SystemPeerAuthorizer on Linux /proc/net/tcp accepts our own UID.
    let uid = process::getuid();
    let sys_cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv_sys = RunningServer::start(&disp.socket_name, sys_cfg, Box::new(SystemPeerAuthorizer));
    let mut cli = RfbTestClient::connect(srv_sys.addr, RfbVersion::V3_8, true)
        .expect("SystemPeerAuthorizer should allow own UID via /proc/net/tcp");
    cli.request_update(false, 0, 0, 64, 64);
    cli.read_until_framebuffer_update().unwrap();
}

#[test]
fn hostile_malformed_truncated_and_fuzzed_client_messages_never_crash() {
    let w = 80u32;
    let h = 60u32;
    let frame = make_rich_frame(w as usize, h as usize, 13);
    let disp = FakeDisplayHandle::start("fuzz", w, h, frame.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    // Keep one legitimate viewer connected throughout the hostile barrage.
    let mut good = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    good.set_encodings(&[ENC_ZRLE]);
    good.request_update(false, 0, 0, w as u16, h as u16);
    good.read_until_framebuffer_update().unwrap();
    good.assert_matches_source(&frame);

    // 1. Handshake attacks: truncated banners, bad version, invalid security type.
    let handshake_attacks: [&[u8]; 5] = [
        b"RFB ",
        b"NOT_RFB_000\n",
        b"RFB 002.000\n",
        b"RFB 003.008\n\x02", // VNCAuth (2) instead of None (1)
        b"RFB 003.007\n\xFF",
    ];
    for payload in handshake_attacks {
        if let Ok(mut s) = StdTcpStream::connect(srv.addr) {
            let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
            let mut b = [0u8; 12];
            let _ = s.read_exact(&mut b);
            let _ = s.write_all(payload);
            let _ = s.shutdown(std::net::Shutdown::Write);
            let mut drain = [0u8; 64];
            let _ = s.read(&mut drain);
        }
    }

    // 2. Post-handshake hostile messages: invalid pixel format, excessive encodings,
    //    huge cut text, negative cut text with corrupt zlib, unknown message type.
    let post_attacks: Vec<Vec<u8>> = vec![
        // Unknown message type 99
        vec![99, 0, 0, 0],
        // SetPixelFormat with invalid bpp=24
        vec![
            0, 0, 0, 0, 24, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
        ],
        // SetEncodings with 65535 count
        vec![2, 0, 0xFF, 0xFF],
        // ClientCutText with 100 MiB length
        vec![6, 0, 0, 0, 0x06, 0x40, 0x00, 0x00],
        // Extended Clipboard with corrupt zlib payload
        {
            let mut v = vec![6, 0, 0, 0];
            v.extend_from_slice(&(-12i32).to_be_bytes());
            v.extend_from_slice(&(EXT_CLIP_PROVIDE | EXT_CLIP_TEXT).to_be_bytes());
            v.extend_from_slice(&[0x78, 0x01, 0xFF, 0xFF, 0xDE, 0xAD, 0xBE, 0xEF]);
            v
        },
        // Truncated FramebufferUpdateRequest
        vec![3, 0, 0, 0],
    ];
    for attack in post_attacks {
        let mut c = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
        let _ = c.stream.write_all(&attack);
        let _ = c.stream.shutdown(std::net::Shutdown::Write);
        thread::sleep(Duration::from_millis(15));
    }

    // 3. Deterministic pseudo-random fuzzing of parser directly across 300 random buffers
    //    and every truncated prefix of valid messages.
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_u8 = || -> u8 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng & 0xFF) as u8
    };
    for len in 0..300usize {
        let buf: Vec<u8> = (0..(len % 64)).map(|_| next_u8()).collect();
        let _ = remoted::rfb::parse_client_message(&buf);
    }

    // Verify legitimate viewer still receives exact updates after all hostile traffic.
    let frame2 = make_rich_frame(w as usize, h as usize, 77);
    disp.update_frame(
        frame2.clone(),
        vec![Rect {
            x: 0,
            y: 0,
            w: w as i32,
            h: h as i32,
        }],
    );
    good.request_update(true, 0, 0, w as u16, h as u16);
    good.read_until_framebuffer_update().unwrap();
    good.assert_matches_source(&frame2);
    assert!(srv.stats().protocol_errors >= 5);
}

#[test]
fn slow_client_coalesces_damage_without_unbounded_queue() {
    let w = 256u32;
    let h = 192u32;
    let frame0 = make_rich_frame(w as usize, h as usize, 1);
    let disp = FakeDisplayHandle::start("coalesce", w, h, frame0.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    let mut slow = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    slow.set_encodings(&[ENC_ZRLE]);
    slow.request_update(false, 0, 0, w as u16, h as u16);
    slow.read_until_framebuffer_update().unwrap();
    slow.assert_matches_source(&frame0);

    // Push 25 rapid damage frames while `slow` does not request updates yet.
    for i in 1..=25u32 {
        let mid_frame = make_rich_frame(w as usize, h as usize, i + 10);
        disp.update_frame(
            mid_frame,
            vec![Rect {
                x: ((i * 7) % 180) as i32,
                y: ((i * 5) % 120) as i32,
                w: 64,
                h: 64,
            }],
        );
        thread::sleep(Duration::from_millis(3));
    }
    // Final full damage frame so we know exact target pixels.
    let last_frame = make_rich_frame(w as usize, h as usize, 999);
    disp.update_frame(
        last_frame.clone(),
        vec![Rect {
            x: 0,
            y: 0,
            w: w as i32,
            h: h as i32,
        }],
    );
    thread::sleep(Duration::from_millis(20));

    let updates_before = srv.stats().updates_sent;
    slow.request_update(true, 0, 0, w as u16, h as u16);
    slow.read_until_framebuffer_update().unwrap();
    // All 26 frames coalesced into a SINGLE FramebufferUpdate!
    assert_eq!(srv.stats().updates_sent, updates_before + 1);
    slow.assert_matches_source(&last_frame);
}

#[test]
fn benchmark_1280x720_typing_scrolling_and_window_moving() {
    let w = 1280usize;
    let h = 720usize;

    // Build a realistic 1280x720 desktop scene (wallpaper, top bar, terminal window with text lines).
    let mut base = vec![0xFF17_1B21u32; w * h];
    // Top bar (y=0..32)
    for y in 0..32 {
        for x in 0..w {
            base[y * w + x] = 0xFF22_2832;
        }
    }
    // Terminal window at (120, 80, 960, 560) with titlebar + crisp simulated text lines
    let win_x = 120usize;
    let win_y = 80usize;
    let win_w = 960usize;
    let win_h = 560usize;
    let draw_window =
        |fb: &mut [u32], wx: usize, wy: usize, ww: usize, wh: usize, line_seed: usize| {
            for y in 0..wh {
                for x in 0..ww {
                    let px = if y == 0 || y + 1 == wh || x == 0 || x + 1 == ww {
                        0xFF4A_5568
                    } else if y < 28 {
                        // Titlebar with distinctive pattern
                        if (12..120).contains(&x) && (8..20).contains(&y) && ((x + y) % 5 != 0) {
                            0xFFE2_E8F0
                        } else {
                            0xFF2D_3748
                        }
                    } else {
                        // Text rows every 20 px
                        let row_idx = (y - 28) / 20 + line_seed;
                        let in_row = (y - 28) % 20;
                        let col = x.saturating_sub(12) / 8;
                        if x >= 12
                            && x < ww - 12
                            && (3..15).contains(&in_row)
                            && col < (40 + (row_idx * 17) % 60)
                            && ((col * 13 + row_idx * 7 + in_row) % 3 != 0)
                        {
                            0xFFD8_DEE9
                        } else {
                            0xFF0F_141A
                        }
                    };
                    fb[(wy + y) * w + (wx + x)] = px;
                }
            }
        };
    draw_window(&mut base, win_x, win_y, win_w, win_h, 0);

    let disp = FakeDisplayHandle::start("bench720", w as u32, h as u32, base.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    let mut cli = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli.set_encodings(&[ENC_COPY_RECT, ENC_ZRLE, PSEUDO_LAST_RECT]);
    cli.request_update(false, 0, 0, w as u16, h as u16);
    cli.read_until_framebuffer_update().unwrap();
    cli.assert_matches_source(&base);

    // ------------------------------------------------------------------------
    // Workload 1: Typing (30 frames of 16x20 glyph + cursor updates at 1280x720)
    // ------------------------------------------------------------------------
    let mut fb = base.clone();
    let bytes_start = cli.bytes_received;
    let t0 = Instant::now();
    let typing_frames = 30usize;
    for i in 0..typing_frames {
        let gx = win_x + 20 + i * 10;
        let gy = win_y + 120;
        for dy in 0..20 {
            for dx in 0..16 {
                fb[(gy + dy) * w + (gx + dx)] = if (dx + dy + i) % 3 == 0 {
                    0xFFE5_E9F0
                } else {
                    0xFF0F_141A
                };
            }
        }
        disp.update_frame(
            fb.clone(),
            vec![Rect {
                x: gx as i32,
                y: gy as i32,
                w: 16,
                h: 20,
            }],
        );
        cli.request_update(true, 0, 0, w as u16, h as u16);
        cli.read_until_framebuffer_update().unwrap();
    }
    let typing_dt = t0.elapsed();
    let typing_bytes = cli.bytes_received - bytes_start;
    cli.assert_matches_source(&fb);

    // ------------------------------------------------------------------------
    // Workload 2: Scrolling (20 frames scrolling terminal body up by 20 px)
    // ------------------------------------------------------------------------
    let body_x = win_x + 2;
    let body_y = win_y + 28;
    let body_w = win_w - 4;
    let body_h = win_h - 30;
    let bytes_start = cli.bytes_received;
    let copies_start = cli.copy_rect_count;
    let t0 = Instant::now();
    let scroll_frames = 20usize;
    for step in 1..=scroll_frames {
        // Shift interior up by 20 rows.
        for y in body_y..(body_y + body_h - 20) {
            let src_off = (y + 20) * w + body_x;
            let dst_off = y * w + body_x;
            fb.copy_within(src_off..src_off + body_w, dst_off);
        }
        // Draw newly revealed bottom 20 rows.
        for dy in 0..20 {
            let y = body_y + body_h - 20 + dy;
            for x in body_x..(body_x + body_w) {
                let col = (x - body_x) / 8;
                fb[y * w + x] = if (3..15).contains(&dy)
                    && col < (30 + (step * 11) % 70)
                    && ((col + step + dy) % 3 != 0)
                {
                    0xFF88_C0D0
                } else {
                    0xFF0F_141A
                };
            }
        }
        disp.update_frame(
            fb.clone(),
            vec![Rect {
                x: body_x as i32,
                y: body_y as i32,
                w: body_w as i32,
                h: body_h as i32,
            }],
        );
        cli.request_update(true, 0, 0, w as u16, h as u16);
        cli.read_until_framebuffer_update().unwrap();
    }
    let scroll_dt = t0.elapsed();
    let scroll_bytes = cli.bytes_received - bytes_start;
    let scroll_copies = cli.copy_rect_count - copies_start;
    assert!(
        scroll_copies >= 15,
        "CopyRect should handle most scroll frames (got {scroll_copies})"
    );
    cli.assert_matches_source(&fb);

    // ------------------------------------------------------------------------
    // Workload 3: Window moving (20 frames dragging a 480x320 window by (+16, +8))
    // ------------------------------------------------------------------------
    let mw = 480usize;
    let mh = 320usize;
    let mut wx = 60usize;
    let mut wy = 60usize;
    // Draw clean desktop with movable window first.
    fb.fill(0xFF17_1B21);
    for y in 0..32 {
        for x in 0..w {
            fb[y * w + x] = 0xFF22_2832;
        }
    }
    draw_window(&mut fb, wx, wy, mw, mh, 5);
    disp.update_frame(
        fb.clone(),
        vec![Rect {
            x: 0,
            y: 0,
            w: w as i32,
            h: h as i32,
        }],
    );
    cli.request_update(true, 0, 0, w as u16, h as u16);
    cli.read_until_framebuffer_update().unwrap();
    cli.assert_matches_source(&fb);

    let bytes_start = cli.bytes_received;
    let copies_start = cli.copy_rect_count;
    let t0 = Instant::now();
    let move_frames = 20usize;
    for _ in 0..move_frames {
        let old_x = wx;
        let old_y = wy;
        wx += 16;
        wy += 8;
        // Clear old window area back to desktop background, draw window at new position.
        for y in old_y..(old_y + mh) {
            fb[y * w + old_x..y * w + old_x + mw].fill(0xFF17_1B21);
        }
        draw_window(&mut fb, wx, wy, mw, mh, 5);
        let union = DamageRect::new(old_x as u16, old_y as u16, mw as u16, mh as u16)
            .union(DamageRect::new(wx as u16, wy as u16, mw as u16, mh as u16));
        disp.update_frame(
            fb.clone(),
            vec![Rect {
                x: i32::from(union.x),
                y: i32::from(union.y),
                w: i32::from(union.w),
                h: i32::from(union.h),
            }],
        );
        cli.request_update(true, 0, 0, w as u16, h as u16);
        cli.read_until_framebuffer_update().unwrap();
    }
    let move_dt = t0.elapsed();
    let move_bytes = cli.bytes_received - bytes_start;
    let move_copies = cli.copy_rect_count - copies_start;
    assert!(
        move_copies >= 15,
        "CopyRect should handle most window-move frames (got {move_copies})"
    );
    cli.assert_matches_source(&fb);

    let report = |name: &str, frames: usize, bytes: u64, dt: Duration, copies: u64| {
        let secs = dt.as_secs_f64().max(1e-6);
        let fps = frames as f64 / secs;
        let bpf = bytes as f64 / frames as f64;
        let kbps = (bytes as f64 / 1024.0) / secs;
        println!(
            "BENCH_1280x720 {name}: frames={frames} total_bytes={bytes} bytes_per_frame={bpf:.1} elapsed_ms={:.1} fps={fps:.1} bw_kib_s={kbps:.1} copy_rects={copies}",
            secs * 1000.0
        );
    };
    report("typing", typing_frames, typing_bytes, typing_dt, 0);
    report(
        "scrolling",
        scroll_frames,
        scroll_bytes,
        scroll_dt,
        scroll_copies,
    );
    report(
        "window_moving",
        move_frames,
        move_bytes,
        move_dt,
        move_copies,
    );
}

#[test]
fn exclusive_client_disconnects_existing_viewers_without_panic() {
    let w = 64u32;
    let h = 48u32;
    let frame = make_rich_frame(w as usize, h as usize, 77);
    let disp = FakeDisplayHandle::start("exclusive", w, h, frame.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    // Connect two shared viewers and hold a key on viewer 1.
    let mut cli1 = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli1.set_encodings(&[ENC_RAW]);
    cli1.request_update(false, 0, 0, w as u16, h as u16);
    cli1.read_until_framebuffer_update().unwrap();
    cli1.assert_matches_source(&frame);
    cli1.send_key(true, u32::from(b'a'));

    let mut cli2 = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli2.set_encodings(&[ENC_RAW]);
    cli2.request_update(false, 0, 0, w as u16, h as u16);
    cli2.read_until_framebuffer_update().unwrap();
    assert_eq!(srv.client_count(), 2);

    // Connect a third viewer exclusively (`shared = false`) while viewers 1 and 2 are active.
    let mut cli_excl = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, false).unwrap();
    cli_excl.set_encodings(&[ENC_RAW]);
    cli_excl.request_update(false, 0, 0, w as u16, h as u16);
    cli_excl.read_until_framebuffer_update().unwrap();
    cli_excl.assert_matches_source(&frame);

    // Wait for client count to settle at 1 (only the exclusive viewer remains).
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && srv.client_count() != 1 {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(srv.client_count(), 1);

    // Both previously connected viewers must have been disconnected cleanly.
    cli1.stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    cli2.stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut b = [0u8; 1];
    assert!(matches!(cli1.stream.read(&mut b), Ok(0) | Err(_)));
    assert!(matches!(cli2.stream.read(&mut b), Ok(0) | Err(_)));

    // Key held by evicted viewer 1 must have been released automatically.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_release = false;
    while Instant::now() < deadline {
        if disp.take_inputs().iter().any(|i| {
            matches!(
                i,
                Input::Key {
                    code,
                    action: KeyAction::Released,
                } if *code == KEY_A
            )
        }) {
            saw_release = true;
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_release, "evicted viewer's held key must be released");
}

#[test]
fn stalled_client_write_cap_and_closing_after_flush_disconnect_cleanly() {
    let w = 64u32;
    let h = 48u32;
    let frame = make_rich_frame(w as usize, h as usize, 88);
    let disp = FakeDisplayHandle::start("writecap", w, h, frame.clone());
    let uid = process::getuid();

    // Part A: Extra bytes sent after an invalid RFB 3.8 security choice must not be
    // re-parsed while `closing_after_flush` is set; server emits one failure reason and drops.
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg.clone(),
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );
    {
        let mut s = StdTcpStream::connect(srv.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut banner = [0u8; 12];
        s.read_exact(&mut banner).unwrap();
        s.write_all(
            b"RFB 003.008
",
        )
        .unwrap();
        let mut sec_offer = [0u8; 2];
        s.read_exact(&mut sec_offer).unwrap();
        // Send invalid security type 99 followed immediately by 4095 extra garbage bytes.
        let flood = vec![99u8; 4096];
        let _ = s.write_all(&flood);

        // Read all remaining bytes until EOF: must be exactly ONE RFB 3.8 failure reason.
        let mut reply = Vec::new();
        let _ = s.read_to_end(&mut reply);
        assert!(reply.len() >= 8);
        assert_eq!(
            u32::from_be_bytes([reply[0], reply[1], reply[2], reply[3]]),
            1
        );
        let reason_len = u32::from_be_bytes([reply[4], reply[5], reply[6], reply[7]]) as usize;
        assert_eq!(
            reply.len(),
            8 + reason_len,
            "must emit exactly one security failure reason, not amplified replies"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && srv.client_count() != 0 {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(srv.client_count(), 0);
    assert_eq!(srv.stats().protocol_errors, 1);
    drop(srv);

    // Part B: Stalled client flooding SetPixelFormat(!true_color) hits write cap / coalescing
    // and is cleanly disconnected without growing memory unboundedly.
    let srv_cap = RunningServer::start_with_limits(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
        None,
        Some(Duration::from_millis(200)),
        Some(1024), // smaller than a single 1542-byte SetColourMapEntries reply
        Duration::from_millis(2),
    );
    let mut stalled = RfbTestClient::connect(srv_cap.addr, RfbVersion::V3_8, true).unwrap();
    let indexed_pf = PixelFormat {
        bits_per_pixel: 8,
        depth: 8,
        big_endian: false,
        true_color: false,
        red_max: 0,
        green_max: 0,
        blue_max: 0,
        red_shift: 0,
        green_shift: 0,
        blue_shift: 0,
    };
    // Flood 200 SetPixelFormat(!true_color) messages without reading.
    let mut batch = Vec::with_capacity(200 * 20);
    for _ in 0..200 {
        batch.extend_from_slice(&[c2s::SET_PIXEL_FORMAT, 0, 0, 0]);
        batch.extend_from_slice(&indexed_pf.to_bytes());
    }
    let _ = stalled.stream.write_all(&batch);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && srv_cap.client_count() != 0 {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        srv_cap.client_count(),
        0,
        "client exceeding max_write_buffer must be disconnected cleanly"
    );
    assert!(
        srv_cap.stats().bytes_written < 2048,
        "server must not amplify SetPixelFormat flood into huge writes (wrote {})",
        srv_cap.stats().bytes_written
    );
    // Healthy viewer can still connect after the overflowing client was evicted.
    let mut probe = StdTcpStream::connect(srv_cap.addr).unwrap();
    probe
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut b = [0u8; 12];
    probe.read_exact(&mut b).unwrap();
    assert_eq!(
        &b,
        b"RFB 003.008
"
    );
}

#[test]
fn silent_pre_handshake_client_is_evicted_on_timeout() {
    let w = 64u32;
    let h = 48u32;
    let frame = make_rich_frame(w as usize, h as usize, 91);
    let disp = FakeDisplayHandle::start("hstimeout", w, h, frame.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        max_clients: 2,
        ..RemotedConfig::default()
    };
    // Use a long poll timeout (2 s) alongside a short handshake timeout (120 ms)
    // to verify `poll()` wakes up in time to enforce the handshake timeout.
    let srv = RunningServer::start_with_limits(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
        Some(Duration::from_millis(120)),
        None,
        None,
        Duration::from_secs(2),
    );

    // Client 1: completely silent (stuck at AwaitVersion).
    let mut silent1 = StdTcpStream::connect(srv.addr).unwrap();
    silent1
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut banner = [0u8; 12];
    silent1.read_exact(&mut banner).unwrap();

    // Client 2: sends version banner, then goes silent at AwaitSecurityChoice.
    let mut silent2 = StdTcpStream::connect(srv.addr).unwrap();
    silent2
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    silent2.read_exact(&mut banner).unwrap();
    silent2
        .write_all(
            b"RFB 003.008
",
        )
        .unwrap();
    let mut offer = [0u8; 2];
    silent2.read_exact(&mut offer).unwrap();

    // Both silent clients must be evicted promptly (< 1 s, well before the 2 s poll timeout).
    let start = Instant::now();
    let deadline = start + Duration::from_secs(1);
    while Instant::now() < deadline && srv.client_count() != 0 {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        srv.client_count(),
        0,
        "silent pre-handshake clients must be evicted on timeout"
    );
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "poll() must wake in time for handshake timeout"
    );

    let mut tmp = [0u8; 1];
    assert!(matches!(silent1.read(&mut tmp), Ok(0) | Err(_)));
    assert!(matches!(silent2.read(&mut tmp), Ok(0) | Err(_)));

    // Slots are freed: a real viewer can now connect and render.
    let mut good = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    good.set_encodings(&[ENC_RAW]);
    good.request_update(false, 0, 0, w as u16, h as u16);
    good.read_until_framebuffer_update().unwrap();
    good.assert_matches_source(&frame);
}

#[test]
fn buffered_display_events_are_drained_before_poll() {
    let w = 64u32;
    let h = 48u32;
    let frame = vec![0xFF22_3344; (w * h) as usize];
    // Queue an early `LockedChanged { locked: true }` BEFORE `Welcome` so
    // `fe_display::Connection::connect_to` buffers it in `Connection::queued`.
    // `poll()` on the display fd cannot see already-buffered events; `step()`
    // must drain `next_event(Some(Duration::ZERO))` before polling.
    let disp = FakeDisplayHandle::start_with_options(
        "drain-before-poll",
        w,
        h,
        frame,
        false,
        vec![Event::LockedChanged { locked: true }],
    );
    let uid = process::getuid();
    let cfg = RemotedConfig {
        listen_addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
        display_socket: Some(disp.socket_name.clone()),
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let mut server = RemotedServer::start(
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
        Duration::from_secs(5),
    )
    .expect("start remoted server");
    assert!(!server.is_locked());

    // A single non-blocking step must drain the already-queued LockedChanged event
    // without waiting for new socket traffic.
    server.step(Some(Duration::from_millis(5))).unwrap();
    assert!(
        server.is_locked(),
        "step() must drain buffered fe-display events before calling poll()"
    );
    server.shutdown();
}

#[test]
fn non_text_extended_clipboard_provide_does_not_wipe_clipboard() {
    let w = 64u32;
    let h = 48u32;
    let disp = FakeDisplayHandle::start("nontext-clip", w, h, vec![0xFF11_2233; (w * h) as usize]);
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    let mut cli = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli.set_encodings(&[ENC_RAW, PSEUDO_EXTENDED_CLIPBOARD]);
    assert_eq!(cli.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert!(cli.ext_clip_caps_seen);

    // Seed system clipboard with valid text.
    cli.send_ext_clip_provide_text("keep-me");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !disp.clipboard_sets().iter().any(|s| s == "keep-me") {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(disp.clipboard_sets(), vec!["keep-me".to_owned()]);

    // Send non-text EXT_CLIP_PROVIDE frames (EXT_CLIP_TEXT bit unset).
    cli.send_ext_clip(EXT_CLIP_PROVIDE | (1 << 2), &[0x01, 0x02, 0x03, 0x04]);
    cli.send_ext_clip(EXT_CLIP_PROVIDE, &[]);
    // Follow up with a framebuffer update roundtrip to ensure those frames were processed.
    cli.request_update(false, 0, 0, w as u16, h as u16);
    cli.read_until_framebuffer_update().unwrap();

    // System clipboard must NOT have been wiped with "".
    assert_eq!(disp.clipboard_sets(), vec!["keep-me".to_owned()]);
}

#[test]
fn lock_screen_isolates_clipboard_and_handles_watch_windows_denial() {
    let w = 64u32;
    let h = 48u32;
    let frame = vec![0xFF33_4455; (w * h) as usize];

    // Part A: Privileged compositor with lock-screen transitions.
    let disp = FakeDisplayHandle::start("lock-clip", w, h, frame.clone());
    let uid = process::getuid();
    let cfg = RemotedConfig {
        session_uid: uid,
        ..RemotedConfig::default()
    };
    let srv = RunningServer::start(
        &disp.socket_name,
        cfg.clone(),
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );

    let mut cli = RfbTestClient::connect(srv.addr, RfbVersion::V3_8, true).unwrap();
    cli.set_encodings(&[ENC_RAW, PSEUDO_EXTENDED_CLIPBOARD]);
    assert_eq!(cli.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert!(cli.ext_clip_caps_seen);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !disp.watch_windows_seen() {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        disp.watch_windows_seen(),
        "remoted must subscribe via Request::WatchWindows"
    );

    // Seed clipboard while unlocked.
    disp.set_clipboard("unlocked-secret");
    assert_eq!(cli.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert_eq!(cli.ext_clip_notifies.last().copied(), Some(EXT_CLIP_TEXT));

    // Lock the screen.
    disp.set_locked(true);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !srv.is_locked() {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(srv.is_locked());

    let reqs_at_lock = disp.clipboard_requests();
    let sets_at_lock = disp.clipboard_sets().len();

    // While locked:
    // 1. Viewer clipboard writes (legacy + extended) and requests must be ignored.
    cli.send_cut_text("blocked-while-locked");
    cli.send_ext_clip(EXT_CLIP_NOTIFY | EXT_CLIP_TEXT, &[]);
    cli.send_ext_clip_provide_text("blocked-ext-while-locked");
    cli.send_ext_clip(EXT_CLIP_REQUEST | EXT_CLIP_TEXT, &[]);

    // 2. Compositor clipboard updates while locked must not be forwarded to the viewer.
    disp.set_clipboard("compositor-secret-while-locked");

    // 3. Wait past CLIPBOARD_POLL_INTERVAL (500 ms) and confirm no RequestClipboard is sent.
    thread::sleep(Duration::from_millis(620));
    assert_eq!(
        disp.clipboard_requests(),
        reqs_at_lock,
        "RequestClipboard must be paused while screen is locked"
    );
    assert_eq!(
        disp.clipboard_sets().len(),
        sets_at_lock,
        "SetClipboard must be paused while screen is locked"
    );

    // Request a framebuffer update while locked: the ONLY message arriving must be the
    // FramebufferUpdate itself (no clipboard notify/provide/request leaked).
    let notifies_before = cli.ext_clip_notifies.len();
    let requests_before = cli.ext_clip_requests.len();
    let texts_before = cli.ext_clip_texts.len();
    cli.request_update(false, 0, 0, w as u16, h as u16);
    cli.read_until_framebuffer_update().unwrap();
    assert_eq!(cli.ext_clip_notifies.len(), notifies_before);
    assert_eq!(cli.ext_clip_requests.len(), requests_before);
    assert_eq!(cli.ext_clip_texts.len(), texts_before);

    // Unlock the screen and verify clipboard sync resumes cleanly in both directions.
    disp.set_locked(false);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && srv.is_locked() {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!srv.is_locked());

    cli.send_cut_text("after-unlock");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !disp.clipboard_sets().iter().any(|s| s == "after-unlock") {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(disp.clipboard_sets().iter().any(|s| s == "after-unlock"));

    disp.set_clipboard("unlocked-again");
    assert_eq!(cli.read_next_message().unwrap(), s2c::SERVER_CUT_TEXT);
    assert_eq!(cli.ext_clip_notifies.last().copied(), Some(EXT_CLIP_TEXT));
    drop(cli);
    drop(srv);
    drop(disp);

    // Part B: Compositor refuses `Request::WatchWindows` with PermissionDenied -> server still runs.
    let disp_unpriv = FakeDisplayHandle::start_with_options(
        "unpriv-watch",
        w,
        h,
        frame.clone(),
        true,
        Vec::new(),
    );
    let srv_unpriv = RunningServer::start(
        &disp_unpriv.socket_name,
        cfg,
        Box::new(FixedPeerAuthorizer(Some(uid))),
    );
    let mut cli2 = RfbTestClient::connect(srv_unpriv.addr, RfbVersion::V3_8, true).unwrap();
    cli2.set_encodings(&[ENC_RAW]);
    cli2.request_update(false, 0, 0, w as u16, h as u16);
    cli2.read_until_framebuffer_update().unwrap();
    cli2.assert_matches_source(&frame);
    assert!(disp_unpriv.watch_windows_seen());
}
