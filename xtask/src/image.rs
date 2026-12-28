//! `cargo xtask image`: MBR disk image builder (FAT32 boot + ext2 `ferrite-data`).
//!
//! Owned by Track 15 after `iface-xtask`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use fe_fat::{Fat, FatType, MbrPartition, MkfsOptions as FatMkfsOptions, MountOptions, write_mbr};
use fe_hal::fs::{FileSystem, NewNode};
use fe_hal::mock::TestLock;
use fe_hal::{BlockDevice, BlockError};
use fe_util::args::Command;
use fe_vfs::Partition;

use crate::build::ensure_host_accounts_binary;
use crate::config::{
    DEFAULT_HOSTNAME, DEFAULT_KEYBOARD, DEFAULT_THEME, DEFAULT_TIMEZONE, DisplayResolution,
    ImageConfig, SetupConf, XtaskError, canonical_theme, parse_byte_size, valid_argon2id_phc,
    valid_plaintext_password,
};
use crate::paths::{
    BOOT_FIRMWARE_FILES, BOOT_PARTITION_LABEL, BOOT_PARTITION_SIZE_BYTES, CONFIG_TXT_NAME,
    DATA_PARTITION_LABEL, DEFAULT_DISK_SIZE_BYTES, KERNEL_IMAGE_NAME, MBR_TYPE_FAT32_LBA,
    MBR_TYPE_LINUX, PARTITION_ALIGNMENT, SECTOR_SIZE, SETUP_CONF_NAME, SYSTEM_IMAGE_NAME,
    WorkspacePaths,
};

/// Minimum ext2 data partition size in bytes (64 MiB).
const MIN_DATA_BYTES: u64 = 64 * 1024 * 1024;

/// Chunk size for non-sparse zero initialization and FAT file writes (1 MiB).
const WRITE_CHUNK: usize = 1024 * 1024;

/// Monotonic counter keeping temporary `fe-users-hasher` build files unique across threads.
static HASHER_BUILD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Source of the host Argon2id helper compiled against `libfe_users.rlib`.
const FE_USERS_HASHER_SRC: &str = concat!(
    "use std::io::Read;\n",
    "fn main() {\n",
    "    let root = std::env::var(\"FERRITE_HASH_ROOT\").expect(\"FERRITE_HASH_ROOT\");\n",
    "    let mut pw = fe_users::Zeroizing::new(String::new());\n",
    "    std::io::stdin().read_to_string(&mut pw).expect(\"read stdin\");\n",
    "    while pw.ends_with(['\\n', '\\r']) { pw.pop(); }\n",
    "    let db = fe_users::Database::at(&root);\n",
    "    db.set_password(\"root\", pw.as_bytes()).expect(\"set_password\");\n",
    "}\n"
);

/// Parsed options for `cargo xtask image`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageOptions {
    /// Validated disk image and optional first-boot setup settings.
    pub config: ImageConfig,
    /// Optional path to an OpenSSH public key file read during execution.
    pub ssh_key_file: Option<PathBuf>,
}

/// Host input paths copied into the FAT32 `/boot` partition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootInputs {
    /// Directory containing Raspberry Pi 4 firmware files (`third_party/firmware`).
    pub firmware_dir: PathBuf,
    /// Flat kernel binary (`kernel8.img`).
    pub kernel_image: PathBuf,
    /// Initial ramdisk romfs image (`system.img`).
    pub system_image: PathBuf,
}

impl BootInputs {
    /// Default host boot inputs resolved from [`WorkspacePaths`].
    pub fn from_paths(paths: &WorkspacePaths) -> Self {
        Self {
            firmware_dir: paths.firmware_dir(),
            kernel_image: paths.kernel_image(),
            system_image: paths.system_image(),
        }
    }
}

/// Command line specification for `xtask image`.
pub fn command() -> Command {
    Command::new("xtask image")
        .about("Create a bootable MBR disk image with FAT32 boot and ext2 ferrite-data")
        .option('o', "output", "FILE", "Output disk image path")
        .option(None, "size", "SIZE", "Total disk image size (default 1G)")
        .option(
            None,
            "boot-size",
            "SIZE",
            "FAT32 boot partition size (default 256M)",
        )
        .option(None, "user", "NAME", "First-boot administrator username")
        .flag(
            None,
            "password",
            "Prompt on the terminal without echo for the initial password",
        )
        .option(
            None,
            "password-hash",
            "HASH",
            "Precomputed argon2id PHC hash for /boot/setup.conf",
        )
        .flag(
            None,
            "no-password",
            "Skip the password prompt when --ssh-key is given (sudo needs a password later)",
        )
        .option(
            None,
            "ssh-key",
            "FILE",
            "OpenSSH public key file installed for the initial user",
        )
        .option(
            None,
            "hostname",
            "NAME",
            "Initial hostname (default ferrite)",
        )
        .option(None, "timezone", "ZONE", "IANA time zone (default UTC)")
        .option(None, "keyboard", "LAYOUT", "Keyboard layout (default us)")
        .option(
            None,
            "theme",
            "NAME",
            "Initial desktop theme (default core-light)",
        )
        .option(
            None,
            "resolution",
            "WxH",
            "HDMI mode: 1280x720 or 1920x1080 (default 1280x720)",
        )
        .flag(
            None,
            "no-sparse",
            "Write full zero blocks instead of a sparse image file",
        )
}

