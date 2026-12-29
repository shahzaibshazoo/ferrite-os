//! The account database: reading, checking passwords and changing.

use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::io::Read;
use fe_ulib::prelude::*;
#[cfg(target_os = "none")]
use fe_ulib::sys;
use fe_ulib::time::SystemTime;
use fe_ulib::{Errno, fs, path};

use crate::home::{self, HomeStatus};
use crate::lock::Lock;
use crate::password;
use crate::record::{Group, Record, Shadow, Table, User, parse_id};
use crate::{DEFAULT_SHELL, valid_full_name, valid_name, valid_shell};
use crate::{Error, GID_ADMIN, GID_GPIO, GID_VIDEO, Result};

const PASSWD: &str = "/etc/passwd";
const GROUP: &str = "/etc/group";
const SHADOW: &str = "/etc/shadow";
const LOCK: &str = "/etc/.accounts.lock";

/// An account file larger than this is not read.
const MAX_FILE: usize = 1024 * 1024;

/// The numbers given to people and their groups.
const FIRST_ID: u32 = 1000;
const LAST_ID: u32 = 59999;

/// The accounts below one root directory.
#[derive(Clone, Debug)]
pub struct Database {
    root: String,
}

/// What to create with [`Database::add_user`]. Start from [`NewUser::new`].
#[derive(Clone, Copy)]
pub struct NewUser<'a> {
    /// The login name.
    pub name: &'a str,
    /// The full name, may be empty.
    pub full_name: &'a str,
    /// The login shell, [`DEFAULT_SHELL`] unless changed.
    pub shell: &'a str,
    /// Without a password the account cannot be used to log in until one is set.
    pub password: Option<&'a [u8]>,
    /// Join the group that may use `sudo`.
    pub admin: bool,
    /// Further existing groups.
    pub groups: &'a [&'a str],
    /// The user number. `None` picks a free one from 1000.
    pub uid: Option<u32>,
    /// Make the home directory `/home/NAME`.
    pub create_home: bool,
}

impl<'a> NewUser<'a> {
    /// An ordinary user with a home directory and no password.
    pub fn new(name: &'a str) -> NewUser<'a> {
        NewUser {
            name,
            full_name: "",
            shell: DEFAULT_SHELL,
            password: None,
            admin: false,
            groups: &[],
            uid: None,
            create_home: true,
        }
    }
}

/// The result of [`Database::add_user`].
#[derive(Clone, Debug)]
pub struct Added {
    /// The new account.
    pub user: User,
    /// What happened to the home directory, `None` if none was asked for.
    pub home: Option<HomeStatus>,
}

/// How [`Database::remove_user`] goes about it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Removal {
    /// Delete the home directory too.
    pub home: bool,
    /// Go ahead although the user has programs running or is the last
    /// administrator.
    pub force: bool,
}

/// Changes for [`Database::update_user`]. `None` and empty lists change nothing.
#[derive(Clone, Copy, Default)]
pub struct UserChange<'a> {
    /// A new full name.
    pub full_name: Option<&'a str>,
    /// A new login shell.
    pub shell: Option<&'a str>,
    /// Make these exactly the groups besides the primary one.
    pub set_groups: Option<&'a [&'a str]>,
    /// Join these groups.
    pub add_groups: &'a [&'a str],
    /// Leave these groups.
    pub remove_groups: &'a [&'a str],
}

/// Whether an account can log in with a password.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PasswordState {
    /// A password is set.
    Set,
    /// The account is locked.
    Locked,
    /// No password was set, or the entry is damaged.
    None,
}

fn today() -> u64 {
    let nanos = SystemTime::now().unix_nanos();
    u64::try_from(nanos / 1_000_000_000 / 86_400).unwrap_or(0)
}

