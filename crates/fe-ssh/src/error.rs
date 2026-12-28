//! Errors of a connection.

use core::fmt;

/// Why a call failed.
///
/// The first group ends the connection: a `DISCONNECT` message has been queued
/// and [`crate::Server::is_closed`] is true. The second group only says that
/// the call did not fit the current state, the connection goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A message was cut short or had a field that cannot be right.
    Malformed,
    /// The peer sent something that the protocol does not allow here.
    Protocol(&'static str),
    /// The peer does not speak SSH 2.
    Version,
    /// Client and server have no algorithm of this kind in common.
    NoCommonAlgorithm(&'static str),
    /// A packet failed its authentication tag.
    Integrity,
    /// The key exchange values were not valid.
    KeyExchange,
    /// A packet was longer than allowed or had a bad length.
    PacketSize,
    /// Too many authentication attempts.
    AuthLimit,
    /// The peer asked for a service that does not exist.
    Service,
    /// Too much data was waiting to be processed or sent.
    Overflow,

    /// The connection is already closed.
    Closed,
    /// There is no channel with this id, or it has been closed.
    UnknownChannel,
    /// The channel cannot do this any more, for example send after end of file.
    ChannelState,
    /// Nothing is waiting for this answer.
    NothingPending,
    /// The limit of open channels is reached.
    TooManyChannels,
    /// The configuration or the restrictions of the login do not allow this.
    Forbidden,
}

impl Error {
    /// Reason code for `SSH_MSG_DISCONNECT`.
    pub(crate) fn reason(self) -> u32 {
        match self {
            Error::Version => 8,
            Error::NoCommonAlgorithm(_) | Error::KeyExchange => 3,
            Error::Integrity => 5,
            Error::Service => 7,
            Error::Closed => 11,
            _ => 2,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Malformed => f.write_str("Malformed message"),
            Error::Protocol(what) => write!(f, "Protocol error: {what}"),
            Error::Version => f.write_str("Unsupported protocol version"),
            Error::NoCommonAlgorithm(kind) => write!(f, "No common {kind} algorithm"),
            Error::Integrity => f.write_str("Packet integrity check failed"),
            Error::KeyExchange => f.write_str("Key exchange failed"),
            Error::PacketSize => f.write_str("Bad packet length"),
            Error::AuthLimit => f.write_str("Too many authentication failures"),
            Error::Service => f.write_str("Service not available"),
            Error::Overflow => f.write_str("Too much buffered data"),
            Error::Closed => f.write_str("Connection closed"),
            Error::UnknownChannel => f.write_str("No such channel"),
            Error::ChannelState => f.write_str("Channel is closing"),
            Error::NothingPending => f.write_str("Nothing is waiting for an answer"),
            Error::TooManyChannels => f.write_str("Too many channels"),
            Error::Forbidden => f.write_str("Not allowed"),
        }
    }
}

impl core::error::Error for Error {}
