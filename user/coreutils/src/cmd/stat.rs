//! `stat`: everything the system knows about a file.

use fe_ulib::abi::fs::{FileType, NAME_MAX};
use fe_ulib::fs::{self, Metadata};
use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::tz::TimeZone;

use crate::util::owner::Names;
use crate::util::{kind_name, local, mode_string, options, put, quote, time_zone, warn};

struct Context {
    names: Names,
    zone: TimeZone,
}

impl Context {
    fn time(&self, nanos: i64) -> String {
        local(&self.zone, nanos).format("%Y-%m-%d %H:%M:%S.%N %z")
    }

    /// The value of one `%` conversion, `None` for an unknown one.
    fn field(&self, c: char, name: &str, meta: &Metadata) -> Option<String> {
        let s = meta.stat();
        let type_bits: u32 = match s.kind {
            FileType::File => 0o100000,
            FileType::Dir => 0o040000,
            FileType::CharDev => 0o020000,
            FileType::BlockDev => 0o060000,
            FileType::Pipe => 0o010000,
            FileType::Socket => 0o140000,
            FileType::Symlink => 0o120000,
        };
        Some(match c {
            'n' => name.into(),
            'N' => {
                let mut out = quote(name);
                if meta.is_symlink() {
                    // A link that vanished shows without a target.
                    if let Ok(target) = fs::read_link(name) {
                        out.push_str(" -> ");
                        out.push_str(&quote(&target));
                    }
                }
                out
            }
            's' => meta.len().to_string(),
            'b' => (meta.allocated() / 512).to_string(),
            'B' => "512".into(),
            'o' => "4096".into(),
            'f' => format!("{:x}", type_bits | meta.mode()),
            'F' => kind_name(meta).into(),
            'a' => format!("{:o}", meta.mode()),
            'A' => mode_string(s.kind, meta.mode()),
            'u' => meta.uid().to_string(),
            'U' => self.names.user(meta.uid()),
            'g' => meta.gid().to_string(),
            'G' => self.names.group(meta.gid()),
            'h' => meta.nlink().to_string(),
            'i' => meta.ino().to_string(),
            'd' => meta.dev().to_string(),
            'D' => format!("{:x}", meta.dev()),
            'w' => "-".into(),
            'W' => "0".into(),
            'x' => self.time(s.atime),
            'X' => s.atime.div_euclid(1_000_000_000).to_string(),
            'y' => self.time(s.mtime),
            'Y' => s.mtime.div_euclid(1_000_000_000).to_string(),
            'z' => self.time(s.ctime),
            'Z' => s.ctime.div_euclid(1_000_000_000).to_string(),
            '%' => "%".into(),
            _ => return None,
        })
    }

    fn format(&self, pattern: &str, name: &str, meta: &Metadata, out: &mut Vec<u8>) {
        let mut chars = pattern.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                continue;
            }
            let mut left = false;
            let mut zero = false;
            let mut width = 0usize;
            let mut spec = chars.next();
            while let Some(f) = spec {
                match f {
                    '-' => left = true,
                    '0' if width == 0 => zero = true,
                    '#' | '+' | ' ' => {}
                    d if d.is_ascii_digit() => {
                        width = (width * 10 + (d as usize - '0' as usize)).min(4096);
                    }
                    _ => break,
                }
                spec = chars.next();
            }
            let value = match spec {
                Some(s) => self.field(s, name, meta).unwrap_or_else(|| "?".into()),
                None => "%".into(),
            };
            let pad = width.saturating_sub(value.chars().count());
            if !left {
                out.extend(core::iter::repeat_n(if zero { b'0' } else { b' ' }, pad));
            }
            out.extend_from_slice(value.as_bytes());
            if left {
                out.extend(core::iter::repeat_n(b' ', pad));
            }
        }
    }
}

const DEFAULT: &str = "  File: %n%L\n  Size: %-10s\tBlocks: %-10b IO Block: %-6o %F\n\
Device: %Dh/%dd\tInode: %-11i Links: %h\n\
Access: (%04a/%10A)  Uid: (%5u/%8U)   Gid: (%5g/%8G)\n\
Access: %x\nModify: %y\nChange: %z\n Birth: %w\n";

fn file_system(p: &str) -> Result<String, fe_ulib::Errno> {
    let s = fs::statfs(p)?;
    let block = u64::from(s.block_size).max(1);
    Ok(format!(
        "  File: {}\n    Type: {}\n Namelen: {NAME_MAX}\nBlock size: {block}\n\
Blocks: Total: {:<10} Free: {}\nInodes: Total: {:<10} Free: {}\n",
        quote(p),
        fe_ulib::abi::sys::text(&s.fs_type),
        s.total_bytes / block,
        s.free_bytes / block,
        s.total_inodes,
        s.free_inodes,
    ))
}

/// The `stat` command.
pub fn stat(args: &[String]) -> i32 {
    let command = Command::new("stat")
        .about("Show the attributes of files.")
        .flag('L', "dereference", "Follow symbolic links")
        .flag(
            'f',
            "file-system",
            "Show the file system instead of the file",
        )
        .flag('t', "terse", "One line per file")
        .option('c', "format", "FORMAT", "Print FORMAT, one line per file")
        .option(
            None,
            "printf",
            "FORMAT",
            "Like -c with escapes and no newline",
        )
        .positional("FILE", "Files", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let context = Context {
        names: Names::load(),
        zone: time_zone(),
    };
    let mut failed = false;
    for name in matches.positionals() {
        if matches.flag("file-system") {
            match file_system(name) {
                Ok(text) => put(text.as_bytes()),
                Err(e) => {
                    warn!(
                        "stat",
                        "cannot read file system information for {}: {e}",
                        quote(name)
                    );
                    failed = true;
                }
            }
            continue;
        }
        let meta = if matches.flag("dereference") {
            fs::metadata(name)
        } else {
            fs::symlink_metadata(name)
        };
        let meta = match meta {
            Ok(m) => m,
            Err(e) => {
                warn!("stat", "cannot statx {}: {e}", quote(name));
                failed = true;
                continue;
            }
        };
        let mut out = Vec::new();
        if let Some(pattern) = matches.value("printf") {
            let pattern = fe_util::text::shell::unescape(pattern).bytes;
            context.format(&String::from_utf8_lossy(&pattern), name, &meta, &mut out);
        } else if let Some(pattern) = matches.value("format") {
            context.format(pattern, name, &meta, &mut out);
            out.push(b'\n');
        } else if matches.flag("terse") {
            context.format(
                "%n %s %b %f %u %g %D %i %h 0 0 %X %Y %Z %W %o",
                name,
                &meta,
                &mut out,
            );
            out.push(b'\n');
        } else {
            let link = meta
                .is_symlink()
                .then(|| fs::read_link(name).ok())
                .flatten()
                .map_or_else(String::new, |t| format!(" -> {t}"));
            // The name and target go in after formatting, a `%` in them is text.
            let (head, tail) = DEFAULT.split_once("%n%L").unwrap_or(("", DEFAULT));
            out.extend_from_slice(head.as_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(link.as_bytes());
            context.format(tail, name, &meta, &mut out);
        }
        put(&out);
    }
    i32::from(failed)
}
