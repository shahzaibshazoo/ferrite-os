//! `file`: determine file type by metadata and magic byte inspection.

use alloc::vec;

use fe_ulib::abi::fs::FileType;
use fe_ulib::fs::{self, File};
use fe_ulib::prelude::*;
use fe_util::args::Command;

use crate::cmd::gzip::decompress_prefix;
use crate::util::input::{Input, display_name, fill, open};
use crate::util::{options, put, quote, warn};

const SAMPLE_SIZE: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileDesc {
    text: String,
    mime: &'static str,
}

impl FileDesc {
    fn new(text: impl Into<String>, mime: &'static str) -> Self {
        FileDesc {
            text: text.into(),
            mime,
        }
    }
}

fn read_u16_le(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(off)?, *b.get(off + 1)?]))
}

fn read_u16_be(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(off)?, *b.get(off + 1)?]))
}

fn read_u32_be(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(off)?,
        *b.get(off + 1)?,
        *b.get(off + 2)?,
        *b.get(off + 3)?,
    ]))
}

fn describe_elf(data: &[u8]) -> FileDesc {
    let class = match data.get(4) {
        Some(1) => "32-bit",
        Some(2) => "64-bit",
        _ => "unknown-class",
    };
    let endian = match data.get(5) {
        Some(1) => "LSB",
        Some(2) => "MSB",
        _ => "unknown-endian",
    };
    let le = data.get(5) == Some(&1);
    let e_type = if le {
        read_u16_le(data, 16)
    } else {
        read_u16_be(data, 16)
    };
    let e_machine = if le {
        read_u16_le(data, 18)
    } else {
        read_u16_be(data, 18)
    };
    let (kind, mime) = match e_type {
        Some(1) => ("relocatable", "application/x-object"),
        Some(2) => ("executable", "application/x-executable"),
        Some(3) => ("shared object", "application/x-sharedlib"),
        Some(4) => ("core file", "application/x-coredump"),
        _ => ("ELF file", "application/octet-stream"),
    };
    let arch = match e_machine {
        Some(3) => "Intel 80386",
        Some(40) => "ARM",
        Some(62) => "x86-64",
        Some(183) => "ARM aarch64",
        Some(243) => "UCB RISC-V",
        _ => "unknown architecture",
    };
    FileDesc::new(format!("ELF {class} {endian} {kind}, {arch}"), mime)
}

fn is_tar_header(data: &[u8]) -> bool {
    data.len() >= 263 && (&data[257..263] == b"ustar\0" || &data[257..263] == b"ustar ")
}

fn detect_shebang(first_line: &str) -> Option<FileDesc> {
    let rest = first_line.strip_prefix("#!")?.trim();
    let mut parts = rest.split_whitespace();
    let interp = parts.next()?;
    let base = interp.rsplit('/').next().unwrap_or(interp);
    let actual = if base == "env" {
        let mut next = parts.next().unwrap_or("env");
        if next.starts_with('-') {
            next = parts.next().unwrap_or(next);
        }
        next
    } else {
        base
    };
    let (desc, mime) = match actual {
        "sh" | "dash" | "ash" => (
            "POSIX shell script, ASCII text executable",
            "text/x-shellscript",
        ),
        "bash" => (
            "Bourne-Again shell script, ASCII text executable",
            "text/x-shellscript",
        ),
        "zsh" => (
            "Z shell script, ASCII text executable",
            "text/x-shellscript",
        ),
        "python" | "python3" | "python2" => (
            "Python script, ASCII text executable",
            "text/x-script.python",
        ),
        "perl" => ("Perl script text executable", "text/x-perl"),
        "ruby" => ("Ruby script, ASCII text executable", "text/x-ruby"),
        "awk" | "gawk" => ("awk script, ASCII text executable", "text/x-awk"),
        "node" => ("Node.js script, ASCII text executable", "text/javascript"),
        other => {
            return Some(FileDesc::new(
                format!("{other} script, ASCII text executable"),
                "text/plain",
            ));
        }
    };
    Some(FileDesc::new(desc, mime))
}

