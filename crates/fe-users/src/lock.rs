//! A lock file, so that only one program changes a set of files at a time.
//!
//! The lock file is made complete under another name and then linked into
//! place, which fails if a lock is already there. A lock held by a living
//! process is never broken regardless of age. Only a lock whose recorded
//! holder PID is verified dead (`ESRCH` or zombie) or whose file remains
//! corrupt across polls is recovered. Stale-lock recovery is serialized behind
//! an auxiliary `.break` lock so a live lock is never renamed or moved off the
//! lock path.

use alloc::string::String;
use fe_abi::fs::open as oflags;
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
    dev: u32,
    ino: u64,
    _threads: MutexGuard<'static, ()>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TokenInfo {
    dev: u32,
    ino: u64,
    token: String,
}

#[derive(PartialEq, Eq)]
enum LockState {
    Alive,
    Dead,
    Corrupt,
}

fn read_token_info(path: &str) -> fe_ulib::Result<TokenInfo> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(oflags::NOFOLLOW | oflags::NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Errno::EINVAL);
    }
    let mut text = [0; 64];
    let n = file.read(&mut text)?;
    Ok(TokenInfo {
        dev: meta.dev(),
        ino: meta.ino(),
        token: String::from_utf8_lossy(&text[..n]).into_owned(),
    })
}

/// Return true if `/proc/<pid>/stat` text reports a zombie or dead task state.
#[cfg(not(target_os = "none"))]
fn stat_is_zombie(stat: &str) -> bool {
    let Some(close) = stat.rfind(')') else {
        return false;
    };
    matches!(
        stat[close + 1..].split_whitespace().next(),
        Some("Z" | "X" | "x")
    )
}

