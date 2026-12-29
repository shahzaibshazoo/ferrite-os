//! Directory model, sidebar places, disk discovery, live-change metadata, and background search.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrd};

use fe_ui::Proxy;
use fe_ulib::io::Read;
use fe_ulib::sync::{Condvar, Mutex, MutexGuard};
use fe_ulib::thread::{self, JoinHandle};
use fe_ulib::time::{SystemTime, UNIX_EPOCH};
use fe_ulib::{env, fs, path};

use crate::config::SortColumn;
use crate::ops::{self, OpResult, TrashEntry};

/// Maximum depth walked during recursive search below the active folder.
pub const MAX_SEARCH_DEPTH: usize = 16;
/// Maximum number of search matches returned for a single query.
pub const MAX_SEARCH_RESULTS: usize = 2000;
/// Maximum number of directories visited during one recursive search.
pub const MAX_SEARCH_DIRS: usize = 4096;

/// Category of a sidebar navigation entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceKind {
    /// User home directory (`~`).
    Home,
    /// `~/Documents`.
    Documents,
    /// `~/Downloads`.
    Downloads,
    /// `~/Pictures`.
    Pictures,
    /// `~/Music`.
    Music,
    /// `~/Videos`.
    Videos,
    /// `~/Desktop`.
    Desktop,
    /// Mounted filesystem or removable disk.
    Disk,
    /// User Trash (`~/.local/share/Trash`).
    Trash,
}

/// Mounted filesystem summary for the sidebar Disks section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskPlace {
    /// Human-readable label shown in the sidebar.
    pub label: String,
    /// Icon name in `fe-theme`.
    pub icon: &'static str,
    /// Mount point path.
    pub mount_path: String,
    /// Free bytes available on the filesystem, if known.
    pub free_bytes: Option<u64>,
    /// Total bytes on the filesystem, if known.
    pub total_bytes: Option<u64>,
}

/// One item in the left-hand Places sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Category of place.
    pub kind: PlaceKind,
    /// Display label.
    pub label: String,
    /// Icon name in `fe-theme`.
    pub icon: &'static str,
    /// Target directory path (for Trash, the Trash root directory).
    pub path: String,
    /// Free bytes on the underlying volume, when known.
    pub free_bytes: Option<u64>,
    /// Total bytes on the underlying volume, when known.
    pub total_bytes: Option<u64>,
}

/// One file, folder, or symlink displayed in the file list or icon grid.
#[derive(Clone, Debug)]
pub struct FileEntry {
    /// File or directory name (final path component).
    pub name: String,
    /// Precomputed ASCII-lowercased name for fast sorting and matching.
    pub name_lower: String,
    /// Full absolute path on disk.
    pub path: String,
    /// Whether the entry is a directory (or symlink pointing to a directory).
    pub is_dir: bool,
    /// Whether the directory entry itself is a symbolic link.
    pub is_symlink: bool,
    /// Whether a symbolic link target does not currently resolve.
    pub is_broken_symlink: bool,
    /// Link target string when `is_symlink` is true.
    pub symlink_target: Option<String>,
    /// File byte size (0 for directories).
    pub size: u64,
    /// Unix permission/type mode bits (`st_mode`).
    pub mode: u32,
    /// Owner user ID.
    pub uid: u32,
    /// Owner group ID.
    pub gid: u32,
    /// Hard link count.
    pub nlink: u64,
    /// Last modification timestamp in seconds since Unix epoch.
    pub modified_secs: i64,
    /// Human-readable file type label.
    pub type_label: &'static str,
    /// `fe-theme` icon identifier.
    pub icon_name: &'static str,
    /// Whether the file extension corresponds to a supported raster image format.
    pub is_image: bool,
    /// Whether the entry name starts with `.`.
    pub is_hidden: bool,
    /// Associated Trash metadata when viewing the Trash location.
    pub trash_info: Option<TrashEntry>,
    /// Relative parent directory shown when displaying recursive search hits.
    pub relative_dir: Option<String>,
}

fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Converts a `SystemTime` to signed Unix seconds.
pub fn system_time_to_secs(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs().min(i64::MAX as u64) as i64,
        Err(_) => 0,
    }
}

/// Returns the user's home directory, falling back to `/`.
pub fn detect_home_dir() -> String {
    if let Ok(h) = env::var("HOME") {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            return normalize_dir_path(trimmed);
        }
    }
    String::from("/")
}

/// Normalizes an absolute or relative path string without hitting the disk.
pub fn normalize_dir_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::from("/");
    }
    let normalized = path::normalize(trimmed);
    if normalized.is_empty() {
        String::from("/")
    } else {
        normalized
    }
}

/// Expands a leading `~` or `~/` using `home_dir` and normalizes the path.
pub fn expand_user_path(raw: &str, home_dir: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return normalize_dir_path(home_dir);
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return normalize_dir_path(&path::join(home_dir, rest));
    }
    normalize_dir_path(trimmed)
}

/// Returns the filesystem `(free_bytes, total_bytes)` for `dir_path`, if available.
pub fn volume_space(dir_path: &str) -> Option<(u64, u64)> {
    let st = fs::statfs(dir_path).ok()?;
    if st.total_bytes == 0 {
        return None;
    }
    Some((st.free_bytes, st.total_bytes))
}

/// Discovers mounted disks and removable drives for the sidebar.
pub fn discover_disks(home_dir: &str) -> Vec<DiskPlace> {
    let mut disks: Vec<DiskPlace> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    let mut push_mount = |mount: &str, label: Option<String>, icon: &'static str| {
        let norm = normalize_dir_path(mount);
        if seen.iter().any(|s| s == &norm) {
            return;
        }
        let Ok(meta) = fs::metadata(&norm) else {
            return;
        };
        if !meta.is_dir() {
            return;
        }
        let space = volume_space(&norm);
        let disp = label.unwrap_or_else(|| {
            if norm == "/" {
                String::from("System")
            } else {
                path::file_name(&norm)
                    .map(String::from)
                    .unwrap_or_else(|| norm.clone())
            }
        });
        seen.push(norm.clone());
        disks.push(DiskPlace {
            label: disp,
            icon,
            mount_path: norm,
            free_bytes: space.map(|s| s.0),
            total_bytes: space.map(|s| s.1),
        });
    };

    // Always offer root system volume.
    push_mount("/", Some(String::from("System")), "disk");

    // Ferrite data partition if present.
    if fs::metadata("/data").map(|m| m.is_dir()).unwrap_or(false) {
        push_mount("/data", Some(String::from("Data")), "disk");
    }

    // Parse /proc/mounts when running on Linux or a procfs-providing kernel.
    if let Ok(mut f) = fs::File::open("/proc/mounts") {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut total = 0usize;
        while total < 64 * 1024 {
            match f.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    total += n;
                }
                Err(_) => break,
            }
        }
        if let Ok(text) = core::str::from_utf8(&buf) {
            for line in text.lines() {
                let mut parts = line.split_whitespace();
                let Some(dev) = parts.next() else { continue };
                let Some(mount_raw) = parts.next() else {
                    continue;
                };
                let Some(fstype) = parts.next() else { continue };
                if !is_user_visible_mount(dev, mount_raw, fstype) {
                    continue;
                }
                let mount = unescape_proc_mount(mount_raw);
                let is_usb = mount.starts_with("/media/")
                    || mount.starts_with("/run/media/")
                    || mount.starts_with("/mnt/usb")
                    || dev.starts_with("/dev/sd");
                let icon = if is_usb { "usb" } else { "disk" };
                push_mount(&mount, None, icon);
            }
        }
    }

    // Also scan /mnt and /media one level deep for mounted directories.
    for base in ["/mnt", "/media"] {
        if let Ok(entries) = fs::read_dir(base) {
            for ent in entries {
                let Ok(ent) = ent else { continue };
                if ent.file_name().starts_with('.') {
                    continue;
                }
                let p = path::join(base, &ent.file_name());
                if fs::metadata(&p).map(|m| m.is_dir()).unwrap_or(false) {
                    let icon = if base == "/media"
                        || ent.file_name().to_ascii_lowercase().contains("usb")
                    {
                        "usb"
                    } else {
                        "disk"
                    };
                    push_mount(&p, None, icon);
                }
            }
        }
    }

    drop(push_mount);
    // Ensure at least home's volume has space info if root was unreadable.
    if disks.is_empty() {
        let norm = normalize_dir_path(home_dir);
        let space = volume_space(&norm);
        disks.push(DiskPlace {
            label: String::from("Disk"),
            icon: "disk",
            mount_path: norm,
            free_bytes: space.map(|s| s.0),
            total_bytes: space.map(|s| s.1),
        });
    }

    disks
}

