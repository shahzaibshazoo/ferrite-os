//! `gzip`, `gunzip` and `zcat`, plus streaming RFC 1952 helpers shared with `tar`.

use alloc::boxed::Box;
use alloc::vec;

use fe_ulib::fs::{self, File, OpenOptions, Permissions};
use fe_ulib::io::{stdin, stdout};
use fe_ulib::prelude::*;
use fe_ulib::time::SystemTime;
use fe_ulib::{Errno, path};
use fe_util::args::Command;
use fe_util::text::crc::Crc32;
use miniz_oxide::deflate::core::{
    CompressionStrategy, CompressorOxide, create_comp_flags_from_zip_params,
};
use miniz_oxide::deflate::stream::deflate;
use miniz_oxide::inflate::stream::{InflateState, ResetPolicy, ZeroReset, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};

use crate::util::input::{BLOCK, display_name, open, or_stdin};
use crate::util::{join, list_dir, options, put_now, quote, usage, warn};

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
const METHOD_DEFLATE: u8 = 8;
const FHCRC: u8 = 0x02;
const FEXTRA: u8 = 0x04;
const FNAME: u8 = 0x08;
const FCOMMENT: u8 = 0x10;
const FRESERVED: u8 = 0xe0;

/// Error returned while reading or writing a gzip stream.
#[derive(Debug)]
pub(crate) enum GzipError {
    Io(Errno),
    Format(&'static str),
}

impl core::fmt::Display for GzipError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            GzipError::Io(e) => write!(f, "{e}"),
            GzipError::Format(msg) => f.write_str(msg),
        }
    }
}

/// Metadata parsed from the first gzip member header.
#[derive(Clone, Debug, Default)]
pub(crate) struct GzipHeader {
    pub mtime: u32,
    pub name: Option<String>,
}

/// Streaming RFC 1952 gzip writer.
pub(crate) struct GzipWriter<W: Write> {
    inner: W,
    comp: Box<CompressorOxide>,
    crc: Crc32,
    isize: u32,
    out_buf: Vec<u8>,
    bytes_out: u64,
    finished: bool,
}

impl<W: Write> GzipWriter<W> {
    /// Create a new gzip encoder writing the RFC 1952 header immediately.
    pub(crate) fn new(
        mut inner: W,
        level: u8,
        name: Option<&str>,
        mtime: u32,
    ) -> Result<Self, GzipError> {
        let clamped = level.clamp(1, 9);
        let flags = create_comp_flags_from_zip_params(
            i32::from(clamped),
            -15,
            CompressionStrategy::Default as i32,
        );
        let mut header = Vec::with_capacity(16);
        let mut flg = 0u8;
        if let Some(n) = name
            && !n.is_empty()
        {
            flg |= FNAME;
        }
        let xfl = match clamped {
            1 => 4,
            9 => 2,
            _ => 0,
        };
        header.extend_from_slice(&GZIP_MAGIC);
        header.push(METHOD_DEFLATE);
        header.push(flg);
        header.extend_from_slice(&mtime.to_le_bytes());
        header.push(xfl);
        header.push(3); // Unix OS
        if let Some(n) = name
            && !n.is_empty()
        {
            for &b in n.as_bytes() {
                if b != 0 {
                    header.push(b);
                }
            }
            header.push(0);
        }
        inner.write_all(&header).map_err(GzipError::Io)?;
        let bytes_out = header.len() as u64;
        Ok(GzipWriter {
            inner,
            comp: Box::new(CompressorOxide::new(flags)),
            crc: Crc32::new(),
            isize: 0,
            out_buf: vec![0u8; BLOCK],
            bytes_out,
            finished: false,
        })
    }

    /// Compress a chunk of uncompressed bytes.
    pub(crate) fn write_chunk(&mut self, data: &[u8]) -> Result<(), GzipError> {
        if data.is_empty() {
            return Ok(());
        }
        self.crc.update(data);
        self.isize = self.isize.wrapping_add(data.len() as u32);
        let mut slice = data;
        while !slice.is_empty() {
            let res = deflate(&mut self.comp, slice, &mut self.out_buf, MZFlush::None);
            if res.bytes_written > 0 {
                self.inner
                    .write_all(&self.out_buf[..res.bytes_written])
                    .map_err(GzipError::Io)?;
                self.bytes_out = self.bytes_out.saturating_add(res.bytes_written as u64);
            }
            slice = &slice[res.bytes_consumed..];
            match res.status {
                Ok(_) => {
                    if res.bytes_consumed == 0 && res.bytes_written == 0 {
                        return Err(GzipError::Format("deflate made no progress"));
                    }
                }
                Err(_) => return Err(GzipError::Format("deflate stream error")),
            }
        }
        Ok(())
    }

