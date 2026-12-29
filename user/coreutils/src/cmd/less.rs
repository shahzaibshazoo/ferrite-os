//! `less`: interactive pager with search highlighting, line numbers, follow
//! mode, ANSI SGR colour passthrough and bounded memory for multi-gigabyte files.

use alloc::collections::VecDeque;

use fe_ulib::Errno;
use fe_ulib::abi::process::SIGWINCH;
use fe_ulib::fs::{self, File};
use fe_ulib::io::{Stdin, stdin, stdout};
use fe_ulib::poll::{AsFd, POLLIN, PollFd, RawFd, poll, pollfd, wait_readable};
use fe_ulib::prelude::*;
use fe_ulib::signal;
use fe_ulib::term::{self, RawMode};
use fe_util::args::Command;
use fe_util::text::width::char_width;

use crate::util::input::{blocks, display_name, open, or_stdin};
use crate::util::pattern::{Hay, Matcher, Syntax};
use crate::util::{options, put, put_now, usage, warn};

/// Cache chunk size for seekable file paging (64 KiB).
const CACHE_CHUNK: u64 = 64 * 1024;
/// Maximum number of cached 64 KiB chunks (512 KiB total RAM cap).
const MAX_CACHED_CHUNKS: usize = 8;
/// Record one `(line_index, byte_offset)` checkpoint every 1024 lines.
const CHECKPOINT_STRIDE: u64 = 1024;
/// Cap a single displayed line slice so a 1 GB file with zero newlines never OOMs.
const MAX_LINE_BYTES: usize = 64 * 1024;
/// Incremental read chunk size for non-seekable stdin/pipe sources (8 KiB).
const STREAM_READ_CHUNK: usize = 8 * 1024;
/// Bounded sliding-window RAM cap for non-seekable streams (2 MiB).
const STREAM_MAX_BUFFER: usize = 2 * 1024 * 1024;
/// Bytes trimmed from the front of the stream buffer when exceeding `STREAM_MAX_BUFFER`.
const STREAM_TRIM_STEP: usize = 512 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseMode {
    Sensitive,
    Smart,
    AlwaysIgnore,
}

#[derive(Clone, Copy)]
struct LessOpts {
    line_numbers: bool,
    chop_long_lines: bool,
    quit_if_one_screen: bool,
    no_init: bool,
    quit_at_eof: bool,
    case_mode: CaseMode,
    start_follow: bool,
    start_line: Option<u64>,
    start_search: Option<usize>,
}

enum StreamReader {
    Stdin(Stdin),
    File(File),
}

impl StreamReader {
    fn read_chunk(&mut self, buf: &mut [u8]) -> fe_ulib::Result<usize> {
        match self {
            Self::Stdin(s) => s.read(buf),
            Self::File(f) => f.read(buf),
        }
    }
}

impl AsFd for StreamReader {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Stdin(s) => s.as_raw_fd(),
            Self::File(f) => f.as_raw_fd(),
        }
    }
}

/// A line source that never loads large regular files or unbounded pipes into memory.
enum PagerSource {
    /// Regular seekable file read on demand via `read_at` with sparse line index
    /// and an 8-block (512 KiB) LRU chunk cache.
    File {
        name: String,
        file: File,
        dev: u32,
        ino: u64,
        len: u64,
        /// Sorted `(0-based line_index, byte_offset)` checkpoints at multiples of `CHECKPOINT_STRIDE`.
        checkpoints: Vec<(u64, u64)>,
        /// Bounded LRU cache of `(aligned_chunk_offset, bytes)`.
        cache: VecDeque<(u64, Vec<u8>)>,
    },
    /// Incrementally read non-seekable stdin/pipe with a bounded sliding-window buffer.
    Stream {
        name: String,
        reader: StreamReader,
        data: Vec<u8>,
        base_offset: u64,
        base_line: u64,
        eof: bool,
    },
    /// In-memory buffer for unit tests.
    #[cfg(test)]
    Memory {
        name: String,
        data: Vec<u8>,
        /// Byte offsets of every line start (always starts with 0).
        line_starts: Vec<usize>,
    },
}

impl PagerSource {
    fn from_file(name: String, file: File) -> fe_ulib::Result<Self> {
        let meta = file.metadata()?;
        Ok(Self::File {
            name,
            file,
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            checkpoints: vec![(0, 0)],
            cache: VecDeque::with_capacity(MAX_CACHED_CHUNKS),
        })
    }

    fn from_stream(name: String, reader: StreamReader) -> Self {
        Self::Stream {
            name,
            reader,
            data: Vec::new(),
            base_offset: 0,
            base_line: 0,
            eof: false,
        }
    }

    #[cfg(test)]
    fn from_memory(name: String, data: Vec<u8>) -> Self {
        let mut line_starts = vec![0usize];
        for (i, &b) in data.iter().enumerate() {
            if b == b'\n' && i + 1 < data.len() {
                line_starts.push(i + 1);
            }
        }
        Self::Memory {
            name,
            data,
            line_starts,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::File { name, .. } | Self::Stream { name, .. } => name,
            #[cfg(test)]
            Self::Memory { name, .. } => name,
        }
    }

    fn len_bytes(&self) -> u64 {
        match self {
            Self::File { len, .. } => *len,
            Self::Stream {
                base_offset, data, ..
            } => base_offset.saturating_add(data.len() as u64),
            #[cfg(test)]
            Self::Memory { data, .. } => data.len() as u64,
        }
    }

    fn min_offset(&self) -> u64 {
        match self {
            Self::Stream { base_offset, .. } => *base_offset,
            _ => 0,
        }
    }

    fn is_stream_open(&self) -> bool {
        matches!(self, Self::Stream { eof: false, .. })
    }

    fn stream_fd(&self) -> Option<RawFd> {
        match self {
            Self::Stream {
                reader, eof: false, ..
            } => Some(reader.as_raw_fd()),
            _ => None,
        }
    }

    fn is_at_eof(&self, offset: u64) -> bool {
        match self {
            Self::File { len, .. } => offset >= *len,
            Self::Stream {
                base_offset,
                data,
                eof,
                ..
            } => *eof && offset >= base_offset.saturating_add(data.len() as u64),
            #[cfg(test)]
            Self::Memory { data, .. } => offset >= data.len() as u64,
        }
    }

    /// Trim the oldest bytes of a `Stream` source when exceeding `STREAM_MAX_BUFFER`.
    fn trim_stream_if_needed(data: &mut Vec<u8>, base_offset: &mut u64, base_line: &mut u64) {
        if data.len() <= STREAM_MAX_BUFFER {
            return;
        }
        let target_drop = (data.len() - STREAM_MAX_BUFFER).max(STREAM_TRIM_STEP);
        let drop_len = if target_drop < data.len() {
            if let Some(rel) = data[target_drop..].iter().position(|&b| b == b'\n') {
                (target_drop + rel + 1).min(data.len())
            } else {
                target_drop
            }
        } else {
            data.len()
        };
        let dropped_lines = data[..drop_len].iter().filter(|&&b| b == b'\n').count() as u64;
        data.drain(..drop_len);
        *base_offset = base_offset.saturating_add(drop_len as u64);
        *base_line = base_line.saturating_add(dropped_lines);
    }

