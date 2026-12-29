//! What a login session starts with: identity, environment and directory.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::prelude::*;
use fe_ulib::process::{self, Command};
use fe_ulib::{fs, path};

use crate::{Database, Result, User, valid_term};

/// The shell of a user who has none set.
pub const DEFAULT_SHELL: &str = "/bin/sh";
/// Where programs are looked for in a new session.
pub const DEFAULT_PATH: &str = "/bin";
const DEFAULT_TERM: &str = "xterm-256color";

/// The start of a login session of one user.
///
/// The kernel knows only the primary group of a process. [`Session::groups`]
/// lists the others for programs that look membership up themselves.
#[derive(Clone, Debug)]
pub struct Session {
    user: User,
    groups: Vec<u32>,
    env: BTreeMap<String, String>,
    directory: String,
}

/// Whether the user can traverse `meta` as a directory.
fn dir_traversable(meta: &fs::Metadata, uid: u32, gid: u32) -> bool {
    if !meta.is_dir() {
        return false;
    }
    if uid == 0 {
        return true;
    }
    let bit = if meta.uid() == uid {
        0o100
    } else if meta.gid() == gid {
        0o010
    } else {
        0o001
    };
    meta.mode() & bit != 0
}

/// Whether the user can make `dir` the working directory, checking execute
/// bits on `dir` and every ancestor up to `/`.
fn can_enter(dir: &str, uid: u32, gid: u32) -> bool {
    let Ok(canonical) = fs::canonicalize(dir) else {
        return false;
    };
    let mut cur = canonical.as_str();
    loop {
        let Ok(meta) = fs::metadata(cur) else {
            return false;
        };
        if !dir_traversable(&meta, uid, gid) {
            return false;
        }
        match path::parent(cur) {
            Some(parent) if !parent.is_empty() && parent != cur => cur = parent,
            _ => return true,
        }
    }
}

impl Database {
    /// Prepare a session. `term` is the terminal type, checked and replaced by
    /// a default when it is missing or odd. Nothing else is taken from the
    /// environment of the caller.
    pub fn session(&self, user: &User, term: Option<&str>) -> Result<Session> {
        let shell = if user.shell.is_empty() {
            DEFAULT_SHELL
        } else {
            &user.shell
        };
        let term = term.filter(|t| valid_term(t)).unwrap_or(DEFAULT_TERM);
        let env = [
            ("HOME", user.home.as_str()),
            ("LOGNAME", &user.name),
            ("PATH", DEFAULT_PATH),
            ("SHELL", shell),
            ("TERM", term),
            ("USER", &user.name),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let home = self.path(&user.home);
        let directory = if can_enter(&home, user.uid, user.gid) {
            home
        } else {
            "/".into()
        };
        Ok(Session {
            user: user.clone(),
            groups: self.group_ids(user)?,
            env,
            directory,
        })
    }
}

impl Session {
    /// The account.
    pub fn user(&self) -> &User {
        &self.user
    }

    /// The numbers of all groups of the user, the primary one first.
    pub fn groups(&self) -> &[u32] {
        &self.groups
    }

    /// The environment of the session.
    pub fn env(&self) -> impl Iterator<Item = (&str, &str)> {
        self.env.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// One variable of the session.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.env.get(name).map(String::as_str)
    }

    /// Add or change a variable.
    pub fn set_var(&mut self, name: &str, value: &str) {
        self.env.insert(name.into(), value.into());
    }

    /// The home directory, or `/` if the user cannot enter it.
    pub fn directory(&self) -> &str {
        &self.directory
    }

    /// The login shell.
    pub fn shell(&self) -> &str {
        self.var("SHELL").unwrap_or(DEFAULT_SHELL)
    }

    /// Give `command` the user, group and environment of the session, and no
    /// other variables. The working directory is left as it is.
    ///
    /// The caller must be root, or already be exactly this user.
    pub fn apply(&self, command: &mut Command) {
        command.env_clear().envs(self.env());
        let (uid, gid) = (self.user.uid, self.user.gid);
        let same = process::getuid() == uid
            && process::getruid() == uid
            && process::getgid() == gid
            && process::getrgid() == gid;
        if !same {
            command
                .uid(uid)
                .gid(gid)
                .groups(self.groups.get(1..).unwrap_or(&[]));
        }
    }

    /// A program run as this user, with the environment of the session, in the
    /// home directory.
    pub fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        self.apply(&mut command);
        command.current_dir(&self.directory);
        command
    }

    /// The login shell, told by the `-` in front of its name that it is one.
    /// The caller decides about the terminal and the session.
    pub fn shell_command(&self) -> Command {
        let mut command = self.command(self.shell());
        let name = path::file_name(self.shell()).unwrap_or("sh");
        command.arg0(format!("-{name}"));
        command
    }
}