fn is_probably_text(data: &[u8]) -> Option<(&'static str, bool, bool)> {
    // Reject NUL bytes and disallowed binary control characters.
    let mut has_cr = false;
    let mut has_crlf = false;
    let mut has_lf = false;
    let mut non_ascii = false;
    for (i, &b) in data.iter().enumerate() {
        if b == 0 {
            return None;
        }
        if b == b'\r' {
            if data.get(i + 1) == Some(&b'\n') {
                has_crlf = true;
            } else {
                has_cr = true;
            }
        } else if b == b'\n' {
            has_lf = true;
        } else if (b < 0x20 && !matches!(b, b'\t' | 0x0c | 0x1b | 0x08)) || b == 0x7f {
            return None;
        } else if b >= 0x80 {
            non_ascii = true;
        }
    }
    if non_ascii {
        // Allow partial final UTF-8 sequence if truncated at SAMPLE_SIZE.
        let check_len = if data.len() == SAMPLE_SIZE {
            let mut end = data.len();
            while end > data.len().saturating_sub(4) && (data[end - 1] & 0xc0) == 0x80 {
                end -= 1;
            }
            if end > 0 && data[end - 1] >= 0xc0 {
                end - 1
            } else {
                data.len()
            }
        } else {
            data.len()
        };
        if core::str::from_utf8(&data[..check_len]).is_ok() {
            return Some((
                "Unicode text, UTF-8 text",
                has_crlf || has_cr,
                !has_lf && !has_cr,
            ));
        }
        return None;
    }
    Some(("ASCII text", has_crlf || has_cr, !has_lf && !has_cr))
}

