//! `cargo xtask flash`: safe removable USB/MMC image writer with read-back check.
//!
//! Owned by Track 15 after `iface-xtask`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use fe_util::args::Command;

use crate::config::XtaskError;
use crate::paths::{MAX_FLASH_DEVICE_BYTES, WorkspacePaths};

/// Sector size reported in Linux sysfs `/sys/block/<dev>/size` files.
const SYSFS_SECTOR_BYTES: u64 = 512;

/// Streaming buffer size used for flashing and read-back verification (1 MiB).
const IO_CHUNK_BYTES: usize = 1024 * 1024;

/// Progress report interval during writes and verification (32 MiB).
const PROGRESS_STEP_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum directory depth walked when inspecting sysfs ancestors or holders.
const MAX_SYSFS_WALK_DEPTH: usize = 16;

/// Linux `O_EXCL` flag (`0o200` / `0x80`), claiming exclusive access on block devices.
const LINUX_O_EXCL: i32 = 0x80;

/// Parsed options for `cargo xtask flash`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlashOptions {
    /// Whole removable block device path (for example `/dev/sdb` or `/dev/mmcblk0`).
    pub device: PathBuf,
    /// Disk image written to `device`.
    pub image: PathBuf,
    /// Validate and display target device info without writing blocks.
    pub dry_run: bool,
}

/// Command line specification for `xtask flash`.
pub fn command() -> Command {
    Command::new("xtask flash")
        .about("Write a Ferrite disk image to a removable USB or MMC device")
        .option(
            None,
            "image",
            "FILE",
            "Disk image path (default ferrite.img)",
        )
        .flag(
            None,
            "dry-run",
            "Check the target device and print its details without writing",
        )
        .positional("DEVICE", "Whole removable block device under /dev", 1, 1)
}

/// Parses arguments for `xtask flash`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<FlashOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;
    let device_str = matches
        .positional(0)
        .ok_or_else(|| cmd.error("missing DEVICE argument"))?;
    let device_path = Path::new(device_str);
    if !device_str.starts_with("/dev/")
        || device_str.len() <= "/dev/".len()
        || device_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(cmd
            .error("DEVICE must be a whole block device path under /dev/")
            .into());
    }
    Ok(FlashOptions {
        device: PathBuf::from(device_str),
        image: matches
            .value("image")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.disk_image()),
        dry_run: matches.flag("dry-run"),
    })
}

/// Executes `xtask flash`.
pub fn execute(paths: &WorkspacePaths, opts: &FlashOptions) -> Result<(), XtaskError> {
    let env = FlashEnvironment::live(paths, &opts.image)?;
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut stdout = io::stdout();
    execute_with_env(&env, opts, &mut input, &mut stdout)
}

/// Parses arguments and runs `xtask flash`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}

/// Removable bus transport accepted for flashing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockTransport {
    Usb,
    Mmc,
}

impl BlockTransport {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Usb => "USB",
            Self::Mmc => "MMC",
        }
    }
}

/// Device major/minor pair from Linux `dev_t` or sysfs `dev` files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct DevNum {
    major: u32,
    minor: u32,
}

impl DevNum {
    const fn from_st_dev(dev: u64) -> Self {
        let major =
            (((dev & 0x0000_0000_000f_ff00) >> 8) | ((dev & 0xffff_f000_0000_0000) >> 32)) as u32;
        let minor = ((dev & 0x0000_0000_0000_00ff) | ((dev & 0x0000_0fff_fff0_0000) >> 12)) as u32;
        Self { major, minor }
    }

    const fn from_rdev(rdev: u64) -> Self {
        Self::from_st_dev(rdev)
    }

    fn parse(text: &str) -> Option<Self> {
        let (maj, min) = text.trim().split_once(':')?;
        Some(Self {
            major: maj.parse().ok()?,
            minor: min.parse().ok()?,
        })
    }
}

/// Source for procfs tables so live runs re-read fresh kernel state while tests can use files or strings.
#[derive(Clone, Debug)]
enum TextSource {
    File(PathBuf),
    #[cfg(test)]
    Inline(String),
}

impl TextSource {
    fn read(&self, label: &str) -> Result<String, XtaskError> {
        match self {
            Self::File(path) => fs::read_to_string(path).map_err(|err| {
                XtaskError::io(format!("reading {label} ({})", path.display()), err)
            }),
            #[cfg(test)]
            Self::Inline(text) => Ok(text.clone()),
        }
    }
}

/// Canonicalized target device node and its filesystem identity at inspection time.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedDevice {
    path: PathBuf,
    dev: u64,
    ino: u64,
    rdev: DevNum,
}

/// One parsed entry from `/proc/self/mountinfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MountEntry {
    dev: Option<DevNum>,
    mount_point: String,
    source: String,
}

/// One parsed entry from `/proc/swaps`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SwapEntry {
    filename: String,
}

/// Existing partition discovered on the target block device.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PartitionInfo {
    name: String,
    start_sector: u64,
    size_bytes: u64,
    dev_num: Option<DevNum>,
    mounts: Vec<String>,
}

/// Active block mapping holder discovered under sysfs `holders`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HolderInfo {
    name: String,
    dev_num: Option<DevNum>,
}

/// Inspected metadata for a candidate whole block device.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeviceInfo {
    block_name: String,
    device_path: PathBuf,
    transport: BlockTransport,
    model: String,
    serial: String,
    size_bytes: u64,
    read_only: bool,
    dev_num: Option<DevNum>,
    whole_mounts: Vec<String>,
    partitions: Vec<PartitionInfo>,
    holders: Vec<HolderInfo>,
    slave_names: Vec<String>,
}

/// Protected filesystem location that must never live on the flash target.
#[derive(Clone, Debug)]
struct ProtectedLocation {
    label: String,
    path: PathBuf,
    dev_num: Option<DevNum>,
}

/// Environment inputs for device inspection (abstracted for fake sysfs tests).
#[derive(Clone, Debug)]
struct FlashEnvironment {
    sys_block_root: PathBuf,
    dev_root: PathBuf,
    required_dev_dir: Option<PathBuf>,
    mountinfo: TextSource,
    swaps: TextSource,
    protected: Vec<ProtectedLocation>,
    require_block_device: bool,
    simulated_rdev: Option<DevNum>,
}

impl FlashEnvironment {
    fn live(paths: &WorkspacePaths, image: &Path) -> Result<Self, XtaskError> {
        let mountinfo_path = PathBuf::from("/proc/self/mountinfo");
        let swaps_path = PathBuf::from("/proc/swaps");
        // Verify procfs tables are readable up front.
        fs::read_to_string(&mountinfo_path)
            .map_err(|err| XtaskError::io("reading /proc/self/mountinfo", err))?;
        fs::read_to_string(&swaps_path)
            .map_err(|err| XtaskError::io("reading /proc/swaps", err))?;

        let mut protected = Vec::new();
        protected.push(ProtectedLocation {
            label: "root filesystem (/)".to_string(),
            path: PathBuf::from("/"),
            dev_num: stat_dev_num(Path::new("/")),
        });
        protected.push(ProtectedLocation {
            label: format!("build directory ({})", paths.target_dir.display()),
            path: paths.target_dir.clone(),
            dev_num: stat_dev_num_or_ancestor(&paths.target_dir),
        });
        protected.push(ProtectedLocation {
            label: format!("workspace directory ({})", paths.repo_root.display()),
            path: paths.repo_root.clone(),
            dev_num: stat_dev_num_or_ancestor(&paths.repo_root),
        });
        protected.push(ProtectedLocation {
            label: format!("disk image ({})", image.display()),
            path: image.to_path_buf(),
            dev_num: stat_dev_num_or_ancestor(image),
        });

        Ok(Self {
            sys_block_root: PathBuf::from("/sys/block"),
            dev_root: PathBuf::from("/dev"),
            required_dev_dir: Some(PathBuf::from("/dev")),
            mountinfo: TextSource::File(mountinfo_path),
            swaps: TextSource::File(swaps_path),
            protected,
            require_block_device: true,
            simulated_rdev: None,
        })
    }
}

fn flash_err(reason: impl Into<String>) -> XtaskError {
    XtaskError::Message {
        subject: "flash".to_string(),
        reason: reason.into(),
    }
}

