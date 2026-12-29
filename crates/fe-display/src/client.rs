//! The client's end of the connection.

use fe_ulib::collections::VecDeque;
use fe_ulib::io::Write;
use fe_ulib::net::LocalStream;
use fe_ulib::poll::{self, AsFd, RawFd};
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, Result, env, thread};

use crate::wire::Assembler;
use crate::{Event, PROTOCOL_VERSION, Request, SOCKET_NAME, Welcome, WindowId, WindowSpec, event};

/// How long [`Connection::connect`] waits for the compositor to come up and
/// answer.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a send may stall before the server counts as hung.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// The pause between two attempts to connect.
const RETRY: Duration = Duration::from_millis(20);

/// A connection to the compositor.
///
/// Events are read with [`Connection::next_event`]. A program that waits for
/// other things too puts the connection into [`fe_ulib::poll::poll`], but
/// only after taking every event that has already arrived, because `poll`
/// does not see those:
///
/// ```no_run
/// # use core::time::Duration;
/// # use fe_display::Connection;
/// # use fe_ulib::poll::{POLLIN, poll, pollfd};
/// # fn run(mut conn: Connection, other: i32) -> fe_ulib::Result<()> {
/// loop {
///     while let Some(event) = conn.next_event(Some(Duration::ZERO))? {
///         println!("{event:?}");
///     }
///     let mut fds = [pollfd(&conn, POLLIN), pollfd(&other, POLLIN)];
///     poll(&mut fds, None)?;
/// }
/// # }
/// ```
pub struct Connection {
    stream: LocalStream,
    input: Assembler,
    output: Vec<u8>,
    welcome: Welcome,
    /// Events that came before the welcome.
    queued: VecDeque<Event>,
    next_window: WindowId,
    send_error: Option<Errno>,
    receive_error: Option<Errno>,
}

impl Connection {
    /// Connect to the compositor and say hello. It is retried for
    /// [`CONNECT_TIMEOUT`] while the compositor is starting. The socket is
    /// [`SOCKET_NAME`], or what the variable `FERRITE_DISPLAY` says.
    ///
    /// `app_id` names the program, for example `org.ferrite.terminal`.
    pub fn connect(app_id: &str) -> Result<Connection> {
        Connection::connect_to(&socket_name(), app_id, CONNECT_TIMEOUT)
    }

