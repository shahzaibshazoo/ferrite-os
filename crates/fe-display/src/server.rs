//! The server's end: accepting clients, reading their requests and sending
//! events without ever waiting for them.

use fe_ulib::collections::VecDeque;
use fe_ulib::io::Write;
use fe_ulib::net::{LocalListener, LocalStream};
use fe_ulib::poll::{AsFd, POLLIN, POLLOUT, RawFd};
use fe_ulib::prelude::*;
use fe_ulib::shm::SharedMemory;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, Result};

use crate::wire::Assembler;
use crate::{BufferSpec, ErrorCode, Event, PROTOCOL_VERSION, Request, request};

/// The most bytes of events that wait for a client which does not read them,
/// before it is given up. Enough for a full clipboard and a window list.
pub const MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;
/// The most events that wait for one client.
pub const MAX_QUEUED_MESSAGES: usize = 4096;
/// A client that takes nothing from a waiting queue for this long is given up.
pub const STALL_LIMIT: Duration = Duration::from_secs(30);

/// The compositor's socket.
pub struct Listener {
    socket: LocalListener,
}

impl Listener {
    /// Listen under a name, normally [`socket_name`](crate::socket_name).
    /// `EADDRINUSE` if a server already does.
    pub fn bind(name: &str) -> Result<Listener> {
        let socket = LocalListener::bind(name)?;
        socket.set_nonblocking(true)?;
        Ok(Listener { socket })
    }

