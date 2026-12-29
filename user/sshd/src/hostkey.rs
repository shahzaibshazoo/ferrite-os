//! Ed25519 host key loading and atomic first-start generation.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use fe_ssh::{HostKey, KeyError};
use fe_ulib::abi::fs::open;
use fe_ulib::io::Read;
use fe_ulib::prelude::*;
use fe_ulib::{Errno, fs, path, process, rand};
use fe_users::Zeroizing;

/// Maximum permitted OpenSSH host key file size (16 KiB).
const MAX_HOST_KEY_SIZE: u64 = 16 * 1024;

/// Errors while loading or creating the server host key.
#[derive(Debug)]
pub enum HostKeyError {
    /// Filesystem operation failed.
    Io(Errno),
    /// Key file was not a regular file or had unsafe permissions.
    InsecurePermissions(String),
    /// OpenSSH key parsing failed.
    Key(KeyError),
}

impl fmt::Display for HostKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostKeyError::Io(e) => write!(f, "{e}"),
            HostKeyError::InsecurePermissions(msg) => f.write_str(msg),
            HostKeyError::Key(e) => write!(f, "{e}"),
        }
    }
}

impl core::error::Error for HostKeyError {}

/// Kernel random number source implementing `fe_ssh::Random`.
pub fn kernel_random(out: &mut [u8]) {
    rand::fill(out);
}

fn check_parent_dir(key_path: &str) -> Result<(), HostKeyError> {
    let Some(parent) = path::parent(key_path) else {
        return Ok(());
    };
    if parent.is_empty() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(parent).map_err(HostKeyError::Io)?;
    if meta.is_symlink() || !meta.is_dir() {
        return Err(HostKeyError::InsecurePermissions(format!(
            "host key parent {parent} is not a real directory"
        )));
    }
    let my_uid = process::getuid();
    if meta.uid() != 0 && meta.uid() != my_uid {
        return Err(HostKeyError::InsecurePermissions(format!(
            "host key parent {parent} has unsafe owner {}",
            meta.uid()
        )));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(HostKeyError::InsecurePermissions(format!(
            "host key parent {parent} has unsafe permissions {:04o}",
            meta.mode() & 0o7777
        )));
    }
    Ok(())
}

/// Load an existing host Ed25519 key from `key_path` without generating one.
///
/// Used by `--session` workers. Opens with `O_NOFOLLOW | O_NONBLOCK`, checks
/// parent directory and open-descriptor metadata (regular file, owner root or
/// current uid, mode `0600`, size `<= 16 KiB`), performs a bounded read, and
/// validates UTF-8 before parsing.
pub fn load_existing(key_path: &str) -> Result<HostKey, HostKeyError> {
    check_parent_dir(key_path)?;

    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(open::NOFOLLOW | open::NONBLOCK)
        .open(key_path)
        .map_err(|err| {
            if err == Errno::ELOOP {
                HostKeyError::InsecurePermissions(format!("{key_path} must not be a symlink"))
            } else {
                HostKeyError::Io(err)
            }
        })?;

    let meta = file.metadata().map_err(HostKeyError::Io)?;
    if !meta.is_file() {
        return Err(HostKeyError::InsecurePermissions(format!(
            "{key_path} is not a regular file"
        )));
    }
    let my_uid = process::getuid();
    if meta.uid() != 0 && meta.uid() != my_uid {
        return Err(HostKeyError::InsecurePermissions(format!(
            "{key_path} has unsafe owner {}",
            meta.uid()
        )));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(HostKeyError::InsecurePermissions(format!(
            "{key_path} has unsafe permissions {:04o}, expected 0600",
            meta.mode() & 0o7777
        )));
    }
    if meta.len() > MAX_HOST_KEY_SIZE {
        return Err(HostKeyError::Io(Errno::EFBIG));
    }

    let limit = (MAX_HOST_KEY_SIZE as usize) + 1;
    let mut raw = Zeroizing::new(Vec::new());
    let mut chunk = [0u8; 4096];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n >= limit {
                    return Err(HostKeyError::Io(Errno::EFBIG));
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(Errno::EINTR) => {}
            Err(e) => return Err(HostKeyError::Io(e)),
        }
    }

    let text = core::str::from_utf8(&raw).map_err(|_| HostKeyError::Key(KeyError::Format))?;
    HostKey::from_openssh(text).map_err(HostKeyError::Key)
}

