//! Per-connection SSH session worker (`sshd --session`).
//!
//! Runs a single `fe_ssh::Server` over a non-blocking `poll` event loop with
//! strict bounded buffers, authentication and privilege drop, interactive PTYs,
//! `exec`, `sftp` subsystem, and `-L`/`-R` TCP port forwarding.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddr};

use fe_ssh::{ChannelId, Event, HostKey, Program, PtyRequest, Server};
use fe_ulib::fs::{self, File};
use fe_ulib::io::{self, PipeReader, PipeWriter, Read, Write};
use fe_ulib::net::{Shutdown, TcpListener, TcpStream, lookup_host};
use fe_ulib::poll::{self, POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd};
use fe_ulib::prelude::*;
use fe_ulib::process::{
    self, Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio,
};
use fe_ulib::signal;
use fe_ulib::sync::Mutex;
use fe_ulib::term::{self, Pty};
use fe_ulib::thread;
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{Errno, env, path};
use fe_users::{Database, Session as UserSession, User, valid_term};

use crate::auth::{AuthDecision, Authenticator};
use crate::config::SshdConfig;
use crate::hostkey::kernel_random;
use crate::pty;

/// Chunk size for socket, pipe and PTY reads.
const IO_CHUNK: usize = 64 * 1024;
/// Backpressure threshold for queued outgoing SSH transport bytes.
const MAX_SSH_OUT_BUFFER: usize = 512 * 1024;
/// Maximum client-supplied environment variables per session channel.
const MAX_CHANNEL_ENV: usize = 32;
/// Maximum byte length of one client-supplied environment variable value.
const MAX_ENV_VALUE_LEN: usize = 1024;
/// Timeout for outgoing `-L` (`direct-tcpip`) connection attempts.
const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum simultaneous `-R` remote forwarding listeners per connection.
const MAX_FORWARD_LISTENERS: usize = 16;
/// Maximum time to drain a pending disconnect packet once `Server::is_closed()` is true.
const CLOSE_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum incoming `-R` forward connections accepted per event-loop iteration.
const MAX_FORWARD_ACCEPTS_PER_TICK: usize = 16;
/// Backoff applied to `-R` forward listeners after `EMFILE`/`ENFILE`/`ENOMEM`.
const FORWARD_ACCEPT_BACKOFF: Duration = Duration::from_millis(200);
/// Brief grace window between `SIGHUP` and `SIGKILL` when tearing down a channel child.
const CHANNEL_SIGHUP_GRACE: Duration = Duration::from_millis(80);

/// Settings for running one accepted SSH connection.
pub struct SessionContext {
    /// Loaded and validated server configuration.
    pub config: SshdConfig,
    /// Server Ed25519 host key.
    pub host_key: HostKey,
    /// Account database root.
    pub root_dir: String,
    /// Skip `setuid`/`setgid` (for unprivileged host test runs).
    pub no_switch_user: bool,
    /// Skip authentication failure sleep delays (still tracks failures).
    pub no_auth_delay: bool,
    /// Optional path of this executable, used to locate sibling `sftp-server`.
    pub self_exe: Option<String>,
}

struct PendingOut {
    stderr: bool,
    data: Vec<u8>,
    sent: usize,
}

enum ChannelKind {
    Session {
        pty: Option<Pty>,
        pty_req: Option<PtyRequest>,
        env: Vec<(String, String)>,
        child: Option<Child>,
        stdin: Option<ChildStdin>,
        stdout: Option<ChildStdout>,
        stderr: Option<ChildStderr>,
        pty_master: Option<File>,
        exit: Option<ExitStatus>,
        exit_sent: bool,
    },
    Forward {
        stream: Option<TcpStream>,
        read_open: bool,
        write_open: bool,
    },
}

struct ChannelState {
    kind: ChannelKind,
    started: bool,
    client_eof: bool,
    eof_sent: bool,
    close_sent: bool,
    /// Bytes received from SSH waiting to be written to child stdin / PTY / socket.
    in_queue: VecDeque<(Vec<u8>, usize)>,
    /// Bytes read from child stdout/stderr / PTY / socket waiting for SSH window.
    out_pending: Option<PendingOut>,
}

impl ChannelState {
    fn new_session() -> Self {
        Self {
            kind: ChannelKind::Session {
                pty: None,
                pty_req: None,
                env: Vec::new(),
                child: None,
                stdin: None,
                stdout: None,
                stderr: None,
                pty_master: None,
                exit: None,
                exit_sent: false,
            },
            started: false,
            client_eof: false,
            eof_sent: false,
            close_sent: false,
            in_queue: VecDeque::new(),
            out_pending: None,
        }
    }

    fn new_forward(stream: Option<TcpStream>) -> Self {
        let ready = stream.is_some();
        Self {
            kind: ChannelKind::Forward {
                stream,
                read_open: ready,
                write_open: ready,
            },
            started: ready,
            client_eof: false,
            eof_sent: false,
            close_sent: false,
            in_queue: VecDeque::new(),
            out_pending: None,
        }
    }

    /// Drains queued client input into the channel backend. Returns
    /// `(total_consumed, client_eof, queue_empty)`.
    fn drain_input(&mut self) -> (usize, bool, bool) {
        let mut total_consumed = 0usize;
        let mut broken = false;
        let client_eof = self.client_eof;

        while let Some((chunk, off)) = self.in_queue.front_mut() {
            let slice = &chunk[*off..];
            let res = match &mut self.kind {
                ChannelKind::Session {
                    pty_master: Some(master),
                    ..
                } => master.write(slice),
                ChannelKind::Session {
                    stdin: Some(sin), ..
                } => sin.write(slice),
                ChannelKind::Forward {
                    stream: Some(sock),
                    write_open: true,
                    ..
                } => sock.write(slice),
                _ => Err(Errno::EPIPE),
            };
            match res {
                Ok(0) => {
                    broken = true;
                    break;
                }
                Ok(n) => {
                    *off += n;
                    total_consumed += n;
                    if *off >= chunk.len() {
                        self.in_queue.pop_front();
                    }
                }
                Err(Errno::EAGAIN | Errno::EINTR) => break,
                Err(_) => {
                    broken = true;
                    break;
                }
            }
        }
        if broken {
            while let Some((chunk, off)) = self.in_queue.pop_front() {
                total_consumed += chunk.len().saturating_sub(off);
            }
            match &mut self.kind {
                ChannelKind::Session {
                    stdin, pty_master, ..
                } => {
                    if pty_master.is_some() {
                        *pty_master = None;
                    } else {
                        *stdin = None;
                    }
                }
                ChannelKind::Forward {
                    stream, write_open, ..
                } => {
                    *write_open = false;
                    if let Some(s) = stream {
                        let _ = s.shutdown(Shutdown::Write);
                    }
                }
            }
        }
        (total_consumed, client_eof, self.in_queue.is_empty())
    }

    fn reap_child(&mut self) {
        if let ChannelKind::Session { child, exit, .. } = &mut self.kind
            && exit.is_none()
            && let Some(c) = child.as_mut()
            && let Ok(Some(status)) = c.try_wait()
        {
            *exit = Some(status);
            *child = None;
        }
    }