fn execute_with_env<R: BufRead, W: Write>(
    env: &FlashEnvironment,
    opts: &FlashOptions,
    input: &mut R,
    output: &mut W,
) -> Result<(), XtaskError> {
    let image_meta = fs::metadata(&opts.image).map_err(|err| {
        flash_err(format!(
            "disk image {} is missing or unreadable: {err} (run `cargo xtask image` first)",
            opts.image.display()
        ))
    })?;
    if !image_meta.is_file() {
        return Err(flash_err(format!(
            "image path {} is not a regular file",
            opts.image.display()
        )));
    }
    let image_size = image_meta.len();
    if image_size == 0 {
        return Err(flash_err(format!(
            "disk image {} is empty",
            opts.image.display()
        )));
    }

    let resolved = resolve_device_path(&opts.device, env)?;
    let info = inspect_device(env, &resolved)?;
    print_device_summary(output, &info, &opts.image, image_size)?;
    validate_target(env, &info, image_size)?;

    if opts.dry_run {
        writeln!(output, "flash: dry-run passed, no blocks written")
            .map_err(|err| XtaskError::io("writing flash summary", err))?;
        return Ok(());
    }

    confirm_serial(input, output, &info)?;
    write_and_verify(env, &info, &resolved, &opts.image, image_size, output)?;
    Ok(())
}

fn verify_resolved_device_parent(
    resolved: &Path,
    env: &FlashEnvironment,
) -> Result<(), XtaskError> {
    if env.require_block_device && resolved.parent() != Some(Path::new("/dev")) {
        return Err(flash_err(format!(
            "target device {} must resolve directly under /dev",
            resolved.display()
        )));
    }
    if let Some(required_dir) = &env.required_dev_dir {
        let expected_parent =
            fs::canonicalize(required_dir).unwrap_or_else(|_| required_dir.clone());
        if resolved.parent() != Some(expected_parent.as_path()) {
            return Err(flash_err(format!(
                "target device {} must resolve directly under {}",
                resolved.display(),
                required_dir.display()
            )));
        }
    }
    Ok(())
}

fn verify_rdev_matches_sysfs(
    device_path: &Path,
    actual_rdev: DevNum,
    sysfs_dev: Option<DevNum>,
) -> Result<DevNum, XtaskError> {
    let expected = sysfs_dev.ok_or_else(|| {
        flash_err(format!(
            "cannot read major:minor device number from sysfs for {}",
            device_path.display()
        ))
    })?;
    if actual_rdev != expected {
        return Err(flash_err(format!(
            "device node {} has major:minor {}:{} which does not match sysfs {}:{}",
            device_path.display(),
            actual_rdev.major,
            actual_rdev.minor,
            expected.major,
            expected.minor
        )));
    }
    Ok(expected)
}

fn resolve_device_path(
    device: &Path,
    env: &FlashEnvironment,
) -> Result<ResolvedDevice, XtaskError> {
    let resolved = fs::canonicalize(device).map_err(|err| {
        flash_err(format!(
            "cannot resolve target device {}: {err}",
            device.display()
        ))
    })?;
    let meta = fs::metadata(&resolved).map_err(|err| {
        flash_err(format!(
            "cannot inspect target device {}: {err}",
            resolved.display()
        ))
    })?;
    if env.require_block_device && !meta.file_type().is_block_device() {
        return Err(flash_err(format!(
            "{} is not a block device",
            resolved.display()
        )));
    }
    verify_resolved_device_parent(&resolved, env)?;
    Ok(ResolvedDevice {
        path: resolved,
        dev: meta.dev(),
        ino: meta.ino(),
        rdev: DevNum::from_rdev(meta.rdev()),
    })
}

fn inspect_device(
    env: &FlashEnvironment,
    resolved: &ResolvedDevice,
) -> Result<DeviceInfo, XtaskError> {
    let device_path = &resolved.path;
    verify_resolved_device_parent(device_path, env)?;

    let block_name = device_path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !s.contains('/'))
        .ok_or_else(|| {
            flash_err(format!(
                "invalid block device name {}",
                device_path.display()
            ))
        })?
        .to_string();

    let sys_dir = env.sys_block_root.join(&block_name);
    if !sys_dir.is_dir() {
        return Err(flash_err(format!(
            "{} is not a whole disk in {} (pass a whole disk such as /dev/sdb or /dev/mmcblk0, not a partition)",
            device_path.display(),
            env.sys_block_root.display()
        )));
    }
    if sys_dir.join("partition").exists() {
        return Err(flash_err(format!(
            "{} is a partition, not a whole disk",
            device_path.display()
        )));
    }

    let dev_num = read_trimmed(&sys_dir.join("dev")).and_then(|s| DevNum::parse(&s));
    if env.require_block_device {
        verify_rdev_matches_sysfs(device_path, resolved.rdev, dev_num)?;
    } else if let Some(sim_rdev) = env.simulated_rdev {
        verify_rdev_matches_sysfs(device_path, sim_rdev, dev_num)?;
    }

    let transport = detect_transport(&sys_dir, &block_name)?;
    let size_sectors = read_trimmed_u64(&sys_dir.join("size")).ok_or_else(|| {
        flash_err(format!(
            "cannot read disk size from {}",
            sys_dir.join("size").display()
        ))
    })?;
    let size_bytes = size_sectors.saturating_mul(SYSFS_SECTOR_BYTES);
    let read_only = read_trimmed(&sys_dir.join("ro")).as_deref() == Some("1");

    let model = read_device_model(&sys_dir);
    let serial = read_device_serial(&sys_dir).unwrap_or_default();

    let mountinfo_text = env.mountinfo.read("/proc/self/mountinfo")?;
    let mounts = parse_mountinfo(&mountinfo_text);
    let whole_mounts = find_mounts_for(&mounts, &block_name, dev_num, &env.dev_root);
    let partitions = discover_partitions(&sys_dir, &block_name, &mounts, &env.dev_root);
    let holders = collect_holders(&env.sys_block_root, &sys_dir, &partitions);
    let slave_names = collect_slaves(&sys_dir);

    Ok(DeviceInfo {
        block_name,
        device_path: device_path.to_path_buf(),
        transport,
        model,
        serial,
        size_bytes,
        read_only,
        dev_num,
        whole_mounts,
        partitions,
        holders,
        slave_names,
    })
}

fn detect_transport(sys_dir: &Path, block_name: &str) -> Result<BlockTransport, XtaskError> {
    if is_virtual_or_internal_name(block_name) {
        return Err(flash_err(format!(
            "refusing non-removable block device {block_name} (only whole USB or MMC disks are allowed)"
        )));
    }

    let device_dir = sys_dir.join("device");
    let start = fs::canonicalize(&device_dir)
        .or_else(|_| fs::canonicalize(sys_dir))
        .unwrap_or_else(|_| sys_dir.to_path_buf());

    let mut cur: Option<&Path> = Some(start.as_path());
    let mut saw_mmc = false;
    let mut saw_usb = false;
    for _ in 0..MAX_SYSFS_WALK_DEPTH {
        let Some(dir) = cur else {
            break;
        };
        if let Some(subsys) = read_subsystem_name(dir) {
            match subsys.as_str() {
                "usb" | "usb_storage" => {
                    saw_usb = true;
                    break;
                }
                "mmc" => {
                    saw_mmc = true;
                }
                _ => {}
            }
        }
        if let Some(uevent) = read_trimmed(&dir.join("uevent")) {
            if uevent.lines().any(|line| {
                line == "DEVTYPE=usb_device"
                    || line == "DEVTYPE=usb_interface"
                    || line == "DRIVER=usb-storage"
                    || line == "DRIVER=uas"
            }) {
                saw_usb = true;
                break;
            }
            if uevent.lines().any(|line| {
                line == "DRIVER=mmcblk" || line == "MMC_TYPE=SD" || line == "MMC_TYPE=MMC"
            }) {
                saw_mmc = true;
            }
        }
        if dir.file_name().and_then(|s| s.to_str()) == Some("sys") {
            break;
        }
        cur = dir.parent();
    }

    if saw_usb {
        return Ok(BlockTransport::Usb);
    }
    if saw_mmc {
        return Ok(BlockTransport::Mmc);
    }

    let path_str = start.to_string_lossy();
    if path_str.contains("/usb") && !path_str.contains("/nvme") && !path_str.contains("/ata") {
        return Ok(BlockTransport::Usb);
    }
    if path_str.contains("/mmc_host/") && block_name.starts_with("mmcblk") {
        return Ok(BlockTransport::Mmc);
    }

    Err(flash_err(format!(
        "refusing {block_name} (not a USB or MMC disk)"
    )))
}

fn is_mmc_special_hardware_partition(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("mmcblk") else {
        return false;
    };
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return false;
    }
    let suffix = &rest[digits_len..];
    suffix.starts_with("boot") || suffix == "rpmb"
}

fn is_virtual_or_internal_name(name: &str) -> bool {
    name.starts_with("nvme")
        || name.starts_with("vd")
        || name.starts_with("loop")
        || name.starts_with("dm-")
        || name.starts_with("md")
        || name.starts_with("ram")
        || name.starts_with("zram")
        || name.starts_with("sr")
        || name.starts_with("fd")
        || name.starts_with("nbd")
        || name.starts_with("xvd")
        || is_mmc_special_hardware_partition(name)
}

