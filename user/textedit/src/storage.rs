//! Safe file loading, atomic saving, disk-change detection, and crash recovery.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use fe_ui::EditBuffer;
use fe_ulib::Errno;
use fe_ulib::env;
use fe_ulib::fs::{self, Permissions};
use fe_ulib::io::Write;
use fe_ulib::time;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Maximum single file size opened by `textedit` (32 MiB hard guard; 20 MB files supported).
pub const MAX_OPEN_BYTES: u64 = 32 * 1024 * 1024;

/// Text encoding detected on load and preserved on save.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    /// Standard UTF-8 without byte-order mark.
    #[default]
    Utf8,
    /// UTF-8 prefixed with `EF BB BF`.
    Utf8Bom,
    /// Single-byte ISO-8859-1 fallback for non-UTF-8 text files.
    Latin1,
}

impl Encoding {
    /// Short display label for the status bar.
    pub const fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 BOM",
            Encoding::Latin1 => "Latin-1",
        }
    }

    /// Stable identifier used in recovery headers.
    pub const fn code(self) -> &'static str {
        match self {
            Encoding::Utf8 => "utf8",
            Encoding::Utf8Bom => "utf8-bom",
            Encoding::Latin1 => "latin1",
        }
    }

    /// Parses an encoding code from a recovery header.
    pub fn from_code(s: &str) -> Self {
        match s {
            "utf8-bom" => Encoding::Utf8Bom,
            "latin1" => Encoding::Latin1,
            _ => Encoding::Utf8,
        }
    }
}

/// Line ending style detected on load and preserved on save.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    /// Unix LF (`\n`).
    #[default]
    Lf,
    /// Windows CRLF (`\r\n`).
    CrLf,
}

impl LineEnding {
    /// Short display label for the status bar.
    pub const fn name(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
        }
    }

    /// Toggles between LF and CRLF.
    pub const fn toggle(self) -> Self {
        match self {
            LineEnding::Lf => LineEnding::CrLf,
            LineEnding::CrLf => LineEnding::Lf,
        }
    }

    /// Stable code used in recovery headers.
    pub const fn code(self) -> &'static str {
        match self {
            LineEnding::Lf => "lf",
            LineEnding::CrLf => "crlf",
        }
    }

    /// Parses a line-ending code from a recovery header.
    pub fn from_code(s: &str) -> Self {
        match s {
            "crlf" => LineEnding::CrLf,
            _ => LineEnding::Lf,
        }
    }
}

/// Lightweight on-disk snapshot for external-modification detection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskStamp {
    /// File length in bytes.
    pub size: u64,
    /// Last modification timestamp in whole seconds since epoch.
    pub mtime_sec: i64,
    /// Sub-second nanoseconds of last modification timestamp.
    pub mtime_nsec: u32,
    /// File mode permission bits.
    pub mode: u32,
}

/// Decoded file contents plus metadata ready to populate a document tab.
#[derive(Clone, Debug)]
pub struct LoadedFile {
    /// Canonical or supplied path.
    pub path: String,
    /// Normalized LF UTF-8 text ready for [`EditBuffer`].
    pub text: String,
    /// Detected file encoding.
    pub encoding: Encoding,
    /// Detected line ending style.
    pub line_ending: LineEnding,
    /// True if the original file had no trailing newline.
    pub missing_trailing_newline: bool,
    /// On-disk size and mtime recorded at load time.
    pub stamp: DiskStamp,
    /// True when the file cannot be written by the current user.
    pub read_only_hint: bool,
}

/// Reads metadata for `path` to track external modifications on disk.
fn extract_mtime(meta: &fs::Metadata) -> (i64, u32) {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(time::UNIX_EPOCH).ok())
        .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
        .unwrap_or((0, 0))
}

/// Reads metadata for `path` to track external modifications on disk.
pub fn stat_disk(path: &str) -> Option<DiskStamp> {
    let meta = fs::metadata(path).ok()?;
    let (mtime_sec, mtime_nsec) = extract_mtime(&meta);
    Some(DiskStamp {
        size: meta.len(),
        mtime_sec,
        mtime_nsec,
        mode: meta.mode() & 0o7777,
    })
}