#[cfg(not(target_os = "none"))]
fn is_zombie_pid(pid: u32) -> bool {
    let path = format!("/proc/{pid}/stat");
    let Ok(mut file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(oflags::NOFOLLOW | oflags::NONBLOCK)
        .open(&path)
    else {
        return false;
    };
    let mut buf = [0u8; 512];
    let Ok(n) = file.read(&mut buf) else {
        return false;
    };
    let text = String::from_utf8_lossy(&buf[..n]);
    stat_is_zombie(&text)
}

#[cfg(target_os = "none")]
fn is_zombie_pid(pid: u32) -> bool {
    let Ok(procs) = fe_ulib::sys::processes() else {
        return false;
    };
    procs
        .iter()
        .find(|p| p.pid == pid as i32)
        .is_some_and(|p| p.state == fe_abi::process::ProcState::Zombie)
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
    if owner == process::id()
        || process::kill(owner as i32, 0) == Err(Errno::ESRCH)
        || is_zombie_pid(owner)
    {
        LockState::Dead
    } else {
        // `Ok(())` or `Err(Errno::EPERM)` on a non-zombie means the process is alive.
        LockState::Alive
    }
}

#[cfg(not(target_os = "none"))]
struct BreakGuard {
    path: String,
    _file: fs::File,
}

#[cfg(not(target_os = "none"))]
impl BreakGuard {
    fn try_acquire(lock_path: &str) -> Option<Self> {
        let break_path = format!("{lock_path}.break");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(oflags::NOFOLLOW | oflags::NONBLOCK)
            .open(&break_path)
            .ok()?;
        if !crate::host_fs::try_flock_exclusive(&file).ok()? {
            return None;
        }
        let fd_meta = file.metadata().ok()?;
        let path_meta = fs::symlink_metadata(&break_path).ok()?;
        if !fd_meta.is_file()
            || fd_meta.dev() != path_meta.dev()
            || fd_meta.ino() != path_meta.ino()
        {
            return None;
        }
        Some(Self {
            path: break_path,
            _file: file,
        })
    }
}

#[cfg(not(target_os = "none"))]
impl Drop for BreakGuard {
    fn drop(&mut self) {
        // Unlink while `_file` still holds the exclusive `flock`.
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(target_os = "none")]
struct BreakGuard {
    path: String,
}

#[cfg(target_os = "none")]
impl BreakGuard {
    fn try_acquire(lock_path: &str) -> Option<Self> {
        let break_path = format!("{lock_path}.break");
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&break_path)
        {
            Ok(mut file) => {
                let token = format!("{} {:016x}\n", process::id(), rand::u64());
                if file.write_all(token.as_bytes()).is_err() {
                    drop(file);
                    let _ = fs::remove_file(&break_path);
                    return None;
                }
                Some(Self { path: break_path })
            }
            Err(Errno::EEXIST) => {
                if let Ok(info) = read_token_info(&break_path)
                    && classify(&info.token) == LockState::Dead
                {
                    let _ = fs::remove_file(&break_path);
                }
                None
            }
            Err(_) => None,
        }
    }
}

#[cfg(target_os = "none")]
impl Drop for BreakGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Remove a lock that was found to be dead or persistently corrupt.
///
/// Serialized behind `BreakGuard` and verified against the exact `(dev, ino)`
/// and token right before unlinking, so a live lock is never moved off `path`.
fn break_lock(path: &str, expected: &TokenInfo) {
    let Some(_guard) = BreakGuard::try_acquire(path) else {
        return;
    };
    let Ok(current) = read_token_info(path) else {
        return;
    };
    if current != *expected {
        return;
    }
    if classify(&current.token) == LockState::Alive {
        return;
    }
    let _ = fs::remove_file(path);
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
        let identity = file
            .write_all(token.as_bytes())
            .and_then(|()| fs::set_permissions(&prepared, fs::Permissions::from_mode(0o600)))
            .and_then(|()| file.metadata())
            .map(|m| (m.dev(), m.ino()));
        drop(file);
        let deadline = Instant::now() + wait;
        let mut seen_corrupt: Option<TokenInfo> = None;
        let result = identity.map_err(Error::Io).and_then(|(dev, ino)| {
            loop {
                match fs::hard_link(&prepared, path) {
                    Ok(()) => return Ok((dev, ino)),
                    Err(Errno::EEXIST) => {}
                    Err(e) => return Err(Error::Io(e)),
                }
                match read_token_info(path) {
                    Ok(held) => match classify(&held.token) {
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
                            if seen_corrupt.as_ref() == Some(&held) {
                                seen_corrupt = None;
                                break_lock(path, &held);
                            } else {
                                seen_corrupt = Some(held);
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
        result.map(|(dev, ino)| Lock {
            path: path.into(),
            token,
            dev,
            ino,
            _threads: threads,
        })
    }

    /// Fail if the lock was taken from us. Call before writing.
    pub fn check(&self) -> Result<()> {
        if read_token_info(&self.path).is_ok_and(|info| {
            info.dev == self.dev && info.ino == self.ino && info.token == self.token
        }) {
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

    #[test]
    fn stat_is_zombie_handles_spaces_and_parentheses() {
        assert!(stat_is_zombie("123 (a (b) c) Z 1 2 3"));
        assert!(stat_is_zombie("123 (proc) X 1 2 3"));
        assert!(!stat_is_zombie("123 (Z) S 1 2 3"));
        assert!(!stat_is_zombie("123 (sleep) R 1 2 3"));
        assert!(!stat_is_zombie("malformed"));
    }

    #[test]
    fn a_lock_of_a_zombie_program_is_broken() {
        let dir = TestDir::new("lock-zombie");
        let path = dir.path("lock");
        let child = KillOnDrop(std::process::Command::new("/bin/true").spawn().unwrap());
        let pid = child.0.id();
        let stat_path = format!("/proc/{pid}/stat");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut became_zombie = false;
        while Instant::now() < deadline {
            if let Ok(stat) = std::fs::read_to_string(&stat_path)
                && stat_is_zombie(&stat)
            {
                became_zombie = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(became_zombie, "child did not reach zombie state");
        assert!(process::kill(pid as i32, 0).is_ok());

        fs::write(&path, format!("{pid} zombie\n")).unwrap();
        let lock = Lock::acquire_within(&path, Duration::from_millis(200)).unwrap();
        lock.check().unwrap();
        drop(lock);
        assert!(!fs::exists(&path));
        assert_eq!(fs::read_dir(&dir.path("")).unwrap().count(), 0);
    }

    #[test]
    fn a_symlink_at_lock_path_is_not_followed() {
        let dir = TestDir::new("lock-symlink");
        let target = dir.path("target");
        let path = dir.path("lock");
        fs::write(&target, "2000000000 dead\n").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let err = Lock::acquire_within(&path, SHORT).err();
        assert!(matches!(err, Some(Error::Io(Errno::ELOOP))), "got {err:?}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "2000000000 dead\n");
    }

    #[test]
    fn break_lock_leaves_replaced_live_lock_untouched() {
        let dir = TestDir::new("lock-break-live");
        let path = dir.path("lock");
        let stale = TokenInfo {
            dev: 1,
            ino: 1,
            token: "2000000000 dead\n".into(),
        };
        let lock = Lock::acquire_within(&path, SHORT).unwrap();
        let before = read_token_info(&path).unwrap();

        // Stale caller trying to break an older token must not move or unlink
        // the live lock now occupying `path`.
        break_lock(&path, &stale);
        let after = read_token_info(&path).unwrap();
        assert_eq!(before, after);
        lock.check().unwrap();
        drop(lock);
        assert_eq!(fs::read_dir(&dir.path("")).unwrap().count(), 0);
    }

    const LOCK_WORKER_DIR: &str = "FE_USERS_LOCK_WORKER_DIR";
    const LOCK_WORKER_ROUNDS: &str = "FE_USERS_LOCK_WORKER_ROUNDS";

    #[test]
    fn lock_race_worker() {
        let (Ok(dir), Ok(rounds)) = (
            std::env::var(LOCK_WORKER_DIR),
            std::env::var(LOCK_WORKER_ROUNDS),
        ) else {
            return;
        };
        let rounds: usize = rounds.parse().unwrap();
        let lock_path = format!("{dir}/lock");
        let active_path = format!("{dir}/active");
        let counter_path = format!("{dir}/count");

        for _ in 0..rounds {
            let lock = Lock::acquire_within(&lock_path, Duration::from_secs(5)).unwrap();
            // Creating `active` with `create_new` fails immediately if two
            // processes ever hold the lock at the same time.
            let _active = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&active_path)
                .expect("mutual exclusion violated");
            let count: usize = fs::read_to_string(&counter_path)
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            thread::sleep(Duration::from_millis(1));
            fs::write(&counter_path, format!("{}\n", count + 1)).unwrap();
            lock.check()
                .expect("live lock was stolen during critical section");
            fs::remove_file(&active_path).unwrap();
            drop(lock);
        }
    }

    #[test]
    fn concurrent_lock_break_preserves_mutual_exclusion() {
        let dir = TestDir::new("lock-concurrent");
        let lock_path = dir.path("lock");
        let counter_path = dir.path("count");
        // Seed a stale lock so every worker races into `break_lock` together.
        fs::write(&lock_path, "2000000000 dead\n").unwrap();

        let workers = 6usize;
        let rounds = 8usize;
        let me = std::env::current_exe().unwrap();
        let children: Vec<_> = (0..workers)
            .map(|_| {
                std::process::Command::new(&me)
                    .args(["--exact", "lock::tests::lock_race_worker"])
                    .env(LOCK_WORKER_DIR, dir.path(""))
                    .env(LOCK_WORKER_ROUNDS, rounds.to_string())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        let total: usize = fs::read_to_string(&counter_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(total, workers * rounds);
        assert!(!fs::exists(&lock_path));
        assert!(!fs::exists(&format!("{lock_path}.break")));
    }
}
