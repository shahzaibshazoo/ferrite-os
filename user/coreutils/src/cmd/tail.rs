//! `tail`: output the last part of files, with optional follow mode.

use alloc::collections::VecDeque;

use fe_ulib::Errno;
use fe_ulib::fs::{self, File};
use fe_ulib::io::{BufReader, SeekFrom, stdin};
use fe_ulib::poll::wait_readable;
use fe_ulib::prelude::*;
use fe_ulib::thread::sleep_interruptible;
use fe_util::args::Command;

use crate::util::input::{BLOCK, Input, blocks, display_name, open, or_stdin};
use crate::util::{options, put, put_now, quote, size_arg, usage, warn};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TailMode {
    LastLines(u64),
    FromLine(u64),
    LastBytes(u64),
    FromByte(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FollowMode {
    None,
    Descriptor,
    Name,
}

fn parse_tail_count(text: &str, bytes: bool) -> Option<TailMode> {
    if text.is_empty() {
        return None;
    }
    let (from_start, rest) = if let Some(r) = text.strip_prefix('+') {
        (true, r)
    } else if let Some(r) = text.strip_prefix('-') {
        (false, r)
    } else {
        (false, text)
    };
    let n = size_arg(rest)?;
    Some(match (bytes, from_start) {
        (false, false) => TailMode::LastLines(n),
        (false, true) => TailMode::FromLine(n),
        (true, false) => TailMode::LastBytes(n),
        (true, true) => TailMode::FromByte(n),
    })
}

fn parse_sleep_interval(text: &str) -> Option<Duration> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('-') {
        return None;
    }
    if let Some((secs_str, frac_str)) = text.split_once('.') {
        let secs: u64 = if secs_str.is_empty() {
            0
        } else {
            secs_str.parse().ok()?
        };
        let mut nanos: u32 = 0;
        let mut scale: u32 = 100_000_000;
        for b in frac_str.bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            if scale > 0 {
                nanos += u32::from(b - b'0') * scale;
                scale /= 10;
            }
        }
        Some(Duration::new(secs, nanos))
    } else {
        let secs: u64 = text.parse().ok()?;
        Some(Duration::from_secs(secs))
    }
}

/// Rewrite legacy `-NUM` / `+NUM` shorthand before `--`.
fn rewrite_tail_legacy(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + 1);
    let mut after_sep = false;
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            out.push(arg.clone());
            continue;
        }
        if after_sep {
            out.push(arg.clone());
            continue;
        }
        if arg == "--" {
            after_sep = true;
            out.push(arg.clone());
            continue;
        }
        if matches!(
            arg.as_str(),
            "-n" | "--lines" | "-c" | "--bytes" | "-s" | "--sleep-interval"
        ) {
            skip_next = true;
            out.push(arg.clone());
            continue;
        }
        if let Some(rest) = arg.strip_prefix('-')
            && rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && size_arg(rest).is_some()
        {
            out.push(String::from("-n"));
            out.push(String::from(rest));
            continue;
        }
        if let Some(rest) = arg.strip_prefix('+')
            && rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && size_arg(rest).is_some()
        {
            out.push(String::from("-n"));
            out.push(arg.clone());
            continue;
        }
        out.push(arg.clone());
    }
    out
}

/// Find the starting offset in a seekable regular file for the last `count` lines.
fn seek_last_lines(file: &mut File, count: u64, delim: u8) -> fe_ulib::Result<u64> {
    let len = file.seek(SeekFrom::End(0))?;
    if count == 0 || len == 0 {
        return Ok(len);
    }
    let mut pos = len;
    let mut lines_found: u64 = 0;
    let mut buf = vec![0u8; BLOCK];
    let mut at_eof = true;

    while pos > 0 {
        let to_read = usize::try_from(pos.min(BLOCK as u64)).unwrap_or(BLOCK);
        pos -= to_read as u64;
        file.seek(SeekFrom::Start(pos))?;
        let mut got = 0;
        while got < to_read {
            let n = file.read(&mut buf[got..to_read])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        let mut idx = got;
        if at_eof && got > 0 && buf[got - 1] == delim {
            // A trailing delimiter ends the final line and does not start an extra empty line.
            idx -= 1;
        }
        at_eof = false;
        while idx > 0 {
            idx -= 1;
            if buf[idx] == delim {
                lines_found += 1;
                if lines_found == count {
                    return Ok(pos + idx as u64 + 1);
                }
            }
        }
    }
    Ok(0)
}

fn stream_from_current(file: &mut File, flush: bool) -> fe_ulib::Result<u64> {
    let mut buf = vec![0u8; BLOCK];
    let mut written: u64 = 0;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if flush {
                    put_now(&buf[..n])?;
                } else {
                    put(&buf[..n]);
                }
                written += n as u64;
            }
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(written)
}