    /// The next client that is waiting, `None` when there is none. Poll the
    /// listener for `POLLIN` to know when to call.
    pub fn accept(&self) -> Result<Option<ClientConn>> {
        match self.socket.accept() {
            Ok((stream, _)) => ClientConn::new(stream).map(Some),
            Err(Errno::EAGAIN) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl AsFd for Listener {
    fn as_raw_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
}

/// An event waiting to be written.
struct Outgoing {
    bytes: Vec<u8>,
    /// Events with the same key replace each other while they wait.
    merge: Option<(u8, u32)>,
}

/// One client, as the server sees it. No method of it blocks.
///
/// The server polls every client for [`ClientConn::poll_events`]. On `POLLIN`
/// (also `POLLHUP` and `POLLERR`) it calls [`ClientConn::read`] once and then
/// [`ClientConn::next_request`] until it returns `Ok(None)`. On `POLLOUT` it
/// calls [`ClientConn::flush`]. An error from any of them means: drop the
/// client and destroy its windows.
pub struct ClientConn {
    stream: LocalStream,
    peer_uid: u32,
    input: Assembler,
    /// The client closed its side.
    ended: bool,
    /// Writing found the client gone. What it sent can still be read.
    gone: bool,
    app_id: Option<String>,
    queue: VecDeque<Outgoing>,
    /// How much of the first queued event has been written.
    written: usize,
    queued_bytes: usize,
    /// When the queue last moved or began to fill.
    progress: Instant,
    stall_limit: Duration,
    failed: Option<Errno>,
}

impl ClientConn {
    /// Take over an accepted connection.
    pub fn new(stream: LocalStream) -> Result<ClientConn> {
        stream.set_nonblocking(true)?;
        let peer_uid = stream.peer_uid()?;
        Ok(ClientConn {
            stream,
            peer_uid,
            input: Assembler::new(request::max_payload),
            ended: false,
            gone: false,
            app_id: None,
            queue: VecDeque::new(),
            written: 0,
            queued_bytes: 0,
            progress: Instant::now(),
            stall_limit: STALL_LIMIT,
            failed: None,
        })
    }

    /// The user of the client process, as the kernel says.
    pub fn peer_uid(&self) -> u32 {
        self.peer_uid
    }

    /// What the client called itself in its `Hello`, empty before that.
    pub fn app_id(&self) -> &str {
        self.app_id.as_deref().unwrap_or("")
    }

    /// Whether the client has the rights for privileged requests: it runs as
    /// root or as `session_uid`. Pass 0 while nobody is logged in.
    pub fn may_manage(&self, session_uid: u32) -> bool {
        self.peer_uid == 0 || self.peer_uid == session_uid
    }

    /// Take what has arrived. At most 64 KiB are read per call, and nothing
    /// while requests are still waiting to be taken out, so that a client that
    /// sends without pause cannot starve the others or grow our memory.
    ///
    /// The end of the connection is not an error here:
    /// [`next_request`](ClientConn::next_request) reports it after the
    /// requests that came before it.
    pub fn read(&mut self) -> Result<()> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        if self.ended || !self.input.wants_bytes() {
            return Ok(());
        }
        match self.input.read_from(&mut self.stream) {
            Ok(0) | Err(Errno::ECONNRESET) => self.ended = true,
            Ok(_) | Err(Errno::EAGAIN | Errno::EINTR) => {}
            Err(e) => return Err(self.fail(e)),
        }
        Ok(())
    }

    /// The next request that has arrived completely, `Ok(None)` when there is
    /// none.
    ///
    /// The first one is always [`Request::Hello`] with the right version, and
    /// there is never a second. The server answers it with
    /// [`Event::Welcome`]. A request that needs rights from a client that is
    /// neither root nor `session_uid` is answered with an error here and not
    /// returned.
    ///
    /// Errors: `ECONNRESET` when the client is gone, `EPROTO` for garbage,
    /// `EPROTONOSUPPORT` for another protocol version.
    pub fn next_request(&mut self, session_uid: u32) -> Result<Option<Request>> {
        loop {
            if let Some(e) = self.failed {
                return Err(e);
            }
            let decoded = match self.input.next_message() {
                Ok(Some(message)) => Request::decode(message),
                Ok(None) if self.ended => return Err(self.fail(Errno::ECONNRESET)),
                Ok(None) => return Ok(None),
                Err(e) => Err(e),
            };
            let Ok(request) = decoded else {
                return Err(self.refuse(0, ErrorCode::Protocol, 0, "malformed message"));
            };
            let kind = request.kind();
            let window = request.window();
            match (&self.app_id, &request) {
                (None, Request::Hello { version, app_id }) => {
                    if *version != PROTOCOL_VERSION {
                        return Err(self.refuse(
                            0,
                            ErrorCode::Version,
                            kind,
                            "unsupported protocol version",
                        ));
                    }
                    self.app_id = Some(app_id.clone());
                }
                (None, _) => {
                    return Err(self.refuse(0, ErrorCode::Protocol, kind, "expected a greeting"));
                }
                (Some(_), Request::Hello { .. }) => {
                    return Err(self.refuse(0, ErrorCode::Protocol, kind, "greeted twice"));
                }
                (Some(_), _) => {}
            }
            if request.needs_rights() && !self.may_manage(session_uid) {
                self.send_error(window, ErrorCode::PermissionDenied, kind, "not allowed")?;
                continue;
            }
            return Ok(Some(request));
        }
    }

    /// Tell the client that a request was refused.
    pub fn send_error(
        &mut self,
        window: Option<u32>,
        code: ErrorCode,
        request: u16,
        message: &str,
    ) -> Result<()> {
        self.send(&Event::Error {
            window: window.filter(|&w| w != 0),
            code,
            request,
            message: message.to_owned(),
        })
    }

    /// Tell the client why and give it up. Returns the error to report.
    fn refuse(&mut self, window: u32, code: ErrorCode, request: u16, message: &str) -> Errno {
        // It is only a courtesy, the connection ends either way.
        let _ = self.send_error(Some(window), code, request, message);
        self.fail(code.errno())
    }

    fn fail(&mut self, e: Errno) -> Errno {
        self.failed = Some(e);
        self.queue.clear();
        self.queued_bytes = 0;
        self.written = 0;
        e
    }

    /// Queue an event and write as much as the socket takes now.
    ///
    /// Waiting pointer positions, configurations and the like are replaced by
    /// newer ones for the same window. `ENOBUFS` when the queue is full and
    /// `ETIMEDOUT` when the client has stopped reading: drop it. A client that
    /// hung up is not an error here, `next_request` tells. `EMSGSIZE` and
    /// `EINVAL` mean that the event was not queued because of its contents and
    /// the connection is fine.
    pub fn send(&mut self, event: &Event) -> Result<()> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        if self.gone {
            return Ok(());
        }
        let mut bytes = Vec::new();
        event.encode(&mut bytes)?;
        let merge = match *event {
            Event::PointerMotion { window, .. } => Some((0, window)),
            Event::Configure { window, .. } => Some((1, window)),
            Event::AppearanceChanged(_) => Some((2, 0)),
            Event::ScreenChanged { .. } => Some((3, 0)),
            _ => None,
        };
        let was_empty = self.queue.is_empty();
        // Only the last one may be replaced, anything else would change the
        // order of events. A partly written one stays as it is.
        let replace = merge.is_some()
            && self.queue.back().is_some_and(|last| last.merge == merge)
            && (self.queue.len() > 1 || self.written == 0);
        if replace && let Some(old) = self.queue.pop_back() {
            self.queued_bytes -= old.bytes.len();
        }
        if self.queued_bytes + bytes.len() > MAX_QUEUED_BYTES
            || self.queue.len() >= MAX_QUEUED_MESSAGES
        {
            return Err(self.fail(Errno::ENOBUFS));
        }
        if was_empty {
            self.progress = Instant::now();
        }
        self.queued_bytes += bytes.len();
        self.queue.push_back(Outgoing { bytes, merge });
        self.flush()
    }

    /// Write queued events as far as the socket takes them. `ETIMEDOUT` when
    /// it has taken nothing for [`STALL_LIMIT`]. A server with idle clients
    /// calls this from a timer too, if it wants the limit enforced.
    pub fn flush(&mut self) -> Result<()> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        while let Some(front) = self.queue.front() {
            let rest = &front.bytes[self.written..];
            let length = rest.len();
            match self.stream.write(rest) {
                Ok(0) | Err(Errno::EPIPE | Errno::ECONNRESET) => {
                    self.gone = true;
                    self.queue.clear();
                    self.queued_bytes = 0;
                    self.written = 0;
                }
                Ok(n) => {
                    self.progress = Instant::now();
                    self.queued_bytes -= n;
                    if n == length {
                        self.queue.pop_front();
                        self.written = 0;
                    } else {
                        self.written += n;
                    }
                }
                Err(Errno::EINTR) => {}
                Err(Errno::EAGAIN) => break,
                Err(e) => return Err(self.fail(e)),
            }
        }
        if self.stalled_for() > self.stall_limit {
            return Err(self.fail(Errno::ETIMEDOUT));
        }
        Ok(())
    }