fn read_subsystem_name(dir: &Path) -> Option<String> {
    let link = fs::read_link(dir.join("subsystem")).ok()?;
    link.file_name()?.to_str().map(str::to_string)
}

fn read_device_model(sys_dir: &Path) -> String {
    let device_dir = sys_dir.join("device");
    let direct_vendor = read_trimmed(&device_dir.join("vendor"));
    let direct_model =
        read_trimmed(&device_dir.join("model")).or_else(|| read_trimmed(&device_dir.join("name")));
    if let Some(model) = direct_model {
        if let Some(vendor) = direct_vendor
            && !vendor.is_empty()
            && !model.starts_with(&vendor)
        {
            return format!("{vendor} {model}");
        }
        return model;
    }

    if let Ok(canon) = fs::canonicalize(&device_dir) {
        let mut cur: Option<&Path> = Some(canon.as_path());
        for _ in 0..MAX_SYSFS_WALK_DEPTH {
            let Some(dir) = cur else {
                break;
            };
            if is_usb_hub(dir) {
                break;
            }
            if let Some(product) = read_trimmed(&dir.join("product")) {
                if let Some(mfg) = read_trimmed(&dir.join("manufacturer"))
                    && !mfg.is_empty()
                    && !product.starts_with(&mfg)
                {
                    return format!("{mfg} {product}");
                }
                return product;
            }
            if is_usb_device_node(dir) {
                break;
            }
            cur = dir.parent();
        }
    }

    "unknown".to_string()
}

fn is_usb_root_hub_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("usb") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn is_usb_hub(dir: &Path) -> bool {
    if dir
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(is_usb_root_hub_name)
    {
        return true;
    }
    read_trimmed(&dir.join("bDeviceClass"))
        .as_deref()
        .is_some_and(|cls| cls.eq_ignore_ascii_case("09"))
}

fn is_usb_device_node(dir: &Path) -> bool {
    if dir.join("bDeviceClass").is_file() {
        return true;
    }
    if let Some(uevent) = read_trimmed(&dir.join("uevent"))
        && uevent.lines().any(|line| line == "DEVTYPE=usb_device")
    {
        return true;
    }
    false
}

fn read_device_serial(sys_dir: &Path) -> Option<String> {
    let device_dir = sys_dir.join("device");
    if let Ok(canon) = fs::canonicalize(&device_dir) {
        let mut cur: Option<&Path> = Some(canon.as_path());
        for _ in 0..MAX_SYSFS_WALK_DEPTH {
            let Some(dir) = cur else {
                break;
            };
            if dir.file_name().and_then(|s| s.to_str()) == Some("sys") {
                break;
            }
            // Never read a USB root hub (`usbN`) or USB hub (`bDeviceClass == 09`) serial.
            if is_usb_hub(dir) {
                return None;
            }
            // Stop at the first USB device node so serial-less sticks do not climb to a hub.
            if is_usb_device_node(dir) {
                return read_trimmed(&dir.join("serial")).filter(|s| !s.is_empty());
            }
            if let Some(serial) = read_trimmed(&dir.join("serial"))
                && !serial.is_empty()
            {
                return Some(serial);
            }
            cur = dir.parent();
        }
        return None;
    }
    if !is_usb_hub(&device_dir) {
        return read_trimmed(&device_dir.join("serial")).filter(|s| !s.is_empty());
    }
    None
}

fn discover_partitions(
    sys_dir: &Path,
    block_name: &str,
    mounts: &[MountEntry],
    dev_root: &Path,
) -> Vec<PartitionInfo> {
    let mut parts = Vec::new();
    let Ok(entries) = fs::read_dir(sys_dir) else {
        return parts;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join("partition").exists() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with(block_name) {
            continue;
        }
        let start_sector = read_trimmed_u64(&path.join("start")).unwrap_or(0);
        let size_bytes = read_trimmed_u64(&path.join("size"))
            .unwrap_or(0)
            .saturating_mul(SYSFS_SECTOR_BYTES);
        let dev_num = read_trimmed(&path.join("dev")).and_then(|s| DevNum::parse(&s));
        let part_mounts = find_mounts_for(mounts, &name, dev_num, dev_root);
        parts.push(PartitionInfo {
            name,
            start_sector,
            size_bytes,
            dev_num,
            mounts: part_mounts,
        });
    }
    parts.sort_by(|a, b| {
        a.start_sector
            .cmp(&b.start_sector)
            .then(a.name.cmp(&b.name))
    });
    parts
}

fn collect_holders(
    sys_block_root: &Path,
    sys_dir: &Path,
    partitions: &[PartitionInfo],
) -> Vec<HolderInfo> {
    let mut queue = VecDeque::new();
    let mut seen = BTreeSet::new();
    let mut holders = Vec::new();

    enqueue_holders(&sys_dir.join("holders"), &mut seen, &mut queue);
    for part in partitions {
        enqueue_holders(
            &sys_dir.join(&part.name).join("holders"),
            &mut seen,
            &mut queue,
        );
    }

    let mut steps = 0usize;
    while let Some(holder) = queue.pop_front() {
        steps += 1;
        if steps > 64 {
            break;
        }
        let holder_dir = sys_block_root.join(&holder);
        let dev_num = read_trimmed(&holder_dir.join("dev")).and_then(|s| DevNum::parse(&s));
        enqueue_holders(&holder_dir.join("holders"), &mut seen, &mut queue);
        holders.push(HolderInfo {
            name: holder,
            dev_num,
        });
    }

    holders.sort_by(|a, b| a.name.cmp(&b.name));
    holders
}

fn collect_slaves(sys_dir: &Path) -> Vec<String> {
    let mut slaves = Vec::new();
    let Ok(entries) = fs::read_dir(sys_dir.join("slaves")) else {
        return slaves;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && !name.is_empty()
        {
            slaves.push(name.to_string());
        }
    }
    slaves.sort();
    slaves
}

fn enqueue_holders(holders_dir: &Path, seen: &mut BTreeSet<String>, queue: &mut VecDeque<String>) {
    let Ok(entries) = fs::read_dir(holders_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && seen.insert(name.to_string())
        {
            queue.push_back(name.to_string());
        }
    }
}

fn validate_target(
    env: &FlashEnvironment,
    info: &DeviceInfo,
    image_size: u64,
) -> Result<(), XtaskError> {
    if info.size_bytes == 0 {
        return Err(flash_err(format!(
            "target device {} reports zero size (insert media and retry)",
            info.device_path.display()
        )));
    }
    if info.size_bytes > MAX_FLASH_DEVICE_BYTES {
        return Err(flash_err(format!(
            "refusing {} ({}) because it exceeds the 256 GB safety limit",
            info.device_path.display(),
            format_size(info.size_bytes)
        )));
    }
    if info.read_only {
        return Err(flash_err(format!(
            "target device {} is marked read-only",
            info.device_path.display()
        )));
    }
    if image_size > info.size_bytes {
        return Err(flash_err(format!(
            "image ({}) is larger than target device {} ({})",
            format_size(image_size),
            info.device_path.display(),
            format_size(info.size_bytes)
        )));
    }
    if info.serial.is_empty() {
        return Err(flash_err(format!(
            "refusing {} because no device serial number is available for confirmation",
            info.device_path.display()
        )));
    }
    if !info.slave_names.is_empty() {
        return Err(flash_err(format!(
            "refusing {} because it depends on underlying block slaves ({})",
            info.device_path.display(),
            info.slave_names.join(", ")
        )));
    }

    let mut device_devs = BTreeSet::new();
    let mut device_names = BTreeSet::new();
    device_names.insert(info.block_name.clone());
    if let Some(dev) = info.dev_num {
        device_devs.insert(dev);
    }
    for part in &info.partitions {
        device_names.insert(part.name.clone());
        if let Some(dev) = part.dev_num {
            device_devs.insert(dev);
        }
    }
    for holder in &info.holders {
        device_names.insert(holder.name.clone());
        if let Some(dev) = holder.dev_num {
            device_devs.insert(dev);
        }
    }

    let mountinfo_text = env.mountinfo.read("/proc/self/mountinfo")?;
    let mounts = parse_mountinfo(&mountinfo_text);

    for loc in &env.protected {
        if let Some(dev) = loc.dev_num
            && device_devs.contains(&dev)
        {
            return Err(flash_err(format!(
                "refusing {} because it holds {}",
                info.device_path.display(),
                loc.label
            )));
        }
        if let Some(best_mount) = longest_matching_mount(&mounts, &loc.path) {
            let matches_dev = best_mount
                .dev
                .map(|d| device_devs.contains(&d))
                .unwrap_or(false);
            let matches_source =
                source_matches_any_device(&best_mount.source, &device_names, &env.dev_root);
            if matches_dev || matches_source {
                return Err(flash_err(format!(
                    "refusing {} because it holds {} (mounted via {})",
                    info.device_path.display(),
                    loc.label,
                    best_mount.mount_point
                )));
            }
        }
    }

    let mut active_mounts = BTreeMap::new();
    if !info.whole_mounts.is_empty() {
        active_mounts.insert(info.block_name.clone(), info.whole_mounts.clone());
    }
    for part in &info.partitions {
        if !part.mounts.is_empty() {
            active_mounts.insert(part.name.clone(), part.mounts.clone());
        }
    }
    for holder in &info.holders {
        let holder_mounts = find_mounts_for(&mounts, &holder.name, holder.dev_num, &env.dev_root);
        if !holder_mounts.is_empty() {
            active_mounts.insert(holder.name.clone(), holder_mounts);
        }
    }
    if !active_mounts.is_empty() {
        let mut details = Vec::new();
        for (name, mps) in active_mounts {
            details.push(format!("/dev/{name} on {}", mps.join(", ")));
        }
        return Err(flash_err(format!(
            "refusing {} because partitions are mounted ({}), unmount them first",
            info.device_path.display(),
            details.join(", ")
        )));
    }

    let swaps_text = env.swaps.read("/proc/swaps")?;
    let swaps = parse_swaps(&swaps_text);
    let active_swaps = find_active_swaps(
        &swaps,
        &device_names,
        &device_devs,
        &env.dev_root,
        env.require_block_device,
    );
    if !active_swaps.is_empty() {
        return Err(flash_err(format!(
            "refusing {} because swap is active ({}), disable swap first",
            info.device_path.display(),
            active_swaps.join(", ")
        )));
    }

    if !info.holders.is_empty() {
        let names: Vec<&str> = info.holders.iter().map(|h| h.name.as_str()).collect();
        return Err(flash_err(format!(
            "refusing {} because it is held by active block mappings ({})",
            info.device_path.display(),
            names.join(", ")
        )));
    }

    Ok(())
}