    /// Read at most one chunk from a `Stream` source if ready within `timeout`.
    /// Returns `true` if any new bytes were appended.
    fn stream_poll_read(&mut self, timeout: Option<Duration>) -> bool {
        let Self::Stream {
            reader,
            data,
            base_offset,
            base_line,
            eof,
            ..
        } = self
        else {
            return false;
        };
        if *eof {
            return false;
        }
        match wait_readable(reader, timeout) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(Errno::EINTR) => return false,
            Err(_) => {
                *eof = true;
                return false;
            }
        }
        let mut chunk = [0u8; STREAM_READ_CHUNK];
        match reader.read_chunk(&mut chunk) {
            Ok(0) => {
                *eof = true;
                false
            }
            Ok(n) => {
                data.extend_from_slice(&chunk[..n]);
                Self::trim_stream_if_needed(data, base_offset, base_line);
                true
            }
            Err(Errno::EINTR | Errno::EAGAIN) => false,
            Err(_) => {
                *eof = true;
                false
            }
        }
    }

    /// Ensure enough data is buffered from a `Stream` source to render `rows_needed` lines
    /// starting at `top_offset`, without blocking on an open pipe once data has started arriving.
    fn prefetch_screen(&mut self, top_offset: u64, rows_needed: usize) {
        if !matches!(self, Self::Stream { eof: false, .. }) {
            return;
        }
        let want_lines = rows_needed.saturating_add(2);
        let max_ahead = (want_lines * 128).max(STREAM_READ_CHUNK);
        let mut did_read = false;
        for _ in 0..8 {
            let (buffered_lines, buffered_ahead, is_eof) = match self {
                Self::Stream {
                    data,
                    base_offset,
                    eof,
                    ..
                } => {
                    let rel = top_offset.saturating_sub(*base_offset) as usize;
                    let slice = if rel < data.len() { &data[rel..] } else { &[] };
                    let lines = slice.iter().filter(|&&b| b == b'\n').count();
                    (lines, slice.len(), *eof)
                }
                _ => return,
            };
            if is_eof || buffered_lines >= want_lines || buffered_ahead >= max_ahead {
                break;
            }
            // Wait briefly only when we have zero bytes after `top_offset` and haven't read yet.
            let timeout = if !did_read && buffered_ahead == 0 {
                Some(Duration::from_millis(50))
            } else {
                Some(Duration::from_millis(0))
            };
            if !self.stream_poll_read(timeout) {
                break;
            }
            did_read = true;
        }
    }

    /// Refresh file length/inode or pull new pipe bytes for follow mode.
    /// Returns `true` if new data arrived, the file shrank, or the inode changed.
    fn refresh(&mut self) -> bool {
        match self {
            Self::Stream { .. } => {
                let mut got_any = false;
                for _ in 0..8 {
                    if self.stream_poll_read(Some(Duration::from_millis(0))) {
                        got_any = true;
                    } else {
                        break;
                    }
                }
                got_any
            }
            Self::File {
                name,
                file,
                dev,
                ino,
                len,
                checkpoints,
                cache,
            } => {
                // Detect inode replacement (log rotation): reopen and invalidate all state.
                if let Ok(path_meta) = fs::metadata(name)
                    && (path_meta.dev(), path_meta.ino()) != (*dev, *ino)
                    && let Ok(new_file) = File::open(name)
                    && let Ok(new_meta) = new_file.metadata()
                {
                    *file = new_file;
                    *dev = new_meta.dev();
                    *ino = new_meta.ino();
                    *len = new_meta.len();
                    cache.clear();
                    checkpoints.clear();
                    checkpoints.push((0, 0));
                    return true;
                }

                let Ok(meta) = file.metadata() else {
                    return false;
                };
                let new_len = meta.len();
                if new_len == *len {
                    return false;
                }
                if new_len < *len {
                    // File truncated: clear the entire LRU cache and reset checkpoints so stale
                    // chunks below `old_tail_chunk` are never served.
                    cache.clear();
                    checkpoints.clear();
                    checkpoints.push((0, 0));
                } else {
                    // File grew: invalidate only the old tail chunk so newly appended bytes appear.
                    let old_tail_chunk = (*len / CACHE_CHUNK) * CACHE_CHUNK;
                    cache.retain(|(off, _)| *off < old_tail_chunk);
                }
                *len = new_len;
                true
            }
            #[cfg(test)]
            Self::Memory { .. } => false,
        }
    }

    /// Read a cached 64 KiB chunk starting at `chunk_off` (aligned to `CACHE_CHUNK`).
    fn read_chunk(&mut self, chunk_off: u64) -> fe_ulib::Result<&[u8]> {
        let Self::File {
            file, len, cache, ..
        } = self
        else {
            return Ok(&[]);
        };
        if let Some(pos) = cache.iter().position(|(o, _)| *o == chunk_off) {
            if pos != cache.len() - 1
                && let Some(item) = cache.remove(pos)
            {
                cache.push_back(item);
            }
            return Ok(&cache[cache.len() - 1].1);
        }
        let avail = len.saturating_sub(chunk_off).min(CACHE_CHUNK);
        let want = usize::try_from(avail).unwrap_or(CACHE_CHUNK as usize);
        let mut buf = vec![0u8; want];
        let mut got = 0usize;
        while got < want {
            match file.read_at(&mut buf[got..], chunk_off + got as u64) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
        buf.truncate(got);
        if cache.len() >= MAX_CACHED_CHUNKS {
            cache.pop_front();
        }
        cache.push_back((chunk_off, buf));
        Ok(&cache[cache.len() - 1].1)
    }

    /// Read one line starting at byte offset `offset`.
    /// Returns `(line_bytes_without_newline, next_offset, reached_eof)`.
    fn read_line_at(&mut self, offset: u64) -> fe_ulib::Result<(Vec<u8>, u64, bool)> {
        match self {
            Self::Stream { .. } => {
                // Pull incrementally if we don't yet have a newline after `offset`.
                loop {
                    let need_more = match self {
                        Self::Stream {
                            data,
                            base_offset,
                            eof,
                            ..
                        } => {
                            if *eof {
                                false
                            } else {
                                let eff = offset.max(*base_offset);
                                let start = (eff - *base_offset) as usize;
                                if start >= data.len() {
                                    true
                                } else {
                                    let max_end = (start + MAX_LINE_BYTES).min(data.len());
                                    max_end - start < MAX_LINE_BYTES
                                        && !data[start..max_end].contains(&b'\n')
                                }
                            }
                        }
                        _ => false,
                    };
                    if !need_more || !self.stream_poll_read(Some(Duration::from_millis(0))) {
                        break;
                    }
                }
                let Self::Stream {
                    data,
                    base_offset,
                    eof,
                    ..
                } = self
                else {
                    return Ok((Vec::new(), offset, true));
                };
                let eff = offset.max(*base_offset);
                let start = usize::try_from(eff - *base_offset)
                    .unwrap_or(data.len())
                    .min(data.len());
                let total_end = base_offset.saturating_add(data.len() as u64);
                if start >= data.len() {
                    return Ok((Vec::new(), total_end, *eof));
                }
                let max_end = (start + MAX_LINE_BYTES).min(data.len());
                if let Some(rel) = data[start..max_end].iter().position(|&b| b == b'\n') {
                    let end = start + rel;
                    let next = base_offset.saturating_add((end + 1) as u64);
                    Ok((data[start..end].to_vec(), next, *eof && next >= total_end))
                } else {
                    let next = base_offset.saturating_add(max_end as u64);
                    Ok((
                        data[start..max_end].to_vec(),
                        next,
                        *eof && next >= total_end,
                    ))
                }
            }
            #[cfg(test)]
            Self::Memory { data, .. } => {
                let start = usize::try_from(offset)
                    .unwrap_or(data.len())
                    .min(data.len());
                if start >= data.len() {
                    return Ok((Vec::new(), data.len() as u64, true));
                }
                let max_end = (start + MAX_LINE_BYTES).min(data.len());
                if let Some(rel) = data[start..max_end].iter().position(|&b| b == b'\n') {
                    let end = start + rel;
                    let next = (end + 1) as u64;
                    Ok((data[start..end].to_vec(), next, next >= data.len() as u64))
                } else {
                    Ok((
                        data[start..max_end].to_vec(),
                        max_end as u64,
                        max_end >= data.len(),
                    ))
                }
            }
            Self::File { len, .. } => {
                let file_len = *len;
                if offset >= file_len {
                    return Ok((Vec::new(), file_len, true));
                }
                let mut out = Vec::new();
                let mut cur = offset;
                while cur < file_len && out.len() < MAX_LINE_BYTES {
                    let chunk_off = (cur / CACHE_CHUNK) * CACHE_CHUNK;
                    let in_chunk = (cur - chunk_off) as usize;
                    let chunk = self.read_chunk(chunk_off)?;
                    if in_chunk >= chunk.len() {
                        break;
                    }
                    let slice = &chunk[in_chunk..];
                    let cap = MAX_LINE_BYTES - out.len();
                    let take_slice = &slice[..slice.len().min(cap)];
                    if let Some(rel) = take_slice.iter().position(|&b| b == b'\n') {
                        out.extend_from_slice(&take_slice[..rel]);
                        let next = cur + rel as u64 + 1;
                        return Ok((out, next, next >= file_len));
                    }
                    out.extend_from_slice(take_slice);
                    cur += take_slice.len() as u64;
                }
                Ok((out, cur, cur >= file_len))
            }
        }
    }

    /// Find the starting offset of the line immediately before `offset`.
    fn prev_line_offset(&mut self, offset: u64) -> fe_ulib::Result<u64> {
        if offset == 0 {
            return Ok(0);
        }
        match self {
            Self::Stream {
                data, base_offset, ..
            } => {
                if offset <= *base_offset {
                    return Ok(*base_offset);
                }
                let end = usize::try_from(offset - *base_offset)
                    .unwrap_or(data.len())
                    .min(data.len());
                let mut search_end = end;
                if search_end > 0 && data[search_end - 1] == b'\n' {
                    search_end -= 1;
                }
                let floor = search_end.saturating_sub(MAX_LINE_BYTES);
                if let Some(rel) = data[floor..search_end].iter().rposition(|&b| b == b'\n') {
                    Ok(base_offset.saturating_add((floor + rel + 1) as u64))
                } else {
                    Ok(base_offset.saturating_add(floor as u64))
                }
            }
            #[cfg(test)]
            Self::Memory { data, .. } => {
                let end = usize::try_from(offset)
                    .unwrap_or(data.len())
                    .min(data.len());
                let mut search_end = end;
                if search_end > 0 && data[search_end - 1] == b'\n' {
                    search_end -= 1;
                }
                let floor = search_end.saturating_sub(MAX_LINE_BYTES);
                if let Some(rel) = data[floor..search_end].iter().rposition(|&b| b == b'\n') {
                    Ok((floor + rel + 1) as u64)
                } else {
                    Ok(floor as u64)
                }
            }
            Self::File { .. } => {
                // Step back one byte to skip the newline terminating the previous line.
                let mut pos = offset.saturating_sub(1);
                let floor = pos.saturating_sub(MAX_LINE_BYTES as u64);
                while pos > floor {
                    let chunk_off = ((pos - 1) / CACHE_CHUNK) * CACHE_CHUNK;
                    let start = chunk_off.max(floor);
                    let end_in_chunk = (pos - chunk_off) as usize;
                    let start_in_chunk = (start - chunk_off) as usize;
                    let chunk = self.read_chunk(chunk_off)?;
                    let hi = end_in_chunk.min(chunk.len());
                    if hi > start_in_chunk
                        && let Some(rel) =
                            chunk[start_in_chunk..hi].iter().rposition(|&b| b == b'\n')
                    {
                        return Ok(start + rel as u64 + 1);
                    }
                    pos = start;
                }
                Ok(floor)
            }
        }
    }

    /// Compute the byte offset of 0-based `target_line`, lazily populating checkpoints.
    /// Returns `(offset, actual_line_index)`.
    fn offset_of_line(&mut self, target_line: u64) -> fe_ulib::Result<(u64, u64)> {
        match self {
            Self::Stream { .. } => loop {
                let (cur_line, cur_off, is_eof) = match self {
                    Self::Stream {
                        data,
                        base_offset,
                        base_line,
                        eof,
                        ..
                    } => {
                        if target_line <= *base_line {
                            return Ok((*base_offset, *base_line));
                        }
                        let mut line = *base_line;
                        for (i, &b) in data.iter().enumerate() {
                            if b == b'\n' {
                                line += 1;
                                if line == target_line {
                                    let next_off = base_offset.saturating_add((i + 1) as u64);
                                    return Ok((next_off, line));
                                }
                            }
                        }
                        (line, base_offset.saturating_add(data.len() as u64), *eof)
                    }
                    _ => return Ok((0, 0)),
                };
                if is_eof || !self.stream_poll_read(Some(Duration::from_millis(0))) {
                    return Ok((cur_off, cur_line));
                }
            },
            #[cfg(test)]
            Self::Memory {
                data, line_starts, ..
            } => {
                if data.is_empty() {
                    return Ok((0, 0));
                }
                let idx = usize::try_from(target_line)
                    .unwrap_or(line_starts.len() - 1)
                    .min(line_starts.len() - 1);
                Ok((line_starts[idx] as u64, idx as u64))
            }
            Self::File {
                len, checkpoints, ..
            } => {
                let file_len = *len;
                let cp_idx = checkpoints
                    .partition_point(|&(l, _)| l <= target_line)
                    .saturating_sub(1);
                let (mut cur_line, mut cur_off) = checkpoints[cp_idx];
                while cur_line < target_line && cur_off < file_len {
                    let chunk_off = (cur_off / CACHE_CHUNK) * CACHE_CHUNK;
                    let in_chunk = (cur_off - chunk_off) as usize;
                    let mut new_cps = Vec::new();
                    let mut scanned = 0usize;
                    let mut found = false;
                    {
                        let chunk = self.read_chunk(chunk_off)?;
                        if in_chunk >= chunk.len() {
                            break;
                        }
                        let slice = &chunk[in_chunk..];
                        for (i, &b) in slice.iter().enumerate() {
                            if b == b'\n' {
                                cur_line += 1;
                                let next_off = cur_off + i as u64 + 1;
                                if cur_line.is_multiple_of(CHECKPOINT_STRIDE) && next_off < file_len
                                {
                                    new_cps.push((cur_line, next_off));
                                }
                                if cur_line == target_line {
                                    cur_off = next_off;
                                    found = true;
                                    break;
                                }
                            }
                            scanned = i + 1;
                        }
                    }
                    if !new_cps.is_empty()
                        && let Self::File { checkpoints, .. } = self
                    {
                        for (line, off) in new_cps {
                            if checkpoints.last().is_none_or(|&(l, _)| line > l) {
                                checkpoints.push((line, off));
                            }
                        }
                    }
                    if found {
                        break;
                    }
                    cur_off += scanned as u64;
                }
                Ok((cur_off.min(file_len), cur_line))
            }
        }
    }

    /// Find the starting offset for the last `screen_lines` lines in O(screen_lines)
    /// time without scanning from byte 0, enabling instant `G` on 1 GB+ files.
    fn offset_near_end(&mut self, screen_lines: usize) -> fe_ulib::Result<u64> {
        if matches!(self, Self::Stream { eof: false, .. }) {
            // Pull currently ready chunks (bounded by STREAM_MAX_BUFFER) without hanging on infinite pipes.
            for _ in 0..64 {
                if !self.stream_poll_read(Some(Duration::from_millis(0))) {
                    break;
                }
            }
        }
        let mut off = self.len_bytes();
        if off == 0 {
            return Ok(0);
        }
        for _ in 0..screen_lines.max(1) {
            let prev = self.prev_line_offset(off)?;
            off = prev;
            if off == 0 {
                break;
            }
        }
        Ok(off)
    }

    /// Determine the 1-based line number of `target_offset` when line numbers are enabled.
    fn line_number_at_offset(&mut self, target_offset: u64) -> fe_ulib::Result<u64> {
        match self {
            Self::Stream {
                data,
                base_offset,
                base_line,
                ..
            } => {
                if target_offset <= *base_offset {
                    return Ok(base_line.saturating_add(1));
                }
                let rel = usize::try_from(target_offset - *base_offset)
                    .unwrap_or(data.len())
                    .min(data.len());
                let nl = data[..rel].iter().filter(|&&b| b == b'\n').count() as u64;
                Ok(base_line.saturating_add(nl).saturating_add(1))
            }
            #[cfg(test)]
            Self::Memory { line_starts, .. } => {
                let off = usize::try_from(target_offset).unwrap_or(usize::MAX);
                let idx = line_starts.partition_point(|&s| s <= off).saturating_sub(1);
                Ok(idx as u64 + 1)
            }
            Self::File {
                len, checkpoints, ..
            } => {
                let target = target_offset.min(*len);
                let cp_idx = checkpoints
                    .partition_point(|&(_, o)| o <= target)
                    .saturating_sub(1);
                let (mut cur_line, mut cur_off) = checkpoints[cp_idx];
                while cur_off < target {
                    let chunk_off = (cur_off / CACHE_CHUNK) * CACHE_CHUNK;
                    let in_chunk = (cur_off - chunk_off) as usize;
                    let mut new_cps = Vec::new();
                    let want;
                    {
                        let chunk = self.read_chunk(chunk_off)?;
                        if in_chunk >= chunk.len() {
                            break;
                        }
                        want = usize::try_from(target - cur_off)
                            .unwrap_or(usize::MAX)
                            .min(chunk.len() - in_chunk);
                        for (i, &b) in chunk[in_chunk..in_chunk + want].iter().enumerate() {
                            if b == b'\n' {
                                cur_line += 1;
                                let next_off = cur_off + i as u64 + 1;
                                if cur_line.is_multiple_of(CHECKPOINT_STRIDE) {
                                    new_cps.push((cur_line, next_off));
                                }
                            }
                        }
                    }
                    if !new_cps.is_empty()
                        && let Self::File { checkpoints, .. } = self
                    {
                        for (line, off) in new_cps {
                            if checkpoints.last().is_none_or(|&(l, _)| line > l) {
                                checkpoints.push((line, off));
                            }
                        }
                    }
                    cur_off += want as u64;
                }
                Ok(cur_line + 1)
            }
        }
    }

    /// Search forward from `start_offset` line by line for the first line matching `matcher`.
    /// Streams with bounded cache memory. Returns the matching line's starting byte offset.
    fn search_forward(
        &mut self,
        start_offset: u64,
        matcher: &Matcher,
    ) -> fe_ulib::Result<Option<u64>> {
        let mut off = start_offset.max(self.min_offset());
        loop {
            if off >= self.len_bytes() {
                if !self.stream_poll_read(Some(Duration::from_millis(0))) {
                    break;
                }
                off = off.max(self.min_offset());
                if off >= self.len_bytes() {
                    break;
                }
            }
            let (line, next, eof) = self.read_line_at(off)?;
            let plain = strip_ansi_sgr(&line);
            let hay = Hay::new(&plain);
            if matcher.is_match(hay.text()) {
                return Ok(Some(off));
            }
            if eof || next <= off {
                break;
            }
            off = next;
        }
        Ok(None)
    }

    /// Search backward before `before_offset` line by line for the last line matching `matcher`.
    fn search_backward(
        &mut self,
        before_offset: u64,
        matcher: &Matcher,
    ) -> fe_ulib::Result<Option<u64>> {
        let min_off = self.min_offset();
        let mut cur = before_offset;
        while cur > min_off {
            let prev = self.prev_line_offset(cur)?;
            let (line, _, _) = self.read_line_at(prev)?;
            let plain = strip_ansi_sgr(&line);
            let hay = Hay::new(&plain);
            if matcher.is_match(hay.text()) {
                return Ok(Some(prev));
            }
            if prev == cur {
                break;
            }
            cur = prev;
        }
        Ok(None)
    }
}

