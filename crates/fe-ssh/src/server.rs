//! The server object and the transport layer of RFC 4253.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use zeroize::Zeroize;

use crate::Error;
use crate::auth::Auth;
use crate::channel::Connection;
use crate::cipher::{Cipher, CipherAlg};
use crate::event::Event;
use crate::kex::{self, Negotiated};
use crate::key::{HostKey, USER_SIGNATURE_ALGORITHMS};
use crate::msg;
use crate::random::Random;
use crate::wire::{Put, Reader};

/// Limit for input that has not been processed yet.
const MAX_INPUT: usize = 4 * 1024 * 1024;
/// Limit for output that nobody has taken.
const MAX_OUTPUT: usize = 8 * 1024 * 1024;
/// Limit for messages held back during a key exchange.
const MAX_DEFERRED: usize = 1024 * 1024;
/// Longest version line, including the line end (RFC 4253 section 4.2).
const MAX_VERSION_LINE: usize = 255;
/// Key exchanges a client may start before it has logged in.
const MAX_EARLY_REKEYS: u32 = 2;
/// Rekey after this many packets, far before the sequence number wraps.
const REKEY_PACKETS: u64 = 1 << 30;

/// Settings of a server. Start from `Config::default()`.
#[derive(Clone, Debug)]
pub struct Config {
    /// Shown to clients after `SSH-2.0-`. Printable ASCII without spaces or `-`.
    pub software_version: String,
    /// Text shown to the client before it logs in.
    pub banner: Option<String>,
    /// Offer password logins.
    pub password_auth: bool,
    /// Offer public key logins.
    pub publickey_auth: bool,
    /// Report [`crate::AuthMethod::None`] so that the application can let a
    /// user in without any proof. Leave this off on a network.
    pub none_auth: bool,
    /// Allow `ssh -L` and `ssh -R`.
    pub forwarding: bool,
    /// Failed login attempts before the connection is closed, at least 1.
    pub max_auth_tries: u32,
    /// Channels that may be open at the same time.
    pub max_channels: usize,
    /// Bytes a client may send on a channel before the application has to
    /// consume them, between 32 KiB and 16 MiB.
    pub window: u32,
    /// Exchange new keys after this many bytes, at least 64 KiB.
    pub rekey_bytes: u64,
    /// Exchange new keys after this many seconds, 0 for never. Needs
    /// [`Server::tick`].
    pub rekey_seconds: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            software_version: "Ferrite".to_string(),
            banner: None,
            password_auth: true,
            publickey_auth: true,
            none_auth: false,
            forwarding: true,
            max_auth_tries: 6,
            max_channels: 32,
            window: 1024 * 1024,
            rekey_bytes: 1 << 30,
            rekey_seconds: 3600,
        }
    }
}

/// The algorithms in use, for logging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Algorithms {
    /// Key exchange method.
    pub key_exchange: &'static str,
    /// Cipher from the client to the server.
    pub cipher_in: &'static str,
    /// Cipher from the server to the client.
    pub cipher_out: &'static str,
    /// Strict key exchange is in force.
    pub strict: bool,
}

/// Where a key exchange stands.
enum KexState {
    Idle,
    /// Our `KEXINIT` is out, the client's has not arrived.
    Sent {
        ours: Vec<u8>,
    },
    AwaitInit {
        ours: Vec<u8>,
        theirs: Vec<u8>,
        algorithms: Negotiated,
        skip_guess: bool,
    },
    /// We have sent `NEWKEYS` and wait for the client's.
    AwaitNewKeys {
        cipher_in: Box<Cipher>,
    },
}

/// The server side of one SSH connection.
///
/// It does no input or output. Feed it the bytes from the socket with
/// [`Server::input`], handle what [`Server::poll_event`] reports and write what
/// [`Server::take_output`] returns. The crate documentation shows the loop.
pub struct Server {
    pub(crate) config: Config,
    pub(crate) rng: Box<dyn Random>,
    host_key: HostKey,

    input: Vec<u8>,
    input_start: usize,
    pub(crate) output: Vec<u8>,
    pub(crate) events: VecDeque<Event>,

