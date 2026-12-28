//! Storage discovery, mount table setup and defaults upgrade copy.
//!
//! Matches `DESIGN.md` section 3:
//! - `/dev`, `/proc`, `/tmp`, `/run` are already mounted by the kernel and are
//!   never remounted here.
//! - Searches `/dev/sd*` and `/dev/usb*` for an ext2 partition labelled
//!   `ferrite-data`, waiting up to 20 seconds for USB storage.
//! - Falls back to `tmpfs` on `/data` with a warning and
//!   `/run/no-persistent-storage` when no data partition is usable.
//! - Copies missing default files from `/usr/share/defaults/etc` into
//!   `/data/etc` without overwriting existing files and records the defaults
//!   version for future upgrades.
//! - Bind-mounts `/etc`, `/home`, `/var` and mounts FAT32 `/boot`.

use alloc::string::String;
use alloc::vec::Vec;

use fe_ulib::fs::{self, File, OpenOptions, Permissions};
use fe_ulib::io::{Read, Write};
use fe_ulib::prelude::*;
use fe_ulib::time::Duration;
use fe_ulib::{Errno, Result, path, process};

use crate::log::InitLog;
use crate::sys::System;

/// Expected ext2 volume label for the persistent data partition.
pub const DATA_LABEL: &str = "ferrite-data";

/// Expected FAT32 volume label for the boot partition.
pub const BOOT_LABEL: &str = "BOOT";

/// Default wait limit for USB storage enumeration.
pub const STORAGE_WAIT_LIMIT: Duration = Duration::from_secs(20);

/// Polling interval while waiting for USB storage devices to appear.
pub const STORAGE_POLL_STEP: Duration = Duration::from_millis(200);

/// Notification flag written when `/data` falls back to `tmpfs`.
pub const NO_PERSISTENT_STORAGE_FLAG: &str = "/run/no-persistent-storage";

/// Defaults version file inside the read-only system image.
pub const DEFAULTS_VERSION_SRC: &str = "/usr/share/defaults/version";

/// Defaults `/etc` source directory inside the read-only system image.
pub const DEFAULTS_ETC_SRC: &str = "/usr/share/defaults/etc";

/// Persisted defaults version marker inside `/data`.
pub const DEFAULTS_VERSION_DST: &str = "/data/var/lib/defaults-version";

/// Maximum directory nesting copied from `/usr/share/defaults/etc`.
const MAX_COPY_DEPTH: usize = 16;

/// Ext2 superblock offset and constants (matches `fe-ext2`).
const EXT2_SUPER_OFFSET: u64 = 1024;
const EXT2_SUPER_READ: usize = 256;
const EXT2_MAGIC: u16 = 0xEF53;

/// Timing options for storage discovery (shortened in unit tests).
#[derive(Clone, Copy, Debug)]
pub struct MountOptions {
    /// Maximum time to wait for a `ferrite-data` partition to appear.
    pub wait_limit: Duration,
    /// Delay between `/dev` scans while waiting.
    pub poll_step: Duration,
}

impl Default for MountOptions {
    fn default() -> Self {
        Self {
            wait_limit: STORAGE_WAIT_LIMIT,
            poll_step: STORAGE_POLL_STEP,
        }
    }
}

/// Summary of what [`mount_system`] mounted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountReport {
    /// Device mounted at `/data`, or `None` if `tmpfs` fallback was used.
    pub data_device: Option<String>,
    /// True when `/data` is backed by `tmpfs`.
    pub tmpfs_fallback: bool,
    /// Device mounted at `/boot`, if found and mounted.
    pub boot_device: Option<String>,
    /// Number of missing default files copied into `/data/etc`.
    pub defaults_copied: usize,
    /// Defaults version recorded after copy or upgrade check.
    pub defaults_version: String,
}