/// Remove ANSI SGR sequences (`\x1b[...m`) for search matching.
fn strip_ansi_sgr(raw: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == 0x1b && i + 1 < raw.len() && raw[i + 1] == b'[' {
            let mut j = i + 2;
            while j < raw.len() && (raw[j].is_ascii_digit() || raw[j] == b';') {
                j += 1;
            }
            if j < raw.len() && raw[j] == b'm' {
                i = j + 1;
                continue;
            }
        }
        plain.push(raw[i]);
        i += 1;
    }
    plain
}

/// Highlight all occurrences of `matcher` inside `raw` while passing through ANSI SGR
/// colour codes untouched. Uses reverse video `\x1b[7m...\x1b[27m`.
fn highlight_line_preserving_ansi(
    raw: &[u8],
    matcher: Option<&Matcher>,
    start_byte: usize,
) -> Vec<u8> {
    let Some(matcher) = matcher else {
        return raw.to_vec();
    };
    // Build stripped text and a map from each plain byte index to raw byte index.
    let mut plain = Vec::with_capacity(raw.len());
    let mut plain_to_raw: Vec<usize> = Vec::with_capacity(raw.len() + 1);
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == 0x1b && i + 1 < raw.len() && raw[i + 1] == b'[' {
            let mut j = i + 2;
            while j < raw.len() && (raw[j].is_ascii_digit() || raw[j] == b';') {
                j += 1;
            }
            if j < raw.len() && raw[j] == b'm' {
                i = j + 1;
                continue;
            }
        }
        plain.push(raw[i]);
        plain_to_raw.push(i);
        i += 1;
    }
    plain_to_raw.push(raw.len());

    let hay = Hay::new(&plain);
    let text = hay.text();
    let mut pos = hay.to_text(start_byte.min(plain.len()));
    let mut raw_spans: Vec<(usize, usize)> = Vec::new();
    while pos <= text.len() {
        let Some((s, e)) = matcher.find_at(text, pos) else {
            break;
        };
        if e > s {
            let ps = hay.to_bytes(s).min(plain.len());
            let pe = hay.to_bytes(e).min(plain.len());
            if pe > ps {
                let rs = plain_to_raw[ps];
                let re_raw = plain_to_raw[pe - 1] + 1;
                raw_spans.push((rs, re_raw));
            }
            pos = e;
        } else if let Some(ch) = text[e..].chars().next() {
            pos = e + ch.len_utf8();
        } else {
            break;
        }
    }
    if raw_spans.is_empty() {
        return raw.to_vec();
    }

    let mut out = Vec::with_capacity(raw.len() + raw_spans.len() * 10);
    let mut cursor = 0usize;
    for (s, e) in raw_spans {
        if s > cursor {
            out.extend_from_slice(&raw[cursor..s]);
        }
        out.extend_from_slice(b"\x1b[7m");
        out.extend_from_slice(&raw[s..e]);
        out.extend_from_slice(b"\x1b[27m");
        cursor = e.max(cursor);
    }
    if cursor < raw.len() {
        out.extend_from_slice(&raw[cursor..]);
    }
    out
}