/// Load the host Ed25519 key from `key_path`, or generate a new one from kernel
/// randomness (`fe_ulib::rand::try_fill`) and write it atomically with mode
/// `0600` on first start.
///
/// Only the master listener should call this; `--session` workers must use
/// [`load_existing`]. Returns `(host_key, created_new)`.
pub fn load_or_generate(key_path: &str) -> Result<(HostKey, bool), HostKeyError> {
    match load_existing(key_path) {
        Ok(key) => Ok((key, false)),
        Err(HostKeyError::Io(Errno::ENOENT)) => {
            if let Some(parent) = path::parent(key_path)
                && !parent.is_empty()
                && fs::symlink_metadata(parent).is_err()
            {
                fs::create_dir_all(parent).map_err(HostKeyError::Io)?;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o755));
            }
            check_parent_dir(key_path)?;

            let mut entropy = Zeroizing::new([0u8; 36]);
            rand::try_fill(&mut *entropy).map_err(HostKeyError::Io)?;
            let mut seed = Zeroizing::new([0u8; 32]);
            seed.copy_from_slice(&entropy[..32]);
            let key = HostKey::from_seed(&seed);

            let mut offset = 32usize;
            let mut check_rng = |out: &mut [u8]| {
                for b in out.iter_mut() {
                    if offset < entropy.len() {
                        *b = entropy[offset];
                        offset += 1;
                    } else {
                        let _ = rand::try_fill(core::slice::from_mut(b));
                    }
                }
            };
            let serialized = key.to_openssh("ferrite-host", &mut check_rng);
            fs::write_atomic_mode(key_path, serialized.as_bytes(), 0o600)
                .map_err(HostKeyError::Io)?;
            Ok((key, true))
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> String {
        let base = format!("/tmp/ferrite-sshd-hk-{}-{}", fe_ulib::process::id(), name);
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        base
    }

    #[test]
    fn generates_persists_and_reloads_host_key_with_mode_600() {
        let dir = temp_path("gen");
        let path = format!("{dir}/ssh/host_ed25519");

        let (k1, created1) = load_or_generate(&path).expect("generate key");
        assert!(created1);
        let meta = fs::symlink_metadata(&path).expect("stat key");
        assert!(meta.is_file());
        assert_eq!(meta.mode() & 0o777, 0o600);

        let (k2, created2) = load_or_generate(&path).expect("reload key");
        assert!(!created2);
        assert_eq!(k1.public().fingerprint(), k2.public().fingerprint());

        let k3 = load_existing(&path).expect("load_existing key");
        assert_eq!(k1.public().fingerprint(), k3.public().fingerprint());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_existing_never_generates_missing_key() {
        let dir = temp_path("missing");
        let path = format!("{dir}/does_not_exist");
        assert!(matches!(
            load_existing(&path),
            Err(HostKeyError::Io(Errno::ENOENT))
        ));
        assert!(fs::symlink_metadata(&path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_insecure_permissions_and_symlinks() {
        let dir = temp_path("bad");
        let path = format!("{dir}/host_ed25519");
        let _ = load_or_generate(&path).expect("generate");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            load_existing(&path),
            Err(HostKeyError::InsecurePermissions(_))
        ));

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let link = format!("{dir}/link_key");
        fs::symlink(&path, &link).unwrap();
        assert!(matches!(
            load_existing(&link),
            Err(HostKeyError::InsecurePermissions(_))
        ));

        // Oversized key file (> 16 KiB) must be rejected.
        let big = format!("{dir}/big_key");
        fs::write_atomic_mode(&big, alloc::vec![b'A'; 17 * 1024], 0o600).unwrap();
        assert!(matches!(
            load_existing(&big),
            Err(HostKeyError::Io(Errno::EFBIG))
        ));

        // Invalid UTF-8 bytes must fail cleanly with KeyError::Format.
        let non_utf8 = format!("{dir}/non_utf8_key");
        fs::write_atomic_mode(&non_utf8, [0xff, 0xfe, 0xfd], 0o600).unwrap();
        assert!(matches!(
            load_existing(&non_utf8),
            Err(HostKeyError::Key(KeyError::Format))
        ));

        // Group/world-writable parent directory must be rejected.
        let bad_dir = format!("{dir}/writable");
        fs::create_dir_all(&bad_dir).unwrap();
        fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let in_bad = format!("{bad_dir}/host_ed25519");
        let _ = load_or_generate(&in_bad).expect("generate in clean dir");
        fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(matches!(
            load_existing(&in_bad),
            Err(HostKeyError::InsecurePermissions(_))
        ));

        // FIFO must be rejected without blocking (O_NONBLOCK + is_file check).
        let fifo = format!("{dir}/fifo_key");
        let status = std::process::Command::new("mkfifo")
            .args(["-m", "600", &fifo])
            .status()
            .expect("mkfifo");
        assert!(status.success());
        assert!(matches!(
            load_existing(&fifo),
            Err(HostKeyError::InsecurePermissions(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
