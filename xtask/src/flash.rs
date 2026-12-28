//! `cargo xtask flash`: safe removable USB/MMC image writer with read-back check.
//!
//! Owned by Track 15 after `iface-xtask`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use fe_util::args::Command;

use crate::config::XtaskError;
use crate::paths::WorkspacePaths;

/// Sector size reported in Linux sysfs `/sys/block/<dev>/size` files.
const SYSFS_SECTOR_BYTES: u64 = 512;

/// Maximum target disk size accepted by `xtask flash` (256 GiB).
pub const MAX_FLASH_DEVICE_BYTES: u64 = 256 * 1024 * 1024 * 1024;

/// Streaming buffer size used for flashing and read-back verification (1 MiB).
const IO_CHUNK_BYTES: usize = 1024 * 1024;

/// Progress report interval during writes and verification (32 MiB).
const PROGRESS_STEP_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum directory depth walked when inspecting sysfs ancestors or holders.
const MAX_SYSFS_WALK_DEPTH: usize = 16;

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
    if !device_str.starts_with("/dev/") || device_str.len() <= "/dev/".len() {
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

    fn parse(text: &str) -> Option<Self> {
        let (maj, min) = text.trim().split_once(':')?;
        Some(Self {
            major: maj.parse().ok()?,
            minor: min.parse().ok()?,
        })
    }
}

/// One parsed entry from `/proc/self/mountinfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MountEntry {
    dev: Option<DevNum>,
    mount_point: String,
    source: String,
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
    holder_names: Vec<String>,
    holder_devs: BTreeSet<DevNum>,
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
    mountinfo: String,
    protected: Vec<ProtectedLocation>,
    require_block_device: bool,
}

impl FlashEnvironment {
    fn live(paths: &WorkspacePaths, image: &Path) -> Result<Self, XtaskError> {
        let mountinfo = fs::read_to_string("/proc/self/mountinfo")
            .map_err(|err| XtaskError::io("reading /proc/self/mountinfo", err))?;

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
            mountinfo,
            protected,
            require_block_device: true,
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

    let resolved_device = resolve_device_path(&opts.device, env.require_block_device)?;
    let info = inspect_device(env, &resolved_device)?;
    print_device_summary(output, &info, &opts.image, image_size)?;
    validate_target(env, &info, image_size)?;

    if opts.dry_run {
        writeln!(output, "flash: dry-run passed, no blocks written")
            .map_err(|err| XtaskError::io("writing flash summary", err))?;
        return Ok(());
    }

    confirm_serial(input, output, &info)?;
    write_and_verify(&opts.image, &resolved_device, image_size, output)?;
    Ok(())
}

fn resolve_device_path(device: &Path, require_block_device: bool) -> Result<PathBuf, XtaskError> {
    let meta = fs::metadata(device).map_err(|err| {
        flash_err(format!(
            "cannot inspect target device {}: {err}",
            device.display()
        ))
    })?;
    if require_block_device && !meta.file_type().is_block_device() {
        return Err(flash_err(format!(
            "{} is not a block device",
            device.display()
        )));
    }
    fs::canonicalize(device).map_err(|err| {
        flash_err(format!(
            "cannot resolve target device {}: {err}",
            device.display()
        ))
    })
}

fn inspect_device(env: &FlashEnvironment, device_path: &Path) -> Result<DeviceInfo, XtaskError> {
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

    let transport = detect_transport(&sys_dir, &block_name)?;
    let size_sectors = read_trimmed_u64(&sys_dir.join("size")).ok_or_else(|| {
        flash_err(format!(
            "cannot read disk size from {}",
            sys_dir.join("size").display()
        ))
    })?;
    let size_bytes = size_sectors.saturating_mul(SYSFS_SECTOR_BYTES);
    let read_only = read_trimmed(&sys_dir.join("ro")).as_deref() == Some("1");
    let dev_num = read_trimmed(&sys_dir.join("dev")).and_then(|s| DevNum::parse(&s));

    let model = read_device_model(&sys_dir);
    let serial = read_device_serial(&sys_dir).unwrap_or_default();

    let mounts = parse_mountinfo(&env.mountinfo);
    let whole_mounts = find_mounts_for(&mounts, &block_name, dev_num);
    let partitions = discover_partitions(&sys_dir, &block_name, &mounts);
    let (holder_names, holder_devs) = collect_holders(&env.sys_block_root, &sys_dir, &partitions);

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
        holder_names,
        holder_devs,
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
        "flash: refusing {} (not a USB or MMC disk)",
        block_name
    )))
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
            if let Some(product) = read_trimmed(&dir.join("product")) {
                if let Some(mfg) = read_trimmed(&dir.join("manufacturer"))
                    && !mfg.is_empty()
                    && !product.starts_with(&mfg)
                {
                    return format!("{mfg} {product}");
                }
                return product;
            }
            cur = dir.parent();
        }
    }

    "unknown".to_string()
}