/// Slice or wrap one styled line into terminal display rows of at most `width` columns,
/// preserving ANSI SGR escape sequences.
fn format_visual_rows(styled: &[u8], width: usize, chop: bool, h_scroll: usize) -> Vec<Vec<u8>> {
    let width = width.max(1);
    let mut rows: Vec<Vec<u8>> = Vec::new();
    let mut cur_row: Vec<u8> = Vec::new();
    let mut col = 0usize;
    let mut virtual_col = 0usize;
    let mut i = 0usize;
    let mut active_sgr: Vec<u8> = Vec::new();

    while i < styled.len() {
        // Pass through ANSI SGR escape sequences without advancing display column.
        if styled[i] == 0x1b && i + 1 < styled.len() && styled[i + 1] == b'[' {
            let mut j = i + 2;
            while j < styled.len() && (styled[j].is_ascii_digit() || styled[j] == b';') {
                j += 1;
            }
            if j < styled.len() && styled[j] == b'm' {
                let seq = &styled[i..=j];
                if seq == b"\x1b[0m" || seq == b"\x1b[m" {
                    active_sgr.clear();
                } else {
                    active_sgr.extend_from_slice(seq);
                }
                cur_row.extend_from_slice(seq);
                i = j + 1;
                continue;
            }
        }

        // Decode next UTF-8 character or single invalid/control byte.
        let (disp_bytes, step, w): (Vec<u8>, usize, usize) =
            match core::str::from_utf8(&styled[i..]) {
                Ok(s) => {
                    let ch = s.chars().next().unwrap_or(' ');
                    let clen = ch.len_utf8();
                    if ch == '\t' {
                        let spaces = 8 - (virtual_col % 8);
                        (vec![b' '; spaces], clen, spaces)
                    } else if ch == '\r' {
                        (Vec::new(), clen, 0)
                    } else if ch.is_control() {
                        let code = ch as u32;
                        if code < 32 {
                            (vec![b'^', (code as u8) + 64], clen, 2)
                        } else {
                            (b"^?".to_vec(), clen, 2)
                        }
                    } else {
                        (styled[i..i + clen].to_vec(), clen, char_width(ch).max(1))
                    }
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    if valid > 0 {
                        let s = core::str::from_utf8(&styled[i..i + valid]).unwrap_or("");
                        let ch = s.chars().next().unwrap_or(' ');
                        let clen = ch.len_utf8();
                        if ch == '\t' {
                            let spaces = 8 - (virtual_col % 8);
                            (vec![b' '; spaces], clen, spaces)
                        } else if ch == '\r' {
                            (Vec::new(), clen, 0)
                        } else if ch.is_control() {
                            let code = ch as u32;
                            if code < 32 {
                                (vec![b'^', (code as u8) + 64], clen, 2)
                            } else {
                                (b"^?".to_vec(), clen, 2)
                            }
                        } else {
                            (styled[i..i + clen].to_vec(), clen, char_width(ch).max(1))
                        }
                    } else {
                        let b = styled[i];
                        let esc = format!("<{b:02X}>");
                        (esc.into_bytes(), 1, 4)
                    }
                }
            };
        i += step;

        if chop {
            if virtual_col + w <= h_scroll {
                virtual_col += w;
                continue;
            }
            if virtual_col < h_scroll {
                // Skip leading portion of wide tab/token clipped by horizontal scroll.
                let skip = h_scroll - virtual_col;
                virtual_col += w;
                if disp_bytes.len() == w {
                    let rem = w - skip;
                    let take = rem.min(width.saturating_sub(col));
                    cur_row.extend_from_slice(&disp_bytes[skip..skip + take]);
                    col += take;
                }
                continue;
            }
            virtual_col += w;
            if col + w > width {
                break;
            }
            cur_row.extend_from_slice(&disp_bytes);
            col += w;
        } else {
            virtual_col += w;
            if col + w > width && col > 0 {
                if !active_sgr.is_empty() {
                    cur_row.extend_from_slice(b"\x1b[0m");
                }
                rows.push(cur_row);
                cur_row = active_sgr.clone();
                col = 0;
            }
            cur_row.extend_from_slice(&disp_bytes);
            col += w;
        }
    }

    if !active_sgr.is_empty() {
        cur_row.extend_from_slice(b"\x1b[0m");
    }
    rows.push(cur_row);
    rows
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Char(u8),
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Backspace,
    Esc,
    CtrlC,
    Eof,
}