    /// Flush the deflate stream and write the 8-byte CRC32 and ISIZE trailer.
    pub(crate) fn finish(mut self) -> Result<(W, u64), GzipError> {
        loop {
            let res = deflate(&mut self.comp, &[], &mut self.out_buf, MZFlush::Finish);
            if res.bytes_written > 0 {
                self.inner
                    .write_all(&self.out_buf[..res.bytes_written])
                    .map_err(GzipError::Io)?;
                self.bytes_out = self.bytes_out.saturating_add(res.bytes_written as u64);
            }
            match res.status {
                Ok(MZStatus::StreamEnd) => break,
                Ok(_) => {
                    if res.bytes_written == 0 {
                        return Err(GzipError::Format("deflate finish stalled"));
                    }
                }
                Err(_) => return Err(GzipError::Format("deflate finish error")),
            }
        }
        let mut trailer = [0u8; 8];
        trailer[..4].copy_from_slice(&self.crc.finish().to_le_bytes());
        trailer[4..8].copy_from_slice(&self.isize.to_le_bytes());
        self.inner.write_all(&trailer).map_err(GzipError::Io)?;
        self.inner.flush().map_err(GzipError::Io)?;
        self.bytes_out = self.bytes_out.saturating_add(8);
        self.finished = true;
        Ok((self.inner, self.bytes_out))
    }
}

impl<W: Write> Write for GzipWriter<W> {
    fn write(&mut self, buf: &[u8]) -> fe_ulib::Result<usize> {
        self.write_chunk(buf).map_err(|e| match e {
            GzipError::Io(err) => err,
            GzipError::Format(_) => Errno::EIO,
        })?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> fe_ulib::Result<()> {
        self.inner.flush()
    }
}

/// Streaming RFC 1952 gzip reader supporting concatenated members.
pub(crate) struct GzipReader<R: Read> {
    inner: R,
    state: Box<InflateState>,
    in_buf: Vec<u8>,
    in_pos: usize,
    in_len: usize,
    eof: bool,
    crc: Crc32,
    isize: u32,
    done: bool,
    first_header: GzipHeader,
    total_out: u64,
}

impl<R: Read> GzipReader<R> {
    /// Open a gzip stream and validate the first member header.
    pub(crate) fn new(inner: R) -> Result<Self, GzipError> {
        let mut reader = GzipReader {
            inner,
            state: InflateState::new_boxed(DataFormat::Raw),
            in_buf: vec![0u8; BLOCK],
            in_pos: 0,
            in_len: 0,
            eof: false,
            crc: Crc32::new(),
            isize: 0,
            done: false,
            first_header: GzipHeader::default(),
            total_out: 0,
        };
        let header = reader.read_header()?;
        reader.first_header = header;
        Ok(reader)
    }

    /// Header metadata from the first gzip member.
    pub(crate) fn header(&self) -> &GzipHeader {
        &self.first_header
    }

