//! `cargo xtask build`: kernel, user binaries and romfs `system.img` builder.
//!
//! Owned by Track 15 after `iface-xtask`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use fe_util::args::Command;
use fe_vfs::romfs::{Content as RomContent, Entry as RomEntry, Romfs, build as build_romfs};

use crate::config::XtaskError;
use crate::paths::{
    ACCOUNTS_BIN_MODE, BIN_MODE, KERNEL_IMAGE_NAME, KERNEL_LOAD_ADDR, PLEX_FONT_FILES,
    ROMFS_BIN_DIR, ROMFS_DEFAULTS_DIR, ROMFS_DEFAULTS_ETC_DIR, ROMFS_DEFAULTS_HOME_DIR,
    ROMFS_DEFAULTS_SERVICES_DIR, ROMFS_DEFAULTS_VERSION_FILE, ROMFS_DOC_DIR, ROMFS_FONTS_PLEX_DIR,
    ROMFS_MOUNT_POINTS, ROMFS_USR_SHARE_DIR, SYSTEM_IMAGE_NAME, TARGET_KERNEL, TARGET_USER,
    WorkspacePaths,
};

/// ELF64 segment permission bit: executable.
pub const PF_X: u32 = 1;
/// ELF64 segment permission bit: writable.
pub const PF_W: u32 = 2;
/// ELF64 segment permission bit: readable.
pub const PF_R: u32 = 4;

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT: u8 = 1;
const ET_EXEC: u16 = 2;
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;
const ELF64_EHDR_SIZE: usize = 64;
const ELF64_PHDR_SIZE: usize = 56;
const MAX_FLAT_KERNEL_BYTES: u64 = 128 * 1024 * 1024;

/// Version stamp written to `/usr/share/defaults/version` inside `system.img`.
pub const DEFAULTS_VERSION: &str = "1\n";

/// Documented applet names for `/bin/accounts` when `--list` is not yet supported.
pub const FALLBACK_ACCOUNTS_APPLETS: &[&str] = &[
    "login",
    "passwd",
    "sudo",
    "su",
    "useradd",
    "userdel",
    "usermod",
    "groups",
    "id",
    "whoami",
    "checkpass",
];

/// Multi-call user binaries whose applet symlinks are installed in `/bin`.
const MULTICALL_BINARIES: &[&str] = &["coreutils", "sysutils", "accounts", "pinctl"];

/// Parsed options for `cargo xtask build`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildOptions {
    /// Build only `kernel8.img`.
    pub kernel_only: bool,
    /// Build only user programs and `system.img`.
    pub user_only: bool,
    /// Verify existing ELFs without invoking cargo build.
    pub check_only: bool,
    /// Directory where `kernel8.img` and `system.img` are written.
    pub output_dir: PathBuf,
}

/// One `PT_LOAD` program header parsed from an AArch64 ELF64 binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadSegment {
    /// Segment permission flags (`PF_R`, `PF_W`, `PF_X`).
    pub flags: u32,
    /// File offset in bytes.
    pub offset: u64,
    /// Virtual address.
    pub vaddr: u64,
    /// Physical load address (LMA).
    pub paddr: u64,
    /// Size in file bytes.
    pub filesz: u64,
    /// Size in memory bytes.
    pub memsz: u64,
    /// Required alignment in bytes.
    pub align: u64,
}

/// Validated AArch64 ELF64 executable metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elf64Image {
    /// Virtual entry point address (`e_entry`).
    pub entry: u64,
    /// All `PT_LOAD` segments in program header order.
    pub segments: Vec<LoadSegment>,
}

/// A disallowed AArch64 cryptographic extension instruction found in executable code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CryptoHit {
    /// Virtual address of the offending instruction word.
    pub vaddr: u64,
    /// Raw 32-bit little-endian instruction encoding.
    pub word: u32,
    /// Instruction family name.
    pub family: &'static str,
}

/// An implemented user package under `user/*` and the binaries it produces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPackage {
    /// Cargo package name.
    pub package: String,
    /// Binary names built by this package.
    pub binaries: Vec<String>,
}

/// Command line specification for `xtask build`.
pub fn command() -> Command {
    Command::new("xtask build")
        .about("Build kernel8.img, user binaries and system.img")
        .flag(None, "kernel-only", "Build only the kernel and kernel8.img")
        .flag(None, "user-only", "Build only user programs and system.img")
        .flag(
            None,
            "check-only",
            "Verify already-built ELFs without compiling",
        )
        .option(
            'o',
            "output-dir",
            "DIR",
            "Output directory for kernel8.img and system.img",
        )
}

/// Parses arguments for `xtask build`.
pub fn parse_args(paths: &WorkspacePaths, args: &[String]) -> Result<BuildOptions, XtaskError> {
    let cmd = command();
    let matches = cmd.parse(args)?;
    let kernel_only = matches.flag("kernel-only");
    let user_only = matches.flag("user-only");
    if kernel_only && user_only {
        return Err(cmd
            .error("--kernel-only and --user-only cannot be combined")
            .into());
    }
    let output_dir = matches
        .value("output-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.target_dir.clone());
    Ok(BuildOptions {
        kernel_only,
        user_only,
        check_only: matches.flag("check-only"),
        output_dir,
    })
}

/// Classifies a 32-bit AArch64 instruction word as a Cortex-A72-unsupported
/// cryptographic extension instruction, or `None` if allowed.
///
/// The BCM2711 Cortex-A72 implements ARMv8.0 AdvSIMD without `FEAT_AES`,
/// `FEAT_PMULL` (64-bit), `FEAT_SHA1`, `FEAT_SHA256`, or ARMv8.2+ `FEAT_SHA512`,
/// `FEAT_SHA3`, `FEAT_SM3` and `FEAT_SM4`. Note that 8-bit AdvSIMD `pmull`
/// (`size == 00`) is valid on Cortex-A72 and is not flagged.
pub fn classify_forbidden_crypto_insn(word: u32) -> Option<&'static str> {
    // AES: AESE, AESD, AESMC, AESIMC (0100_1110_0010_1000_01xx_10Rn_Rd)
    if (word & 0xFFFF_CC00) == 0x4E28_4800 {
        return Some("AES");
    }
    // 64-bit PMULL / PMULL2 (FEAT_PMULL): 0 Q 0 01110 11 1 Rm 1110 00 Rn Rd
    if (word & 0xBFE0_FC00) == 0x0EE0_E000 {
        return Some("PMULL");
    }
    // Two-register SHA1 / SHA256: SHA1H, SHA1SU1, SHA256SU0
    match word & 0xFFFF_FC00 {
        0x5E28_0800 | 0x5E28_1800 => return Some("SHA1"),
        0x5E28_2800 => return Some("SHA256"),
        _ => {}
    }
    // Three-register SHA1 / SHA256: SHA1C/P/M/SU0 (op 0..=3), SHA256H/H2/SU1 (op 4..=6)
    if (word & 0xFFE0_8C00) == 0x5E00_0000 {
        let op = (word >> 12) & 0x7;
        if op <= 3 {
            return Some("SHA1");
        }
        if op <= 6 {
            return Some("SHA256");
        }
    }
    // ARMv8.2 SHA512 / SHA3 / SM3 / SM4
    if (word & 0xFFE0_F000) == 0xCE60_8000 {
        return if ((word >> 10) & 3) == 3 {
            Some("SHA3")
        } else {
            Some("SHA512")
        };
    }
    if (word & 0xFFFF_FC00) == 0xCEC0_8000 {
        return Some("SHA512");
    }
    if (word & 0xFFFF_FC00) == 0xCEC0_8400 {
        return Some("SM4");
    }
    if (word & 0xFFE0_F000) == 0xCE60_C000 {
        match (word >> 10) & 3 {
            0 | 1 => return Some("SM3"),
            2 => return Some("SM4"),
            _ => {}
        }
    }
    // SHA3 four-register EOR3 / BCAX and XAR
    if (word & 0xFFE0_8000) == 0xCE00_0000
        || (word & 0xFFE0_8000) == 0xCE20_0000
        || (word & 0xFFE0_0000) == 0xCE80_0000
    {
        return Some("SHA3");
    }
    // SM3 four-register SM3SS1 and three-register SM3TT1A/1B/2A/2B
    if (word & 0xFFE0_8000) == 0xCE40_0000 || (word & 0xFFE0_C000) == 0xCE40_8000 {
        return Some("SM3");
    }
    None
}

