//! Shared host, boot partition and romfs path constants for `xtask`.
//!
//! Both image construction (`build`, `image`, `flash`, `update`) and emulation
//! (`run`, `test`) read paths from this module so host artifacts, FAT32 boot
//! entries and romfs paths stay aligned with `user/init` and `DESIGN.md`.

use std::env;
use std::path::{Path, PathBuf};

/// Target triple for the kernel binary (`no_std`, soft-float).
pub const TARGET_KERNEL: &str = "aarch64-unknown-none-softfloat";

/// Target triple for user space programs.
pub const TARGET_USER: &str = "aarch64-unknown-none";

/// Flat kernel binary filename on host and on `/boot`.
pub const KERNEL_IMAGE_NAME: &str = "kernel8.img";

/// Previous kernel backup filename kept on `/boot` during updates.
pub const KERNEL_IMAGE_PREV_NAME: &str = "kernel8.img.prev";

/// Initial ramdisk romfs image filename on host and on `/boot`.
pub const SYSTEM_IMAGE_NAME: &str = "system.img";

/// Previous system image backup filename kept on `/boot` during updates.
pub const SYSTEM_IMAGE_PREV_NAME: &str = "system.img.prev";

/// Default full MBR disk image filename under `$CARGO_TARGET_DIR`.
pub const DISK_IMAGE_NAME: &str = "ferrite.img";

/// Raspberry Pi 4B device tree blob filename.
pub const DTB_NAME: &str = "bcm2711-rpi-4-b.dtb";

/// Raspberry Pi firmware configuration filename on `/boot`.
pub const CONFIG_TXT_NAME: &str = "config.txt";

/// First-boot setup file name on the FAT32 boot partition.
pub const SETUP_CONF_NAME: &str = "setup.conf";

/// Renamed first-boot setup file after `init` removes secrets.
pub const SETUP_CONF_DONE_NAME: &str = "setup.conf.done";

/// Physical load address for `kernel8.img` (`kernel_address=0x200000`).
pub const KERNEL_LOAD_ADDR: u64 = 0x0020_0000;

/// Physical load address for `system.img` (`initramfs system.img 0x02000000`).
pub const INITRAMFS_LOAD_ADDR: u64 = 0x0200_0000;

/// Boot firmware files copied verbatim from `third_party/firmware` to `/boot`.
pub const BOOT_FIRMWARE_FILES: &[&str] =
    &["start4.elf", "fixup4.dat", DTB_NAME, "LICENCE.broadcom"];

/// IBM Plex font files and licence copied from `third_party/fonts/plex`.
pub const PLEX_FONT_FILES: &[&str] = &[
    "IBMPlexSans-Regular.ttf",
    "IBMPlexSans-Medium.ttf",
    "IBMPlexSans-SemiBold.ttf",
    "IBMPlexMono-Regular.ttf",
    "IBMPlexMono-SemiBold.ttf",
    "LICENSE.txt",
];

/// Disk sector size in bytes.
pub const SECTOR_SIZE: u64 = 512;

/// Partition start alignment in bytes (from `fe-fat`).
pub const PARTITION_ALIGNMENT: u64 = fe_fat::ALIGNMENT;

/// MBR partition type for the FAT32 LBA boot partition (`0x0C`).
pub const MBR_TYPE_FAT32_LBA: u8 = fe_fat::mbr_type::FAT32_LBA;

/// MBR partition type for the ext2 data partition (`0x83`).
pub const MBR_TYPE_LINUX: u8 = fe_fat::mbr_type::LINUX;

/// FAT32 boot partition volume label (max 11 uppercase ASCII characters).
pub const BOOT_PARTITION_LABEL: &str = "BOOT";

/// ext2 data partition volume label searched by `init`.
pub const DATA_PARTITION_LABEL: &str = "ferrite-data";

/// Default FAT32 boot partition size: 256 MiB.
pub const BOOT_PARTITION_SIZE_BYTES: u64 = 256 * 1024 * 1024;

/// Minimum FAT32 boot partition size: 64 MiB.
pub const MIN_BOOT_SIZE_BYTES: u64 = 64 * 1024 * 1024;

/// Default total disk image size: 1 GiB.
pub const DEFAULT_DISK_SIZE_BYTES: u64 = 1024 * 1024 * 1024;

/// Minimum total disk image size: 320 MiB (alignment + 256 MiB boot + data).
pub const MIN_DISK_SIZE_BYTES: u64 = 320 * 1024 * 1024;

/// Maximum removable device size `flash` will write to: 256 GB.
pub const MAX_FLASH_DEVICE_BYTES: u64 = 256_000_000_000;

/// Mounted path of the FAT32 boot partition on Ferrite OS.
pub const TARGET_BOOT_DIR: &str = "/boot";

/// Mounted path of the first-boot setup file read by `init`.
pub const TARGET_SETUP_CONF: &str = "/boot/setup.conf";

/// Mounted path of the redacted first-boot record written by `init`.
pub const TARGET_SETUP_CONF_DONE: &str = "/boot/setup.conf.done";

/// Empty top-level mount point directories required inside `system.img`.
pub const ROMFS_MOUNT_POINTS: &[&str] = &[
    "dev", "proc", "tmp", "run", "data", "etc", "home", "var", "boot",
];

/// Romfs directory holding executable binaries and applet symlinks.
pub const ROMFS_BIN_DIR: &str = "bin";