/// Returns true when a `/dev` entry name is a candidate disk or partition.
pub fn is_storage_device_name(name: &str) -> bool {
    let rest = name.strip_prefix("sd").or_else(|| name.strip_prefix("usb"));
    let Some(rest) = rest else {
        return false;
    };
    let mut bytes = rest.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut saw_p = false;
    let mut digits_after_p = false;
    for b in bytes {
        if b == b'p' && !saw_p {
            saw_p = true;
        } else if b.is_ascii_digit() {
            if saw_p {
                digits_after_p = true;
            }
        } else {
            return false;
        }
    }
    !saw_p || digits_after_p
}

/// Returns true when `name` names a partition (`*p<N>`) rather than a whole disk.
fn is_partition_name(name: &str) -> bool {
    name.contains('p')
}

/// Extracts the ext2 volume label from a superblock slice (at least 136 bytes).
pub fn parse_ext2_superblock_label(sb: &[u8]) -> Option<&str> {
    if sb.len() < 136 {
        return None;
    }
    let magic = u16::from_le_bytes([sb[56], sb[57]]);
    if magic != EXT2_MAGIC {
        return None;
    }
    let log_block_size = u32::from_le_bytes([sb[24], sb[25], sb[26], sb[27]]);
    let rev_level = u32::from_le_bytes([sb[76], sb[77], sb[78], sb[79]]);
    if log_block_size > 2 || rev_level > 1 {
        return None;
    }
    let raw = &sb[120..136];
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    core::str::from_utf8(&raw[..end]).ok()
}

/// Returns true when a 512-byte boot sector looks like FAT32 (and optionally matches `BOOT`).
pub fn probe_fat32_sector(sector: &[u8]) -> Option<String> {
    if sector.len() < 512 || sector[510] != 0x55 || sector[511] != 0xAA {
        return None;
    }
    if !sector[82..90].starts_with(b"FAT32") {
        return None;
    }
    let raw_label = &sector[71..82];
    let text = core::str::from_utf8(raw_label).ok()?.trim();
    Some(String::from(text))
}

/// Lists storage devices under `/dev`, ordering partitions before whole disks.
fn storage_candidates(sys: &dyn System) -> Vec<String> {
    let Ok(names) = sys.list_dev() else {
        return Vec::new();
    };
    let mut parts: Vec<String> = names
        .into_iter()
        .filter(|n| is_storage_device_name(n))
        .collect();
    parts.sort_by(|a, b| {
        let a_part = is_partition_name(a);
        let b_part = is_partition_name(b);
        b_part.cmp(&a_part).then_with(|| a.cmp(b))
    });
    parts
}

/// Checks whether `/dev/<dev_name>` has an ext2 superblock labelled `ferrite-data`.
fn has_ext2_label(sys: &dyn System, dev_name: &str, expected: &str) -> bool {
    let mut sb = [0u8; EXT2_SUPER_READ];
    let Ok(n) = sys.read_dev_at(dev_name, EXT2_SUPER_OFFSET, &mut sb) else {
        return false;
    };
    parse_ext2_superblock_label(&sb[..n]) == Some(expected)
}

/// Finds the first device labelled `ferrite-data`, waiting up to `opts.wait_limit`.
pub fn find_data_partition(sys: &mut dyn System, opts: MountOptions) -> Option<String> {
    let start = sys.now_monotonic();
    loop {
        for dev in storage_candidates(sys) {
            if has_ext2_label(sys, &dev, DATA_LABEL) {
                return Some(format!("/dev/{dev}"));
            }
        }
        let elapsed = sys.now_monotonic().saturating_sub(start);
        if elapsed >= opts.wait_limit {
            return None;
        }
        let remaining = opts.wait_limit.saturating_sub(elapsed);
        let step = opts.poll_step.min(remaining);
        if step.is_zero() {
            return None;
        }
        sys.sleep(step);
    }
}

/// Derives sibling partition 1 (e.g. `/dev/usb0p2` -> `usb0p1`) when available.
fn sibling_boot_partition(data_dev: &str) -> Option<String> {
    let name = data_dev.strip_prefix("/dev/")?;
    let (disk, part) = name.rsplit_once('p')?;
    if disk.is_empty() || part == "1" {
        return None;
    }
    Some(format!("{disk}p1"))
}

