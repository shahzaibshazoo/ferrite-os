//! Dedicated, data-safe file operations and background task manager.
//!
//! Safety guarantees:
//! - Copies stream into a sibling temporary file, call `sync_data`, verify both
//!   written byte count and target metadata size against the source, restore
//!   permissions and timestamps, and atomically rename into place.
//! - Moves try atomic `rename` first and fall back to verified copy-then-delete
//!   across filesystems (`EXDEV`), deleting the source only after the entire
//!   destination tree is verified intact.
//! - Recursive operations inspect `symlink_metadata` so symlinks are copied or
//!   deleted as links rather than traversed into external targets or cycles.
//! - Trash follows the standard `~/.local/share/Trash/{files,info}` layout with
//!   `.trashinfo` metadata for reliable restore.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use fe_abi::errno::Errno;
use fe_ui::Proxy;
use fe_ulib::fs::{self, File, OpenOptions, Permissions};
use fe_ulib::io::{Read, Write};
use fe_ulib::path;
use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::thread;
use fe_ulib::time::{SystemTime, UNIX_EPOCH};

/// Chunk size used for verified streaming copies (64 KiB).
const COPY_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum size of a `.trashinfo` file we read from disk (16 KiB).
const MAX_TRASHINFO_BYTES: usize = 16 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
static CONFLICT_SEQ: AtomicU64 = AtomicU64::new(1);

/// High-level category of a file operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    /// Copy one or more entries into a destination folder.
    Copy,
    /// Move one or more entries into a destination folder.
    Move,
    /// Duplicate entries in their containing folder.
    Duplicate,
    /// Move entries into `~/.local/share/Trash`.
    Trash,
    /// Restore entries from Trash back to their recorded paths.
    Restore,
    /// Permanently delete entries from disk.
    PermanentDelete,
    /// Permanently delete selected entries from Trash.
    TrashDelete,
    /// Permanently remove all entries in Trash.
    EmptyTrash,
}

impl OpKind {
    /// Human-readable action label for progress headers and status text.
    pub const fn verb(self) -> &'static str {
        match self {
            OpKind::Copy => "Copying",
            OpKind::Move => "Moving",
            OpKind::Duplicate => "Duplicating",
            OpKind::Trash => "Moving to Trash",
            OpKind::Restore => "Restoring from Trash",
            OpKind::PermanentDelete => "Deleting permanently",
            OpKind::TrashDelete => "Deleting from Trash",
            OpKind::EmptyTrash => "Emptying Trash",
        }
    }

    /// Past-tense summary verb.
    pub const fn past_verb(self) -> &'static str {
        match self {
            OpKind::Copy => "Copied",
            OpKind::Move => "Moved",
            OpKind::Duplicate => "Duplicated",
            OpKind::Trash => "Moved to Trash",
            OpKind::Restore => "Restored",
            OpKind::PermanentDelete => "Deleted permanently",
            OpKind::TrashDelete => "Deleted from Trash",
            OpKind::EmptyTrash => "Emptied Trash",
        }
    }
}

/// Resolution chosen by the user when a destination path already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    /// Overwrite the existing destination entry.
    Replace,
    /// Keep the existing entry and pick a unique name for the incoming one.
    KeepBoth,
    /// Leave the existing entry untouched and skip the incoming one.
    Skip,
}

/// Interactive conflict question surfaced by a running background operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictPrompt {
    /// Unique identifier for this prompt so stale UI clicks cannot answer a newer conflict.
    pub conflict_id: u64,
    /// Source path being copied, moved, or restored.
    pub source_path: String,
    /// Existing destination path that collides.
    pub dest_path: String,
    /// True if the existing destination is a directory.
    pub dest_is_dir: bool,
    /// Size of the source entry in bytes (0 for directories/symlinks).
    pub source_size: u64,
    /// Size of the existing destination entry in bytes.
    pub dest_size: u64,
    /// Number of remaining top-level items in this batch (for "Apply to all").
    pub remaining_items: usize,
}

/// Snapshot of the current or most recent background file operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpProgress {
    /// Monotonic job identifier.
    pub job_id: u64,
    /// Active or last-completed operation kind.
    pub kind: OpKind,
    /// True while the worker thread is still running.
    pub running: bool,
    /// True after the user requested cancellation.
    pub cancel_requested: bool,
    /// Top-level or leaf items completed so far.
    pub items_done: usize,
    /// Total planned items.
    pub items_total: usize,
    /// Bytes copied so far (for copy/duplicate/cross-device move).
    pub bytes_done: u64,
    /// Planned bytes to copy.
    pub bytes_total: u64,
    /// Name of the item currently being processed.
    pub current_item: String,
    /// Pending conflict prompt awaiting a user choice.
    pub conflict: Option<ConflictPrompt>,
    /// Plain-language summary once finished.
    pub summary: Option<String>,
    /// Plain-language error message if the operation failed or partially failed.
    pub error: Option<String>,
    /// True when the operation finished cleanly (not cancelled and no errors).
    pub succeeded: bool,
}

impl Default for OpProgress {
    fn default() -> OpProgress {
        OpProgress {
            job_id: 0,
            kind: OpKind::Copy,
            running: false,
            cancel_requested: false,
            items_done: 0,
            items_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            current_item: String::new(),
            conflict: None,
            summary: None,
            error: None,
            succeeded: false,
        }
    }
}

impl OpProgress {
    /// Progress fraction in `0.0..=1.0` for UI progress bars.
    pub fn fraction(&self) -> f32 {
        if self.bytes_total > 0 {
            (self.bytes_done as f64 / self.bytes_total as f64).clamp(0.0, 1.0) as f32
        } else if self.items_total > 0 {
            (self.items_done as f64 / self.items_total as f64).clamp(0.0, 1.0) as f32
        } else if self.running {
            0.0
        } else {
            1.0
        }
    }
}

/// Entry stored inside the XDG Trash (`<trash_root>/files/<trash_name>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashEntry {
    /// Entry name inside `files/` (also stem of `info/<trash_name>.trashinfo`).
    pub trash_name: String,
    /// Full path inside `files/`.
    pub trashed_path: String,
    /// Original path decoded from `.trashinfo`, if present.
    pub original_path: Option<String>,
    /// Deletion timestamp (`YYYY-MM-DDTHH:MM:SS`) from `.trashinfo`, if present.
    pub deletion_date: Option<String>,
}

/// Result of a file operation with a plain-language error string.
pub type OpResult<T> = core::result::Result<T, String>;

/// Translates an [`Errno`] into plain, actionable wording.
pub fn explain_errno(errno: Errno) -> &'static str {
    match errno {
        Errno::ENOENT => "The file or folder could not be found.",
        Errno::EACCES | Errno::EPERM => {
            "Permission denied. You do not have access to change this item."
        }
        Errno::EEXIST => "An item with that name already exists.",
        Errno::ENOSPC => "There is not enough free space left on this disk.",
        Errno::EROFS => "This disk is mounted read-only and cannot be modified.",
        Errno::ENOTEMPTY => "The folder is not empty.",
        Errno::EISDIR => "Expected a file, but found a folder.",
        Errno::ENOTDIR => "A part of the path is not a folder.",
        Errno::EXDEV => "Cannot rename directly across different disks.",
        Errno::ENAMETOOLONG => "The file name or path is too long.",
        Errno::EBUSY => "The item is currently in use.",
        Errno::EINVAL => "The requested path or name is not valid.",
        _ => errno.message(),
    }
}

