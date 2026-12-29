//! `tar`: POSIX ustar and GNU archive creation, listing and safe extraction.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec;

use fe_ulib::abi::fs::FileType;
use fe_ulib::fs::{self, File, Metadata, OpenOptions, Permissions};
use fe_ulib::io::{stdin, stdout};
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_ulib::{Errno, env, path};

use crate::cmd::gzip::{GzipReader, GzipWriter};
use crate::util::fnmatch::Pattern;
use crate::util::input::BLOCK;
use crate::util::owner::Names;
use crate::util::{
    help_only, join, list_dir, local, mode_string, put, put_now, quote, time_zone, usage, warn,
};

const TAR_BLOCK: usize = 512;

const TAR_HELP: &str = "\
Usage: tar [OPTION]... [FILE]...
Create, list or extract tar archives.

Main modes:
  -c, --create                Create a new archive
  -x, --extract               Extract files from an archive
  -t, --list                  List the contents of an archive

Common options:
  -f, --file=ARCHIVE          Use archive file (or - for standard I/O)
  -z, --gzip                  Filter the archive through gzip
  -v, --verbose               List files processed
  -C, --directory=DIR         Change to directory DIR before operating
  -p, --preserve-permissions  Restore file permissions
  -k, --keep-old-files        Do not replace existing files when extracting
  -m, --touch                 Do not restore file modification times
  -h, --dereference           Follow symlinks when creating archives
  -O, --to-stdout             Extract files to standard output
  --strip-components=NUMBER   Strip NUMBER leading components on extract
  --exclude=PATTERN           Exclude files matching PATTERN
  --numeric-owner             Use numeric user and group IDs
  --help                      Show this help text
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum TarMode {
    Create,
    Extract,
    List,
}

struct TarOpts {
    mode: TarMode,
    file: Option<String>,
    gzip: bool,
    verbose: bool,
    directory: Option<String>,
    preserve_perms: bool,
    keep_old: bool,
    no_mtime: bool,
    dereference: bool,
    to_stdout: bool,
    numeric_owner: bool,
    strip_components: usize,
    excludes: Vec<Pattern>,
    members: Vec<String>,
}

fn parse_tar_args(args: &[String]) -> Result<TarOpts, i32> {
    if args.is_empty() {
        return Err(usage("tar", "you must specify one of -c, -t or -x"));
    }
    if help_only(args, TAR_HELP) {
        return Err(0);
    }

    let mut mode: Option<TarMode> = None;
    let mut file: Option<String> = None;
    let mut gzip = false;
    let mut verbose = false;
    let mut directory: Option<String> = None;
    let mut preserve_perms = false;
    let mut keep_old = false;
    let mut no_mtime = false;
    let mut dereference = false;
    let mut to_stdout = false;
    let mut numeric_owner = false;
    let mut strip_components = 0usize;
    let mut excludes = Vec::new();
    let mut members = Vec::new();

    let mut idx = 0usize;
    let mut options_done = false;

    // Support traditional bundled first option without leading dash (e.g. `tar czvf a.tgz dir`).
    if let Some(first) = args.first()
        && !first.starts_with('-')
        && !first.is_empty()
        && first.chars().all(|c| {
            matches!(
                c,
                'c' | 'x' | 't' | 'f' | 'z' | 'v' | 'C' | 'p' | 'k' | 'm' | 'h' | 'O'
            )
        })
    {
        idx = 1;
        for ch in first.chars() {
            match ch {
                'c' => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::Create);
                }
                'x' => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::Extract);
                }
                't' => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::List);
                }
                'z' => gzip = true,
                'v' => verbose = true,
                'p' => preserve_perms = true,
                'k' => keep_old = true,
                'm' => no_mtime = true,
                'h' => dereference = true,
                'O' => to_stdout = true,
                'f' => {
                    let Some(val) = args.get(idx) else {
                        return Err(usage("tar", "option 'f' requires an argument"));
                    };
                    file = Some(val.clone());
                    idx += 1;
                }
                'C' => {
                    let Some(val) = args.get(idx) else {
                        return Err(usage("tar", "option 'C' requires an argument"));
                    };
                    directory = Some(val.clone());
                    idx += 1;
                }
                _ => {}
            }
        }
    }

    while idx < args.len() {
        let arg = &args[idx];
        idx += 1;
        if options_done || arg == "-" || !arg.starts_with('-') {
            members.push(arg.clone());
            continue;
        }
        if arg == "--" {
            options_done = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            let need_val = |attached: Option<&str>, idx: &mut usize| -> Result<String, i32> {
                if let Some(v) = attached {
                    Ok(v.into())
                } else if let Some(v) = args.get(*idx) {
                    *idx += 1;
                    Ok(v.clone())
                } else {
                    Err(usage(
                        "tar",
                        format_args!("option '--{name}' needs a value"),
                    ))
                }
            };
            match name {
                "help" => {
                    put(TAR_HELP.as_bytes());
                    return Err(0);
                }
                "create" => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::Create);
                }
                "extract" | "get" => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::Extract);
                }
                "list" => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::List);
                }
                "file" => file = Some(need_val(attached, &mut idx)?),
                "gzip" | "gunzip" | "ungzip" => gzip = true,
                "verbose" => verbose = true,
                "directory" => directory = Some(need_val(attached, &mut idx)?),
                "preserve-permissions" | "same-permissions" => preserve_perms = true,
                "no-same-permissions" => preserve_perms = false,
                "keep-old-files" => keep_old = true,
                "touch" => no_mtime = true,
                "dereference" => dereference = true,
                "to-stdout" => to_stdout = true,
                "numeric-owner" => numeric_owner = true,
                "strip-components" => {
                    let raw = need_val(attached, &mut idx)?;
                    match raw.parse::<usize>() {
                        Ok(n) => strip_components = n,
                        Err(_) => {
                            return Err(usage(
                                "tar",
                                format_args!("invalid --strip-components value {}", quote(&raw)),
                            ));
                        }
                    }
                }
                "exclude" => {
                    let pat = need_val(attached, &mut idx)?;
                    excludes.push(Pattern::new(&pat, false));
                }
                _ => return Err(usage("tar", format_args!("unknown option '--{name}'"))),
            }
            continue;
        }

        let cluster = &arg[1..];
        for (at, ch) in cluster.char_indices() {
            let rest = &cluster[at + ch.len_utf8()..];
            match ch {
                'c' => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::Create);
                }
                'x' => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::Extract);
                }
                't' => {
                    if mode.is_some() {
                        return Err(usage("tar", "cannot specify more than one mode"));
                    }
                    mode = Some(TarMode::List);
                }
                'z' => gzip = true,
                'v' => verbose = true,
                'p' => preserve_perms = true,
                'k' => keep_old = true,
                'm' => no_mtime = true,
                'h' => dereference = true,
                'O' => to_stdout = true,
                'f' => {
                    if !rest.is_empty() {
                        file = Some(rest.into());
                        break;
                    }
                    let Some(val) = args.get(idx) else {
                        return Err(usage("tar", "option '-f' requires an argument"));
                    };
                    file = Some(val.clone());
                    idx += 1;
                }
                'C' => {
                    if !rest.is_empty() {
                        directory = Some(rest.into());
                        break;
                    }
                    let Some(val) = args.get(idx) else {
                        return Err(usage("tar", "option '-C' requires an argument"));
                    };
                    directory = Some(val.clone());
                    idx += 1;
                }
                _ => return Err(usage("tar", format_args!("unknown option '-{ch}'"))),
            }
        }
    }

    let Some(mode) = mode else {
        return Err(usage("tar", "you must specify one of -c, -t or -x"));
    };

    Ok(TarOpts {
        mode,
        file,
        gzip,
        verbose,
        directory,
        preserve_perms,
        keep_old,
        no_mtime,
        dereference,
        to_stdout,
        numeric_owner,
        strip_components,
        excludes,
        members,
    })
}

