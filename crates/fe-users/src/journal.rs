//! The log of who did what, `/var/log/auth.log`, and the time of the last login
//! of each user.

use alloc::string::String;
use fe_ulib::abi::fs::open;
use fe_ulib::io::Write;
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_ulib::{Errno, fs, path};
use fe_util::datetime::DateTime;

use crate::{Database, Result, valid_name};

const LOG: &str = "/var/log/auth.log";
const LAST: &str = "/var/log/lastlog";
/// The log moves to `auth.log.1` at this size.
const ROTATE_AT: u64 = 512 * 1024;
const MAX_MESSAGE: usize = 1024;

/// When and where a user logged in.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LastLogin {
    /// Seconds since 1970.
    pub time: i64,
    /// The terminal or network address.
    pub from: String,
}

/// Make text from outside safe for one line of a log or a terminal.
fn printable(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .take(MAX_MESSAGE)
        .collect();
    if out.len() < text.len() && text.chars().count() > MAX_MESSAGE {
        out.push_str("...");
    }
    out
}

fn now_seconds() -> i64 {
    SystemTime::now().unix_nanos() / 1_000_000_000
}

impl Database {
    /// Add a line to `/var/log/auth.log`. Control characters are replaced, so
    /// that nobody can forge further lines.
    pub fn log(&self, program: &str, message: &str) -> Result<()> {
        let file = self.path(LOG);
        crate::state::ensure_dir_all(path::parent(&file).unwrap_or("."), 0o755)?;
        if fs::metadata(&file).is_ok_and(|m| m.len() >= ROTATE_AT) {
            // Two programs may try at once, the second finds nothing to move.
            match fs::rename(&file, &format!("{file}.1")) {
                Ok(()) | Err(Errno::ENOENT) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let time = DateTime::from_unix_nanos(SystemTime::now().unix_nanos()).format("%F %T");
        let line = format!(
            "{time} UTC {}: {}\n",
            printable(program),
            printable(message)
        );
        let mut out = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(open::NOFOLLOW)
            .open(&file)?;
        let meta = out.metadata()?;
        if !meta.is_file() {
            return Err(crate::Error::Insecure);
        }
        if meta.mode() != 0o600 {
            let _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o600));
        }
        // One write, so that lines of different programs do not mix.
        out.write_all(line.as_bytes())?;
        Ok(())
    }

    /// The last login of a user, if one is recorded.
    pub fn last_login(&self, name: &str) -> Option<LastLogin> {
        if !valid_name(name) {
            return None;
        }
        let text = fs::read_to_string(&path::join(&self.path(LAST), name)).ok()?;
        let (time, from) = text.lines().next()?.split_once(' ')?;
        Some(LastLogin {
            time: time.parse().ok()?,
            from: printable(from),
        })
    }

    /// Note that the user has logged in from `from` now.
    pub fn record_login(&self, name: &str, from: &str) -> Result<()> {
        if !valid_name(name) {
            return Ok(());
        }
        let dir = self.path(LAST);
        crate::state::ensure_dir_all(&dir, 0o755)?;
        let line = format!("{} {}\n", now_seconds(), printable(from));
        fs::write_atomic_mode(&path::join(&dir, name), line, 0o644)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_from_outside_starts_a_new_line() {
        assert_eq!(printable("a\nb\r\x1b[2Jc\u{85}"), "a?b??[2Jc?");
        assert_eq!(printable(&"x".repeat(5000)).len(), MAX_MESSAGE + 3);
    }
}
