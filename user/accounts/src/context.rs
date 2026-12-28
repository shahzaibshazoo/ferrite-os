//! Who started the program and which accounts it works on.

use fe_ulib::prelude::*;
use fe_ulib::process;
use fe_ulib::time::Duration;
use fe_users::Database;
use fe_util::args::{Command, Matches};

/// What every program here needs to know.
pub struct Context {
    /// The accounts.
    pub db: Database,
    /// The user who started the program, not the owner of the file.
    pub ruid: u32,
    /// The group of that user.
    pub rgid: u32,
    /// The program has the rights of root.
    pub privileged: bool,
    /// The pause after a wrong password, and the unit of longer ones.
    pub delay: Duration,
}

impl Context {
    /// The running system.
    pub fn new() -> Context {
        let context = Context {
            db: Database::system(),
            ruid: process::getruid(),
            rgid: process::getrgid(),
            privileged: process::getuid() == 0,
            delay: Duration::from_secs(2),
        };
        #[cfg(not(target_os = "none"))]
        let context = context.with_environment();
        context
    }

    /// For trying the programs on the development machine: work on the accounts
    /// below `FERRITE_ACCOUNTS_ROOT`, as if started by `FERRITE_ACCOUNTS_UID`.
    ///
    /// This is not part of the Ferrite build. It grants nothing: the files are
    /// still opened with the rights of whoever runs the program, and a program
    /// with more rights than its caller ignores the variables.
    #[cfg(not(target_os = "none"))]
    fn with_environment(mut self) -> Context {
        use fe_ulib::env::var;
        let plain = process::getuid() == process::getruid()
            && process::getgid() == process::getrgid()
            && !is_secure_execution();
        if let Ok(root) = var("FERRITE_ACCOUNTS_ROOT")
            && plain
        {
            self.db = Database::at(&root);
            self.privileged = true;
            if let Some(uid) = var("FERRITE_ACCOUNTS_UID")
                .ok()
                .and_then(|u| u.parse().ok())
            {
                self.ruid = uid;
                self.rgid = self
                    .db
                    .user_by_id(uid)
                    .ok()
                    .flatten()
                    .map_or(uid, |u| u.gid);
            }
            if let Some(gid) = var("FERRITE_ACCOUNTS_GID")
                .ok()
                .and_then(|g| g.parse().ok())
            {
                self.rgid = gid;
            }
            if let Ok(flag) = var("FERRITE_ACCOUNTS_PRIVILEGED")
                && matches!(flag.as_str(), "0" | "false")
            {
                self.privileged = false;
            }
            if let Some(ms) = var("FERRITE_ACCOUNTS_DELAY_MS")
                .ok()
                .and_then(|u| u.parse().ok())
            {
                self.delay = Duration::from_millis(ms);
            }
        }
        self
    }

    /// The name of the user who started the program.
    pub fn caller(&self) -> Option<fe_users::User> {
        self.db.user_by_id(self.ruid).ok().flatten()
    }
}

/// Go back to the rights of the user who started the program, for good. False,
/// after saying so, if that failed and the program must end.
#[must_use]
pub fn drop_privileges() -> bool {
    let (uid, gid) = (process::getruid(), process::getrgid());
    if process::getuid() == uid && process::getgid() == gid {
        return true;
    }
    let dropped =
        process::setuid(uid, gid).is_ok() && process::getuid() == uid && process::getgid() == gid;
    if !dropped {
        eprintln!("accounts: cannot give up the rights of root");
    }
    dropped
}

/// Read the arguments. `Err` holds the exit code after help or a mistake was
/// printed.
pub fn arguments(spec: &Command, args: &[String]) -> Result<Matches, i32> {
    spec.parse(args).map_err(|e| {
        if e.exit_code() == 0 {
            println!("{e}");
        } else {
            eprintln!("{e}");
        }
        e.exit_code()
    })
}

#[cfg(target_os = "linux")]
fn is_secure_execution() -> bool {
    const AT_SECURE: usize = 23;
    unsafe extern "C" {
        fn getauxval(kind: usize) -> usize;
    }
    // SAFETY: `getauxval` queries an integer entry in the process auxiliary
    // vector and dereferences no caller pointers.
    unsafe { getauxval(AT_SECURE) != 0 }
}

#[cfg(all(not(target_os = "none"), not(target_os = "linux")))]
fn is_secure_execution() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_test_process_is_not_at_secure() {
        assert!(!is_secure_execution());
    }
}
