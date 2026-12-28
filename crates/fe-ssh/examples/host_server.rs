//! A small SSH server for the development machine, to try `fe-ssh` against a
//! real client. It listens on 127.0.0.1 only and runs commands with `/bin/sh`
//! as the user who started it.
//!
//! With `--pty yes` terminals are provided by `script` from util-linux. The
//! size of such a terminal is set once, later window changes are only logged.
//!
//! ```text
//! cargo run --release -p fe-ssh --example host_server -- \
//!     --user tester --authorized-keys keys.pub [--port-file PATH] [--lifetime SECONDS] \
//!     [--rekey-bytes N] [--host-key FILE] [--banner TEXT] [--keepalive SECONDS] [--pty yes]
//! ```
//!
//! A password login is possible when `FE_SSH_PASSWORD` is set.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use fe_ssh::{
    AuthMethod, AuthorizedKeys, ChannelId, Config, Event, HostKey, Program, PtyRequest, Random,
    Server,
};

const CHUNK: usize = 64 * 1024;
const LOGIN_TIME: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct Options {
    user: String,
    password: Option<String>,
    authorized_keys: Option<String>,
    host_key: HostKey,
    rekey_bytes: u64,
    banner: Option<String>,
    keepalive: Option<u64>,
    pty: bool,
}

/// What the helper threads report to the thread that owns the `Server`.
enum Message {
    Network(Vec<u8>),
    NetworkClosed,
    /// Bytes from a program or a forwarded socket. The reader waits for `done`.
    Output {
        channel: ChannelId,
        stderr: bool,
        data: Vec<u8>,
        done: Sender<()>,
    },
    OutputEnd {
        channel: ChannelId,
    },
    Consumed {
        channel: ChannelId,
        bytes: usize,
    },
    Connected {
        channel: ChannelId,
        stream: std::io::Result<TcpStream>,
    },
    Incoming {
        address: String,
        port: u16,
        stream: TcpStream,
    },
}

struct Pending {
    stderr: bool,
    data: Vec<u8>,
    sent: usize,
    done: Sender<()>,
}

#[derive(Default)]
struct State {
    env: Vec<(String, String)>,
    pty: Option<PtyRequest>,
    input: Option<Sender<Vec<u8>>>,
    child: Option<Child>,
    exit: Option<ExitStatus>,
    socket: Option<TcpStream>,
    /// Output streams that have not ended.
    readers: u32,
    started: bool,
    finished: bool,
    pending: VecDeque<Pending>,
}

fn urandom() -> impl Random + 'static {
    let mut file = File::open("/dev/urandom").expect("/dev/urandom");
    move |out: &mut [u8]| file.read_exact(out).expect("/dev/urandom")
}

/// Forwards everything from `source` to the server thread, one chunk at a time.
fn read_into(
    mut source: impl Read + Send + 'static,
    channel_id: ChannelId,
    stderr: bool,
    out: Sender<Message>,
) {
    thread::spawn(move || {
        let mut buffer = vec![0; CHUNK];
        loop {
            let n = match source.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            // One sender per chunk: when the server thread drops the data,
            // the wait below ends.
            let (done, wait) = channel();
            let message = Message::Output {
                channel: channel_id,
                stderr,
                data: buffer[..n].to_vec(),
                done,
            };
            if out.send(message).is_err() || wait.recv().is_err() {
                return;
            }
        }
        let _ = out.send(Message::OutputEnd {
            channel: channel_id,
        });
    });
}

/// Writes what arrives on the returned channel to `sink`. Dropping the sender
/// ends the output.
fn write_from<W: Write + Send + 'static>(
    mut sink: W,
    channel_id: ChannelId,
    out: Sender<Message>,
    finish: impl FnOnce(W) + Send + 'static,
) -> Sender<Vec<u8>> {
    let (sender, receiver): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = channel();
    thread::spawn(move || {
        for data in receiver {
            // A program that closed its input still has to let the client go on.
            let _ = sink.write_all(&data);
            let _ = out.send(Message::Consumed {
                channel: channel_id,
                bytes: data.len(),
            });
        }
        finish(sink);
    });
    sender
}

struct Forward {
    port: u16,
    stop: Arc<AtomicBool>,
}

struct Session {
    server: Server,
    options: Options,
    peer: std::net::IpAddr,
    out: Sender<Message>,
    channels: HashMap<ChannelId, State>,
    forwards: Vec<Forward>,
}

