//! The connection protocol (RFC 4254): channels, requests and forwarding.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

use crate::Error;
use crate::event::{ChannelId, Event, Program, PtyRequest, WindowSize};
use crate::msg;
use crate::server::Server;
use crate::wire::{Put, Reader};

/// Largest amount of data in one message, in both directions.
const MAX_DATA: u32 = 32 * 1024;
/// Channel data is only queued while the output is below this.
const OUTPUT_LIMIT: usize = 1024 * 1024;
/// Requests of one kind (those of one channel, or the global ones) whose reply
/// is not sent yet. A client may send all its environment variables and ask for
/// a reply to each before the terminal has been set up.
const MAX_PENDING_REPLIES: usize = 128;
const MAX_FORWARDS: usize = 16;
const MAX_ENV_VARS: u32 = 64;
const MAX_ENV_NAME: usize = 256;
const MAX_ENV_VALUE: usize = 4096;
const MAX_TERM_NAME: usize = 256;
const MAX_HOST_NAME: usize = 256;
const MAX_SUBSYSTEM_NAME: usize = 256;
const MAX_SIGNAL_NAME: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The client asked, the application has not answered.
    Offered,
    /// We asked, the client has not answered.
    Opening,
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Pty,
    Start,
    Other,
}

/// A channel request whose reply is not sent yet. Replies keep the order of the
/// requests.
struct Reply {
    wanted: bool,
    answer: Option<bool>,
    asked: Asked,
}

struct Channel {
    session: bool,
    phase: Phase,
    peer: u32,
    peer_window: u32,
    peer_max_data: u32,
    /// What the client may still send.
    window: u32,
    /// Received and not consumed by the application.
    unconsumed: u32,
    /// Consumed and not yet given back to the client.
    to_adjust: u32,
    eof_sent: bool,
    eof_received: bool,
    close_sent: bool,
    pty: bool,
    started: bool,
    env_count: u32,
    replies: VecDeque<Reply>,
}

impl Channel {
    fn new(session: bool, phase: Phase, window: u32) -> Channel {
        Channel {
            session,
            phase,
            peer: 0,
            peer_window: 0,
            peer_max_data: 0,
            window,
            unconsumed: 0,
            to_adjust: 0,
            eof_sent: false,
            eof_received: false,
            close_sent: false,
            pty: false,
            started: false,
            env_count: 0,
            replies: VecDeque::new(),
        }
    }

    fn can_send(&self) -> bool {
        self.phase == Phase::Open && !self.eof_sent && !self.close_sent
    }
}

/// The answer to a global request.
enum Answer {
    Waiting { address: String, port: u16 },
    Success(Option<u32>),
    Failure,
}

struct Global {
    wanted: bool,
    answer: Answer,
}

#[derive(Default)]
pub(crate) struct Connection {
    channels: BTreeMap<u32, Channel>,
    next_id: u32,
    forwards: Vec<(String, u16)>,
    globals: VecDeque<Global>,
    keepalives: u32,
    no_more_sessions: bool,
}

/// A message addressed to the client's end of a channel.
fn channel_message(kind: u8, peer: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.put_u8(kind);
    out.put_u32(peer);
    out
}

/// A host name or address that is safe to log and to hand on.
fn plain_name(name: &str) -> bool {
    name.len() <= MAX_HOST_NAME && !name.contains(char::is_control)
}

fn size_from(r: &mut Reader<'_>) -> Result<WindowSize, Error> {
    Ok(WindowSize {
        cols: r.u32()?,
        rows: r.u32()?,
        width_px: r.u32()?,
        height_px: r.u32()?,
    })
}

fn parse_modes(encoded: &[u8]) -> Vec<(u8, u32)> {
    let mut r = Reader::new(encoded);
    let mut modes = Vec::new();
    while let Ok(opcode) = r.u8() {
        // 0 ends the list and opcodes from 160 have an unknown format.
        if opcode == 0 || opcode >= 160 || modes.len() >= 128 {
            break;
        }
        let Ok(value) = r.u32() else { break };
        modes.push((opcode, value));
    }
    modes
}