/// Classify a file from its leading bytes.
fn classify_bytes(data: &[u8], peek_gzip: bool) -> FileDesc {
    if data.is_empty() {
        return FileDesc::new("empty", "inode/x-empty");
    }

    // Executables and object archives.
    if data.starts_with(b"\x7fELF") {
        return describe_elf(data);
    }
    if data.starts_with(b"!<arch>\n") {
        return FileDesc::new("current ar archive", "application/x-archive");
    }
    if data.starts_with(b"\x00asm") && data.len() >= 8 {
        return FileDesc::new("WebAssembly (wasm) binary module", "application/wasm");
    }
    if data.starts_with(&[0xfe, 0xed, 0xfa, 0xce])
        || data.starts_with(&[0xfe, 0xed, 0xfa, 0xcf])
        || data.starts_with(&[0xce, 0xfa, 0xed, 0xfe])
        || data.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
    {
        return FileDesc::new("Mach-O executable", "application/x-mach-binary");
    }
    if data.starts_with(b"MZ") && data.len() >= 64 {
        return FileDesc::new("PE/DOS executable", "application/x-dosexec");
    }
    if data.starts_with(&[0xca, 0xfe, 0xba, 0xbe]) {
        return FileDesc::new("compiled Java class data", "application/x-java-applet");
    }
    if data.starts_with(&[0xd0, 0x0d, 0xfe, 0xed]) {
        return FileDesc::new("Device Tree Blob", "application/octet-stream");
    }

    // Archives and compressed formats.
    if data.starts_with(&[0x1f, 0x8b]) {
        if peek_gzip && let Some(inner) = decompress_prefix(data, SAMPLE_SIZE) {
            let inner_desc = classify_bytes(&inner, false);
            return FileDesc::new(
                format!("{} (gzip compressed data)", inner_desc.text),
                inner_desc.mime,
            );
        }
        return FileDesc::new("gzip compressed data", "application/gzip");
    }
    if data.starts_with(b"BZh") && data.len() >= 4 && (b'1'..=b'9').contains(&data[3]) {
        return FileDesc::new("bzip2 compressed data", "application/x-bzip2");
    }
    if data.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        return FileDesc::new("XZ compressed data", "application/x-xz");
    }
    if data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return FileDesc::new("Zstandard compressed data", "application/zstd");
    }
    if data.starts_with(&[0x04, 0x22, 0x4d, 0x18]) {
        return FileDesc::new("LZ4 compressed data", "application/x-lz4");
    }
    if data.starts_with(b"PK\x03\x04") || data.starts_with(b"PK\x05\x06") {
        return FileDesc::new("Zip archive data", "application/zip");
    }
    if data.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]) {
        return FileDesc::new("7-zip archive data", "application/x-7z-compressed");
    }
    if is_tar_header(data) {
        return FileDesc::new("POSIX tar archive", "application/x-tar");
    }

    // Images.
    if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        if let (Some(w), Some(h)) = (read_u32_be(data, 16), read_u32_be(data, 20)) {
            return FileDesc::new(format!("PNG image data, {w} x {h}"), "image/png");
        }
        return FileDesc::new("PNG image data", "image/png");
    }
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        return FileDesc::new("JPEG image data", "image/jpeg");
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        if let (Some(w), Some(h)) = (read_u16_le(data, 6), read_u16_le(data, 8)) {
            let ver = core::str::from_utf8(&data[3..6]).unwrap_or("89a");
            return FileDesc::new(
                format!("GIF image data, version {ver}, {w} x {h}"),
                "image/gif",
            );
        }
        return FileDesc::new("GIF image data", "image/gif");
    }
    if data.len() >= 12 && &data[0..4] == b"RIFF" {
        if &data[8..12] == b"WEBP" {
            return FileDesc::new("RIFF (little-endian) data, Web/P image", "image/webp");
        }
        if &data[8..12] == b"WAVE" {
            return FileDesc::new("RIFF (little-endian) data, WAVE audio", "audio/x-wav");
        }
        if &data[8..12] == b"AVI " {
            return FileDesc::new("RIFF (little-endian) data, AVI", "video/x-msvideo");
        }
    }
    if data.starts_with(b"BM") && data.len() >= 26 {
        return FileDesc::new("PC bitmap", "image/bmp");
    }
    if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        return FileDesc::new("TIFF image data", "image/tiff");
    }

    // Documents, audio, video, databases, fonts.
    if data.starts_with(b"%PDF-") {
        let ver_end = data[5..]
            .iter()
            .take(8)
            .position(|&b| b == b'\r' || b == b'\n' || b == b' ')
            .unwrap_or(3.min(data.len() - 5));
        let ver = String::from_utf8_lossy(&data[5..5 + ver_end]);
        return FileDesc::new(format!("PDF document, version {ver}"), "application/pdf");
    }
    if data.starts_with(b"fLaC") {
        return FileDesc::new("FLAC audio bitstream data", "audio/flac");
    }
    if data.starts_with(b"OggS") {
        return FileDesc::new("Ogg data", "application/ogg");
    }
    if data.starts_with(b"ID3") {
        return FileDesc::new("Audio file with ID3 tag", "audio/mpeg");
    }
    if data.len() >= 12 && &data[4..8] == b"ftyp" {
        return FileDesc::new("ISO Media, MP4/QuickTime", "video/mp4");
    }
    if data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return FileDesc::new("Matroska/WebM data", "video/webm");
    }
    if data.starts_with(b"SQLite format 3\0") {
        return FileDesc::new("SQLite 3.x database", "application/vnd.sqlite3");
    }
    if data.starts_with(b"wOFF") {
        return FileDesc::new("Web Open Font Format (WOFF)", "font/woff");
    }
    if data.starts_with(b"wOF2") {
        return FileDesc::new("Web Open Font Format (WOFF2)", "font/woff2");
    }
    if data.starts_with(&[0x00, 0x01, 0x00, 0x00, 0x00]) || data.starts_with(b"OTTO") {
        return FileDesc::new("TrueType/OpenType font data", "font/sfnt");
    }

    // UTF-16 BOMs.
    if data.starts_with(&[0xff, 0xfe]) {
        return FileDesc::new("Unicode text, UTF-16, little-endian text", "text/plain");
    }
    if data.starts_with(&[0xfe, 0xff]) {
        return FileDesc::new("Unicode text, UTF-16, big-endian text", "text/plain");
    }

    // UTF-8 BOM.
    let (has_bom, slice) = if data.starts_with(&[0xef, 0xbb, 0xbf]) {
        (true, &data[3..])
    } else {
        (false, data)
    };

    if let Some((base_kind, has_crlf, no_nl)) = is_probably_text(slice) {
        let text = String::from_utf8_lossy(slice);
        let first_line = text.lines().next().unwrap_or("");
        if let Some(sb) = detect_shebang(first_line) {
            return sb;
        }
        let trimmed = text.trim_start();
        let lower_head: String = trimmed
            .chars()
            .take(64)
            .flat_map(char::to_lowercase)
            .collect();
        if lower_head.starts_with("<?xml") {
            return FileDesc::new("XML document, ASCII text", "text/xml");
        }
        if lower_head.starts_with("<!doctype html") || lower_head.starts_with("<html") {
            return FileDesc::new("HTML document, ASCII text", "text/html");
        }
        if lower_head.starts_with("<svg") {
            return FileDesc::new("SVG Scalable Vector Graphics image", "image/svg+xml");
        }
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && fe_util::json::parse(trimmed).is_ok()
        {
            return FileDesc::new("JSON data", "application/json");
        }
        let mut desc = String::from(base_kind);
        if has_bom {
            desc.push_str(" (with BOM)");
        }
        if has_crlf {
            desc.push_str(", with CRLF line terminators");
        } else if no_nl {
            desc.push_str(", with no line terminators");
        }
        return FileDesc::new(desc, "text/plain");
    }

    FileDesc::new("data", "application/octet-stream")
}