fn is_excluded(path_str: &str, excludes: &[Pattern]) -> bool {
    let clean = path_str.trim_matches('/');
    let base = path::file_name(clean).unwrap_or(clean);
    excludes.iter().any(|p| p.matches(clean) || p.matches(base))
}

fn matches_member_filter(entry_path: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    let clean = entry_path.trim_start_matches("./").trim_end_matches('/');
    for raw in filters {
        let f = raw.trim_start_matches("./").trim_end_matches('/');
        if clean == f {
            return true;
        }
        if clean.starts_with(f) && clean.as_bytes().get(f.len()) == Some(&b'/') {
            return true;
        }
        if Pattern::new(f, false).matches(clean) {
            return true;
        }
    }
    false
}

/// Write an octal field right-aligned with trailing NUL (or space+NUL for chksum).
fn write_octal(field: &mut [u8], value: u64) -> bool {
    let digits = field.len().saturating_sub(1);
    let max_val = if digits >= 21 {
        u64::MAX
    } else {
        (1u64 << (digits * 3)).saturating_sub(1)
    };
    if value <= max_val {
        let mut v = value;
        for slot in field[..digits].iter_mut().rev() {
            *slot = b'0' + (v & 7) as u8;
            v >>= 3;
        }
        field[digits] = 0;
        true
    } else {
        // GNU base-256 extension for values exceeding octal range.
        if field.is_empty() {
            return false;
        }
        let payload_len = field.len() - 1;
        let bytes = value.to_be_bytes();
        let n = bytes.len().min(payload_len);
        if bytes[..bytes.len() - n].iter().any(|&b| b != 0) {
            return false;
        }
        field.fill(0);
        field[0] = 0x80;
        let dst_start = field.len() - n;
        field[dst_start..].copy_from_slice(&bytes[bytes.len() - n..]);
        true
    }
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn write_str_field(field: &mut [u8], text: &str) {
    let bytes = text.as_bytes();
    let n = bytes.len().min(field.len());
    field[..n].copy_from_slice(&bytes[..n]);
}

fn finalize_checksum(header: &mut [u8; TAR_BLOCK]) {
    header[148..156].fill(b' ');
    let sum: u64 = header.iter().map(|&b| u64::from(b)).sum();
    let mut chk = [b'0'; 8];
    let mut v = sum;
    for slot in chk[..6].iter_mut().rev() {
        *slot = b'0' + (v & 7) as u8;
        v >>= 3;
    }
    chk[6] = 0;
    chk[7] = b' ';
    header[148..156].copy_from_slice(&chk);
}

fn parse_number_field(field: &[u8]) -> Option<u64> {
    if field.is_empty() {
        return Some(0);
    }
    // Base-256 positive integer extension.
    if field[0] & 0x80 != 0 {
        if field[0] & 0x40 != 0 {
            return None;
        }
        let mut acc = u64::from(field[0] & 0x7f);
        for &b in &field[1..] {
            acc = acc.checked_mul(256)?.checked_add(u64::from(b))?;
        }
        return Some(acc);
    }
    let s = core::str::from_utf8(field).ok()?;
    let trimmed = s.trim_matches(|c: char| c == '\0' || c == ' ');
    if trimmed.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(trimmed, 8).ok()
}

fn parse_str_field(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn verify_header_checksum(header: &[u8; TAR_BLOCK]) -> bool {
    let Some(expected) = parse_number_field(&header[148..156]) else {
        return false;
    };
    let mut unsigned_sum: u64 = 0;
    let mut signed_sum: i64 = 0;
    for (i, &b) in header.iter().enumerate() {
        let val = if (148..156).contains(&i) { b' ' } else { b };
        unsigned_sum += u64::from(val);
        signed_sum += i64::from(val as i8);
    }
    unsigned_sum == expected || (signed_sum >= 0 && signed_sum as u64 == expected)
}

/// Split a path into POSIX ustar `(prefix, name)` if possible without GNU extensions.
fn split_ustar_path(p: &str) -> Option<(&str, &str)> {
    if p.len() <= 100 {
        return Some(("", p));
    }
    if p.len() > 256 {
        return None;
    }
    for (idx, b) in p.bytes().enumerate() {
        if b == b'/' {
            let prefix = &p[..idx];
            let name = &p[idx + 1..];
            if !prefix.is_empty() && !name.is_empty() && prefix.len() <= 155 && name.len() <= 100 {
                return Some((prefix, name));
            }
        }
    }
    None
}

enum ArchiveOut {
    Plain(Box<dyn Write>),
    Gzip(Option<GzipWriter<Box<dyn Write>>>),
}

impl ArchiveOut {
    fn write_all_bytes(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            ArchiveOut::Plain(w) => w.write_all(data).map_err(|e| format!("{e}")),
            ArchiveOut::Gzip(Some(gz)) => gz.write_chunk(data).map_err(|e| format!("{e}")),
            ArchiveOut::Gzip(None) => Err(String::from("archive already finished")),
        }
    }

    fn finish(self) -> Result<(), String> {
        match self {
            ArchiveOut::Plain(mut w) => w.flush().map_err(|e| format!("{e}")),
            ArchiveOut::Gzip(Some(gz)) => gz.finish().map(|_| ()).map_err(|e| format!("{e}")),
            ArchiveOut::Gzip(None) => Ok(()),
        }
    }
}

struct StdoutWriter;
impl Write for StdoutWriter {
    fn write(&mut self, buf: &[u8]) -> fe_ulib::Result<usize> {
        put_now(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> fe_ulib::Result<()> {
        stdout().flush()
    }
}

fn write_gnu_long_header(out: &mut ArchiveOut, typeflag: u8, text: &str) -> Result<(), String> {
    let mut payload = Vec::with_capacity(text.len() + 1);
    payload.extend_from_slice(text.as_bytes());
    payload.push(0);
    let mut header = [0u8; TAR_BLOCK];
    write_str_field(&mut header[0..100], "././@LongLink");
    write_octal(&mut header[100..108], 0o644);
    write_octal(&mut header[108..116], 0);
    write_octal(&mut header[116..124], 0);
    write_octal(&mut header[124..136], payload.len() as u64);
    write_octal(&mut header[136..148], 0);
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar ");
    header[263..265].copy_from_slice(b" \0");
    finalize_checksum(&mut header);
    out.write_all_bytes(&header)?;
    out.write_all_bytes(&payload)?;
    let rem = payload.len() % TAR_BLOCK;
    if rem != 0 {
        let pad = [0u8; TAR_BLOCK];
        out.write_all_bytes(&pad[..TAR_BLOCK - rem])?;
    }
    Ok(())
}

fn archive_entry_path(raw: &str) -> String {
    let mut s = raw.trim_start_matches('/');
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    String::from(s)
}

#[allow(clippy::too_many_arguments)]
fn write_member(
    out: &mut ArchiveOut,
    fs_path: &str,
    rel_name: &str,
    opts: &TarOpts,
    names: &Names,
    hardlinks: &mut BTreeMap<(u32, u64), String>,
    failed: &mut bool,
) -> Result<(), String> {
    if is_excluded(rel_name, &opts.excludes) {
        return Ok(());
    }
    let meta: Metadata = if opts.dereference {
        match fs::metadata(fs_path) {
            Ok(m) => m,
            Err(e) => {
                warn!("tar", "{}: {e}", quote(fs_path));
                *failed = true;
                return Ok(());
            }
        }
    } else {
        match fs::symlink_metadata(fs_path) {
            Ok(m) => m,
            Err(e) => {
                warn!("tar", "{}: {e}", quote(fs_path));
                *failed = true;
                return Ok(());
            }
        }
    };

    let mut archive_name = archive_entry_path(rel_name);
    if archive_name.is_empty() || archive_name == "." {
        if meta.is_dir() {
            let mut entries = match list_dir("tar", fs_path, failed) {
                Ok(e) => e,
                Err(e) => {
                    warn!("tar", "{}: {e}", quote(fs_path));
                    *failed = true;
                    return Ok(());
                }
            };
            entries.sort();
            for child in entries {
                let child_fs = join(fs_path, &child);
                write_member(out, &child_fs, &child, opts, names, hardlinks, failed)?;
            }
        }
        return Ok(());
    }

    if meta.is_dir() && !archive_name.ends_with('/') {
        archive_name.push('/');
    }

    let mut typeflag = match meta.file_type().kind() {
        FileType::File => b'0',
        FileType::Dir => b'5',
        FileType::Symlink => b'2',
        FileType::Pipe => b'6',
        FileType::CharDev => b'3',
        FileType::BlockDev => b'4',
        FileType::Socket => {
            warn!("tar", "{}: socket ignored", quote(fs_path));
            return Ok(());
        }
    };

    let mut linkname = String::new();
    let mut size: u64 = 0;

    if typeflag == b'2' {
        match fs::read_link(fs_path) {
            Ok(target) => linkname = target,
            Err(e) => {
                warn!("tar", "{}: {e}", quote(fs_path));
                *failed = true;
                return Ok(());
            }
        }
    } else if typeflag == b'0' {
        let key = (meta.dev(), meta.ino());
        if meta.nlink() > 1
            && let Some(prev) = hardlinks.get(&key)
        {
            typeflag = b'1';
            linkname = prev.clone();
            size = 0;
        } else {
            if meta.nlink() > 1 {
                hardlinks.insert(key, archive_name.clone());
            }
            size = meta.len();
        }
    }

    if linkname.len() > 100 {
        write_gnu_long_header(out, b'K', &linkname)?;
    }
    let (prefix, short_name) = match split_ustar_path(&archive_name) {
        Some(pair) => pair,
        None => {
            write_gnu_long_header(out, b'L', &archive_name)?;
            ("", &archive_name[..floor_char_boundary(&archive_name, 100)])
        }
    };

    let mut header = [0u8; TAR_BLOCK];
    write_str_field(&mut header[0..100], short_name);
    write_octal(&mut header[100..108], u64::from(meta.mode() & 0o7777));
    write_octal(&mut header[108..116], u64::from(meta.uid()));
    write_octal(&mut header[116..124], u64::from(meta.gid()));
    write_octal(&mut header[124..136], size);
    let mtime_secs = meta.stat().mtime.div_euclid(1_000_000_000).max(0) as u64;
    write_octal(&mut header[136..148], mtime_secs);
    header[156] = typeflag;
    write_str_field(&mut header[157..257], &linkname);
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    if !opts.numeric_owner {
        write_str_field(&mut header[265..297], &names.user(meta.uid()));
        write_str_field(&mut header[297..329], &names.group(meta.gid()));
    }
    write_octal(&mut header[329..337], 0);
    write_octal(&mut header[337..345], 0);
    write_str_field(&mut header[345..500], prefix);
    finalize_checksum(&mut header);

    out.write_all_bytes(&header)?;

    if opts.verbose {
        let msg = format!("{archive_name}\n");
        if opts.file.as_deref().is_none_or(|f| f == "-") {
            eprint!("{msg}");
        } else {
            put(msg.as_bytes());
        }
    }

    if typeflag == b'0' && size > 0 {
        let mut f = match File::open(fs_path) {
            Ok(f) => f,
            Err(e) => {
                warn!("tar", "{}: {e}", quote(fs_path));
                *failed = true;
                // Pad expected size with zeros so the archive stream remains aligned.
                let mut left = size;
                let zeros = vec![0u8; BLOCK];
                while left > 0 {
                    let take = usize::try_from(left.min(zeros.len() as u64)).unwrap_or(BLOCK);
                    out.write_all_bytes(&zeros[..take])?;
                    left -= take as u64;
                }
                let rem = (size % TAR_BLOCK as u64) as usize;
                if rem != 0 {
                    out.write_all_bytes(&zeros[..TAR_BLOCK - rem])?;
                }
                return Ok(());
            }
        };
        let mut buf = vec![0u8; BLOCK];
        let mut remaining = size;
        while remaining > 0 {
            let want = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(BLOCK);
            match f.read(&mut buf[..want]) {
                Ok(0) => {
                    // File shrank while archiving: pad remaining bytes with zeros.
                    let zeros = vec![0u8; want];
                    out.write_all_bytes(&zeros)?;
                    remaining -= want as u64;
                    warn!("tar", "{}: file shrank while reading", quote(fs_path));
                    *failed = true;
                }
                Ok(n) => {
                    out.write_all_bytes(&buf[..n])?;
                    remaining -= n as u64;
                }
                Err(Errno::EINTR) => {}
                Err(e) => {
                    warn!("tar", "{}: {e}", quote(fs_path));
                    return Err(format!("read error on {fs_path}: {e}"));
                }
            }
        }
        let rem = (size % TAR_BLOCK as u64) as usize;
        if rem != 0 {
            let pad = [0u8; TAR_BLOCK];
            out.write_all_bytes(&pad[..TAR_BLOCK - rem])?;
        }
    }

    if meta.is_dir() {
        let mut entries = match list_dir("tar", fs_path, failed) {
            Ok(e) => e,
            Err(e) => {
                warn!("tar", "{}: {e}", quote(fs_path));
                *failed = true;
                return Ok(());
            }
        };
        entries.sort();
        for child in entries {
            let child_fs = join(fs_path, &child);
            let child_rel = join(rel_name.trim_end_matches('/'), &child);
            write_member(out, &child_fs, &child_rel, opts, names, hardlinks, failed)?;
        }
    }
    Ok(())
}

fn create_archive(opts: &TarOpts) -> i32 {
    if opts.members.is_empty() {
        return usage("tar", "cowardly refusing to create an empty archive");
    }
    let sink: Box<dyn Write> = match opts.file.as_deref() {
        None | Some("-") => Box::new(StdoutWriter),
        Some(dst) => match File::create(dst) {
            Ok(f) => Box::new(f),
            Err(e) => {
                warn!("tar", "cannot create {}: {e}", quote(dst));
                return 1;
            }
        },
    };
    let mut out = if opts.gzip {
        match GzipWriter::new(sink, 6, None, 0) {
            Ok(gz) => ArchiveOut::Gzip(Some(gz)),
            Err(e) => {
                warn!("tar", "gzip init failed: {e}");
                return 1;
            }
        }
    } else {
        ArchiveOut::Plain(sink)
    };

    let names = Names::load();
    let mut hardlinks = BTreeMap::new();
    let mut failed = false;

    for member in &opts.members {
        let fs_path = match &opts.directory {
            Some(dir) if !path::is_absolute(member) => join(dir, member),
            _ => member.clone(),
        };
        if member.starts_with('/') {
            warn!("tar", "removing leading '/' from member names");
        }
        if let Err(e) = write_member(
            &mut out,
            &fs_path,
            member,
            opts,
            &names,
            &mut hardlinks,
            &mut failed,
        ) {
            warn!("tar", "{e}");
            return 1;
        }
    }

    // Standard tar end-of-archive marker: two 512-byte zero blocks.
    let eof_blocks = [0u8; TAR_BLOCK * 2];
    if let Err(e) = out.write_all_bytes(&eof_blocks) {
        warn!("tar", "{e}");
        return 1;
    }
    if let Err(e) = out.finish() {
        warn!("tar", "{e}");
        return 1;
    }
    i32::from(failed)
}

/// Reader that yields a small peeked prefix before delegating to the underlying reader.
struct PrefixReader<R: Read> {
    prefix: Vec<u8>,
    pos: usize,
    inner: R,
}

impl<R: Read> Read for PrefixReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> fe_ulib::Result<usize> {
        if self.pos < self.prefix.len() {
            let take = (self.prefix.len() - self.pos).min(buf.len());
            buf[..take].copy_from_slice(&self.prefix[self.pos..self.pos + take]);
            self.pos += take;
            return Ok(take);
        }
        self.inner.read(buf)
    }
}

struct StdinReader;
impl Read for StdinReader {
    fn read(&mut self, buf: &mut [u8]) -> fe_ulib::Result<usize> {
        stdin().read(buf)
    }
}

enum ArchiveIn {
    Plain(Box<dyn Read>),
    Gzip(GzipReader<Box<dyn Read>>),
}

impl ArchiveIn {
    fn read_exact_or_eof(&mut self, buf: &mut [u8]) -> Result<bool, String> {
        let mut got = 0;
        while got < buf.len() {
            let res = match self {
                ArchiveIn::Plain(r) => r.read(&mut buf[got..]).map_err(|e| format!("{e}")),
                ArchiveIn::Gzip(r) => r.read_chunk(&mut buf[got..]).map_err(|e| format!("{e}")),
            };
            match res {
                Ok(0) => {
                    if got == 0 {
                        return Ok(false);
                    }
                    return Err(String::from("unexpected EOF in archive"));
                }
                Ok(n) => got += n,
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        match self {
            ArchiveIn::Plain(r) => r.read(buf).map_err(|e| format!("{e}")),
            ArchiveIn::Gzip(r) => r.read_chunk(buf).map_err(|e| format!("{e}")),
        }
    }

    fn skip_bytes(&mut self, mut count: u64) -> Result<(), String> {
        let mut scratch = vec![0u8; BLOCK];
        while count > 0 {
            let want = usize::try_from(count.min(scratch.len() as u64)).unwrap_or(BLOCK);
            let n = self.read_some(&mut scratch[..want])?;
            if n == 0 {
                return Err(String::from("unexpected EOF in archive"));
            }
            count -= n as u64;
        }
        Ok(())
    }

    fn read_limited_vec(&mut self, size: u64, max_bytes: usize) -> Result<Vec<u8>, String> {
        let len = usize::try_from(size)
            .ok()
            .filter(|&n| n <= max_bytes)
            .ok_or_else(|| String::from("extended header exceeds safe limit"))?;
        let mut data = vec![0u8; len];
        if len > 0 && !self.read_exact_or_eof(&mut data)? {
            return Err(String::from("unexpected EOF in extended header"));
        }
        let rem = (size % TAR_BLOCK as u64) as usize;
        if rem != 0 {
            self.skip_bytes((TAR_BLOCK - rem) as u64)?;
        }
        Ok(data)
    }

    fn finish_and_verify(&mut self) -> Result<(), String> {
        match self {
            ArchiveIn::Plain(_) => Ok(()),
            ArchiveIn::Gzip(r) => {
                let mut scratch = vec![0u8; BLOCK];
                loop {
                    match r.read_chunk(&mut scratch) {
                        Ok(0) => return Ok(()),
                        Ok(_) => {}
                        Err(e) => return Err(format!("{e}")),
                    }
                }
            }
        }
    }
}

fn open_archive_in(opts: &TarOpts) -> Result<ArchiveIn, String> {
    let mut raw: Box<dyn Read> = match opts.file.as_deref() {
        None | Some("-") => Box::new(StdinReader),
        Some(src) => Box::new(File::open(src).map_err(|e| format!("{}: {e}", quote(src)))?),
    };
    let mut magic = [0u8; 2];
    let mut got = 0;
    while got < 2 {
        match raw.read(&mut magic[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(Errno::EINTR) => {}
            Err(e) => return Err(format!("{e}")),
        }
    }
    let prefixed: Box<dyn Read> = Box::new(PrefixReader {
        prefix: magic[..got].to_vec(),
        pos: 0,
        inner: raw,
    });
    let is_gzip = opts.gzip || (got == 2 && magic == [0x1f, 0x8b]);
    if is_gzip {
        let gz = GzipReader::new(prefixed).map_err(|e| format!("{e}"))?;
        Ok(ArchiveIn::Gzip(gz))
    } else {
        Ok(ArchiveIn::Plain(prefixed))
    }
}

#[derive(Default, Clone)]
struct PaxAttrs {
    path: Option<String>,
    linkpath: Option<String>,
    size: Option<u64>,
    mtime: Option<i64>,
    uid: Option<u32>,
    gid: Option<u32>,
    uname: Option<String>,
    gname: Option<String>,
}

fn parse_pax_records(data: &[u8], dst: &mut PaxAttrs) -> Result<(), String> {
    let mut pos = 0;
    while pos < data.len() {
        let Some(sp) = data[pos..].iter().position(|&b| b == b' ') else {
            break;
        };
        let Ok(len_str) = core::str::from_utf8(&data[pos..pos + sp]) else {
            break;
        };
        let Ok(rec_len) = len_str.parse::<usize>() else {
            break;
        };
        if rec_len == 0 || pos.saturating_add(rec_len) > data.len() || sp + 1 >= rec_len {
            break;
        }
        let body = &data[pos + sp + 1..pos + rec_len];
        let body = body.strip_suffix(b"\n").unwrap_or(body);
        if let Ok(text) = core::str::from_utf8(body)
            && let Some((key, val)) = text.split_once('=')
        {
            match key {
                "path" => dst.path = Some(val.into()),
                "linkpath" => dst.linkpath = Some(val.into()),
                "size" => {
                    let parsed = val
                        .parse::<u64>()
                        .map_err(|_| format!("invalid PAX size value {}", quote(val)))?;
                    dst.size = Some(parsed);
                }
                "mtime" => {
                    let secs_part = val.split('.').next().unwrap_or(val);
                    dst.mtime = secs_part.parse().ok();
                }
                "uid" => dst.uid = val.parse().ok(),
                "gid" => dst.gid = val.parse().ok(),
                "uname" => dst.uname = Some(val.into()),
                "gname" => dst.gname = Some(val.into()),
                _ => {}
            }
        }
        pos += rec_len;
    }
    Ok(())
}

/// Sanitize an archive member path for extraction.
/// Returns `Ok(None)` if stripped down to empty by `--strip-components`.
/// Returns `Err(reason)` if the path attempts to escape the extraction root.
fn safe_extract_path(raw: &str, strip: usize) -> Result<Option<String>, &'static str> {
    if raw.contains('\0') {
        return Err("contains NUL byte");
    }
    if raw.starts_with('/') {
        return Err("absolute path is not allowed");
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err("path contains '..' traversal"),
            other => parts.push(other),
        }
    }
    if parts.len() <= strip {
        return Ok(None);
    }
    let kept = &parts[strip..];
    Ok(Some(kept.join("/")))
}

const MAX_SYMLINK_HOPS: usize = 40;

/// Ensure a symlink target stays within the extraction directory root, resolving any
/// existing symlink components on disk under `dest_root` with a hop limit.
fn safe_symlink_target_in_root(
    dest_root: Option<&str>,
    rel_link: &str,
    target: &str,
) -> Result<(), &'static str> {
    if target.contains('\0') {
        return Err("symlink target contains NUL byte");
    }
    if target.starts_with('/') {
        return Err("absolute symlink target escapes destination");
    }
    let rel_link_parts: Vec<&str> = rel_link
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let mut cur: Vec<String> = Vec::new();
    if let Some(parent) = path::parent(rel_link) {
        for seg in parent.split('/') {
            if !seg.is_empty() && seg != "." {
                cur.push(String::from(seg));
            }
        }
    }
    let mut pending: VecDeque<String> = target.split('/').map(String::from).collect();
    let mut hops = 0usize;

    while let Some(seg) = pending.pop_front() {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if cur.pop().is_none() {
                return Err("symlink target escapes extraction directory");
            }
            continue;
        }
        cur.push(seg);
        let is_self = cur.len() == rel_link_parts.len()
            && cur
                .iter()
                .zip(rel_link_parts.iter())
                .all(|(a, b)| a.as_str() == *b);
        if is_self {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return Err("symlink target causes symlink loop");
            }
            cur.pop();
            for s in target.split('/').rev() {
                pending.push_front(String::from(s));
            }
            continue;
        }
        if let Some(root) = dest_root {
            let mut disk = String::from(root);
            for part in &cur {
                disk = join(&disk, part);
            }
            match fs::symlink_metadata(&disk) {
                Ok(m) if m.is_symlink() => {
                    hops += 1;
                    if hops > MAX_SYMLINK_HOPS {
                        return Err("symlink target causes symlink loop");
                    }
                    let link_dest = fs::read_link(&disk)
                        .map_err(|_| "cannot inspect existing symlink target")?;
                    if link_dest.contains('\0') {
                        return Err("symlink target contains NUL byte");
                    }
                    if link_dest.starts_with('/') {
                        return Err("symlink target escapes extraction directory");
                    }
                    cur.pop();
                    for s in link_dest.split('/').rev() {
                        pending.push_front(String::from(s));
                    }
                }
                Ok(_) | Err(Errno::ENOENT | Errno::ENOTDIR) => {}
                Err(Errno::ELOOP) => return Err("symlink target causes symlink loop"),
                Err(_) => return Err("cannot inspect symlink target path"),
            }
        }
    }
    Ok(())
}

