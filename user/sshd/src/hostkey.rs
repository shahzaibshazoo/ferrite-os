//! Ed25519 host key loading and atomic first-start generation.

use alloc::string::String;
use core::fmt;

use fe_ssh::{HostKey, KeyError};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, fs, path, rand};
use fe_users::Zeroizing;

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

/// Load the host Ed25519 key from `key_path`, or generate a new one from kernel
/// randomness and write it atomically with mode 0600 on first start.
///
/// Returns `(host_key, created_new)`.
pub fn load_or_generate(key_path: &str) -> Result<(HostKey, bool), HostKeyError> {
    match fs::symlink_metadata(key_path) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(HostKeyError::InsecurePermissions(format!(
                    "{key_path} is not a regular file"
                )));
            }
            if meta.mode() & 0o077 != 0 {
                return Err(HostKeyError::InsecurePermissions(format!(
                    "{key_path} has unsafe permissions {:04o}, expected 0600",
                    meta.mode() & 0o7777
                )));
            }
            let raw = Zeroizing::new(fs::read(key_path).map_err(HostKeyError::Io)?);
            let text = Zeroizing::new(
                String::from_utf8(raw.to_vec()).map_err(|_| HostKeyError::Key(KeyError::Format))?,
            );
            let key = HostKey::from_openssh(&text).map_err(HostKeyError::Key)?;
            Ok((key, false))
        }
        Err(Errno::ENOENT) => {
            if let Some(parent) = path::parent(key_path)
                && !parent.is_empty()
            {
                fs::create_dir_all(parent).map_err(HostKeyError::Io)?;
            }
            let mut rng = kernel_random;
            let key = HostKey::generate(&mut rng);
            let serialized = Zeroizing::new(key.to_openssh("ferrite-host", &mut rng));
            fs::write_atomic_mode(key_path, serialized.as_bytes(), 0o600)
                .map_err(HostKeyError::Io)?;
            Ok((key, true))
        }
        Err(err) => Err(HostKeyError::Io(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> String {
        let base = format!("/tmp/ferrite-sshd-hk-{}-{}", fe_ulib::process::id(), name);
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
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

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_insecure_permissions_and_symlinks() {
        let dir = temp_path("bad");
        let path = format!("{dir}/host_ed25519");
        let _ = load_or_generate(&path).expect("generate");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            load_or_generate(&path),
            Err(HostKeyError::InsecurePermissions(_))
        ));

        let link = format!("{dir}/link_key");
        fs::symlink(&path, &link).unwrap();
        assert!(matches!(
            load_or_generate(&link),
            Err(HostKeyError::InsecurePermissions(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