/// Scans an executable byte slice starting at virtual address `base_vaddr` for
/// AArch64 cryptographic extension instructions.
pub fn scan_executable_for_crypto(base_vaddr: u64, bytes: &[u8]) -> Option<CryptoHit> {
    for (idx, &chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let word = u32::from_le_bytes(chunk);
        if let Some(family) = classify_forbidden_crypto_insn(word) {
            let vaddr = base_vaddr.saturating_add((idx as u64).saturating_mul(4));
            return Some(CryptoHit {
                vaddr,
                word,
                family,
            });
        }
    }
    None
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let slice = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let slice = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(data: &[u8], off: usize) -> Option<u64> {
    let slice = data.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// Parses and validates an AArch64 little-endian ELF64 static executable.
///
/// Enforces:
/// - ELF64 little-endian AArch64 `ET_EXEC` header
/// - Valid `PT_LOAD` bounds (`filesz <= memsz`, within file)
/// - Strict W^X (no `PT_LOAD` segment both writable and executable)
/// - 4-byte aligned entry point inside an executable `PT_LOAD` segment
/// - Zero AArch64 cryptographic extension instructions in executable segments
pub fn parse_and_validate_elf64(name: &str, data: &[u8]) -> Result<Elf64Image, XtaskError> {
    if data.len() < ELF64_EHDR_SIZE {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "file is shorter than an ELF64 header".to_string(),
        });
    }
    if &data[0..4] != ELF_MAGIC {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "missing ELF magic".to_string(),
        });
    }
    if data[4] != ELFCLASS64 {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "expected 64-bit ELF".to_string(),
        });
    }
    if data[5] != ELFDATA2LSB {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "expected little-endian ELF".to_string(),
        });
    }
    if data[6] != EV_CURRENT {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "unsupported ELF version".to_string(),
        });
    }

    let e_type = read_u16_le(data, 16).unwrap_or(0);
    let e_machine = read_u16_le(data, 18).unwrap_or(0);
    let e_version = read_u32_le(data, 20).unwrap_or(0);
    let e_entry = read_u64_le(data, 24).unwrap_or(0);
    let e_phoff = read_u64_le(data, 32).unwrap_or(0);
    let e_phentsize = read_u16_le(data, 54).unwrap_or(0) as usize;
    let e_phnum = read_u16_le(data, 56).unwrap_or(0) as usize;

    if e_type != ET_EXEC {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: format!("expected ET_EXEC ({ET_EXEC}), found type {e_type}"),
        });
    }
    if e_machine != EM_AARCH64 {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: format!("expected EM_AARCH64 ({EM_AARCH64}), found machine {e_machine}"),
        });
    }
    if e_version != u32::from(EV_CURRENT) {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: format!("unsupported ELF header version {e_version}"),
        });
    }
    if e_phnum == 0 || e_phentsize < ELF64_PHDR_SIZE {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "missing or invalid program header table".to_string(),
        });
    }
    let ph_start = usize::try_from(e_phoff).map_err(|_| XtaskError::Message {
        subject: name.to_string(),
        reason: "program header offset overflows usize".to_string(),
    })?;
    let ph_bytes = e_phentsize
        .checked_mul(e_phnum)
        .ok_or_else(|| XtaskError::Message {
            subject: name.to_string(),
            reason: "program header table size overflow".to_string(),
        })?;
    let ph_end = ph_start
        .checked_add(ph_bytes)
        .ok_or_else(|| XtaskError::Message {
            subject: name.to_string(),
            reason: "program header table end overflow".to_string(),
        })?;
    if ph_end > data.len() {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "program header table extends past end of file".to_string(),
        });
    }

    let mut segments = Vec::new();
    let mut entry_valid = false;

    for idx in 0..e_phnum {
        let off = ph_start + idx * e_phentsize;
        let p_type = read_u32_le(data, off).unwrap_or(0);
        if p_type != PT_LOAD {
            continue;
        }
        let seg = LoadSegment {
            flags: read_u32_le(data, off + 4).unwrap_or(0),
            offset: read_u64_le(data, off + 8).unwrap_or(0),
            vaddr: read_u64_le(data, off + 16).unwrap_or(0),
            paddr: read_u64_le(data, off + 24).unwrap_or(0),
            filesz: read_u64_le(data, off + 32).unwrap_or(0),
            memsz: read_u64_le(data, off + 40).unwrap_or(0),
            align: read_u64_le(data, off + 48).unwrap_or(0),
        };
        if seg.filesz > seg.memsz {
            return Err(XtaskError::Message {
                subject: name.to_string(),
                reason: format!("PT_LOAD segment {idx} has filesz > memsz"),
            });
        }
        let seg_end = seg
            .offset
            .checked_add(seg.filesz)
            .ok_or_else(|| XtaskError::Message {
                subject: name.to_string(),
                reason: format!("PT_LOAD segment {idx} file range overflow"),
            })?;
        if seg_end > data.len() as u64 {
            return Err(XtaskError::Message {
                subject: name.to_string(),
                reason: format!("PT_LOAD segment {idx} extends past end of file"),
            });
        }
        if seg.flags & PF_W != 0 && seg.flags & PF_X != 0 {
            return Err(XtaskError::Message {
                subject: name.to_string(),
                reason: format!("PT_LOAD segment {idx} is both writable and executable (W+X)"),
            });
        }

        if seg.flags & PF_X != 0 {
            let v_end = seg
                .vaddr
                .checked_add(seg.filesz)
                .ok_or_else(|| XtaskError::Message {
                    subject: name.to_string(),
                    reason: format!("PT_LOAD segment {idx} virtual address overflow"),
                })?;
            if e_entry >= seg.vaddr && e_entry < v_end {
                entry_valid = true;
            }
            let start = seg.offset as usize;
            let end = seg_end as usize;
            if let Some(hit) = scan_executable_for_crypto(seg.vaddr, &data[start..end]) {
                return Err(XtaskError::Message {
                    subject: name.to_string(),
                    reason: format!(
                        "disallowed Cortex-A72 crypto instruction ({}) 0x{:08x} at vaddr 0x{:x}",
                        hit.family, hit.word, hit.vaddr
                    ),
                });
            }
        }

        segments.push(seg);
    }

    if segments.is_empty() {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "no PT_LOAD segments found".to_string(),
        });
    }
    if e_entry == 0 || !e_entry.is_multiple_of(4) || !entry_valid {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: format!(
                "invalid entry point 0x{e_entry:x} outside executable PT_LOAD segments"
            ),
        });
    }

    Ok(Elf64Image {
        entry: e_entry,
        segments,
    })
}