fn is_user_visible_mount(dev: &str, mount: &str, fstype: &str) -> bool {
    if mount == "/" || mount == "/data" {
        return true;
    }
    let ignored_fs = [
        "proc",
        "sysfs",
        "devtmpfs",
        "devpts",
        "tmpfs",
        "cgroup",
        "cgroup2",
        "pstore",
        "securityfs",
        "debugfs",
        "tracefs",
        "configfs",
        "fusectl",
        "mqueue",
        "hugetlbfs",
        "autofs",
        "ramfs",
        "overlay",
        "squashfs",
        "nsfs",
        "bpf",
        "efivarfs",
    ];
    if ignored_fs.contains(&fstype) {
        return false;
    }
    if mount.starts_with("/proc")
        || mount.starts_with("/sys")
        || mount.starts_with("/dev")
        || mount.starts_with("/run/lock")
        || mount.starts_with("/snap")
    {
        return false;
    }
    mount.starts_with("/mnt/")
        || mount.starts_with("/media/")
        || mount.starts_with("/run/media/")
        || (dev.starts_with("/dev/") && (mount == "/home" || mount == "/boot"))
}

fn unescape_proc_mount(s: &str) -> String {
    let mut raw = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && let Ok(oct) = core::str::from_utf8(&bytes[i + 1..i + 4])
            && let Ok(val) = u8::from_str_radix(oct, 8)
        {
            raw.push(val);
            i += 4;
            continue;
        }
        raw.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&raw).into_owned()
}

/// Builds the full Places sidebar list for `home_dir` and `trash_root`.
pub fn build_places(home_dir: &str, trash_root: &str) -> Vec<Place> {
    let home = normalize_dir_path(home_dir);
    let home_space = volume_space(&home);
    let mut places = Vec::new();

    places.push(Place {
        kind: PlaceKind::Home,
        label: String::from("Home"),
        icon: "home",
        path: home.clone(),
        free_bytes: home_space.map(|s| s.0),
        total_bytes: home_space.map(|s| s.1),
    });

    let std_dirs = [
        (PlaceKind::Desktop, "Desktop", "desktop"),
        (PlaceKind::Documents, "Documents", "documents"),
        (PlaceKind::Downloads, "Downloads", "downloads"),
        (PlaceKind::Pictures, "Pictures", "pictures"),
        (PlaceKind::Music, "Music", "music"),
        (PlaceKind::Videos, "Videos", "videos"),
    ];
    for (kind, name, icon) in std_dirs {
        let p = path::join(&home, name);
        // Always include standard places (Documents, Downloads, Pictures, Music, Videos);
        // include Desktop if it exists.
        if kind == PlaceKind::Desktop && !fs::metadata(&p).map(|m| m.is_dir()).unwrap_or(false) {
            continue;
        }
        places.push(Place {
            kind,
            label: String::from(name),
            icon,
            path: p,
            free_bytes: None,
            total_bytes: None,
        });
    }

    for d in discover_disks(&home) {
        places.push(Place {
            kind: PlaceKind::Disk,
            label: d.label,
            icon: d.icon,
            path: d.mount_path,
            free_bytes: d.free_bytes,
            total_bytes: d.total_bytes,
        });
    }

    places.push(Place {
        kind: PlaceKind::Trash,
        label: String::from("Trash"),
        icon: "delete",
        path: normalize_dir_path(trash_root),
        free_bytes: None,
        total_bytes: None,
    });

    places
}