/// Formats an operation failure with the offending path and plain-word reason.
pub fn format_op_error(action: &str, target: &str, errno: Errno) -> String {
    format!("Could not {action} '{target}': {}", explain_errno(errno))
}

/// Validates a single directory entry name (no slashes, NULs, `.` or `..`, max 255 bytes).
pub fn validate_entry_name(name: &str) -> OpResult<&str> {
    if name.is_empty() {
        return Err(String::from("Please enter a name."));
    }
    if name == "." || name == ".." {
        return Err(String::from("The names '.' and '..' are reserved."));
    }
    if name.contains('/') || name.contains('\0') {
        return Err(String::from(
            "Names cannot contain '/' or control characters.",
        ));
    }
    if name.len() > fe_abi::fs::NAME_MAX {
        return Err(String::from("That name is too long (maximum 255 bytes)."));
    }
    Ok(name)
}

/// Returns true if `candidate` is equal to `ancestor` or nested inside `ancestor`.
pub fn is_same_or_descendant(ancestor: &str, candidate: &str) -> bool {
    let a = path::normalize(ancestor);
    let c = path::normalize(candidate);
    if a == c {
        return true;
    }
    if a == "/" {
        return c.starts_with('/');
    }
    c.len() > a.len() && c.starts_with(a.as_str()) && c.as_bytes()[a.len()] == b'/'
}

/// Splits a filename into `(stem, dot_ext)` preserving leading dots on hidden files.
pub fn split_name_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    let search_start = usize::from(name.starts_with('.'));
    if let Some(rel_dot) = name[search_start..].rfind('.') {
        let dot_idx = search_start + rel_dot;
        if dot_idx > search_start {
            return (&name[..dot_idx], &name[dot_idx..]);
        }
    }
    (name, "")
}

/// Computes a non-colliding sibling path in `dir` for "Keep both" or Duplicate.
pub fn unique_dest_path(dir: &str, base_name: &str, is_dir: bool, copy_style: bool) -> String {
    let direct = path::join(dir, base_name);
    if !copy_style && fs::symlink_metadata(&direct).is_err() {
        return direct;
    }
    let (stem, ext) = split_name_ext(base_name, is_dir);
    for n in 1u32..100_000 {
        let candidate_name = if copy_style {
            if n == 1 {
                format!("{stem} (copy){ext}")
            } else {
                format!("{stem} (copy {n}){ext}")
            }
        } else if n == 1 {
            format!("{stem} (2){ext}")
        } else {
            format!("{stem} ({}){ext}", n + 1)
        };
        let candidate = path::join(dir, &candidate_name);
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    path::join(dir, &format!("{stem}-{seq}{ext}"))
}

/// Creates a new folder inside `parent_dir` after validating the name.
pub fn create_folder(parent_dir: &str, name: &str) -> OpResult<String> {
    let clean = validate_entry_name(name.trim())?;
    let target = path::join(parent_dir, clean);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(format!(
            "An item named '{clean}' already exists in this folder."
        ));
    }
    fs::create_dir(&target).map_err(|e| format_op_error("create folder", clean, e))?;
    Ok(target)
}

/// Creates a new empty file inside `parent_dir` with mode `0o644`.
pub fn create_empty_file(parent_dir: &str, name: &str) -> OpResult<String> {
    let clean = validate_entry_name(name.trim())?;
    let target = path::join(parent_dir, clean);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&target)
        .map_err(|e| format_op_error("create file", clean, e))?;
    Ok(target)
}

/// Renames `old_name` inside `parent_dir` to `new_name`, refusing silent overwrites.
pub fn rename_entry(parent_dir: &str, old_name: &str, new_name: &str) -> OpResult<String> {
    let clean_old = validate_entry_name(old_name)?;
    let clean = validate_entry_name(new_name.trim())?;
    let src = path::join(parent_dir, clean_old);
    let dst = path::join(parent_dir, clean);
    if src == dst {
        return Ok(dst);
    }
    if fs::symlink_metadata(&dst).is_ok() {
        return Err(format!(
            "An item named '{clean}' already exists in this folder."
        ));
    }
    fs::rename(&src, &dst).map_err(|e| format_op_error("rename", old_name, e))?;
    Ok(dst)
}

/// Updates the permission mode bits (`0o7777` mask) on `target_path`.
pub fn set_entry_mode(target_path: &str, mode: u32) -> OpResult<()> {
    let masked = mode & 0o7777;
    fs::set_permissions(target_path, Permissions::from_mode(masked))
        .map_err(|e| format_op_error("change permissions on", target_path, e))
}

/// Resolves the default XDG Trash root (`~/.local/share/Trash`) for a given `home` directory.
pub fn default_trash_root(home: &str) -> String {
    let local = path::join(home, ".local");
    let share = path::join(&local, "share");
    path::join(&share, "Trash")
}

/// Ensures `<trash_root>/files` and `<trash_root>/info` exist.
pub fn ensure_trash_dirs(trash_root: &str) -> OpResult<(String, String)> {
    let files_dir = path::join(trash_root, "files");
    let info_dir = path::join(trash_root, "info");
    fs::create_dir_all(&files_dir)
        .map_err(|e| format_op_error("prepare Trash files folder", &files_dir, e))?;
    fs::create_dir_all(&info_dir)
        .map_err(|e| format_op_error("prepare Trash info folder", &info_dir, e))?;
    Ok((files_dir, info_dir))
}

/// Copies a single regular file safely: temp file -> chunked write -> `sync_data` ->
/// exact size check -> restore mode & times -> atomic rename into `dst`.
pub fn copy_file_verified(
    src: &str,
    dst: &str,
    cancel: &AtomicBool,
    mut on_bytes: impl FnMut(u64),
) -> OpResult<u64> {
    if cancel.load(Ordering::Acquire) {
        return Err(String::from("Operation cancelled."));
    }
    let src_meta = fs::symlink_metadata(src).map_err(|e| format_op_error("read", src, e))?;
    if !src_meta.is_file() {
        return Err(format!("'{src}' is not a regular file."));
    }
    let expected_size = src_meta.len();
    let mode = src_meta.mode() & 0o0777;
    let atime = src_meta.accessed().ok();
    let mtime = src_meta.modified().ok();

    let parent = path::parent(dst).filter(|p| !p.is_empty()).unwrap_or(".");
    let (tmp_path, mut tmp_file) = create_sibling_temp(parent, mode & 0o777)?;

    let copy_outcome = (|| -> OpResult<u64> {
        let mut reader = File::open(src).map_err(|e| format_op_error("open", src, e))?;
        let mut buf = vec![0u8; COPY_CHUNK_BYTES];
        let mut total_written: u64 = 0;

        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(String::from("Operation cancelled."));
            }
            let n = reader
                .read(&mut buf)
                .map_err(|e| format_op_error("read", src, e))?;
            if n == 0 {
                break;
            }
            tmp_file
                .write_all(&buf[..n])
                .map_err(|e| format_op_error("write", dst, e))?;
            total_written = total_written.saturating_add(n as u64);
            on_bytes(n as u64);
        }

        tmp_file
            .sync_data()
            .map_err(|e| format_op_error("sync", dst, e))?;

        let written_meta = tmp_file
            .metadata()
            .map_err(|e| format_op_error("verify size of", dst, e))?;
        if total_written != expected_size || written_meta.len() != expected_size {
            return Err(format!(
                "Size verification failed for '{dst}': expected {expected_size} bytes, wrote {} bytes.",
                written_meta.len()
            ));
        }
        Ok(total_written)
    })();

    drop(tmp_file);

    let written = match copy_outcome {
        Ok(n) => n,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    };

    // Apply original permissions and timestamps before exposing the final file name.
    let _ = fs::set_permissions(&tmp_path, Permissions::from_mode(mode));
    let _ = fs::set_times(&tmp_path, atime, mtime);

    // Double-check on-disk size before atomic rename.
    let final_check = fs::symlink_metadata(&tmp_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format_op_error("verify", dst, e)
    })?;
    if final_check.len() != expected_size {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Size verification failed before finishing '{dst}' (expected {expected_size}, found {}).",
            final_check.len()
        ));
    }

    if let Err(e) = fs::rename(&tmp_path, dst) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format_op_error("save", dst, e));
    }

    Ok(written)
}