    fn refill(&mut self) -> Result<usize, GzipError> {
        if self.in_pos < self.in_len {
            return Ok(self.in_len - self.in_pos);
        }
        if self.eof {
            return Ok(0);
        }
        self.in_pos = 0;
        self.in_len = 0;
        loop {
            match self.inner.read(&mut self.in_buf) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(0);
                }
                Ok(n) => {
                    self.in_len = n;
                    return Ok(n);
                }
                Err(Errno::EINTR) => {}
                Err(e) => return Err(GzipError::Io(e)),
            }
        }
    }

    fn read_byte(&mut self) -> Result<Option<u8>, GzipError> {
        if self.refill()? == 0 {
            return Ok(None);
        }
        let b = self.in_buf[self.in_pos];
        self.in_pos += 1;
        Ok(Some(b))
    }

    fn read_exact_bytes(&mut self, dst: &mut [u8]) -> Result<(), GzipError> {
        let mut got = 0;
        while got < dst.len() {
            if self.refill()? == 0 {
                return Err(GzipError::Format("unexpected end of file"));
            }
            let avail = self.in_len - self.in_pos;
            let take = avail.min(dst.len() - got);
            dst[got..got + take].copy_from_slice(&self.in_buf[self.in_pos..self.in_pos + take]);
            self.in_pos += take;
            got += take;
        }
        Ok(())
    }

    fn read_header(&mut self) -> Result<GzipHeader, GzipError> {
        let mut fixed = [0u8; 10];
        self.read_exact_bytes(&mut fixed)?;
        if fixed[0] != GZIP_MAGIC[0] || fixed[1] != GZIP_MAGIC[1] {
            return Err(GzipError::Format("not in gzip format"));
        }
        if fixed[2] != METHOD_DEFLATE {
            return Err(GzipError::Format("unsupported compression method"));
        }
        let flg = fixed[3];
        if flg & FRESERVED != 0 {
            return Err(GzipError::Format("unsupported gzip flags"));
        }
        let mtime = u32::from_le_bytes([fixed[4], fixed[5], fixed[6], fixed[7]]);
        let mut hcrc = Crc32::new();
        if flg & FHCRC != 0 {
            hcrc.update(&fixed);
        }

        if flg & FEXTRA != 0 {
            let mut len_bytes = [0u8; 2];
            self.read_exact_bytes(&mut len_bytes)?;
            if flg & FHCRC != 0 {
                hcrc.update(&len_bytes);
            }
            let xlen = usize::from(u16::from_le_bytes(len_bytes));
            let mut left = xlen;
            let mut tmp = [0u8; 256];
            while left > 0 {
                let want = left.min(tmp.len());
                self.read_exact_bytes(&mut tmp[..want])?;
                if flg & FHCRC != 0 {
                    hcrc.update(&tmp[..want]);
                }
                left -= want;
            }
        }

        let mut name = None;
        if flg & FNAME != 0 {
            let mut bytes = Vec::new();
            loop {
                let b = self
                    .read_byte()?
                    .ok_or(GzipError::Format("unexpected end of file in header name"))?;
                if flg & FHCRC != 0 {
                    hcrc.update(&[b]);
                }
                if b == 0 {
                    break;
                }
                // Cap stored header name length to avoid unbounded memory use.
                if bytes.len() < 4096 {
                    bytes.push(b);
                }
            }
            if !bytes.is_empty() {
                name = Some(String::from_utf8_lossy(&bytes).into_owned());
            }
        }

        if flg & FCOMMENT != 0 {
            loop {
                let b = self.read_byte()?.ok_or(GzipError::Format(
                    "unexpected end of file in header comment",
                ))?;
                if flg & FHCRC != 0 {
                    hcrc.update(&[b]);
                }
                if b == 0 {
                    break;
                }
            }
        }

        if flg & FHCRC != 0 {
            let mut expected = [0u8; 2];
            self.read_exact_bytes(&mut expected)?;
            let want = u16::from_le_bytes(expected);
            let actual = (hcrc.finish() & 0xffff) as u16;
            if actual != want {
                return Err(GzipError::Format("header crc mismatch"));
            }
        }

        Ok(GzipHeader { mtime, name })
    }

    fn verify_trailer_and_advance(&mut self) -> Result<(), GzipError> {
        let mut trailer = [0u8; 8];
        self.read_exact_bytes(&mut trailer)?;
        let want_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        let want_isize = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
        if self.crc.finish() != want_crc {
            return Err(GzipError::Format("invalid compressed data: crc error"));
        }
        if self.isize != want_isize {
            return Err(GzipError::Format("invalid compressed data: length error"));
        }

        // Check for a concatenated gzip member.
        if self.refill()? == 0 {
            self.done = true;
            return Ok(());
        }
        // Reset state and read the next member header.
        ZeroReset.reset(&mut self.state);
        self.crc = Crc32::new();
        self.isize = 0;
        let _ = self.read_header()?;
        Ok(())
    }

    /// Read decompressed bytes into `out`. Returns 0 at end of all members.
    pub(crate) fn read_chunk(&mut self, out: &mut [u8]) -> Result<usize, GzipError> {
        if self.done || out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.done {
                return Ok(0);
            }
            let avail = self.refill()?;
            let input = &self.in_buf[self.in_pos..self.in_len];
            let flush = if avail == 0 && self.eof {
                MZFlush::Finish
            } else {
                MZFlush::None
            };
            let res = inflate(&mut self.state, input, out, flush);
            self.in_pos += res.bytes_consumed;
            if res.bytes_written > 0 {
                let produced = &out[..res.bytes_written];
                self.crc.update(produced);
                self.isize = self.isize.wrapping_add(res.bytes_written as u32);
                self.total_out = self.total_out.saturating_add(res.bytes_written as u64);
            }
            match res.status {
                Ok(MZStatus::StreamEnd) => {
                    self.verify_trailer_and_advance()?;
                    if res.bytes_written > 0 {
                        return Ok(res.bytes_written);
                    }
                }
                Ok(MZStatus::Ok | MZStatus::NeedDict) => {
                    if res.bytes_written > 0 {
                        return Ok(res.bytes_written);
                    }
                    if res.bytes_consumed == 0 {
                        if self.eof {
                            return Err(GzipError::Format("unexpected end of file"));
                        }
                        return Err(GzipError::Format("inflate made no progress"));
                    }
                }
                Err(_) => {
                    return Err(GzipError::Format(
                        "invalid compressed data: format violated",
                    ));
                }
            }
        }
    }
}