/// Returns whether a filename has a supported image file extension.
pub fn is_image_filename(name: &str) -> bool {
    let Some(ext) = path::extension(name) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "qoi" | "ppm" | "pgm" | "pbm" | "pnm"
    )
}

/// Human-readable file type description for the Type column and Properties dialog.
pub fn classify_type_label(
    name: &str,
    is_dir: bool,
    is_symlink: bool,
    is_broken: bool,
) -> &'static str {
    if is_broken {
        return "Broken link";
    }
    if is_symlink && is_dir {
        return "Folder link";
    }
    if is_dir {
        return "Folder";
    }
    if is_symlink {
        return "Symbolic link";
    }
    let Some(ext) = path::extension(name) else {
        return "File";
    };
    match ext.to_ascii_lowercase().as_str() {
        "png" => "PNG image",
        "jpg" | "jpeg" => "JPEG image",
        "gif" => "GIF image",
        "bmp" => "BMP image",
        "qoi" => "QOI image",
        "ppm" | "pgm" | "pbm" | "pnm" => "PNM image",
        "svg" => "SVG image",
        "txt" | "log" => "Text file",
        "md" | "markdown" => "Markdown",
        "rs" => "Rust source",
        "toml" => "TOML config",
        "json" => "JSON data",
        "yaml" | "yml" => "YAML config",
        "conf" | "cfg" | "ini" => "Config file",
        "sh" => "Shell script",
        "py" => "Python script",
        "c" | "h" => "C source",
        "html" | "htm" => "HTML document",
        "css" => "Stylesheet",
        "csv" | "tsv" => "Spreadsheet",
        "pdf" => "PDF document",
        "tar" | "gz" | "tgz" | "zip" | "xz" | "zst" => "Archive",
        "wav" | "mp3" | "ogg" | "flac" => "Audio",
        "mp4" | "mkv" | "webm" => "Video",
        "elf" | "bin" => "Program",
        _ => "File",
    }
}

/// Constructs a [`FileEntry`] by inspecting `full_path` via `symlink_metadata`.
pub fn stat_entry(
    full_path: String,
    name: String,
    trash_info: Option<TrashEntry>,
    relative_dir: Option<String>,
) -> Option<FileEntry> {
    let lmeta = fs::symlink_metadata(&full_path).ok()?;
    let is_symlink = lmeta.is_symlink();
    let (is_dir, is_broken_symlink, symlink_target, size, mode, uid, gid, nlink, modified_secs) =
        if is_symlink {
            let target = fs::read_link(&full_path).ok();
            match fs::metadata(&full_path) {
                Ok(tmeta) => (
                    tmeta.is_dir(),
                    false,
                    target,
                    if tmeta.is_dir() { 0 } else { tmeta.len() },
                    lmeta.mode(),
                    lmeta.uid(),
                    lmeta.gid(),
                    lmeta.nlink() as u64,
                    system_time_to_secs(lmeta.modified().unwrap_or(UNIX_EPOCH)),
                ),
                Err(_) => (
                    false,
                    true,
                    target,
                    lmeta.len(),
                    lmeta.mode(),
                    lmeta.uid(),
                    lmeta.gid(),
                    lmeta.nlink() as u64,
                    system_time_to_secs(lmeta.modified().unwrap_or(UNIX_EPOCH)),
                ),
            }
        } else {
            (
                lmeta.is_dir(),
                false,
                None,
                if lmeta.is_dir() { 0 } else { lmeta.len() },
                lmeta.mode(),
                lmeta.uid(),
                lmeta.gid(),
                lmeta.nlink() as u64,
                system_time_to_secs(lmeta.modified().unwrap_or(UNIX_EPOCH)),
            )
        };

    let icon_name = if is_symlink {
        if is_dir { "folder-link" } else { "file-link" }
    } else {
        fe_theme::icon_for_file(&name, is_dir)
    };
    let type_label = classify_type_label(&name, is_dir, is_symlink, is_broken_symlink);
    let is_image = !is_dir && !is_broken_symlink && is_image_filename(&name);
    let is_hidden = name.starts_with('.');
    let name_lower = name.to_ascii_lowercase();

    Some(FileEntry {
        name,
        name_lower,
        path: full_path,
        is_dir,
        is_symlink,
        is_broken_symlink,
        symlink_target,
        size,
        mode,
        uid,
        gid,
        nlink,
        modified_secs,
        type_label,
        icon_name,
        is_image,
        is_hidden,
        trash_info,
        relative_dir,
    })
}