/// Track extracted symlinks and re-validate them in a fixed-point loop after
/// extraction so reverse-order chained relative symlinks cannot escape `dest_root`.
struct ExtractedSymlinks<'a> {
    dest_root: &'a str,
    entries: Vec<(String, String, String)>,
}

impl<'a> ExtractedSymlinks<'a> {
    fn new(dest_root: &'a str) -> Self {
        Self {
            dest_root,
            entries: Vec::new(),
        }
    }

    fn push(&mut self, rel: String, entry_link: String, target_path: String) {
        self.entries.push((rel, entry_link, target_path));
    }

    fn revalidate(&mut self) -> bool {
        let mut failed = false;
        loop {
            let mut removed_any = false;
            let mut surviving = Vec::with_capacity(self.entries.len());
            for (rel, entry_link, target_path) in core::mem::take(&mut self.entries) {
                let still_same_link = fs::symlink_metadata(&target_path)
                    .is_ok_and(|m| m.is_symlink())
                    && fs::read_link(&target_path).ok().as_deref() == Some(entry_link.as_str());
                if !still_same_link {
                    continue;
                }
                if let Err(reason) =
                    safe_symlink_target_in_root(Some(self.dest_root), &rel, &entry_link)
                {
                    let _ = fs::remove_file(&target_path);
                    warn!(
                        "tar",
                        "refusing unsafe symlink {} -> {}: {reason}",
                        quote(&rel),
                        quote(&entry_link)
                    );
                    failed = true;
                    removed_any = true;
                } else {
                    surviving.push((rel, entry_link, target_path));
                }
            }
            self.entries = surviving;
            if !removed_any {
                break;
            }
        }
        self.entries.clear();
        failed
    }
}