/// Romfs path for pid 1.
pub const ROMFS_INIT_BIN: &str = "bin/init";

/// Romfs path for the shell binary.
pub const ROMFS_SH_BIN: &str = "bin/sh";

/// Romfs path for the setuid-root `accounts` multi-call binary (mode `0o4755`).
pub const ROMFS_ACCOUNTS_BIN: &str = "bin/accounts";

/// File mode for `/bin/accounts` (set-user-id root).
pub const ACCOUNTS_BIN_MODE: u16 = 0o4755;

/// Standard file mode for regular executable binaries in `/bin`.
pub const BIN_MODE: u16 = 0o755;

/// Romfs path for the `coreutils` multi-call binary.
pub const ROMFS_COREUTILS_BIN: &str = "bin/coreutils";

/// Romfs path for the `sysutils` multi-call binary.
pub const ROMFS_SYSUTILS_BIN: &str = "bin/sysutils";

/// Romfs root for read-only shared application data.
pub const ROMFS_USR_SHARE_DIR: &str = "usr/share";

/// Romfs directory for IBM Plex fonts and their licence file.
pub const ROMFS_FONTS_PLEX_DIR: &str = "usr/share/fonts/plex";

/// Romfs directory for documentation and help pages.
pub const ROMFS_DOC_DIR: &str = "usr/share/doc";

/// Romfs root for default configuration templates copied into `/data` by `init`.
pub const ROMFS_DEFAULTS_DIR: &str = "usr/share/defaults";

/// Romfs directory for default `/etc` files (populated from `assets/defaults/etc`).
pub const ROMFS_DEFAULTS_ETC_DIR: &str = "usr/share/defaults/etc";

/// Romfs directory for default service definitions (from `user/init/share/services`).
pub const ROMFS_DEFAULTS_SERVICES_DIR: &str = "usr/share/defaults/etc/services";

/// Romfs directory for home skeleton files (matches `fe-users` `SKELETON`).
pub const ROMFS_DEFAULTS_HOME_DIR: &str = "usr/share/defaults/home";

/// Romfs version stamp file used by `init` when adding newly shipped defaults.
pub const ROMFS_DEFAULTS_VERSION_FILE: &str = "usr/share/defaults/version";

/// Resolved host workspace and build output directories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspacePaths {
    /// Repository root directory.
    pub repo_root: PathBuf,
    /// Build output root (`$CARGO_TARGET_DIR` or `<repo_root>/target`).
    pub target_dir: PathBuf,
}

impl WorkspacePaths {
    /// Resolves paths from the compiled crate location and `CARGO_TARGET_DIR`.
    pub fn discover() -> Self {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or(manifest_dir);
        let target_dir = env::var_os("CARGO_TARGET_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root.join("target"));
        Self {
            repo_root,
            target_dir,
        }
    }

    /// Creates explicit workspace paths (useful in tests).
    pub fn new(repo_root: impl Into<PathBuf>, target_dir: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
            target_dir: target_dir.into(),
        }
    }

    /// Host path to `third_party/firmware`.
    pub fn firmware_dir(&self) -> PathBuf {
        self.repo_root.join("third_party").join("firmware")
    }

    /// Host path to `third_party/firmware/bcm2711-rpi-4-b.dtb`.
    pub fn dtb_file(&self) -> PathBuf {
        self.firmware_dir().join(DTB_NAME)
    }

    /// Host path to `third_party/fonts/plex`.
    pub fn fonts_plex_dir(&self) -> PathBuf {
        self.repo_root
            .join("third_party")
            .join("fonts")
            .join("plex")
    }

    /// Host path to `assets/defaults/etc`.
    pub fn assets_defaults_etc_dir(&self) -> PathBuf {
        self.repo_root.join("assets").join("defaults").join("etc")
    }

    /// Host path to `assets/defaults/home`.
    pub fn assets_defaults_home_dir(&self) -> PathBuf {
        self.repo_root.join("assets").join("defaults").join("home")
    }

    /// Host path to `user/init/share/services`.
    pub fn init_services_dir(&self) -> PathBuf {
        self.repo_root
            .join("user")
            .join("init")
            .join("share")
            .join("services")
    }

    /// Host path to the built kernel ELF binary.
    pub fn kernel_elf(&self) -> PathBuf {
        self.target_dir
            .join(TARGET_KERNEL)
            .join("release")
            .join("kernel")
    }

    /// Host path to the release directory holding compiled user ELFs.
    pub fn user_release_dir(&self) -> PathBuf {
        self.target_dir.join(TARGET_USER).join("release")
    }

    /// Host path to the flat kernel image (`$CARGO_TARGET_DIR/kernel8.img`).
    pub fn kernel_image(&self) -> PathBuf {
        self.target_dir.join(KERNEL_IMAGE_NAME)
    }

    /// Host path to the romfs ramdisk image (`$CARGO_TARGET_DIR/system.img`).
    pub fn system_image(&self) -> PathBuf {
        self.target_dir.join(SYSTEM_IMAGE_NAME)
    }

    /// Host path to the default disk image (`$CARGO_TARGET_DIR/ferrite.img`).
    pub fn disk_image(&self) -> PathBuf {
        self.target_dir.join(DISK_IMAGE_NAME)
    }

    /// Host temporary directory (`$CARGO_TARGET_DIR/tmp`, per `DESIGN.md`).
    pub fn tmp_dir(&self) -> PathBuf {
        self.target_dir.join("tmp")
    }
}
