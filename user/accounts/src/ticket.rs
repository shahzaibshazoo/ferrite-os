//! The memory of `sudo`: a password given on a terminal counts for five minutes
//! on that terminal.
//!
//! A ticket is a file in a directory only root can write. It names the user,
//! the login session with the start time of its first process, and the terminal
//! device, so that a new terminal that happens to get an old number does not
//! inherit it. Times are counted from the start of the machine, which no clock
//! setting can change.

use fe_ulib::fs::File;
use fe_ulib::prelude::*;
use fe_ulib::{process, sys, term};
use fe_users::state::StateDir;

/// How long a ticket counts.
const VALID_NS: u64 = 5 * 60 * 1_000_000_000;

/// What a ticket is tied to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Binding {
    /// The user who typed the password.
    pub uid: u32,
    /// The session of the terminal.
    pub session: i32,
    /// When the leader of that session started.
    pub started: u64,
    /// The terminal device.
    pub device: (u64, i64),
}

impl Binding {
    /// Where this process is now. `None` without a terminal or when the session
    /// cannot be identified, and then nothing is remembered.
    pub fn current(uid: u32) -> Option<Binding> {
        let terminal = File::options().read(true).open("/dev/tty").ok()?;
        if !term::is_terminal(&terminal) {
            return None;
        }
        let meta = terminal.metadata().ok()?;
        let processes = sys::processes().ok()?;
        let me = process::id() as i32;
        let session = processes.iter().find(|p| p.pid == me)?.sid;
        if session <= 0 {
            return None;
        }
        let started = processes.iter().find(|p| p.pid == session)?.start_ns;
        Some(Binding {
            uid,
            session,
            started,
            device: (meta.ino(), meta.stat().ctime),
        })
    }

    fn name(&self) -> String {
        format!("{}-{}", self.uid, self.session)
    }

    fn line(&self, stamp: u64) -> String {
        format!(
            "{} {} {} {} {} {stamp}\n",
            self.uid, self.session, self.started, self.device.0, self.device.1
        )
    }
}

/// The directory of tickets.
pub struct Tickets {
    dir: StateDir,
}

impl Tickets {
    /// Use `dir`, which is made if needed and must belong to us alone.
    pub fn open(dir: &str) -> fe_users::Result<Tickets> {
        Ok(Tickets {
            dir: StateDir::open(dir)?,
        })
    }

    /// Whether there is a ticket for exactly this place that has not expired.
    pub fn valid(&self, binding: &Binding, now: u64) -> bool {
        let Some(data) = self.dir.read(&binding.name()) else {
            return false;
        };
        let Ok(text) = core::str::from_utf8(&data) else {
            return false;
        };
        let stamp = text
            .split_whitespace()
            .next_back()
            .and_then(|w| w.parse::<u64>().ok());
        stamp.is_some_and(|stamp| {
            text == binding.line(stamp) && stamp <= now && now - stamp <= VALID_NS
        })
    }

    /// Remember a password given now.
    pub fn store(&self, binding: &Binding, now: u64) -> fe_users::Result<()> {
        self.dir
            .write(&binding.name(), binding.line(now).as_bytes())
    }

