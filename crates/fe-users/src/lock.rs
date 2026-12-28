//! A lock file, so that only one program changes a set of files at a time.
//!
//! The lock file is made complete under another name and then linked into
//! place, which fails if a lock is already there. A lock held by a living
//! process is never broken regardless of age; only a lock whose recorded
//! holder PID is verified dead (`ESRCH`) or whose file remains corrupt across
//! polls is recovered.

use alloc::string::String;
use fe_ulib::io::{Read, Write};
use fe_ulib::prelude::*;
use fe_ulib::sync::{Mutex, MutexGuard};
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{Errno, fs, process, rand, thread};

use crate::{Error, Result};

/// How long to wait for another program before giving up.
const WAIT: Duration = Duration::from_secs(10);

/// Threads of one program share a process number, so the file alone cannot
/// tell them apart.
static PROCESS: Mutex<()> = Mutex::new(());

pub(crate) struct Lock {
    path: String,
    token: String,
    _threads: MutexGuard<'static, ()>,
}

#[derive(PartialEq, Eq)]
enum LockState {
    Alive,
    Dead,
    Corrupt,
}

fn read_token(path: &str) -> fe_ulib::Result<String> {
    let mut text = [0; 64];
    let n = fs::File::open(path)?.read(&mut text)?;
    Ok(String::from_utf8_lossy(&text[..n]).into_owned())
}

/// Classify a lock file's recorded holder without ever breaking a living
/// process's lock based on file age.
fn classify(token: &str) -> LockState {
    let owner: Option<u32> = token.split_whitespace().next().and_then(|w| w.parse().ok());
    let Some(owner) = owner.filter(|&p| p > 0 && p <= i32::MAX as u32) else {
        return LockState::Corrupt;
    };
    // Our own number: we hold the thread lock, so it is from an earlier
    // process that had the same number, before a restart for example.
    if owner == process::id() || process::kill(owner as i32, 0) == Err(Errno::ESRCH) {
        LockState::Dead
    } else {
        // `Ok(())` or `Err(Errno::EPERM)` means the process is still alive.
        LockState::Alive
    }
}

/// Take away a lock that was found to be dead or persistently corrupt.
/// Renaming is atomic, so two programs that both found it cannot remove each
/// other's new lock.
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
        let mut seen_corrupt: Option<(u32, u64, String)> = None;
        let result = written.map_err(Error::Io).and_then(|()| {
            loop {
                match fs::hard_link(&prepared, path) {
                    Ok(()) => return Ok(()),
                    Err(Errno::EEXIST) => {}
                    Err(e) => return Err(Error::Io(e)),
                }
                match read_token(path) {
                    Ok(held) => match classify(&held) {
                        LockState::Dead => {
                            seen_corrupt = None;
                            break_lock(path, &held);
                        }
                        LockState::Alive => {
                            seen_corrupt = None;
                        }
                        LockState::Corrupt => {
                            // Require two consecutive polls observing the same
                            // unchanged file identity and content so a corrupt
                            // or empty lock is never broken mid-creation.
                            let id = fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()));
                            match (&seen_corrupt, id) {
                                (Some((dev, ino, prev)), Some((cur_dev, cur_ino)))
                                    if *dev == cur_dev && *ino == cur_ino && *prev == held =>
                                {
                                    seen_corrupt = None;
                                    break_lock(path, &held);
                                }
                                (_, Some((cur_dev, cur_ino))) => {
                                    seen_corrupt = Some((cur_dev, cur_ino, held));
                                }
                                (_, None) => {
                                    seen_corrupt = None;
                                }
                            }
                        }
                    },
                    // Released just now, try again at once.
                    Err(Errno::ENOENT) => {
                        seen_corrupt = None;
                        continue;
                    }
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

    /// Fail if the lock was taken from us. Call before writing.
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
    use fe_ulib::time::SystemTime;

    const SHORT: Duration = Duration::from_millis(50);

    struct KillOnDrop(std::process::Child);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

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
    fn a_lock_of_a_living_program_is_never_stolen_even_when_old() {
        let dir = TestDir::new("lock-live-old");
        let path = dir.path("lock");
        let mut child = KillOnDrop(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let token = format!("{} live\n", child.0.id());
        fs::write(&path, &token).unwrap();
        // Backdate the lock well past the former 60-second window.
        let old = SystemTime::now() - Duration::from_secs(3600);
        fs::set_times(&path, None, Some(old)).unwrap();

        // A live holder must never have its lock stolen, regardless of age.
        assert_eq!(Lock::acquire_within(&path, SHORT).err(), Some(Error::Busy));
        assert_eq!(fs::read_to_string(&path).unwrap(), token);

        // Once the holder actually exits, the stale lock is recovered cleanly.
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        let lock = Lock::acquire_within(&path, SHORT).unwrap();
        lock.check().unwrap();
        drop(lock);
        assert!(!fs::exists(&path));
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