impl Drop for ExtractedSymlinks<'_> {
    fn drop(&mut self) {
        if !self.entries.is_empty() {
            let _ = self.revalidate();
        }
    }
}

/// Ensure a symlink target stays within the extraction directory root.
#[cfg(test)]
fn safe_symlink_target(rel_link: &str, target: &str) -> Result<(), &'static str> {
    safe_symlink_target_in_root(None, rel_link, target)
}

/// Walk every component (parents and leaf) of a hardlink source under `dest_root`
/// and refuse if any component is a symlink or if the leaf is a directory.
fn validate_hardlink_source(dest_root: &str, safe_orig: &str) -> Result<String, String> {
    let parts: Vec<&str> = safe_orig.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err(String::from("empty hard link source path"));
    }
    let mut cur = String::from(dest_root);
    for (idx, seg) in parts.iter().enumerate() {
        cur = join(&cur, seg);
        let meta = fs::symlink_metadata(&cur).map_err(|e| format!("{}: {e}", quote(&cur)))?;
        if meta.is_symlink() {
            return Err(format!(
                "refusing hard link through symlink {}",
                quote(&cur)
            ));
        }
        let is_leaf = idx + 1 == parts.len();
        if is_leaf {
            if meta.is_dir() {
                return Err(format!("refusing hard link to directory {}", quote(&cur)));
            }
        } else if !meta.is_dir() {
            return Err(format!("{} is not a directory", quote(&cur)));
        }
    }
    Ok(cur)
}