    client_version: Option<String>,
    server_version: String,
    seq_in: u32,
    seq_out: u32,
    cipher_in: Cipher,
    cipher_out: Cipher,
    kex: KexState,
    /// The client has sent `KEXINIT` and not yet `NEWKEYS`.
    peer_in_kex: bool,
    pub(crate) session_id: Option<[u8; 32]>,
    /// The first key exchange is complete in both directions.
    initial_done: bool,
    strict: bool,
    ext_info: bool,
    algorithms: Option<Algorithms>,
    deferred: VecDeque<Vec<u8>>,
    deferred_bytes: usize,
    bytes_since_kex: u64,
    packets_since_kex: u64,
    now: Option<u64>,
    kex_time: Option<u64>,
    early_rekeys: u32,
    key_exchanges: u32,

    pub(crate) auth: Auth,
    pub(crate) connection: Connection,
    dead: Option<Error>,
}

impl Server {
    /// A server for a connection that was just accepted. The version line and
    /// the first message are ready in the output.
    pub fn new(mut config: Config, rng: impl Random + 'static, host_key: HostKey) -> Server {
        config.window = config.window.clamp(32 * 1024, 16 * 1024 * 1024);
        config.rekey_bytes = config.rekey_bytes.max(64 * 1024);
        config.max_auth_tries = config.max_auth_tries.max(1);
        let mut software: String = config
            .software_version
            .chars()
            .filter(|c| c.is_ascii_graphic() && *c != '-')
            .take(64)
            .collect();
        if software.is_empty() {
            software.push_str("Ferrite");
        }
        let server_version = format!("SSH-2.0-{software}");
        let mut server = Server {
            config,
            rng: Box::new(rng),
            host_key,
            input: Vec::new(),
            input_start: 0,
            output: Vec::new(),
            events: VecDeque::new(),
            client_version: None,
            server_version,
            seq_in: 0,
            seq_out: 0,
            cipher_in: Cipher::None,
            cipher_out: Cipher::None,
            kex: KexState::Idle,
            peer_in_kex: false,
            session_id: None,
            initial_done: false,
            strict: false,
            ext_info: false,
            algorithms: None,
            deferred: VecDeque::new(),
            deferred_bytes: 0,
            bytes_since_kex: 0,
            packets_since_kex: 0,
            now: None,
            kex_time: None,
            early_rekeys: 0,
            key_exchanges: 0,
            auth: Auth::default(),
            connection: Connection::default(),
            dead: None,
        };
        server
            .output
            .extend_from_slice(server.server_version.as_bytes());
        server.output.extend_from_slice(b"\r\n");
        let ours = server.send_kexinit();
        server.kex = KexState::Sent { ours };
        server
    }

    /// Takes bytes received from the client, in pieces of any size.
    ///
    /// Call [`Server::poll_event`] until it returns `None` after each call, and
    /// do not pass more than a few hundred kilobytes at once: input that cannot
    /// be processed because events are waiting is kept, up to 4 MiB.
    ///
    /// An error means the connection is over. The output then holds a last
    /// message that should still be sent.
    pub fn input(&mut self, data: &[u8]) -> Result<(), Error> {
        if let Some(error) = self.dead {
            return Err(error);
        }
        if self.input.len() - self.input_start + data.len() > MAX_INPUT {
            self.fail(Error::Overflow);
            return Err(Error::Overflow);
        }
        self.input.extend_from_slice(data);
        self.pump();
        match self.dead {
            Some(error) if error != Error::Closed => Err(error),
            _ => Ok(()),
        }
    }

    /// The next event, or `None` when more input is needed or an
    /// [`Event::Auth`] has not been answered.
    pub fn poll_event(&mut self) -> Option<Event> {
        if self.events.is_empty() {
            self.pump();
        }
        self.events.pop_front()
    }