fn read_key(tty: &mut File) -> Key {
    let mut b = [0u8; 1];
    match tty.read(&mut b) {
        Ok(0) | Err(_) => return Key::Eof,
        Ok(_) => {}
    }
    match b[0] {
        0x03 => Key::CtrlC,
        b'\r' | b'\n' => Key::Enter,
        0x7f | 0x08 => Key::Backspace,
        0x1b => {
            let mut pfd = [pollfd(tty, POLLIN)];
            if poll(&mut pfd, Some(Duration::from_millis(25))).unwrap_or(0) == 0 {
                return Key::Esc;
            }
            let mut seq = [0u8; 4];
            let Ok(n) = tty.read(&mut seq) else {
                return Key::Esc;
            };
            match &seq[..n] {
                b"[A" | b"OA" => Key::Up,
                b"[B" | b"OB" => Key::Down,
                b"[C" | b"OC" => Key::Right,
                b"[D" | b"OD" => Key::Left,
                b"[5~" => Key::PageUp,
                b"[6~" => Key::PageDown,
                b"[H" | b"OH" | b"[1~" => Key::Home,
                b"[F" | b"OF" | b"[4~" => Key::End,
                _ => Key::Esc,
            }
        }
        other => Key::Char(other),
    }
}

fn compile_search(pattern: &str, case_mode: CaseMode) -> Result<Matcher, String> {
    let ignore_case = match case_mode {
        CaseMode::Sensitive => false,
        CaseMode::AlwaysIgnore => true,
        CaseMode::Smart => !pattern.chars().any(char::is_uppercase),
    };
    Matcher::new(&[String::from(pattern)], Syntax::Extended, ignore_case)
}

#[derive(Clone, Copy)]
struct ScreenView {
    top_offset: u64,
    rows: usize,
    cols: usize,
    h_scroll: usize,
}

/// Truncate `s` on a UTF-8 character boundary so its display width is at most `max_cols`.
fn truncate_to_display_width(s: &str, max_cols: usize) -> &str {
    let mut width = 0usize;
    for (idx, ch) in s.char_indices() {
        let w = char_width(ch);
        if width + w > max_cols {
            return &s[..idx];
        }
        width += w;
    }
    s
}

/// RAII guard that enters the terminal alternate screen buffer and always leaves it on drop.
struct AltScreenGuard {
    tty_out: File,
    active: bool,
}

impl AltScreenGuard {
    fn enter(mut tty_out: File, enabled: bool) -> Self {
        if enabled {
            let _ = tty_out.write_all(b"\x1b[?1049h");
        }
        Self {
            tty_out,
            active: enabled,
        }
    }

    fn out_mut(&mut self) -> &mut File {
        &mut self.tty_out
    }
}

impl Drop for AltScreenGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = self.tty_out.write_all(b"\x1b[?1049l");
        }
    }
}

/// Compute the byte offset after advancing one visible page from `view.top_offset`.
fn page_bottom_offset(
    source: &mut PagerSource,
    view: ScreenView,
    opts: LessOpts,
) -> fe_ulib::Result<(u64, bool)> {
    let body_rows = view.rows.saturating_sub(1).max(1);
    let mut cur_off = view.top_offset.max(source.min_offset());
    source.prefetch_screen(cur_off, body_rows);
    let mut next_line_no = if opts.line_numbers {
        source.line_number_at_offset(cur_off)?
    } else {
        1
    };
    let mut rendered_rows = 0usize;
    let mut at_eof = source.is_at_eof(cur_off);

    while rendered_rows < body_rows && cur_off < source.len_bytes() {
        let (raw_line, next_off, line_eof) = source.read_line_at(cur_off)?;
        let gutter_len = if opts.line_numbers {
            format!("{next_line_no:>6} ").len()
        } else {
            0
        };
        let avail_cols = view.cols.saturating_sub(gutter_len).max(1);
        let visual = format_visual_rows(&raw_line, avail_cols, opts.chop_long_lines, view.h_scroll);
        rendered_rows = rendered_rows.saturating_add(visual.len());
        next_line_no += 1;
        cur_off = next_off;
        if line_eof {
            at_eof = true;
            break;
        }
    }
    Ok((cur_off, at_eof || source.is_at_eof(cur_off)))
}

fn build_screen(
    source: &mut PagerSource,
    view: ScreenView,
    opts: LessOpts,
    matcher: Option<&Matcher>,
    status: &str,
) -> fe_ulib::Result<(Vec<u8>, u64, bool)> {
    let body_rows = view.rows.saturating_sub(1).max(1);
    let mut cur_off = view.top_offset.max(source.min_offset());
    source.prefetch_screen(cur_off, body_rows);

    let mut frame = Vec::with_capacity(view.rows * view.cols + 256);
    frame.extend_from_slice(b"\x1b[H\x1b[2J");

    let mut next_line_no = if opts.line_numbers {
        source.line_number_at_offset(cur_off)?
    } else {
        1
    };
    let mut rendered_rows = 0usize;
    let mut at_eof = source.is_at_eof(cur_off);

    while rendered_rows < body_rows && cur_off < source.len_bytes() {
        let (raw_line, next_off, line_eof) = source.read_line_at(cur_off)?;
        let styled = highlight_line_preserving_ansi(&raw_line, matcher, 0);
        let gutter = if opts.line_numbers {
            format!("{next_line_no:>6} ")
        } else {
            String::new()
        };
        let avail_cols = view.cols.saturating_sub(gutter.len()).max(1);
        let visual = format_visual_rows(&styled, avail_cols, opts.chop_long_lines, view.h_scroll);
        for (v_idx, vrow) in visual.into_iter().enumerate() {
            if rendered_rows >= body_rows {
                break;
            }
            if opts.line_numbers {
                if v_idx == 0 {
                    frame.extend_from_slice(gutter.as_bytes());
                } else {
                    frame.extend(core::iter::repeat_n(b' ', gutter.len()));
                }
            }
            frame.extend_from_slice(&vrow);
            frame.extend_from_slice(b"\x1b[K\r\n");
            rendered_rows += 1;
        }
        next_line_no += 1;
        cur_off = next_off;
        if line_eof {
            at_eof = true;
            break;
        }
    }

    while rendered_rows < body_rows {
        frame.extend_from_slice(b"~\x1b[K\r\n");
        rendered_rows += 1;
    }

    // Bottom status bar in reverse video, clipped on a UTF-8 display-width boundary.
    frame.extend_from_slice(b"\x1b[7m");
    let bar = truncate_to_display_width(status, view.cols);
    frame.extend_from_slice(bar.as_bytes());
    frame.extend_from_slice(b"\x1b[0m\x1b[K");

    Ok((frame, cur_off, at_eof || source.is_at_eof(cur_off)))
}