/// Converts a validated ELF64 binary into a flat loadable image using segment
/// physical load addresses (`p_paddr`).
pub fn elf64_to_flat_binary(
    name: &str,
    data: &[u8],
    expected_base: Option<u64>,
) -> Result<Vec<u8>, XtaskError> {
    let image = parse_and_validate_elf64(name, data)?;
    let loaded: Vec<&LoadSegment> = image.segments.iter().filter(|s| s.filesz > 0).collect();
    if loaded.is_empty() {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: "no non-empty PT_LOAD segments to convert".to_string(),
        });
    }

    let min_paddr = loaded.iter().map(|s| s.paddr).min().unwrap_or(0);
    if let Some(expected) = expected_base
        && min_paddr != expected
    {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: format!(
                "expected base physical load address 0x{expected:x}, found 0x{min_paddr:x}"
            ),
        });
    }

    let mut max_end: u64 = min_paddr;
    for seg in &loaded {
        let end = seg
            .paddr
            .checked_add(seg.filesz)
            .ok_or_else(|| XtaskError::Message {
                subject: name.to_string(),
                reason: "segment physical address overflow".to_string(),
            })?;
        if end > max_end {
            max_end = end;
        }
    }
    let flat_len = max_end
        .checked_sub(min_paddr)
        .ok_or_else(|| XtaskError::Message {
            subject: name.to_string(),
            reason: "invalid flat image span".to_string(),
        })?;
    if flat_len == 0 || flat_len > MAX_FLAT_KERNEL_BYTES {
        return Err(XtaskError::Message {
            subject: name.to_string(),
            reason: format!("flat image size {flat_len} bytes exceeds limit"),
        });
    }

    let mut flat = vec![0u8; flat_len as usize];
    for seg in &loaded {
        let dst_start = (seg.paddr - min_paddr) as usize;
        let dst_end = dst_start + seg.filesz as usize;
        let src_start = seg.offset as usize;
        let src_end = src_start + seg.filesz as usize;
        flat[dst_start..dst_end].copy_from_slice(&data[src_start..src_end]);
    }
    Ok(flat)
}

/// Strips non-allocated section headers and trailing debug/symbol data from a
/// static ELF64 executable in pure Rust as a fallback when `llvm-strip` is absent.
pub fn strip_elf64_fallback(name: &str, data: &[u8]) -> Result<Vec<u8>, XtaskError> {
    let image = parse_and_validate_elf64(name, data)?;
    let e_phoff = read_u64_le(data, 32).unwrap_or(0);
    let e_phentsize = u64::from(read_u16_le(data, 54).unwrap_or(0));
    let e_phnum = u64::from(read_u16_le(data, 56).unwrap_or(0));
    let mut keep_end = (ELF64_EHDR_SIZE as u64).max(e_phoff.saturating_add(e_phentsize * e_phnum));
    for seg in &image.segments {
        let seg_end = seg.offset.saturating_add(seg.filesz);
        if seg_end > keep_end {
            keep_end = seg_end;
        }
    }
    let keep_end = usize::try_from(keep_end)
        .unwrap_or(data.len())
        .min(data.len());
    let mut stripped = data[..keep_end].to_vec();
    // Clear e_shoff (bytes 40..48), e_shentsize (58..60), e_shnum (60..62), e_shstrndx (62..64).
    stripped[40..48].fill(0);
    stripped[58..64].fill(0);
    Ok(stripped)
}

