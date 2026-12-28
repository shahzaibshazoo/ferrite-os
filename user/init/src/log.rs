//! Rotating service and init logs under `/var/log`.
//!
//! Each log file rotates to `<NAME>.log.1` once it reaches 256 KiB so bounded
//! storage cannot fill up with service output.

use alloc::string::String;
use alloc::vec::Vec;

use fe_ulib::fs::{self, File, OpenOptions};
use fe_ulib::io::Write;
use fe_ulib::prelude::*;
use fe_ulib::time::Duration;
use fe_ulib::{Errno, Result};

/// Maximum size of a single log file before rotation: 256 KiB.
pub const MAX_LOG_BYTES: u64 = 256 * 1024;

/// Maximum bytes returned by a `log NAME` control request.
pub const LOG_QUERY_MAX_BYTES: usize = 64 * 1024;

/// Maximum lines returned by a `log NAME` control request.
pub const LOG_QUERY_MAX_LINES: usize = 200;

/// Append-only file writer that rotates to `.1` at `max_bytes`.
#[derive(Debug)]
pub struct RotatingLog {
    path: String,
    rotated_path: String,
    max_bytes: u64,
    current_size: u64,
}

impl RotatingLog {
    /// Creates a rotating log handle for `path` with the 256 KiB default cap.
    pub fn new(path: String) -> Self {
        Self::with_limit(path, MAX_LOG_BYTES)
    }

    /// Creates a rotating log handle with a custom byte cap (used in tests).
    pub fn with_limit(path: String, max_bytes: u64) -> Self {
        let rotated_path = format!("{path}.1");
        let current_size = fs::metadata(&path).map_or(0, |m| m.len());
        Self {
            path,
            rotated_path,
            max_bytes: max_bytes.max(1),
            current_size,
        }
    }

    /// Path of the active log file.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Path of the rotated backup file (`<path>.1`).
    pub fn rotated_path(&self) -> &str {
        &self.rotated_path
    }

    /// Appends `data`, rotating whenever writing would exceed the limit.
    pub fn append(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        // Refresh cached size if the file was removed externally.
        match fs::metadata(&self.path) {
            Ok(meta) => self.current_size = meta.len(),
            Err(Errno::ENOENT) => self.current_size = 0,
            Err(_) => {}
        }
        let mut remaining = data;
        while !remaining.is_empty() {
            if self.current_size >= self.max_bytes {
                self.rotate()?;
            }
            let room = self.max_bytes.saturating_sub(self.current_size);
            let take = usize::try_from(room)
                .unwrap_or(remaining.len())
                .min(remaining.len());
            let chunk = &remaining[..take];
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .append(true)
                .mode(0o644)
                .open(&self.path)?;
            file.write_all(chunk)?;
            self.current_size = self.current_size.saturating_add(chunk.len() as u64);
            remaining = &remaining[take..];
        }
        Ok(())
    }

    /// Rotates `<path>` to `<path>.1`, replacing any older backup.
    pub fn rotate(&mut self) -> Result<()> {
        let _ = fs::remove_file(&self.rotated_path);
        match fs::rename(&self.path, &self.rotated_path) {
            Ok(()) | Err(Errno::ENOENT) => {}
            Err(e) => return Err(e),
        }
        self.current_size = 0;
        Ok(())
    }
}

/// Reads the trailing lines of a service log, sanitized for the text protocol.
pub fn read_log_tail(path: &str) -> Result<Vec<String>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(Errno::ENOENT) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let size = file.metadata().map_or(0, |m| m.len());
    let cap = LOG_QUERY_MAX_BYTES as u64;
    let start = size.saturating_sub(cap);
    let to_read = usize::try_from(size.saturating_sub(start)).unwrap_or(LOG_QUERY_MAX_BYTES);
    let mut buf = alloc::vec![0u8; to_read];
    let mut got = 0;
    while got < buf.len() {
        match file.read_at(&mut buf[got..], start + got as u64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }
    }
    buf.truncate(got);

    // If we started mid-line due to the 64 KiB cap, skip the partial first line.
    let slice = if start > 0 {
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => &buf[pos + 1..],
            None => &buf[..],
        }
    } else {
        &buf[..]
    };

    let mut lines: Vec<String> = slice
        .split(|&b| b == b'\n')
        .map(sanitize_log_line)
        .collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    if lines.len() > LOG_QUERY_MAX_LINES {
        let drop_count = lines.len() - LOG_QUERY_MAX_LINES;
        lines.drain(..drop_count);
    }
    Ok(lines)
}