fn tail_seekable(file: &mut File, mode: TailMode, delim: u8, flush: bool) -> fe_ulib::Result<u64> {
    let len = file.seek(SeekFrom::End(0))?;
    match mode {
        TailMode::LastLines(n) => {
            let start = seek_last_lines(file, n, delim)?;
            file.seek(SeekFrom::Start(start))?;
            let sent = stream_from_current(file, flush)?;
            Ok(start + sent)
        }
        TailMode::FromLine(n) => {
            file.seek(SeekFrom::Start(0))?;
            let skip = n.saturating_sub(1);
            if skip > 0 {
                let mut reader = BufReader::with_capacity(BLOCK, &*file);
                let mut line = Vec::new();
                let mut skipped: u64 = 0;
                let mut offset: u64 = 0;
                while skipped < skip {
                    line.clear();
                    let r = reader.read_until(delim, &mut line)?;
                    if r == 0 {
                        break;
                    }
                    offset += r as u64;
                    skipped += 1;
                }
                file.seek(SeekFrom::Start(offset))?;
            }
            let start = file.stream_position()?;
            let sent = stream_from_current(file, flush)?;
            Ok(start + sent)
        }
        TailMode::LastBytes(n) => {
            let start = len.saturating_sub(n);
            file.seek(SeekFrom::Start(start))?;
            let sent = stream_from_current(file, flush)?;
            Ok(start + sent)
        }
        TailMode::FromByte(n) => {
            let start = n.saturating_sub(1).min(len);
            file.seek(SeekFrom::Start(start))?;
            let sent = stream_from_current(file, flush)?;
            Ok(start + sent)
        }
    }
}

fn tail_stream(input: &mut Input, mode: TailMode, delim: u8, flush: bool) -> fe_ulib::Result<u64> {
    let emit = |bytes: &[u8]| -> fe_ulib::Result<()> {
        if flush {
            put_now(bytes)
        } else {
            put(bytes);
            Ok(())
        }
    };
    let mut total_read: u64 = 0;
    match mode {
        TailMode::LastLines(0) | TailMode::LastBytes(0) => {
            blocks(input, |chunk| total_read += chunk.len() as u64)?;
            Ok(total_read)
        }
        TailMode::LastLines(n) => {
            let limit = usize::try_from(n).unwrap_or(usize::MAX);
            let mut reader = BufReader::with_capacity(BLOCK, input);
            let mut queue: VecDeque<Vec<u8>> = VecDeque::new();
            loop {
                let mut buf = Vec::new();
                let r = reader.read_until(delim, &mut buf)?;
                if r == 0 {
                    break;
                }
                total_read += r as u64;
                if queue.len() == limit {
                    queue.pop_front();
                }
                queue.push_back(buf);
            }
            for line in &queue {
                emit(line)?;
            }
            Ok(total_read)
        }
        TailMode::FromLine(n) => {
            let skip = n.saturating_sub(1);
            let mut reader = BufReader::with_capacity(BLOCK, input);
            let mut buf = Vec::new();
            let mut skipped: u64 = 0;
            while skipped < skip {
                buf.clear();
                let r = reader.read_until(delim, &mut buf)?;
                if r == 0 {
                    return Ok(total_read);
                }
                total_read += r as u64;
                skipped += 1;
            }
            loop {
                buf.clear();
                let r = reader.read_until(delim, &mut buf)?;
                if r == 0 {
                    break;
                }
                total_read += r as u64;
                emit(&buf)?;
            }
            Ok(total_read)
        }
        TailMode::LastBytes(n) => {
            let limit = usize::try_from(n).unwrap_or(usize::MAX);
            let mut ring: VecDeque<u8> = VecDeque::new();
            blocks(input, |chunk| {
                total_read += chunk.len() as u64;
                if chunk.len() >= limit {
                    ring.clear();
                    ring.extend(&chunk[chunk.len() - limit..]);
                } else {
                    let overflow = (ring.len() + chunk.len()).saturating_sub(limit);
                    for _ in 0..overflow {
                        ring.pop_front();
                    }
                    ring.extend(chunk);
                }
            })?;
            let (a, b) = ring.as_slices();
            if !a.is_empty() {
                emit(a)?;
            }
            if !b.is_empty() {
                emit(b)?;
            }
            Ok(total_read)
        }
        TailMode::FromByte(n) => {
            let mut skip = n.saturating_sub(1);
            let mut buf = vec![0u8; BLOCK];
            loop {
                let r = input.read(&mut buf)?;
                if r == 0 {
                    break;
                }
                total_read += r as u64;
                if skip >= r as u64 {
                    skip -= r as u64;
                } else {
                    let start = usize::try_from(skip).unwrap_or(0);
                    skip = 0;
                    emit(&buf[start..r])?;
                }
            }
            Ok(total_read)
        }
    }
}

