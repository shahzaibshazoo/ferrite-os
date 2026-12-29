//! Authentication, authorization, strict `authorized_keys` permission checks,
//! per-address throttling and `/var/log/auth.log` auditing.

use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, SocketAddr};

use fe_ssh::{AuthMethod, AuthRequest, AuthorizedKeys, PublicKey, Restrictions};
use fe_ulib::abi::fs::open;
use fe_ulib::io::Read;
use fe_ulib::prelude::*;
use fe_ulib::{Errno, fs, path, process};
use fe_users::{Database, Error as UserError, Throttle, User};

use crate::config::SshdConfig;

/// Maximum size of an `authorized_keys` file read into memory (256 KiB).
const MAX_AUTHORIZED_KEYS_SIZE: u64 = 256 * 1024;

/// Outcome of evaluating an SSH authentication request.
#[derive(Debug)]
pub enum AuthDecision {
    /// Authentication succeeded (or an unsigned public-key probe matched).
    Accept {
        /// The matched account.
        user: User,
        /// Restrictions from `authorized_keys`, or default if unrestricted.
        restrictions: Restrictions,
        /// True if this completes login (false for unsigned pubkey probe).
        complete: bool,
        /// Summary for `/var/log/auth.log` (never contains passwords).
        detail: String,
    },
    /// Authentication was refused.
    Reject {
        /// Whether this counts as a failed credential attempt for throttling.
        counts_as_failure: bool,
        /// Delay in seconds to wait before answering, if throttled.
        delay_seconds: u64,
        /// Summary for `/var/log/auth.log`.
        detail: String,
    },
}