fn find_llvm_tool(tool: &str) -> Option<PathBuf> {
    if let Ok(dir) = env::var("FERRITE_LLVM") {
        let candidate = PathBuf::from(dir).join(tool);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Ok(out) = ProcessCommand::new("rustc")
        .args(["--print", "target-libdir"])
        .output()
        && out.status.success()
    {
        let libdir = String::from_utf8_lossy(&out.stdout);
        if let Some(parent) = Path::new(libdir.trim()).parent() {
            let candidate = parent.join("bin").join(tool);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(tool);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Strips a user ELF binary using `llvm-strip` when available, falling back to
/// pure-Rust section stripping.
pub fn strip_user_elf(name: &str, src: &Path, tmp_dir: &Path) -> Result<Vec<u8>, XtaskError> {
    if let Some(strip_bin) = find_llvm_tool("llvm-strip") {
        fs::create_dir_all(tmp_dir)
            .map_err(|e| XtaskError::io(tmp_dir.display().to_string(), e))?;
        let dst = tmp_dir.join(format!("{name}.stripped"));
        let output = ProcessCommand::new(&strip_bin)
            .arg("--strip-all")
            .arg("-o")
            .arg(&dst)
            .arg(src)
            .output()
            .map_err(|e| XtaskError::io(strip_bin.display().to_string(), e))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(XtaskError::Process {
                program: strip_bin.display().to_string(),
                reason: format!("strip failed for {name}: {}", stderr.trim()),
            });
        }
        let bytes = fs::read(&dst).map_err(|e| XtaskError::io(dst.display().to_string(), e))?;
        let _ = fs::remove_file(&dst);
        return Ok(bytes);
    }

    let raw = fs::read(src).map_err(|e| XtaskError::io(src.display().to_string(), e))?;
    strip_elf64_fallback(name, &raw)
}

/// Detects whether a `user/*` crate is still an unimplemented placeholder stub.
fn is_placeholder_crate(crate_dir: &Path) -> bool {
    let src_dir = crate_dir.join("src");
    let main_rs = src_dir.join("main.rs");
    let Ok(text) = fs::read_to_string(&main_rs) else {
        return true;
    };
    if text.contains("fe_ulib::entry!") {
        return false;
    }
    let has_other_rs = fs::read_dir(&src_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let p = e.path();
            p != main_rs && (p.is_dir() || p.extension().is_some_and(|ext| ext == "rs"))
        });
    if has_other_rs {
        return false;
    }
    text.contains("fn main() {}") && text.contains("loop {}")
}

#[derive(Default)]
struct ManifestBin {
    name: Option<String>,
    path: Option<String>,
}

fn normalize_manifest_path(raw: &str) -> String {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s
}

/// Parses package name and explicit `[[bin]]` targets from a crate's `Cargo.toml`.
fn parse_manifest_binaries(crate_dir: &Path) -> Result<Option<UserPackage>, XtaskError> {
    let manifest_path = crate_dir.join("Cargo.toml");
    let text = fs::read_to_string(&manifest_path)
        .map_err(|e| XtaskError::io(manifest_path.display().to_string(), e))?;

    let mut section = String::new();
    let mut package_name: Option<String> = None;
    let mut autobins = true;
    let mut explicit_bins: Vec<ManifestBin> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("[[") && line.ends_with("]]") {
            section = line[2..line.len() - 2].trim().to_string();
            if section == "bin" {
                explicit_bins.push(ManifestBin::default());
            }
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').to_string();
        if section == "package" {
            if key == "name" && package_name.is_none() && !val.is_empty() {
                package_name = Some(val);
            } else if key == "autobins" && val == "false" {
                autobins = false;
            }
        } else if section == "bin"
            && let Some(cur) = explicit_bins.last_mut()
            && !val.is_empty()
        {
            if key == "name" {
                cur.name = Some(val);
            } else if key == "path" {
                cur.path = Some(normalize_manifest_path(&val));
            }
        }
    }

    let Some(package) = package_name else {
        return Ok(None);
    };

    let named_explicit: Vec<&ManifestBin> = explicit_bins
        .iter()
        .filter(|b| b.name.as_deref().is_some_and(|n| !n.is_empty()))
        .collect();
    let claimed_paths: BTreeSet<String> = named_explicit
        .iter()
        .filter_map(|b| b.path.clone())
        .collect();
    let main_rs_overridden = named_explicit.iter().any(|b| {
        if let Some(p) = &b.path {
            p == "src/main.rs"
        } else if let Some(name) = &b.name {
            let bin_rs = crate_dir.join("src/bin").join(format!("{name}.rs"));
            let bin_dir_main = crate_dir.join("src/bin").join(name).join("main.rs");
            !bin_rs.is_file() && !bin_dir_main.is_file()
        } else {
            false
        }
    });

    let mut binaries = BTreeSet::new();
    if autobins
        && crate_dir.join("src").join("main.rs").is_file()
        && (named_explicit.is_empty() || !main_rs_overridden)
    {
        binaries.insert(package.clone());
    }
    for bin in &named_explicit {
        if let Some(name) = &bin.name {
            binaries.insert(name.clone());
        }
    }
    let bin_dir = crate_dir.join("src").join("bin");
    if autobins && bin_dir.is_dir() {
        for entry in
            fs::read_dir(&bin_dir).map_err(|e| XtaskError::io(bin_dir.display().to_string(), e))?
        {
            let entry = entry.map_err(|e| XtaskError::io(bin_dir.display().to_string(), e))?;
            let path = entry.path();
            if path.is_file()
                && path.extension().is_some_and(|e| e == "rs")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                let rel = format!("src/bin/{stem}.rs");
                if !claimed_paths.contains(&rel) {
                    binaries.insert(stem.to_string());
                }
            } else if path.is_dir()
                && path.join("main.rs").is_file()
                && let Some(name) = path.file_name().and_then(|s| s.to_str())
            {
                let rel = format!("src/bin/{name}/main.rs");
                if !claimed_paths.contains(&rel) {
                    binaries.insert(name.to_string());
                }
            }
        }
    }

    if binaries.is_empty() {
        return Ok(None);
    }
    Ok(Some(UserPackage {
        package,
        binaries: binaries.into_iter().collect(),
    }))
}

/// Discovers all implemented user packages under `user/*`, excluding `ktest`
/// and unfinished placeholder crates.
pub fn discover_user_packages(repo_root: &Path) -> Result<Vec<UserPackage>, XtaskError> {
    let user_dir = repo_root.join("user");
    if !user_dir.is_dir() {
        return Err(XtaskError::Message {
            subject: user_dir.display().to_string(),
            reason: "user directory not found".to_string(),
        });
    }
    let mut dirs = Vec::new();
    for entry in
        fs::read_dir(&user_dir).map_err(|e| XtaskError::io(user_dir.display().to_string(), e))?
    {
        let entry = entry.map_err(|e| XtaskError::io(user_dir.display().to_string(), e))?;
        let path = entry.path();
        if path.is_dir() && path.join("Cargo.toml").is_file() {
            dirs.push(path);
        }
    }
    dirs.sort();

    let mut packages = Vec::new();
    for dir in dirs {
        let Some(dir_name) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if dir_name == "ktest" || is_placeholder_crate(&dir) {
            continue;
        }
        if let Some(pkg) = parse_manifest_binaries(&dir)? {
            packages.push(pkg);
        }
    }
    Ok(packages)
}

fn run_cargo(paths: &WorkspacePaths, args: &[String], label: &str) -> Result<(), XtaskError> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    println!("build: {label}");
    let status = ProcessCommand::new(&cargo)
        .current_dir(&paths.repo_root)
        .env("CARGO_TARGET_DIR", &paths.target_dir)
        .args(args)
        .status()
        .map_err(|e| XtaskError::io("cargo", e))?;
    if !status.success() {
        return Err(XtaskError::Process {
            program: "cargo".to_string(),
            reason: format!("{label} exited with {status}"),
        });
    }
    Ok(())
}

/// Builds the host `accounts` binary when not yet compiled and returns its path.
///
/// Used both by `xtask build` (for `--list` probing) and `xtask image` (to hash
/// passwords with `fe-users` Argon2id without duplicating cryptography).
pub fn ensure_host_accounts_binary(paths: &WorkspacePaths) -> Result<PathBuf, XtaskError> {
    let bin = paths.target_dir.join("debug").join("accounts");
    if !bin.is_file() {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let output = ProcessCommand::new(&cargo)
            .current_dir(&paths.repo_root)
            .args(["build", "--package", "accounts"])
            .env("CARGO_TARGET_DIR", &paths.target_dir)
            .output()
            .map_err(|e| XtaskError::io("cargo build --package accounts", e))?;
        if !output.status.success() {
            return Err(XtaskError::Process {
                program: "cargo".to_string(),
                reason: format!(
                    "compiling host accounts helper exited with {}",
                    output.status
                ),
            });
        }
    }
    if !bin.is_file() {
        return Err(XtaskError::Message {
            subject: bin.display().to_string(),
            reason: "host accounts binary was not produced".to_string(),
        });
    }
    Ok(bin)
}

fn collect_applets(
    paths: &WorkspacePaths,
    packages: &[UserPackage],
    check_only: bool,
) -> Result<Vec<(String, Vec<String>)>, XtaskError> {
    let present: Vec<&str> = MULTICALL_BINARIES
        .iter()
        .copied()
        .filter(|name| packages.iter().any(|p| p.package == *name))
        .collect();
    if present.is_empty() {
        return Ok(Vec::new());
    }

    let missing_host: Vec<&str> = present
        .iter()
        .copied()
        .filter(|name| !paths.target_dir.join("debug").join(name).is_file())
        .collect();
    if !missing_host.is_empty() && !check_only {
        let mut args = vec!["build".to_string()];
        for name in &present {
            args.push("--package".to_string());
            args.push((*name).to_string());
        }
        run_cargo(
            paths,
            &args,
            &format!("compiling host applet listers ({})", present.join(", ")),
        )?;
    }

    let mut result = Vec::new();
    for name in present {
        let host_bin = paths.target_dir.join("debug").join(name);
        if host_bin.is_file() {
            let output = ProcessCommand::new(&host_bin)
                .arg("--list")
                .output()
                .map_err(|e| XtaskError::io(host_bin.display().to_string(), e))?;
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let names: Vec<String> = stdout
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
                if !names.is_empty() {
                    result.push((name.to_string(), names));
                    continue;
                }
            }
            if name == "accounts" {
                println!(
                    "build: accounts --list unavailable, using documented {} applet names",
                    FALLBACK_ACCOUNTS_APPLETS.len()
                );
                result.push((
                    name.to_string(),
                    FALLBACK_ACCOUNTS_APPLETS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                ));
                continue;
            }
            return Err(XtaskError::Process {
                program: name.to_string(),
                reason: format!("'{name} --list' failed with {}", output.status),
            });
        } else if name == "accounts" {
            result.push((
                name.to_string(),
                FALLBACK_ACCOUNTS_APPLETS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            ));
        } else {
            return Err(XtaskError::Message {
                subject: host_bin.display().to_string(),
                reason: format!("host binary for '{name} --list' not found"),
            });
        }
    }
    Ok(result)
}

