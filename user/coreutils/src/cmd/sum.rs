//! `md5sum`, `sha1sum`, `sha256sum`, `sha512sum`: cryptographic checksums.

use fe_ulib::Errno;
use fe_ulib::io::BufReader;
use fe_ulib::prelude::*;
use fe_util::args::Command;
use fe_util::text::encode::hex_encode;
use md5::{Digest, Md5};
use sha1::Sha1;
use sha2::{Sha256, Sha512};

use crate::util::input::{self, BLOCK};
use crate::util::{options, put, usage, warn};

#[derive(Clone, Copy)]
enum Alg {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Alg {
    fn cmd_name(self) -> &'static str {
        match self {
            Alg::Md5 => "md5sum",
            Alg::Sha1 => "sha1sum",
            Alg::Sha256 => "sha256sum",
            Alg::Sha512 => "sha512sum",
        }
    }

    fn tag_name(self) -> &'static str {
        match self {
            Alg::Md5 => "MD5",
            Alg::Sha1 => "SHA1",
            Alg::Sha256 => "SHA256",
            Alg::Sha512 => "SHA512",
        }
    }

    fn hex_len(self) -> usize {
        match self {
            Alg::Md5 => 32,
            Alg::Sha1 => 40,
            Alg::Sha256 => 64,
            Alg::Sha512 => 128,
        }
    }

    fn hash_reader(self, reader: &mut impl Read) -> Result<String, Errno> {
        let mut buf = vec![0u8; BLOCK];
        match self {
            Alg::Md5 => {
                let mut h = Md5::new();
                stream_into(&mut h, reader, &mut buf)?;
                Ok(hex_encode(&h.finalize()))
            }
            Alg::Sha1 => {
                let mut h = Sha1::new();
                stream_into(&mut h, reader, &mut buf)?;
                Ok(hex_encode(&h.finalize()))
            }
            Alg::Sha256 => {
                let mut h = Sha256::new();
                stream_into(&mut h, reader, &mut buf)?;
                Ok(hex_encode(&h.finalize()))
            }
            Alg::Sha512 => {
                let mut h = Sha512::new();
                stream_into(&mut h, reader, &mut buf)?;
                Ok(hex_encode(&h.finalize()))
            }
        }
    }
}

