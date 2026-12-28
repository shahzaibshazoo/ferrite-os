//! `mount`, `umount`, `lsblk` and `lsusb`.

use fe_ulib::abi::fs::FileType;
use fe_ulib::io::{Seek, SeekFrom};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, env, fs, path};
use fe_util::args::Command;
use fe_util::text::size::{human_size, human_size_short};

use crate::common::{self, Table};

/// One line of `/proc/mounts`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Mount {
    pub source: String,
    pub target: String,
    pub fs_type: String,
    pub options: String,
}

/// Spaces and the like are written as `\040` in the table.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let octal = bytes
            .get(at + 1..at + 4)
            .filter(|_| bytes[at] == b'\\')
            .and_then(|d| core::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match octal {
            Some(b) => {
                out.push(b);
                at += 4;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Read the text of `/proc/mounts`.
pub fn parse_mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split(' ');
            Some(Mount {
                source: unescape(words.next()?),
                target: unescape(words.next()?),
                fs_type: unescape(words.next()?),
                options: unescape(words.next()?),
            })
        })
        .collect()
}

/// What `mount` was asked to do with its options.
struct Request {
    fs_type: Option<String>,
    read_only: bool,
    bind: bool,
}

fn read_options(mut request: Request, options: &[String]) -> Result<Request, String> {
    for option in options.iter().flat_map(|o| o.split(',')) {
        match option {
            "ro" => request.read_only = true,
            "rw" => request.read_only = false,
            "bind" => request.bind = true,
            "defaults" | "" => {}
            other => {
                return Err(format!(
                    "unknown mount option '{}'",
                    common::sanitize(other)
                ));
            }
        }
    }
    if request.fs_type.as_deref() == Some("bind") {
        request.bind = true;
    }
    Ok(request)
}

fn absolute(p: &str) -> String {
    if path::is_absolute(p) {
        return p.to_string();
    }
    match env::current_dir() {
        Ok(dir) => path::join(&dir, p),
        Err(_) => p.to_string(),
    }
}

fn list_mounts(fs_type: Option<&str>) -> i32 {
    let text = match fs::read_to_string("/proc/mounts") {
        Ok(t) => t,
        Err(e) => return common::fail("mount", "/proc/mounts", e),
    };
    for m in parse_mounts(&text) {
        if fs_type.is_none_or(|t| t == m.fs_type) {
            println!(
                "{} on {} type {} ({})",
                common::sanitize(&m.source),
                common::sanitize(&m.target),
                common::sanitize(&m.fs_type),
                common::sanitize(&m.options)
            );
        }
    }
    0
}

pub fn mount(args: &[String]) -> i32 {
    let command = Command::new("mount")
        .about("Attach a file system to a directory. Without arguments, list what is mounted.")
        .option(
            't',
            "types",
            "TYPE",
            "ext2, fat or tmpfs. Found out when left out",
        )
        .flag('r', "read-only", "Nothing may be written")
        .flag('B', "bind", "Show a directory in a second place")
        .option('o', "options", "LIST", "ro, rw or bind")
        .usage("[OPTION]... [SOURCE TARGET]")
        .positional("SOURCE", "Device or directory, 'tmpfs' for memory", 0, 1)
        .positional("TARGET", "Empty directory", 0, 1);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let request = Request {
        fs_type: m.value("types").map(ToString::to_string),
        read_only: m.flag("read-only"),
        bind: m.flag("bind"),
    };
    let request = match read_options(request, m.values("options")) {
        Ok(r) => r,
        Err(message) => return common::usage("mount", message),
    };
    let (source, target) = match m.positionals() {
        [] => return list_mounts(request.fs_type.as_deref()),
        [source, target] => (source, target),
        _ => return common::usage("mount", "give a source and a directory"),
    };
    let flags = if request.read_only {
        fs::MOUNT_READ_ONLY
    } else {
        0
    };
    let target_path = absolute(target);
    let source_path = match source.as_str() {
        "none" | "tmpfs" => String::new(),
        s => absolute(s),
    };
    let result = if request.bind {
        fs::mount(&source_path, &target_path, "bind", flags)
    } else {
        match request.fs_type.as_deref() {
            Some(t) => fs::mount(&source_path, &target_path, t, flags),
            None if source_path.is_empty() => fs::mount("", &target_path, "tmpfs", flags),
            None => match fs::mount(&source_path, &target_path, "ext2", flags) {
                Err(Errno::EINVAL) => fs::mount(&source_path, &target_path, "fat", flags),
                other => other,
            },
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => common::fail("mount", &format!("{source} on {target}"), e),
    }
}

pub fn umount(args: &[String]) -> i32 {
    let command = Command::new("umount")
        .about("Detach file systems, after writing everything to them.")
        .positional("TARGET", "Directory or device", 1, usize::MAX);
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let mounts = parse_mounts(&fs::read_to_string("/proc/mounts").unwrap_or_default());
    let mut code = 0;
    for name in m.positionals() {
        let full = absolute(name);
        // A device stands for the directory it is mounted on.
        let target = mounts
            .iter()
            .rev()
            .find(|m| m.source == full)
            .map_or(full.clone(), |m| m.target.clone());
        if let Err(e) = fs::umount(&target) {
            code = common::fail("umount", name, e);
        }
    }
    code
}

/// A disk or partition.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Block {
    name: String,
    size: Option<u64>,
}