/// Read a whole account file, an absent one being empty.
fn read_bytes(path: &str) -> Result<Vec<u8>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(Errno::ENOENT) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    let mut limited = file;
    let mut chunk = [0; 4096];
    loop {
        match limited.read(&mut chunk) {
            Ok(0) => return Ok(out),
            Ok(n) if out.len() + n <= MAX_FILE => out.extend_from_slice(&chunk[..n]),
            Ok(_) => return Err(Errno::EFBIG.into()),
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

impl Database {
    /// The accounts of the running system.
    pub fn system() -> Database {
        Database::at("/")
    }

    /// The accounts of the system whose root directory is `root`.
    pub fn at(root: &str) -> Database {
        let trimmed = root.trim_end_matches('/');
        Database {
            root: if trimmed.is_empty() && root.starts_with('/') {
                "/".into()
            } else {
                trimmed.into()
            },
        }
    }

    /// The root directory.
    pub fn root(&self) -> &str {
        &self.root
    }

    pub(crate) fn is_system(&self) -> bool {
        self.root == "/"
    }

    /// Where the absolute path `absolute` of this system is found.
    pub fn path(&self, absolute: &str) -> String {
        if self.is_system() {
            absolute.into()
        } else {
            path::join(&self.root, absolute.trim_start_matches('/'))
        }
    }

    fn table<R: Record>(&self, file: &str) -> Result<Table<R>> {
        Ok(Table::parse(&read_bytes(&self.path(file))?))
    }

    fn lock(&self) -> Result<Lock> {
        Lock::acquire(&self.path(LOCK))
    }

    fn save<R: Record>(&self, lock: &Lock, file: &str, table: &Table<R>, mode: u32) -> Result<()> {
        lock.check()?;
        fs::write_atomic_mode(&self.path(file), table.to_bytes(), mode)?;
        Ok(())
    }

    fn save_passwd(&self, lock: &Lock, table: &Table<User>) -> Result<()> {
        self.save(lock, PASSWD, table, 0o644)
    }

    fn save_group(&self, lock: &Lock, table: &Table<Group>) -> Result<()> {
        self.save(lock, GROUP, table, 0o644)
    }

    fn save_shadow(&self, lock: &Lock, table: &Table<Shadow>) -> Result<()> {
        self.save(lock, SHADOW, table, 0o600)
    }

    // Reading

    /// Every user. Lines that cannot be understood are left out.
    pub fn users(&self) -> Result<Vec<User>> {
        let table: Table<User> = self.table(PASSWD)?;
        let mut seen = BTreeSet::new();
        Ok(table
            .records()
            .filter(|u| seen.insert(u.name.as_str()))
            .cloned()
            .collect())
    }

    /// The user of this name.
    pub fn user(&self, name: &str) -> Result<Option<User>> {
        Ok(self.table::<User>(PASSWD)?.find(name).cloned())
    }

    /// The first user with this number.
    pub fn user_by_id(&self, uid: u32) -> Result<Option<User>> {
        Ok(self.users()?.into_iter().find(|u| u.uid == uid))
    }

    /// Every group.
    pub fn groups(&self) -> Result<Vec<Group>> {
        let table: Table<Group> = self.table(GROUP)?;
        let mut seen = BTreeSet::new();
        Ok(table
            .records()
            .filter(|g| seen.insert(g.name.as_str()))
            .cloned()
            .collect())
    }

    /// The group of this name.
    pub fn group(&self, name: &str) -> Result<Option<Group>> {
        Ok(self.table::<Group>(GROUP)?.find(name).cloned())
    }

    /// The first group with this number.
    pub fn group_by_id(&self, gid: u32) -> Result<Option<Group>> {
        Ok(self.groups()?.into_iter().find(|g| g.gid == gid))
    }

    /// The numbers of the groups of a user, the primary group first.
    pub fn group_ids(&self, user: &User) -> Result<Vec<u32>> {
        let mut out = vec![user.gid];
        for group in self.groups()? {
            if group.members.contains(&user.name) && !out.contains(&group.gid) {
                out.push(group.gid);
            }
        }
        Ok(out)
    }

    /// Whether the user is root or in the admin group.
    pub fn is_admin(&self, user: &User) -> Result<bool> {
        Ok(user.uid == 0 || self.group_ids(user)?.contains(&GID_ADMIN))
    }

    // Passwords

    /// Whether the account has a password. Reads `/etc/shadow`.
    pub fn password_state(&self, name: &str) -> Result<PasswordState> {
        let table: Table<Shadow> = self.table(SHADOW)?;
        Ok(match table.find(name) {
            Some(s) if s.hash.starts_with('!') && s.hash.len() > 1 => PasswordState::Locked,
            Some(s) if s.hash == "!" || s.hash.starts_with('*') => PasswordState::Locked,
            Some(s) if password::usable_hash(&s.hash) => PasswordState::Set,
            _ => PasswordState::None,
        })
    }

    /// The user, if the name exists and the password is right. A wrong name, a
    /// locked account and a wrong password all give `None` and all take the
    /// same time. Needs the right to read `/etc/shadow`.
    ///
    /// This does not limit how often it can be tried, see [`Database::throttle`].
    pub fn authenticate(&self, name: &str, password: &[u8]) -> Result<Option<User>> {
        let user = self.user(name)?;
        let shadow: Table<Shadow> = self.table(SHADOW)?;
        let stored = shadow
            .find(name)
            .filter(|_| user.is_some())
            .map(|s| s.hash.as_str());
        let right = password::verify(password, stored)?;
        Ok(user.filter(|_| right))
    }

    /// Set the password of a user. This also unlocks the account.
    pub fn set_password(&self, name: &str, password: &[u8]) -> Result<()> {
        // Hashing is slow on purpose, so it happens before the lock.
        let hash = password::hash(password)?;
        self.store_password_hash(name, hash)
    }

    /// Set the password of a user from a finished Argon2id PHC hash string.
    ///
    /// The hash is checked with [`validate_password_hash`](crate::validate_password_hash)
    /// before locking and stored in `/etc/shadow` with mode `0600`. This also
    /// unlocks the account.
    pub fn set_password_hash(&self, name: &str, password_hash: &str) -> Result<()> {
        password::validate_password_hash(password_hash)?;
        self.store_password_hash(name, password_hash.into())
    }

    fn store_password_hash(&self, name: &str, hash: String) -> Result<()> {
        let lock = self.lock()?;
        if self.user(name)?.is_none() {
            return Err(Error::NoSuchUser);
        }
        let mut shadow: Table<Shadow> = self.table(SHADOW)?;
        shadow.put(shadow_line(name, hash));
        self.save_shadow(&lock, &shadow)
    }

    fn change_hash(&self, name: &str, change: impl FnOnce(&str) -> String) -> Result<()> {
        let lock = self.lock()?;
        if self.user(name)?.is_none() {
            return Err(Error::NoSuchUser);
        }
        let mut shadow: Table<Shadow> = self.table(SHADOW)?;
        let mut entry = shadow
            .find(name)
            .cloned()
            .unwrap_or_else(|| shadow_line(name, "!".into()));
        entry.hash = change(&entry.hash);
        shadow.put(entry);
        self.save_shadow(&lock, &shadow)
    }

    /// Stop the password from working until [`Database::unlock_password`].
    pub fn lock_password(&self, name: &str) -> Result<()> {
        self.change_hash(name, |hash| {
            if hash.starts_with('!') {
                hash.into()
            } else {
                format!("!{hash}")
            }
        })
    }

    /// Undo [`Database::lock_password`].
    pub fn unlock_password(&self, name: &str) -> Result<()> {
        self.change_hash(name, |hash| {
            let open = hash.trim_start_matches('!');
            // Never leave an empty field, some systems read it as "no
            // password needed".
            if open.is_empty() { "!" } else { open }.into()
        })
    }

    // Changing

    /// Create the files with the root account and the groups of the system, or
    /// add what is missing from them. The root account starts locked.
    pub fn init(&self) -> Result<()> {
        crate::state::ensure_dir_all(&self.path("/etc"), 0o755)?;
        let lock = self.lock()?;
        let mut groups: Table<Group> = self.table(GROUP)?;
        for (name, gid) in [
            ("root", 0),
            ("admin", GID_ADMIN),
            ("video", GID_VIDEO),
            ("gpio", GID_GPIO),
        ] {
            if !groups.mentions(name) && !groups.records().any(|g| g.gid == gid) {
                groups.put(Group {
                    name: name.into(),
                    gid,
                    members: Vec::new(),
                });
            }
        }
        self.save_group(&lock, &groups)?;
        let mut shadow: Table<Shadow> = self.table(SHADOW)?;
        if !shadow.mentions("root") {
            shadow.put(shadow_line("root", "!".into()));
        }
        self.save_shadow(&lock, &shadow)?;
        let mut users: Table<User> = self.table(PASSWD)?;
        if users.find("root").is_none() {
            users.put(User {
                name: "root".into(),
                uid: 0,
                gid: 0,
                full_name: "root".into(),
                home: "/root".into(),
                shell: DEFAULT_SHELL.into(),
            });
        }
        self.save_passwd(&lock, &users)
    }

    /// Create a user with a group of the same name, and the home directory.
    pub fn add_user(&self, new: &NewUser) -> Result<Added> {
        validate_new_user(new)?;
        let hash = match new.password {
            Some(p) => password::hash(p)?,
            None => "!".into(),
        };
        self.add_user_inner(new, hash)
    }

    /// Create a user with a finished Argon2id PHC password hash instead of a
    /// plain password, such as from `/boot/setup.conf` on first boot.
    ///
    /// `new.password` must be `None` and `password_hash` must pass
    /// [`validate_password_hash`](crate::validate_password_hash). The hash is
    /// stored in `/etc/shadow` with mode `0600` under the account lock.
    pub fn add_user_with_hash(&self, new: &NewUser, password_hash: &str) -> Result<Added> {
        validate_new_user(new)?;
        if new.password.is_some() {
            return Err(Error::InvalidField("password"));
        }
        password::validate_password_hash(password_hash)?;
        self.add_user_inner(new, password_hash.into())
    }

    fn add_user_inner(&self, new: &NewUser, hash: String) -> Result<Added> {
        let lock = self.lock()?;
        let mut users: Table<User> = self.table(PASSWD)?;
        let mut groups: Table<Group> = self.table(GROUP)?;
        let mut shadow: Table<Shadow> = self.table(SHADOW)?;
        if users.mentions(new.name) {
            return Err(Error::Exists);
        }
        // A group of this name with nobody in it is what an interrupted earlier
        // attempt leaves behind. Any other one is in use.
        let leftover = match groups.find(new.name) {
            Some(g) => {
                let used = !g.members.is_empty()
                    || g.gid < FIRST_ID
                    || users.records().any(|u| u.gid == g.gid);
                if used {
                    return Err(Error::Exists);
                }
                Some(g.gid)
            }
            None if groups.mentions(new.name) => return Err(Error::Exists),
            None => None,
        };
        let taken: BTreeSet<u32> = users
            .numbers(2)
            .chain(users.numbers(3))
            .chain(groups.numbers(2).filter(|&id| Some(id) != leftover))
            .collect();
        let uid = match new.uid {
            Some(uid) => {
                if parse_id(&uid.to_string()).is_none() || users.numbers(2).any(|u| u == uid) {
                    return Err(Error::Exists);
                }
                uid
            }
            None => free_id(&taken)?,
        };
        let gid = match leftover {
            Some(gid) => gid,
            None if !RESERVED_SYSTEM_GIDS.contains(&uid)
                && !groups.numbers(2).any(|g| g == uid) =>
            {
                uid
            }
            None => free_id(&taken)?,
        };

        let mut extra: Vec<String> = Vec::new();
        for &name in new.groups {
            if groups.find(name).is_none() {
                return Err(Error::NoSuchGroup);
            }
            extra.push(name.into());
        }
        if new.admin {
            let existing = groups
                .records()
                .find(|g| g.gid == GID_ADMIN)
                .map(|g| g.name.clone());
            let admin = match existing {
                Some(name) => name,
                None => {
                    if groups.mentions("admin") {
                        return Err(Error::Exists);
                    }
                    groups.put(Group {
                        name: "admin".into(),
                        gid: GID_ADMIN,
                        members: Vec::new(),
                    });
                    "admin".into()
                }
            };
            extra.push(admin);
        }

        let user = User {
            name: new.name.into(),
            uid,
            gid,
            full_name: new.full_name.into(),
            home: format!("/home/{}", new.name),
            shell: new.shell.into(),
        };
        let home = match new.create_home {
            true => Some(home::create(self, &user)?),
            false => None,
        };
        let written = (|| {
            if leftover.is_none() {
                groups.put(Group {
                    name: new.name.into(),
                    gid,
                    members: Vec::new(),
                });
            }
            join(&mut groups, new.name, &extra);
            self.save_group(&lock, &groups)?;
            shadow.put(shadow_line(new.name, hash));
            self.save_shadow(&lock, &shadow)?;
            // The user exists once this line does, so it comes last.
            users.put(user.clone());
            self.save_passwd(&lock, &users)
        })();
        if let Err(e) = written {
            if home == Some(HomeStatus::Created) {
                home::discard(self, &user);
            }
            return Err(e);
        }
        Ok(Added { user, home })
    }

    /// Whether another user than `name` is an administrator who can log in.
    fn another_admin(&self, name: &str) -> Result<bool> {
        for user in self.users()? {
            if user.name != name
                && user.uid != 0
                && self.is_admin(&user)?
                && self.password_state(&user.name)? == PasswordState::Set
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether any non-zombie process associated with `uid` is currently running.
    ///
    /// On Linux hosts this parses `/proc/<pid>/status` `Uid:` (`ruid`, `euid`,
    /// `suid`, `fsuid`) even for `Database::system()`, so a user executing a
    /// setuid-root binary is still detected. On Ferrite targets it queries
    /// `sys::processes()`.
    fn has_running_processes(&self, uid: u32) -> Result<bool> {
        #[cfg(target_os = "none")]
        if self.is_system() {
            return Ok(sys::processes()?
                .iter()
                .any(|p| p.uid == uid && p.state != sys::ProcState::Zombie));
        }
        let proc_root = self.path("/proc");
        if !fs::metadata(&proc_root).is_ok_and(|m| m.is_dir()) {
            return Ok(false);
        }
        for entry in fs::read_dir(&proc_root)? {
            let entry = match entry {
                Ok(e) => e,
                Err(Errno::ENOENT) => continue,
                Err(e) => return Err(e.into()),
            };
            let name = entry.file_name();
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let status_path = format!("{proc_root}/{name}/status");
            let text = match fs::read_to_string(&status_path) {
                Ok(t) => t,
                Err(Errno::ENOENT | Errno::ESRCH) => continue,
                Err(e) => return Err(e.into()),
            };
            if proc_status_matches_live_uid(&text, uid) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Remove a user, the group of the same name and every membership.
    pub fn remove_user(&self, name: &str, how: Removal) -> Result<User> {
        self.remove_user_with_hook(name, how, || {})
    }

    fn remove_user_with_hook(
        &self,
        name: &str,
        how: Removal,
        after_stage: impl FnOnce(),
    ) -> Result<User> {
        let lock = self.lock()?;
        let mut users: Table<User> = self.table(PASSWD)?;
        let user = users.find(name).cloned();
        let Some(user) = user else {
            self.clear_damaged(&lock, name, users)?;
            return Err(Error::NoSuchUser);
        };
        if user.uid == 0 || name == "root" {
            return Err(Error::Protected);
        }
        if !how.force && self.is_admin(&user)? && !self.another_admin(name)? {
            return Err(Error::LastAdmin);
        }
        // Refuse deleting an account that still has live processes whenever
        // removing its home directory (even with `--force`), or when `--force`
        // is not set: a live process could hold an open directory descriptor
        // inside the home tree and race recursive deletion.
        if (how.home || !how.force) && self.has_running_processes(user.uid)? {
            return Err(Error::InUse);
        }
        // Another account may share the directory. Stage and lock down the home
        // directory before committing any database mutations so a late `InUse`
        // or home security error leaves passwd, shadow, and group untouched.
        let remove_home = how.home
            && !users
                .records()
                .any(|u| u.name != name && u.home == user.home);
        let staged = if remove_home {
            home::stage_for_removal(self, &user)?
        } else {
            None
        };
        after_stage();
        if (how.home || !how.force) && self.has_running_processes(user.uid)? {
            if let Some(staged) = staged {
                staged.restore();
            }
            return Err(Error::InUse);
        }

        users.remove(name);
        let mut shadow: Table<Shadow> = self.table(SHADOW)?;
        shadow.remove(name);
        let mut groups: Table<Group> = self.table(GROUP)?;
        groups.update(|g| {
            let before = g.members.len();
            g.members.retain(|m| m != name);
            g.members.len() != before
        });
        let own = groups.find(name).is_some_and(|g| {
            g.gid == user.gid && g.members.is_empty() && !users.records().any(|u| u.gid == g.gid)
        });
        if own {
            groups.remove(name);
        }
        if let Err(e) = lock.check() {
            if let Some(staged) = staged {
                staged.restore();
            }
            return Err(e);
        }
        if let Err(e) = self.save_passwd(&lock, &users) {
            if let Some(staged) = staged {
                staged.restore();
            }
            return Err(e);
        }
        self.save_shadow(&lock, &shadow)?;
        self.save_group(&lock, &groups)?;
        if let Some(staged) = staged {
            staged.destroy()?;
        }
        Ok(user)
    }

    /// Delete what is left of a user who is not one: damaged lines of this
    /// name, which would otherwise keep the name taken. A group that can be
    /// read stays.
    fn clear_damaged(&self, lock: &Lock, name: &str, mut users: Table<User>) -> Result<()> {
        if users.remove(name) {
            self.save_passwd(lock, &users)?;
        }
        let mut shadow: Table<Shadow> = self.table(SHADOW)?;
        if shadow.remove(name) {
            self.save_shadow(lock, &shadow)?;
        }
        let mut groups: Table<Group> = self.table(GROUP)?;
        if groups.find(name).is_none() && groups.remove(name) {
            self.save_group(lock, &groups)?;
        }
        Ok(())
    }

    /// Change the full name, the shell or the groups of a user.
    ///
    /// Taking the admin group from the last administrator is refused.
    pub fn update_user(&self, name: &str, change: &UserChange) -> Result<()> {
        if change.full_name.is_some_and(|n| !valid_full_name(n)) {
            return Err(Error::InvalidField("full name"));
        }
        if change.shell.is_some_and(|s| !valid_shell(s)) {
            return Err(Error::InvalidField("shell"));
        }
        let lock = self.lock()?;
        let mut users: Table<User> = self.table(PASSWD)?;
        let mut user = users.find(name).cloned().ok_or(Error::NoSuchUser)?;
        let mut groups: Table<Group> = self.table(GROUP)?;
        let named = change
            .add_groups
            .iter()
            .chain(change.remove_groups)
            .chain(change.set_groups.into_iter().flatten());
        for group in named {
            if groups.find(group).is_none() {
                return Err(Error::NoSuchGroup);
            }
        }
        let was_admin = self.is_admin(&user)?;
        groups.update(|g| {
            let was = g.members.iter().any(|m| m == name);
            let mut wanted = was;
            if let Some(set) = change.set_groups {
                wanted = set.contains(&g.name.as_str());
            }
            wanted |= change.add_groups.contains(&g.name.as_str());
            wanted &= !change.remove_groups.contains(&g.name.as_str());
            if wanted && !was {
                g.members.push(name.into());
            } else if !wanted && was {
                g.members.retain(|m| m != name);
            }
            wanted != was
        });
        let is_admin = user.uid == 0
            || groups.records().any(|g| {
                g.gid == GID_ADMIN && (user.gid == g.gid || g.members.contains(&user.name))
            });
        if was_admin && !is_admin && !self.another_admin(name)? {
            return Err(Error::LastAdmin);
        }
        self.save_group(&lock, &groups)?;
        if let Some(full_name) = change.full_name {
            user.full_name = full_name.into();
        }
        if let Some(shell) = change.shell {
            user.shell = shell.into();
        }
        users.put(user);
        self.save_passwd(&lock, &users)
    }

    /// Create a group. `None` picks a free number from 1000.
    pub fn add_group(&self, name: &str, gid: Option<u32>) -> Result<Group> {
        if !valid_name(name) || RESERVED_USER_NAMES.contains(&name) {
            return Err(Error::InvalidName);
        }
        if gid.is_some_and(|id| RESERVED_SYSTEM_GIDS.contains(&id)) {
            return Err(Error::Exists);
        }
        let lock = self.lock()?;
        let mut groups: Table<Group> = self.table(GROUP)?;
        let users: Table<User> = self.table(PASSWD)?;
        if groups.mentions(name) {
            return Err(Error::Exists);
        }
        let gid = match gid {
            Some(gid) => {
                if parse_id(&gid.to_string()).is_none() || groups.numbers(2).any(|g| g == gid) {
                    return Err(Error::Exists);
                }
                gid
            }
            None => free_id(&groups.numbers(2).chain(users.numbers(3)).collect())?,
        };
        let group = Group {
            name: name.into(),
            gid,
            members: Vec::new(),
        };
        groups.put(group.clone());
        self.save_group(&lock, &groups)?;
        Ok(group)
    }

    /// Remove a group that is nobody's primary group.
    pub fn remove_group(&self, name: &str) -> Result<()> {
        let lock = self.lock()?;
        let mut groups: Table<Group> = self.table(GROUP)?;
        let group = groups.find(name).ok_or(Error::NoSuchGroup)?;
        if RESERVED_SYSTEM_GIDS.contains(&group.gid) {
            return Err(Error::Protected);
        }
        let gid = group.gid;
        if self.table::<User>(PASSWD)?.records().any(|u| u.gid == gid) {
            return Err(Error::PrimaryGroup);
        }
        groups.remove(name);
        self.save_group(&lock, &groups)
    }
}

fn proc_status_matches_live_uid(status: &str, uid: u32) -> bool {
    let mut zombie = false;
    let mut matches_uid = false;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("State:") {
            let code = rest.trim_start().as_bytes().first().copied();
            if matches!(code, Some(b'Z' | b'X')) {
                zombie = true;
            }
        } else if let Some(rest) = line.strip_prefix("Uid:")
            && rest
                .split_whitespace()
                .filter_map(|w| w.parse::<u32>().ok())
                .any(|u| u == uid)
        {
            matches_uid = true;
        }
    }
    matches_uid && !zombie
}

/// Account and group names reserved for system entries created by [`Database::init`].
const RESERVED_USER_NAMES: [&str; 4] = ["root", "admin", "video", "gpio"];
/// Group numbers reserved for system entries created by [`Database::init`].
const RESERVED_SYSTEM_GIDS: [u32; 4] = [0, GID_ADMIN, GID_VIDEO, GID_GPIO];

fn validate_new_user(new: &NewUser) -> Result<()> {
    if !valid_name(new.name) || RESERVED_USER_NAMES.contains(&new.name) {
        return Err(Error::InvalidName);
    }
    if new.uid == Some(0) {
        return Err(Error::Exists);
    }
    if !valid_full_name(new.full_name) {
        return Err(Error::InvalidField("full name"));
    }
    if !valid_shell(new.shell) {
        return Err(Error::InvalidField("shell"));
    }
    Ok(())
}

/// Add `user` to the groups named.
fn join(groups: &mut Table<Group>, user: &str, names: &[String]) {
    groups.update(|g| {
        let join = names.contains(&g.name) && !g.members.iter().any(|m| m == user);
        if join {
            g.members.push(user.into());
        }
        join
    });
}

fn shadow_line(name: &str, hash: String) -> Shadow {
    let mut rest = vec![today().to_string()];
    rest.extend(["0", "99999", "7", "", "", ""].map(String::from));
    Shadow {
        name: name.into(),
        hash,
        rest,
    }
}

/// The number after the highest one in use, so that the files of a removed
/// user do not pass to the next one. When the range is used up, the first gap.
fn free_id(taken: &BTreeSet<u32>) -> Result<u32> {
    let range = FIRST_ID..=LAST_ID;
    let next = taken
        .range(range.clone())
        .next_back()
        .map_or(FIRST_ID, |&n| n + 1);
    if next <= LAST_ID {
        return Ok(next);
    }
    range
        .into_iter()
        .find(|id| !taken.contains(id))
        .ok_or(Error::NoFreeId)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_not_reused_while_higher_ones_exist() {
        let taken = |v: &[u32]| v.iter().copied().collect::<BTreeSet<u32>>();
        assert_eq!(free_id(&taken(&[])), Ok(1000));
        assert_eq!(free_id(&taken(&[0, 27, 44, 65534])), Ok(1000));
        assert_eq!(free_id(&taken(&[1000, 1002])), Ok(1003));
        assert_eq!(free_id(&taken(&[1000, LAST_ID])), Ok(1001));
        assert_eq!(
            free_id(&(FIRST_ID..=LAST_ID).collect()),
            Err(Error::NoFreeId)
        );
    }

    #[test]
    fn roots_are_joined_to_paths() {
        assert_eq!(Database::system().path("/etc/passwd"), "/etc/passwd");
        assert_eq!(Database::at("//").path("/etc/passwd"), "/etc/passwd");
        assert_eq!(Database::at("/tmp/x/").path("/etc"), "/tmp/x/etc");
        assert_eq!(Database::at("img").path("/etc"), "img/etc");
    }

    #[test]
    fn proc_status_detects_real_saved_and_effective_uids_and_ignores_zombies() {
        // Setuid-root binary executed by uid 1000: ruid=1000, euid=0, suid=0, fsuid=0.
        let setuid = "Name:\tsudo\nState:\tS (sleeping)\nUid:\t1000\t0\t0\t0\n";
        assert!(proc_status_matches_live_uid(setuid, 1000));
        assert!(proc_status_matches_live_uid(setuid, 0));
        assert!(!proc_status_matches_live_uid(setuid, 1001));

        // Saved-uid match.
        let saved = "Name:\thelper\nState:\tR (running)\nUid:\t0\t0\t1000\t0\n";
        assert!(proc_status_matches_live_uid(saved, 1000));

        // Zombie process must not block removal.
        let zombie = "Name:\tsudo\nState:\tZ (zombie)\nUid:\t1000\t0\t0\t0\n";
        assert!(!proc_status_matches_live_uid(zombie, 1000));
    }

    #[test]
    fn post_stage_in_use_restores_home_and_leaves_db_files_unchanged() {
        let dir = crate::testdir::TestDir::new("post-stage-inuse");
        let db = Database::at(&dir.path("root"));
        db.init().unwrap();
        let ada = db.add_user(&NewUser::new("ada")).unwrap().user;
        let note = db.path("/home/ada/keep.txt");
        fs::write(&note, "precious").unwrap();
        let before = (
            fs::read_to_string(&db.path(PASSWD)).unwrap(),
            fs::read_to_string(&db.path(SHADOW)).unwrap(),
            fs::read_to_string(&db.path(GROUP)).unwrap(),
        );
        let proc_dir = db.path("/proc/424242");
        let status_file = format!("{proc_dir}/status");

        let res = db.remove_user_with_hook(
            "ada",
            Removal {
                home: true,
                force: true,
            },
            || {
                // During the hook, `/home/ada` is already staged away while DB
                // files remain untouched. Inject a live process now.
                assert!(!fs::exists(&db.path("/home/ada")));
                fs::create_dir_all(&proc_dir).unwrap();
                fs::write(
                    &status_file,
                    format!(
                        "Name:\tsudo\nState:\tS (sleeping)\nUid:\t{}\t0\t0\t0\n",
                        ada.uid
                    ),
                )
                .unwrap();
            },
        );

        assert_eq!(res, Err(Error::InUse));
        assert_eq!(
            (
                fs::read_to_string(&db.path(PASSWD)).unwrap(),
                fs::read_to_string(&db.path(SHADOW)).unwrap(),
                fs::read_to_string(&db.path(GROUP)).unwrap(),
            ),
            before
        );
        assert_eq!(fs::read_to_string(&note).unwrap(), "precious");
        assert_eq!(
            fs::symlink_metadata(&db.path("/home/ada")).unwrap().mode(),
            0o700
        );
        // No leftover `.removed-*` staging directory remains under `/home`.
        let entries: Vec<String> = fs::read_dir(&db.path("/home"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["ada"]);
    }
}
