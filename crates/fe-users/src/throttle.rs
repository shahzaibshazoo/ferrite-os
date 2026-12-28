//! Limits how fast passwords can be guessed, across programs.
//!
//! An attempt is written down as failed before the password is looked at and
//! crossed out again on success, so ending the program half way gains nothing.
//! The first three attempts are free. After that each one has to wait twice as
//! long as the one before, up to a minute. Fifteen quiet minutes start over.

use alloc::string::String;
use fe_ulib::prelude::*;
use fe_ulib::sys;

use crate::lock::Lock;
use crate::state::StateDir;
use crate::{Database, Error, Result};

const FREE: u64 = 3;
const LONGEST_WAIT_S: u64 = 60;
const FORGET_NS: u64 = 15 * 60 * 1_000_000_000;
const SECOND_NS: u64 = 1_000_000_000;

/// The record of failed attempts, one file for each key.
pub struct Throttle {
    dir: StateDir,
}

struct Record {
    failures: u64,
    last: u64,
    until: u64,
}

fn wait_after(failures: u64) -> u64 {
    if failures < FREE {
        return 0;
    }
    let doubled = 2u64 << (failures - FREE).min(10);
    doubled.min(LONGEST_WAIT_S) * SECOND_NS
}

fn checked_key(key: &str) -> Result<String> {
    let plain = !key.is_empty()
        && key.len() <= 64
        && !key.starts_with('.')
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if plain {
        Ok(key.into())
    } else {
        Err(Error::InvalidName)
    }
}

impl Database {
    /// The throttle of this system, in `/run/auth`. Only for programs that run
    /// as root.
    pub fn throttle(&self) -> Result<Throttle> {
        Throttle::open(&self.path("/run/auth"))
    }
}

impl Throttle {
    /// Use the directory `dir`, which only this user may be able to write.
    pub fn open(dir: &str) -> Result<Throttle> {
        Ok(Throttle {
            dir: StateDir::open(dir)?,
        })
    }

    fn read(&self, key: &str) -> Option<Record> {
        let data = self.dir.read(key)?;
        let mut words = core::str::from_utf8(&data).ok()?.split_whitespace();
        let mut number = || words.next()?.parse().ok();
        Some(Record {
            failures: number()?,
            last: number()?,
            until: number()?,
        })
    }

    /// Announce an attempt for `key`, such as `uid-1000`. With
    /// [`Error::TooSoon`] the password must not be checked.
    pub fn begin(&self, key: &str) -> Result<()> {
        // Time since the start of the machine, which nobody can set back.
        self.begin_at(key, sys::info()?.uptime_ns)
    }

    fn begin_at(&self, key: &str, now: u64) -> Result<()> {
        let key = checked_key(key)?;
        let lock = Lock::acquire(&self.dir.file(&format!(".{key}.lock")))?;
        // A record from the future is from before a restart.
        let record = self
            .read(&key)
            .filter(|r| r.last <= now && now - r.last < FORGET_NS);
        let failures = match &record {
            Some(r) if now < r.until => {
                return Err(Error::TooSoon((r.until - now).div_ceil(SECOND_NS)));
            }
            Some(r) => r.failures.saturating_add(1),
            None => 1,
        };
        let until = now.saturating_add(wait_after(failures));
        lock.check()?;
        self.dir
            .write(&key, format!("{failures} {now} {until}\n").as_bytes())
    }

    /// The attempt was right: forget the failures.
    pub fn success(&self, key: &str) -> Result<()> {
        self.dir.remove(&checked_key(key)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    const S: u64 = SECOND_NS;

    #[test]
    fn waits_grow_and_success_clears() {
        let dir = TestDir::new("throttle");
        let t = Throttle::open(&dir.path("auth")).unwrap();
        for _ in 0..3 {
            t.begin_at("u", 100 * S).unwrap();
        }
        assert_eq!(t.begin_at("u", 100 * S), Err(Error::TooSoon(2)));
        // A refused attempt does not make the wait longer.
        assert_eq!(t.begin_at("u", 101 * S), Err(Error::TooSoon(1)));
        t.begin_at("u", 102 * S).unwrap();
        assert_eq!(t.begin_at("u", 102 * S), Err(Error::TooSoon(4)));
        // Other keys are not affected.
        t.begin_at("v", 102 * S).unwrap();
        t.success("u").unwrap();
        t.begin_at("u", 102 * S).unwrap();
    }

    #[test]
    fn the_wait_is_capped_and_forgotten_after_a_quiet_time() {
        let dir = TestDir::new("throttle-cap");
        let t = Throttle::open(&dir.path("auth")).unwrap();
        let mut now = 0;
        for _ in 0..20 {
            t.begin_at("u", now).unwrap();
            now += LONGEST_WAIT_S * S;
        }
        assert_eq!(t.begin_at("u", now - S), Err(Error::TooSoon(1)));
        t.begin_at("u", now + FORGET_NS).unwrap();
        t.begin_at("u", now + FORGET_NS).unwrap();
    }

    #[test]
    fn keys_cannot_leave_the_directory() {
        let dir = TestDir::new("throttle-key");
        let t = Throttle::open(&dir.path("auth")).unwrap();
        for key in ["", "../x", "a/b", ".hidden"] {
            assert_eq!(t.begin(key), Err(Error::InvalidName), "{key}");
        }
    }
}