/// Ownership and permission check error for `authorized_keys`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthKeyPathError {
    /// File or directory does not exist.
    NotFound,
    /// Path is a symlink or wrong file type.
    WrongType(&'static str),
    /// File or parent directory has wrong owner.
    BadOwner(&'static str),
    /// File or parent directory is writable by group or others.
    BadMode(&'static str),
    /// File exceeds size limit.
    TooLarge,
    /// Other filesystem error.
    Io(Errno),
}

/// Authenticator bound to a configuration, user database, peer address and
/// failure throttle state.
pub struct Authenticator<'a> {
    config: &'a SshdConfig,
    db: &'a Database,
    peer: SocketAddr,
    no_switch_user: bool,
    throttle: Option<Throttle>,
    /// In-session failure count fallback when persistent throttle directory is unavailable.
    local_failures: u32,
}

impl<'a> Authenticator<'a> {
    /// Create an authenticator for a single incoming connection.
    pub fn new(
        config: &'a SshdConfig,
        db: &'a Database,
        peer: SocketAddr,
        no_switch_user: bool,
    ) -> Self {
        let throttle = db.throttle().ok();
        Self {
            config,
            db,
            peer,
            no_switch_user,
            throttle,
            local_failures: 0,
        }
    }

    /// Format the throttle key for the peer's IP address.
    pub fn throttle_key(&self) -> String {
        format!("ssh-{}", self.peer.ip())
    }

    /// Record a failed credential attempt and compute the required delay in seconds.
    fn record_failure(&mut self) -> u64 {
        self.local_failures = self.local_failures.saturating_add(1);
        let key = self.throttle_key();
        if let Some(throttle) = &self.throttle {
            match throttle.begin(&key) {
                Ok(()) => 0,
                Err(UserError::TooSoon(secs)) => secs,
                Err(_) => fallback_delay_seconds(self.local_failures),
            }
        } else {
            fallback_delay_seconds(self.local_failures)
        }
    }

    /// Check whether this peer is currently throttled without consuming a new slot
    /// if already inside a backoff window; otherwise consumes a slot prior to
    /// verifying a credential (cleared on success).
    fn begin_credential_check(&mut self) -> Result<(), u64> {
        let key = self.throttle_key();
        if let Some(throttle) = &self.throttle {
            match throttle.begin(&key) {
                Ok(()) => Ok(()),
                Err(UserError::TooSoon(secs)) => Err(secs),
                Err(_) => Ok(()),
            }
        } else {
            Ok(())
        }
    }

    /// Clear throttle history for this peer upon successful login.
    pub fn clear_throttle(&self) {
        if let Some(throttle) = &self.throttle {
            let _ = throttle.success(&self.throttle_key());
        }
    }

    /// Evaluate a password attempt specifically for the `"root"` account.
    ///
    /// Always refuses login; runs the throttle gate before the dummy Argon2id
    /// verification so throttled root attempts short-circuit immediately.
    pub fn evaluate_root_password(&mut self, password: &[u8]) -> AuthDecision {
        let peer_ip = self.peer.ip();
        let peer_port = self.peer.port();
        if !self.config.password_auth {
            return AuthDecision::Reject {
                counts_as_failure: true,
                delay_seconds: self.record_failure(),
                detail: format!("Refused root login from {peer_ip} port {peer_port}"),
            };
        }
        if let Err(wait_secs) = self.begin_credential_check() {
            self.local_failures = self.local_failures.saturating_add(1);
            return AuthDecision::Reject {
                counts_as_failure: true,
                delay_seconds: wait_secs,
                detail: format!(
                    "Throttled root password attempt from {peer_ip} port {peer_port} (wait {wait_secs}s)"
                ),
            };
        }
        // For unthrottled password attempts, still run constant-time dummy
        // verification via fe-users so timing matches unknown accounts.
        let _ = self.db.authenticate("", password);
        self.local_failures = self.local_failures.saturating_add(1);
        let delay = fallback_delay_seconds(self.local_failures);
        AuthDecision::Reject {
            counts_as_failure: true,
            delay_seconds: delay,
            detail: format!("Refused root login from {peer_ip} port {peer_port}"),
        }
    }

    /// Evaluate an `fe_ssh::AuthRequest`.
    pub fn evaluate(&mut self, request: &AuthRequest) -> AuthDecision {
        let user_name = request.user.as_str();
        let peer_ip = self.peer.ip();
        let peer_port = self.peer.port();

        // Root login is unconditionally refused, before revealing anything else.
        // Throttle checks run before Argon2id so throttled root attempts
        // short-circuit identically to non-root attempts.
        if user_name == "root" {
            match &request.method {
                AuthMethod::None | AuthMethod::PublicKey { signed: false, .. } => {
                    return AuthDecision::Reject {
                        counts_as_failure: false,
                        delay_seconds: 0,
                        detail: format!("Refused root login from {peer_ip} port {peer_port}"),
                    };
                }
                AuthMethod::Password(secret) => {
                    return self.evaluate_root_password(secret.expose());
                }
                AuthMethod::PublicKey { signed: true, .. } => {
                    if let Err(wait_secs) = self.begin_credential_check() {
                        self.local_failures = self.local_failures.saturating_add(1);
                        return AuthDecision::Reject {
                            counts_as_failure: true,
                            delay_seconds: wait_secs,
                            detail: format!(
                                "Throttled root publickey attempt from {peer_ip} port {peer_port} (wait {wait_secs}s)"
                            ),
                        };
                    }
                    self.local_failures = self.local_failures.saturating_add(1);
                    let delay = fallback_delay_seconds(self.local_failures);
                    return AuthDecision::Reject {
                        counts_as_failure: true,
                        delay_seconds: delay,
                        detail: format!("Refused root login from {peer_ip} port {peer_port}"),
                    };
                }
            }
        }

        let user_permitted = self.config.user_allowed(user_name);

        match &request.method {
            AuthMethod::None => AuthDecision::Reject {
                counts_as_failure: false,
                delay_seconds: 0,
                detail: format!(
                    "Rejected none auth for {user_name} from {peer_ip} port {peer_port}"
                ),
            },

            AuthMethod::Password(secret) => {
                if !self.config.password_auth {
                    return AuthDecision::Reject {
                        counts_as_failure: true,
                        delay_seconds: self.record_failure(),
                        detail: format!(
                            "Password auth disabled for {user_name} from {peer_ip} port {peer_port}"
                        ),
                    };
                }
                if let Err(wait_secs) = self.begin_credential_check() {
                    self.local_failures = self.local_failures.saturating_add(1);
                    return AuthDecision::Reject {
                        counts_as_failure: true,
                        delay_seconds: wait_secs,
                        detail: format!(
                            "Throttled password attempt for {user_name} from {peer_ip} port {peer_port} (wait {wait_secs}s)"
                        ),
                    };
                }

                // Always execute argon2id verification to keep timing uniform across
                // known, unknown and disallowed accounts.
                let auth_result = self.db.authenticate(user_name, secret.expose());
                match auth_result {
                    Ok(Some(user)) if user.uid != 0 && user_permitted => {
                        self.clear_throttle();
                        AuthDecision::Accept {
                            user,
                            restrictions: Restrictions::default(),
                            complete: true,
                            detail: format!(
                                "Accepted password for {user_name} from {peer_ip} port {peer_port}"
                            ),
                        }
                    }
                    Ok(Some(user)) if user.uid == 0 => {
                        self.local_failures = self.local_failures.saturating_add(1);
                        let delay = fallback_delay_seconds(self.local_failures);
                        AuthDecision::Reject {
                            counts_as_failure: true,
                            delay_seconds: delay,
                            detail: format!(
                                "Refused uid 0 login for {user_name} from {peer_ip} port {peer_port}"
                            ),
                        }
                    }
                    _ => {
                        self.local_failures = self.local_failures.saturating_add(1);
                        let delay = fallback_delay_seconds(self.local_failures);
                        AuthDecision::Reject {
                            counts_as_failure: true,
                            delay_seconds: delay,
                            detail: format!(
                                "Failed password for {user_name} from {peer_ip} port {peer_port}"
                            ),
                        }
                    }
                }
            }

            AuthMethod::PublicKey { key, signed } => {
                let fp = key.fingerprint();
                let alg = key.algorithm();
                if !self.config.publickey_auth || !user_permitted {
                    let delay = if *signed { self.record_failure() } else { 0 };
                    return AuthDecision::Reject {
                        counts_as_failure: *signed,
                        delay_seconds: delay,
                        detail: format!(
                            "Refused publickey {alg} {fp} for {user_name} from {peer_ip} port {peer_port}"
                        ),
                    };
                }

                if *signed && let Err(wait_secs) = self.begin_credential_check() {
                    self.local_failures = self.local_failures.saturating_add(1);
                    return AuthDecision::Reject {
                        counts_as_failure: true,
                        delay_seconds: wait_secs,
                        detail: format!(
                            "Throttled publickey {alg} {fp} for {user_name} from {peer_ip} port {peer_port} (wait {wait_secs}s)"
                        ),
                    };
                }

                let Ok(Some(user)) = self.db.user(user_name) else {
                    let delay = if *signed {
                        self.local_failures = self.local_failures.saturating_add(1);
                        fallback_delay_seconds(self.local_failures)
                    } else {
                        0
                    };
                    return AuthDecision::Reject {
                        counts_as_failure: *signed,
                        delay_seconds: delay,
                        detail: format!(
                            "Failed publickey {alg} {fp} for unknown user {user_name} from {peer_ip} port {peer_port}"
                        ),
                    };
                };
                if user.uid == 0 {
                    let delay = if *signed {
                        self.local_failures = self.local_failures.saturating_add(1);
                        fallback_delay_seconds(self.local_failures)
                    } else {
                        0
                    };
                    return AuthDecision::Reject {
                        counts_as_failure: *signed,
                        delay_seconds: delay,
                        detail: format!(
                            "Refused uid 0 publickey {alg} {fp} for {user_name} from {peer_ip} port {peer_port}"
                        ),
                    };
                }

                match check_authorized_key(self.db, &user, key, peer_ip, self.no_switch_user) {
                    Ok(Some((restrictions, ignored))) => {
                        if !ignored.is_empty() {
                            let _ = self.db.log(
                                "sshd",
                                &format!(
                                    "Ignored {} unsupported line(s) in authorized_keys for {user_name}",
                                    ignored.len()
                                ),
                            );
                        }
                        if *signed {
                            self.clear_throttle();
                        }
                        AuthDecision::Accept {
                            user,
                            restrictions,
                            complete: *signed,
                            detail: format!(
                                "Accepted publickey for {user_name} from {peer_ip} port {peer_port} {alg} {fp}"
                            ),
                        }
                    }
                    Ok(None) => {
                        let delay = if *signed {
                            self.local_failures = self.local_failures.saturating_add(1);
                            fallback_delay_seconds(self.local_failures)
                        } else {
                            0
                        };
                        AuthDecision::Reject {
                            counts_as_failure: *signed,
                            delay_seconds: delay,
                            detail: format!(
                                "Failed publickey {alg} {fp} for {user_name} from {peer_ip} port {peer_port}"
                            ),
                        }
                    }
                    Err(err) => {
                        let delay = if *signed {
                            self.local_failures = self.local_failures.saturating_add(1);
                            fallback_delay_seconds(self.local_failures)
                        } else {
                            0
                        };
                        AuthDecision::Reject {
                            counts_as_failure: *signed,
                            delay_seconds: delay,
                            detail: format!(
                                "Rejected authorized_keys for {user_name} ({err:?}) from {peer_ip} port {peer_port} {alg} {fp}"
                            ),
                        }
                    }
                }
            }
        }
    }
}

/// Exponential backoff delay in seconds when the persistent throttle store is unavailable.
pub fn fallback_delay_seconds(failures: u32) -> u64 {
    if failures <= 3 {
        return 0;
    }
    let shift = (failures - 3).min(6);
    (1u64 << shift).min(60)
}

fn trim_dir(p: &str) -> &str {
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() && p.starts_with('/') {
        "/"
    } else {
        trimmed
    }
}

/// Verify OpenSSH strict ownership and permissions on `<home>`, every ancestor
/// directory up to `/`, `<home>/.ssh`, and `<home>/.ssh/authorized_keys`, then
/// read the file safely via an `O_NOFOLLOW | O_NONBLOCK` descriptor.
pub fn read_authorized_keys_strict(
    home_dir: &str,
    expected_uid: u32,
    extra_allowed_uid: Option<u32>,
) -> Result<String, AuthKeyPathError> {
    read_authorized_keys_strict_within("/", home_dir, expected_uid, extra_allowed_uid)
}

/// Verify OpenSSH strict ownership and permissions on `<home>`, every ancestor
/// directory up to `root_dir`, `<home>/.ssh`, and `<home>/.ssh/authorized_keys`,
/// then read the file via a validated `O_NOFOLLOW | O_NONBLOCK` file descriptor.
pub fn read_authorized_keys_strict_within(
    root_dir: &str,
    home_dir: &str,
    expected_uid: u32,
    extra_allowed_uid: Option<u32>,
) -> Result<String, AuthKeyPathError> {
    if home_dir.is_empty()
        || home_dir.contains('\0')
        || root_dir.is_empty()
        || root_dir.contains('\0')
        || home_dir.split('/').any(|c| c == "..")
    {
        return Err(AuthKeyPathError::WrongType("invalid home directory path"));
    }

    let root_clean = trim_dir(root_dir);
    let home_clean = trim_dir(home_dir);
    let within_root = if root_clean == "/" {
        home_clean.starts_with('/')
    } else {
        home_clean == root_clean
            || (home_clean.starts_with(root_clean)
                && home_clean.as_bytes().get(root_clean.len()) == Some(&b'/'))
    };
    if !within_root {
        return Err(AuthKeyPathError::WrongType("home directory outside root"));
    }

    let owner_ok = |uid: u32| {
        uid == expected_uid || uid == 0 || extra_allowed_uid.is_some_and(|extra| uid == extra)
    };
    let ancestor_owner_ok =
        |uid: u32| uid == 0 || extra_allowed_uid.is_some_and(|extra| uid == extra);

    // Check home directory with symlink_metadata: must be a real directory (not a
    // symlink), owned by user or root, not group/world writable.
    let home_meta = fs::symlink_metadata(home_clean).map_err(map_path_err)?;
    if home_meta.is_symlink() || !home_meta.is_dir() {
        return Err(AuthKeyPathError::WrongType(
            "home directory must be a real directory",
        ));
    }
    if !owner_ok(home_meta.uid()) {
        return Err(AuthKeyPathError::BadOwner("home directory has wrong owner"));
    }
    if home_meta.mode() & 0o022 != 0 {
        return Err(AuthKeyPathError::BadMode(
            "home directory is writable by group or others",
        ));
    }

    // Walk every ancestor directory strictly above home_dir up to root_dir,
    // verifying each is a real directory owned by root with no group/world write.
    let mut cur = home_clean;
    while cur != root_clean {
        let Some(parent) = path::parent(cur) else {
            return Err(AuthKeyPathError::WrongType("home directory outside root"));
        };
        let parent_clean = trim_dir(parent);
        let pmeta = fs::symlink_metadata(parent_clean).map_err(map_path_err)?;
        if pmeta.is_symlink() || !pmeta.is_dir() {
            return Err(AuthKeyPathError::WrongType(
                "ancestor directory must be a real directory",
            ));
        }
        if !ancestor_owner_ok(pmeta.uid()) {
            return Err(AuthKeyPathError::BadOwner(
                "ancestor directory has wrong owner",
            ));
        }
        if pmeta.mode() & 0o022 != 0 {
            return Err(AuthKeyPathError::BadMode(
                "ancestor directory is writable by group or others",
            ));
        }
        if parent_clean == root_clean {
            break;
        }
        cur = parent_clean;
    }

    // Check ~/.ssh: must be a real directory (not a symlink), owned by user or root,
    // not group/world writable.
    let ssh_dir = path::join(home_clean, ".ssh");
    let ssh_meta = fs::symlink_metadata(&ssh_dir).map_err(map_path_err)?;
    if ssh_meta.is_symlink() || !ssh_meta.is_dir() {
        return Err(AuthKeyPathError::WrongType(".ssh must be a directory"));
    }
    if !owner_ok(ssh_meta.uid()) {
        return Err(AuthKeyPathError::BadOwner(".ssh has wrong owner"));
    }
    if ssh_meta.mode() & 0o022 != 0 {
        return Err(AuthKeyPathError::BadMode(
            ".ssh is writable by group or others",
        ));
    }

    // Open ~/.ssh/authorized_keys with O_NOFOLLOW | O_NONBLOCK, validate metadata
    // directly on the open file descriptor, and perform a bounded read.
    let auth_file = path::join(&ssh_dir, "authorized_keys");
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(open::NOFOLLOW | open::NONBLOCK)
        .open(&auth_file)
        .map_err(|err| {
            if err == Errno::ELOOP {
                AuthKeyPathError::WrongType("authorized_keys must not be a symlink")
            } else {
                map_path_err(err)
            }
        })?;
    let file_meta = file.metadata().map_err(map_path_err)?;
    if !file_meta.is_file() {
        return Err(AuthKeyPathError::WrongType(
            "authorized_keys must be a regular file",
        ));
    }
    if !owner_ok(file_meta.uid()) {
        return Err(AuthKeyPathError::BadOwner(
            "authorized_keys has wrong owner",
        ));
    }
    if file_meta.mode() & 0o022 != 0 {
        return Err(AuthKeyPathError::BadMode(
            "authorized_keys is writable by group or others",
        ));
    }
    if file_meta.len() > MAX_AUTHORIZED_KEYS_SIZE {
        return Err(AuthKeyPathError::TooLarge);
    }

    let limit = (MAX_AUTHORIZED_KEYS_SIZE as usize) + 1;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n >= limit {
                    return Err(AuthKeyPathError::TooLarge);
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(Errno::EINTR) => {}
            Err(e) => return Err(map_path_err(e)),
        }
    }

    String::from_utf8(raw).map_err(|_| AuthKeyPathError::Io(Errno::EINVAL))
}

