//! Non-blocking multi-client RFB server integrated with `fe-display` Capture
//! and Inject.

use alloc::collections::BTreeSet;
use core::fmt;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;

use fe_abi::input::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE};
use fe_display::{BufferSpec, Connection, Event, Input, KeyAction, Request};
use fe_ulib::Errno;
use fe_ulib::io::{Read, Write};
use fe_ulib::net::{TcpListener, TcpStream};
use fe_ulib::poll::{self, POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd};
use fe_ulib::prelude::*;
use fe_ulib::shm::SharedMemory;
use fe_ulib::signal;
use fe_ulib::time::Instant;

use crate::auth::{PeerAuthorizer, authorize_peer};
use crate::config::{ConfigError, RemotedConfig, validate_loopback_ip};
use crate::encode::{
    ClientEncodings, DamageRect, DamageRegion, UpdateBuild, build_framebuffer_update,
};
use crate::keysym::{is_command_modifier, is_shift_key, map_keysym};
use crate::pixel::PixelFormat;
use crate::rfb::{
    ClientMessage, EXT_CLIP_TEXT, ExtendedClipboard, MAX_CLIENT_READ_BUFFER, RfbError, RfbVersion,
    SEC_NONE, SERVER_BANNER, parse_client_message, parse_client_version, write_colour_map_entries,
    write_ext_clipboard_caps, write_ext_clipboard_notify, write_ext_clipboard_provide_text,
    write_ext_clipboard_request, write_reason_string, write_server_cut_text, write_server_init,
};
use crate::zlib::ZlibEncoder;

/// Maximum time a client may fail to drain its outgoing TCP buffer before disconnect.
pub const CLIENT_STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum time a newly connected client has to finish the RFB handshake.
pub const CLIENT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard ceiling on per-client queued outgoing bytes before disconnecting the viewer.
pub const MAX_CLIENT_WRITE_BUFFER: usize = 4 * 1024 * 1024;
/// Maximum simultaneous held keys tracked per client.
const MAX_PRESSED_KEYS_PER_CLIENT: usize = 128;
/// Interval between periodic compositor clipboard checks while clients are connected.
const CLIPBOARD_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Maximum bytes read from one client socket per `poll` iteration.
const READ_CHUNK_BYTES: usize = 16 * 1024;
/// Maximum outgoing buffer retained capacity after draining.
const KEEP_WRITE_CAPACITY: usize = 64 * 1024;

/// Errors returned while starting or stepping [`RemotedServer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerError {
    /// Invalid or non-loopback bind configuration.
    Config(ConfigError),
    /// System or socket I/O error.
    Io(Errno),
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServerError::Config(e) => fmt::Display::fmt(e, f),
            ServerError::Io(e) => write!(f, "remoted: I/O error: {e}"),
        }
    }
}

impl From<ConfigError> for ServerError {
    fn from(e: ConfigError) -> Self {
        ServerError::Config(e)
    }
}

impl From<Errno> for ServerError {
    fn from(e: Errno) -> Self {
        ServerError::Io(e)
    }
}

/// Diagnostic counters exposed for tests and monitoring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerStats {
    /// Total accepted and authorized TCP connections.
    pub accepted: u64,
    /// Connections dropped due to peer UID or loopback authorization failure.
    pub rejected_auth: u64,
    /// Connections dropped because `max_clients` was already reached.
    pub rejected_limit: u64,
    /// Connections disconnected due to protocol errors or malformed data.
    pub protocol_errors: u64,
    /// Frames captured from `fe-display`.
    pub frames_captured: u64,
    /// `FramebufferUpdate` messages encoded and queued.
    pub updates_sent: u64,
    /// Total TCP payload bytes written to clients.
    pub bytes_written: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandshakeState {
    AwaitVersion,
    AwaitSecurityChoice(RfbVersion),
    AwaitClientInit(RfbVersion),
    Active(RfbVersion),
}

struct RfbClient {
    id: u64,
    stream: TcpStream,
    state: HandshakeState,
    connected_at: Instant,
    read_buf: Vec<u8>,
    read_pos: usize,
    write_buf: Vec<u8>,
    write_pos: usize,
    last_write_progress: Instant,
    write_overflow: bool,
    closing_after_flush: bool,
    peer_eof: bool,

    // RFB session state
    pf: PixelFormat,
    caps: ClientEncodings,
    damage: DamageRegion,
    update_requested: bool,
    requested_rect: DamageRect,
    last_sent_seq: u64,
    cursor_sent: bool,
    pending_colour_map: bool,
    pending_desktop_size: Option<(u16, u16)>,
    ext_clip_caps_sent: bool,
    pending_ext_clip_request: bool,
    pending_ext_clip_provide: bool,
    pending_ext_clip_provide_text: Option<String>,
    pending_ext_clip_notify: Option<bool>,
    pending_cut_text: Option<String>,

    // Per-client input tracking (released automatically on disconnect)
    pressed_keys: BTreeSet<u16>,
    pressed_buttons: u8,
    last_pointer: Option<(i32, i32)>,

    // Persistent per-client zlib streams (RFC 6143 §7.7.6 / Zlib encoding)
    zlib_enc: ZlibEncoder,
    zrle_enc: ZlibEncoder,
}

impl RfbClient {
    fn new(id: u64, stream: TcpStream, fb_w: u16, fb_h: u16) -> Self {
        let now = Instant::now();
        let mut write_buf = Vec::with_capacity(256);
        write_buf.extend_from_slice(SERVER_BANNER);
        Self {
            id,
            stream,
            state: HandshakeState::AwaitVersion,
            connected_at: now,
            read_buf: Vec::with_capacity(4096),
            read_pos: 0,
            write_buf,
            write_pos: 0,
            last_write_progress: now,
            write_overflow: false,
            closing_after_flush: false,
            peer_eof: false,
            pf: PixelFormat::DEFAULT_BGRA32_LE,
            caps: ClientEncodings::default(),
            damage: DamageRegion::new(),
            update_requested: false,
            requested_rect: DamageRect::new(0, 0, fb_w, fb_h),
            last_sent_seq: 0,
            cursor_sent: false,
            pending_colour_map: false,
            pending_desktop_size: None,
            ext_clip_caps_sent: false,
            pending_ext_clip_request: false,
            pending_ext_clip_provide: false,
            pending_ext_clip_provide_text: None,
            pending_ext_clip_notify: None,
            pending_cut_text: None,
            pressed_keys: BTreeSet::new(),
            pressed_buttons: 0,
            last_pointer: None,
            zlib_enc: ZlibEncoder::new(),
            zrle_enc: ZlibEncoder::new(),
        }
    }

    fn is_active(&self) -> bool {
        matches!(self.state, HandshakeState::Active(_))
    }

    fn unread(&self) -> &[u8] {
        &self.read_buf[self.read_pos..]
    }