impl<R: Read> Read for GzipReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> fe_ulib::Result<usize> {
        self.read_chunk(buf).map_err(|e| match e {
            GzipError::Io(err) => err,
            GzipError::Format(_) => Errno::EINVAL,
        })
    }
}

/// Output target for `gzip` CLI operations.
enum GzOut {
    File(File),
    Stdout,
    Discard,
}

impl Write for GzOut {
    fn write(&mut self, buf: &[u8]) -> fe_ulib::Result<usize> {
        match self {
            GzOut::File(f) => f.write(buf),
            GzOut::Stdout => {
                put_now(buf)?;
                Ok(buf.len())
            }
            GzOut::Discard => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> fe_ulib::Result<()> {
        match self {
            GzOut::File(f) => f.flush(),
            GzOut::Stdout => stdout().flush(),
            GzOut::Discard => Ok(()),
        }
    }
}

struct GzOpts {
    cmd_name: &'static str,
    decompress: bool,
    to_stdout: bool,
    force: bool,
    keep: bool,
    list: bool,
    no_name: bool,
    quiet: bool,
    recursive: bool,
    test: bool,
    verbose: bool,
    level: u8,
    suffix: String,
}

fn known_suffix<'a>(name: &'a str, custom: &str) -> Option<&'a str> {
    if let Some(stem) = name.strip_suffix(custom)
        && !stem.is_empty()
    {
        return Some(stem);
    }
    for suf in [".gz", ".z", ".tgz", ".taz"] {
        if let Some(stem) = name.strip_suffix(suf)
            && !stem.is_empty()
        {
            return Some(stem);
        }
    }
    None
}

fn strip_for_decompress(name: &str, custom: &str) -> Option<String> {
    if let Some(stem) = name.strip_suffix(custom)
        && !stem.is_empty()
    {
        return Some(stem.into());
    }
    if let Some(stem) = name.strip_suffix(".tgz")
        && !stem.is_empty()
    {
        return Some(format!("{stem}.tar"));
    }
    if let Some(stem) = name.strip_suffix(".taz")
        && !stem.is_empty()
    {
        return Some(format!("{stem}.tar"));
    }
    for suf in [".gz", "-gz", ".z", "-z", "_z", ".Z"] {
        if let Some(stem) = name.strip_suffix(suf)
            && !stem.is_empty()
        {
            return Some(stem.into());
        }
    }
    None
}

fn collect_targets(
    inputs: &[String],
    recursive: bool,
    cmd_name: &str,
    failed: &mut bool,
) -> Vec<String> {
    let mut out = Vec::new();
    for item in inputs {
        if item == "-" {
            out.push(item.clone());
            continue;
        }
        if recursive {
            let mut stack = vec![item.clone()];
            while let Some(cur) = stack.pop() {
                match fs::symlink_metadata(&cur) {
                    Ok(m) if m.is_dir() => match list_dir(cmd_name, &cur, failed) {
                        Ok(mut entries) => {
                            entries.sort();
                            for entry in entries.into_iter().rev() {
                                stack.push(join(&cur, &entry));
                            }
                        }
                        Err(e) => {
                            warn!(cmd_name, "{}: {e}", quote(&cur));
                            *failed = true;
                        }
                    },
                    Ok(_) => out.push(cur),
                    Err(e) => {
                        warn!(cmd_name, "{}: {e}", quote(&cur));
                        *failed = true;
                    }
                }
            }
        } else {
            out.push(item.clone());
        }
    }
    out
}