impl Session {
    fn attach_socket(&mut self, id: ChannelId, stream: TcpStream) {
        let (Ok(reader), Ok(writer)) = (stream.try_clone(), stream.try_clone()) else {
            let _ = self.server.close_channel(id);
            return;
        };
        let state = self.channels.entry(id).or_default();
        state.readers = 1;
        state.started = true;
        state.socket = Some(stream);
        read_into(reader, id, false, self.out.clone());
        state.input = Some(write_from(writer, id, self.out.clone(), |s| {
            let _ = s.shutdown(Shutdown::Write);
        }));
    }

    fn start(&mut self, id: ChannelId, program: Program, original: Option<Vec<u8>>) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let mut command = match &program {
            Program::Shell => Command::new("/bin/sh"),
            Program::Exec(line) => {
                let mut c = Command::new("/bin/sh");
                c.arg("-c").arg(std::ffi::OsStr::from_bytes(line));
                c
            }
            Program::Subsystem(name) if name == "sftp" => {
                Command::new("/usr/lib/openssh/sftp-server")
            }
            Program::Subsystem(_) => return false,
        };
        let state = self.channels.entry(id).or_default();
        if let Some(pty) = &state.pty {
            let line = match &program {
                Program::Shell => b"exec /bin/sh -i".to_vec(),
                Program::Exec(line) => line.clone(),
                Program::Subsystem(_) => return false,
            };
            let size = pty.size;
            let mut script = format!("stty rows {} cols {}\n", size.rows, size.cols).into_bytes();
            script.extend_from_slice(&line);
            command = Command::new("script");
            command
                .args(["-qfec"])
                .arg(std::ffi::OsStr::from_bytes(&script))
                .arg("/dev/null")
                .env("SHELL", "/bin/sh")
                .env("TERM", &pty.term);
        }
        command.envs(state.env.iter().cloned());
        if let Some(original) = original {
            command.env(
                "SSH_ORIGINAL_COMMAND",
                std::ffi::OsStr::from_bytes(&original),
            );
        }
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let Ok(mut child) = child else {
            return false;
        };
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return false;
        };
        state.started = true;
        state.readers = 2;
        state.child = Some(child);
        state.input = Some(write_from(stdin, id, self.out.clone(), drop));
        read_into(stdout, id, false, self.out.clone());
        read_into(stderr, id, true, self.out.clone());
        true
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Auth(request) => {
                let right_user = request.user == self.options.user;
                let mut restrictions = Default::default();
                let ok = match &request.method {
                    AuthMethod::None => false,
                    AuthMethod::Password(password) => {
                        right_user
                            && self
                                .options
                                .password
                                .as_ref()
                                .is_some_and(|p| p.as_bytes() == password.expose())
                    }
                    AuthMethod::PublicKey { key, .. } => {
                        let text = self
                            .options
                            .authorized_keys
                            .as_ref()
                            .and_then(|path| std::fs::read_to_string(path).ok())
                            .unwrap_or_default();
                        let keys = AuthorizedKeys::parse(&text);
                        let found = keys.find(key, Some(self.peer)).filter(|_| right_user);
                        if let Some(entry) = found {
                            restrictions = entry.restrictions.clone();
                        }
                        eprintln!(
                            "offered {} {}: {}",
                            key.algorithm(),
                            key.fingerprint(),
                            if found.is_some() { "known" } else { "unknown" }
                        );
                        found.is_some()
                    }
                };
                let _ = if ok {
                    self.server.accept_auth_restricted(restrictions)
                } else {
                    self.server.reject_auth()
                };
                if self.server.is_authenticated() {
                    eprintln!(
                        "login by {} with {:?}",
                        request.user,
                        self.server.algorithms()
                    );
                }
            }
            Event::SessionOpened { channel } => {
                self.channels.insert(channel, State::default());
            }
            Event::PtyRequest { channel, pty } => {
                eprintln!(
                    "terminal {:?} {}x{} with {} modes",
                    pty.term,
                    pty.size.cols,
                    pty.size.rows,
                    pty.modes.len()
                );
                if self.options.pty {
                    self.channels.entry(channel).or_default().pty = Some(pty);
                    let _ = self.server.accept_request(channel);
                } else {
                    let _ = self.server.refuse_request(channel);
                }
            }
            Event::WindowChange { size, .. } => {
                eprintln!("window change {}x{}", size.cols, size.rows);
            }
            Event::Env {
                channel,
                name,
                value,
            } => {
                if (name == "LANG" || name.starts_with("LC_"))
                    && let Ok(value) = String::from_utf8(value)
                {
                    eprintln!("environment {name}={value:?}");
                    self.channels
                        .entry(channel)
                        .or_default()
                        .env
                        .push((name, value));
                }
            }
            Event::Start {
                channel,
                program,
                original_command,
            } => {
                let _ = if self.start(channel, program, original_command) {
                    self.server.accept_request(channel)
                } else {
                    self.server.refuse_request(channel)
                };
            }
            Event::Data { channel, data } => {
                let length = data.len();
                let sent = self
                    .channels
                    .get(&channel)
                    .and_then(|s| s.input.as_ref())
                    .is_some_and(|input| input.send(data).is_ok());
                if !sent {
                    let _ = self.server.consumed(channel, length);
                }
            }
            Event::Eof { channel } => {
                if let Some(state) = self.channels.get_mut(&channel) {
                    state.input = None;
                }
            }
            Event::Signal { channel, name } => {
                eprintln!("signal {name}");
                // The standard library can only kill.
                if matches!(name.as_str(), "KILL" | "TERM" | "INT" | "HUP")
                    && let Some(child) = self
                        .channels
                        .get_mut(&channel)
                        .and_then(|s| s.child.as_mut())
                {
                    let _ = child.kill();
                }
            }
            Event::Closed { channel } | Event::ChannelOpenFailed { channel, .. } => {
                if let Some(mut state) = self.channels.remove(&channel) {
                    if let Some(mut child) = state.child.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    // Stops the reader. The writer still delivers what it has,
                    // and then ends the other direction.
                    if let Some(socket) = state.socket.take() {
                        let _ = socket.shutdown(Shutdown::Read);
                    }
                }
            }
            Event::DirectTcpip {
                channel,
                host,
                port,
                ..
            } => {
                let out = self.out.clone();
                thread::spawn(move || {
                    let stream = TcpStream::connect((host.as_str(), port));
                    let _ = out.send(Message::Connected { channel, stream });
                });
            }
            Event::ChannelOpened { channel } => {
                if let Some(stream) = self
                    .channels
                    .get_mut(&channel)
                    .and_then(|s| s.socket.take())
                {
                    self.attach_socket(channel, stream);
                }
            }
            Event::ForwardRequest { address, port } => {
                // Only the loopback address, whatever the client asks for.
                match TcpListener::bind(("127.0.0.1", port)) {
                    Ok(listener) => self.listen(listener, address),
                    Err(_) => {
                        let _ = self.server.refuse_forward();
                    }
                }
            }
            Event::CancelForward { port, .. } => {
                eprintln!("forward on port {port} cancelled");
                self.stop_listening(port);
            }
            Event::Disconnected { reason, message } => {
                eprintln!("disconnected ({reason}): {message}");
            }
            _ => {}
        }
    }

    fn listen(&mut self, listener: TcpListener, address: String) {
        let Ok(local) = listener.local_addr() else {
            let _ = self.server.refuse_forward();
            return;
        };
        let port = local.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let out = self.out.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let message = Message::Incoming {
                    address: address.clone(),
                    port,
                    stream,
                };
                if out.send(message).is_err() {
                    break;
                }
            }
        });
        self.forwards.push(Forward { port, stop });
        let _ = self.server.accept_forward(port);
    }

    fn stop_listening(&mut self, port: u16) {
        self.forwards.retain(|forward| {
            if forward.port != port {
                return true;
            }
            forward.stop.store(true, Ordering::SeqCst);
            // Wakes the thread so that it sees the flag.
            let _ = TcpStream::connect(("127.0.0.1", port));
            false
        });
    }

    fn message(&mut self, message: Message) -> bool {
        match message {
            Message::Network(data) => {
                let _ = self.server.input(&data);
            }
            Message::NetworkClosed => return false,
            Message::Output {
                channel,
                stderr,
                data,
                done,
            } => {
                if let Some(state) = self.channels.get_mut(&channel) {
                    state.pending.push_back(Pending {
                        stderr,
                        data,
                        sent: 0,
                        done,
                    });
                }
            }
            Message::OutputEnd { channel } => {
                if let Some(state) = self.channels.get_mut(&channel) {
                    state.readers = state.readers.saturating_sub(1);
                }
            }
            Message::Consumed { channel, bytes } => {
                let _ = self.server.consumed(channel, bytes);
            }
            Message::Connected { channel, stream } => match stream {
                Ok(stream) => {
                    if self.server.accept_channel(channel).is_ok() {
                        self.attach_socket(channel, stream);
                    }
                }
                Err(_) => {
                    let _ = self.server.reject_channel(channel);
                }
            },
            Message::Incoming {
                address,
                port,
                stream,
            } => {
                let from = stream.peer_addr().ok();
                let (ip, from_port) =
                    from.map_or(("127.0.0.1".into(), 0), |a| (a.ip().to_string(), a.port()));
                if let Ok(id) = self.server.open_forwarded(&address, port, &ip, from_port) {
                    self.channels.entry(id).or_default().socket = Some(stream);
                }
            }
        }
        true
    }

    /// Hands waiting output to the server and ends finished channels.
    fn flush(&mut self) -> bool {
        let mut progress = false;
        for (&id, state) in &mut self.channels {
            while let Some(pending) = state.pending.front_mut() {
                let rest = &pending.data[pending.sent..];
                let sent = if pending.stderr {
                    self.server.send_stderr(id, rest)
                } else {
                    self.server.send_data(id, rest)
                };
                let Ok(sent) = sent else {
                    state.pending.clear();
                    break;
                };
                progress |= sent > 0;
                pending.sent += sent;
                if pending.sent < pending.data.len() {
                    break;
                }
                let _ = pending.done.send(());
                state.pending.pop_front();
            }
            if state.exit.is_none()
                && let Some(child) = state.child.as_mut()
            {
                state.exit = child.try_wait().ok().flatten();
            }
            let program_done = state.child.is_none() || state.exit.is_some();
            if state.started
                && !state.finished
                && state.readers == 0
                && state.pending.is_empty()
                && program_done
            {
                state.finished = true;
                if let Some(status) = state.exit {
                    let _ = match status.signal() {
                        Some(signal) => {
                            let name = match signal {
                                2 => "INT",
                                9 => "KILL",
                                15 => "TERM",
                                _ => "HUP",
                            };
                            self.server.exit_signal(id, name, false, "")
                        }
                        None => self
                            .server
                            .exit_status(id, status.code().unwrap_or(255) as u32),
                    };
                    let _ = self.server.send_eof(id);
                    let _ = self.server.close_channel(id);
                } else {
                    // A socket: end our direction, close once both have ended.
                    let _ = self.server.send_eof(id);
                    if state.input.is_none() {
                        let _ = self.server.close_channel(id);
                    }
                }
                progress = true;
            } else if state.finished && state.child.is_none() && state.input.is_none() {
                let _ = self.server.close_channel(id);
            }
        }
        progress
    }
}

