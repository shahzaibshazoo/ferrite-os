//! `du` and `df`: how much space files and file systems use.

use alloc::collections::BTreeSet;

use fe_ulib::fs;
use fe_ulib::prelude::*;
use fe_util::args::Command;

use crate::util::{human, join, list_dir, options, put, quote, usage, warn};

struct Du {
    all: bool,
    apparent: bool,
    one_fs: bool,
    max_depth: usize,
    /// Bytes per printed unit, 0 for human sizes.
    unit: u64,
    seen: BTreeSet<(u32, u64)>,
    failed: bool,
    end: char,
}

impl Du {
    fn show(&self, bytes: u64, name: &str) {
        let size = if self.unit == 0 {
            if bytes == 0 {
                String::from("0")
            } else {
                human(bytes)
            }
        } else {
            bytes.div_ceil(self.unit).to_string()
        };
        put(format!("{size}\t{name}{}", self.end).as_bytes());
    }

    /// The size of a tree, printing what is within the depth limit.
    fn walk(&mut self, p: &str, depth: usize, dev: u32) -> u64 {
        let meta = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) => {
                warn!("du", "cannot access {}: {e}", quote(p));
                self.failed = true;
                return 0;
            }
        };
        if self.one_fs && depth > 0 && meta.dev() != dev {
            return 0;
        }
        // A file with several names counts once.
        if (meta.nlink() > 1 || depth == 0) && !self.seen.insert((meta.dev(), meta.ino())) {
            return 0;
        }
        let mut total = if !self.apparent {
            meta.allocated()
        } else if meta.is_dir() {
            0
        } else {
            meta.len()
        };
        if meta.is_dir() {
            let mut broken = false;
            match list_dir("du", p, &mut broken) {
                Ok(names) => {
                    for name in names {
                        total =
                            total.saturating_add(self.walk(&join(p, &name), depth + 1, meta.dev()));
                    }
                }
                Err(e) => {
                    warn!("du", "cannot read directory {}: {e}", quote(p));
                    self.failed = true;
                }
            }
            self.failed |= broken;
        }
        if depth == 0 || (depth <= self.max_depth && (self.all || meta.is_dir())) {
            self.show(total, p);
        }
        total
    }
}