fn map_path_err(err: Errno) -> AuthKeyPathError {
    if err == Errno::ENOENT {
        AuthKeyPathError::NotFound
    } else {
        AuthKeyPathError::Io(err)
    }
}

fn check_authorized_key(
    db: &Database,
    user: &User,
    key: &PublicKey,
    peer_ip: IpAddr,
    no_switch_user: bool,
) -> Result<Option<(Restrictions, Vec<usize>)>, AuthKeyPathError> {
    let home = db.path(&user.home);
    let extra_uid = if no_switch_user {
        Some(process::getuid())
    } else {
        None
    };
    let text = read_authorized_keys_strict_within(db.root(), &home, user.uid, extra_uid)?;
    let parsed = AuthorizedKeys::parse(&text);
    let ignored = parsed.ignored_lines().to_vec();
    Ok(parsed
        .find(key, Some(peer_ip))
        .map(|entry| (entry.restrictions.clone(), ignored)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::net::Ipv4Addr;
    use fe_ssh::HostKey;
    use fe_ulib::time::{Duration, Instant};
    use fe_users::NewUser;

    fn test_db(tag: &str) -> (String, Database) {
        let root = format!("/tmp/ferrite-sshd-auth-{}-{}", process::id(), tag);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let db = Database::at(&root);
        db.init().unwrap();
        let mut user = NewUser::new("alice");
        user.password = Some(b"correct-horse-battery");
        user.create_home = true;
        db.add_user(&user).unwrap();
        let home_parent = path::join(&root, "home");
        fs::set_permissions(&home_parent, fs::Permissions::from_mode(0o755)).unwrap();
        (root, db)
    }

    fn peer() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 55000))
    }

    #[test]
    fn strict_authorized_keys_checks_mode_owner_and_symlinks() {
        let (root, db) = test_db("strict");
        let alice = db.user("alice").unwrap().unwrap();
        let home = db.path(&alice.home);
        let ssh_dir = path::join(&home, ".ssh");
        let auth_file = path::join(&ssh_dir, "authorized_keys");
        fs::create_dir_all(&ssh_dir).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write_atomic_mode(&auth_file, b"ssh-ed25519 dummy\n", 0o600).unwrap();

        let my_uid = process::getuid();
        let expected_uid = if my_uid == 0 { alice.uid } else { my_uid };
        let extra = if my_uid == 0 { None } else { Some(my_uid) };
        assert!(read_authorized_keys_strict_within(&root, &home, expected_uid, extra).is_ok());

        // Group-writable authorized_keys must fail.
        fs::set_permissions(&auth_file, fs::Permissions::from_mode(0o660)).unwrap();
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &home, expected_uid, extra),
            Err(AuthKeyPathError::BadMode(_))
        ));

        // World-writable .ssh must fail.
        fs::set_permissions(&auth_file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o702)).unwrap();
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &home, expected_uid, extra),
            Err(AuthKeyPathError::BadMode(_))
        ));

        // Wrong owner must fail.
        fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &home, expected_uid.wrapping_add(99), None),
            Err(AuthKeyPathError::BadOwner(_))
        ));

        // Symlink authorized_keys must fail via O_NOFOLLOW.
        let target = format!("{root}/other_keys");
        fs::write_atomic_mode(&target, b"ssh-ed25519 dummy\n", 0o600).unwrap();
        fs::remove_file(&auth_file).unwrap();
        fs::symlink(&target, &auth_file).unwrap();
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &home, expected_uid, extra),
            Err(AuthKeyPathError::WrongType(_))
        ));

        // Oversized authorized_keys must fail.
        fs::remove_file(&auth_file).unwrap();
        fs::write_atomic_mode(
            &auth_file,
            alloc::vec![b'a'; (MAX_AUTHORIZED_KEYS_SIZE as usize) + 16],
            0o600,
        )
        .unwrap();
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &home, expected_uid, extra),
            Err(AuthKeyPathError::TooLarge)
        ));

        // FIFO authorized_keys must fail immediately without blocking.
        fs::remove_file(&auth_file).unwrap();
        let fifo_ok = std::process::Command::new("mkfifo")
            .args(["-m", "600", &auth_file])
            .status()
            .expect("mkfifo");
        assert!(fifo_ok.success());
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &home, expected_uid, extra),
            Err(AuthKeyPathError::WrongType(_))
        ));
        fs::remove_file(&auth_file).unwrap();
        fs::write_atomic_mode(&auth_file, b"ssh-ed25519 dummy\n", 0o600).unwrap();

        // Group/world-writable ancestor directory (/home) must fail.
        let home_parent = path::join(&root, "home");
        fs::set_permissions(&home_parent, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &home, expected_uid, extra),
            Err(AuthKeyPathError::BadMode(_))
        ));
        fs::set_permissions(&home_parent, fs::Permissions::from_mode(0o755)).unwrap();

        // Symlinked home_dir must fail.
        let sym_home = path::join(&home_parent, "alice_link");
        fs::symlink(&home, &sym_home).unwrap();
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &sym_home, expected_uid, extra),
            Err(AuthKeyPathError::WrongType(_))
        ));

        // Traversal outside root must fail.
        let escaped = format!("{home}/../../etc");
        assert!(matches!(
            read_authorized_keys_strict_within(&root, &escaped, expected_uid, extra),
            Err(AuthKeyPathError::WrongType(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn root_login_is_always_refused() {
        let (root, db) = test_db("root");
        let cfg = SshdConfig::default();
        let mut auth = Authenticator::new(&cfg, &db, peer(), true);
        let key = HostKey::from_seed(&[3u8; 32]).public();
        let req = AuthRequest {
            user: String::from("root"),
            method: AuthMethod::PublicKey { key, signed: true },
        };
        assert!(matches!(auth.evaluate(&req), AuthDecision::Reject { .. }));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn root_password_throttled_short_circuits_before_argon2() {
        let (root, db) = test_db("root_throttle");
        let cfg = SshdConfig::default();
        let mut auth = Authenticator::new(&cfg, &db, peer(), true);
        // Exhaust initial unthrottled slots in persistent throttle store.
        let throttle = db.throttle().expect("throttle");
        let key = auth.throttle_key();
        let mut throttled = false;
        for _ in 0..10 {
            if matches!(throttle.begin(&key), Err(UserError::TooSoon(_))) {
                throttled = true;
                break;
            }
        }
        assert!(throttled, "peer should enter throttle backoff window");

        let t0 = Instant::now();
        match auth.evaluate_root_password(b"wrong") {
            AuthDecision::Reject {
                counts_as_failure,
                delay_seconds,
                detail,
            } => {
                assert!(counts_as_failure);
                assert!(delay_seconds > 0);
                assert!(
                    detail.contains("Throttled root"),
                    "expected throttled root detail, got: {detail}"
                );
            }
            other => panic!("expected throttled reject, got {other:?}"),
        }
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "throttled root password attempt should short-circuit before Argon2id"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn uid_zero_signed_pubkey_records_single_throttle_attempt() {
        let (root, db) = test_db("uid0_single");
        // Add a non-"root" alias with uid 0 directly into passwd for testing.
        let passwd_path = db.path("/etc/passwd");
        let mut passwd = fs::read_to_string(&passwd_path).unwrap();
        passwd.push_str("toor:x:0:0:Alias:/root:/bin/sh\n");
        fs::write(&passwd_path, passwd).unwrap();

        let cfg = SshdConfig::default();
        let peer_addr = SocketAddr::from((Ipv4Addr::new(10, 1, 2, 3), 50001));
        let mut auth = Authenticator::new(&cfg, &db, peer_addr, true);
        let key = HostKey::from_seed(&[7u8; 32]).public();

        // First 3 attempts should NOT trigger persistent throttle yet if each counts once.
        for attempt in 1..=3 {
            let req = AuthRequest {
                user: String::from("toor"),
                method: AuthMethod::PublicKey {
                    key: key.clone(),
                    signed: true,
                },
            };
            match auth.evaluate(&req) {
                AuthDecision::Reject {
                    delay_seconds,
                    detail,
                    ..
                } => {
                    assert!(
                        detail.contains("Refused uid 0 publickey"),
                        "attempt {attempt} should reach uid 0 check, not throttle early: {detail}"
                    );
                    assert_eq!(
                        delay_seconds, 0,
                        "attempt {attempt} should not have delay yet"
                    );
                }
                other => panic!("expected reject, got {other:?}"),
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn publickey_auth_enforces_from_and_restrictions() {
        let (root, db) = test_db("pubkey");
        let alice = db.user("alice").unwrap().unwrap();
        let home = db.path(&alice.home);
        let ssh_dir = path::join(&home, ".ssh");
        let auth_file = path::join(&ssh_dir, "authorized_keys");
        fs::create_dir_all(&ssh_dir).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o700)).unwrap();

        let key = HostKey::from_seed(&[9u8; 32]).public();
        let line = format!(
            "from=\"127.0.0.1\",no-pty,command=\"/bin/echo hi\" {}\n",
            key.to_line("test")
        );
        fs::write_atomic_mode(&auth_file, line.as_bytes(), 0o600).unwrap();

        let cfg = SshdConfig::default();
        let mut auth = Authenticator::new(&cfg, &db, peer(), true);
        let req = AuthRequest {
            user: String::from("alice"),
            method: AuthMethod::PublicKey {
                key: key.clone(),
                signed: true,
            },
        };
        match auth.evaluate(&req) {
            AuthDecision::Accept {
                restrictions,
                complete,
                ..
            } => {
                assert!(complete);
                assert!(restrictions.no_pty);
                assert_eq!(restrictions.command.as_deref(), Some("/bin/echo hi"));
            }
            other => panic!("expected accept, got {other:?}"),
        }

        // Different source IP must be refused by from="127.0.0.1".
        let remote = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 2), 40000));
        let mut auth_remote = Authenticator::new(&cfg, &db, remote, true);
        let req2 = AuthRequest {
            user: String::from("alice"),
            method: AuthMethod::PublicKey { key, signed: true },
        };
        assert!(matches!(
            auth_remote.evaluate(&req2),
            AuthDecision::Reject { .. }
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fallback_backoff_grows_and_caps() {
        assert_eq!(fallback_delay_seconds(1), 0);
        assert_eq!(fallback_delay_seconds(3), 0);
        assert_eq!(fallback_delay_seconds(4), 2);
        assert_eq!(fallback_delay_seconds(5), 4);
        assert_eq!(fallback_delay_seconds(6), 8);
        assert_eq!(fallback_delay_seconds(20), 60);
    }
}