fn serve(stream: TcpStream, options: Options) -> std::io::Result<()> {
    let peer = stream.peer_addr()?.ip();
    stream.set_nodelay(true)?;
    let (out, inbox) = channel();

    let mut reader = stream.try_clone()?;
    let network = out.clone();
    let (ack, wait) = channel::<()>();
    thread::spawn(move || {
        let mut buffer = vec![0; CHUNK];
        loop {
            let n = match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if network
                .send(Message::Network(buffer[..n].to_vec()))
                .is_err()
                || wait.recv().is_err()
            {
                return;
            }
        }
        let _ = network.send(Message::NetworkClosed);
    });

    let mut writer = stream;
    let config = Config {
        rekey_bytes: options.rekey_bytes,
        banner: options.banner.clone(),
        ..Config::default()
    };
    let server = Server::new(config, urandom(), options.host_key.clone());
    let mut session = Session {
        server,
        options,
        peer,
        out,
        channels: HashMap::new(),
        forwards: Vec::new(),
    };
    let started = Instant::now();
    let mut last_keepalive = Instant::now();
    loop {
        writer.write_all(&session.server.take_output())?;
        if session.server.is_closed() {
            break;
        }
        match inbox.recv_timeout(Duration::from_millis(20)) {
            Ok(message) => {
                let network = matches!(message, Message::Network(_));
                if !session.message(message) {
                    break;
                }
                if network {
                    while let Some(event) = session.server.poll_event() {
                        session.event(event);
                    }
                    let _ = ack.send(());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
        loop {
            while let Some(event) = session.server.poll_event() {
                session.event(event);
            }
            let progress = session.flush();
            writer.write_all(&session.server.take_output())?;
            if !progress {
                break;
            }
        }
        session.server.tick(started.elapsed().as_secs());
        if let Some(seconds) = session.options.keepalive
            && session.server.is_authenticated()
            && last_keepalive.elapsed() >= Duration::from_secs(seconds)
        {
            eprintln!(
                "keepalive, {} unanswered",
                session.server.unanswered_keepalives()
            );
            session.server.send_keepalive();
            last_keepalive = Instant::now();
        }
        if !session.server.is_authenticated() && started.elapsed() > LOGIN_TIME {
            session.server.disconnect("Login took too long");
        }
    }
    eprintln!(
        "connection ended after {} key exchanges",
        session.server.key_exchanges()
    );
    let ports: Vec<u16> = session.forwards.iter().map(|f| f.port).collect();
    for port in ports {
        session.stop_listening(port);
    }
    for state in session.channels.values_mut() {
        if let Some(child) = state.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    let _ = writer.shutdown(Shutdown::Both);
    Ok(())
}

/// Reads the key in `path`, or makes one and writes it there.
fn load_host_key(path: Option<&str>) -> std::io::Result<HostKey> {
    use std::os::unix::fs::OpenOptionsExt;
    let Some(path) = path else {
        return Ok(HostKey::generate(&mut urandom()));
    };
    match std::fs::read_to_string(path) {
        Ok(text) => HostKey::from_openssh(&text).map_err(std::io::Error::other),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let key = HostKey::generate(&mut urandom());
            let text = key.to_openssh("host", &mut urandom());
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?
                .write_all(text.as_bytes())?;
            Ok(key)
        }
        Err(error) => Err(error),
    }
}

fn main() -> std::io::Result<()> {
    let mut user = String::from("tester");
    let mut authorized_keys = None;
    let mut port_file = None;
    let mut lifetime = 3600;
    let mut rekey_bytes = Config::default().rekey_bytes;
    let mut host_key_file = None;
    let mut banner = None;
    let mut keepalive = None;
    let mut pty = false;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        let value = arguments.next();
        match (argument.as_str(), value) {
            ("--user", Some(v)) => user = v,
            ("--authorized-keys", Some(v)) => authorized_keys = Some(v),
            ("--port-file", Some(v)) => port_file = Some(v),
            ("--lifetime", Some(v)) => lifetime = v.parse().unwrap_or(lifetime),
            ("--rekey-bytes", Some(v)) => rekey_bytes = v.parse().unwrap_or(rekey_bytes),
            ("--host-key", Some(v)) => host_key_file = Some(v),
            ("--banner", Some(v)) => banner = Some(format!("{v}\n")),
            ("--keepalive", Some(v)) => keepalive = v.parse().ok(),
            ("--pty", Some(v)) => pty = v == "yes",
            _ => {
                eprintln!(
                    "usage: host_server [--user NAME] [--authorized-keys FILE] \
                     [--port-file FILE] [--lifetime SECONDS] [--rekey-bytes N] \
                     [--host-key FILE] [--banner TEXT] [--keepalive SECONDS] [--pty yes]"
                );
                std::process::exit(2);
            }
        }
    }
    let host_key = load_host_key(host_key_file.as_deref())?;
    let options = Options {
        user,
        password: std::env::var("FE_SSH_PASSWORD").ok(),
        authorized_keys,
        host_key,
        rekey_bytes,
        banner,
        keepalive,
        pty,
    };
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    println!("listening on 127.0.0.1:{port}");
    println!("host key: {}", options.host_key.public().to_line(""));
    if let Some(path) = port_file {
        std::fs::write(path, format!("{port}\n"))?;
    }
    // A forgotten server must not stay around.
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(lifetime));
        std::process::exit(0);
    });
    for stream in listener.incoming() {
        let stream = stream?;
        let options = options.clone();
        thread::spawn(move || {
            if let Err(error) = serve(stream, options) {
                eprintln!("connection failed: {error}");
            }
        });
    }
    Ok(())
}