/// Parses arguments for `xtask image`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<ImageOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;

    let output = matches
        .value("output")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.disk_image());
    let size_bytes = match matches.value("size") {
        Some(v) => parse_byte_size(v)?,
        None => DEFAULT_DISK_SIZE_BYTES,
    };
    let boot_size_bytes = match matches.value("boot-size") {
        Some(v) => parse_byte_size(v)?,
        None => BOOT_PARTITION_SIZE_BYTES,
    };
    let resolution = match matches.value("resolution") {
        Some(v) => DisplayResolution::parse(v)?,
        None => DisplayResolution::default(),
    };
    let sparse = !matches.flag("no-sparse");

    let user = matches.value("user");
    let password_flag = matches.flag("password");
    let password_hash = matches.value("password-hash");
    let no_password = matches.flag("no-password");
    let ssh_key_file = matches.value("ssh-key").map(PathBuf::from);
    let hostname = matches.value("hostname");
    let timezone = matches.value("timezone");
    let keyboard = matches.value("keyboard");
    let theme = matches.value("theme");

    if password_flag && password_hash.is_some() {
        return Err(cmd
            .error("--password and --password-hash cannot be combined")
            .into());
    }
    if no_password && (password_flag || password_hash.is_some()) {
        return Err(cmd
            .error("--no-password cannot be combined with --password or --password-hash")
            .into());
    }
    if no_password && ssh_key_file.is_none() {
        return Err(cmd.error("--no-password requires --ssh-key").into());
    }

    let any_setup = user.is_some()
        || password_flag
        || password_hash.is_some()
        || no_password
        || ssh_key_file.is_some()
        || hostname.is_some()
        || timezone.is_some()
        || keyboard.is_some()
        || theme.is_some();

    let (setup, prompt_password) = if any_setup {
        let Some(username) = user else {
            return Err(cmd
                .error("--user is required when writing /boot/setup.conf options")
                .into());
        };
        let raw_theme = theme.unwrap_or(DEFAULT_THEME);
        let canonical = canonical_theme(raw_theme).ok_or_else(|| {
            XtaskError::config(
                "theme",
                "unknown theme, expected one of core-light, core-dark, basalt, paper, moss, high-contrast",
            )
        })?;
        let mut conf = SetupConf::new(username);
        conf.password_hash = password_hash.map(str::to_string);
        conf.hostname = hostname.unwrap_or(DEFAULT_HOSTNAME).to_string();
        conf.timezone = timezone.unwrap_or(DEFAULT_TIMEZONE).to_string();
        conf.keyboard = keyboard.unwrap_or(DEFAULT_KEYBOARD).to_string();
        conf.theme = canonical.to_string();

        // Keep asking for a password even with --ssh-key so sudo works on first
        // boot, unless the caller explicitly opted out with --no-password.
        let need_prompt = password_flag || (password_hash.is_none() && !no_password);
        (Some(conf), need_prompt)
    } else {
        (None, false)
    };

    let config = ImageConfig {
        output,
        size_bytes,
        boot_size_bytes,
        resolution,
        setup,
        prompt_password,
        sparse,
    };

    // Defer auth-presence validation when ssh_key_file is loaded during execute.
    if ssh_key_file.is_some() {
        let mut check = config.clone();
        if let Some(s) = &mut check.setup
            && s.password_hash.is_none()
        {
            check.prompt_password = true;
        }
        check.validate()?;
    } else {
        config.validate()?;
    }

    Ok(ImageOptions {
        config,
        ssh_key_file,
    })
}

/// Renders the Raspberry Pi 4 `/boot/config.txt` with explanatory comments
/// matching `docs/real-board.md` and official Raspberry Pi firmware options.
pub fn render_config_txt(resolution: DisplayResolution) -> String {
    let (hdmi_mode, mode_desc) = match resolution {
        DisplayResolution::Hd720 => (4u32, "1280x720 60Hz (CEA 720p)"),
        DisplayResolution::Fhd1080 => (16u32, "1920x1080 60Hz (CEA 1080p)"),
    };
    format!(
        "# Ferrite OS boot configuration for Raspberry Pi 4B\n\
         \n\
         # Start the ARM cores in 64-bit AArch64 mode\n\
         arm_64bit=1\n\
         \n\
         # Load the flat kernel binary at physical address 0x200000\n\
         kernel=kernel8.img\n\
         kernel_address=0x200000\n\
         \n\
         # Load system.img above the kernel log window (0x01E00000..0x01E40000)\n\
         initramfs system.img 0x02000000\n\
         \n\
         # Enable the primary UART on GPIO header pins 8 (TX) and 10 (RX)\n\
         enable_uart=1\n\
         \n\
         # Force HDMI output so the desktop runs even with no monitor attached\n\
         hdmi_force_hotplug=1\n\
         \n\
         # Turn overscan compensation off\n\
         disable_overscan=1\n\
         \n\
         # Fixed CEA display mode: {mode_desc}\n\
         hdmi_group=1\n\
         hdmi_mode={hdmi_mode}\n"
    )
}

/// Computes the 4 MiB aligned MBR layout for Partition 1 (FAT32 boot) and
/// Partition 2 (ext2 `ferrite-data`).
pub fn compute_partition_layout(
    size_bytes: u64,
    boot_size_bytes: u64,
) -> Result<(MbrPartition, MbrPartition), XtaskError> {
    if !size_bytes.is_multiple_of(SECTOR_SIZE) || !boot_size_bytes.is_multiple_of(SECTOR_SIZE) {
        return Err(XtaskError::config(
            "size",
            "image and boot sizes must be multiples of 512 bytes",
        ));
    }
    let total_sectors = size_bytes / SECTOR_SIZE;
    let align_sectors = PARTITION_ALIGNMENT / SECTOR_SIZE;
    let boot_start = align_sectors;
    let boot_blocks = boot_size_bytes / SECTOR_SIZE;
    let boot_end = boot_start
        .checked_add(boot_blocks)
        .ok_or_else(|| XtaskError::config("boot-size", "boot partition overflows disk"))?;
    let data_start = boot_end.next_multiple_of(align_sectors);
    let data_blocks = total_sectors.checked_sub(data_start).ok_or_else(|| {
        XtaskError::config(
            "size",
            "disk image is too small for boot and data partitions",
        )
    })?;
    if data_blocks.saturating_mul(SECTOR_SIZE) < MIN_DATA_BYTES {
        return Err(XtaskError::config(
            "size",
            "remaining ext2 data partition must be at least 64 MiB",
        ));
    }

    let p1 = MbrPartition {
        bootable: true,
        kind: MBR_TYPE_FAT32_LBA,
        start: boot_start,
        blocks: boot_blocks,
    };
    let p2 = MbrPartition {
        bootable: false,
        kind: MBR_TYPE_LINUX,
        start: data_start,
        blocks: data_blocks,
    };
    Ok((p1, p2))
}