/// Decodes raw bytes into LF-normalized UTF-8 text, detecting encoding and line endings.
pub fn decode_bytes(raw: &[u8]) -> (String, Encoding, LineEnding) {
    let (encoding, body) = if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        if let Ok(s) = core::str::from_utf8(&raw[3..]) {
            (Encoding::Utf8Bom, String::from(s))
        } else {
            (Encoding::Latin1, decode_latin1(raw))
        }
    } else if let Ok(s) = core::str::from_utf8(raw) {
        (Encoding::Utf8, String::from(s))
    } else {
        (Encoding::Latin1, decode_latin1(raw))
    };

    let mut crlf_count = 0usize;
    let mut lf_only_count = 0usize;
    let bytes = body.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'\n' {
            if i > 0 && bytes[i - 1] == b'\r' {
                crlf_count += 1;
            } else {
                lf_only_count += 1;
            }
        }
    }
    let line_ending = if crlf_count > 0 && crlf_count >= lf_only_count {
        LineEnding::CrLf
    } else {
        LineEnding::Lf
    };

    let normalized = if crlf_count > 0 {
        let mut out = String::with_capacity(body.len());
        let mut prev_cr = false;
        for ch in body.chars() {
            if ch == '\r' {
                if prev_cr {
                    out.push('\r');
                }
                prev_cr = true;
            } else if ch == '\n' {
                prev_cr = false;
                out.push('\n');
            } else {
                if prev_cr {
                    out.push('\r');
                    prev_cr = false;
                }
                out.push(ch);
            }
        }
        if prev_cr {
            out.push('\r');
        }
        out
    } else {
        body
    };

    (normalized, encoding, line_ending)
}

fn decode_latin1(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw {
        out.push(b as char);
    }
    out
}

/// Loads a text file from disk into a [`LoadedFile`].
pub fn load_file(path: &str) -> Result<LoadedFile, String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("Could not open '{path}': {}", friendly_errno(e)))?;
    if meta.is_dir() {
        return Err(format!("'{path}' is a folder, not a text file."));
    }
    if meta.len() > MAX_OPEN_BYTES {
        return Err(format!(
            "'{path}' is too large to open ({} MiB; limit is {} MiB).",
            meta.len() / (1024 * 1024),
            MAX_OPEN_BYTES / (1024 * 1024)
        ));
    }
    let raw =
        fs::read(path).map_err(|e| format!("Could not read '{path}': {}", friendly_errno(e)))?;
    let (text, encoding, line_ending) = decode_bytes(&raw);
    let missing_trailing_newline = !text.is_empty() && !text.ends_with('\n');
    let mode = meta.mode() & 0o7777;
    let read_only_hint = (mode & 0o222) == 0;
    Ok(LoadedFile {
        path: String::from(path),
        text,
        encoding,
        line_ending,
        missing_trailing_newline,
        stamp: {
            let (mtime_sec, mtime_nsec) = extract_mtime(&meta);
            DiskStamp {
                size: meta.len(),
                mtime_sec,
                mtime_nsec,
                mode,
            }
        },
        read_only_hint,
    })
}

