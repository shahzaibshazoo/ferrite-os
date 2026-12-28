//! A lock file, so that only one program changes a set of files at a time.
//!
//! The lock file is made complete under another name and then linked into
//! place, which fails if a lock is already there. A lock whose owner has died,
//! or that is far older than any change takes, is removed.

use alloc::string::String;
use fe_ulib::io::{Read, Write};
use fe_ulib::prelude::*;
use fe_ulib::sync::{Mutex, MutexGuard};
use fe_ulib::time::{Duration, Instant, SystemTime};
use fe_ulib::{Errno, fs, process, rand, thread};

use crate::{Error, Result};

/// How long to wait for another program before giving up.
const WAIT: Duration = Duration::from_secs(10);
/// A change takes milliseconds. A lock this old was left behind.
const STALE: Duration = Duration::from_secs(60);

/// Threads of one program share a process number, so the file alone cannot
/// tell them apart.
static PROCESS: Mutex<()> = Mutex::new(());

pub(crate) struct Lock {
    path: String,
    token: String,
    _threads: MutexGuard<'static, ()>,
}

fn read_token(path: &str) -> fe_ulib::Result<String> {
    let mut text = [0; 64];
    let n = fs::File::open(path)?.read(&mut text)?;
    Ok(String::from_utf8_lossy(&text[..n]).into_owned())
}

/// Whether the lock at `path` with this content was left behind.
fn abandoned(path: &str, token: &str) -> bool {
    let owner: Option<u32> = token.split_whitespace().next().and_then(|w| w.parse().ok());
    let Some(owner) = owner.filter(|&p| p > 0 && p <= i32::MAX as u32) else {
        return true;
    };
    // Our own number: we hold the thread lock, so it is from an earlier
    // process that had the same number, before a restart for example.
    if owner == process::id() || process::kill(owner as i32, 0) == Err(Errno::ESRCH) {
        return true;
    }
    // The clock may have been set back since the lock was made.
    fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|then| {
            let now = SystemTime::now();
            let age = now.duration_since(then).unwrap_or_else(|e| e.duration());
            age > STALE
        })
}

/// Take away a lock that was found to be abandoned. Renaming is atomic, so two
/// programs that both found it cannot remove each other's new lock.
fn break_lock(path: &str, token: &str) {
    let aside = format!("{path}.{:016x}", rand::u64());
    if fs::rename(path, &aside).is_err() {
        return;
    }
    if read_token(&aside).is_ok_and(|now| now != token) {
        // Somebody else replaced the lock in between, give it back. If a third
        // program locked meanwhile, the owner notices through `check`.
        let _ = fs::hard_link(&aside, path);
    }
    let _ = fs::remove_file(&aside);
}

impl Lock {
    pub fn acquire(path: &str) -> Result<Lock> {
        Lock::acquire_within(path, WAIT)
    }

    pub fn acquire_within(path: &str, wait: Duration) -> Result<Lock> {
        let threads = PROCESS.lock().unwrap_or_else(|e| e.into_inner());
        let token = format!("{} {:016x}\n", process::id(), rand::u64());
        let prepared = format!("{path}.{:016x}", rand::u64());
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&prepared)?;
        let written = file
            .write_all(token.as_bytes())
            .and_then(|()| fs::set_permissions(&prepared, fs::Permissions::from_mode(0o600)));
        drop(file);
        let deadline = Instant::now() + wait;
        let result = written.map_err(Error::Io).and_then(|()| {
            loop {
                match fs::hard_link(&prepared, path) {
                    Ok(()) => return Ok(()),
                    Err(Errno::EEXIST) => {}
                    Err(e) => return Err(Error::Io(e)),
                }
                match read_token(path) {
                    Ok(held) if abandoned(path, &held) => break_lock(path, &held),
                    // Released just now, try again at once.
                    Err(Errno::ENOENT) => continue,
                    Ok(_) => {}
                    Err(e) => return Err(Error::Io(e)),
                }
                if Instant::now() >= deadline {
                    return Err(Error::Busy);
                }
                thread::sleep(Duration::from_millis(2 + rand::below(10)));
            }
        });
        // A leftover copy does no harm, the lock is what counts.
        let _ = fs::remove_file(&prepared);
        result.map(|()| Lock {
            path: path.into(),
            token,
            _threads: threads,
        })
    }

    /// Fail if the lock was taken from us, for example because this program
    /// was stopped for a long time. Call before writing.
    pub fn check(&self) -> Result<()> {
        if read_token(&self.path).is_ok_and(|t| t == self.token) {
            Ok(())
        } else {
            Err(Error::Busy)
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if self.check().is_ok() {
            // Should this fail, the next program finds our process gone.
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    const SHORT: Duration = Duration::from_millis(50);

    #[test]
    fn a_lock_of_a_dead_program_is_broken() {
        let dir = TestDir::new("lock-dead");
        let path = dir.path("lock");
        // Larger than any process number Linux gives out.
        fs::write(&path, "2000000000 x\n").unwrap();
        let lock = Lock::acquire_within(&path, SHORT).unwrap();
        lock.check().unwrap();
        drop(lock);
        assert!(!fs::exists(&path));
        assert_eq!(fs::read_dir(&dir.path("")).unwrap().count(), 0);
    }

    #[test]
    fn garbage_in_the_lock_file_does_not_block_for_ever() {
        let dir = TestDir::new("lock-garbage");
        let path = dir.path("lock");
        for junk in ["", "not a number", "0", "-1 x", "99999999999"] {
            fs::write(&path, junk).unwrap();
            Lock::acquire_within(&path, SHORT).unwrap();
        }
    }

    #[test]
    fn a_lock_of_a_living_program_is_respected_until_it_is_old() {
        let dir = TestDir::new("lock-live");
        let path = dir.path("lock");
        fs::write(&path, "1 x\n").unwrap();
        assert_eq!(Lock::acquire_within(&path, SHORT).err(), Some(Error::Busy));
        assert_eq!(fs::read_to_string(&path).unwrap(), "1 x\n");
        let old = SystemTime::now() - Duration::from_secs(300);
        fs::set_times(&path, None, Some(old)).unwrap();
        Lock::acquire_within(&path, SHORT).unwrap();
    }

    #[test]
    fn a_lost_lock_is_noticed_and_not_removed() {
        let dir = TestDir::new("lock-lost");
        let path = dir.path("lock");
        let lock = Lock::acquire_within(&path, SHORT).unwrap();
        fs::write(&path, "1 other\n").unwrap();
        assert_eq!(lock.check(), Err(Error::Busy));
        drop(lock);
        assert_eq!(fs::read_to_string(&path).unwrap(), "1 other\n");
    }
}