fn open_output_file(dst: &str, opts: &GzOpts, mode: Option<u32>) -> Option<File> {
    if opts.force {
        match fs::symlink_metadata(dst) {
            Ok(meta) if meta.is_dir() => {
                if !opts.quiet {
                    warn!(opts.cmd_name, "{}: is a directory", quote(dst));
                }
                return None;
            }
            Ok(_) => {
                if let Err(e) = fs::remove_file(dst) {
                    if !opts.quiet {
                        warn!(opts.cmd_name, "{}: {e}", quote(dst));
                    }
                    return None;
                }
            }
            Err(Errno::ENOENT) => {}
            Err(e) => {
                if !opts.quiet {
                    warn!(opts.cmd_name, "{}: {e}", quote(dst));
                }
                return None;
            }
        }
    }
    let mut oo = OpenOptions::new();
    oo.write(true).create_new(true);
    if let Some(m) = mode {
        oo.mode(m);
    }
    match oo.open(dst) {
        Ok(f) => Some(f),
        Err(Errno::EEXIST) => {
            if !opts.quiet {
                warn!(opts.cmd_name, "{} already exists", quote(dst));
            }
            None
        }
        Err(e) => {
            if !opts.quiet {
                warn!(opts.cmd_name, "{}: {e}", quote(dst));
            }
            None
        }
    }
}

fn compress_one(src: &str, opts: &GzOpts) -> bool {
    let from_stdin = src == "-";
    if !from_stdin {
        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => {
                if !opts.quiet {
                    warn!(opts.cmd_name, "{}: {e}", quote(src));
                }
                return false;
            }
        };
        if meta.is_dir() {
            if !opts.quiet {
                warn!(opts.cmd_name, "{} is a directory -- ignored", quote(src));
            }
            return false;
        }
        if meta.is_symlink() && !opts.force && !opts.to_stdout {
            if !opts.quiet {
                warn!(
                    opts.cmd_name,
                    "{} is a symbolic link -- ignored",
                    quote(src)
                );
            }
            return false;
        }
        if !opts.force && !opts.to_stdout && known_suffix(src, &opts.suffix).is_some() {
            if !opts.quiet {
                warn!(
                    opts.cmd_name,
                    "{} already has {} suffix -- unchanged",
                    quote(src),
                    opts.suffix
                );
            }
            return false;
        }
    }

    let to_stdout = opts.to_stdout || from_stdin;
    if to_stdout && !opts.force && stdout().is_terminal() {
        if !opts.quiet {
            warn!(
                opts.cmd_name,
                "compressed data not written to a terminal. Use -f to force compression."
            );
        }
        return false;
    }

    let mut input = match open(src) {
        Ok(r) => r,
        Err(e) => {
            if !opts.quiet {
                warn!(opts.cmd_name, "{}: {e}", display_name(src));
            }
            return false;
        }
    };

    let src_meta = if from_stdin {
        None
    } else {
        fs::metadata(src).ok()
    };

    let dst_path = if to_stdout {
        None
    } else {
        Some(format!("{src}{}", opts.suffix))
    };

    let out = if let Some(ref dst) = dst_path {
        match open_output_file(dst, opts, src_meta.map(|m| m.mode())) {
            Some(f) => GzOut::File(f),
            None => return false,
        }
    } else {
        GzOut::Stdout
    };

    let header_name = if opts.no_name || from_stdin {
        None
    } else {
        path::file_name(src)
    };
    let header_mtime = if opts.no_name {
        0
    } else {
        src_meta
            .map(|m| {
                m.stat()
                    .mtime
                    .div_euclid(1_000_000_000)
                    .clamp(0, i64::from(u32::MAX)) as u32
            })
            .unwrap_or(0)
    };

    let mut writer = match GzipWriter::new(out, opts.level, header_name, header_mtime) {
        Ok(w) => w,
        Err(e) => {
            if !opts.quiet {
                warn!(opts.cmd_name, "{}: {e}", display_name(src));
            }
            if let Some(ref dst) = dst_path {
                let _ = fs::remove_file(dst);
            }
            return false;
        }
    };

    let mut buf = vec![0u8; BLOCK];
    let mut total_in: u64 = 0;
    loop {
        match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total_in = total_in.saturating_add(n as u64);
                if let Err(e) = writer.write_chunk(&buf[..n]) {
                    if !opts.quiet {
                        warn!(opts.cmd_name, "{}: {e}", display_name(src));
                    }
                    if let Some(ref dst) = dst_path {
                        let _ = fs::remove_file(dst);
                    }
                    return false;
                }
            }
            Err(e) => {
                if !opts.quiet {
                    warn!(opts.cmd_name, "{}: {e}", display_name(src));
                }
                if let Some(ref dst) = dst_path {
                    let _ = fs::remove_file(dst);
                }
                return false;
            }
        }
    }

    let bytes_out = match writer.finish() {
        Ok((_, n)) => n,
        Err(e) => {
            if !opts.quiet {
                warn!(opts.cmd_name, "{}: {e}", display_name(src));
            }
            if let Some(ref dst) = dst_path {
                let _ = fs::remove_file(dst);
            }
            return false;
        }
    };

    if let Some(ref dst) = dst_path {
        if let Some(m) = src_meta {
            let _ = fs::set_permissions(dst, Permissions::from_mode(m.mode()));
            let _ = fs::set_times(
                dst,
                Some(SystemTime::from_unix_nanos(m.stat().atime)),
                Some(SystemTime::from_unix_nanos(m.stat().mtime)),
            );
        }
        if !opts.keep {
            let _ = fs::remove_file(src);
        }
    }

    if opts.verbose && !opts.quiet {
        let ratio = if total_in > 0 {
            100.0 * (1.0 - (bytes_out as f64 / total_in as f64))
        } else {
            0.0
        };
        if let Some(ref dst) = dst_path {
            eprintln!("{src}:\t{ratio:5.1}% -- replaced with {dst}");
        } else {
            eprintln!("{}:\t{ratio:5.1}%", display_name(src));
        }
    }
    true
}

