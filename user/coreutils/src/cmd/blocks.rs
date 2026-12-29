//! `sync`, `dd`, `truncate` and `split`.

use alloc::vec;

use fe_ulib::fs::{self, File, OpenOptions};
use fe_ulib::io::{SeekFrom, stdin, stdout};
use fe_ulib::prelude::*;
use fe_ulib::time::Instant;
use fe_ulib::{Errno, Result as UResult};
use fe_util::args::Command;

use crate::util::input::{BLOCK, Input, fill, next_line, open, open_buffered};
use crate::util::{help_only, human, options, put_now, quote, size_arg, usage, warn};

/// Maximum single block size accepted by `dd` to keep memory bounded.
const DD_MAX_BLOCK: usize = 64 * 1024 * 1024;

/// The `sync` command.
pub fn sync(args: &[String]) -> i32 {
    let command = Command::new("sync")
        .about("Write cached data to persistent storage.")
        .flag('d', "data", "Sync only file data, no unneeded metadata")
        .flag(
            'f',
            "file-system",
            "Sync the file systems holding the files",
        )
        .positional("FILE", "Optional files to sync", 0, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let files = matches.positionals();
    if files.is_empty() {
        if let Err(e) = fs::sync() {
            warn!("sync", "sync failed: {e}");
            return 1;
        }
        return 0;
    }
    let data_only = matches.flag("data");
    let fs_mode = matches.flag("file-system");
    let mut failed = false;
    for path in files {
        match File::open(path) {
            Ok(file) => {
                let res = if fs_mode {
                    fs::sync()
                } else if data_only {
                    file.sync_data()
                } else {
                    file.sync_all()
                };
                if let Err(e) = res {
                    warn!("sync", "error syncing {}: {e}", quote(path));
                    failed = true;
                }
            }
            Err(e) => {
                warn!("sync", "error opening {}: {e}", quote(path));
                failed = true;
            }
        }
    }
    i32::from(failed)
}

const DD_HELP: &str = "\
Usage: dd [OPERAND]...
Copy a file, converting and formatting according to the operands.

Operands:
  if=FILE        Read from FILE instead of standard input
  of=FILE        Write to FILE instead of standard output
  bs=BYTES       Read and write up to BYTES bytes at a time
  ibs=BYTES      Read up to BYTES bytes at a time (default 512)
  obs=BYTES      Write BYTES bytes at a time (default 512)
  count=N        Copy only N input blocks
  skip=N         Skip N ibs-sized blocks at start of input
  seek=N         Skip N obs-sized blocks at start of output
  conv=CONVS     Comma separated list: notrunc, nocreat, excl, sync,
                 fsync, fdatasync, lcase, ucase, swab, noerror, sparse
  iflag=FLAGS    Comma separated list: fullblock, count_bytes, skip_bytes
  oflag=FLAGS    Comma separated list: append, seek_bytes
  status=LEVEL   none, noxfer or progress
";

/// Parse a `dd` numeric value, supporting `x` multiplication factors such as `4x512`.
fn dd_number(text: &str) -> Option<u64> {
    if text.is_empty() {
        return None;
    }
    let mut acc: u64 = 1;
    for part in text.split('x') {
        let val = size_arg(part)?;
        acc = acc.checked_mul(val)?;
    }
    Some(acc)
}

#[derive(Default)]
struct DdConv {
    notrunc: bool,
    nocreat: bool,
    excl: bool,
    sync: bool,
    fsync: bool,
    fdatasync: bool,
    lcase: bool,
    ucase: bool,
    swab: bool,
    noerror: bool,
    sparse: bool,
}

#[derive(Default)]
struct DdIFlags {
    fullblock: bool,
    count_bytes: bool,
    skip_bytes: bool,
}

#[derive(Default)]
struct DdOFlags {
    append: bool,
    seek_bytes: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DdStatus {
    Default,
    NoXfer,
    None,
}

enum DdOutput {
    File(File),
    Stdout,
}

impl DdOutput {
    fn write_all_bytes(&mut self, buf: &[u8]) -> UResult<()> {
        match self {
            DdOutput::File(f) => f.write_all(buf),
            DdOutput::Stdout => put_now(buf),
        }
    }

    fn seek_to(&mut self, offset: u64) -> UResult<u64> {
        match self {
            DdOutput::File(f) => f.seek(SeekFrom::Start(offset)),
            DdOutput::Stdout => Err(Errno::ESPIPE),
        }
    }

    fn seek_cur(&mut self, delta: i64) -> UResult<u64> {
        match self {
            DdOutput::File(f) => f.seek(SeekFrom::Current(delta)),
            DdOutput::Stdout => Err(Errno::ESPIPE),
        }
    }

    fn sync_all(&mut self) -> UResult<()> {
        match self {
            DdOutput::File(f) => f.sync_all(),
            DdOutput::Stdout => Ok(()),
        }
    }
}

fn read_one_block(input: &mut Input, buf: &mut [u8], fullblock: bool) -> UResult<usize> {
    if fullblock {
        return fill(input, buf);
    }
    loop {
        match input.read(buf) {
            Err(Errno::EINTR) => {}
            other => return other,
        }
    }
}

fn skip_input(input: &mut Input, bytes: u64) -> UResult<()> {
    if bytes == 0 {
        return Ok(());
    }
    if let Input::File(f) = input
        && f.seek(SeekFrom::Start(bytes)).is_ok()
    {
        return Ok(());
    }
    let mut rem = bytes;
    let mut scratch = vec![0u8; BLOCK];
    while rem > 0 {
        let want = usize::try_from(rem.min(scratch.len() as u64)).unwrap_or(BLOCK);
        let got = read_one_block(input, &mut scratch[..want], false)?;
        if got == 0 {
            break;
        }
        rem -= got as u64;
    }
    Ok(())
}

fn seek_output(output: &mut DdOutput, bytes: u64) -> UResult<()> {
    if bytes == 0 {
        return Ok(());
    }
    if output.seek_to(bytes).is_ok() {
        return Ok(());
    }
    let mut rem = bytes;
    let zeros = vec![0u8; BLOCK];
    while rem > 0 {
        let want = usize::try_from(rem.min(zeros.len() as u64)).unwrap_or(BLOCK);
        output.write_all_bytes(&zeros[..want])?;
        rem -= want as u64;
    }
    Ok(())
}

fn apply_transforms(data: &mut [u8], conv: &DdConv) {
    if conv.swab {
        for pair in data.as_chunks_mut::<2>().0 {
            pair.swap(0, 1);
        }
    }
    if conv.lcase {
        for b in data.iter_mut() {
            b.make_ascii_lowercase();
        }
    } else if conv.ucase {
        for b in data.iter_mut() {
            b.make_ascii_uppercase();
        }
    }
}

fn write_maybe_sparse(
    output: &mut DdOutput,
    chunk: &[u8],
    sparse: bool,
    pending_sparse: &mut bool,
) -> UResult<()> {
    if sparse
        && !chunk.is_empty()
        && chunk.iter().all(|&b| b == 0)
        && let Ok(delta) = i64::try_from(chunk.len())
        && output.seek_cur(delta).is_ok()
    {
        *pending_sparse = true;
        return Ok(());
    }
    *pending_sparse = false;
    output.write_all_bytes(chunk)
}

/// The `dd` command.
pub fn dd(args: &[String]) -> i32 {
    if help_only(args, DD_HELP) {
        return 0;
    }
    let mut in_path: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut bs: Option<usize> = None;
    let mut ibs: usize = 512;
    let mut obs: usize = 512;
    let mut count: Option<u64> = None;
    let mut skip: u64 = 0;
    let mut seek: u64 = 0;
    let mut conv = DdConv::default();
    let mut iflags = DdIFlags::default();
    let mut oflags = DdOFlags::default();
    let mut status = DdStatus::Default;

    for arg in args {
        let Some((key, val)) = arg.split_once('=') else {
            return usage("dd", format_args!("unrecognized operand {}", quote(arg)));
        };
        match key {
            "if" => in_path = Some(val.into()),
            "of" => out_path = Some(val.into()),
            "bs" => {
                let Some(n) = dd_number(val).and_then(|v| usize::try_from(v).ok()) else {
                    return usage("dd", format_args!("invalid number {}", quote(val)));
                };
                if n == 0 || n > DD_MAX_BLOCK {
                    return usage("dd", format_args!("invalid block size {}", quote(val)));
                }
                bs = Some(n);
            }
            "ibs" => {
                let Some(n) = dd_number(val).and_then(|v| usize::try_from(v).ok()) else {
                    return usage("dd", format_args!("invalid number {}", quote(val)));
                };
                if n == 0 || n > DD_MAX_BLOCK {
                    return usage("dd", format_args!("invalid block size {}", quote(val)));
                }
                ibs = n;
            }
            "obs" => {
                let Some(n) = dd_number(val).and_then(|v| usize::try_from(v).ok()) else {
                    return usage("dd", format_args!("invalid number {}", quote(val)));
                };
                if n == 0 || n > DD_MAX_BLOCK {
                    return usage("dd", format_args!("invalid block size {}", quote(val)));
                }
                obs = n;
            }
            "count" => {
                let Some(n) = dd_number(val) else {
                    return usage("dd", format_args!("invalid number {}", quote(val)));
                };
                count = Some(n);
            }
            "skip" | "iseek" => {
                let Some(n) = dd_number(val) else {
                    return usage("dd", format_args!("invalid number {}", quote(val)));
                };
                skip = n;
            }
            "seek" | "oseek" => {
                let Some(n) = dd_number(val) else {
                    return usage("dd", format_args!("invalid number {}", quote(val)));
                };
                seek = n;
            }
            "conv" => {
                for item in val.split(',') {
                    match item {
                        "notrunc" => conv.notrunc = true,
                        "nocreat" => conv.nocreat = true,
                        "excl" => conv.excl = true,
                        "sync" => conv.sync = true,
                        "fsync" => conv.fsync = true,
                        "fdatasync" => conv.fdatasync = true,
                        "lcase" => conv.lcase = true,
                        "ucase" => conv.ucase = true,
                        "swab" => conv.swab = true,
                        "noerror" => conv.noerror = true,
                        "sparse" => conv.sparse = true,
                        _ => {
                            return usage("dd", format_args!("invalid conversion {}", quote(item)));
                        }
                    }
                }
            }
            "iflag" => {
                for item in val.split(',') {
                    match item {
                        "fullblock" => iflags.fullblock = true,
                        "count_bytes" => iflags.count_bytes = true,
                        "skip_bytes" => iflags.skip_bytes = true,
                        _ => {
                            return usage("dd", format_args!("invalid input flag {}", quote(item)));
                        }
                    }
                }
            }
            "oflag" => {
                for item in val.split(',') {
                    match item {
                        "append" => oflags.append = true,
                        "seek_bytes" => oflags.seek_bytes = true,
                        _ => {
                            return usage(
                                "dd",
                                format_args!("invalid output flag {}", quote(item)),
                            );
                        }
                    }
                }
            }
            "status" => match val {
                "none" => status = DdStatus::None,
                "noxfer" => status = DdStatus::NoXfer,
                "progress" => status = DdStatus::Default,
                _ => return usage("dd", format_args!("invalid status level {}", quote(val))),
            },
            _ => return usage("dd", format_args!("unrecognized operand {}", quote(arg))),
        }
    }

    if conv.lcase && conv.ucase {
        return usage("dd", "cannot combine lcase and ucase");
    }
    if conv.excl && conv.nocreat {
        return usage("dd", "cannot combine excl and nocreat");
    }

    if let Some(b) = bs {
        ibs = b;
        obs = b;
    }
    let direct_bs = bs.is_some() && !conv.sync;

    let mut input = match in_path.as_deref() {
        Some(path) => match File::open(path) {
            Ok(f) => Input::File(f),
            Err(e) => {
                warn!("dd", "failed to open {}: {e}", quote(path));
                return 1;
            }
        },
        None => Input::Stdin,
    };

    let mut output = match out_path.as_deref() {
        Some(path) => {
            let mut opts = OpenOptions::new();
            opts.write(true);
            if oflags.append {
                opts.append(true);
            }
            if conv.excl {
                opts.create_new(true);
            } else if !conv.nocreat {
                opts.create(true);
            }
            if !conv.notrunc && !oflags.append && !conv.excl {
                opts.truncate(true);
            }
            match opts.open(path) {
                Ok(f) => DdOutput::File(f),
                Err(e) => {
                    warn!("dd", "failed to open {}: {e}", quote(path));
                    return 1;
                }
            }
        }
        None => DdOutput::Stdout,
    };

    let skip_total = if iflags.skip_bytes {
        skip
    } else {
        match skip.checked_mul(ibs as u64) {
            Some(v) => v,
            None => {
                warn!("dd", "skip offset overflow");
                return 1;
            }
        }
    };
    if let Err(e) = skip_input(&mut input, skip_total) {
        warn!("dd", "error skipping input: {e}");
        return 1;
    }

    let seek_total = if oflags.seek_bytes {
        seek
    } else {
        match seek.checked_mul(obs as u64) {
            Some(v) => v,
            None => {
                warn!("dd", "seek offset overflow");
                return 1;
            }
        }
    };
    if let Err(e) = seek_output(&mut output, seek_total) {
        warn!("dd", "error seeking output: {e}");
        return 1;
    }

    let started = Instant::now();
    let mut in_buf = vec![0u8; ibs];
    let mut out_buf: Vec<u8> = Vec::with_capacity(obs);
    let mut full_in: u64 = 0;
    let mut part_in: u64 = 0;
    let mut full_out: u64 = 0;
    let mut part_out: u64 = 0;
    let mut bytes_written: u64 = 0;
    let mut bytes_read_total: u64 = 0;
    let mut blocks_read_total: u64 = 0;
    let mut pending_sparse = false;
    let mut failed = false;

    loop {
        let to_read = if let Some(limit) = count {
            if iflags.count_bytes {
                if bytes_read_total >= limit {
                    break;
                }
                let rem = limit - bytes_read_total;
                usize::try_from(rem.min(ibs as u64)).unwrap_or(ibs)
            } else {
                if blocks_read_total >= limit {
                    break;
                }
                ibs
            }
        } else {
            ibs
        };

        let n = match read_one_block(&mut input, &mut in_buf[..to_read], iflags.fullblock) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                warn!("dd", "error reading input: {e}");
                failed = true;
                if conv.noerror {
                    blocks_read_total += 1;
                    if conv.sync {
                        in_buf[..to_read].fill(0);
                        to_read
                    } else {
                        continue;
                    }
                } else {
                    break;
                }
            }
        };

        blocks_read_total += 1;
        bytes_read_total = bytes_read_total.saturating_add(n as u64);
        if n == ibs {
            full_in += 1;
        } else {
            part_in += 1;
        }

        let effective_len = if conv.sync && n < ibs {
            in_buf[n..ibs].fill(0);
            ibs
        } else {
            n
        };

        apply_transforms(&mut in_buf[..effective_len], &conv);

        if direct_bs {
            if let Err(e) = write_maybe_sparse(
                &mut output,
                &in_buf[..effective_len],
                conv.sparse,
                &mut pending_sparse,
            ) {
                warn!("dd", "error writing output: {e}");
                failed = true;
                break;
            }
            bytes_written = bytes_written.saturating_add(effective_len as u64);
            if effective_len == obs {
                full_out += 1;
            } else {
                part_out += 1;
            }
        } else {
            let mut slice = &in_buf[..effective_len];
            while !slice.is_empty() {
                let space = obs - out_buf.len();
                let take = space.min(slice.len());
                out_buf.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                if out_buf.len() == obs {
                    if let Err(e) =
                        write_maybe_sparse(&mut output, &out_buf, conv.sparse, &mut pending_sparse)
                    {
                        warn!("dd", "error writing output: {e}");
                        failed = true;
                        break;
                    }
                    bytes_written = bytes_written.saturating_add(obs as u64);
                    full_out += 1;
                    out_buf.clear();
                }
            }
            if failed {
                break;
            }
        }
    }

    if !failed && !out_buf.is_empty() {
        if let Err(e) = write_maybe_sparse(&mut output, &out_buf, conv.sparse, &mut pending_sparse)
        {
            warn!("dd", "error writing output: {e}");
            failed = true;
        } else {
            bytes_written = bytes_written.saturating_add(out_buf.len() as u64);
            part_out += 1;
        }
    }

    // If the final write was a sparse seek, ensure the file extends to the sought length
    // without truncating a longer existing file under conv=notrunc.
    if !failed
        && pending_sparse
        && let DdOutput::File(ref mut f) = output
        && let Ok(pos) = f.seek(SeekFrom::Current(0))
    {
        let should_set_len = if conv.notrunc {
            match f.metadata() {
                Ok(meta) => pos > meta.len(),
                Err(e) => {
                    warn!("dd", "error inspecting sparse output: {e}");
                    failed = true;
                    false
                }
            }
        } else {
            true
        };
        if should_set_len && let Err(e) = f.set_len(pos) {
            warn!("dd", "error extending sparse output: {e}");
            failed = true;
        }
    }

    if !failed
        && (conv.fsync || conv.fdatasync)
        && let Err(e) = output.sync_all()
    {
        warn!("dd", "fsync failed: {e}");
        failed = true;
    }

    if status != DdStatus::None {
        let _ = stdout().flush();
        eprintln!("{full_in}+{part_in} records in");
        eprintln!("{full_out}+{part_out} records out");
        if status == DdStatus::Default {
            let elapsed = started.elapsed();
            let secs = elapsed.as_secs_f64();
            let rate = if secs > 0.0 {
                (bytes_written as f64 / secs) as u64
            } else {
                bytes_written
            };
            eprintln!(
                "{bytes_written} bytes ({}) copied, {secs:.6} s, {}/s",
                human(bytes_written),
                human(rate)
            );
        }
    }
    let _ = stdin();
    i32::from(failed)
}