/// Reads and builds all entries for a regular directory.
pub fn load_directory(dir_path: &str, show_hidden: bool) -> OpResult<Vec<FileEntry>> {
    let raw =
        fs::read_dir(dir_path).map_err(|e| ops::format_op_error("open folder", dir_path, e))?;
    let mut out = Vec::new();
    for ent in raw {
        let Ok(ent) = ent else { continue };
        if !show_hidden && ent.file_name().starts_with('.') {
            continue;
        }
        let full = path::join(dir_path, &ent.file_name());
        if let Some(item) = stat_entry(full, ent.file_name(), None, None) {
            out.push(item);
        }
    }
    Ok(out)
}

/// Reads and builds all entries currently stored in the user's Trash directory.
pub fn load_trash_entries(trash_root: &str) -> OpResult<Vec<FileEntry>> {
    let items = ops::list_trash(trash_root)?;
    let mut out = Vec::with_capacity(items.len());
    for te in items {
        let name = te.trash_name.clone();
        let full = te.trashed_path.clone();
        if let Some(entry) = stat_entry(full, name, Some(te), None) {
            out.push(entry);
        }
    }
    Ok(out)
}

/// Polls a directory's modification timestamp token for live-refresh checks.
///
/// For the Trash view, combines the modification times of `Trash/files` and `Trash/info`.
pub fn folder_mtime_token(dir_path: &str, is_trash: bool) -> Option<(i64, u64)> {
    if is_trash {
        let files_dir = path::join(dir_path, "files");
        let info_dir = path::join(dir_path, "info");
        let m1 = fs::metadata(&files_dir)
            .ok()
            .map(|m| {
                (
                    system_time_to_secs(m.modified().unwrap_or(UNIX_EPOCH)),
                    m.len(),
                )
            })
            .unwrap_or((0, 0));
        let m2 = fs::metadata(&info_dir)
            .ok()
            .map(|m| {
                (
                    system_time_to_secs(m.modified().unwrap_or(UNIX_EPOCH)),
                    m.len(),
                )
            })
            .unwrap_or((0, 0));
        return Some((m1.0.wrapping_add(m2.0), m1.1.wrapping_add(m2.1)));
    }
    let meta = fs::metadata(dir_path).ok()?;
    Some((
        system_time_to_secs(meta.modified().unwrap_or(UNIX_EPOCH)),
        meta.len(),
    ))
}