/// Verify that no existing parent component under `dest_root` is a symbolic link
/// and create missing parent directories safely.
fn prepare_safe_parents(dest_root: &str, rel_path: &str) -> Result<(), String> {
    let parts: Vec<&str> = rel_path.split('/').collect();
    if parts.len() <= 1 {
        return Ok(());
    }
    let mut cur = String::from(dest_root);
    for seg in &parts[..parts.len() - 1] {
        cur = join(&cur, seg);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.is_symlink() => {
                return Err(format!(
                    "refusing to traverse symlink {} during extraction",
                    quote(&cur)
                ));
            }
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(format!("{} exists and is not a directory", quote(&cur)));
            }
            Err(Errno::ENOENT) => {
                fs::create_dir(&cur).map_err(|e| format!("cannot create {}: {e}", quote(&cur)))?;
            }
            Err(e) => return Err(format!("cannot stat {}: {e}", quote(&cur))),
        }
    }
    Ok(())
}

fn read_archive(opts: &TarOpts) -> i32 {
    let mut input = match open_archive_in(opts) {
        Ok(i) => i,
        Err(e) => {
            warn!("tar", "{e}");
            return 1;
        }
    };

    let dest_root = match &opts.directory {
        Some(dir) => dir.clone(),
        None => env::current_dir().unwrap_or_else(|_| String::from(".")),
    };

    if opts.mode == TarMode::Extract && !opts.to_stdout && !fs::exists(&dest_root) {
        warn!("tar", "{}: cannot open directory", quote(&dest_root));
        return 1;
    }

    let zone = time_zone();
    let mut failed = false;
    let mut zero_blocks = 0u8;
    let mut gnu_longname: Option<String> = None;
    let mut gnu_longlink: Option<String> = None;
    let mut pax_global = PaxAttrs::default();
    let mut pax_next: Option<PaxAttrs> = None;
    // Defer directory permissions and mtimes so read-only dirs can receive files first.
    let mut deferred_dirs: Vec<(String, u32, i64)> = Vec::new();
    let mut extracted_symlinks = ExtractedSymlinks::new(&dest_root);

    loop {
        let mut header = [0u8; TAR_BLOCK];
        match input.read_exact_or_eof(&mut header) {
            Ok(false) => break,
            Ok(true) => {}
            Err(e) => {
                warn!("tar", "{e}");
                return 1;
            }
        }
        if header.iter().all(|&b| b == 0) {
            zero_blocks += 1;
            if zero_blocks >= 2 {
                if let Err(e) = input.finish_and_verify() {
                    warn!("tar", "{e}");
                    return 1;
                }
                break;
            }
            continue;
        }
        zero_blocks = 0;

        if !verify_header_checksum(&header) {
            warn!("tar", "invalid tar header checksum");
            return 1;
        }

        let typeflag = header[156];
        let raw_size = match parse_number_field(&header[124..136]) {
            Some(s) => s,
            None => {
                warn!("tar", "invalid size field in tar header");
                return 1;
            }
        };

        if typeflag == b'L' {
            match input.read_limited_vec(raw_size, 64 * 1024) {
                Ok(data) => {
                    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
                    gnu_longname = Some(String::from_utf8_lossy(&data[..end]).into_owned());
                }
                Err(e) => {
                    warn!("tar", "{e}");
                    return 1;
                }
            }
            continue;
        }
        if typeflag == b'K' {
            match input.read_limited_vec(raw_size, 64 * 1024) {
                Ok(data) => {
                    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
                    gnu_longlink = Some(String::from_utf8_lossy(&data[..end]).into_owned());
                }
                Err(e) => {
                    warn!("tar", "{e}");
                    return 1;
                }
            }
            continue;
        }
        if typeflag == b'x' {
            match input.read_limited_vec(raw_size, 256 * 1024) {
                Ok(data) => {
                    let mut attrs = pax_next.take().unwrap_or_default();
                    if let Err(e) = parse_pax_records(&data, &mut attrs) {
                        warn!("tar", "{e}");
                        return 1;
                    }
                    pax_next = Some(attrs);
                }
                Err(e) => {
                    warn!("tar", "{e}");
                    return 1;
                }
            }
            continue;
        }
        if typeflag == b'g' {
            match input.read_limited_vec(raw_size, 256 * 1024) {
                Ok(data) => {
                    if let Err(e) = parse_pax_records(&data, &mut pax_global) {
                        warn!("tar", "{e}");
                        return 1;
                    }
                }
                Err(e) => {
                    warn!("tar", "{e}");
                    return 1;
                }
            }
            continue;
        }

        let pax = pax_next.take();
        let raw_name = parse_str_field(&header[0..100]);
        let prefix = parse_str_field(&header[345..500]);
        let header_path = if !prefix.is_empty() {
            format!("{prefix}/{raw_name}")
        } else {
            raw_name
        };

        let entry_path = pax
            .as_ref()
            .and_then(|p| p.path.clone())
            .or_else(|| gnu_longname.take())
            .or_else(|| pax_global.path.clone())
            .unwrap_or(header_path);

        let entry_link = pax
            .as_ref()
            .and_then(|p| p.linkpath.clone())
            .or_else(|| gnu_longlink.take())
            .or_else(|| pax_global.linkpath.clone())
            .unwrap_or_else(|| parse_str_field(&header[157..257]));

        let size = pax
            .as_ref()
            .and_then(|p| p.size)
            .or(pax_global.size)
            .unwrap_or(raw_size);
        let mode = parse_number_field(&header[100..108]).unwrap_or(0o644) as u32 & 0o7777;
        let uid = pax
            .as_ref()
            .and_then(|p| p.uid)
            .or(pax_global.uid)
            .unwrap_or_else(|| parse_number_field(&header[108..116]).unwrap_or(0) as u32);
        let gid = pax
            .as_ref()
            .and_then(|p| p.gid)
            .or(pax_global.gid)
            .unwrap_or_else(|| parse_number_field(&header[116..124]).unwrap_or(0) as u32);
        let mtime_secs = pax
            .as_ref()
            .and_then(|p| p.mtime)
            .or(pax_global.mtime)
            .unwrap_or_else(|| parse_number_field(&header[136..148]).unwrap_or(0) as i64);
        let uname = pax
            .as_ref()
            .and_then(|p| p.uname.clone())
            .or_else(|| pax_global.uname.clone())
            .unwrap_or_else(|| parse_str_field(&header[265..297]));
        let gname = pax
            .as_ref()
            .and_then(|p| p.gname.clone())
            .or_else(|| pax_global.gname.clone())
            .unwrap_or_else(|| parse_str_field(&header[297..329]));

        let padded_data = size
            .checked_add((TAR_BLOCK as u64 - (size % TAR_BLOCK as u64)) % TAR_BLOCK as u64)
            .unwrap_or(size);

        let selected = !is_excluded(&entry_path, &opts.excludes)
            && matches_member_filter(&entry_path, &opts.members);

        if !selected {
            if padded_data > 0
                && let Err(e) = input.skip_bytes(padded_data)
            {
                warn!("tar", "{e}");
                return 1;
            }
            continue;
        }

        if opts.mode == TarMode::List {
            if opts.verbose {
                let ftype = match typeflag {
                    b'5' => FileType::Dir,
                    b'2' => FileType::Symlink,
                    b'3' => FileType::CharDev,
                    b'4' => FileType::BlockDev,
                    b'6' => FileType::Pipe,
                    _ => FileType::File,
                };
                let perms = mode_string(ftype, mode);
                let owner = if opts.numeric_owner || uname.is_empty() {
                    uid.to_string()
                } else {
                    uname
                };
                let group = if opts.numeric_owner || gname.is_empty() {
                    gid.to_string()
                } else {
                    gname
                };
                let ts =
                    local(&zone, mtime_secs.saturating_mul(1_000_000_000)).format("%Y-%m-%d %H:%M");
                let suffix = match typeflag {
                    b'2' => format!(" -> {entry_link}"),
                    b'1' => format!(" link to {entry_link}"),
                    _ => String::new(),
                };
                let line = format!("{perms} {owner}/{group} {size:8} {ts} {entry_path}{suffix}\n");
                put(line.as_bytes());
            } else {
                let line = format!("{entry_path}\n");
                put(line.as_bytes());
            }
            if padded_data > 0
                && let Err(e) = input.skip_bytes(padded_data)
            {
                warn!("tar", "{e}");
                return 1;
            }
            continue;
        }

        // Extract mode.
        let rel = match safe_extract_path(&entry_path, opts.strip_components) {
            Ok(Some(clean)) => clean,
            Ok(None) => {
                if padded_data > 0
                    && let Err(e) = input.skip_bytes(padded_data)
                {
                    warn!("tar", "{e}");
                    return 1;
                }
                continue;
            }
            Err(reason) => {
                warn!(
                    "tar",
                    "refusing unsafe path {}: {reason}",
                    quote(&entry_path)
                );
                failed = true;
                if padded_data > 0
                    && let Err(e) = input.skip_bytes(padded_data)
                {
                    warn!("tar", "{e}");
                    return 1;
                }
                continue;
            }
        };

        if opts.verbose {
            let line = format!("{rel}\n");
            if opts.to_stdout {
                eprint!("{line}");
            } else {
                put(line.as_bytes());
            }
        }

        let is_regular = typeflag == b'0' || typeflag == 0;
        if opts.to_stdout {
            if is_regular {
                let mut left = size;
                let mut buf = vec![0u8; BLOCK];
                while left > 0 {
                    let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(BLOCK);
                    let n = match input.read_some(&mut buf[..want]) {
                        Ok(0) => {
                            warn!("tar", "unexpected EOF in archive");
                            return 1;
                        }
                        Ok(n) => n,
                        Err(e) => {
                            warn!("tar", "{e}");
                            return 1;
                        }
                    };
                    if let Err(e) = put_now(&buf[..n]) {
                        warn!("tar", "write error: {e}");
                        return 1;
                    }
                    left -= n as u64;
                }
                let rem = (size % TAR_BLOCK as u64) as usize;
                if rem != 0
                    && let Err(e) = input.skip_bytes((TAR_BLOCK - rem) as u64)
                {
                    warn!("tar", "{e}");
                    return 1;
                }
            } else if padded_data > 0
                && let Err(e) = input.skip_bytes(padded_data)
            {
                warn!("tar", "{e}");
                return 1;
            }
            continue;
        }

        if let Err(e) = prepare_safe_parents(&dest_root, &rel) {
            warn!("tar", "{e}");
            failed = true;
            if padded_data > 0
                && let Err(e) = input.skip_bytes(padded_data)
            {
                warn!("tar", "{e}");
                return 1;
            }
            continue;
        }

        let target_path = join(&dest_root, &rel);
        // Never overwrite through an existing symlink at the target location.
        if let Ok(existing) = fs::symlink_metadata(&target_path)
            && existing.is_symlink()
        {
            if opts.keep_old {
                warn!("tar", "{}: file already exists", quote(&target_path));
                failed = true;
                if padded_data > 0
                    && let Err(e) = input.skip_bytes(padded_data)
                {
                    warn!("tar", "{e}");
                    return 1;
                }
                continue;
            }
            let _ = fs::remove_file(&target_path);
        }

        match typeflag {
            b'5' => {
                match fs::create_dir(&target_path) {
                    Ok(()) => {
                        deferred_dirs.push((target_path, mode, mtime_secs));
                    }
                    Err(Errno::EEXIST)
                        if fs::symlink_metadata(&target_path).is_ok_and(|m| m.is_dir()) =>
                    {
                        deferred_dirs.push((target_path, mode, mtime_secs));
                    }
                    Err(e) => {
                        warn!(
                            "tar",
                            "cannot create directory {}: {e}",
                            quote(&target_path)
                        );
                        failed = true;
                    }
                }
                if padded_data > 0
                    && let Err(e) = input.skip_bytes(padded_data)
                {
                    warn!("tar", "{e}");
                    return 1;
                }
            }
            b'0' | 0 => {
                if !opts.keep_old
                    && let Ok(existing) = fs::symlink_metadata(&target_path)
                {
                    if existing.is_dir() {
                        warn!("tar", "{}: cannot overwrite directory", quote(&target_path));
                        failed = true;
                        if padded_data > 0
                            && let Err(e) = input.skip_bytes(padded_data)
                        {
                            warn!("tar", "{e}");
                            return 1;
                        }
                        continue;
                    }
                    if let Err(e) = fs::remove_file(&target_path) {
                        warn!("tar", "{}: {e}", quote(&target_path));
                        failed = true;
                        if padded_data > 0
                            && let Err(e) = input.skip_bytes(padded_data)
                        {
                            warn!("tar", "{e}");
                            return 1;
                        }
                        continue;
                    }
                }
                let mut oo = OpenOptions::new();
                oo.write(true).create_new(true);
                let file_mode = if opts.preserve_perms {
                    mode
                } else {
                    0o644 | (mode & 0o111)
                };
                oo.mode(file_mode);
                match oo.open(&target_path) {
                    Ok(mut f) => {
                        let mut left = size;
                        let mut buf = vec![0u8; BLOCK];
                        let mut write_ok = true;
                        while left > 0 {
                            let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(BLOCK);
                            let n = match input.read_some(&mut buf[..want]) {
                                Ok(0) => {
                                    warn!("tar", "unexpected EOF in archive");
                                    return 1;
                                }
                                Ok(n) => n,
                                Err(e) => {
                                    warn!("tar", "{e}");
                                    return 1;
                                }
                            };
                            if write_ok && let Err(e) = f.write_all(&buf[..n]) {
                                warn!("tar", "{}: {e}", quote(&target_path));
                                failed = true;
                                write_ok = false;
                            }
                            left -= n as u64;
                        }
                        let rem = (size % TAR_BLOCK as u64) as usize;
                        if rem != 0
                            && let Err(e) = input.skip_bytes((TAR_BLOCK - rem) as u64)
                        {
                            warn!("tar", "{e}");
                            return 1;
                        }
                        drop(f);
                        if write_ok {
                            if opts.preserve_perms || (mode & 0o111 != 0) {
                                let _ = fs::set_permissions(
                                    &target_path,
                                    Permissions::from_mode(file_mode),
                                );
                            }
                            if !opts.no_mtime && mtime_secs > 0 {
                                let t = SystemTime::from_unix_nanos(
                                    mtime_secs.saturating_mul(1_000_000_000),
                                );
                                let _ = fs::set_times(&target_path, Some(t), Some(t));
                            }
                        }
                    }
                    Err(e) => {
                        warn!("tar", "{}: {e}", quote(&target_path));
                        failed = true;
                        if padded_data > 0
                            && let Err(e) = input.skip_bytes(padded_data)
                        {
                            warn!("tar", "{e}");
                            return 1;
                        }
                    }
                }
            }
            b'2' => {
                if let Err(reason) =
                    safe_symlink_target_in_root(Some(&dest_root), &rel, &entry_link)
                {
                    warn!(
                        "tar",
                        "refusing unsafe symlink {} -> {}: {reason}",
                        quote(&rel),
                        quote(&entry_link)
                    );
                    failed = true;
                } else {
                    if !opts.keep_old {
                        let _ = fs::remove_file(&target_path);
                    }
                    if let Err(e) = fs::symlink(&entry_link, &target_path) {
                        warn!("tar", "{}: {e}", quote(&target_path));
                        failed = true;
                    } else {
                        extracted_symlinks.push(rel, entry_link, target_path);
                    }
                }
                if padded_data > 0
                    && let Err(e) = input.skip_bytes(padded_data)
                {
                    warn!("tar", "{e}");
                    return 1;
                }
            }
            b'1' => {
                match safe_extract_path(&entry_link, opts.strip_components) {
                    Ok(Some(safe_orig)) => match validate_hardlink_source(&dest_root, &safe_orig) {
                        Ok(orig_path) => {
                            if !opts.keep_old {
                                let _ = fs::remove_file(&target_path);
                            }
                            if let Err(e) = fs::hard_link(&orig_path, &target_path) {
                                warn!("tar", "{}: {e}", quote(&target_path));
                                failed = true;
                            }
                        }
                        Err(reason) => {
                            warn!(
                                "tar",
                                "refusing unsafe hard link target {}: {reason}",
                                quote(&entry_link)
                            );
                            failed = true;
                        }
                    },
                    Ok(None) => {}
                    Err(reason) => {
                        warn!(
                            "tar",
                            "refusing unsafe hard link target {}: {reason}",
                            quote(&entry_link)
                        );
                        failed = true;
                    }
                }
                if padded_data > 0
                    && let Err(e) = input.skip_bytes(padded_data)
                {
                    warn!("tar", "{e}");
                    return 1;
                }
            }
            _ => {
                warn!(
                    "tar",
                    "skipping unsupported entry type '{}' for {}",
                    typeflag as char,
                    quote(&entry_path)
                );
                if padded_data > 0
                    && let Err(e) = input.skip_bytes(padded_data)
                {
                    warn!("tar", "{e}");
                    return 1;
                }
            }
        }
    }

    if extracted_symlinks.revalidate() {
        failed = true;
    }

    // Apply directory permissions and timestamps in reverse order (deepest first).
    for (dir, mode, mtime_secs) in deferred_dirs.into_iter().rev() {
        if opts.preserve_perms {
            let _ = fs::set_permissions(&dir, Permissions::from_mode(mode));
        }
        if !opts.no_mtime && mtime_secs > 0 {
            let t = SystemTime::from_unix_nanos(mtime_secs.saturating_mul(1_000_000_000));
            let _ = fs::set_times(&dir, Some(t), Some(t));
        }
    }

    i32::from(failed)
}