fn decompress_one(src: &str, opts: &GzOpts, printed_list_header: &mut bool) -> bool {
    let from_stdin = src == "-";
    let mut actual_src = String::from(src);

    if !from_stdin && fs::symlink_metadata(&actual_src).is_err() {
        // GNU gunzip/zcat tries appending the suffix when the bare name does not exist.
        let with_suf = format!("{src}{}", opts.suffix);
        if fs::symlink_metadata(&with_suf).is_ok() {
            actual_src = with_suf;
        }
    }

    let src_meta = if from_stdin {
        None
    } else {
        match fs::symlink_metadata(&actual_src) {
            Ok(m) => {
                if m.is_dir() {
                    if !opts.quiet {
                        warn!(
                            opts.cmd_name,
                            "{} is a directory -- ignored",
                            quote(&actual_src)
                        );
                    }
                    return false;
                }
                if m.is_symlink() && !opts.force && !opts.to_stdout && !opts.test && !opts.list {
                    if !opts.quiet {
                        warn!(
                            opts.cmd_name,
                            "{} is a symbolic link -- ignored",
                            quote(&actual_src)
                        );
                    }
                    return false;
                }
                fs::metadata(&actual_src).ok()
            }
            Err(e) => {
                if !opts.quiet {
                    warn!(opts.cmd_name, "{}: {e}", quote(&actual_src));
                }
                return false;
            }
        }
    };

    let to_stdout = opts.to_stdout || from_stdin;
    let dst_path = if opts.test || opts.list || to_stdout {
        None
    } else {
        match strip_for_decompress(&actual_src, &opts.suffix) {
            Some(stem) => Some(stem),
            None => {
                if !opts.quiet {
                    warn!(
                        opts.cmd_name,
                        "{}: unknown suffix -- ignored",
                        quote(&actual_src)
                    );
                }
                return false;
            }
        }
    };

    let input = match open(&actual_src) {
        Ok(r) => r,
        Err(e) => {
            if !opts.quiet {
                warn!(opts.cmd_name, "{}: {e}", display_name(&actual_src));
            }
            return false;
        }
    };

    let mut reader = match GzipReader::new(input) {
        Ok(r) => r,
        Err(e) => {
            if !opts.quiet {
                warn!(opts.cmd_name, "{}: {e}", display_name(&actual_src));
            }
            return false;
        }
    };
    let header_mtime = reader.header().mtime;
    let header_name = reader.header().name.clone();

    let mut out = if opts.test || opts.list {
        GzOut::Discard
    } else if let Some(ref dst) = dst_path {
        match open_output_file(dst, opts, src_meta.map(|m| m.mode())) {
            Some(f) => GzOut::File(f),
            None => return false,
        }
    } else {
        GzOut::Stdout
    };

    let mut buf = vec![0u8; BLOCK];
    let mut total_out: u64 = 0;
    loop {
        match reader.read_chunk(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total_out = total_out.saturating_add(n as u64);
                if let Err(e) = out.write_all(&buf[..n]) {
                    if !opts.quiet {
                        warn!(opts.cmd_name, "write error: {e}");
                    }
                    if let Some(ref dst) = dst_path {
                        let _ = fs::remove_file(dst);
                    }
                    return false;
                }
            }
            Err(e) => {
                if !opts.quiet {
                    warn!(opts.cmd_name, "{}: {e}", display_name(&actual_src));
                }
                if let Some(ref dst) = dst_path {
                    let _ = fs::remove_file(dst);
                }
                return false;
            }
        }
    }
    if let Err(e) = out.flush() {
        if !opts.quiet {
            warn!(opts.cmd_name, "write error: {e}");
        }
        if let Some(ref dst) = dst_path {
            let _ = fs::remove_file(dst);
        }
        return false;
    }

    if opts.list {
        if !*printed_list_header {
            let hdr = "         compressed        uncompressed  ratio uncompressed_name\n";
            let _ = put_now(hdr.as_bytes());
            *printed_list_header = true;
        }
        let comp_len = src_meta.map_or(0, |m| m.len());
        let ratio = if total_out > 0 {
            100.0 * (1.0 - (comp_len as f64 / total_out as f64))
        } else {
            0.0
        };
        let shown_name = header_name
            .or_else(|| strip_for_decompress(&actual_src, &opts.suffix))
            .unwrap_or_else(|| display_name(&actual_src).into());
        let line = format!("{comp_len:19} {total_out:19} {ratio:5.1}% {shown_name}\n");
        let _ = put_now(line.as_bytes());
        return true;
    }

    if let Some(ref dst) = dst_path {
        if let Some(m) = src_meta {
            let _ = fs::set_permissions(dst, Permissions::from_mode(m.mode()));
            let mtime = if !opts.no_name && header_mtime != 0 {
                i64::from(header_mtime) * 1_000_000_000
            } else {
                m.stat().mtime
            };
            let _ = fs::set_times(
                dst,
                Some(SystemTime::from_unix_nanos(m.stat().atime)),
                Some(SystemTime::from_unix_nanos(mtime)),
            );
        }
        if !opts.keep {
            let _ = fs::remove_file(&actual_src);
        }
    }

    if opts.verbose && !opts.quiet {
        if opts.test {
            eprintln!("{}:\t OK", display_name(&actual_src));
        } else if let Some(ref dst) = dst_path {
            let comp_len = src_meta.map_or(0, |m| m.len());
            let ratio = if total_out > 0 {
                100.0 * (1.0 - (comp_len as f64 / total_out as f64))
            } else {
                0.0
            };
            eprintln!("{actual_src}:\t{ratio:5.1}% -- replaced with {dst}");
        }
    }
    true
}