struct FileBlockState {
    file: File,
    /// Tracks sectors that have ever been written non-zero so untouched zero
    /// writes on a freshly created sparse file do not allocate disk blocks.
    written_bitmap: Option<Vec<u64>>,
}

/// Host file-backed [`BlockDevice`] with optional sparse zero-block elision.
pub struct FileBlockDevice {
    blocks: u64,
    state: Mutex<FileBlockState>,
}

impl FileBlockDevice {
    /// Creates or truncates an image file at `path` of `size_bytes`.
    pub fn create(path: &Path, size_bytes: u64, sparse: bool) -> Result<Self, XtaskError> {
        if !size_bytes.is_multiple_of(SECTOR_SIZE) || size_bytes == 0 {
            return Err(XtaskError::config(
                "size",
                "image size must be a positive multiple of 512 bytes",
            ));
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| XtaskError::io(parent.display().to_string(), e))?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(|e| XtaskError::io(path.display().to_string(), e))?;
        let blocks = size_bytes / SECTOR_SIZE;
        let written_bitmap = if sparse {
            file.set_len(size_bytes)
                .map_err(|e| XtaskError::io(path.display().to_string(), e))?;
            let words = usize::try_from(blocks.div_ceil(64)).map_err(|_| {
                XtaskError::config("size", "image size exceeds sparse bitmap capacity")
            })?;
            Some(vec![0u64; words])
        } else {
            let zeros = vec![0u8; WRITE_CHUNK];
            let mut remaining = size_bytes;
            while remaining > 0 {
                let n = usize::try_from(remaining.min(zeros.len() as u64)).unwrap_or(zeros.len());
                file.write_all(&zeros[..n])
                    .map_err(|e| XtaskError::io(path.display().to_string(), e))?;
                remaining -= n as u64;
            }
            file.flush()
                .map_err(|e| XtaskError::io(path.display().to_string(), e))?;
            None
        };
        Ok(Self {
            blocks,
            state: Mutex::new(FileBlockState {
                file,
                written_bitmap,
            }),
        })
    }

    fn sector_range_valid(&self, lba: u64, len: usize) -> Result<u64, BlockError> {
        let sector = SECTOR_SIZE as usize;
        if len == 0 || !len.is_multiple_of(sector) {
            return Err(BlockError::OutOfRange);
        }
        let count = (len / sector) as u64;
        if lba.checked_add(count).is_none_or(|end| end > self.blocks) {
            return Err(BlockError::OutOfRange);
        }
        Ok(count)
    }
}

fn any_sector_written(bitmap: &[u64], lba: u64, count: u64) -> bool {
    for sector in lba..lba + count {
        let idx = (sector / 64) as usize;
        let bit = 1u64 << (sector % 64);
        if bitmap.get(idx).is_some_and(|w| w & bit != 0) {
            return true;
        }
    }
    false
}

fn mark_sectors_written(bitmap: &mut [u64], lba: u64, count: u64) {
    for sector in lba..lba + count {
        let idx = (sector / 64) as usize;
        let bit = 1u64 << (sector % 64);
        if let Some(word) = bitmap.get_mut(idx) {
            *word |= bit;
        }
    }
}

impl BlockDevice for FileBlockDevice {
    fn block_size(&self) -> usize {
        SECTOR_SIZE as usize
    }

    fn block_count(&self) -> u64 {
        self.blocks
    }

    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let count = self.sector_range_valid(lba, buf.len())?;
        let mut guard = self.state.lock().map_err(|_| BlockError::Io)?;
        if let Some(bitmap) = &guard.written_bitmap
            && !any_sector_written(bitmap, lba, count)
        {
            buf.fill(0);
            return Ok(());
        }
        guard
            .file
            .seek(SeekFrom::Start(lba * SECTOR_SIZE))
            .map_err(|_| BlockError::Io)?;
        guard.file.read_exact(buf).map_err(|_| BlockError::Io)
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        let count = self.sector_range_valid(lba, buf.len())?;
        let mut guard = self.state.lock().map_err(|_| BlockError::Io)?;
        let all_zero = buf.iter().all(|&b| b == 0);
        if all_zero
            && let Some(bitmap) = &guard.written_bitmap
            && !any_sector_written(bitmap, lba, count)
        {
            return Ok(());
        }
        guard
            .file
            .seek(SeekFrom::Start(lba * SECTOR_SIZE))
            .map_err(|_| BlockError::Io)?;
        guard.file.write_all(buf).map_err(|_| BlockError::Io)?;
        if let Some(bitmap) = &mut guard.written_bitmap {
            mark_sectors_written(bitmap, lba, count);
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        let guard = self.state.lock().map_err(|_| BlockError::Io)?;
        guard.file.sync_data().map_err(|_| BlockError::Io)
    }
}

fn unix_now_nanos() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_nanos()).unwrap_or(0))
        .unwrap_or(0)
}

fn fill_random_bytes(buf: &mut [u8]) {
    if let Ok(mut f) = File::open("/dev/urandom")
        && f.read_exact(buf).is_ok()
    {
        return;
    }
    let mut seed = (unix_now_nanos() as u64) ^ (u64::from(std::process::id()) << 32);
    for b in buf.iter_mut() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        *b = (seed >> 56) as u8;
    }
}

fn random_nonzero_u32() -> u32 {
    let mut b = [0u8; 4];
    fill_random_bytes(&mut b);
    let val = u32::from_le_bytes(b);
    if val == 0 { 0x4645_5252 } else { val }
}

fn random_uuid_v4() -> [u8; 16] {
    let mut uuid = [0u8; 16];
    fill_random_bytes(&mut uuid);
    // RFC 4122 version 4 variant 1 bits.
    uuid[6] = (uuid[6] & 0x0F) | 0x40;
    uuid[8] = (uuid[8] & 0x3F) | 0x80;
    uuid
}