/// How `truncate -s` modifies a file's size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SizeMod {
    Exact(u64),
    Add(u64),
    Sub(u64),
    AtMost(u64),
    AtLeast(u64),
    RoundDown(u64),
    RoundUp(u64),
}

fn parse_truncate_size(spec: &str, block_unit: u64) -> Option<SizeMod> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (prefix, rest) = match trimmed.as_bytes()[0] {
        b'+' => (Some('+'), &trimmed[1..]),
        b'-' => (Some('-'), &trimmed[1..]),
        b'<' => (Some('<'), &trimmed[1..]),
        b'>' => (Some('>'), &trimmed[1..]),
        b'/' => (Some('/'), &trimmed[1..]),
        b'%' => (Some('%'), &trimmed[1..]),
        _ => (None, trimmed),
    };
    let raw = size_arg(rest)?;
    let bytes = raw.checked_mul(block_unit)?;
    match prefix {
        None => Some(SizeMod::Exact(bytes)),
        Some('+') => Some(SizeMod::Add(bytes)),
        Some('-') => Some(SizeMod::Sub(bytes)),
        Some('<') => Some(SizeMod::AtMost(bytes)),
        Some('>') => Some(SizeMod::AtLeast(bytes)),
        Some('/') if bytes > 0 => Some(SizeMod::RoundDown(bytes)),
        Some('%') if bytes > 0 => Some(SizeMod::RoundUp(bytes)),
        _ => None,
    }
}