/// Atomically saves `buffer` to `path` using a sibling temp file, sync, and rename.
///
/// Streams chunks directly via [`EditBuffer::for_each_chunk_in_range`] so saving a
/// 20 MB file never duplicates the full document in memory.
pub fn atomic_save_buffer(
    path: &str,
    buffer: &EditBuffer,
    encoding: Encoding,
    line_ending: LineEnding,
) -> Result<DiskStamp, String> {
    if path.is_empty() {
        return Err(String::from("No file name specified."));
    }
    let resolved = resolve_symlink_target(path)?;
    let target_path = resolved.as_str();
    let (parent, leaf) = match target_path.rsplit_once('/') {
        Some((p, n)) => (if p.is_empty() { "/" } else { p }, n),
        None => (".", target_path),
    };
    if leaf.is_empty() || leaf == "." || leaf == ".." {
        return Err(format!("'{path}' is not a valid file path."));
    }
    let existing_mode = fs::metadata(target_path).ok().map(|m| m.mode() & 0o0777);
    let create_mode = existing_mode.unwrap_or(0o644);
    let pid = fe_ulib::process::id();
    let mut created: Option<(String, fs::File)> = None;
    for _ in 0..64 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = if parent == "/" {
            format!("/.{leaf}.textedit.tmp.{pid}.{seq}")
        } else {
            format!("{parent}/.{leaf}.textedit.tmp.{pid}.{seq}")
        };
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(create_mode)
            .open(&candidate)
        {
            Ok(f) => {
                created = Some((candidate, f));
                break;
            }
            Err(Errno::EEXIST) => continue,
            Err(e) => {
                return Err(format!(
                    "Could not create temp file for '{path}': {}",
                    friendly_errno(e)
                ));
            }
        }
    }
    let Some((tmp_path, mut f)) = created else {
        return Err(format!(
            "Could not allocate a unique temp file for '{path}'."
        ));
    };

    let mut expected_bytes = 0u64;
    let write_res: Result<(), String> = (|| {
        if encoding == Encoding::Utf8Bom {
            f.write_all(&[0xEF, 0xBB, 0xBF])
                .map_err(|e| format!("Could not write BOM to '{path}': {}", friendly_errno(e)))?;
            expected_bytes += 3;
        }
        let mut chunk_err: Option<String> = None;
        let mut out_buf: Vec<u8> = Vec::new();
        buffer.for_each_chunk_in_range(0..buffer.len_bytes(), |chunk| {
            if chunk_err.is_some() {
                return;
            }
            out_buf.clear();
            encode_chunk(chunk, encoding, line_ending, &mut out_buf);
            if let Err(e) = f.write_all(&out_buf) {
                chunk_err = Some(format!(
                    "Could not write data to '{path}': {}",
                    friendly_errno(e)
                ));
            } else {
                expected_bytes += out_buf.len() as u64;
            }
        });
        if let Some(err) = chunk_err {
            return Err(err);
        }
        f.sync_all()
            .map_err(|e| format!("Could not flush '{path}' to disk: {}", friendly_errno(e)))?;
        Ok(())
    })();

    drop(f);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    // Verify temporary file size before replacing the target.
    match fs::metadata(&tmp_path) {
        Ok(m) if m.len() == expected_bytes => {}
        Ok(m) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "Save verification failed for '{path}' (wrote {} of {} bytes).",
                m.len(),
                expected_bytes
            ));
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "Could not verify saved file '{path}': {}",
                friendly_errno(e)
            ));
        }
    }

    if let Some(mode) = existing_mode {
        let _ = fs::set_permissions(&tmp_path, Permissions::from_mode(mode));
    }

    if let Err(e) = fs::rename(&tmp_path, target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Could not finalize save to '{path}': {}",
            friendly_errno(e)
        ));
    }

    if let Ok(dir_f) = fs::OpenOptions::new().read(true).open(parent) {
        let _ = dir_f.sync_all();
    }

    Ok(stat_disk(target_path).unwrap_or(DiskStamp {
        size: expected_bytes,
        mtime_sec: 0,
        mtime_nsec: 0,
        mode: existing_mode.unwrap_or(0o644),
    }))
}

fn resolve_symlink_target(path: &str) -> Result<String, String> {
    let mut current = String::from(path);
    for _ in 0..16 {
        let Ok(meta) = fs::symlink_metadata(&current) else {
            return Ok(current);
        };
        if !meta.is_symlink() {
            return Ok(current);
        }
        let link = fs::read_link(&current).map_err(|e| {
            format!(
                "Could not resolve symlink '{current}': {}",
                friendly_errno(e)
            )
        })?;
        if link.starts_with('/') {
            current = link;
        } else {
            let parent = match current.rsplit_once('/') {
                Some(("", _)) => "/",
                Some((p, _)) => p,
                None => ".",
            };
            current = if parent == "/" {
                format!("/{link}")
            } else {
                format!("{parent}/{link}")
            };
        }
    }
    Err(format!("Too many levels of symbolic links for '{path}'."))
}

fn escape_header_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'%' => out.push_str("%25"),
            b'\n' => out.push_str("%0A"),
            b'\r' => out.push_str("%0D"),
            _ => out.push(b as char),
        }
    }
    out
}