    /// Connect to the socket of the given name.
    ///
    /// `ECONNREFUSED` if nothing listens there after `timeout`, `ETIMEDOUT`
    /// if something does but does not answer, `EPROTONOSUPPORT` if it speaks
    /// another version.
    pub fn connect_to(name: &str, app_id: &str, timeout: Duration) -> Result<Connection> {
        let start = Instant::now();
        let stream = loop {
            match LocalStream::connect(name) {
                Ok(stream) => break stream,
                Err(Errno::ECONNREFUSED | Errno::EAGAIN) if start.elapsed() < timeout => {
                    thread::sleep(RETRY);
                }
                Err(e) => return Err(e),
            }
        };
        stream.set_write_timeout(Some(SEND_TIMEOUT))?;
        let mut conn = Connection {
            stream,
            input: Assembler::new(event::max_payload),
            output: Vec::new(),
            welcome: Welcome::default(),
            queued: VecDeque::new(),
            next_window: 1,
            send_error: None,
            receive_error: None,
        };
        conn.send(&Request::Hello {
            version: PROTOCOL_VERSION,
            app_id: app_id.to_owned(),
        })?;
        // A server that accepted the connection gets a moment to answer even
        // when the waiting for it used up the time.
        let wait = timeout
            .saturating_sub(start.elapsed())
            .max(Duration::from_secs(1));
        const MAX_EARLY_EVENTS: usize = 256;
        let start = Instant::now();
        loop {
            let Some(left) = wait.checked_sub(start.elapsed()) else {
                return Err(Errno::ETIMEDOUT);
            };
            match conn.receive(Some(left)) {
                Ok(Some(Event::Welcome(welcome))) => {
                    conn.welcome = welcome;
                    return Ok(conn);
                }
                Ok(Some(Event::Error { code, .. })) => return Err(code.errno()),
                Ok(Some(early)) => {
                    if conn.queued.len() >= MAX_EARLY_EVENTS {
                        return Err(conn.broken(Errno::EPROTO));
                    }
                    conn.queued.push_back(early);
                }
                Ok(None) => return Err(Errno::ETIMEDOUT),
                Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// The screen size, appearance and keyboard layout. Kept up to date as
    /// the events that change them are read.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// An id for a new window that this connection has not handed out yet.
    pub fn next_window_id(&mut self) -> WindowId {
        let id = self.next_window;
        self.next_window = self.next_window.checked_add(1).unwrap_or(1);
        id
    }

    /// Ask for a new window and return its id. The server's
    /// [`Event::Configure`] says which size it got.
    pub fn create_window(&mut self, spec: WindowSpec) -> Result<WindowId> {
        let window = self.next_window_id();
        self.send(&Request::CreateWindow { window, spec })?;
        Ok(window)
    }

    /// Send a request. `EMSGSIZE` or `EINVAL` mean that it was not sent
    /// because of its contents and the connection is fine. Other errors mean
    /// that nothing more can be sent. Events that are on the way can still be
    /// read.
    pub fn send(&mut self, request: &Request) -> Result<()> {
        if let Some(e) = self.send_error {
            return Err(e);
        }
        self.output.clear();
        request.encode(&mut self.output)?;
        let sent = self.stream.write_all(&self.output);
        // The clipboard may have made the buffer large.
        self.output.clear();
        self.output.shrink_to(64 * 1024);
        sent.map_err(|e| {
            // A half sent message cannot be taken back.
            let e = if e == Errno::EAGAIN {
                Errno::ETIMEDOUT
            } else {
                e
            };
            self.send_error = Some(e);
            e
        })
    }

    /// The next event. `Ok(None)` when none came within `timeout`, `None` as
    /// the timeout waits for ever, zero only takes what is there.
    ///
    /// `EINTR` when a signal set to notify arrived while waiting.
    /// `ECONNRESET` when the compositor is gone, `EPROTO` when it sent
    /// something that makes no sense. Both are final.
    fn apply_welcome_event(&mut self, event: &Event) {
        match event {
            Event::ScreenChanged { screen } => self.welcome.screen = *screen,
            Event::AppearanceChanged(a) => self.welcome.appearance = a.clone(),
            Event::KeyboardChanged { layout } => self.welcome.keyboard = layout.clone(),
            _ => {}
        }
    }

    pub fn next_event(&mut self, timeout: Option<Duration>) -> Result<Option<Event>> {
        let event = if let Some(event) = self.queued.pop_front() {
            Some(event)
        } else {
            self.receive(timeout)?
        };
        if let Some(ref event) = event {
            self.apply_welcome_event(event);
        }
        Ok(event)
    }

    fn receive(&mut self, timeout: Option<Duration>) -> Result<Option<Event>> {
        if let Some(e) = self.receive_error {
            return Err(e);
        }
        let start = Instant::now();
        loop {
            match self.input.next_message() {
                Ok(Some(message)) => match Event::decode(message) {
                    Ok(event) => return Ok(Some(event)),
                    Err(e) => return Err(self.broken(e)),
                },
                Ok(None) => {}
                Err(e) => return Err(self.broken(e)),
            }
            let left = timeout.map(|t| t.saturating_sub(start.elapsed()));
            if !poll::wait_readable(&self.stream, left)? {
                return Ok(None);
            }
            match self.input.read_from(&mut self.stream) {
                Ok(0) => return Err(self.broken(Errno::ECONNRESET)),
                Ok(_) | Err(Errno::EAGAIN | Errno::EINTR) => {}
                Err(e) => return Err(self.broken(e)),
            }
        }
    }

    fn broken(&mut self, e: Errno) -> Errno {
        self.receive_error = Some(e);
        e
    }
}

impl AsFd for Connection {
    fn as_raw_fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }
}

impl core::fmt::Debug for Connection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Connection")
            .field("fd", &self.stream.as_raw_fd())
            .field("send_error", &self.send_error)
            .field("receive_error", &self.receive_error)
            .finish_non_exhaustive()
    }
}

/// The name of the display socket: `FERRITE_DISPLAY` if set, which lets a
/// second compositor run beside the first, otherwise [`SOCKET_NAME`].
pub fn socket_name() -> String {
    match env::var("FERRITE_DISPLAY") {
        Ok(name) if !name.is_empty() => name,
        _ => SOCKET_NAME.to_owned(),
    }
}