fn read_prompt_line(tty: &mut File, out: &mut File, prefix: char, rows: usize) -> Option<String> {
    let mut raw: Vec<u8> = Vec::new();
    loop {
        let display = String::from_utf8_lossy(&raw);
        let prompt = format!("\x1b[{rows};1H\x1b[0m{prefix}{display}\x1b[K");
        let _ = out.write_all(prompt.as_bytes());
        match read_key(tty) {
            Key::Enter => return Some(String::from_utf8_lossy(&raw).into_owned()),
            Key::Esc | Key::CtrlC | Key::Eof => return None,
            Key::Backspace => {
                if raw.is_empty() {
                    return None;
                }
                while let Some(b) = raw.pop() {
                    if (b & 0xC0) != 0x80 {
                        break;
                    }
                }
            }
            Key::Char(b) if b >= 32 => {
                raw.push(b);
            }
            _ => {}
        }
    }
}

fn show_help(tty: &mut File, out: &mut File, rows: usize) {
    let help = concat!(
        "\x1b[H\x1b[2J",
        "less navigation keys\r\n\r\n",
        "  j, Down, Enter    Scroll forward one line\r\n",
        "  k, Up             Scroll backward one line\r\n",
        "  Space, f, PgDn    Scroll forward one window\r\n",
        "  b, PgUp           Scroll backward one window\r\n",
        "  d / u             Scroll forward / backward half window\r\n",
        "  g, Home / G, End  Go to first / last line (Ng goes to line N)\r\n",
        "  /pattern          Search forward for pattern\r\n",
        "  ?pattern          Search backward for pattern\r\n",
        "  n / N             Repeat search forward / backward\r\n",
        "  F                 Follow mode (wait for new data, Ctrl-C to stop)\r\n",
        "  -N                Toggle line numbers\r\n",
        "  Left / Right      Scroll horizontally in -S mode\r\n",
        "  :n / :p           Next / previous file\r\n",
        "  q                 Quit\r\n"
    );
    let _ = out.write_all(help.as_bytes());
    let prompt = format!("\x1b[{rows};1H\x1b[7mPress any key to return\x1b[0m\x1b[K");
    let _ = out.write_all(prompt.as_bytes());
    let _ = read_key(tty);
}

fn passthrough_files(files: &[String]) -> i32 {
    let mut failed = false;
    for path in files {
        let mut input = match open(path) {
            Ok(i) => i,
            Err(e) => {
                warn!("less", "{}: {e}", display_name(path));
                failed = true;
                continue;
            }
        };
        if let Err(e) = blocks(&mut input, put) {
            warn!("less", "{}: {e}", display_name(path));
            failed = true;
        }
    }
    i32::from(failed)
}

fn open_pager_source(path: &str) -> fe_ulib::Result<PagerSource> {
    if path == "-" {
        return Ok(PagerSource::from_stream(
            String::from("(standard input)"),
            StreamReader::Stdin(stdin()),
        ));
    }
    let file = File::open(path)?;
    if let Ok(meta) = file.metadata()
        && meta.is_file()
    {
        return PagerSource::from_file(String::from(path), file);
    }
    Ok(PagerSource::from_stream(
        String::from(path),
        StreamReader::File(file),
    ))
}

fn terminal_dims(fd: &File) -> (usize, usize) {
    match term::size(fd) {
        Ok(ws) if ws.rows > 0 && ws.cols > 0 => (ws.rows as usize, ws.cols as usize),
        _ => (24, 80),
    }
}