fn read_device_serial(sys_dir: &Path) -> Option<String> {
    let device_dir = sys_dir.join("device");
    if let Some(serial) = read_trimmed(&device_dir.join("serial"))
        && !serial.is_empty()
    {
        return Some(serial);
    }
    if let Ok(canon) = fs::canonicalize(&device_dir) {
        let mut cur: Option<&Path> = Some(canon.as_path());
        for _ in 0..MAX_SYSFS_WALK_DEPTH {
            let Some(dir) = cur else {
                break;
            };
            if let Some(serial) = read_trimmed(&dir.join("serial"))
                && !serial.is_empty()
            {
                return Some(serial);
            }
            if dir.file_name().and_then(|s| s.to_str()) == Some("sys") {
                break;
            }
            cur = dir.parent();
        }
    }
    None
}

fn discover_partitions(
    sys_dir: &Path,
    block_name: &str,
    mounts: &[MountEntry],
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
        let part_mounts = find_mounts_for(mounts, &name, dev_num);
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
) -> (Vec<String>, BTreeSet<DevNum>) {
    let mut queue = VecDeque::new();
    let mut seen = BTreeSet::new();
    let mut holder_names = Vec::new();
    let mut holder_devs = BTreeSet::new();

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
        if let Some(dev) = read_trimmed(&holder_dir.join("dev")).and_then(|s| DevNum::parse(&s)) {
            holder_devs.insert(dev);
        }
        enqueue_holders(&holder_dir.join("holders"), &mut seen, &mut queue);
        holder_names.push(holder);
    }

    holder_names.sort();
    (holder_names, holder_devs)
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
            "refusing {} ({}) because it exceeds the 256 GiB safety limit",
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
    for holder in &info.holder_names {
        device_names.insert(holder.clone());
    }
    device_devs.extend(info.holder_devs.iter().copied());

    let mounts = parse_mountinfo(&env.mountinfo);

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
            let matches_source = source_matches_any_device(&best_mount.source, &device_names);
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
    for holder in &info.holder_names {
        let holder_mounts = find_mounts_for(&mounts, holder, None);
        if !holder_mounts.is_empty() {
            active_mounts.insert(holder.clone(), holder_mounts);
        }
    }
    if !active_mounts.is_empty() {
        let mut details = Vec::new();
        for (name, mps) in active_mounts {
            details.push(format!("/dev/{name} on {}", mps.join(", ")));
        }
        return Err(flash_err(format!(
            "refusing {} because partitions are mounted ({}); unmount them first",
            info.device_path.display(),
            details.join("; ")
        )));
    }

    if !info.holder_names.is_empty() {
        return Err(flash_err(format!(
            "refusing {} because it is held by active block mappings ({})",
            info.device_path.display(),
            info.holder_names.join(", ")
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
            "flash: serial number did not match, aborted without writing",
        ));
    }
    Ok(())
}

