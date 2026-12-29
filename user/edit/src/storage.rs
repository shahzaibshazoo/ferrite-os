//! Atomic file saving, disk-change detection, crash recovery swap files and sudo save.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::abi::fs::NAME_MAX;
use fe_ulib::fs::{self, File, OpenOptions, Permissions};
use fe_ulib::io::{Read, Write};
use fe_ulib::process::{Command, Stdio};
use fe_ulib::{Errno, Result, env, path};

use crate::buffer::{LineEnding, MAX_FILE_BYTES, TextBuffer, is_binary_bytes};

/// Header tag for crash recovery swap files.
const SWAP_HEADER: &str = "FERRITE-EDIT-SWP1\n";

/// Snapshot of a file's on-disk identity used to detect external changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    /// Modification timestamp in Unix nanoseconds.
    pub mtime_nanos: i64,
    /// File length in bytes.
    pub size: u64,
    /// Inode number.
    pub ino: u64,
    /// Permission mode bits.
    pub mode: u32,
    /// Owner user id.
    pub uid: u32,
    /// Owner group id.
    pub gid: u32,
}

impl DiskStamp {
    /// Read the current stamp of `target`, or `None` if it does not exist.
    pub fn read(target: &str) -> Result<Option<Self>> {
        match fs::metadata(target) {
            Ok(meta) => Ok(Some(Self {
                mtime_nanos: meta.stat().mtime,
                size: meta.len(),
                ino: meta.ino(),
                mode: meta.mode(),
                uid: meta.uid(),
                gid: meta.gid(),
            })),
            Err(Errno::ENOENT) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// True if the file's content identity (`mtime`, `size`, `ino`) changed.
    pub fn content_changed_from(self, other: Self) -> bool {
        self.mtime_nanos != other.mtime_nanos || self.size != other.size || self.ino != other.ino
    }
}

/// Outcome of loading a file from disk.
#[derive(Debug)]
pub struct LoadedFile {
    /// Buffer containing the file's text (lossy UTF-8 if binary).
    pub buffer: TextBuffer,
    /// True when the file does not yet exist on disk.
    pub is_new: bool,
    /// True when the file looks like binary data and should open read-only.
    pub is_binary: bool,
    /// Recorded disk stamp when the file existed.
    pub stamp: Option<DiskStamp>,
}

/// Load a file from disk up to [`MAX_FILE_BYTES`].
pub fn load_file(target: &str) -> Result<LoadedFile> {
    let meta = match fs::metadata(target) {
        Ok(m) => m,
        Err(Errno::ENOENT) => {
            return Ok(LoadedFile {
                buffer: TextBuffer::new(),
                is_new: true,
                is_binary: false,
                stamp: None,
            });
        }
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        return Err(Errno::EISDIR);
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(Errno::EFBIG);
    }
    let stamp = Some(DiskStamp {
        mtime_nanos: meta.stat().mtime,
        size: meta.len(),
        ino: meta.ino(),
        mode: meta.mode(),
        uid: meta.uid(),
        gid: meta.gid(),
    });
    let mut file = File::open(target)?;
    let mut raw = Vec::new();
    let reserve = (meta.len() as usize).min(MAX_FILE_BYTES);
    raw.try_reserve(reserve).map_err(|_| Errno::ENOMEM)?;
    let mut chunk = alloc::vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len().saturating_add(n) > MAX_FILE_BYTES {
                    return Err(Errno::EFBIG);
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    let is_binary = is_binary_bytes(&raw);
    let text = match String::from_utf8(raw) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    };
    let mut buffer = TextBuffer::from_raw_str(&text);
    buffer.mark_saved();
    Ok(LoadedFile {
        buffer,
        is_new: false,
        is_binary,
        stamp,
    })
}

/// Resolve a symlink chain (if any) so atomic replacement updates the target
/// rather than replacing a symbolic link with a regular file.
fn resolve_save_target(start: &str) -> Result<String> {
    let mut at = String::from(start);
    for _ in 0..40 {
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_symlink() => {
                let target = fs::read_link(&at)?;
                at = path::join(path::parent(&at).unwrap_or(""), &target);
            }
            Ok(_) | Err(Errno::ENOENT) => return Ok(at),
            Err(e) => return Err(e),
        }
    }
    Err(Errno::ELOOP)
}

/// Atomically save `buffer` to `target_path`, streaming chunks to a temporary
/// file in the same directory, preserving mode and owner, syncing to disk and
/// renaming into place.
pub fn save_atomic(target_path: &str, buffer: &TextBuffer) -> Result<DiskStamp> {
    let target = resolve_save_target(target_path)?;
    let old = match fs::metadata(&target) {
        Ok(m) if m.is_dir() => return Err(Errno::EISDIR),
        Ok(m) => Some(m),
        Err(Errno::ENOENT) => None,
        Err(e) => return Err(e),
    };

    let name = path::file_name(&target).ok_or(Errno::EINVAL)?;
    let directory = match path::parent(&target) {
        Some("") | None => ".",
        Some(d) => d,
    };

    let mut keep = name.len().min(NAME_MAX - 32);
    while keep > 0 && !name.is_char_boundary(keep) {
        keep -= 1;
    }

    let (temp_path, mut file) = loop {
        let candidate = path::join(
            directory,
            &format!(".{}.{:016x}.tmp", &name[..keep], fe_ulib::rand::u64()),
        );
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(Errno::EEXIST) => {}
            Err(e) => return Err(e),
        }
    };