/// Moves an existing destination entry aside to a collision-free sibling backup path.
fn stage_backup_aside(dst: &str) -> OpResult<String> {
    let parent = path::parent(dst).filter(|p| !p.is_empty()).unwrap_or(".");
    for _ in 0..1024 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let bak = path::join(parent, &format!(".files-replace-backup-{seq}.tmp"));
        if fs::symlink_metadata(&bak).is_ok() {
            continue;
        }
        match fs::rename(dst, &bak) {
            Ok(()) => return Ok(bak),
            Err(Errno::EEXIST) | Err(Errno::ENOTEMPTY) => continue,
            Err(e) => return Err(format_op_error("stage replacement for", dst, e)),
        }
    }
    Err(format!(
        "Could not allocate a backup slot to replace '{dst}'."
    ))
}

/// Copies a symlink without dereferencing its target, replacing an existing entry atomically
/// (or via staged backup when replacing a directory) so failures never leave `dst` missing.
pub fn copy_symlink_safe(src: &str, dst: &str, replace_existing: bool) -> OpResult<()> {
    let target = fs::read_link(src).map_err(|e| format_op_error("read link", src, e))?;
    match fs::symlink_metadata(dst) {
        Err(_) => fs::symlink(&target, dst).map_err(|e| format_op_error("create link", dst, e)),
        Ok(existing) => {
            if !replace_existing {
                return Err(format!("Destination '{dst}' already exists."));
            }
            if !existing.is_dir() {
                let parent = path::parent(dst).filter(|p| !p.is_empty()).unwrap_or(".");
                for _ in 0..1024 {
                    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                    let tmp = path::join(parent, &format!(".files-link-{seq}.tmp"));
                    match fs::symlink(&target, &tmp) {
                        Ok(()) => {
                            if let Err(e) = fs::rename(&tmp, dst) {
                                let _ = fs::remove_file(&tmp);
                                return Err(format_op_error("replace link", dst, e));
                            }
                            return Ok(());
                        }
                        Err(Errno::EEXIST) => continue,
                        Err(e) => return Err(format_op_error("create link", dst, e)),
                    }
                }
                return Err(format!(
                    "Could not allocate a temporary link in '{parent}'."
                ));
            }
            let bak = stage_backup_aside(dst)?;
            match fs::symlink(&target, dst) {
                Ok(()) => {
                    let _ = remove_entry_recursive(&bak, &AtomicBool::new(false));
                    Ok(())
                }
                Err(e) => {
                    let _ = fs::rename(&bak, dst);
                    Err(format_op_error("create link", dst, e))
                }
            }
        }
    }
}

/// Recursively copies a file, symlink, or directory tree while verifying every
/// file's size and preserving permissions and timestamps without losing an existing
/// destination on failure or cancellation.
pub fn copy_entry_verified(
    src: &str,
    dst: &str,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
    on_item: &mut dyn FnMut(&str),
) -> OpResult<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(String::from("Operation cancelled."));
    }
    let meta = fs::symlink_metadata(src).map_err(|e| format_op_error("inspect", src, e))?;
    if meta.is_symlink() {
        on_item(path::file_name(src).unwrap_or(src));
        return copy_symlink_safe(src, dst, true);
    }
    if meta.is_file() {
        on_item(path::file_name(src).unwrap_or(src));
        // If replacing an existing directory with a regular file, stage the directory aside first
        // so failure or cancellation restores the original directory intact.
        let staged_dir = match fs::symlink_metadata(dst) {
            Ok(existing) if existing.is_dir() => Some(stage_backup_aside(dst)?),
            _ => None,
        };
        let res = copy_file_verified(src, dst, cancel, &mut *on_bytes);
        match res {
            Ok(_) => {
                if let Some(bak) = staged_dir {
                    let _ = remove_entry_recursive(&bak, &AtomicBool::new(false));
                }
                return Ok(());
            }
            Err(err) => {
                if let Some(bak) = staged_dir {
                    let _ = remove_entry_recursive(dst, &AtomicBool::new(false));
                    let _ = fs::rename(&bak, dst);
                }
                return Err(err);
            }
        }
    }
    if !meta.is_dir() {
        return Err(format!("Cannot copy special file '{src}'."));
    }
    if is_same_or_descendant(src, dst) {
        return Err(format!("Cannot copy folder '{src}' into itself."));
    }

    let dir_mode = meta.mode() & 0o0777;
    let dir_atime = meta.accessed().ok();
    let dir_mtime = meta.modified().ok();

    let mut staged_non_dir: Option<String> = None;
    let created_dst_dir = if let Ok(existing) = fs::symlink_metadata(dst) {
        if !existing.is_dir() {
            let bak = stage_backup_aside(dst)?;
            if let Err(e) = fs::create_dir(dst) {
                let _ = fs::rename(&bak, dst);
                return Err(format_op_error("create folder", dst, e));
            }
            staged_non_dir = Some(bak);
            true
        } else {
            false
        }
    } else {
        fs::create_dir(dst).map_err(|e| format_op_error("create folder", dst, e))?;
        true
    };

    // Ensure owner write/exec bits while populating children.
    let _ = fs::set_permissions(dst, Permissions::from_mode((dir_mode | 0o700) & 0o0777));

    let copy_children = (|| -> OpResult<()> {
        let rd = fs::read_dir(src).map_err(|e| format_op_error("list folder", src, e))?;
        let mut children = Vec::new();
        for entry in rd {
            let entry = entry.map_err(|e| format_op_error("read folder", src, e))?;
            children.push(entry.file_name());
        }

        for name in children {
            if cancel.load(Ordering::Acquire) {
                return Err(String::from("Operation cancelled."));
            }
            let child_src = path::join(src, &name);
            let child_dst = path::join(dst, &name);
            copy_entry_verified(&child_src, &child_dst, cancel, on_bytes, on_item)?;
        }
        Ok(())
    })();

    match copy_children {
        Ok(()) => {
            // Restore original directory mode and timestamps after all children are written.
            let _ = fs::set_permissions(dst, Permissions::from_mode(dir_mode));
            let _ = fs::set_times(dst, dir_atime, dir_mtime);
            if let Some(bak) = staged_non_dir {
                let _ = remove_entry_recursive(&bak, &AtomicBool::new(false));
            }
            Ok(())
        }
        Err(err) => {
            if let Some(bak) = staged_non_dir {
                if created_dst_dir {
                    let _ = remove_entry_recursive(dst, &AtomicBool::new(false));
                }
                let _ = fs::rename(&bak, dst);
            }
            Err(err)
        }
    }
}

