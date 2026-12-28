//! What can go wrong.

use core::fmt;

use fe_ulib::Errno;

/// Why an account operation failed. The `Display` text is meant for users.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The system refused a file operation.
    Io(Errno),
    /// The name does not match `[a-z][a-z0-9_-]{0,31}`.
    InvalidName,
    /// A full name or shell contains characters the files cannot hold.
    InvalidField(&'static str),
    /// A user or group with this name or number is already there.
    Exists,
    /// There is no such user.
    NoSuchUser,
    /// There is no such group.
    NoSuchGroup,
    /// The password has fewer than [`MIN_PASSWORD`](crate::MIN_PASSWORD) characters.
    PasswordTooShort,
    /// The password has more than [`MAX_PASSWORD`](crate::MAX_PASSWORD) bytes.
    PasswordTooLong,
    /// The password contains a line break or a zero byte.
    PasswordInvalid,
    /// The account or group belongs to the system and cannot be removed.
    Protected,
    /// The user still has programs running.
    InUse,
    /// Nobody would be left who can administer the machine.
    LastAdmin,
    /// The group is the primary group of a user.
    PrimaryGroup,
    /// Another program is changing the accounts.
    Busy,
    /// All user numbers are taken.
    NoFreeId,
    /// Too many failed attempts. Holds the seconds to wait.
    TooSoon(u64),
    /// A file or directory is not protected well enough to be trusted.
    Insecure,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Error::Io(e) => e.message(),
            Error::InvalidName => {
                "invalid name, use a lower case letter followed by up to 31 letters, digits, _ or -"
            }
            Error::InvalidField(what) => return write!(f, "invalid {what}"),
            Error::Exists => "already exists",
            Error::NoSuchUser => "no such user",
            Error::NoSuchGroup => "no such group",
            Error::PasswordTooShort => "the password needs at least 8 characters",
            Error::PasswordTooLong => "the password is too long",
            Error::PasswordInvalid => "the password contains characters that cannot be typed",
            Error::Protected => "this belongs to the system and cannot be removed",
            Error::InUse => "the user still has programs running",
            Error::LastAdmin => "this is the last administrator",
            Error::PrimaryGroup => "the group is the primary group of a user",
            Error::Busy => "another program is changing the accounts, try again",
            Error::NoFreeId => "no free user number is left",
            Error::TooSoon(seconds) => {
                return write!(f, "too many failed attempts, wait {seconds} seconds");
            }
            Error::Insecure => "refusing to trust a file that others could have changed",
        };
        f.write_str(text)
    }
}

impl core::error::Error for Error {}

impl From<Errno> for Error {
    fn from(e: Errno) -> Error {
        Error::Io(e)
    }
}

/// The result of an account operation.
pub type Result<T> = core::result::Result<T, Error>;