fn write_and_verify<W: Write>(
    image_path: &Path,
    device_path: &Path,
    image_size: u64,
    output: &mut W,
) -> Result<(), XtaskError> {
    writeln!(
        output,
        "flash: writing {} to {}",
        format_size(image_size),
        device_path.display()
    )
    .map_err(|err| XtaskError::io("writing flash progress", err))?;

    let mut src = File::open(image_path)
        .map_err(|err| XtaskError::io(format!("opening {}", image_path.display()), err))?;
    let mut dst = OpenOptions::new()
        .read(true)
        .write(true)
        .open(device_path)
        .map_err(|err| XtaskError::io(format!("opening {}", device_path.display()), err))?;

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

fn find_mounts_for(
    mounts: &[MountEntry],
    block_name: &str,
    dev_num: Option<DevNum>,
) -> Vec<String> {
    let dev_path = format!("/dev/{block_name}");
    let mut matched = Vec::new();
    for entry in mounts {
        let dev_hit = dev_num.is_some() && entry.dev == dev_num;
        let path_hit = entry.source == dev_path;
        if (dev_hit || path_hit) && !matched.contains(&entry.mount_point) {
            matched.push(entry.mount_point.clone());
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

fn source_matches_any_device(source: &str, device_names: &BTreeSet<String>) -> bool {
    let Some(base) = source.strip_prefix("/dev/") else {
        return false;
    };
    device_names.contains(base)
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
                let usb_dev = sys_root.join("devices/pci0/usb1/1-2");
                let scsi_dev = usb_dev.join("1-2:1.0/host0/target0:0:0/0:0:0:0");
                fs::create_dir_all(&scsi_dev).unwrap();
                symlink(&bus_dir, usb_dev.join("subsystem")).unwrap();
                fs::write(usb_dev.join("serial"), format!("{}\n", spec.serial)).unwrap();
                fs::write(scsi_dev.join("model"), format!("{}\n", spec.model)).unwrap();
                scsi_dev
            }
            "mmc" => {
                let mmc_dev = sys_root.join("devices/platform/mmc_host/mmc0/mmc0:aaaa");
                fs::create_dir_all(&mmc_dev).unwrap();
                symlink(&bus_dir, mmc_dev.join("subsystem")).unwrap();
                fs::write(mmc_dev.join("name"), format!("{}\n", spec.model)).unwrap();
                fs::write(mmc_dev.join("serial"), format!("{}\n", spec.serial)).unwrap();
                mmc_dev
            }
            other => {
                let dev = sys_root.join(format!("devices/pci0/{other}0"));
                fs::create_dir_all(&dev).unwrap();
                symlink(&bus_dir, dev.join("subsystem")).unwrap();
                fs::write(dev.join("model"), format!("{}\n", spec.model)).unwrap();
                fs::write(dev.join("serial"), format!("{}\n", spec.serial)).unwrap();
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

        let env = FlashEnvironment {
            sys_block_root: sys_block,
            mountinfo: "22 1 8:1 / / rw - ext4 /dev/sda1 rw\n".to_string(),
            protected: vec![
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
            ],
            require_block_device: false,
        };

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

        // Wrong serial aborts without writing.
        let write_opts = FlashOptions {
            device: target.clone(),
            image: image.clone(),
            dry_run: false,
        };
        let mut out = Vec::new();
        let err = execute_with_env(&env, &write_opts, &mut Cursor::new(b"WRONG\n"), &mut out)
            .unwrap_err();
        assert!(err.to_string().contains("serial number did not match"));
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
        // 1. Non-USB/MMC disk (SATA/PCI).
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
        let env = FlashEnvironment {
            sys_block_root: sys_block,
            mountinfo: String::new(),
            protected: Vec::new(),
            require_block_device: false,
        };
        let opts = FlashOptions {
            device: target,
            image: image.clone(),
            dry_run: true,
        };
        let err =
            execute_with_env(&env, &opts, &mut Cursor::new(b""), &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("not a USB or MMC"), "{err}");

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
        let env_big = FlashEnvironment {
            sys_block_root: sys_big,
            mountinfo: String::new(),
            protected: Vec::new(),
            require_block_device: false,
        };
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
        assert!(err.to_string().contains("256 GiB"), "{err}");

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

        let env_root = FlashEnvironment {
            sys_block_root: sys_mmc.clone(),
            mountinfo: "22 1 179:2 / / rw - ext4 /dev/mmcblk0p2 rw\n".to_string(),
            protected: vec![ProtectedLocation {
                label: "root filesystem (/)".to_string(),
                path: PathBuf::from("/"),
                dev_num: Some(DevNum {
                    major: 179,
                    minor: 2,
                }),
            }],
            require_block_device: false,
        };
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

        let env_build = FlashEnvironment {
            sys_block_root: sys_mmc.clone(),
            mountinfo: "25 1 179:1 /mnt/work /mnt/work rw - ext4 /dev/mmcblk0p1 rw\n".to_string(),
            protected: vec![ProtectedLocation {
                label: "build directory (/mnt/work/target)".to_string(),
                path: PathBuf::from("/mnt/work/target"),
                dev_num: None,
            }],
            require_block_device: false,
        };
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

        let env_mounted = FlashEnvironment {
            sys_block_root: sys_mmc,
            mountinfo: "29 1 179:1 /media/sd /media/sd rw - vfat /dev/mmcblk0p1 rw\n".to_string(),
            protected: Vec::new(),
            require_block_device: false,
        };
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
        assert!(err.to_string().contains("mounted"), "{err}");
    }
}