impl Server {
    fn check_open(&self) -> Result<(), Error> {
        if self.is_closed() {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }

    fn channel(&mut self, id: ChannelId) -> Result<&mut Channel, Error> {
        self.check_open()?;
        self.connection
            .channels
            .get_mut(&id.0)
            .ok_or(Error::UnknownChannel)
    }

    fn forwarding_allowed(&self) -> bool {
        self.config.forwarding && !self.auth.restrictions().no_port_forwarding
    }

    /// Number of channels that exist.
    pub fn channel_count(&self) -> usize {
        self.connection.channels.len()
    }

    /// How many bytes [`Server::send_data`] would accept right now. It is 0
    /// during a key exchange, when the client's window is full and while the
    /// output has not been taken, so check again after each input and write.
    pub fn send_space(&self, channel: ChannelId) -> usize {
        match self.connection.channels.get(&channel.0) {
            // A client that takes no bytes per message can be sent nothing.
            Some(c)
                if c.can_send()
                    && c.peer_max_data > 0
                    && !self.is_closed()
                    && !self.kex_sending() =>
            {
                (c.peer_window as usize).min(OUTPUT_LIMIT.saturating_sub(self.output.len()))
            }
            _ => 0,
        }
    }

    /// Sends data on a channel (the program's standard output). Returns how many
    /// bytes were taken, which may be 0. Offer the rest again later, and only
    /// send the end of file after everything has been taken.
    ///
    /// Answer the [`Event::Start`] of a session before sending its output.
    pub fn send_data(&mut self, channel: ChannelId, data: &[u8]) -> Result<usize, Error> {
        self.send_bytes(channel, data, false)
    }

    /// Like [`Server::send_data`] for standard error. Only sessions have it.
    pub fn send_stderr(&mut self, channel: ChannelId, data: &[u8]) -> Result<usize, Error> {
        self.send_bytes(channel, data, true)
    }

    fn send_bytes(&mut self, id: ChannelId, data: &[u8], stderr: bool) -> Result<usize, Error> {
        let channel = self.channel(id)?;
        if !channel.can_send() || (stderr && !channel.session) {
            return Err(Error::ChannelState);
        }
        let (peer, max_data) = (channel.peer, channel.peer_max_data.min(MAX_DATA));
        let mut sent = 0;
        while sent < data.len() {
            let chunk = (data.len() - sent)
                .min(self.send_space(id))
                .min(max_data as usize);
            if chunk == 0 {
                break;
            }
            let kind = if stderr {
                msg::CHANNEL_EXTENDED_DATA
            } else {
                msg::CHANNEL_DATA
            };
            let mut out = Vec::with_capacity(chunk + 13);
            out.put_u8(kind);
            out.put_u32(peer);
            if stderr {
                out.put_u32(1);
            }
            out.put_string(&data[sent..sent + chunk]);
            self.send(out);
            if let Some(channel) = self.connection.channels.get_mut(&id.0) {
                // `chunk` is at most `peer_window`.
                channel.peer_window -= chunk as u32;
            }
            sent += chunk;
        }
        self.maybe_rekey();
        Ok(sent)
    }

    /// Tells the server that `bytes` of received data have been dealt with, so
    /// that the client may send as much again.
    pub fn consumed(&mut self, channel: ChannelId, bytes: usize) -> Result<(), Error> {
        let window = self.config.window;
        let c = self.channel(channel)?;
        let bytes = u32::try_from(bytes).unwrap_or(u32::MAX).min(c.unconsumed);
        c.unconsumed -= bytes;
        c.to_adjust += bytes;
        // Few large adjustments instead of one per message.
        if c.to_adjust >= window / 2 && !c.close_sent && !c.eof_received {
            let grant = core::mem::take(&mut c.to_adjust);
            c.window += grant;
            let mut out = channel_message(msg::CHANNEL_WINDOW_ADJUST, c.peer);
            out.put_u32(grant);
            self.send(out);
        }
        Ok(())
    }

    /// No more data will be sent on this channel.
    pub fn send_eof(&mut self, channel: ChannelId) -> Result<(), Error> {
        let c = self.channel(channel)?;
        if !c.can_send() {
            return Err(Error::ChannelState);
        }
        c.eof_sent = true;
        let out = channel_message(msg::CHANNEL_EOF, c.peer);
        self.send(out);
        Ok(())
    }

    /// Closes a channel. [`Event::Closed`] follows when the client has closed
    /// its end. For a session send the exit status and end of file first.
    ///
    /// For a [`Event::DirectTcpip`] that was not answered this is the same as
    /// [`Server::reject_channel`] and no event follows.
    pub fn close_channel(&mut self, channel: ChannelId) -> Result<(), Error> {
        let c = self.channel(channel)?;
        if c.close_sent {
            return Ok(());
        }
        match c.phase {
            Phase::Offered => return self.reject_channel(channel),
            // The close goes out when the client confirms the channel.
            Phase::Opening => c.close_sent = true,
            Phase::Open => {
                c.close_sent = true;
                let out = channel_message(msg::CHANNEL_CLOSE, c.peer);
                self.send(out);
            }
        }
        Ok(())
    }

    fn exit_message(&mut self, id: ChannelId, name: &str) -> Result<Vec<u8>, Error> {
        let c = self.channel(id)?;
        if !c.session || c.phase != Phase::Open || c.close_sent {
            return Err(Error::ChannelState);
        }
        let mut out = channel_message(msg::CHANNEL_REQUEST, c.peer);
        out.put_string(name);
        out.put_bool(false);
        Ok(out)
    }

    /// Reports the exit code of a session's program.
    pub fn exit_status(&mut self, channel: ChannelId, status: u32) -> Result<(), Error> {
        let mut out = self.exit_message(channel, "exit-status")?;
        out.put_u32(status);
        self.send(out);
        Ok(())
    }

    /// Reports that a session's program died from a signal. `signal` is a name
    /// without `SIG` from RFC 4254 section 6.10, such as `KILL` or `SEGV`.
    pub fn exit_signal(
        &mut self,
        channel: ChannelId,
        signal: &str,
        core_dumped: bool,
        message: &str,
    ) -> Result<(), Error> {
        let mut out = self.exit_message(channel, "exit-signal")?;
        out.put_string(signal);
        out.put_bool(core_dumped);
        out.put_string(message);
        out.put_string("");
        self.send(out);
        Ok(())
    }

    /// Answers the oldest unanswered [`Event::PtyRequest`] or [`Event::Start`]
    /// of the channel with yes.
    pub fn accept_request(&mut self, channel: ChannelId) -> Result<(), Error> {
        self.answer_request(channel, true)
    }

    /// Answers the oldest unanswered [`Event::PtyRequest`] or [`Event::Start`]
    /// of the channel with no.
    pub fn refuse_request(&mut self, channel: ChannelId) -> Result<(), Error> {
        self.answer_request(channel, false)
    }

    fn answer_request(&mut self, id: ChannelId, ok: bool) -> Result<(), Error> {
        let c = self.channel(id)?;
        let reply = c
            .replies
            .iter_mut()
            .find(|reply| reply.answer.is_none())
            .ok_or(Error::NothingPending)?;
        reply.answer = Some(ok);
        let asked = reply.asked;
        if !ok {
            // The client may try something else.
            match asked {
                Asked::Pty => c.pty = false,
                Asked::Start => c.started = false,
                Asked::Other => {}
            }
        }
        self.flush_replies(id.0);
        Ok(())
    }

    fn flush_replies(&mut self, id: u32) {
        loop {
            let Some(c) = self.connection.channels.get_mut(&id) else {
                return;
            };
            let Some(&Reply {
                wanted,
                answer: Some(ok),
                ..
            }) = c.replies.front()
            else {
                return;
            };
            c.replies.pop_front();
            if wanted && !c.close_sent {
                let kind = if ok {
                    msg::CHANNEL_SUCCESS
                } else {
                    msg::CHANNEL_FAILURE
                };
                let out = channel_message(kind, c.peer);
                self.send(out);
            }
        }
    }

    /// Accepts the channel of an [`Event::DirectTcpip`] after the connection has
    /// been made.
    pub fn accept_channel(&mut self, channel: ChannelId) -> Result<(), Error> {
        let window = self.config.window;
        let c = self.channel(channel)?;
        if c.phase != Phase::Offered {
            return Err(Error::NothingPending);
        }
        c.phase = Phase::Open;
        let mut out = channel_message(msg::CHANNEL_OPEN_CONFIRMATION, c.peer);
        out.put_u32(channel.0);
        out.put_u32(window);
        out.put_u32(MAX_DATA);
        self.send(out);
        Ok(())
    }

    /// Refuses the channel of an [`Event::DirectTcpip`], for example when the
    /// connection could not be made.
    pub fn reject_channel(&mut self, channel: ChannelId) -> Result<(), Error> {
        let c = self.channel(channel)?;
        if c.phase != Phase::Offered {
            return Err(Error::NothingPending);
        }
        let peer = c.peer;
        self.connection.channels.remove(&channel.0);
        self.send_open_failure(peer, msg::OPEN_CONNECT_FAILED, "Connection failed");
        Ok(())
    }

    /// Accepts the oldest unanswered [`Event::ForwardRequest`]. `port` is the
    /// port that is really being listened on.
    pub fn accept_forward(&mut self, port: u16) -> Result<(), Error> {
        self.answer_forward(Some(port))
    }

    /// Refuses the oldest unanswered [`Event::ForwardRequest`].
    pub fn refuse_forward(&mut self) -> Result<(), Error> {
        self.answer_forward(None)
    }

    fn answer_forward(&mut self, bound: Option<u16>) -> Result<(), Error> {
        self.check_open()?;
        let global = self
            .connection
            .globals
            .iter_mut()
            .find(|g| matches!(g.answer, Answer::Waiting { .. }))
            .ok_or(Error::NothingPending)?;
        let previous = core::mem::replace(&mut global.answer, Answer::Failure);
        if let (Answer::Waiting { address, port }, Some(bound)) = (previous, bound) {
            // The port is only reported when the client left the choice to us.
            global.answer = Answer::Success((port == 0).then_some(u32::from(bound)));
            self.connection.forwards.push((address, bound));
        }
        self.flush_globals();
        Ok(())
    }

    fn flush_globals(&mut self) {
        while let Some(global) = self.connection.globals.front() {
            let out = match global.answer {
                Answer::Waiting { .. } => return,
                Answer::Success(port) => {
                    let mut out = alloc::vec![msg::REQUEST_SUCCESS];
                    if let Some(port) = port {
                        out.put_u32(port);
                    }
                    out
                }
                Answer::Failure => alloc::vec![msg::REQUEST_FAILURE],
            };
            let wanted = global.wanted;
            self.connection.globals.pop_front();
            if wanted {
                self.send(out);
            }
        }
    }

    /// Opens a `forwarded-tcpip` channel for a connection that arrived on a
    /// forwarded port. `address` and `port` are those of the forward, `port`
    /// being the bound one. Wait for [`Event::ChannelOpened`] before sending.
    pub fn open_forwarded(
        &mut self,
        address: &str,
        port: u16,
        originator: &str,
        originator_port: u16,
    ) -> Result<ChannelId, Error> {
        self.check_open()?;
        let known = self
            .connection
            .forwards
            .iter()
            .any(|(a, p)| a == address && *p == port);
        if !known || !self.forwarding_allowed() {
            return Err(Error::Forbidden);
        }
        if self.connection.channels.len() >= self.config.max_channels {
            return Err(Error::TooManyChannels);
        }
        let channel = Channel::new(false, Phase::Opening, self.config.window);
        let id = self.add_channel(channel)?;
        let mut out = alloc::vec![msg::CHANNEL_OPEN];
        out.put_string("forwarded-tcpip");
        out.put_u32(id.0);
        out.put_u32(self.config.window);
        out.put_u32(MAX_DATA);
        out.put_string(address);
        out.put_u32(u32::from(port));
        out.put_string(originator);
        out.put_u32(u32::from(originator_port));
        self.send(out);
        Ok(id)
    }

    /// Asks the client for a sign of life. Any reply counts, watch
    /// [`Server::unanswered_keepalives`].
    pub fn send_keepalive(&mut self) {
        if self.is_closed() || !self.is_authenticated() {
            return;
        }
        let mut out = alloc::vec![msg::GLOBAL_REQUEST];
        out.put_string("keepalive@openssh.com");
        out.put_bool(true);
        self.send(out);
        self.connection.keepalives = self.connection.keepalives.saturating_add(1);
    }

    /// Keepalives that the client has not answered yet. A client that leaves
    /// several unanswered is gone.
    pub fn unanswered_keepalives(&self) -> u32 {
        self.connection.keepalives
    }

    fn add_channel(&mut self, channel: Channel) -> Result<ChannelId, Error> {
        let id = self.connection.next_id;
        // Ids are not reused, so a late call cannot hit a different channel.
        self.connection.next_id = id.checked_add(1).ok_or(Error::TooManyChannels)?;
        self.connection.channels.insert(id, channel);
        Ok(ChannelId(id))
    }

    fn send_open_failure(&mut self, peer: u32, reason: u32, text: &str) {
        let mut out = channel_message(msg::CHANNEL_OPEN_FAILURE, peer);
        out.put_u32(reason);
        out.put_string(text);
        out.put_string("");
        self.send(out);
    }

    /// Handles messages 80 to 127 after login. False for unknown numbers.
    pub(crate) fn on_connection_message(
        &mut self,
        kind: u8,
        mut r: Reader<'_>,
    ) -> Result<bool, Error> {
        match kind {
            msg::GLOBAL_REQUEST => self.on_global_request(r)?,
            msg::REQUEST_SUCCESS | msg::REQUEST_FAILURE => {
                self.connection.keepalives = self.connection.keepalives.saturating_sub(1);
            }
            msg::CHANNEL_OPEN => self.on_channel_open(r)?,
            msg::CHANNEL_OPEN_CONFIRMATION..=msg::CHANNEL_FAILURE => {
                let id = r.u32()?;
                if !self.connection.channels.contains_key(&id) {
                    return Err(Error::Protocol("message for unknown channel"));
                }
                self.on_channel_message(kind, id, r)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn on_channel_message(&mut self, kind: u8, id: u32, mut r: Reader<'_>) -> Result<(), Error> {
        let Some(c) = self.connection.channels.get_mut(&id) else {
            return Ok(());
        };
        let channel = ChannelId(id);
        let opening = matches!(
            kind,
            msg::CHANNEL_OPEN_CONFIRMATION | msg::CHANNEL_OPEN_FAILURE
        );
        let expected = if opening { Phase::Opening } else { Phase::Open };
        if c.phase != expected {
            return Err(Error::Protocol("channel message in the wrong state"));
        }
        match kind {
            msg::CHANNEL_OPEN_CONFIRMATION => {
                c.peer = r.u32()?;
                c.peer_window = r.u32()?;
                c.peer_max_data = r.u32()?;
                c.phase = Phase::Open;
                if c.close_sent {
                    let out = channel_message(msg::CHANNEL_CLOSE, c.peer);
                    self.send(out);
                } else {
                    self.events.push_back(Event::ChannelOpened { channel });
                }
            }
            msg::CHANNEL_OPEN_FAILURE => {
                let reason = r.u32()?;
                let message = String::from_utf8_lossy(r.string()?)
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(256)
                    .collect();
                self.connection.channels.remove(&id);
                self.events.push_back(Event::ChannelOpenFailed {
                    channel,
                    reason,
                    message,
                });
            }
            msg::CHANNEL_WINDOW_ADJUST => {
                let more = r.u32()?;
                c.peer_window = c.peer_window.saturating_add(more);
                if c.can_send() {
                    self.events.push_back(Event::WindowAdjusted { channel });
                }
            }
            msg::CHANNEL_DATA | msg::CHANNEL_EXTENDED_DATA => {
                let extended = kind == msg::CHANNEL_EXTENDED_DATA;
                if extended {
                    r.u32()?;
                }
                let data = r.string()?;
                r.end()?;
                let len = u32::try_from(data.len()).map_err(|_| Error::Malformed)?;
                if c.eof_received || len > c.window || len > MAX_DATA {
                    return Err(Error::Protocol("data beyond the channel window"));
                }
                c.window -= len;
                c.unconsumed += len;
                if extended {
                    // A server has no use for the client's standard error.
                    self.consumed(channel, data.len())?;
                } else if !c.close_sent && !data.is_empty() {
                    self.events.push_back(Event::Data {
                        channel,
                        data: data.to_vec(),
                    });
                }
            }
            msg::CHANNEL_EOF => {
                if !c.eof_received {
                    c.eof_received = true;
                    if !c.close_sent {
                        self.events.push_back(Event::Eof { channel });
                    }
                }
            }
            msg::CHANNEL_CLOSE => {
                let reply = (!c.close_sent).then(|| channel_message(msg::CHANNEL_CLOSE, c.peer));
                self.connection.channels.remove(&id);
                if let Some(out) = reply {
                    self.send(out);
                }
                self.events.push_back(Event::Closed { channel });
            }
            msg::CHANNEL_REQUEST => self.on_channel_request(id, r)?,
            // Replies to requests of ours, none of which asks for one.
            _ => {}
        }
        Ok(())
    }

    fn on_channel_open(&mut self, mut r: Reader<'_>) -> Result<(), Error> {
        let kind = r.string()?;
        let peer = r.u32()?;
        let mut channel = Channel::new(kind == b"session", Phase::Offered, self.config.window);
        channel.peer = peer;
        channel.peer_window = r.u32()?;
        channel.peer_max_data = r.u32()?;

        let full = self.connection.channels.len() >= self.config.max_channels;
        match kind {
            b"session" => {
                if self.connection.no_more_sessions {
                    self.send_open_failure(
                        peer,
                        msg::OPEN_ADMINISTRATIVELY_PROHIBITED,
                        "No more sessions",
                    );
                } else if full {
                    self.send_open_failure(peer, msg::OPEN_RESOURCE_SHORTAGE, "Too many channels");
                } else {
                    let id = self.add_channel(channel)?;
                    self.accept_channel(id)?;
                    self.events.push_back(Event::SessionOpened { channel: id });
                }
            }
            b"direct-tcpip" => {
                let host = r.utf8()?;
                let port = r.u32()?;
                let originator = r.utf8()?;
                let originator_port = r.u32()?;
                if !self.forwarding_allowed() {
                    self.send_open_failure(
                        peer,
                        msg::OPEN_ADMINISTRATIVELY_PROHIBITED,
                        "Forwarding is not allowed",
                    );
                } else if full {
                    self.send_open_failure(peer, msg::OPEN_RESOURCE_SHORTAGE, "Too many channels");
                } else if host.is_empty() || !plain_name(host) || !plain_name(originator) {
                    self.send_open_failure(peer, msg::OPEN_CONNECT_FAILED, "Bad address");
                } else if let Ok(port) = u16::try_from(port) {
                    let id = self.add_channel(channel)?;
                    self.events.push_back(Event::DirectTcpip {
                        channel: id,
                        host: host.into(),
                        port,
                        originator: originator.into(),
                        originator_port,
                    });
                } else {
                    self.send_open_failure(peer, msg::OPEN_CONNECT_FAILED, "Bad port");
                }
            }
            _ => {
                self.send_open_failure(peer, msg::OPEN_UNKNOWN_CHANNEL_TYPE, "Unknown channel type")
            }
        }
        Ok(())
    }

    fn on_channel_request(&mut self, id: u32, mut r: Reader<'_>) -> Result<(), Error> {
        let kind = r.string()?;
        let wanted = r.boolean()?;
        let restrictions = self.auth.restrictions();
        let forced = restrictions.command.clone();
        let no_pty = restrictions.no_pty;
        let Some(c) = self.connection.channels.get_mut(&id) else {
            return Ok(());
        };
        if c.close_sent {
            return Ok(());
        }
        if c.replies.len() >= MAX_PENDING_REPLIES {
            return Err(Error::Protocol("too many channel requests"));
        }
        let channel = ChannelId(id);
        let mut answer = Some(false);
        let mut asked = Asked::Other;
        match kind {
            b"pty-req" => {
                let term = r.utf8()?;
                let size = size_from(&mut r)?;
                let modes = parse_modes(r.string()?);
                if c.session
                    && !c.started
                    && !c.pty
                    && !no_pty
                    && term.len() <= MAX_TERM_NAME
                    && !term.contains(char::is_control)
                {
                    c.pty = true;
                    (answer, asked) = (None, Asked::Pty);
                    self.events.push_back(Event::PtyRequest {
                        channel,
                        pty: PtyRequest {
                            term: term.into(),
                            size,
                            modes,
                        },
                    });
                }
            }
            b"env" => {
                let name = r.utf8()?;
                let value = r.string()?;
                if c.session
                    && !c.started
                    && c.env_count < MAX_ENV_VARS
                    && !name.is_empty()
                    && name.len() <= MAX_ENV_NAME
                    && !name.contains(|c: char| c == '=' || c.is_control())
                    && value.len() <= MAX_ENV_VALUE
                    && !value.contains(&0)
                {
                    c.env_count += 1;
                    answer = Some(true);
                    self.events.push_back(Event::Env {
                        channel,
                        name: name.into(),
                        value: value.to_vec(),
                    });
                }
            }
            b"shell" | b"exec" | b"subsystem" => {
                let mut program = match kind {
                    b"exec" => Program::Exec(r.string()?.to_vec()),
                    b"subsystem" => Program::Subsystem(r.utf8()?.into()),
                    _ => Program::Shell,
                };
                let usable = match &program {
                    Program::Subsystem(name) => {
                        !name.is_empty()
                            && name.len() <= MAX_SUBSYSTEM_NAME
                            && !name.contains(char::is_control)
                    }
                    _ => true,
                };
                if c.session && !c.started && usable {
                    let mut original_command = None;
                    if let Some(forced) = forced {
                        original_command = match program {
                            Program::Shell => None,
                            Program::Exec(command) => Some(command),
                            Program::Subsystem(name) => Some(name.into_bytes()),
                        };
                        program = Program::Exec(forced.into_bytes());
                    }
                    c.started = true;
                    (answer, asked) = (None, Asked::Start);
                    self.events.push_back(Event::Start {
                        channel,
                        program,
                        original_command,
                    });
                }
            }
            b"window-change" => {
                let size = size_from(&mut r)?;
                if c.session && c.pty {
                    answer = Some(true);
                    self.events.push_back(Event::WindowChange { channel, size });
                }
            }
            b"signal" => {
                let name = r.utf8()?;
                if c.session
                    && c.started
                    && !name.is_empty()
                    && name.len() <= MAX_SIGNAL_NAME
                    && name.bytes().all(|b| b.is_ascii_graphic())
                {
                    answer = Some(true);
                    self.events.push_back(Event::Signal {
                        channel,
                        name: name.into(),
                    });
                }
            }
            _ => {}
        }
        // Only what still has to be sent or answered is kept. Window changes and
        // environment variables would otherwise fill the queue while an earlier
        // request waits for the application.
        if wanted || answer.is_none() {
            c.replies.push_back(Reply {
                wanted,
                answer,
                asked,
            });
            self.flush_replies(id);
        }
        Ok(())
    }

    fn on_global_request(&mut self, mut r: Reader<'_>) -> Result<(), Error> {
        let name = r.string()?;
        let wanted = r.boolean()?;
        if self.connection.globals.len() >= MAX_PENDING_REPLIES {
            return Err(Error::Protocol("too many global requests"));
        }
        let answer = match name {
            b"tcpip-forward" => {
                let address = r.utf8()?;
                let port = u16::try_from(r.u32()?);
                let waiting = self
                    .connection
                    .globals
                    .iter()
                    .filter(|g| matches!(g.answer, Answer::Waiting { .. }))
                    .count();
                match port {
                    Ok(port)
                        if self.forwarding_allowed()
                            && plain_name(address)
                            && self.connection.forwards.len() + waiting < MAX_FORWARDS =>
                    {
                        self.events.push_back(Event::ForwardRequest {
                            address: address.into(),
                            port,
                        });
                        Answer::Waiting {
                            address: address.into(),
                            port,
                        }
                    }
                    _ => Answer::Failure,
                }
            }
            b"cancel-tcpip-forward" => {
                let address = r.utf8()?;
                let port = r.u32()?;
                let found = self
                    .connection
                    .forwards
                    .iter()
                    .position(|(a, p)| a == address && u32::from(*p) == port);
                match found {
                    Some(at) => {
                        let (address, port) = self.connection.forwards.remove(at);
                        self.events
                            .push_back(Event::CancelForward { address, port });
                        Answer::Success(None)
                    }
                    None => Answer::Failure,
                }
            }
            b"no-more-sessions@openssh.com" => {
                self.connection.no_more_sessions = true;
                Answer::Success(None)
            }
            // Includes keepalive@openssh.com, for which a failure is the
            // expected sign of life.
            _ => Answer::Failure,
        };
        if wanted || matches!(answer, Answer::Waiting { .. }) {
            self.connection.globals.push_back(Global { wanted, answer });
            self.flush_globals();
        }
        Ok(())
    }
}