fn write_fat_file(
    fat: &Fat<TestLock>,
    name: &str,
    data: &[u8],
    now: i64,
) -> Result<(), XtaskError> {
    let node = NewNode {
        mode: 0o644,
        uid: 0,
        gid: 0,
        now,
    };
    let ino = fat
        .create(fat.root(), name, node)
        .map_err(|e| XtaskError::Message {
            subject: format!("/boot/{name}"),
            reason: format!("FAT32 create failed: {e:?}"),
        })?;
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + WRITE_CHUNK).min(data.len());
        let written = fat
            .write(ino, offset as u64, &data[offset..end], now)
            .map_err(|e| XtaskError::Message {
                subject: format!("/boot/{name}"),
                reason: format!("FAT32 write failed: {e:?}"),
            })?;
        if written == 0 {
            return Err(XtaskError::Message {
                subject: format!("/boot/{name}"),
                reason: "FAT32 write made no progress".to_string(),
            });
        }
        offset += written;
    }
    fat.forget(ino);
    Ok(())
}

/// Drop guard that restores terminal echo on `/dev/tty`.
struct EchoGuard {
    tty_path: PathBuf,
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        if let Ok(tty) = OpenOptions::new().read(true).open(&self.tty_path) {
            let _ = ProcessCommand::new("stty")
                .arg("echo")
                .stdin(Stdio::from(tty))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// Scrubs the full allocated byte buffer of `bytes` without `unsafe`.
fn scrub_bytes(bytes: &mut Vec<u8>) {
    let cap = bytes.capacity();
    bytes.resize(cap, 0);
    bytes.fill(0);
    std::hint::black_box(bytes.as_slice());
}

/// Plaintext password buffer whose heap bytes are zeroed on drop without `unsafe`.
struct SecretString(String);

impl SecretString {
    fn new() -> Self {
        Self(String::new())
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    fn trim_line_endings(&mut self) {
        while self.0.ends_with(['\n', '\r']) {
            self.0.pop();
        }
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        scrub_bytes(&mut bytes);
    }
}

fn read_password_no_echo(prompt: &str) -> Result<SecretString, XtaskError> {
    let mut err_out = io::stderr();
    write!(err_out, "{prompt}").map_err(|e| XtaskError::io("stderr", e))?;
    err_out.flush().map_err(|e| XtaskError::io("stderr", e))?;

    let tty_path = PathBuf::from("/dev/tty");
    let _guard = if let Ok(tty_for_stty) = OpenOptions::new().read(true).open(&tty_path) {
        let status = ProcessCommand::new("stty")
            .arg("-echo")
            .stdin(Stdio::from(tty_for_stty))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| XtaskError::io("stty", e))?;
        if !status.success() {
            return Err(XtaskError::Process {
                program: "stty".to_string(),
                reason: "failed to disable terminal echo".to_string(),
            });
        }
        Some(EchoGuard {
            tty_path: tty_path.clone(),
        })
    } else {
        None
    };

    let mut line = SecretString::new();
    if let Ok(tty_in) = File::open(&tty_path) {
        let mut reader = BufReader::new(tty_in);
        reader
            .read_line(&mut line.0)
            .map_err(|e| XtaskError::io("/dev/tty", e))?;
    } else {
        io::stdin()
            .read_line(&mut line.0)
            .map_err(|e| XtaskError::io("stdin", e))?;
    }
    drop(_guard);
    let _ = writeln!(io::stderr());

    line.trim_line_endings();
    Ok(line)
}

/// Drop guard removing a temporary directory on scope exit.
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Drop guard removing a temporary file unless disarmed (for example after atomic rename).
struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Extracts the PHC hash field for `user` from an `/etc/shadow` file.
pub fn parse_shadow_hash(shadow: &str, user: &str) -> Result<String, XtaskError> {
    for line in shadow.lines() {
        let mut fields = line.split(':');
        if let (Some(name), Some(hash)) = (fields.next(), fields.next())
            && name == user
        {
            if !valid_argon2id_phc(hash) {
                return Err(XtaskError::Message {
                    subject: "password_hash".to_string(),
                    reason: "fe-users did not produce a valid argon2id PHC hash".to_string(),
                });
            }
            return Ok(hash.to_string());
        }
    }
    Err(XtaskError::Message {
        subject: "password_hash".to_string(),
        reason: format!("shadow entry for '{user}' not found"),
    })
}

/// Builds a small host helper linked directly against `libfe_users.rlib` so
/// Argon2id hashing via `fe-users` works even before `user/accounts` compiles.
fn ensure_fe_users_hasher_binary(paths: &WorkspacePaths) -> Result<PathBuf, XtaskError> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = ProcessCommand::new(&cargo)
        .current_dir(&paths.repo_root)
        .args(["build", "-p", "fe-users", "--message-format=json"])
        .env("CARGO_TARGET_DIR", &paths.target_dir)
        .output()
        .map_err(|e| XtaskError::io("cargo build -p fe-users", e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(XtaskError::Process {
            program: "cargo".to_string(),
            reason: format!("building fe-users helper failed: {}", stderr.trim()),
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut fe_users_rlib: Option<PathBuf> = None;
    let mut dep_dirs: Vec<PathBuf> = Vec::new();
    for line in stdout.lines() {
        if !line.contains("\"compiler-artifact\"") {
            continue;
        }
        let Some(files_idx) = line.find("\"filenames\":[") else {
            continue;
        };
        let rest = &line[files_idx + "\"filenames\":[".len()..];
        let Some(end_idx) = rest.find(']') else {
            continue;
        };
        for raw in rest[..end_idx].split(',') {
            let trimmed = raw.trim().trim_matches('"');
            if !trimmed.ends_with(".rlib") {
                continue;
            }
            let rlib_path = PathBuf::from(trimmed);
            if rlib_path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n == "libfe_users.rlib" || n.starts_with("libfe_users-"))
            {
                fe_users_rlib = Some(rlib_path.clone());
            }
            if let Some(parent) = rlib_path.parent()
                && !dep_dirs.iter().any(|d| d == parent)
            {
                dep_dirs.push(parent.to_path_buf());
            }
        }
    }

    let rlib = fe_users_rlib.ok_or_else(|| XtaskError::Message {
        subject: "fe-users".to_string(),
        reason: "cargo build -p fe-users did not report libfe_users.rlib".to_string(),
    })?;

    let tmp_base = paths.tmp_dir();
    fs::create_dir_all(&tmp_base).map_err(|e| XtaskError::io(tmp_base.display().to_string(), e))?;
    let seq = HASHER_BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
    let tag = format!("{}-{seq}", std::process::id());
    let src_path = tmp_base.join(format!("fe-users-hasher-{tag}.rs"));
    let staged_bin = tmp_base.join(format!("fe-users-hasher-{tag}.tmp"));
    let bin_path = tmp_base.join("fe-users-hasher");
    let _src_guard = TempFileGuard::new(src_path.clone());
    let mut staged_guard = TempFileGuard::new(staged_bin.clone());

    fs::write(&src_path, FE_USERS_HASHER_SRC)
        .map_err(|e| XtaskError::io(src_path.display().to_string(), e))?;

    let mut cmd = ProcessCommand::new(&rustc);
    cmd.args(["--edition", "2024"]);
    for dir in &dep_dirs {
        cmd.arg("-L").arg(format!("dependency={}", dir.display()));
    }
    cmd.arg("--extern")
        .arg(format!("fe_users={}", rlib.display()))
        .arg(&src_path)
        .arg("-o")
        .arg(&staged_bin);
    let rc_out = cmd
        .output()
        .map_err(|e| XtaskError::io("rustc fe-users-hasher", e))?;
    if !rc_out.status.success() {
        let stderr = String::from_utf8_lossy(&rc_out.stderr);
        return Err(XtaskError::Process {
            program: "rustc".to_string(),
            reason: format!("compiling fe-users-hasher failed: {}", stderr.trim()),
        });
    }
    fs::rename(&staged_bin, &bin_path).map_err(|e| {
        XtaskError::io(
            format!(
                "renaming {} to {}",
                staged_bin.display(),
                bin_path.display()
            ),
            e,
        )
    })?;
    staged_guard.disarm();
    Ok(bin_path)
}

/// Computes an Argon2id PHC hash using `fe-users` (via the workspace `accounts`
/// host binary when it builds, or a small host helper linked directly to
/// `libfe_users.rlib`) against an isolated temporary root directory.
pub fn hash_password_with_fe_users(
    paths: &WorkspacePaths,
    password: &str,
) -> Result<String, XtaskError> {
    if !valid_plaintext_password(password) {
        return Err(XtaskError::config(
            "password",
            "password must be 8 characters to 512 bytes with no control characters",
        ));
    }
    let tmp_base = paths.tmp_dir();
    fs::create_dir_all(&tmp_base).map_err(|e| XtaskError::io(tmp_base.display().to_string(), e))?;
    let temp_root = tmp_base.join(format!(
        "pw-{}-{}",
        std::process::id(),
        random_nonzero_u32()
    ));
    let _cleanup = TempDirGuard(temp_root.clone());

    let etc_dir = temp_root.join("etc");
    let log_dir = temp_root.join("var").join("log");
    fs::create_dir_all(&etc_dir).map_err(|e| XtaskError::io(etc_dir.display().to_string(), e))?;
    fs::create_dir_all(&log_dir).map_err(|e| XtaskError::io(log_dir.display().to_string(), e))?;
    fs::set_permissions(&temp_root, fs::Permissions::from_mode(0o700))
        .map_err(|e| XtaskError::io(temp_root.display().to_string(), e))?;

    fs::write(etc_dir.join("passwd"), "root:x:0:0:root:/root:/bin/sh\n")
        .map_err(|e| XtaskError::io("temp passwd", e))?;
    fs::write(etc_dir.join("group"), "root:x:0:\n").map_err(|e| XtaskError::io("temp group", e))?;
    let shadow_path = etc_dir.join("shadow");
    fs::write(&shadow_path, "root:!:0:\n").map_err(|e| XtaskError::io("temp shadow", e))?;
    fs::set_permissions(&shadow_path, fs::Permissions::from_mode(0o600))
        .map_err(|e| XtaskError::io("temp shadow", e))?;

    let mut cmd = if let Ok(accounts_bin) = ensure_host_accounts_binary(paths) {
        let mut c = ProcessCommand::new(&accounts_bin);
        c.args(["passwd", "--stdin", "root"])
            .env("FERRITE_ACCOUNTS_ROOT", &temp_root)
            .env("FERRITE_ACCOUNTS_UID", "0");
        c
    } else {
        let helper_bin = ensure_fe_users_hasher_binary(paths)?;
        let mut c = ProcessCommand::new(&helper_bin);
        c.env("FERRITE_HASH_ROOT", &temp_root);
        c
    };

    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| XtaskError::io("fe-users password helper", e))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(password.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .map_err(|e| XtaskError::io("password helper stdin", e))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| XtaskError::io("fe-users password helper", e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(XtaskError::Process {
            program: "fe-users".to_string(),
            reason: format!("password hashing failed: {}", stderr.trim()),
        });
    }

    let shadow_text = fs::read_to_string(&shadow_path)
        .map_err(|e| XtaskError::io(shadow_path.display().to_string(), e))?;
    parse_shadow_hash(&shadow_text, "root")
}

/// Prompts for a password twice without terminal echo and returns its Argon2id
/// PHC hash computed via `fe-users`.
pub fn prompt_and_hash_password(paths: &WorkspacePaths, user: &str) -> Result<String, XtaskError> {
    let first = read_password_no_echo(&format!("Password for {user}: "))?;
    if !valid_plaintext_password(first.as_str()) {
        return Err(XtaskError::config(
            "password",
            "password must be 8 characters to 512 bytes with no control characters",
        ));
    }
    let second = read_password_no_echo(&format!("Confirm password for {user}: "))?;
    if first.as_str() != second.as_str() {
        return Err(XtaskError::config("password", "passwords do not match"));
    }
    hash_password_with_fe_users(paths, first.as_str())
}

fn read_ssh_key_file(path: &Path) -> Result<String, XtaskError> {
    let text =
        fs::read_to_string(path).map_err(|e| XtaskError::io(path.display().to_string(), e))?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .ok_or_else(|| XtaskError::config("ssh-key", "SSH public key file is empty"))?;
    Ok(line.to_string())
}

/// Builds a complete MBR disk image (`BOOT` FAT32 + `ferrite-data` ext2) using
/// `fe-fat` and `fe-ext2` with no external `mkfs` shell-outs.
pub fn build_disk_image(config: &ImageConfig, inputs: &BootInputs) -> Result<(), XtaskError> {
    if config.prompt_password {
        return Err(XtaskError::config(
            "password",
            "password must be hashed before building the disk image",
        ));
    }
    config.validate()?;

    let (p1, p2) = compute_partition_layout(config.size_bytes, config.boot_size_bytes)?;

    // Read all required boot files up front so errors happen before writing the disk.
    let mut boot_files: Vec<(String, Vec<u8>)> = Vec::new();
    for fw_name in BOOT_FIRMWARE_FILES {
        let src = inputs.firmware_dir.join(fw_name);
        let bytes = fs::read(&src).map_err(|e| XtaskError::io(src.display().to_string(), e))?;
        boot_files.push(((*fw_name).to_string(), bytes));
    }
    let kernel_bytes = fs::read(&inputs.kernel_image).map_err(|e| {
        XtaskError::io(
            format!(
                "{} (run 'cargo xtask build' first)",
                inputs.kernel_image.display()
            ),
            e,
        )
    })?;
    let system_bytes = fs::read(&inputs.system_image).map_err(|e| {
        XtaskError::io(
            format!(
                "{} (run 'cargo xtask build' first)",
                inputs.system_image.display()
            ),
            e,
        )
    })?;
    boot_files.push((
        CONFIG_TXT_NAME.to_string(),
        render_config_txt(config.resolution).into_bytes(),
    ));
    boot_files.push((KERNEL_IMAGE_NAME.to_string(), kernel_bytes));
    boot_files.push((SYSTEM_IMAGE_NAME.to_string(), system_bytes));

    if let Some(setup) = &config.setup {
        let setup_text = setup.to_config_string()?;
        boot_files.push((SETUP_CONF_NAME.to_string(), setup_text.into_bytes()));
    }

    let disk: Arc<dyn BlockDevice> = Arc::new(FileBlockDevice::create(
        &config.output,
        config.size_bytes,
        config.sparse,
    )?);

    let disk_sig = random_nonzero_u32();
    let boot_vol_id = random_nonzero_u32();
    let data_uuid = random_uuid_v4();
    let now = unix_now_nanos();

    write_mbr(disk.as_ref(), &[p1, p2], Some(disk_sig)).map_err(|e| XtaskError::Message {
        subject: config.output.display().to_string(),
        reason: format!("MBR write failed: {e:?}"),
    })?;

    // Partition 1: FAT32 boot partition.
    let boot_part: Arc<dyn BlockDevice> = Arc::new(
        Partition::new(disk.clone(), p1.start, p1.blocks).map_err(|e| XtaskError::Message {
            subject: "boot partition".to_string(),
            reason: format!("partition range invalid: {e:?}"),
        })?,
    );
    fe_fat::mkfs(
        boot_part.clone(),
        &FatMkfsOptions {
            label: BOOT_PARTITION_LABEL,
            volume_id: boot_vol_id,
            fat_type: Some(FatType::Fat32),
            sectors_per_cluster: None,
            hidden_sectors: u32::try_from(p1.start).unwrap_or(0),
        },
    )
    .map_err(|e| XtaskError::Message {
        subject: "boot partition".to_string(),
        reason: format!("FAT32 format failed: {e:?}"),
    })?;

    let fat = Fat::<TestLock>::mount(boot_part, MountOptions::default()).map_err(|e| {
        XtaskError::Message {
            subject: "boot partition".to_string(),
            reason: format!("FAT32 mount failed: {e:?}"),
        }
    })?;
    for (name, bytes) in &boot_files {
        write_fat_file(&fat, name, bytes, now)?;
    }
    fat.sync().map_err(|e| XtaskError::Message {
        subject: "boot partition".to_string(),
        reason: format!("FAT32 sync failed: {e:?}"),
    })?;
    fat.unmount().map_err(|e| XtaskError::Message {
        subject: "boot partition".to_string(),
        reason: format!("FAT32 unmount failed: {e:?}"),
    })?;

    // Partition 2: ext2 ferrite-data partition.
    let data_part: Arc<dyn BlockDevice> = Arc::new(
        Partition::new(disk.clone(), p2.start, p2.blocks).map_err(|e| XtaskError::Message {
            subject: "data partition".to_string(),
            reason: format!("partition range invalid: {e:?}"),
        })?,
    );
    fe_ext2::mkfs(
        data_part,
        &fe_ext2::MkfsOptions {
            label: DATA_PARTITION_LABEL.to_string(),
            uuid: data_uuid,
            now,
            ..fe_ext2::MkfsOptions::default()
        },
    )
    .map_err(|e| XtaskError::Message {
        subject: "data partition".to_string(),
        reason: format!("ext2 format failed: {e:?}"),
    })?;

    disk.flush().map_err(|e| XtaskError::Message {
        subject: config.output.display().to_string(),
        reason: format!("disk flush failed: {e:?}"),
    })?;

    println!(
        "image: wrote {} ({} MiB, FAT32 {} MiB + ext2 {} MiB, {} boot files)",
        config.output.display(),
        config.size_bytes / (1024 * 1024),
        p1.blocks * SECTOR_SIZE / (1024 * 1024),
        p2.blocks * SECTOR_SIZE / (1024 * 1024),
        boot_files.len()
    );
    Ok(())
}

fn check_readable_boot_file(path: &Path, label: String) -> Result<(), XtaskError> {
    let meta = fs::metadata(path).map_err(|e| XtaskError::io(label.clone(), e))?;
    if !meta.is_file() {
        return Err(XtaskError::Message {
            subject: label,
            reason: "path is not a regular file".to_string(),
        });
    }
    Ok(())
}

fn validate_boot_inputs(inputs: &BootInputs) -> Result<(), XtaskError> {
    for fw_name in BOOT_FIRMWARE_FILES {
        let src = inputs.firmware_dir.join(fw_name);
        check_readable_boot_file(&src, src.display().to_string())?;
    }
    check_readable_boot_file(
        &inputs.kernel_image,
        format!(
            "{} (run 'cargo xtask build' first)",
            inputs.kernel_image.display()
        ),
    )?;
    check_readable_boot_file(
        &inputs.system_image,
        format!(
            "{} (run 'cargo xtask build' first)",
            inputs.system_image.display()
        ),
    )?;
    Ok(())
}

fn execute_with_password_prompt<F>(
    paths: &WorkspacePaths,
    opts: &ImageOptions,
    prompt_fn: F,
) -> Result<(), XtaskError>
where
    F: FnOnce(&WorkspacePaths, &str) -> Result<String, XtaskError>,
{
    let mut config = opts.config.clone();

    if let Some(ssh_path) = &opts.ssh_key_file {
        let key = read_ssh_key_file(ssh_path)?;
        if let Some(setup) = &mut config.setup {
            setup.ssh_key = Some(key);
        }
    }

    // Validate configuration (including loaded SSH key), partition layout, and
    // required boot inputs before prompting for a password on the terminal.
    config.validate()?;
    compute_partition_layout(config.size_bytes, config.boot_size_bytes)?;
    let inputs = BootInputs::from_paths(paths);
    validate_boot_inputs(&inputs)?;

    if config.prompt_password {
        let user = config
            .setup
            .as_ref()
            .map(|s| s.user.clone())
            .ok_or_else(|| XtaskError::config("user", "missing user for password prompt"))?;
        let hash = prompt_fn(paths, &user)?;
        if let Some(setup) = &mut config.setup {
            setup.password_hash = Some(hash);
            setup.password = None;
        }
        config.prompt_password = false;
    }

    build_disk_image(&config, &inputs)
}

/// Executes `xtask image`.
pub fn execute(paths: &WorkspacePaths, opts: &ImageOptions) -> Result<(), XtaskError> {
    execute_with_password_prompt(paths, opts, prompt_and_hash_password)
}

/// Parses arguments and runs `xtask image`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EXIT_FAILURE, EXIT_USAGE};

    const SAMPLE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    fn paths() -> WorkspacePaths {
        WorkspacePaths::new("/repo", "/target")
    }

    #[test]
    fn image_ssh_key_still_prompts_for_password_unless_no_password_is_passed() {
        let p = paths();
        let with_key = parse_args(
            &p,
            &args(&["--user", "alice", "--ssh-key", "id_ed25519.pub"]),
        )
        .expect("user with ssh-key should succeed");
        assert!(with_key.config.prompt_password);
        assert_eq!(with_key.ssh_key_file, Some(PathBuf::from("id_ed25519.pub")));
        assert_eq!(with_key.config.setup.as_ref().unwrap().password_hash, None);

        let key_only = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--no-password",
            ]),
        )
        .expect("user with ssh-key and --no-password should succeed");
        assert!(!key_only.config.prompt_password);
        assert_eq!(key_only.ssh_key_file, Some(PathBuf::from("id_ed25519.pub")));
        assert_eq!(key_only.config.setup.as_ref().unwrap().password_hash, None);

        let key_and_password = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--password",
            ]),
        )
        .expect("user with ssh-key and --password should succeed");
        assert!(key_and_password.config.prompt_password);

        let key_and_hash = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--password-hash",
                SAMPLE_HASH,
            ]),
        )
        .expect("user with ssh-key and --password-hash should succeed");
        assert!(!key_and_hash.config.prompt_password);
        assert_eq!(
            key_and_hash
                .config
                .setup
                .as_ref()
                .unwrap()
                .password_hash
                .as_deref(),
            Some(SAMPLE_HASH)
        );

        let help = command().help();
        assert!(help.contains("--no-password"));
    }

    #[test]
    fn image_rejects_conflicting_or_standalone_no_password() {
        let p = paths();
        for bad in [
            &["--user", "alice", "--no-password"][..],
            &["--no-password"][..],
            &["--ssh-key", "id_ed25519.pub", "--no-password"][..],
            &[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--no-password",
                "--password",
            ][..],
            &[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--no-password",
                "--password-hash",
                SAMPLE_HASH,
            ][..],
        ] {
            let err = parse_args(&p, &args(bad)).unwrap_err();
            assert_eq!(
                err.exit_code(),
                EXIT_USAGE,
                "expected usage error for {bad:?}"
            );
        }

        let bad_host = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--hostname",
                "-bad",
            ]),
        )
        .unwrap_err();
        assert_eq!(bad_host.exit_code(), EXIT_FAILURE);

        let bad_tz = parse_args(
            &p,
            &args(&[
                "--user",
                "alice",
                "--ssh-key",
                "id_ed25519.pub",
                "--no-password",
                "--timezone",
                "Mars/Olympus",
            ]),
        )
        .unwrap_err();
        assert_eq!(bad_tz.exit_code(), EXIT_FAILURE);
    }

    #[test]
    fn render_config_txt_matches_board_requirements() {
        let hd = render_config_txt(DisplayResolution::Hd720);
        assert!(hd.contains("arm_64bit=1"));
        assert!(hd.contains("kernel=kernel8.img"));
        assert!(hd.contains("kernel_address=0x200000"));
        assert!(hd.contains("initramfs system.img 0x02000000"));
        assert!(hd.contains("enable_uart=1"));
        assert!(hd.contains("hdmi_force_hotplug=1"));
        assert!(hd.contains("disable_overscan=1"));
        assert!(hd.contains("hdmi_group=1"));
        assert!(hd.contains("hdmi_mode=4"));

        let fhd = render_config_txt(DisplayResolution::Fhd1080);
        assert!(fhd.contains("hdmi_mode=16"));
    }

    #[test]
    fn partition_layout_is_aligned_and_non_overlapping() {
        let (p1, p2) =
            compute_partition_layout(DEFAULT_DISK_SIZE_BYTES, BOOT_PARTITION_SIZE_BYTES).unwrap();
        assert!(p1.bootable);
        assert_eq!(p1.kind, MBR_TYPE_FAT32_LBA);
        assert_eq!(p1.start * SECTOR_SIZE, PARTITION_ALIGNMENT);
        assert_eq!(p1.blocks * SECTOR_SIZE, BOOT_PARTITION_SIZE_BYTES);

        assert!(!p2.bootable);
        assert_eq!(p2.kind, MBR_TYPE_LINUX);
        assert!(p2.start >= p1.start + p1.blocks);
        assert_eq!((p2.start * SECTOR_SIZE) % PARTITION_ALIGNMENT, 0);
        assert_eq!(
            (p2.start + p2.blocks) * SECTOR_SIZE,
            DEFAULT_DISK_SIZE_BYTES
        );
    }

    #[test]
    fn parse_shadow_hash_accepts_valid_argon2id_and_rejects_locked() {
        let shadow = format!("root:{SAMPLE_HASH}:19000:\n");
        assert_eq!(parse_shadow_hash(&shadow, "root").unwrap(), SAMPLE_HASH);
        assert!(parse_shadow_hash("root:!:19000:\n", "root").is_err());
        assert!(parse_shadow_hash("alice:!:19000:\n", "root").is_err());
    }

    #[test]
    fn sparse_file_block_device_skips_unwritten_zero_sectors() {
        let path = std::env::temp_dir().join(format!(
            "ferrite-sparse-dev-test-{}-{}.img",
            std::process::id(),
            random_nonzero_u32()
        ));
        let dev = FileBlockDevice::create(&path, 8 * SECTOR_SIZE, true).unwrap();
        let zeros = vec![0u8; 2 * SECTOR_SIZE as usize];
        dev.write_blocks(0, &zeros).unwrap();
        {
            let guard = dev.state.lock().unwrap();
            let bitmap = guard.written_bitmap.as_ref().unwrap();
            assert!(!any_sector_written(bitmap, 0, 8));
        }

        let mut payload = vec![0u8; SECTOR_SIZE as usize];
        payload[0] = 0x55;
        payload[511] = 0xAA;
        dev.write_blocks(3, &payload).unwrap();
        {
            let guard = dev.state.lock().unwrap();
            let bitmap = guard.written_bitmap.as_ref().unwrap();
            assert!(any_sector_written(bitmap, 3, 1));
            assert!(!any_sector_written(bitmap, 0, 3));
            assert!(!any_sector_written(bitmap, 4, 4));
        }

        let mut read_back = vec![0xFFu8; SECTOR_SIZE as usize];
        dev.read_blocks(0, &mut read_back).unwrap();
        assert!(read_back.iter().all(|&b| b == 0));
        dev.read_blocks(3, &mut read_back).unwrap();
        assert_eq!(read_back, payload);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn password_scrubbing_zeroes_buffer_and_helper_uses_fe_users_zeroizing() {
        let mut buf = b"super-secret-password".to_vec();
        buf.reserve(32);
        scrub_bytes(&mut buf);
        assert!(buf.iter().all(|&b| b == 0));
        assert!(FE_USERS_HASHER_SRC.contains("fe_users::Zeroizing::new"));
    }

    #[test]
    fn execute_validates_ssh_key_and_boot_files_before_prompting_for_password() {
        let base = std::env::temp_dir().join(format!(
            "ferrite-image-precheck-{}-{}",
            std::process::id(),
            random_nonzero_u32()
        ));
        let _guard = TempDirGuard(base.clone());
        let repo = base.join("repo");
        let target = base.join("target");
        let fw_dir = repo.join("third_party/firmware");
        fs::create_dir_all(&fw_dir).unwrap();
        fs::create_dir_all(&target).unwrap();
        for fw in BOOT_FIRMWARE_FILES {
            fs::write(fw_dir.join(fw), b"fw").unwrap();
        }
        let ws = WorkspacePaths::new(&repo, &target);

        // 1. Invalid SSH key fails before prompting for password.
        let bad_key = base.join("bad.pub");
        fs::write(
            &bad_key,
            "not-a-valid-openssh-key
",
        )
        .unwrap();
        fs::write(ws.kernel_image(), b"kern").unwrap();
        fs::write(ws.system_image(), b"sys").unwrap();
        let opts_bad_key = parse_args(
            &ws,
            &args(&["--user", "alice", "--ssh-key", bad_key.to_str().unwrap()]),
        )
        .unwrap();
        assert!(opts_bad_key.config.prompt_password);
        let err = execute_with_password_prompt(&ws, &opts_bad_key, |_, _| {
            panic!("password prompt must not run when --ssh-key is invalid");
        })
        .unwrap_err();
        assert!(err.to_string().contains("OpenSSH public key"), "{err}");

        // 2. Missing kernel8.img fails before prompting for password.
        fs::remove_file(ws.kernel_image()).unwrap();
        let opts_no_kernel = parse_args(&ws, &args(&["--user", "alice"])).unwrap();
        assert!(opts_no_kernel.config.prompt_password);
        let err = execute_with_password_prompt(&ws, &opts_no_kernel, |_, _| {
            panic!("password prompt must not run when kernel8.img is missing");
        })
        .unwrap_err();
        assert!(err.to_string().contains("kernel8.img"), "{err}");

        // 3. Missing system.img fails before prompting for password.
        fs::write(ws.kernel_image(), b"kern").unwrap();
        fs::remove_file(ws.system_image()).unwrap();
        let err = execute_with_password_prompt(&ws, &opts_no_kernel, |_, _| {
            panic!("password prompt must not run when system.img is missing");
        })
        .unwrap_err();
        assert!(err.to_string().contains("system.img"), "{err}");
    }
}