/// The table of Linux: `major minor blocks name`, sizes in KiB.
fn parse_partitions(text: &str) -> Vec<Block> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let _major: u32 = words.next()?.parse().ok()?;
            let _minor: u32 = words.next()?.parse().ok()?;
            let blocks: u64 = words.next()?.parse().ok()?;
            Some(Block {
                name: words.next()?.to_string(),
                size: blocks.checked_mul(1024),
            })
        })
        .collect()
}

/// The size of a device node. The kernel tells it for the open device only.
fn device_size(node: &str) -> Option<u64> {
    if let Ok(meta) = fs::metadata(node)
        && meta.len() > 0
    {
        return Some(meta.len());
    }
    let mut file = fs::File::open(node).ok()?;
    file.seek(SeekFrom::End(0)).ok()
}

/// The disks named in a device directory.
fn devices(dir: &str) -> fe_ulib::Result<Vec<Block>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.kind() == FileType::BlockDev {
            out.push(Block {
                size: device_size(&entry.path()),
                name: entry.file_name(),
            });
        }
    }
    Ok(out)
}

/// The disk that `name` is a partition of. A disk whose name ends in a digit
/// puts `p` before the partition number, as in `usb0p1`.
fn parent_disk<'a>(name: &str, all: &'a [Block]) -> Option<&'a str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    all.iter()
        .filter(|d| {
            let Some(rest) = name.strip_prefix(d.name.as_str()) else {
                return false;
            };
            if d.name.ends_with(|c: char| c.is_ascii_digit()) {
                rest.strip_prefix('p').is_some_and(digits)
            } else {
                digits(rest)
            }
        })
        .map(|d| d.name.as_str())
        .next()
}

/// Disks in natural order with their partitions below them.
fn block_table(mut blocks: Vec<Block>, mounts: &[Mount], bytes: bool) -> Vec<String> {
    blocks.sort_by(|a, b| fe_util::text::sort::natural_cmp(&a.name, &b.name));
    let size = |s: Option<u64>| match s {
        Some(n) if bytes => n.to_string(),
        Some(n) => human_size_short(n),
        None => "-".to_string(),
    };
    let mut table = Table::new(&[false, true, false, false, false]);
    table.row(["NAME", "SIZE", "TYPE", "FSTYPE", "MOUNTPOINT"]);
    let mut add = |block: &Block, prefix: &str, kind: &str| {
        let device = format!("/dev/{}", block.name);
        let mounted: Vec<&Mount> = mounts.iter().filter(|m| m.source == device).collect();
        table.row([
            format!("{prefix}{}", common::sanitize(&block.name)),
            size(block.size),
            kind.to_string(),
            mounted
                .first()
                .map_or_else(String::new, |m| common::sanitize(&m.fs_type)),
            mounted
                .iter()
                .map(|m| common::sanitize(&m.target))
                .collect::<Vec<_>>()
                .join(","),
        ]);
    };
    for disk in blocks
        .iter()
        .filter(|b| parent_disk(&b.name, &blocks).is_none())
    {
        add(disk, "", "disk");
        let parts: Vec<&Block> = blocks
            .iter()
            .filter(|b| parent_disk(&b.name, &blocks) == Some(disk.name.as_str()))
            .collect();
        for (i, part) in parts.iter().enumerate() {
            let prefix = if i + 1 == parts.len() { "`-" } else { "|-" };
            add(part, prefix, "part");
        }
    }
    table.lines()
}

pub fn lsblk(args: &[String]) -> i32 {
    let command = Command::new("lsblk")
        .about("List disks and their partitions.")
        .flag('b', "bytes", "Sizes in bytes");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    // The Linux of the laptop has a table, Ferrite has the nodes in /dev.
    let blocks = match fs::read_to_string("/proc/partitions") {
        Ok(text) => parse_partitions(&text),
        Err(_) => match devices("/dev") {
            Ok(list) => list,
            Err(e) => return common::fail("lsblk", "/dev", e),
        },
    };
    let mounts = parse_mounts(&fs::read_to_string("/proc/mounts").unwrap_or_default());
    for line in block_table(blocks, &mounts, m.flag("bytes")) {
        println!("{line}");
    }
    0
}

/// A USB device from `/proc/bus/usb/devices`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct UsbDevice {
    bus: u32,
    number: u32,
    vendor: String,
    product: String,
    maker: String,
    name: String,
    speed_mbps: String,
}

/// The value after `key=` in a line of the device list. There may be spaces
/// between the two.
fn usb_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(key)? + key.len();
    line[at..].split_whitespace().next()
}