/// The `less` command: opposite of more, interactive file pager.
pub fn less(args: &[String]) -> i32 {
    // Extract `+F`, `+NUM`, `+/PATTERN` startup commands before option parsing.
    let mut filtered_args: Vec<String> = Vec::with_capacity(args.len());
    let mut start_follow = false;
    let mut start_line: Option<u64> = None;
    let mut start_pattern: Option<String> = None;
    let mut after_sep = false;

    for arg in args {
        if after_sep {
            filtered_args.push(arg.clone());
            continue;
        }
        if arg == "--" {
            after_sep = true;
            filtered_args.push(arg.clone());
            continue;
        }
        if let Some(rest) = arg.strip_prefix('+') {
            if rest == "F" {
                start_follow = true;
                continue;
            }
            if let Some(pat) = rest.strip_prefix('/') {
                start_pattern = Some(String::from(pat));
                continue;
            }
            if let Ok(n) = rest.parse::<u64>() {
                start_line = Some(n);
                continue;
            }
        }
        filtered_args.push(arg.clone());
    }

    let cmd = Command::new("less")
        .about("View file contents one screen at a time")
        .flag(
            'E',
            "QUIT-AT-EOF",
            "Automatically exit the first time end of file is reached",
        )
        .flag(
            'F',
            "quit-if-one-screen",
            "Exit if the entire file fits on the first screen",
        )
        .flag(
            'i',
            "ignore-case",
            "Ignore case in searches without uppercase letters",
        )
        .flag('I', "IGNORE-CASE", "Ignore case in all searches")
        .flag(
            'N',
            "LINE-NUMBERS",
            "Display line numbers at the start of each line",
        )
        .flag('n', "line-numbers", "Suppress line numbers")
        .flag(
            'r',
            "raw-control-chars",
            "Pass raw control characters through",
        )
        .flag(
            'R',
            "RAW-CONTROL-CHARS",
            "Pass ANSI colour escape sequences through",
        )
        .flag(
            'S',
            "chop-long-lines",
            "Truncate long lines instead of wrapping",
        )
        .flag('X', "no-init", "Do not use alternate screen initialization")
        .positional(
            "FILE",
            "Files to view, or - for standard input",
            0,
            usize::MAX,
        );
    let m = match options(&cmd, &filtered_args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let files = or_stdin(m.positionals());
    if !stdout().is_terminal() {
        return passthrough_files(&files);
    }

    let case_mode = if m.flag("IGNORE-CASE") {
        CaseMode::AlwaysIgnore
    } else if m.flag("ignore-case") {
        CaseMode::Smart
    } else {
        CaseMode::Sensitive
    };
    let mut opts = LessOpts {
        line_numbers: m.flag("LINE-NUMBERS") && !m.flag("line-numbers"),
        chop_long_lines: m.flag("chop-long-lines"),
        quit_if_one_screen: m.flag("quit-if-one-screen"),
        no_init: m.flag("no-init"),
        quit_at_eof: m.flag("QUIT-AT-EOF"),
        case_mode,
        start_follow,
        start_line,
        start_search: start_pattern.as_ref().map(|_| 0),
    };

    let mut sources: Vec<PagerSource> = Vec::new();
    let mut had_error = false;
    for path in &files {
        match open_pager_source(path) {
            Ok(s) => sources.push(s),
            Err(e) => {
                warn!("less", "{}: {e}", display_name(path));
                had_error = true;
            }
        }
    }
    if sources.is_empty() {
        return 1;
    }

    // Open `/dev/tty` for interactive input/output so piped stdin still works interactively.
    let mut tty_in = match File::open("/dev/tty") {
        Ok(f) => f,
        Err(_) => return passthrough_files(&files),
    };
    let tty_out = match fs::OpenOptions::new().write(true).open("/dev/tty") {
        Ok(f) => f,
        Err(_) => return passthrough_files(&files),
    };

    let (mut rows, mut cols) = terminal_dims(&tty_out);
    let mut file_idx = 0usize;
    let mut top_offset: u64 = 0;
    let mut h_scroll: usize = 0;
    let mut matcher: Option<Matcher> = None;
    let mut search_forward_dir = true;
    let mut following = opts.start_follow;
    let mut message: Option<String> = None;

    if let Some(ref pat) = start_pattern {
        match compile_search(pat, opts.case_mode) {
            Ok(mat) => {
                if let Ok(Some(off)) = sources[file_idx].search_forward(0, &mat) {
                    top_offset = off;
                } else {
                    message = Some(String::from("Pattern not found"));
                }
                matcher = Some(mat);
            }
            Err(msg) => {
                return usage("less", format!("invalid pattern: {msg}"));
            }
        }
    } else if let Some(line_1based) = opts.start_line {
        let zero_based = line_1based.saturating_sub(1);
        if let Ok((off, _)) = sources[file_idx].offset_of_line(zero_based) {
            top_offset = off;
        }
    }

    // Check `-F` (--quit-if-one-screen) before switching into alternate screen.
    if opts.quit_if_one_screen
        && sources.len() == 1
        && !following
        && let Ok((_, _, eof)) = build_screen(
            &mut sources[0],
            ScreenView {
                top_offset,
                rows,
                cols,
                h_scroll,
            },
            opts,
            matcher.as_ref(),
            "",
        )
        && eof
        && top_offset == 0
    {
        let mut off = 0u64;
        let mut lno = 1u64;
        let total = sources[0].len_bytes();
        while off < total {
            if let Ok((raw, next, eof_flag)) = sources[0].read_line_at(off) {
                let styled = highlight_line_preserving_ansi(&raw, matcher.as_ref(), 0);
                if opts.line_numbers {
                    let g = format!("{lno:>6} ");
                    let _ = put_now(g.as_bytes());
                }
                let _ = put_now(&styled);
                let _ = put_now(b"\n");
                lno += 1;
                off = next;
                if eof_flag {
                    break;
                }
            } else {
                break;
            }
        }
        return i32::from(had_error);
    }

    let _raw_guard = match RawMode::enable(&tty_in) {
        Ok(g) => g,
        Err(_) => return passthrough_files(&files),
    };
    let _ = signal::notify(SIGWINCH);
    let mut screen_guard = AltScreenGuard::enter(tty_out, !opts.no_init);

    let mut num_prefix: Option<u64> = None;

    loop {
        if signal::take() == Some(SIGWINCH) {
            (rows, cols) = terminal_dims(screen_guard.out_mut());
        }

        let body_rows = rows.saturating_sub(1).max(1);
        if following {
            sources[file_idx].refresh();
            if let Ok(end_off) = sources[file_idx].offset_near_end(body_rows) {
                top_offset = end_off;
            }
        }
        top_offset = top_offset.max(sources[file_idx].min_offset());

        let status_text = if following {
            format!("{} (following, Ctrl-C to stop)", sources[file_idx].name())
        } else if let Some(ref msg) = message {
            msg.clone()
        } else if sources[file_idx].is_stream_open() {
            format!("{} byte {}", sources[file_idx].name(), top_offset)
        } else {
            let total = sources[file_idx].len_bytes();
            let pct = (top_offset.saturating_mul(100))
                .checked_div(total)
                .map_or(100, |p| p.min(100));
            format!(
                "{} byte {}/{total} ({pct}%)",
                sources[file_idx].name(),
                top_offset
            )
        };

        let (frame, bottom_off, at_eof) = match build_screen(
            &mut sources[file_idx],
            ScreenView {
                top_offset,
                rows,
                cols,
                h_scroll,
            },
            opts,
            matcher.as_ref(),
            &status_text,
        ) {
            Ok(v) => v,
            Err(_) => break,
        };
        let _ = screen_guard.out_mut().write_all(&frame);
        message = None;

        if opts.quit_at_eof && at_eof && !following {
            break;
        }

        if following {
            if let Some(sfd) = sources[file_idx].stream_fd() {
                let mut pfds: [PollFd; 2] = [pollfd(&tty_in, POLLIN), pollfd(&sfd, POLLIN)];
                if let Ok(n) = poll(&mut pfds, Some(Duration::from_millis(200)))
                    && n > 0
                    && pfds[0].revents != 0
                {
                    match read_key(&mut tty_in) {
                        Key::CtrlC | Key::Esc => {
                            following = false;
                            message = Some(String::from("Follow mode stopped"));
                        }
                        Key::Char(b'q') | Key::Char(b'Q') | Key::Eof => break,
                        _ => {}
                    }
                }
            } else {
                let mut pfds: [PollFd; 1] = [pollfd(&tty_in, POLLIN)];
                match poll(&mut pfds, Some(Duration::from_millis(200))) {
                    Ok(n) if n > 0 => match read_key(&mut tty_in) {
                        Key::CtrlC | Key::Esc => {
                            following = false;
                            message = Some(String::from("Follow mode stopped"));
                        }
                        Key::Char(b'q') | Key::Char(b'Q') | Key::Eof => break,
                        _ => {}
                    },
                    _ => {}
                }
            }
            continue;
        }

        // If viewing a live pipe that hasn't produced any bytes yet, wake on either pipe data or key.
        if sources[file_idx].len_bytes() == 0
            && let Some(sfd) = sources[file_idx].stream_fd()
        {
            let mut pfds: [PollFd; 2] = [pollfd(&tty_in, POLLIN), pollfd(&sfd, POLLIN)];
            if let Ok(n) = poll(&mut pfds, Some(Duration::from_millis(200))) {
                if n == 0 || (pfds[0].revents == 0 && pfds[1].revents != 0) {
                    continue;
                }
            } else {
                continue;
            }
        }

        let key = read_key(&mut tty_in);
        if let Key::Char(d @ b'0'..=b'9') = key {
            let digit = u64::from(d - b'0');
            num_prefix = Some(
                num_prefix
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(digit),
            );
            continue;
        }
        let count = num_prefix.take();

        match key {
            Key::Char(b'q') | Key::Char(b'Q') | Key::Eof => break,
            Key::Char(b'j') | Key::Down | Key::Enter => {
                let steps = count.unwrap_or(1);
                for _ in 0..steps {
                    if let Ok((_, next, eof)) = sources[file_idx].read_line_at(top_offset) {
                        if next > top_offset && !at_eof {
                            top_offset = next;
                        }
                        if eof {
                            break;
                        }
                    }
                }
            }
            Key::Char(b'k') | Key::Up => {
                let steps = count.unwrap_or(1);
                for _ in 0..steps {
                    if let Ok(prev) = sources[file_idx].prev_line_offset(top_offset) {
                        top_offset = prev;
                    }
                }
            }
            Key::Char(b' ') | Key::Char(b'f') | Key::PageDown => {
                let pages = count.unwrap_or(1);
                let mut step_bottom = bottom_off;
                let mut step_eof = at_eof;
                for step in 0..pages {
                    if step > 0 {
                        match page_bottom_offset(
                            &mut sources[file_idx],
                            ScreenView {
                                top_offset,
                                rows,
                                cols,
                                h_scroll,
                            },
                            opts,
                        ) {
                            Ok((next_bottom, next_eof)) => {
                                step_bottom = next_bottom;
                                step_eof = next_eof;
                            }
                            Err(_) => break,
                        }
                    }
                    if !step_eof && step_bottom > top_offset {
                        top_offset = step_bottom;
                    } else if let Ok(end_off) = sources[file_idx].offset_near_end(body_rows) {
                        top_offset = end_off;
                        break;
                    } else {
                        break;
                    }
                }
            }
            Key::Char(b'b') | Key::PageUp => {
                let lines = count.unwrap_or(1).saturating_mul(body_rows as u64);
                for _ in 0..lines {
                    if let Ok(prev) = sources[file_idx].prev_line_offset(top_offset) {
                        top_offset = prev;
                        if top_offset == 0 {
                            break;
                        }
                    }
                }
            }
            Key::Char(b'd') => {
                let lines = count.unwrap_or((body_rows / 2).max(1) as u64);
                for _ in 0..lines {
                    if let Ok((_, next, eof)) = sources[file_idx].read_line_at(top_offset) {
                        if next > top_offset && !at_eof {
                            top_offset = next;
                        }
                        if eof {
                            break;
                        }
                    }
                }
            }
            Key::Char(b'u') => {
                let lines = count.unwrap_or((body_rows / 2).max(1) as u64);
                for _ in 0..lines {
                    if let Ok(prev) = sources[file_idx].prev_line_offset(top_offset) {
                        top_offset = prev;
                    }
                }
            }
            Key::Char(b'g') | Key::Char(b'<') | Key::Home => {
                if let Some(line_1based) = count {
                    let target = line_1based.saturating_sub(1);
                    if let Ok((off, _)) = sources[file_idx].offset_of_line(target) {
                        top_offset = off;
                    }
                } else {
                    top_offset = 0;
                }
            }
            Key::Char(b'G') | Key::Char(b'>') | Key::End => {
                if let Some(line_1based) = count {
                    let target = line_1based.saturating_sub(1);
                    if let Ok((off, _)) = sources[file_idx].offset_of_line(target) {
                        top_offset = off;
                    }
                } else if let Ok(end_off) = sources[file_idx].offset_near_end(body_rows) {
                    top_offset = end_off;
                }
            }
            Key::Right => {
                if opts.chop_long_lines {
                    h_scroll = h_scroll.saturating_add(count.unwrap_or(8) as usize);
                }
            }
            Key::Left => {
                if opts.chop_long_lines {
                    h_scroll = h_scroll.saturating_sub(count.unwrap_or(8) as usize);
                }
            }
            Key::Char(b'/') => {
                if let Some(pat) = read_prompt_line(&mut tty_in, screen_guard.out_mut(), '/', rows)
                    && !pat.is_empty()
                {
                    match compile_search(&pat, opts.case_mode) {
                        Ok(mat) => {
                            search_forward_dir = true;
                            if let Ok(Some(off)) =
                                sources[file_idx].search_forward(top_offset, &mat)
                            {
                                top_offset = off;
                            } else {
                                message = Some(String::from("Pattern not found"));
                            }
                            matcher = Some(mat);
                        }
                        Err(msg) => {
                            message = Some(format!("Invalid pattern: {msg}"));
                        }
                    }
                }
            }
            Key::Char(b'?') => {
                if let Some(pat) = read_prompt_line(&mut tty_in, screen_guard.out_mut(), '?', rows)
                    && !pat.is_empty()
                {
                    match compile_search(&pat, opts.case_mode) {
                        Ok(mat) => {
                            search_forward_dir = false;
                            if let Ok(Some(off)) =
                                sources[file_idx].search_backward(top_offset, &mat)
                            {
                                top_offset = off;
                            } else {
                                message = Some(String::from("Pattern not found"));
                            }
                            matcher = Some(mat);
                        }
                        Err(msg) => {
                            message = Some(format!("Invalid pattern: {msg}"));
                        }
                    }
                }
            }
            Key::Char(b'n') | Key::Char(b'N') => {
                if let Some(ref mat) = matcher {
                    let forward = (key == Key::Char(b'n')) == search_forward_dir;
                    let found = if forward {
                        let start = sources[file_idx]
                            .read_line_at(top_offset)
                            .map_or(top_offset, |(_, next, _)| next);
                        sources[file_idx].search_forward(start, mat).ok().flatten()
                    } else {
                        sources[file_idx]
                            .search_backward(top_offset, mat)
                            .ok()
                            .flatten()
                    };
                    if let Some(off) = found {
                        top_offset = off;
                    } else {
                        message = Some(String::from("Pattern not found"));
                    }
                }
            }
            Key::Char(b'F') => {
                following = true;
            }
            Key::Char(b'-') => match read_key(&mut tty_in) {
                Key::Char(b'N') => {
                    opts.line_numbers = !opts.line_numbers;
                    message = Some(String::from(if opts.line_numbers {
                        "Line numbers enabled"
                    } else {
                        "Line numbers disabled"
                    }));
                }
                Key::Char(b'S') => {
                    opts.chop_long_lines = !opts.chop_long_lines;
                    h_scroll = 0;
                }
                _ => {}
            },
            Key::Char(b'=') => {
                let lno = sources[file_idx]
                    .line_number_at_offset(top_offset)
                    .unwrap_or(1);
                let total = sources[file_idx].len_bytes();
                message = Some(format!(
                    "{} line {lno} byte {top_offset}/{total}",
                    sources[file_idx].name()
                ));
            }
            Key::Char(b':') => match read_key(&mut tty_in) {
                Key::Char(b'n') => {
                    if file_idx + 1 < sources.len() {
                        file_idx += 1;
                        top_offset = 0;
                        h_scroll = 0;
                    } else {
                        message = Some(String::from("No next file"));
                    }
                }
                Key::Char(b'p') => {
                    if file_idx > 0 {
                        file_idx -= 1;
                        top_offset = 0;
                        h_scroll = 0;
                    } else {
                        message = Some(String::from("No previous file"));
                    }
                }
                _ => {}
            },
            Key::Char(b'h') | Key::Char(b'H') => {
                show_help(&mut tty_in, screen_guard.out_mut(), rows);
            }
            _ => {}
        }
    }

    drop(screen_guard);
    let _ = opts.start_search;
    i32::from(had_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_highlight_preserves_sgr_colours() {
        let raw = b"\x1b[32mhello world\x1b[0m";
        let mat = compile_search("world", CaseMode::Sensitive).unwrap();
        let hi = highlight_line_preserving_ansi(raw, Some(&mat), 0);
        assert_eq!(hi, b"\x1b[32mhello \x1b[7mworld\x1b[27m\x1b[0m");
    }

    #[test]
    fn pager_source_searches_and_navigates_lines() {
        let mut content = Vec::new();
        for i in 1..=50 {
            content.extend_from_slice(format!("line {i:03} alpha\n").as_bytes());
        }
        let mut src = PagerSource::from_memory(String::from("mem"), content);
        let mat = compile_search("042", CaseMode::Sensitive).unwrap();
        let hit = src.search_forward(0, &mat).unwrap().unwrap();
        assert_eq!(src.line_number_at_offset(hit).unwrap(), 42);
        let (line, _, _) = src.read_line_at(hit).unwrap();
        assert_eq!(line, b"line 042 alpha");

        let back = src
            .search_backward(hit, &compile_search("010", CaseMode::Sensitive).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(src.line_number_at_offset(back).unwrap(), 10);
    }

    #[test]
    fn visual_rows_wrap_and_chop_with_ansi() {
        let raw = b"\x1b[31mabcdefghij\x1b[0m";
        let wrapped = format_visual_rows(raw, 4, false, 0);
        assert_eq!(wrapped.len(), 3);
        let chopped = format_visual_rows(raw, 4, true, 2);
        assert_eq!(chopped.len(), 1);
        assert_eq!(strip_ansi_sgr(&chopped[0]), b"cdef");
    }

    #[test]
    fn status_bar_truncates_on_utf8_display_width_boundary() {
        let name = "日本語.txt";
        assert_eq!(truncate_to_display_width(name, 0), "");
        assert_eq!(truncate_to_display_width(name, 1), "");
        assert_eq!(truncate_to_display_width(name, 2), "日");
        assert_eq!(truncate_to_display_width(name, 3), "日");
        assert_eq!(truncate_to_display_width(name, 4), "日本");
        assert_eq!(truncate_to_display_width(name, 6), "日本語");
        assert_eq!(truncate_to_display_width(name, 10), "日本語.txt");

        let mut src = PagerSource::from_memory(String::from(name), b"hello\n".to_vec());
        let opts = LessOpts {
            line_numbers: false,
            chop_long_lines: false,
            quit_if_one_screen: false,
            no_init: true,
            quit_at_eof: false,
            case_mode: CaseMode::Sensitive,
            start_follow: false,
            start_line: None,
            start_search: None,
        };
        for cols in 1..=12 {
            let (frame, _, _) = build_screen(
                &mut src,
                ScreenView {
                    top_offset: 0,
                    rows: 4,
                    cols,
                    h_scroll: 0,
                },
                opts,
                None,
                "日本語.txt byte 0/6 (0%)",
            )
            .unwrap();
            assert!(!frame.is_empty());
        }
    }
}