    fn consume_read(&mut self, n: usize) {
        self.read_pos += n;
        if self.read_pos == self.read_buf.len() {
            self.read_buf.clear();
            self.read_pos = 0;
            if self.read_buf.capacity() > KEEP_WRITE_CAPACITY {
                self.read_buf.shrink_to(4096);
            }
        } else if self.read_pos >= 8192 {
            let rem = self.read_buf.len() - self.read_pos;
            self.read_buf.copy_within(self.read_pos.., 0);
            self.read_buf.truncate(rem);
            self.read_pos = 0;
        }
    }

    fn has_pending_write(&self) -> bool {
        self.write_pos < self.write_buf.len()
    }

    fn pending_write_len(&self) -> usize {
        self.write_buf.len().saturating_sub(self.write_pos)
    }

    fn compact_write_buf(&mut self) {
        if self.write_pos > 0 {
            let rem = self.write_buf.len().saturating_sub(self.write_pos);
            self.write_buf.copy_within(self.write_pos.., 0);
            self.write_buf.truncate(rem);
            self.write_pos = 0;
        }
    }

    fn queue_bytes(&mut self, bytes: &[u8], max_write_buffer: usize) -> bool {
        if self.write_overflow {
            return false;
        }
        let was_empty = !self.has_pending_write();
        if !queue_bounded_bytes(
            &mut self.write_buf,
            &mut self.write_pos,
            bytes,
            max_write_buffer,
        ) {
            self.write_overflow = true;
            return false;
        }
        if was_empty && self.has_pending_write() {
            self.last_write_progress = Instant::now();
        }
        true
    }