    /// Change how long the client may leave its queue untouched.
    pub fn set_stall_limit(&mut self, limit: Duration) {
        self.stall_limit = limit;
    }

    /// How long events have been waiting without any of them being taken.
    pub fn stalled_for(&self) -> Duration {
        if self.queue.is_empty() {
            Duration::ZERO
        } else {
            self.progress.elapsed()
        }
    }

    /// Bytes of events that the client has not taken yet.
    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    /// What to poll the connection for: reading, and writing while events are
    /// waiting.
    pub fn poll_events(&self) -> u16 {
        let mut events = 0;
        if !self.ended && self.input.wants_bytes() {
            events |= POLLIN;
        }
        if !self.queue.is_empty() {
            events |= POLLOUT;
        }
        events
    }

    /// Whether [`next_request`](ClientConn::next_request) has something to
    /// return without reading more. A server that stops early, to treat other
    /// clients first, must not wait in `poll` while this is true.
    pub fn has_request(&self) -> bool {
        self.failed.is_some() || self.ended || self.input.has_message()
    }
}

impl AsFd for ClientConn {
    fn as_raw_fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }
}

impl core::fmt::Debug for ClientConn {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ClientConn")
            .field("fd", &self.stream.as_raw_fd())
            .field("app_id", &self.app_id())
            .field("peer_uid", &self.peer_uid)
            .field("queued_bytes", &self.queued_bytes)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

/// Shared memory of a client, checked to be large enough for what the client
/// said it holds.
///
/// The client can write to it at any time. Use what is read as pixels only.
#[derive(Debug)]
pub struct ClientBuffer {
    memory: SharedMemory,
    spec: BufferSpec,
}

impl ClientBuffer {
    /// Map the memory of an [`Request::Attach`] or [`Request::Capture`].
    /// `ENOENT` when there is no such memory, `EINVAL` when it is too small
    /// for the size and stride.
    pub fn open(spec: &BufferSpec) -> Result<ClientBuffer> {
        let bytes = spec.byte_len()?;
        let memory = SharedMemory::open(spec.shm)?;
        if memory.len() < bytes {
            return Err(Errno::EINVAL);
        }
        Ok(ClientBuffer {
            memory,
            spec: *spec,
        })
    }

    /// Size, stride and id.
    pub fn spec(&self) -> BufferSpec {
        self.spec
    }

    /// The number of pixels, padding included. It was checked to fit.
    fn count(&self) -> usize {
        self.spec.stride_pixels as usize * self.spec.height as usize
    }

    /// `stride_pixels * height` pixels.
    pub fn pixels(&self) -> &[u32] {
        let count = self.count();
        &self.memory.as_u32_slice()[..count]
    }

    /// The same, writable, for a capture buffer.
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        let count = self.count();
        &mut self.memory.as_u32_mut_slice()[..count]
    }

    /// The `width` visible pixels of line `y`, `None` below the last line.
    pub fn row(&self, y: u32) -> Option<&[u32]> {
        if y >= self.spec.height {
            return None;
        }
        let start = y as usize * self.spec.stride_pixels as usize;
        self.pixels().get(start..start + self.spec.width as usize)
    }
}