    /// Everything that has to be written to the socket.
    ///
    /// Channel data is only accepted while the output is below 1 MiB, so write
    /// this completely before sending more.
    pub fn take_output(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.output)
    }

    /// The output without taking it, for partial writes together with
    /// [`Server::advance_output`].
    pub fn output(&self) -> &[u8] {
        &self.output
    }

    /// Drops the first `written` bytes of the output.
    pub fn advance_output(&mut self, written: usize) {
        self.output.drain(..written.min(self.output.len()));
    }

    /// Tells the server the time in seconds from any fixed start, so that it can
    /// renew the keys every [`Config::rekey_seconds`].
    pub fn tick(&mut self, now_seconds: u64) {
        self.now = Some(now_seconds);
        if !self.initial_done {
            return;
        }
        let since = *self.kex_time.get_or_insert(now_seconds);
        if self.auth.authenticated()
            && self.config.rekey_seconds != 0
            && now_seconds.saturating_sub(since) >= self.config.rekey_seconds
        {
            self.start_rekey();
        }
    }

    /// Exchanges new keys now. Does nothing while an exchange is running or
    /// before the first one is complete.
    pub fn start_rekey(&mut self) {
        if self.dead.is_none() && self.initial_done && matches!(self.kex, KexState::Idle) {
            let ours = self.send_kexinit();
            self.kex = KexState::Sent { ours };
        }
    }

    /// Ends the connection. The reason is sent to the client, send the output
    /// before closing the socket.
    pub fn disconnect(&mut self, message: &str) {
        if self.dead.is_none() {
            self.send_disconnect(msg::BY_APPLICATION, message);
            self.shut(Error::Closed);
        }
    }

    /// True once the connection is over, for whatever reason.
    pub fn is_closed(&self) -> bool {
        self.dead.is_some()
    }

    /// Why the connection is over. [`Error::Closed`] is a normal end.
    pub fn error(&self) -> Option<Error> {
        self.dead
    }

    /// True once a login has succeeded. An application should drop connections
    /// that do not get this far within a time limit of its choice.
    pub fn is_authenticated(&self) -> bool {
        self.auth.authenticated()
    }

    /// The logged in user.
    pub fn user(&self) -> Option<&str> {
        self.auth.user()
    }

    /// The client's version line, for example `SSH-2.0-OpenSSH_10.6`.
    pub fn client_version(&self) -> Option<&str> {
        self.client_version.as_deref()
    }

    /// The exchange hash of the first key exchange, which names the session.
    pub fn session_id(&self) -> Option<&[u8; 32]> {
        self.session_id.as_ref()
    }

    /// The negotiated algorithms once the first key exchange has started.
    pub fn algorithms(&self) -> Option<Algorithms> {
        self.algorithms
    }

    /// How many key exchanges have been completed.
    pub fn key_exchanges(&self) -> u32 {
        self.key_exchanges
    }

    /// True while a key exchange is running and channel data cannot be sent.
    pub(crate) fn kex_sending(&self) -> bool {
        matches!(self.kex, KexState::Sent { .. } | KexState::AwaitInit { .. })
    }

    /// Processes packets until there is an event to report, an answer to wait
    /// for or nothing left.
    pub(crate) fn pump(&mut self) {
        while self.events.is_empty() && self.dead.is_none() && !self.auth.waiting() {
            match self.step() {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => self.fail(error),
            }
        }
        // Consumed input is dropped only once it is at least half of the buffer,
        // so that many small packets do not move the rest over and over.
        if self.input_start >= self.input.len() - self.input_start {
            self.input.drain(..self.input_start);
            self.input_start = 0;
        }
    }

    /// Processes one packet. False when more input is needed.
    fn step(&mut self) -> Result<bool, Error> {
        if self.client_version.is_none() {
            return self.read_version();
        }
        let available = &self.input[self.input_start..];
        let Some(head) = available.first_chunk::<4>() else {
            return Ok(false);
        };
        let size = self.cipher_in.packet_size(self.seq_in, *head)?;
        let Some(packet) = available.get(..size) else {
            return Ok(false);
        };
        let payload = self.cipher_in.open(self.seq_in, packet)?;
        self.input_start += size;
        let seq = self.seq_in;
        self.seq_in = self.seq_in.wrapping_add(1);
        self.bytes_since_kex += size as u64;
        self.packets_since_kex += 1;
        self.dispatch(seq, &payload)?;
        self.check_limits()?;
        self.maybe_rekey();
        Ok(true)
    }

    fn read_version(&mut self) -> Result<bool, Error> {
        let data = &self.input[self.input_start..];
        let prefix = b"SSH-";
        let seen = data.len().min(prefix.len());
        if data[..seen] != prefix[..seen] {
            return Err(Error::Version);
        }
        let limit = data.len().min(MAX_VERSION_LINE);
        let Some(end) = data[..limit].iter().position(|&b| b == b'\n') else {
            return if data.len() >= MAX_VERSION_LINE {
                Err(Error::Version)
            } else {
                Ok(false)
            };
        };
        let line = &data[..end];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.starts_with(b"SSH-2.0-") || !line.iter().all(|&b| (b' '..=b'~').contains(&b)) {
            return Err(Error::Version);
        }
        self.client_version = Some(String::from_utf8_lossy(line).into_owned());
        self.input_start += end + 1;
        Ok(true)
    }

    fn dispatch(&mut self, seq: u32, payload: &[u8]) -> Result<(), Error> {
        let mut r = Reader::new(payload);
        let kind = r.u8()?;
        if kind == msg::DISCONNECT {
            let reason = r.u32()?;
            let message = String::from_utf8_lossy(r.string()?)
                .chars()
                .filter(|c| !c.is_control())
                .take(256)
                .collect();
            self.shut(Error::Closed);
            self.events
                .push_back(Event::Disconnected { reason, message });
            return Ok(());
        }
        let of_key_exchange = matches!(kind, msg::KEXINIT | msg::NEWKEYS | 30..=49);
        let generic = matches!(kind, msg::IGNORE | msg::UNIMPLEMENTED | msg::DEBUG);
        if (!self.initial_done || self.peer_in_kex) && !of_key_exchange && !generic {
            return Err(Error::Protocol("message not allowed during key exchange"));
        }
        // Strict key exchange: nothing may be injected into the first exchange.
        if self.strict && !self.initial_done && !of_key_exchange {
            return Err(Error::Protocol(
                "unexpected message during strict key exchange",
            ));
        }
        // The client guessed the method wrong, its first packet means nothing.
        if let KexState::AwaitInit { skip_guess, .. } = &mut self.kex
            && *skip_guess
            && matches!(kind, 30..=49)
        {
            *skip_guess = false;
            return Ok(());
        }
        match kind {
            msg::IGNORE | msg::UNIMPLEMENTED | msg::DEBUG | msg::EXT_INFO | msg::PONG => Ok(()),
            msg::KEXINIT => self.on_kexinit(seq, payload),
            msg::KEX_INIT => self.on_kex_init(r),
            msg::NEWKEYS => self.on_newkeys(r),
            31..=49 => Err(Error::Protocol("unexpected key exchange message")),
            msg::SERVICE_REQUEST => self.on_service_request(r),
            msg::PING => {
                let data = r.string()?;
                let mut pong = Vec::with_capacity(data.len() + 5);
                pong.put_u8(msg::PONG);
                pong.put_string(data);
                self.send(pong);
                Ok(())
            }
            msg::USERAUTH_REQUEST => self.on_userauth_request(r),
            msg::GLOBAL_REQUEST..=127 => {
                if !self.auth.authenticated() {
                    return Err(Error::Protocol("connection message before login"));
                }
                if !self.on_connection_message(kind, r)? {
                    self.send_unimplemented(seq);
                }
                Ok(())
            }
            _ => {
                self.send_unimplemented(seq);
                Ok(())
            }
        }
    }

    fn send_unimplemented(&mut self, seq: u32) {
        let mut out = Vec::with_capacity(5);
        out.put_u8(msg::UNIMPLEMENTED);
        out.put_u32(seq);
        self.send(out);
    }

    /// Sends a `KEXINIT` and returns its payload.
    fn send_kexinit(&mut self) -> Vec<u8> {
        let mut cookie = [0; 16];
        self.rng.fill(&mut cookie);
        let payload = kex::server_kexinit(cookie);
        self.emit(&payload);
        payload
    }

    fn on_kexinit(&mut self, seq: u32, payload: &[u8]) -> Result<(), Error> {
        let ours = match core::mem::replace(&mut self.kex, KexState::Idle) {
            KexState::Sent { ours } => ours,
            KexState::Idle => {
                if !self.auth.authenticated() {
                    self.early_rekeys += 1;
                    if self.early_rekeys > MAX_EARLY_REKEYS {
                        return Err(Error::Protocol("too many key exchanges before login"));
                    }
                }
                self.send_kexinit()
            }
            _ => return Err(Error::Protocol("KEXINIT during a key exchange")),
        };
        let algorithms = kex::negotiate(payload)?;
        if !self.initial_done {
            self.strict = algorithms.strict;
            self.ext_info = algorithms.ext_info;
            if self.strict && seq != 0 {
                return Err(Error::Protocol("strict key exchange needs KEXINIT first"));
            }
        }
        self.algorithms = Some(Algorithms {
            key_exchange: algorithms.kex.name(),
            cipher_in: algorithms.client_to_server.name(),
            cipher_out: algorithms.server_to_client.name(),
            strict: self.strict,
        });
        self.peer_in_kex = true;
        self.kex = KexState::AwaitInit {
            ours,
            theirs: payload.to_vec(),
            algorithms,
            skip_guess: algorithms.skip_guess,
        };
        Ok(())
    }

    fn on_kex_init(&mut self, mut r: Reader<'_>) -> Result<(), Error> {
        let (ours, theirs, algorithms) = match &mut self.kex {
            KexState::AwaitInit {
                ours,
                theirs,
                algorithms,
                ..
            } => (core::mem::take(ours), core::mem::take(theirs), *algorithms),
            _ => return Err(Error::Protocol("unexpected key exchange message")),
        };
        let client_value = r.string()?;
        r.end()?;
        // Messages that were dropped for lack of room must not go unnoticed
        // when the held back ones are sent below.
        self.check_limits()?;

        let exchange = kex::exchange(algorithms.kex, client_value, self.rng.as_mut())?;
        let host_blob = self.host_key.public().blob().to_vec();
        let client_version = self.client_version.as_deref().unwrap_or_default();
        let hash = kex::exchange_hash(
            [
                client_version.as_bytes(),
                self.server_version.as_bytes(),
                &theirs,
                &ours,
                &host_blob,
                client_value,
                &exchange.server_value,
            ],
            &exchange.secret,
        );
        let session_id = *self.session_id.get_or_insert(hash);

        let mut reply = Vec::new();
        reply.put_u8(msg::KEX_REPLY);
        reply.put_string(&host_blob);
        reply.put_string(&exchange.server_value);
        reply.put_string(self.host_key.sign(&hash));
        self.send(reply);
        self.emit(&[msg::NEWKEYS]);

        let keys = |alg: CipherAlg, iv: u8, key: u8, mac: u8| {
            let part = |letter, len| kex::derive(&exchange.secret, &hash, &session_id, letter, len);
            Cipher::new(
                alg,
                &part(key, alg.key_len()),
                &part(iv, alg.iv_len()),
                &part(mac, alg.mac_key_len()),
            )
        };
        self.cipher_out = keys(algorithms.server_to_client, b'B', b'D', b'F')?;
        let cipher_in = keys(algorithms.client_to_server, b'A', b'C', b'E')?;
        if self.strict {
            self.seq_out = 0;
        }
        self.kex = KexState::AwaitNewKeys {
            cipher_in: Box::new(cipher_in),
        };
        // Has to be the first message under the new keys (RFC 8308 section 2.4).
        if !self.initial_done && self.ext_info {
            self.send_ext_info();
        }
        while let Some(payload) = self.deferred.pop_front() {
            self.emit(&payload);
        }
        self.deferred_bytes = 0;
        Ok(())
    }

    fn on_newkeys(&mut self, r: Reader<'_>) -> Result<(), Error> {
        r.end()?;
        match core::mem::replace(&mut self.kex, KexState::Idle) {
            KexState::AwaitNewKeys { cipher_in } => self.cipher_in = *cipher_in,
            _ => return Err(Error::Protocol("unexpected NEWKEYS")),
        }
        if self.strict {
            self.seq_in = 0;
        }
        self.peer_in_kex = false;
        self.initial_done = true;
        self.key_exchanges = self.key_exchanges.saturating_add(1);
        self.bytes_since_kex = 0;
        self.packets_since_kex = 0;
        self.kex_time = self.now;
        Ok(())
    }

    fn send_ext_info(&mut self) {
        let mut out = Vec::new();
        out.put_u8(msg::EXT_INFO);
        out.put_u32(2);
        out.put_string("server-sig-algs");
        out.put_name_list(&USER_SIGNATURE_ALGORITHMS);
        out.put_string("ping@openssh.com");
        out.put_string("0");
        self.send(out);
    }

    fn on_service_request(&mut self, mut r: Reader<'_>) -> Result<(), Error> {
        let name = r.string()?;
        r.end()?;
        if name != b"ssh-userauth" || self.auth.authenticated() {
            return Err(Error::Service);
        }
        let first = self.auth.start_service();
        let mut accept = Vec::new();
        accept.put_u8(msg::SERVICE_ACCEPT);
        accept.put_string(name);
        self.send(accept);
        if let Some(banner) = self.config.banner.as_ref().filter(|_| first) {
            let mut out = Vec::new();
            out.put_u8(msg::USERAUTH_BANNER);
            out.put_string(banner);
            out.put_string("");
            self.send(out);
        }
        Ok(())
    }

    /// Queues a message, or holds it back while a key exchange forbids it.
    pub(crate) fn send(&mut self, payload: Vec<u8>) {
        if self.dead.is_some() {
            return;
        }
        let always = matches!(payload.first(), Some(1..=4 | 20 | 21 | 30..=49));
        if self.kex_sending() && !always {
            self.deferred_bytes += payload.len();
            // Past the limit the connection is about to fail, keep nothing more.
            if self.deferred_bytes <= MAX_DEFERRED {
                self.deferred.push_back(payload);
            }
        } else {
            self.emit(&payload);
        }
    }

    /// Protects a message with the current keys and appends it to the output.
    pub(crate) fn emit(&mut self, payload: &[u8]) {
        let before = self.output.len();
        let rng = &mut self.rng;
        self.cipher_out.seal(
            self.seq_out,
            payload,
            &mut |padding| rng.fill(padding),
            &mut self.output,
        );
        self.seq_out = self.seq_out.wrapping_add(1);
        self.bytes_since_kex += (self.output.len() - before) as u64;
        self.packets_since_kex += 1;
    }

    fn check_limits(&self) -> Result<(), Error> {
        if self.output.len() > MAX_OUTPUT || self.deferred_bytes > MAX_DEFERRED {
            Err(Error::Overflow)
        } else {
            Ok(())
        }
    }

    pub(crate) fn maybe_rekey(&mut self) {
        if self.auth.authenticated()
            && (self.bytes_since_kex >= self.config.rekey_bytes
                || self.packets_since_kex >= REKEY_PACKETS)
        {
            self.start_rekey();
        }
    }

    fn send_disconnect(&mut self, reason: u32, message: &str) {
        // A peer that never identified itself does not speak the protocol.
        if self.client_version.is_none() {
            return;
        }
        let mut out = Vec::new();
        out.put_u8(msg::DISCONNECT);
        out.put_u32(reason);
        out.put_string(message);
        out.put_string("");
        self.emit(&out);
    }

    /// Ends the connection because of an error.
    pub(crate) fn fail(&mut self, error: Error) {
        if self.dead.is_some() {
            return;
        }
        let message = error.to_string();
        self.send_disconnect(error.reason(), &message);
        self.shut(error);
        self.events.push_back(Event::Disconnected {
            reason: error.reason(),
            message,
        });
    }

    /// Drops all state of the connection. Only the output survives.
    fn shut(&mut self, error: Error) {
        self.dead = Some(error);
        // Buffered input holds only ciphertext and the version line.
        self.input.zeroize();
        self.input_start = 0;
        self.cipher_in = Cipher::None;
        self.cipher_out = Cipher::None;
        self.kex = KexState::Idle;
        self.deferred.clear();
        self.deferred_bytes = 0;
        self.auth.cancel();
        self.connection = Connection::default();
    }
}