/// Moves `src` to `dst`: tries atomic `rename` first, falling back to verified
/// copy followed by removal only when `src` and `dst` reside on different devices
/// or when replacing a non-empty destination directory.
pub fn move_entry_safe(
    src: &str,
    dst: &str,
    replace_existing: bool,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
    on_item: &mut dyn FnMut(&str),
) -> OpResult<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(String::from("Operation cancelled."));
    }
    let norm_src = path::normalize(src);
    let norm_dst = path::normalize(dst);
    if norm_src == norm_dst {
        return Ok(());
    }
    let src_meta = fs::symlink_metadata(src).map_err(|e| format_op_error("inspect", src, e))?;
    if src_meta.is_dir() && is_same_or_descendant(src, dst) {
        return Err(format!("Cannot move folder '{src}' into itself."));
    }

    if !replace_existing && fs::symlink_metadata(dst).is_ok() {
        return Err(format!("Destination '{dst}' already exists."));
    }

    // Fast path: atomic rename when destination is absent or compatible.
    let direct_rename = match fs::symlink_metadata(dst) {
        Err(_) => fs::rename(src, dst),
        Ok(dst_meta) => {
            if src_meta.is_dir() == dst_meta.is_dir() && !dst_meta.is_dir() {
                fs::rename(src, dst)
            } else {
                // Different type (file vs dir) or replacing a directory: stage replacement safely.
                Err(Errno::EXDEV)
            }
        }
    };

    match direct_rename {
        Ok(()) => {
            on_item(path::file_name(src).unwrap_or(src));
            return Ok(());
        }
        Err(Errno::EXDEV)
        | Err(Errno::ENOTEMPTY)
        | Err(Errno::EEXIST)
        | Err(Errno::EISDIR)
        | Err(Errno::ENOTDIR) => {
            // Fall through to safe copy-or-stage replacement below.
        }
        Err(e) => return Err(format_op_error("move", src, e)),
    }

    // If destination exists and replacement was approved, move existing aside first
    // so if anything fails before destination commits we can roll back without data loss.
    let dst_exists = fs::symlink_metadata(dst).is_ok();
    let backup_path = if dst_exists {
        Some(stage_backup_aside(dst)?)
    } else {
        None
    };

    // Track whether `dst` already holds a complete verified copy of `src`.
    // Once committed, never overwrite `dst` with `backup_path` even if removing `src` fails.
    let mut dst_committed = false;

    // Try fast atomic rename again now that destination slot is clear.
    let move_result = match fs::rename(src, dst) {
        Ok(()) => {
            dst_committed = true;
            on_item(path::file_name(src).unwrap_or(src));
            Ok(())
        }
        Err(Errno::EXDEV) => {
            let copied = copy_entry_verified(src, dst, cancel, on_bytes, on_item);
            match copied {
                Ok(()) => {
                    dst_committed = true;
                    remove_entry_recursive(src, cancel).map_err(|err| {
                        format!(
                            "Copied '{}' safely to '{}', but could not remove original: {}",
                            src, dst, err
                        )
                    })
                }
                Err(err) => {
                    let _ = remove_entry_recursive(dst, &AtomicBool::new(false));
                    Err(err)
                }
            }
        }
        Err(e) => Err(format_op_error("move", src, e)),
    };

    match move_result {
        Ok(()) => {
            if let Some(bak) = backup_path {
                let _ = remove_entry_recursive(&bak, &AtomicBool::new(false));
            }
            Ok(())
        }
        Err(err) => {
            if let Some(bak) = backup_path {
                if dst_committed {
                    // Destination already holds the verified new data; discard the old backup
                    // rather than overwriting the newly committed destination.
                    let _ = remove_entry_recursive(&bak, &AtomicBool::new(false));
                } else {
                    // Restore original destination if move failed or was cancelled before commit.
                    let _ = fs::rename(&bak, dst);
                }
            }
            Err(err)
        }
    }
}

/// Permanently deletes a file, symlink, or directory tree without following symlinks.
pub fn remove_entry_recursive(target: &str, cancel: &AtomicBool) -> OpResult<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(String::from("Operation cancelled."));
    }
    let meta = fs::symlink_metadata(target).map_err(|e| format_op_error("inspect", target, e))?;
    if !meta.is_dir() || meta.is_symlink() {
        return fs::remove_file(target).map_err(|e| format_op_error("delete", target, e));
    }

    // Ensure directory is readable/writable so read-only subtrees can be deleted cleanly.
    let _ = fs::set_permissions(target, Permissions::from_mode(meta.mode() | 0o700));
    let rd = fs::read_dir(target).map_err(|e| format_op_error("list folder", target, e))?;
    let mut children = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| format_op_error("read folder", target, e))?;
        children.push(entry.file_name());
    }
    for name in children {
        if cancel.load(Ordering::Acquire) {
            return Err(String::from("Operation cancelled."));
        }
        let child = path::join(target, &name);
        remove_entry_recursive(&child, cancel)?;
    }
    fs::remove_dir(target).map_err(|e| format_op_error("remove folder", target, e))
}

/// Moves a single path into the XDG Trash at `trash_root`.
pub fn move_to_trash(
    src: &str,
    trash_root: &str,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
    on_item: &mut dyn FnMut(&str),
) -> OpResult<TrashEntry> {
    if is_same_or_descendant(trash_root, src) {
        return Err(String::from("That item is already in the Trash."));
    }
    let (files_dir, info_dir) = ensure_trash_dirs(trash_root)?;
    let base_name = path::file_name(src)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| format!("Cannot move '{src}' to Trash."))?;

    let orig_norm = path::normalize(src);
    let del_date = format_iso_utc(SystemTime::now());
    let encoded_path = percent_encode_path(&orig_norm);
    let info_body = format!("[Trash Info]\nPath={encoded_path}\nDeletionDate={del_date}\n");

    // Atomically reserve a unique `<name>.trashinfo` slot using O_CREAT|O_EXCL so concurrent
    // trash operations cannot collide or overwrite an existing entry.
    let mut reserved: Option<(String, String, String)> = None;
    for attempt in 1u32..100_000 {
        let candidate = if attempt == 1 {
            base_name.to_string()
        } else {
            format!("{base_name}.{attempt}")
        };
        let fpath = path::join(&files_dir, &candidate);
        let ipath = path::join(&info_dir, &format!("{candidate}.trashinfo"));
        if fs::symlink_metadata(&fpath).is_ok() {
            continue;
        }
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&ipath)
        {
            Ok(mut f) => {
                if let Err(e) = f
                    .write_all(info_body.as_bytes())
                    .and_then(|()| f.sync_data())
                {
                    drop(f);
                    let _ = fs::remove_file(&ipath);
                    return Err(format_op_error("write Trash metadata", &ipath, e));
                }
                reserved = Some((candidate, fpath, ipath));
                break;
            }
            Err(Errno::EEXIST) => continue,
            Err(e) => return Err(format_op_error("reserve Trash metadata", &ipath, e)),
        }
    }
    let Some((chosen_name, dst_file, info_file)) = reserved else {
        return Err(format!(
            "Could not allocate a free Trash slot for '{base_name}'."
        ));
    };

    if let Err(err) = move_entry_safe(src, &dst_file, false, cancel, on_bytes, on_item) {
        let _ = fs::remove_file(&info_file);
        return Err(err);
    }

    Ok(TrashEntry {
        trash_name: chosen_name,
        trashed_path: dst_file,
        original_path: Some(orig_norm),
        deletion_date: Some(del_date),
    })
}