/// The `tar` command.
pub fn tar(args: &[String]) -> i32 {
    let opts = match parse_tar_args(args) {
        Ok(o) => o,
        Err(code) => return code,
    };
    match opts.mode {
        TarMode::Create => create_archive(&opts),
        TarMode::Extract | TarMode::List => read_archive(&opts),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_safety_rejects_traversal_and_absolute() {
        assert_eq!(
            safe_extract_path("a/b/c.txt", 0),
            Ok(Some("a/b/c.txt".into()))
        );
        assert_eq!(
            safe_extract_path("./dir/file", 0),
            Ok(Some("dir/file".into()))
        );
        assert_eq!(
            safe_extract_path("top/sub/file", 1),
            Ok(Some("sub/file".into()))
        );
        assert_eq!(safe_extract_path("top", 1), Ok(None));
        assert!(safe_extract_path("../escape", 0).is_err());
        assert!(safe_extract_path("a/../../escape", 0).is_err());
        assert!(safe_extract_path("/etc/passwd", 0).is_err());
        assert!(safe_extract_path("a\0b", 0).is_err());
    }

    #[test]
    fn symlink_safety_blocks_escape() {
        assert!(safe_symlink_target("a/b", "c").is_ok());
        assert!(safe_symlink_target("a/b", "../c").is_ok());
        assert!(safe_symlink_target("a/b/c", "../../d").is_ok());
        assert!(safe_symlink_target("a/b", "../../etc/passwd").is_err());
        assert!(safe_symlink_target("link", "../outside").is_err());
        assert!(safe_symlink_target("link", "/etc/passwd").is_err());
    }

    #[test]
    fn ustar_split_and_checksum() {
        let long = format!("{}/{}", "a".repeat(80), "b".repeat(50));
        let (prefix, name) = split_ustar_path(&long).unwrap();
        assert_eq!(prefix, "a".repeat(80));
        assert_eq!(name, "b".repeat(50));

        let mut hdr = [0u8; TAR_BLOCK];
        write_str_field(&mut hdr[0..100], "hello.txt");
        write_octal(&mut hdr[100..108], 0o644);
        write_octal(&mut hdr[124..136], 12345);
        finalize_checksum(&mut hdr);
        assert!(verify_header_checksum(&hdr));
        assert_eq!(parse_number_field(&hdr[124..136]), Some(12345));
    }

    #[test]
    fn pax_record_parsing() {
        let mut attrs = PaxAttrs::default();
        let rec1 = "22 path=long/name.txt\n";
        let rec2 = "16 size=1234567\n";
        let data = format!("{rec1}{rec2}");
        parse_pax_records(data.as_bytes(), &mut attrs).unwrap();
        assert_eq!(attrs.path.as_deref(), Some("long/name.txt"));
        assert_eq!(attrs.size, Some(1_234_567));

        let mut bad_attrs = PaxAttrs::default();
        let bad_rec = "36 size=999999999999999999999999999\n";
        assert!(parse_pax_records(bad_rec.as_bytes(), &mut bad_attrs).is_err());
    }

    #[test]
    fn write_octal_base256_eight_byte_field() {
        let mut field = [0u8; 8];
        assert!(write_octal(&mut field, 2_097_152));
        assert_eq!(field[0], 0x80);
        assert_eq!(parse_number_field(&field), Some(2_097_152));

        // Value exceeding 7 payload bytes must return false without panicking.
        let mut small = [0u8; 8];
        assert!(!write_octal(&mut small, 1u64 << 56));
    }

    #[test]
    fn parse_number_field_rejects_base256_overflow_and_negative() {
        // 2^64 in a 12-byte base-256 field (0x80 followed by 0, 0, 1, and eight 0x00 bytes).
        let overflow = [0x80, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(parse_number_field(&overflow), None);

        // Negative base-256 value (sign bit 0x40 set).
        let negative = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        assert_eq!(parse_number_field(&negative), None);

        // u64::MAX in a 12-byte base-256 field is valid.
        let max_valid = [
            0x80, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        ];
        assert_eq!(parse_number_field(&max_valid), Some(u64::MAX));
    }
}