fn collect_dir_entries(
    src_root: &Path,
    romfs_prefix: &str,
    skip_subdir: Option<&str>,
    out: &mut BTreeMap<String, RomEntry>,
) -> Result<(), XtaskError> {
    if !src_root.is_dir() {
        return Ok(());
    }
    let mut stack = vec![(src_root.to_path_buf(), romfs_prefix.to_string())];
    while let Some((dir, prefix)) = stack.pop() {
        out.entry(prefix.clone())
            .or_insert_with(|| RomEntry::dir(&prefix).mode(0o755));
        let mut children: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|e| XtaskError::io(dir.display().to_string(), e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| XtaskError::io(dir.display().to_string(), e))?
            .into_iter()
            .map(|e| e.path())
            .collect();
        children.sort();
        for child in children {
            let Some(file_name) = child.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if dir == src_root && skip_subdir == Some(file_name) {
                continue;
            }
            let target = format!("{prefix}/{file_name}");
            let meta = fs::symlink_metadata(&child)
                .map_err(|e| XtaskError::io(child.display().to_string(), e))?;
            if meta.is_dir() {
                stack.push((child, target));
            } else if meta.is_file() {
                let bytes =
                    fs::read(&child).map_err(|e| XtaskError::io(child.display().to_string(), e))?;
                out.insert(target.clone(), RomEntry::file(&target, bytes).mode(0o644));
            } else if meta.file_type().is_symlink() {
                let link_target = fs::read_link(&child)
                    .map_err(|e| XtaskError::io(child.display().to_string(), e))?;
                let link_str = link_target.to_str().ok_or_else(|| XtaskError::Message {
                    subject: child.display().to_string(),
                    reason: "symlink target is not valid UTF-8".to_string(),
                })?;
                out.insert(target.clone(), RomEntry::symlink(&target, link_str));
            }
        }
    }
    Ok(())
}

