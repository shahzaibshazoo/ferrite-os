//! What the server tells the application.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use zeroize::Zeroizing;

use crate::key::PublicKey;

/// Identifies a channel of one connection. Ids are never used twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChannelId(pub(crate) u32);

impl fmt::Display for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A password as the client sent it. The bytes are wiped when the value is
/// dropped and do not show up in debug output.
pub struct Secret(pub(crate) Zeroizing<Vec<u8>>);

impl Secret {
    /// The password bytes, normally UTF-8. Do not log or keep them.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// How the client wants to prove who it is.
#[derive(Debug)]
pub enum AuthMethod {
    /// No proof at all. Only reported when [`crate::Config::none_auth`] is set.
    None,
    /// The application checks the password. It should spend the same time for
    /// unknown users as for known ones and delay its answer after a failure.
    Password(Secret),
    /// The application decides whether this key may log in as the user.
    PublicKey {
        /// The offered key.
        key: PublicKey,
        /// True when the client has proved that it holds the private key and
        /// accepting logs it in. False is only a question: accepting tells the
        /// client to go on and sign.
        signed: bool,
    },
}

/// A login attempt. Answer with [`crate::Server::accept_auth`],
/// [`crate::Server::accept_auth_restricted`] or [`crate::Server::reject_auth`].
/// The server does not process any further input until then.
#[derive(Debug)]
pub struct AuthRequest {
    /// The requested account. The same for every attempt of a connection.
    pub user: String,
    /// What is offered.
    pub method: AuthMethod,
}

/// Size of the client's terminal window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowSize {
    /// Width in characters.
    pub cols: u32,
    /// Height in characters.
    pub rows: u32,
    /// Width in pixels, 0 when unknown.
    pub width_px: u32,
    /// Height in pixels, 0 when unknown.
    pub height_px: u32,
}

/// The terminal a client asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtyRequest {
    /// Value for `TERM`.
    pub term: String,
    /// Initial size. The numbers come from the client, check them before use.
    pub size: WindowSize,
    /// Terminal modes of RFC 4254 section 8 as opcode and value.
    pub modes: Vec<(u8, u32)>,
}

/// What to run on a session channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    /// The user's login shell.
    Shell,
    /// A command line for the user's shell. Any bytes are possible.
    Exec(Vec<u8>),
    /// A named service such as `sftp`.
    Subsystem(String),
}

/// Something that happened on the connection.
///
/// Take events with [`crate::Server::poll_event`] until it returns `None`.
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// A login attempt that needs an answer.
    Auth(AuthRequest),
    /// The client opened a session channel. It has been accepted.
    SessionOpened {
        /// The new channel.
        channel: ChannelId,
    },
    /// The client wants a TCP connection opened (`ssh -L`). Answer with
    /// [`crate::Server::accept_channel`] or [`crate::Server::reject_channel`].
    /// Other traffic goes on while the connection is being made.
    DirectTcpip {
        /// The channel that will carry the connection.
        channel: ChannelId,
        /// Host to connect to, as the client wrote it.
        host: String,
        /// Port to connect to, below 65536.
        port: u16,
        /// Address the client reports for the other end.
        originator: String,
        /// Port the client reports for the other end.
        originator_port: u32,
    },
    /// The client accepted a channel from [`crate::Server::open_forwarded`].
    ChannelOpened {
        /// The channel that can now carry data.
        channel: ChannelId,
    },
    /// The client refused a channel from [`crate::Server::open_forwarded`]. The
    /// channel is gone.
    ChannelOpenFailed {
        /// The refused channel.
        channel: ChannelId,
        /// Reason code of RFC 4254 section 5.1.
        reason: u32,
        /// Text from the client.
        message: String,
    },
    /// The client asks for a terminal. Answer with
    /// [`crate::Server::accept_request`] or [`crate::Server::refuse_request`].
    PtyRequest {
        /// The session.
        channel: ChannelId,
        /// The wanted terminal.
        pty: PtyRequest,
    },
    /// The client suggests an environment variable for the program that it will
    /// start. Only apply names from an allow list.
    Env {
        /// The session.
        channel: ChannelId,
        /// Variable name, without `=` or NUL.
        name: String,
        /// Value.
        value: Vec<u8>,
    },
    /// Start a program on a session. Answer with
    /// [`crate::Server::accept_request`] or [`crate::Server::refuse_request`].
    Start {
        /// The session.
        channel: ChannelId,
        /// What to run. A forced command of the login has already replaced what
        /// the client asked for.
        program: Program,
        /// What the client asked for when a forced command replaced it, for
        /// `SSH_ORIGINAL_COMMAND`.
        original_command: Option<Vec<u8>>,
    },
    /// The client's window changed.
    WindowChange {
        /// The session.
        channel: ChannelId,
        /// New size.
        size: WindowSize,
    },
    /// The client asks to signal the program.
    Signal {
        /// The session.
        channel: ChannelId,
        /// Signal name without `SIG`, for example `INT`.
        name: String,
    },
    /// Bytes from the client. After handling them call
    /// [`crate::Server::consumed`], or the client stops sending.
    Data {
        /// The channel.
        channel: ChannelId,
        /// The bytes, never empty.
        data: Vec<u8>,
    },
    /// The client can take more data on this channel.
    WindowAdjusted {
        /// The channel.
        channel: ChannelId,
    },
    /// The client will send no more data. The other direction stays open.
    Eof {
        /// The channel.
        channel: ChannelId,
    },
    /// The channel is gone. Forget its id.
    Closed {
        /// The channel.
        channel: ChannelId,
    },
    /// The client wants connections forwarded to it (`ssh -R`). Listen, then
    /// answer with [`crate::Server::accept_forward`] or
    /// [`crate::Server::refuse_forward`].
    ForwardRequest {
        /// Address to listen on. `""`, `"localhost"` and `"127.0.0.1"` are common,
        /// whether to honour a public address is the application's decision.
        address: String,
        /// Port to listen on, 0 lets the application choose.
        port: u16,
    },
    /// Stop listening for an earlier forward.
    CancelForward {
        /// Address of the forward.
        address: String,
        /// Port of the forward.
        port: u16,
    },
    /// The connection is over, all channels are gone. Send what is left in the
    /// output and close the socket. Not reported when the application itself
    /// called [`crate::Server::disconnect`].
    Disconnected {
        /// Reason code of RFC 4253 section 11.1.
        reason: u32,
        /// Text for the log. It may come from the client.
        message: String,
    },
}