fn apply_truncate_size(current: u64, modifier: SizeMod) -> Option<u64> {
    match modifier {
        SizeMod::Exact(n) => Some(n),
        SizeMod::Add(n) => current.checked_add(n),
        SizeMod::Sub(n) => Some(current.saturating_sub(n)),
        SizeMod::AtMost(n) => Some(current.min(n)),
        SizeMod::AtLeast(n) => Some(current.max(n)),
        SizeMod::RoundDown(n) => Some((current / n) * n),
        SizeMod::RoundUp(n) => {
            let rem = current % n;
            if rem == 0 {
                Some(current)
            } else {
                current.checked_add(n - rem)
            }
        }
    }
}

/// The `truncate` command.
pub fn truncate(args: &[String]) -> i32 {
    let command = Command::new("truncate")
        .about("Shrink or extend the size of each file to the specified size.")
        .flag('c', "no-create", "Do not create any files")
        .flag('o', "io-blocks", "Treat SIZE as number of 512 byte blocks")
        .option('r', "reference", "RFILE", "Base size on RFILE")
        .option('s', "size", "SIZE", "Set or adjust the file size by SIZE")
        .positional("FILE", "Files to resize", 1, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let no_create = matches.flag("no-create");
    let block_unit = if matches.flag("io-blocks") { 512 } else { 1 };
    let ref_path = matches.value("reference");
    let size_spec = matches.value("size");

    if ref_path.is_none() && size_spec.is_none() {
        return usage("truncate", "you must specify either --size or --reference");
    }

    let ref_size = if let Some(rpath) = ref_path {
        match fs::metadata(rpath) {
            Ok(m) => Some(m.len()),
            Err(e) => {
                warn!("truncate", "cannot stat {}: {e}", quote(rpath));
                return 1;
            }
        }
    } else {
        None
    };

    let modifier = if let Some(spec) = size_spec {
        match parse_truncate_size(spec, block_unit) {
            Some(m) => {
                if ref_size.is_some() && matches!(m, SizeMod::Exact(_)) {
                    return usage(
                        "truncate",
                        "you must specify a relative --size with --reference",
                    );
                }
                Some(m)
            }
            None => return usage("truncate", format_args!("invalid size {}", quote(spec))),
        }
    } else {
        None
    };

    let mut failed = false;
    for path in matches.positionals() {
        let mut opts = OpenOptions::new();
        opts.write(true);
        if !no_create {
            opts.create(true);
        }
        let file = match opts.open(path) {
            Ok(f) => f,
            Err(Errno::ENOENT) if no_create => continue,
            Err(e) => {
                warn!("truncate", "cannot open {} for writing: {e}", quote(path));
                failed = true;
                continue;
            }
        };
        let current = match ref_size {
            Some(s) => s,
            None => match file.metadata() {
                Ok(m) => m.len(),
                Err(e) => {
                    warn!("truncate", "cannot stat {}: {e}", quote(path));
                    failed = true;
                    continue;
                }
            },
        };
        let target = match modifier {
            Some(m) => match apply_truncate_size(current, m) {
                Some(v) => v,
                None => {
                    warn!("truncate", "size overflow for {}", quote(path));
                    failed = true;
                    continue;
                }
            },
            None => current,
        };
        if let Err(e) = file.set_len(target) {
            warn!(
                "truncate",
                "failed to truncate {} at {target} bytes: {e}",
                quote(path)
            );
            failed = true;
        }
    }
    i32::from(failed)
}

#[derive(Clone, Copy)]
enum SplitAlphabet {
    Alpha,
    Numeric,
    Hex,
}

impl SplitAlphabet {
    fn radix(self) -> usize {
        match self {
            SplitAlphabet::Alpha => 26,
            SplitAlphabet::Numeric => 10,
            SplitAlphabet::Hex => 16,
        }
    }

    fn digit(self, v: usize) -> char {
        match self {
            SplitAlphabet::Alpha => (b'a' + v as u8) as char,
            SplitAlphabet::Numeric => (b'0' + v as u8) as char,
            SplitAlphabet::Hex => {
                if v < 10 {
                    (b'0' + v as u8) as char
                } else {
                    (b'a' + (v - 10) as u8) as char
                }
            }
        }
    }
}

struct SuffixGen {
    alphabet: SplitAlphabet,
    width: usize,
    next: usize,
    prefix: String,
    extra: String,
}

impl SuffixGen {
    fn next_name(&mut self) -> Option<String> {
        let radix = self.alphabet.radix();
        let mut cap: usize = 1;
        for _ in 0..self.width {
            cap = cap.saturating_mul(radix);
        }
        if self.next >= cap {
            return None;
        }
        let mut idx = self.next;
        self.next += 1;
        let mut digits = vec!['a'; self.width];
        for slot in digits.iter_mut().rev() {
            *slot = self.alphabet.digit(idx % radix);
            idx /= radix;
        }
        let mut name = String::with_capacity(self.prefix.len() + self.width + self.extra.len());
        name.push_str(&self.prefix);
        for d in digits {
            name.push(d);
        }
        name.push_str(&self.extra);
        Some(name)
    }
}

enum SplitMode {
    Lines(u64),
    Bytes(u64),
    LineBytes(u64),
    Chunks(u64),
}

fn open_piece(suffixes: &mut SuffixGen, verbose: bool) -> core::result::Result<File, i32> {
    let Some(name) = suffixes.next_name() else {
        warn!("split", "output file suffixes exhausted");
        return Err(1);
    };
    if verbose {
        eprintln!("creating file {}", quote(&name));
    }
    File::create(&name).map_err(|e| {
        warn!("split", "cannot create {}: {e}", quote(&name));
        1
    })
}

/// The `split` command.
pub fn split(args: &[String]) -> i32 {
    let command = Command::new("split")
        .about("Split a file into pieces.")
        .option(
            'a',
            "suffix-length",
            "N",
            "Generate suffixes of length N (default 2)",
        )
        .option(
            None,
            "additional-suffix",
            "SUFFIX",
            "Append an extra suffix to file names",
        )
        .option('b', "bytes", "SIZE", "Put SIZE bytes per output file")
        .option(
            'C',
            "line-bytes",
            "SIZE",
            "Put at most SIZE bytes of records per output file",
        )
        .optional_value(
            'd',
            "numeric-suffixes",
            "FROM",
            "Use numeric suffixes starting at FROM (default 0)",
        )
        .optional_value(
            'x',
            "hex-suffixes",
            "FROM",
            "Use hex suffixes starting at FROM (default 0)",
        )
        .flag(
            'e',
            "elide-empty-files",
            "Do not generate empty output files",
        )
        .option('l', "lines", "NUMBER", "Put NUMBER lines per output file")
        .option('n', "number", "CHUNKS", "Generate CHUNKS output files")
        .flag(None, "verbose", "Print a message before each output file")
        .positional("FILE", "Input file or -", 0, 1)
        .positional("PREFIX", "Output prefix (default x)", 0, 1);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let width: usize = match matches.parsed::<usize>("suffix-length") {
        Ok(Some(0)) => return usage("split", "invalid suffix length '0'"),
        Ok(Some(w)) => w,
        Ok(None) => 2,
        Err(e) => {
            eprintln!("{e}");
            return e.exit_code();
        }
    };

    let (alphabet, start) = match matches.last_of(&["d", "x"]) {
        Some("d") => {
            let from = match matches.value("numeric-suffixes") {
                Some(s) => match s.parse::<usize>() {
                    Ok(v) => v,
                    Err(_) => {
                        return usage("split", format_args!("invalid start value {}", quote(s)));
                    }
                },
                None => 0,
            };
            (SplitAlphabet::Numeric, from)
        }
        Some("x") => {
            let from = match matches.value("hex-suffixes") {
                Some(s) => match usize::from_str_radix(s, 16) {
                    Ok(v) => v,
                    Err(_) => {
                        return usage("split", format_args!("invalid start value {}", quote(s)));
                    }
                },
                None => 0,
            };
            (SplitAlphabet::Hex, from)
        }
        _ => (SplitAlphabet::Alpha, 0),
    };

    let mode_count = usize::from(matches.flag("lines"))
        + usize::from(matches.flag("bytes"))
        + usize::from(matches.flag("line-bytes"))
        + usize::from(matches.flag("number"));
    if mode_count > 1 {
        return usage("split", "cannot split in more than one way");
    }

    let mode = if let Some(v) = matches.value("lines") {
        match v.parse::<u64>() {
            Ok(n) if n > 0 => SplitMode::Lines(n),
            _ => {
                return usage(
                    "split",
                    format_args!("invalid number of lines {}", quote(v)),
                );
            }
        }
    } else if let Some(v) = matches.value("bytes") {
        match size_arg(v) {
            Some(n) if n > 0 => SplitMode::Bytes(n),
            _ => {
                return usage(
                    "split",
                    format_args!("invalid number of bytes {}", quote(v)),
                );
            }
        }
    } else if let Some(v) = matches.value("line-bytes") {
        match size_arg(v) {
            Some(n) if n > 0 => SplitMode::LineBytes(n),
            _ => {
                return usage(
                    "split",
                    format_args!("invalid number of bytes {}", quote(v)),
                );
            }
        }
    } else if let Some(v) = matches.value("number") {
        match v.parse::<u64>() {
            Ok(n) if n > 0 => SplitMode::Chunks(n),
            _ => {
                return usage(
                    "split",
                    format_args!("invalid number of chunks {}", quote(v)),
                );
            }
        }
    } else {
        SplitMode::Lines(1000)
    };

    let input_path = matches.positional(0).unwrap_or("-");
    let prefix = matches.positional(1).unwrap_or("x");
    let extra = matches.value("additional-suffix").unwrap_or("");
    let verbose = matches.flag("verbose");
    let elide_empty = matches.flag("elide-empty-files");

    let mut suffixes = SuffixGen {
        alphabet,
        width,
        next: start,
        prefix: prefix.into(),
        extra: extra.into(),
    };

    match mode {
        SplitMode::Lines(limit) => {
            let mut reader = match open_buffered(input_path) {
                Ok(r) => r,
                Err(e) => {
                    warn!("split", "cannot open {}: {e}", quote(input_path));
                    return 1;
                }
            };
            let mut line = Vec::new();
            let mut current: Option<File> = None;
            let mut lines_in_piece: u64 = 0;
            loop {
                match next_line(&mut reader, b'\n', &mut line) {
                    Ok(None) => break,
                    Ok(Some(ended)) => {
                        if current.is_none() || lines_in_piece >= limit {
                            match open_piece(&mut suffixes, verbose) {
                                Ok(f) => current = Some(f),
                                Err(code) => return code,
                            }
                            lines_in_piece = 0;
                        }
                        if let Some(ref mut f) = current {
                            if let Err(e) = f.write_all(&line) {
                                warn!("split", "write error: {e}");
                                return 1;
                            }
                            if ended && let Err(e) = f.write_all(b"\n") {
                                warn!("split", "write error: {e}");
                                return 1;
                            }
                        }
                        lines_in_piece += 1;
                    }
                    Err(e) => {
                        warn!("split", "error reading {}: {e}", quote(input_path));
                        return 1;
                    }
                }
            }
        }
        SplitMode::Bytes(limit) => {
            let mut reader = match open(input_path) {
                Ok(r) => r,
                Err(e) => {
                    warn!("split", "cannot open {}: {e}", quote(input_path));
                    return 1;
                }
            };
            let mut buf = vec![0u8; BLOCK];
            let mut current: Option<File> = None;
            let mut in_piece: u64 = 0;
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => {
                        warn!("split", "error reading {}: {e}", quote(input_path));
                        return 1;
                    }
                };
                let mut slice = &buf[..n];
                while !slice.is_empty() {
                    if current.is_none() || in_piece >= limit {
                        match open_piece(&mut suffixes, verbose) {
                            Ok(f) => current = Some(f),
                            Err(code) => return code,
                        }
                        in_piece = 0;
                    }
                    let room = limit - in_piece;
                    let take = usize::try_from(room.min(slice.len() as u64)).unwrap_or(slice.len());
                    if let Some(ref mut f) = current
                        && let Err(e) = f.write_all(&slice[..take])
                    {
                        warn!("split", "write error: {e}");
                        return 1;
                    }
                    in_piece += take as u64;
                    slice = &slice[take..];
                }
            }
        }
        SplitMode::LineBytes(limit) => {
            let mut reader = match open_buffered(input_path) {
                Ok(r) => r,
                Err(e) => {
                    warn!("split", "cannot open {}: {e}", quote(input_path));
                    return 1;
                }
            };
            let mut line = Vec::new();
            let mut current: Option<File> = None;
            let mut in_piece: u64 = 0;
            loop {
                match next_line(&mut reader, b'\n', &mut line) {
                    Ok(None) => break,
                    Ok(Some(ended)) => {
                        if ended {
                            line.push(b'\n');
                        }
                        let mut slice = line.as_slice();
                        // Start a new piece if the whole line will not fit in the current one.
                        if in_piece > 0 && in_piece.saturating_add(slice.len() as u64) > limit {
                            current = None;
                            in_piece = 0;
                        }
                        while !slice.is_empty() {
                            if current.is_none() || in_piece >= limit {
                                match open_piece(&mut suffixes, verbose) {
                                    Ok(f) => current = Some(f),
                                    Err(code) => return code,
                                }
                                in_piece = 0;
                            }
                            let room = limit - in_piece;
                            let take = usize::try_from(room.min(slice.len() as u64))
                                .unwrap_or(slice.len());
                            if let Some(ref mut f) = current
                                && let Err(e) = f.write_all(&slice[..take])
                            {
                                warn!("split", "write error: {e}");
                                return 1;
                            }
                            in_piece += take as u64;
                            slice = &slice[take..];
                        }
                    }
                    Err(e) => {
                        warn!("split", "error reading {}: {e}", quote(input_path));
                        return 1;
                    }
                }
            }
        }
        SplitMode::Chunks(chunks) => {
            let mut reader = match open(input_path) {
                Ok(r) => r,
                Err(e) => {
                    warn!("split", "cannot open {}: {e}", quote(input_path));
                    return 1;
                }
            };
            let total = match &reader {
                Input::File(f) => match f.metadata() {
                    Ok(m) if m.is_file() => Some(m.len()),
                    _ => None,
                },
                Input::Stdin => None,
            };
            let (total_len, buffered_data) = match total {
                Some(len) => (len, None),
                None => {
                    let mut data = Vec::new();
                    if let Err(e) = reader.read_to_end(&mut data) {
                        warn!("split", "error reading {}: {e}", quote(input_path));
                        return 1;
                    }
                    (data.len() as u64, Some(data))
                }
            };
            let base = total_len / chunks;
            let rem = total_len % chunks;
            let mut offset: usize = 0;
            let mut buf = vec![0u8; BLOCK];
            for idx in 0..chunks {
                // GNU split places remainder bytes in the last chunk when using `-n N`.
                let piece_len = if idx + 1 == chunks { base + rem } else { base };
                if piece_len == 0 && elide_empty {
                    continue;
                }
                let mut f = match open_piece(&mut suffixes, verbose) {
                    Ok(f) => f,
                    Err(code) => return code,
                };
                if let Some(ref data) = buffered_data {
                    let len = usize::try_from(piece_len).unwrap_or(0);
                    let end = (offset + len).min(data.len());
                    if let Err(e) = f.write_all(&data[offset..end]) {
                        warn!("split", "write error: {e}");
                        return 1;
                    }
                    offset = end;
                } else {
                    let mut left = piece_len;
                    while left > 0 {
                        let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(BLOCK);
                        let n = match reader.read(&mut buf[..want]) {
                            Ok(0) => break,
                            Ok(n) => n,
                            Err(e) => {
                                warn!("split", "error reading {}: {e}", quote(input_path));
                                return 1;
                            }
                        };
                        if let Err(e) = f.write_all(&buf[..n]) {
                            warn!("split", "write error: {e}");
                            return 1;
                        }
                        left -= n as u64;
                    }
                }
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dd_numbers_and_multipliers() {
        assert_eq!(dd_number("512"), Some(512));
        assert_eq!(dd_number("4K"), Some(4096));
        assert_eq!(dd_number("2x512"), Some(1024));
        assert_eq!(dd_number("1Mx2"), Some(2 * 1024 * 1024));
        assert_eq!(dd_number(""), None);
        assert_eq!(dd_number("bad"), None);
    }

    #[test]
    fn truncate_size_modifiers() {
        assert_eq!(parse_truncate_size("100", 1), Some(SizeMod::Exact(100)));
        assert_eq!(parse_truncate_size("+1K", 1), Some(SizeMod::Add(1024)));
        assert_eq!(parse_truncate_size("-50", 1), Some(SizeMod::Sub(50)));
        assert_eq!(parse_truncate_size("<10", 1), Some(SizeMod::AtMost(10)));
        assert_eq!(parse_truncate_size(">10", 1), Some(SizeMod::AtLeast(10)));
        assert_eq!(parse_truncate_size("/4", 1), Some(SizeMod::RoundDown(4)));
        assert_eq!(parse_truncate_size("%4", 1), Some(SizeMod::RoundUp(4)));
        assert_eq!(parse_truncate_size("/0", 1), None);

        assert_eq!(apply_truncate_size(10, SizeMod::Add(5)), Some(15));
        assert_eq!(apply_truncate_size(10, SizeMod::Sub(20)), Some(0));
        assert_eq!(apply_truncate_size(10, SizeMod::AtMost(6)), Some(6));
        assert_eq!(apply_truncate_size(10, SizeMod::AtLeast(12)), Some(12));
        assert_eq!(apply_truncate_size(10, SizeMod::RoundDown(4)), Some(8));
        assert_eq!(apply_truncate_size(10, SizeMod::RoundUp(4)), Some(12));
        assert_eq!(apply_truncate_size(12, SizeMod::RoundUp(4)), Some(12));
    }

    #[test]
    fn split_suffix_generation() {
        let mut alpha = SuffixGen {
            alphabet: SplitAlphabet::Alpha,
            width: 2,
            next: 0,
            prefix: "x".into(),
            extra: ".txt".into(),
        };
        assert_eq!(alpha.next_name().as_deref(), Some("xaa.txt"));
        assert_eq!(alpha.next_name().as_deref(), Some("xab.txt"));

        let mut num = SuffixGen {
            alphabet: SplitAlphabet::Numeric,
            width: 2,
            next: 98,
            prefix: "p".into(),
            extra: String::new(),
        };
        assert_eq!(num.next_name().as_deref(), Some("p98"));
        assert_eq!(num.next_name().as_deref(), Some("p99"));
        assert_eq!(num.next_name(), None);
    }

    #[test]
    fn dd_transforms_work() {
        let mut buf = *b"AbCd";
        let conv = DdConv {
            lcase: true,
            swab: true,
            ..Default::default()
        };
        apply_transforms(&mut buf, &conv);
        assert_eq!(&buf, b"badc");
    }
}