/// Sorts entries in place according to `column`, `ascending`, and `folders_first`.
pub fn sort_entries(
    entries: &mut [FileEntry],
    column: SortColumn,
    ascending: bool,
    folders_first: bool,
) {
    entries.sort_by(|a, b| {
        if folders_first && a.is_dir != b.is_dir {
            return if a.is_dir {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let primary = match column {
            SortColumn::Name => a.name_lower.cmp(&b.name_lower),
            SortColumn::Size => a.size.cmp(&b.size),
            SortColumn::Type => a.type_label.cmp(b.type_label),
            SortColumn::Modified => a.modified_secs.cmp(&b.modified_secs),
        };
        let ordered = if ascending {
            primary
        } else {
            primary.reverse()
        };
        if ordered == Ordering::Equal {
            a.name_lower
                .cmp(&b.name_lower)
                .then_with(|| a.name.cmp(&b.name))
        } else {
            ordered
        }
    });
}

/// Formats a byte count using binary IEC units (`B`, `KiB`, `MiB`, `GiB`, `TiB`).
pub fn format_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format_scaled(bytes, KIB, "KiB")
    } else if bytes < GIB {
        format_scaled(bytes, MIB, "MiB")
    } else if bytes < TIB {
        format_scaled(bytes, GIB, "GiB")
    } else {
        format_scaled(bytes, TIB, "TiB")
    }
}

fn format_scaled(bytes: u64, unit: u64, suffix: &str) -> String {
    let tenths = (bytes.saturating_mul(10) + unit / 2) / unit;
    let whole = tenths / 10;
    let frac = tenths % 10;
    if whole >= 100 || frac == 0 {
        format!("{whole} {suffix}")
    } else {
        format!("{whole}.{frac} {suffix}")
    }
}

/// Formats a Unix timestamp as `YYYY-MM-DD HH:MM` UTC.
pub fn format_time_short(secs: i64) -> String {
    if secs <= 0 {
        return String::from("-");
    }
    let (y, mo, d, h, mi, _s) = ops::unix_secs_to_utc(secs);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// Formats Unix permission bits as a 10-character string (e.g. `drwxr-xr-x`).
pub fn format_mode_rwx(mode: u32, is_dir: bool, is_symlink: bool) -> String {
    let mut s = String::with_capacity(10);
    s.push(if is_symlink {
        'l'
    } else if is_dir {
        'd'
    } else {
        '-'
    });
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    for (mask, ch) in bits {
        s.push(if (mode & mask) != 0 { ch } else { '-' });
    }
    s
}

/// Splits an absolute path into breadcrumb `(label, full_path)` pairs.
pub fn split_breadcrumbs(dir_path: &str) -> Vec<(String, String)> {
    let norm = normalize_dir_path(dir_path);
    let mut out = vec![(String::from("/"), String::from("/"))];
    if norm == "/" {
        return out;
    }
    let mut cur = String::new();
    for part in norm.split('/').filter(|p| !p.is_empty()) {
        cur.push('/');
        cur.push_str(part);
        out.push((String::from(part), cur.clone()));
    }
    out
}

/// Synchronous recursive name search below `root_dir` (for tests and worker use).
pub fn search_folder_sync(
    root_dir: &str,
    query: &str,
    show_hidden: bool,
    cancel: &AtomicBool,
) -> Vec<FileEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    let mut stack: Vec<(String, String, usize)> = vec![(String::from(root_dir), String::new(), 0)];
    let mut visited_dirs = 0usize;

    while let Some((dir, rel, depth)) = stack.pop() {
        if cancel.load(AtomicOrd::Relaxed)
            || matches.len() >= MAX_SEARCH_RESULTS
            || visited_dirs >= MAX_SEARCH_DIRS
        {
            break;
        }
        visited_dirs += 1;
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for ent in entries {
            if cancel.load(AtomicOrd::Relaxed) || matches.len() >= MAX_SEARCH_RESULTS {
                break;
            }
            let Ok(ent) = ent else { continue };
            if !show_hidden && ent.file_name().starts_with('.') {
                continue;
            }
            let full = path::join(&dir, &ent.file_name());
            let Ok(lmeta) = fs::symlink_metadata(&full) else {
                continue;
            };
            let is_real_dir = lmeta.is_dir() && !lmeta.is_symlink();
            let name_lower = ent.file_name().to_ascii_lowercase();
            if name_lower.contains(&q) {
                let rel_opt = if rel.is_empty() {
                    None
                } else {
                    Some(rel.clone())
                };
                if let Some(item) = stat_entry(full.clone(), ent.file_name(), None, rel_opt) {
                    matches.push(item);
                }
            }
            if is_real_dir && depth < MAX_SEARCH_DEPTH {
                let child_rel = if rel.is_empty() {
                    ent.file_name()
                } else {
                    format!("{rel}/{}", ent.file_name())
                };
                stack.push((full, child_rel, depth + 1));
            }
        }
    }
    matches
}