/// Assembles all romfs entries for `system.img` following `DESIGN.md` section 3
/// and `docs/modules/xtask.md`.
pub fn build_romfs_entries(
    paths: &WorkspacePaths,
    binaries: &[(String, Vec<u8>)],
    applets: &[(String, Vec<String>)],
) -> Result<Vec<RomEntry>, XtaskError> {
    let mut entries: BTreeMap<String, RomEntry> = BTreeMap::new();

    // Empty top-level mount points required by init and the kernel.
    for mp in ROMFS_MOUNT_POINTS {
        entries.insert((*mp).to_string(), RomEntry::dir(mp).mode(0o755));
    }

    // /bin binaries.
    entries.insert(
        ROMFS_BIN_DIR.to_string(),
        RomEntry::dir(ROMFS_BIN_DIR).mode(0o755),
    );
    for (name, bytes) in binaries {
        let rom_path = format!("{ROMFS_BIN_DIR}/{name}");
        let mode = if name == "accounts" {
            u32::from(ACCOUNTS_BIN_MODE)
        } else {
            u32::from(BIN_MODE)
        };
        entries.insert(
            rom_path.clone(),
            RomEntry::file(&rom_path, bytes.clone())
                .owner(0, 0)
                .mode(mode),
        );
    }

    // /bin applet symlinks.
    let mut claimed: BTreeMap<String, String> = BTreeMap::new();
    for (multicall, names) in applets {
        for applet in names {
            if applet == multicall {
                continue;
            }
            let rom_path = format!("{ROMFS_BIN_DIR}/{applet}");
            if entries.contains_key(&rom_path) {
                if let Some(prev) = claimed.get(applet) {
                    return Err(XtaskError::Message {
                        subject: rom_path,
                        reason: format!("applet collision between '{prev}' and '{multicall}'"),
                    });
                }
                continue;
            }
            claimed.insert(applet.clone(), multicall.clone());
            entries.insert(rom_path.clone(), RomEntry::symlink(&rom_path, multicall));
        }
    }

    // /usr/share/fonts/plex.
    let fonts_dir = paths.fonts_plex_dir();
    if !fonts_dir.is_dir() {
        return Err(XtaskError::Message {
            subject: fonts_dir.display().to_string(),
            reason: "IBM Plex font directory not found".to_string(),
        });
    }
    entries.insert(
        ROMFS_FONTS_PLEX_DIR.to_string(),
        RomEntry::dir(ROMFS_FONTS_PLEX_DIR).mode(0o755),
    );
    for file in PLEX_FONT_FILES {
        let src = fonts_dir.join(file);
        let bytes = fs::read(&src).map_err(|e| XtaskError::io(src.display().to_string(), e))?;
        let rom_path = format!("{ROMFS_FONTS_PLEX_DIR}/{file}");
        entries.insert(
            rom_path.clone(),
            RomEntry::file(&rom_path, bytes).mode(0o644),
        );
    }

    // /usr/share/defaults/etc, services, home and version stamp.
    entries.insert(
        ROMFS_DEFAULTS_DIR.to_string(),
        RomEntry::dir(ROMFS_DEFAULTS_DIR).mode(0o755),
    );
    let defaults_etc = paths.assets_defaults_etc_dir();
    if !defaults_etc.is_dir() {
        return Err(XtaskError::Message {
            subject: defaults_etc.display().to_string(),
            reason: "assets/defaults/etc directory not found".to_string(),
        });
    }
    collect_dir_entries(&defaults_etc, ROMFS_DEFAULTS_ETC_DIR, None, &mut entries)?;

    entries
        .entry(ROMFS_DEFAULTS_SERVICES_DIR.to_string())
        .or_insert_with(|| RomEntry::dir(ROMFS_DEFAULTS_SERVICES_DIR).mode(0o755));
    let init_services = paths.init_services_dir();
    if init_services.is_dir() {
        collect_dir_entries(
            &init_services,
            ROMFS_DEFAULTS_SERVICES_DIR,
            None,
            &mut entries,
        )?;
    }

    let defaults_home = paths.assets_defaults_home_dir();
    if !defaults_home.is_dir() {
        return Err(XtaskError::Message {
            subject: defaults_home.display().to_string(),
            reason: "assets/defaults/home directory not found".to_string(),
        });
    }
    collect_dir_entries(&defaults_home, ROMFS_DEFAULTS_HOME_DIR, None, &mut entries)?;

    entries.insert(
        ROMFS_DEFAULTS_VERSION_FILE.to_string(),
        RomEntry::file(ROMFS_DEFAULTS_VERSION_FILE, DEFAULTS_VERSION.as_bytes()).mode(0o644),
    );

    // Every user/*/share directory (excluding user/init/share/services already routed above).
    let user_dir = paths.repo_root.join("user");
    if user_dir.is_dir() {
        let mut progs: Vec<PathBuf> = fs::read_dir(&user_dir)
            .map_err(|e| XtaskError::io(user_dir.display().to_string(), e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| XtaskError::io(user_dir.display().to_string(), e))?
            .into_iter()
            .map(|e| e.path())
            .collect();
        progs.sort();
        for prog_dir in progs {
            let Some(prog) = prog_dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if prog == "ktest" {
                continue;
            }
            let share_dir = prog_dir.join("share");
            if share_dir.is_dir() {
                let skip = if prog == "init" {
                    Some("services")
                } else {
                    None
                };
                collect_dir_entries(&share_dir, ROMFS_USR_SHARE_DIR, skip, &mut entries)?;
            }
        }
    }

    // /usr/share/doc from README.md, DESIGN.md and docs/.
    entries.insert(
        ROMFS_DOC_DIR.to_string(),
        RomEntry::dir(ROMFS_DOC_DIR).mode(0o755),
    );
    for top_doc in ["README.md", "DESIGN.md"] {
        let src = paths.repo_root.join(top_doc);
        if src.is_file() {
            let bytes = fs::read(&src).map_err(|e| XtaskError::io(src.display().to_string(), e))?;
            let rom_path = format!("{ROMFS_DOC_DIR}/{top_doc}");
            entries.insert(
                rom_path.clone(),
                RomEntry::file(&rom_path, bytes).mode(0o644),
            );
        }
    }
    let docs_dir = paths.repo_root.join("docs");
    if docs_dir.is_dir() {
        collect_dir_entries(&docs_dir, ROMFS_DOC_DIR, None, &mut entries)?;
    }

    Ok(entries.into_values().collect())
}

fn build_kernel(paths: &WorkspacePaths, opts: &BuildOptions) -> Result<(), XtaskError> {
    if !opts.check_only {
        let args = vec![
            "build".to_string(),
            "--release".to_string(),
            "--package".to_string(),
            "kernel".to_string(),
            "--target".to_string(),
            TARGET_KERNEL.to_string(),
        ];
        run_cargo(
            paths,
            &args,
            "compiling kernel (aarch64-unknown-none-softfloat)",
        )?;
    }

    let elf_path = paths.kernel_elf();
    let elf_bytes =
        fs::read(&elf_path).map_err(|e| XtaskError::io(elf_path.display().to_string(), e))?;
    let flat = elf64_to_flat_binary("kernel", &elf_bytes, Some(KERNEL_LOAD_ADDR))?;
    if !opts.check_only {
        fs::create_dir_all(&opts.output_dir)
            .map_err(|e| XtaskError::io(opts.output_dir.display().to_string(), e))?;
        let out_path = opts.output_dir.join(KERNEL_IMAGE_NAME);
        fs::write(&out_path, &flat)
            .map_err(|e| XtaskError::io(out_path.display().to_string(), e))?;
        println!("build: wrote {} ({} bytes)", out_path.display(), flat.len());
    } else {
        println!("build: verified kernel ELF ({} flat bytes)", flat.len());
    }
    Ok(())
}

fn count_romfs_symlinks(entries: &[RomEntry]) -> usize {
    entries
        .iter()
        .filter(|entry| matches!(entry.content, RomContent::Symlink(_)))
        .count()
}

fn build_user_and_system(paths: &WorkspacePaths, opts: &BuildOptions) -> Result<(), XtaskError> {
    let packages = discover_user_packages(&paths.repo_root)?;
    if packages.is_empty() {
        return Err(XtaskError::Message {
            subject: "user".to_string(),
            reason: "no implemented user programs found".to_string(),
        });
    }

    if !opts.check_only {
        let mut args = vec![
            "build".to_string(),
            "--release".to_string(),
            "--target".to_string(),
            TARGET_USER.to_string(),
        ];
        let mut names = Vec::with_capacity(packages.len());
        for pkg in &packages {
            args.push("--package".to_string());
            args.push(pkg.package.clone());
            names.push(pkg.package.as_str());
        }
        run_cargo(
            paths,
            &args,
            &format!("compiling user programs ({})", names.join(", ")),
        )?;
    }

    let release_dir = paths.user_release_dir();
    let tmp_dir = paths.tmp_dir();
    let mut stripped_bins = Vec::new();
    for pkg in &packages {
        for bin in &pkg.binaries {
            let elf_path = release_dir.join(bin);
            let raw = fs::read(&elf_path)
                .map_err(|e| XtaskError::io(elf_path.display().to_string(), e))?;
            parse_and_validate_elf64(bin, &raw)?;
            let stripped = strip_user_elf(bin, &elf_path, &tmp_dir)?;
            parse_and_validate_elf64(bin, &stripped)?;
            println!(
                "build: verified /bin/{bin} ({} bytes stripped)",
                stripped.len()
            );
            stripped_bins.push((bin.clone(), stripped));
        }
    }

    if opts.check_only {
        println!("build: verified {} user binaries", stripped_bins.len());
        return Ok(());
    }

    let applets = collect_applets(paths, &packages, opts.check_only)?;
    let entries = build_romfs_entries(paths, &stripped_bins, &applets)?;
    let romfs_bytes = build_romfs(&entries).map_err(|e| XtaskError::Message {
        subject: SYSTEM_IMAGE_NAME.to_string(),
        reason: e.to_string(),
    })?;
    // Verify the generated romfs header and CRC-32 before writing it out.
    Romfs::new(romfs_bytes.clone()).map_err(|e| XtaskError::Message {
        subject: SYSTEM_IMAGE_NAME.to_string(),
        reason: format!("romfs verification failed: {e}"),
    })?;

    fs::create_dir_all(&opts.output_dir)
        .map_err(|e| XtaskError::io(opts.output_dir.display().to_string(), e))?;
    let out_path = opts.output_dir.join(SYSTEM_IMAGE_NAME);
    fs::write(&out_path, &romfs_bytes)
        .map_err(|e| XtaskError::io(out_path.display().to_string(), e))?;
    let link_count = count_romfs_symlinks(&entries);
    println!(
        "build: wrote {} ({} bytes, {} binaries, {} applet links)",
        out_path.display(),
        romfs_bytes.len(),
        stripped_bins.len(),
        link_count
    );
    Ok(())
}

/// Executes `xtask build`.
pub fn execute(paths: &WorkspacePaths, opts: &BuildOptions) -> Result<(), XtaskError> {
    if !opts.user_only {
        build_kernel(paths, opts)?;
    }
    if !opts.kernel_only {
        build_user_and_system(paths, opts)?;
    }
    Ok(())
}

/// Parses arguments and runs `xtask build`.
pub fn run(paths: &WorkspacePaths, args: &[String]) -> Result<(), XtaskError> {
    let opts = parse_args(paths, args)?;
    execute(paths, &opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_hal::fs::FileSystem;

    fn make_synthetic_elf(entry: u64, segments: &[(u32, u64, u64, &[u8], u64)]) -> Vec<u8> {
        let ph_off = ELF64_EHDR_SIZE as u64;
        let ph_size = segments.len() * ELF64_PHDR_SIZE;
        let mut data_off = (ELF64_EHDR_SIZE + ph_size).next_multiple_of(16);

        let mut body = Vec::new();
        let mut phdrs = Vec::new();

        for &(flags, vaddr, paddr, bytes, memsz) in segments {
            let aligned_off = data_off;
            let pad = aligned_off - (ELF64_EHDR_SIZE + ph_size + body.len());
            body.extend(std::iter::repeat_n(0u8, pad));
            body.extend_from_slice(bytes);
            data_off = aligned_off + bytes.len();

            let mut ph = [0u8; ELF64_PHDR_SIZE];
            ph[0..4].copy_from_slice(&PT_LOAD.to_le_bytes());
            ph[4..8].copy_from_slice(&flags.to_le_bytes());
            ph[8..16].copy_from_slice(&(aligned_off as u64).to_le_bytes());
            ph[16..24].copy_from_slice(&vaddr.to_le_bytes());
            ph[24..32].copy_from_slice(&paddr.to_le_bytes());
            ph[32..40].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            ph[40..48].copy_from_slice(&memsz.to_le_bytes());
            ph[48..56].copy_from_slice(&4096u64.to_le_bytes());
            phdrs.extend_from_slice(&ph);
        }

        let mut ehdr = [0u8; ELF64_EHDR_SIZE];
        ehdr[0..4].copy_from_slice(ELF_MAGIC);
        ehdr[4] = ELFCLASS64;
        ehdr[5] = ELFDATA2LSB;
        ehdr[6] = EV_CURRENT;
        ehdr[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        ehdr[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        ehdr[20..24].copy_from_slice(&u32::from(EV_CURRENT).to_le_bytes());
        ehdr[24..32].copy_from_slice(&entry.to_le_bytes());
        ehdr[32..40].copy_from_slice(&ph_off.to_le_bytes());
        ehdr[52..54].copy_from_slice(&(ELF64_EHDR_SIZE as u16).to_le_bytes());
        ehdr[54..56].copy_from_slice(&(ELF64_PHDR_SIZE as u16).to_le_bytes());
        ehdr[56..58].copy_from_slice(&(segments.len() as u16).to_le_bytes());

        let mut out = Vec::with_capacity(ELF64_EHDR_SIZE + phdrs.len() + body.len());
        out.extend_from_slice(&ehdr);
        out.extend_from_slice(&phdrs);
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn elf_validation_accepts_clean_aarch64_and_builds_flat_image() {
        let nop = 0xd503_201fu32.to_le_bytes();
        let ret = 0xd65f_03c0u32.to_le_bytes();
        let mut text = Vec::new();
        text.extend_from_slice(&nop);
        text.extend_from_slice(&ret);
        let data = b"ferrite!";

        let elf = make_synthetic_elf(
            0xFFFF_FF80_0020_0000,
            &[
                (PF_R | PF_X, 0xFFFF_FF80_0020_0000, 0x0020_0000, &text, 8),
                (
                    PF_R | PF_W,
                    0xFFFF_FF80_0020_1000,
                    0x0020_1000,
                    data,
                    0x2000,
                ),
            ],
        );

        let parsed = parse_and_validate_elf64("kernel", &elf).expect("valid ELF");
        assert_eq!(parsed.entry, 0xFFFF_FF80_0020_0000);
        assert_eq!(parsed.segments.len(), 2);

        let flat = elf64_to_flat_binary("kernel", &elf, Some(KERNEL_LOAD_ADDR))
            .expect("flat kernel image");
        assert_eq!(flat.len(), 0x1000 + data.len());
        assert_eq!(&flat[0..8], text.as_slice());
        assert_eq!(&flat[0x1000..0x1000 + data.len()], data);
    }

    #[test]
    fn elf_validation_rejects_wx_segments_and_bad_entry() {
        let nop = 0xd503_201fu32.to_le_bytes();
        let wx = make_synthetic_elf(
            0x40_0000,
            &[(PF_R | PF_W | PF_X, 0x40_0000, 0x40_0000, &nop, 4)],
        );
        let err = parse_and_validate_elf64("bad_wx", &wx).unwrap_err();
        assert!(err.to_string().contains("W+X"), "unexpected error: {err}");

        let bad_entry =
            make_synthetic_elf(0x50_0000, &[(PF_R | PF_X, 0x40_0000, 0x40_0000, &nop, 4)]);
        let err = parse_and_validate_elf64("bad_entry", &bad_entry).unwrap_err();
        assert!(
            err.to_string().contains("entry point"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn crypto_scanner_catches_aes_sha_pmull_and_allows_base_simd() {
        let forbidden: &[(u32, &str)] = &[
            (0x4e28_4820, "AES"),    // aese v0.16b, v1.16b
            (0x4e28_5820, "AES"),    // aesd v0.16b, v1.16b
            (0x4e28_6820, "AES"),    // aesmc v0.16b, v1.16b
            (0x4e28_7820, "AES"),    // aesimc v0.16b, v1.16b
            (0x0ee2_e020, "PMULL"),  // pmull v0.1q, v1.1d, v2.1d
            (0x4ee2_e020, "PMULL"),  // pmull2 v0.1q, v1.2d, v2.2d
            (0x5e28_0820, "SHA1"),   // sha1h s0, s1
            (0x5e28_1820, "SHA1"),   // sha1su1 v0.4s, v1.4s
            (0x5e02_0020, "SHA1"),   // sha1c q0, s1, v2.4s
            (0x5e02_3020, "SHA1"),   // sha1su0 v0.4s, v1.4s, v2.4s
            (0x5e28_2820, "SHA256"), // sha256su0 v0.4s, v1.4s
            (0x5e02_4020, "SHA256"), // sha256h q0, q1, v2.4s
            (0x5e02_5020, "SHA256"), // sha256h2 q0, q1, v2.4s
            (0x5e02_6020, "SHA256"), // sha256su1 v0.4s, v1.4s, v2.4s
            (0xce62_8020, "SHA512"), // sha512h
            (0xcec0_8020, "SHA512"), // sha512su0
            (0xce02_0c20, "SHA3"),   // eor3
            (0xce82_1020, "SHA3"),   // xar
            (0xcec0_8420, "SM4"),    // sm4e
            (0xce42_8020, "SM3"),    // sm3tt1a
        ];

        for &(word, family) in forbidden {
            assert_eq!(
                classify_forbidden_crypto_insn(word),
                Some(family),
                "expected 0x{word:08x} to match {family}"
            );
            let mut text = Vec::new();
            text.extend_from_slice(&0xd503_201fu32.to_le_bytes());
            text.extend_from_slice(&word.to_le_bytes());
            let elf =
                make_synthetic_elf(0x40_0000, &[(PF_R | PF_X, 0x40_0000, 0x40_0000, &text, 8)]);
            let err = parse_and_validate_elf64("crypto_bin", &elf).unwrap_err();
            assert!(
                err.to_string().contains(family),
                "expected error mentioning {family}, got: {err}"
            );
        }

        // Standard AdvSIMD and 8-bit pmull are supported on Cortex-A72.
        let allowed = [
            0xd503_201fu32, // nop
            0x4ea2_8420,    // add v0.4s, v1.4s, v2.4s
            0x6e22_1c20,    // eor v0.16b, v1.16b, v2.16b
            0x4e62_d420,    // fadd v0.2d, v1.2d, v2.2d
            0x0e22_e020,    // pmull v0.8h, v1.8b, v2.8b (8-bit AdvSIMD)
            0x4e22_e020,    // pmull2 v0.8h, v1.16b, v2.16b (8-bit AdvSIMD)
        ];
        for word in allowed {
            assert_eq!(
                classify_forbidden_crypto_insn(word),
                None,
                "expected 0x{word:08x} to be allowed on Cortex-A72"
            );
        }
    }

    #[test]
    fn romfs_packing_sets_accounts_suid_mount_points_and_defaults() {
        let paths = WorkspacePaths::discover();
        let bins = vec![
            ("accounts".to_string(), b"ELF_ACCOUNTS".to_vec()),
            ("coreutils".to_string(), b"ELF_COREUTILS".to_vec()),
            ("sh".to_string(), b"ELF_SH".to_vec()),
        ];
        let applets = vec![
            (
                "accounts".to_string(),
                FALLBACK_ACCOUNTS_APPLETS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            ),
            (
                "coreutils".to_string(),
                vec!["ls".to_string(), "cat".to_string()],
            ),
        ];

        let entries = build_romfs_entries(&paths, &bins, &applets).expect("romfs entries");
        let bytes = build_romfs(&entries).expect("pack romfs");
        let fs = Romfs::new(bytes).expect("open romfs");

        let root = fs.root();
        for mp in ROMFS_MOUNT_POINTS {
            let ino = fs.lookup(root, mp).expect("mount point present");
            assert_eq!(fs.stat(ino).unwrap().kind, fe_abi::fs::FileType::Dir);
        }

        let bin_ino = fs.lookup(root, "bin").unwrap();
        let acc_ino = fs.lookup(bin_ino, "accounts").unwrap();
        let acc_stat = fs.stat(acc_ino).unwrap();
        assert_eq!(acc_stat.uid, 0);
        assert_eq!(acc_stat.gid, 0);
        assert_eq!(acc_stat.mode & 0o7777, u32::from(ACCOUNTS_BIN_MODE));

        let sudo_ino = fs.lookup(bin_ino, "sudo").unwrap();
        assert_eq!(fs.readlink(sudo_ino).unwrap(), "accounts");

        let ls_ino = fs.lookup(bin_ino, "ls").unwrap();
        assert_eq!(fs.readlink(ls_ino).unwrap(), "coreutils");

        // Verify defaults and fonts exist in romfs.
        let usr = fs.lookup(root, "usr").unwrap();
        let share = fs.lookup(usr, "share").unwrap();
        let defaults = fs.lookup(share, "defaults").unwrap();
        let def_etc = fs.lookup(defaults, "etc").unwrap();
        assert!(fs.lookup(def_etc, "ferrite.conf").is_ok());
        assert!(fs.lookup(def_etc, "services").is_ok());
        let def_home = fs.lookup(defaults, "home").unwrap();
        let def_cfg = fs.lookup(def_home, ".config").unwrap();
        assert!(fs.lookup(def_cfg, "appearance.conf").is_ok());
        assert!(fs.lookup(defaults, "version").is_ok());

        let fonts = fs.lookup(share, "fonts").unwrap();
        let plex = fs.lookup(fonts, "plex").unwrap();
        assert!(fs.lookup(plex, "IBMPlexSans-Regular.ttf").is_ok());
        assert!(fs.lookup(plex, "LICENSE.txt").is_ok());

        // Verify desktop applications, handlers, and help pages overlay /usr/share directly.
        let apps = fs.lookup(share, "applications").unwrap();
        assert!(fs.lookup(apps, "terminal.conf").is_ok());
        assert!(fs.lookup(apps, "help.conf").is_ok());
        assert!(fs.lookup(share, "handlers.conf").is_ok());
        let help = fs.lookup(share, "help").unwrap();
        assert!(fs.lookup(help, "getting-started.md").is_ok());
    }

    #[test]
    fn discover_user_packages_skips_ktest_and_placeholders() {
        let paths = WorkspacePaths::discover();
        let pkgs = discover_user_packages(&paths.repo_root).expect("discover user packages");
        let names: Vec<&str> = pkgs.iter().map(|p| p.package.as_str()).collect();
        assert!(!names.contains(&"ktest"));
        assert!(names.contains(&"accounts"));
        assert!(names.contains(&"coreutils"));
        assert!(names.contains(&"sh"));
        assert!(names.contains(&"sysutils"));
    }

    #[test]
    fn parse_manifest_binaries_respects_explicit_bin_override_and_counts_actual_symlinks() {
        let base = std::env::temp_dir().join(format!("ferrite-build-bins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        // 1. Explicit [[bin]] overriding src/main.rs must NOT also emit default package binary.
        let c1 = base.join("override_path");
        fs::create_dir_all(c1.join("src")).unwrap();
        fs::write(c1.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(
            c1.join("Cargo.toml"),
            "[package]\nname = \"my-pkg\"\n\n[[bin]]\nname = \"custom-bin\"\npath = \"src/main.rs\"\n",
        )
        .unwrap();
        let pkg1 = parse_manifest_binaries(&c1).unwrap().unwrap();
        assert_eq!(pkg1.binaries, vec!["custom-bin"]);

        // 2. Pathless [[bin]] when no src/bin/<name>.rs exists binds to src/main.rs.
        let c2 = base.join("override_implicit");
        fs::create_dir_all(c2.join("src")).unwrap();
        fs::write(c2.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(
            c2.join("Cargo.toml"),
            "[package]\nname = \"my-pkg\"\n\n[[bin]]\nname = \"renamed\"\n",
        )
        .unwrap();
        let pkg2 = parse_manifest_binaries(&c2).unwrap().unwrap();
        assert_eq!(pkg2.binaries, vec!["renamed"]);

        // 3. Extra [[bin]] with a distinct source file keeps default src/main.rs binary too.
        let c3 = base.join("extra_bin");
        fs::create_dir_all(c3.join("src")).unwrap();
        fs::write(c3.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(c3.join("src/helper.rs"), "fn main() {}").unwrap();
        fs::write(
            c3.join("Cargo.toml"),
            "[package]\nname = \"main-pkg\"\n\n[[bin]]\nname = \"helper\"\npath = \"src/helper.rs\"\n",
        )
        .unwrap();
        let pkg3 = parse_manifest_binaries(&c3).unwrap().unwrap();
        assert_eq!(pkg3.binaries, vec!["helper", "main-pkg"]);

        // 4. count_romfs_symlinks counts only actual inserted symlinks (skipping self-links and existing binaries).
        let paths = WorkspacePaths::discover();
        let bins = vec![
            ("accounts".to_string(), b"ELF_A".to_vec()),
            ("sh".to_string(), b"ELF_S".to_vec()),
        ];
        let applets = vec![(
            "accounts".to_string(),
            vec![
                "accounts".to_string(),
                "sh".to_string(),
                "sudo".to_string(),
                "passwd".to_string(),
            ],
        )];
        let entries = build_romfs_entries(&paths, &bins, &applets).unwrap();
        assert_eq!(count_romfs_symlinks(&entries), 2);

        let _ = fs::remove_dir_all(&base);
    }
}