fn inspect_one(
    path: &str,
    deref: bool,
    special: bool,
    peek_gzip: bool,
) -> Result<FileDesc, String> {
    if path == "-" {
        let mut input = open("-").map_err(|e| format!("{e}"))?;
        let mut buf = vec![0u8; SAMPLE_SIZE];
        let n = fill(&mut input, &mut buf).map_err(|e| format!("{e}"))?;
        return Ok(classify_bytes(&buf[..n], peek_gzip));
    }

    let meta = if deref {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    };
    let meta = match meta {
        Ok(m) => m,
        Err(e) => return Err(format!("cannot open ({e})")),
    };

    match meta.file_type().kind() {
        FileType::Dir => return Ok(FileDesc::new("directory", "inode/directory")),
        FileType::Symlink => {
            let target = fs::read_link(path).unwrap_or_else(|_| String::from("?"));
            if fs::metadata(path).is_err() {
                return Ok(FileDesc::new(
                    format!("broken symbolic link to {target}"),
                    "inode/symlink",
                ));
            }
            return Ok(FileDesc::new(
                format!("symbolic link to {target}"),
                "inode/symlink",
            ));
        }
        FileType::Pipe if !special => return Ok(FileDesc::new("fifo (named pipe)", "inode/fifo")),
        FileType::Socket => return Ok(FileDesc::new("socket", "inode/socket")),
        FileType::CharDev if !special => {
            return Ok(FileDesc::new("character special", "inode/chardevice"));
        }
        FileType::BlockDev if !special => {
            return Ok(FileDesc::new("block special", "inode/blockdevice"));
        }
        FileType::File if meta.len() == 0 => {
            return Ok(FileDesc::new("empty", "inode/x-empty"));
        }
        _ => {}
    }

    let f = File::open(path).map_err(|e| format!("cannot open ({e})"))?;
    let mut input = Input::File(f.try_clone().unwrap_or(f));
    let mut buf = vec![0u8; SAMPLE_SIZE];
    let n = fill(&mut input, &mut buf).map_err(|e| format!("cannot read ({e})"))?;
    Ok(classify_bytes(&buf[..n], peek_gzip))
}

/// The `file` command.
pub fn file(args: &[String]) -> i32 {
    let command = Command::new("file")
        .about("Determine file type by inspecting contents.")
        .flag('b', "brief", "Do not prepend filenames to output lines")
        .flag('L', "dereference", "Follow symlinks")
        .flag('h', "no-dereference", "Do not follow symlinks (default)")
        .flag('i', "mime", "Output MIME type strings")
        .flag(None, "mime-type", "Output the MIME type")
        .flag(
            's',
            "special-files",
            "Also read block and character special files",
        )
        .flag('z', "uncompress", "Look inside compressed files")
        .option(
            'F',
            "separator",
            "STRING",
            "Use STRING as separator instead of ':'",
        )
        .positional("FILE", "Files to inspect", 1, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let brief = matches.flag("brief");
    let deref = matches.last_of(&["L", "h"]) == Some("L");
    let mime = matches.flag("mime") || matches.flag("mime-type");
    let special = matches.flag("special-files");
    let peek_gzip = matches.flag("uncompress");
    let sep = matches.value("separator").unwrap_or(":");

    let mut failed = false;
    for path in matches.positionals() {
        let shown = if path == "-" {
            "/dev/stdin"
        } else {
            path.as_str()
        };
        match inspect_one(path, deref, special, peek_gzip) {
            Ok(desc) => {
                let value = if mime { desc.mime } else { desc.text.as_str() };
                if brief {
                    let line = format!("{value}\n");
                    put(line.as_bytes());
                } else {
                    let line = format!("{shown}{sep} {value}\n");
                    put(line.as_bytes());
                }
            }
            Err(reason) => {
                if brief {
                    let line = format!("{reason}\n");
                    put(line.as_bytes());
                } else {
                    let line = format!("{shown}{sep} {reason}\n");
                    put(line.as_bytes());
                }
                if !reason.starts_with("cannot open") {
                    warn!("file", "{}: {reason}", display_name(path));
                }
                failed = true;
            }
        }
    }
    let _ = quote("");
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_common_formats() {
        assert_eq!(classify_bytes(b"", false).mime, "inode/x-empty");

        let mut elf = vec![0u8; 64];
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2; // 64-bit
        elf[5] = 1; // LSB
        elf[16] = 2; // ET_EXEC
        elf[18] = 183; // AArch64
        let d = classify_bytes(&elf, false);
        assert!(d.text.contains("64-bit LSB executable"));
        assert!(d.text.contains("aarch64"));

        let mut png = vec![0u8; 24];
        png[0..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        png[16..20].copy_from_slice(&640u32.to_be_bytes());
        png[20..24].copy_from_slice(&480u32.to_be_bytes());
        let d = classify_bytes(&png, false);
        assert_eq!(d.text, "PNG image data, 640 x 480");
        assert_eq!(d.mime, "image/png");

        let sh = classify_bytes(b"#!/bin/sh\necho hi\n", false);
        assert!(sh.text.contains("shell script"));

        let json = classify_bytes(b"{\"ferrite\": true}\n", false);
        assert_eq!(json.mime, "application/json");

        let bin = classify_bytes(&[0x00, 0xff, 0x12, 0x34], false);
        assert_eq!(bin.text, "data");
    }
}