/// Snapshot of the background recursive search worker.
#[derive(Clone, Debug)]
pub struct SearchSnapshot {
    /// Generation matching the active request.
    pub generation: u64,
    /// Whether the worker is still scanning subdirectories.
    pub running: bool,
    /// Whether scanning hit [`MAX_SEARCH_RESULTS`] or [`MAX_SEARCH_DIRS`].
    pub truncated: bool,
    /// Matches collected so far.
    pub results: Vec<FileEntry>,
}

struct SearchRequest {
    generation: u64,
    root_dir: String,
    query: String,
    show_hidden: bool,
}

struct SearchShared {
    pending: Option<SearchRequest>,
    shutdown: bool,
    snapshot: SearchSnapshot,
}

/// Background thread performing recursive filename search below the active folder.
pub struct SearchWorker {
    shared: Arc<(Mutex<SearchShared>, Condvar)>,
    gen_counter: Arc<AtomicU64>,
    cancel_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl SearchWorker {
    /// Spawns a reusable background search worker that wakes `proxy` when results arrive.
    pub fn new(proxy: Option<Proxy>) -> SearchWorker {
        let shared = Arc::new((
            Mutex::new(SearchShared {
                pending: None,
                shutdown: false,
                snapshot: SearchSnapshot {
                    generation: 0,
                    running: false,
                    truncated: false,
                    results: Vec::new(),
                },
            }),
            Condvar::new(),
        ));
        let gen_counter = Arc::new(AtomicU64::new(0));
        let cancel_flag = Arc::new(AtomicBool::new(false));

        let s_bg = Arc::clone(&shared);
        let g_bg = Arc::clone(&gen_counter);
        let c_bg = Arc::clone(&cancel_flag);

        let handle = thread::Builder::new()
            .name(String::from("files-search"))
            .spawn(move || search_worker_loop(s_bg, g_bg, c_bg, proxy))
            .ok();

        SearchWorker {
            shared,
            gen_counter,
            cancel_flag,
            handle,
        }
    }

    /// Starts (or replaces) a recursive search below `root_dir`, returning its generation ID.
    pub fn start(&self, root_dir: String, query: String, show_hidden: bool) -> u64 {
        let generation = self.gen_counter.fetch_add(1, AtomicOrd::SeqCst) + 1;
        self.cancel_flag.store(true, AtomicOrd::SeqCst);
        let (lock, cvar) = &*self.shared;
        let mut guard = lock_unpoison(lock);
        guard.snapshot = SearchSnapshot {
            generation,
            running: !query.trim().is_empty(),
            truncated: false,
            results: Vec::new(),
        };
        guard.pending = if query.trim().is_empty() {
            None
        } else {
            Some(SearchRequest {
                generation,
                root_dir,
                query,
                show_hidden,
            })
        };
        cvar.notify_one();
        generation
    }

    /// Cancels any active search and clears cached matches.
    pub fn clear(&self) {
        let generation = self.gen_counter.fetch_add(1, AtomicOrd::SeqCst) + 1;
        self.cancel_flag.store(true, AtomicOrd::SeqCst);
        let (lock, _) = &*self.shared;
        let mut guard = lock_unpoison(lock);
        guard.pending = None;
        guard.snapshot = SearchSnapshot {
            generation,
            running: false,
            truncated: false,
            results: Vec::new(),
        };
    }

    /// Returns a cloned snapshot of the latest search state.
    pub fn snapshot(&self) -> SearchSnapshot {
        let (lock, _) = &*self.shared;
        lock_unpoison(lock).snapshot.clone()
    }
}

impl Drop for SearchWorker {
    fn drop(&mut self) {
        self.gen_counter.fetch_add(1, AtomicOrd::SeqCst);
        self.cancel_flag.store(true, AtomicOrd::SeqCst);
        let (lock, cvar) = &*self.shared;
        {
            let mut guard = lock_unpoison(lock);
            guard.shutdown = true;
            guard.pending = None;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn search_worker_loop(
    shared: Arc<(Mutex<SearchShared>, Condvar)>,
    gen_counter: Arc<AtomicU64>,
    cancel_flag: Arc<AtomicBool>,
    proxy: Option<Proxy>,
) {
    let (lock, cvar) = &*shared;
    loop {
        let req = {
            let mut guard = lock_unpoison(lock);
            while !guard.shutdown && guard.pending.is_none() {
                guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if guard.shutdown {
                return;
            }
            let next = guard.pending.take();
            if next.is_some() {
                cancel_flag.store(false, AtomicOrd::SeqCst);
            }
            next
        };
        let Some(req) = req else { continue };
        if gen_counter.load(AtomicOrd::SeqCst) != req.generation {
            continue;
        }

        let q = req.query.trim().to_ascii_lowercase();
        let mut stack: Vec<(String, String, usize)> =
            vec![(req.root_dir.clone(), String::new(), 0)];
        let mut matches: Vec<FileEntry> = Vec::new();
        let mut visited_dirs = 0usize;
        let mut truncated = false;
        let mut last_published = 0usize;

        while let Some((dir, rel, depth)) = stack.pop() {
            if cancel_flag.load(AtomicOrd::Relaxed)
                || gen_counter.load(AtomicOrd::SeqCst) != req.generation
            {
                break;
            }
            if visited_dirs >= MAX_SEARCH_DIRS || matches.len() >= MAX_SEARCH_RESULTS {
                truncated = true;
                break;
            }
            visited_dirs += 1;
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for ent in entries {
                if cancel_flag.load(AtomicOrd::Relaxed)
                    || gen_counter.load(AtomicOrd::SeqCst) != req.generation
                {
                    break;
                }
                let Ok(ent) = ent else { continue };
                if !req.show_hidden && ent.file_name().starts_with('.') {
                    continue;
                }
                let full = path::join(&dir, &ent.file_name());
                let Ok(lmeta) = fs::symlink_metadata(&full) else {
                    continue;
                };
                let is_real_dir = lmeta.is_dir() && !lmeta.is_symlink();
                if ent.file_name().to_ascii_lowercase().contains(&q) {
                    let rel_opt = if rel.is_empty() {
                        None
                    } else {
                        Some(rel.clone())
                    };
                    if let Some(item) = stat_entry(full.clone(), ent.file_name(), None, rel_opt) {
                        matches.push(item);
                    }
                    if matches.len() >= MAX_SEARCH_RESULTS {
                        truncated = true;
                        break;
                    }
                }
                if is_real_dir && depth < MAX_SEARCH_DEPTH {
                    let child_rel = if rel.is_empty() {
                        ent.file_name()
                    } else {
                        format!("{rel}/{}", ent.file_name())
                    };
                    stack.push((full, child_rel, depth + 1));
                }
            }

            if matches.len().saturating_sub(last_published) >= 32 {
                last_published = matches.len();
                let mut guard = lock_unpoison(lock);
                if guard.snapshot.generation == req.generation {
                    guard.snapshot.results = matches.clone();
                    guard.snapshot.truncated = truncated;
                }
                drop(guard);
                if let Some(ref p) = proxy {
                    p.wake();
                }
            }
        }

        if gen_counter.load(AtomicOrd::SeqCst) == req.generation {
            let mut guard = lock_unpoison(lock);
            if guard.snapshot.generation == req.generation {
                guard.snapshot.results = matches;
                guard.snapshot.truncated = truncated;
                guard.snapshot.running = false;
            }
            drop(guard);
            if let Some(ref p) = proxy {
                p.wake();
            }
        }
    }
}