    let write_res: Result<()> = (|| {
        let mut err: Option<Errno> = None;
        buffer.write_chunks_for_save(|bytes| {
            if let Err(e) = file.write_all(bytes) {
                err = Some(e);
                return false;
            }
            true
        });
        if let Some(e) = err {
            return Err(e);
        }
        if let Some(old_meta) = &old {
            match fs::chown(&temp_path, Some(old_meta.uid()), Some(old_meta.gid())) {
                Ok(()) | Err(Errno::EPERM | Errno::EOPNOTSUPP) => {}
                Err(e) => return Err(e),
            }
        }
        let mode = old.as_ref().map_or(0o644, |m| m.mode());
        match fs::set_permissions(&temp_path, Permissions::from_mode(mode)) {
            Ok(()) | Err(Errno::EOPNOTSUPP) => {}
            Err(e) => return Err(e),
        }
        file.sync_all()?;
        fs::rename(&temp_path, &target)?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(e);
    }

    if let Ok(dir) = File::open(directory) {
        let _ = dir.sync_all();
    }

    DiskStamp::read(&target)?.ok_or(Errno::EIO)
}

/// Check whether `target_path` has changed on disk since `recorded`.
pub fn changed_on_disk(target_path: &str, recorded: Option<DiskStamp>) -> bool {
    let Some(prev) = recorded else {
        return false;
    };
    match DiskStamp::read(target_path) {
        Ok(Some(now)) => now.content_changed_from(prev),
        Ok(None) => true,
        Err(_) => false,
    }
}

/// Save `buffer` via an external privilege helper (`sudo tee -- <path>`).
///
/// The caller must leave raw mode before calling this function so `sudo` can
/// prompt for a password on the terminal if needed.
pub fn save_with_sudo(program: &str, target_path: &str, buffer: &TextBuffer) -> Result<DiskStamp> {
    let mut child = Command::new(program)
        .arg("tee")
        .arg("--")
        .arg(target_path)
        .stdin(Stdio::Piped)
        .stdout(Stdio::Null)
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut err: Option<Errno> = None;
        buffer.write_chunks_for_save(|chunk| {
            if let Err(e) = stdin.write_all(chunk) {
                err = Some(e);
                return false;
            }
            true
        });
        drop(stdin);
        if let Some(e) = err {
            let _ = child.wait();
            return Err(e);
        }
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(Errno::EACCES);
    }
    DiskStamp::read(target_path)?.ok_or(Errno::EIO)
}

/// Compute the deterministic crash-recovery swap path for `target_path`.
pub fn swap_path_for(target_path: &str) -> String {
    let dir = match path::parent(target_path) {
        Some("") | None => ".",
        Some(d) => d,
    };
    let name = path::file_name(target_path).unwrap_or("unnamed");
    let mut keep = name.len().min(NAME_MAX.saturating_sub(16));
    while keep > 0 && !name.is_char_boundary(keep) {
        keep -= 1;
    }
    path::join(dir, &format!(".{}.edit.swp", &name[..keep]))
}

/// Fallback swap path inside the temporary directory when the file's directory
/// is not writable.
pub fn fallback_swap_path(target_path: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in target_path.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    path::join(&env::temp_dir(), &format!(".edit-{hash:016x}.swp"))
}