struct FollowEntry {
    path: String,
    is_stdin: bool,
    file: Option<File>,
    pos: u64,
    dev: u32,
    ino: u64,
    missing_reported: bool,
}

fn follow_loop(
    entries: &mut [FollowEntry],
    follow_mode: FollowMode,
    retry: bool,
    interval: Duration,
    show_headers: bool,
    mut last_printed: Option<usize>,
) -> i32 {
    let mut buf = vec![0u8; BLOCK];
    loop {
        let mut any_activity = false;
        let mut any_live = false;

        for (idx, entry) in entries.iter_mut().enumerate() {
            if entry.is_stdin {
                any_live = true;
                let fd = 0i32;
                match wait_readable(&fd, Some(Duration::from_millis(10))) {
                    Ok(true) => match stdin().read(&mut buf) {
                        Ok(0) => {
                            entry.is_stdin = false;
                        }
                        Ok(n) => {
                            any_activity = true;
                            if show_headers && last_printed != Some(idx) {
                                let hdr = format!("\n==> {} <==\n", display_name(&entry.path));
                                if put_now(hdr.as_bytes()).is_err() {
                                    return 0;
                                }
                                last_printed = Some(idx);
                            }
                            if put_now(&buf[..n]).is_err() {
                                return 0;
                            }
                        }
                        Err(Errno::EINTR) => {}
                        Err(_) => {
                            entry.is_stdin = false;
                        }
                    },
                    Ok(false) => {}
                    Err(Errno::EINTR) => return 0,
                    Err(_) => {
                        entry.is_stdin = false;
                    }
                }
                continue;
            }

            if follow_mode == FollowMode::Name || (retry && entry.file.is_none()) {
                match fs::metadata(&entry.path) {
                    Ok(meta) => {
                        let replaced = entry.file.is_none()
                            || meta.dev() != entry.dev
                            || meta.ino() != entry.ino;
                        if replaced && let Ok(new_file) = File::open(&entry.path) {
                            if entry.file.is_some() {
                                warn!(
                                    "tail",
                                    "{} has been replaced, following end of new file",
                                    quote(&entry.path)
                                );
                            } else if entry.missing_reported {
                                warn!(
                                    "tail",
                                    "{} has appeared, following new file",
                                    quote(&entry.path)
                                );
                            }
                            entry.file = Some(new_file);
                            entry.pos = 0;
                            entry.dev = meta.dev();
                            entry.ino = meta.ino();
                            entry.missing_reported = false;
                        }
                    }
                    Err(e) => {
                        if !entry.missing_reported && follow_mode == FollowMode::Name {
                            warn!("tail", "{}: {e}", quote(&entry.path));
                            entry.missing_reported = true;
                        }
                    }
                }
            }

            if entry.file.is_some() || retry || follow_mode == FollowMode::Name {
                any_live = true;
            }

            let Some(ref mut file) = entry.file else {
                continue;
            };
            if let Ok(meta) = file.metadata()
                && meta.is_file()
                && meta.len() < entry.pos
            {
                warn!("tail", "{}: file truncated", display_name(&entry.path));
                if file.seek(SeekFrom::Start(0)).is_ok() {
                    entry.pos = 0;
                }
            }
            if file.seek(SeekFrom::Start(entry.pos)).is_err() {
                continue;
            }
            loop {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        any_activity = true;
                        entry.pos += n as u64;
                        if show_headers && last_printed != Some(idx) {
                            let hdr = format!("\n==> {} <==\n", display_name(&entry.path));
                            if put_now(hdr.as_bytes()).is_err() {
                                return 0;
                            }
                            last_printed = Some(idx);
                        }
                        if put_now(&buf[..n]).is_err() {
                            return 0;
                        }
                    }
                    Err(Errno::EINTR) => return 0,
                    Err(_) => break,
                }
            }
        }

        if !any_live {
            return 0;
        }
        if !any_activity && sleep_interruptible(interval).is_err() {
            return 0;
        }
    }
}