fn stream_into<D: Digest>(
    hasher: &mut D,
    reader: &mut impl Read,
    buf: &mut [u8],
) -> Result<(), Errno> {
    loop {
        match reader.read(buf) {
            Ok(0) => return Ok(()),
            Ok(n) => hasher.update(&buf[..n]),
            Err(Errno::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
}

/// Escape `\` and `\n` in a filename as GNU checksum utilities do.
fn escape_filename(name: &str) -> (bool, String) {
    if !name.contains(['\\', '\n']) {
        return (false, String::from(name));
    }
    let mut out = String::with_capacity(name.len() + 4);
    for c in name.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    (true, out)
}

fn unescape_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parse one line of a checksum file into `(expected_hex_lower, filename)`.
fn parse_check_line(line: &str, alg: Alg) -> Option<(String, String)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (escaped, rest) = match line.strip_prefix('\\') {
        Some(r) => (true, r),
        None => (false, line),
    };

    // BSD `--tag` format: `SHA256 (file) = <hex>`
    if let Some(after_tag) = rest.strip_prefix(alg.tag_name())
        && let Some(after_open) = after_tag.strip_prefix(" (")
        && let Some((raw_name, hex)) = after_open.rsplit_once(") = ")
        && hex.len() == alg.hex_len()
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let filename = if escaped {
            unescape_filename(raw_name)
        } else {
            String::from(raw_name)
        };
        return Some((hex.to_ascii_lowercase(), filename));
    }

    // Standard GNU format: `<hex>  <filename>` or `<hex> *<filename>`.
    let hlen = alg.hex_len();
    if rest.len() < hlen + 2 {
        return None;
    }
    if !rest.as_bytes()[..hlen].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let (hex, tail) = rest.split_at(hlen);
    let raw_name = tail
        .strip_prefix("  ")
        .or_else(|| tail.strip_prefix(" *"))?;
    let filename = if escaped {
        unescape_filename(raw_name)
    } else {
        String::from(raw_name)
    };
    Some((hex.to_ascii_lowercase(), filename))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn run_sum(alg: Alg, args: &[String]) -> i32 {
    let name = alg.cmd_name();
    let about = match alg {
        Alg::Md5 => "Print or check MD5 (128-bit) checksums.",
        Alg::Sha1 => "Print or check SHA1 (160-bit) checksums.",
        Alg::Sha256 => "Print or check SHA256 (256-bit) checksums.",
        Alg::Sha512 => "Print or check SHA512 (512-bit) checksums.",
    };
    let command = Command::new(name)
        .about(about)
        .flag('b', "binary", "Read in binary mode")
        .flag('c', "check", "Read checksums from the FILEs and check them")
        .flag(None, "tag", "Create a BSD-style checksum")
        .flag('t', "text", "Read in text mode (default)")
        .flag('z', "zero", "End each output line with NUL, not newline")
        .flag(
            None,
            "ignore-missing",
            "Don't fail or report status for missing files",
        )
        .flag(
            None,
            "quiet",
            "Don't print OK for each successfully verified file",
        )
        .flag(
            None,
            "status",
            "Don't output anything, status code shows success",
        )
        .flag(
            None,
            "strict",
            "Exit non-zero for improperly formatted checksum lines",
        )
        .flag(
            'w',
            "warn",
            "Warn about improperly formatted checksum lines",
        )
        .positional(
            "FILE",
            "Files to hash or check (default: standard input)",
            0,
            usize::MAX,
        );
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let check = matches.flag("check");
    let tag = matches.flag("tag");
    let zero = matches.flag("zero");
    let binary = matches.last_of(&["binary", "text"]) == Some("binary");
    let ignore_missing = matches.flag("ignore-missing");
    let quiet = matches.flag("quiet");
    let status = matches.flag("status");
    let strict = matches.flag("strict");
    let warn_bad = matches.flag("warn");

    if check && tag {
        return usage(
            name,
            "the --tag option is meaningless when verifying checksums",
        );
    }
    if check && zero {
        return usage(
            name,
            "the --zero option is meaningless when verifying checksums",
        );
    }
    if !check && (ignore_missing || quiet || status || strict || warn_bad) {
        return usage(
            name,
            "check-mode options are meaningful only when verifying checksums",
        );
    }

    let files = input::or_stdin(matches.positionals());
    if check {
        return check_files(alg, &files, ignore_missing, quiet, status, strict, warn_bad);
    }

    let mut failed = false;
    let delim = if zero { '\0' } else { '\n' };
    for file in &files {
        let mut reader = match input::open(file) {
            Ok(r) => r,
            Err(e) => {
                warn!(name, "{file}: {e}");
                failed = true;
                continue;
            }
        };
        let digest = match alg.hash_reader(&mut reader) {
            Ok(d) => d,
            Err(e) => {
                warn!(name, "{file}: {e}");
                failed = true;
                continue;
            }
        };
        let (escaped, shown) = if zero {
            (false, file.clone())
        } else {
            escape_filename(file)
        };
        let lead = if escaped { "\\" } else { "" };
        let line = if tag {
            format!("{lead}{} ({shown}) = {digest}{delim}", alg.tag_name())
        } else {
            let mode = if binary { '*' } else { ' ' };
            format!("{lead}{digest} {mode}{shown}{delim}")
        };
        put(line.as_bytes());
    }
    i32::from(failed)
}

fn check_files(
    alg: Alg,
    files: &[String],
    ignore_missing: bool,
    quiet: bool,
    status: bool,
    strict: bool,
    warn_bad: bool,
) -> i32 {
    let name = alg.cmd_name();
    let mut failed = false;

    for check_file in files {
        let display = input::display_name(check_file);
        let reader = match input::open(check_file) {
            Ok(r) => r,
            Err(e) => {
                warn!(name, "{check_file}: {e}");
                failed = true;
                continue;
            }
        };
        let mut buf_reader = BufReader::with_capacity(BLOCK, reader);
        let mut raw_line = Vec::new();
        let mut line_no = 0usize;
        let mut valid_lines = 0usize;
        let mut verified = 0usize;
        let mut bad_format = 0usize;
        let mut open_fail = 0usize;
        let mut mismatch = 0usize;

        loop {
            match input::next_line(&mut buf_reader, b'\n', &mut raw_line) {
                Ok(None) => break,
                Ok(Some(_)) => {}
                Err(e) => {
                    warn!(name, "{display}: {e}");
                    failed = true;
                    break;
                }
            }
            line_no += 1;
            let text = String::from_utf8_lossy(&raw_line);
            let trimmed = text.strip_suffix('\r').unwrap_or(&text);
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((expected, target)) = parse_check_line(&text, alg) else {
                bad_format += 1;
                if warn_bad {
                    warn!(
                        name,
                        "{display}: {line_no}: improperly formatted {} checksum line",
                        alg.tag_name()
                    );
                }
                continue;
            };
            valid_lines += 1;
            let (esc, shown_target) = escape_filename(&target);
            let lead = if esc { "\\" } else { "" };
            let mut target_reader = match input::open(&target) {
                Ok(r) => r,
                Err(Errno::ENOENT) if ignore_missing => continue,
                Err(e) => {
                    open_fail += 1;
                    if !status {
                        warn!(name, "{shown_target}: {e}");
                        put(format!("{lead}{shown_target}: FAILED open or read\n").as_bytes());
                    }
                    continue;
                }
            };
            let actual = match alg.hash_reader(&mut target_reader) {
                Ok(d) => d,
                Err(e) => {
                    open_fail += 1;
                    if !status {
                        warn!(name, "{shown_target}: {e}");
                        put(format!("{lead}{shown_target}: FAILED open or read\n").as_bytes());
                    }
                    continue;
                }
            };
            verified += 1;
            if constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
                if !quiet && !status {
                    put(format!("{lead}{shown_target}: OK\n").as_bytes());
                }
            } else {
                mismatch += 1;
                if !status {
                    put(format!("{lead}{shown_target}: FAILED\n").as_bytes());
                }
            }
        }

        if valid_lines == 0 {
            if !status {
                warn!(
                    name,
                    "{display}: no properly formatted {} checksum lines found",
                    alg.tag_name()
                );
            }
            failed = true;
            continue;
        }
        if ignore_missing && verified == 0 && open_fail == 0 && mismatch == 0 {
            if !status {
                warn!(name, "{display}: no file was verified");
            }
            failed = true;
            continue;
        }
        if !status {
            if bad_format > 0 {
                let s = if bad_format == 1 {
                    "line is"
                } else {
                    "lines are"
                };
                warn!(name, "WARNING: {bad_format} {s} improperly formatted");
            }
            if open_fail > 0 {
                let s = if open_fail == 1 { "file" } else { "files" };
                warn!(name, "WARNING: {open_fail} listed {s} could not be read");
            }
            if mismatch > 0 {
                let s = if mismatch == 1 {
                    "computed checksum did NOT match"
                } else {
                    "computed checksums did NOT match"
                };
                warn!(name, "WARNING: {mismatch} {s}");
            }
        }
        if open_fail > 0 || mismatch > 0 || (strict && bad_format > 0) {
            failed = true;
        }
    }

    i32::from(failed)
}

/// The `md5sum` command.
pub fn md5sum(args: &[String]) -> i32 {
    run_sum(Alg::Md5, args)
}

/// The `sha1sum` command.
pub fn sha1sum(args: &[String]) -> i32 {
    run_sum(Alg::Sha1, args)
}

/// The `sha256sum` command.
pub fn sha256sum(args: &[String]) -> i32 {
    run_sum(Alg::Sha256, args)
}

/// The `sha512sum` command.
pub fn sha512sum(args: &[String]) -> i32 {
    run_sum(Alg::Sha512, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SliceReader<'a>(&'a [u8]);
    impl Read for SliceReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
            let n = buf.len().min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn known_test_vectors() {
        assert_eq!(
            Alg::Md5.hash_reader(&mut SliceReader(b"abc")).unwrap(),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            Alg::Sha1.hash_reader(&mut SliceReader(b"abc")).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            Alg::Sha256.hash_reader(&mut SliceReader(b"abc")).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            Alg::Sha512.hash_reader(&mut SliceReader(b"")).unwrap(),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
    }

    #[test]
    fn parses_standard_and_bsd_check_lines() {
        let h = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            parse_check_line(&format!("{h}  foo bar.txt"), Alg::Sha256),
            Some((String::from(h), String::from("foo bar.txt")))
        );
        assert_eq!(
            parse_check_line(&format!("{h} *bin.dat"), Alg::Sha256),
            Some((String::from(h), String::from("bin.dat")))
        );
        assert_eq!(
            parse_check_line(&format!("SHA256 (a (b).txt) = {h}"), Alg::Sha256),
            Some((String::from(h), String::from("a (b).txt")))
        );
        assert_eq!(
            parse_check_line(&format!("\\{h}  a\\nb\\\\c"), Alg::Sha256),
            Some((String::from(h), String::from("a\nb\\c")))
        );
        assert_eq!(parse_check_line("not a checksum line", Alg::Sha256), None);
    }

    #[test]
    fn help_flags_return_zero() {
        for f in [md5sum, sha1sum, sha256sum, sha512sum] {
            assert_eq!(f(&[String::from("--help")]), 0);
        }
    }
}