/// Find an existing crash-recovery swap file for `target_path`.
pub fn find_swap(target_path: &str) -> Option<String> {
    let primary = swap_path_for(target_path);
    if fs::exists(&primary) {
        return Some(primary);
    }
    let fallback = fallback_swap_path(target_path);
    if fs::exists(&fallback) {
        return Some(fallback);
    }
    None
}

/// Write a crash-recovery swap file for `target_path`. Returns the path written.
pub fn write_swap(target_path: &str, buffer: &TextBuffer) -> Result<String> {
    let mut data =
        Vec::with_capacity(SWAP_HEADER.len() + target_path.len() + 8 + buffer.len_bytes());
    data.extend_from_slice(SWAP_HEADER.as_bytes());
    data.extend_from_slice(target_path.as_bytes());
    data.push(b'\n');
    let le = match buffer.line_ending() {
        LineEnding::Lf => "LF\n",
        LineEnding::Crlf => "CRLF\n",
    };
    data.extend_from_slice(le.as_bytes());
    buffer.rope().for_each_chunk(|c| {
        data.extend_from_slice(c.as_bytes());
        true
    });

    let primary = swap_path_for(target_path);
    if fs::write_atomic_mode(&primary, &data, 0o600).is_ok() {
        return Ok(primary);
    }
    let fallback = fallback_swap_path(target_path);
    fs::write_atomic_mode(&fallback, &data, 0o600)?;
    Ok(fallback)
}

/// Read a crash-recovery swap file back into a [`TextBuffer`].
pub fn read_swap(swap_file: &str) -> Result<TextBuffer> {
    let raw = fs::read(swap_file)?;
    let text = String::from_utf8(raw).map_err(|_| Errno::EINVAL)?;
    let rest = text.strip_prefix(SWAP_HEADER).ok_or(Errno::EINVAL)?;
    let (_, after_path) = rest.split_once('\n').ok_or(Errno::EINVAL)?;
    let (le_str, body) = after_path.split_once('\n').ok_or(Errno::EINVAL)?;
    let mut buf = TextBuffer::from_raw_str(body);
    if le_str == "CRLF" {
        buf.set_line_ending(LineEnding::Crlf);
    }
    buf.mark_dirty();
    Ok(buf)
}

/// Remove any swap files associated with `target_path`.
pub fn remove_swap(target_path: &str) {
    let _ = fs::remove_file(&swap_path_for(target_path));
    let _ = fs::remove_file(&fallback_swap_path(target_path));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> String {
        let dir = format!(
            "{}/edit-storage-{name}-{:08x}",
            env::temp_dir(),
            fe_ulib::rand::u32()
        );
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn atomic_save_preserves_mode_crlf_and_detects_external_change() {
        let dir = temp_dir("atomic");
        let file = path::join(&dir, "note.txt");
        fs::write(&file, b"one\r\ntwo").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();

        let loaded = load_file(&file).unwrap();
        assert!(!loaded.is_new);
        assert!(!loaded.is_binary);
        assert_eq!(loaded.buffer.line_ending(), LineEnding::Crlf);
        assert_eq!(loaded.buffer.to_bytes_for_save(), b"one\r\ntwo");
        assert!(!changed_on_disk(&file, loaded.stamp));

        // External modification must be detected.
        fs::write(&file, b"external change on disk").unwrap();
        assert!(changed_on_disk(&file, loaded.stamp));

        // Atomic save keeps mode and CRLF without trailing newline.
        fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
        let new_stamp = save_atomic(&file, &loaded.buffer).unwrap();
        assert_eq!(new_stamp.mode & 0o777, 0o640);
        assert_eq!(fs::read(&file).unwrap(), b"one\r\ntwo");
        assert!(!changed_on_disk(&file, Some(new_stamp)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_recovery_roundtrip() {
        let dir = temp_dir("swap");
        let file = path::join(&dir, "work.rs");
        let mut buf = TextBuffer::from_raw_str("fn main() {}\r\n");
        buf.mark_dirty();

        let swp = write_swap(&file, &buf).unwrap();
        assert_eq!(find_swap(&file).as_deref(), Some(swp.as_str()));
        let recovered = read_swap(&swp).unwrap();
        assert_eq!(recovered.to_bytes_for_save(), b"fn main() {}\r\n");
        assert!(recovered.is_modified());

        remove_swap(&file);
        assert_eq!(find_swap(&file), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