/// The `tail` command: output the last part of files.
pub fn tail(args: &[String]) -> i32 {
    let rewritten = rewrite_tail_legacy(args);
    let cmd = Command::new("tail")
        .about("Output the last part of files")
        .option(
            'c',
            "bytes",
            "NUM",
            "Output the last NUM bytes, or +NUM to start at byte NUM",
        )
        .optional_value(
            'f',
            "follow",
            "HOW",
            "Output appended data as the file grows (descriptor or name)",
        )
        .flag('F', "", "Same as --follow=name --retry")
        .option(
            'n',
            "lines",
            "NUM",
            "Output the last NUM lines instead of the last 10",
        )
        .flag('q', "quiet", "Never output headers giving file names")
        .flag(None, "silent", "Same as --quiet")
        .flag(
            None,
            "retry",
            "Keep trying to open a file if it is inaccessible",
        )
        .option(
            's',
            "sleep-interval",
            "N",
            "Sleep for approximately N seconds between iterations",
        )
        .flag('v', "verbose", "Always output headers giving file names")
        .flag('z', "zero-terminated", "Line delimiter is NUL, not newline")
        .positional(
            "FILE",
            "Input files, or - for standard input",
            0,
            usize::MAX,
        );
    let m = match options(&cmd, &rewritten) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let mode = match m.last_of(&["lines", "bytes"]) {
        Some("bytes") => {
            let raw = m.value("bytes").unwrap_or("");
            match parse_tail_count(raw, true) {
                Some(mode) => mode,
                None => return usage("tail", format!("invalid number of bytes: {}", quote(raw))),
            }
        }
        Some("lines") => {
            let raw = m.value("lines").unwrap_or("");
            match parse_tail_count(raw, false) {
                Some(mode) => mode,
                None => return usage("tail", format!("invalid number of lines: {}", quote(raw))),
            }
        }
        _ => TailMode::LastLines(10),
    };

    let follow_mode = if m.flag("F") {
        FollowMode::Name
    } else if m.flag("follow") {
        match m.value("follow") {
            None | Some("") | Some("descriptor") => FollowMode::Descriptor,
            Some("name") => FollowMode::Name,
            Some(other) => {
                return usage(
                    "tail",
                    format!("invalid argument {} for --follow", quote(other)),
                );
            }
        }
    } else {
        FollowMode::None
    };
    let retry = m.flag("retry") || m.flag("F");
    let interval = match m.value("sleep-interval") {
        Some(raw) => match parse_sleep_interval(raw) {
            Some(d) => d,
            None => return usage("tail", format!("invalid number of seconds: {}", quote(raw))),
        },
        None => Duration::from_millis(200),
    };

    let delim = if m.flag("zero-terminated") {
        b'\0'
    } else {
        b'\n'
    };
    let files = or_stdin(m.positionals());
    let show_headers = match m.last_of(&["quiet", "silent", "verbose"]) {
        Some("verbose") => true,
        Some("quiet" | "silent") => false,
        _ => files.len() > 1,
    };

    let flush = follow_mode != FollowMode::None;
    let mut failed = false;
    let mut printed_any = false;
    let mut last_printed: Option<usize> = None;
    let mut follow_entries: Vec<FollowEntry> = Vec::new();

    for path in &files {
        let mut input = match open(path) {
            Ok(i) => i,
            Err(e) => {
                warn!(
                    "tail",
                    "cannot open {} for reading: {e}",
                    quote(display_name(path))
                );
                failed = true;
                if retry && follow_mode != FollowMode::None {
                    follow_entries.push(FollowEntry {
                        path: path.clone(),
                        is_stdin: false,
                        file: None,
                        pos: 0,
                        dev: 0,
                        ino: 0,
                        missing_reported: true,
                    });
                }
                continue;
            }
        };

        if show_headers {
            if printed_any {
                if flush {
                    let _ = put_now(b"\n");
                } else {
                    put(b"\n");
                }
            }
            let header = format!("==> {} <==\n", display_name(path));
            if flush {
                let _ = put_now(header.as_bytes());
            } else {
                put(header.as_bytes());
            }
        }
        printed_any = true;
        last_printed = None;

        let file_meta = match &input {
            Input::File(f) => f.metadata().ok(),
            Input::Stdin => None,
        };
        if let Input::File(ref mut f) = input
            && let Some(ref meta) = file_meta
            && meta.is_file()
            && meta.len() > 0
            && f.seek(SeekFrom::End(0)).is_ok()
        {
            match tail_seekable(f, mode, delim, flush) {
                Ok(pos) => {
                    if follow_mode != FollowMode::None
                        && let Input::File(owned) = input
                    {
                        follow_entries.push(FollowEntry {
                            path: path.clone(),
                            is_stdin: false,
                            file: Some(owned),
                            pos,
                            dev: meta.dev(),
                            ino: meta.ino(),
                            missing_reported: false,
                        });
                        last_printed = Some(follow_entries.len() - 1);
                    }
                }
                Err(e) => {
                    warn!("tail", "error reading {}: {e}", quote(display_name(path)));
                    failed = true;
                }
            }
        } else {
            match tail_stream(&mut input, mode, delim, flush) {
                Err(e) => {
                    warn!("tail", "error reading {}: {e}", quote(display_name(path)));
                    failed = true;
                }
                Ok(pos) => {
                    if follow_mode != FollowMode::None {
                        match input {
                            Input::Stdin => {
                                follow_entries.push(FollowEntry {
                                    path: path.clone(),
                                    is_stdin: true,
                                    file: None,
                                    pos: 0,
                                    dev: 0,
                                    ino: 0,
                                    missing_reported: false,
                                });
                                last_printed = Some(follow_entries.len() - 1);
                            }
                            Input::File(owned) => {
                                if let Some(ref meta) = file_meta {
                                    follow_entries.push(FollowEntry {
                                        path: path.clone(),
                                        is_stdin: false,
                                        file: Some(owned),
                                        pos,
                                        dev: meta.dev(),
                                        ino: meta.ino(),
                                        missing_reported: false,
                                    });
                                    last_printed = Some(follow_entries.len() - 1);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if follow_mode != FollowMode::None && !follow_entries.is_empty() {
        let code = follow_loop(
            &mut follow_entries,
            follow_mode,
            retry,
            interval,
            show_headers,
            last_printed,
        );
        if code != 0 {
            return code;
        }
    }

    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_count_and_interval_parsing() {
        assert_eq!(parse_tail_count("10", false), Some(TailMode::LastLines(10)));
        assert_eq!(parse_tail_count("+3", false), Some(TailMode::FromLine(3)));
        assert_eq!(parse_tail_count("-5", false), Some(TailMode::LastLines(5)));
        assert_eq!(
            parse_tail_count("2K", true),
            Some(TailMode::LastBytes(2048))
        );
        assert_eq!(parse_tail_count("+1", true), Some(TailMode::FromByte(1)));
        assert_eq!(parse_tail_count("", false), None);

        assert_eq!(
            parse_sleep_interval("0.25"),
            Some(Duration::from_millis(250))
        );
        assert_eq!(parse_sleep_interval("2"), Some(Duration::from_secs(2)));
        assert_eq!(parse_sleep_interval(".5"), Some(Duration::from_millis(500)));
        assert_eq!(parse_sleep_interval("-1"), None);
    }

    #[test]
    fn legacy_shorthand_rewrites_cleanly() {
        let args = vec![String::from("-5"), String::from("file.txt")];
        assert_eq!(rewrite_tail_legacy(&args), vec!["-n", "5", "file.txt"]);
        let args2 = vec![String::from("+3"), String::from("file.txt")];
        assert_eq!(rewrite_tail_legacy(&args2), vec!["-n", "+3", "file.txt"]);
    }
}