    fn flush_writes(
        &mut self,
        stats: &mut ServerStats,
        stall_timeout: Duration,
    ) -> Result<(), Errno> {
        while self.write_pos < self.write_buf.len() {
            match self.stream.write(&self.write_buf[self.write_pos..]) {
                Ok(0) => return Err(Errno::EPIPE),
                Ok(n) => {
                    self.write_pos += n;
                    stats.bytes_written += n as u64;
                    self.last_write_progress = Instant::now();
                }
                Err(Errno::EAGAIN) => break,
                Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
        if self.write_pos == self.write_buf.len() {
            self.write_buf.clear();
            self.write_pos = 0;
            if self.write_buf.capacity() > KEEP_WRITE_CAPACITY {
                self.write_buf.shrink_to(KEEP_WRITE_CAPACITY);
            }
        } else {
            if self.write_pos >= KEEP_WRITE_CAPACITY {
                self.compact_write_buf();
            }
            if self.last_write_progress.elapsed() >= stall_timeout {
                return Err(Errno::ETIMEDOUT);
            }
        }
        Ok(())
    }

    fn read_socket(&mut self) -> Result<(), Errno> {
        if self.peer_eof {
            return Ok(());
        }
        let unread = self.unread().len();
        if unread >= MAX_CLIENT_READ_BUFFER {
            return Err(Errno::ENOBUFS);
        }
        let room = (MAX_CLIENT_READ_BUFFER - unread).min(READ_CHUNK_BYTES);
        let old_len = self.read_buf.len();
        self.read_buf.resize(old_len + room, 0);
        match self.stream.read(&mut self.read_buf[old_len..]) {
            Ok(0) => {
                self.read_buf.truncate(old_len);
                self.peer_eof = true;
                Ok(())
            }
            Ok(n) => {
                self.read_buf.truncate(old_len + n);
                Ok(())
            }
            Err(Errno::EAGAIN | Errno::EINTR) => {
                self.read_buf.truncate(old_len);
                Ok(())
            }
            Err(e) => {
                self.read_buf.truncate(old_len);
                Err(e)
            }
        }
    }
}

/// Complete remote desktop server managing `fe-display` capture/inject and up
/// to `max_clients` (<= 4) simultaneous RFB viewers.
pub struct RemotedServer {
    config: RemotedConfig,
    listener: TcpListener,
    local_addr: SocketAddr,
    display: Connection,
    authorizer: Box<dyn PeerAuthorizer>,

    // Capture shared memory and double-buffered frame tracking
    capture_shm: SharedMemory,
    capture_spec: BufferSpec,
    capture_pending: bool,
    fb_w: u16,
    fb_h: u16,
    curr_fb: Vec<u32>,
    prev_fb: Vec<u32>,
    prev_dirty_rects: Vec<DamageRect>,
    frame_seq: u64,

    // Active RFB client sessions
    next_client_id: u64,
    clients: Vec<RfbClient>,
    encode_scratch: Vec<u8>,

    // Clipboard synchronization & lock-screen isolation
    locked: bool,
    last_clipboard: String,
    clipboard_req_pending: bool,
    last_clipboard_poll: Instant,

    // Configurable resource/timeout limits
    handshake_timeout: Duration,
    stall_timeout: Duration,
    max_write_buffer: usize,

    // Counters
    stats: ServerStats,
}

impl RemotedServer {
    /// Start a new `remoted` server connected to `fe-display`.
    ///
    /// Refuses any non-loopback bind address before opening sockets.
    pub fn start(
        config: RemotedConfig,
        authorizer: Box<dyn PeerAuthorizer>,
        connect_timeout: Duration,
    ) -> Result<Self, ServerError> {
        // Security invariant: Security Type None is allowed ONLY on 127.0.0.1.
        validate_loopback_ip(IpAddr::V4(*config.listen_addr.ip()))?;
        if config.max_clients == 0 || config.max_clients > crate::config::MAX_CLIENTS_LIMIT {
            return Err(ServerError::Config(ConfigError::InvalidValue {
                field: "max_clients",
                value: config.max_clients.to_string(),
            }));
        }

        let display_name = match &config.display_socket {
            Some(s) if !s.is_empty() => s.clone(),
            _ => fe_display::socket_name(),
        };
        let mut display =
            Connection::connect_to(&display_name, "org.ferrite.remoted", connect_timeout)?;

        let listener = TcpListener::bind(SocketAddr::V4(config.listen_addr))?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;

        let screen = display.welcome().screen;
        let fb_w = screen.width.clamp(1, u32::from(u16::MAX)) as u16;
        let fb_h = screen.height.clamp(1, u32::from(u16::MAX)) as u16;

        // Subscribe to lock-state changes (`Event::LockedChanged`). If the compositor
        // refuses `WatchWindows` with `Event::Error` (unprivileged connection),
        // `drain_display_events` ignores that error gracefully.
        let _ = display.send(&Request::WatchWindows);

        let (capture_shm, capture_spec) = alloc_capture_buffer(fb_w, fb_h)?;
        display.send(&Request::Capture(capture_spec))?;

        let pixel_count = usize::from(fb_w) * usize::from(fb_h);
        Ok(Self {
            config,
            listener,
            local_addr,
            display,
            authorizer,
            capture_shm,
            capture_spec,
            capture_pending: true,
            fb_w,
            fb_h,
            curr_fb: vec![0u32; pixel_count],
            prev_fb: vec![0u32; pixel_count],
            prev_dirty_rects: Vec::new(),
            frame_seq: 0,
            next_client_id: 1,
            clients: Vec::new(),
            encode_scratch: Vec::with_capacity(64 * 1024),
            locked: false,
            last_clipboard: String::new(),
            clipboard_req_pending: false,
            last_clipboard_poll: Instant::now(),
            handshake_timeout: CLIENT_HANDSHAKE_TIMEOUT,
            stall_timeout: CLIENT_STALL_TIMEOUT,
            max_write_buffer: MAX_CLIENT_WRITE_BUFFER,
            stats: ServerStats::default(),
        })
    }

    /// Override the pre-authentication RFB handshake timeout (default [`CLIENT_HANDSHAKE_TIMEOUT`]).
    pub fn set_handshake_timeout(&mut self, timeout: Duration) {
        self.handshake_timeout = timeout;
    }

    /// Override the stalled outgoing-write timeout (default [`CLIENT_STALL_TIMEOUT`]).
    pub fn set_stall_timeout(&mut self, timeout: Duration) {
        self.stall_timeout = timeout;
    }

    /// Override the per-client outgoing write buffer ceiling (default [`MAX_CLIENT_WRITE_BUFFER`]).
    pub fn set_max_write_buffer(&mut self, limit: usize) {
        self.max_write_buffer = limit.max(64);
    }

    /// Whether the compositor has reported that the screen is currently locked.
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Actual bound loopback TCP address (useful when binding port `0` in tests).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Current connected viewer count (handshaking + active).
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Current framebuffer dimensions `(width, height)`.
    pub fn screen_size(&self) -> (u16, u16) {
        (self.fb_w, self.fb_h)
    }

    /// Snapshot of server diagnostic counters.
    pub fn stats(&self) -> ServerStats {
        self.stats
    }

    /// Run the daemon loop until `SIGTERM` or `SIGINT`, or until the display
    /// server disconnects.
    pub fn run_until_signal(&mut self) -> Result<(), ServerError> {
        let _ = signal::notify(signal::SIGTERM);
        let _ = signal::notify(signal::SIGINT);
        let _ = signal::ignore(signal::SIGPIPE);

        loop {
            if let Some(sig) = signal::take()
                && (sig == signal::SIGTERM || sig == signal::SIGINT)
            {
                self.shutdown();
                return Ok(());
            }
            match self.step(Some(Duration::from_millis(50))) {
                Ok(()) => {}
                Err(ServerError::Io(Errno::EINTR)) => {}
                Err(e) => {
                    self.shutdown();
                    return Err(e);
                }
            }
        }
    }

    /// Disconnect all clients cleanly and release any keys or buttons they held.
    pub fn shutdown(&mut self) {
        while let Some(client) = self.clients.pop() {
            self.release_client_inputs(&client);
        }
    }

    /// Execute one non-blocking `poll` cycle over the TCP listener, display
    /// socket, and all connected RFB viewers.
    pub fn step(&mut self, timeout: Option<Duration>) -> Result<(), ServerError> {
        // Drain any `fe-display` events already buffered inside `Connection`
        // before calling `poll()`, because `poll()` only observes unread socket bytes.
        self.drain_display_events()?;

        // Flush any pending client writes and dispatch ready updates so polling
        // only waits when work actually needs I/O.
        self.dispatch_ready_clients();

        let mut fds: Vec<PollFd> = Vec::with_capacity(2 + self.clients.len());
        fds.push(poll::pollfd(&self.listener, POLLIN));
        fds.push(poll::pollfd(&self.display, POLLIN));
        for c in &self.clients {
            let mut ev = 0u16;
            if !c.closing_after_flush
                && !c.write_overflow
                && !c.peer_eof
                && c.unread().len() < MAX_CLIENT_READ_BUFFER
            {
                ev |= POLLIN;
            }
            if c.has_pending_write() {
                ev |= POLLOUT;
            }
            fds.push(poll::pollfd(&c.stream, ev));
        }

        let mut effective_timeout = timeout;
        let mut clamp_timeout = |d: Duration| {
            effective_timeout = Some(match effective_timeout {
                Some(cur) => cur.min(d),
                None => d,
            });
        };
        if !self.clients.is_empty() {
            if !self.locked && self.clients.iter().any(RfbClient::is_active) {
                let clip_left =
                    CLIPBOARD_POLL_INTERVAL.saturating_sub(self.last_clipboard_poll.elapsed());
                clamp_timeout(clip_left);
            }
            for c in &self.clients {
                if !c.is_active() {
                    let hs_left = self
                        .handshake_timeout
                        .saturating_sub(c.connected_at.elapsed());
                    clamp_timeout(hs_left);
                }
                if c.has_pending_write() {
                    let stall_left = self
                        .stall_timeout
                        .saturating_sub(c.last_write_progress.elapsed());
                    clamp_timeout(stall_left);
                }
            }
        }

        let ready = match poll::poll(&mut fds, effective_timeout) {
            Ok(n) => n,
            Err(Errno::EINTR) => return Err(ServerError::Io(Errno::EINTR)),
            Err(e) => return Err(ServerError::Io(e)),
        };

        let polled_clients = self.clients.len();
        if ready > 0 {
            // 1. Accept incoming TCP connections.
            if fds[0].revents & POLLIN != 0 {
                self.accept_pending();
            }

            // 2. Drain display server events (`ScreenDamage`, `ScreenChanged`, `Clipboard`, `LockedChanged`).
            if fds[1].revents & (POLLIN | POLLHUP | POLLERR) != 0 {
                self.drain_display_events()?;
            }

            // 3. Process client socket reads and writes for clients present in `fds`.
            // Defer any exclusive (`shared = 0`) eviction until after the loop so
            // `self.clients` indices stay aligned with `fds[2 + idx]`.
            let mut drop_flags = vec![false; self.clients.len()];
            let mut exclusive_keep_id: Option<u64> = None;
            for idx in 0..polled_clients {
                let rev = fds[2 + idx].revents;
                let mut drop_client = self.clients[idx].write_overflow;
                let mut client_exclusive: Option<u64> = None;

                if !drop_client
                    && rev & POLLOUT != 0
                    && self.clients[idx]
                        .flush_writes(&mut self.stats, self.stall_timeout)
                        .is_err()
                {
                    drop_client = true;
                }
                if !drop_client {
                    if self.clients[idx].closing_after_flush {
                        if rev & (POLLHUP | POLLERR) != 0 {
                            drop_client = true;
                        }
                    } else if rev & (POLLIN | POLLHUP | POLLERR) != 0 {
                        if self.clients[idx].read_socket().is_err() {
                            drop_client = true;
                        } else {
                            match self.process_client_input(idx) {
                                Ok(keep_id) => client_exclusive = keep_id,
                                Err(_) => drop_client = true,
                            }
                        }
                    }
                }
                if !drop_client && self.clients[idx].write_overflow {
                    drop_client = true;
                }
                if !drop_client
                    && self.clients[idx]
                        .flush_writes(&mut self.stats, self.stall_timeout)
                        .is_err()
                {
                    drop_client = true;
                }
                if !drop_client
                    && self.clients[idx].closing_after_flush
                    && !self.clients[idx].has_pending_write()
                {
                    drop_client = true;
                }
                if !drop_client
                    && self.clients[idx].peer_eof
                    && self.clients[idx].unread().is_empty()
                {
                    drop_client = true;
                }
                if drop_client {
                    drop_flags[idx] = true;
                } else if let Some(id) = client_exclusive {
                    exclusive_keep_id = Some(id);
                }
            }

            for (idx, c) in self.clients.iter().enumerate().skip(polled_clients) {
                if c.write_overflow || (c.closing_after_flush && !c.has_pending_write()) {
                    drop_flags[idx] = true;
                }
            }
            if let Some(keep_id) = exclusive_keep_id {
                for (idx, c) in self.clients.iter().enumerate() {
                    if c.id != keep_id {
                        drop_flags[idx] = true;
                    }
                }
            }
            for idx in (0..self.clients.len()).rev() {
                if drop_flags[idx] {
                    let client = self.clients.swap_remove(idx);
                    self.release_client_inputs(&client);
                }
            }
        }

        // Check periodic clipboard sync while unlocked and active viewers exist.
        if !self.locked
            && self.clients.iter().any(RfbClient::is_active)
            && !self.clipboard_req_pending
            && self.last_clipboard_poll.elapsed() >= CLIPBOARD_POLL_INTERVAL
        {
            self.last_clipboard_poll = Instant::now();
            if self.display.send(&Request::RequestClipboard).is_ok() {
                self.clipboard_req_pending = true;
            }
        }

        // Check for handshake timeouts, stalled writes, and write-buffer overflow even if no poll event fired.
        let mut expired = Vec::new();
        for (idx, c) in self.clients.iter().enumerate() {
            let handshake_expired =
                !c.is_active() && c.connected_at.elapsed() >= self.handshake_timeout;
            let write_stalled =
                c.has_pending_write() && c.last_write_progress.elapsed() >= self.stall_timeout;
            if handshake_expired || write_stalled || c.write_overflow {
                expired.push(idx);
            }
        }
        for idx in expired.into_iter().rev() {
            let client = self.clients.swap_remove(idx);
            self.release_client_inputs(&client);
        }

        // Request next capture if we have viewers and none is in flight.
        if !self.clients.is_empty() && !self.capture_pending {
            self.display.send(&Request::Capture(self.capture_spec))?;
            self.capture_pending = true;
        }

        // Encode and flush any newly ready framebuffer updates or clipboard notices.
        self.dispatch_ready_clients();
        Ok(())
    }

    fn accept_pending(&mut self) {
        loop {
            match self.listener.accept() {
                Ok((stream, peer_addr)) => {
                    if self.clients.len() >= self.config.max_clients {
                        self.stats.rejected_limit += 1;
                        drop(stream);
                        continue;
                    }
                    if authorize_peer(
                        self.authorizer.as_ref(),
                        peer_addr,
                        self.local_addr,
                        self.config.session_uid,
                    )
                    .is_err()
                    {
                        self.stats.rejected_auth += 1;
                        drop(stream);
                        continue;
                    }
                    if stream.set_nonblocking(true).is_err() {
                        drop(stream);
                        continue;
                    }
                    let _ = stream.set_nodelay(true);
                    let id = self.next_client_id;
                    self.next_client_id += 1;
                    self.stats.accepted += 1;
                    let mut client = RfbClient::new(id, stream, self.fb_w, self.fb_h);
                    let _ = client.flush_writes(&mut self.stats, self.stall_timeout);
                    self.clients.push(client);
                }
                Err(Errno::EAGAIN) => break,
                Err(_) => break,
            }
        }
    }

    fn drain_display_events(&mut self) -> Result<(), ServerError> {
        while let Some(event) = self.display.next_event(Some(Duration::ZERO))? {
            match event {
                Event::ScreenDamage { rects } => {
                    self.capture_pending = false;
                    self.handle_screen_damage(&rects);
                }
                Event::ScreenChanged { screen } => {
                    self.handle_screen_changed(screen.width, screen.height)?;
                }
                Event::Clipboard { text } => {
                    self.clipboard_req_pending = false;
                    if !self.locked {
                        self.handle_display_clipboard(text);
                    }
                }
                Event::LockedChanged { locked } => {
                    self.handle_locked_changed(locked);
                }
                Event::Error { request, .. } => {
                    if request == Request::Capture(self.capture_spec).kind() {
                        self.capture_pending = false;
                    } else if request == Request::RequestClipboard.kind() {
                        self.clipboard_req_pending = false;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn handle_screen_damage(&mut self, raw_rects: &[fe_display::Rect]) {
        self.stats.frames_captured += 1;
        let stride = usize::from(self.fb_w);
        let shm_pixels = self.capture_shm.as_u32_slice();
        let expected_len = stride * usize::from(self.fb_h);
        if shm_pixels.len() < expected_len {
            return;
        }

        // Sync `prev_fb` with the previous frame in O(previous_damage) time.
        if self.frame_seq > 0 {
            for r in self.prev_dirty_rects.drain(..) {
                copy_rect_pixels(&self.curr_fb, &mut self.prev_fb, stride, r);
            }
        }

        // Collect clipped incoming damage rects (empty list on first capture implies full screen).
        let mut clipped = Vec::new();
        for &r in raw_rects {
            if let Some(dr) = DamageRect::from_display_rect(r, self.fb_w, self.fb_h) {
                clipped.push(dr);
            }
        }
        if clipped.is_empty() && self.frame_seq == 0 {
            clipped.push(DamageRect::new(0, 0, self.fb_w, self.fb_h));
        }

        // Copy newly damaged pixels from shared memory into `curr_fb`.
        for &r in &clipped {
            copy_rect_pixels(shm_pixels, &mut self.curr_fb, stride, r);
        }

        if self.frame_seq == 0 {
            self.prev_fb.copy_from_slice(&self.curr_fb);
        }
        self.prev_dirty_rects = clipped.clone();
        self.frame_seq += 1;

        // Distribute damage to every active viewer, coalescing when a viewer is busy.
        for c in &mut self.clients {
            if !c.is_active() {
                continue;
            }
            if !c.damage.is_empty() {
                c.damage.coalesced_multi_frame = true;
            }
            for &r in &clipped {
                c.damage.add_rect(r, self.fb_w, self.fb_h);
            }
        }
    }

    fn handle_screen_changed(&mut self, width: u32, height: u32) -> Result<(), ServerError> {
        let new_w = width.clamp(1, u32::from(u16::MAX)) as u16;
        let new_h = height.clamp(1, u32::from(u16::MAX)) as u16;
        let (shm, spec) = alloc_capture_buffer(new_w, new_h)?;
        self.capture_shm = shm;
        self.capture_spec = spec;
        self.fb_w = new_w;
        self.fb_h = new_h;
        let count = usize::from(new_w) * usize::from(new_h);
        self.curr_fb = vec![0u32; count];
        self.prev_fb = vec![0u32; count];
        self.prev_dirty_rects.clear();
        self.frame_seq = 0;

        for c in &mut self.clients {
            if c.is_active() {
                c.pending_desktop_size = Some((0, 0));
                c.damage.set_full(new_w, new_h);
                c.requested_rect = DamageRect::new(0, 0, new_w, new_h);
                c.last_sent_seq = 0;
            }
        }
        self.display.send(&Request::Capture(self.capture_spec))?;
        self.capture_pending = true;
        Ok(())
    }

    fn handle_locked_changed(&mut self, locked: bool) {
        self.locked = locked;
        if locked {
            for c in &mut self.clients {
                c.pending_ext_clip_request = false;
                c.pending_ext_clip_provide = false;
                c.pending_ext_clip_provide_text = None;
                c.pending_ext_clip_notify = None;
                c.pending_cut_text = None;
            }
        }
    }

    fn handle_display_clipboard(&mut self, text: String) {
        if self.locked {
            return;
        }
        let changed = text != self.last_clipboard;
        if changed {
            self.last_clipboard = text.clone();
        }
        for c in &mut self.clients {
            if !c.is_active() {
                continue;
            }
            if c.pending_ext_clip_provide {
                c.pending_ext_clip_provide = false;
                if c.caps.extended_clipboard {
                    c.pending_ext_clip_provide_text = Some(text.clone());
                }
            } else if changed {
                if c.caps.extended_clipboard {
                    c.pending_ext_clip_notify = Some(!text.is_empty());
                } else {
                    c.pending_cut_text = Some(text.clone());
                }
            }
        }
    }

    fn process_client_input(&mut self, idx: usize) -> Result<Option<u64>, RfbError> {
        let mut disconnect_others_for: Option<u64> = None;

        loop {
            if self.clients[idx].closing_after_flush || self.clients[idx].write_overflow {
                break;
            }
            let state = self.clients[idx].state;
            match state {
                HandshakeState::AwaitVersion => {
                    if self.clients[idx].unread().len() < 12 {
                        break;
                    }
                    let banner: [u8; 12] =
                        self.clients[idx].unread()[..12].try_into().expect("len 12");
                    self.clients[idx].consume_read(12);
                    let ver = match parse_client_version(&banner) {
                        Ok(v) => v,
                        Err(e) => {
                            self.stats.protocol_errors += 1;
                            return Err(e);
                        }
                    };
                    match ver {
                        RfbVersion::V3_3 => {
                            let max_buf = self.max_write_buffer;
                            self.clients[idx]
                                .queue_bytes(&u32::from(SEC_NONE).to_be_bytes(), max_buf);
                            self.clients[idx].state = HandshakeState::AwaitClientInit(ver);
                        }
                        RfbVersion::V3_7 | RfbVersion::V3_8 => {
                            let max_buf = self.max_write_buffer;
                            self.clients[idx].queue_bytes(&[1, SEC_NONE], max_buf);
                            self.clients[idx].state = HandshakeState::AwaitSecurityChoice(ver);
                        }
                    }
                }
                HandshakeState::AwaitSecurityChoice(ver) => {
                    let Some(&choice) = self.clients[idx].unread().first() else {
                        break;
                    };
                    self.clients[idx].consume_read(1);
                    if choice != SEC_NONE {
                        self.stats.protocol_errors += 1;
                        if ver == RfbVersion::V3_8 {
                            let mut err_buf = Vec::new();
                            err_buf.extend_from_slice(&1u32.to_be_bytes());
                            write_reason_string(
                                "only security type None on loopback is supported",
                                &mut err_buf,
                            );
                            let max_buf = self.max_write_buffer;
                            self.clients[idx].queue_bytes(&err_buf, max_buf);
                            self.clients[idx].closing_after_flush = true;
                            break;
                        }
                        return Err(RfbError::BadSecurityType(choice));
                    }
                    if ver == RfbVersion::V3_8 {
                        let max_buf = self.max_write_buffer;
                        self.clients[idx].queue_bytes(&0u32.to_be_bytes(), max_buf);
                    }
                    self.clients[idx].state = HandshakeState::AwaitClientInit(ver);
                }
                HandshakeState::AwaitClientInit(ver) => {
                    let Some(&shared) = self.clients[idx].unread().first() else {
                        break;
                    };
                    self.clients[idx].consume_read(1);
                    if shared == 0 {
                        disconnect_others_for = Some(self.clients[idx].id);
                    }
                    let mut init = Vec::with_capacity(64);
                    write_server_init(
                        self.fb_w,
                        self.fb_h,
                        PixelFormat::DEFAULT_BGRA32_LE,
                        &self.config.desktop_name,
                        &mut init,
                    );
                    let max_buf = self.max_write_buffer;
                    let c = &mut self.clients[idx];
                    c.queue_bytes(&init, max_buf);
                    c.state = HandshakeState::Active(ver);
                    c.damage.set_full(self.fb_w, self.fb_h);
                    c.last_sent_seq = 0;
                    if !self.capture_pending {
                        let _ = self.display.send(&Request::Capture(self.capture_spec));
                        self.capture_pending = true;
                    }
                }
                HandshakeState::Active(_) => {
                    let parsed = match parse_client_message(self.clients[idx].unread()) {
                        Ok(Some(v)) => v,
                        Ok(None) => break,
                        Err(e) => {
                            self.stats.protocol_errors += 1;
                            return Err(e);
                        }
                    };
                    let (msg, consumed) = parsed;
                    self.clients[idx].consume_read(consumed);
                    self.handle_client_message(idx, msg);
                }
            }
        }

        Ok(disconnect_others_for)
    }

    fn handle_client_message(&mut self, idx: usize, msg: ClientMessage) {
        match msg {
            ClientMessage::SetPixelFormat(pf) => {
                let c = &mut self.clients[idx];
                c.pf = pf;
                c.cursor_sent = false;
                // Coalesce `SetColourMapEntries` into `dispatch_ready_clients` so
                // backed-up or flooding clients cannot amplify 20-byte requests into
                // unbounded outgoing buffers.
                c.pending_colour_map = !pf.true_color;
                c.damage.set_full(self.fb_w, self.fb_h);
                c.last_sent_seq = 0;
            }
            ClientMessage::SetEncodings(ids) => {
                let caps = ClientEncodings::from_list(&ids);
                let max_buf = self.max_write_buffer;
                let locked = self.locked;
                let has_clip = !self.last_clipboard.is_empty();
                let c = &mut self.clients[idx];
                let newly_ext_desktop = caps.extended_desktop_size && !c.caps.extended_desktop_size;
                let newly_cursor = caps.cursor && !c.caps.cursor;
                let newly_ext_clip = caps.extended_clipboard && !c.ext_clip_caps_sent;
                c.caps = caps;
                if newly_ext_desktop {
                    c.pending_desktop_size = Some((0, 0));
                }
                if newly_cursor {
                    c.cursor_sent = false;
                }
                if newly_ext_clip {
                    c.ext_clip_caps_sent = true;
                    let mut wire = Vec::new();
                    write_ext_clipboard_caps(&mut wire);
                    c.queue_bytes(&wire, max_buf);
                    if !locked && has_clip {
                        c.pending_ext_clip_notify = Some(true);
                    }
                }
            }
            ClientMessage::FramebufferUpdateRequest {
                incremental,
                x,
                y,
                width,
                height,
            } => {
                let req = DamageRect::new(x, y, width, height)
                    .clip(self.fb_w, self.fb_h)
                    .unwrap_or_else(|| DamageRect::new(0, 0, self.fb_w, self.fb_h));
                let c = &mut self.clients[idx];
                c.update_requested = true;
                c.requested_rect = req;
                if !incremental {
                    c.damage.add_rect(req, self.fb_w, self.fb_h);
                    c.damage.coalesced_multi_frame = true;
                    c.last_sent_seq = 0;
                }
            }
            ClientMessage::KeyEvent { down, keysym } => {
                if self.config.view_only {
                    return;
                }
                self.inject_key_event(idx, down, keysym);
            }
            ClientMessage::PointerEvent { button_mask, x, y } => {
                if self.config.view_only {
                    return;
                }
                self.inject_pointer_event(idx, button_mask, x, y);
            }
            ClientMessage::ClientCutText(text) => {
                if self.config.view_only {
                    return;
                }
                self.apply_client_clipboard(idx, text);
            }
            ClientMessage::ExtendedClipboard(ext) => {
                self.handle_extended_clipboard(idx, ext);
            }
            ClientMessage::SetDesktopSize { .. } => {
                // Screen-only ExtendedDesktopSize: acknowledge with reason=1 (client), status=1 (prohibited).
                let c = &mut self.clients[idx];
                if c.caps.extended_desktop_size {
                    c.pending_desktop_size = Some((1, 1));
                }
            }
        }
    }

    fn inject_key_event(&mut self, idx: usize, down: bool, keysym: u32) {
        if let Some(input) = decide_key_injection(&mut self.clients[idx].pressed_keys, down, keysym)
        {
            let _ = self.display.send(&Request::Inject(input));
        }
    }

    fn inject_pointer_event(&mut self, idx: usize, button_mask: u8, x: u16, y: u16) {
        let cx = i32::from(x.min(self.fb_w.saturating_sub(1)));
        let cy = i32::from(y.min(self.fb_h.saturating_sub(1)));

        let prev_pos = self.clients[idx].last_pointer;
        if prev_pos != Some((cx, cy)) {
            self.clients[idx].last_pointer = Some((cx, cy));
            let _ = self
                .display
                .send(&Request::Inject(Input::PointerMotion { x: cx, y: cy }));
        }

        let prev_mask = self.clients[idx].pressed_buttons;
        // Track both mouse buttons (0x01, 0x02, 0x04, 0x80) and scroll bits
        // (0x08..=0x40) so wheel pulses fire strictly on rising edges.
        let tracked_bits: u8 = 0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x20 | 0x40 | 0x80;
        self.clients[idx].pressed_buttons = button_mask & tracked_bits;

        for (bit, btn) in [
            (0x01u8, BTN_LEFT),
            (0x02u8, BTN_MIDDLE),
            (0x04u8, BTN_RIGHT),
            (0x80u8, BTN_SIDE),
        ] {
            let was = (prev_mask & bit) != 0;
            let now = (button_mask & bit) != 0;
            if was != now {
                let _ = self.display.send(&Request::Inject(Input::Button {
                    button: btn,
                    pressed: now,
                }));
            }
        }

        let (dx, dy) = compute_wheel_delta(prev_mask, button_mask);
        if dx != 0 || dy != 0 {
            let _ = self.display.send(&Request::Inject(Input::Wheel { dx, dy }));
        }
    }

    fn apply_client_clipboard(&mut self, source_idx: usize, text: String) {
        if self.locked {
            return;
        }
        self.last_clipboard = text.clone();
        let _ = self
            .display
            .send(&Request::SetClipboard { text: text.clone() });
        let source_id = self.clients[source_idx].id;
        for c in &mut self.clients {
            if !c.is_active() || c.id == source_id {
                continue;
            }
            if c.caps.extended_clipboard {
                c.pending_ext_clip_notify = Some(!text.is_empty());
            } else {
                c.pending_cut_text = Some(text.clone());
            }
        }
    }

    fn handle_extended_clipboard(&mut self, idx: usize, ext: ExtendedClipboard) {
        match ext {
            ExtendedClipboard::Caps { .. } => {
                let max_buf = self.max_write_buffer;
                let locked = self.locked;
                let has_clip = !self.last_clipboard.is_empty();
                let c = &mut self.clients[idx];
                c.caps.extended_clipboard = true;
                if !c.ext_clip_caps_sent {
                    c.ext_clip_caps_sent = true;
                    let mut wire = Vec::new();
                    write_ext_clipboard_caps(&mut wire);
                    c.queue_bytes(&wire, max_buf);
                }
                if !locked && has_clip {
                    c.pending_ext_clip_notify = Some(true);
                }
            }
            ExtendedClipboard::Peek => {
                let has_text = !self.locked && !self.last_clipboard.is_empty();
                self.clients[idx].pending_ext_clip_notify = Some(has_text);
            }
            ExtendedClipboard::Notify { formats } => {
                if !self.config.view_only && !self.locked && (formats & EXT_CLIP_TEXT) != 0 {
                    // Coalesce requests through `dispatch_ready_clients` so backed-up
                    // clients cannot amplify `Notify` floods.
                    self.clients[idx].pending_ext_clip_request = true;
                }
            }
            ExtendedClipboard::Request { formats } => {
                if !self.locked && (formats & EXT_CLIP_TEXT) != 0 {
                    self.clients[idx].pending_ext_clip_provide = true;
                    if !self.clipboard_req_pending {
                        if self.display.send(&Request::RequestClipboard).is_ok() {
                            self.clipboard_req_pending = true;
                        } else {
                            // Fall back to cached clipboard if display request cannot be sent.
                            self.clients[idx].pending_ext_clip_provide = false;
                            self.clients[idx].pending_ext_clip_provide_text =
                                Some(self.last_clipboard.clone());
                        }
                    }
                }
            }
            ExtendedClipboard::ProvideText(text) => {
                if !self.config.view_only && !self.locked {
                    self.apply_client_clipboard(idx, text);
                }
            }
            ExtendedClipboard::ProvideOther { .. } => {
                // Non-text formats are unsupported; ignore without clearing the clipboard.
            }
        }
    }

    fn release_client_inputs(&mut self, client: &RfbClient) {
        if self.config.view_only {
            return;
        }
        for &code in &client.pressed_keys {
            let held_by_other = self
                .clients
                .iter()
                .any(|other| other.pressed_keys.contains(&code));
            if !held_by_other {
                let _ = self.display.send(&Request::Inject(Input::Key {
                    code,
                    action: KeyAction::Released,
                }));
            }
        }
        for (bit, btn) in [
            (0x01u8, BTN_LEFT),
            (0x02u8, BTN_MIDDLE),
            (0x04u8, BTN_RIGHT),
            (0x80u8, BTN_SIDE),
        ] {
            if (client.pressed_buttons & bit) != 0 {
                let held_by_other = self
                    .clients
                    .iter()
                    .any(|other| (other.pressed_buttons & bit) != 0);
                if !held_by_other {
                    let _ = self.display.send(&Request::Inject(Input::Button {
                        button: btn,
                        pressed: false,
                    }));
                }
            }
        }
    }

    fn dispatch_ready_clients(&mut self) {
        let mut to_remove = Vec::new();
        let max_buf = self.max_write_buffer;
        let stall_timeout = self.stall_timeout;
        let locked = self.locked;
        for idx in 0..self.clients.len() {
            if self.clients[idx].write_overflow {
                to_remove.push(idx);
                continue;
            }
            if !self.clients[idx].is_active()
                || self.clients[idx].closing_after_flush
                || self.clients[idx].has_pending_write()
            {
                continue;
            }

            // Deliver coalesced control & clipboard messages only while outgoing queue is idle.
            if self.clients[idx].pending_colour_map {
                self.clients[idx].pending_colour_map = false;
                let mut cm = Vec::with_capacity(6 + 256 * 6);
                write_colour_map_entries(&mut cm);
                self.clients[idx].queue_bytes(&cm, max_buf);
            }
            if !locked && !self.clients[idx].write_overflow {
                if self.clients[idx].pending_ext_clip_request {
                    self.clients[idx].pending_ext_clip_request = false;
                    let mut wire = Vec::new();
                    write_ext_clipboard_request(&mut wire);
                    self.clients[idx].queue_bytes(&wire, max_buf);
                }
                if let Some(text) = self.clients[idx].pending_ext_clip_provide_text.take() {
                    let mut wire = Vec::new();
                    write_ext_clipboard_provide_text(&text, &mut wire);
                    self.clients[idx].queue_bytes(&wire, max_buf);
                }
                if let Some(has_text) = self.clients[idx].pending_ext_clip_notify.take() {
                    let mut wire = Vec::new();
                    write_ext_clipboard_notify(has_text, &mut wire);
                    self.clients[idx].queue_bytes(&wire, max_buf);
                } else if let Some(text) = self.clients[idx].pending_cut_text.take() {
                    let mut wire = Vec::new();
                    write_server_cut_text(&text, &mut wire);
                    self.clients[idx].queue_bytes(&wire, max_buf);
                }
            }

            if self.clients[idx].write_overflow {
                to_remove.push(idx);
                continue;
            }

            // Encode one FramebufferUpdate only when the client asked for one
            // and has something to send (and we have captured at least one frame).
            let should_send_update = self.clients[idx].update_requested
                && self.frame_seq > 0
                && (!self.clients[idx].damage.is_empty()
                    || self.clients[idx].pending_desktop_size.is_some()
                    || (self.clients[idx].caps.cursor && !self.clients[idx].cursor_sent));

            if should_send_update {
                let req = self.clients[idx].requested_rect;
                let send_desktop = self.clients[idx].pending_desktop_size.take();
                let send_cursor = self.clients[idx].caps.cursor && !self.clients[idx].cursor_sent;
                let allow_copy_rect = self.clients[idx].last_sent_seq > 0
                    && self.clients[idx].last_sent_seq + 1 == self.frame_seq
                    && !self.clients[idx].damage.coalesced_multi_frame;

                let rects = self.clients[idx].damage.take_for_request(req);
                if !rects.is_empty() || send_desktop.is_some() || send_cursor {
                    let c = &mut self.clients[idx];
                    let ctx = UpdateBuild {
                        curr_fb: &self.curr_fb,
                        prev_fb: &self.prev_fb,
                        fb_w: self.fb_w,
                        fb_h: self.fb_h,
                        pf: &c.pf,
                        caps: c.caps,
                        allow_copy_rect,
                        send_cursor,
                        send_desktop_size: send_desktop,
                    };
                    if !c.has_pending_write() {
                        c.last_write_progress = Instant::now();
                    }
                    build_framebuffer_update(
                        &ctx,
                        &rects,
                        &mut c.zlib_enc,
                        &mut c.zrle_enc,
                        &mut self.encode_scratch,
                        &mut c.write_buf,
                    );
                    if c.pending_write_len() > max_buf {
                        c.write_overflow = true;
                        c.write_buf.clear();
                        c.write_pos = 0;
                        to_remove.push(idx);
                        continue;
                    }
                    if send_cursor {
                        c.cursor_sent = true;
                    }
                    c.update_requested = false;
                    c.last_sent_seq = self.frame_seq;
                    self.stats.updates_sent += 1;
                }
            }

            if self.clients[idx].has_pending_write()
                && self.clients[idx]
                    .flush_writes(&mut self.stats, stall_timeout)
                    .is_err()
            {
                to_remove.push(idx);
            }
        }

        for idx in to_remove.into_iter().rev() {
            let client = self.clients.swap_remove(idx);
            self.release_client_inputs(&client);
        }
    }
}

fn alloc_capture_buffer(fb_w: u16, fb_h: u16) -> Result<(SharedMemory, BufferSpec), Errno> {
    let bytes = usize::from(fb_w)
        .checked_mul(usize::from(fb_h))
        .and_then(|v| v.checked_mul(4))
        .ok_or(Errno::EINVAL)?;
    let shm = SharedMemory::create(bytes)?;
    let spec = BufferSpec {
        shm: shm.id(),
        width: u32::from(fb_w),
        height: u32::from(fb_h),
        stride_pixels: u32::from(fb_w),
    };
    Ok((shm, spec))
}

fn copy_rect_pixels(src: &[u32], dst: &mut [u32], stride: usize, r: DamageRect) {
    let rx = usize::from(r.x);
    let rw = usize::from(r.w);
    for row in usize::from(r.y)..(usize::from(r.y) + usize::from(r.h)) {
        let off = row * stride + rx;
        dst[off..off + rw].copy_from_slice(&src[off..off + rw]);
    }
}

fn queue_bounded_bytes(
    write_buf: &mut Vec<u8>,
    write_pos: &mut usize,
    bytes: &[u8],
    max_write_buffer: usize,
) -> bool {
    if *write_pos > 0 && write_buf.len().saturating_add(bytes.len()) > max_write_buffer {
        let rem = write_buf.len().saturating_sub(*write_pos);
        write_buf.copy_within(*write_pos.., 0);
        write_buf.truncate(rem);
        *write_pos = 0;
    }
    let pending = write_buf.len().saturating_sub(*write_pos);
    if pending.saturating_add(bytes.len()) > max_write_buffer {
        return false;
    }
    write_buf.extend_from_slice(bytes);
    true
}

fn decide_key_injection(
    pressed_keys: &mut BTreeSet<u16>,
    down: bool,
    keysym: u32,
) -> Option<Input> {
    let mapped = map_keysym(keysym);

    // Handle releases for any key in `pressed_keys` BEFORE the Shift-mismatch
    // check so releasing Shift before a shifted printable key never leaves a stuck key.
    if !down {
        if let Some(code) = mapped.code
            && pressed_keys.remove(&code)
        {
            return Some(Input::Key {
                code,
                action: KeyAction::Released,
            });
        }
        return None;
    }

    let shift_held = pressed_keys.iter().any(|&c| is_shift_key(c));
    let cmd_held = pressed_keys.iter().any(|&c| is_command_modifier(c));

    // If printable ASCII arrived with a Shift mismatch and no command modifier,
    // inject the exact UTF-8 character on key press so non-US viewer layouts type accurately.
    if let (Some(ch), Some(needs_shift)) = (mapped.text, mapped.us_shift)
        && !cmd_held
        && shift_held != needs_shift
    {
        let mut s = String::new();
        s.push(ch);
        return Some(Input::Text(s));
    }

    if let Some(code) = mapped.code {
        let action = if pressed_keys.contains(&code) {
            KeyAction::Repeated
        } else {
            if pressed_keys.len() >= MAX_PRESSED_KEYS_PER_CLIENT {
                return None;
            }
            pressed_keys.insert(code);
            KeyAction::Pressed
        };
        return Some(Input::Key { code, action });
    }

    if let Some(ch) = mapped.text {
        let mut s = String::new();
        s.push(ch);
        return Some(Input::Text(s));
    }

    None
}

fn compute_wheel_delta(prev_mask: u8, button_mask: u8) -> (i32, i32) {
    // Scroll wheel pulses fire strictly on rising edges (bits 3..6).
    let rising = button_mask & !prev_mask;
    let mut dx = 0i32;
    let mut dy = 0i32;
    if (rising & 0x08) != 0 {
        dy += 120; // scroll up
    }
    if (rising & 0x10) != 0 {
        dy -= 120; // scroll down
    }
    if (rising & 0x20) != 0 {
        dx -= 120; // scroll left
    }
    if (rising & 0x40) != 0 {
        dx += 120; // scroll right
    }
    (dx, dy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_abi::input::{KEY_A, KEY_LEFTSHIFT};

    #[test]
    fn shift_release_before_key_release_never_leaves_stuck_key() {
        let mut pressed = BTreeSet::new();

        // Press Left Shift, then uppercase 'A' (0x0041).
        assert_eq!(
            decide_key_injection(&mut pressed, true, 0xFFE1),
            Some(Input::Key {
                code: KEY_LEFTSHIFT,
                action: KeyAction::Pressed,
            })
        );
        assert_eq!(
            decide_key_injection(&mut pressed, true, 0x0041),
            Some(Input::Key {
                code: KEY_A,
                action: KeyAction::Pressed,
            })
        );
        assert!(pressed.contains(&KEY_LEFTSHIFT));
        assert!(pressed.contains(&KEY_A));

        // Release Shift first, then release 'A' (keysym 0x0041 now mismatches shift_held=false).
        assert_eq!(
            decide_key_injection(&mut pressed, false, 0xFFE1),
            Some(Input::Key {
                code: KEY_LEFTSHIFT,
                action: KeyAction::Released,
            })
        );
        assert_eq!(
            decide_key_injection(&mut pressed, false, 0x0041),
            Some(Input::Key {
                code: KEY_A,
                action: KeyAction::Released,
            })
        );
        assert!(pressed.is_empty());

        // Same sequence when viewer reports lowercase 'a' (0x0061) on release after Shift up.
        assert!(decide_key_injection(&mut pressed, true, 0xFFE1).is_some());
        assert!(decide_key_injection(&mut pressed, true, 0x0041).is_some());
        assert!(decide_key_injection(&mut pressed, false, 0xFFE1).is_some());
        assert_eq!(
            decide_key_injection(&mut pressed, false, 0x0061),
            Some(Input::Key {
                code: KEY_A,
                action: KeyAction::Released,
            })
        );
        assert!(pressed.is_empty());

        // Non-US Shift mismatch on press (e.g. '!' without Shift) still injects Input::Text
        // and does not emit spurious releases.
        assert_eq!(
            decide_key_injection(&mut pressed, true, u32::from(b'!')),
            Some(Input::Text("!".to_owned()))
        );
        assert_eq!(
            decide_key_injection(&mut pressed, false, u32::from(b'!')),
            None
        );
        assert!(pressed.is_empty());
    }

    #[test]
    fn scroll_wheel_fires_only_on_rising_edges() {
        // Rising edge on bit 0x08 fires scroll up (+120).
        assert_eq!(compute_wheel_delta(0x00, 0x08), (0, 120));
        // Holding bit 0x08 across subsequent pointer events does NOT re-fire.
        assert_eq!(compute_wheel_delta(0x08, 0x08), (0, 0));
        assert_eq!(compute_wheel_delta(0x08, 0x08 | 0x01), (0, 0));
        // Releasing bit 0x08 and pressing again fires a new pulse.
        assert_eq!(compute_wheel_delta(0x08, 0x00), (0, 0));
        assert_eq!(compute_wheel_delta(0x00, 0x08), (0, 120));
        // Horizontal scroll bits 0x20 / 0x40 also fire only on rising edges.
        assert_eq!(compute_wheel_delta(0x00, 0x20), (-120, 0));
        assert_eq!(compute_wheel_delta(0x20, 0x20), (0, 0));
        assert_eq!(compute_wheel_delta(0x20, 0x40), (120, 0));
    }

    #[test]
    fn write_buffer_enforces_hard_cap_and_compacts_prefix() {
        let mut buf = Vec::new();
        let mut pos = 0usize;
        assert!(queue_bounded_bytes(&mut buf, &mut pos, &[1u8; 60], 100));
        assert!(queue_bounded_bytes(&mut buf, &mut pos, &[2u8; 40], 100));
        assert_eq!(buf.len(), 100);

        // One extra byte exceeds the 100-byte cap and must be rejected without growth.
        assert!(!queue_bounded_bytes(&mut buf, &mut pos, &[3u8; 1], 100));
        assert_eq!(buf.len(), 100);

        // After advancing `pos`, prefix compaction reclaims room so new writes fit under the cap.
        pos = 70;
        assert!(queue_bounded_bytes(&mut buf, &mut pos, &[4u8; 70], 100));
        assert_eq!(pos, 0);
        assert_eq!(buf.len(), 100);
        assert_eq!(&buf[..30], &[2u8; 30]);
        assert_eq!(&buf[30..], &[4u8; 70]);
    }
}