fn print_device_summary<W: Write>(
    output: &mut W,
    info: &DeviceInfo,
    image: &Path,
    image_size: u64,
) -> Result<(), XtaskError> {
    writeln!(
        output,
        "flash: target {} ({})",
        info.device_path.display(),
        info.transport.as_str()
    )
    .map_err(|err| XtaskError::io("writing flash summary", err))?;
    writeln!(output, "  model:  {}", info.model)
        .map_err(|err| XtaskError::io("writing flash summary", err))?;
    writeln!(
        output,
        "  serial: {}",
        if info.serial.is_empty() {
            "<none>"
        } else {
            &info.serial
        }
    )
    .map_err(|err| XtaskError::io("writing flash summary", err))?;
    writeln!(
        output,
        "  size:   {} ({} bytes)",
        format_size(info.size_bytes),
        info.size_bytes
    )
    .map_err(|err| XtaskError::io("writing flash summary", err))?;
    writeln!(
        output,
        "  image:  {} ({})",
        image.display(),
        format_size(image_size)
    )
    .map_err(|err| XtaskError::io("writing flash summary", err))?;

    if info.partitions.is_empty() {
        writeln!(output, "  parts:  none")
            .map_err(|err| XtaskError::io("writing flash summary", err))?;
    } else {
        writeln!(output, "  parts:").map_err(|err| XtaskError::io("writing flash summary", err))?;
        for part in &info.partitions {
            let mount_note = if part.mounts.is_empty() {
                String::new()
            } else {
                format!(" [mounted: {}]", part.mounts.join(", "))
            };
            writeln!(
                output,
                "    /dev/{} start={} size={}{}",
                part.name,
                part.start_sector,
                format_size(part.size_bytes),
                mount_note
            )
            .map_err(|err| XtaskError::io("writing flash summary", err))?;
        }
    }
    Ok(())
}

fn confirm_serial<R: BufRead, W: Write>(
    input: &mut R,
    output: &mut W,
    info: &DeviceInfo,
) -> Result<(), XtaskError> {
    write!(
        output,
        "Type the serial number ({}) to erase and flash {}: ",
        info.serial,
        info.device_path.display()
    )
    .map_err(|err| XtaskError::io("writing confirmation prompt", err))?;
    output
        .flush()
        .map_err(|err| XtaskError::io("flushing confirmation prompt", err))?;

    let mut line = String::new();
    input
        .read_line(&mut line)
        .map_err(|err| XtaskError::io("reading serial confirmation", err))?;
    let typed = line.trim_end_matches(['\r', '\n']);
    if typed != info.serial {
        return Err(flash_err(
            "serial number did not match, aborted without writing",
        ));
    }
    Ok(())
}

fn open_target_exclusive(device_path: &Path) -> Result<File, XtaskError> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(LINUX_O_EXCL)
        .open(device_path)
        .map_err(|err| XtaskError::io(format!("opening {}", device_path.display()), err))
}

fn reverify_before_write(
    env: &FlashEnvironment,
    initial_info: &DeviceInfo,
    initial_resolved: &ResolvedDevice,
    dst: &File,
    image_size: u64,
) -> Result<(), XtaskError> {
    let fd_meta = dst
        .metadata()
        .map_err(|err| XtaskError::io("inspecting opened target device", err))?;
    let fd_rdev = DevNum::from_rdev(fd_meta.rdev());
    if fd_meta.dev() != initial_resolved.dev
        || fd_meta.ino() != initial_resolved.ino
        || fd_rdev != initial_resolved.rdev
    {
        return Err(flash_err(format!(
            "target device {} changed after confirmation, aborted before writing",
            initial_resolved.path.display()
        )));
    }
    if env.require_block_device {
        if !fd_meta.file_type().is_block_device() {
            return Err(flash_err(format!(
                "{} is no longer a block device, aborted before writing",
                initial_resolved.path.display()
            )));
        }
        verify_rdev_matches_sysfs(&initial_resolved.path, fd_rdev, initial_info.dev_num)?;
    }

    let current_resolved = resolve_device_path(&initial_resolved.path, env)?;
    if current_resolved != *initial_resolved {
        return Err(flash_err(format!(
            "target device {} changed after confirmation, aborted before writing",
            initial_resolved.path.display()
        )));
    }
    let current_info = inspect_device(env, &current_resolved)?;
    if current_info.serial != initial_info.serial
        || current_info.dev_num != initial_info.dev_num
        || current_info.size_bytes != initial_info.size_bytes
    {
        return Err(flash_err(format!(
            "target device {} identity changed after confirmation, aborted before writing",
            initial_resolved.path.display()
        )));
    }
    validate_target(env, &current_info, image_size)?;
    Ok(())
}

fn write_and_verify<W: Write>(
    env: &FlashEnvironment,
    info: &DeviceInfo,
    resolved: &ResolvedDevice,
    image_path: &Path,
    image_size: u64,
    output: &mut W,
) -> Result<(), XtaskError> {
    let device_path = &resolved.path;
    let mut dst = open_target_exclusive(device_path)?;
    reverify_before_write(env, info, resolved, &dst, image_size)?;

    writeln!(
        output,
        "flash: writing {} to {}",
        format_size(image_size),
        device_path.display()
    )
    .map_err(|err| XtaskError::io("writing flash progress", err))?;

    let mut src = File::open(image_path)
        .map_err(|err| XtaskError::io(format!("opening {}", image_path.display()), err))?;

    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    let mut written = 0u64;
    let mut next_report = PROGRESS_STEP_BYTES;

    loop {
        let n = src
            .read(&mut buf)
            .map_err(|err| XtaskError::io(format!("reading {}", image_path.display()), err))?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])
            .map_err(|err| XtaskError::io(format!("writing {}", device_path.display()), err))?;
        written = written.saturating_add(n as u64);
        if written >= next_report && written < image_size {
            writeln!(
                output,
                "wrote {} / {}",
                format_size(written),
                format_size(image_size)
            )
            .map_err(|err| XtaskError::io("writing flash progress", err))?;
            next_report = next_report.saturating_add(PROGRESS_STEP_BYTES);
        }
    }

    if written != image_size {
        return Err(flash_err(format!(
            "short write ({written} of {image_size} bytes)"
        )));
    }

    dst.sync_all()
        .map_err(|err| XtaskError::io(format!("syncing {}", device_path.display()), err))?;

    writeln!(
        output,
        "flash: verifying {} by read-back",
        format_size(image_size)
    )
    .map_err(|err| XtaskError::io("writing verification progress", err))?;

    src.seek(SeekFrom::Start(0))
        .map_err(|err| XtaskError::io(format!("seeking {}", image_path.display()), err))?;
    dst.seek(SeekFrom::Start(0))
        .map_err(|err| XtaskError::io(format!("seeking {}", device_path.display()), err))?;

    let mut expected = vec![0u8; IO_CHUNK_BYTES];
    let mut actual = vec![0u8; IO_CHUNK_BYTES];
    let mut verified = 0u64;

    while verified < image_size {
        let remaining = (image_size - verified) as usize;
        let to_read = remaining.min(IO_CHUNK_BYTES);
        src.read_exact(&mut expected[..to_read])
            .map_err(|err| XtaskError::io(format!("re-reading {}", image_path.display()), err))?;
        dst.read_exact(&mut actual[..to_read]).map_err(|err| {
            XtaskError::io(format!("reading back {}", device_path.display()), err)
        })?;
        if expected[..to_read] != actual[..to_read] {
            let mismatch = expected[..to_read]
                .iter()
                .zip(actual[..to_read].iter())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            let offset = verified + mismatch as u64;
            return Err(flash_err(format!(
                "read-back verification failed at byte offset {offset} (expected 0x{:02x}, got 0x{:02x})",
                expected[mismatch], actual[mismatch]
            )));
        }
        verified = verified.saturating_add(to_read as u64);
    }

    writeln!(
        output,
        "flash: verified {} written to {}",
        format_size(verified),
        device_path.display()
    )
    .map_err(|err| XtaskError::io("writing flash completion", err))?;
    Ok(())
}

fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let left_fields: Vec<&str> = left.split_whitespace().collect();
        let right_fields: Vec<&str> = right.split_whitespace().collect();
        if left_fields.len() < 5 || right_fields.len() < 2 {
            continue;
        }
        let dev = DevNum::parse(left_fields[2]);
        let mount_point = unescape_mountinfo(left_fields[4]);
        let source = unescape_mountinfo(right_fields[1]);
        entries.push(MountEntry {
            dev,
            mount_point,
            source,
        });
    }
    entries
}

fn parse_swaps(text: &str) -> Vec<SwapEntry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(raw_name) = trimmed.split_whitespace().next() else {
            continue;
        };
        if raw_name == "Filename" {
            continue;
        }
        entries.push(SwapEntry {
            filename: unescape_mountinfo(raw_name),
        });
    }
    entries
}

fn unescape_mountinfo(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && let Ok(oct) = std::str::from_utf8(&bytes[i + 1..i + 4])
            && let Ok(val) = u8::from_str_radix(oct, 8)
        {
            out.push(val);
            i += 4;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_source_block_name(source: &str, dev_root: &Path) -> Option<String> {
    let path = Path::new(source);
    let canon_dev_root = fs::canonicalize(dev_root).unwrap_or_else(|_| dev_root.to_path_buf());
    let under_dev =
        path.starts_with("/dev") || path.starts_with(dev_root) || path.starts_with(&canon_dev_root);
    if !under_dev {
        return None;
    }
    if let Ok(canon) = fs::canonicalize(path) {
        if canon.parent() == Some(Path::new("/dev"))
            || canon.parent() == Some(dev_root)
            || canon.parent() == Some(canon_dev_root.as_path())
        {
            return canon.file_name()?.to_str().map(str::to_string);
        }
        return None;
    }
    // Fallback for synthetic inline mountinfo/swaps entries in unit tests when the node does not exist.
    for prefix in [Path::new("/dev"), dev_root, canon_dev_root.as_path()] {
        if let Ok(rel) = path.strip_prefix(prefix) {
            let s = rel.to_str()?;
            if !s.is_empty() && !s.contains('/') {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn find_mounts_for(
    mounts: &[MountEntry],
    block_name: &str,
    dev_num: Option<DevNum>,
    dev_root: &Path,
) -> Vec<String> {
    let mut matched = Vec::new();
    for entry in mounts {
        let dev_hit = dev_num.is_some() && entry.dev == dev_num;
        let path_hit =
            resolve_source_block_name(&entry.source, dev_root).as_deref() == Some(block_name);
        if (dev_hit || path_hit) && !matched.contains(&entry.mount_point) {
            matched.push(entry.mount_point.clone());
        }
    }
    matched
}

fn find_active_swaps(
    swaps: &[SwapEntry],
    device_names: &BTreeSet<String>,
    device_devs: &BTreeSet<DevNum>,
    dev_root: &Path,
    require_block_device: bool,
) -> Vec<String> {
    let mut matched = Vec::new();
    for entry in swaps {
        let name_hit = resolve_source_block_name(&entry.filename, dev_root)
            .is_some_and(|name| device_names.contains(&name));
        let rdev_hit = if require_block_device {
            fs::metadata(&entry.filename)
                .ok()
                .filter(|m| m.file_type().is_block_device())
                .map(|m| DevNum::from_rdev(m.rdev()))
                .is_some_and(|d| device_devs.contains(&d))
        } else {
            false
        };
        if (name_hit || rdev_hit) && !matched.contains(&entry.filename) {
            matched.push(entry.filename.clone());
        }
    }
    matched
}

fn longest_matching_mount<'a>(mounts: &'a [MountEntry], path: &Path) -> Option<&'a MountEntry> {
    let target = path.to_string_lossy();
    let mut best: Option<&MountEntry> = None;
    let mut best_len = 0usize;
    for entry in mounts {
        let mp = entry.mount_point.as_str();
        let is_match = if mp == "/" {
            target.starts_with('/')
        } else {
            target == mp || target.starts_with(&format!("{mp}/"))
        };
        if is_match && mp.len() >= best_len {
            best_len = mp.len();
            best = Some(entry);
        }
    }
    best
}

fn source_matches_any_device(
    source: &str,
    device_names: &BTreeSet<String>,
    dev_root: &Path,
) -> bool {
    let Some(base) = resolve_source_block_name(source, dev_root) else {
        return false;
    };
    device_names.contains(&base)
}

fn stat_dev_num(path: &Path) -> Option<DevNum> {
    let meta = fs::metadata(path).ok()?;
    Some(DevNum::from_st_dev(meta.dev()))
}

fn stat_dev_num_or_ancestor(path: &Path) -> Option<DevNum> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if let Some(dev) = stat_dev_num(p) {
            return Some(dev);
        }
        cur = p.parent();
    }
    None
}

fn read_trimmed(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    Some(text.trim().to_string())
}

fn read_trimmed_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

fn format_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.2} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "ferrite-flash-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct FakeBlockSpec<'a> {
        name: &'a str,
        subsystem: &'a str,
        model: &'a str,
        serial: &'a str,
        size_bytes: u64,
        dev: &'a str,
        ro: bool,
        partitions: &'a [(&'a str, u64, u64, &'a str)],
    }

    fn build_fake_sysfs(root: &Path, spec: &FakeBlockSpec<'_>) -> PathBuf {
        let sys_root = root.join("sys");
        let sys_block = sys_root.join("block");
        let bus_dir = sys_root.join("bus").join(spec.subsystem);
        fs::create_dir_all(&sys_block).unwrap();
        fs::create_dir_all(&bus_dir).unwrap();

        let device_real = match spec.subsystem {
            "usb" => {
                let root_hub = sys_root.join("devices/pci0/usb1");
                let usb_dev = root_hub.join("1-2");
                let scsi_dev = usb_dev.join("1-2:1.0/host0/target0:0:0/0:0:0:0");
                fs::create_dir_all(&scsi_dev).unwrap();
                fs::write(root_hub.join("bDeviceClass"), "09\n").unwrap();
                fs::write(root_hub.join("uevent"), "DEVTYPE=usb_device\n").unwrap();
                fs::write(root_hub.join("serial"), "0000:00:14.0\n").unwrap();
                symlink(&bus_dir, usb_dev.join("subsystem")).unwrap();
                fs::write(usb_dev.join("bDeviceClass"), "00\n").unwrap();
                fs::write(usb_dev.join("uevent"), "DEVTYPE=usb_device\n").unwrap();
                if !spec.serial.is_empty() {
                    fs::write(usb_dev.join("serial"), format!("{}\n", spec.serial)).unwrap();
                }
                fs::write(scsi_dev.join("model"), format!("{}\n", spec.model)).unwrap();
                scsi_dev
            }
            "mmc" => {
                let mmc_dev = sys_root.join("devices/platform/mmc_host/mmc0/mmc0:aaaa");
                fs::create_dir_all(&mmc_dev).unwrap();
                symlink(&bus_dir, mmc_dev.join("subsystem")).unwrap();
                fs::write(mmc_dev.join("name"), format!("{}\n", spec.model)).unwrap();
                if !spec.serial.is_empty() {
                    fs::write(mmc_dev.join("serial"), format!("{}\n", spec.serial)).unwrap();
                }
                mmc_dev
            }
            other => {
                let dev = sys_root.join(format!("devices/pci0/{other}0"));
                fs::create_dir_all(&dev).unwrap();
                symlink(&bus_dir, dev.join("subsystem")).unwrap();
                fs::write(dev.join("model"), format!("{}\n", spec.model)).unwrap();
                if !spec.serial.is_empty() {
                    fs::write(dev.join("serial"), format!("{}\n", spec.serial)).unwrap();
                }
                dev
            }
        };

        let blk_dir = sys_block.join(spec.name);
        fs::create_dir_all(&blk_dir).unwrap();
        symlink(&device_real, blk_dir.join("device")).unwrap();
        fs::write(
            blk_dir.join("size"),
            format!("{}\n", spec.size_bytes / SYSFS_SECTOR_BYTES),
        )
        .unwrap();
        fs::write(blk_dir.join("dev"), format!("{}\n", spec.dev)).unwrap();
        fs::write(blk_dir.join("ro"), if spec.ro { "1\n" } else { "0\n" }).unwrap();

        for (pname, start, bytes, pdev) in spec.partitions {
            let pdir = blk_dir.join(pname);
            fs::create_dir_all(&pdir).unwrap();
            fs::write(pdir.join("partition"), "1\n").unwrap();
            fs::write(pdir.join("start"), format!("{start}\n")).unwrap();
            fs::write(
                pdir.join("size"),
                format!("{}\n", bytes / SYSFS_SECTOR_BYTES),
            )
            .unwrap();
            fs::write(pdir.join("dev"), format!("{pdev}\n")).unwrap();
        }

        sys_block
    }

    fn make_fake_dev_file(root: &Path, name: &str, size_bytes: u64) -> PathBuf {
        let path = root.join("dev").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = File::create(&path).unwrap();
        file.set_len(size_bytes).unwrap();
        path
    }

    fn make_image_file(root: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = root.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn base_fake_env(root: &Path, sys_block_root: PathBuf) -> FlashEnvironment {
        FlashEnvironment {
            sys_block_root,
            dev_root: root.join("dev"),
            required_dev_dir: Some(root.join("dev")),
            mountinfo: TextSource::Inline(String::new()),
            swaps: TextSource::Inline(String::new()),
            protected: Vec::new(),
            require_block_device: false,
            simulated_rdev: None,
        }
    }

    /// `BufRead` that triggers a side-effect hook right before delivering the typed serial,
    /// simulating races that happen while the operator reads and types the serial number.
    struct HookedInput<F: FnMut()> {
        cursor: Cursor<Vec<u8>>,
        hook: Option<F>,
    }

    impl<F: FnMut()> Read for HookedInput<F> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(mut f) = self.hook.take() {
                f();
            }
            self.cursor.read(buf)
        }
    }

    impl<F: FnMut()> BufRead for HookedInput<F> {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            if let Some(mut f) = self.hook.take() {
                f();
            }
            self.cursor.fill_buf()
        }

        fn consume(&mut self, amt: usize) {
            self.cursor.consume(amt);
        }
    }

    #[test]
    fn flash_accepts_usb_and_mmc_dry_run_and_writes_with_serial_confirmation() {
        let tmp = TempDir::new("usb-ok");
        let sys_block = build_fake_sysfs(
            &tmp.path,
            &FakeBlockSpec {
                name: "sdb",
                subsystem: "usb",
                model: "SanDisk Ultra",
                serial: "USB-SER-42",
                size_bytes: 16 * 1024 * 1024,
                dev: "8:16",
                ro: false,
                partitions: &[("sdb1", 2048, 8 * 1024 * 1024, "8:17")],
            },
        );
        let target = make_fake_dev_file(&tmp.path, "sdb", 16 * 1024 * 1024);
        let mut payload = vec![0u8; 2 * 1024 * 1024 + 137];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = ((i * 31 + 7) & 0xff) as u8;
        }
        let image = make_image_file(&tmp.path, "ferrite.img", &payload);

        let mut env = base_fake_env(&tmp.path, sys_block);
        env.mountinfo = TextSource::Inline("22 1 8:1 / / rw - ext4 /dev/sda1 rw\n".to_string());
        env.protected = vec![
            ProtectedLocation {
                label: "root filesystem (/)".to_string(),
                path: PathBuf::from("/"),
                dev_num: Some(DevNum { major: 8, minor: 1 }),
            },
            ProtectedLocation {
                label: "build directory".to_string(),
                path: PathBuf::from("/tmp/build"),
                dev_num: Some(DevNum { major: 8, minor: 1 }),
            },
        ];

        // Dry run succeeds without writing.
        let dry_opts = FlashOptions {
            device: target.clone(),
            image: image.clone(),
            dry_run: true,
        };
        let mut out = Vec::new();
        execute_with_env(&env, &dry_opts, &mut Cursor::new(b""), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("USB"));
        assert!(text.contains("SanDisk Ultra"));
        assert!(text.contains("USB-SER-42"));
        assert!(text.contains("/dev/sdb1"));
        assert!(text.contains("dry-run passed"));
        assert_eq!(fs::read(&target).unwrap()[0], 0);

        // Wrong serial aborts without writing and has no redundant "flash: " prefix.
        let write_opts = FlashOptions {
            device: target.clone(),
            image: image.clone(),
            dry_run: false,
        };
        let mut out = Vec::new();
        let err = execute_with_env(&env, &write_opts, &mut Cursor::new(b"WRONG\n"), &mut out)
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("serial number did not match"), "{msg}");
        assert!(!msg.contains("flash: flash:"), "{msg}");
        assert_eq!(fs::read(&target).unwrap()[0], 0);

        // Matching serial writes and verifies exact bytes.
        let mut out = Vec::new();
        execute_with_env(
            &env,
            &write_opts,
            &mut Cursor::new(b"USB-SER-42\n"),
            &mut out,
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("verified"));
        let disk_bytes = fs::read(&target).unwrap();
        assert_eq!(&disk_bytes[..payload.len()], payload.as_slice());
    }

    #[test]
    fn flash_refuses_non_removable_oversized_partition_root_build_and_mounted_disks() {
        // 1. Non-USB/MMC disk (SATA/PCI), also checking no redundant "flash: " prefix.
        let tmp = TempDir::new("refusals");
        let sys_block = build_fake_sysfs(
            &tmp.path,
            &FakeBlockSpec {
                name: "sda",
                subsystem: "scsi",
                model: "Internal SSD",
                serial: "SSD-001",
                size_bytes: 128 * 1024 * 1024 * 1024,
                dev: "8:0",
                ro: false,
                partitions: &[],
            },
        );
        let target = make_fake_dev_file(&tmp.path, "sda", 1024 * 1024);
        let image = make_image_file(&tmp.path, "ferrite.img", &[0x5a; 4096]);
        let env = base_fake_env(&tmp.path, sys_block);
        let opts = FlashOptions {
            device: target,
            image: image.clone(),
            dry_run: true,
        };
        let err =
            execute_with_env(&env, &opts, &mut Cursor::new(b""), &mut Vec::new()).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("not a USB or MMC"), "{msg}");
        assert!(!msg.contains("flash: flash:"), "{msg}");

        // 2. Oversized USB disk (> 256 GiB).
        let tmp_big = TempDir::new("oversized");
        let sys_big = build_fake_sysfs(
            &tmp_big.path,
            &FakeBlockSpec {
                name: "sdc",
                subsystem: "usb",
                model: "Big External",
                serial: "BIG-512",
                size_bytes: 512 * 1024 * 1024 * 1024,
                dev: "8:32",
                ro: false,
                partitions: &[],
            },
        );
        let target_big = make_fake_dev_file(&tmp_big.path, "sdc", 1024 * 1024);
        let env_big = base_fake_env(&tmp_big.path, sys_big);
        let err = execute_with_env(
            &env_big,
            &FlashOptions {
                device: target_big,
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("256 GB"), "{err}");

        // 3. Partition path (not in /sys/block).
        let part_file = make_fake_dev_file(&tmp_big.path, "sdc1", 1024 * 1024);
        let err = execute_with_env(
            &env_big,
            &FlashOptions {
                device: part_file,
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("not a whole disk"), "{err}");

        // 4. MMC disk holding root filesystem (/) or build directory or mounted partition.
        let tmp_mmc = TempDir::new("mmc-protected");
        let sys_mmc = build_fake_sysfs(
            &tmp_mmc.path,
            &FakeBlockSpec {
                name: "mmcblk0",
                subsystem: "mmc",
                model: "SD32G",
                serial: "0x1234abcd",
                size_bytes: 32 * 1024 * 1024 * 1024,
                dev: "179:0",
                ro: false,
                partitions: &[
                    ("mmcblk0p1", 8192, 256 * 1024 * 1024, "179:1"),
                    ("mmcblk0p2", 532480, 16 * 1024 * 1024 * 1024, "179:2"),
                ],
            },
        );
        let target_mmc = make_fake_dev_file(&tmp_mmc.path, "mmcblk0", 1024 * 1024);

        let mut env_root = base_fake_env(&tmp_mmc.path, sys_mmc.clone());
        env_root.mountinfo =
            TextSource::Inline("22 1 179:2 / / rw - ext4 /dev/mmcblk0p2 rw\n".to_string());
        env_root.protected = vec![ProtectedLocation {
            label: "root filesystem (/)".to_string(),
            path: PathBuf::from("/"),
            dev_num: Some(DevNum {
                major: 179,
                minor: 2,
            }),
        }];
        let err = execute_with_env(
            &env_root,
            &FlashOptions {
                device: target_mmc.clone(),
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("root filesystem"), "{err}");

        let mut env_build = base_fake_env(&tmp_mmc.path, sys_mmc.clone());
        env_build.mountinfo = TextSource::Inline(
            "25 1 179:1 /mnt/work /mnt/work rw - ext4 /dev/mmcblk0p1 rw\n".to_string(),
        );
        env_build.protected = vec![ProtectedLocation {
            label: "build directory (/mnt/work/target)".to_string(),
            path: PathBuf::from("/mnt/work/target"),
            dev_num: None,
        }];
        let err = execute_with_env(
            &env_build,
            &FlashOptions {
                device: target_mmc.clone(),
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("build directory"), "{err}");

        let mut env_mounted = base_fake_env(&tmp_mmc.path, sys_mmc);
        env_mounted.mountinfo = TextSource::Inline(
            "29 1 179:1 /media/sd /media/sd rw - vfat /dev/mmcblk0p1 rw\n\
             30 1 179:2 /media/data /media/data rw - ext2 /dev/mmcblk0p2 rw\n"
                .to_string(),
        );
        let err = execute_with_env(
            &env_mounted,
            &FlashOptions {
                device: target_mmc,
                image,
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        let mounted_msg = err.to_string();
        assert!(mounted_msg.contains("mounted"), "{mounted_msg}");
        assert!(
            !mounted_msg.contains(';'),
            "error text must not contain semicolons: {mounted_msg}"
        );
    }

    #[test]
    fn flash_rejects_dev_parent_traversal_and_rdev_mismatch() {
        // 1. parse_args rejects `/dev/../tmp/sdb`.
        let paths = WorkspacePaths::new("/tmp/repo", "/tmp/target");
        let err = parse_args(&paths, &["/dev/../tmp/sdb".to_string()]).unwrap_err();
        assert!(err.to_string().contains("/dev/"), "{err}");

        // 2. Symlink inside fake /dev pointing outside /dev is rejected after canonicalization.
        let tmp = TempDir::new("dev-parent");
        let sys_block = build_fake_sysfs(
            &tmp.path,
            &FakeBlockSpec {
                name: "sdb",
                subsystem: "usb",
                model: "SanDisk",
                serial: "SER-1",
                size_bytes: 16 * 1024 * 1024,
                dev: "8:16",
                ro: false,
                partitions: &[],
            },
        );
        let outside = tmp.path.join("outside/sdb");
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(&outside, vec![0u8; 4096]).unwrap();
        let dev_dir = tmp.path.join("dev");
        fs::create_dir_all(&dev_dir).unwrap();
        let escaped_link = dev_dir.join("sdb");
        symlink(&outside, &escaped_link).unwrap();

        let image = make_image_file(&tmp.path, "ferrite.img", &[0x11; 4096]);
        let env = base_fake_env(&tmp.path, sys_block.clone());
        let err = execute_with_env(
            &env,
            &FlashOptions {
                device: escaped_link,
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("must resolve directly under"),
            "{err}"
        );

        // 3. rdev mismatch against /sys/block/<name>/dev is rejected.
        let target = make_fake_dev_file(&tmp.path, "sdb_real", 16 * 1024 * 1024);
        let real_link = dev_dir.join("sdb_link");
        let _ = fs::remove_file(&real_link);
        fs::rename(&target, dev_dir.join("sdb_tmp")).unwrap();
        let _ = fs::remove_file(dev_dir.join("sdb"));
        fs::rename(dev_dir.join("sdb_tmp"), dev_dir.join("sdb")).unwrap();
        let real_target = dev_dir.join("sdb");

        let mut env_bad_rdev = base_fake_env(&tmp.path, sys_block.clone());
        env_bad_rdev.simulated_rdev = Some(DevNum { major: 8, minor: 0 });
        let err = execute_with_env(
            &env_bad_rdev,
            &FlashOptions {
                device: real_target.clone(),
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not match sysfs"), "{err}");

        // Matching rdev passes.
        let mut env_ok_rdev = base_fake_env(&tmp.path, sys_block);
        env_ok_rdev.simulated_rdev = Some(DevNum {
            major: 8,
            minor: 16,
        });
        execute_with_env(
            &env_ok_rdev,
            &FlashOptions {
                device: real_target,
                image,
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap();

        // Direct check on require_block_device parent rule.
        let mut live_like = env_ok_rdev;
        live_like.require_block_device = true;
        live_like.required_dev_dir = None;
        assert!(verify_resolved_device_parent(Path::new("/tmp/sdb"), &live_like).is_err());
        assert!(verify_resolved_device_parent(Path::new("/dev/sub/sdb"), &live_like).is_err());
        assert!(verify_resolved_device_parent(Path::new("/dev/sdb"), &live_like).is_ok());
    }

    #[test]
    fn flash_reverifies_serial_mounts_swaps_and_inode_after_confirmation() {
        let tmp = TempDir::new("toctou");
        let sys_block = build_fake_sysfs(
            &tmp.path,
            &FakeBlockSpec {
                name: "sdb",
                subsystem: "usb",
                model: "SanDisk Ultra",
                serial: "ORIG-SERIAL",
                size_bytes: 16 * 1024 * 1024,
                dev: "8:16",
                ro: false,
                partitions: &[("sdb1", 2048, 8 * 1024 * 1024, "8:17")],
            },
        );
        let target = make_fake_dev_file(&tmp.path, "sdb", 1024 * 1024);
        let image = make_image_file(&tmp.path, "ferrite.img", &[0xCC; 4096]);
        let mountinfo_path = tmp.path.join("mountinfo");
        let swaps_path = tmp.path.join("swaps");
        fs::write(&mountinfo_path, "").unwrap();
        fs::write(&swaps_path, "Filename\tType\tSize\tUsed\tPriority\n").unwrap();

        let mut env = base_fake_env(&tmp.path, sys_block.clone());
        env.mountinfo = TextSource::File(mountinfo_path.clone());
        env.swaps = TextSource::File(swaps_path.clone());
        let opts = FlashOptions {
            device: target.clone(),
            image: image.clone(),
            dry_run: false,
        };

        // 1. Partition gets automounted while user is typing the serial.
        let mi_clone = mountinfo_path.clone();
        let mut input = HookedInput {
            cursor: Cursor::new(b"ORIG-SERIAL\n".to_vec()),
            hook: Some(move || {
                fs::write(
                    &mi_clone,
                    "40 1 8:17 /media/usb /media/usb rw - vfat /dev/sdb1 rw\n",
                )
                .unwrap();
            }),
        };
        let err = execute_with_env(&env, &opts, &mut input, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("mounted"), "{err}");
        assert_eq!(fs::read(&target).unwrap()[0], 0);
        fs::write(&mountinfo_path, "").unwrap();

        // 2. Swap becomes active while user is typing the serial.
        let sw_clone = swaps_path.clone();
        let mut input = HookedInput {
            cursor: Cursor::new(b"ORIG-SERIAL\n".to_vec()),
            hook: Some(move || {
                fs::write(
                    &sw_clone,
                    "Filename\tType\tSize\tUsed\tPriority\n/dev/sdb1\tpartition\t1024\t0\t-2\n",
                )
                .unwrap();
            }),
        };
        let err = execute_with_env(&env, &opts, &mut input, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("swap is active"), "{err}");
        assert_eq!(fs::read(&target).unwrap()[0], 0);
        fs::write(&swaps_path, "Filename\tType\tSize\tUsed\tPriority\n").unwrap();

        // 3. Device serial changes (disk swapped) during confirmation.
        let serial_file = tmp.path.join("sys/devices/pci0/usb1/1-2/serial");
        let sf_clone = serial_file.clone();
        let mut input = HookedInput {
            cursor: Cursor::new(b"ORIG-SERIAL\n".to_vec()),
            hook: Some(move || {
                fs::write(&sf_clone, "OTHER-DISK\n").unwrap();
            }),
        };
        let err = execute_with_env(&env, &opts, &mut input, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("identity changed"), "{err}");
        assert_eq!(fs::read(&target).unwrap()[0], 0);
        fs::write(&serial_file, "ORIG-SERIAL\n").unwrap();

        // 4. Target node inode replaced during confirmation.
        let target_clone = target.clone();
        let replacement = tmp.path.join("replacement-sdb");
        let mut input = HookedInput {
            cursor: Cursor::new(b"ORIG-SERIAL\n".to_vec()),
            hook: Some(move || {
                let f = File::create(&replacement).unwrap();
                f.set_len(1024 * 1024).unwrap();
                drop(f);
                fs::rename(&replacement, &target_clone).unwrap();
            }),
        };
        let err = execute_with_env(&env, &opts, &mut input, &mut Vec::new()).unwrap_err();
        assert!(
            err.to_string().contains("changed after confirmation"),
            "{err}"
        );
        assert_eq!(fs::read(&target).unwrap()[0], 0);
    }

    #[test]
    fn flash_catches_symlink_mount_source_slaves_active_swap_and_holder_devnum() {
        let tmp = TempDir::new("safety-edges");
        let sys_block = build_fake_sysfs(
            &tmp.path,
            &FakeBlockSpec {
                name: "sdb",
                subsystem: "usb",
                model: "SanDisk Ultra",
                serial: "SER-SAFE",
                size_bytes: 16 * 1024 * 1024,
                dev: "8:16",
                ro: false,
                partitions: &[("sdb1", 2048, 8 * 1024 * 1024, "8:17")],
            },
        );
        let target = make_fake_dev_file(&tmp.path, "sdb", 1024 * 1024);
        let part1 = make_fake_dev_file(&tmp.path, "sdb1", 4096);
        let by_uuid_dir = tmp.path.join("dev/disk/by-uuid");
        fs::create_dir_all(&by_uuid_dir).unwrap();
        let uuid_link = by_uuid_dir.join("1111-2222");
        symlink(&part1, &uuid_link).unwrap();
        let image = make_image_file(&tmp.path, "ferrite.img", &[0x33; 4096]);

        // 1. Btrfs mount with anonymous dev 0:45 and `/dev/disk/by-uuid/...` symlink source.
        let mut env_btrfs = base_fake_env(&tmp.path, sys_block.clone());
        env_btrfs.mountinfo = TextSource::Inline(format!(
            "51 1 0:45 / /mnt/btrfs rw - btrfs {} rw\n",
            uuid_link.display()
        ));
        let err = execute_with_env(
            &env_btrfs,
            &FlashOptions {
                device: target.clone(),
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("mounted"), "{err}");

        // Protected location on that same btrfs symlink mount is also caught.
        let mut env_btrfs_root = env_btrfs;
        env_btrfs_root.protected = vec![ProtectedLocation {
            label: "build directory (/mnt/btrfs/work)".to_string(),
            path: PathBuf::from("/mnt/btrfs/work"),
            dev_num: None,
        }];
        let err = execute_with_env(
            &env_btrfs_root,
            &FlashOptions {
                device: target.clone(),
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("build directory"), "{err}");

        // 2. Active swap via symlinked partition in /proc/swaps.
        let mut env_swap = base_fake_env(&tmp.path, sys_block.clone());
        env_swap.swaps = TextSource::Inline(format!(
            "Filename\tType\tSize\tUsed\tPriority\n{}\tpartition\t2048\t0\t-2\n",
            uuid_link.display()
        ));
        let err = execute_with_env(
            &env_swap,
            &FlashOptions {
                device: target.clone(),
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("swap is active"), "{err}");

        // 3. Holder DevNum matches mounted dm-0 even when mountinfo source uses an alias.
        let dm_sys = sys_block.join("dm-0");
        fs::create_dir_all(&dm_sys).unwrap();
        fs::write(dm_sys.join("dev"), "253:0\n").unwrap();
        let part_holders = sys_block.join("sdb/sdb1/holders");
        fs::create_dir_all(&part_holders).unwrap();
        symlink(&dm_sys, part_holders.join("dm-0")).unwrap();

        let mut env_holder_mnt = base_fake_env(&tmp.path, sys_block.clone());
        env_holder_mnt.mountinfo = TextSource::Inline(
            "62 1 253:0 / /mnt/crypt rw - ext4 /dev/mapper/crypt-alias rw\n".to_string(),
        );
        let err = execute_with_env(
            &env_holder_mnt,
            &FlashOptions {
                device: target.clone(),
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("mounted"), "{err}");
        assert!(err.to_string().contains("/dev/dm-0"), "{err}");
        fs::remove_dir_all(&part_holders).unwrap();

        // 4. Non-empty /sys/block/<dev>/slaves is refused.
        let slaves_dir = sys_block.join("sdb/slaves");
        fs::create_dir_all(&slaves_dir).unwrap();
        fs::write(slaves_dir.join("sda"), "").unwrap();
        let env_slaves = base_fake_env(&tmp.path, sys_block);
        let err = execute_with_env(
            &env_slaves,
            &FlashOptions {
                device: target,
                image,
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("block slaves"), "{err}");
    }

    #[test]
    fn flash_refuses_serialless_usb_stick_under_root_hub_and_emmc_boot_or_rpmb() {
        let image_dir = TempDir::new("usb-mmc-edges");
        let image = make_image_file(&image_dir.path, "ferrite.img", &[0x44; 4096]);

        // 1. Serial-less USB stick under xHCI root hub `usb1` (which has serial `0000:00:14.0`).
        let tmp_usb = TempDir::new("usb-no-serial");
        let sys_usb = build_fake_sysfs(
            &tmp_usb.path,
            &FakeBlockSpec {
                name: "sdb",
                subsystem: "usb",
                model: "Generic Flash",
                serial: "",
                size_bytes: 16 * 1024 * 1024,
                dev: "8:16",
                ro: false,
                partitions: &[],
            },
        );
        let target_usb = make_fake_dev_file(&tmp_usb.path, "sdb", 1024 * 1024);
        let env_usb = base_fake_env(&tmp_usb.path, sys_usb.clone());
        let err = execute_with_env(
            &env_usb,
            &FlashOptions {
                device: target_usb.clone(),
                image: image.clone(),
                dry_run: true,
            },
            &mut Cursor::new(b""),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("no device serial number"),
            "serial-less USB stick must not inherit root hub serial: {err}"
        );

        // Even if the stick node lacks uevent/bDeviceClass, climbing stops at root hub `usb1`.
        let stick_node = tmp_usb.path.join("sys/devices/pci0/usb1/1-2");
        let _ = fs::remove_file(stick_node.join("bDeviceClass"));
        let _ = fs::remove_file(stick_node.join("uevent"));
        assert_eq!(read_device_serial(&sys_usb.join("sdb")), None);

        // External USB hub (`bDeviceClass == 09`) with its own serial must not leak to a serial-less child stick.
        let tmp_ext_hub = TempDir::new("usb-ext-hub");
        let ext_hub = tmp_ext_hub.path.join("sys/devices/pci0/usb2/2-1");
        let child_stick = ext_hub.join("2-1.3");
        let scsi_child = child_stick.join("2-1.3:1.0/host1/target1:0:0/1:0:0:0");
        fs::create_dir_all(&scsi_child).unwrap();
        fs::write(ext_hub.join("bDeviceClass"), "09\n").unwrap();
        fs::write(ext_hub.join("serial"), "EXT-HUB-999\n").unwrap();
        let blk_ext = tmp_ext_hub.path.join("sys/block/sdd");
        fs::create_dir_all(&blk_ext).unwrap();
        symlink(&scsi_child, blk_ext.join("device")).unwrap();
        assert_eq!(read_device_serial(&blk_ext), None);

        // 2. eMMC hardware boot and RPMB partitions are refused even on the mmc bus.
        for special in ["mmcblk0boot0", "mmcblk0boot1", "mmcblk0rpmb", "mmcblk1rpmb"] {
            let tmp_emmc = TempDir::new(special);
            let sys_emmc = build_fake_sysfs(
                &tmp_emmc.path,
                &FakeBlockSpec {
                    name: special,
                    subsystem: "mmc",
                    model: "EMMC32G",
                    serial: "0xdeadbeef",
                    size_bytes: 4 * 1024 * 1024,
                    dev: "179:32",
                    ro: false,
                    partitions: &[],
                },
            );
            let target_emmc = make_fake_dev_file(&tmp_emmc.path, special, 1024 * 1024);
            let env_emmc = base_fake_env(&tmp_emmc.path, sys_emmc);
            let err = execute_with_env(
                &env_emmc,
                &FlashOptions {
                    device: target_emmc,
                    image: image.clone(),
                    dry_run: true,
                },
                &mut Cursor::new(b""),
                &mut Vec::new(),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("non-removable block device"),
                "expected refusal for {special}, got: {err}"
            );
        }
    }
}