fn unescape_header_value(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn encode_chunk(chunk: &str, encoding: Encoding, line_ending: LineEnding, out: &mut Vec<u8>) {
    match (encoding, line_ending) {
        (Encoding::Utf8 | Encoding::Utf8Bom, LineEnding::Lf) => {
            out.extend_from_slice(chunk.as_bytes());
        }
        (Encoding::Utf8 | Encoding::Utf8Bom, LineEnding::CrLf) => {
            out.reserve(chunk.len() + chunk.len() / 16);
            for &b in chunk.as_bytes() {
                if b == b'\n' {
                    out.push(b'\r');
                }
                out.push(b);
            }
        }
        (Encoding::Latin1, LineEnding::Lf) => {
            out.reserve(chunk.len());
            for ch in chunk.chars() {
                let code = ch as u32;
                out.push(if code <= 0xFF { code as u8 } else { b'?' });
            }
        }
        (Encoding::Latin1, LineEnding::CrLf) => {
            out.reserve(chunk.len() + chunk.len() / 16);
            for ch in chunk.chars() {
                if ch == '\n' {
                    out.push(b'\r');
                    out.push(b'\n');
                } else {
                    let code = ch as u32;
                    out.push(if code <= 0xFF { code as u8 } else { b'?' });
                }
            }
        }
    }
}

/// Crash-recovery snapshot stored under `~/.local/share/textedit/recovery/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryEntry {
    /// Path to the recovery file itself.
    pub recovery_path: String,
    /// Original document path (or empty for an untitled tab).
    pub original_path: Option<String>,
    /// Display title at the time of snapshot.
    pub title: String,
    /// Encoding stored in the snapshot header.
    pub encoding: Encoding,
    /// Line ending stored in the snapshot header.
    pub line_ending: LineEnding,
    /// Monotonic/wall timestamp string or epoch seconds.
    pub saved_at_sec: i64,
    /// Recovered UTF-8 LF-normalized text body.
    pub text: String,
}

/// Returns the default crash-recovery directory `~/.local/share/textedit/recovery`.
pub fn default_recovery_dir() -> Option<String> {
    let home = env::var("HOME").ok()?;
    if home.is_empty() {
        return None;
    }
    let trimmed = home.trim_end_matches('/');
    Some(format!("{trimmed}/.local/share/textedit/recovery"))
}

/// Computes a deterministic recovery filename inside `recovery_dir` for a tab or path.
pub fn recovery_file_path(recovery_dir: &str, key: &str) -> String {
    // 64-bit FNV-1a hash of the key to avoid path-separator issues.
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in key.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let dir = recovery_dir.trim_end_matches('/');
    format!("{dir}/doc_{hash:016x}.rec")
}

/// Writes an atomic crash-recovery snapshot of `buffer`.
pub fn write_recovery_snapshot(
    recovery_dir: &str,
    recovery_key: &str,
    original_path: Option<&str>,
    title: &str,
    encoding: Encoding,
    line_ending: LineEnding,
    buffer: &EditBuffer,
) -> Result<String, String> {
    fs::create_dir_all(recovery_dir)
        .map_err(|e| format!("Could not create recovery folder: {}", friendly_errno(e)))?;
    let target = recovery_file_path(recovery_dir, recovery_key);
    let pid = fe_ulib::process::id();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = format!("{target}.tmp.{pid}.{seq}");
    let now_sec = time::SystemTime::now()
        .duration_since(time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let header = format!(
        "FERRITE-TEXTEDIT-RECOVERY-V1\npath={}\ntitle={}\nencoding={}\nline_ending={}\nsaved_at={}\n---\n",
        escape_header_value(original_path.unwrap_or("")),
        escape_header_value(title),
        encoding.code(),
        line_ending.code(),
        now_sec,
    );

    let res: Result<(), String> = (|| {
        let mut f = fs::File::create(&tmp)
            .map_err(|e| format!("Could not create recovery temp file: {}", friendly_errno(e)))?;
        f.write_all(header.as_bytes())
            .map_err(|e| format!("Could not write recovery header: {}", friendly_errno(e)))?;
        let mut chunk_err: Option<String> = None;
        buffer.for_each_chunk_in_range(0..buffer.len_bytes(), |chunk| {
            if chunk_err.is_none()
                && let Err(e) = f.write_all(chunk.as_bytes())
            {
                chunk_err = Some(format!(
                    "Could not write recovery body: {}",
                    friendly_errno(e)
                ));
            }
        });
        if let Some(err) = chunk_err {
            return Err(err);
        }
        let _ = f.sync_all();
        Ok(())
    })();

    if let Err(err) = res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!(
            "Could not finalize recovery snapshot: {}",
            friendly_errno(e)
        )
    })?;
    Ok(target)
}

