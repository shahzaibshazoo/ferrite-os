//! Atomic file saving, disk-change detection, crash recovery swap files and sudo save.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use fe_ulib::abi::fs::{NAME_MAX, open as oflags};
use fe_ulib::fs::{self, File, OpenOptions, Permissions};
use fe_ulib::io::{Read, Write};
use fe_ulib::process::{Command, Stdio, getuid};
use fe_ulib::{Errno, Result, env, path};

use crate::buffer::{LineEnding, MAX_FILE_BYTES, TextBuffer, is_binary_bytes};

/// Header tag for crash recovery swap files (length-prefixed canonical target path).
const SWAP_HEADER: &str = "FERRITE-EDIT-SWP2\n";
/// Maximum overhead allowed in a swap file beyond [`MAX_FILE_BYTES`].
const MAX_SWAP_OVERHEAD: usize = 8192;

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
            Ok(meta) => Ok(Some(Self::from_metadata(&meta))),
            Err(Errno::ENOENT) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn from_metadata(meta: &fs::Metadata) -> Self {
        Self {
            mtime_nanos: meta.stat().mtime,
            size: meta.len(),
            ino: meta.ino(),
            mode: meta.mode(),
            uid: meta.uid(),
            gid: meta.gid(),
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

/// Load a regular file from disk up to [`MAX_FILE_BYTES`].
///
/// Opens the file descriptor first and validates type and size via `fstat`
/// so devices, FIFOs, sockets, directories, and symlink races cannot bypass
/// checks.
pub fn load_file(target: &str) -> Result<LoadedFile> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(oflags::NONBLOCK)
        .open(target)
    {
        Ok(f) => f,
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
    let meta = file.metadata()?;
    if meta.is_dir() {
        return Err(Errno::EISDIR);
    }
    if !meta.is_file() {
        return Err(Errno::EINVAL);
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(Errno::EFBIG);
    }
    let stamp = Some(DiskStamp::from_metadata(&meta));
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

/// Compute a canonicalized key for `target_path` so swap files match the exact
/// file identity even when referenced via relative paths.
fn canonical_target_key(target_path: &str) -> String {
    if let Ok(canon) = fs::canonicalize(target_path) {
        return canon;
    }
    let dir = match path::parent(target_path) {
        Some("") | None => ".",
        Some(d) => d,
    };
    let name = path::file_name(target_path).unwrap_or(target_path);
    if let Ok(canon_dir) = fs::canonicalize(dir) {
        return path::join(&canon_dir, name);
    }
    if target_path.starts_with('/') {
        String::from(target_path)
    } else if let Ok(cwd) = env::current_dir() {
        path::join(&cwd, target_path)
    } else {
        String::from(target_path)
    }
}

/// Atomically save `buffer` to `target_path`, streaming chunks to a temporary
/// file in the same directory, preserving mode (masked to `0o777`) and owner,
/// syncing to disk and renaming into place.
pub fn save_atomic(target_path: &str, buffer: &TextBuffer) -> Result<DiskStamp> {
    let target = resolve_save_target(target_path)?;
    let old = match fs::metadata(&target) {
        Ok(m) if m.is_dir() => return Err(Errno::EISDIR),
        Ok(m) if !m.is_file() => return Err(Errno::EINVAL),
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

    // For brand-new files use 0o666 so the process umask determines final permissions.
    // For existing files create privately as 0o600, then copy ownership and masked mode.
    let create_mode = if old.is_some() { 0o600 } else { 0o666 };

    let (temp_path, mut file) = loop {
        let candidate = path::join(
            directory,
            &format!(".{}.{:016x}.tmp", &name[..keep], fe_ulib::rand::u64()),
        );
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(create_mode)
            .custom_flags(oflags::NOFOLLOW)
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
            let mode = old_meta.mode() & 0o777;
            match fs::set_permissions(&temp_path, Permissions::from_mode(mode)) {
                Ok(()) | Err(Errno::EOPNOTSUPP) => {}
                Err(e) => return Err(e),
            }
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

/// Ensure a relative path cannot be misinterpreted as a flag or `-` by helper tools.
fn safe_cli_path(p: &str) -> String {
    if p.starts_with('/') || p.starts_with("./") || p.starts_with("../") {
        String::from(p)
    } else {
        format!("./{p}")
    }
}

/// Save `buffer` atomically via an external privilege helper (`sudo`).
///
/// Refuses symlinks and non-regular files, prefixes ambiguous relative names
/// like `-` with `./`, writes to a sibling temporary file with restrictive
/// umask, preserves masked mode and ownership when replacing an existing file,
/// and atomically renames into place.
///
/// The caller must leave raw mode before calling this function so `sudo` can
/// prompt for a password on the terminal if needed.
pub fn save_with_sudo(program: &str, target_path: &str, buffer: &TextBuffer) -> Result<DiskStamp> {
    if target_path.is_empty() {
        return Err(Errno::EINVAL);
    }
    let old = match fs::symlink_metadata(target_path) {
        Ok(m) if m.is_symlink() => return Err(Errno::ELOOP),
        Ok(m) if m.is_dir() => return Err(Errno::EISDIR),
        Ok(m) if !m.is_file() => return Err(Errno::EINVAL),
        Ok(m) => Some(m),
        Err(Errno::ENOENT) => None,
        Err(e) => return Err(e),
    };

    let safe_target = safe_cli_path(target_path);
    let name = path::file_name(&safe_target).ok_or(Errno::EINVAL)?;
    let directory = match path::parent(&safe_target) {
        Some("") | None => ".",
        Some(d) => d,
    };
    let mut keep = name.len().min(NAME_MAX - 32);
    while keep > 0 && !name.is_char_boundary(keep) {
        keep -= 1;
    }
    let temp_path = safe_cli_path(&path::join(
        directory,
        &format!(".{}.{:016x}.tmp", &name[..keep], fe_ulib::rand::u64()),
    ));
    let mode_arg = old
        .as_ref()
        .map(|m| format!("{:04o}", m.mode() & 0o777))
        .unwrap_or_default();
    let owner_arg = old
        .as_ref()
        .map(|m| format!("{}:{}", m.uid(), m.gid()))
        .unwrap_or_default();

    let script = "set -e; dest=$1; tmp=$2; mode=$3; owner=$4; \
if [ -L \"$dest\" ] || [ -d \"$dest\" ]; then exit 1; fi; \
if [ -n \"$mode\" ]; then umask 077; fi; \
cat > \"$tmp\" || { rm -f -- \"$tmp\"; exit 1; }; \
if [ -n \"$owner\" ]; then chown \"$owner\" -- \"$tmp\" 2>/dev/null || true; fi; \
if [ -n \"$mode\" ]; then chmod \"$mode\" -- \"$tmp\" || { rm -f -- \"$tmp\"; exit 1; }; fi; \
if [ -L \"$dest\" ]; then rm -f -- \"$tmp\"; exit 1; fi; \
mv -f -- \"$tmp\" \"$dest\" || { rm -f -- \"$tmp\"; exit 1; }";

    let mut child = Command::new(program)
        .arg("sh")
        .arg("-c")
        .arg(script)
        .arg("ferrite-edit-sudo-save")
        .arg(&safe_target)
        .arg(&temp_path)
        .arg(&mode_arg)
        .arg(&owner_arg)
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
    DiskStamp::read(&safe_target)?.ok_or(Errno::EIO)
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

/// Path of the private per-UID fallback swap directory inside `temp_dir`.
pub fn fallback_swap_dir() -> String {
    path::join(&env::temp_dir(), &format!("ferrite-edit-{}", getuid()))
}

/// Ensure the per-UID fallback swap directory exists, is not a symlink, is
/// owned by the current UID, and has mode `0o700` (no group/other bits).
fn ensure_private_fallback_dir() -> Result<String> {
    let dir = fallback_swap_dir();
    let uid = getuid();
    if let Err(Errno::ENOENT) = fs::symlink_metadata(&dir) {
        match fs::create_dir(&dir) {
            Ok(()) => {
                let _ = fs::set_permissions(&dir, Permissions::from_mode(0o700));
            }
            Err(Errno::EEXIST) => {}
            Err(e) => return Err(e),
        }
    }
    let meta = fs::symlink_metadata(&dir)?;
    if meta.is_symlink() || !meta.is_dir() || meta.uid() != uid {
        return Err(Errno::EACCES);
    }
    if (meta.mode() & 0o077) != 0 {
        fs::set_permissions(&dir, Permissions::from_mode(0o700))?;
        let recheck = fs::symlink_metadata(&dir)?;
        if recheck.is_symlink()
            || !recheck.is_dir()
            || recheck.uid() != uid
            || (recheck.mode() & 0o077) != 0
        {
            return Err(Errno::EACCES);
        }
    }
    Ok(dir)
}

/// Verify the per-UID fallback swap directory already exists and is safe to read.
fn verify_private_fallback_dir() -> Option<String> {
    let dir = fallback_swap_dir();
    let uid = getuid();
    let meta = fs::symlink_metadata(&dir).ok()?;
    if meta.is_symlink() || !meta.is_dir() || meta.uid() != uid || (meta.mode() & 0o077) != 0 {
        return None;
    }
    Some(dir)
}

/// Fallback swap path inside the per-UID private temporary directory when the
/// file's directory is not writable.
pub fn fallback_swap_path(target_path: &str) -> String {
    let key = canonical_target_key(target_path);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in key.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    path::join(&fallback_swap_dir(), &format!(".edit-{hash:016x}.swp"))
}

/// Stream a swap file atomically to `dest` without following symlinks.
fn write_swap_to(dest: &str, canonical_target: &str, buffer: &TextBuffer) -> Result<()> {
    let uid = getuid();
    match fs::symlink_metadata(dest) {
        Ok(m) if m.is_symlink() || !m.is_file() || m.uid() != uid => return Err(Errno::EACCES),
        Ok(_) | Err(Errno::ENOENT) => {}
        Err(e) => return Err(e),
    }

    let dir = match path::parent(dest) {
        Some("") | None => ".",
        Some(d) => d,
    };
    let name = path::file_name(dest).ok_or(Errno::EINVAL)?;
    let mut keep = name.len().min(NAME_MAX.saturating_sub(32));
    while keep > 0 && !name.is_char_boundary(keep) {
        keep -= 1;
    }

    let (temp_path, mut file) = loop {
        let candidate = path::join(
            dir,
            &format!(".{}.{:016x}.swptmp", &name[..keep], fe_ulib::rand::u64()),
        );
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(oflags::NOFOLLOW)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(Errno::EEXIST) => {}
            Err(e) => return Err(e),
        }
    };

    let write_res: Result<()> = (|| {
        file.write_all(SWAP_HEADER.as_bytes())?;
        let len_line = format!("{}\n", canonical_target.len());
        file.write_all(len_line.as_bytes())?;
        file.write_all(canonical_target.as_bytes())?;
        file.write_all(b"\n")?;
        let le = match buffer.line_ending() {
            LineEnding::Lf => b"LF\n" as &[u8],
            LineEnding::Crlf => b"CRLF\n" as &[u8],
        };
        file.write_all(le)?;

        let mut chunk_err: Option<Errno> = None;
        buffer.rope().for_each_chunk(|c| {
            if let Err(e) = file.write_all(c.as_bytes()) {
                chunk_err = Some(e);
                return false;
            }
            true
        });
        if let Some(e) = chunk_err {
            return Err(e);
        }
        file.sync_all()?;

        // Re-check destination is not a symlink before renaming over it.
        match fs::symlink_metadata(dest) {
            Ok(m) if m.is_symlink() || !m.is_file() || m.uid() != uid => return Err(Errno::EACCES),
            Ok(_) | Err(Errno::ENOENT) => {}
            Err(e) => return Err(e),
        }
        fs::rename(&temp_path, dest)?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(e);
    }
    Ok(())
}

/// Open and validate a swap file's metadata without following symlinks.
fn open_verified_swap(swap_file: &str) -> Result<(File, u64)> {
    let uid = getuid();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(oflags::NOFOLLOW | oflags::NONBLOCK)
        .open(swap_file)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != uid || (meta.mode() & 0o077) != 0 {
        return Err(Errno::EACCES);
    }
    let max_bytes = (MAX_FILE_BYTES + MAX_SWAP_OVERHEAD) as u64;
    if meta.len() > max_bytes {
        return Err(Errno::EFBIG);
    }
    Ok((file, meta.len()))
}

/// Parse the swap header and return `(recorded_target_path, line_ending, body_start_offset)`.
fn parse_swap_header(text: &str) -> Result<(&str, LineEnding, usize)> {
    let rest = text.strip_prefix(SWAP_HEADER).ok_or(Errno::EINVAL)?;
    let header_len = SWAP_HEADER.len();
    let (len_str, after_len) = rest.split_once('\n').ok_or(Errno::EINVAL)?;
    let path_len: usize = len_str.parse().map_err(|_| Errno::EINVAL)?;
    if path_len > after_len.len() || !after_len.is_char_boundary(path_len) {
        return Err(Errno::EINVAL);
    }
    let recorded_target = &after_len[..path_len];
    let after_path = &after_len[path_len..];
    let after_path = after_path.strip_prefix('\n').ok_or(Errno::EINVAL)?;
    let (le_str, body) = after_path.split_once('\n').ok_or(Errno::EINVAL)?;
    let line_ending = match le_str {
        "LF" => LineEnding::Lf,
        "CRLF" => LineEnding::Crlf,
        _ => return Err(Errno::EINVAL),
    };
    let body_offset = text.len() - body.len();
    let _ = header_len;
    Ok((recorded_target, line_ending, body_offset))
}

/// Read an entire verified swap file safely up to the swap size limit.
fn read_verified_swap_text(swap_file: &str) -> Result<String> {
    let (mut file, size_hint) = open_verified_swap(swap_file)?;
    let max_bytes = MAX_FILE_BYTES + MAX_SWAP_OVERHEAD;
    let mut raw = Vec::new();
    let reserve = (size_hint as usize).min(max_bytes);
    raw.try_reserve(reserve).map_err(|_| Errno::ENOMEM)?;
    let mut chunk = alloc::vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len().saturating_add(n) > max_bytes {
                    return Err(Errno::EFBIG);
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    String::from_utf8(raw).map_err(|_| Errno::EINVAL)
}

/// Check that a candidate swap file is owned by the current user, has mode
/// `0o600` (no group/other bits), is not a symlink, and records the expected
/// canonical target path.
fn swap_matches_target(candidate: &str, canonical_target: &str) -> bool {
    let Ok((mut file, _)) = open_verified_swap(candidate) else {
        return false;
    };
    // Header fits well within canonical_target.len() + 64 bytes.
    let need = SWAP_HEADER.len() + canonical_target.len() + 64;
    let mut buf = alloc::vec![0u8; need.min(MAX_SWAP_OVERHEAD)];
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(Errno::EINTR) => {}
            Err(_) => return false,
        }
    }
    let slice = &buf[..filled];
    let header_str = match core::str::from_utf8(slice) {
        Ok(s) => s,
        Err(err) => {
            let valid = err.valid_up_to();
            match core::str::from_utf8(&slice[..valid]) {
                Ok(s) => s,
                Err(_) => return false,
            }
        }
    };
    matches!(
        parse_swap_header(header_str),
        Ok((recorded, _, _)) if recorded == canonical_target
    )
}

/// Find an existing verified crash-recovery swap file for `target_path`.
pub fn find_swap(target_path: &str) -> Option<String> {
    let canonical = canonical_target_key(target_path);
    let primary = swap_path_for(target_path);
    if swap_matches_target(&primary, &canonical) {
        return Some(primary);
    }
    if verify_private_fallback_dir().is_some() {
        let fallback = fallback_swap_path(target_path);
        if swap_matches_target(&fallback, &canonical) {
            return Some(fallback);
        }
    }
    None
}

/// Write a crash-recovery swap file for `target_path`, streaming chunks
/// directly to disk. Returns the path written.
pub fn write_swap(target_path: &str, buffer: &TextBuffer) -> Result<String> {
    let canonical = canonical_target_key(target_path);
    let primary = swap_path_for(target_path);
    if write_swap_to(&primary, &canonical, buffer).is_ok() {
        return Ok(primary);
    }
    let _dir = ensure_private_fallback_dir()?;
    let fallback = fallback_swap_path(target_path);
    write_swap_to(&fallback, &canonical, buffer)?;
    Ok(fallback)
}

/// Read a verified crash-recovery swap file back into a [`TextBuffer`].
pub fn read_swap(swap_file: &str) -> Result<TextBuffer> {
    read_swap_checked(swap_file, None)
}

/// Read a verified crash-recovery swap file and ensure its recorded target
/// path matches `expected_target`.
pub fn read_swap_for(swap_file: &str, expected_target: &str) -> Result<TextBuffer> {
    let canonical = canonical_target_key(expected_target);
    read_swap_checked(swap_file, Some(&canonical))
}

fn read_swap_checked(swap_file: &str, expected_canonical: Option<&str>) -> Result<TextBuffer> {
    let text = read_verified_swap_text(swap_file)?;
    let (recorded_target, line_ending, body_offset) = parse_swap_header(&text)?;
    if let Some(expected) = expected_canonical
        && recorded_target != expected
    {
        return Err(Errno::EINVAL);
    }
    let body = &text[body_offset..];
    let mut buf = TextBuffer::from_raw_str(body);
    buf.set_line_ending(line_ending);
    buf.mark_dirty();
    Ok(buf)
}

/// Remove any verified swap files owned by the current user for `target_path`.
pub fn remove_swap(target_path: &str) {
    let uid = getuid();
    for candidate in [swap_path_for(target_path), fallback_swap_path(target_path)] {
        if let Ok(meta) = fs::symlink_metadata(&candidate)
            && !meta.is_symlink()
            && meta.is_file()
            && meta.uid() == uid
        {
            let _ = fs::remove_file(&candidate);
        }
    }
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
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn atomic_save_preserves_crlf_and_missing_trailing_newline() {
        let dir = temp_dir("crlf");
        let file = path::join(&dir, "sample.txt");
        let buf = TextBuffer::from_raw_str("alpha\r\nbeta");
        let stamp = save_atomic(&file, &buf).expect("save");
        assert_eq!(stamp.size, 11);

        let raw = fs::read(&file).expect("read back");
        assert_eq!(raw, b"alpha\r\nbeta");

        let loaded = load_file(&file).expect("load");
        assert!(!loaded.is_new);
        assert!(!loaded.is_binary);
        assert_eq!(loaded.buffer.line_ending(), LineEnding::Crlf);
        assert_eq!(loaded.buffer.to_string_lf(), "alpha\nbeta");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_save_strips_setuid_and_rejects_non_regular_files() {
        let dir = temp_dir("mode");
        let file = path::join(&dir, "priv.txt");
        fs::write(&file, b"old\n").expect("seed");
        let _ = fs::set_permissions(&file, Permissions::from_mode(0o4755));

        let buf = TextBuffer::from_raw_str("new\n");
        let stamp = save_atomic(&file, &buf).expect("save");
        assert_eq!(stamp.mode & 0o7000, 0, "special mode bits must be stripped");
        assert_eq!(stamp.mode & 0o777, 0o755);

        // Directories must be refused by both load_file and save_atomic.
        assert_eq!(load_file(&dir).unwrap_err(), Errno::EISDIR);
        assert_eq!(save_atomic(&dir, &buf).unwrap_err(), Errno::EISDIR);

        // Special device files (e.g. /dev/null) must be refused.
        if fs::metadata("/dev/null").is_ok() {
            assert_eq!(load_file("/dev/null").unwrap_err(), Errno::EINVAL);
            assert_eq!(save_atomic("/dev/null", &buf).unwrap_err(), Errno::EINVAL);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn symlink_target_is_updated_without_replacing_link() {
        let dir = temp_dir("symlink");
        let real = path::join(&dir, "real.txt");
        let link = path::join(&dir, "link.txt");
        fs::write(&real, b"old\n").expect("write real");
        fs::symlink(&real, &link).expect("create symlink");

        let buf = TextBuffer::from_raw_str("updated\n");
        save_atomic(&link, &buf).expect("save via link");

        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"updated\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sudo_save_refuses_symlinks_and_handles_dash_filename() {
        let dir = temp_dir("sudo_safe");
        let helper = path::join(&dir, "mock_sudo.sh");
        fs::write(&helper, b"#!/bin/sh\nexec \"$@\"\n").expect("write helper");
        fs::set_permissions(&helper, Permissions::from_mode(0o755)).expect("chmod helper");

        let real = path::join(&dir, "real.txt");
        let link = path::join(&dir, "link.txt");
        fs::write(&real, b"original\n").expect("seed");
        fs::symlink(&real, &link).expect("symlink");

        let buf = TextBuffer::from_raw_str("replaced\n");
        assert_eq!(
            save_with_sudo(&helper, &link, &buf).unwrap_err(),
            Errno::ELOOP
        );
        assert_eq!(fs::read(&real).unwrap(), b"original\n");

        // Regular target succeeds atomically and preserves mode.
        fs::set_permissions(&real, Permissions::from_mode(0o640)).expect("chmod");
        let stamp = save_with_sudo(&helper, &real, &buf).expect("sudo save");
        assert_eq!(stamp.mode & 0o777, 0o640);
        assert_eq!(fs::read(&real).unwrap(), b"replaced\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_write_find_recover_and_hardening() {
        let dir = temp_dir("swap");
        let file = path::join(&dir, "work.rs");
        fs::write(&file, b"fn main() {}\n").expect("seed");
        let mut buf = TextBuffer::from_raw_str("fn main() {\n    println!(\"hi\");\n}\n");
        buf.set_line_ending(LineEnding::Crlf);

        let swp = write_swap(&file, &buf).unwrap();
        assert_eq!(find_swap(&file).as_deref(), Some(swp.as_str()));
        let recovered = read_swap_for(&swp, &file).unwrap();
        assert_eq!(recovered.to_string_lf(), buf.to_string_lf());
        assert_eq!(recovered.line_ending(), LineEnding::Crlf);
        assert!(recovered.is_modified());

        // Mismatched target path must be rejected.
        let other = path::join(&dir, "other.rs");
        assert!(read_swap_for(&swp, &other).is_err());

        // Group/world-readable swap file must be ignored by find_swap and refused by read_swap.
        fs::set_permissions(&swp, Permissions::from_mode(0o644)).expect("loosen mode");
        assert_eq!(find_swap(&file), None);
        assert_eq!(read_swap(&swp).unwrap_err(), Errno::EACCES);
        fs::set_permissions(&swp, Permissions::from_mode(0o600)).expect("restore mode");

        remove_swap(&file);
        assert_eq!(find_swap(&file), None);

        // Pre-planted symlink at the primary swap path must not be overwritten or read.
        let victim = path::join(&dir, "victim.txt");
        fs::write(&victim, b"untouched").expect("victim");
        let primary = swap_path_for(&file);
        fs::symlink(&victim, &primary).expect("plant swap symlink");
        assert_eq!(find_swap(&file), None);
        let fallback_written = write_swap(&file, &buf).expect("falls back to per-uid dir");
        assert_ne!(fallback_written, primary);
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
        assert_eq!(find_swap(&file).as_deref(), Some(fallback_written.as_str()));
        remove_swap(&file);
        let _ = fs::remove_file(&primary);
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");

        let _ = fs::remove_dir_all(&dir);
    }
}