/// Lists all entries currently held inside `<trash_root>/files`.
pub fn list_trash(trash_root: &str) -> OpResult<Vec<TrashEntry>> {
    let files_dir = path::join(trash_root, "files");
    let info_dir = path::join(trash_root, "info");
    if !fs::exists(&files_dir) {
        return Ok(Vec::new());
    }
    let rd = fs::read_dir(&files_dir).map_err(|e| format_op_error("read Trash", &files_dir, e))?;
    let mut out = Vec::new();
    for entry in rd {
        let Ok(entry) = entry else {
            continue;
        };
        let trash_name = entry.file_name();
        let trashed_path = path::join(&files_dir, &trash_name);
        let info_path = path::join(&info_dir, &format!("{trash_name}.trashinfo"));
        let (original_path, deletion_date) = parse_trashinfo(&info_path, trash_root);
        out.push(TrashEntry {
            trash_name,
            trashed_path,
            original_path,
            deletion_date,
        });
    }
    Ok(out)
}

/// Restores a trashed entry back to its recorded original path (or `fallback_dir` if metadata is missing).
pub fn restore_from_trash(
    trash_root: &str,
    trash_name: &str,
    fallback_dir: &str,
    conflict: ConflictChoice,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
    on_item: &mut dyn FnMut(&str),
) -> OpResult<Option<String>> {
    let clean_name = validate_entry_name(trash_name)?;
    let files_dir = path::join(trash_root, "files");
    let info_dir = path::join(trash_root, "info");
    let trashed_path = path::join(&files_dir, clean_name);
    let info_path = path::join(&info_dir, &format!("{clean_name}.trashinfo"));
    if fs::symlink_metadata(&trashed_path).is_err() {
        return Err(format!("Trashed item '{clean_name}' no longer exists."));
    }

    let (original_path, _) = parse_trashinfo(&info_path, trash_root);
    let target = original_path.unwrap_or_else(|| path::join(fallback_dir, clean_name));
    let parent = path::parent(&target)
        .filter(|p| !p.is_empty())
        .unwrap_or("/");
    fs::create_dir_all(parent).map_err(|e| format_op_error("recreate folder", parent, e))?;

    let final_target = if fs::symlink_metadata(&target).is_ok() {
        match conflict {
            ConflictChoice::Skip => return Ok(None),
            ConflictChoice::Replace => target,
            ConflictChoice::KeepBoth => {
                let is_dir = fs::symlink_metadata(&trashed_path)
                    .map(|m| m.is_dir())
                    .unwrap_or(false);
                let name = path::file_name(&target).unwrap_or(trash_name);
                unique_dest_path(parent, name, is_dir, false)
            }
        }
    } else {
        target
    };

    move_entry_safe(
        &trashed_path,
        &final_target,
        conflict == ConflictChoice::Replace,
        cancel,
        on_bytes,
        on_item,
    )?;
    let _ = fs::remove_file(&info_path);
    Ok(Some(final_target))
}

/// Permanently removes a single item and its `.trashinfo` from `trash_root`.
pub fn delete_from_trash(trash_root: &str, trash_name: &str, cancel: &AtomicBool) -> OpResult<()> {
    let clean_name = validate_entry_name(trash_name)?;
    let files_dir = path::join(trash_root, "files");
    let info_dir = path::join(trash_root, "info");
    let trashed_path = path::join(&files_dir, clean_name);
    let info_path = path::join(&info_dir, &format!("{clean_name}.trashinfo"));
    if fs::symlink_metadata(&trashed_path).is_ok() {
        remove_entry_recursive(&trashed_path, cancel)?;
    }
    let _ = fs::remove_file(&info_path);
    Ok(())
}

/// Permanently empties all files and metadata from `trash_root`.
pub fn empty_trash(trash_root: &str, cancel: &AtomicBool) -> OpResult<usize> {
    let entries = list_trash(trash_root)?;
    let mut removed = 0usize;
    for entry in entries {
        if cancel.load(Ordering::Acquire) {
            return Err(String::from("Operation cancelled."));
        }
        delete_from_trash(trash_root, &entry.trash_name, cancel)?;
        removed += 1;
    }
    // Also clean up any orphaned `.trashinfo` files.
    let info_dir = path::join(trash_root, "info");
    if let Ok(rd) = fs::read_dir(&info_dir) {
        for item in rd.flatten() {
            let p = path::join(&info_dir, &item.file_name());
            let _ = fs::remove_file(&p);
        }
    }
    Ok(removed)
}

/// Estimates total byte size and item count across `sources` for progress reporting.
pub fn measure_sources(sources: &[String], cancel: &AtomicBool) -> (usize, u64) {
    let mut items = 0usize;
    let mut bytes = 0u64;
    let mut stack: Vec<String> = sources.to_vec();
    while let Some(cur) = stack.pop() {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            continue;
        };
        if meta.is_symlink() || meta.is_file() {
            items = items.saturating_add(1);
            if meta.is_file() {
                bytes = bytes.saturating_add(meta.len());
            }
        } else if meta.is_dir() {
            items = items.saturating_add(1);
            if let Ok(rd) = fs::read_dir(&cur) {
                for entry in rd.flatten() {
                    stack.push(path::join(&cur, &entry.file_name()));
                }
            }
        }
    }
    (items.max(sources.len()), bytes)
}

/// Request dispatched to [`OpManager`].
#[derive(Clone, Debug)]
enum OpRequest {
    Copy {
        sources: Vec<String>,
        dest_dir: String,
    },
    Move {
        sources: Vec<String>,
        dest_dir: String,
    },
    Duplicate {
        sources: Vec<String>,
    },
    Trash {
        sources: Vec<String>,
        trash_root: String,
    },
    Restore {
        trash_names: Vec<String>,
        trash_root: String,
        fallback_dir: String,
    },
    PermanentDelete {
        targets: Vec<String>,
    },
    TrashDelete {
        trash_names: Vec<String>,
        trash_root: String,
    },
    EmptyTrash {
        trash_root: String,
    },
}

struct SharedOpState {
    progress: Mutex<OpProgress>,
    conflict_answer: Mutex<Option<(u64, ConflictChoice, bool)>>,
    conflict_cv: Condvar,
    cancel: AtomicBool,
}

/// Asynchronous background file-operation runner with cancel and conflict handshake.
pub struct OpManager {
    shared: Arc<SharedOpState>,
    next_job: AtomicU64,
    proxy: Option<Proxy>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Default for OpManager {
    fn default() -> OpManager {
        OpManager::new(None)
    }
}

impl OpManager {
    /// Creates a new manager that wakes `proxy` on progress, conflict, or completion.
    pub fn new(proxy: Option<Proxy>) -> OpManager {
        OpManager {
            shared: Arc::new(SharedOpState {
                progress: Mutex::new(OpProgress::default()),
                conflict_answer: Mutex::new(None),
                conflict_cv: Condvar::new(),
                cancel: AtomicBool::new(false),
            }),
            next_job: AtomicU64::new(1),
            proxy,
            worker: Mutex::new(None),
        }
    }