fn run_gzip(
    cmd_name: &'static str,
    about: &'static str,
    default_decompress: bool,
    default_stdout: bool,
    args: &[String],
) -> i32 {
    let command = Command::new(cmd_name)
        .about(about)
        .flag(
            'c',
            "stdout",
            "Write on standard output, keep original files",
        )
        .flag(
            None,
            "to-stdout",
            "Write on standard output, keep original files",
        )
        .flag('d', "decompress", "Decompress")
        .flag(None, "uncompress", "Decompress")
        .flag('f', "force", "Force overwrite of output file")
        .flag('k', "keep", "Keep input files")
        .flag('l', "list", "List compressed file contents")
        .flag(
            'n',
            "no-name",
            "Do not save or restore original name and time",
        )
        .flag('N', "name", "Save or restore original name and time")
        .flag('q', "quiet", "Suppress all warnings")
        .flag('r', "recursive", "Operate recursively on directories")
        .option('S', "suffix", "SUF", "Use suffix SUF on compressed files")
        .flag('t', "test", "Test compressed file integrity")
        .flag('v', "verbose", "Verbose mode")
        .flag('1', "fast", "Compress faster")
        .flag('2', "", "Compression level 2")
        .flag('3', "", "Compression level 3")
        .flag('4', "", "Compression level 4")
        .flag('5', "", "Compression level 5")
        .flag('6', "", "Default compression level")
        .flag('7', "", "Compression level 7")
        .flag('8', "", "Compression level 8")
        .flag('9', "best", "Compress better")
        .positional("FILE", "Files to process", 0, usize::MAX);

    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let suffix = matches.value("suffix").unwrap_or(".gz");
    if suffix.is_empty() {
        return usage(cmd_name, "suffix must not be empty");
    }

    let level = match matches.last_of(&["1", "2", "3", "4", "5", "6", "7", "8", "9"]) {
        Some("1") => 1,
        Some("2") => 2,
        Some("3") => 3,
        Some("4") => 4,
        Some("5") => 5,
        Some("6") => 6,
        Some("7") => 7,
        Some("8") => 8,
        Some("9") => 9,
        _ => 6,
    };

    let test = matches.flag("test");
    let list = matches.flag("list");
    let decompress = default_decompress
        || matches.flag("decompress")
        || matches.flag("uncompress")
        || test
        || list;
    let to_stdout = default_stdout || matches.flag("stdout") || matches.flag("to-stdout");
    let no_name = matches.last_of(&["n", "N"]) == Some("n");

    let opts = GzOpts {
        cmd_name,
        decompress,
        to_stdout,
        force: matches.flag("force"),
        keep: matches.flag("keep") || default_stdout,
        list,
        no_name,
        quiet: matches.flag("quiet"),
        recursive: matches.flag("recursive"),
        test,
        verbose: matches.flag("verbose"),
        level,
        suffix: suffix.into(),
    };

    let raw_inputs = or_stdin(matches.positionals());
    let mut failed = false;
    let targets = collect_targets(&raw_inputs, opts.recursive, cmd_name, &mut failed);
    let mut printed_list_header = false;

    for target in targets {
        let ok = if opts.decompress {
            decompress_one(&target, &opts, &mut printed_list_header)
        } else {
            compress_one(&target, &opts)
        };
        if !ok {
            failed = true;
        }
    }
    let _ = stdin();
    i32::from(failed)
}