/// Finds the FAT32 boot partition, preferring partition 1 on the data disk.
pub fn find_boot_partition(sys: &dyn System, data_device: Option<&str>) -> Option<String> {
    let candidates = storage_candidates(sys);
    if let Some(data_dev) = data_device
        && let Some(sib) = sibling_boot_partition(data_dev)
        && candidates.iter().any(|c| c == &sib)
    {
        let mut sector = [0u8; 512];
        if sys
            .read_dev_at(&sib, 0, &mut sector)
            .is_ok_and(|n| probe_fat32_sector(&sector[..n]).is_some())
        {
            return Some(format!("/dev/{sib}"));
        }
    }

    let mut fallback_fat = None;
    for dev in candidates {
        if data_device == Some(format!("/dev/{dev}").as_str()) {
            continue;
        }
        let mut sector = [0u8; 512];
        let Ok(n) = sys.read_dev_at(&dev, 0, &mut sector) else {
            continue;
        };
        if let Some(label) = probe_fat32_sector(&sector[..n]) {
            if label.eq_ignore_ascii_case(BOOT_LABEL) {
                return Some(format!("/dev/{dev}"));
            }
            if fallback_fat.is_none() {
                fallback_fat = Some(format!("/dev/{dev}"));
            }
        }
    }
    fallback_fat
}

/// Returns true when a directory entry name matches a temporary file left by an
/// interrupted default seeding pass (`<name>.tmp.<pid>` or `<name>.tmp.<pid>.<n>`).
fn is_seeding_temp_name(name: &str) -> bool {
    let Some((prefix, rest)) = name.rsplit_once(".tmp.") else {
        return false;
    };
    if prefix.is_empty() || rest.is_empty() {
        return false;
    }
    rest.split('.')
        .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
}

/// Removes stray temporary seeding files left in `dst_dir` after an earlier power cut.
fn cleanup_temp_entries(dst_dir: &str) {
    let Ok(rd) = fs::read_dir(dst_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        if is_seeding_temp_name(&name) {
            let full = entry.path();
            if fs::symlink_metadata(&full).is_ok_and(|m| !m.is_dir()) {
                let _ = fs::remove_file(&full);
            }
        }
    }
}

/// Flushes a directory's metadata if the underlying file system supports directory fsync.
fn sync_parent_dir(dst_path: &str) {
    if let Some(dir) = path::parent(dst_path)
        && !dir.is_empty()
        && let Ok(handle) = File::open(dir)
    {
        let _ = handle.sync_all();
    }
}

/// Copies one regular file via a sibling temporary file, `sync_all`, and atomic `rename`
/// so a power cut never leaves a half-written configuration file at `dst_path`.
fn copy_file_atomic(src_path: &str, dst_path: &str) -> Result<()> {
    let mut src = File::open(src_path)?;
    let src_meta = src.metadata()?;
    let mode = src_meta.mode() & 0o777;
    let pid = process::id();

    let mut seq = 0u32;
    let (tmp_path, mut tmp_file) = loop {
        let candidate = if seq == 0 {
            format!("{dst_path}.tmp.{pid}")
        } else {
            format!("{dst_path}.tmp.{pid}.{seq}")
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(Errno::EEXIST) if seq < 1024 => seq += 1,
            Err(e) => return Err(e),
        }
    };

    let result = (|| -> Result<()> {
        let mut buf = [0u8; 8192];
        loop {
            match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => tmp_file.write_all(&buf[..n])?,
                Err(Errno::EINTR) => continue,
                Err(e) => return Err(e),
            }
        }
        match fs::set_permissions(&tmp_path, Permissions::from_mode(mode)) {
            Ok(()) | Err(Errno::EOPNOTSUPP) => {}
            Err(e) => return Err(e),
        }
        tmp_file.sync_all()?;
        drop(tmp_file);
        fs::rename(&tmp_path, dst_path)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return result;
    }
    sync_parent_dir(dst_path);
    Ok(())
}