    /// Forget.
    pub fn remove(&self, binding: &Binding) -> fe_users::Result<()> {
        self.dir.remove(&binding.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::fs::{self, Permissions};
    use fe_ulib::rand;

    struct Dir(String);

    fn ancestors_traversable(dir: &str) -> bool {
        use fe_ulib::path;
        let abs = if path::is_absolute(dir) {
            String::from(dir)
        } else {
            let Ok(cwd) = std::env::current_dir() else {
                return false;
            };
            path::join(&cwd.to_string_lossy(), dir)
        };
        let mut probe = abs.as_str();
        while !fs::exists(probe) {
            match path::parent(probe) {
                Some(up) if !up.is_empty() && up != probe => probe = up,
                _ => return false,
            }
        }
        let Ok(canonical) = fs::canonicalize(probe) else {
            return false;
        };
        let mut cur = canonical.as_str();
        loop {
            let Ok(meta) = fs::metadata(cur) else {
                return false;
            };
            if !meta.is_dir() || meta.mode() & 0o001 == 0 {
                return false;
            }
            match path::parent(cur) {
                Some(up) if !up.is_empty() && up != cur => cur = up,
                _ => return true,
            }
        }
    }

    impl Dir {
        fn new() -> Dir {
            let candidate = std::env::var("CARGO_TARGET_DIR")
                .ok()
                .map(|t| format!("{t}/tmp"))
                .filter(|p| ancestors_traversable(p));
            let base =
                candidate.unwrap_or_else(|| std::env::temp_dir().to_string_lossy().into_owned());
            let dir = format!("{base}/accounts-ticket-{:016x}", rand::u64());
            fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PLACE: Binding = Binding {
        uid: 1000,
        session: 77,
        started: 5,
        device: (9, 11),
    };

    #[test]
    fn a_ticket_counts_for_five_minutes_in_one_place() {
        let dir = Dir::new();
        let t = Tickets::open(&format!("{}/sudo", dir.0)).unwrap();
        assert!(!t.valid(&PLACE, 100));
        t.store(&PLACE, 100).unwrap();
        assert!(t.valid(&PLACE, 100));
        assert!(t.valid(&PLACE, 100 + VALID_NS));
        assert!(!t.valid(&PLACE, 101 + VALID_NS));
        // A stamp from the future is from before a restart.
        assert!(!t.valid(&PLACE, 99));
        for other in [
            Binding { uid: 1001, ..PLACE },
            Binding {
                session: 78,
                ..PLACE
            },
            Binding {
                started: 6,
                ..PLACE
            },
            Binding {
                device: (9, 12),
                ..PLACE
            },
        ] {
            assert!(!t.valid(&other, 100), "{other:?}");
        }
        t.remove(&PLACE).unwrap();
        assert!(!t.valid(&PLACE, 100));
        t.remove(&PLACE).unwrap();
    }

    #[test]
    fn forged_tickets_are_not_believed() {
        let dir = Dir::new();
        let path = format!("{}/sudo", dir.0);
        let t = Tickets::open(&path).unwrap();
        let file = format!("{path}/{}", PLACE.name());
        let good = PLACE.line(100);

        // Readable or writable by others.
        fs::write(&file, &good).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
        assert!(!t.valid(&PLACE, 100));
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        assert!(t.valid(&PLACE, 100));

        // A second name somewhere else.
        fs::hard_link(&file, &format!("{}/copy", dir.0)).unwrap();
        assert!(!t.valid(&PLACE, 100));
        fs::remove_file(&file).unwrap();

        // A link to a perfectly good file.
        fs::symlink(&format!("{}/copy", dir.0), &file).unwrap();
        assert!(!t.valid(&PLACE, 100));
        // Storing replaces the link and leaves its target alone.
        t.store(&PLACE, 200).unwrap();
        assert!(t.valid(&PLACE, 200));
        assert_eq!(
            fs::read_to_string(&format!("{}/copy", dir.0)).unwrap(),
            good
        );

        for junk in ["", "x", "1000 77 5 9 11", "1000 77 5 9 11 100 100\n"] {
            fs::write(&file, junk).unwrap();
            assert!(!t.valid(&PLACE, 100), "{junk:?}");
        }
    }

    #[test]
    fn the_directory_must_be_ours_and_closed() {
        let dir = Dir::new();
        let path = format!("{}/sudo", dir.0);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o777)).unwrap();
        Tickets::open(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode(), 0o700);

        let link = format!("{}/link", dir.0);
        fs::symlink(&path, &link).unwrap();
        assert!(Tickets::open(&link).is_err());
        // Somebody else's directory.
        if process::getuid() != 0 {
            assert!(Tickets::open("/usr").is_err());
        }
    }
}
