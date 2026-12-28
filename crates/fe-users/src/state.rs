//! Small files whose content is believed, such as the memory of `sudo`.
//!
//! They live in a directory that belongs to the writing user alone, and are
//! only read if nothing about them suggests that anybody else made or changed
//! them.

use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::abi::fs::open;
use fe_ulib::fs::{self, Permissions};
use fe_ulib::io::Read;
use fe_ulib::{Errno, path, process};

use crate::{Error, Result};

/// State files are tiny.
const MAX_STATE: usize = 512;

/// Create `dir` and any missing ancestors, setting `mode` explicitly on each
/// newly created directory so a hostile process `umask` (such as `0777`) never
/// leaves intermediate directories unusable (`0000`).
pub(crate) fn ensure_dir_all(dir: &str, mode: u32) -> fe_ulib::Result<()> {
    if dir.is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut at = dir;
    loop {
        match fs::create_dir(at) {
            Ok(()) => {
                fs::set_permissions(at, Permissions::from_mode(mode))?;
                break;
            }
            Err(Errno::ENOENT) => {
                missing.push(at);
                match path::parent(at) {
                    Some(up) if !up.is_empty() && up != at => at = up,
                    _ => return Err(Errno::ENOENT),
                }
            }
            Err(Errno::EEXIST) => {
                if fs::metadata(at).is_ok_and(|m| m.is_dir()) {
                    break;
                }
                return Err(Errno::EEXIST);
            }
            Err(e) => {
                if fs::metadata(at).is_ok_and(|m| m.is_dir()) {
                    break;
                }
                return Err(e);
            }
        }
    }
    while let Some(child) = missing.pop() {
        match fs::create_dir(child) {
            Ok(()) => fs::set_permissions(child, Permissions::from_mode(mode))?,
            Err(Errno::EEXIST) if fs::metadata(child).is_ok_and(|m| m.is_dir()) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn valid_entry(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}

/// A directory that only this user can write to.
pub struct StateDir {
    path: String,
}

impl StateDir {
    /// Open the directory, creating it with mode `0o700` if needed. Fails with
    /// [`Error::Insecure`] if it is a link or belongs to somebody else.
    pub fn open(dir: &str) -> Result<StateDir> {
        if let Some(parent) = path::parent(dir) {
            ensure_dir_all(parent, 0o755)?;
        }
        match fs::create_dir(dir) {
            Ok(()) => fs::set_permissions(dir, Permissions::from_mode(0o700))?,
            Err(Errno::EEXIST) => {}
            Err(e) => return Err(e.into()),
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.uid() != process::getuid() {
            return Err(Error::Insecure);
        }
        if meta.mode() & 0o077 != 0 {
            fs::set_permissions(dir, Permissions::from_mode(0o700))?;
        }
        Ok(StateDir { path: dir.into() })
    }

    /// Where the file of this name is. The name must be a plain file name.
    pub fn file(&self, name: &str) -> String {
        path::join(&self.path, name)
    }

    /// The content of a file, `None` if it is not there or cannot be believed.
    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        if !valid_entry(name) {
            return None;
        }
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(open::NOFOLLOW | open::NONBLOCK)
            .open(&self.file(name))
            .ok()?;
        let meta = file.metadata().ok()?;
        let trusted = meta.is_file()
            && meta.uid() == process::getuid()
            && meta.mode() & 0o077 == 0
            && meta.nlink() == 1
            && meta.len() <= MAX_STATE as u64;
        if !trusted {
            return None;
        }
        let mut out = Vec::new();
        let mut chunk = [0; 128];
        loop {
            match file.read(&mut chunk).ok()? {
                0 => return Some(out),
                n if out.len() + n <= MAX_STATE => out.extend_from_slice(&chunk[..n]),
                _ => return None,
            }
        }
    }

    /// Replace a file, with mode `0o600`.
    pub fn write(&self, name: &str, data: &[u8]) -> Result<()> {
        if !valid_entry(name) {
            return Err(Error::InvalidName);
        }
        let target = self.file(name);
        // Never write through a link or into something that is not a file.
        if fs::symlink_metadata(&target).is_ok_and(|m| !m.is_file()) {
            fs::remove_file(&target)?;
        }
        Ok(fs::write_atomic_mode(&target, data, 0o600)?)
    }

    /// Remove a file. It not being there is no error.
    pub fn remove(&self, name: &str) -> Result<()> {
        if !valid_entry(name) {
            return Err(Error::InvalidName);
        }
        match fs::remove_file(&self.file(name)) {
            Ok(()) | Err(Errno::ENOENT) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn entry_names_cannot_escape_the_directory() {
        let dir = TestDir::new("state-escape");
        let state = StateDir::open(&dir.path("run")).unwrap();
        for bad in ["", ".", "..", "../out", "a/b", "a\0b"] {
            assert_eq!(state.write(bad, b"x"), Err(Error::InvalidName), "{bad:?}");
            assert_eq!(state.read(bad), None, "{bad:?}");
            assert_eq!(state.remove(bad), Err(Error::InvalidName), "{bad:?}");
        }
        state.write("ok", b"hello").unwrap();
        assert_eq!(state.read("ok").as_deref(), Some(b"hello".as_slice()));
        state.remove("ok").unwrap();
        assert_eq!(state.read("ok"), None);
    }
}