    fn close_and_reap(mut self) {
        match &mut self.kind {
            ChannelKind::Session {
                child,
                stdin,
                stdout,
                stderr,
                pty_master,
                exit,
                ..
            } => {
                *stdin = None;
                *stdout = None;
                *stderr = None;
                *pty_master = None;
                if let Some(mut child) = child.take()
                    && exit.is_none()
                {
                    let pid = child.id() as i32;
                    let _ = process::kill(-pid, signal::SIGHUP);
                    let _ = process::kill(pid, signal::SIGHUP);
                    let grace_deadline = Instant::now() + CHANNEL_SIGHUP_GRACE;
                    let mut reaped = false;
                    while Instant::now() < grace_deadline {
                        if child.try_wait().ok().flatten().is_some() {
                            reaped = true;
                            break;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    if !reaped && child.try_wait().ok().flatten().is_none() {
                        let _ = process::kill(-pid, signal::SIGKILL);
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
            }
            ChannelKind::Forward { stream, .. } => {
                if let Some(sock) = stream.take() {
                    let _ = sock.shutdown(Shutdown::Both);
                }
            }
        }
    }

    fn has_active_readers(&self) -> bool {
        match &self.kind {
            ChannelKind::Session {
                stdout,
                stderr,
                pty_master,
                ..
            } => stdout.is_some() || stderr.is_some() || pty_master.is_some(),
            ChannelKind::Forward { read_open, .. } => *read_open,
        }
    }
}

struct ForwardListener {
    requested_addr: String,
    bound_port: u16,
    listener: TcpListener,
}

struct ConnectDone {
    channel: ChannelId,
    result: fe_ulib::Result<TcpStream>,
}

struct PendingDelay {
    until: Instant,
}

#[derive(Clone, Copy)]
enum PollTarget {
    SshSocket,
    WakePipe,
    ForwardAccept(usize),
    ChanIn(ChannelId),
    ChanOut(ChannelId),
    ChanErr(ChannelId),
    ChanPty(ChannelId),
    ChanFwd(ChannelId),
}

/// Check if a client-suggested environment variable name is permitted.
pub fn env_name_allowed(name: &str) -> bool {
    name == "LANG"
        || (name.starts_with("LC_")
            && name.len() <= 32
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
}

/// Resolve the bind IPv4 address for a `-R` remote port forward request.
pub fn resolve_forward_bind(requested: &str, gateway_ports: bool) -> Option<Ipv4Addr> {
    if !gateway_ports {
        return Some(Ipv4Addr::LOCALHOST);
    }
    match requested {
        "" | "*" | "0.0.0.0" => Some(Ipv4Addr::UNSPECIFIED),
        "localhost" | "127.0.0.1" => Some(Ipv4Addr::LOCALHOST),
        other => other.parse::<Ipv4Addr>().ok(),
    }
}

/// Compute poll events for the SSH transport socket.
///
/// Once the SSH state machine has closed (`server_closed == true`), `POLLIN` is
/// no longer polled so only `POLLOUT` drains the remaining disconnect packet.
pub fn ssh_poll_events(
    ssh_eof: bool,
    has_pending_delay: bool,
    server_closed: bool,
    out_len: usize,
) -> u16 {
    let mut ev = 0u16;
    if !ssh_eof && !has_pending_delay && !server_closed && out_len < MAX_SSH_OUT_BUFFER {
        ev |= POLLIN;
    }
    if out_len > 0 {
        ev |= POLLOUT;
    }
    ev
}

/// Returns `true` when `-R` remote-forwarding listeners should be polled for
/// incoming connections.
pub fn should_poll_forward_listeners(
    channel_count: usize,
    max_channels: usize,
    ssh_out_len: usize,
    server_closed: bool,
    backoff_until: Option<Instant>,
    now: Instant,
) -> bool {
    if server_closed {
        return false;
    }
    if channel_count >= max_channels {
        return false;
    }
    if ssh_out_len >= MAX_SSH_OUT_BUFFER {
        return false;
    }
    if backoff_until.is_some_and(|until| now < until) {
        return false;
    }
    true
}

/// Serve one accepted SSH connection to completion.
pub fn run_session(
    stream: TcpStream,
    mut auth_pipe: Option<PipeWriter>,
    ctx: SessionContext,
) -> i32 {
    let _ = signal::ignore(signal::SIGPIPE);
    let _ = signal::notify(signal::SIGTERM);
    let _ = signal::notify(signal::SIGINT);
    let _ = signal::notify(signal::SIGCHLD);

    let peer = match stream.peer_addr() {
        Ok(addr) => addr,
        Err(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
    };
    let local = match stream.local_addr() {
        Ok(addr) => addr,
        Err(_) => SocketAddr::from((ctx.config.listen_address, ctx.config.port)),
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_nonblocking(true);

    let db = Database::at(&ctx.root_dir);
    let server = Server::new(
        ctx.config.to_ssh_config(),
        kernel_random,
        ctx.host_key.clone(),
    );

    let (wake_read, wake_write) = match io::pipe() {
        Ok(pair) => pair,
        Err(_) => return 1,
    };
    let _ = poll::set_nonblocking(&wake_read, true);
    let _ = poll::set_nonblocking(&wake_write, true);
    let wake_write = Arc::new(Mutex::new(wake_write));
    let connect_done: Arc<Mutex<VecDeque<ConnectDone>>> = Arc::new(Mutex::new(VecDeque::new()));

    let mut runner = SessionRunner {
        ctx,
        db,
        peer,
        local,
        stream,
        auth_pipe: auth_pipe.take(),
        server,
        user_session: None,
        authed_user: None,
        channels: BTreeMap::new(),
        forwards: Vec::new(),
        wake_read,
        wake_write,
        connect_done,
        pending_delay: None,
        closing_since: None,
        forward_accept_backoff_until: None,
        started: Instant::now(),
        last_activity: Instant::now(),
        last_keepalive: Instant::now(),
        last_tick_sec: 0,
        ssh_eof: false,
        shutting_down: false,
    };

    runner.run()
}

struct SessionRunner {
    ctx: SessionContext,
    db: Database,
    peer: SocketAddr,
    local: SocketAddr,
    stream: TcpStream,
    auth_pipe: Option<PipeWriter>,
    server: Server,
    user_session: Option<UserSession>,
    authed_user: Option<User>,
    channels: BTreeMap<ChannelId, ChannelState>,
    forwards: Vec<ForwardListener>,
    wake_read: PipeReader,
    wake_write: Arc<Mutex<PipeWriter>>,
    connect_done: Arc<Mutex<VecDeque<ConnectDone>>>,
    pending_delay: Option<PendingDelay>,
    closing_since: Option<Instant>,
    forward_accept_backoff_until: Option<Instant>,
    started: Instant,
    last_activity: Instant,
    last_keepalive: Instant,
    last_tick_sec: u64,
    ssh_eof: bool,
    shutting_down: bool,
}

impl SessionRunner {
    fn run(&mut self) -> i32 {
        let mut auth_local_failures: u32 = 0;
        let mut net_buf = alloc::vec![0u8; IO_CHUNK];
        let mut io_buf = alloc::vec![0u8; IO_CHUNK];

        loop {
            // 1. Flush any completed auth backoff delay.
            if let Some(delay) = &self.pending_delay
                && Instant::now() >= delay.until
            {
                self.pending_delay = None;
                let _ = self.server.reject_auth();
            }

            // 2. Drain any completed async DirectTcpip connects.
            self.drain_connect_results();

            // 3. Poll all SSH protocol events.
            while let Some(event) = self.server.poll_event() {
                self.handle_event(event, &mut auth_local_failures);
                if self.pending_delay.is_some() {
                    break;
                }
            }

            // 4. Push pending channel output into fe-ssh and finalize exited channels.
            self.flush_channels();

            // 5. Try to write pending SSH output bytes to the socket immediately.
            if !self.flush_ssh_output() {
                break;
            }

            if self.server.is_closed() {
                let since = *self.closing_since.get_or_insert_with(Instant::now);
                if self.server.output().is_empty() || since.elapsed() >= CLOSE_DRAIN_TIMEOUT {
                    break;
                }
            }
            if self.ssh_eof && self.server.output().is_empty() {
                break;
            }

            // 6. Check signals.
            while let Some(sig) = signal::take() {
                match sig {
                    signal::SIGTERM | signal::SIGINT => {
                        if !self.shutting_down {
                            self.shutting_down = true;
                            self.server.disconnect("Server shutting down");
                            let _ = self.flush_ssh_output();
                        }
                        self.cleanup_all();
                        return 0;
                    }
                    signal::SIGCHLD => {
                        self.reap_children();
                    }
                    _ => {}
                }
            }

            // 7. Timers: tick, login grace time, keepalive, idle timeout.
            let elapsed_secs = self.started.elapsed().as_secs();
            if elapsed_secs > self.last_tick_sec {
                self.last_tick_sec = elapsed_secs;
                self.server.tick(elapsed_secs);
            }

            if !self.server.is_authenticated() && elapsed_secs >= self.ctx.config.login_grace_time {
                let _ = self.db.log(
                    "sshd",
                    &format!(
                        "Login grace time exceeded for {} port {}",
                        self.peer.ip(),
                        self.peer.port()
                    ),
                );
                self.pending_delay = None;
                self.server.disconnect("Login grace time exceeded");
                let _ = self.flush_ssh_output();
                break;
            }

            if self.server.is_authenticated() {
                if self.ctx.config.idle_timeout > 0
                    && self.last_activity.elapsed().as_secs() >= self.ctx.config.idle_timeout
                {
                    self.server.disconnect("Idle timeout exceeded");
                    let _ = self.flush_ssh_output();
                    break;
                }
                if self.ctx.config.client_alive_interval > 0
                    && self.last_keepalive.elapsed().as_secs()
                        >= self.ctx.config.client_alive_interval
                {
                    if self.server.unanswered_keepalives() >= self.ctx.config.client_alive_count_max
                    {
                        self.server.disconnect("Client alive timeout");
                        let _ = self.flush_ssh_output();
                        break;
                    }
                    self.server.send_keepalive();
                    self.last_keepalive = Instant::now();
                }
            }

            // 8. Clear expired forward-accept backoff and build poll set.
            self.clear_expired_forward_backoff(Instant::now());
            let (mut poll_fds, targets) = self.build_poll_set();
            let timeout = self.compute_poll_timeout();
            match poll::poll(&mut poll_fds, Some(timeout)) {
                Ok(0) => {
                    self.reap_children();
                    continue;
                }
                Ok(_) => {}
                Err(Errno::EINTR) => {
                    self.reap_children();
                    continue;
                }
                Err(_) => break,
            }

            // 9. Dispatch ready descriptors.
            for (pfd, target) in poll_fds.iter().zip(targets.iter()) {
                if pfd.revents == 0 {
                    continue;
                }
                match *target {
                    PollTarget::SshSocket => {
                        if pfd.revents & POLLOUT != 0 && !self.flush_ssh_output() {
                            self.ssh_eof = true;
                        }
                        if pfd.revents & (POLLIN | POLLHUP | POLLERR) != 0
                            && !self.ssh_eof
                            && !self.server.is_closed()
                            && self.closing_since.is_none()
                        {
                            match self.stream.read(&mut net_buf) {
                                Ok(0) => {
                                    self.ssh_eof = true;
                                }
                                Ok(n) => {
                                    if !self.server.is_closed() {
                                        self.last_activity = Instant::now();
                                    }
                                    let _ = self.server.input(&net_buf[..n]);
                                }
                                Err(Errno::EAGAIN | Errno::EINTR) => {}
                                Err(_) => {
                                    self.ssh_eof = true;
                                }
                            }
                        } else if (pfd.revents & (POLLHUP | POLLERR) != 0)
                            && (self.server.is_closed() || self.closing_since.is_some())
                        {
                            self.ssh_eof = true;
                        }
                    }
                    PollTarget::WakePipe => {
                        let mut drain = [0u8; 64];
                        let _ = self.wake_read.read(&mut drain);
                        self.drain_connect_results();
                    }
                    PollTarget::ForwardAccept(idx) => {
                        self.accept_forward_connections(idx);
                    }
                    PollTarget::ChanIn(id) => {
                        if pfd.revents & (POLLOUT | POLLERR | POLLHUP) != 0 {
                            self.write_channel_input(id);
                        }
                    }
                    PollTarget::ChanOut(id) => {
                        if pfd.revents & (POLLIN | POLLHUP | POLLERR) != 0 {
                            self.read_channel_pipe(id, false, &mut io_buf);
                        }
                    }
                    PollTarget::ChanErr(id) => {
                        if pfd.revents & (POLLIN | POLLHUP | POLLERR) != 0 {
                            self.read_channel_pipe(id, true, &mut io_buf);
                        }
                    }
                    PollTarget::ChanPty(id) => {
                        if pfd.revents & POLLOUT != 0 {
                            self.write_channel_input(id);
                        }
                        if pfd.revents & (POLLIN | POLLHUP | POLLERR) != 0 {
                            self.read_channel_pty(id, &mut io_buf);
                        }
                    }
                    PollTarget::ChanFwd(id) => {
                        if pfd.revents & POLLOUT != 0 {
                            self.write_channel_input(id);
                        }
                        if pfd.revents & (POLLIN | POLLHUP | POLLERR) != 0 {
                            self.read_channel_forward(id, &mut io_buf);
                        }
                    }
                }
            }
            self.reap_children();
        }

        self.cleanup_all();
        0
    }

    fn clear_expired_forward_backoff(&mut self, now: Instant) {
        if self
            .forward_accept_backoff_until
            .is_some_and(|until| now >= until)
        {
            self.forward_accept_backoff_until = None;
        }
    }

    fn compute_poll_timeout(&mut self) -> Duration {
        let mut ms: u64 = 100;
        let now = Instant::now();
        self.clear_expired_forward_backoff(now);
        if let Some(delay) = &self.pending_delay {
            if delay.until <= now {
                return Duration::from_millis(1);
            }
            let rem = delay.until.duration_since(now).as_millis() as u64;
            ms = ms.min(rem.max(1));
        }
        if let Some(since) = self.closing_since {
            let deadline = since + CLOSE_DRAIN_TIMEOUT;
            if deadline <= now {
                return Duration::from_millis(1);
            }
            let rem = deadline.duration_since(now).as_millis() as u64;
            ms = ms.min(rem.max(1));
        }
        if let Some(until) = self.forward_accept_backoff_until {
            let rem = until.duration_since(now).as_millis() as u64;
            ms = ms.min(rem.max(1));
        }
        Duration::from_millis(ms)
    }

    fn build_poll_set(&self) -> (Vec<PollFd>, Vec<PollTarget>) {
        let mut fds = Vec::with_capacity(16);
        let mut targets = Vec::with_capacity(16);

        let server_closed = self.server.is_closed() || self.closing_since.is_some();
        let ssh_ev = ssh_poll_events(
            self.ssh_eof,
            self.pending_delay.is_some(),
            server_closed,
            self.server.output().len(),
        );
        fds.push(poll::pollfd(&self.stream, ssh_ev));
        targets.push(PollTarget::SshSocket);

        if server_closed {
            return (fds, targets);
        }

        fds.push(poll::pollfd(&self.wake_read, POLLIN));
        targets.push(PollTarget::WakePipe);

        let now = Instant::now();
        if should_poll_forward_listeners(
            self.channels.len(),
            self.ctx.config.max_channels,
            self.server.output().len(),
            server_closed,
            self.forward_accept_backoff_until,
            now,
        ) {
            for (idx, fwd) in self.forwards.iter().enumerate() {
                fds.push(poll::pollfd(&fwd.listener, POLLIN));
                targets.push(PollTarget::ForwardAccept(idx));
            }
        }

        let ssh_can_take_more = self.server.output().len() < MAX_SSH_OUT_BUFFER;
        for (&id, ch) in &self.channels {
            let can_read =
                ssh_can_take_more && ch.out_pending.is_none() && self.server.send_space(id) > 0;
            match &ch.kind {
                ChannelKind::Session {
                    stdin,
                    stdout,
                    stderr,
                    pty_master,
                    ..
                } => {
                    if let Some(master) = pty_master {
                        let mut ev = 0u16;
                        if can_read {
                            ev |= POLLIN;
                        }
                        if !ch.in_queue.is_empty() {
                            ev |= POLLOUT;
                        }
                        if ev != 0 {
                            fds.push(poll::pollfd(master, ev));
                            targets.push(PollTarget::ChanPty(id));
                        }
                    } else {
                        if let Some(sin) = stdin
                            && !ch.in_queue.is_empty()
                        {
                            fds.push(poll::pollfd(sin, POLLOUT));
                            targets.push(PollTarget::ChanIn(id));
                        }
                        if let Some(sout) = stdout
                            && can_read
                        {
                            fds.push(poll::pollfd(sout, POLLIN));
                            targets.push(PollTarget::ChanOut(id));
                        }
                        if let Some(serr) = stderr
                            && can_read
                        {
                            fds.push(poll::pollfd(serr, POLLIN));
                            targets.push(PollTarget::ChanErr(id));
                        }
                    }
                }
                ChannelKind::Forward {
                    stream: Some(sock),
                    read_open,
                    write_open,
                } => {
                    let mut ev = 0u16;
                    if *read_open && can_read {
                        ev |= POLLIN;
                    }
                    if *write_open && !ch.in_queue.is_empty() {
                        ev |= POLLOUT;
                    }
                    if ev != 0 {
                        fds.push(poll::pollfd(sock, ev));
                        targets.push(PollTarget::ChanFwd(id));
                    }
                }
                ChannelKind::Forward { stream: None, .. } => {}
            }
        }
        (fds, targets)
    }

    fn flush_ssh_output(&mut self) -> bool {
        while !self.server.output().is_empty() {
            let out = self.server.output();
            match self.stream.write(out) {
                Ok(0) => return false,
                Ok(n) => self.server.advance_output(n),
                Err(Errno::EAGAIN | Errno::EINTR) => break,
                Err(_) => return false,
            }
        }
        true
    }

    fn handle_event(&mut self, event: Event, auth_local_failures: &mut u32) {
        if !self.server.is_closed() && self.closing_since.is_none() {
            self.last_activity = Instant::now();
        }
        match event {
            Event::Auth(req) => {
                let mut auth = Authenticator::new(
                    &self.ctx.config,
                    &self.db,
                    self.peer,
                    self.ctx.no_switch_user,
                );
                let decision = auth.evaluate(&req);
                match decision {
                    AuthDecision::Accept {
                        user,
                        restrictions,
                        complete,
                        detail,
                    } => {
                        if complete {
                            if self.drop_privileges_for(&user).is_err() {
                                let _ = self.db.log(
                                    "sshd",
                                    &format!("Privilege drop failed for {}", user.name),
                                );
                                self.server.disconnect("Internal session error");
                                return;
                            }
                            // Report successful post-setuid authentication to the privileged
                            // master listener so root writes /var/log/auth.log and lastlog.
                            if let Some(mut pipe) = self.auth_pipe.take() {
                                let msg =
                                    crate::listener::encode_auth_notification(&user.name, &detail);
                                let _ = pipe.write_all(&msg);
                            } else {
                                // Standalone test fallback when no master listener pipe exists.
                                let _ = self.db.log("sshd", &detail);
                                let _ = self
                                    .db
                                    .record_login(&user.name, &self.peer.ip().to_string());
                            }
                            self.authed_user = Some(user);
                        }
                        let _ = self.server.accept_auth_restricted(restrictions);
                    }
                    AuthDecision::Reject {
                        counts_as_failure,
                        delay_seconds,
                        detail,
                    } => {
                        if counts_as_failure {
                            *auth_local_failures = auth_local_failures.saturating_add(1);
                            let _ = self.db.log("sshd", &detail);
                        }
                        let extra_delay = if counts_as_failure {
                            delay_seconds
                                .max(crate::auth::fallback_delay_seconds(*auth_local_failures))
                        } else {
                            0
                        };
                        if !self.ctx.no_auth_delay && extra_delay > 0 {
                            let remaining = self
                                .ctx
                                .config
                                .login_grace_time
                                .saturating_sub(self.started.elapsed().as_secs());
                            let wait = extra_delay.min(remaining);
                            if wait > 0 {
                                self.pending_delay = Some(PendingDelay {
                                    until: Instant::now() + Duration::from_secs(wait),
                                });
                                return;
                            }
                        }
                        let _ = self.server.reject_auth();
                    }
                }
            }

            Event::SessionOpened { channel } => {
                self.channels.insert(channel, ChannelState::new_session());
            }

            Event::PtyRequest { channel, pty } => {
                let allocated = pty::allocate_pty(pty.size, &pty.modes);
                match allocated {
                    Ok(pair) => {
                        let ch = self
                            .channels
                            .entry(channel)
                            .or_insert_with(ChannelState::new_session);
                        if let ChannelKind::Session {
                            pty: slot, pty_req, ..
                        } = &mut ch.kind
                        {
                            *slot = Some(pair);
                            *pty_req = Some(pty);
                            let _ = self.server.accept_request(channel);
                        } else {
                            let _ = self.server.refuse_request(channel);
                        }
                    }
                    Err(_) => {
                        let _ = self.server.refuse_request(channel);
                    }
                }
            }

            Event::WindowChange { channel, size } => {
                if let Some(ch) = self.channels.get(&channel)
                    && let ChannelKind::Session {
                        pty_master, pty, ..
                    } = &ch.kind
                {
                    if let Some(master) = pty_master {
                        let _ = pty::resize_pty(master, size);
                    } else if let Some(pair) = pty {
                        let _ = pty::resize_pty(&pair.master, size);
                    }
                }
            }

            Event::Env {
                channel,
                name,
                value,
            } => {
                if env_name_allowed(&name)
                    && value.len() <= MAX_ENV_VALUE_LEN
                    && !value.contains(&0)
                    && let Ok(val_str) = String::from_utf8(value)
                    && let Some(ch) = self.channels.get_mut(&channel)
                    && let ChannelKind::Session { env, .. } = &mut ch.kind
                    && env.len() < MAX_CHANNEL_ENV
                {
                    env.push((name, val_str));
                }
            }

            Event::Start {
                channel,
                program,
                original_command,
            } => {
                if self.start_program(channel, program, original_command) {
                    let _ = self.server.accept_request(channel);
                } else {
                    let _ = self.server.refuse_request(channel);
                }
            }

            Event::Signal { channel, name } => {
                if let Some(sig) = pty::ssh_signal_to_num(&name)
                    && let Some(ch) = self.channels.get_mut(&channel)
                    && let ChannelKind::Session {
                        child,
                        pty_master,
                        exit,
                        ..
                    } = &mut ch.kind
                    && exit.is_none()
                    && let Some(c) = child.as_mut()
                {
                    if let Ok(Some(status)) = c.try_wait() {
                        *exit = Some(status);
                        *child = None;
                    } else {
                        let pid = c.id() as i32;
                        let pgid = pty_master
                            .as_ref()
                            .and_then(|m| term::foreground(m).ok())
                            .filter(|&p| p > 0)
                            .unwrap_or(pid);
                        if process::kill(-pgid, sig).is_err() {
                            let _ = process::kill(pid, sig);
                        }
                    }
                }
            }

            Event::Data { channel, data } => {
                let len = data.len();
                let queued = if let Some(ch) = self.channels.get_mut(&channel) {
                    let writable = match &ch.kind {
                        ChannelKind::Session {
                            stdin, pty_master, ..
                        } => stdin.is_some() || pty_master.is_some(),
                        ChannelKind::Forward { write_open, .. } => *write_open,
                    };
                    if writable {
                        ch.in_queue.push_back((data, 0));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if queued {
                    self.write_channel_input(channel);
                } else {
                    let _ = self.server.consumed(channel, len);
                }
            }

            Event::Eof { channel } => {
                if let Some(ch) = self.channels.get_mut(&channel) {
                    ch.client_eof = true;
                    if ch.in_queue.is_empty() {
                        self.finish_channel_input(channel);
                    }
                }
            }

            Event::WindowAdjusted { .. } => {}

            Event::Closed { channel } | Event::ChannelOpenFailed { channel, .. } => {
                self.close_and_reap_channel(channel);
            }

            Event::DirectTcpip {
                channel,
                host,
                port,
                ..
            } => {
                if !self.ctx.config.allow_forwarding {
                    let _ = self.server.reject_channel(channel);
                    return;
                }
                let queue = self.connect_done.clone();
                let wake = self.wake_write.clone();
                let spawned = thread::Builder::new().spawn(move || {
                    let res = connect_ipv4_timeout(&host, port, DIRECT_CONNECT_TIMEOUT);
                    if let Ok(mut q) = queue.lock() {
                        q.push_back(ConnectDone {
                            channel,
                            result: res,
                        });
                    }
                    if let Ok(mut w) = wake.lock() {
                        let _ = w.write(b"!");
                    }
                });
                if spawned.is_err() {
                    let _ = self.server.reject_channel(channel);
                }
            }

            Event::ChannelOpened { channel } => {
                if let Some(ch) = self.channels.get_mut(&channel)
                    && let ChannelKind::Forward {
                        stream: Some(_),
                        read_open,
                        write_open,
                    } = &mut ch.kind
                {
                    *read_open = true;
                    *write_open = true;
                    ch.started = true;
                }
            }

            Event::ForwardRequest { address, port } => {
                if !self.ctx.config.allow_forwarding || self.forwards.len() >= MAX_FORWARD_LISTENERS
                {
                    let _ = self.server.refuse_forward();
                    return;
                }
                let Some(bind_ip) = resolve_forward_bind(&address, self.ctx.config.gateway_ports)
                else {
                    let _ = self.server.refuse_forward();
                    return;
                };
                match TcpListener::bind((bind_ip, port)) {
                    Ok(listener) => {
                        let Ok(actual) = listener.local_addr() else {
                            let _ = self.server.refuse_forward();
                            return;
                        };
                        if listener.set_nonblocking(true).is_err() {
                            let _ = self.server.refuse_forward();
                            return;
                        }
                        let bound_port = actual.port();
                        self.forwards.push(ForwardListener {
                            requested_addr: address,
                            bound_port,
                            listener,
                        });
                        let _ = self.server.accept_forward(bound_port);
                    }
                    Err(_) => {
                        let _ = self.server.refuse_forward();
                    }
                }
            }

            Event::CancelForward { address, port } => {
                self.forwards
                    .retain(|f| !(f.bound_port == port && f.requested_addr == address));
            }

            Event::Disconnected { .. } => {
                self.ssh_eof = true;
            }

            _ => {}
        }
    }

    fn drop_privileges_for(&mut self, user: &User) -> fe_ulib::Result<()> {
        if user.uid == 0 {
            return Err(Errno::EPERM);
        }
        #[cfg(target_os = "none")]
        let skip_switch = {
            if self.ctx.no_switch_user {
                return Err(Errno::EPERM);
            }
            false
        };
        #[cfg(not(target_os = "none"))]
        let skip_switch = {
            if self.ctx.no_switch_user
                && (process::getuid() == 0 || process::getruid() == 0)
                && crate::config::is_system_root(&self.ctx.root_dir)
            {
                return Err(Errno::EPERM);
            }
            self.ctx.no_switch_user
        };

        let mut session = self.db.session(user, None).map_err(|_| Errno::EACCES)?;
        session.set_var(
            "SSH_CONNECTION",
            &format!(
                "{} {} {} {}",
                self.peer.ip(),
                self.peer.port(),
                self.local.ip(),
                self.local.port()
            ),
        );
        session.set_var(
            "SSH_CLIENT",
            &format!(
                "{} {} {}",
                self.peer.ip(),
                self.peer.port(),
                self.local.port()
            ),
        );

        if !skip_switch {
            process::set_groups(session.groups().get(1..).unwrap_or(&[]))?;
            process::setuid(user.uid, user.gid)?;
            if process::getuid() != user.uid
                || process::getruid() != user.uid
                || process::getgid() != user.gid
                || process::getrgid() != user.gid
            {
                return Err(Errno::EPERM);
            }
        }
        if self.ctx.root_dir != "/" && !self.ctx.root_dir.is_empty() {
            let dir = session.directory().to_string();
            session.set_var("HOME", &dir);
        }
        let _ = env::set_current_dir(session.directory());
        self.user_session = Some(session);
        Ok(())
    }

    fn resolve_sftp_binary(&self) -> Option<String> {
        if fs::metadata(&self.ctx.config.sftp_server).is_ok_and(|m| m.is_file()) {
            return Some(self.ctx.config.sftp_server.clone());
        }
        if let Some(ref exe) = self.ctx.self_exe
            && let Some(dir) = path::parent(exe)
        {
            let sibling = path::join(dir, "sftp-server");
            if fs::metadata(&sibling).is_ok_and(|m| m.is_file()) {
                return Some(sibling);
            }
        }
        if fs::metadata("/bin/sftp-server").is_ok_and(|m| m.is_file()) {
            return Some(String::from("/bin/sftp-server"));
        }
        None
    }

    fn start_program(
        &mut self,
        id: ChannelId,
        program: Program,
        original_command: Option<Vec<u8>>,
    ) -> bool {
        let Some(user_session) = self.user_session.clone() else {
            return false;
        };
        let sftp_bin = match &program {
            Program::Subsystem(name) if name == "sftp" => match self.resolve_sftp_binary() {
                Some(p) => Some(p),
                None => return false,
            },
            Program::Subsystem(_) => return false,
            _ => None,
        };

        let Some(ch) = self.channels.get_mut(&id) else {
            return false;
        };
        if ch.started {
            return false;
        }
        let ChannelKind::Session {
            pty,
            pty_req,
            env: extra_env,
            child: child_slot,
            stdin: stdin_slot,
            stdout: stdout_slot,
            stderr: stderr_slot,
            pty_master: master_slot,
            ..
        } = &mut ch.kind
        else {
            return false;
        };

        let mut cmd = match &program {
            Program::Shell => {
                let mut c = Command::new(user_session.shell());
                let base = path::file_name(user_session.shell()).unwrap_or("sh");
                c.arg0(format!("-{base}"));
                c
            }
            Program::Exec(line) => {
                let Ok(cmd_str) = core::str::from_utf8(line) else {
                    return false;
                };
                if cmd_str.contains('\0') {
                    return false;
                }
                let mut c = Command::new(user_session.shell());
                c.arg("-c").arg(cmd_str);
                c
            }
            Program::Subsystem(_) => Command::new(sftp_bin.as_deref().unwrap_or("")),
        };

        cmd.env_clear().envs(user_session.env());
        cmd.current_dir(user_session.directory());
        for (k, v) in extra_env.iter() {
            cmd.env(k, v);
        }
        if let Some(orig) = original_command {
            let text = String::from_utf8_lossy(&orig);
            if !text.contains('\0') {
                cmd.env("SSH_ORIGINAL_COMMAND", text.as_ref());
            }
        }

        if let Some(pair) = pty.take() {
            if let Some(req) = pty_req.as_ref()
                && valid_term(&req.term)
            {
                cmd.env("TERM", &req.term);
            }
            if let Ok(pts_path) = pair.path() {
                cmd.env("SSH_TTY", &pts_path);
            }
            cmd.fd(0, &pair.slave)
                .fd(1, &pair.slave)
                .fd(2, &pair.slave)
                .controlling_terminal(0)
                .foreground(true);
            let Ok(child) = cmd.spawn() else {
                return false;
            };
            // Drop slave in parent so master receives EOF/EIO when child exits.
            let master = pair.master;
            drop(pair.slave);
            let _ = poll::set_nonblocking(&master, true);
            *child_slot = Some(child);
            *master_slot = Some(master);
            ch.started = true;
            true
        } else {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
            let Ok(mut child) = cmd.spawn() else {
                return false;
            };
            let stdin = child.stdin.take();
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            if let Some(ref s) = stdin {
                let _ = poll::set_nonblocking(s, true);
            }
            if let Some(ref s) = stdout {
                let _ = poll::set_nonblocking(s, true);
            }
            if let Some(ref s) = stderr {
                let _ = poll::set_nonblocking(s, true);
            }
            *child_slot = Some(child);
            *stdin_slot = stdin;
            *stdout_slot = stdout;
            *stderr_slot = stderr;
            ch.started = true;
            true
        }
    }

    fn write_channel_input(&mut self, id: ChannelId) {
        let Some((total_consumed, client_eof, queue_empty)) =
            self.channels.get_mut(&id).map(ChannelState::drain_input)
        else {
            return;
        };
        if total_consumed > 0 {
            let _ = self.server.consumed(id, total_consumed);
        }
        if client_eof && queue_empty {
            self.finish_channel_input(id);
        }
    }

    fn finish_channel_input(&mut self, id: ChannelId) {
        if let Some(ch) = self.channels.get_mut(&id) {
            match &mut ch.kind {
                ChannelKind::Session {
                    stdin, pty_master, ..
                } => {
                    if pty_master.is_none() {
                        *stdin = None;
                    }
                }
                ChannelKind::Forward {
                    stream, write_open, ..
                } => {
                    if *write_open {
                        *write_open = false;
                        if let Some(s) = stream {
                            let _ = s.shutdown(Shutdown::Write);
                        }
                    }
                }
            }
        }
    }

    fn read_channel_pipe(&mut self, id: ChannelId, is_stderr: bool, buf: &mut [u8]) {
        let space = self.server.send_space(id);
        if space == 0 {
            return;
        }
        let max_read = buf.len().min(space.max(4096));
        let Some(ch) = self.channels.get_mut(&id) else {
            return;
        };
        if ch.out_pending.is_some() {
            return;
        }
        let ChannelKind::Session { stdout, stderr, .. } = &mut ch.kind else {
            return;
        };
        let res = if is_stderr {
            match stderr.as_mut() {
                Some(s) => s.read(&mut buf[..max_read]),
                None => return,
            }
        } else {
            match stdout.as_mut() {
                Some(s) => s.read(&mut buf[..max_read]),
                None => return,
            }
        };
        match res {
            Ok(0) => {
                if is_stderr {
                    *stderr = None;
                } else {
                    *stdout = None;
                }
            }
            Ok(n) => {
                self.last_activity = Instant::now();
                let sent = if is_stderr {
                    self.server.send_stderr(id, &buf[..n])
                } else {
                    self.server.send_data(id, &buf[..n])
                };
                match sent {
                    Ok(k) if k < n => {
                        ch.out_pending = Some(PendingOut {
                            stderr: is_stderr,
                            data: buf[k..n].to_vec(),
                            sent: 0,
                        });
                    }
                    Ok(_) => {}
                    Err(_) => {
                        if is_stderr {
                            *stderr = None;
                        } else {
                            *stdout = None;
                        }
                    }
                }
            }
            Err(Errno::EAGAIN | Errno::EINTR) => {}
            Err(_) => {
                if is_stderr {
                    *stderr = None;
                } else {
                    *stdout = None;
                }
            }
        }
    }

    fn read_channel_pty(&mut self, id: ChannelId, buf: &mut [u8]) {
        let space = self.server.send_space(id);
        if space == 0 {
            return;
        }
        let max_read = buf.len().min(space.max(4096));
        let Some(ch) = self.channels.get_mut(&id) else {
            return;
        };
        if ch.out_pending.is_some() {
            return;
        }
        let ChannelKind::Session { pty_master, .. } = &mut ch.kind else {
            return;
        };
        let Some(master) = pty_master.as_mut() else {
            return;
        };
        match master.read(&mut buf[..max_read]) {
            Ok(0) => {
                *pty_master = None;
            }
            Ok(n) => {
                self.last_activity = Instant::now();
                match self.server.send_data(id, &buf[..n]) {
                    Ok(k) if k < n => {
                        ch.out_pending = Some(PendingOut {
                            stderr: false,
                            data: buf[k..n].to_vec(),
                            sent: 0,
                        });
                    }
                    Ok(_) => {}
                    Err(_) => {
                        *pty_master = None;
                    }
                }
            }
            Err(Errno::EAGAIN | Errno::EINTR) => {}
            // On Linux, reading a PTY master after the slave closes returns EIO.
            Err(_) => {
                *pty_master = None;
            }
        }
    }

    fn read_channel_forward(&mut self, id: ChannelId, buf: &mut [u8]) {
        let space = self.server.send_space(id);
        if space == 0 {
            return;
        }
        let max_read = buf.len().min(space.max(4096));
        let Some(ch) = self.channels.get_mut(&id) else {
            return;
        };
        if ch.out_pending.is_some() {
            return;
        }
        let ChannelKind::Forward {
            stream: Some(sock),
            read_open,
            ..
        } = &mut ch.kind
        else {
            return;
        };
        if !*read_open {
            return;
        }
        match sock.read(&mut buf[..max_read]) {
            Ok(0) => {
                *read_open = false;
            }
            Ok(n) => {
                self.last_activity = Instant::now();
                match self.server.send_data(id, &buf[..n]) {
                    Ok(k) if k < n => {
                        ch.out_pending = Some(PendingOut {
                            stderr: false,
                            data: buf[k..n].to_vec(),
                            sent: 0,
                        });
                    }
                    Ok(_) => {}
                    Err(_) => {
                        *read_open = false;
                    }
                }
            }
            Err(Errno::EAGAIN | Errno::EINTR) => {}
            Err(_) => {
                *read_open = false;
            }
        }
    }

    fn accept_forward_connections(&mut self, idx: usize) {
        let Some(fwd) = self.forwards.get(idx) else {
            return;
        };
        let requested_addr = fwd.requested_addr.clone();
        let bound_port = fwd.bound_port;
        let mut accepted = 0usize;
        while accepted < MAX_FORWARD_ACCEPTS_PER_TICK {
            let now = Instant::now();
            if !should_poll_forward_listeners(
                self.channels.len(),
                self.ctx.config.max_channels,
                self.server.output().len(),
                self.server.is_closed() || self.closing_since.is_some(),
                self.forward_accept_backoff_until,
                now,
            ) {
                break;
            }
            match self.forwards[idx].listener.accept() {
                Ok((stream, peer)) => {
                    accepted += 1;
                    let _ = stream.set_nonblocking(true);
                    let _ = stream.set_nodelay(true);
                    let peer_ip = peer.ip().to_string();
                    match self.server.open_forwarded(
                        &requested_addr,
                        bound_port,
                        &peer_ip,
                        peer.port(),
                    ) {
                        Ok(id) => {
                            let mut state = ChannelState::new_forward(Some(stream));
                            // Wait for Event::ChannelOpened before reading/writing.
                            state.started = false;
                            if let ChannelKind::Forward {
                                read_open,
                                write_open,
                                ..
                            } = &mut state.kind
                            {
                                *read_open = false;
                                *write_open = false;
                            }
                            self.channels.insert(id, state);
                        }
                        Err(_) => {
                            drop(stream);
                        }
                    }
                }
                Err(Errno::EAGAIN | Errno::EINTR) => break,
                Err(Errno::EMFILE | Errno::ENFILE | Errno::ENOMEM) => {
                    self.forward_accept_backoff_until =
                        Some(Instant::now() + FORWARD_ACCEPT_BACKOFF);
                    break;
                }
                Err(_) => break,
            }
        }
    }

    fn drain_connect_results(&mut self) {
        let mut results = Vec::new();
        if let Ok(mut q) = self.connect_done.lock() {
            while let Some(item) = q.pop_front() {
                results.push(item);
            }
        }
        for item in results {
            match item.result {
                Ok(stream) => {
                    let _ = stream.set_nonblocking(true);
                    let _ = stream.set_nodelay(true);
                    if self.server.accept_channel(item.channel).is_ok() {
                        self.channels
                            .insert(item.channel, ChannelState::new_forward(Some(stream)));
                    }
                }
                Err(_) => {
                    let _ = self.server.reject_channel(item.channel);
                }
            }
        }
    }

    fn reap_children(&mut self) {
        for ch in self.channels.values_mut() {
            ch.reap_child();
        }
    }

    fn flush_channels(&mut self) {
        self.reap_children();
        let ids: Vec<ChannelId> = self.channels.keys().copied().collect();
        for id in ids {
            let Some(ch) = self.channels.get_mut(&id) else {
                continue;
            };
            if let Some(pending) = ch.out_pending.as_mut() {
                let rest = &pending.data[pending.sent..];
                let sent = if pending.stderr {
                    self.server.send_stderr(id, rest)
                } else {
                    self.server.send_data(id, rest)
                };
                match sent {
                    Ok(n) => {
                        pending.sent += n;
                        if pending.sent >= pending.data.len() {
                            ch.out_pending = None;
                        }
                    }
                    Err(_) => {
                        ch.out_pending = None;
                    }
                }
            }

            if !ch.started || ch.out_pending.is_some() {
                continue;
            }

            let no_readers = !ch.has_active_readers();
            match &mut ch.kind {
                ChannelKind::Session {
                    exit, exit_sent, ..
                } => {
                    if no_readers && let Some(status) = *exit {
                        if !*exit_sent {
                            *exit_sent = true;
                            if let Some(sig) = status.signal() {
                                let name = pty::num_to_ssh_signal(sig);
                                let _ = self.server.exit_signal(id, name, false, "");
                            } else {
                                let code = status.code().unwrap_or(255) as u32;
                                let _ = self.server.exit_status(id, code);
                            }
                        }
                        if !ch.eof_sent {
                            ch.eof_sent = true;
                            let _ = self.server.send_eof(id);
                        }
                        if !ch.close_sent {
                            ch.close_sent = true;
                            let _ = self.server.close_channel(id);
                        }
                    }
                }
                ChannelKind::Forward { write_open, .. } => {
                    if no_readers && !ch.eof_sent {
                        ch.eof_sent = true;
                        let _ = self.server.send_eof(id);
                    }
                    if no_readers && !*write_open && ch.in_queue.is_empty() && !ch.close_sent {
                        ch.close_sent = true;
                        let _ = self.server.close_channel(id);
                    }
                }
            }
        }
    }

    fn close_and_reap_channel(&mut self, id: ChannelId) {
        if let Some(ch) = self.channels.remove(&id) {
            ch.close_and_reap();
        }
    }

    fn cleanup_all(&mut self) {
        self.forwards.clear();
        let ids: Vec<ChannelId> = self.channels.keys().copied().collect();
        for id in ids {
            self.close_and_reap_channel(id);
        }
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

fn connect_addrs_timeout(
    addrs: &[Ipv4Addr],
    port: u16,
    timeout: Duration,
) -> fe_ulib::Result<TcpStream> {
    let deadline = Instant::now() + timeout;
    let mut last_err = Errno::ECONNREFUSED;
    for &ip in addrs {
        let now = Instant::now();
        if now >= deadline {
            return Err(Errno::ETIMEDOUT);
        }
        let remaining = deadline.duration_since(now);
        let addr = SocketAddr::from((ip, port));
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(s) => return Ok(s),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn connect_ipv4_timeout(host: &str, port: u16, timeout: Duration) -> fe_ulib::Result<TcpStream> {
    let addrs = lookup_host(host)?;
    connect_addrs_timeout(&addrs, port, timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_allowlist_accepts_only_locale_vars() {
        assert!(env_name_allowed("LANG"));
        assert!(env_name_allowed("LC_ALL"));
        assert!(env_name_allowed("LC_CTYPE"));
        assert!(!env_name_allowed("LD_PRELOAD"));
        assert!(!env_name_allowed("PATH"));
        assert!(!env_name_allowed("LC_bad"));
        assert!(!env_name_allowed("LC_FOO=BAR"));
    }

    #[test]
    fn forward_bind_enforces_gateway_ports_policy() {
        assert_eq!(
            resolve_forward_bind("0.0.0.0", false),
            Some(Ipv4Addr::LOCALHOST)
        );
        assert_eq!(resolve_forward_bind("", false), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(
            resolve_forward_bind("0.0.0.0", true),
            Some(Ipv4Addr::UNSPECIFIED)
        );
        assert_eq!(
            resolve_forward_bind("localhost", true),
            Some(Ipv4Addr::LOCALHOST)
        );
        assert_eq!(resolve_forward_bind("::1", true), None);
    }

    fn dummy_runner(root_dir: &str, no_switch_user: bool) -> SessionRunner {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).unwrap();
        let (server_stream, peer) = listener.accept().unwrap();
        let local = server_stream.local_addr().unwrap();
        let (wake_read, wake_write) = io::pipe().unwrap();
        let cfg = SshdConfig::default();
        let host_key = HostKey::from_seed(&[5u8; 32]);
        let server = Server::new(cfg.to_ssh_config(), kernel_random, host_key.clone());
        let db = Database::at(root_dir);
        let ctx = SessionContext {
            config: cfg,
            host_key,
            root_dir: root_dir.to_string(),
            no_switch_user,
            no_auth_delay: true,
            self_exe: None,
        };
        SessionRunner {
            ctx,
            db,
            peer,
            local,
            stream: server_stream,
            auth_pipe: None,
            server,
            user_session: None,
            authed_user: None,
            channels: BTreeMap::new(),
            forwards: Vec::new(),
            wake_read,
            wake_write: Arc::new(Mutex::new(wake_write)),
            connect_done: Arc::new(Mutex::new(VecDeque::new())),
            pending_delay: None,
            closing_since: None,
            forward_accept_backoff_until: None,
            started: Instant::now(),
            last_activity: Instant::now(),
            last_keepalive: Instant::now(),
            last_tick_sec: 0,
            ssh_eof: false,
            shutting_down: false,
        }
    }

    #[test]
    fn closed_server_stops_polling_pollin_and_keeps_pollout_only() {
        assert_eq!(ssh_poll_events(false, false, false, 0), POLLIN);
        assert_eq!(ssh_poll_events(false, false, false, 64), POLLIN | POLLOUT);
        assert_eq!(ssh_poll_events(false, false, true, 64), POLLOUT);
        assert_eq!(ssh_poll_events(false, false, true, 0), 0);
        assert_eq!(
            ssh_poll_events(false, false, false, MAX_SSH_OUT_BUFFER),
            POLLOUT
        );
    }

    #[test]
    fn forward_listener_polling_pauses_at_limits_and_backoff() {
        let now = Instant::now();
        assert!(should_poll_forward_listeners(0, 16, 0, false, None, now));
        assert!(!should_poll_forward_listeners(16, 16, 0, false, None, now));
        assert!(!should_poll_forward_listeners(
            0,
            16,
            MAX_SSH_OUT_BUFFER,
            false,
            None,
            now
        ));
        assert!(!should_poll_forward_listeners(0, 16, 0, true, None, now));
        assert!(!should_poll_forward_listeners(
            0,
            16,
            0,
            false,
            Some(now + Duration::from_millis(100)),
            now
        ));
        assert!(should_poll_forward_listeners(
            0,
            16,
            0,
            false,
            Some(now),
            now
        ));
    }

    #[test]
    fn drop_privileges_refuses_uid_zero_and_root_system_bypass() {
        let root = format!("/tmp/ferrite-sshd-sess-uid0-{}", process::id());
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let db = Database::at(&root);
        db.init().unwrap();
        let root_user = db.user("root").unwrap().unwrap();
        assert_eq!(root_user.uid, 0);

        let mut runner = dummy_runner(&root, true);
        assert_eq!(runner.drop_privileges_for(&root_user), Err(Errno::EPERM));

        // On Linux host as uid 0, no_switch_user against "/" must also be refused.
        if process::getuid() == 0 || process::getruid() == 0 {
            let mut alice_new = fe_users::NewUser::new("alice");
            alice_new.create_home = true;
            db.add_user(&alice_new).unwrap();
            let alice = db.user("alice").unwrap().unwrap();
            let mut sys_runner = dummy_runner("/", true);
            assert_eq!(sys_runner.drop_privileges_for(&alice), Err(Errno::EPERM));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reap_children_clears_child_handle_to_prevent_recycled_pid_signal() {
        let child = Command::new("/bin/true").spawn().unwrap();
        let mut ch = ChannelState::new_session();
        if let ChannelKind::Session { child: slot, .. } = &mut ch.kind {
            *slot = Some(child);
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            ch.reap_child();
            if let ChannelKind::Session { child, exit, .. } = &ch.kind
                && exit.is_some()
            {
                assert!(
                    child.is_none(),
                    "reaped child handle must be cleared immediately"
                );
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("child /bin/true did not exit within 2s");
    }

    #[test]
    fn broken_pty_write_clears_pty_master() {
        // A read-only File deterministically fails write() with EBADF, exercising
        // the broken pty_master cleanup path without OS PTY buffer variability.
        let ro_file = fs::File::open("/dev/null").unwrap();

        let mut ch = ChannelState::new_session();
        ch.in_queue.push_back((b"trigger-write".to_vec(), 0));
        if let ChannelKind::Session { pty_master, .. } = &mut ch.kind {
            *pty_master = Some(ro_file);
        }
        let (consumed, _, empty) = ch.drain_input();
        assert_eq!(consumed, b"trigger-write".len());
        assert!(empty);

        if let ChannelKind::Session { pty_master, .. } = &ch.kind {
            assert!(
                pty_master.is_none(),
                "broken PTY write must clear pty_master"
            );
        }
    }

    #[test]
    fn close_and_reap_gives_sighup_grace_window_before_sigkill() {
        let ready = format!("/tmp/ferrite-sshd-sighup-ready-{}.txt", process::id());
        let marker = format!("/tmp/ferrite-sshd-sighup-{}.txt", process::id());
        let _ = fs::remove_file(&ready);
        let _ = fs::remove_file(&marker);
        let script = format!(
            "trap 'echo got_hup > {}; exit 0' HUP; echo ok > {}; sleep 5 & wait $!",
            marker, ready
        );
        let child = Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .spawn()
            .unwrap();
        let wait_ready = Instant::now() + Duration::from_secs(2);
        while Instant::now() < wait_ready && !fs::exists(&ready) {
            thread::sleep(Duration::from_millis(5));
        }
        let mut ch = ChannelState::new_session();
        if let ChannelKind::Session { child: slot, .. } = &mut ch.kind {
            *slot = Some(child);
        }
        ch.close_and_reap();
        let got = fs::read_to_string(&marker).unwrap_or_default();
        let _ = fs::remove_file(&ready);
        let _ = fs::remove_file(&marker);
        assert!(
            got.contains("got_hup"),
            "expected child to handle SIGHUP during grace window before SIGKILL, got: {got:?}"
        );
    }

    #[test]
    fn connect_addrs_timeout_enforces_shared_deadline() {
        let addrs = [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::LOCALHOST,
        ];
        let res = connect_addrs_timeout(&addrs, 1, Duration::from_millis(0));
        assert_eq!(res.unwrap_err(), Errno::ETIMEDOUT);
    }

    #[test]
    fn forward_accept_backoff_clears_on_expiry_and_restores_poll_timeout() {
        let root = format!("/tmp/ferrite-sshd-sess-backoff-{}", process::id());
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut runner = dummy_runner(&root, true);

        // Active future backoff shortens the poll timeout below 100 ms.
        runner.forward_accept_backoff_until = Some(Instant::now() + Duration::from_millis(25));
        let active_timeout = runner.compute_poll_timeout();
        assert!(
            active_timeout <= Duration::from_millis(25),
            "expected shortened timeout while backoff active, got {active_timeout:?}"
        );
        assert!(runner.forward_accept_backoff_until.is_some());

        // Once the deadline passes, backoff must clear and timeout must return to 100 ms.
        thread::sleep(Duration::from_millis(35));
        let expired_timeout = runner.compute_poll_timeout();
        assert_eq!(expired_timeout, Duration::from_millis(100));
        assert!(
            runner.forward_accept_backoff_until.is_none(),
            "expired forward_accept_backoff_until must be cleared"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