/// Keeps printable UTF-8 text and replaces control bytes so protocol framing stays safe.
pub fn sanitize_log_line(raw: &[u8]) -> String {
    let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
    let text = String::from_utf8_lossy(trimmed);
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\t' || !c.is_control() {
            out.push(c);
        } else {
            out.push('?');
        }
    }
    out
}

/// Logger used by `init` itself, buffering messages until `/var/log` is mounted.
pub struct InitLog {
    buffered: Vec<String>,
    file: Option<RotatingLog>,
    echo_stderr: bool,
}

impl InitLog {
    /// Creates an early-boot logger that buffers entries in memory.
    pub fn new(echo_stderr: bool) -> Self {
        Self {
            buffered: Vec::new(),
            file: None,
            echo_stderr,
        }
    }

    /// Attaches `/var/log/init.log` and flushes any buffered early-boot messages.
    pub fn attach(&mut self, log_path: String) {
        let mut rot = RotatingLog::new(log_path);
        for line in self.buffered.drain(..) {
            let _ = rot.append(line.as_bytes());
        }
        self.file = Some(rot);
    }

    /// Records an informational line.
    pub fn info(&mut self, uptime: Duration, message: &str) {
        self.write_entry(uptime, None, message);
    }

    /// Records a warning line.
    pub fn warn(&mut self, uptime: Duration, message: &str) {
        self.write_entry(uptime, Some("warn"), message);
    }

    /// Records an error line.
    pub fn error(&mut self, uptime: Duration, message: &str) {
        self.write_entry(uptime, Some("error"), message);
    }

    fn write_entry(&mut self, uptime: Duration, level: Option<&str>, message: &str) {
        let secs = uptime.as_secs();
        let micros = uptime.subsec_micros();
        let line = match level {
            Some(lvl) => format!("[{secs:5}.{micros:06}] {lvl}: init: {message}\n"),
            None => format!("[{secs:5}.{micros:06}] init: {message}\n"),
        };
        if self.echo_stderr {
            eprint!("{line}");
        }
        if let Some(file) = &mut self.file {
            let _ = file.append(line.as_bytes());
        } else if self.buffered.len() < 256 {
            self.buffered.push(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::mock::TempRoot;

    #[test]
    fn rotating_log_rolls_over_at_256_kib() {
        let root = TempRoot::new("log-rot");
        let path = format!("{}/var/log/test.log", root.path());
        fs::create_dir_all(&format!("{}/var/log", root.path())).unwrap();
        let mut log = RotatingLog::new(path.clone());

        let block = alloc::vec![b'a'; 64 * 1024];
        for _ in 0..4 {
            log.append(&block).unwrap();
        }
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_LOG_BYTES);
        assert!(!fs::exists(log.rotated_path()));

        // One more write pushes past 256 KiB and triggers rotation.
        log.append(b"after-rotation\n").unwrap();
        assert_eq!(
            fs::metadata(log.rotated_path()).unwrap().len(),
            MAX_LOG_BYTES
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "after-rotation\n");
    }

    #[test]
    fn read_log_tail_sanitizes_and_limits_lines() {
        let root = TempRoot::new("log-tail");
        let path = format!("{}/var/log/svc.log", root.path());
        fs::create_dir_all(&format!("{}/var/log", root.path())).unwrap();
        let mut content = String::new();
        for i in 0..250 {
            content.push_str(&format!("line {i}\x1b[31m\r\n"));
        }
        fs::write(&path, &content).unwrap();
        let tail = read_log_tail(&path).unwrap();
        assert_eq!(tail.len(), LOG_QUERY_MAX_LINES);
        assert_eq!(tail[0], "line 50?[31m");
        assert_eq!(tail[199], "line 249?[31m");
    }
}