/// Creates a symlink atomically via a temporary sibling symlink and `rename`.
fn copy_symlink_atomic(target: &str, dst_path: &str) -> Result<()> {
    let pid = process::id();
    let mut seq = 0u32;
    let tmp_path = loop {
        let candidate = if seq == 0 {
            format!("{dst_path}.tmp.{pid}")
        } else {
            format!("{dst_path}.tmp.{pid}.{seq}")
        };
        match fs::symlink(target, &candidate) {
            Ok(()) => break candidate,
            Err(Errno::EEXIST) if seq < 1024 => seq += 1,
            Err(e) => return Err(e),
        }
    };
    if let Err(e) = fs::rename(&tmp_path, dst_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    sync_parent_dir(dst_path);
    Ok(())
}

/// Copies missing files from `src_dir` into `dst_dir` without overwriting any existing file.
fn copy_missing_tree(src_dir: &str, dst_dir: &str, depth: usize, copied: &mut usize) -> Result<()> {
    if depth >= MAX_COPY_DEPTH {
        return Err(Errno::ELOOP);
    }
    fs::create_dir_all(dst_dir)?;
    cleanup_temp_entries(dst_dir);
    let entries = match fs::read_dir(src_dir) {
        Ok(rd) => rd,
        Err(Errno::ENOENT) => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut items: Vec<fs::DirEntry> = Vec::new();
    for entry in entries {
        items.push(entry?);
    }
    items.sort_by_key(fs::DirEntry::file_name);

    for entry in items {
        let name = entry.file_name();
        let src_path = entry.path();
        let dst_path = path::join(dst_dir, &name);
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.is_dir() {
            copy_missing_tree(&src_path, &dst_path, depth + 1, copied)?;
        } else if meta.is_file() {
            if fs::symlink_metadata(&dst_path).is_err() {
                copy_file_atomic(&src_path, &dst_path)?;
                *copied += 1;
            }
        } else if meta.is_symlink() && fs::symlink_metadata(&dst_path).is_err() {
            let target = fs::read_link(&src_path)?;
            copy_symlink_atomic(&target, &dst_path)?;
            *copied += 1;
        }
    }
    Ok(())
}

/// Synchronizes missing default configuration files into `/data/etc` and records the version.
pub fn sync_defaults(sys: &dyn System, log: &mut InitLog) -> Result<(usize, String)> {
    let src_version = fs::read_to_string(&sys.resolve(DEFAULTS_VERSION_SRC))
        .map(|s| String::from(s.trim()))
        .unwrap_or_else(|_| String::from(env!("CARGO_PKG_VERSION")));
    let dst_version_path = sys.resolve(DEFAULTS_VERSION_DST);
    let recorded = fs::read_to_string(&dst_version_path)
        .ok()
        .map(|s| String::from(s.trim()));

    if recorded.as_deref() == Some(src_version.as_str()) {
        return Ok((0, src_version));
    }

    let mut copied = 0usize;
    let src_etc = sys.resolve(DEFAULTS_ETC_SRC);
    let dst_etc = sys.resolve("/data/etc");
    if fs::metadata(&src_etc).is_ok_and(|m| m.is_dir()) {
        copy_missing_tree(&src_etc, &dst_etc, 0, &mut copied)?;
    }

    let version_line = format!("{src_version}\n");
    if let Err(e) = fs::write_atomic(&dst_version_path, &version_line) {
        log.warn(
            sys.now_monotonic(),
            &format!("Cannot record defaults version at {DEFAULTS_VERSION_DST}: {e}"),
        );
    }
    Ok((copied, src_version))
}

/// Runs the full mount table sequence for pid 1.
///
/// Never remounts `/dev`, `/proc`, `/tmp` or `/run`.
pub fn mount_system(
    sys: &mut dyn System,
    opts: MountOptions,
    log: &mut InitLog,
) -> Result<MountReport> {
    let mut data_device = find_data_partition(sys, opts);
    let mut tmpfs_fallback = false;

    if let Some(dev) = data_device.clone() {
        match sys.mount(&dev, "/data", "ext2", 0) {
            Ok(()) => {
                log.info(
                    sys.now_monotonic(),
                    &format!("Mounted {dev} on /data (ext2)"),
                );
            }
            Err(e) => {
                log.warn(
                    sys.now_monotonic(),
                    &format!("Failed to mount {dev} on /data: {e}, falling back to tmpfs"),
                );
                data_device = None;
            }
        }
    }

    if data_device.is_none() {
        sys.mount("tmpfs", "/data", "tmpfs", 0)?;
        tmpfs_fallback = true;
        log.warn(
            sys.now_monotonic(),
            "No ferrite-data partition found, mounted tmpfs on /data with no persistent storage",
        );
        let flag_path = sys.resolve(NO_PERSISTENT_STORAGE_FLAG);
        if let Some(parent) = path::parent(&flag_path) {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write_atomic(
            &flag_path,
            "Mounted tmpfs on /data because no ferrite-data partition was available\n",
        );
    }

    for dir in [
        "/data/etc",
        "/data/etc/services",
        "/data/home",
        "/data/var",
        "/data/var/log",
        "/data/var/lib",
    ] {
        let resolved = sys.resolve(dir);
        fs::create_dir_all(&resolved)?;
        let _ = fs::set_permissions(&resolved, Permissions::from_mode(0o755));
    }

    let (defaults_copied, defaults_version) = match sync_defaults(sys, log) {
        Ok(res) => res,
        Err(e) => {
            log.warn(
                sys.now_monotonic(),
                &format!("Failed to copy default configuration files: {e}"),
            );
            (0, String::from(env!("CARGO_PKG_VERSION")))
        }
    };

    for (src, dst) in [
        ("/data/etc", "/etc"),
        ("/data/home", "/home"),
        ("/data/var", "/var"),
    ] {
        sys.mount(src, dst, "bind", 0)?;
    }

    let boot_device = match find_boot_partition(sys, data_device.as_deref()) {
        Some(dev) => match sys.mount(&dev, "/boot", "fat", 0) {
            Ok(()) => {
                log.info(
                    sys.now_monotonic(),
                    &format!("Mounted {dev} on /boot (fat)"),
                );
                Some(dev)
            }
            Err(e) => {
                log.warn(
                    sys.now_monotonic(),
                    &format!("Failed to mount {dev} on /boot: {e}"),
                );
                None
            }
        },
        None => {
            log.warn(
                sys.now_monotonic(),
                "No FAT32 boot partition found for /boot",
            );
            None
        }
    };

    Ok(MountReport {
        data_device,
        tmpfs_fallback,
        boot_device,
        defaults_copied,
        defaults_version,
    })
}

/// Unmounts file systems in reverse order during shutdown.
///
/// Leaves kernel mounts (`/dev`, `/proc`, `/tmp`, `/run`) untouched.
pub fn unmount_system(sys: &mut dyn System, has_boot: bool, log: &mut InitLog) {
    let mut targets: Vec<&str> = Vec::new();
    if has_boot {
        targets.push("/boot");
    }
    targets.extend_from_slice(&["/var", "/home", "/etc", "/data"]);
    for target in targets {
        match sys.umount(target) {
            Ok(()) | Err(Errno::ENOENT | Errno::EINVAL) => {}
            Err(e) => {
                log.warn(
                    sys.now_monotonic(),
                    &format!("Failed to unmount {target}: {e}"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::mock::MockSystem;

    fn fast_opts() -> MountOptions {
        MountOptions {
            wait_limit: Duration::from_secs(20),
            poll_step: Duration::from_secs(1),
        }
    }

    #[test]
    fn finds_delayed_usb_data_partition_and_boot_without_remounting_kernel_fs() {
        let mut sys = MockSystem::new("mount-usb");
        let mut log = InitLog::new(false);

        // Add unrelated disk immediately, then USB boot + data at 5 seconds.
        sys.add_device(
            "sd0p1",
            Duration::ZERO,
            MockSystem::make_ext2_image("other"),
        );
        sys.add_device(
            "usb0p1",
            Duration::from_secs(5),
            MockSystem::make_fat32_image("BOOT"),
        );
        sys.add_device(
            "usb0p2",
            Duration::from_secs(5),
            MockSystem::make_ext2_image("ferrite-data"),
        );

        // Seed defaults in /usr/share/defaults.
        fs::write(&sys.resolve(DEFAULTS_VERSION_SRC), "2026.1\n").unwrap();
        fs::write(
            &sys.resolve("/usr/share/defaults/etc/ferrite.conf"),
            "hostname = ferrite\n",
        )
        .unwrap();
        fs::write(
            &sys.resolve("/usr/share/defaults/etc/services/sshd.conf"),
            "exec = /bin/sshd\n",
        )
        .unwrap();

        let report = mount_system(&mut sys, fast_opts(), &mut log).unwrap();
        assert_eq!(report.data_device.as_deref(), Some("/dev/usb0p2"));
        assert!(!report.tmpfs_fallback);
        assert_eq!(report.boot_device.as_deref(), Some("/dev/usb0p1"));
        assert_eq!(report.defaults_copied, 2);
        assert_eq!(report.defaults_version, "2026.1");
        assert_eq!(sys.now_monotonic(), Duration::from_secs(5));
        assert!(!fs::exists(&sys.resolve(NO_PERSISTENT_STORAGE_FLAG)));

        // Never remount /dev, /proc, /tmp or /run.
        for call in &sys.mounts {
            assert!(
                !matches!(call.target.as_str(), "/dev" | "/proc" | "/tmp" | "/run"),
                "unexpected mount target: {}",
                call.target
            );
        }

        // Bind-mounted /etc reflects copied defaults.
        assert_eq!(
            fs::read_to_string(&sys.resolve("/etc/ferrite.conf")).unwrap(),
            "hostname = ferrite\n"
        );
        assert_eq!(
            fs::read_to_string(&sys.resolve("/etc/services/sshd.conf")).unwrap(),
            "exec = /bin/sshd\n"
        );
        assert_eq!(
            fs::read_to_string(&sys.resolve(DEFAULTS_VERSION_DST)).unwrap(),
            "2026.1\n"
        );
    }

    #[test]
    fn falls_back_to_tmpfs_after_20s_and_creates_flag_file() {
        let mut sys = MockSystem::new("mount-tmpfs");
        let mut log = InitLog::new(false);

        let report = mount_system(&mut sys, fast_opts(), &mut log).unwrap();
        assert_eq!(report.data_device, None);
        assert!(report.tmpfs_fallback);
        assert_eq!(sys.now_monotonic(), Duration::from_secs(20));
        assert!(fs::exists(&sys.resolve(NO_PERSISTENT_STORAGE_FLAG)));
        assert_eq!(sys.mounts[0].fs_type, "tmpfs");
        assert_eq!(sys.mounts[0].target, "/data");
    }

    #[test]
    fn defaults_upgrade_preserves_modified_files_and_adds_new_ones() {
        let mut sys = MockSystem::new("mount-upgrade");
        let mut log = InitLog::new(false);
        sys.add_device(
            "sd0p2",
            Duration::ZERO,
            MockSystem::make_ext2_image("ferrite-data"),
        );

        fs::write(&sys.resolve(DEFAULTS_VERSION_SRC), "1\n").unwrap();
        fs::write(
            &sys.resolve("/usr/share/defaults/etc/ferrite.conf"),
            "hostname = default\n",
        )
        .unwrap();

        let first = mount_system(&mut sys, fast_opts(), &mut log).unwrap();
        assert_eq!(first.defaults_copied, 1);

        // User modifies ferrite.conf.
        fs::write(
            &sys.resolve("/data/etc/ferrite.conf"),
            "hostname = custom\n",
        )
        .unwrap();

        // Same version does nothing.
        let (copied_same, _) = sync_defaults(&sys, &mut log).unwrap();
        assert_eq!(copied_same, 0);

        // System image upgrades to version 2 with updated ferrite.conf and a new file.
        fs::write(&sys.resolve(DEFAULTS_VERSION_SRC), "2\n").unwrap();
        fs::write(
            &sys.resolve("/usr/share/defaults/etc/ferrite.conf"),
            "hostname = v2-default\n",
        )
        .unwrap();
        fs::write(&sys.resolve("/usr/share/defaults/etc/motd"), "Welcome\n").unwrap();

        let (copied_v2, version_v2) = sync_defaults(&sys, &mut log).unwrap();
        assert_eq!(copied_v2, 1);
        assert_eq!(version_v2, "2");
        assert_eq!(
            fs::read_to_string(&sys.resolve("/data/etc/ferrite.conf")).unwrap(),
            "hostname = custom\n"
        );
        assert_eq!(
            fs::read_to_string(&sys.resolve("/data/etc/motd")).unwrap(),
            "Welcome\n"
        );
    }

    #[test]
    fn rejects_invalid_ext2_superblocks_and_names() {
        assert!(is_storage_device_name("sd0"));
        assert!(is_storage_device_name("sd0p2"));
        assert!(is_storage_device_name("usb1p1"));
        assert!(!is_storage_device_name("tty0"));
        assert!(!is_storage_device_name("usb0p"));
        assert!(!is_storage_device_name("sda"));

        let short = [0u8; 64];
        assert_eq!(parse_ext2_superblock_label(&short), None);

        let mut bad_magic = MockSystem::make_ext2_image("ferrite-data");
        bad_magic[1024 + 56] = 0;
        assert_eq!(parse_ext2_superblock_label(&bad_magic[1024..]), None);
    }

    #[test]
    fn atomic_default_seeding_cleans_leftover_temp_files_and_preserves_existing() {
        let mut sys = MockSystem::new("mount-atomic-seed");
        let mut log = InitLog::new(false);
        sys.add_device(
            "sd0p2",
            Duration::ZERO,
            MockSystem::make_ext2_image("ferrite-data"),
        );

        fs::write(&sys.resolve(DEFAULTS_VERSION_SRC), "2026.2\n").unwrap();
        fs::write(
            &sys.resolve("/usr/share/defaults/etc/services/sshd.conf"),
            "exec = /bin/sshd\nrestart = always\n",
        )
        .unwrap();
        fs::write(
            &sys.resolve("/usr/share/defaults/etc/ferrite.conf"),
            "hostname = ferrite\n",
        )
        .unwrap();

        // Simulate a power cut on a prior boot that left partial temp files behind
        // alongside one already-completed config file.
        fs::create_dir_all(&sys.resolve("/data/etc/services")).unwrap();
        fs::write(
            &sys.resolve("/data/etc/services/sshd.conf.tmp.1"),
            "exec = /bin/ss",
        )
        .unwrap();
        fs::write(
            &sys.resolve("/data/etc/ferrite.conf"),
            "hostname = preserved\n",
        )
        .unwrap();

        let report = mount_system(&mut sys, fast_opts(), &mut log).unwrap();
        assert_eq!(report.defaults_copied, 1);
        assert!(!fs::exists(
            &sys.resolve("/data/etc/services/sshd.conf.tmp.1")
        ));
        assert_eq!(
            fs::read_to_string(&sys.resolve("/etc/services/sshd.conf")).unwrap(),
            "exec = /bin/sshd\nrestart = always\n"
        );
        assert_eq!(
            fs::read_to_string(&sys.resolve("/etc/ferrite.conf")).unwrap(),
            "hostname = preserved\n"
        );
    }

    #[test]
    fn unmount_order_skips_kernel_mounts() {
        let mut sys = MockSystem::new("umount-order");
        let mut log = InitLog::new(false);
        unmount_system(&mut sys, true, &mut log);
        assert_eq!(sys.umounts, ["/boot", "/var", "/home", "/etc", "/data"]);
    }
}