fn parse_usb(text: &str) -> Vec<UsbDevice> {
    let mut out: Vec<UsbDevice> = Vec::new();
    for line in text.lines() {
        let Some((tag, rest)) = line.split_once(':') else {
            continue;
        };
        let rest = rest.trim();
        if tag == "T" {
            let number = |key| {
                usb_field(rest, key)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0)
            };
            out.push(UsbDevice {
                bus: number("Bus="),
                number: number("Dev#="),
                speed_mbps: usb_field(rest, "Spd=").map_or_else(String::new, common::sanitize),
                ..UsbDevice::default()
            });
            continue;
        }
        let Some(device) = out.last_mut() else {
            continue;
        };
        match tag {
            "P" => {
                let get = |key| usb_field(rest, key).map_or_else(String::new, common::sanitize);
                device.vendor = get("Vendor=");
                device.product = get("ProdID=");
            }
            "S" => {
                if let Some(v) = rest.strip_prefix("Manufacturer=") {
                    device.maker = common::sanitize(v.trim());
                } else if let Some(v) = rest.strip_prefix("Product=") {
                    device.name = common::sanitize(v.trim());
                }
            }
            _ => {}
        }
    }
    out
}

pub fn lsusb(args: &[String]) -> i32 {
    let command = Command::new("lsusb")
        .about("List the devices on the USB ports.")
        .flag('v', "verbose", "Also show the speed");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let text = match fs::read_to_string("/proc/bus/usb/devices") {
        Ok(t) => t,
        Err(Errno::ENOENT) => {
            eprintln!("lsusb: this system does not list its USB devices, see dmesg");
            return 1;
        }
        Err(e) => return common::fail("lsusb", "/proc/bus/usb/devices", e),
    };
    for d in parse_usb(&text) {
        let mut line = format!(
            "Bus {:03} Device {:03}: ID {}:{} {} {}",
            d.bus, d.number, d.vendor, d.product, d.maker, d.name
        );
        if m.flag("verbose") && !d.speed_mbps.is_empty() {
            line.push_str(&format!(" ({} Mbit/s)", d.speed_mbps));
        }
        println!("{}", line.trim_end());
    }
    0
}

/// Used and total space of a mounted file system, for `sysinfo`.
pub fn space(path: &str) -> Option<String> {
    let s = fs::statfs(path).ok()?;
    let used = s.total_bytes.saturating_sub(s.free_bytes);
    Some(format!(
        "{} used of {}",
        human_size(used),
        human_size(s.total_bytes)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(name: &str, size: u64) -> Block {
        Block {
            name: name.into(),
            size: Some(size),
        }
    }

    #[test]
    fn mount_table_escapes_are_undone() {
        let m = parse_mounts("/dev/usb0p1 /mnt/my\\040disk fat rw,nosuid 0 0\nbroken\n");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].target, "/mnt/my disk");
        assert_eq!(unescape("a\\0b\\999\\"), "a\\0b\\999\\");
    }

    #[test]
    fn mount_options() {
        let base = || Request {
            fs_type: None,
            read_only: false,
            bind: false,
        };
        let r = read_options(base(), &["ro,bind".to_string()]).unwrap();
        assert!(r.read_only && r.bind);
        assert!(read_options(base(), &["noexec".to_string()]).is_err());
    }

    #[test]
    fn partitions_are_listed_under_their_disk() {
        let blocks = vec![
            block("usb0p2", 5 << 20),
            block("sd0", 1 << 30),
            block("usb0", 1 << 20),
            block("usb0p1", 3 << 20),
            block("usb00", 1),
            block("sda", 2 << 30),
            block("sda1", 1 << 30),
        ];
        let mounts = parse_mounts("/dev/usb0p1 /boot fat ro 0 0\n");
        let lines = block_table(blocks, &mounts, false);
        let firsts: Vec<&str> = lines
            .iter()
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        assert_eq!(
            firsts,
            [
                "NAME", "sd0", "sda", "`-sda1", "usb0", "|-usb0p1", "`-usb0p2", "usb00"
            ]
        );
        let boot = lines.iter().find(|l| l.contains("usb0p1")).unwrap();
        assert!(boot.ends_with("part  fat     /boot"), "{boot}");
    }

    #[test]
    fn the_linux_table_is_read() {
        let text = "major minor  #blocks  name\n\n   8        0  976762584 sda\n";
        assert_eq!(parse_partitions(text), [block("sda", 976_762_584 * 1024)]);
    }

    #[test]
    fn usb_devices_are_read() {
        let text = "T:  Bus=01 Lev=00 Prnt=00 Port=00 Cnt=00 Dev#=  1 Spd=480 MxCh= 1\n\
                    P:  Vendor=1d6b ProdID=0002 Rev= 6.01\n\
                    S:  Manufacturer=Linux\n\
                    S:  Product=Hub\x1b[m\n\
                    garbage\n";
        let d = &parse_usb(text)[0];
        assert_eq!((d.bus, d.number), (1, 1));
        assert_eq!((d.vendor.as_str(), d.product.as_str()), ("1d6b", "0002"));
        assert_eq!(d.name, "Hub?[m");
        assert_eq!(d.speed_mbps, "480");
    }
}