/// Removes a recovery file if present.
pub fn remove_recovery_snapshot(recovery_path: &str) {
    if !recovery_path.is_empty() {
        let _ = fs::remove_file(recovery_path);
    }
}

/// Scans `recovery_dir` and returns all valid crash-recovery snapshots.
pub fn scan_recovery_dir(recovery_dir: &str) -> Vec<RecoveryEntry> {
    let mut entries = Vec::new();
    let Ok(iter) = fs::read_dir(recovery_dir) else {
        return entries;
    };
    let dir = recovery_dir.trim_end_matches('/');
    for item in iter.flatten() {
        let name = item.file_name();
        if !name.ends_with(".rec") {
            continue;
        }
        let full = format!("{dir}/{name}");
        if let Ok(entry) = parse_recovery_file(&full) {
            entries.push(entry);
        }
    }
    entries.sort_by_key(|a| core::cmp::Reverse(a.saved_at_sec));
    entries
}

/// Parses a single recovery snapshot file from disk.
pub fn parse_recovery_file(recovery_path: &str) -> Result<RecoveryEntry, String> {
    let meta = fs::metadata(recovery_path)
        .map_err(|e| format!("Could not inspect recovery file: {}", friendly_errno(e)))?;
    if meta.len() > MAX_OPEN_BYTES + 4096 {
        return Err(String::from(
            "Recovery file exceeds maximum open size limit",
        ));
    }
    let raw = fs::read_to_string(recovery_path)
        .map_err(|e| format!("Could not read recovery file: {}", friendly_errno(e)))?;
    let Some((header, body)) = raw.split_once("\n---\n") else {
        return Err(String::from("Invalid recovery file format"));
    };
    let mut lines = header.lines();
    if lines.next() != Some("FERRITE-TEXTEDIT-RECOVERY-V1") {
        return Err(String::from("Unsupported recovery header"));
    }
    let mut original_path = None;
    let mut title = String::from("Recovered");
    let mut encoding = Encoding::Utf8;
    let mut line_ending = LineEnding::Lf;
    let mut saved_at_sec = 0i64;
    for line in lines {
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "path" if !v.is_empty() => original_path = Some(unescape_header_value(v)),
                "title" if !v.is_empty() => title = unescape_header_value(v),
                "encoding" => encoding = Encoding::from_code(v),
                "line_ending" => line_ending = LineEnding::from_code(v),
                "saved_at" => saved_at_sec = v.parse::<i64>().unwrap_or(0),
                _ => {}
            }
        }
    }
    Ok(RecoveryEntry {
        recovery_path: String::from(recovery_path),
        original_path,
        title,
        encoding,
        line_ending,
        saved_at_sec,
        text: String::from(body),
    })
}

/// Turns an [`fe_ulib::Errno`] into a plain-language explanation.
pub fn friendly_errno(err: Errno) -> &'static str {
    match err {
        Errno::ENOENT => "The file or folder could not be found.",
        Errno::EACCES | Errno::EPERM => "Permission was denied.",
        Errno::EISDIR => "The path refers to a folder, not a file.",
        Errno::ENOTDIR => "Part of the path is not a folder.",
        Errno::ENOSPC => "There is not enough free space on the disk.",
        Errno::EROFS => "The disk is mounted read-only.",
        Errno::EEXIST => "A file with that name already exists.",
        Errno::ENAMETOOLONG => "The file name or path is too long.",
        _ => "An input/output error occurred.",
    }
}