    /// Returns a snapshot of the current or latest operation progress.
    pub fn snapshot(&self) -> OpProgress {
        self.shared
            .progress
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// True while a background file operation is running.
    pub fn is_running(&self) -> bool {
        self.shared
            .progress
            .lock()
            .map(|g| g.running)
            .unwrap_or(false)
    }

    /// Clears the last finished summary/error banner without affecting a running job.
    pub fn clear_finished(&self) {
        if let Ok(mut g) = self.shared.progress.lock()
            && !g.running
        {
            g.summary = None;
            g.error = None;
            g.conflict = None;
        }
    }

    /// Requests cancellation of the active operation and unblocks any pending conflict prompt.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Release);
        if let Ok(mut g) = self.shared.progress.lock() {
            g.cancel_requested = true;
            g.conflict = None;
        }
        if let Ok(mut ans) = self.shared.conflict_answer.lock() {
            *ans = Some((0, ConflictChoice::Skip, true));
            self.shared.conflict_cv.notify_all();
        }
        if let Some(p) = &self.proxy {
            p.wake();
        }
    }

    /// Cancels any active operation and joins the worker thread cleanly.
    pub fn shutdown_and_join(&self) {
        self.cancel();
        let handle = self.worker.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = handle {
            let _ = h.join();
        }
    }

    /// Supplies the user's decision for the active conflict prompt identified by `conflict_id`.
    pub fn resolve_conflict(&self, conflict_id: u64, choice: ConflictChoice, apply_to_all: bool) {
        if let Ok(mut g) = self.shared.progress.lock() {
            match &g.conflict {
                Some(active) if active.conflict_id == conflict_id => {
                    g.conflict = None;
                }
                _ => return,
            }
        }
        if let Ok(mut ans) = self.shared.conflict_answer.lock() {
            *ans = Some((conflict_id, choice, apply_to_all));
            self.shared.conflict_cv.notify_all();
        }
        if let Some(p) = &self.proxy {
            p.wake();
        }
    }

    /// Starts a background copy of `sources` into `dest_dir`.
    pub fn start_copy(&self, sources: Vec<String>, dest_dir: String) -> OpResult<u64> {
        self.spawn(OpKind::Copy, OpRequest::Copy { sources, dest_dir })
    }

    /// Starts a background move of `sources` into `dest_dir`.
    pub fn start_move(&self, sources: Vec<String>, dest_dir: String) -> OpResult<u64> {
        self.spawn(OpKind::Move, OpRequest::Move { sources, dest_dir })
    }

    /// Starts a background duplicate of `sources` beside their originals.
    pub fn start_duplicate(&self, sources: Vec<String>) -> OpResult<u64> {
        self.spawn(OpKind::Duplicate, OpRequest::Duplicate { sources })
    }

    /// Starts a background move of `sources` into `trash_root`.
    pub fn start_trash(&self, sources: Vec<String>, trash_root: String) -> OpResult<u64> {
        self.spawn(
            OpKind::Trash,
            OpRequest::Trash {
                sources,
                trash_root,
            },
        )
    }

    /// Starts a background restore of `trash_names` from `trash_root`.
    pub fn start_restore(
        &self,
        trash_names: Vec<String>,
        trash_root: String,
        fallback_dir: String,
    ) -> OpResult<u64> {
        self.spawn(
            OpKind::Restore,
            OpRequest::Restore {
                trash_names,
                trash_root,
                fallback_dir,
            },
        )
    }

    /// Starts a background permanent deletion of `targets`.
    pub fn start_permanent_delete(&self, targets: Vec<String>) -> OpResult<u64> {
        self.spawn(
            OpKind::PermanentDelete,
            OpRequest::PermanentDelete { targets },
        )
    }

    /// Starts a background permanent deletion of specific entries from `trash_root`.
    pub fn start_delete_from_trash(
        &self,
        trash_names: Vec<String>,
        trash_root: String,
    ) -> OpResult<u64> {
        self.spawn(
            OpKind::TrashDelete,
            OpRequest::TrashDelete {
                trash_names,
                trash_root,
            },
        )
    }

    /// Starts a background Empty Trash operation on `trash_root`.
    pub fn start_empty_trash(&self, trash_root: String) -> OpResult<u64> {
        self.spawn(OpKind::EmptyTrash, OpRequest::EmptyTrash { trash_root })
    }

