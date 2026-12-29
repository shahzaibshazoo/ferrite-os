//! Accounts, passwords and login sessions of Ferrite OS.
//!
//! The crate reads and changes `/etc/passwd`, `/etc/group` and `/etc/shadow`,
//! hashes passwords with argon2id and prepares the programs of a login
//! session. Everything goes through a [`Database`], whose root directory is `/`
//! on a running system and any other directory for tests and for building
//! images.
//!
//! ```ignore
//! let db = fe_users::Database::system();
//! if let Some(user) = db.authenticate(name, password)? {
//!     let session = db.session(&user, Some("xterm-256color"))?;
//!     let child = session.shell_command().spawn()?;
//! }
//! ```
#![no_std]
#![cfg_attr(target_os = "none", forbid(unsafe_code))]
#![cfg_attr(not(target_os = "none"), deny(unsafe_code))]
#![warn(missing_docs)]

#[cfg(not(any(target_os = "none", target_os = "linux")))]
compile_error!("fe-users only supports Ferrite (target_os = \"none\") and Linux hosts");

extern crate alloc;

#[cfg(not(target_os = "none"))]
extern crate std;

mod db;
mod error;
mod home;
#[cfg(target_os = "linux")]
mod host_fs;
mod journal;
mod lock;
mod names;
mod password;
mod record;
mod session;
pub mod state;
mod throttle;

pub use db::{Added, Database, NewUser, PasswordState, Removal, UserChange};
pub use error::{Error, Result};
pub use home::{HomeStatus, STANDARD_FOLDERS};
pub use journal::LastLogin;
pub use names::{valid_full_name, valid_name, valid_shell, valid_term};
pub use password::{
    MAX_PASSWORD, MIN_PASSWORD, Secret, Strength, check_new_password, strength,
    validate_password_hash,
};
pub use record::{Group, User};
pub use session::{DEFAULT_PATH, DEFAULT_SHELL, Session};
pub use throttle::Throttle;

pub use fe_abi::sys::{GID_ADMIN, GID_GPIO, GID_VIDEO};
/// A buffer that is wiped when dropped, for passwords.
pub use zeroize::Zeroizing;

#[cfg(test)]
mod testdir;