/// The `du` command.
pub fn du(args: &[String]) -> i32 {
    let command = Command::new("du")
        .about("Show the space that files and directories take.")
        .flag('a', "all", "Show files too, not only directories")
        .flag('s', "summarize", "Show only a total for each operand")
        .flag('h', "human-readable", "Sizes such as 1.5M")
        .flag('k', "", "Sizes in units of 1024 bytes (default)")
        .flag('m', "", "Sizes in units of 1048576 bytes")
        .flag('b', "bytes", "Apparent size in bytes")
        .flag(None, "apparent-size", "Count file lengths, not disk space")
        .flag('c', "total", "Add a grand total")
        .flag('x', "one-file-system", "Skip other file systems")
        .flag('0', "null", "End each line with a NUL byte")
        .option('d', "max-depth", "N", "Show directories N levels deep")
        .positional("FILE", "Files and directories", 0, usize::MAX);
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let max_depth = match matches.parsed::<usize>("max-depth") {
        Ok(Some(d)) => d,
        Ok(None) if matches.flag("summarize") => 0,
        Ok(None) => usize::MAX,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if matches.flag("summarize") && (matches.flag("all") || max_depth != 0) {
        return usage("du", "conflicting options with --summarize");
    }
    let unit = match matches.last_of(&["human-readable", "k", "m", "bytes"]) {
        Some("human-readable") => 0,
        Some("m") => 1 << 20,
        Some("bytes") => 1,
        _ => 1024,
    };
    let mut du = Du {
        all: matches.flag("all"),
        apparent: matches.flag("bytes") || matches.flag("apparent-size"),
        one_fs: matches.flag("one-file-system"),
        max_depth,
        unit,
        seen: BTreeSet::new(),
        failed: false,
        end: if matches.flag("null") { '\0' } else { '\n' },
    };
    let mut operands = matches.positionals().to_vec();
    if operands.is_empty() {
        operands.push(".".into());
    }
    let mut grand: u64 = 0;
    for p in &operands {
        let dev = fs::symlink_metadata(p).map_or(0, |m| m.dev());
        grand = grand.saturating_add(du.walk(p, 0, dev));
    }
    if matches.flag("total") {
        du.show(grand, "total");
    }
    i32::from(du.failed)
}

/// One line of `/proc/mounts`.
struct Mount {
    source: String,
    target: String,
    kind: String,
}

/// Undo the `\040` escapes of `/proc/mounts`.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let code = (bytes[i] == b'\\')
            .then(|| bytes.get(i + 1..i + 4))
            .flatten()
            .and_then(|d| core::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match code {
            Some(b) => {
                out.push(b);
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn mounts() -> Result<Vec<Mount>, fe_ulib::Errno> {
    let text = fs::read_to_string("/proc/mounts")?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            Some(Mount {
                source: unescape(fields.next()?),
                target: unescape(fields.next()?),
                kind: unescape(fields.next()?),
            })
        })
        .collect())
}

/// Print rows with the first and last column to the left and numbers to the
/// right.
fn table(rows: &[Vec<String>], left: usize) {
    let columns = rows.first().map_or(0, Vec::len);
    let widths: Vec<usize> = (0..columns)
        .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    for row in rows {
        let mut line = String::new();
        for (c, cell) in row.iter().enumerate() {
            if c > 0 {
                line.push(' ');
            }
            if c + 1 == columns {
                line.push_str(cell);
            } else if c < left {
                line.push_str(&format!("{cell:<0$}", widths[c]));
            } else {
                line.push_str(&format!("{cell:>0$}", widths[c]));
            }
        }
        line.push('\n');
        put(line.as_bytes());
    }
}

fn percent(used: u64, free: u64) -> String {
    let all = u128::from(used) + u128::from(free);
    if all == 0 {
        "-".into()
    } else {
        format!("{}%", (u128::from(used) * 100).div_ceil(all))
    }
}

/// The `df` command.
pub fn df(args: &[String]) -> i32 {
    let command = Command::new("df")
        .about("Show the space on file systems.")
        .flag('h', "human-readable", "Sizes such as 1.5G")
        .flag('k', "", "Sizes in units of 1024 bytes (default)")
        .flag('T', "print-type", "Show the type of each file system")
        .flag('i', "inodes", "Show inodes instead of blocks")
        .flag('a', "all", "Include file systems without blocks")
        .positional(
            "FILE",
            "Show the file system that holds FILE",
            0,
            usize::MAX,
        );
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let list = match mounts() {
        Ok(l) => l,
        Err(e) => {
            warn!("df", "cannot read the list of mounted file systems: {e}");
            return 1;
        }
    };
    let mut failed = false;
    let explicit = !matches.positionals().is_empty();
    let chosen: Vec<&Mount> = if explicit {
        matches
            .positionals()
            .iter()
            .filter_map(|p| {
                let full = match fs::canonicalize(p) {
                    Ok(f) => f,
                    Err(e) => {
                        warn!("df", "{}: {e}", quote(p));
                        failed = true;
                        return None;
                    }
                };
                // The longest mount point above the path, the latest on a tie.
                list.iter()
                    .filter(|m| {
                        m.target == "/"
                            || full == m.target
                            || full
                                .strip_prefix(&m.target)
                                .is_some_and(|r| r.starts_with('/'))
                    })
                    .max_by_key(|m| m.target.len())
            })
            .collect()
    } else {
        list.iter().collect()
    };
    let inodes = matches.flag("inodes");
    let human_sizes = matches.flag("human-readable");
    let types = matches.flag("print-type");
    let mut header: Vec<&str> = alloc::vec!["Filesystem"];
    if types {
        header.push("Type");
    }
    header.extend(match (inodes, human_sizes) {
        (true, _) => ["Inodes", "IUsed", "IFree", "IUse%"],
        (false, true) => ["Size", "Used", "Avail", "Use%"],
        (false, false) => ["1K-blocks", "Used", "Available", "Use%"],
    });
    header.push("Mounted on");
    let mut rows = alloc::vec![header.into_iter().map(String::from).collect::<Vec<_>>()];
    let mut seen = BTreeSet::new();
    for m in chosen {
        let s = match fs::statfs(&m.target) {
            Ok(s) => s,
            Err(e) => {
                if explicit {
                    warn!("df", "{}: {e}", quote(&m.target));
                    failed = true;
                }
                continue;
            }
        };
        if !explicit && !matches.flag("all") {
            if s.total_bytes == 0 {
                continue;
            }
            // A bind mount shows the same file system again.
            if let Ok(meta) = fs::metadata(&m.target)
                && !seen.insert(meta.dev())
            {
                continue;
            }
        }
        let (total, free) = if inodes {
            (s.total_inodes, s.free_inodes)
        } else {
            (s.total_bytes, s.free_bytes)
        };
        let used = total.saturating_sub(free);
        let size = |v: u64| {
            if human_sizes {
                if v == 0 { "0".into() } else { human(v) }
            } else if inodes {
                v.to_string()
            } else {
                (v / 1024).to_string()
            }
        };
        let mut row = alloc::vec![m.source.clone()];
        if types {
            row.push(m.kind.clone());
        }
        row.extend([size(total), size(used), size(free), percent(used, free)]);
        row.push(m.target.clone());
        rows.push(row);
    }
    table(&rows, if types { 2 } else { 1 });
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_escapes() {
        assert_eq!(unescape(r"/a\040b"), "/a b");
        assert_eq!(unescape(r"a\134b"), r"a\b");
        assert_eq!(unescape(r"end\04"), r"end\04");
    }

    #[test]
    fn percent_rounds_up() {
        assert_eq!(percent(1, 99), "1%");
        assert_eq!(percent(1, 999), "1%");
        assert_eq!(percent(0, 0), "-");
        assert_eq!(percent(u64::MAX, 0), "100%");
    }
}