    fn spawn(&self, kind: OpKind, req: OpRequest) -> OpResult<u64> {
        let job_id = self.next_job.fetch_add(1, Ordering::Relaxed);
        {
            let g = self
                .shared
                .progress
                .lock()
                .map_err(|_| String::from("File operation lock failed."))?;
            if g.running {
                return Err(String::from(
                    "Another file operation is already in progress. Wait for it to finish or cancel it.",
                ));
            }
            // Join any previous finished worker handle before launching a new one.
            let prev = self.worker.lock().ok().and_then(|mut w| w.take());
            drop(g);
            if let Some(h) = prev {
                let _ = h.join();
            }
            let mut g = self
                .shared
                .progress
                .lock()
                .map_err(|_| String::from("File operation lock failed."))?;
            if g.running {
                return Err(String::from(
                    "Another file operation is already in progress. Wait for it to finish or cancel it.",
                ));
            }
            self.shared.cancel.store(false, Ordering::Release);
            if let Ok(mut ans) = self.shared.conflict_answer.lock() {
                *ans = None;
            }
            *g = OpProgress {
                job_id,
                kind,
                running: true,
                cancel_requested: false,
                items_done: 0,
                items_total: 0,
                bytes_done: 0,
                bytes_total: 0,
                current_item: String::from("Preparing..."),
                conflict: None,
                summary: None,
                error: None,
                succeeded: false,
            };
        }

        let shared = Arc::clone(&self.shared);
        let proxy = self.proxy.clone();
        let spawn_res = thread::Builder::new()
            .name(String::from("files-op"))
            .spawn(move || {
                run_worker(shared, proxy, kind, req);
            });

        match spawn_res {
            Ok(handle) => {
                if let Ok(mut w) = self.worker.lock() {
                    *w = Some(handle);
                }
            }
            Err(e) => {
                if let Ok(mut g) = self.shared.progress.lock() {
                    g.running = false;
                    g.error = Some(format!(
                        "Could not start background worker thread: {}",
                        explain_errno(e)
                    ));
                }
                return Err(format!(
                    "Could not start background worker thread: {}",
                    explain_errno(e)
                ));
            }
        }

        if let Some(p) = &self.proxy {
            p.wake();
        }
        Ok(job_id)
    }
}

impl Drop for OpManager {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

fn wake(proxy: &Option<Proxy>) {
    if let Some(p) = proxy {
        p.wake();
    }
}

fn ask_conflict(
    shared: &Arc<SharedOpState>,
    proxy: &Option<Proxy>,
    prompt: ConflictPrompt,
    cached_all: &mut Option<ConflictChoice>,
) -> Option<ConflictChoice> {
    if shared.cancel.load(Ordering::Acquire) {
        return None;
    }
    if let Some(choice) = *cached_all {
        return Some(choice);
    }
    let expected_id = prompt.conflict_id;
    if let Ok(mut ans) = shared.conflict_answer.lock() {
        *ans = None;
    }
    if let Ok(mut g) = shared.progress.lock() {
        g.conflict = Some(prompt);
    }
    wake(proxy);

    let Ok(mut ans) = shared.conflict_answer.lock() else {
        return None;
    };
    loop {
        if shared.cancel.load(Ordering::Acquire) {
            return None;
        }
        if let Some((cid, choice, apply_all)) = ans.take()
            && cid == expected_id
        {
            if apply_all {
                *cached_all = Some(choice);
            }
            return Some(choice);
        }
        ans = match shared.conflict_cv.wait(ans) {
            Ok(g) => g,
            Err(_) => return None,
        };
    }
}

fn run_worker(shared: Arc<SharedOpState>, proxy: Option<Proxy>, kind: OpKind, req: OpRequest) {
    let mut cached_conflict: Option<ConflictChoice> = None;
    let mut completed_top = 0usize;
    let mut skipped_top = 0usize;
    let mut first_error: Option<String> = None;

    let set_totals = |items_total: usize, bytes_total: u64| {
        if let Ok(mut g) = shared.progress.lock() {
            g.items_total = items_total;
            g.bytes_total = bytes_total;
        }
        wake(&proxy);
    };

    let shared_bytes = Arc::clone(&shared);
    let proxy_bytes = proxy.clone();
    let mut last_wake_bytes = 0u64;
    let mut on_bytes = |delta: u64| {
        if let Ok(mut g) = shared_bytes.progress.lock() {
            g.bytes_done = g.bytes_done.saturating_add(delta);
            if g.bytes_done.saturating_sub(last_wake_bytes) >= 128 * 1024 {
                last_wake_bytes = g.bytes_done;
                wake(&proxy_bytes);
            }
        }
    };

    let shared_item = Arc::clone(&shared);
    let proxy_item = proxy.clone();
    let mut on_item = |name: &str| {
        if let Ok(mut g) = shared_item.progress.lock() {
            g.current_item = name.to_string();
            g.items_done = g.items_done.saturating_add(1);
        }
        wake(&proxy_item);
    };

    match req {
        OpRequest::Copy { sources, dest_dir } => {
            let (items_total, bytes_total) = measure_sources(&sources, &shared.cancel);
            set_totals(items_total, bytes_total);
            let total_top = sources.len();
            for (idx, src) in sources.iter().enumerate() {
                if shared.cancel.load(Ordering::Acquire) {
                    break;
                }
                let Some(name) = path::file_name(src) else {
                    continue;
                };
                let mut target = path::join(&dest_dir, name);
                let src_meta = match fs::symlink_metadata(src) {
                    Ok(m) => m,
                    Err(e) => {
                        if first_error.is_none() {
                            first_error = Some(format_op_error("read", src, e));
                        }
                        continue;
                    }
                };
                if path::normalize(src) == path::normalize(&target) {
                    target = unique_dest_path(&dest_dir, name, src_meta.is_dir(), true);
                } else if let Ok(dst_meta) = fs::symlink_metadata(&target) {
                    let prompt = ConflictPrompt {
                        conflict_id: CONFLICT_SEQ.fetch_add(1, Ordering::Relaxed),
                        source_path: src.clone(),
                        dest_path: target.clone(),
                        dest_is_dir: dst_meta.is_dir(),
                        source_size: if src_meta.is_file() {
                            src_meta.len()
                        } else {
                            0
                        },
                        dest_size: if dst_meta.is_file() {
                            dst_meta.len()
                        } else {
                            0
                        },
                        remaining_items: total_top.saturating_sub(idx),
                    };
                    match ask_conflict(&shared, &proxy, prompt, &mut cached_conflict) {
                        Some(ConflictChoice::Replace) => {}
                        Some(ConflictChoice::KeepBoth) => {
                            target = unique_dest_path(&dest_dir, name, src_meta.is_dir(), false);
                        }
                        Some(ConflictChoice::Skip) => {
                            skipped_top += 1;
                            continue;
                        }
                        None => break,
                    }
                }
                if let Err(err) =
                    copy_entry_verified(src, &target, &shared.cancel, &mut on_bytes, &mut on_item)
                {
                    if first_error.is_none() && !shared.cancel.load(Ordering::Acquire) {
                        first_error = Some(err);
                    }
                } else {
                    completed_top += 1;
                }
            }
        }
        OpRequest::Move { sources, dest_dir } => {
            let (items_total, bytes_total) = measure_sources(&sources, &shared.cancel);
            set_totals(items_total, bytes_total);
            let total_top = sources.len();
            for (idx, src) in sources.iter().enumerate() {
                if shared.cancel.load(Ordering::Acquire) {
                    break;
                }
                let Some(name) = path::file_name(src) else {
                    continue;
                };
                let mut target = path::join(&dest_dir, name);
                if path::normalize(src) == path::normalize(&target) {
                    skipped_top += 1;
                    continue;
                }
                let src_meta = match fs::symlink_metadata(src) {
                    Ok(m) => m,
                    Err(e) => {
                        if first_error.is_none() {
                            first_error = Some(format_op_error("read", src, e));
                        }
                        continue;
                    }
                };
                let mut replace = false;
                if let Ok(dst_meta) = fs::symlink_metadata(&target) {
                    let prompt = ConflictPrompt {
                        conflict_id: CONFLICT_SEQ.fetch_add(1, Ordering::Relaxed),
                        source_path: src.clone(),
                        dest_path: target.clone(),
                        dest_is_dir: dst_meta.is_dir(),
                        source_size: if src_meta.is_file() {
                            src_meta.len()
                        } else {
                            0
                        },
                        dest_size: if dst_meta.is_file() {
                            dst_meta.len()
                        } else {
                            0
                        },
                        remaining_items: total_top.saturating_sub(idx),
                    };
                    match ask_conflict(&shared, &proxy, prompt, &mut cached_conflict) {
                        Some(ConflictChoice::Replace) => replace = true,
                        Some(ConflictChoice::KeepBoth) => {
                            target = unique_dest_path(&dest_dir, name, src_meta.is_dir(), false);
                        }
                        Some(ConflictChoice::Skip) => {
                            skipped_top += 1;
                            continue;
                        }
                        None => break,
                    }
                }
                if let Err(err) = move_entry_safe(
                    src,
                    &target,
                    replace,
                    &shared.cancel,
                    &mut on_bytes,
                    &mut on_item,
                ) {
                    if first_error.is_none() && !shared.cancel.load(Ordering::Acquire) {
                        first_error = Some(err);
                    }
                } else {
                    completed_top += 1;
                }
            }
        }
        OpRequest::Duplicate { sources } => {
            let (items_total, bytes_total) = measure_sources(&sources, &shared.cancel);
            set_totals(items_total, bytes_total);
            for src in &sources {
                if shared.cancel.load(Ordering::Acquire) {
                    break;
                }
                let Some(name) = path::file_name(src) else {
                    continue;
                };
                let parent = path::parent(src).filter(|p| !p.is_empty()).unwrap_or(".");
                let is_dir = fs::symlink_metadata(src)
                    .map(|m| m.is_dir())
                    .unwrap_or(false);
                let target = unique_dest_path(parent, name, is_dir, true);
                if let Err(err) =
                    copy_entry_verified(src, &target, &shared.cancel, &mut on_bytes, &mut on_item)
                {
                    if first_error.is_none() && !shared.cancel.load(Ordering::Acquire) {
                        first_error = Some(err);
                    }
                } else {
                    completed_top += 1;
                }
            }
        }
        OpRequest::Trash {
            sources,
            trash_root,
        } => {
            set_totals(sources.len(), 0);
            for src in &sources {
                if shared.cancel.load(Ordering::Acquire) {
                    break;
                }
                if let Err(err) = move_to_trash(
                    src,
                    &trash_root,
                    &shared.cancel,
                    &mut on_bytes,
                    &mut on_item,
                ) {
                    if first_error.is_none() && !shared.cancel.load(Ordering::Acquire) {
                        first_error = Some(err);
                    }
                } else {
                    completed_top += 1;
                }
            }
        }
        OpRequest::Restore {
            trash_names,
            trash_root,
            fallback_dir,
        } => {
            set_totals(trash_names.len(), 0);
            let total_top = trash_names.len();
            let files_dir = path::join(&trash_root, "files");
            let info_dir = path::join(&trash_root, "info");
            for (idx, name) in trash_names.iter().enumerate() {
                if shared.cancel.load(Ordering::Acquire) {
                    break;
                }
                let trashed_path = path::join(&files_dir, name);
                let info_path = path::join(&info_dir, &format!("{name}.trashinfo"));
                let (orig, _) = parse_trashinfo(&info_path, &trash_root);
                let target = orig.unwrap_or_else(|| path::join(&fallback_dir, name));
                let mut choice = ConflictChoice::KeepBoth;
                if let Ok(dst_meta) = fs::symlink_metadata(&target) {
                    let src_meta = fs::symlink_metadata(&trashed_path).ok();
                    let prompt = ConflictPrompt {
                        conflict_id: CONFLICT_SEQ.fetch_add(1, Ordering::Relaxed),
                        source_path: trashed_path.clone(),
                        dest_path: target.clone(),
                        dest_is_dir: dst_meta.is_dir(),
                        source_size: src_meta
                            .as_ref()
                            .filter(|m| m.is_file())
                            .map_or(0, |m| m.len()),
                        dest_size: if dst_meta.is_file() {
                            dst_meta.len()
                        } else {
                            0
                        },
                        remaining_items: total_top.saturating_sub(idx),
                    };
                    match ask_conflict(&shared, &proxy, prompt, &mut cached_conflict) {
                        Some(c) => choice = c,
                        None => break,
                    }
                }
                match restore_from_trash(
                    &trash_root,
                    name,
                    &fallback_dir,
                    choice,
                    &shared.cancel,
                    &mut on_bytes,
                    &mut on_item,
                ) {
                    Ok(Some(_)) => completed_top += 1,
                    Ok(None) => skipped_top += 1,
                    Err(err) => {
                        if first_error.is_none() && !shared.cancel.load(Ordering::Acquire) {
                            first_error = Some(err);
                        }
                    }
                }
            }
        }
        OpRequest::PermanentDelete { targets } => {
            set_totals(targets.len(), 0);
            for target in &targets {
                if shared.cancel.load(Ordering::Acquire) {
                    break;
                }
                on_item(path::file_name(target).unwrap_or(target));
                if let Err(err) = remove_entry_recursive(target, &shared.cancel) {
                    if first_error.is_none() && !shared.cancel.load(Ordering::Acquire) {
                        first_error = Some(err);
                    }
                } else {
                    completed_top += 1;
                }
            }
        }
        OpRequest::TrashDelete {
            trash_names,
            trash_root,
        } => {
            set_totals(trash_names.len(), 0);
            for name in &trash_names {
                if shared.cancel.load(Ordering::Acquire) {
                    break;
                }
                on_item(name);
                if let Err(err) = delete_from_trash(&trash_root, name, &shared.cancel) {
                    if first_error.is_none() && !shared.cancel.load(Ordering::Acquire) {
                        first_error = Some(err);
                    }
                } else {
                    completed_top += 1;
                }
            }
        }
        OpRequest::EmptyTrash { trash_root } => match empty_trash(&trash_root, &shared.cancel) {
            Ok(n) => completed_top = n,
            Err(err) => {
                if !shared.cancel.load(Ordering::Acquire) {
                    first_error = Some(err);
                }
            }
        },
    }

    let cancelled = shared.cancel.load(Ordering::Acquire);
    let summary = if cancelled {
        format!("{} cancelled after {} item(s).", kind.verb(), completed_top)
    } else if kind == OpKind::EmptyTrash {
        if completed_top == 0 {
            String::from("Trash is already empty.")
        } else {
            format!("Emptied Trash ({completed_top} item(s) permanently removed).")
        }
    } else if skipped_top > 0 {
        format!(
            "{} {} item(s), skipped {}.",
            kind.past_verb(),
            completed_top,
            skipped_top
        )
    } else {
        format!("{} {} item(s).", kind.past_verb(), completed_top)
    };

    if let Ok(mut g) = shared.progress.lock() {
        g.running = false;
        g.conflict = None;
        g.summary = Some(summary);
        g.error = first_error.clone();
        g.succeeded = !cancelled && first_error.is_none();
        if g.bytes_total > 0 && g.succeeded {
            g.bytes_done = g.bytes_total;
        }
    }
    wake(&proxy);
}

fn create_sibling_temp(dir: &str, mode: u32) -> OpResult<(String, File)> {
    for _ in 0..64 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = path::join(dir, &format!(".files-copy-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if mode == 0 { 0o600 } else { mode })
            .open(&candidate)
        {
            Ok(f) => return Ok((candidate, f)),
            Err(Errno::EEXIST) => continue,
            Err(e) => return Err(format_op_error("create temporary file in", dir, e)),
        }
    }
    Err(format!("Could not allocate a temporary file in '{dir}'."))
}

fn is_safe_trash_restore_path(decoded: &str, trash_root: &str) -> bool {
    if decoded.is_empty() || !decoded.starts_with('/') || decoded.contains('\0') {
        return false;
    }
    for seg in decoded.split('/') {
        if seg == "." || seg == ".." {
            return false;
        }
    }
    let norm = path::normalize(decoded);
    norm != "/" && !is_same_or_descendant(trash_root, &norm)
}

fn parse_trashinfo(info_path: &str, trash_root: &str) -> (Option<String>, Option<String>) {
    let Ok(text) = crate::config::read_bounded_text(info_path, MAX_TRASHINFO_BYTES) else {
        return (None, None);
    };
    let mut in_trash_section = false;
    let mut orig = None;
    let mut date = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_trash_section = line == "[Trash Info]";
            continue;
        }
        if !in_trash_section {
            continue;
        }
        if let Some(val) = line.strip_prefix("Path=") {
            let decoded = percent_decode(val.trim());
            if is_safe_trash_restore_path(&decoded, trash_root) {
                orig = Some(path::normalize(&decoded));
            }
        } else if let Some(val) = line.strip_prefix("DeletionDate=") {
            date = Some(val.trim().to_string());
        }
    }
    (orig, date)
}

/// Percent-encodes a path per RFC 3986 / FreeDesktop Trash specification (preserving `/`).
pub fn percent_encode_path(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            let hi = hex_digit(b >> 4);
            let lo = hex_digit(b & 0x0f);
            out.push('%');
            out.push(hi);
            out.push(lo);
        }
    }
    out
}

/// Percent-decodes a `.trashinfo` path string.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2]))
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

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Formats a [`SystemTime`] as `YYYY-MM-DDTHH:MM:SS` in UTC (used in `.trashinfo`).
pub fn format_iso_utc(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d, hh, mm, ss) = unix_secs_to_utc(secs);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}")
}

/// Converts Unix seconds since 1970-01-01 to `(year, month, day, hour, minute, second)` UTC.
pub fn unix_secs_to_utc(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;

    // Howard Hinnant's civil-from-days algorithm (exact, no_std, no loops).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = y + i64::from(m <= 2);
    (year, m, d, hh, mm, ss)
}