/// The `gzip` command.
pub fn gzip(args: &[String]) -> i32 {
    run_gzip("gzip", "Compress or expand files.", false, false, args)
}

/// The `gunzip` command.
pub fn gunzip(args: &[String]) -> i32 {
    run_gzip("gunzip", "Decompress files.", true, false, args)
}

/// The `zcat` command.
pub fn zcat(args: &[String]) -> i32 {
    run_gzip(
        "zcat",
        "Decompress files to standard output.",
        true,
        true,
        args,
    )
}

/// Helper used by `file` to peek decompressed bytes from a gzip buffer.
pub(crate) fn decompress_prefix(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    struct SliceReader<'a>(&'a [u8]);
    impl Read for SliceReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> fe_ulib::Result<usize> {
            let take = self.0.len().min(buf.len());
            buf[..take].copy_from_slice(&self.0[..take]);
            self.0 = &self.0[take..];
            Ok(take)
        }
    }
    let mut reader = GzipReader::new(SliceReader(data)).ok()?;
    let mut out = Vec::new();
    let mut chunk = [0u8; 1024];
    while out.len() < limit {
        let want = (limit - out.len()).min(chunk.len());
        match reader.read_chunk(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&chunk[..n]),
            Err(_) => {
                // Returning partial prefix from truncated input is useful for `file -z`.
                break;
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemCursor<'a>(&'a [u8]);
    impl Read for MemCursor<'_> {
        fn read(&mut self, buf: &mut [u8]) -> fe_ulib::Result<usize> {
            let n = self.0.len().min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    struct MemSink(Vec<u8>);
    impl Write for MemSink {
        fn write(&mut self, buf: &[u8]) -> fe_ulib::Result<usize> {
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> fe_ulib::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn roundtrip_single_and_concatenated_members() {
        let mut sink = MemSink(Vec::new());
        let mut w = GzipWriter::new(sink, 6, Some("hello.txt"), 1_700_000_000).unwrap();
        let payload1 = b"Ferrite OS streaming gzip test! ".repeat(500);
        w.write_chunk(&payload1[..1000]).unwrap();
        w.write_chunk(&payload1[1000..]).unwrap();
        (sink, _) = w.finish().unwrap();

        let mut sink2 = MemSink(Vec::new());
        let mut w2 = GzipWriter::new(sink2, 9, None, 0).unwrap();
        let payload2 = b"Second concatenated member payload.\n";
        w2.write_chunk(payload2).unwrap();
        (sink2, _) = w2.finish().unwrap();

        let mut combined = sink.0.clone();
        combined.extend_from_slice(&sink2.0);

        let mut reader = GzipReader::new(MemCursor(&combined)).unwrap();
        assert_eq!(reader.header().name.as_deref(), Some("hello.txt"));
        assert_eq!(reader.header().mtime, 1_700_000_000);
        let mut out = Vec::new();
        let mut buf = [0u8; 257];
        loop {
            let n = reader.read_chunk(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let mut expected = payload1;
        expected.extend_from_slice(payload2);
        assert_eq!(out, expected);
    }

    #[test]
    fn detects_corrupted_crc() {
        let sink = MemSink(Vec::new());
        let mut w = GzipWriter::new(sink, 6, None, 0).unwrap();
        w.write_chunk(b"integrity check data").unwrap();
        let (mut sink, _) = w.finish().unwrap();
        let len = sink.0.len();
        sink.0[len - 6] ^= 0xff;
        let mut reader = GzipReader::new(MemCursor(&sink.0)).unwrap();
        let mut buf = [0u8; 64];
        let mut saw_err = false;
        loop {
            match reader.read_chunk(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => {
                    saw_err = true;
                    break;
                }
            }
        }
        assert!(saw_err);
    }
}
